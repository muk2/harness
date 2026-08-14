//! Tool policy — allowlist-first gating (design doc §4, §6, §7).
//!
//! A policy maps tool-name patterns to an [`ApprovalClass`]. It is **allowlist-first**:
//! anything not matched is [`ApprovalClass::Forbid`]. This is the structural safety
//! property from §8 — an agent without a matching allow rule *cannot* reach a tool,
//! regardless of what a prompt-injected instruction tells it.
//!
//! Patterns support a single trailing `*` wildcard (`github.list_*`, `fs.*`), matching
//! the preset TOML syntax. The most specific (longest) matching pattern wins, so a
//! blanket `fs.* = "approve"` can coexist with `fs.read = "auto"`.

use harness_proto::ApprovalClass;
use std::collections::BTreeMap;

/// A resolved, in-memory tool policy for a session.
#[derive(Debug, Clone)]
pub struct ToolPolicy {
    /// Pattern -> class. Ordered map for deterministic iteration.
    rules: BTreeMap<String, ApprovalClass>,
    /// Fallback for unmatched tools. Allowlist-first ⇒ `Forbid`.
    default: ApprovalClass,
}

impl Default for ToolPolicy {
    fn default() -> Self {
        ToolPolicy {
            rules: BTreeMap::new(),
            default: ApprovalClass::Forbid,
        }
    }
}

impl ToolPolicy {
    /// Build from a set of `pattern -> class` rules (e.g. parsed from a preset's
    /// `[tool_policy]` table). A `"default"` key sets the fallback.
    pub fn from_rules<I, K>(rules: I) -> Self
    where
        I: IntoIterator<Item = (K, ApprovalClass)>,
        K: Into<String>,
    {
        let mut policy = ToolPolicy::default();
        for (k, v) in rules {
            let k = k.into();
            if k == "default" {
                policy.default = v;
            } else {
                policy.rules.insert(k, v);
            }
        }
        policy
    }

    /// A permissive dev policy: reads auto, everything else needs approval. Used when a
    /// session has no explicit preset. Still never silently runs a side effect.
    pub fn dev_default() -> Self {
        ToolPolicy::from_rules([
            ("default".to_string(), ApprovalClass::Approve),
            ("fs.read".to_string(), ApprovalClass::Auto),
            ("fs.list".to_string(), ApprovalClass::Auto),
        ])
    }

    /// Classify a concrete tool name. Longest matching pattern wins; unmatched ⇒
    /// `default`.
    pub fn classify(&self, tool: &str) -> ApprovalClass {
        let mut best: Option<(usize, ApprovalClass)> = None;
        for (pat, class) in &self.rules {
            if pattern_matches(pat, tool) {
                let specificity = pat.trim_end_matches('*').len();
                if best.map(|(s, _)| specificity > s).unwrap_or(true) {
                    best = Some((specificity, *class));
                }
            }
        }
        best.map(|(_, c)| c).unwrap_or(self.default)
    }

    /// Effective class for a call, applying **rehearsal mode**: on a first run every
    /// non-forbidden side-effectful class is escalated to `approve`, so nothing
    /// irreversible can happen unattended (design doc §7.3). `auto` reads stay auto.
    pub fn effective_class(&self, tool: &str, rehearsal: bool) -> ApprovalClass {
        let base = self.classify(tool);
        if rehearsal {
            match base {
                ApprovalClass::Notify => ApprovalClass::Approve,
                other => other,
            }
        } else {
            base
        }
    }
}

/// Match a pattern with an optional single trailing `*` against a tool name.
fn pattern_matches(pattern: &str, tool: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        tool.starts_with(prefix)
    } else {
        pattern == tool
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_first_forbids_unknown() {
        let p = ToolPolicy::default();
        assert_eq!(
            p.classify("github.merge_pull_request"),
            ApprovalClass::Forbid
        );
    }

    #[test]
    fn longest_pattern_wins() {
        let p = ToolPolicy::from_rules([
            ("default", ApprovalClass::Forbid),
            ("fs.*", ApprovalClass::Approve),
            ("fs.read", ApprovalClass::Auto),
        ]);
        assert_eq!(p.classify("fs.read"), ApprovalClass::Auto);
        assert_eq!(p.classify("fs.write"), ApprovalClass::Approve);
        assert_eq!(p.classify("net.get"), ApprovalClass::Forbid);
    }

    #[test]
    fn rehearsal_escalates_notify_only() {
        let p = ToolPolicy::from_rules([
            ("a.notify", ApprovalClass::Notify),
            ("a.read", ApprovalClass::Auto),
            ("a.approve", ApprovalClass::Approve),
        ]);
        assert_eq!(p.effective_class("a.notify", true), ApprovalClass::Approve);
        assert_eq!(p.effective_class("a.read", true), ApprovalClass::Auto);
        assert_eq!(p.effective_class("a.notify", false), ApprovalClass::Notify);
    }
}
