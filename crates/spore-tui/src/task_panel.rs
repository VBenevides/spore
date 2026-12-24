use crate::{
    commands::{AgentView, OpsHit, OpsKind, OpsPanel, OpsRow, OpsTab, ops_elapsed},
    sanitize,
    theme::{Theme, Token},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::Line,
    widgets::{Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap},
};
use spore_protocol::{
    JobStatus,
    tasks::{Board, Status},
};

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn job_status(status: JobStatus) -> (&'static str, Token) {
    match status {
        JobStatus::Running => ("running", Token::Warning),
        JobStatus::Succeeded => ("succeeded", Token::Emerald),
        JobStatus::Failed => ("failed", Token::Error),
        JobStatus::TimedOut => ("timed out", Token::Error),
        JobStatus::Stalled => ("stalled", Token::Warning),
        JobStatus::Cancelled => ("cancelled", Token::Disabled),
        JobStatus::Blocked => ("blocked", Token::Warning),
        JobStatus::Interrupted => ("interrupted", Token::Error),
    }
}

fn agent_status(status: &str) -> Token {
    match status {
        "completed" => Token::Emerald,
        "failed" | "cancelled" => Token::Error,
        _ => Token::Warning,
    }
}

/// Text of one jobs or agents row. Exposed so a test can assert the visible
/// label without a terminal.
pub fn ops_line_text(row: &OpsRow, kind: OpsKind, now: u64) -> String {
    let mut panel = OpsPanel::new(kind, Vec::new(), None);
    panel.kind = kind;
    ops_line(row, &panel, now).0
}

fn ops_line(row: &OpsRow, panel: &OpsPanel, now: u64) -> (String, Token) {
    let elapsed = ops_elapsed(row.started_at(), row.finished_at(), now);
    let (status, token) = match row {
        OpsRow::Job(entry) => job_status(entry.status),
        OpsRow::Agent(entry) => (entry.status.as_str(), agent_status(&entry.status)),
    };
    let id = sanitize(row.id());
    let status = sanitize(status);
    match (panel.kind, row) {
        (OpsKind::Jobs | OpsKind::Services, OpsRow::Job(entry)) => {
            // A service runs until the session ends. Name its kind so the
            // service group is distinct from the job group above it.
            let service = entry.kind == spore_protocol::JobKind::Service;
            let kind = if service { " · service" } else { "" };
            // A running service shows the loop glyph. A stopped service shows
            // a static mark in the same column, so rows stay aligned.
            let glyph = if service {
                if entry.status == spore_protocol::JobStatus::Running {
                    format!("{} ", crate::spinner::wall_glyph(false))
                } else {
                    format!("{} ", crate::spinner::STOPPED)
                }
            } else {
                String::new()
            };
            // A finished row names the exit code, so a failed service is
            // visible without opening its output.
            let exit = match entry.exit_code {
                Some(code) if entry.status != spore_protocol::JobStatus::Running => {
                    format!(" · exit {code}")
                }
                _ => String::new(),
            };
            (
                format!(
                    "{glyph}{status:<11} {elapsed:>5}  {id} · {}{kind}{exit}",
                    sanitize(&entry.command)
                ),
                token,
            )
        }
        (OpsKind::Agents, OpsRow::Agent(entry)) => (
            format!(
                "{status:<11} {elapsed:>5}  {id} · {} · {}",
                sanitize(&entry.session_id),
                sanitize(&entry.task)
            ),
            token,
        ),
        _ => (String::new(), token),
    }
}

fn ops_start(panel: &OpsPanel, capacity: usize, max_start: usize) -> usize {
    let mut start = panel.scroll.min(max_start);
    if panel.selected < start {
        return panel.selected;
    }
    if panel.selected >= start.saturating_add(capacity) {
        start = panel.selected + 1 - capacity;
    }
    start
}

fn ops_row_style(selected: bool, token: Token, theme: Theme) -> ratatui::style::Style {
    if !selected {
        return theme.style(token);
    }
    if token != Token::Warning {
        return theme.selected();
    }
    // A running job keeps its yellow when selected.
    theme
        .style(Token::Warning)
        .bg(theme.color(Token::SelectedBg))
        .add_modifier(ratatui::style::Modifier::BOLD)
}

fn ops_empty_text(kind: OpsKind) -> &'static str {
    match kind {
        OpsKind::Jobs => "No jobs recorded",
        OpsKind::Services => "No services recorded",
        OpsKind::Agents => "No delegated agents recorded",
    }
}

/// Rows needed by a jobs or agents panel. The header and hint take six rows
/// including the border. Long lists stop at sixteen visible rows and scroll.
pub fn ops_panel_rows(visible_len: usize) -> u16 {
    u16::try_from(visible_len.clamp(1, 16)).unwrap_or(16) + 6
}

/// Centered jobs/agents overlay. Returns one full-width hit rect per visible
/// row so the event loop can select jobs and open agents on click.
pub fn draw_ops_panel(frame: &mut Frame, panel: &OpsPanel, theme: Theme) -> Vec<OpsHit> {
    let area = frame.area();
    let visible = panel.visible();
    let rows = ops_panel_rows(visible.len());
    let rect = crate::theme::content_modal_below(area, rows, crate::theme::MODAL_RESERVED_TOP);
    let inner = crate::components::panel(frame, rect, panel.kind.title(), theme, Token::Cyan);
    if inner.width < 16 || inner.height < 5 {
        frame.render_widget(
            Paragraph::new("Resize terminal. Esc closes.").wrap(Wrap { trim: false }),
            inner,
        );
        return Vec::new();
    }
    let now = unix_now();
    let (current, all) = panel.counts();
    let tab = |label: String, active: bool, theme: Theme| {
        if active {
            ratatui::text::Span::styled(label, theme.accent())
        } else {
            ratatui::text::Span::styled(label, theme.style(Token::Muted))
        }
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            tab(
                format!("Current Session ({current})"),
                panel.tab == OpsTab::Current,
                theme,
            ),
            ratatui::text::Span::styled(" · ", theme.style(Token::Muted)),
            tab(
                format!("All Sessions ({all})"),
                panel.tab == OpsTab::All,
                theme,
            ),
        ])),
        Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        },
    );
    let header = match panel.kind {
        OpsKind::Jobs | OpsKind::Services => {
            format!("  {:<11} {:>5}  ID · COMMAND", "STATUS", "ELAPSED")
        }
        OpsKind::Agents => format!("  {:<11} {:>5}  ID · SESSION · TASK", "STATUS", "ELAPSED"),
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            crate::components::ellipsize(&header, usize::from(inner.width), theme.ascii),
            theme.style(Token::Muted),
        )),
        Rect {
            x: inner.x,
            y: inner.y.saturating_add(1),
            width: inner.width,
            height: 1,
        },
    );
    let visible = panel.visible();
    let capacity = usize::from(inner.height.saturating_sub(3).max(1));
    let max_start = visible.len().saturating_sub(capacity);
    let start = ops_start(panel, capacity, max_start);
    let mut hits = Vec::new();
    for (offset, row) in visible.iter().skip(start).take(capacity).enumerate() {
        let y = inner.y.saturating_add(2).saturating_add(offset as u16);
        let selected = start + offset == panel.selected;
        let (text, token) = ops_line(row, panel, now);
        let text = format!("{} {text}", if selected { theme.marker() } else { " " });
        let style = ops_row_style(selected, token, theme);
        frame.render_widget(
            Paragraph::new(Line::styled(
                crate::components::ellipsize(&text, usize::from(inner.width), theme.ascii),
                style,
            )),
            Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: 1,
            },
        );
        hits.push(OpsHit {
            rect: Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: 1,
            },
            index: start + offset,
        });
    }
    if visible.is_empty() {
        frame.render_widget(
            Paragraph::new(ops_empty_text(panel.kind)).style(theme.style(Token::Muted)),
            Rect {
                x: inner.x,
                y: inner.y.saturating_add(2),
                width: inner.width,
                height: 1,
            },
        );
    }
    let hint = match panel.kind {
        OpsKind::Jobs | OpsKind::Services => {
            "Tab/←→ switch · ↑↓ select · Enter output · d cancel · p/r/x follow-up · Esc close"
        }
        OpsKind::Agents => "Tab/←→ switch · ↑↓ select · Enter open · Esc close",
    };
    frame.render_widget(
        Paragraph::new(Line::styled(
            crate::components::ellipsize(hint, usize::from(inner.width), theme.ascii),
            theme.style(Token::Muted),
        )),
        Rect {
            x: inner.x,
            y: inner.bottom().saturating_sub(1),
            width: inner.width,
            height: 1,
        },
    );
    hits
}

fn push_text(lines: &mut Vec<Line<'static>>, text: &str, style: Style, limit: usize) {
    for line in sanitize(text).lines().take(256) {
        let line: String = line.chars().take(limit).collect();
        lines.push(Line::styled(line, style));
    }
}

/// Delegated-agent detail rendered in the conversation viewport.
/// Output of a job, then its stderr, one bounded block each.
fn push_job_body(lines: &mut Vec<Line<'static>>, view: &AgentView, theme: Theme) {
    if view.summary.output_truncated {
        lines.push(Line::styled(
            "(output truncated)",
            theme.style(Token::Muted),
        ));
    }
    let body = |lines: &mut Vec<Line<'static>>, text: &str, style: Style| {
        for line in sanitize(text).lines().take(4000) {
            lines.push(Line::styled(
                line.chars().take(8000).collect::<String>(),
                style,
            ));
        }
    };
    body(lines, &view.summary.output, theme.style(Token::Text));
    if let Some(error) = &view.summary.error {
        lines.push(Line::styled("stderr", theme.style(Token::Cyan)));
        body(lines, error, theme.style(Token::Error));
    }
}

fn push_agent_transcript(lines: &mut Vec<Line<'static>>, view: &AgentView, theme: Theme) {
    if view.transcript.is_empty() {
        return;
    }
    lines.push(Line::styled("Transcript", theme.style(Token::Cyan)));
    for message in view.transcript.iter().take(256) {
        let mut label = sanitize(&message.role);
        if let Some(tool) = &message.tool {
            label.push_str(&format!(" · {}", sanitize(tool)));
        }
        lines.push(Line::styled(
            label,
            if message.is_error {
                theme.style(Token::Error)
            } else {
                theme.style(Token::Cyan)
            },
        ));
        push_text(
            lines,
            &message.text,
            if message.is_error {
                theme.style(Token::Error)
            } else {
                theme.style(Token::Text)
            },
            4000,
        );
    }
}

pub fn draw_agent_view(frame: &mut Frame, area: Rect, view: &AgentView, theme: Theme) {
    let now = unix_now();
    let elapsed = ops_elapsed(view.summary.started_at, view.summary.finished_at, now);
    let label = if view.job { "[JOB]" } else { "[SUB-AGENT]" };
    let mut lines = vec![Line::styled(
        format!(
            "{label} {} · {} · {elapsed}",
            sanitize(&view.summary.id),
            sanitize(&view.summary.status)
        ),
        theme.accent(),
    )];
    push_text(
        &mut lines,
        &view.summary.task,
        theme.style(Token::TextBright),
        4000,
    );
    if view.job {
        push_job_body(&mut lines, view, theme);
    } else if let Some(error) = &view.summary.error {
        push_text(&mut lines, error, theme.style(Token::Error), 4000);
    } else {
        if view.summary.output_truncated {
            lines.push(Line::styled(
                "(output truncated)",
                theme.style(Token::Muted),
            ));
        }
        push_text(
            &mut lines,
            &view.summary.output,
            theme.style(Token::Muted),
            8000,
        );
    }
    push_agent_transcript(&mut lines, view, theme);
    let width = crate::theme::modal_width(area.width);
    let text_width = width.saturating_sub(2).max(1);
    let paragraph = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .style(theme.surface());
    let line_rows = paragraph.line_count(text_width);
    let rect = crate::theme::content_modal(area, line_rows);
    let body = crate::components::panel(
        frame,
        rect,
        if view.job {
            "Job output"
        } else {
            "Agent detail"
        },
        theme,
        Token::Cyan,
    );
    let rows = paragraph.line_count(body.width.max(1));
    let bottom = u16::try_from(rows.saturating_sub(usize::from(body.height))).unwrap_or(u16::MAX);
    view.bottom.set(bottom);
    let scroll = if view.follow { bottom } else { view.scroll };
    frame.render_widget(paragraph.scroll((scroll, 0)), body);
    if bottom > 0 {
        let mut bar = ScrollbarState::new(rows)
            .position(usize::from(scroll))
            .viewport_content_length(usize::from(body.height));
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight).style(theme.style(Token::Cyan)),
            rect,
            &mut bar,
        );
    }
}

pub fn draw_agents(frame: &mut Frame, agents: &[crate::AgentRow], scroll: u16, theme: Theme) {
    let area = frame.area();
    let width = crate::theme::modal_width(area.width);
    let height = area.height.saturating_sub(2).min(26);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let inner = crate::components::panel(
        frame,
        rect,
        "Delegation - inspect and apply through the delegate tools",
        theme,
        Token::Cyan,
    );
    let areas = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).split(inner);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let mut lines = Vec::new();
    for agent in agents {
        let elapsed = now.saturating_sub(agent.started);
        let style = match agent.status.as_str() {
            "completed" => Token::Emerald,
            "failed" | "cancelled" => Token::Error,
            _ => Token::Warning,
        };
        lines.push(Line::styled(
            format!(
                "{} {:<9} {:>4}s  {}",
                sanitize(&agent.id),
                sanitize(&agent.status),
                elapsed,
                sanitize(&agent.task),
            ),
            theme.style(style),
        ));
        if let Some(error) = &agent.error {
            lines.push(Line::styled(
                format!("  {}", sanitize(error)),
                theme.style(Token::Error),
            ));
        } else if agent.status == "running" && !agent.output.is_empty() {
            let last = agent.output.lines().last().unwrap_or_default();
            lines.push(Line::styled(
                format!("  {}", sanitize(last)),
                theme.style(Token::Muted),
            ));
        }
    }
    if lines.is_empty() {
        lines.push(Line::from("No delegated agents for this session"));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0))
            .style(theme.surface()),
        areas[0],
    );
    frame.render_widget(
        Paragraph::new("Esc close | Up/Down scroll").style(theme.style(Token::Muted)),
        areas[1],
    );
}

pub fn draw(frame: &mut Frame, board: &Board, scroll: u16, theme: Theme) {
    let area = frame.area();
    let width = crate::theme::modal_width(area.width);
    let height = area.height.saturating_sub(2).min(28);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let inner = crate::components::panel(
        frame,
        rect,
        "Tasks - saved session metadata",
        theme,
        Token::Cyan,
    );
    let areas = Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).split(inner);
    let mut lines = Vec::new();
    for phase in &board.phases {
        lines.push(Line::styled(
            sanitize(&phase.name),
            theme.style(Token::Cyan),
        ));
        for task in &phase.tasks {
            let marker = match task.status {
                Status::Pending => "[ ]",
                Status::Active => "[>]",
                Status::Completed => "[x]",
                Status::Dropped => "[-]",
            };
            lines.push(Line::from(format!("{marker} {}", sanitize(&task.title))));
            if let Some(evidence) = &task.evidence {
                lines.push(Line::styled(
                    format!("  {}", sanitize(evidence)),
                    theme.style(Token::Muted),
                ));
            }
        }
    }
    if lines.is_empty() {
        lines.push(Line::from("No tasks recorded"));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0))
            .style(theme.surface()),
        areas[0],
    );
    frame.render_widget(
        Paragraph::new(format!(
            "Revision {} | Up/Down: scroll\nEsc or Ctrl+T: close",
            board.revision
        ))
        .style(theme.style(Token::Muted)),
        areas[1],
    );
}
