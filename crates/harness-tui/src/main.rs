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

/// What a key press asks the app to do. `Send` goes over the WebSocket; the rest need
/// async REST calls, so the interactive loop (not the sync key handler) runs them.
enum Action {
    Send(ClientMessage),
    /// Several commands to send in order (e.g. toggle auto-approve + clear a pending card).
    SendMany(Vec<ClientMessage>),
    NewSession,
    /// Open the providers/settings screen (fetches the list first).
    OpenProviders,
    /// Make this provider active: create a new session bound to it and open it.
    UseProvider(String),
    /// Add/update a provider (optionally with a key), then use it.
    AddProvider {
        id: String,
        kind: String,
        model: String,
        base_url: Option<String>,
        command: Option<String>,
        api_key: Option<String>,
    },
    /// Change a provider's model in place (no new session); refresh the list.
    UpdateModel {
        id: String,
        kind: String,
        model: String,
    },
}

/// Interactive ratatui mode.
async fn run_interactive(endpoint: Endpoint) -> Result<()> {
    // Keep an Endpoint clone for REST (create/list); the other is moved into the socket.
    let rest = endpoint.clone();
    let mut sessions = rest.list_sessions().await.unwrap_or_default();

    let mut conn = client::connect(endpoint).await?;

    // First-run UX: an empty daemon has no sessions and nothing to open, which reads as
    // "the TUI does nothing". Create one so the user lands ready to type.
    let mut app = App::new(sessions.clone());
    if sessions.is_empty() {
        if let Ok(id) = rest.create_session("New session").await {
            sessions = rest.list_sessions().await.unwrap_or_default();
            app = App::new(sessions);
            if let Some(cmd) = app.open_session(&id) {
                let _ = conn.outgoing.send(cmd);
            }
        }
    }

    let mut terminal = ratatui::init();
    let mut keys = EventStream::new();
    // Fast spinner cadence while busy; we only actually redraw when something changed.
    let mut ticker = tokio::time::interval(Duration::from_millis(80));

    // Redraw only when state changed (a key, a server event, or a spinner tick while
    // busy) — idle sessions cost ~no CPU and the UI stays snappy.
    let mut dirty = true;
    while !app.should_quit {
        if dirty {
            terminal.draw(|f| ui::draw(f, &app))?;
            dirty = false;
        }

        tokio::select! {
            _ = ticker.tick() => {
                if app.is_busy() {
                    app.spinner = app.spinner.wrapping_add(1);
                    dirty = true;
                }
            }
            maybe_key = keys.next() => {
                if let Some(Ok(CEvent::Key(key))) = maybe_key {
                    if key.kind == KeyEventKind::Press {
                        dirty = true;
                        match handle_key(&mut app, key.code, key.modifiers) {
                            Some(Action::Send(cmd)) => { let _ = conn.outgoing.send(cmd); }
                            Some(Action::SendMany(cmds)) => { for c in cmds { let _ = conn.outgoing.send(c); } }
                            Some(Action::NewSession) => {
                                app.status = "creating session…".into();
                                match rest.create_session("New session").await {
                                    Ok(id) => {
                                        app.set_sessions(rest.list_sessions().await.unwrap_or_default());
                                        if let Some(cmd) = app.open_session(&id) { let _ = conn.outgoing.send(cmd); }
                                    }
                                    Err(e) => { app.status = format!("create failed: {e}"); }
                                }
                            }
                            Some(Action::OpenProviders) => {
                                match rest.list_providers().await {
                                    Ok(rows) => app.open_providers(rows),
                                    Err(e) => app.status = format!("providers unavailable: {e}"),
                                }
                            }
                            Some(Action::UseProvider(id)) => {
                                match rest.create_session_with("New session", &id).await {
                                    Ok(sid) => {
                                        app.screen = app::Screen::Chat;
                                        app.set_sessions(rest.list_sessions().await.unwrap_or_default());
                                        app.status = format!("using {id}");
                                        if let Some(cmd) = app.open_session(&sid) { let _ = conn.outgoing.send(cmd); }
                                    }
                                    Err(e) => app.status = format!("could not use {id}: {e}"),
                                }
                            }
                            Some(Action::AddProvider { id, kind, model, base_url, command, api_key }) => {
                                app.status = format!("saving {id}…");
                                match rest.add_provider(&id, &kind, &model, base_url.as_deref(), command.as_deref(), api_key.as_deref()).await {
                                    Ok(()) => {
                                        // Immediately use the new provider: create + open a session.
                                        match rest.create_session_with("New session", &id).await {
                                            Ok(sid) => {
                                                app.screen = app::Screen::Chat;
                                                app.set_sessions(rest.list_sessions().await.unwrap_or_default());
                                                app.status = format!("added + using {id}");
                                                if let Some(cmd) = app.open_session(&sid) { let _ = conn.outgoing.send(cmd); }
                                            }
                                            Err(e) => app.status = format!("added {id}, but session failed: {e}"),
                                        }
                                    }
                                    Err(e) => app.status = format!("add {id} failed: {e}"),
                                }
                            }
                            Some(Action::UpdateModel { id, kind, model }) => {
                                match rest.add_provider(&id, &kind, &model, None, None, None).await {
                                    Ok(()) => {
                                        app.set_providers(rest.list_providers().await.unwrap_or_default());
                                        app.status = format!("{id} → {model}");
                                    }
                                    Err(e) => app.status = format!("set model failed: {e}"),
                                }
                            }
                            None => {}
                        }
                    }
                }
            }
            maybe_msg = conn.incoming.recv() => {
                dirty = true;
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

/// Map a key press to an optional [`Action`]. Kept out of `main` for clarity and so the
/// pure state transitions stay testable in `app.rs`.
fn handle_key(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<Action> {
    // Global quit (Ctrl-C always; Esc quits only from the chat screen with empty input).
    if (code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL))
        || (code == KeyCode::Esc && app.screen == app::Screen::Chat && app.input.is_empty())
    {
        app.should_quit = true;
        return None;
    }

    // Help overlay: `?` toggles it (when not typing); Esc closes it.
    if app.show_help {
        app.show_help = false;
        return None;
    }
    if code == KeyCode::F(1) || (code == KeyCode::Char('?') && app.input.is_empty()) {
        app.show_help = true;
        return None;
    }

    // The providers/settings screen has its own key map.
    if app.screen == app::Screen::Providers {
        return handle_provider_key(app, code);
    }

    // Open the providers/settings screen (Ctrl-P).
    if code == KeyCode::Char('p') && mods.contains(KeyModifiers::CONTROL) {
        return Some(Action::OpenProviders);
    }

    // Toggle auto-approve / loop mode (Ctrl-A).
    if code == KeyCode::Char('a') && mods.contains(KeyModifiers::CONTROL) {
        let cmds = app.toggle_auto_approve();
        return if cmds.is_empty() {
            None
        } else {
            Some(Action::SendMany(cmds))
        };
    }

    // Switch between / close open session tabs (Ctrl-←/→, Ctrl-W).
    if mods.contains(KeyModifiers::CONTROL) {
        match code {
            KeyCode::Right => {
                app.switch_tab(1);
                return None;
            }
            KeyCode::Left => {
                app.switch_tab(-1);
                return None;
            }
            KeyCode::Char('w') => return app.close_active_tab().map(Action::Send),
            _ => {}
        }
    }

    // Pending approval intercepts y/n/a (a = approve + always allow this tool/scope).
    if app.pending().is_some() {
        match code {
            KeyCode::Char('y') => return app.resolve_pending(true, false).map(Action::Send),
            KeyCode::Char('a') => return app.resolve_pending(true, true).map(Action::Send),
            KeyCode::Char('n') => return app.resolve_pending(false, false).map(Action::Send),
            _ => {}
        }
    }

    // Pending plan intercepts p/x (approve/deny the whole plan).
    if app.pending_plan().is_some() {
        match code {
            KeyCode::Char('p') => return app.resolve_plan(true).map(Action::Send),
            KeyCode::Char('x') => return app.resolve_plan(false).map(Action::Send),
            _ => {}
        }
    }

    // Transcript scrolling — read back through history (PgUp/PgDn, Home/End, Ctrl-U/D).
    match code {
        KeyCode::PageUp => {
            app.scroll_up(10);
            return None;
        }
        KeyCode::PageDown => {
            app.scroll_down(10);
            return None;
        }
        KeyCode::Char('u') if mods.contains(KeyModifiers::CONTROL) => {
            app.scroll_up(5);
            return None;
        }
        KeyCode::Char('d') if mods.contains(KeyModifiers::CONTROL) => {
            app.scroll_down(5);
            return None;
        }
        KeyCode::Home if app.input.is_empty() => {
            app.scroll_to_top();
            return None;
        }
        KeyCode::End if app.input.is_empty() => {
            app.scroll_to_bottom();
            return None;
        }
        _ => {}
    }

    // New session (Ctrl-N) — the interactive loop performs the REST create.
    if code == KeyCode::Char('n') && mods.contains(KeyModifiers::CONTROL) {
        return Some(Action::NewSession);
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
                app.open_selected().map(Action::Send)
            } else {
                app.submit_input().map(Action::Send)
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

/// Key map for the providers/settings screen (List → AddMenu → KeyEntry).
fn handle_provider_key(app: &mut App, code: KeyCode) -> Option<Action> {
    use app::ProviderMode::*;
    match app.prov_mode {
        List => match code {
            KeyCode::Esc => {
                app.screen = app::Screen::Chat;
                None
            }
            KeyCode::Up => {
                app.prov_sel = app.prov_sel.saturating_sub(1);
                None
            }
            KeyCode::Down => {
                if app.prov_sel + 1 < app.providers.len() {
                    app.prov_sel += 1;
                }
                None
            }
            KeyCode::Char('n') => {
                app.prov_mode = AddMenu;
                app.add_sel = 0;
                None
            }
            // Cycle the selected provider's model (m).
            KeyCode::Char('m') => app
                .cycle_selected_model()
                .map(|(id, kind, model)| Action::UpdateModel { id, kind, model }),
            KeyCode::Enter => app.selected_provider_id().map(Action::UseProvider),
            _ => None,
        },
        AddMenu => match code {
            KeyCode::Esc => {
                app.prov_mode = List;
                None
            }
            KeyCode::Up => {
                app.add_sel = app.add_sel.saturating_sub(1);
                None
            }
            KeyCode::Down => {
                if app.add_sel + 1 < app::provider_templates().len() {
                    app.add_sel += 1;
                }
                None
            }
            KeyCode::Enter => {
                let t = app.selected_template()?;
                if t.needs_key {
                    app.key_buffer.clear();
                    app.prov_mode = KeyEntry;
                    None
                } else {
                    // Subscription CLI / local — no key needed; add and use immediately.
                    Some(Action::AddProvider {
                        id: t.id.into(),
                        kind: t.kind.into(),
                        model: t.model.into(),
                        base_url: t.base_url.map(Into::into),
                        command: t.command.map(Into::into),
                        api_key: None,
                    })
                }
            }
            _ => None,
        },
        KeyEntry => match code {
            KeyCode::Esc => {
                app.prov_mode = AddMenu;
                app.key_buffer.clear();
                None
            }
            KeyCode::Enter => {
                let t = app.selected_template()?;
                let key = std::mem::take(&mut app.key_buffer);
                app.prov_mode = List;
                Some(Action::AddProvider {
                    id: t.id.into(),
                    kind: t.kind.into(),
                    model: t.model.into(),
                    base_url: t.base_url.map(Into::into),
                    command: t.command.map(Into::into),
                    api_key: Some(key),
                })
            }
            KeyCode::Char(c) => {
                app.key_buffer.push(c);
                None
            }
            KeyCode::Backspace => {
                app.key_buffer.pop();
                None
            }
            _ => None,
        },
    }
}
