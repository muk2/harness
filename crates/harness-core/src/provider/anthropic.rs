//! Anthropic Messages API backend (native, API-key family A).
//!
//! Speaks the streaming Messages API (`/v1/messages` with `"stream": true`) and maps
//! its Server-Sent Events onto our neutral [`ProviderEvent`] stream. This is a
//! first-class, always-compliant path: the user supplies their own API key.
//!
//! Supports text streaming (M1) and tool use (M2): the request advertises the tool
//! catalog, `tool_use` content blocks are surfaced as `ToolCallStart/ArgsDelta/End`,
//! and prior tool calls/results in the history are rendered as Anthropic `tool_use` /
//! `tool_result` content blocks.

use super::{
    CompletionRequest, Provider, ProviderCaps, ProviderEvent, ProviderId, Role, StopReason,
};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use harness_proto::TokenUsage;
use serde_json::{json, Value};
use std::collections::HashMap;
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
        let messages: Vec<Value> = req.messages.iter().map(render_message).collect();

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
        if !req.tools.is_empty() {
            body["tools"] = Value::Array(
                req.tools
                    .iter()
                    .map(|t| {
                        json!({
                            "name": super::wire_tool_name(&t.name),
                            "description": t.description,
                            "input_schema": t.input_schema,
                        })
                    })
                    .collect(),
            );
        }
        body
    }
}

/// Render one neutral message as an Anthropic message object.
fn render_message(m: &super::Message) -> Value {
    match m.role {
        Role::User => json!({ "role": "user", "content": m.content }),
        Role::Assistant => {
            if m.tool_calls.is_empty() {
                json!({ "role": "assistant", "content": m.content })
            } else {
                let mut blocks: Vec<Value> = Vec::new();
                if !m.content.is_empty() {
                    blocks.push(json!({ "type": "text", "text": m.content }));
                }
                for tc in &m.tool_calls {
                    let input: Value =
                        serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                    blocks.push(json!({
                        "type": "tool_use", "id": tc.id, "name": super::wire_tool_name(&tc.name), "input": input
                    }));
                }
                json!({ "role": "assistant", "content": blocks })
            }
        }
        Role::Tool => json!({
            "role": "user",
            "content": [ {
                "type": "tool_result",
                "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                "content": m.content,
            } ]
        }),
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

        let (tx, rx) = mpsc::channel::<Result<ProviderEvent>>(64);
        tokio::spawn(async move {
            let mut bytes = resp.bytes_stream();
            let mut buf = String::new();
            let mut parser = SseParser::default();
            while let Some(chunk) = bytes.next().await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(Err(CoreError::Http(e))).await;
                        return;
                    }
                };
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(idx) = buf.find("\n\n") {
                    let frame = buf[..idx].to_string();
                    buf.drain(..idx + 2);
                    for evt in parser.parse_frame(&frame) {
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

/// Stateful SSE parser: tracks the content-block index → tool-call id mapping so
/// `content_block_stop` (which only carries an index) can emit the right `ToolCallEnd`.
#[derive(Default)]
struct SseParser {
    /// block index -> tool_use id (only for tool_use blocks).
    tool_blocks: HashMap<u64, String>,
}

impl SseParser {
    fn parse_frame(&mut self, frame: &str) -> Vec<ProviderEvent> {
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
                Some("content_block_start") => {
                    let index = v.get("index").and_then(Value::as_u64).unwrap_or(0);
                    let block = &v["content_block"];
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let name = super::unwire_tool_name(
                            block.get("name").and_then(Value::as_str).unwrap_or(""),
                        );
                        self.tool_blocks.insert(index, id.clone());
                        out.push(ProviderEvent::ToolCallStart { id, name });
                    }
                }
                Some("content_block_delta") => {
                    let index = v.get("index").and_then(Value::as_u64).unwrap_or(0);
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
                        Some("input_json_delta") => {
                            if let (Some(id), Some(pj)) = (
                                self.tool_blocks.get(&index),
                                delta.get("partial_json").and_then(Value::as_str),
                            ) {
                                out.push(ProviderEvent::ToolCallArgsDelta {
                                    id: id.clone(),
                                    delta: pj.to_string(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
                Some("content_block_stop") => {
                    let index = v.get("index").and_then(Value::as_u64).unwrap_or(0);
                    if let Some(id) = self.tool_blocks.remove(&index) {
                        out.push(ProviderEvent::ToolCallEnd { id });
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
                Some("message_stop") => out.push(ProviderEvent::Stop(StopReason::EndTurn)),
                Some("error") => {
                    let msg = v
                        .get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("unknown anthropic stream error");
                    tracing::warn!(error = msg, "anthropic stream error frame");
                    out.push(ProviderEvent::Stop(StopReason::EndTurn));
                }
                _ => {}
            }
        }
        out
    }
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
        let mut p = SseParser::default();
        let frame = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}";
        let evts = p.parse_frame(frame);
        assert_eq!(evts.len(), 1);
        assert!(matches!(&evts[0], ProviderEvent::TextDelta(t) if t == "Hello"));
    }

    #[test]
    fn parses_tool_use_lifecycle() {
        let mut p = SseParser::default();
        let start = p.parse_frame(
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"call_1\",\"name\":\"fs.read\"}}",
        );
        assert!(
            matches!(&start[0], ProviderEvent::ToolCallStart { id, name } if id=="call_1" && name=="fs.read")
        );
        let delta = p.parse_frame(
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}",
        );
        assert!(matches!(&delta[0], ProviderEvent::ToolCallArgsDelta { id, .. } if id=="call_1"));
        let stop = p.parse_frame("data: {\"type\":\"content_block_stop\",\"index\":0}");
        assert!(matches!(&stop[0], ProviderEvent::ToolCallEnd { id } if id=="call_1"));
    }

    #[test]
    fn parses_message_stop() {
        let mut p = SseParser::default();
        let evts = p.parse_frame("data: {\"type\":\"message_stop\"}");
        assert!(matches!(evts[0], ProviderEvent::Stop(StopReason::EndTurn)));
    }

    #[test]
    fn ignores_unknown_and_done() {
        let mut p = SseParser::default();
        assert!(p.parse_frame("data: [DONE]").is_empty());
        assert!(p.parse_frame("data: {\"type\":\"ping\"}").is_empty());
    }
}
