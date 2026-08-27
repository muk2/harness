//! The agent runtime.
//!
//! M1 shipped the **native loop** as plain chat. M2 adds the **tool loop with an
//! approval gate**: when the model asks for tools, each call is classified by the
//! session's allowlist-first [`ToolPolicy`], side-effectful calls block on human
//! approval (delivered over the WebSocket and, later, a push), results are fed back,
//! and the loop continues until the model ends its turn.
//!
//! Every state change is written to the [`Store`] as an [`Event`] *and* broadcast on a
//! bus so live WebSocket subscribers see it immediately. Persist-then-broadcast keeps
//! the log authoritative: a client that reconnects and replays sees exactly what a
//! live client saw.
//!
//! Where later milestones plug in:
//! * M2.5 — an MCP client [`crate::tool::ToolSource`] added to the [`ToolHub`].
//! * M3 — the delegated (subprocess) loop for the Claude Code backend.

use crate::config::Config;
use crate::error::{CoreError, Result};
use crate::policy::ToolPolicy;
use crate::provider::{self, CompletionRequest, Message, ProviderEvent, ToolCall};
use crate::store::Store;
use crate::tool::{builtin, summarize, ToolHub, ToolSource};
use futures::stream::FuturesUnordered;
use futures::StreamExt;
use harness_proto::{AgentStatus, ApprovalClass, Event, EventEnvelope, ToolStatus};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};
use tokio::sync::oneshot;
use uuid::Uuid;

/// How long an approval request stays open before it resolves as *denied* (§7.4).
const APPROVAL_TTL_SECS: i64 = 300;
/// Safety cap on tool-loop iterations within a single turn.
const MAX_TOOL_ITERATIONS: usize = 8;

/// A human decision on a gated tool call.
#[derive(Debug, Clone)]
enum Decision {
    Approved,
    /// Denied, with an optional steering note fed back to the agent as a correction.
    Denied {
        note: Option<String>,
    },
}

/// A tool call blocked on a human, plus the metadata `approve(always=true)` needs to
/// record a trust grant for the right tool + scope.
struct PendingApproval {
    tx: oneshot::Sender<Decision>,
    tool: String,
    scope: String,
}

/// Derive the trust *scope* for a call from its arguments. Trust is bound per-scope so
/// approving `create_branch` on `muk/harness` grants nothing on another repo (§7.3).
/// Falls back to `"*"` (the whole tool) when no scoping argument is present.
fn derive_scope(_tool: &str, args: &serde_json::Value) -> String {
    for key in ["repo", "repository", "path", "cwd", "host", "url"] {
        if let Some(v) = args.get(key).and_then(|v| v.as_str()) {
            return format!("{key}:{v}");
        }
    }
    "*".to_string()
}

/// Truncate `s` to at most `max` chars, adding an ellipsis when clipped. Used for the
/// short one-line summaries in swarm progress + child titles.
fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Shared, cloneable handle to the running agent system.
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    config: Config,
    /// Fan-out bus for all session events. Subscribers filter by session id.
    bus: tokio::sync::broadcast::Sender<EventEnvelope>,
    /// The aggregated tool catalog (built-ins in M2; MCP sources later).
    tools: ToolHub,
    /// Preset manifests loaded from the config's presets dir (§7.1).
    presets: Vec<crate::preset::Preset>,
    /// API keys entered at runtime (from the TUI provider screen), by provider id.
    secrets: crate::secret::SecretStore,
    /// Providers added/edited at runtime (from the TUI), overlaid on `config.providers`
    /// by id. Persisted alongside the db so they survive restarts.
    provider_overlay: Mutex<Vec<crate::config::ProviderConfig>>,
    /// Where the overlay is persisted (`None` = in-memory, tests).
    overlay_path: Option<std::path::PathBuf>,
    /// Pending approvals: call_id -> resolver + trust metadata.
    pending: Mutex<HashMap<String, PendingApproval>>,
    /// Pending plan approvals: plan_id -> resolver (batch approval, §7.4).
    pending_plans: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// Sessions that have completed at least one turn (graduated out of rehearsal §7.3).
    graduated: Mutex<HashSet<String>>,
    /// Per-session cancellation flags for `cancel_turn`.
    cancel: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Sessions with auto-approve ("loop") mode on — `approve`-class calls run without
    /// prompting (`forbid` still blocked).
    auto_approve: Mutex<HashSet<String>>,
    /// Sessions that are themselves swarm workers. They don't get `swarm.spawn` offered,
    /// so a fan-out can't recurse into an exponential spawn storm.
    swarm_workers: Mutex<HashSet<String>>,
}

/// The fan-out tool name, intercepted in the execute step (see `run_swarm_spawn`).
const SWARM_SPAWN_TOOL: &str = "swarm.spawn";
/// Cap on children per `swarm.spawn` — a runaway-fan-out backstop.
const MAX_SWARM_CHILDREN: usize = 8;

/// Base system prompt (design doc §6 — assembled from base + profile + preset later).
const BASE_SYSTEM_PROMPT: &str = "You are a personal agent running inside the user's \
self-hosted harness. Be concise and direct. You may call tools; side-effectful tools \
are gated by human approval — explain what you intend before acting.";

impl Runtime {
    /// In-memory runtime (no on-disk secrets/overlay, no MCP). Used by tests.
    pub fn new(store: Store, config: Config) -> Self {
        let tools = Self::builtin_hub(&config);
        Self::build(
            store,
            config,
            crate::secret::SecretStore::in_memory(),
            None,
            tools,
        )
    }

    /// Persisted runtime (no MCP services). Secrets in `<state_dir>/auth.json` and the
    /// provider overlay in `<state_dir>/providers.json`.
    pub fn with_state_dir(store: Store, config: Config, state_dir: &std::path::Path) -> Self {
        let _ = std::fs::create_dir_all(state_dir);
        let secrets = crate::secret::SecretStore::open(state_dir.join("auth.json"));
        let tools = Self::builtin_hub(&config);
        Self::build(
            store,
            config,
            secrets,
            Some(state_dir.join("providers.json")),
            tools,
        )
    }

    /// Like [`Self::with_state_dir`] but also connects the configured MCP services (§4)
    /// as tool sources. Async because connecting speaks the MCP handshake over stdio.
    /// A server that fails to connect is logged and skipped — it never blocks startup.
    pub async fn with_state_dir_and_services(
        store: Store,
        config: Config,
        state_dir: &std::path::Path,
    ) -> Self {
        let _ = std::fs::create_dir_all(state_dir);
        let secrets = crate::secret::SecretStore::open(state_dir.join("auth.json"));
        let mut tools = Self::builtin_hub(&config);
        for svc in config.services.iter().filter(|s| s.enabled) {
            if svc.transport != "stdio" {
                tracing::warn!(service = %svc.id, transport = %svc.transport, "unsupported MCP transport; skipping");
                continue;
            }
            match crate::tool::mcp::McpSource::connect(&svc.id, &svc.command, &svc.args).await {
                Ok(src) => {
                    tracing::info!(service = %svc.id, tools = src.tools().len(), "connected MCP server");
                    tools = tools.with_source(Box::new(src));
                }
                Err(e) => {
                    tracing::warn!(service = %svc.id, error = %e, "MCP connect failed; skipping")
                }
            }
        }
        Self::build(
            store,
            config,
            secrets,
            Some(state_dir.join("providers.json")),
            tools,
        )
    }

    /// The built-in tool hub (fs + shell) sandboxed to the config's workspace.
    fn builtin_hub(config: &Config) -> ToolHub {
        let workspace = config.workspace.clone();
        let _ = std::fs::create_dir_all(&workspace);
        ToolHub::new()
            .with_source(Box::new(builtin::BuiltinTools::new(workspace.clone())))
            .with_source(Box::new(builtin::ShellTool::new(workspace)))
            // `swarm.spawn` is advertised here but executed in the runtime (it drives
            // child sessions); see `run_swarm_spawn`.
            .with_source(Box::new(crate::tool::swarm::SwarmTools))
    }

    fn build(
        store: Store,
        config: Config,
        secrets: crate::secret::SecretStore,
        overlay_path: Option<std::path::PathBuf>,
        tools: ToolHub,
    ) -> Self {
        let (bus, _) = tokio::sync::broadcast::channel(1024);

        // Load preset manifests (best-effort: a bad/missing dir just means none).
        let presets = crate::preset::Preset::load_dir(&config.presets_dir).unwrap_or_default();

        // Load any persisted provider overlay.
        let overlay: Vec<crate::config::ProviderConfig> = overlay_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();

        Runtime {
            inner: Arc::new(Inner {
                store,
                config,
                bus,
                tools,
                presets,
                secrets,
                provider_overlay: Mutex::new(overlay),
                overlay_path,
                pending: Mutex::new(HashMap::new()),
                pending_plans: Mutex::new(HashMap::new()),
                graduated: Mutex::new(HashSet::new()),
                cancel: Mutex::new(HashMap::new()),
                auto_approve: Mutex::new(HashSet::new()),
                swarm_workers: Mutex::new(HashSet::new()),
            }),
        }
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    pub fn config(&self) -> &Config {
        &self.inner.config
    }

    /// Subscribe to the live event bus (all sessions).
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<EventEnvelope> {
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
        self.create_session_with_preset(title, provider_id, None)
    }

    /// Create a session bound to a preset (its id is stored as the session's tool
    /// policy and resolved per-turn by [`Self::session_policy`]).
    pub fn create_session_with_preset(
        &self,
        title: &str,
        provider_id: Option<&str>,
        preset_id: Option<&str>,
    ) -> Result<String> {
        let provider_id = self.resolve_provider_id(provider_id)?;
        // Reject an unknown preset up front rather than silently falling back.
        if let Some(pid) = preset_id {
            if self.preset(pid).is_none() {
                return Err(CoreError::Config(format!("unknown preset `{pid}`")));
            }
        }
        let policy_ref = preset_id.unwrap_or("default");
        let id = format!("s_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let created = self
            .inner
            .store
            .create_session(&id, title, &provider_id, policy_ref)?;
        let _ = self.inner.bus.send(created);
        Ok(id)
    }

    /// All loaded presets (for `GET /v1/presets`).
    pub fn presets(&self) -> &[crate::preset::Preset] {
        &self.inner.presets
    }

    /// A preset by id.
    pub fn preset(&self, id: &str) -> Option<&crate::preset::Preset> {
        self.inner.presets.iter().find(|p| p.meta.id == id)
    }

    /// The tool namespaces currently available (built-ins + any MCP sources), used to
    /// diff a preset's service requirements (§7.2).
    pub fn available_namespaces(&self) -> Vec<String> {
        let mut ns: Vec<String> = self
            .inner
            .tools
            .catalog()
            .into_iter()
            .filter_map(|t| t.name.split('.').next().map(str::to_string))
            .collect();
        ns.sort();
        ns.dedup();
        ns
    }

    fn resolve_provider_id(&self, requested: Option<&str>) -> Result<String> {
        if let Some(id) = requested {
            self.find_provider(id)
                .map(|p| p.id)
                .ok_or_else(|| CoreError::UnknownProvider(id.to_string()))
        } else {
            self.provider_for_role("main")
                .map(|p| p.id)
                .ok_or_else(|| CoreError::Provider("no enabled provider configured".into()))
        }
    }

    // ── Provider management (config + runtime overlay + secret store) ─────────

    /// All enabled providers: config entries plus runtime-added ones (overlay wins on id).
    pub fn all_providers(&self) -> Vec<crate::config::ProviderConfig> {
        let overlay = self.inner.provider_overlay.lock().unwrap();
        let mut merged: Vec<crate::config::ProviderConfig> = self.inner.config.providers.clone();
        for p in overlay.iter() {
            if let Some(existing) = merged.iter_mut().find(|c| c.id == p.id) {
                *existing = p.clone();
            } else {
                merged.push(p.clone());
            }
        }
        merged.retain(|p| p.enabled);
        merged
    }

    /// Look up a provider by id across config + overlay.
    pub fn find_provider(&self, id: &str) -> Option<crate::config::ProviderConfig> {
        self.all_providers().into_iter().find(|p| p.id == id)
    }

    /// The provider mapped to a role (`main`/`fast`), falling back to the first enabled.
    fn provider_for_role(&self, role: &str) -> Option<crate::config::ProviderConfig> {
        let providers = self.all_providers();
        let id = match role {
            "fast" => self.inner.config.roles.fast.as_deref(),
            _ => self.inner.config.roles.main.as_deref(),
        };
        id.and_then(|id| providers.iter().find(|p| p.id == id).cloned())
            .or_else(|| providers.first().cloned())
    }

    /// The API key to use for a provider: the secret store wins over `api_key_env`.
    fn key_for(&self, cfg: &crate::config::ProviderConfig) -> Option<String> {
        self.inner.secrets.get(&cfg.id).or_else(|| {
            cfg.api_key_env
                .as_deref()
                .and_then(|var| std::env::var(var).ok())
        })
    }

    /// Build a live provider for a config, supplying the resolved key.
    fn build_provider(
        &self,
        cfg: &crate::config::ProviderConfig,
    ) -> Result<Box<dyn provider::Provider>> {
        let key = self.key_for(cfg);
        provider::build(cfg, key)
    }

    /// Add or update a provider in the runtime overlay (persisted). Used by the TUI
    /// provider screen. If `api_key` is given it's stored in the secret store.
    pub fn add_or_update_provider(
        &self,
        cfg: crate::config::ProviderConfig,
        api_key: Option<String>,
    ) -> Result<()> {
        if let Some(k) = api_key {
            if !k.is_empty() {
                self.inner.secrets.set(&cfg.id, &k)?;
            }
        }
        {
            let mut overlay = self.inner.provider_overlay.lock().unwrap();
            if let Some(existing) = overlay.iter_mut().find(|c| c.id == cfg.id) {
                *existing = cfg;
            } else {
                overlay.push(cfg);
            }
            if let Some(path) = &self.inner.overlay_path {
                if let Ok(json) = serde_json::to_string_pretty(&*overlay) {
                    let _ = std::fs::write(path, json);
                }
            }
        }
        Ok(())
    }

    /// Store just an API key for an existing provider id.
    pub fn set_provider_key(&self, provider_id: &str, key: &str) -> Result<()> {
        self.inner.secrets.set(provider_id, key)
    }

    /// Whether a provider has a usable credential (stored key, env key, or none needed).
    pub fn provider_has_key(&self, cfg: &crate::config::ProviderConfig) -> bool {
        use crate::config::ProviderKind::*;
        match cfg.kind {
            Mock | ClaudeCli | CodexCli => true, // no API key needed
            OpenAiCompatible => self.key_for(cfg).is_some() || cfg.base_url.is_some(),
            Anthropic => self.key_for(cfg).is_some(),
        }
    }

    /// Rebuild the neutral message history for a session from its event log. Only
    /// finalized user/assistant messages are persisted; the intra-turn tool exchange is
    /// threaded in memory during [`Self::run_turn`].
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
        self.find_provider(&summary.provider)
            .ok_or_else(|| CoreError::UnknownProvider(summary.provider))
    }

    /// Resolve the tool policy for a session. If the session was created with a preset,
    /// its `[tool_policy]` table is enforced; otherwise a permissive dev default that
    /// still gates every side effect.
    fn session_policy(&self, session: &str) -> ToolPolicy {
        let policy_ref = self
            .inner
            .store
            .list_sessions()
            .ok()
            .and_then(|ss| ss.into_iter().find(|s| s.id == session))
            .map(|s| s.tool_policy)
            .unwrap_or_else(|| "default".to_string());

        if policy_ref != "default" {
            if let Some(preset) = self.preset(&policy_ref) {
                if let Ok(policy) = preset.to_policy() {
                    return policy;
                }
            }
        }
        ToolPolicy::dev_default()
    }

    /// Handle a user message: run one agent turn to completion, emitting events as it
    /// goes. Returns when the turn ends. The daemon calls this from a spawned task so
    /// the WebSocket stays responsive (approvals, cancel) during the turn.
    pub async fn handle_user_message(&self, session: &str, content: &str) -> Result<()> {
        if !self.inner.store.session_exists(session)? {
            return Err(CoreError::UnknownSession(session.to_string()));
        }

        // Deterministic plan-card hook for tests/demos: `/plan <path>` proposes a
        // one-step read plan, then (if approved) runs it. Exercises batch approval
        // end-to-end without a planning-capable provider.
        if let Some(rest) = content.strip_prefix("/plan") {
            return self.run_plan_demo(session, rest.trim()).await;
        }

        // Fresh cancellation flag for this turn.
        let cancel = Arc::new(AtomicBool::new(false));
        self.inner
            .cancel
            .lock()
            .unwrap()
            .insert(session.to_string(), cancel.clone());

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

        let result = self.run_turn(session, &cancel).await;

        // Mark this session as graduated out of rehearsal after a completed turn.
        self.inner
            .graduated
            .lock()
            .unwrap()
            .insert(session.to_string());
        self.inner.cancel.lock().unwrap().remove(session);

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

    /// One agent turn: repeatedly call the provider, executing any requested tools
    /// through the approval gate, until the model ends its turn (or a cap/cancel).
    async fn run_turn(&self, session: &str, cancel: &AtomicBool) -> Result<()> {
        let pconfig = self.session_provider(session)?;
        let provider = self.build_provider(&pconfig)?;
        let policy = self.session_policy(session);
        let rehearsal = !self.inner.graduated.lock().unwrap().contains(session);
        // Only offer tools the policy would allow — never dangle a forbidden tool in
        // front of the model (saves tokens, avoids guaranteed denials). Providers that
        // don't do tools (delegated CLIs) ignore this list. Swarm workers are additionally
        // denied `swarm.spawn` so a fan-out can't recurse into an exponential spawn storm.
        let is_worker = self.inner.swarm_workers.lock().unwrap().contains(session);
        let catalog: Vec<_> = self
            .inner
            .tools
            .catalog()
            .into_iter()
            .filter(|t| policy.classify(&t.name) != ApprovalClass::Forbid)
            .filter(|t| !(is_worker && t.name == SWARM_SPAWN_TOOL))
            .collect();

        // Intra-turn message history: seeded from the persisted log, then extended with
        // the tool exchange as the loop runs.
        let mut messages = self.history(session)?;

        for _ in 0..MAX_TOOL_ITERATIONS {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }

            let mut req = CompletionRequest::chat(pconfig.model.clone(), messages.clone())
                .with_tools(catalog.clone());
            req.system = Some(BASE_SYSTEM_PROMPT.to_string());
            // Auto-approve ("loop") also grants delegated CLIs autonomy to run their tools.
            req.autonomous = self.inner.auto_approve.lock().unwrap().contains(session);

            let mut stream = provider.complete(req).await?;
            let mut assistant_text = String::new();
            let mut calls: HashMap<String, ToolCall> = HashMap::new();
            let mut call_order: Vec<String> = Vec::new();

            while let Some(evt) = stream.next().await {
                match evt? {
                    ProviderEvent::TextDelta(t) => {
                        assistant_text.push_str(&t);
                        self.emit(session, Event::AssistantDelta { text: t })?;
                    }
                    ProviderEvent::ThinkingDelta(t) => {
                        self.emit(session, Event::AssistantThinking { text: t })?;
                    }
                    ProviderEvent::ToolCallStart { id, name } => {
                        call_order.push(id.clone());
                        calls.insert(
                            id.clone(),
                            ToolCall {
                                id,
                                name,
                                arguments: String::new(),
                            },
                        );
                    }
                    ProviderEvent::ToolCallArgsDelta { id, delta } => {
                        if let Some(c) = calls.get_mut(&id) {
                            c.arguments.push_str(&delta);
                        }
                    }
                    ProviderEvent::ToolCallEnd { .. } => {}
                    // Delegated CLI already ran the tool — surface it as informational
                    // tool.started/finished (no approval, no execution here).
                    ProviderEvent::ToolActivityStart {
                        id,
                        tool,
                        summary,
                        cwd,
                        path,
                    } => {
                        self.emit(
                            session,
                            Event::ToolStarted {
                                call_id: id,
                                tool: Some(tool),
                                summary: Some(summary),
                                cwd,
                                path,
                            },
                        )?;
                    }
                    ProviderEvent::ToolActivityEnd { id, output, ok } => {
                        if !output.is_empty() {
                            self.emit(
                                session,
                                Event::ToolOutput {
                                    call_id: id.clone(),
                                    chunk: output,
                                },
                            )?;
                        }
                        self.emit(
                            session,
                            Event::ToolFinished {
                                call_id: id,
                                status: if ok {
                                    harness_proto::ToolStatus::Ok
                                } else {
                                    harness_proto::ToolStatus::Failed
                                },
                                link: None,
                            },
                        )?;
                    }
                    ProviderEvent::Usage(usage) => {
                        self.emit(session, Event::UsageUpdated { usage })?;
                    }
                    ProviderEvent::Stop(_) => break,
                }
            }

            let tool_calls: Vec<ToolCall> = call_order
                .iter()
                .filter_map(|id| calls.get(id).cloned())
                .collect();

            // No tools requested → finalize the turn.
            if tool_calls.is_empty() {
                if !assistant_text.is_empty() {
                    self.emit(
                        session,
                        Event::AssistantMessage {
                            content: assistant_text,
                        },
                    )?;
                }
                return Ok(());
            }

            // Persist the assistant's text (if any) and record the assistant tool turn
            // in the in-memory history for the follow-up model call.
            if !assistant_text.is_empty() {
                self.emit(
                    session,
                    Event::AssistantMessage {
                        content: assistant_text.clone(),
                    },
                )?;
            }
            messages.push(Message::assistant_tools(assistant_text, tool_calls.clone()));

            // Execute each requested tool through the gate, threading results back.
            for call in tool_calls {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let result = self
                    .dispatch_tool(session, &call, &policy, rehearsal)
                    .await?;
                messages.push(Message::tool_result(&call.id, result));
            }
            // Loop: let the model continue with the tool results.
        }

        // Hit the iteration cap.
        self.emit(
            session,
            Event::AssistantMessage {
                content: "(stopped: reached the tool-iteration limit for this turn)".into(),
            },
        )?;
        Ok(())
    }

    /// Classify, gate, and (if allowed) execute a single tool call. Returns the textual
    /// result to feed back to the model.
    async fn dispatch_tool(
        &self,
        session: &str,
        call: &ToolCall,
        policy: &ToolPolicy,
        rehearsal: bool,
    ) -> Result<String> {
        let args: serde_json::Value =
            serde_json::from_str(&call.arguments).unwrap_or_else(|_| serde_json::json!({}));
        let scope = derive_scope(&call.name, &args);

        // Progressive trust: a standing grant on this (tool, scope) overrides the policy
        // class — `auto` skips the prompt, `forbid` is a revoke (§7.3).
        let trust = self.inner.store.find_trust(&call.name, &scope)?;
        let class = match trust {
            Some(ApprovalClass::Auto) => ApprovalClass::Auto,
            Some(ApprovalClass::Forbid) => ApprovalClass::Forbid,
            _ => policy.effective_class(&call.name, rehearsal),
        };

        self.emit(
            session,
            Event::ToolRequested {
                call_id: call.id.clone(),
                tool: call.name.clone(),
                args: args.clone(),
                approval_class: class,
            },
        )?;

        // Resolve the gate into a decision.
        let decision = match class {
            ApprovalClass::Forbid => {
                self.emit(
                    session,
                    Event::ToolFinished {
                        call_id: call.id.clone(),
                        status: ToolStatus::Failed,
                        link: None,
                    },
                )?;
                return Ok(format!(
                    "denied: tool `{}` is forbidden by policy",
                    call.name
                ));
            }
            ApprovalClass::Auto => {
                // Auto from a trust grant is worth surfacing so the transcript shows why.
                if trust == Some(ApprovalClass::Auto) {
                    self.emit(
                        session,
                        Event::ToolApproved {
                            call_id: call.id.clone(),
                            by: "trust".into(),
                        },
                    )?;
                }
                Decision::Approved
            }
            ApprovalClass::Notify => Decision::Approved,
            ApprovalClass::Approve => {
                // Auto-approve ("loop") mode runs approve-class calls without prompting.
                if self.inner.auto_approve.lock().unwrap().contains(session) {
                    self.emit(
                        session,
                        Event::ToolApproved {
                            call_id: call.id.clone(),
                            by: "auto".into(),
                        },
                    )?;
                    Decision::Approved
                } else {
                    self.await_approval(session, call, &scope, &args).await?
                }
            }
        };

        if let Decision::Denied { note } = decision {
            // Feed the steering note back to the agent so a denial becomes a correction.
            return Ok(match note {
                Some(n) => format!("denied by user (tool `{}`): {n}", call.name),
                None => format!("denied by user: {}", call.name),
            });
        }

        // Execute.
        self.emit(
            session,
            Event::ToolStarted {
                call_id: call.id.clone(),
                tool: None,
                summary: None,
                cwd: None,
                path: None,
            },
        )?;
        // `swarm.spawn` is executed here, not in the hub: it creates and drives child
        // sessions, which needs the `Runtime`. Everything else routes to the tool hub.
        let outcome = if call.name == SWARM_SPAWN_TOOL {
            self.run_swarm_spawn(session, &call.id, &args).await?
        } else {
            self.inner.tools.call(&call.name, &args).await?
        };
        self.emit(
            session,
            Event::ToolOutput {
                call_id: call.id.clone(),
                chunk: outcome.content.clone(),
            },
        )?;
        self.emit(
            session,
            Event::ToolFinished {
                call_id: call.id.clone(),
                status: outcome.status,
                link: outcome.link,
            },
        )?;
        Ok(outcome.content)
    }

    /// Execute a `swarm.spawn`: create one child session per task (inheriting the
    /// parent's provider + preset), run them all in parallel as headless workers, stream
    /// each result back to the parent as it lands, and return the aggregate. Children are
    /// real sessions — they show up in the session list and can be opened afterwards.
    async fn run_swarm_spawn(
        &self,
        parent: &str,
        call_id: &str,
        args: &serde_json::Value,
    ) -> Result<crate::tool::ToolOutcome> {
        use crate::tool::ToolOutcome;

        let tasks: Vec<String> = args
            .get("tasks")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str().map(str::to_string))
                    .filter(|s| !s.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if tasks.is_empty() {
            return Ok(ToolOutcome::failed(
                "swarm.spawn: `tasks` must be a non-empty array of prompt strings",
            ));
        }
        let dropped = tasks.len().saturating_sub(MAX_SWARM_CHILDREN);
        let tasks: Vec<String> = tasks.into_iter().take(MAX_SWARM_CHILDREN).collect();

        // Children inherit the parent's provider + preset (so the same allowlist applies).
        let meta = self
            .inner
            .store
            .list_sessions()?
            .into_iter()
            .find(|s| s.id == parent)
            .ok_or_else(|| CoreError::UnknownSession(parent.to_string()))?;
        let provider = meta.provider;
        let preset = (meta.tool_policy != "default").then_some(meta.tool_policy);

        // Create all children up front so their ids are known and they appear in the list.
        let mut children: Vec<(usize, String, String)> = Vec::with_capacity(tasks.len());
        for (i, task) in tasks.into_iter().enumerate() {
            let title = format!("swarm: {}", clip(&task, 40));
            let id = self.create_session_with_preset(&title, Some(&provider), preset.as_deref())?;
            // Mark as a worker (blocks recursive spawning) and let it run its own tools
            // unattended — a human already approved the fan-out.
            self.inner.swarm_workers.lock().unwrap().insert(id.clone());
            self.set_auto_approve(&id, true);
            children.push((i, id, task));
        }
        let ids: Vec<&str> = children.iter().map(|(_, id, _)| id.as_str()).collect();
        let mut header = format!("spawned {} agent(s): {}", children.len(), ids.join(", "));
        if dropped > 0 {
            header.push_str(&format!(" (capped — {dropped} task(s) dropped)"));
        }
        self.emit(
            parent,
            Event::ToolOutput {
                call_id: call_id.to_string(),
                chunk: header,
            },
        )?;

        // Run the workers concurrently; emit each result on the parent as it completes.
        let mut futs = FuturesUnordered::new();
        for (idx, id, task) in children {
            let rt = self.clone();
            futs.push(async move {
                let res = rt.run_swarm_child(&id, &task).await;
                (idx, id, res)
            });
        }
        let mut results: Vec<(usize, String, String)> = Vec::new();
        while let Some((idx, id, res)) = futs.next().await {
            let summary = match res {
                Ok(s) => s,
                Err(e) => format!("error: {e}"),
            };
            self.emit(
                parent,
                Event::ToolOutput {
                    call_id: call_id.to_string(),
                    chunk: format!("↳ {id}: {}", clip(&summary, 200)),
                },
            )?;
            results.push((idx, id, summary));
        }

        results.sort_by_key(|(idx, _, _)| *idx);
        let mut content = format!("Swarm of {} agent(s) finished.\n", results.len());
        for (_, id, summary) in &results {
            content.push_str(&format!("\n[{id}]\n{summary}\n"));
        }
        Ok(ToolOutcome::ok(content))
    }

    /// Drive one swarm child to the end of its turn and return its final assistant text.
    async fn run_swarm_child(&self, child: &str, task: &str) -> Result<String> {
        self.handle_user_message(child, task).await?;
        Ok(self
            .last_assistant(child)?
            .unwrap_or_else(|| "(no output)".to_string()))
    }

    /// The most recent assistant message for a session, if any.
    fn last_assistant(&self, session: &str) -> Result<Option<String>> {
        let events = self.inner.store.events_since(session, 0)?;
        Ok(events.into_iter().rev().find_map(|env| match env.event {
            Event::AssistantMessage { content } => Some(content),
            _ => None,
        }))
    }

    /// Emit an approval request and block until a human resolves it or it times out
    /// (timeout = denied, §7.4). Returns whether the call was approved.
    async fn await_approval(
        &self,
        session: &str,
        call: &ToolCall,
        scope: &str,
        args: &serde_json::Value,
    ) -> Result<Decision> {
        let spec = self.inner.tools.spec(&call.name);
        let (summary, preview) = match &spec {
            Some(s) => summarize(s, args),
            None => (format!("Call unknown tool {}", call.name), None),
        };
        let reversibility = spec
            .map(|s| s.reversibility)
            .unwrap_or(harness_proto::Reversibility::Irreversible);
        let expires_at = (OffsetDateTime::now_utc() + Duration::seconds(APPROVAL_TTL_SECS))
            .format(&Rfc3339)
            .unwrap_or_default();

        let (tx, rx) = oneshot::channel::<Decision>();
        self.inner.pending.lock().unwrap().insert(
            call.id.clone(),
            PendingApproval {
                tx,
                tool: call.name.clone(),
                scope: scope.to_string(),
            },
        );

        self.emit(
            session,
            Event::ToolApprovalRequired {
                call_id: call.id.clone(),
                summary,
                preview,
                reversibility,
                expires_at,
            },
        )?;
        self.emit(
            session,
            Event::AgentStatusChanged {
                status: AgentStatus::WaitingApproval,
            },
        )?;

        let decision = match tokio::time::timeout(
            std::time::Duration::from_secs(APPROVAL_TTL_SECS as u64),
            rx,
        )
        .await
        {
            Ok(Ok(d)) => d,
            // Timed out or resolver dropped → treat as denied.
            _ => {
                self.inner.pending.lock().unwrap().remove(&call.id);
                self.emit(
                    session,
                    Event::ToolDenied {
                        call_id: call.id.clone(),
                        by: "timeout".into(),
                        note: Some("approval expired".into()),
                    },
                )?;
                Decision::Denied {
                    note: Some("approval expired".into()),
                }
            }
        };

        // Back to running regardless of outcome.
        self.emit(
            session,
            Event::AgentStatusChanged {
                status: AgentStatus::Running,
            },
        )?;

        Ok(decision)
    }

    /// Approve a pending tool call (WS `approve` command). Emits `tool.approved` and
    /// unblocks the waiting turn. If `always`, also records a trust grant for this
    /// tool on the call's scope so future matching calls auto-approve (§7.3).
    pub fn approve(&self, session: &str, call_id: &str, by: &str, always: bool) -> Result<()> {
        let pending = self.inner.pending.lock().unwrap().remove(call_id);
        match pending {
            Some(p) => {
                if always {
                    self.inner
                        .store
                        .grant_trust(&p.tool, &p.scope, ApprovalClass::Auto, by)?;
                    self.emit(
                        session,
                        Event::TrustUpdated {
                            tool: p.tool.clone(),
                            scope: p.scope.clone(),
                            class: ApprovalClass::Auto,
                            by: by.to_string(),
                        },
                    )?;
                }
                self.emit(
                    session,
                    Event::ToolApproved {
                        call_id: call_id.to_string(),
                        by: by.to_string(),
                    },
                )?;
                let _ = p.tx.send(Decision::Approved);
                Ok(())
            }
            None => Err(CoreError::Provider(format!(
                "no pending approval for call `{call_id}`"
            ))),
        }
    }

    /// Deny a pending tool call, optionally with a steering note fed back to the agent.
    pub fn deny(&self, session: &str, call_id: &str, by: &str, note: Option<String>) -> Result<()> {
        let pending = self.inner.pending.lock().unwrap().remove(call_id);
        match pending {
            Some(p) => {
                self.emit(
                    session,
                    Event::ToolDenied {
                        call_id: call_id.to_string(),
                        by: by.to_string(),
                        note: note.clone(),
                    },
                )?;
                let _ = p.tx.send(Decision::Denied { note });
                Ok(())
            }
            None => Err(CoreError::Provider(format!(
                "no pending approval for call `{call_id}`"
            ))),
        }
    }

    /// Cancel the in-flight turn for a session: set its cancel flag and deny anything
    /// currently awaiting approval.
    pub fn cancel_turn(&self, session: &str) -> Result<()> {
        if let Some(flag) = self.inner.cancel.lock().unwrap().get(session) {
            flag.store(true, Ordering::Relaxed);
        }
        // Resolve any pending approvals as denied so the turn unwinds.
        let pending_ids: Vec<String> = self.inner.pending.lock().unwrap().keys().cloned().collect();
        for id in pending_ids {
            if let Some(p) = self.inner.pending.lock().unwrap().remove(&id) {
                let _ = p.tx.send(Decision::Denied { note: None });
            }
        }
        // And resolve any pending plans as denied.
        let plan_ids: Vec<String> = self
            .inner
            .pending_plans
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        for id in plan_ids {
            if let Some(tx) = self.inner.pending_plans.lock().unwrap().remove(&id) {
                let _ = tx.send(false);
            }
        }
        Ok(())
    }

    /// Toggle auto-approve ("loop") mode for a session. While on, the gate approves
    /// `approve`-class calls without prompting; `forbid` is still blocked.
    pub fn set_auto_approve(&self, session: &str, enabled: bool) {
        let mut set = self.inner.auto_approve.lock().unwrap();
        if enabled {
            set.insert(session.to_string());
        } else {
            set.remove(session);
        }
    }

    /// Whether auto-approve is on for a session.
    pub fn auto_approve_enabled(&self, session: &str) -> bool {
        self.inner.auto_approve.lock().unwrap().contains(session)
    }

    /// Deterministic plan demo: propose a one-step `fs.read` plan and, if the user
    /// approves the plan, run the step (auto class → no per-step re-prompt). Proves the
    /// propose → resolve → batch-execute path.
    async fn run_plan_demo(&self, session: &str, path: &str) -> Result<()> {
        let path = if path.is_empty() { "plan.txt" } else { path };
        self.emit(
            session,
            Event::UserMessage {
                content: format!("/plan {path}"),
            },
        )?;
        self.emit(
            session,
            Event::AgentStatusChanged {
                status: AgentStatus::Running,
            },
        )?;

        let plan_id = format!("plan_{}", &Uuid::new_v4().simple().to_string()[..8]);
        let steps = vec![harness_proto::PlanStep {
            tool: "fs.read".into(),
            summary: format!("Read {path}"),
            approval_class: ApprovalClass::Auto,
        }];
        let approved = self.propose_plan(session, &plan_id, steps).await?;

        if approved {
            let call = ToolCall {
                id: format!("{plan_id}_step1"),
                name: "fs.read".into(),
                arguments: serde_json::json!({ "path": path }).to_string(),
            };
            let policy = self.session_policy(session);
            let result = self.dispatch_tool(session, &call, &policy, false).await?;
            self.emit(
                session,
                Event::AssistantMessage {
                    content: format!("Plan complete. Read result: {}", result.trim()),
                },
            )?;
        } else {
            self.emit(
                session,
                Event::AssistantMessage {
                    content: "Plan denied; nothing was run.".into(),
                },
            )?;
        }
        self.emit(
            session,
            Event::AgentStatusChanged {
                status: AgentStatus::Idle,
            },
        )?;
        Ok(())
    }

    /// Propose a plan and block until the user resolves it (batch approval, §7.4).
    /// Returns whether the plan was approved.
    async fn propose_plan(
        &self,
        session: &str,
        plan_id: &str,
        steps: Vec<harness_proto::PlanStep>,
    ) -> Result<bool> {
        let (tx, rx) = oneshot::channel::<bool>();
        self.inner
            .pending_plans
            .lock()
            .unwrap()
            .insert(plan_id.to_string(), tx);
        self.emit(
            session,
            Event::PlanProposed {
                plan_id: plan_id.to_string(),
                steps,
            },
        )?;
        self.emit(
            session,
            Event::AgentStatusChanged {
                status: AgentStatus::WaitingApproval,
            },
        )?;
        let approved = matches!(
            tokio::time::timeout(std::time::Duration::from_secs(APPROVAL_TTL_SECS as u64), rx)
                .await,
            Ok(Ok(true))
        );
        self.emit(
            session,
            Event::AgentStatusChanged {
                status: AgentStatus::Running,
            },
        )?;
        Ok(approved)
    }

    /// Resolve a proposed plan (WS `resolve_plan` command).
    pub fn resolve_plan(
        &self,
        session: &str,
        plan_id: &str,
        approve: bool,
        by: &str,
        _note: Option<String>,
    ) -> Result<()> {
        let tx = self.inner.pending_plans.lock().unwrap().remove(plan_id);
        match tx {
            Some(tx) => {
                self.emit(
                    session,
                    Event::PlanResolved {
                        plan_id: plan_id.to_string(),
                        approved: approve,
                        by: by.to_string(),
                    },
                )?;
                let _ = tx.send(approve);
                Ok(())
            }
            None => Err(CoreError::Provider(format!("no pending plan `{plan_id}`"))),
        }
    }

    /// List all trust grants (for `harnessd trust list`).
    pub fn list_trust(&self) -> Result<Vec<crate::store::TrustGrant>> {
        self.inner.store.list_trust()
    }

    /// Revoke a trust grant (for `harnessd trust revoke`).
    pub fn revoke_trust(&self, tool: &str, scope: &str) -> Result<bool> {
        self.inner.store.revoke_trust(tool, scope)
    }

    /// Number of tools currently in the catalog (built-ins + MCP sources).
    pub fn tool_count(&self) -> usize {
        self.inner.tools.catalog().len()
    }

    /// Number of loaded presets.
    pub fn preset_count(&self) -> usize {
        self.inner.presets.len()
    }

    /// Whether the sandboxed workspace directory is writable (a real health signal —
    /// the fs/shell tools need it). Probes by writing and removing a temp marker.
    pub fn workspace_writable(&self) -> bool {
        let dir = &self.inner.config.workspace;
        if std::fs::create_dir_all(dir).is_err() {
            return false;
        }
        let probe = dir.join(".harness-write-probe");
        match std::fs::write(&probe, b"ok") {
            Ok(()) => {
                let _ = std::fs::remove_file(&probe);
                true
            }
            Err(_) => false,
        }
    }

    /// Ensure every configured provider can be built (used by `doctor` / health).
    pub fn validate_providers(&self) -> Vec<(String, Result<()>)> {
        self.all_providers()
            .iter()
            .map(|p| (p.id.clone(), self.build_provider(p).map(|_| ())))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::provider::Role;

    fn test_runtime() -> Runtime {
        let store = Store::open_in_memory().unwrap();
        let mut cfg = Config::demo_default();
        cfg.workspace = std::env::temp_dir().join(format!("harness-rt-{}", std::process::id()));
        // Point at the in-repo preset manifests for the preset test.
        cfg.presets_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("presets");
        Runtime::new(store, cfg)
    }

    #[tokio::test]
    async fn mock_chat_turn_produces_expected_events() {
        let rt = test_runtime();
        let mut rx = rt.subscribe();
        let session = rt.create_session("Test chat", None).unwrap();
        rt.handle_user_message(&session, "hello there")
            .await
            .unwrap();

        let mut kinds = Vec::new();
        while let Ok(env) = rx.try_recv() {
            kinds.push(env.event.type_tag());
        }
        assert!(kinds.contains(&"user.message"));
        assert!(kinds.contains(&"assistant.delta"));
        assert!(kinds.contains(&"assistant.message"));
        assert!(kinds.contains(&"usage.updated"));

        let history = rt.history(&session).unwrap();
        assert_eq!(history[0].role, Role::User);
        assert!(history.iter().any(|m| m.role == Role::Assistant));
    }

    #[tokio::test]
    async fn tool_call_gates_on_approval_then_executes() {
        let rt = test_runtime();
        let session = rt.create_session("Tool test", None).unwrap();

        // Graduate out of rehearsal so classification is exercised directly.
        rt.inner.graduated.lock().unwrap().insert(session.clone());

        // Drive the deterministic tool path: write a file (fs.write => Approve class).
        let rt2 = rt.clone();
        let sess2 = session.clone();
        let turn = tokio::spawn(async move {
            rt2.handle_user_message(
                &sess2,
                r#"/tool fs.write {"path":"out.txt","content":"hi from tool"}"#,
            )
            .await
        });

        // Wait for the approval request to appear, then approve it.
        let mut rx = rt.subscribe();
        let mut approved = false;
        for _ in 0..200 {
            if let Ok(env) = rx.try_recv() {
                if let Event::ToolApprovalRequired { call_id, .. } = &env.event {
                    rt.approve(&session, call_id, "test-device", false).unwrap();
                    approved = true;
                    break;
                }
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        assert!(approved, "expected a ToolApprovalRequired event");
        turn.await.unwrap().unwrap();

        // The full log should show the gated lifecycle and a successful finish.
        let kinds: Vec<_> = rt
            .store()
            .events_since(&session, 0)
            .unwrap()
            .into_iter()
            .map(|e| e.event.type_tag())
            .collect();
        assert!(kinds.contains(&"tool.requested"));
        assert!(kinds.contains(&"tool.approval_required"));
        assert!(kinds.contains(&"tool.approved"));
        assert!(kinds.contains(&"tool.started"));
        assert!(kinds.contains(&"tool.finished"));

        // And the file was actually written into the workspace.
        let path = rt.config().workspace.join("out.txt");
        assert_eq!(std::fs::read_to_string(path).unwrap(), "hi from tool");
    }

    #[tokio::test]
    async fn denied_tool_does_not_execute() {
        let rt = test_runtime();
        let session = rt.create_session("Deny test", None).unwrap();
        rt.inner.graduated.lock().unwrap().insert(session.clone());

        let rt2 = rt.clone();
        let sess2 = session.clone();
        let turn = tokio::spawn(async move {
            rt2.handle_user_message(
                &sess2,
                r#"/tool fs.write {"path":"nope.txt","content":"should not exist"}"#,
            )
            .await
        });

        let mut rx = rt.subscribe();
        for _ in 0..200 {
            if let Ok(env) = rx.try_recv() {
                if let Event::ToolApprovalRequired { call_id, .. } = &env.event {
                    rt.deny(&session, call_id, "test-device", Some("wrong file".into()))
                        .unwrap();
                    break;
                }
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        turn.await.unwrap().unwrap();

        let kinds: Vec<_> = rt
            .store()
            .events_since(&session, 0)
            .unwrap()
            .into_iter()
            .map(|e| e.event.type_tag())
            .collect();
        assert!(kinds.contains(&"tool.denied"));
        assert!(
            !kinds.contains(&"tool.started"),
            "denied tool must not start"
        );
        assert!(!rt.config().workspace.join("nope.txt").exists());
    }

    /// `swarm.spawn` creates one real child session per task, runs each, and streams the
    /// results back to the parent.
    #[tokio::test]
    async fn swarm_spawn_fans_out_to_child_sessions() {
        let rt = test_runtime();
        let parent = rt.create_session("Boss", None).unwrap();
        rt.inner.graduated.lock().unwrap().insert(parent.clone());
        rt.set_auto_approve(&parent, true); // approve the fan-out without a human

        let before = rt.store().list_sessions().unwrap().len();
        rt.handle_user_message(
            &parent,
            r#"/tool swarm.spawn {"tasks": ["do alpha", "do beta"]}"#,
        )
        .await
        .unwrap();

        // Two child sessions were created, titled "swarm: …".
        let sessions = rt.store().list_sessions().unwrap();
        assert_eq!(sessions.len(), before + 2);
        let workers: Vec<_> = sessions
            .iter()
            .filter(|s| s.title.starts_with("swarm:"))
            .collect();
        assert_eq!(workers.len(), 2);

        // Each worker ran a turn and produced an assistant message (mock provider).
        for w in &workers {
            assert!(
                rt.last_assistant(&w.id).unwrap().is_some(),
                "worker {} should have produced output",
                w.id
            );
        }

        // The parent transcript shows the fan-out header + per-child results as tool output.
        let outputs: Vec<String> = rt
            .store()
            .events_since(&parent, 0)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.event {
                Event::ToolOutput { chunk, .. } => Some(chunk),
                _ => None,
            })
            .collect();
        assert!(
            outputs.iter().any(|o| o.contains("spawned 2 agent(s)")),
            "expected a spawn header in parent output; got {outputs:?}"
        );
    }

    /// A swarm worker is not offered `swarm.spawn`, so fan-out can't recurse.
    #[tokio::test]
    async fn swarm_workers_cannot_recurse() {
        let rt = test_runtime();
        let worker = rt.create_session("Worker", None).unwrap();
        rt.inner
            .swarm_workers
            .lock()
            .unwrap()
            .insert(worker.clone());

        // The offered catalog for a worker excludes swarm.spawn (guards against a spawn
        // storm), while a normal session is offered it.
        let normal = rt.create_session("Normal", None).unwrap();
        let offers_spawn = |sess: &str| {
            let policy = rt.session_policy(sess);
            let is_worker = rt.inner.swarm_workers.lock().unwrap().contains(sess);
            rt.inner
                .tools
                .catalog()
                .into_iter()
                .filter(|t| policy.classify(&t.name) != ApprovalClass::Forbid)
                .filter(|t| !(is_worker && t.name == SWARM_SPAWN_TOOL))
                .any(|t| t.name == SWARM_SPAWN_TOOL)
        };
        assert!(offers_spawn(&normal), "a normal session can spawn");
        assert!(!offers_spawn(&worker), "a worker must not be able to spawn");
    }

    /// Approving with `always` records a trust grant; the next matching call auto-runs.
    #[tokio::test]
    async fn approve_always_grants_trust_and_auto_approves_next_time() {
        let rt = test_runtime();
        let session = rt.create_session("Trust test", None).unwrap();
        rt.inner.graduated.lock().unwrap().insert(session.clone());
        let _ = std::fs::create_dir_all(&rt.config().workspace);

        // First call: approve with always=true.
        let msg = r#"/tool fs.write {"path":"trusted.txt","content":"one"}"#;
        let (rt2, s2) = (rt.clone(), session.clone());
        let turn = tokio::spawn(async move { rt2.handle_user_message(&s2, msg).await });
        let mut rx = rt.subscribe();
        for _ in 0..200 {
            if let Ok(env) = rx.try_recv() {
                if let Event::ToolApprovalRequired { call_id, .. } = &env.event {
                    rt.approve(&session, call_id, "dev", true).unwrap();
                    break;
                }
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        turn.await.unwrap().unwrap();

        // A trust grant now exists for fs.write on this path scope.
        let scope = super::derive_scope("fs.write", &serde_json::json!({"path":"trusted.txt"}));
        assert_eq!(
            rt.store().find_trust("fs.write", &scope).unwrap(),
            Some(harness_proto::ApprovalClass::Auto)
        );

        // Second identical call: must NOT emit an approval request (auto-approved).
        rt.handle_user_message(
            &session,
            r#"/tool fs.write {"path":"trusted.txt","content":"two"}"#,
        )
        .await
        .unwrap();

        // Only one approval request across both turns.
        let approvals = rt
            .store()
            .events_since(&session, 0)
            .unwrap()
            .into_iter()
            .filter(|e| e.event.type_tag() == "tool.approval_required")
            .count();
        assert_eq!(approvals, 1, "second call should be auto-approved by trust");
        assert_eq!(
            std::fs::read_to_string(rt.config().workspace.join("trusted.txt")).unwrap(),
            "two"
        );
    }

    /// A proposed plan is approved once, then its step runs.
    #[tokio::test]
    async fn plan_proposed_and_approved_runs_step() {
        let rt = test_runtime();
        let session = rt.create_session("Plan test", None).unwrap();
        rt.inner.graduated.lock().unwrap().insert(session.clone());
        let _ = std::fs::create_dir_all(&rt.config().workspace);
        std::fs::write(rt.config().workspace.join("plan.txt"), "planned content").unwrap();

        let (rt2, s2) = (rt.clone(), session.clone());
        let turn =
            tokio::spawn(async move { rt2.handle_user_message(&s2, "/plan plan.txt").await });

        let mut rx = rt.subscribe();
        for _ in 0..200 {
            if let Ok(env) = rx.try_recv() {
                if let Event::PlanProposed { plan_id, .. } = &env.event {
                    rt.resolve_plan(&session, plan_id, true, "dev", None)
                        .unwrap();
                    break;
                }
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        turn.await.unwrap().unwrap();

        let kinds: Vec<_> = rt
            .store()
            .events_since(&session, 0)
            .unwrap()
            .into_iter()
            .map(|e| e.event.type_tag())
            .collect();
        assert!(kinds.contains(&"plan.proposed"));
        assert!(kinds.contains(&"plan.resolved"));
        assert!(
            kinds.contains(&"tool.finished"),
            "approved plan step should run"
        );
    }

    /// A session bound to a preset enforces that preset's allowlist-first policy.
    #[tokio::test]
    async fn preset_bound_session_uses_preset_policy() {
        let rt = test_runtime();
        assert!(
            rt.preset("repo-assistant").is_some(),
            "expected presets to load from the repo presets/ dir"
        );

        let session = rt
            .create_session_with_preset("Repo work", None, Some("repo-assistant"))
            .unwrap();
        let policy = rt.session_policy(&session);

        assert_eq!(policy.classify("github.list_repos"), ApprovalClass::Auto);
        assert_eq!(
            policy.classify("github.create_pull_request"),
            ApprovalClass::Approve
        );
        assert_eq!(
            policy.classify("github.merge_pull_request"),
            ApprovalClass::Forbid
        );
        // Allowlist-first: undeclared tool is forbidden.
        assert_eq!(policy.classify("github.delete_repo"), ApprovalClass::Forbid);

        // Unknown preset is rejected at creation.
        assert!(rt
            .create_session_with_preset("x", None, Some("nope"))
            .is_err());
    }

    #[test]
    fn health_accessors_report_state() {
        let rt = test_runtime();
        assert!(rt.tool_count() >= 3, "built-in fs.read/fs.write/shell.exec");
        assert!(rt.preset_count() >= 1, "repo bundles presets");
        assert!(rt.workspace_writable(), "temp workspace should be writable");
    }
}
