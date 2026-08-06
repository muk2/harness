//
//  PairingView.swift
//  HarnessApp
//
//  Pairing / onboarding (§8): scan a QR code the daemon prints, or type the endpoint
//  and device token by hand. The QR path is a placeholder here — the manual entry
//  path is fully wired to ``DaemonClient/connect(deviceToken:)``.
//
//  Over the wire the app reaches the daemon on the owner's Tailscale network, so the
//  endpoint is typically a `100.x.y.z` address or MagicDNS name.
//

import SwiftUI

public struct PairingView: View {
    @EnvironmentObject private var client: DaemonClient
    @Environment(\.dismiss) private var dismiss

    @State private var endpoint = ""
    @State private var deviceToken = ""

    public init() {}

    public var body: some View {
        NavigationStack {
            Form {
                Section("Scan to pair") {
                    qrPlaceholder
                }
                Section("Manual endpoint") {
                    TextField("http://100.113.110.34:8080", text: $endpoint)
                        .textContentType(.URL)
                        .autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        .keyboardType(.URL)
                        #endif
                    SecureField("Device token", text: $deviceToken)
                }
                Section {
                    Button("Connect", action: connect)
                        .disabled(URL(string: endpoint) == nil)
                }
            }
            .navigationTitle("Pair device")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Close") { dismiss() }
                }
            }
        }
    }

    private var qrPlaceholder: some View {
        VStack(spacing: 8) {
            // TODO: replace with a live camera QR scanner (AVFoundation /
            // DataScannerViewController) that decodes an endpoint+token payload.
            RoundedRectangle(cornerRadius: 12)
                .fill(.quaternary)
                .aspectRatio(1, contentMode: .fit)
                .overlay {
                    Image(systemName: "qrcode.viewfinder")
                        .font(.system(size: 64))
                        .foregroundStyle(.secondary)
                }
            Text("Point at the QR code shown by `harnessd pair`.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }

    private func connect() {
        guard URL(string: endpoint) != nil else { return }
        // Reconfiguring the base URL requires a fresh client in a real app; here we
        // reconnect the existing client with the supplied token.
        let token = deviceToken.trimmingCharacters(in: .whitespacesAndNewlines)
        client.connect(deviceToken: token.isEmpty ? nil : token)
        dismiss()
    }
}

#Preview {
    PairingView()
        .environmentObject(DaemonClient(baseURL: URL(string: "http://localhost:8080")!))
}
