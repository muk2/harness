//! The provider layer (design doc §3).
//!
//! One [`Provider`] trait, several backend families behind it. The daemon's runtime
//! only ever sees the neutral schema in this module; each backend adapts to its
//! vendor wire format. Every backend is independently disable-able via config so the
//! system stays resilient to vendor-policy churn.

pub mod anthropic;
pub mod mock;

use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use futures::stream::BoxStream;
use harness_proto::TokenUsage;
use serde::{Deserialize, Serialize};

/// Stable identifier for a configured provider (mirrors [`ProviderConfig::id`]).
pub type ProviderId = String;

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

/// A single message in the conversation, in our own neutral representation. Backends
/// translate this to/from Anthropic `tool_use` blocks, OpenAI `tool_calls`, etc.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

impl Message {
    pub fn user(content: impl Into<String>) -> Self {
        Message {
            role: Role::User,
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Message {
            role: Role::Assistant,
            content: content.into(),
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
    // Tools are threaded here in M2; kept out of the M1 chat path deliberately.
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
        }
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
    ToolCallStart { id: String, name: String },
    ToolCallArgsDelta { id: String, delta: String },
    ToolCallEnd { id: String },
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

/// Build a boxed [`Provider`] from its config entry, reading any API key from the
/// configured env var. Returns [`CoreError::Provider`] if a required key is missing.
pub fn build(cfg: &ProviderConfig) -> Result<Box<dyn Provider>> {
    match cfg.kind {
        ProviderKind::Mock => Ok(Box::new(mock::MockProvider::new(cfg.id.clone()))),
        ProviderKind::Anthropic => {
            let key = resolve_key(cfg)?;
            Ok(Box::new(anthropic::AnthropicProvider::new(
                cfg.id.clone(),
                cfg.model.clone(),
                key,
                cfg.base_url.clone(),
            )))
        }
        ProviderKind::OpenAiCompatible => Err(CoreError::Provider(
            "openai-compatible backend is scaffolded for M3; not yet implemented".into(),
        )),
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
