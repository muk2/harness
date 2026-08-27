//! Tools the agent can call (design doc §4, §7.4).
//!
//! A [`ToolSource`] exposes a namespaced set of tools (`fs.read`, `shell.exec`,
//! `github.create_pull_request`, …) and runs them. The [`ToolHub`] aggregates several
//! sources and routes a call to the right one by namespace. In M2 the only source is
//! the sandboxed [`builtin`] set; an MCP client source (via `rmcp`) plugs in here in
//! M2.5 without the runtime knowing the difference — that is the whole point of the
//! trait.
//!
//! Each tool also carries the metadata a confirmation card needs: a default
//! [`ApprovalClass`] and a [`Reversibility`]. [`summarize`] turns a concrete call into
//! the plain-language action statement + structured preview the clients render — never
//! raw JSON args.

pub mod builtin;
pub mod mcp;
pub mod swarm;

use crate::error::{CoreError, Result};
use async_trait::async_trait;
use harness_proto::{ApprovalClass, Reversibility, ToolPreview, ToolStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Declarative description of one tool, offered to the model and used to build
/// confirmation cards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Namespaced name, `server.tool` (e.g. `fs.read`).
    pub name: String,
    /// One-line description shown to the model.
    pub description: String,
    /// JSON Schema of the arguments object.
    pub input_schema: Value,
    /// Default gating class if a policy doesn't override it.
    pub default_class: ApprovalClass,
    /// How reversible this tool's effect is (drives card treatment).
    pub reversibility: Reversibility,
}

/// The result of executing a tool.
#[derive(Debug, Clone)]
pub struct ToolOutcome {
    /// Textual result fed back to the model and shown in the transcript.
    pub content: String,
    /// Deep link to a produced artifact (PR, file, commit), if any (§7.5).
    pub link: Option<String>,
    pub status: ToolStatus,
}

impl ToolOutcome {
    pub fn ok(content: impl Into<String>) -> Self {
        ToolOutcome {
            content: content.into(),
            link: None,
            status: ToolStatus::Ok,
        }
    }
    pub fn failed(content: impl Into<String>) -> Self {
        ToolOutcome {
            content: content.into(),
            link: None,
            status: ToolStatus::Failed,
        }
    }
    pub fn with_link(mut self, link: impl Into<String>) -> Self {
        self.link = Some(link.into());
        self
    }
}

/// A namespace of tools that can be listed and invoked. Filesystem/shell are built in;
/// MCP servers become sources in a later milestone.
#[async_trait]
pub trait ToolSource: Send + Sync {
    /// The namespace this source owns (the part before the first `.` in tool names).
    fn namespace(&self) -> &str;
    /// The tools this source offers.
    fn tools(&self) -> Vec<ToolSpec>;
    /// Invoke a tool by its **local** name (without the namespace prefix).
    async fn call(&self, local_name: &str, args: &Value) -> Result<ToolOutcome>;
}

/// Aggregates tool sources and routes calls by namespace.
#[derive(Default)]
pub struct ToolHub {
    sources: Vec<Box<dyn ToolSource>>,
}

impl ToolHub {
    pub fn new() -> Self {
        ToolHub {
            sources: Vec::new(),
        }
    }

    pub fn with_source(mut self, source: Box<dyn ToolSource>) -> Self {
        self.sources.push(source);
        self
    }

    /// The full, namespaced tool catalog across all sources.
    pub fn catalog(&self) -> Vec<ToolSpec> {
        self.sources.iter().flat_map(|s| s.tools()).collect()
    }

    /// Look up a tool spec by its full namespaced name.
    pub fn spec(&self, full_name: &str) -> Option<ToolSpec> {
        self.catalog().into_iter().find(|t| t.name == full_name)
    }

    /// Route a namespaced call (`fs.read`) to the owning source.
    pub async fn call(&self, full_name: &str, args: &Value) -> Result<ToolOutcome> {
        let (ns, local) = full_name
            .split_once('.')
            .ok_or_else(|| CoreError::Provider(format!("tool `{full_name}` is not namespaced")))?;
        let source = self
            .sources
            .iter()
            .find(|s| s.namespace() == ns)
            .ok_or_else(|| CoreError::Provider(format!("no tool source for namespace `{ns}`")))?;
        source.call(local, args).await
    }
}

/// Build the plain-language action statement + structured preview for a confirmation
/// card from a concrete call. Hand-written per known tool with a safe generic fallback
/// (design doc §7.4 summary renderers).
pub fn summarize(spec: &ToolSpec, args: &Value) -> (String, Option<ToolPreview>) {
    match spec.name.as_str() {
        "shell.exec" => {
            let cmd = args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let cwd = args
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or(".")
                .to_string();
            (
                format!("Run shell command in {cwd}: {cmd}"),
                Some(ToolPreview::Shell { command: cmd, cwd }),
            )
        }
        "fs.write" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or("?");
            let body = args.get("content").and_then(Value::as_str).unwrap_or("");
            (
                format!("Write {} bytes to {path}", body.len()),
                Some(ToolPreview::Text {
                    body: body.to_string(),
                }),
            )
        }
        "fs.read" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or("?");
            (format!("Read file {path}"), None)
        }
        _ => {
            // Generic fallback: named args + a caution banner, never auto-approvable.
            let pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
            (
                format!("Call {} (unrecognized tool — review carefully)", spec.name),
                Some(ToolPreview::Text { body: pretty }),
            )
        }
    }
}
