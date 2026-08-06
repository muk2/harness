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
    /// The daemon endpoint. In a shipping build this comes from pairing / stored
    /// settings; the default is a placeholder Tailscale-style address for local dev.
    @StateObject private var client = DaemonClient(
        baseURL: URL(string: "http://100.113.110.34:8080")!
    )

    var body: some Scene {
        WindowGroup {
            ContentView()
                .environmentObject(client)
        }
    }
}
