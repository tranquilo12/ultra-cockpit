use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ultra_contract::{AdmissionBannerState, SocketEvidenceState};

use crate::sanitize::truncate_cells;
use crate::state::AppState;
use crate::theme::Theme;

/// Operational status header (Rows 1–2):
/// Row 1: `ADMISSION   ALLOW|HOLD|BLOCKED   <exact blocking reason>   Ledger age Xs`
/// Row 2: `Mac  <Loopback only>    Colab socket evidence  <PASS|STALE|VIOLATION|UNKNOWN>`
pub fn render_header(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let ascii = theme.glyphs.ascii_only;
    let emergency = state.is_emergency_active();
    let w = area.width as usize;

    let (state_word, state_style) = match state.snapshot.admission_state {
        AdmissionBannerState::Allow => ("ALLOW  ", theme.accent(emergency)),
        AdmissionBannerState::Hold => ("HOLD   ", theme.hold()),
        AdmissionBannerState::Blocked => ("BLOCKED", theme.danger()),
    };

    let age_text = if !state.snapshot.daemon_connected {
        "DAEMON OFFLINE".to_string()
    } else {
        format!("Ledger age {}s", state.snapshot.ledger_age_s)
    };

    let prefix = "ADMISSION   ";
    let left_fixed = prefix.len() + state_word.len() + 2;
    let right_len = age_text.len() + 2;
    let reason_budget = w.saturating_sub(left_fixed + right_len);
    let reason = truncate_cells(&state.snapshot.admission_reason, reason_budget, ascii);
    let used_left = left_fixed + unicode_width::UnicodeWidthStr::width(reason.as_str());
    let gap = w.saturating_sub(used_left + age_text.len());

    let row1 = Line::from(vec![
        Span::styled(prefix, theme.secondary()),
        Span::styled(state_word, state_style),
        Span::styled("  ", theme.body()),
        Span::styled(reason, theme.heading()),
        Span::styled(" ".repeat(gap), theme.body()),
        Span::styled(
            age_text,
            if !state.snapshot.daemon_connected || state.snapshot.ledger_age_s > 900 {
                theme.danger()
            } else {
                theme.secondary()
            },
        ),
    ]);

    let mut lines = vec![row1];

    if area.height >= 2 {
        let mac_style = if state.snapshot.doctor.mac_loopback_ok {
            theme.body()
        } else {
            theme.danger()
        };
        let (sock_word, sock_style) = match state.snapshot.colab_socket_evidence {
            SocketEvidenceState::Pass => ("PASS", theme.accent(emergency)),
            SocketEvidenceState::Stale => ("STALE", theme.hold()),
            SocketEvidenceState::Violation => ("VIOLATION", theme.danger()),
            SocketEvidenceState::Unknown => ("UNKNOWN", theme.hold()),
        };

        let mac_val = truncate_cells(&state.snapshot.mac_binding_status, 22, ascii);
        let row2_spans = if w >= 68 {
            vec![
                Span::styled("Mac         ", theme.secondary()),
                Span::styled(format!("{mac_val:<19}"), mac_style),
                Span::styled("  Colab socket evidence  ", theme.secondary()),
                Span::styled(sock_word, sock_style),
            ]
        } else {
            vec![
                Span::styled("Mac ", theme.secondary()),
                Span::styled(truncate_cells(&mac_val, 14, ascii), mac_style),
                Span::styled("  Colab sock ", theme.secondary()),
                Span::styled(sock_word, sock_style),
            ]
        };
        lines.push(Line::from(row2_spans));
    }

    frame.render_widget(Paragraph::new(lines), area);
}
