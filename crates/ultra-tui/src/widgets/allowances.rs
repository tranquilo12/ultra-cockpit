use super::{Panel, cu, elapsed, leases::format_int};
use crate::AppState;
use ultra_domain::MilliCu;

pub(super) fn balance(p: &mut Panel<'_>, state: &AppState, y: u16) -> u16 {
    let a = &state.snapshot.allowances;
    let t = p.theme;
    if !a.colab_balance_recorded {
        p.line(y, "Colab   No balance on record", t.heading());
        p.line(
            y + 1,
            format!("Plan reserve   {} CU", cu(a.colab_floor_mcu)),
            t.secondary(),
        );
        return y + 2;
    }
    let above = a.colab_available_mcu.0.saturating_sub(a.colab_floor_mcu.0);
    p.line(
        y,
        format!(
            "Colab balance   {} CU    Reserve   {} CU",
            cu(a.colab_available_mcu),
            cu(a.colab_floor_mcu)
        ),
        t.heading(),
    );
    p.line(
        y + 1,
        format!(
            "{} CU {} reserve before other deductions",
            cu(MilliCu(above.saturating_abs())),
            if above < 0 { "below" } else { "above" }
        ),
        t.secondary(),
    );
    if p.h() < 10 && !state.offline() && state.active_tab == crate::InspectorTab::Budget {
        return y + 2;
    }
    p.line(
        y + 2,
        format!(
            "Balance age   {}    CU means compute units.",
            elapsed(state.snapshot.ledger_age_s)
        ),
        t.secondary(),
    );
    y + 3
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let s = &state.snapshot;
    let a = &s.allowances;
    let owner = s
        .owners
        .iter()
        .find(|o| Some(&o.owner_id) == state.selected_id.as_ref());
    if state.show_diagnostics {
        if let Some(o) = owner {
            p.line(
                0,
                format!("{}   /   Use and limits", o.owner_id),
                t.heading(),
            );
            p.line(
                1,
                format!(
                    "Colab   {} / {} CU    GCP {} / {}",
                    cu(o.colab_used_mcu),
                    cu(o.colab_limit_mcu),
                    o.gcp_used_uusd.format_usd(),
                    o.gcp_limit_uusd.format_usd()
                ),
                t.body(),
            );
            p.line(
                2,
                format!(
                    "Video   {} / {}    Music   {} / {}",
                    o.flow_video_used.0,
                    o.flow_video_limit.0,
                    o.flow_music_used.0,
                    o.flow_music_limit.0
                ),
                t.body(),
            );
        }
        p.line(
            4,
            if a.colab_balance_recorded {
                format!(
                    "Colab limit   {} CU    Oldest credit   {} days",
                    cu(a.colab_active_cap_mcu),
                    a.oldest_tranche_age_days
                )
            } else {
                "Colab   No balance on record".into()
            },
            t.secondary(),
        );
        p.line(
            5,
            format!(
                "GCP this hour   {} / {}",
                a.gcp_hourly_uusd.format_usd(),
                a.gcp_hourly_stop_uusd.format_usd()
            ),
            t.body(),
        );
        p.line(6, format!("Coding   {}", a.coding_window_label), t.body());
        if let Some(note) = &a.jules_deadline_note {
            p.line(7, note, t.secondary());
        }
        return;
    }
    let gap = u16::from(p.h() >= 14);
    let mut y = balance(p, state, 0) + gap;
    if !state.offline() {
        let delta = s
            .max_combined_rate_mcu_h
            .0
            .saturating_sub(s.combined_rate_mcu_h.0);
        p.line(
            y,
            format!(
                "Max. rate   {} / {} CU/h    {} CU/h {}",
                cu(s.combined_rate_mcu_h),
                cu(s.max_combined_rate_mcu_h),
                cu(MilliCu(delta.saturating_abs())),
                if delta < 0 { "over limit" } else { "left" }
            ),
            if delta < 0 { p.focus } else { t.body() },
        );
        y += 1 + gap;
    }

    let end = p.w();
    let column = ((end - 16) / 3).min(15);
    let rows = [
        (
            "Local records".to_owned(),
            "Used".into(),
            "Limit".into(),
            "Left".into(),
            None,
        ),
        (
            "GCP incl. holds".into(),
            a.gcp_spent_uusd.format_usd(),
            a.gcp_active_cap_uusd.format_usd(),
            ultra_domain::MicroUsd(a.gcp_active_cap_uusd.0.saturating_sub(a.gcp_spent_uusd.0))
                .format_usd(),
            Some((a.gcp_spent_uusd.0, a.gcp_active_cap_uusd.0)),
        ),
        (
            "Video credits".into(),
            format_int(a.flow_video_used.0),
            format_int(a.flow_video_cap.0),
            format_int(a.flow_video_cap.0.saturating_sub(a.flow_video_used.0)),
            Some((a.flow_video_used.0, a.flow_video_cap.0)),
        ),
        (
            "Music credits".into(),
            format_int(a.flow_music_used.0),
            format_int(a.flow_music_cap.0),
            format_int(a.flow_music_cap.0.saturating_sub(a.flow_music_used.0)),
            Some((a.flow_music_used.0, a.flow_music_cap.0)),
        ),
    ];
    for (i, (label, used, limit, left, amounts)) in rows.into_iter().enumerate() {
        let ink = if i == 0 { t.secondary() } else { t.body() };
        p.text(y, 0, 15, label, ink);
        if end >= 74
            && let Some((n, max)) = amounts
            && max > 0
        {
            p.meter(y, 18, end - 3 * column - 19, n, max, ink);
        }
        p.right(y, end - 2 * column, column, used, ink);
        p.right(y, end - column, column, limit, ink);
        p.right(y, end, column, left, ink);
        y += 1;
    }
    if let Some(o) = owner {
        y += gap;
        if p.h() >= y + 4 && end >= 72 {
            projects(p, state, y);
            return;
        }
        p.text(y, 0, 2, t.glyphs.sel_mark, p.focus);
        p.text(y, 3, 32, &o.owner_id, t.heading());
        p.right(
            y,
            end,
            25,
            format!("{} CU limit", cu(o.colab_limit_mcu)),
            t.body(),
        );
        p.indent(
            y + 1,
            format!(
                "Colab {} CU used    GCP {} / {}",
                cu(o.colab_used_mcu),
                o.gcp_used_uusd.format_usd(),
                o.gcp_limit_uusd.format_usd()
            ),
            t.secondary(),
        );
        p.highlight(y, 2);
    }
}

// Keep the selected project in view when the terminal shrinks or the ledger changes.
fn projects(p: &mut Panel<'_>, state: &AppState, y: u16) {
    let t = p.theme;
    let owners = &state.snapshot.owners;
    let Some(index) = owners
        .iter()
        .position(|o| Some(&o.owner_id) == state.selected_id.as_ref())
    else {
        return;
    };
    let room = (p.h() - y - 1) as usize;
    let first = (index + 1).saturating_sub(room);
    p.line(y, "Projects    Used / limit", t.heading());
    p.right(
        y,
        p.w(),
        24,
        format!("{} of {}", index + 1, owners.len()),
        t.secondary(),
    );
    let column = ((p.w() - 32) / 2).clamp(23, 31);
    for (i, owner) in owners.iter().enumerate().skip(first).take(room) {
        let row = y + 1 + (i - first) as u16;
        let ink = if i == index { t.heading() } else { t.body() };
        p.text(row, 3, p.w() - column * 2 - 4, &owner.owner_id, ink);
        p.right(
            row,
            p.w() - column,
            column - 1,
            format!(
                "Colab {} / {} CU",
                cu(owner.colab_used_mcu),
                cu(owner.colab_limit_mcu)
            ),
            t.body(),
        );
        p.right(
            row,
            p.w(),
            column - 1,
            format!(
                "GCP {} / {}",
                owner.gcp_used_uusd.format_usd(),
                owner.gcp_limit_uusd.format_usd()
            ),
            t.body(),
        );
        if i == index {
            p.text(row, 0, 2, t.glyphs.sel_mark, p.focus);
            p.highlight(row, 1);
        }
    }
}
