//! Delegated CLI backends (design doc §3.2 family B) — the subscription path.
//!
//! Instead of calling an API with a key, these spawn the vendor's **official CLI** as a
//! subprocess on the user's own machine and adapt its output into our neutral
//! [`ProviderEvent`] stream. Auth is entirely the CLI's: the user runs `claude` /
//! `codex` and logs in once (their Claude/ChatGPT subscription), and the harness simply
//! orchestrates the tool they already run. **We never see or store the token** — that is
//! the whole point of this route (see the policy note in the design doc §3.2).
//!
//! This is the "delegated" integration: the CLI brings its own agent loop and tools, so
//! we treat it as a task-completion endpoint and surface its text. (Bridging the CLI's
//! own permission prompts into our approval gate is the deeper half of this work and is
//! tracked separately; here the CLI runs under the user's account as they'd run it by
//! hand.)

use super::{
    CompletionRequest, Provider, ProviderCaps, ProviderEvent, ProviderId, Role, StopReason,
};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use harness_proto::TokenUsage;
use serde_json::Value;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

/// Which vendor CLI we're driving (shapes the argv + output parsing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliKind {
    /// Anthropic's Claude Code CLI (`claude`), stream-json output.
    ClaudeCode,
    /// OpenAI's Codex CLI (`codex`), text output.
    Codex,
}

pub struct CliProvider {
    id: ProviderId,
    model: String,
    command: String,
    kind: CliKind,
    extra_args: Vec<String>,
}

impl CliProvider {
    pub fn new(
        id: ProviderId,
        model: String,
        command: String,
        kind: CliKind,
        extra_args: Vec<String>,
    ) -> Self {
        CliProvider {
            id,
            model,
            command,
            kind,
            extra_args,
        }
    }

    /// The default binary name for a kind (`claude` / `codex`).
    pub fn default_command(kind: CliKind) -> &'static str {
        match kind {
            CliKind::ClaudeCode => "claude",
            CliKind::Codex => "codex",
        }
    }
}

/// Whether `command` resolves on the current `PATH` (used by `doctor` to tell the user a
/// delegated CLI is missing before a turn fails).
pub fn is_on_path(command: &str) -> bool {
    if std::path::Path::new(command).is_absolute() {
        return std::path::Path::new(command).is_file();
    }
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(command).is_file())
}

impl CliProvider {
    /// Build the argv (excluding the program) for a given prompt. A non-empty `model`
    /// is passed through with `--model`. When `autonomous` (the session's auto-approve
    /// mode), a flag is added so the CLI runs its own tools without an interactive
    /// permission prompt — which our non-interactive invocation can't answer.
    fn args(&self, prompt: &str, autonomous: bool) -> Vec<String> {
        let mut v = match self.kind {
            CliKind::ClaudeCode => vec![
                "-p".into(),
                prompt.into(),
                "--output-format".into(),
                "stream-json".into(),
                "--verbose".into(),
            ],
            CliKind::Codex => vec!["exec".into(), prompt.into()],
        };
        if !self.model.is_empty() {
            v.push("--model".into());
            v.push(self.model.clone());
        }
        if autonomous {
            match self.kind {
                CliKind::ClaudeCode => v.push("--dangerously-skip-permissions".into()),
                CliKind::Codex => v.push("--dangerously-bypass-approvals-and-sandbox".into()),
            }
        }
        v.extend(self.extra_args.iter().cloned());
        v
    }
}

/// Flatten the neutral conversation into a single prompt for a stateless CLI invocation.
/// The system prompt is a preamble; prior turns are context; the final user turn is the
/// ask. (Per-turn session resumption via the CLIs' own `--resume` is a future refinement.)
fn build_prompt(req: &CompletionRequest) -> String {
    let mut s = String::new();
    if let Some(sys) = &req.system {
        s.push_str(sys);
        s.push_str("\n\n");
    }
    for m in &req.messages {
        let tag = match m.role {
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::Tool => "Tool",
        };
        s.push_str(tag);
        s.push_str(": ");
        s.push_str(&m.content);
        s.push('\n');
    }
    s
}

#[async_trait]
impl Provider for CliProvider {
    fn id(&self) -> ProviderId {
        self.id.clone()
    }

    fn capabilities(&self) -> ProviderCaps {
        // The CLI runs its own tools; we don't offer it our tool catalog. Streaming is
        // best-effort (line-buffered).
        ProviderCaps {
            tools: false,
            vision: false,
            streaming: true,
            max_context: 200_000,
        }
    }

    async fn complete(
        &self,
        req: CompletionRequest,
    ) -> Result<BoxStream<'static, Result<ProviderEvent>>> {
        let prompt = build_prompt(&req);
        let mut child = tokio::process::Command::new(&self.command)
            .args(self.args(&prompt, req.autonomous))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                CoreError::Provider(format!(
                    "failed to spawn `{}`: {e}. Is it installed and on PATH, and have you \
                     logged in (`{} login` / `{} setup-token`)?",
                    self.command, self.command, self.command
                ))
            })?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::Provider("no stdout from CLI".into()))?;
        let stderr = child.stderr.take();
        let kind = self.kind;

        let (tx, rx) = mpsc::channel::<Result<ProviderEvent>>(64);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut parser = CliParser::new(kind);
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) => {
                        for evt in parser.parse_line(&line) {
                            if tx.send(Ok(evt)).await.is_err() {
                                let _ = child.start_kill();
                                return;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = tx
                            .send(Err(CoreError::Provider(format!("cli read: {e}"))))
                            .await;
                        break;
                    }
                }
            }

            // Report a hard failure (non-zero exit with no output) with stderr context.
            if let Ok(status) = child.wait().await {
                if !status.success() && !parser.saw_text {
                    let mut msg = format!("`{kind:?}` CLI exited with {status}");
                    if let Some(se) = stderr {
                        let mut buf = String::new();
                        let mut r = BufReader::new(se);
                        let _ = r.read_line(&mut buf).await;
                        if !buf.trim().is_empty() {
                            msg.push_str(": ");
                            msg.push_str(buf.trim());
                        }
                    }
                    let _ = tx.send(Err(CoreError::Provider(msg))).await;
                }
            }

            if !parser.stopped {
                let _ = tx.send(Ok(ProviderEvent::Stop(StopReason::EndTurn))).await;
            }
        });

        Ok(ReceiverStream::new(rx).boxed())
    }
}

/// Human-readable summary + optional target path for a Claude Code tool call, derived
/// from its name + input. Lets the client render "$ <cmd>" or "edit <file>".
fn claude_tool_summary(name: &str, input: &Value) -> (String, Option<String>) {
    let s = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_string);
    match name {
        "Bash" => (s("command").unwrap_or_default(), None),
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let p = s("file_path");
            (p.clone().unwrap_or_else(|| name.to_string()), p)
        }
        "Glob" | "Grep" => (s("pattern").unwrap_or_else(|| name.to_string()), s("path")),
        _ => (name.to_string(), None),
    }
}

/// Flatten a `tool_result` content (string, or an array of text blocks) into text.
fn claude_result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Cap tool output so a single event doesn't carry a whole file / huge log.
fn truncate(mut s: String, max: usize) -> String {
    if s.len() > max {
        s.truncate(max);
        s.push_str("\n… (truncated)");
    }
    s
}

/// Stateful parser over a CLI's stdout lines.
struct CliParser {
    kind: CliKind,
    saw_text: bool,
    stopped: bool,
    /// Working directory reported by Claude Code's `system/init`, attached to activity.
    cwd: Option<String>,
}

impl CliParser {
    fn new(kind: CliKind) -> Self {
        CliParser {
            kind,
            saw_text: false,
            stopped: false,
            cwd: None,
        }
    }

    fn parse_line(&mut self, line: &str) -> Vec<ProviderEvent> {
        match self.kind {
            CliKind::ClaudeCode => self.parse_claude(line),
            CliKind::Codex => self.parse_text(line),
        }
    }

    /// Claude Code `--output-format stream-json`: one JSON object per line.
    fn parse_claude(&mut self, line: &str) -> Vec<ProviderEvent> {
        let line = line.trim();
        if line.is_empty() {
            return vec![];
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return vec![];
        };
        let mut out = Vec::new();
        match v.get("type").and_then(Value::as_str) {
            // `system`/`init` carries the working directory the CLI is operating in.
            Some("system") => {
                if let Some(c) = v.get("cwd").and_then(Value::as_str) {
                    self.cwd = Some(c.to_string());
                }
            }
            Some("assistant") => {
                if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                    for b in blocks {
                        match b.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(t) = b.get("text").and_then(Value::as_str) {
                                    self.saw_text = true;
                                    out.push(ProviderEvent::TextDelta(t.to_string()));
                                }
                            }
                            // A tool the CLI is about to run itself — surface what/where.
                            Some("tool_use") => {
                                let id = b
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_string();
                                let name = b
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_string();
                                let null = Value::Null;
                                let (summary, path) =
                                    claude_tool_summary(&name, b.get("input").unwrap_or(&null));
                                out.push(ProviderEvent::ToolActivityStart {
                                    id,
                                    tool: name,
                                    summary,
                                    cwd: self.cwd.clone(),
                                    path,
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
            // `user` messages carry the `tool_result` for a prior `tool_use`.
            Some("user") => {
                if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                    for b in blocks {
                        if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                            let id = b
                                .get("tool_use_id")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_string();
                            let null = Value::Null;
                            let output = claude_result_text(b.get("content").unwrap_or(&null));
                            let ok = !b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            out.push(ProviderEvent::ToolActivityEnd {
                                id,
                                output: truncate(output, 4000),
                                ok,
                            });
                        }
                    }
                }
            }
            Some("result") => {
                // Fallback: if we never saw an assistant text block, use the result text.
                if !self.saw_text {
                    if let Some(t) = v.get("result").and_then(Value::as_str) {
                        out.push(ProviderEvent::TextDelta(t.to_string()));
                        self.saw_text = true;
                    }
                }
                if let Some(u) = v.get("usage") {
                    out.push(ProviderEvent::Usage(TokenUsage {
                        input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
                        output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
                        est_cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
                    }));
                }
                out.push(ProviderEvent::Stop(StopReason::EndTurn));
                self.stopped = true;
            }
            _ => {} // system/init/tool events: ignored in this delegated view.
        }
        out
    }

    /// Codex / generic: stream stdout lines as text.
    fn parse_text(&mut self, line: &str) -> Vec<ProviderEvent> {
        if line.is_empty() {
            return vec![];
        }
        self.saw_text = true;
        vec![ProviderEvent::TextDelta(format!("{line}\n"))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Message;

    #[test]
    fn claude_stream_json_maps_to_text_and_stop() {
        let mut p = CliParser::new(CliKind::ClaudeCode);
        let a = p.parse_line(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hi there"}]}}"#,
        );
        assert!(matches!(&a[0], ProviderEvent::TextDelta(t) if t == "Hi there"));
        let r = p.parse_line(
            r#"{"type":"result","subtype":"success","result":"Hi there","usage":{"input_tokens":3,"output_tokens":2}}"#,
        );
        assert!(r
            .iter()
            .any(|e| matches!(e, ProviderEvent::Usage(u) if u.input_tokens == 3)));
        assert!(r
            .iter()
            .any(|e| matches!(e, ProviderEvent::Stop(StopReason::EndTurn))));
        assert!(p.stopped);
    }

    #[test]
    fn claude_result_fallback_when_no_assistant_block() {
        let mut p = CliParser::new(CliKind::ClaudeCode);
        let r = p.parse_line(r#"{"type":"result","result":"final only"}"#);
        assert!(matches!(&r[0], ProviderEvent::TextDelta(t) if t == "final only"));
    }

    #[test]
    fn claude_ignores_system_and_bad_lines() {
        let mut p = CliParser::new(CliKind::ClaudeCode);
        assert!(p
            .parse_line(r#"{"type":"system","subtype":"init"}"#)
            .is_empty());
        assert!(p.parse_line("not json").is_empty());
    }

    #[test]
    fn claude_surfaces_tool_activity_with_cwd() {
        let mut p = CliParser::new(CliKind::ClaudeCode);
        p.parse_line(r#"{"type":"system","subtype":"init","cwd":"/repo"}"#);
        let start = p.parse_line(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls -la"}}]}}"#,
        );
        assert!(matches!(&start[0],
            ProviderEvent::ToolActivityStart { tool, summary, cwd, .. }
            if tool == "Bash" && summary == "ls -la" && cwd.as_deref() == Some("/repo")));
        let end = p.parse_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"a\nb"}]}}"#,
        );
        assert!(matches!(&end[0],
            ProviderEvent::ToolActivityEnd { id, output, ok }
            if id == "t1" && output == "a\nb" && *ok));
    }

    #[test]
    fn claude_tool_result_error_and_block_content() {
        let mut p = CliParser::new(CliKind::ClaudeCode);
        let end = p.parse_line(
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t2","content":[{"type":"text","text":"boom"}],"is_error":true}]}}"#,
        );
        assert!(matches!(&end[0],
            ProviderEvent::ToolActivityEnd { output, ok, .. } if output == "boom" && !*ok));
    }

    #[test]
    fn claude_file_tool_summary_is_path() {
        let (s, path) =
            claude_tool_summary("Edit", &serde_json::json!({"file_path":"/repo/ws.rs"}));
        assert_eq!(s, "/repo/ws.rs");
        assert_eq!(path.as_deref(), Some("/repo/ws.rs"));
    }

    #[test]
    fn codex_streams_text_lines() {
        let mut p = CliParser::new(CliKind::Codex);
        let out = p.parse_line("hello from codex");
        assert!(matches!(&out[0], ProviderEvent::TextDelta(t) if t == "hello from codex\n"));
        assert!(p.parse_line("").is_empty());
    }

    #[test]
    fn autonomous_adds_skip_permissions_for_claude() {
        let p = CliProvider::new(
            "x".into(),
            "sonnet".into(),
            "claude".into(),
            CliKind::ClaudeCode,
            vec![],
        );
        let plain = p.args("hi", false);
        assert!(!plain.iter().any(|a| a == "--dangerously-skip-permissions"));
        let auto = p.args("hi", true);
        assert!(auto.iter().any(|a| a == "--dangerously-skip-permissions"));
        assert!(auto.iter().any(|a| a == "--model") && auto.iter().any(|a| a == "sonnet"));
    }

    #[test]
    fn build_prompt_flattens_conversation() {
        let mut req = CompletionRequest::chat("m", vec![Message::user("hi")]);
        req.system = Some("be nice".into());
        let p = build_prompt(&req);
        assert!(p.contains("be nice"));
        assert!(p.contains("User: hi"));
    }
}
