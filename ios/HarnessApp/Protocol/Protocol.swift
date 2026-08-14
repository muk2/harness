//
//  Protocol.swift
//  HarnessApp
//
//  Swift `Codable` mirror of the Rust `harness-proto` crate
//  (`crates/harness-proto/src/lib.rs`) — the single source of truth for the wire
//  protocol spoken between the harness daemon (`harnessd`) and its thin clients.
//
//  Parity with the Rust side is enforced by `HarnessAppTests/FixtureTests.swift`,
//  which round-trips the golden JSON in `proto-fixtures/` exactly like the Rust
//  contract test in `crates/harness-proto/tests/fixtures.rs`. If you change a type
//  here, a fixture, or the Rust source, all three must move together.
//
//  Design notes that shape the encoding:
//    * Internally-tagged enums (serde `#[serde(tag = "type")]`) become Swift enums
//      with hand-written `Codable` that read/write a discriminator key.
//    * serde newtype variants (`Hello(Hello)`, `Welcome(Welcome)`, `Event(..)`)
//      *flatten* the inner struct's fields alongside the tag; we reproduce that by
//      encoding the tag into the same keyed container the inner struct writes to.
//    * `#[serde(skip_serializing_if = "Option::is_none")]` fields are emitted with
//      `encodeIfPresent`, so `nil` produces no key at all.
//    * `#[serde(other)]` fallbacks become an `.unknown` case that decodes without
//      throwing, preserving forward compatibility with newer daemons.
//

import Foundation

/// The wire protocol version negotiated in the `hello` / `welcome` handshake.
/// Mirrors `harness_proto::PROTOCOL_VERSION`. The daemon accepts this value and
/// this value minus one.
public let PROTOCOL_VERSION = 1

/// An RFC3339 timestamp string (e.g. `"2026-08-06T14:02:11Z"`). Kept as a `String`
/// on the wire so Swift and Rust agree byte-for-byte without a shared date library.
public typealias Timestamp = String

/// Monotonic per-session sequence number.
public typealias Seq = UInt64

// MARK: - Enumerations (serde `rename_all = "snake_case"`)

/// How a tool call is gated (§4 tool policy, §7 confirmation UX).
public enum ApprovalClass: String, Codable, Equatable, Sendable, CaseIterable {
    /// Read-only: runs without asking.
    case auto
    /// Execute, then inform the user after the fact.
    case notify
    /// Block until a human approves (triggers a push).
    case approve
    /// Never allowed, regardless of what the model asks.
    case forbid
}

/// How reversible a side effect is; drives the visual treatment on a confirmation
/// card (§7.4). Irreversible actions never get an "always allow" affordance.
public enum Reversibility: String, Codable, Equatable, Sendable, CaseIterable {
    case reversible
    case hardToReverse = "hard_to_reverse"
    case irreversible
}

/// High-level state of a session's agent loop.
public enum AgentStatus: String, Codable, Equatable, Sendable, CaseIterable {
    case idle
    case running
    case waitingApproval = "waiting_approval"
    case error
}

/// Outcome of a tool execution.
public enum ToolStatus: String, Codable, Equatable, Sendable, CaseIterable {
    case ok
    case failed
    case cancelled
}

// MARK: - Handshake structs

/// Client → daemon, first frame on a new WebSocket (§5.1).
public struct Hello: Codable, Equatable, Sendable {
    /// Protocol version the client speaks (JSON key `protocol`).
    public var protocolVersion: Int
    /// `"<client>/<semver>"`, e.g. `"ios/0.3.0"`.
    public var client: String
    /// Long-lived device token obtained during pairing (§8). Omitted on a local
    /// same-machine connection.
    public var deviceToken: String?
    /// Optional client capabilities, e.g. `["approvals", "push"]`.
    public var capabilities: [String]

    public init(protocolVersion: Int = PROTOCOL_VERSION,
                client: String,
                deviceToken: String? = nil,
                capabilities: [String] = []) {
        self.protocolVersion = protocolVersion
        self.client = client
        self.deviceToken = deviceToken
        self.capabilities = capabilities
    }

    enum CodingKeys: String, CodingKey {
        case protocolVersion = "protocol"
        case client
        case deviceToken = "device_token"
        case capabilities
    }

    // Custom decode so `capabilities` defaults to `[]` when absent, mirroring
    // serde's `#[serde(default)]`. `encode(to:)` stays synthesized.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        protocolVersion = try c.decode(Int.self, forKey: .protocolVersion)
        client = try c.decode(String.self, forKey: .client)
        deviceToken = try c.decodeIfPresent(String.self, forKey: .deviceToken)
        capabilities = try c.decodeIfPresent([String].self, forKey: .capabilities) ?? []
    }
}

/// Daemon → client, response to `Hello`.
public struct Welcome: Codable, Equatable, Sendable {
    /// Negotiated protocol version (JSON key `protocol`).
    public var protocolVersion: Int
    /// `"harnessd/<semver>"`.
    public var daemon: String
    /// Daemon capabilities the client may rely on.
    public var capabilities: [String]
    /// Minimal identity of the daemon's owner.
    public var user: UserInfo

    public init(protocolVersion: Int,
                daemon: String,
                capabilities: [String] = [],
                user: UserInfo) {
        self.protocolVersion = protocolVersion
        self.daemon = daemon
        self.capabilities = capabilities
        self.user = user
    }

    enum CodingKeys: String, CodingKey {
        case protocolVersion = "protocol"
        case daemon
        case capabilities
        case user
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        protocolVersion = try c.decode(Int.self, forKey: .protocolVersion)
        daemon = try c.decode(String.self, forKey: .daemon)
        capabilities = try c.decodeIfPresent([String].self, forKey: .capabilities) ?? []
        user = try c.decode(UserInfo.self, forKey: .user)
    }
}

/// Minimal user identity surfaced to clients.
public struct UserInfo: Codable, Equatable, Sendable {
    public var name: String
    public init(name: String) { self.name = name }
}

// MARK: - Token usage

/// Token accounting surfaced to clients so budgets stay honest (§6).
public struct TokenUsage: Codable, Equatable, Sendable {
    public var inputTokens: UInt64
    public var outputTokens: UInt64
    /// Estimated cost in USD, if the provider exposes pricing. Omitted when absent.
    public var estCostUsd: Double?

    public init(inputTokens: UInt64 = 0,
                outputTokens: UInt64 = 0,
                estCostUsd: Double? = nil) {
        self.inputTokens = inputTokens
        self.outputTokens = outputTokens
        self.estCostUsd = estCostUsd
    }

    enum CodingKeys: String, CodingKey {
        case inputTokens = "input_tokens"
        case outputTokens = "output_tokens"
        case estCostUsd = "est_cost_usd"
    }
    // Synthesized `Codable` already emits optionals via `encodeIfPresent`, matching
    // `skip_serializing_if = "Option::is_none"` for `est_cost_usd`.
}

// MARK: - Tool preview (internally tagged by `kind`)

/// A structured preview for a confirmation card — never raw JSON args (§7.4).
/// serde: `#[serde(tag = "kind", rename_all = "snake_case")]`.
public enum ToolPreview: Codable, Equatable, Sendable {
    /// A unified diff (file writes, PR diffs).
    case diff(patch: String)
    /// A shell command with its working directory.
    case shell(command: String, cwd: String)
    /// Free text (email body, message content).
    case text(body: String)

    private enum CodingKeys: String, CodingKey {
        case kind, patch, command, cwd, body
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let kind = try c.decode(String.self, forKey: .kind)
        switch kind {
        case "diff":
            self = .diff(patch: try c.decode(String.self, forKey: .patch))
        case "shell":
            self = .shell(command: try c.decode(String.self, forKey: .command),
                          cwd: try c.decode(String.self, forKey: .cwd))
        case "text":
            self = .text(body: try c.decode(String.self, forKey: .body))
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .kind, in: c,
                debugDescription: "Unknown ToolPreview kind '\(kind)'")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .diff(let patch):
            try c.encode("diff", forKey: .kind)
            try c.encode(patch, forKey: .patch)
        case .shell(let command, let cwd):
            try c.encode("shell", forKey: .kind)
            try c.encode(command, forKey: .command)
            try c.encode(cwd, forKey: .cwd)
        case .text(let body):
            try c.encode("text", forKey: .kind)
            try c.encode(body, forKey: .body)
        }
    }
}

// MARK: - Session event log (internally tagged by dotted `type`)

/// The payload of an ``EventEnvelope``. serde serializes this with an internal
/// `"type"` tag using dotted names (`"assistant.delta"`, …).
///
/// Unknown types decode to ``Event/unknown`` instead of throwing, so an older
/// client tolerates a newer daemon (forward compatibility).
public enum Event: Codable, Equatable, Sendable {
    case sessionCreated(title: String, provider: String, toolPolicy: String)
    case userMessage(content: String)
    case assistantDelta(text: String)
    case assistantThinking(text: String)
    case assistantMessage(content: String)
    case toolRequested(callId: String, tool: String, args: JSONValue, approvalClass: ApprovalClass)
    case toolApprovalRequired(callId: String, summary: String, preview: ToolPreview?, reversibility: Reversibility, expiresAt: Timestamp)
    case toolApproved(callId: String, by: String)
    case toolDenied(callId: String, by: String, note: String?)
    case toolStarted(callId: String, tool: String?, summary: String?, cwd: String?, path: String?)
    case toolOutput(callId: String, chunk: String)
    case toolFinished(callId: String, status: ToolStatus, link: String?)
    case agentStatusChanged(status: AgentStatus)
    case usageUpdated(usage: TokenUsage)
    case sessionError(code: String, message: String, recoverable: Bool)
    case trustUpdated(tool: String, scope: String, `class`: ApprovalClass, by: String)
    case planProposed(planId: String, steps: [PlanStep])
    case planResolved(planId: String, approved: Bool, by: String)
    /// Any event type this client does not understand. Never constructed intentionally.
    case unknown

    /// The dotted wire tag for this event (mirrors `Event::type_tag` in Rust).
    public var typeTag: String {
        switch self {
        case .sessionCreated: return "session.created"
        case .userMessage: return "user.message"
        case .assistantDelta: return "assistant.delta"
        case .assistantThinking: return "assistant.thinking"
        case .assistantMessage: return "assistant.message"
        case .toolRequested: return "tool.requested"
        case .toolApprovalRequired: return "tool.approval_required"
        case .toolApproved: return "tool.approved"
        case .toolDenied: return "tool.denied"
        case .toolStarted: return "tool.started"
        case .toolOutput: return "tool.output"
        case .toolFinished: return "tool.finished"
        case .agentStatusChanged: return "agent.status"
        case .usageUpdated: return "usage.updated"
        case .sessionError: return "session.error"
        case .trustUpdated: return "trust.updated"
        case .planProposed: return "plan.proposed"
        case .planResolved: return "plan.resolved"
        case .unknown: return "unknown"
        }
    }

    private enum CodingKeys: String, CodingKey {
        case type
        case title, provider
        case toolPolicy = "tool_policy"
        case content, text
        case callId = "call_id"
        case tool, args
        case approvalClass = "approval_class"
        case summary, preview, reversibility
        case expiresAt = "expires_at"
        case by, note, chunk, status, link, usage, code, message, recoverable
        case cwd, path
        case scope, `class`
        case planId = "plan_id"
        case steps, approved
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let type = try c.decode(String.self, forKey: .type)
        switch type {
        case "session.created":
            self = .sessionCreated(
                title: try c.decode(String.self, forKey: .title),
                provider: try c.decode(String.self, forKey: .provider),
                toolPolicy: try c.decode(String.self, forKey: .toolPolicy))
        case "user.message":
            self = .userMessage(content: try c.decode(String.self, forKey: .content))
        case "assistant.delta":
            self = .assistantDelta(text: try c.decode(String.self, forKey: .text))
        case "assistant.thinking":
            self = .assistantThinking(text: try c.decode(String.self, forKey: .text))
        case "assistant.message":
            self = .assistantMessage(content: try c.decode(String.self, forKey: .content))
        case "tool.requested":
            self = .toolRequested(
                callId: try c.decode(String.self, forKey: .callId),
                tool: try c.decode(String.self, forKey: .tool),
                args: try c.decode(JSONValue.self, forKey: .args),
                approvalClass: try c.decode(ApprovalClass.self, forKey: .approvalClass))
        case "tool.approval_required":
            self = .toolApprovalRequired(
                callId: try c.decode(String.self, forKey: .callId),
                summary: try c.decode(String.self, forKey: .summary),
                preview: try c.decodeIfPresent(ToolPreview.self, forKey: .preview),
                reversibility: try c.decode(Reversibility.self, forKey: .reversibility),
                expiresAt: try c.decode(String.self, forKey: .expiresAt))
        case "tool.approved":
            self = .toolApproved(
                callId: try c.decode(String.self, forKey: .callId),
                by: try c.decode(String.self, forKey: .by))
        case "tool.denied":
            self = .toolDenied(
                callId: try c.decode(String.self, forKey: .callId),
                by: try c.decode(String.self, forKey: .by),
                note: try c.decodeIfPresent(String.self, forKey: .note))
        case "tool.started":
            self = .toolStarted(
                callId: try c.decode(String.self, forKey: .callId),
                tool: try c.decodeIfPresent(String.self, forKey: .tool),
                summary: try c.decodeIfPresent(String.self, forKey: .summary),
                cwd: try c.decodeIfPresent(String.self, forKey: .cwd),
                path: try c.decodeIfPresent(String.self, forKey: .path))
        case "tool.output":
            self = .toolOutput(
                callId: try c.decode(String.self, forKey: .callId),
                chunk: try c.decode(String.self, forKey: .chunk))
        case "tool.finished":
            self = .toolFinished(
                callId: try c.decode(String.self, forKey: .callId),
                status: try c.decode(ToolStatus.self, forKey: .status),
                link: try c.decodeIfPresent(String.self, forKey: .link))
        case "agent.status":
            self = .agentStatusChanged(status: try c.decode(AgentStatus.self, forKey: .status))
        case "usage.updated":
            self = .usageUpdated(usage: try c.decode(TokenUsage.self, forKey: .usage))
        case "session.error":
            self = .sessionError(
                code: try c.decode(String.self, forKey: .code),
                message: try c.decode(String.self, forKey: .message),
                recoverable: try c.decode(Bool.self, forKey: .recoverable))
        case "trust.updated":
            self = .trustUpdated(
                tool: try c.decode(String.self, forKey: .tool),
                scope: try c.decode(String.self, forKey: .scope),
                class: try c.decode(ApprovalClass.self, forKey: .class),
                by: try c.decode(String.self, forKey: .by))
        case "plan.proposed":
            self = .planProposed(
                planId: try c.decode(String.self, forKey: .planId),
                steps: try c.decode([PlanStep].self, forKey: .steps))
        case "plan.resolved":
            self = .planResolved(
                planId: try c.decode(String.self, forKey: .planId),
                approved: try c.decode(Bool.self, forKey: .approved),
                by: try c.decode(String.self, forKey: .by))
        default:
            // Forward compatibility: tolerate unknown event types.
            self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(typeTag, forKey: .type)
        switch self {
        case .sessionCreated(let title, let provider, let toolPolicy):
            try c.encode(title, forKey: .title)
            try c.encode(provider, forKey: .provider)
            try c.encode(toolPolicy, forKey: .toolPolicy)
        case .userMessage(let content):
            try c.encode(content, forKey: .content)
        case .assistantDelta(let text):
            try c.encode(text, forKey: .text)
        case .assistantThinking(let text):
            try c.encode(text, forKey: .text)
        case .assistantMessage(let content):
            try c.encode(content, forKey: .content)
        case .toolRequested(let callId, let tool, let args, let approvalClass):
            try c.encode(callId, forKey: .callId)
            try c.encode(tool, forKey: .tool)
            try c.encode(args, forKey: .args)
            try c.encode(approvalClass, forKey: .approvalClass)
        case .toolApprovalRequired(let callId, let summary, let preview, let reversibility, let expiresAt):
            try c.encode(callId, forKey: .callId)
            try c.encode(summary, forKey: .summary)
            try c.encodeIfPresent(preview, forKey: .preview)
            try c.encode(reversibility, forKey: .reversibility)
            try c.encode(expiresAt, forKey: .expiresAt)
        case .toolApproved(let callId, let by):
            try c.encode(callId, forKey: .callId)
            try c.encode(by, forKey: .by)
        case .toolDenied(let callId, let by, let note):
            try c.encode(callId, forKey: .callId)
            try c.encode(by, forKey: .by)
            try c.encodeIfPresent(note, forKey: .note)
        case .toolStarted(let callId, let tool, let summary, let cwd, let path):
            try c.encode(callId, forKey: .callId)
            try c.encodeIfPresent(tool, forKey: .tool)
            try c.encodeIfPresent(summary, forKey: .summary)
            try c.encodeIfPresent(cwd, forKey: .cwd)
            try c.encodeIfPresent(path, forKey: .path)
        case .toolOutput(let callId, let chunk):
            try c.encode(callId, forKey: .callId)
            try c.encode(chunk, forKey: .chunk)
        case .toolFinished(let callId, let status, let link):
            try c.encode(callId, forKey: .callId)
            try c.encode(status, forKey: .status)
            try c.encodeIfPresent(link, forKey: .link)
        case .agentStatusChanged(let status):
            try c.encode(status, forKey: .status)
        case .usageUpdated(let usage):
            try c.encode(usage, forKey: .usage)
        case .sessionError(let code, let message, let recoverable):
            try c.encode(code, forKey: .code)
            try c.encode(message, forKey: .message)
            try c.encode(recoverable, forKey: .recoverable)
        case .trustUpdated(let tool, let scope, let cls, let by):
            try c.encode(tool, forKey: .tool)
            try c.encode(scope, forKey: .scope)
            try c.encode(cls, forKey: .class)
            try c.encode(by, forKey: .by)
        case .planProposed(let planId, let steps):
            try c.encode(planId, forKey: .planId)
            try c.encode(steps, forKey: .steps)
        case .planResolved(let planId, let approved, let by):
            try c.encode(planId, forKey: .planId)
            try c.encode(approved, forKey: .approved)
            try c.encode(by, forKey: .by)
        case .unknown:
            break // only the `type` tag is emitted; never round-tripped from a fixture.
        }
    }
}

/// One step in a proposed plan (mirrors `harness_proto::PlanStep`).
public struct PlanStep: Codable, Equatable, Sendable {
    public var tool: String
    public var summary: String
    public var approvalClass: ApprovalClass

    private enum CodingKeys: String, CodingKey {
        case tool, summary
        case approvalClass = "approval_class"
    }

    public init(tool: String, summary: String, approvalClass: ApprovalClass) {
        self.tool = tool
        self.summary = summary
        self.approvalClass = approvalClass
    }
}

/// One entry in a session's append-only event log. The WebSocket live stream is a
/// tail of this sequence.
public struct EventEnvelope: Codable, Equatable, Sendable {
    public var seq: Seq
    /// Session id, e.g. `"s_9f2c"`.
    public var session: String
    public var ts: Timestamp
    public var event: Event

    public init(seq: Seq, session: String, ts: Timestamp, event: Event) {
        self.seq = seq
        self.session = session
        self.ts = ts
        self.event = event
    }
}

// MARK: - Client → daemon commands (tagged by snake_case `type`)

/// Everything a client can send over the WebSocket. serde:
/// `#[serde(tag = "type", rename_all = "snake_case")]`.
public enum ClientMessage: Codable, Equatable, Sendable {
    /// Handshake (first frame).
    case hello(Hello)
    /// Subscribe to a session's event stream, replaying from `fromSeq` (0 = all).
    case subscribe(session: String, fromSeq: Seq)
    /// Stop receiving a session's events.
    case unsubscribe(session: String)
    /// Send a user message into a session, starting/continuing the agent loop.
    case sendMessage(session: String, content: String)
    /// Approve a pending tool call. `always` also records a trust grant.
    case approve(session: String, callId: String, always: Bool)
    /// Deny a pending tool call, optionally steering the agent.
    case deny(session: String, callId: String, note: String?)
    /// Cancel the in-flight turn.
    case cancelTurn(session: String)
    /// Resolve a proposed plan (batch approval).
    case resolvePlan(session: String, planId: String, approve: Bool, note: String?)
    /// Toggle auto-approve ("loop") mode for a session.
    case setAutoApprove(session: String, enabled: Bool)

    private enum CodingKeys: String, CodingKey {
        case type, session
        case fromSeq = "from_seq"
        case content
        case callId = "call_id"
        case note
        case always
        case planId = "plan_id"
        case approve
        case enabled
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let type = try c.decode(String.self, forKey: .type)
        switch type {
        case "hello":
            // Newtype variant: the `Hello` fields are flattened next to `type`.
            self = .hello(try Hello(from: decoder))
        case "subscribe":
            self = .subscribe(
                session: try c.decode(String.self, forKey: .session),
                fromSeq: try c.decode(Seq.self, forKey: .fromSeq))
        case "unsubscribe":
            self = .unsubscribe(session: try c.decode(String.self, forKey: .session))
        case "send_message":
            self = .sendMessage(
                session: try c.decode(String.self, forKey: .session),
                content: try c.decode(String.self, forKey: .content))
        case "approve":
            self = .approve(
                session: try c.decode(String.self, forKey: .session),
                callId: try c.decode(String.self, forKey: .callId),
                always: try c.decodeIfPresent(Bool.self, forKey: .always) ?? false)
        case "deny":
            self = .deny(
                session: try c.decode(String.self, forKey: .session),
                callId: try c.decode(String.self, forKey: .callId),
                note: try c.decodeIfPresent(String.self, forKey: .note))
        case "cancel_turn":
            self = .cancelTurn(session: try c.decode(String.self, forKey: .session))
        case "resolve_plan":
            self = .resolvePlan(
                session: try c.decode(String.self, forKey: .session),
                planId: try c.decode(String.self, forKey: .planId),
                approve: try c.decode(Bool.self, forKey: .approve),
                note: try c.decodeIfPresent(String.self, forKey: .note))
        case "set_auto_approve":
            self = .setAutoApprove(
                session: try c.decode(String.self, forKey: .session),
                enabled: try c.decode(Bool.self, forKey: .enabled))
        default:
            throw DecodingError.dataCorruptedError(
                forKey: .type, in: c,
                debugDescription: "Unknown ClientMessage type '\(type)'")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .hello(let hello):
            try c.encode("hello", forKey: .type)
            try hello.encode(to: encoder) // flatten Hello's fields alongside `type`.
        case .subscribe(let session, let fromSeq):
            try c.encode("subscribe", forKey: .type)
            try c.encode(session, forKey: .session)
            try c.encode(fromSeq, forKey: .fromSeq)
        case .unsubscribe(let session):
            try c.encode("unsubscribe", forKey: .type)
            try c.encode(session, forKey: .session)
        case .sendMessage(let session, let content):
            try c.encode("send_message", forKey: .type)
            try c.encode(session, forKey: .session)
            try c.encode(content, forKey: .content)
        case .approve(let session, let callId, let always):
            try c.encode("approve", forKey: .type)
            try c.encode(session, forKey: .session)
            try c.encode(callId, forKey: .callId)
            if always { try c.encode(always, forKey: .always) } // omit when false (matches serde)
        case .deny(let session, let callId, let note):
            try c.encode("deny", forKey: .type)
            try c.encode(session, forKey: .session)
            try c.encode(callId, forKey: .callId)
            try c.encodeIfPresent(note, forKey: .note)
        case .cancelTurn(let session):
            try c.encode("cancel_turn", forKey: .type)
            try c.encode(session, forKey: .session)
        case .resolvePlan(let session, let planId, let approve, let note):
            try c.encode("resolve_plan", forKey: .type)
            try c.encode(session, forKey: .session)
            try c.encode(planId, forKey: .planId)
            try c.encode(approve, forKey: .approve)
            try c.encodeIfPresent(note, forKey: .note)
        case .setAutoApprove(let session, let enabled):
            try c.encode("set_auto_approve", forKey: .type)
            try c.encode(session, forKey: .session)
            try c.encode(enabled, forKey: .enabled)
        }
    }
}

// MARK: - Daemon → client messages (tagged by snake_case `type`)

/// Everything the daemon can push over the WebSocket. serde:
/// `#[serde(tag = "type", rename_all = "snake_case")]` with an `#[serde(other)]`
/// fallback. Unknown message types decode to ``ServerMessage/unknown``.
public enum ServerMessage: Codable, Equatable, Sendable {
    /// Handshake response.
    case welcome(Welcome)
    /// A session event (replay or live). This is the bulk of the traffic.
    case event(EventEnvelope)
    /// A protocol-level error not tied to a session.
    case error(code: String, message: String)
    /// Acknowledges a command the client sent.
    case ack(ok: Bool)
    /// Forward-compat sink for unknown message types.
    case unknown

    private enum CodingKeys: String, CodingKey {
        case type, code, message, ok
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let type = try c.decode(String.self, forKey: .type)
        switch type {
        case "welcome":
            self = .welcome(try Welcome(from: decoder))
        case "event":
            self = .event(try EventEnvelope(from: decoder))
        case "error":
            self = .error(
                code: try c.decode(String.self, forKey: .code),
                message: try c.decode(String.self, forKey: .message))
        case "ack":
            self = .ack(ok: try c.decode(Bool.self, forKey: .ok))
        default:
            self = .unknown
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .welcome(let welcome):
            try c.encode("welcome", forKey: .type)
            try welcome.encode(to: encoder)
        case .event(let envelope):
            try c.encode("event", forKey: .type)
            try envelope.encode(to: encoder)
        case .error(let code, let message):
            try c.encode("error", forKey: .type)
            try c.encode(code, forKey: .code)
            try c.encode(message, forKey: .message)
        case .ack(let ok):
            try c.encode("ack", forKey: .type)
            try c.encode(ok, forKey: .ok)
        case .unknown:
            try c.encode("unknown", forKey: .type)
        }
    }
}

// MARK: - Arbitrary JSON (serde_json::Value)

/// A type-erased JSON value, mirroring `serde_json::Value`. Used for the free-form
/// `args` payload on ``Event/toolRequested(callId:tool:args:approvalClass:)``.
public enum JSONValue: Codable, Equatable, Sendable {
    case null
    case bool(Bool)
    case int(Int)
    case double(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    public init(from decoder: Decoder) throws {
        let single = try decoder.singleValueContainer()
        if single.decodeNil() {
            self = .null
        } else if let b = try? single.decode(Bool.self) {
            self = .bool(b)
        } else if let i = try? single.decode(Int.self) {
            self = .int(i)
        } else if let d = try? single.decode(Double.self) {
            self = .double(d)
        } else if let s = try? single.decode(String.self) {
            self = .string(s)
        } else if let a = try? single.decode([JSONValue].self) {
            self = .array(a)
        } else if let o = try? single.decode([String: JSONValue].self) {
            self = .object(o)
        } else {
            throw DecodingError.dataCorruptedError(
                in: single, debugDescription: "Unsupported JSON value")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var single = encoder.singleValueContainer()
        switch self {
        case .null: try single.encodeNil()
        case .bool(let b): try single.encode(b)
        case .int(let i): try single.encode(i)
        case .double(let d): try single.encode(d)
        case .string(let s): try single.encode(s)
        case .array(let a): try single.encode(a)
        case .object(let o): try single.encode(o)
        }
    }
}

// MARK: - Pairing (§8)

/// Mirror of `harness_proto::PairingPayload` — the JSON encoded in the QR that
/// `harnessd pair` renders. The app scans it, then POSTs `code` to `endpoint`'s
/// `/v1/pair/complete` to obtain a device token.
public struct PairingPayload: Codable, Equatable, Sendable {
    public let endpoint: String
    public let code: String

    public init(endpoint: String, code: String) {
        self.endpoint = endpoint
        self.code = code
    }
}
