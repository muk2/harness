//! # harness-tui
//!
//! The terminal client and the protocol's proving ground: it shares [`harness_proto`]
//! with the daemon, so schema drift is a compile error before the Swift client exists.
//!
//! Two modes:
//!   * default — an interactive ratatui app (session list, streaming transcript,
//!     approval cards, health bar).
//!   * `--script "message"` — headless: connect, create a session, send one message,
//!     print the event types until the turn goes idle, then exit. This doubles as the
//!     integration-test harness agents use to self-verify (design doc §11.2).

mod app;
mod client;
mod ui;

use anyhow::Result;
use app::{App, Focus};
use clap::Parser;
use client::Endpoint;
use crossterm::event::{Event as CEvent, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use harness_proto::{ClientMessage, Event, ServerMessage};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "harness-tui", version, about = "Terminal client for harnessd")]
struct Args {
    /// Daemon base URL.
    #[arg(long, default_value = "http://127.0.0.1:8787")]
    url: String,

    /// Device token (omitted for same-machine connections).
    #[arg(long)]
    token: Option<String>,

    /// Headless integration mode: send this one message and print the event stream.
    #[arg(long)]
    script: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let endpoint = Endpoint {
        base: args.url.clone(),
        device_token: args.token.clone(),
    };

    if let Some(message) = args.script {
        return run_script(endpoint, &message).await;
    }
    run_interactive(endpoint).await
}

/// Headless mode — deterministic, scriptable, CI-friendly.
async fn run_script(endpoint: Endpoint, message: &str) -> Result<()> {
    let session = endpoint.create_session("script").await?;
    let mut conn = client::connect(endpoint).await?;

    // Wait for welcome, then subscribe + send.
    let mut sent = false;
    let deadline = tokio::time::sleep(Duration::from_secs(30));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => {
                anyhow::bail!("script mode timed out waiting for the turn to finish");
            }
            msg = conn.incoming.recv() => {
                let Some(msg) = msg else { anyhow::bail!("connection closed") };
                match msg {
                    ServerMessage::Welcome(w) => {
                        println!("welcome: {}", w.daemon);
                        conn.outgoing.send(ClientMessage::Subscribe { session: session.clone(), from_seq: 0 })?;
                        conn.outgoing.send(ClientMessage::SendMessage { session: session.clone(), content: message.to_string() })?;
                        sent = true;
                    }
                    ServerMessage::Event(env) if sent => {
                        println!("event: {}", env.event.type_tag());
                        if let Event::AgentStatusChanged { status } = &env.event {
                            if matches!(status, harness_proto::AgentStatus::Idle | harness_proto::AgentStatus::Error) {
                                println!("done ({status:?})");
                                return Ok(());
                            }
                        }
                    }
                    ServerMessage::Error { code, message } => {
                        anyhow::bail!("daemon error {code}: {message}");
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Interactive ratatui mode.
async fn run_interactive(endpoint: Endpoint) -> Result<()> {
    let sessions = endpoint.list_sessions().await.unwrap_or_default();
    let mut app = App::new(sessions);
    let mut conn = client::connect(endpoint).await?;

    let mut terminal = ratatui::init();
    let mut keys = EventStream::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(100));

    while !app.should_quit {
        terminal.draw(|f| ui::draw(f, &app))?;

        tokio::select! {
            _ = ticker.tick() => {}
            maybe_key = keys.next() => {
                if let Some(Ok(CEvent::Key(key))) = maybe_key {
                    if key.kind == KeyEventKind::Press {
                        if let Some(cmd) = handle_key(&mut app, key.code, key.modifiers) {
                            let _ = conn.outgoing.send(cmd);
                        }
                    }
                }
            }
            maybe_msg = conn.incoming.recv() => {
                match maybe_msg {
                    Some(msg) => { if let Some(cmd) = app.on_server_message(msg) { let _ = conn.outgoing.send(cmd); } }
                    None => { app.status = "disconnected".into(); }
                }
            }
        }
    }

    ratatui::restore();
    Ok(())
}

/// Map a key press to an optional command to send. Kept out of `main` for clarity.
fn handle_key(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<ClientMessage> {
    // Global quit.
    if (code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL))
        || (code == KeyCode::Esc && app.input.is_empty())
    {
        app.should_quit = true;
        return None;
    }

    // Pending approval intercepts y/n/a (a = approve + always allow this tool/scope).
    if app.pending.is_some() {
        match code {
            KeyCode::Char('y') => return app.resolve_pending(true, false),
            KeyCode::Char('a') => return app.resolve_pending(true, true),
            KeyCode::Char('n') => return app.resolve_pending(false, false),
            _ => {}
        }
    }

    // Pending plan intercepts p/x (approve/deny the whole plan).
    if app.pending_plan.is_some() {
        match code {
            KeyCode::Char('p') => return app.resolve_plan(true),
            KeyCode::Char('x') => return app.resolve_plan(false),
            _ => {}
        }
    }

    // New session.
    if code == KeyCode::Char('n') && mods.contains(KeyModifiers::CONTROL) {
        // Fire-and-forget REST create is handled by the daemon; here we just hint. A
        // full impl would await create_session then refresh the list. Kept simple: the
        // user re-launches to see new sessions, or uses `harness-tui --script`.
        app.status = "use `harnessd`/REST to create sessions in M1".into();
        return None;
    }

    match code {
        KeyCode::Tab => {
            app.focus = if app.focus == Focus::Input {
                Focus::Sessions
            } else {
                Focus::Input
            };
            None
        }
        KeyCode::Up => {
            app.select_prev();
            None
        }
        KeyCode::Down => {
            app.select_next();
            None
        }
        KeyCode::Enter => {
            if app.focus == Focus::Sessions || app.active_session.is_none() {
                app.open_selected()
            } else {
                app.submit_input()
            }
        }
        KeyCode::Char(c) if app.focus == Focus::Input => {
            app.input.push(c);
            None
        }
        KeyCode::Backspace if app.focus == Focus::Input => {
            app.input.pop();
            None
        }
        _ => None,
    }
}
