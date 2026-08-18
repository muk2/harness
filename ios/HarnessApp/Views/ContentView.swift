//
//  ContentView.swift
//  HarnessApp
//
//  The root two-column layout: a sidebar of sessions and a detail pane showing the
//  selected session's transcript. UI skeleton — the wiring to ``DaemonClient`` is
//  real, but presentation is intentionally minimal.
//

import SwiftUI

public struct ContentView: View {
    @EnvironmentObject private var client: DaemonClient

    @State private var sessions: [SessionSummary] = []
    @State private var selection: SessionSummary.ID?
    @State private var showingPairing = false
    @State private var loadError: String?
    @State private var creating = false

    public init() {}

    public var body: some View {
        NavigationSplitView {
            sidebar
        } detail: {
            detail
        }
        .task {
            client.ensureConnected()   // reconnect a previously-paired app on launch
            await refresh()
        }
        .sheet(isPresented: $showingPairing) {
            PairingView()
                .environmentObject(client)
        }
    }

    // MARK: Sidebar

    private var sidebar: some View {
        List(sessions, selection: $selection) { session in
            VStack(alignment: .leading, spacing: 2) {
                Text(session.title).font(.headline)
                Text(session.provider)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .tag(session.id)
        }
        .navigationTitle("Sessions")
        .overlay {
            if sessions.isEmpty {
                ContentUnavailableView("No sessions",
                                       systemImage: "bubble.left.and.bubble.right",
                                       description: Text(loadError ?? "Create one to get started."))
            }
        }
        .toolbar {
            ToolbarItem(placement: .topBarLeading) {
                HStack(spacing: 5) {
                    Circle().fill(stateColor).frame(width: 8, height: 8)
                    Text(client.state.label)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                .accessibilityLabel("Connection: \(client.state.label)")
            }
            ToolbarItem(placement: .primaryAction) {
                Button { Task { await newSession() } } label: {
                    Label("New session", systemImage: "square.and.pencil")
                }
                .disabled(creating)
            }
            ToolbarItem(placement: .primaryAction) {
                Button { Task { await refresh() } } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }
            }
            ToolbarItem(placement: .primaryAction) {
                Button { showingPairing = true } label: {
                    Label("Pair", systemImage: "qrcode.viewfinder")
                }
            }
        }
    }

    // MARK: Detail

    @ViewBuilder
    private var detail: some View {
        if let id = selection, let session = sessions.first(where: { $0.id == id }) {
            TranscriptView(sessionID: session.id)
                .environmentObject(client)
                .navigationTitle(session.title)
        } else {
            ContentUnavailableView("Select a session",
                                   systemImage: "sidebar.left")
        }
    }

    private var stateColor: Color {
        switch client.state {
        case .connected: return .green
        case .connecting, .reconnecting: return .yellow
        case .disconnected: return .gray
        case .failed: return .red
        }
    }

    // MARK: Data

    private func refresh() async {
        do {
            sessions = try await client.listSessions()
            loadError = nil
        } catch {
            loadError = error.localizedDescription
        }
    }

    /// Create a session on the daemon (default provider = `roles.main`) and open it.
    private func newSession() async {
        creating = true
        defer { creating = false }
        do {
            client.ensureConnected()
            let created = try await client.createSession(CreateSessionRequest(title: "New session"))
            await refresh()
            selection = created.id
        } catch {
            loadError = error.localizedDescription
        }
    }
}

#Preview {
    ContentView()
        .environmentObject(DaemonClient(baseURL: URL(string: "http://localhost:8080")!))
}
