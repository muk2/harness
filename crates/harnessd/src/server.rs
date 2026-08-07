//! Shared server state and the axum router assembly.

use crate::{rest, ws};
use axum::routing::{get, post};
use axum::Router;
use harness_core::Runtime;
use std::sync::Arc;
use std::time::Instant;
use tower_http::trace::TraceLayer;

/// Application state shared across all handlers. Cheap to clone.
#[derive(Clone)]
pub struct AppState {
    pub runtime: Runtime,
    pub started: Instant,
    /// Daemon version string reported in the handshake / `/v1/version`.
    pub version: &'static str,
    /// Device-token auth. `None` = accept any client (same-machine / trusted tailnet,
    /// M1 default). Pairing (§8) populates this in a later milestone.
    pub auth: Arc<Auth>,
}

/// Placeholder auth surface. In M1 it is permissive; the shape is here so the WS
/// handshake already threads a token and pairing can tighten it without churn.
pub struct Auth {
    require_token: bool,
    // Hashed device tokens live here once pairing lands (design doc §8).
}

impl Auth {
    pub fn permissive() -> Self {
        Auth {
            require_token: false,
        }
    }

    /// Whether a hello with this (optional) token is allowed to connect.
    pub fn accepts(&self, _token: Option<&str>) -> bool {
        // M1: trust the tailnet/localhost boundary. When `require_token` is enabled by
        // pairing, this checks the hashed token set.
        !self.require_token
    }
}

impl AppState {
    pub fn new(runtime: Runtime) -> Self {
        AppState {
            runtime,
            started: Instant::now(),
            version: env!("CARGO_PKG_VERSION"),
            auth: Arc::new(Auth::permissive()),
        }
    }

    pub fn uptime_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }
}

/// Build the full router. Versioned under `/v1` so clients and daemon evolve
/// independently (design doc §5).
pub fn router(state: AppState) -> Router {
    Router::new()
        // Liveness / operability (design doc §8, §9).
        .route("/v1/health", get(rest::health))
        .route("/v1/version", get(rest::version))
        // Sessions CRUD + backfill (WS-less path).
        .route(
            "/v1/sessions",
            get(rest::list_sessions).post(rest::create_session),
        )
        .route("/v1/sessions/:id/events", get(rest::session_events))
        // Providers (read-only in M1).
        .route("/v1/providers", get(rest::list_providers))
        // Presets: catalog + setup checklist (§7.1–7.2).
        .route("/v1/presets", get(rest::list_presets))
        .route(
            "/v1/presets/:id/requirements",
            get(rest::preset_requirements),
        )
        // Pairing endpoints are scaffolded; they return 501 until §8 lands.
        .route("/v1/pair/start", post(rest::pair_start))
        .route("/v1/pair/complete", post(rest::pair_complete))
        // The live event stream + command channel.
        .route("/v1/ws", get(ws::handler))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
