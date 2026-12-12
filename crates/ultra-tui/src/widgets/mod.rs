pub mod allowances;
pub mod footer;
pub mod header;
pub mod inspector;
pub mod kill_modal;
pub mod leases;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::layout::{LayoutMode, choose_layout_mode, split_chrome, split_two_columns};
use crate::sanitize::truncate_cells;
use crate::state::{AppState, KillFlowState};
use crate::theme::Theme;

/// Render the full Edward Tufte cockpit TUI deterministically from immutable `AppState`.
pub fn draw(frame: &mut Frame<'_>, state: &AppState, theme: &Theme) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let mode = choose_layout_mode(area);
    let chrome = split_chrome(area);

    // 1. Operational status header (Rows 1–2)
    header::render_header(frame, chrome.header, state, theme);

    // 2. Body arranged by breakpoint
    match mode {
        LayoutMode::Standard | LayoutMode::Wide => {
            render_two_column_body(frame, chrome.body, state, theme, mode);
        }
        LayoutMode::Narrow => {
            render_narrow_body(frame, chrome.body, state, theme);
        }
        LayoutMode::Compact => {
            render_compact_body(frame, chrome.body, state, theme);
        }
    }

    // 3. Context-sensitive footer / action strip
    if chrome.footer.height > 0 {
        footer::render_footer(frame, chrome.footer, state, theme);
    }

    // 4. Kill confirmation overlay (when active)
    if matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)) {
        kill_modal::render_kill_modal(frame, area, state, theme);
    }
}

fn render_two_column_body(
    frame: &mut Frame<'_>,
    body: Rect,
    state: &AppState,
    theme: &Theme,
    mode: LayoutMode,
) {
    // 1-row top breathing room so the header separates naturally by whitespace.
    let inner = if body.height > 4 {
        Rect {
            x: body.x,
            y: body.y + 1,
            width: body.width,
            height: body.height - 1,
        }
    } else {
        body
    };

    let cols = split_two_columns(inner, mode);

    // Left column: ACTIVE LEASES -> ALLOWANCES -> Recent events
    let leases_h = 9u16.min(cols.left.height);
    let rem_after_leases = cols.left.height.saturating_sub(leases_h);
    let allowances_h = 8u16.min(rem_after_leases);
    let events_h = rem_after_leases.saturating_sub(allowances_h);

    let left_rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(leases_h),
            Constraint::Length(allowances_h),
            Constraint::Length(events_h),
        ])
        .split(cols.left);

    leases::render_leases(frame, left_rows[0], state, theme);
    allowances::render_allowances(frame, left_rows[1], state, theme);
    if left_rows[2].height > 0 {
        render_recent_events(frame, left_rows[2], state, theme);
    }

    // Center 1-cell vertical rule
    let rule_lines: Vec<Line<'_>> = (0..cols.divider.height)
        .map(|_| Line::from(Span::styled(theme.glyphs.v_rule, theme.rule())))
        .collect();
    frame.render_widget(Paragraph::new(rule_lines), cols.divider);

    // Right column (padded 1 cell left of the vertical rule for crisp visual breathing room)
    let right_padded = if cols.right.width > 2 {
        Rect {
            x: cols.right.x + 1,
            y: cols.right.y,
            width: cols.right.width - 1,
            height: cols.right.height,
        }
    } else {
        cols.right
    };
    inspector::render_inspector(frame, right_padded, state, theme, mode);
}

/// Explicit `80×24` single-column row budget (Astral responsive spec):
/// Rows 3–8 Leases · Rows 9–14 Allowances · Rows 15–20 Inspector · Rows 21–22 Event/Settlement · Row 23 Kill/Status
fn render_narrow_body(frame: &mut Frame<'_>, body: Rect, state: &AppState, theme: &Theme) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(6), // Leases + rate + outbox + settlement
            Constraint::Length(6), // Compact allowances
            Constraint::Min(5),    // Active inspector tab + selected item
            Constraint::Length(2), // Last event + settlement/kill banner
        ])
        .split(body);

    leases::render_leases_compact(frame, chunks[0], state, theme);
    allowances::render_allowances_compact(frame, chunks[1], state, theme);
    inspector::render_inspector_compact(frame, chunks[2], state, theme);
    render_narrow_tail(frame, chunks[3], state, theme);
}

/// Below `80×24`: never blank! Always shows operational lanes, rate, outbox, settlement, and kill path.
fn render_compact_body(frame: &mut Frame<'_>, body: Rect, state: &AppState, theme: &Theme) {
    leases::render_leases_compact(frame, body, state, theme);
}

fn render_recent_events(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    if area.height < 2 {
        return;
    }
    let ascii = theme.glyphs.ascii_only;
    let w = area.width as usize;
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled("RECENT EVENTS", theme.secondary())));
    let max_rows = (area.height as usize).saturating_sub(1);
    if state.snapshot.recent_events.is_empty() {
        lines.push(Line::from(Span::styled("No events recorded.", theme.secondary())));
    } else {
        for ev in state.snapshot.recent_events.iter().take(max_rows) {
            let prefix = format!("#{:<4} ", ev.event_id);
            let avail = w.saturating_sub(prefix.len());
            let summary = truncate_cells(&ev.summary, avail, ascii);
            let style = match ev.severity.as_str() {
                "CRITICAL" => theme.danger(),
                "WARN" => theme.hold(),
                _ => theme.body(),
            };
            lines.push(Line::from(vec![
                Span::styled(prefix, theme.secondary()),
                Span::styled(summary, style),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_narrow_tail(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let ascii = theme.glyphs.ascii_only;
    let w = area.width as usize;
    let mut lines = Vec::new();
    if let Some(ev) = state.snapshot.recent_events.first() {
        let text = format!("#{} {}", ev.event_id, ev.summary);
        lines.push(Line::from(Span::styled(
            truncate_cells(&text, w, ascii),
            theme.secondary(),
        )));
    } else {
        lines.push(Line::from(Span::styled("No recent events", theme.secondary())));
    }
    if area.height >= 2 {
        let dot = theme.glyphs.sep_dot;
        let line2 = match &state.kill_flow {
            KillFlowState::Outcome { outcome, detail } => {
                format!("STOP: {} - {}", outcome.label(), detail)
            }
            KillFlowState::Invalidated { reason } => format!("STOP INVALIDATED: {reason}"),
            KillFlowState::RequestSent { target_count } => {
                format!("STOP SENT ({target_count} lease(s)); awaiting daemon ack")
            }
            _ => format!(
                "Settlement: {}  {dot}  Outbox: {} pending",
                state.snapshot.settlement.label,
                state.snapshot.outbox_pending.len()
            ),
        };
        let style = match &state.kill_flow {
            KillFlowState::Invalidated { .. } | KillFlowState::RequestSent { .. } => theme.danger(),
            KillFlowState::Outcome { .. } => theme.hold(),
            _ => theme.body(),
        };
        lines.push(Line::from(Span::styled(
            truncate_cells(&line2, w, ascii),
            style,
        )));
    }
    frame.render_widget(Paragraph::new(lines), area);
}
