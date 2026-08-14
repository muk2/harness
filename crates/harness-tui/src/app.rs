//! TUI application state and the pure update logic (event → state).
//!
//! Rendering lives in [`crate::ui`]; this module holds the model and the reducer so the
//! interesting logic is testable without a terminal.

use crate::client::{ProviderRow, SessionRow};
use harness_proto::{ClientMessage, Event, ServerMessage};

/// Which top-level screen the TUI is showing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Screen {
    Chat,
    Providers,
}

/// Sub-mode within the Providers screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProviderMode {
    /// Browsing configured providers.
    List,
    /// Picking a provider template to add.
    AddMenu,
    /// Typing/pasting an API key for the chosen template.
    KeyEntry,
}

/// A curated provider you can add from the TUI (opencode-style), so common setups need
/// no config editing. Subscription entries drive the vendor CLI (no key stored).
#[derive(Debug, Clone)]
pub struct ProviderTemplate {
    pub label: &'static str,
    pub id: &'static str,
    pub kind: &'static str,
    pub model: &'static str,
    pub base_url: Option<&'static str>,
    pub command: Option<&'static str>,
    /// Whether this template needs an API key (false = subscription CLI / local).
    pub needs_key: bool,
}

/// Candidate models to cycle through per provider kind (press `m` in the provider list).
/// Not exhaustive — a starting set; the config accepts any model string.
pub fn models_for_kind(kind: &str) -> &'static [&'static str] {
    match kind {
        "claude_cli" => &["sonnet", "opus", "haiku"],
        "anthropic" => &["claude-opus-4-8", "claude-sonnet-4-5", "claude-haiku-4-5"],
        "codex_cli" => &["gpt-5-codex", "gpt-5", "o4-mini"],
        "openai_compatible" => &[
            "gpt-4o",
            "gpt-4o-mini",
            "o3-mini",
            "llama3.1",
            "openai/gpt-4o",
        ],
        _ => &[],
    }
}

/// The built-in provider templates offered by the Add menu.
pub fn provider_templates() -> Vec<ProviderTemplate> {
    vec![
        ProviderTemplate {
            label: "Claude subscription (Claude Code CLI)",
            id: "claude-sub",
            kind: "claude_cli",
            model: "sonnet",
            base_url: None,
            command: None,
            needs_key: false,
        },
        ProviderTemplate {
            label: "ChatGPT subscription (Codex CLI)",
            id: "codex-sub",
            kind: "codex_cli",
            model: "gpt-5-codex",
            base_url: None,
            command: None,
            needs_key: false,
        },
        ProviderTemplate {
            label: "Anthropic (API key)",
            id: "anthropic",
            kind: "anthropic",
            model: "claude-opus-4-8",
            base_url: None,
            command: None,
            needs_key: true,
        },
        ProviderTemplate {
            label: "OpenAI (API key)",
            id: "openai",
            kind: "openai_compatible",
            model: "gpt-4o",
            base_url: None,
            command: None,
            needs_key: true,
        },
        ProviderTemplate {
            label: "OpenRouter (API key)",
            id: "openrouter",
            kind: "openai_compatible",
            model: "openai/gpt-4o",
            base_url: Some("https://openrouter.ai/api/v1"),
            command: None,
            needs_key: true,
        },
        ProviderTemplate {
            label: "Ollama (local, no key)",
            id: "ollama",
            kind: "openai_compatible",
            model: "llama3.1",
            base_url: Some("http://localhost:11434/v1"),
            command: None,
            needs_key: false,
        },
    ]
}

/// One rendered line in the transcript.
#[derive(Debug, Clone)]
pub enum Line {
    User(String),
    Assistant(String),
    Thinking(String),
    /// A tool call (the command being run) with a status tag.
    Tool {
        summary: String,
        status: String,
    },
    /// A line of tool output (command stdout/stderr, file contents, etc.) — the
    /// "what it's actually running / debugging" view.
    ToolOut(String),
    Error(String),
    System(String),
}

/// Turn a tool call into a readable one-line command for the transcript, so you can see
/// the actual shell command / file op the agent runs (not opaque JSON).
pub fn format_tool_call(tool: &str, args: &serde_json::Value) -> String {
    let s = |k: &str| {
        args.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    match tool {
        "shell.exec" => format!("$ {}", s("command")),
        "fs.write" => format!(
            "write {} ({} bytes)",
            s("path"),
            args.get("content")
                .and_then(|v| v.as_str())
                .map_or(0, str::len)
        ),
        "fs.read" => format!("read {}", s("path")),
        _ => {
            // Generic: compact args, truncated so a huge blob doesn't blow up the line.
            let mut compact = serde_json::to_string(args).unwrap_or_default();
            if compact.len() > 120 {
                compact.truncate(117);
                compact.push_str("...");
            }
            format!("{tool} {compact}")
        }
    }
}

/// A pending approval card (populated in M2 when tools land; the UI already renders it).
#[derive(Debug, Clone)]
pub struct ApprovalCard {
    pub call_id: String,
    pub summary: String,
    pub reversibility: String,
}

/// Which pane has focus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Focus {
    Sessions,
    Input,
}

pub struct App {
    pub sessions: Vec<SessionRow>,
    pub selected: usize,
    pub active_session: Option<String>,
    pub transcript: Vec<Line>,
    /// In-progress streaming assistant text (coalesced deltas), if any.
    pub streaming: Option<String>,
    pub input: String,
    pub focus: Focus,
    pub status: String,
    pub usage: String,
    pub pending: Option<ApprovalCard>,
    /// Id of a proposed plan awaiting the user's batch approval, if any.
    pub pending_plan: Option<String>,
    pub should_quit: bool,
    // ── Providers/settings screen ──
    pub screen: Screen,
    pub providers: Vec<ProviderRow>,
    pub prov_sel: usize,
    pub prov_mode: ProviderMode,
    /// Selection index in the Add-provider template menu.
    pub add_sel: usize,
    /// API-key buffer while in KeyEntry mode (rendered masked).
    pub key_buffer: String,
    /// Spinner frame, advanced on tick while the agent is busy.
    pub spinner: usize,
    /// Whether the help overlay is showing.
    pub show_help: bool,
    /// Auto-approve ("loop") mode for the active session — approve-class tools run
    /// without prompting.
    pub auto_approve: bool,
    /// How many lines the transcript is scrolled **up from the bottom** (0 = follow the
    /// latest). Lets you read back through history.
    pub transcript_scroll: usize,
}

impl App {
    pub fn new(sessions: Vec<SessionRow>) -> Self {
        App {
            sessions,
            selected: 0,
            active_session: None,
            transcript: Vec::new(),
            streaming: None,
            input: String::new(),
            focus: Focus::Input,
            status: "idle".into(),
            usage: String::new(),
            pending: None,
            pending_plan: None,
            should_quit: false,
            screen: Screen::Chat,
            providers: Vec::new(),
            prov_sel: 0,
            prov_mode: ProviderMode::List,
            add_sel: 0,
            key_buffer: String::new(),
            spinner: 0,
            show_help: false,
            auto_approve: false,
            transcript_scroll: 0,
        }
    }

    /// Scroll the transcript up (toward older messages).
    pub fn scroll_up(&mut self, lines: usize) {
        self.transcript_scroll = self.transcript_scroll.saturating_add(lines);
    }
    /// Scroll toward the latest; 0 = following the bottom.
    pub fn scroll_down(&mut self, lines: usize) {
        self.transcript_scroll = self.transcript_scroll.saturating_sub(lines);
    }
    /// Jump to the very top (clamped in the renderer).
    pub fn scroll_to_top(&mut self) {
        self.transcript_scroll = usize::MAX;
    }
    /// Jump back to the latest and resume following.
    pub fn scroll_to_bottom(&mut self) {
        self.transcript_scroll = 0;
    }

    /// Toggle auto-approve for the active session; returns the command to send (and, if a
    /// card is currently pending, approves it so you're not left with a stale prompt).
    pub fn toggle_auto_approve(&mut self) -> Vec<ClientMessage> {
        let Some(session) = self.active_session.clone() else {
            return Vec::new();
        };
        self.auto_approve = !self.auto_approve;
        let mut cmds = vec![ClientMessage::SetAutoApprove {
            session: session.clone(),
            enabled: self.auto_approve,
        }];
        if self.auto_approve {
            if let Some(card) = self.pending.take() {
                cmds.push(ClientMessage::Approve {
                    session,
                    call_id: card.call_id,
                    always: false,
                });
            }
        }
        cmds
    }

    /// Whether the agent is mid-turn (drives the spinner + a redraw on tick).
    pub fn is_busy(&self) -> bool {
        matches!(self.status.as_str(), "running" | "waiting_approval")
    }

    /// The provider id of the active session (for the status bar).
    pub fn active_provider(&self) -> Option<&str> {
        let id = self.active_session.as_deref()?;
        self.sessions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.provider.as_str())
    }

    /// Refresh the provider list in place (keeps the screen + clamps the selection).
    pub fn set_providers(&mut self, rows: Vec<ProviderRow>) {
        self.providers = rows;
        if self.prov_sel >= self.providers.len() {
            self.prov_sel = self.providers.len().saturating_sub(1);
        }
    }

    /// Enter the providers screen with a fresh list.
    pub fn open_providers(&mut self, rows: Vec<ProviderRow>) {
        self.providers = rows;
        self.screen = Screen::Providers;
        self.prov_mode = ProviderMode::List;
        self.prov_sel = 0;
    }

    /// The provider id currently selected in the List pane, if any.
    pub fn selected_provider_id(&self) -> Option<String> {
        self.providers.get(self.prov_sel).map(|p| p.id.clone())
    }

    /// The template currently highlighted in the Add menu.
    pub fn selected_template(&self) -> Option<ProviderTemplate> {
        provider_templates().into_iter().nth(self.add_sel)
    }

    /// Cycle the selected provider to the next model for its kind. Returns
    /// `(id, kind, next_model)` to persist, or `None` if the kind has no candidates.
    pub fn cycle_selected_model(&self) -> Option<(String, String, String)> {
        let p = self.providers.get(self.prov_sel)?;
        let models = models_for_kind(&p.kind);
        if models.is_empty() {
            return None;
        }
        let idx = models
            .iter()
            .position(|m| *m == p.model)
            .unwrap_or(usize::MAX);
        let next = models[idx.wrapping_add(1) % models.len()];
        Some((p.id.clone(), p.kind.clone(), next.to_string()))
    }

    /// The id of the currently selected session in the list, if any.
    pub fn selected_session_id(&self) -> Option<&str> {
        self.sessions.get(self.selected).map(|s| s.id.as_str())
    }

    /// Replace the session list (after a REST refresh).
    pub fn set_sessions(&mut self, sessions: Vec<SessionRow>) {
        self.sessions = sessions;
        if self.selected >= self.sessions.len() {
            self.selected = self.sessions.len().saturating_sub(1);
        }
    }

    /// Make `id` the active session and reset the transcript view, focusing the input so
    /// the user can immediately type.
    pub fn open_session(&mut self, id: &str) {
        self.active_session = Some(id.to_string());
        self.transcript.clear();
        self.streaming = None;
        self.pending = None;
        self.pending_plan = None;
        self.auto_approve = false; // per-session; re-toggle in the new session if wanted
        self.transcript_scroll = 0;
        if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
            self.selected = i;
        }
        self.focus = Focus::Input;
    }

    /// Apply a server message to the state. Only events for the active session mutate
    /// the transcript. Returns any [`ClientMessage`] the update wants to send back.
    pub fn on_server_message(&mut self, msg: ServerMessage) -> Option<ClientMessage> {
        match msg {
            ServerMessage::Welcome(w) => {
                self.status = format!("connected · {}", w.daemon);
            }
            ServerMessage::Event(env) => {
                if self.active_session.as_deref() != Some(env.session.as_str()) {
                    return None;
                }
                self.apply_event(env.event);
            }
            ServerMessage::Error { code, message } => {
                self.transcript
                    .push(Line::Error(format!("{code}: {message}")));
            }
            ServerMessage::Ack { .. } | ServerMessage::Unknown => {}
        }
        None
    }

    fn apply_event(&mut self, event: Event) {
        match event {
            Event::SessionCreated { title, .. } => {
                self.transcript
                    .push(Line::System(format!("— session: {title} —")));
            }
            Event::UserMessage { content } => self.transcript.push(Line::User(content)),
            Event::AssistantDelta { text } => {
                self.streaming
                    .get_or_insert_with(String::new)
                    .push_str(&text);
            }
            Event::AssistantThinking { text } => {
                // Collapse consecutive thinking deltas into the last thinking line.
                if let Some(Line::Thinking(t)) = self.transcript.last_mut() {
                    t.push_str(&text);
                } else {
                    self.transcript.push(Line::Thinking(text));
                }
            }
            Event::AssistantMessage { content } => {
                self.streaming = None;
                self.transcript.push(Line::Assistant(content));
            }
            Event::ToolRequested { tool, args, .. } => {
                self.transcript.push(Line::Tool {
                    summary: format_tool_call(&tool, &args),
                    status: "requested".into(),
                });
            }
            Event::ToolApprovalRequired {
                call_id,
                summary,
                reversibility,
                ..
            } => {
                self.pending = Some(ApprovalCard {
                    call_id,
                    summary,
                    reversibility: format!("{reversibility:?}"),
                });
            }
            Event::ToolApproved { by, .. } => {
                self.pending = None;
                self.transcript
                    .push(Line::System(format!("✓ approved (by {by})")));
            }
            Event::ToolDenied { by, note, .. } => {
                self.pending = None;
                let note = note.map(|n| format!(": {n}")).unwrap_or_default();
                self.transcript
                    .push(Line::System(format!("✗ denied (by {by}){note}")));
            }
            Event::ToolStarted {
                tool,
                summary,
                cwd,
                path,
                ..
            } => {
                // Delegated-CLI activity carries what/where; the native path leaves these
                // empty (its command was already shown by tool.requested).
                let label = match (tool.as_deref(), summary.as_deref()) {
                    (Some("Bash"), Some(cmd)) => format!("$ {cmd}"),
                    (Some(t), Some(s)) => format!("{t} {s}"),
                    (Some(t), None) => t.to_string(),
                    _ => "running…".to_string(),
                };
                let loc = path
                    .or(cwd)
                    .map(|l| format!("  · {l}"))
                    .unwrap_or_default();
                self.transcript.push(Line::Tool {
                    summary: format!("{label}{loc}"),
                    status: "running".into(),
                });
            }
            Event::ToolOutput { chunk, .. } => {
                // Stream command output into the transcript, one line per output line.
                for line in chunk.lines() {
                    self.transcript.push(Line::ToolOut(line.to_string()));
                }
            }
            Event::ToolFinished { status, link, .. } => {
                let mut summary = format!("{status:?}").to_lowercase();
                if let Some(link) = link {
                    summary.push_str(&format!(" · {link}"));
                }
                self.transcript.push(Line::Tool {
                    summary,
                    status: format!("{status:?}"),
                });
            }
            Event::AgentStatusChanged { status } => {
                self.status = format!("{status:?}").to_lowercase();
            }
            Event::UsageUpdated { usage } => {
                self.usage = format!(
                    "in {} / out {} tok",
                    usage.input_tokens, usage.output_tokens
                );
            }
            Event::SessionError { code, message, .. } => {
                self.transcript
                    .push(Line::Error(format!("{code}: {message}")));
            }
            Event::TrustUpdated {
                tool, scope, class, ..
            } => {
                self.transcript.push(Line::System(format!(
                    "trust: {tool} on {scope} → {class:?}"
                )));
            }
            Event::PlanProposed { plan_id, steps } => {
                self.transcript.push(Line::System(format!(
                    "plan {plan_id}: {} step(s) proposed (approve with `p`)",
                    steps.len()
                )));
                self.pending_plan = Some(plan_id);
            }
            Event::PlanResolved {
                plan_id, approved, ..
            } => {
                self.pending_plan = None;
                self.transcript.push(Line::System(format!(
                    "plan {plan_id} {}",
                    if approved { "approved" } else { "denied" }
                )));
            }
            _ => {}
        }
    }

    /// Move the session selection.
    pub fn select_prev(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
        }
    }
    pub fn select_next(&mut self) {
        if self.selected + 1 < self.sessions.len() {
            self.selected += 1;
        }
    }

    /// Open the selected session: returns a subscribe command and resets the transcript.
    pub fn open_selected(&mut self) -> Option<ClientMessage> {
        let id = self.selected_session_id()?.to_string();
        self.active_session = Some(id.clone());
        self.transcript.clear();
        self.streaming = None;
        self.pending = None;
        Some(ClientMessage::Subscribe {
            session: id,
            from_seq: 0,
        })
    }

    /// Submit the input as a user message to the active session.
    pub fn submit_input(&mut self) -> Option<ClientMessage> {
        let session = self.active_session.clone()?;
        let content = std::mem::take(&mut self.input);
        if content.trim().is_empty() {
            return None;
        }
        self.transcript_scroll = 0; // jump to bottom so you see your message + the reply
        Some(ClientMessage::SendMessage { session, content })
    }

    /// Resolve a pending approval. `always` records a trust grant so future matching
    /// calls auto-approve (progressive trust, §7.3).
    pub fn resolve_pending(&mut self, approve: bool, always: bool) -> Option<ClientMessage> {
        let card = self.pending.take()?;
        let session = self.active_session.clone()?;
        Some(if approve {
            ClientMessage::Approve {
                session,
                call_id: card.call_id,
                always,
            }
        } else {
            ClientMessage::Deny {
                session,
                call_id: card.call_id,
                note: None,
            }
        })
    }

    /// Resolve a proposed plan (batch approval, §7.4).
    pub fn resolve_plan(&mut self, approve: bool) -> Option<ClientMessage> {
        let plan_id = self.pending_plan.take()?;
        let session = self.active_session.clone()?;
        Some(ClientMessage::ResolvePlan {
            session,
            plan_id,
            approve,
            note: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_proto::EventEnvelope;

    fn env(session: &str, event: Event) -> ServerMessage {
        ServerMessage::Event(EventEnvelope {
            seq: 1,
            session: session.into(),
            ts: "2026-08-06T00:00:00Z".into(),
            event,
        })
    }

    #[test]
    fn streaming_deltas_coalesce_then_finalize() {
        let mut app = App::new(vec![]);
        app.active_session = Some("s1".into());
        app.on_server_message(env("s1", Event::AssistantDelta { text: "Hel".into() }));
        app.on_server_message(env("s1", Event::AssistantDelta { text: "lo".into() }));
        assert_eq!(app.streaming.as_deref(), Some("Hello"));
        app.on_server_message(env(
            "s1",
            Event::AssistantMessage {
                content: "Hello".into(),
            },
        ));
        assert!(app.streaming.is_none());
        assert!(matches!(app.transcript.last(), Some(Line::Assistant(t)) if t == "Hello"));
    }

    #[test]
    fn events_for_other_sessions_are_ignored() {
        let mut app = App::new(vec![]);
        app.active_session = Some("s1".into());
        app.on_server_message(env(
            "s2",
            Event::UserMessage {
                content: "nope".into(),
            },
        ));
        assert!(app.transcript.is_empty());
    }

    #[test]
    fn approval_flow_sets_card_and_resolves_to_commands() {
        let mut app = App::new(vec![]);
        app.active_session = Some("s1".into());
        app.on_server_message(env(
            "s1",
            Event::ToolApprovalRequired {
                call_id: "c1".into(),
                summary: "Write file".into(),
                preview: None,
                reversibility: harness_proto::Reversibility::HardToReverse,
                expires_at: "2026-08-06T00:05:00Z".into(),
            },
        ));
        assert!(app.pending.is_some(), "approval card must be raised");

        // "always allow" resolves to Approve{always:true} for the right call.
        match app.resolve_pending(true, true) {
            Some(ClientMessage::Approve {
                call_id, always, ..
            }) => {
                assert_eq!(call_id, "c1");
                assert!(always);
            }
            other => panic!("expected Approve, got {other:?}"),
        }
        assert!(app.pending.is_none(), "card cleared after resolving");

        // A denial with note-less deny.
        app.on_server_message(env(
            "s1",
            Event::ToolApprovalRequired {
                call_id: "c2".into(),
                summary: "x".into(),
                preview: None,
                reversibility: harness_proto::Reversibility::Reversible,
                expires_at: "2026-08-06T00:05:00Z".into(),
            },
        ));
        assert!(matches!(
            app.resolve_pending(false, false),
            Some(ClientMessage::Deny { call_id, .. }) if call_id == "c2"
        ));
    }

    #[test]
    fn plan_flow_sets_pending_and_resolves() {
        let mut app = App::new(vec![]);
        app.active_session = Some("s1".into());
        app.on_server_message(env(
            "s1",
            Event::PlanProposed {
                plan_id: "p1".into(),
                steps: vec![],
            },
        ));
        assert_eq!(app.pending_plan.as_deref(), Some("p1"));
        assert!(matches!(
            app.resolve_plan(true),
            Some(ClientMessage::ResolvePlan { plan_id, approve, .. }) if plan_id == "p1" && approve
        ));
        assert!(app.pending_plan.is_none());
    }

    #[test]
    fn providers_screen_navigation() {
        let mut app = App::new(vec![]);
        let rows = vec![
            ProviderRow {
                id: "mock".into(),
                kind: "mock".into(),
                model: "m".into(),
                has_key: true,
                is_main: true,
            },
            ProviderRow {
                id: "anthropic".into(),
                kind: "anthropic".into(),
                model: "opus".into(),
                has_key: false,
                is_main: false,
            },
        ];
        app.open_providers(rows);
        assert_eq!(app.screen, Screen::Providers);
        assert_eq!(app.prov_mode, ProviderMode::List);
        assert_eq!(app.selected_provider_id().as_deref(), Some("mock"));

        // The Add menu exposes the curated templates (Claude/Codex subscriptions first).
        assert!(provider_templates().len() >= 6);
        app.add_sel = 2; // "Anthropic (API key)"
        let t = app.selected_template().unwrap();
        assert_eq!(t.id, "anthropic");
        assert!(t.needs_key);
        // The subscription template needs no key.
        app.add_sel = 0;
        assert!(!app.selected_template().unwrap().needs_key);
    }

    #[test]
    fn cycle_model_advances_within_kind() {
        let mut app = App::new(vec![]);
        app.open_providers(vec![ProviderRow {
            id: "claude-sub".into(),
            kind: "claude_cli".into(),
            model: "sonnet".into(),
            has_key: false,
            is_main: true,
        }]);
        let (id, kind, model) = app.cycle_selected_model().unwrap();
        assert_eq!(id, "claude-sub");
        assert_eq!(kind, "claude_cli");
        assert_eq!(model, "opus"); // sonnet → opus (next in the claude_cli list)
    }

    #[test]
    fn tool_lifecycle_renders_command_and_output() {
        let mut app = App::new(vec![]);
        app.active_session = Some("s1".into());
        // A shell command shows as `$ …`, output streams line-by-line, then a status.
        app.on_server_message(env(
            "s1",
            Event::ToolRequested {
                call_id: "c".into(),
                tool: "shell.exec".into(),
                args: serde_json::json!({ "command": "echo hi && ls" }),
                approval_class: harness_proto::ApprovalClass::Approve,
            },
        ));
        app.on_server_message(env(
            "s1",
            Event::ToolStarted {
                call_id: "c".into(),
                tool: None,
                summary: None,
                cwd: None,
                path: None,
            },
        ));
        app.on_server_message(env(
            "s1",
            Event::ToolOutput {
                call_id: "c".into(),
                chunk: "hi\nfile.txt\n".into(),
            },
        ));
        app.on_server_message(env(
            "s1",
            Event::ToolFinished {
                call_id: "c".into(),
                status: harness_proto::ToolStatus::Ok,
                link: None,
            },
        ));

        let has = |pred: &dyn Fn(&Line) -> bool| app.transcript.iter().any(pred);
        assert!(has(
            &|l| matches!(l, Line::Tool { summary, .. } if summary == "$ echo hi && ls")
        ));
        assert!(has(&|l| matches!(l, Line::ToolOut(t) if t == "hi")));
        assert!(has(&|l| matches!(l, Line::ToolOut(t) if t == "file.txt")));
        assert!(has(
            &|l| matches!(l, Line::Tool { status, .. } if status == "Ok")
        ));
    }

    #[test]
    fn format_tool_call_shapes() {
        assert_eq!(
            format_tool_call("shell.exec", &serde_json::json!({"command": "ls -la"})),
            "$ ls -la"
        );
        assert_eq!(
            format_tool_call(
                "fs.write",
                &serde_json::json!({"path": "a.txt", "content": "hello"})
            ),
            "write a.txt (5 bytes)"
        );
        assert!(
            format_tool_call("github.create_pr", &serde_json::json!({"x": 1}))
                .starts_with("github.create_pr")
        );
    }

    #[test]
    fn toggle_auto_approve_emits_command_and_clears_pending() {
        let mut app = App::new(vec![]);
        app.active_session = Some("s1".into());
        // With a card pending, turning auto-approve ON also approves the current call.
        app.pending = Some(ApprovalCard {
            call_id: "c1".into(),
            summary: "x".into(),
            reversibility: "Reversible".into(),
        });
        let cmds = app.toggle_auto_approve();
        assert!(app.auto_approve);
        assert!(cmds
            .iter()
            .any(|c| matches!(c, ClientMessage::SetAutoApprove { enabled: true, .. })));
        assert!(cmds
            .iter()
            .any(|c| matches!(c, ClientMessage::Approve { call_id, .. } if call_id == "c1")));
        assert!(app.pending.is_none());
        // Toggling off just sends the disable command.
        let cmds = app.toggle_auto_approve();
        assert!(!app.auto_approve);
        assert!(matches!(
            cmds.as_slice(),
            [ClientMessage::SetAutoApprove { enabled: false, .. }]
        ));
    }

    #[test]
    fn transcript_scroll_state() {
        let mut app = App::new(vec![]);
        assert_eq!(app.transcript_scroll, 0); // follows bottom
        app.scroll_up(10);
        assert_eq!(app.transcript_scroll, 10);
        app.scroll_down(3);
        assert_eq!(app.transcript_scroll, 7);
        app.scroll_down(100); // saturates at 0
        assert_eq!(app.transcript_scroll, 0);
        app.scroll_to_top();
        assert_eq!(app.transcript_scroll, usize::MAX);
        app.scroll_to_bottom();
        assert_eq!(app.transcript_scroll, 0);
        // Sending a message jumps back to the bottom.
        app.active_session = Some("s1".into());
        app.input = "hello".into();
        app.scroll_up(5);
        let _ = app.submit_input();
        assert_eq!(app.transcript_scroll, 0);
    }

    #[test]
    fn active_provider_reflects_session() {
        let rows = vec![SessionRow {
            id: "s1".into(),
            title: "T".into(),
            provider: "claude-sub".into(),
            last_activity: "".into(),
        }];
        let mut app = App::new(rows);
        app.open_session("s1");
        assert_eq!(app.active_provider(), Some("claude-sub"));
    }

    #[test]
    fn open_session_focuses_input_and_selects() {
        let rows = vec![
            SessionRow {
                id: "a".into(),
                title: "A".into(),
                provider: "mock".into(),
                last_activity: "".into(),
            },
            SessionRow {
                id: "b".into(),
                title: "B".into(),
                provider: "mock".into(),
                last_activity: "".into(),
            },
        ];
        let mut app = App::new(rows);
        app.open_session("b");
        assert_eq!(app.active_session.as_deref(), Some("b"));
        assert_eq!(app.selected, 1);
        assert_eq!(app.focus, Focus::Input);
    }
}
