use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::sanitize::truncate_cells;
use crate::state::{AppState, KillFlowState};
use crate::theme::Theme;

pub fn render_footer(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let ascii = theme.glyphs.ascii_only;
    let w = area.width as usize;

    let (text, style) = match &state.kill_flow {
        KillFlowState::ConfirmTarget(_) => (
            "KILL CONFIRM: Enter confirm stop   Esc cancel (repeats ignored)".to_string(),
            theme.danger(),
        ),
        KillFlowState::RequestSent { target_count } => (
            format!("STOP SENT ({target_count} target(s)) — awaiting durable daemon acknowledgement…"),
            theme.danger(),
        ),
        KillFlowState::Invalidated { reason } => (
            format!("STOP CANCELLED: {reason}   (Esc dismiss)"),
            theme.danger(),
        ),
        KillFlowState::Outcome { outcome, detail } => (
            format!("STOP OUTCOME: {} — {}   (Esc dismiss)", outcome.label(), detail),
            theme.hold(),
        ),
        KillFlowState::Normal => {
            if state.search_input_active {
                (
                    format!(
                        "SEARCH: /{}   Enter submit   Esc cancel (K disabled while typing)",
                        state.search_buffer
                    ),
                    theme.heading(),
                )
            } else {
                let mut base = if w >= 72 {
                    "1-5 Inspect   j/k Select   / Search   r Refresh   d Doctor   K Stop   q Quit"
                        .to_string()
                } else {
                    "1-5 Tab  / Find  r Ref  K Stop  q Quit".to_string()
                };
                if let Some(ref notice) = state.status_notice {
                    base = format!("{base}   | {notice}");
                }
                (base, theme.secondary())
            }
        }
    };

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(truncate_cells(&text, w, ascii), style))),
        area,
    );
}
