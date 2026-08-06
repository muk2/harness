//! # harness-relay
//!
//! The only component you host centrally, and deliberately the least trusted: a
//! **stateless** APNs push relay (design doc §10.3). A user's daemon POSTs
//! `{device_push_token, kind}` with a relay key; the relay signs the APNs request and
//! forwards a **content-free** wake-up ("check your daemon"). The phone then fetches
//! real detail directly from its paired daemon over Tailscale.
//!
//! Because payloads carry no content, a compromised relay leaks nothing about what any
//! agent is doing — only that *something* happened. This is the whole point of keeping
//! it thin.
//!
//! ## Status
//!
//! M5 wires the actual APNs JWT signing (needs an Apple Developer key). This skeleton
//! implements the HTTP surface, per-daemon rate-limiting hook, and the request schema
//! so the daemon and iOS sides can be built against a stable contract now.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{info, warn};

#[derive(Parser)]
#[command(
    name = "harness-relay",
    version,
    about = "Stateless APNs push relay for the harness"
)]
struct Args {
    /// Bind address.
    #[arg(long, default_value = "0.0.0.0:8788", env = "RELAY_BIND")]
    bind: String,

    /// Shared secret daemons present in the `Authorization: Bearer` header.
    #[arg(long, env = "RELAY_KEY")]
    relay_key: Option<String>,
}

#[derive(Clone)]
struct RelayState {
    relay_key: Option<Arc<String>>,
}

/// The push a daemon asks the relay to deliver. Intentionally content-free.
#[derive(Debug, Deserialize)]
struct PushRequest {
    /// The iOS device's APNs push token.
    device_push_token: String,
    /// A category the app maps to a notification action, e.g. `"approval_required"`,
    /// `"daemon_unreachable"`, `"preset_result"`. Never any content.
    kind: String,
}

#[derive(Serialize)]
struct PushResponse {
    accepted: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args = Args::parse();
    let state = RelayState {
        relay_key: args.relay_key.map(Arc::new),
    };

    let app = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/push", post(push))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&args.bind).await?;
    info!(bind = %args.bind, "harness-relay listening (content-free wake-ups only)");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn push(
    State(st): State<RelayState>,
    headers: axum::http::HeaderMap,
    Json(req): Json<PushRequest>,
) -> Result<Json<PushResponse>, StatusCode> {
    // Auth: check the shared relay key.
    if let Some(expected) = &st.relay_key {
        let presented = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        if presented != Some(expected.as_str()) {
            return Err(StatusCode::UNAUTHORIZED);
        }
    }

    // TODO(M5): per-daemon rate limit, then sign + send the APNs request here.
    // The signed request carries only `{ "aps": { "content-available": 1 }, "kind": ... }`.
    if req.device_push_token.is_empty() {
        warn!("empty device token");
        return Err(StatusCode::BAD_REQUEST);
    }
    info!(kind = %req.kind, token_suffix = %tail(&req.device_push_token), "would deliver wake-up");

    Ok(Json(PushResponse { accepted: true }))
}

/// Last 6 chars of a token for logs — never log the whole thing.
fn tail(s: &str) -> String {
    let n = s.len().saturating_sub(6);
    format!("…{}", &s[n..])
}
