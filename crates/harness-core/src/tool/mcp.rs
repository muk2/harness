//! MCP client hub (design doc §4) — external services as gated tools.
//!
//! A minimal [Model Context Protocol](https://modelcontextprotocol.io) **stdio** client
//! (JSON-RPC 2.0, newline-delimited) exposed as a [`ToolSource`], so a GitHub / Gmail /
//! filesystem MCP server shows up in the same [`ToolHub`](super::ToolHub) as the
//! built-ins and is subject to the same allowlist-first policy + approval gate. The
//! runtime, policy, and gate need **zero** changes — that is the whole point of the
//! trait.
//!
//! Implemented directly (no `rmcp` dependency) to keep the surface small and testable
//! against a stub server. `http`/streamable transports and MCP OAuth are follow-ups.

use super::{ToolOutcome, ToolSource, ToolSpec};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use harness_proto::{ApprovalClass, Reversibility, ToolStatus};
use serde_json::{json, Value};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::Mutex;

const PROTOCOL_VERSION: &str = "2024-11-05";

/// A connected MCP server exposed as a tool source. Tools are listed once at connect
/// and cached (so the sync [`ToolSource::tools`] can return them); calls are serialized
/// through the child's stdio.
pub struct McpSource {
    namespace: String,
    specs: Vec<ToolSpec>,
    client: Mutex<StdioClient>,
}

impl McpSource {
    /// Spawn `command args…`, perform the MCP handshake, and cache the tool list.
    pub async fn connect(namespace: &str, command: &str, args: &[String]) -> Result<McpSource> {
        let mut client = StdioClient::spawn(command, args)?;
        client.initialize().await?;
        let tools = client.list_tools().await?;
        let specs = tools
            .iter()
            .filter_map(|t| spec_from_descriptor(namespace, t))
            .collect();
        Ok(McpSource {
            namespace: namespace.to_string(),
            specs,
            client: Mutex::new(client),
        })
    }
}

#[async_trait]
impl ToolSource for McpSource {
    fn namespace(&self) -> &str {
        &self.namespace
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.specs.clone()
    }

    async fn call(&self, local_name: &str, args: &Value) -> Result<ToolOutcome> {
        let mut client = self.client.lock().await;
        let result = client
            .request(
                "tools/call",
                json!({ "name": local_name, "arguments": args }),
            )
            .await?;
        // MCP tool result: { content: [ { type: "text", text } ... ], isError? }
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(ToolOutcome {
            content: text,
            link: None,
            status: if is_error {
                ToolStatus::Failed
            } else {
                ToolStatus::Ok
            },
        })
    }
}

/// Map an MCP tool descriptor to our [`ToolSpec`], seeding the approval class from the
/// server's annotations (`readOnlyHint` / `destructiveHint`) where present. When unsure
/// we default to `approve` — allowlist-first policy still governs the final decision.
fn spec_from_descriptor(namespace: &str, t: &Value) -> Option<ToolSpec> {
    let name = t.get("name").and_then(Value::as_str)?;
    let description = t
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let input_schema = t.get("inputSchema").cloned().unwrap_or_else(|| json!({}));
    let ann = t.get("annotations");
    let read_only = ann
        .and_then(|a| a.get("readOnlyHint"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let destructive = ann
        .and_then(|a| a.get("destructiveHint"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (default_class, reversibility) = if read_only {
        (ApprovalClass::Auto, Reversibility::Reversible)
    } else if destructive {
        (ApprovalClass::Approve, Reversibility::Irreversible)
    } else {
        (ApprovalClass::Approve, Reversibility::HardToReverse)
    };
    Some(ToolSpec {
        name: format!("{namespace}.{name}"),
        description,
        input_schema,
        default_class,
        reversibility,
    })
}

/// A newline-delimited JSON-RPC 2.0 client over a child process's stdio.
struct StdioClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<tokio::process::ChildStdout>,
    next_id: u64,
}

impl StdioClient {
    fn spawn(command: &str, args: &[String]) -> Result<StdioClient> {
        let mut child = tokio::process::Command::new(command)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| CoreError::Provider(format!("spawn MCP server `{command}`: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CoreError::Provider("MCP server: no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::Provider("MCP server: no stdout".into()))?;
        Ok(StdioClient {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 0,
        })
    }

    /// Send a JSON-RPC request and await the response with the matching id, skipping any
    /// server-initiated notifications/requests in between.
    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.write_message(&req).await?;

        loop {
            let mut line = String::new();
            let n = self
                .stdout
                .read_line(&mut line)
                .await
                .map_err(|e| CoreError::Provider(format!("MCP read: {e}")))?;
            if n == 0 {
                return Err(CoreError::Provider(
                    "MCP server closed the connection".into(),
                ));
            }
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(line) else {
                continue; // ignore non-JSON log noise
            };
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                continue; // a notification or another message — keep reading
            }
            if let Some(err) = msg.get("error") {
                return Err(CoreError::Provider(format!("MCP error: {err}")));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        self.write_message(&msg).await
    }

    async fn write_message(&mut self, msg: &Value) -> Result<()> {
        let mut line = serde_json::to_string(msg)?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| CoreError::Provider(format!("MCP write: {e}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| CoreError::Provider(format!("MCP flush: {e}")))?;
        Ok(())
    }

    /// MCP handshake: `initialize` then the `notifications/initialized` notification.
    async fn initialize(&mut self) -> Result<()> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "harnessd", "version": env!("CARGO_PKG_VERSION") },
            }),
        )
        .await?;
        self.notify("notifications/initialized", json!({})).await?;
        Ok(())
    }

    /// `tools/list` → the server's tool descriptors.
    async fn list_tools(&mut self) -> Result<Vec<Value>> {
        let result = self.request("tools/list", json!({})).await?;
        Ok(result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }
}

impl Drop for StdioClient {
    fn drop(&mut self) {
        // Best-effort: don't leave the server process running.
        let _ = self.child.start_kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_mapping_uses_annotations() {
        let ns = "github";
        let read = json!({ "name": "list_repos", "description": "list", "inputSchema": {"type":"object"}, "annotations": { "readOnlyHint": true } });
        let spec = spec_from_descriptor(ns, &read).unwrap();
        assert_eq!(spec.name, "github.list_repos");
        assert_eq!(spec.default_class, ApprovalClass::Auto);

        let destructive =
            json!({ "name": "delete_repo", "annotations": { "destructiveHint": true } });
        let spec = spec_from_descriptor(ns, &destructive).unwrap();
        assert_eq!(spec.default_class, ApprovalClass::Approve);
        assert_eq!(spec.reversibility, Reversibility::Irreversible);

        // No annotations → gated by default.
        let plain = json!({ "name": "create_issue" });
        assert_eq!(
            spec_from_descriptor(ns, &plain).unwrap().default_class,
            ApprovalClass::Approve
        );
    }

    /// End-to-end against a stub MCP server (python) speaking stdio JSON-RPC.
    #[tokio::test]
    async fn connects_lists_and_calls_a_stub_server() {
        // Skip gracefully if python3 isn't available.
        if which_python().is_none() {
            eprintln!("skipping MCP stub test: python3 not found");
            return;
        }
        let script = r#"
import sys, json
def send(o): sys.stdout.write(json.dumps(o)+"\n"); sys.stdout.flush()
for line in sys.stdin:
    line=line.strip()
    if not line: continue
    m=json.loads(line)
    mid=m.get("id"); meth=m.get("method")
    if meth=="initialize": send({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":"2024-11-05","capabilities":{}}})
    elif meth=="notifications/initialized": pass
    elif meth=="tools/list": send({"jsonrpc":"2.0","id":mid,"result":{"tools":[{"name":"echo","description":"echo","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":True}}]}})
    elif meth=="tools/call":
        args=m["params"]["arguments"]
        send({"jsonrpc":"2.0","id":mid,"result":{"content":[{"type":"text","text":"echoed: "+args.get("msg","")}]}})
    else: send({"jsonrpc":"2.0","id":mid,"error":{"code":-32601,"message":"no"}})
"#;
        let src = McpSource::connect("test", "python3", &["-c".into(), script.into()])
            .await
            .expect("connect stub MCP server");

        let tools = src.tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "test.echo");
        assert_eq!(tools[0].default_class, ApprovalClass::Auto);

        let out = src.call("echo", &json!({ "msg": "hi" })).await.unwrap();
        assert_eq!(out.status, ToolStatus::Ok);
        assert_eq!(out.content, "echoed: hi");
    }

    fn which_python() -> Option<()> {
        std::env::var("PATH").ok().and_then(|p| {
            std::env::split_paths(&p)
                .any(|d| d.join("python3").is_file())
                .then_some(())
        })
    }
}
