//! Preset manifests (design doc §7.1) — the product's front door.
//!
//! A preset bundles instructions, required services, a tool policy, and an optional
//! schedule into a declarative TOML file (shipped under `presets/`, user-copyable into
//! the config dir). Enabling a preset drives setup rather than the other way around:
//! the [`Preset::requirements`] diff produces the connect-this-service checklist, and
//! [`Preset::to_policy`] resolves the allowlist-first `[tool_policy]` table into a real
//! [`ToolPolicy`] the runtime enforces.

use crate::error::{CoreError, Result};
use crate::policy::ToolPolicy;
use harness_proto::ApprovalClass;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// A parsed preset manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preset {
    #[serde(rename = "preset")]
    pub meta: PresetMeta,
    #[serde(default)]
    pub providers: BTreeMap<String, String>,
    #[serde(default)]
    pub services: Vec<PresetService>,
    /// Raw `pattern -> class` table (`default`, `github.list_*`, …).
    #[serde(default)]
    pub tool_policy: BTreeMap<String, String>,
    #[serde(default)]
    pub schedule: Schedule,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetMeta {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// A service (MCP server) a preset requires.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetService {
    /// The MCP server / tool namespace this maps to (e.g. `github`, `shell`).
    pub mcp: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub config_prompts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Schedule {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
}

/// One line of a preset's setup checklist (design doc §7.2).
#[derive(Debug, Clone, Serialize)]
pub struct Requirement {
    pub service: String,
    pub scopes: Vec<String>,
    pub config_prompts: Vec<String>,
    /// Whether a tool source for this namespace is already available.
    pub satisfied: bool,
}

impl Preset {
    /// Parse a preset from a TOML string.
    pub fn from_toml(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(|e| CoreError::Config(format!("preset parse: {e}")))
    }

    /// Load every `*.toml` in a directory. A missing directory yields an empty set so
    /// the daemon still boots.
    pub fn load_dir(dir: &Path) -> Result<Vec<Preset>> {
        let mut out = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(CoreError::Config(format!("reading {}: {e}", dir.display()))),
        };
        for entry in entries {
            let path = entry.map_err(|e| CoreError::Config(e.to_string()))?.path();
            if path.extension().and_then(|s| s.to_str()) == Some("toml") {
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| CoreError::Config(format!("{}: {e}", path.display())))?;
                out.push(Self::from_toml(&text)?);
            }
        }
        out.sort_by(|a, b| a.meta.id.cmp(&b.meta.id));
        Ok(out)
    }

    /// Resolve the `[tool_policy]` table into an enforceable [`ToolPolicy`]. Unknown
    /// class strings are rejected so a typo can't silently widen access.
    pub fn to_policy(&self) -> Result<ToolPolicy> {
        let mut rules = Vec::with_capacity(self.tool_policy.len());
        for (pattern, class) in &self.tool_policy {
            let class = parse_class(class).ok_or_else(|| {
                CoreError::Config(format!(
                    "preset `{}`: unknown approval class `{class}` for `{pattern}`",
                    self.meta.id
                ))
            })?;
            rules.push((pattern.clone(), class));
        }
        Ok(ToolPolicy::from_rules(rules))
    }

    /// Diff the preset's required services against the tool namespaces currently
    /// available, producing the setup checklist (§7.2).
    pub fn requirements(&self, available_namespaces: &[String]) -> Vec<Requirement> {
        self.services
            .iter()
            .map(|s| Requirement {
                service: s.mcp.clone(),
                scopes: s.scopes.clone(),
                config_prompts: s.config_prompts.clone(),
                satisfied: available_namespaces.iter().any(|n| n == &s.mcp),
            })
            .collect()
    }
}

/// Parse a tool-policy class string (matches [`ApprovalClass`]'s serde names).
pub fn parse_class(s: &str) -> Option<ApprovalClass> {
    match s {
        "auto" => Some(ApprovalClass::Auto),
        "notify" => Some(ApprovalClass::Notify),
        "approve" => Some(ApprovalClass::Approve),
        "forbid" => Some(ApprovalClass::Forbid),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO_ASSISTANT: &str = r#"
[preset]
id = "repo-assistant"
name = "Repo assistant"
description = "Works on issues, opens PRs, runs tests. Never merges."

[[services]]
mcp = "github"
scopes = ["repo:read", "pull_request:write"]
config_prompts = ["Which repositories?"]

[[services]]
mcp = "shell"

[tool_policy]
default = "forbid"
"github.list_*" = "auto"
"shell.exec" = "approve"
"github.create_pull_request" = "approve"
"github.merge_pull_request" = "forbid"
"#;

    #[test]
    fn parses_and_resolves_policy() {
        let p = Preset::from_toml(REPO_ASSISTANT).unwrap();
        assert_eq!(p.meta.id, "repo-assistant");
        let policy = p.to_policy().unwrap();
        assert_eq!(policy.classify("github.list_repos"), ApprovalClass::Auto);
        assert_eq!(
            policy.classify("github.create_pull_request"),
            ApprovalClass::Approve
        );
        assert_eq!(
            policy.classify("github.merge_pull_request"),
            ApprovalClass::Forbid
        );
        // Allowlist-first: an undeclared tool is forbidden.
        assert_eq!(policy.classify("github.delete_repo"), ApprovalClass::Forbid);
    }

    #[test]
    fn requirements_diff_marks_available() {
        let p = Preset::from_toml(REPO_ASSISTANT).unwrap();
        let reqs = p.requirements(&["shell".to_string(), "fs".to_string()]);
        let shell = reqs.iter().find(|r| r.service == "shell").unwrap();
        let github = reqs.iter().find(|r| r.service == "github").unwrap();
        assert!(shell.satisfied, "shell is a built-in namespace");
        assert!(!github.satisfied, "github MCP is not connected yet");
    }

    #[test]
    fn rejects_unknown_class() {
        let bad = "[preset]\nid=\"x\"\nname=\"x\"\n[tool_policy]\n\"a.b\" = \"bogus\"\n";
        assert!(Preset::from_toml(bad).unwrap().to_policy().is_err());
    }
}
