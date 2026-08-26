//! Rendering: turns [`App`] state into a ratatui frame. Pure view; no state changes.

use crate::app::{App, Focus, Line as TLine, ProviderMode, Screen};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};

/// Max visible rows the input box grows to before it scrolls internally.
const INPUT_MAX_ROWS: usize = 8;

/// Number of wrapped rows `text` needs at `width` columns (min 1), counting newlines.
fn wrapped_rows(text: &str, width: usize) -> usize {
    let w = width.max(1);
    let mut rows = 0usize;
    for line in text.split('\n') {
        let chars = line.chars().count();
        rows += (chars / w) + 1; // at least one row per logical line
    }
    rows.max(1)
}

pub fn draw(f: &mut Frame, app: &App) {
    // The input box grows with what you're typing (up to a cap) so long messages stay
    // readable instead of scrolling off a one-line box.
    let inner_w = f.area().width.saturating_sub(2) as usize;
    let input_rows = wrapped_rows(&app.input, inner_w).min(INPUT_MAX_ROWS);
    let input_h = (input_rows + 2) as u16; // + borders

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(input_h),
            Constraint::Length(1),
        ])
        .split(f.area());

    let top = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(30), Constraint::Percentage(70)])
        .split(root[0]);

    draw_sessions(f, app, top[0]);
    // With sessions open, a one-row tab strip sits above the transcript so you can see
    // and switch between everything you have open.
    if app.open.is_empty() {
        draw_transcript(f, app, top[1]);
    } else {
        let right = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .split(top[1]);
        draw_tabs(f, app, right[0]);
        draw_transcript(f, app, right[1]);
    }
    draw_input(f, app, root[1]);
    draw_status(f, app, root[2]);

    if let Some(card) = app.pending() {
        draw_approval(f, card);
    }
    // The providers/settings screen renders as a centered overlay on top.
    if app.screen == Screen::Providers {
        draw_providers(f, app);
    }
    if app.show_help {
        draw_help(f);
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
                "[Enter] use   [m] cycle model   [n] add provider   [Esc] back",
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

/// The open-session tab strip (one row above the transcript).
fn draw_tabs(f: &mut Frame, app: &App, area: Rect) {
    let mut spans: Vec<Span> = Vec::new();
    for (i, tab) in app.open_tabs().iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        let dot = if tab.busy { "● " } else { "" };
        let style = if tab.active {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        spans.push(Span::styled(format!(" {dot}{} ", tab.title), style));
    }
    spans.push(Span::styled(
        "  ^←/^→ switch · ^W close",
        Style::default().fg(Color::DarkGray),
    ));
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_transcript(f: &mut Frame, app: &App, area: Rect) {
    let mut lines: Vec<Line> = Vec::new();
    for item in app.transcript() {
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
            TLine::Tool { summary, status } => {
                let color = match status.as_str() {
                    "Ok" | "ok" => Color::Green,
                    "Failed" | "failed" => Color::Red,
                    "running" => Color::Cyan,
                    _ => Color::Yellow,
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        "tool ",
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(summary.clone(), Style::default().fg(color)),
                ]));
            }
            TLine::ToolOut(t) => lines.push(Line::from(Span::styled(
                format!("   │ {t}"),
                Style::default().fg(Color::DarkGray),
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
    if let Some(streaming) = app.streaming() {
        lines.push(Line::from(vec![
            Span::styled(
                "bot  ",
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(streaming.to_string()),
            Span::styled("▌", Style::default().fg(Color::Magenta)),
        ]));
    }

    // Compute total *wrapped* rows so the tail is fully visible and scrolling is accurate.
    let inner_w = area.width.saturating_sub(2) as usize;
    let height = area.height.saturating_sub(2) as usize;
    let total_rows: usize = lines.iter().map(|l| (l.width() / inner_w.max(1)) + 1).sum();
    let base = total_rows.saturating_sub(height); // bottom-following offset
    let user = app.transcript_scroll().min(base); // clamp "scrolled up" amount
    let scroll = (base - user) as u16;

    let scrolled = user > 0;
    let title = match (&app.active_session, scrolled) {
        (Some(id), false) => format!(" transcript · {id}  (PgUp/PgDn scroll) "),
        (Some(id), true) => format!(" transcript · {id}  ↑ scrolled · End→bottom "),
        (None, _) => " transcript (open a session) ".to_string(),
    };
    let border = if scrolled {
        Color::Yellow
    } else {
        Color::DarkGray
    };
    let para = Paragraph::new(lines)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border))
                .title(title),
        )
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
    let has_session = app.active_session.is_some();
    let content = if has_session {
        app.input.clone()
    } else {
        "open a session to chat".to_string()
    };

    let inner_w = area.width.saturating_sub(2).max(1) as usize;
    let inner_h = area.height.saturating_sub(2).max(1) as usize;
    // Cursor is after the last char; compute its wrapped (row, col).
    let chars = app.input.chars().count();
    let cur_row = chars / inner_w;
    let cur_col = chars % inner_w;
    // When the text is taller than the box, scroll so the cursor row stays visible.
    let total_rows = wrapped_rows(&content, inner_w);
    let vscroll = total_rows.saturating_sub(inner_h) as u16;

    let para = Paragraph::new(content)
        .wrap(Wrap { trim: false })
        .scroll((vscroll, 0))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border))
                .title(" message (Enter send · Tab focus · ^C quit) "),
        );
    f.render_widget(para, area);
    if focused && has_session {
        let vis_row = (cur_row as u16).saturating_sub(vscroll);
        f.set_cursor_position((area.x + 1 + cur_col as u16, area.y + 1 + vis_row));
    }
}

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn draw_status(f: &mut Frame, app: &App, area: Rect) {
    let provider = app.active_provider().unwrap_or("no provider");
    // A spinner while the agent is working makes latency legible.
    let busy = if app.is_busy() {
        format!("{} ", SPINNER[app.spinner % SPINNER.len()])
    } else {
        String::new()
    };
    let auto = if app.auto_approve() {
        "AUTO-APPROVE · "
    } else {
        ""
    };
    let text = format!(
        " {busy}{} · model: {} · {}{} · ^P providers · ^A auto · ? help ",
        app.status,
        provider,
        auto,
        app.usage()
    );
    let para = Paragraph::new(text).style(Style::default().fg(Color::Black).bg(Color::Cyan));
    f.render_widget(para, area);
}

/// Keybinding help overlay (toggled with `?`).
fn draw_help(f: &mut Frame) {
    let area = centered(56, 60, f.area());
    f.render_widget(Clear, area);
    let rows = [
        ("Enter", "send message / open selected session (as a tab)"),
        ("Ctrl-N", "new session"),
        ("Ctrl-←/→", "switch between open session tabs"),
        ("Ctrl-W", "close the current session tab"),
        ("Ctrl-P", "providers & settings (add key / model)"),
        ("Tab", "switch focus (sessions ↔ input)"),
        ("↑ / ↓", "move selection"),
        ("PgUp/PgDn", "scroll transcript · Home/End = top/bottom"),
        ("y / a / n", "approve / always-allow / deny a tool"),
        ("Ctrl-A", "toggle auto-approve (loop) mode"),
        ("p / x", "approve / deny a plan"),
        ("?", "toggle this help"),
        ("Ctrl-C", "quit"),
    ];
    let mut lines: Vec<Line> = rows
        .iter()
        .map(|(k, d)| {
            Line::from(vec![
                Span::styled(format!("  {k:<10}"), Style::default().fg(Color::Cyan)),
                Span::raw(*d),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  press ? or Esc to close",
        Style::default().fg(Color::DarkGray),
    )));
    let para = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title(" keys "),
    );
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
