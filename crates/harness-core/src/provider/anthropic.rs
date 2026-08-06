//! Anthropic Messages API backend (native, API-key family A).
//!
//! Speaks the streaming Messages API (`/v1/messages` with `"stream": true`) and maps
//! its Server-Sent Events onto our neutral [`ProviderEvent`] stream. This is a
//! first-class, always-compliant path: the user supplies their own API key.
//!
//! Only text streaming is implemented here (M1). Tool-use blocks are parsed enough to
//! surface `ToolCallStart/ArgsDelta/End` in M2; the scaffolding notes where they slot in.

use super::{
    CompletionRequest, Provider, ProviderCaps, ProviderEvent, ProviderId, Role, StopReason,
};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use harness_proto::TokenUsage;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

const API_VERSION: &str = "2023-06-01";
const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

pub struct AnthropicProvider {
    id: ProviderId,
    model: String,
    api_key: String,
    base_url: String,
    http: reqwest::Client,
}

impl AnthropicProvider {
    pub fn new(id: ProviderId, model: String, api_key: String, base_url: Option<String>) -> Self {
        AnthropicProvider {
            id,
            model,
            api_key,
            base_url: base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
            http: reqwest::Client::new(),
        }
    }

    /// Translate the neutral request into the Anthropic request body.
    fn build_body(&self, req: &CompletionRequest) -> Value {
        let messages: Vec<Value> = req
            .messages
            .iter()
            .map(|m| {
                let role = match m.role {
                    Role::User | Role::Tool => "user",
                    Role::Assistant => "assistant",
                };
                json!({ "role": role, "content": m.content })
            })
            .collect();

        let mut body = json!({
            "model": if req.model.is_empty() { &self.model } else { &req.model },
            "max_tokens": req.max_tokens,
            "stream": true,
            "messages": messages,
        });
        if let Some(sys) = &req.system {
            body["system"] = json!(sys);
        }
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
        body
    }
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn id(&self) -> ProviderId {
        self.id.clone()
    }

    fn capabilities(&self) -> ProviderCaps {
        ProviderCaps {
            tools: true,
            vision: true,
            streaming: true,
            max_context: 200_000,
        }
    }

    async fn complete(
        &self,
        req: CompletionRequest,
    ) -> Result<BoxStream<'static, Result<ProviderEvent>>> {
        let body = self.build_body(&req);
        let resp = self
            .http
            .post(format!("{}/v1/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Provider(format!("anthropic {status}: {text}")));
        }

        // Parse the SSE byte stream in a task; forward ProviderEvents over a channel.
        let (tx, rx) = mpsc::channel::<Result<ProviderEvent>>(64);
        tokio::spawn(async move {
            let mut bytes = resp.bytes_stream();
            let mut buf = String::new();
            while let Some(chunk) = bytes.next().await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(Err(CoreError::Http(e))).await;
                        return;
                    }
                };
                buf.push_str(&String::from_utf8_lossy(&chunk));

                // SSE frames are separated by a blank line. Process complete frames.
                while let Some(idx) = buf.find("\n\n") {
                    let frame = buf[..idx].to_string();
                    buf.drain(..idx + 2);
                    for evt in parse_sse_frame(&frame) {
                        if tx.send(Ok(evt)).await.is_err() {
                            return; // receiver dropped (turn cancelled)
                        }
                    }
                }
            }
        });

        Ok(ReceiverStream::new(rx).boxed())
    }
}

/// Parse a single SSE frame (one `event:`/`data:` block) into zero or more
/// [`ProviderEvent`]s. Anthropic sends a JSON object per `data:` line whose `type`
/// field tells us how to interpret it.
fn parse_sse_frame(frame: &str) -> Vec<ProviderEvent> {
    let mut out = Vec::new();
    for line in frame.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("content_block_delta") => {
                let delta = &v["delta"];
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str) {
                            out.push(ProviderEvent::TextDelta(t.to_string()));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                            out.push(ProviderEvent::ThinkingDelta(t.to_string()));
                        }
                    }
                    // input_json_delta (tool args) is handled in M2.
                    _ => {}
                }
            }
            Some("message_delta") => {
                if let Some(usage) = v.get("usage") {
                    out.push(ProviderEvent::Usage(TokenUsage {
                        input_tokens: usage
                            .get("input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        output_tokens: usage
                            .get("output_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                        est_cost_usd: None,
                    }));
                }
                if let Some(reason) = v
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    out.push(ProviderEvent::Stop(map_stop_reason(reason)));
                }
            }
            Some("message_stop") => {
                out.push(ProviderEvent::Stop(StopReason::EndTurn));
            }
            Some("error") => {
                let msg = v
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown anthropic stream error");
                // Represented as a stop; the runtime already surfaces provider errors
                // from the initial request. A mid-stream error ends the turn.
                tracing::warn!(error = msg, "anthropic stream error frame");
                out.push(ProviderEvent::Stop(StopReason::EndTurn));
            }
            _ => {}
        }
    }
    out
}

fn map_stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" | "stop_sequence" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        _ => StopReason::EndTurn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_delta_frame() {
        let frame = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}";
        let evts = parse_sse_frame(frame);
        assert_eq!(evts.len(), 1);
        assert!(matches!(&evts[0], ProviderEvent::TextDelta(t) if t == "Hello"));
    }

    #[test]
    fn parses_message_stop() {
        let frame = "data: {\"type\":\"message_stop\"}";
        let evts = parse_sse_frame(frame);
        assert!(matches!(evts[0], ProviderEvent::Stop(StopReason::EndTurn)));
    }

    #[test]
    fn ignores_unknown_and_done() {
        assert!(parse_sse_frame("data: [DONE]").is_empty());
        assert!(parse_sse_frame("data: {\"type\":\"ping\"}").is_empty());
    }
}
