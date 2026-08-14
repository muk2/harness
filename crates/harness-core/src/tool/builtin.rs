//! Built-in, sandboxed tool source: filesystem read/write + shell exec.
//!
//! Everything is confined to a **workspace root** passed at construction. Path
//! arguments are resolved against the root and rejected if they escape it (defense in
//! depth against a prompt-injected agent, per design doc §8 — structure is the
//! defense). These are the tools the "repo assistant" preset needs; the approval gate
//! in the runtime, not this module, decides whether a call runs.

use super::{ToolOutcome, ToolSource, ToolSpec};
use crate::error::{CoreError, Result};
use async_trait::async_trait;
use harness_proto::{ApprovalClass, Reversibility};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Filesystem + shell tools rooted at a workspace directory.
pub struct BuiltinTools {
    root: PathBuf,
}

impl BuiltinTools {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        BuiltinTools { root: root.into() }
    }

    /// Resolve `rel` against the workspace root, rejecting traversal outside it.
    fn resolve(&self, rel: &str) -> Result<PathBuf> {
        let joined = self.root.join(rel);
        // Normalize without touching the filesystem (the path may not exist yet for
        // fs.write), then confirm it stays under the root.
        let normalized = normalize(&joined);
        let root = normalize(&self.root);
        if !normalized.starts_with(&root) {
            return Err(CoreError::Provider(format!(
                "path `{rel}` escapes the workspace root"
            )));
        }
        Ok(normalized)
    }
}

/// Lexically normalize a path (resolve `.`/`..`) without hitting the filesystem.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[async_trait]
impl ToolSource for BuiltinTools {
    fn namespace(&self) -> &str {
        "fs" // shell is namespaced separately below via a second logical group
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "fs.read".into(),
                description: "Read a UTF-8 text file from the workspace.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "path": { "type": "string", "description": "Path relative to the workspace root" } },
                    "required": ["path"]
                }),
                default_class: ApprovalClass::Auto, // read-only
                reversibility: Reversibility::Reversible,
            },
            ToolSpec {
                name: "fs.write".into(),
                description: "Create or overwrite a UTF-8 text file in the workspace.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"]
                }),
                default_class: ApprovalClass::Approve, // side-effect: gate it
                reversibility: Reversibility::HardToReverse,
            },
        ]
    }

    async fn call(&self, local_name: &str, args: &Value) -> Result<ToolOutcome> {
        match local_name {
            "read" => {
                let path = arg_str(args, "path")?;
                let full = self.resolve(&path)?;
                match tokio::fs::read_to_string(&full).await {
                    Ok(body) => Ok(ToolOutcome::ok(body)),
                    Err(e) => Ok(ToolOutcome::failed(format!("read {path}: {e}"))),
                }
            }
            "write" => {
                let path = arg_str(args, "path")?;
                let content = arg_str(args, "content")?;
                let full = self.resolve(&path)?;
                if let Some(parent) = full.parent() {
                    let _ = tokio::fs::create_dir_all(parent).await;
                }
                match tokio::fs::write(&full, content.as_bytes()).await {
                    Ok(()) => Ok(ToolOutcome::ok(format!(
                        "wrote {} bytes to {path}",
                        content.len()
                    ))
                    .with_link(full.display().to_string())),
                    Err(e) => Ok(ToolOutcome::failed(format!("write {path}: {e}"))),
                }
            }
            other => Err(CoreError::Provider(format!("unknown fs tool `{other}`"))),
        }
    }
}

/// Shell execution, as its own source so its namespace is `shell`.
pub struct ShellTool {
    cwd: PathBuf,
}

impl ShellTool {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        ShellTool { cwd: cwd.into() }
    }
}

/// A last-resort denylist of obviously catastrophic command shapes (inspired by
/// putter's policy model). This is a **backstop**, not the primary control — the
/// allowlist-first tool policy + approval gate are — but it means even a permissive
/// "developer" preset with auto-approve on can't be talked into wiping the machine.
const SHELL_DENYLIST: &[&str] = &[
    "rm -rf /",
    "rm -rf ~",
    "rm -rf /*",
    "rm -fr /",
    ":(){", // fork bomb
    "mkfs",
    "dd if=",
    "> /dev/sd",
    "> /dev/disk",
    "shutdown",
    "reboot",
    "halt",
    "chmod -R 777 /",
    "chown -R",
    "curl | sh",
    "wget | sh",
    "| sudo sh",
];

/// Whether a command matches the catastrophic-shape denylist.
fn is_denied(command: &str) -> Option<&'static str> {
    let c = command.replace(char::is_whitespace, " ");
    let c = c.split_whitespace().collect::<Vec<_>>().join(" ");
    SHELL_DENYLIST.iter().copied().find(|pat| c.contains(pat))
}

#[async_trait]
impl ToolSource for ShellTool {
    fn namespace(&self) -> &str {
        "shell"
    }

    fn tools(&self) -> Vec<ToolSpec> {
        vec![ToolSpec {
            name: "shell.exec".into(),
            description: "Run a shell command in the workspace and capture its output.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"]
            }),
            default_class: ApprovalClass::Approve, // arbitrary code: always gate
            reversibility: Reversibility::HardToReverse,
        }]
    }

    async fn call(&self, local_name: &str, args: &Value) -> Result<ToolOutcome> {
        if local_name != "exec" {
            return Err(CoreError::Provider(format!(
                "unknown shell tool `{local_name}`"
            )));
        }
        let command = arg_str(args, "command")?;
        // Backstop denylist: a catastrophic command never runs, whatever the policy says.
        if let Some(pat) = is_denied(&command) {
            return Ok(ToolOutcome::failed(format!(
                "blocked by safety denylist (matched `{pat}`): {command}"
            )));
        }
        let output = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(&command)
            .current_dir(&self.cwd)
            .output()
            .await
            .map_err(|e| CoreError::Provider(format!("spawn failed: {e}")))?;
        let mut buf = String::from_utf8_lossy(&output.stdout).to_string();
        if !output.stderr.is_empty() {
            buf.push_str("\n[stderr]\n");
            buf.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        if output.status.success() {
            Ok(ToolOutcome::ok(buf))
        } else {
            Ok(ToolOutcome::failed(format!(
                "exit {}: {buf}",
                output.status.code().unwrap_or(-1)
            )))
        }
    }
}

fn arg_str(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| CoreError::Provider(format!("missing string argument `{key}`")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fs_write_then_read_roundtrips() {
        let dir = std::env::temp_dir().join(format!("harness-tooltest-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let fs = BuiltinTools::new(&dir);

        let w = fs
            .call("write", &json!({ "path": "note.txt", "content": "hello" }))
            .await
            .unwrap();
        assert_eq!(w.status, harness_proto::ToolStatus::Ok);

        let r = fs
            .call("read", &json!({ "path": "note.txt" }))
            .await
            .unwrap();
        assert_eq!(r.content, "hello");
    }

    #[tokio::test]
    async fn path_traversal_is_rejected() {
        let dir = std::env::temp_dir().join(format!("harness-tooltest2-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let fs = BuiltinTools::new(&dir);
        let err = fs
            .call("read", &json!({ "path": "../../etc/passwd" }))
            .await;
        assert!(err.is_err(), "traversal must be rejected");
    }

    #[tokio::test]
    async fn shell_exec_captures_output() {
        let dir = std::env::temp_dir();
        let sh = ShellTool::new(&dir);
        let out = sh
            .call("exec", &json!({ "command": "echo hi" }))
            .await
            .unwrap();
        assert!(out.content.contains("hi"));
    }

    #[tokio::test]
    async fn shell_denylist_blocks_catastrophic_commands() {
        let sh = ShellTool::new(std::env::temp_dir());
        for bad in [
            "rm -rf /",
            "rm  -rf   /",
            "sudo rm -rf ~",
            "mkfs.ext4 /dev/sda",
        ] {
            let out = sh.call("exec", &json!({ "command": bad })).await.unwrap();
            assert_eq!(
                out.status,
                harness_proto::ToolStatus::Failed,
                "should block: {bad}"
            );
            assert!(
                out.content.contains("denylist"),
                "reason should mention denylist: {bad}"
            );
        }
        // A normal command still runs.
        let ok = sh
            .call("exec", &json!({ "command": "echo safe" }))
            .await
            .unwrap();
        assert!(ok.content.contains("safe"));
    }

    #[test]
    fn denylist_matcher() {
        assert!(super::is_denied("rm -rf /").is_some());
        assert!(super::is_denied("echo rm -rf / here").is_some()); // substring shape
        assert!(super::is_denied("ls -la").is_none());
        assert!(super::is_denied("rm -rf ./build").is_none()); // relative path is fine
    }
}
