//
//  MessageContent.swift
//  HarnessApp
//
//  Renders a message body with light markdown: inline formatting (bold/italic/links/
//  inline code) via SwiftUI's AttributedString(markdown:), and fenced ``` code blocks
//  as monospaced, horizontally-scrollable, copyable panels. Kept dependency-free — no
//  full CommonMark engine, just the pieces a chat transcript actually needs.
//

import SwiftUI

/// One parsed segment of a message: prose or a fenced code block.
enum MessageBlock: Equatable {
    case prose(String)
    case code(language: String?, code: String)

    /// Split text into prose / fenced-code segments on ``` fences.
    static func parse(_ text: String) -> [MessageBlock] {
        var blocks: [MessageBlock] = []
        var prose: [String] = []
        func flushProse() {
            let joined = prose.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
            if !joined.isEmpty { blocks.append(.prose(joined)) }
            prose.removeAll()
        }
        let lines = text.components(separatedBy: "\n")
        var i = 0
        while i < lines.count {
            if lines[i].hasPrefix("```") {
                flushProse()
                let lang = String(lines[i].dropFirst(3)).trimmingCharacters(in: .whitespaces)
                var code: [String] = []
                i += 1
                while i < lines.count && !lines[i].hasPrefix("```") {
                    code.append(lines[i]); i += 1
                }
                blocks.append(.code(language: lang.isEmpty ? nil : lang,
                                    code: code.joined(separator: "\n")))
                i += 1  // consume the closing fence (if present)
            } else {
                prose.append(lines[i]); i += 1
            }
        }
        flushProse()
        return blocks.isEmpty ? [.prose(text)] : blocks
    }
}

struct MessageContent: View {
    let text: String

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(Array(MessageBlock.parse(text).enumerated()), id: \.offset) { _, block in
                switch block {
                case .prose(let s):
                    Text(Self.attributed(s))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                case .code(let language, let code):
                    codeBlock(language: language, code: code)
                }
            }
        }
    }

    /// Inline markdown only, preserving newlines/whitespace (prose paragraphs).
    private static func attributed(_ s: String) -> AttributedString {
        let opts = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace)
        return (try? AttributedString(markdown: s, options: opts)) ?? AttributedString(s)
    }

    @ViewBuilder
    private func codeBlock(language: String?, code: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                if let language {
                    Text(language)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                #if canImport(UIKit)
                Button {
                    UIPasteboard.general.string = code
                } label: {
                    Image(systemName: "doc.on.doc").font(.caption2)
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .accessibilityLabel("Copy code")
                #endif
            }
            ScrollView(.horizontal, showsIndicators: false) {
                Text(code)
                    .font(.system(.footnote, design: .monospaced))
                    .textSelection(.enabled)
            }
        }
        .padding(8)
        .background(codeBackground, in: RoundedRectangle(cornerRadius: 8))
    }

    private var codeBackground: Color {
        #if canImport(UIKit)
        return Color(.secondarySystemBackground)
        #else
        return Color.gray.opacity(0.15)
        #endif
    }
}
