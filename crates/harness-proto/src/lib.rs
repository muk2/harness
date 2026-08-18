//! # harness-proto
//!
//! The single source of truth for the wire protocol spoken between the harness
//! daemon (`harnessd`) and its thin clients (the Rust TUI and the Swift iOS app).
//!
//! Everything here is `serde`-serializable JSON and is mirrored on the Swift side
//! as `Codable` types. The [`proto-fixtures`](../../proto-fixtures) directory holds
//! golden JSON for every type in both directions; the contract tests in this crate
//! (and in the iOS test suite) round-trip those fixtures so the two implementations
//! can never silently drift. **Any client-visible protocol change starts here and in
//! the fixtures.**
//!
//! ## Layout
//!
//! * [`PROTOCOL_VERSION`] — the integer the handshake negotiates on. The daemon
//!   supports the current version and current − 1.
//! * [`ClientMessage`] — everything a client can send over the WebSocket.
//! * [`ServerMessage`] — everything the daemon can send. Note that live session
//!   activity arrives as [`ServerMessage::Event`] wrapping an [`EventEnvelope`].
//! * [`Event`] — the append-only session event log's payload types (§5.2 of the
//!   design doc). This is *the* core abstraction: the WS stream **is** the log.
//!
//! ## Forward compatibility
//!
//! Clients MUST ignore unknown [`Event`] and [`ServerMessage`] variants rather than
//! erroring, so a newer daemon can add event types without breaking older clients.
//! In Rust that is expressed with `#[serde(other)]` fallbacks.

use serde::{Deserialize, Serialize};

/// The wire protocol version negotiated in the [`ClientMessage::Hello`] /
/// [`ServerMessage::Welcome`] handshake. Bump this whenever an incompatible change
/// lands; the daemon accepts `PROTOCOL_VERSION` and `PROTOCOL_VERSION - 1`.
pub const PROTOCOL_VERSION: u32 = 1;

/// An RFC3339 timestamp string (e.g. `"2026-08-06T14:02:11Z"`). Kept as a `String`
/// on the wire so Swift `Codable` and Rust agree byte-for-byte without a shared
/// date library; parse with [`time::OffsetDateTime`] when you need to compute on it.
pub type Timestamp = String;

/// Monotonic per-session sequence number. Clients resume a stream with
/// [`ClientMessage::Subscribe::from_seq`]; the daemon replays everything with a
/// higher `seq` and then tails live.
pub type Seq = u64;

/// `skip_serializing_if` helper so an omitted `false` bool matches older fixtures.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(b: &bool) -> bool {
    !*b
}

// ---------------------------------------------------------------------------
// Handshake
// ---------------------------------------------------------------------------

/// Client → daemon, first frame on a new WebSocket. See design doc §5.1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    /// Protocol version the client speaks.
    pub protocol: u32,
    /// `"<client>/<semver>"`, e.g. `"ios/0.3.0"` or `"tui/0.1.0"`.
    pub client: String,
    /// Long-lived device token obtained during pairing (§8). Omitted on a unix
    /// socket / same-machine TUI connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_token: Option<String>,
    /// Optional client capabilities, e.g. `["approvals", "push"]`.
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Daemon → client, response to [`Hello`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    /// Negotiated protocol version.
    pub protocol: u32,
    /// `"harnessd/<semver>"`.
    pub daemon: String,
    /// Daemon capabilities the client may rely on.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Minimal identity of the daemon's owner.
    pub user: UserInfo,
}

/// Minimal user identity surfaced to clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserInfo {
    pub name: String,
}

// ---------------------------------------------------------------------------
// Approval classes & tool policy
// ---------------------------------------------------------------------------

/// How a tool call is gated (§4 tool policy, §7 confirmation UX). Presets are
/// allowlist-first: anything not explicitly classed is [`ApprovalClass::Forbid`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalClass {
    /// Read-only: runs without asking.
    Auto,
    /// Execute, then inform the user after the fact.
    Notify,
    /// Block until a human approves (triggers a push).
    Approve,
    /// Never allowed, regardless of what the model asks.
    Forbid,
}

/// How reversible a side effect is; drives the visual treatment on a confirmation
/// card (§7.4). Irreversible actions never get an "always allow" affordance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reversibility {
    Reversible,
    HardToReverse,
    Irreversible,
}

/// High-level state of a session's agent loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Idle,
    Running,
    WaitingApproval,
    Error,
}

// ---------------------------------------------------------------------------
// Token usage
// ---------------------------------------------------------------------------

/// Token accounting surfaced to clients so budgets stay honest (§6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Estimated cost in USD, if the provider exposes pricing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub est_cost_usd: Option<f64>,
}

// ---------------------------------------------------------------------------
// Session event log — the core abstraction (§5.2)
// ---------------------------------------------------------------------------

/// One entry in a session's append-only event log. The WebSocket live stream is a
/// tail of this sequence; a reconnecting client asks for everything after a `seq`
/// and receives replay + live tail seamlessly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub seq: Seq,
    /// Session id, e.g. `"s_9f2c"`.
    pub session: String,
    pub ts: Timestamp,
    pub event: Event,
}

/// The payload of an [`EventEnvelope`]. Serialized with an internal `"type"` tag
/// using the dotted names from the design doc (`"assistant.delta"`, …).
///
/// New variants may be added in newer daemons; clients deserialize unknown types
/// into [`Event::Unknown`] and ignore them (forward compatibility).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Event {
    /// A new session was opened.
    #[serde(rename = "session.created")]
    SessionCreated {
        title: String,
        provider: String,
        tool_policy: String,
    },

    /// A message from the user.
    #[serde(rename = "user.message")]
    UserMessage { content: String },

    /// Streaming assistant text (coalesced when persisted).
    #[serde(rename = "assistant.delta")]
    AssistantDelta { text: String },

    /// Streaming assistant thinking (client-collapsible).
    #[serde(rename = "assistant.thinking")]
    AssistantThinking { text: String },

    /// The final assistant message for a turn (terminal per turn).
    #[serde(rename = "assistant.message")]
    AssistantMessage { content: String },

    /// The model requested a tool call.
    #[serde(rename = "tool.requested")]
    ToolRequested {
        call_id: String,
        tool: String,
        args: serde_json::Value,
        approval_class: ApprovalClass,
    },

    /// A tool call is blocked pending human approval (triggers push).
    #[serde(rename = "tool.approval_required")]
    ToolApprovalRequired {
        call_id: String,
        /// Plain-language action statement, e.g. "Create pull request …".
        summary: String,
        /// Preview payload rendered on the confirmation card, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<ToolPreview>,
        reversibility: Reversibility,
        /// Approval requests expire; expiry resolves as *denied* (§7.4).
        expires_at: Timestamp,
    },

    /// A pending tool call was approved.
    #[serde(rename = "tool.approved")]
    ToolApproved {
        call_id: String,
        /// Device id/name that approved.
        by: String,
    },

    /// A pending tool call was denied, optionally with a steering note fed back to
    /// the agent as a correction.
    #[serde(rename = "tool.denied")]
    ToolDenied {
        call_id: String,
        by: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },

    /// A tool call started executing. The optional fields carry structured context so
    /// clients can render *what* ran and *where* — populated for delegated-CLI activity
    /// (`tool` = "Bash"/"Edit"/…, `summary` = the command or target, `cwd`, `path`).
    /// Omitted on the native gated path (which renders from the earlier `tool.requested`).
    #[serde(rename = "tool.started")]
    ToolStarted {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },

    /// Streaming tool output chunk.
    #[serde(rename = "tool.output")]
    ToolOutput { call_id: String, chunk: String },

    /// A tool call finished.
    #[serde(rename = "tool.finished")]
    ToolFinished {
        call_id: String,
        status: ToolStatus,
        /// Deep link to the produced artifact (PR, draft, commit…), if any (§7.5).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link: Option<String>,
    },

    /// The agent's high-level status changed.
    #[serde(rename = "agent.status")]
    AgentStatusChanged { status: AgentStatus },

    /// Running token usage / cost estimate.
    #[serde(rename = "usage.updated")]
    UsageUpdated { usage: TokenUsage },

    /// A recoverable or fatal session error.
    #[serde(rename = "session.error")]
    SessionError {
        code: String,
        message: String,
        recoverable: bool,
    },

    /// A trust grant changed — "always allow this tool on this scope" (or a revoke),
    /// recorded so it's reviewable/auditable (design doc §7.3, progressive trust).
    #[serde(rename = "trust.updated")]
    TrustUpdated {
        /// Namespaced tool the grant applies to (e.g. `github.create_branch`).
        tool: String,
        /// Scope the grant is bound to (e.g. a repo, a path, or `*`). Trust never
        /// generalizes across scopes.
        scope: String,
        /// The class the tool now resolves to on this scope (`auto` = always allow,
        /// `forbid` = revoked).
        class: ApprovalClass,
        /// Device that made the change.
        by: String,
    },

    /// The agent proposed a plan up front — an ordered list of intended actions the
    /// user can approve once (batch approval, §7.4).
    #[serde(rename = "plan.proposed")]
    PlanProposed {
        plan_id: String,
        steps: Vec<PlanStep>,
    },

    /// A proposed plan was approved or denied.
    #[serde(rename = "plan.resolved")]
    PlanResolved {
        plan_id: String,
        approved: bool,
        by: String,
    },

    /// Any event type this client does not understand. Present so older clients
    /// tolerate newer daemons. Never constructed intentionally.
    #[serde(other)]
    Unknown,
}

/// One step in a proposed plan (design doc §5.2 `plan.proposed`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanStep {
    /// Namespaced tool the step will call.
    pub tool: String,
    /// Plain-language description of the step.
    pub summary: String,
    /// How this step is gated when the plan runs.
    pub approval_class: ApprovalClass,
}

/// Outcome of a tool execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Ok,
    Failed,
    Cancelled,
}

/// A structured preview for a confirmation card — never raw JSON args (§7.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolPreview {
    /// A unified diff (file writes, PR diffs).
    Diff { patch: String },
    /// A shell command with its working directory.
    Shell { command: String, cwd: String },
    /// Free text (email body, message content).
    Text { body: String },
}

// ---------------------------------------------------------------------------
// Client -> daemon commands
// ---------------------------------------------------------------------------

/// Everything a client can send over the WebSocket. Serialized with a `"type"` tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// Handshake (first frame).
    Hello(Hello),
    /// Subscribe to a session's event stream, replaying from `from_seq` (0 = all).
    Subscribe { session: String, from_seq: Seq },
    /// Stop receiving a session's events.
    Unsubscribe { session: String },
    /// Send a user message into a session, starting/continuing the agent loop.
    SendMessage { session: String, content: String },
    /// Approve a pending tool call. Set `always` to also record a trust grant for this
    /// tool on the call's scope, so future matching calls auto-approve (§7.3).
    Approve {
        session: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "is_false")]
        always: bool,
    },
    /// Deny a pending tool call, optionally steering the agent.
    Deny {
        session: String,
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Resolve a proposed plan (batch approval, §7.4).
    ResolvePlan {
        session: String,
        plan_id: String,
        approve: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Cancel the in-flight turn.
    CancelTurn { session: String },
    /// Toggle auto-approve ("loop") mode for a session: while on, `approve`-class tool
    /// calls run without prompting. `forbid` is still blocked — structural safety holds.
    SetAutoApprove { session: String, enabled: bool },
}

// ---------------------------------------------------------------------------
// Daemon -> client messages
// ---------------------------------------------------------------------------

/// Everything the daemon can push over the WebSocket. Serialized with a `"type"`
/// tag. Unknown variants deserialize to [`ServerMessage::Unknown`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Handshake response.
    Welcome(Welcome),
    /// A session event (replay or live). This is the bulk of the traffic.
    Event(EventEnvelope),
    /// A protocol-level error not tied to a session (bad handshake, auth failure).
    Error { code: String, message: String },
    /// Acknowledges a command the client sent (best-effort; keyed by nothing in v1).
    Ack { ok: bool },
    /// Forward-compat sink for unknown message types.
    #[serde(other)]
    Unknown,
}

impl Event {
    /// The dotted wire tag for this event (mirrors the `#[serde(rename)]`s). Handy
    /// for logging and the SQLite `event_type` column without re-serializing.
    pub fn type_tag(&self) -> &'static str {
        match self {
            Event::SessionCreated { .. } => "session.created",
            Event::UserMessage { .. } => "user.message",
            Event::AssistantDelta { .. } => "assistant.delta",
            Event::AssistantThinking { .. } => "assistant.thinking",
            Event::AssistantMessage { .. } => "assistant.message",
            Event::ToolRequested { .. } => "tool.requested",
            Event::ToolApprovalRequired { .. } => "tool.approval_required",
            Event::ToolApproved { .. } => "tool.approved",
            Event::ToolDenied { .. } => "tool.denied",
            Event::ToolStarted { .. } => "tool.started",
            Event::ToolOutput { .. } => "tool.output",
            Event::ToolFinished { .. } => "tool.finished",
            Event::AgentStatusChanged { .. } => "agent.status",
            Event::UsageUpdated { .. } => "usage.updated",
            Event::SessionError { .. } => "session.error",
            Event::TrustUpdated { .. } => "trust.updated",
            Event::PlanProposed { .. } => "plan.proposed",
            Event::PlanResolved { .. } => "plan.resolved",
            Event::Unknown => "unknown",
        }
    }
}

// ---------------------------------------------------------------------------
// Pairing (§8)
// ---------------------------------------------------------------------------

/// Payload encoded in the pairing QR code that `harnessd pair` renders. The client
/// scans it, then `POST`s `code` to `endpoint`'s `/v1/pair/complete` to exchange it
/// for a long-lived device token. This is a bootstrap artifact (a QR blob), not a
/// WebSocket frame, so it is covered by unit tests rather than the wire fixtures —
/// but it is still a client contract and lives here with a Swift mirror.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingPayload {
    /// Base URL of the daemon as reachable by the client (e.g. a Tailscale address),
    /// with no trailing slash — e.g. `"http://100.113.110.34:8787"`.
    pub endpoint: String,
    /// One-time pairing code (5-minute TTL) to hand to `/v1/pair/complete`.
    pub code: String,
}

#[cfg(test)]
mod pairing_tests {
    use super::*;

    #[test]
    fn pairing_payload_round_trips() {
        let p = PairingPayload {
            endpoint: "http://100.113.110.34:8787".into(),
            code: "12345678".into(),
        };
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(
            json,
            r#"{"endpoint":"http://100.113.110.34:8787","code":"12345678"}"#
        );
        let back: PairingPayload = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
    }
}
