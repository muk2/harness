//
//  PairingView.swift
//  HarnessApp
//
//  Pairing / onboarding (§8): scan the QR that `harnessd pair` prints (the fast path),
//  or type the endpoint + optional device token by hand. Both paths reconfigure the
//  shared ``DaemonClient`` and persist the endpoint so it survives relaunch.
//
//  Over the wire the app reaches the daemon on the owner's Tailscale network, so the
//  endpoint is typically a `100.x.y.z` address or MagicDNS name.
//

import SwiftUI

public struct PairingView: View {
    @EnvironmentObject private var client: DaemonClient
    @Environment(\.dismiss) private var dismiss

    @State private var showScanner = false
    @State private var status: String?
    @State private var statusIsError = false
    @State private var endpoint = ""
    @State private var deviceToken = ""

    public init() {}

    public var body: some View {
        NavigationStack {
            Form {
                Section("Scan to pair") {
                    Button {
                        status = nil
                        showScanner = true
                    } label: {
                        Label("Scan pairing QR", systemImage: "qrcode.viewfinder")
                    }
                    Text("Run `harnessd pair` on your server and point the camera at the QR it prints.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }

                if let status {
                    Section {
                        Text(status).foregroundStyle(statusIsError ? .red : .green)
                    }
                }

                Section("Manual endpoint") {
                    TextField("http://100.113.110.34:8787", text: $endpoint)
                        .textContentType(.URL)
                        .autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        .keyboardType(.URL)
                        #endif
                    SecureField("Device token (optional)", text: $deviceToken)
                    Button("Connect", action: connectManually)
                        .disabled(URL(string: endpoint) == nil)
                }
            }
            .navigationTitle("Pair device")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") { dismiss() }
                }
            }
            #if canImport(UIKit)
            .sheet(isPresented: $showScanner) {
                NavigationStack {
                    QRScannerView(onScan: handleScan) { message in
                        showScanner = false
                        status = message
                        statusIsError = true
                    }
                    .ignoresSafeArea()
                    .navigationTitle("Scan QR")
                    #if os(iOS)
                    .navigationBarTitleDisplayMode(.inline)
                    #endif
                    .toolbar {
                        ToolbarItem(placement: .cancellationAction) {
                            Button("Cancel") { showScanner = false }
                        }
                    }
                }
            }
            #endif
        }
    }

    /// Decode the scanned QR as a ``PairingPayload`` and complete pairing.
    private func handleScan(_ raw: String) {
        showScanner = false
        guard let data = raw.data(using: .utf8),
              let payload = try? JSONDecoder().decode(PairingPayload.self, from: data),
              let url = URL(string: payload.endpoint) else {
            status = "That QR isn't a HarnessApp pairing code."
            statusIsError = true
            return
        }
        Task {
            do {
                _ = try await client.pair(endpoint: url, code: payload.code)
                status = "Paired with \(url.host ?? payload.endpoint)."
                statusIsError = false
                try? await Task.sleep(nanoseconds: 700_000_000)
                dismiss()
            } catch {
                status = "Pairing failed: \(error.localizedDescription)"
                statusIsError = true
            }
        }
    }

    /// Manual path: point at the endpoint (require_pairing = false connects with no token).
    private func connectManually() {
        guard let url = URL(string: endpoint) else { return }
        client.configure(endpoint: url, deviceToken: deviceToken)
        dismiss()
    }
}

#Preview {
    PairingView()
        .environmentObject(DaemonClient(baseURL: URL(string: "http://localhost:8787")!))
}
