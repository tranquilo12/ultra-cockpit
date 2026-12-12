use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::sanitize::truncate_cells;
use crate::state::{AppState, KillFlowState};
use crate::theme::Theme;

/// Two-step confirmation modal for `K` emergency stop:
/// Displays the frozen exact target lanes & jobs; `Enter` confirms, `Esc` cancels.
/// Repeated `K`, pasted text, or target drift cannot accidentally confirm shutdown.
pub fn render_kill_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let KillFlowState::ConfirmTarget(ref frozen) = state.kill_flow else {
        return;
    };
    let ascii = theme.glyphs.ascii_only;
    let modal_w = area.width.min(68).max(36.min(area.width));
    let modal_h = (frozen.summary_lines.len() as u16 + 7)
        .min(area.height)
        .max(7.min(area.height));
    let x = area.x + area.width.saturating_sub(modal_w) / 2;
    let y = area.y + area.height.saturating_sub(modal_h) / 2;
    let rect = Rect {
        x,
        y,
        width: modal_w,
        height: modal_h,
    };

    frame.render_widget(Clear, rect);
    let inner_w = modal_w.saturating_sub(4) as usize;
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled(
        "CONFIRM EMERGENCY STOP (X-Ultra-Kill)",
        theme.danger(),
    )));
    lines.push(Line::from(""));
    if frozen.summary_lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "No active GPU/TPU leases currently burning.",
            theme.body(),
        )));
    } else {
        lines.push(Line::from(Span::styled(
            format!("Frozen target ({} active lane(s)):", frozen.lease_ids.len()),
            theme.heading(),
        )));
        for s in &frozen.summary_lines {
            lines.push(Line::from(Span::styled(
                truncate_cells(&format!("  {}", s), inner_w, ascii),
                theme.body(),
            )));
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        truncate_cells(
            "Enter: send STOP_REQUESTED (1,200s settle starts on release)   Esc: cancel",
            inner_w,
            ascii,
        ),
        theme.heading(),
    )));

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.danger());
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}
