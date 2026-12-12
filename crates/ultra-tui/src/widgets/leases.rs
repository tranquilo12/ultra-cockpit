use super::Panel;
use crate::AppState;
use ultra_domain::LaneKind;

/// Positions depend on the terminal, never on the values in a row.
pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let s = &state.snapshot;
    let t = p.theme;
    let w = p.w();
    let wide = w >= 96;
    let rate = s.combined_rate_mcu_h.0;
    let limit = s.max_combined_rate_mcu_h.0;
    let diff = limit.saturating_sub(rate);
    p.text(0, 0, 14, "ACTIVE LEASES", t.heading());
    let score = format!("{} / {} mCU/h", format_int(rate), format_int(limit));
    p.right(
        0,
        w,
        26,
        score,
        if diff < 0 { p.focus } else { t.heading() },
    );
    let chart_end = if wide { w - 50 } else { w - 27 };
    p.meter(
        0,
        16,
        chart_end - 16,
        rate,
        limit,
        if diff < 0 { p.focus } else { t.body() },
    );
    if wide {
        p.right(
            0,
            w - 28,
            20,
            format!(
                "{} {}",
                format_int(diff.saturating_abs()),
                if diff < 0 { "over" } else { "free" }
            ),
            t.secondary(),
        );
    }
    let head = if p.h() >= 7 { 2 } else { 1 };
    p.text(head, 0, 27, "Lane   Device      Status", t.secondary());
    if wide {
        p.text(head, 34, 20, "Owner", t.secondary());
        p.text(head, 59, 12, "Work", t.secondary());
    }
    p.right(head, w - 15, 12, "mCU/h", t.secondary());
    p.right(head, w, 13, "Reserved CU", t.secondary());
    for (i, lane) in [LaneKind::Gpu, LaneKind::Tpu].into_iter().enumerate() {
        let y = head + 1 + i as u16;
        p.text(y, 0, 6, lane.as_str(), t.body());
        if let Some(l) = s.active_leases.iter().find(|l| l.lane == lane) {
            let device = l.accelerator.short_name().trim_start_matches("TPU ");
            p.text(y, 7, 11, device, t.heading());
            let label = if !l.state.potentially_burning() && l.release_confirmed_wall_s.is_none() {
                "UNKNOWN"
            } else {
                l.state.short_label()
            };
            p.text(
                y,
                19,
                12,
                label,
                if l.state.blocks_new_admission() {
                    p.focus
                } else {
                    t.body()
                },
            );
            if wide {
                p.text(y, 34, 23, &l.owner_id, t.body());
                p.text(y, 59, w - 88, &l.job_label, t.secondary());
            }
            let rate = if l.state.potentially_burning() || l.release_confirmed_wall_s.is_none() {
                l.rate_max_mcu_h.0
            } else {
                0
            };
            p.right(y, w - 15, 12, format_int(rate), t.body());
            p.right(y, w, 13, l.reserved_mcu.format_cu(), t.body());
        } else {
            p.text(y, 19, 10, "Idle", t.secondary());
            p.right(y, w - 15, 12, "0", t.secondary());
            p.right(y, w, 13, "0.000", t.secondary());
        }
    }
}

pub fn format_int(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut result = String::with_capacity(16);
    if n < 0 {
        result.push('-');
    }
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(digit);
    }
    result
}
