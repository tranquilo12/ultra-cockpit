use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ultra_domain::{LaneKind, LeaseState};

use crate::sanitize::{pad_left_cells, pad_right_cells, truncate_cells};
use crate::state::AppState;
use crate::theme::Theme;

/// Full operational lease table for `120×36` and `160×48` left column.
pub fn render_leases(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let ascii = theme.glyphs.ascii_only;
    let emergency = state.is_emergency_active();
    let w = area.width as usize;

    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled("ACTIVE LEASES", theme.heading())));
    lines.push(Line::from(Span::styled(
        format!(
            "{}{}{}{} {}",
            pad_left_cells("Lane", 6, ascii),
            pad_left_cells("Device", 11, ascii),
            pad_left_cells("State", 10, ascii),
            pad_right_cells("Rate", 7, ascii),
            pad_right_cells("Held", 7, ascii),
        ),
        theme.secondary(),
    )));

    for lane in [LaneKind::Gpu, LaneKind::Tpu] {
        let active = state.snapshot.active_leases.iter().find(|l| l.lane == lane);
        if let Some(l) = active {
            let st_style = match l.state {
                LeaseState::Active => theme.accent(emergency),
                LeaseState::StopRequested | LeaseState::Unknown => theme.danger(),
                LeaseState::Settling | LeaseState::ReleaseConfirmed => theme.hold(),
                _ => theme.body(),
            };
            lines.push(Line::from(vec![
                Span::styled(pad_left_cells(lane.as_str(), 6, ascii), theme.heading()),
                Span::styled(
                    pad_left_cells(l.accelerator.short_name(), 11, ascii),
                    theme.body(),
                ),
                Span::styled(pad_left_cells(l.state.short_label(), 10, ascii), st_style),
                Span::styled(
                    pad_right_cells(&format_int(l.rate_max_mcu_h.0), 7, ascii),
                    theme.body(),
                ),
                Span::styled(" ", theme.body()),
                Span::styled(
                    pad_right_cells(&format_int(l.reserved_mcu.0), 7, ascii),
                    theme.body(),
                ),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled(pad_left_cells(lane.as_str(), 6, ascii), theme.secondary()),
                Span::styled(pad_left_cells("-", 11, ascii), theme.secondary()),
                Span::styled(pad_left_cells("IDLE", 10, ascii), theme.secondary()),
                Span::styled(pad_right_cells("0", 7, ascii), theme.secondary()),
                Span::styled(" ", theme.body()),
                Span::styled(pad_right_cells("0", 7, ascii), theme.secondary()),
            ]));
        }
    }

    lines.push(Line::from(""));

    let rate_over = state.snapshot.combined_rate_mcu_h > state.snapshot.max_combined_rate_mcu_h;
    let rate_str = format!(
        "{} / {} mCU/h",
        format_int(state.snapshot.combined_rate_mcu_h.0),
        format_int(state.snapshot.max_combined_rate_mcu_h.0)
    );
    lines.push(kv_line(
        "Total rate",
        &rate_str,
        w.min(44),
        if rate_over { theme.danger() } else { theme.heading() },
        theme,
    ));

    let outbox_cnt = state.snapshot.outbox_pending.len();
    let outbox_str = if outbox_cnt == 0 {
        "0 pending".to_string()
    } else {
        format!("{outbox_cnt} pending")
    };
    lines.push(kv_line(
        "Outbox",
        &outbox_str,
        w.min(44),
        if outbox_cnt > 0 {
            theme.hold()
        } else {
            theme.body()
        },
        theme,
    ));

    let settle_style = if state.snapshot.settlement.awaiting_balance_refresh
        || state.snapshot.settlement.cooldown_remaining_s.is_some()
        || state.snapshot.settlement.label.contains("Await")
    {
        theme.hold()
    } else {
        theme.body()
    };
    lines.push(kv_line(
        "Settlement",
        &state.snapshot.settlement.label,
        w.min(44),
        settle_style,
        theme,
    ));

    frame.render_widget(Paragraph::new(lines), area);
}

/// Compact operational leases block for `80×24` and `<80×24` emergency views.
pub fn render_leases_compact(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let ascii = theme.glyphs.ascii_only;
    let w = area.width as usize;
    let emergency = state.is_emergency_active();
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled("ACTIVE LEASES", theme.heading())));

    for lane in [LaneKind::Gpu, LaneKind::Tpu] {
        let row = if let Some(l) = state.snapshot.active_leases.iter().find(|x| x.lane == lane) {
            format!(
                "{:<4} {:<10} {:<9} {:>6} mCU/h  held {:>6}",
                lane.as_str(),
                l.accelerator.short_name(),
                l.state.short_label(),
                format_int(l.rate_max_mcu_h.0),
                format_int(l.reserved_mcu.0)
            )
        } else {
            format!("{:<4} {:<10} {:<9} {:>6} mCU/h", lane.as_str(), "-", "IDLE", "0")
        };
        let style = state
            .snapshot
            .active_leases
            .iter()
            .find(|x| x.lane == lane)
            .map(|l| match l.state {
                LeaseState::StopRequested | LeaseState::Unknown => theme.danger(),
                LeaseState::Active => theme.accent(emergency),
                _ => theme.hold(),
            })
            .unwrap_or_else(|| theme.secondary());
        lines.push(Line::from(Span::styled(
            truncate_cells(&row, w, ascii),
            style,
        )));
    }

    let rate_over = state.snapshot.combined_rate_mcu_h > state.snapshot.max_combined_rate_mcu_h;
    let summary = format!(
        "Rate {}/{} mCU/h  Outbox {}  Settle {}",
        format_int(state.snapshot.combined_rate_mcu_h.0),
        format_int(state.snapshot.max_combined_rate_mcu_h.0),
        state.snapshot.outbox_pending.len(),
        state.snapshot.settlement.label
    );
    lines.push(Line::from(Span::styled(
        truncate_cells(&summary, w, ascii),
        if rate_over { theme.danger() } else { theme.body() },
    )));

    frame.render_widget(Paragraph::new(lines), area);
}

fn kv_line<'a>(
    label: &'a str,
    value: &str,
    width: usize,
    val_style: ratatui::style::Style,
    theme: &Theme,
) -> Line<'a> {
    let ascii = theme.glyphs.ascii_only;
    let v = truncate_cells(value, width.saturating_sub(label.len() + 1), ascii);
    let pad = width.saturating_sub(label.len() + unicode_width::UnicodeWidthStr::width(v.as_str()));
    Line::from(vec![
        Span::styled(label, theme.secondary()),
        Span::styled(" ".repeat(pad.max(1)), theme.body()),
        Span::styled(v, val_style),
    ])
}

pub fn format_int(n: i64) -> String {
    let neg = n < 0;
    let s = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i.is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    let formatted: String = out.chars().rev().collect();
    if neg {
        format!("-{formatted}")
    } else {
        formatted
    }
}
