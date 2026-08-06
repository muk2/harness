//! The agent runtime.
//!
//! M1 implements the **native loop** in its simplest form: a chat turn with no tools.
//! `plan -> complete() -> stream deltas -> finalize`. Tool execution, approval gates,
//! and the delegated (subprocess) loop slot in at M2/M3 — the seams are marked below.
//!
//! Every state change is written to the [`Store`] as an [`Event`] *and* broadcast on a
//! bus so live WebSocket subscribers see it immediately. Persist-then-broadcast keeps
//! the log authoritative: a client that reconnects and replays sees exactly what a
//! live client saw.

use crate::config::Config;
use crate::error::{CoreError, Result};
use crate::provider::{self, CompletionRequest, Message, ProviderEvent, Role, StopReason};
use crate::store::Store;
use futures::StreamExt;
use harness_proto::{AgentStatus, Event, EventEnvelope};
use std::sync::Arc;
use tokio::sync::broadcast;
use uuid::Uuid;

/// Shared, cloneable handle to the running agent system.
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    config: Config,
    /// Fan-out bus for all session events. Subscribers filter by session id.
    bus: broadcast::Sender<EventEnvelope>,
}

/// Base system prompt (design doc §6 — assembled from base + profile + preset later).
const BASE_SYSTEM_PROMPT: &str = "You are a personal agent running inside the user's \
self-hosted harness. Be concise and direct. When you take actions with side effects, \
they are gated by human approval — explain what you intend before acting.";

impl Runtime {
    pub fn new(store: Store, config: Config) -> Self {
        let (bus, _) = broadcast::channel(1024);
        Runtime {
            inner: Arc::new(Inner { store, config, bus }),
        }
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    /// Subscribe to the live event bus (all sessions).
    pub fn subscribe(&self) -> broadcast::Receiver<EventEnvelope> {
        self.inner.bus.subscribe()
    }

    /// Persist an event and broadcast it. Broadcast errors (no live subscribers) are
    /// ignored — the log is still the source of truth.
    fn emit(&self, session: &str, event: Event) -> Result<EventEnvelope> {
        let env = self.inner.store.append_event(session, event)?;
        let _ = self.inner.bus.send(env.clone());
        Ok(env)
    }

    /// Create a new session. `provider_id` defaults to the `main` role mapping.
    pub fn create_session(&self, title: &str, provider_id: Option<&str>) -> Result<String> {
        let provider_id = self.resolve_provider_id(provider_id)?;
        let id = format!("s_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let created = self
            .inner
            .store
            .create_session(&id, title, &provider_id, "default")?;
        let _ = self.inner.bus.send(created);
        Ok(id)
    }

    fn resolve_provider_id(&self, requested: Option<&str>) -> Result<String> {
        if let Some(id) = requested {
            self.inner
                .config
                .provider(id)
                .map(|p| p.id.clone())
                .ok_or_else(|| CoreError::UnknownProvider(id.to_string()))
        } else {
            self.inner
                .config
                .provider_for_role("main")
                .map(|p| p.id.clone())
                .ok_or_else(|| CoreError::Provider("no enabled provider configured".into()))
        }
    }

    /// Rebuild the neutral message history for a session from its event log.
    fn history(&self, session: &str) -> Result<Vec<Message>> {
        let events = self.inner.store.events_since(session, 0)?;
        let mut messages = Vec::new();
        for env in events {
            match env.event {
                Event::UserMessage { content } => messages.push(Message::user(content)),
                Event::AssistantMessage { content } => messages.push(Message::assistant(content)),
                _ => {}
            }
        }
        Ok(messages)
    }

    /// Which provider config a session was created with.
    fn session_provider(&self, session: &str) -> Result<crate::config::ProviderConfig> {
        let summary = self
            .inner
            .store
            .list_sessions()?
            .into_iter()
            .find(|s| s.id == session)
            .ok_or_else(|| CoreError::UnknownSession(session.to_string()))?;
        self.inner
            .config
            .provider(&summary.provider)
            .cloned()
            .ok_or_else(|| CoreError::UnknownProvider(summary.provider))
    }

    /// Handle a user message: run one agent turn to completion, emitting events as it
    /// goes. Returns when the turn ends. The daemon calls this from a spawned task so
    /// the WebSocket stays responsive (approvals, cancel) during the turn.
    pub async fn handle_user_message(&self, session: &str, content: &str) -> Result<()> {
        if !self.inner.store.session_exists(session)? {
            return Err(CoreError::UnknownSession(session.to_string()));
        }

        self.emit(
            session,
            Event::UserMessage {
                content: content.to_string(),
            },
        )?;
        self.emit(
            session,
            Event::AgentStatusChanged {
                status: AgentStatus::Running,
            },
        )?;

        let result = self.run_turn(session).await;

        match result {
            Ok(()) => {
                self.emit(
                    session,
                    Event::AgentStatusChanged {
                        status: AgentStatus::Idle,
                    },
                )?;
            }
            Err(e) => {
                self.emit(
                    session,
                    Event::SessionError {
                        code: e.code().to_string(),
                        message: e.to_string(),
                        recoverable: true,
                    },
                )?;
                self.emit(
                    session,
                    Event::AgentStatusChanged {
                        status: AgentStatus::Error,
                    },
                )?;
            }
        }
        Ok(())
    }

    /// One model turn: build the request, stream the provider, coalesce deltas, and
    /// finalize. This is where the tool-call loop plugs in for M2 (when the stream
    /// stops with [`StopReason::ToolUse`], execute tools through the approval gate and
    /// continue instead of finalizing).
    async fn run_turn(&self, session: &str) -> Result<()> {
        let pconfig = self.session_provider(session)?;
        let provider = provider::build(&pconfig)?;

        let messages = self.history(session)?;
        let mut req = CompletionRequest::chat(pconfig.model.clone(), messages);
        req.system = Some(BASE_SYSTEM_PROMPT.to_string());

        let mut stream = provider.complete(req).await?;
        let mut assistant_text = String::new();
        let mut stop = StopReason::EndTurn;

        while let Some(evt) = stream.next().await {
            match evt? {
                ProviderEvent::TextDelta(t) => {
                    assistant_text.push_str(&t);
                    self.emit(session, Event::AssistantDelta { text: t })?;
                }
                ProviderEvent::ThinkingDelta(t) => {
                    self.emit(session, Event::AssistantThinking { text: t })?;
                }
                ProviderEvent::Usage(usage) => {
                    self.emit(session, Event::UsageUpdated { usage })?;
                }
                ProviderEvent::Stop(reason) => {
                    stop = reason;
                    break;
                }
                // Tool-call events are surfaced in M2; ignored on the M1 chat path.
                ProviderEvent::ToolCallStart { .. }
                | ProviderEvent::ToolCallArgsDelta { .. }
                | ProviderEvent::ToolCallEnd { .. } => {}
            }
        }

        // Finalize the turn. (M2: if stop == ToolUse, dispatch tools and loop instead.)
        let _ = stop;
        if !assistant_text.is_empty() {
            self.emit(
                session,
                Event::AssistantMessage {
                    content: assistant_text,
                },
            )?;
        }
        Ok(())
    }

    /// Ensure a session's provider is reachable enough to build. Used by `doctor` and
    /// the future `/v1/health` provider probe.
    pub fn validate_providers(&self) -> Vec<(String, Result<()>)> {
        self.inner
            .config
            .providers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| (p.id.clone(), provider::build(p).map(|_| ())))
            .collect()
    }

    // Re-export the raw message helper so the daemon can adapt roles if needed.
    #[allow(dead_code)]
    fn _role_marker(_r: Role) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[tokio::test]
    async fn mock_chat_turn_produces_expected_events() {
        let store = Store::open_in_memory().unwrap();
        let rt = Runtime::new(store, Config::demo_default());

        let mut rx = rt.subscribe();
        let session = rt.create_session("Test chat", None).unwrap();

        rt.handle_user_message(&session, "hello there")
            .await
            .unwrap();

        // Drain the bus and check the event shape.
        let mut kinds = Vec::new();
        while let Ok(env) = rx.try_recv() {
            kinds.push(env.event.type_tag());
        }
        assert!(kinds.contains(&"session.created"));
        assert!(kinds.contains(&"user.message"));
        assert!(kinds.contains(&"assistant.delta"));
        assert!(kinds.contains(&"assistant.message"));
        assert!(kinds.contains(&"usage.updated"));

        // The persisted log must let us rebuild a coherent history.
        let history = rt.history(&session).unwrap();
        assert_eq!(history[0].role, Role::User);
        assert_eq!(history[1].role, Role::Assistant);
        assert!(history[1].content.contains("hello there"));
    }
}
