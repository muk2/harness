//! TUI application state and the pure update logic (event → state).
//!
//! Rendering lives in [`crate::ui`]; this module holds the model and the reducer so the
//! interesting logic is testable without a terminal.

use crate::client::SessionRow;
use harness_proto::{ClientMessage, Event, ServerMessage};

/// One rendered line in the transcript.
#[derive(Debug, Clone)]
pub enum Line {
    User(String),
    Assistant(String),
    Thinking(String),
    Tool { summary: String, status: String },
    Error(String),
    System(String),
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
        }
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
            Event::ToolRequested { tool, .. } => {
                self.transcript.push(Line::Tool {
                    summary: format!("requested {tool}"),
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
            Event::ToolFinished {
                call_id, status, ..
            } => {
                self.transcript.push(Line::Tool {
                    summary: format!("finished {call_id}"),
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
