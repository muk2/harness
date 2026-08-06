//! OpenAI-compatible backend (design doc §3.2 family A + C).
//!
//! One adapter for the whole `chat/completions` family — OpenAI, OpenRouter, Groq, and
//! local **Ollama** — selected by `base_url`. The API key is optional so a local
//! endpoint needs no credential. Streaming deltas and incremental `tool_calls` are
//! mapped onto our neutral [`ProviderEvent`] stream, mirroring the Anthropic backend.

use super::{
    CompletionRequest, Message, Provider, ProviderCaps, ProviderEvent, ProviderId, Role, StopReason,
};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use harness_proto::TokenUsage;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

pub struct OpenAiProvider {
    id: ProviderId,
    model: String,
    api_key: Option<String>,
    base_url: String,
    http: reqwest::Client,
}

impl OpenAiProvider {
    pub fn new(
        id: ProviderId,
        model: String,
        api_key: Option<String>,
        base_url: Option<String>,
    ) -> Self {
        OpenAiProvider {
            id,
            model,
            api_key,
            base_url: base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
            http: reqwest::Client::new(),
        }
    }

    fn build_body(&self, req: &CompletionRequest) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        if let Some(sys) = &req.system {
            messages.push(json!({ "role": "system", "content": sys }));
        }
        messages.extend(req.messages.iter().map(render_message));

        let mut body = json!({
            "model": if req.model.is_empty() { &self.model } else { &req.model },
            "stream": true,
            "stream_options": { "include_usage": true },
            "messages": messages,
        });
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
        if !req.tools.is_empty() {
            body["tools"] = Value::Array(
                req.tools
                    .iter()
                    .map(|t| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": t.name,
                                "description": t.description,
                                "parameters": t.input_schema,
                            }
                        })
                    })
                    .collect(),
            );
        }
        body
    }
}

/// Render one neutral message as an OpenAI `chat/completions` message object.
fn render_message(m: &Message) -> Value {
    match m.role {
        Role::User => json!({ "role": "user", "content": m.content }),
        Role::Assistant => {
            if m.tool_calls.is_empty() {
                json!({ "role": "assistant", "content": m.content })
            } else {
                let tool_calls: Vec<Value> = m
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        json!({
                            "id": tc.id,
                            "type": "function",
                            "function": { "name": tc.name, "arguments": tc.arguments }
                        })
                    })
                    .collect();
                json!({ "role": "assistant", "content": m.content, "tool_calls": tool_calls })
            }
        }
        Role::Tool => json!({
            "role": "tool",
            "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
            "content": m.content,
        }),
    }
}

#[async_trait]
impl Provider for OpenAiProvider {
    fn id(&self) -> ProviderId {
        self.id.clone()
    }

    fn capabilities(&self) -> ProviderCaps {
        ProviderCaps {
            tools: true,
            vision: true,
            streaming: true,
            max_context: 128_000,
        }
    }

    async fn complete(
        &self,
        req: CompletionRequest,
    ) -> Result<BoxStream<'static, Result<ProviderEvent>>> {
        let body = self.build_body(&req);
        let mut rb = self
            .http
            .post(format!("{}/chat/completions", self.base_url))
            .header("content-type", "application/json");
        if let Some(key) = &self.api_key {
            rb = rb.bearer_auth(key);
        }
        let resp = rb.json(&body).send().await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreError::Provider(format!("openai {status}: {text}")));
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
                            return;
                        }
                    }
                }
            }
        });

        Ok(ReceiverStream::new(rx).boxed())
    }
}

/// Stateful parser: OpenAI streams tool calls by array `index`, with the id/name only
/// in the first delta and `arguments` accreting across deltas.
#[derive(Default)]
struct SseParser {
    /// tool-call array index -> (id, whether we've emitted ToolCallStart).
    started: HashMap<u64, String>,
}

impl SseParser {
    fn parse_frame(&mut self, frame: &str) -> Vec<ProviderEvent> {
        let mut out = Vec::new();
        for line in frame.lines() {
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                // Some servers omit finish_reason; ensure the stream terminates.
                out.push(ProviderEvent::Stop(StopReason::EndTurn));
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else {
                continue;
            };

            // Usage-only chunk (final, when include_usage is set) has empty choices.
            if let Some(usage) = v.get("usage").filter(|u| !u.is_null()) {
                out.push(ProviderEvent::Usage(TokenUsage {
                    input_tokens: usage
                        .get("prompt_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    output_tokens: usage
                        .get("completion_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    est_cost_usd: None,
                }));
            }

            let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else {
                continue;
            };
            let delta = &choice["delta"];

            if let Some(text) = delta.get("content").and_then(Value::as_str) {
                if !text.is_empty() {
                    out.push(ProviderEvent::TextDelta(text.to_string()));
                }
            }

            if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in tcs {
                    let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0);
                    let func = &tc["function"];
                    // First delta for this index carries the id/name → emit start.
                    let id = match self.started.get(&index) {
                        Some(id) => id.clone(),
                        None => {
                            let id = tc
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("call_{index}"));
                            let name = func
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            self.started.insert(index, id.clone());
                            out.push(ProviderEvent::ToolCallStart {
                                id: id.clone(),
                                name,
                            });
                            id
                        }
                    };
                    if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                        if !args.is_empty() {
                            out.push(ProviderEvent::ToolCallArgsDelta {
                                id,
                                delta: args.to_string(),
                            });
                        }
                    }
                }
            }

            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                // Close any open tool-call blocks before stopping.
                for id in self.started.values() {
                    out.push(ProviderEvent::ToolCallEnd { id: id.clone() });
                }
                self.started.clear();
                out.push(ProviderEvent::Stop(map_finish_reason(reason)));
            }
        }
        out
    }
}

fn map_finish_reason(reason: &str) -> StopReason {
    match reason {
        "stop" => StopReason::EndTurn,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "length" => StopReason::MaxTokens,
        _ => StopReason::EndTurn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_and_stop() {
        let mut p = SseParser::default();
        let a = p.parse_frame(
            r#"data: {"choices":[{"delta":{"content":"Hello"},"finish_reason":null}]}"#,
        );
        assert!(matches!(&a[0], ProviderEvent::TextDelta(t) if t == "Hello"));
        let b = p.parse_frame(r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#);
        assert!(matches!(
            b.last().unwrap(),
            ProviderEvent::Stop(StopReason::EndTurn)
        ));
    }

    #[test]
    fn parses_incremental_tool_call() {
        let mut p = SseParser::default();
        let f1 = p.parse_frame(
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"fs.read","arguments":""}}]}}]}"#,
        );
        assert!(
            matches!(&f1[0], ProviderEvent::ToolCallStart { id, name } if id=="call_1" && name=="fs.read")
        );
        let f2 = p.parse_frame(
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"x\"}"}}]}}]}"#,
        );
        assert!(matches!(&f2[0], ProviderEvent::ToolCallArgsDelta { id, .. } if id=="call_1"));
        let f3 = p.parse_frame(r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#);
        assert!(f3
            .iter()
            .any(|e| matches!(e, ProviderEvent::ToolCallEnd { id } if id=="call_1")));
        assert!(f3
            .iter()
            .any(|e| matches!(e, ProviderEvent::Stop(StopReason::ToolUse))));
    }

    #[test]
    fn parses_usage_chunk() {
        let mut p = SseParser::default();
        let u = p.parse_frame(
            r#"data: {"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#,
        );
        assert!(
            matches!(&u[0], ProviderEvent::Usage(t) if t.input_tokens==10 && t.output_tokens==5)
        );
    }

    #[test]
    fn done_terminates() {
        let mut p = SseParser::default();
        let d = p.parse_frame("data: [DONE]");
        assert!(matches!(d[0], ProviderEvent::Stop(StopReason::EndTurn)));
    }
}
