//
//  ContentView.swift
//  HarnessApp
//
//  The root two-column layout: a sidebar of sessions and a detail pane showing the
//  selected session's transcript. Sessions can be created, renamed, deleted, and the
//  list refreshes (pull-to-refresh, button, and after every mutation) with feedback.
//

import SwiftUI

public struct ContentView: View {
    @EnvironmentObject private var client: DaemonClient

    @State private var sessions: [SessionSummary] = []
    @State private var selection: SessionSummary.ID?
    @State private var showingPairing = false
    @State private var loadError: String?
    @State private var creating = false
    @State private var refreshing = false
    @State private var renaming: SessionSummary?
    @State private var renameText = ""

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
            PairingView().environmentObject(client)
        }
        .alert("Rename session", isPresented: renamingBinding) {
            TextField("Title", text: $renameText)
            Button("Cancel", role: .cancel) { renaming = nil }
            Button("Save") { Task { await commitRename() } }
        }
    }

    // MARK: Sidebar

    private var sidebar: some View {
        List(selection: $selection) {
            ForEach(sessions) { session in
                row(session)
                    .tag(session.id)
                    .swipeActions(edge: .trailing, allowsFullSwipe: true) {
                        Button(role: .destructive) {
                            Task { await deleteSession(session) }
                        } label: { Label("Delete", systemImage: "trash") }
                        Button { startRename(session) } label: {
                            Label("Rename", systemImage: "pencil")
                        }
                        .tint(.blue)
                    }
                    .contextMenu {
                        Button { startRename(session) } label: { Label("Rename", systemImage: "pencil") }
                        Button(role: .destructive) { Task { await deleteSession(session) } } label: {
                            Label("Delete", systemImage: "trash")
                        }
                    }
            }
        }
        .refreshable { await refresh() }
        .navigationTitle("Sessions")
        .overlay {
            if sessions.isEmpty {
                ContentUnavailableView("No sessions",
                                       systemImage: "bubble.left.and.bubble.right",
                                       description: Text(loadError ?? "Tap ＋ to start one."))
            }
        }
        .toolbar {
            ToolbarItem(placement: .topBarLeading) {
                HStack(spacing: 5) {
                    Circle().fill(stateColor).frame(width: 8, height: 8)
                    Text(client.state.label).font(.caption).foregroundStyle(.secondary)
                }
                .accessibilityLabel("Connection: \(client.state.label)")
            }
            ToolbarItem(placement: .primaryAction) {
                Button { Task { await newSession() } } label: {
                    if creating { ProgressView() } else { Label("New session", systemImage: "square.and.pencil") }
                }
                .disabled(creating)
            }
            ToolbarItem(placement: .primaryAction) {
                Button { Task { await refresh() } } label: {
                    if refreshing { ProgressView() } else { Label("Refresh", systemImage: "arrow.clockwise") }
                }
                .disabled(refreshing)
            }
            ToolbarItem(placement: .primaryAction) {
                Button { showingPairing = true } label: { Label("Pair", systemImage: "qrcode.viewfinder") }
            }
        }
    }

    private func row(_ session: SessionSummary) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(session.title).font(.headline)
            Text(session.provider).font(.caption).foregroundStyle(.secondary)
        }
        .padding(.vertical, 2)
    }

    // MARK: Detail

    @ViewBuilder
    private var detail: some View {
        if let id = selection, let session = sessions.first(where: { $0.id == id }) {
            TranscriptView(sessionID: session.id)
                .environmentObject(client)
                .navigationTitle(session.title)
        } else {
            ContentUnavailableView("Select a session", systemImage: "sidebar.left")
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

    private var renamingBinding: Binding<Bool> {
        Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })
    }

    // MARK: Data

    private func refresh() async {
        refreshing = true
        defer { refreshing = false }
        do {
            let latest = try await client.listSessions()
            withAnimation { sessions = latest }
            loadError = nil
        } catch {
            loadError = error.localizedDescription
        }
    }

    /// Create a session (default provider = `roles.main`), refresh, and open it.
    private func newSession() async {
        creating = true
        defer { creating = false }
        do {
            client.ensureConnected()
            let id = try await client.createSession(CreateSessionRequest(title: "New session"))
            await refresh()
            withAnimation { selection = id }
        } catch {
            loadError = error.localizedDescription
        }
    }

    private func startRename(_ session: SessionSummary) {
        renameText = session.title
        renaming = session
    }

    private func commitRename() async {
        guard let session = renaming else { return }
        let title = renameText.trimmingCharacters(in: .whitespacesAndNewlines)
        renaming = nil
        guard !title.isEmpty, title != session.title else { return }
        do {
            try await client.renameSession(session.id, title: title)
            await refresh()
        } catch {
            loadError = error.localizedDescription
        }
    }

    private func deleteSession(_ session: SessionSummary) async {
        do {
            try await client.deleteSession(session.id)
            if selection == session.id { selection = nil }
            await refresh()
        } catch {
            loadError = error.localizedDescription
        }
    }
}

#Preview {
    ContentView()
        .environmentObject(DaemonClient(baseURL: URL(string: "http://localhost:8080")!))
}
