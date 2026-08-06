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

    public init() {}

    public var body: some View {
        NavigationSplitView {
            sidebar
        } detail: {
            detail
        }
        .task { await refresh() }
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
                Text(session.status.rawValue)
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
            ToolbarItem(placement: .primaryAction) {
                Button { showingPairing = true } label: {
                    Label("Pair", systemImage: "qrcode.viewfinder")
                }
            }
            ToolbarItem(placement: .primaryAction) {
                Button { Task { await refresh() } } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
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

    // MARK: Data

    private func refresh() async {
        do {
            sessions = try await client.listSessions()
            loadError = nil
        } catch {
            loadError = error.localizedDescription
        }
    }
}

#Preview {
    ContentView()
        .environmentObject(DaemonClient(baseURL: URL(string: "http://localhost:8080")!))
}
