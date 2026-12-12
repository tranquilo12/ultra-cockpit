use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::sanitize::{pad_left_cells, pad_right_cells, truncate_cells};
use crate::state::AppState;
use crate::theme::Theme;
use crate::widgets::leases::format_int;

/// Compact aligned allowances table (no redundant full-width progress bars).
pub fn render_allowances(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let ascii = theme.glyphs.ascii_only;
    let a = &state.snapshot.allowances;
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled("ALLOWANCES", theme.heading())));

    let colab_val = format!(
        "{} / {}",
        a.colab_available_mcu.format_cu_short(),
        a.colab_active_cap_mcu.format_cu_short()
    );
    let floor_note = if a.colab_day83_unlocked {
        format!("Floor {} (d83)", a.colab_floor_mcu.format_cu_short())
    } else {
        format!("Floor {} (d{})", a.colab_floor_mcu.format_cu_short(), a.oldest_tranche_age_days)
    };
    let colab_low = a.colab_available_mcu <= a.colab_floor_mcu;
    lines.push(Line::from(vec![
        Span::styled(pad_left_cells("Colab CU", 10, ascii), theme.secondary()),
        Span::styled(
            pad_right_cells(&colab_val, 15, ascii),
            if colab_low { theme.danger() } else { theme.body() },
        ),
        Span::styled("   ", theme.body()),
        Span::styled(
            floor_note,
            if a.colab_day83_unlocked {
                theme.hold()
            } else {
                theme.secondary()
            },
        ),
    ]));

    let gcp_val = format!(
        "{} / {}",
        a.gcp_spent_uusd.format_usd(),
        a.gcp_active_cap_uusd.format_usd()
    );
    let hour_over = a.gcp_hourly_uusd >= a.gcp_hourly_stop_uusd;
    let gcp_note = format!("Hour {}", a.gcp_hourly_uusd.format_usd());
    lines.push(Line::from(vec![
        Span::styled(pad_left_cells("GCP USD", 10, ascii), theme.secondary()),
        Span::styled(pad_right_cells(&gcp_val, 15, ascii), theme.body()),
        Span::styled("   ", theme.body()),
        Span::styled(
            gcp_note,
            if hour_over {
                theme.danger()
            } else {
                theme.secondary()
            },
        ),
    ]));

    let vid_val = format!(
        "{} / {}",
        format_int(a.flow_video_used.0),
        format_int(a.flow_video_cap.0)
    );
    lines.push(Line::from(vec![
        Span::styled(pad_left_cells("Video", 10, ascii), theme.secondary()),
        Span::styled(pad_right_cells(&vid_val, 15, ascii), theme.body()),
        Span::styled("   30d cliff", theme.secondary()),
    ]));

    let mus_val = format!(
        "{} / {}",
        format_int(a.flow_music_used.0),
        format_int(a.flow_music_cap.0)
    );
    lines.push(Line::from(vec![
        Span::styled(pad_left_cells("Music", 10, ascii), theme.secondary()),
        Span::styled(pad_right_cells(&mus_val, 15, ascii), theme.body()),
        Span::styled("   lyria-3.5", theme.secondary()),
    ]));

    lines.push(Line::from(vec![
        Span::styled(pad_left_cells("Coding", 10, ascii), theme.secondary()),
        Span::styled(
            truncate_cells(&a.coding_window_label, area.width.saturating_sub(11) as usize, ascii),
            theme.body(),
        ),
    ]));

    if let Some(ref jules) = a.jules_deadline_note
        && area.height >= 7
    {
        lines.push(Line::from(vec![
            Span::styled(pad_left_cells("Deadline", 10, ascii), theme.secondary()),
            Span::styled(
                truncate_cells(jules, area.width.saturating_sub(11) as usize, ascii),
                theme.hold(),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

pub fn render_allowances_compact(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let ascii = theme.glyphs.ascii_only;
    let w = area.width as usize;
    let a = &state.snapshot.allowances;
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled("ALLOWANCES", theme.heading())));
    let dot = theme.glyphs.sep_dot;
    let l1 = format!(
        "Colab {}/{} CU (floor {})  {dot}  GCP {}/{} (hr {})",
        a.colab_available_mcu.format_cu_short(),
        a.colab_active_cap_mcu.format_cu_short(),
        a.colab_floor_mcu.format_cu_short(),
        a.gcp_spent_uusd.format_usd(),
        a.gcp_active_cap_uusd.format_usd(),
        a.gcp_hourly_uusd.format_usd(),
    );
    lines.push(Line::from(Span::styled(truncate_cells(&l1, w, ascii), theme.body())));
    let l2 = format!(
        "Flow Video {}/{}  {dot}  Music {}/{}  {dot}  {}",
        format_int(a.flow_video_used.0),
        format_int(a.flow_video_cap.0),
        format_int(a.flow_music_used.0),
        format_int(a.flow_music_cap.0),
        a.coding_window_label
    );
    lines.push(Line::from(Span::styled(truncate_cells(&l2, w, ascii), theme.secondary())));
    if let Some(ref jules) = a.jules_deadline_note {
        lines.push(Line::from(Span::styled(truncate_cells(jules, w, ascii), theme.hold())));
    }
    frame.render_widget(Paragraph::new(lines), area);
}
