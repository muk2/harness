//! A deterministic in-process provider.
//!
//! It streams back a canned response derived from the last user message, one word at
//! a time, so the whole stack (daemon, TUI, event log, replay) can be exercised with
//! zero credentials and zero network. Also the backbone of the runtime unit tests.

use super::{
    CompletionRequest, Provider, ProviderCaps, ProviderEvent, ProviderId, Role, StopReason,
};
use crate::error::Result;
use async_trait::async_trait;
use futures::stream::{self, BoxStream, StreamExt};
use harness_proto::TokenUsage;

pub struct MockProvider {
    id: ProviderId,
}

impl MockProvider {
    pub fn new(id: ProviderId) -> Self {
        MockProvider { id }
    }
}

#[async_trait]
impl Provider for MockProvider {
    fn id(&self) -> ProviderId {
        self.id.clone()
    }

    fn capabilities(&self) -> ProviderCaps {
        ProviderCaps {
            tools: false,
            vision: false,
            streaming: true,
            max_context: 8192,
        }
    }

    async fn complete(
        &self,
        req: CompletionRequest,
    ) -> Result<BoxStream<'static, Result<ProviderEvent>>> {
        let last_user = req
            .messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| m.content.clone())
            .unwrap_or_default();

        // Deterministic tool-loop hook: a user message of the form
        //   /tool <name> <json-args>
        // makes the mock request that tool (once), so the approval gate and tool loop
        // can be exercised end-to-end with no API key. After the tool runs, the runtime
        // feeds back a Role::Tool result and calls us again — we then reply normally.
        let already_ran_tool = req.messages.iter().any(|m| m.role == Role::Tool);
        if let Some(rest) = last_user.trim().strip_prefix("/tool ") {
            if !already_ran_tool {
                let (name, args) = rest.split_once(' ').unwrap_or((rest, "{}"));
                let id = "call_mock_1".to_string();
                let events = vec![
                    Ok(ProviderEvent::TextDelta("I'll run a tool.".to_string())),
                    Ok(ProviderEvent::ToolCallStart {
                        id: id.clone(),
                        name: name.to_string(),
                    }),
                    Ok(ProviderEvent::ToolCallArgsDelta {
                        id: id.clone(),
                        delta: args.to_string(),
                    }),
                    Ok(ProviderEvent::ToolCallEnd { id }),
                    Ok(ProviderEvent::Stop(StopReason::ToolUse)),
                ];
                return Ok(stream::iter(events).boxed());
            }
        }

        let reply = if already_ran_tool {
            let tool_out = req
                .messages
                .iter()
                .rev()
                .find(|m| m.role == Role::Tool)
                .map(|m| m.content.clone())
                .unwrap_or_default();
            format!("Tool finished. Result: {}", tool_out.trim())
        } else {
            format!(
                "You said: \"{}\". This is a deterministic mock reply from the harness \
                 core so you can exercise the full stack without an API key.",
                last_user.trim()
            )
        };

        let words: Vec<String> = reply.split_inclusive(' ').map(|w| w.to_string()).collect();
        let input_tokens = last_user.split_whitespace().count() as u64;
        let output_tokens = words.len() as u64;

        let mut events: Vec<Result<ProviderEvent>> = words
            .into_iter()
            .map(|w| Ok(ProviderEvent::TextDelta(w)))
            .collect();
        events.push(Ok(ProviderEvent::Usage(TokenUsage {
            input_tokens,
            output_tokens,
            est_cost_usd: Some(0.0),
        })));
        events.push(Ok(ProviderEvent::Stop(StopReason::EndTurn)));

        Ok(stream::iter(events).boxed())
    }
}
