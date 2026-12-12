use super::{Panel, leases::format_int};
use crate::AppState;

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let w = p.w();
    let a = &state.snapshot.allowances;
    p.line(0, "Monthly limits", t.heading());
    p.right(0, w, 20, "Value / limit", t.secondary());
    let rows = [
        (
            "CU left",
            a.colab_available_mcu.0,
            a.colab_active_cap_mcu.0,
            format!(
                "{} / {}",
                a.colab_available_mcu.format_cu_short(),
                a.colab_active_cap_mcu.format_cu_short()
            ),
        ),
        (
            "GCP spent",
            a.gcp_spent_uusd.0,
            a.gcp_active_cap_uusd.0,
            format!(
                "{} / {}",
                a.gcp_spent_uusd.format_usd(),
                a.gcp_active_cap_uusd.format_usd()
            ),
        ),
        (
            "Video used",
            a.flow_video_used.0,
            a.flow_video_cap.0,
            format!(
                "{} / {}",
                format_int(a.flow_video_used.0),
                format_int(a.flow_video_cap.0)
            ),
        ),
        (
            "Music used",
            a.flow_music_used.0,
            a.flow_music_cap.0,
            format!(
                "{} / {}",
                format_int(a.flow_music_used.0),
                format_int(a.flow_music_cap.0)
            ),
        ),
    ];
    let step = if p.h() >= 19 { 2 } else { 1 };
    for (i, (name, v, cap, label)) in rows.into_iter().enumerate() {
        let y = 2 + i as u16 * step;
        p.text(y, 0, 10, name, t.body());
        p.meter(y, 12, w - 34, v, cap, t.secondary());
        p.right(y, w, 20, label, t.body());
    }
    let y = 4 + 3 * step;
    p.rule(y);
    for (i, (k, v)) in [
        (
            "CU reserve",
            format!(
                "{} CU   /   Day {}",
                a.colab_floor_mcu.format_cu_short(),
                a.oldest_tranche_age_days
            ),
        ),
        (
            "GCP this hour",
            format!(
                "{} / {}",
                a.gcp_hourly_uusd.format_usd(),
                a.gcp_hourly_stop_uusd.format_usd()
            ),
        ),
        ("Coding", a.coding_window_label.clone()),
    ]
    .into_iter()
    .enumerate()
    {
        p.text(y + 1 + i as u16, 0, 13, k, t.secondary());
        p.right(y + 1 + i as u16, w, w - 15, v, t.body());
    }
    if let Some(note) = &a.jules_deadline_note {
        p.line(y + 5, note, t.secondary());
    }
}
