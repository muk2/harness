//
//  DaemonClient.swift
//  HarnessApp
//
//  The thin client's transport layer. Owns a single WebSocket to `harnessd`, drives
//  the `hello`/`welcome` handshake, streams ``ServerMessage`` frames, and folds the
//  session event log into a rendered transcript for SwiftUI.
//
//  Concurrency: this is an `@MainActor` `ObservableObject` so every `@Published`
//  mutation happens on the main actor — SwiftUI observation stays sound under the
//  Swift 6 strict-concurrency model, and no extra locking is needed. The network
//  receive loop is a detached-but-main-hopping `Task` that awaits
//  `URLSessionWebSocketTask.receive()` and re-enters the actor to publish.
//

import Foundation

// MARK: - Transcript model

/// A single rendered line in the conversation transcript. The event log
/// (``EventEnvelope``) is the source of truth; ``TranscriptLine`` is the flattened,
/// display-oriented projection the UI binds to.
public struct TranscriptLine: Identifiable, Equatable, Sendable {
    public enum Kind: Equatable, Sendable {
        case user
        case assistant
        case thinking
        case tool
        case approval(ApprovalRequest)
        case error
    }

    public let id: UInt64        // the originating event `seq`
    public var kind: Kind
    public var text: String

    public init(id: UInt64, kind: Kind, text: String) {
        self.id = id
        self.kind = kind
        self.text = text
    }
}

/// A pending tool-approval prompt, extracted from a `tool.approval_required` event
/// and surfaced to the confirmation card (§7.4).
public struct ApprovalRequest: Identifiable, Equatable, Sendable {
    public var id: String { callId }
    public let callId: String
    public let summary: String
    public let preview: ToolPreview?
    public let reversibility: Reversibility
    public let expiresAt: Timestamp

    public init(callId: String, summary: String, preview: ToolPreview?,
                reversibility: Reversibility, expiresAt: Timestamp) {
        self.callId = callId
        self.summary = summary
        self.preview = preview
        self.reversibility = reversibility
        self.expiresAt = expiresAt
    }
}

// MARK: - REST DTOs

/// Session summary returned by the daemon's REST API (`GET /v1/sessions`).
/// Mirrors `harnessd`'s `SessionDto` exactly — a mismatch here makes the whole list
/// fail to decode and the app show "No sessions".
public struct SessionSummary: Codable, Identifiable, Equatable, Sendable {
    public let id: String
    public var title: String
    public var provider: String
    public var toolPolicy: String
    public var createdAt: String
    public var lastSeq: UInt64
    public var lastActivity: String

    enum CodingKeys: String, CodingKey {
        case id, title, provider
        case toolPolicy = "tool_policy"
        case createdAt = "created_at"
        case lastSeq = "last_seq"
        case lastActivity = "last_activity"
    }
}

/// Body for `POST /v1/sessions`. All optional — the daemon falls back to `roles.main`
/// and the default policy. Nil fields are omitted (synthesized `encodeIfPresent`).
public struct CreateSessionRequest: Codable, Sendable {
    public var provider: String?
    public var preset: String?
    public var title: String?

    public init(provider: String? = nil, preset: String? = nil, title: String? = nil) {
        self.provider = provider
        self.preset = preset
        self.title = title
    }
}

// MARK: - Client

/// Connection lifecycle state, surfaced to the UI.
public enum ConnectionState: Equatable, Sendable {
    case disconnected
    case connecting
    case connected
    case reconnecting
    case failed(String)

    /// Short label for a status chip.
    public var label: String {
        switch self {
        case .disconnected: return "offline"
        case .connecting: return "connecting…"
        case .connected: return "connected"
        case .reconnecting: return "reconnecting…"
        case .failed: return "error"
        }
    }
}

/// Owns the WebSocket + REST session with `harnessd`.
///
/// Typical usage:
/// ```swift
/// let client = DaemonClient(baseURL: URL(string: "http://100.113.110.34:8080")!)
/// client.connect(deviceToken: token)
/// client.send(.subscribe(session: "s_9f2c", fromSeq: 0))
/// ```
@MainActor
public final class DaemonClient: ObservableObject {

    // MARK: Published state

    /// Live connection state for status chrome.
    @Published public private(set) var state: ConnectionState = .disconnected
    /// The negotiated handshake response, once received.
    @Published public private(set) var welcome: Welcome?
    /// The most recent raw server message (useful for debugging / inspectors).
    @Published public private(set) var lastMessage: ServerMessage?
    /// The rendered transcript for the currently-subscribed session.
    @Published public private(set) var transcript: [TranscriptLine] = []
    /// Outstanding approval prompts, keyed by `call_id`.
    @Published public private(set) var pendingApprovals: [ApprovalRequest] = []
    /// Latest usage/cost snapshot.
    @Published public private(set) var usage: TokenUsage?
    /// Latest agent status for the subscribed session.
    @Published public private(set) var agentStatus: AgentStatus = .idle

    // MARK: Configuration

    /// The daemon's HTTP base URL (e.g. a Tailscale address). WebSocket URLs are
    /// derived from this by swapping the scheme to `ws`/`wss`. Reconfigured by
    /// ``pair(endpoint:code:deviceName:)`` / ``configure(endpoint:deviceToken:)`` and
    /// persisted, so a paired endpoint survives relaunch.
    @Published public private(set) var baseURL: URL
    /// Client identifier sent in the handshake (`"<client>/<semver>"`).
    public let clientIdentifier: String

    // MARK: Private

    private let session: URLSession
    private var socket: URLSessionWebSocketTask?
    private var receiveTask: Task<Void, Never>?
    private var deviceToken: String?
    /// True when the socket was torn down on purpose (suppresses auto-reconnect).
    private var manualClose = false
    /// Consecutive reconnect attempts, for exponential backoff.
    private var reconnectAttempts = 0
    /// The session currently subscribed, re-subscribed after a reconnect.
    private var activeSession: String?
    /// Highest event seq applied, so a reconnect resumes without replaying history.
    private var lastAppliedSeq: UInt64 = 0

    private let encoder: JSONEncoder = {
        let e = JSONEncoder()
        // Deterministic output aids debugging; the daemon does not depend on order.
        e.outputFormatting = [.withoutEscapingSlashes]
        return e
    }()
    private let decoder = JSONDecoder()

    /// UserDefaults keys for the persisted pairing (endpoint + device token).
    private static let endpointKey = "harness.endpoint"
    private static let tokenKey = "harness.deviceToken"

    public init(baseURL: URL,
                clientIdentifier: String = "ios/0.3.0",
                session: URLSession = .shared) {
        // A previously-paired endpoint/token wins over the passed default.
        self.baseURL = UserDefaults.standard.url(forKey: Self.endpointKey) ?? baseURL
        self.clientIdentifier = clientIdentifier
        self.session = session
        self.deviceToken = UserDefaults.standard.string(forKey: Self.tokenKey)
    }

    /// Whether a paired endpoint has been stored (used to show onboarding vs. content).
    public static var hasStoredPairing: Bool {
        UserDefaults.standard.url(forKey: endpointKey) != nil
    }

    // MARK: - WebSocket lifecycle

    /// Open the WebSocket and perform the handshake. Safe to call again to reconnect.
    public func connect(deviceToken: String? = nil) {
        disconnect()
        manualClose = false
        self.deviceToken = deviceToken
        if case .reconnecting = state {} else { state = .connecting }

        let wsURL = webSocketURL()
        let task = session.webSocketTask(with: wsURL)
        socket = task
        task.resume()

        // Send the first frame: the handshake.
        let hello = Hello(protocolVersion: PROTOCOL_VERSION,
                          client: clientIdentifier,
                          deviceToken: deviceToken,
                          capabilities: ["approvals", "push"])
        send(.hello(hello))

        // Start the receive loop.
        receiveTask = Task { [weak self] in
            await self?.receiveLoop()
        }
    }

    /// Open the socket if it isn't already, reusing the stored device token. Called on
    /// launch so a previously-paired app reconnects without re-entering anything.
    public func ensureConnected() {
        guard socket == nil else { return }
        connect(deviceToken: deviceToken)
    }

    /// Open a session for live streaming: **reset** the transcript to just this session's
    /// events, then (re)subscribe from the start. Without the reset, re-entering a chat
    /// re-replayed the log on top of the old lines, producing duplicate `TranscriptLine`
    /// ids — which breaks SwiftUI's `ForEach` diffing so *live* appends stop rendering
    /// until the whole view rebuilds. Call this from the transcript view's `onAppear`.
    public func openSession(_ session: String) {
        transcript = []
        pendingApprovals = []
        lastAppliedSeq = 0
        ensureConnected()
        send(.subscribe(session: session, fromSeq: 0))
    }

    /// Tear down the socket and receive loop. Marks the close as intentional so the
    /// receive loop does not schedule a reconnect.
    public func disconnect() {
        manualClose = true
        receiveTask?.cancel()
        receiveTask = nil
        socket?.cancel(with: .goingAway, reason: nil)
        socket = nil
        state = .disconnected
    }

    /// After an unexpected drop, reconnect with exponential backoff (capped ~30s) and
    /// re-subscribe the active session. Cancelled by a manual `disconnect()`.
    private func scheduleReconnect() {
        guard !manualClose else { return }
        state = .reconnecting
        let attempt = reconnectAttempts
        reconnectAttempts += 1
        let delayMs = UInt64(min(30_000, 500 * (1 << min(attempt, 6))))  // 0.5s→~30s
        let token = deviceToken
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: delayMs * 1_000_000)
            guard let self, !self.manualClose else { return }
            self.connect(deviceToken: token)
        }
    }

    /// Encode and send a ``ClientMessage`` over the socket.
    public func send(_ message: ClientMessage) {
        // Track the subscribed session so a reconnect can resume it.
        switch message {
        case .subscribe(let session, _): activeSession = session
        case .unsubscribe: activeSession = nil
        default: break
        }
        guard let socket else { return }
        do {
            let data = try encoder.encode(message)
            let text = String(decoding: data, as: UTF8.self)
            socket.send(.string(text)) { [weak self] error in
                guard let error else { return }
                Task { @MainActor in self?.state = .failed(error.localizedDescription) }
            }
        } catch {
            state = .failed("encode failed: \(error.localizedDescription)")
        }
    }

    /// Continuously await frames and dispatch them until cancelled or the socket dies.
    private func receiveLoop() async {
        guard let socket else { return }
        while !Task.isCancelled {
            do {
                let message = try await socket.receive()
                switch message {
                case .string(let text):
                    handle(rawFrame: Data(text.utf8))
                case .data(let data):
                    handle(rawFrame: data)
                @unknown default:
                    break
                }
            } catch {
                if !Task.isCancelled {
                    scheduleReconnect()   // unexpected drop → auto-retry with backoff
                }
                return
            }
        }
    }

    /// Decode a single frame into a ``ServerMessage`` and fold it into UI state.
    private func handle(rawFrame data: Data) {
        guard let message = try? decoder.decode(ServerMessage.self, from: data) else {
            // Undecodable frames are dropped; the fixture contract test guards the
            // known surface, so this only fires for genuinely malformed input.
            return
        }
        lastMessage = message
        switch message {
        case .welcome(let welcome):
            self.welcome = welcome
            state = .connected
            reconnectAttempts = 0
            // Resume the active session where we left off (no full replay).
            if let s = activeSession {
                send(.subscribe(session: s, fromSeq: lastAppliedSeq == 0 ? 0 : lastAppliedSeq + 1))
            }
        case .event(let envelope):
            apply(envelope)
        case .error(let code, let message):
            transcript.append(TranscriptLine(id: nextSyntheticID(),
                                              kind: .error,
                                              text: "\(code): \(message)"))
        case .ack:
            break
        case .unknown:
            break // forward compatibility: ignore
        }
    }

    // MARK: - Event folding

    /// Reduce a single event envelope into the transcript / side-channel state.
    private func apply(_ envelope: EventEnvelope) {
        let seq = envelope.seq
        lastAppliedSeq = max(lastAppliedSeq, seq)
        switch envelope.event {
        case .sessionCreated(let title, _, _):
            transcript.append(TranscriptLine(id: seq, kind: .assistant,
                                             text: "Session started: \(title)"))
        case .userMessage(let content):
            transcript.append(TranscriptLine(id: seq, kind: .user, text: content))
        case .assistantDelta(let text):
            appendStreaming(seq: seq, kind: .assistant, text: text)
        case .assistantThinking(let text):
            appendStreaming(seq: seq, kind: .thinking, text: text)
        case .assistantMessage(let content):
            transcript.append(TranscriptLine(id: seq, kind: .assistant, text: content))
        case .toolRequested(_, let tool, _, _):
            transcript.append(TranscriptLine(id: seq, kind: .tool, text: "Requested \(tool)"))
        case .toolApprovalRequired(let callId, let summary, let preview, let reversibility, let expiresAt):
            let request = ApprovalRequest(callId: callId, summary: summary,
                                          preview: preview, reversibility: reversibility,
                                          expiresAt: expiresAt)
            pendingApprovals.append(request)
            transcript.append(TranscriptLine(id: seq, kind: .approval(request), text: summary))
        case .toolApproved(let callId, _):
            resolveApproval(callId: callId)
        case .toolDenied(let callId, _, _):
            resolveApproval(callId: callId)
        case .toolStarted(_, let tool, let summary, let cwd, let path):
            // Delegated-CLI activity carries what/where; render a command line.
            if tool != nil || summary != nil {
                let label: String
                switch (tool, summary) {
                case ("Bash", let s?): label = "$ \(s)"
                case (let t?, let s?): label = "\(t) \(s)"
                case (let t?, nil):    label = t
                default:               label = "running…"
                }
                let loc = (path ?? cwd).map { "  · \($0)" } ?? ""
                transcript.append(TranscriptLine(id: seq, kind: .tool, text: label + loc))
            }
        case .toolOutput(_, let chunk):
            appendStreaming(seq: seq, kind: .tool, text: chunk)
        case .toolFinished(_, let status, let link):
            let suffix = link.map { " → \($0)" } ?? ""
            transcript.append(TranscriptLine(id: seq, kind: .tool,
                                             text: "Finished (\(status.rawValue))\(suffix)"))
        case .agentStatusChanged(let status):
            agentStatus = status
        case .usageUpdated(let usage):
            self.usage = usage
        case .sessionError(let code, let message, _):
            transcript.append(TranscriptLine(id: seq, kind: .error, text: "\(code): \(message)"))
        case .trustUpdated(let tool, let scope, let cls, _):
            transcript.append(TranscriptLine(id: seq, kind: .tool,
                                             text: "Trust updated: \(tool) [\(scope)] → \(cls)"))
        case .planProposed(let planId, let steps):
            transcript.append(TranscriptLine(id: seq, kind: .tool,
                                             text: "Plan proposed (\(planId)): \(steps.count) step(s)"))
        case .planResolved(let planId, let approved, _):
            transcript.append(TranscriptLine(id: seq, kind: .tool,
                                             text: "Plan \(approved ? "approved" : "rejected") (\(planId))"))
        case .unknown:
            break // forward compatibility: ignore
        }
    }

    /// Coalesce streaming deltas of the same kind into the trailing transcript line.
    private func appendStreaming(seq: UInt64, kind: TranscriptLine.Kind, text: String) {
        if var last = transcript.last, last.kind == kind {
            last.text += text
            transcript[transcript.count - 1] = last
        } else {
            transcript.append(TranscriptLine(id: seq, kind: kind, text: text))
        }
    }

    private func resolveApproval(callId: String) {
        pendingApprovals.removeAll { $0.callId == callId }
    }

    // MARK: - Convenience commands

    /// Approve a pending tool call and optimistically clear its prompt.
    /// Pass `always: true` to grant progressive trust (auto-approve this tool next time).
    public func approve(session: String, callId: String, always: Bool = false) {
        send(.approve(session: session, callId: callId, always: always))
        resolveApproval(callId: callId)
    }

    /// Deny a pending tool call, optionally steering the agent.
    public func deny(session: String, callId: String, note: String? = nil) {
        send(.deny(session: session, callId: callId, note: note))
        resolveApproval(callId: callId)
    }

    // MARK: - REST helpers

    /// `GET /v1/sessions` — list the daemon's sessions.
    public func listSessions() async throws -> [SessionSummary] {
        let url = baseURL.appendingPathComponent("v1/sessions")
        let (data, response) = try await session.data(for: authorized(URLRequest(url: url)))
        try Self.validate(response)
        return try decoder.decode([SessionSummary].self, from: data)
    }

    /// `POST /v1/sessions` — create a new session.
    /// `POST /v1/sessions` — create a session. The daemon returns `{"id": …}`, so this
    /// returns the new session id (callers refresh the list to get the full summary).
    @discardableResult
    public func createSession(_ body: CreateSessionRequest) async throws -> String {
        let url = baseURL.appendingPathComponent("v1/sessions")
        var request = authorized(URLRequest(url: url))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try encoder.encode(body)
        let (data, response) = try await session.data(for: request)
        try Self.validate(response)
        guard let id = (try? decoder.decode([String: String].self, from: data))?["id"] else {
            throw URLError(.cannotParseResponse)
        }
        return id
    }

    /// `PATCH /v1/sessions/:id` — rename a session.
    public func renameSession(_ id: String, title: String) async throws {
        var request = authorized(URLRequest(url: baseURL.appendingPathComponent("v1/sessions/\(id)")))
        request.httpMethod = "PATCH"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: ["title": title])
        let (_, response) = try await session.data(for: request)
        try Self.validate(response)
    }

    /// `DELETE /v1/sessions/:id` — delete a session and its history.
    public func deleteSession(_ id: String) async throws {
        var request = authorized(URLRequest(url: baseURL.appendingPathComponent("v1/sessions/\(id)")))
        request.httpMethod = "DELETE"
        let (_, response) = try await session.data(for: request)
        try Self.validate(response)
    }

    // MARK: - Pairing

    /// Complete pairing from a scanned QR ``PairingPayload``: POST the one-time code to
    /// `endpoint`'s `/v1/pair/complete`, persist the returned device token + endpoint,
    /// then connect. Throws if the code is invalid/expired or the daemon is unreachable.
    @discardableResult
    public func pair(endpoint: URL, code: String, deviceName: String = "iphone") async throws -> String {
        var request = URLRequest(url: endpoint.appendingPathComponent("v1/pair/complete"))
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(
            withJSONObject: ["code": code, "device_name": deviceName])
        let (data, response) = try await session.data(for: request)
        try Self.validate(response)
        let token = (try? decoder.decode([String: String].self, from: data))?["device_token"]
        configure(endpoint: endpoint, deviceToken: token)
        return token ?? ""
    }

    /// Point the client at `endpoint` (persisting it) and connect, optionally with a
    /// device token. Used by the QR flow and by manual entry.
    public func configure(endpoint: URL, deviceToken: String?) {
        baseURL = endpoint
        UserDefaults.standard.set(endpoint, forKey: Self.endpointKey)
        let token = deviceToken?.trimmingCharacters(in: .whitespacesAndNewlines)
        if let token, !token.isEmpty {
            UserDefaults.standard.set(token, forKey: Self.tokenKey)
        }
        connect(deviceToken: (token?.isEmpty == false) ? token : nil)
    }

    // MARK: - Helpers

    /// Attach the device token as a bearer credential, when present.
    private func authorized(_ request: URLRequest) -> URLRequest {
        var request = request
        if let token = deviceToken {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        return request
    }

    private static func validate(_ response: URLResponse) throws {
        guard let http = response as? HTTPURLResponse else { return }
        guard (200..<300).contains(http.statusCode) else {
            throw URLError(.badServerResponse)
        }
    }

    /// Derive the WebSocket URL (`/v1/ws`) from ``baseURL``, translating the scheme.
    private func webSocketURL() -> URL {
        var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false)!
        switch components.scheme {
        case "https": components.scheme = "wss"
        default: components.scheme = "ws"
        }
        let base = components.url ?? baseURL
        return base.appendingPathComponent("v1/ws")
    }

    /// Server-level errors have no `seq`; give them a decreasing synthetic id so they
    /// remain `Identifiable`-unique without colliding with real event sequence ids.
    private var syntheticCounter: UInt64 = .max
    private func nextSyntheticID() -> UInt64 {
        defer { syntheticCounter -= 1 }
        return syntheticCounter
    }
}
