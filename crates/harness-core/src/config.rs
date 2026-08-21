//! Daemon configuration (`harnessd.toml`).
//!
//! Loaded once at startup. Secrets (API keys) are **not** stored here in production —
//! they live in the OS keyring / age file (§8). For M1 an `api_key_env` field lets a
//! provider read its key from an environment variable, which keeps secrets out of the
//! config file while the keyring integration is still a scaffold.

use crate::error::{CoreError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Top-level daemon config.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    /// Configured LLM providers, keyed by id.
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    /// Role -> provider-id routing (`main`, `fast`, …). See design doc §3.4.
    #[serde(default)]
    pub roles: RoleMap,
    /// Owner display name surfaced in the handshake.
    #[serde(default = "default_user_name")]
    pub user_name: String,
    /// Root directory the built-in fs/shell tools are sandboxed to (design doc §8).
    /// Relative paths resolve against the config dir.
    #[serde(default = "default_workspace")]
    pub workspace: PathBuf,
    /// Directory of preset manifests (`*.toml`). Defaults to `presets` next to the
    /// binary / config; user copies live in the config dir.
    #[serde(default = "default_presets_dir")]
    pub presets_dir: PathBuf,
    /// MCP servers to connect as tool sources (design doc §4). Each becomes a tool
    /// namespace (`<id>.<tool>`) gated by the same allowlist-first policy.
    #[serde(default)]
    pub services: Vec<ServiceConfig>,
}

/// An MCP server the daemon connects as a tool source.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceConfig {
    /// Namespace for this server's tools (e.g. `github` → `github.list_repos`).
    pub id: String,
    /// Transport. Only `stdio` is implemented; `http` is a documented follow-up.
    #[serde(default = "default_transport")]
    pub transport: String,
    /// The server command to spawn (stdio transport).
    pub command: String,
    /// Arguments for the server command.
    #[serde(default)]
    pub args: Vec<String>,
    /// Kill-switch, like providers.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_transport() -> String {
    "stdio".to_string()
}

fn default_presets_dir() -> PathBuf {
    PathBuf::from("presets")
}

fn default_user_name() -> String {
    "user".to_string()
}

fn default_workspace() -> PathBuf {
    PathBuf::from("workspace")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Address to bind. Defaults to loopback; production binds the Tailscale iface.
    #[serde(default = "default_bind")]
    pub bind: String,
    /// SQLite database path. Relative paths resolve against the config dir.
    #[serde(default = "default_db_path")]
    pub db_path: PathBuf,
    /// When true, every client must present a valid paired device token (§8). Default
    /// false: trust the loopback/Tailscale boundary until pairing is set up.
    #[serde(default)]
    pub require_pairing: bool,
    /// When true, every session starts in auto-approve ("loop") mode: `approve`-class
    /// tool calls run without prompting and delegated CLIs get autonomy. The allowlist
    /// floor is unchanged — `forbid` tools are still denied. Default false. This is the
    /// unattended/headless switch for a daemon you fully trust (e.g. delegating to a
    /// logged-in `claude` CLI); per-session `set_auto_approve` still layers on top.
    #[serde(default)]
    pub auto_approve: bool,
}

fn default_bind() -> String {
    "127.0.0.1:8787".to_string()
}
fn default_db_path() -> PathBuf {
    PathBuf::from("harness.db")
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: default_bind(),
            db_path: default_db_path(),
            require_pairing: false,
            auto_approve: false,
        }
    }
}

/// A single provider entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Stable id referenced by roles and sessions, e.g. `"anthropic-api"`.
    pub id: String,
    /// Which backend family drives it.
    pub kind: ProviderKind,
    /// Default model for this provider, e.g. `"claude-opus-4-8"`.
    pub model: String,
    /// Name of the env var holding the API key (M1 secret source). In production the
    /// keyring is preferred; this stays as a documented fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Base URL override (proxies, self-hosted, Ollama, OpenRouter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// For the CLI backends (`claude_cli` / `codex_cli`): the binary to spawn. Defaults
    /// to `claude` / `codex` on PATH. Auth is inherited from that CLI's own login —
    /// the harness never handles the subscription token (design doc §3.2 family B).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Extra args passed to the CLI backend. Delegated mode runs the CLI's *own* tools
    /// under your account; to let it run tools non-interactively add e.g.
    /// `["--permission-mode", "acceptEdits"]` or `["--dangerously-skip-permissions"]`.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Kill-switch: a disabled provider is treated as absent (design doc §3 policy note).
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// Backend families from design doc §3.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Anthropic Messages API (native).
    Anthropic,
    /// OpenAI-compatible endpoint (OpenAI, OpenRouter, Groq, Ollama, …).
    OpenAiCompatible,
    /// Delegated: drive the official Claude Code CLI (`claude`) as a subprocess. Uses
    /// the CLI's own login — the subscription path (design doc §3.2 family B).
    ClaudeCli,
    /// Delegated: drive OpenAI's Codex CLI (`codex`) as a subprocess.
    CodexCli,
    /// A deterministic in-process provider used for tests and offline demos.
    Mock,
}

/// Role → provider-id routing.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RoleMap {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<String>,
}

impl Config {
    /// Load config from a TOML file. A missing file yields a sensible mock-only
    /// default so `harnessd` can boot with zero setup for a first run / demo.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| CoreError::Config(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::demo_default()),
            Err(e) => Err(CoreError::Config(format!(
                "reading {}: {e}",
                path.display()
            ))),
        }
    }

    /// A zero-config default: a single deterministic mock provider. Lets the daemon,
    /// TUI, and fixtures run end-to-end with no API key.
    pub fn demo_default() -> Self {
        Config {
            server: ServerConfig::default(),
            providers: vec![ProviderConfig {
                id: "mock".to_string(),
                kind: ProviderKind::Mock,
                model: "mock-1".to_string(),
                api_key_env: None,
                base_url: None,
                command: None,
                extra_args: Vec::new(),
                enabled: true,
            }],
            roles: RoleMap {
                main: Some("mock".to_string()),
                fast: Some("mock".to_string()),
            },
            user_name: default_user_name(),
            workspace: std::env::temp_dir().join("harness-workspace"),
            presets_dir: default_presets_dir(),
            services: Vec::new(),
        }
    }

    /// Resolve the provider for a role, falling back to the first enabled provider.
    pub fn provider_for_role(&self, role: &str) -> Option<&ProviderConfig> {
        let id = match role {
            "fast" => self.roles.fast.as_deref(),
            _ => self.roles.main.as_deref(),
        };
        id.and_then(|id| self.providers.iter().find(|p| p.id == id && p.enabled))
            .or_else(|| self.providers.iter().find(|p| p.enabled))
    }

    /// Look up a provider by id (enabled only).
    pub fn provider(&self, id: &str) -> Option<&ProviderConfig> {
        self.providers.iter().find(|p| p.id == id && p.enabled)
    }
}
