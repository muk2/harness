//
//  ApprovalCard.swift
//  HarnessApp
//
//  The confirmation card from design doc §7.4: a plain-language action statement, a
//  reversibility badge, an optional structured preview (diff / shell / text — never
//  raw JSON args), and Approve / Deny controls. Irreversible actions get a stronger
//  visual treatment and no "always allow" affordance.
//

import SwiftUI

/// The user's decision on an approval prompt.
public enum ApprovalDecision: Equatable, Sendable {
    case approve
    case deny(note: String?)
}

public struct ApprovalCard: View {
    let request: ApprovalRequest
    let onDecision: (ApprovalDecision) -> Void

    @State private var denyNote = ""
    @State private var showingDenyField = false

    public init(request: ApprovalRequest,
                onDecision: @escaping (ApprovalDecision) -> Void) {
        self.request = request
        self.onDecision = onDecision
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            header
            if let preview = request.preview {
                previewView(preview)
            }
            controls
        }
        .padding()
        .background(.thickMaterial, in: RoundedRectangle(cornerRadius: 16))
        .overlay(
            RoundedRectangle(cornerRadius: 16)
                .strokeBorder(badgeTint.opacity(0.5), lineWidth: 1)
        )
    }

    // MARK: Header

    private var header: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label("Approval needed", systemImage: "hand.raised.fill")
                    .font(.subheadline.weight(.semibold))
                Spacer()
                reversibilityBadge
            }
            Text(request.summary)
                .font(.headline)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var reversibilityBadge: some View {
        Text(badgeLabel)
            .font(.caption.weight(.bold))
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(badgeTint.opacity(0.2), in: Capsule())
            .foregroundStyle(badgeTint)
    }

    private var badgeLabel: String {
        switch request.reversibility {
        case .reversible: return "Reversible"
        case .hardToReverse: return "Hard to reverse"
        case .irreversible: return "Irreversible"
        }
    }

    private var badgeTint: Color {
        switch request.reversibility {
        case .reversible: return .green
        case .hardToReverse: return .orange
        case .irreversible: return .red
        }
    }

    // MARK: Preview

    @ViewBuilder
    private func previewView(_ preview: ToolPreview) -> some View {
        switch preview {
        case .diff(let patch):
            labeledMonospace("Diff", patch)
        case .shell(let command, let cwd):
            VStack(alignment: .leading, spacing: 4) {
                labeledMonospace("Command", command)
                Text(cwd).font(.caption).foregroundStyle(.secondary)
            }
        case .text(let body):
            labeledMonospace("Message", body)
        }
    }

    private func labeledMonospace(_ label: String, _ body: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            ScrollView(.horizontal) {
                Text(body)
                    .font(.system(.footnote, design: .monospaced))
                    .textSelection(.enabled)
            }
            .frame(maxHeight: 180)
            .padding(8)
            .background(.quaternary, in: RoundedRectangle(cornerRadius: 8))
        }
    }

    // MARK: Controls

    private var controls: some View {
        VStack(spacing: 8) {
            if showingDenyField {
                TextField("Steering note (optional)", text: $denyNote)
                    .textFieldStyle(.roundedBorder)
            }
            HStack {
                Button(role: .destructive) {
                    if showingDenyField {
                        let note = denyNote.trimmingCharacters(in: .whitespacesAndNewlines)
                        onDecision(.deny(note: note.isEmpty ? nil : note))
                    } else {
                        showingDenyField = true
                    }
                } label: {
                    Text(showingDenyField ? "Confirm deny" : "Deny")
                        .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)

                Button {
                    onDecision(.approve)
                } label: {
                    Text("Approve").frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
            }
        }
    }
}

#Preview {
    ApprovalCard(
        request: ApprovalRequest(
            callId: "call_17",
            summary: "Create pull request fix/timeout-retry → main on muk/harness",
            preview: .diff(patch: "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n"),
            reversibility: .reversible,
            expiresAt: "2026-08-06T14:07:16Z")
    ) { _ in }
    .padding()
}
