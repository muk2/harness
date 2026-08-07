//! Rendering: turns [`App`] state into a ratatui frame. Pure view; no state changes.

use crate::app::{App, Focus, Line as TLine};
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
    let text = format!(" {} · {} ", app.status, app.usage);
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
