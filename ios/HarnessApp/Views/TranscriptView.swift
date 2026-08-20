//
//  TranscriptView.swift
//  HarnessApp
//
//  Renders a session's rolling transcript: user turns, streaming assistant text and
//  thinking, tool activity, inline approval cards, and errors. Bound to the
//  ``DaemonClient``'s published ``TranscriptLine`` projection of the event log.
//

import SwiftUI

public struct TranscriptView: View {
    @EnvironmentObject private var client: DaemonClient

    /// The session whose stream this view subscribes to.
    let sessionID: String

    @State private var composeText = ""

    public init(sessionID: String) {
        self.sessionID = sessionID
    }

    public var body: some View {
        VStack(spacing: 0) {
            transcriptScroll
            if client.agentStatus == .running {
                workingIndicator
            }
            Divider()
            composer
        }
        .onAppear {
            // Reset to this session's transcript, then replay + tail live. (Resetting
            // avoids duplicate ids across re-entries that would stall live rendering.)
            client.openSession(sessionID)
        }
        .onDisappear {
            client.send(.unsubscribe(session: sessionID))
        }
    }

    // MARK: Transcript

    private var transcriptScroll: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    ForEach(client.transcript) { line in
                        row(for: line)
                            .id(line.id)
                    }
                }
                .padding()
            }
            .onChange(of: client.transcript.count) { _, _ in
                if let last = client.transcript.last {
                    withAnimation { proxy.scrollTo(last.id, anchor: .bottom) }
                }
            }
        }
    }

    @ViewBuilder
    private func row(for line: TranscriptLine) -> some View {
        switch line.kind {
        case .user:
            bubble(line.text, role: "You", tint: .blue, align: .trailing)
        case .assistant:
            bubble(line.text, role: "Assistant", tint: .primary, align: .leading)
        case .thinking:
            DisclosureGroup("Thinking") {
                Text(line.text)
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
        case .tool:
            Label(line.text, systemImage: "wrench.and.screwdriver")
                .font(.callout)
                .foregroundStyle(.secondary)
        case .approval(let request):
            ApprovalCard(request: request) { decision in
                switch decision {
                case .approve:
                    client.approve(session: sessionID, callId: request.callId)
                case .deny(let note):
                    client.deny(session: sessionID, callId: request.callId, note: note)
                }
            }
        case .error:
            Label(line.text, systemImage: "exclamationmark.triangle.fill")
                .font(.callout)
                .foregroundStyle(.red)
        }
    }

    private func bubble(_ text: String, role: String, tint: Color,
                        align: HorizontalAlignment) -> some View {
        VStack(alignment: align, spacing: 4) {
            Text(role).font(.caption).foregroundStyle(.secondary)
            MessageContent(text: text)
                .padding(10)
                .background(tint.opacity(0.1), in: RoundedRectangle(cornerRadius: 12))
        }
        .frame(maxWidth: .infinity, alignment: align == .trailing ? .trailing : .leading)
    }

    /// A subtle "the agent is working" strip shown while a turn is running.
    private var workingIndicator: some View {
        HStack(spacing: 8) {
            ProgressView().controlSize(.small)
            Text("Working…")
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer()
        }
        .padding(.horizontal)
        .padding(.vertical, 6)
        .transition(.opacity)
    }

    // MARK: Composer

    private var composer: some View {
        HStack(spacing: 8) {
            TextField("Message", text: $composeText, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(1...5)
            Button {
                let content = composeText.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !content.isEmpty else { return }
                client.send(.sendMessage(session: sessionID, content: content))
                composeText = ""
            } label: {
                Image(systemName: "arrow.up.circle.fill").font(.title2)
            }
            .disabled(composeText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .padding()
    }
}

#Preview {
    TranscriptView(sessionID: "s_9f2c")
        .environmentObject(DaemonClient(baseURL: URL(string: "http://localhost:8080")!))
}
