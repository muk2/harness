//! Network layer: a background task owning the WebSocket, plus REST helpers.
//!
//! The UI never touches the socket directly. It receives [`ServerMessage`]s on an mpsc
//! channel and sends [`ClientMessage`]s on another, so the render loop stays a simple
//! `select!` over terminal input and server events.

use anyhow::{Context, Result};
use futures::{SinkExt, StreamExt};
use harness_proto::{ClientMessage, Hello, ServerMessage, PROTOCOL_VERSION};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// Channels connecting the UI to the daemon connection task.
pub struct Connection {
    /// Server → UI.
    pub incoming: mpsc::UnboundedReceiver<ServerMessage>,
    /// UI → server.
    pub outgoing: mpsc::UnboundedSender<ClientMessage>,
}

/// The base HTTP(S) URL of the daemon, e.g. `http://127.0.0.1:8787`.
#[derive(Clone)]
pub struct Endpoint {
    pub base: String,
    pub device_token: Option<String>,
}

impl Endpoint {
    pub fn ws_url(&self) -> String {
        let ws = self.base.replacen("http", "ws", 1);
        format!("{ws}/v1/ws")
    }

    /// Create a session via REST and return its id.
    pub async fn create_session(&self, title: &str) -> Result<String> {
        let url = format!("{}/v1/sessions", self.base);
        let resp = reqwest_post(&url, &serde_json::json!({ "title": title })).await?;
        resp.get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .context("create_session: missing id in response")
    }

    /// Create a session bound to a specific provider.
    pub async fn create_session_with(&self, title: &str, provider: &str) -> Result<String> {
        let url = format!("{}/v1/sessions", self.base);
        let resp = reqwest_post(
            &url,
            &serde_json::json!({ "title": title, "provider": provider }),
        )
        .await?;
        resp.get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .context("create_session: missing id in response")
    }

    /// List sessions via REST.
    pub async fn list_sessions(&self) -> Result<Vec<SessionRow>> {
        let url = format!("{}/v1/sessions", self.base);
        let text = http_get(&url).await?;
        serde_json::from_str(&text).context("parsing session list")
    }

    /// List providers (config + overlay) with credential status.
    pub async fn list_providers(&self) -> Result<Vec<ProviderRow>> {
        let url = format!("{}/v1/providers", self.base);
        let text = http_get(&url).await?;
        serde_json::from_str(&text).context("parsing provider list")
    }

    /// Add or update a provider; `api_key` (if any) is stored server-side.
    pub async fn add_provider(
        &self,
        id: &str,
        kind: &str,
        model: &str,
        base_url: Option<&str>,
        command: Option<&str>,
        api_key: Option<&str>,
    ) -> Result<()> {
        let url = format!("{}/v1/providers", self.base);
        let mut body = serde_json::json!({ "id": id, "kind": kind, "model": model });
        if let Some(b) = base_url {
            body["base_url"] = serde_json::json!(b);
        }
        if let Some(c) = command {
            body["command"] = serde_json::json!(c);
        }
        if let Some(k) = api_key {
            body["api_key"] = serde_json::json!(k);
        }
        reqwest_post(&url, &body).await?;
        Ok(())
    }
}

/// A row in the provider list (mirrors the daemon's provider DTO).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderRow {
    pub id: String,
    #[serde(default)]
    pub kind: String,
    pub model: String,
    #[serde(default)]
    pub has_key: bool,
    #[serde(default)]
    pub is_main: bool,
}

/// A row in the session list (subset of the daemon's SessionDto).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub provider: String,
    pub last_activity: String,
}

/// Spawn the connection task: open the WS, perform the handshake, and pump messages
/// between the socket and the returned channels.
pub async fn connect(endpoint: Endpoint) -> Result<Connection> {
    let (to_ui_tx, to_ui_rx) = mpsc::unbounded_channel::<ServerMessage>();
    let (from_ui_tx, mut from_ui_rx) = mpsc::unbounded_channel::<ClientMessage>();

    let (ws_stream, _resp) = tokio_tungstenite::connect_async(endpoint.ws_url())
        .await
        .with_context(|| format!("connecting to {}", endpoint.ws_url()))?;
    let (mut sink, mut stream) = ws_stream.split();

    // Handshake.
    let hello = ClientMessage::Hello(Hello {
        protocol: PROTOCOL_VERSION,
        client: format!("tui/{}", env!("CARGO_PKG_VERSION")),
        device_token: endpoint.device_token.clone(),
        capabilities: vec!["approvals".into()],
    });
    sink.send(WsMessage::Text(serde_json::to_string(&hello)?))
        .await?;

    tokio::spawn(async move {
        loop {
            tokio::select! {
                out = from_ui_rx.recv() => {
                    match out {
                        Some(msg) => {
                            if let Ok(text) = serde_json::to_string(&msg) {
                                if sink.send(WsMessage::Text(text)).await.is_err() { break; }
                            }
                        }
                        None => break,
                    }
                }
                inbound = stream.next() => {
                    match inbound {
                        Some(Ok(WsMessage::Text(t))) => {
                            if let Ok(msg) = serde_json::from_str::<ServerMessage>(&t) {
                                if to_ui_tx.send(msg).is_err() { break; }
                            }
                        }
                        Some(Ok(WsMessage::Close(_))) | None => break,
                        Some(Ok(_)) => {}
                        Some(Err(_)) => break,
                    }
                }
            }
        }
    });

    Ok(Connection {
        incoming: to_ui_rx,
        outgoing: from_ui_tx,
    })
}

// ── Tiny REST helpers (reqwest is pulled in transitively; use a fresh client). ──

async fn http_get(url: &str) -> Result<String> {
    let client = reqwest_client()?;
    Ok(client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?)
}

async fn reqwest_post(url: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
    let client = reqwest_client()?;
    let text = client
        .post(url)
        .json(body)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    Ok(serde_json::from_str(&text)?)
}

fn reqwest_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().build()?)
}
