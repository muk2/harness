//! The `harnessd` command-line surface (design doc §2 table, §9 operability).
//!
//! `serve` is the daemon; the rest are the operator commands that keep it alive
//! without babysitting — the "checklist as a command, not a README" principle.

use crate::paths;
use crate::server::{self, AppState};
use anyhow::Context;
use clap::{Parser, Subcommand};
use harness_core::{Config, Runtime, Store};
use std::path::PathBuf;
use tracing::info;

#[derive(Parser)]
#[command(
    name = "harnessd",
    version,
    about = "Self-hosted agentic harness daemon"
)]
pub struct Cli {
    /// Path to the config file. Defaults to the platform config dir.
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon (default if no subcommand is given).
    Serve,
    /// Interactive first-run setup: pick providers, write a config, pair a device.
    Init,
    /// Environment/permissions/network checklist as a command.
    Doctor,
    /// Print a pairing code + QR for a new client (scaffolded; §8).
    Pair,
    /// Inspect or revoke progressive-trust grants (§7.3).
    #[command(subcommand)]
    Trust(TrustCmd),
    /// Report version and how to update (signed self-update is future; §9).
    Update,
    /// Print version and protocol info.
    Version,
}

/// `harnessd trust list | revoke <tool> <scope>`.
#[derive(Subcommand)]
enum TrustCmd {
    /// List all "always allow" grants.
    List,
    /// Revoke the grant for a tool on a scope.
    Revoke { tool: String, scope: String },
}

impl Cli {
    pub async fn run(self) -> anyhow::Result<()> {
        let config_path = self
            .config
            .clone()
            .unwrap_or_else(paths::default_config_path);
        match self.command.unwrap_or(Command::Serve) {
            Command::Serve => serve(config_path).await,
            Command::Init => init(config_path),
            Command::Doctor => doctor(config_path),
            Command::Pair => pair(),
            Command::Trust(cmd) => trust(config_path, cmd),
            Command::Update => update(),
            Command::Version => {
                println!(
                    "harnessd/{}  protocol {}",
                    env!("CARGO_PKG_VERSION"),
                    harness_proto::PROTOCOL_VERSION
                );
                Ok(())
            }
        }
    }
}

/// Load config + open the store + build the runtime.
fn build_runtime(config_path: &std::path::Path) -> anyhow::Result<(Config, Runtime)> {
    let config = Config::load(config_path).context("loading config")?;
    let db = paths::resolve_db_path(&config.server.db_path, config_path);
    if let Some(parent) = db.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let store = Store::open(&db).with_context(|| format!("opening db at {}", db.display()))?;
    let runtime = Runtime::new(store, config.clone());
    Ok((config, runtime))
}

async fn serve(config_path: PathBuf) -> anyhow::Result<()> {
    let (config, runtime) = build_runtime(&config_path)?;
    let bind = config.server.bind.clone();

    let state = AppState::new(runtime);
    let app = server::router(state);

    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    info!(%bind, "harnessd listening (bind only the Tailscale/loopback iface in production)");
    axum::serve(listener, app).await.context("server error")?;
    Ok(())
}

fn init(config_path: PathBuf) -> anyhow::Result<()> {
    if config_path.exists() {
        println!(
            "Config already exists at {}. Edit it or delete to re-init.",
            config_path.display()
        );
        return Ok(());
    }
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Write a documented starter config. M4 turns this into an interactive wizard.
    std::fs::write(&config_path, STARTER_CONFIG)?;
    println!("Wrote a starter config to {}", config_path.display());
    println!("It ships with a zero-key `mock` provider so you can try the stack immediately.");
    println!("To use Anthropic: set ANTHROPIC_API_KEY and enable the [providers] entry.");
    println!("Then: harnessd serve");
    Ok(())
}

fn doctor(config_path: PathBuf) -> anyhow::Result<()> {
    println!("harnessd doctor\n");
    // Config
    match Config::load(&config_path) {
        Ok(cfg) => {
            println!("[ok]  config loaded ({} provider(s))", cfg.providers.len());
            // Provider build check (key present, kind supported).
            let (_c, rt) = build_runtime(&config_path)?;
            for (id, res) in rt.validate_providers() {
                match res {
                    Ok(()) => println!("[ok]  provider '{id}' ready"),
                    Err(e) => println!("[!!]  provider '{id}': {e}"),
                }
            }
            println!(
                "[ok]  {} tool(s), {} preset(s) loaded",
                rt.tool_count(),
                rt.preset_count()
            );
            if rt.workspace_writable() {
                println!("[ok]  workspace writable: {}", cfg.workspace.display());
            } else {
                println!("[!!]  workspace NOT writable: {}", cfg.workspace.display());
            }
            // Port availability: can we bind the configured address right now?
            match std::net::TcpListener::bind(&cfg.server.bind) {
                Ok(l) => {
                    drop(l);
                    println!("[ok]  bind address free: {}", cfg.server.bind);
                }
                Err(e) => println!("[!!]  bind {} unavailable: {e}", cfg.server.bind),
            }
        }
        Err(e) => println!("[!!]  config: {e}"),
    }
    // A full doctor also checks Tailscale up + TCC/permissions (macOS); those are
    // environment probes tracked in the operability issue.
    println!("\n(Tailscale + macOS TCC/permission probes are tracked in issue #8.)");
    Ok(())
}

/// `harnessd update` — report the running version and how to update. A signed,
/// automatic self-update lands with the release-signing work (issue #8 / #15); until
/// then this stays honest and offline rather than pretending to swap binaries.
fn update() -> anyhow::Result<()> {
    println!("harnessd {}", env!("CARGO_PKG_VERSION"));
    println!("Self-update (signature-verified binary swap) ships with signed releases.");
    println!("For now, update in place with:");
    println!("  curl -fsSL http://100.113.110.34:3001/Muk/harness/raw/branch/main/scripts/install.sh | sh");
    println!("or, from a clone: git pull && cargo build --release");
    Ok(())
}

fn pair() -> anyhow::Result<()> {
    println!("Pairing (device tokens + QR) lands in M4 — see design doc §8.");
    println!("On the same machine the TUI connects without pairing.");
    Ok(())
}

/// `harnessd trust list | revoke` — review/revoke progressive-trust grants (§7.3).
fn trust(config_path: PathBuf, cmd: TrustCmd) -> anyhow::Result<()> {
    let (_config, runtime) = build_runtime(&config_path)?;
    match cmd {
        TrustCmd::List => {
            let grants = runtime.list_trust()?;
            if grants.is_empty() {
                println!("No trust grants. Approve a tool with \"always allow\" to add one.");
            } else {
                println!("{:<28} {:<24} {:<8} granted_by", "TOOL", "SCOPE", "CLASS");
                for g in grants {
                    println!(
                        "{:<28} {:<24} {:<8} {}",
                        g.tool, g.scope, g.class, g.granted_by
                    );
                }
            }
            Ok(())
        }
        TrustCmd::Revoke { tool, scope } => {
            if runtime.revoke_trust(&tool, &scope)? {
                println!("revoked trust: {tool} on {scope}");
            } else {
                println!("no grant found for {tool} on {scope}");
            }
            Ok(())
        }
    }
}

const STARTER_CONFIG: &str = r#"# harnessd configuration
# Secrets (API keys) are read from environment variables named below, never stored
# here. Production moves these into the OS keyring / an age file (design doc §8).

user_name = "you"

[server]
# Bind loopback by default. In production bind only the Tailscale interface.
bind = "127.0.0.1:8787"
db_path = "harness.db"

[roles]
main = "mock"
fast = "mock"

# Zero-key deterministic provider — great for trying the stack end to end.
[[providers]]
id = "mock"
kind = "mock"
model = "mock-1"
enabled = true

# Anthropic (native API-key backend). Set ANTHROPIC_API_KEY and flip enabled = true,
# then point roles.main = "anthropic".
[[providers]]
id = "anthropic"
kind = "anthropic"
model = "claude-opus-4-8"
api_key_env = "ANTHROPIC_API_KEY"
enabled = false
"#;
