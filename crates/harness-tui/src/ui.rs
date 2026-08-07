//! Rendering: turns [`App`] state into a ratatui frame. Pure view; no state changes.

use crate::app::{App, Focus, Line as TLine, ProviderMode, Screen};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};

pub fn draw(f: &mut Frame, app: &App) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(f.area());

    let top = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(30), Constraint::Percentage(70)])
        .split(root[0]);

    draw_sessions(f, app, top[0]);
    draw_transcript(f, app, top[1]);
    draw_input(f, app, root[1]);
    draw_status(f, app, root[2]);

    if let Some(card) = &app.pending {
        draw_approval(f, card);
    }
    // The providers/settings screen renders as a centered overlay on top.
    if app.screen == Screen::Providers {
        draw_providers(f, app);
    }
}

/// The providers/settings screen (opencode-style): list, add-from-template, key entry.
fn draw_providers(f: &mut Frame, app: &App) {
    let area = centered(70, 70, f.area());
    f.render_widget(Clear, area);

    let (title, lines): (&str, Vec<Line>) = match app.prov_mode {
        ProviderMode::List => {
            let mut lines: Vec<Line> = Vec::new();
            if app.providers.is_empty() {
                lines.push(Line::from("No providers yet."));
            }
            for (i, p) in app.providers.iter().enumerate() {
                let sel = i == app.prov_sel;
                let marker = if sel { "› " } else { "  " };
                let active = if p.is_main { " ★" } else { "" };
                let key = if p.has_key {
                    "✓ ready"
                } else {
                    "⚠ needs key"
                };
                let style = if sel {
                    Style::default().fg(Color::Black).bg(Color::Cyan)
                } else {
                    Style::default()
                };
                lines.push(Line::from(Span::styled(
                    format!("{marker}{}{active}   {} · {}", p.id, p.model, key),
                    style,
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "[Enter] use   [n] add provider   [Esc] back",
                Style::default().fg(Color::Cyan),
            )));
            ("providers", lines)
        }
        ProviderMode::AddMenu => {
            let mut lines: Vec<Line> = Vec::new();
            for (i, t) in crate::app::provider_templates().iter().enumerate() {
                let sel = i == app.add_sel;
                let marker = if sel { "› " } else { "  " };
                let style = if sel {
                    Style::default().fg(Color::Black).bg(Color::Cyan)
                } else {
                    Style::default()
                };
                lines.push(Line::from(Span::styled(
                    format!("{marker}{}", t.label),
                    style,
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "[Enter] choose   [Esc] back",
                Style::default().fg(Color::Cyan),
            )));
            ("add a provider", lines)
        }
        ProviderMode::KeyEntry => {
            let t = app.selected_template();
            let name = t.as_ref().map(|t| t.label).unwrap_or("provider");
            let masked = "•".repeat(app.key_buffer.chars().count());
            (
                "enter API key",
                vec![
                    Line::from(format!("Paste the API key for {name}:")),
                    Line::from(""),
                    Line::from(Span::styled(
                        format!("  {masked}▌"),
                        Style::default().fg(Color::Yellow),
                    )),
                    Line::from(""),
                    Line::from(Span::styled(
                        "[Enter] save & use   [Esc] back",
                        Style::default().fg(Color::Cyan),
                    )),
                ],
            )
        }
    };

    let para = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Magenta))
            .title(format!(" {title} ")),
    );
    f.render_widget(para, area);
}

fn draw_sessions(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Sessions;
    let items: Vec<ListItem> = app
        .sessions
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let active = app.active_session.as_deref() == Some(s.id.as_str());
            let marker = if active { "● " } else { "  " };
            let style = if i == app.selected && focused {
                Style::default().fg(Color::Black).bg(Color::Cyan)
            } else if active {
                Style::default().fg(Color::Cyan)
            } else {
                Style::default()
            };
            // Two lines: title, then a dim "provider · last activity" subtitle.
            let activity = s
                .last_activity
                .split('T')
                .next()
                .unwrap_or(&s.last_activity);
            ListItem::new(vec![
                Line::from(format!("{marker}{}", s.title)).style(style),
                Line::from(Span::styled(
                    format!("   {} · {}", s.provider, activity),
                    Style::default().fg(Color::DarkGray),
                )),
            ])
        })
        .collect();
    let border = if focused {
        Color::Cyan
    } else {
        Color::DarkGray
    };
    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border))
            .title(" sessions (↑/↓, Enter open, ^N new) "),
    );
    f.render_widget(list, area);
}

fn draw_transcript(f: &mut Frame, app: &App, area: Rect) {
    let mut lines: Vec<Line> = Vec::new();
    for item in &app.transcript {
        match item {
            TLine::User(t) => lines.push(Line::from(vec![
                Span::styled(
                    "you  ",
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(t.clone()),
            ])),
            TLine::Assistant(t) => lines.push(Line::from(vec![
                Span::styled(
                    "bot  ",
                    Style::default()
                        .fg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(t.clone()),
            ])),
            TLine::Thinking(t) => lines.push(Line::from(Span::styled(
                format!("     ⋯ {t}"),
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            ))),
            TLine::Tool { summary, status } => lines.push(Line::from(Span::styled(
                format!("tool  {summary} [{status}]"),
                Style::default().fg(Color::Yellow),
            ))),
            TLine::Error(t) => lines.push(Line::from(Span::styled(
                format!("err  {t}"),
                Style::default().fg(Color::Red),
            ))),
            TLine::System(t) => lines.push(Line::from(Span::styled(
                t.clone(),
                Style::default().fg(Color::DarkGray),
            ))),
        }
    }
    if let Some(streaming) = &app.streaming {
        lines.push(Line::from(vec![
            Span::styled(
                "bot  ",
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(streaming.clone()),
            Span::styled("▌", Style::default().fg(Color::Magenta)),
        ]));
    }

    let title = match &app.active_session {
        Some(id) => format!(" transcript · {id} "),
        None => " transcript (open a session) ".to_string(),
    };
    // Keep the tail visible.
    let height = area.height.saturating_sub(2) as usize;
    let scroll = lines.len().saturating_sub(height) as u16;
    let para = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).title(title))
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0));
    f.render_widget(para, area);
}

fn draw_input(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Input;
    let border = if focused {
        Color::Cyan
    } else {
        Color::DarkGray
    };
    let content = if app.active_session.is_some() {
        app.input.clone()
    } else {
        "open a session to chat".to_string()
    };
    let para = Paragraph::new(content).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(border))
            .title(" message (Enter send · Tab focus · ^C quit) "),
    );
    f.render_widget(para, area);
    if focused && app.active_session.is_some() {
        f.set_cursor_position((area.x + 1 + app.input.len() as u16, area.y + 1));
    }
}

fn draw_status(f: &mut Frame, app: &App, area: Rect) {
    let provider = app.active_provider().unwrap_or("no provider");
    // Surface the active provider + a hint that Ctrl-P manages them.
    let text = format!(
        " {} · model: {} · {} · ^P providers ",
        app.status, provider, app.usage
    );
    let para = Paragraph::new(text).style(Style::default().fg(Color::Black).bg(Color::Cyan));
    f.render_widget(para, area);
}

/// Confirmation card overlay (design doc §7.4). Rendered when an approval is pending.
fn draw_approval(f: &mut Frame, card: &crate::app::ApprovalCard) {
    let area = centered(60, 30, f.area());
    f.render_widget(Clear, area);
    let body = vec![
        Line::from(Span::styled(
            card.summary.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!("reversibility: {}", card.reversibility)),
        Line::from(""),
        Line::from(Span::styled(
            "[y] approve   [a] always allow   [n] deny",
            Style::default().fg(Color::Cyan),
        )),
    ];
    let para = Paragraph::new(body)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow))
                .title(" approval required "),
        )
        .wrap(Wrap { trim: true });
    f.render_widget(para, area);
}

fn centered(pct_x: u16, pct_y: u16, area: Rect) -> Rect {
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - pct_y) / 2),
            Constraint::Percentage(pct_y),
            Constraint::Percentage((100 - pct_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - pct_x) / 2),
            Constraint::Percentage(pct_x),
            Constraint::Percentage((100 - pct_x) / 2),
        ])
        .split(v[1])[1]
}
