//! The provider layer (design doc §3).
//!
//! One [`Provider`] trait, several backend families behind it. The daemon's runtime
//! only ever sees the neutral schema in this module; each backend adapts to its
//! vendor wire format. Every backend is independently disable-able via config so the
//! system stays resilient to vendor-policy churn.

pub mod anthropic;
pub mod cli;
pub mod mock;
pub mod openai;

use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use futures::stream::BoxStream;
use harness_proto::TokenUsage;
use serde::{Deserialize, Serialize};

/// Stable identifier for a configured provider (mirrors [`ProviderConfig::id`]).
pub type ProviderId = String;

/// Our tools are namespaced with a dot (`fs.read`, `shell.exec`, `github.list_repos`),
/// but Anthropic and OpenAI function-calling only allow `^[a-zA-Z0-9_-]{1,64}$` — a dot
/// makes the request 400. Backends convert to/from a wire-safe name at the boundary:
/// `fs.read` <-> `fs__read`. Only the first dot is the namespace separator.
pub(crate) fn wire_tool_name(dotted: &str) -> String {
    dotted.replacen('.', "__", 1)
}

/// Inverse of [`wire_tool_name`] — map a provider's tool-call name back to our dotted
/// form so the [`crate::tool::ToolHub`] can route it.
pub(crate) fn unwire_tool_name(wire: &str) -> String {
    wire.replacen("__", ".", 1)
}

/// What a backend can do. Lets the runtime and clients adapt (e.g. hide tool UI for
/// a provider without tool support).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCaps {
    pub tools: bool,
    pub vision: bool,
    pub streaming: bool,
    pub max_context: u32,
}

/// A role in the neutral message schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    /// A tool result being fed back to the model.
    Tool,
}

/// A resolved tool call the assistant asked for, in neutral form. Backends translate
/// this to/from Anthropic `tool_use` blocks, OpenAI `tool_calls`, etc.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    /// Provider-assigned call id, echoed back with the result.
    pub id: String,
    /// Namespaced tool name (`server.tool`, e.g. `fs.read`).
    pub name: String,
    /// JSON-encoded arguments object.
    pub arguments: String,
}

/// A single message in the conversation, in our own neutral representation.
///
/// * A [`Role::Assistant`] message may carry `tool_calls` (the model wants tools run).
/// * A [`Role::Tool`] message carries a `tool_call_id` and the tool's textual result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// Tool calls requested by an assistant turn (empty for plain text).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// For [`Role::Tool`] messages: which call this result answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn user(content: impl Into<String>) -> Self {
        Message {
            role: Role::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Message {
            role: Role::Assistant,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
    /// An assistant turn that requested tool calls.
    pub fn assistant_tools(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Message {
            role: Role::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
        }
    }
    /// A tool result being fed back to the model.
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Message {
            role: Role::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.into()),
        }
    }
}

/// One model turn's worth of input.
#[derive(Debug, Clone)]
pub struct CompletionRequest {
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub model: String,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    /// Tools offered to the model this turn (M2). Empty = plain chat.
    pub tools: Vec<crate::tool::ToolSpec>,
    /// The session is in auto-approve ("loop") mode. For delegated CLI backends this
    /// lets the vendor CLI run its own tools without its interactive permission prompt
    /// (which can't be answered from our non-interactive invocation).
    pub autonomous: bool,
}

impl CompletionRequest {
    /// A plain chat request with sane defaults.
    pub fn chat(model: impl Into<String>, messages: Vec<Message>) -> Self {
        CompletionRequest {
            system: None,
            messages,
            model: model.into(),
            max_tokens: 4096,
            temperature: None,
            tools: Vec::new(),
            autonomous: false,
        }
    }

    /// Attach the tool catalog offered to the model this turn.
    pub fn with_tools(mut self, tools: Vec<crate::tool::ToolSpec>) -> Self {
        self.tools = tools;
        self
    }
}

/// Why a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The model finished its turn normally.
    EndTurn,
    /// The model wants to call one or more tools (M2).
    ToolUse,
    /// Hit the max-tokens limit.
    MaxTokens,
    /// Cancelled by the user / runtime.
    Cancelled,
}

/// Streaming events emitted by a backend during [`Provider::complete`]. Mirrors the
/// design doc's `ProviderEvent`. The runtime translates these into session-log
/// [`harness_proto::Event`]s.
#[derive(Debug, Clone)]
pub enum ProviderEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolCallStart {
        id: String,
        name: String,
    },
    ToolCallArgsDelta {
        id: String,
        delta: String,
    },
    ToolCallEnd {
        id: String,
    },
    /// A tool the provider ran *itself* (delegated CLI) began — informational only, it
    /// does not enter the approval/execution loop (the CLI already ran it).
    ToolActivityStart {
        id: String,
        tool: String,
        summary: String,
        cwd: Option<String>,
        path: Option<String>,
    },
    /// The provider-run tool finished, carrying its captured output.
    ToolActivityEnd {
        id: String,
        output: String,
        ok: bool,
    },
    Usage(TokenUsage),
    Stop(StopReason),
}

/// The single trait every LLM backend implements.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Stable id of this provider instance.
    fn id(&self) -> ProviderId;

    /// What this backend supports.
    fn capabilities(&self) -> ProviderCaps;

    /// Run one model turn, yielding a stream of [`ProviderEvent`]s ending in
    /// [`ProviderEvent::Stop`].
    async fn complete(
        &self,
        req: CompletionRequest,
    ) -> Result<BoxStream<'static, Result<ProviderEvent>>>;
}

/// Build a boxed [`Provider`] from its config entry. `api_key` (from the secret store)
/// takes precedence over the configured `api_key_env`. Returns [`CoreError::Provider`]
/// if a required key is missing.
pub fn build(cfg: &ProviderConfig, api_key: Option<String>) -> Result<Box<dyn Provider>> {
    match cfg.kind {
        ProviderKind::Mock => Ok(Box::new(mock::MockProvider::new(cfg.id.clone()))),
        ProviderKind::Anthropic => {
            let key = match api_key {
                Some(k) => k,
                None => resolve_key(cfg)?,
            };
            Ok(Box::new(anthropic::AnthropicProvider::new(
                cfg.id.clone(),
                cfg.model.clone(),
                key,
                cfg.base_url.clone(),
            )))
        }
        ProviderKind::OpenAiCompatible => {
            // Key is optional: local endpoints (Ollama) need none. A configured
            // `api_key_env` that is unset is still an error (likely a misconfig).
            let key = match api_key {
                Some(k) => Some(k),
                None => resolve_key_optional(cfg)?,
            };
            Ok(Box::new(openai::OpenAiProvider::new(
                cfg.id.clone(),
                cfg.model.clone(),
                key,
                cfg.base_url.clone(),
            )))
        }
        ProviderKind::ClaudeCli => Ok(Box::new(cli::CliProvider::new(
            cfg.id.clone(),
            cfg.model.clone(),
            cfg.command.clone().unwrap_or_else(|| {
                cli::CliProvider::default_command(cli::CliKind::ClaudeCode).into()
            }),
            cli::CliKind::ClaudeCode,
            cfg.extra_args.clone(),
        ))),
        ProviderKind::CodexCli => Ok(Box::new(cli::CliProvider::new(
            cfg.id.clone(),
            cfg.model.clone(),
            cfg.command
                .clone()
                .unwrap_or_else(|| cli::CliProvider::default_command(cli::CliKind::Codex).into()),
            cli::CliKind::Codex,
            cfg.extra_args.clone(),
        ))),
    }
}

fn resolve_key(cfg: &ProviderConfig) -> Result<String> {
    let var = cfg.api_key_env.as_deref().ok_or_else(|| {
        CoreError::Provider(format!("provider `{}` has no api_key_env set", cfg.id))
    })?;
    std::env::var(var).map_err(|_| {
        CoreError::Provider(format!(
            "env var `{var}` for provider `{}` is unset",
            cfg.id
        ))
    })
}

/// Like [`resolve_key`] but returns `None` when no `api_key_env` is configured (e.g.
/// a local Ollama server). A configured-but-unset env var is still an error.
fn resolve_key_optional(cfg: &ProviderConfig) -> Result<Option<String>> {
    match cfg.api_key_env.as_deref() {
        None => Ok(None),
        Some(_) => resolve_key(cfg).map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::{unwire_tool_name, wire_tool_name};

    #[test]
    fn tool_names_round_trip_to_api_safe_form() {
        for name in ["fs.read", "shell.exec", "github.list_repos", "fs.write"] {
            let wire = wire_tool_name(name);
            assert!(!wire.contains('.'), "{wire} must be dot-free for the API");
            assert!(wire
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
            assert_eq!(
                unwire_tool_name(&wire),
                name,
                "round-trip must restore the dotted name"
            );
        }
    }
}
