//
//  HarnessApp.swift
//  HarnessApp
//
//  Application entry point. Owns the single ``DaemonClient`` and injects it into the
//  view hierarchy as an environment object.
//

import SwiftUI

@main
struct HarnessApp: App {
    /// The daemon endpoint. A previously-paired endpoint (persisted) wins; this default
    /// is only the first-run placeholder (Tailscale-style address, daemon's 8787 port).
    @StateObject private var client = DaemonClient(
        baseURL: URL(string: "http://100.113.110.34:8787")!
    )

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environmentObject(client)
        }
    }
}
