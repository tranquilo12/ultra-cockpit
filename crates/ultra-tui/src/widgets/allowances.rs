use super::{Panel, PanelSpec, VizStyle, cu, elapsed, leases::format_int, orbit_viz};
use crate::AppState;
use ratatui::layout::Rect;
use ultra_contract::AdmissionBannerState;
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
        if above < 0 {
            t.danger()
        } else {
            t.secondary()
        },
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

fn render_diagnostics_body(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let s = &state.snapshot;
    let a = &s.allowances;
    let owner = s
        .owners
        .iter()
        .find(|o| Some(&o.owner_id) == state.selected_id.as_ref());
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
}

fn render_summary_body(p: &mut Panel<'_>, state: &AppState, show_arcs: bool) -> u16 {
    let t = p.theme;
    let s = &state.snapshot;
    let a = &s.allowances;
    let mut y = 0u16;

    if show_arcs {
        let rate_ratio = if s.max_combined_rate_mcu_h.0 > 0 {
            (s.combined_rate_mcu_h.0.max(0) as f64 / s.max_combined_rate_mcu_h.0 as f64)
                .clamp(0.0, 1.0)
        } else {
            0.0
        };
        let gcp_ratio = if a.gcp_active_cap_uusd.0 > 0 {
            (a.gcp_spent_uusd.0.max(0) as f64 / a.gcp_active_cap_uusd.0 as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let vid_ratio = if a.flow_video_cap.0 > 0 {
            (a.flow_video_used.0.max(0) as f64 / a.flow_video_cap.0 as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let gauges = [
            (
                "Rate",
                rate_ratio,
                format!("{}%", (rate_ratio * 100.0).round() as u64),
            ),
            (
                "Cloud",
                gcp_ratio,
                format!("{}%", (gcp_ratio * 100.0).round() as u64),
            ),
            (
                "Video",
                vid_ratio,
                format!("{}%", (vid_ratio * 100.0).round() as u64),
            ),
        ];
        let gw = p.w() / 3;
        for (idx, (label, ratio, val)) in gauges.iter().enumerate() {
            let gx = p.area.x + idx as u16 * gw;
            let w_slot = if idx == 2 {
                p.area.right().saturating_sub(gx)
            } else {
                gw
            };
            orbit_viz::render_arc_gauge(
                p.buf,
                Rect::new(gx, p.area.y + y, w_slot, 4),
                label,
                *ratio,
                val,
                None,
                t,
            );
        }
        y += 5;
    }

    y = balance(p, state, y);

    if show_arcs && a.colab_balance_recorded && a.colab_active_cap_mcu.0 > 0 && y < p.h() {
        let cap = a.colab_active_cap_mcu.0;
        let avail = a.colab_available_mcu.0.clamp(0, cap);
        let floor_ratio = (a.colab_floor_mcu.0.max(0) as f64 / cap as f64).clamp(0.0, 1.0);
        let bar_style = if a.colab_available_mcu <= a.colab_floor_mcu {
            t.danger()
        } else if !t.is_mono() {
            t.good()
        } else {
            t.heading()
        };
        p.track_meter(
            y,
            0,
            p.w(),
            avail,
            cap,
            Some(floor_ratio),
            bar_style,
            state.viz_style,
        );
        y += 1;
    }

    if !state.offline() && y < p.h() {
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
        y += 1;
    }

    if y + 6 <= p.h() {
        y += 1;
    }

    let end = p.w();
    let column = ((end.saturating_sub(16)) / 3).min(15);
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
        if y >= p.h() {
            break;
        }
        let ink = if i == 0 { t.secondary() } else { t.body() };
        p.text(y, 0, 15, label, ink);
        if end >= 74
            && let Some((n, max)) = amounts
            && max > 0
        {
            let ratio = (n.max(0) as f64 / max as f64).clamp(0.0, 1.0);
            let bar_w = end.saturating_sub(3 * column + 19);
            if bar_w >= 4 {
                p.track_meter(
                    y,
                    18,
                    bar_w,
                    n,
                    max,
                    None,
                    p.usage_style(ratio),
                    state.viz_style,
                );
            }
        }
        p.right(y, end - 2 * column, column, used, ink);
        p.right(y, end - column, column, limit, ink);
        p.right(y, end, column, left, ink);
        y += 1;
    }
    y
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let s = &state.snapshot;
    let a = &s.allowances;

    if state.show_diagnostics {
        if p.h() >= 10 {
            let rect = Rect::new(p.area.x, p.area.y, p.w(), p.h().min(12));
            let inner = p.panel_box(
                rect,
                &PanelSpec {
                    title: "Usage details",
                    right_title: Some("Esc Back"),
                    focused: true,
                    emergency: state.is_emergency_active(),
                    ..PanelSpec::default()
                },
            );
            p.with_area(inner, |p| render_diagnostics_body(p, state));
        } else {
            render_diagnostics_body(p, state);
        }
        return;
    }

    if p.h() < 13 {
        render_compact(p, state);
        return;
    }

    let alert = if !a.colab_balance_recorded {
        Some(AdmissionBannerState::Hold)
    } else if a.colab_available_mcu <= a.colab_floor_mcu {
        Some(AdmissionBannerState::Blocked)
    } else {
        None
    };

    let show_arcs = p.h() >= 28
        && p.w() >= 96
        && state.viz_style == VizStyle::ArcBraille
        && !t.glyphs.ascii_only;

    let top_h = if show_arcs {
        17
    } else if p.h() >= 17 {
        11
    } else {
        9
    };
    let top_h = top_h.min(p.h());

    let top_rect = Rect::new(p.area.x, p.area.y, p.w(), top_h);
    let top_inner = p.panel_box(
        top_rect,
        &PanelSpec {
            title: "Colab balance & local records",
            right_title: Some("Used / Limit / Left"),
            alert,
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(top_inner, |p| {
        render_summary_body(p, state, show_arcs);
    });

    let rem = p.h().saturating_sub(top_h);
    let owners = &s.owners;
    if rem >= 4
        && let Some(index) = owners
            .iter()
            .position(|o| Some(&o.owner_id) == state.selected_id.as_ref())
    {
        let sep = t.glyphs.sep_dot;
        let right = format!("{} of {}", index + 1, owners.len());
        let badge = format!("[j/k] Select {sep} [Enter/i] Details");
        let proj_rect = Rect::new(p.area.x, p.area.y + top_h, p.w(), rem);
        let proj_inner = p.panel_box(
            proj_rect,
            &PanelSpec {
                title: "Projects",
                right_title: Some(&right),
                badge_left: Some(&badge),
                focused: true,
                emergency: state.is_emergency_active(),
                ..PanelSpec::default()
            },
        );
        p.with_area(proj_inner, |p| {
            if p.w() >= 68 {
                projects_rows(p, state, index, 0);
            } else if let Some(o) = owners.get(index) {
                p.text(0, 0, 2, t.glyphs.sel_mark, p.focus);
                p.text(0, 3, 32, &o.owner_id, t.heading());
                p.right(
                    0,
                    p.w(),
                    22,
                    format!("{} CU limit", cu(o.colab_limit_mcu)),
                    t.body(),
                );
                if p.h() >= 2 {
                    p.indent(
                        1,
                        format!(
                            "Colab {} CU used    GCP {} / {}",
                            cu(o.colab_used_mcu),
                            o.gcp_used_uusd.format_usd(),
                            o.gcp_limit_uusd.format_usd()
                        ),
                        t.secondary(),
                    );
                }
                p.highlight(0, p.h().min(2));
            }
        });
    }
}

fn render_compact(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let s = &state.snapshot;
    let owner = s
        .owners
        .iter()
        .find(|o| Some(&o.owner_id) == state.selected_id.as_ref());
    let y = render_summary_body(p, state, false);
    if let Some(o) = owner
        && y + 2 <= p.h()
    {
        p.text(y, 0, 2, t.glyphs.sel_mark, p.focus);
        p.text(y, 3, 32, &o.owner_id, t.heading());
        p.right(
            y,
            p.w(),
            25,
            format!("{} CU limit", cu(o.colab_limit_mcu)),
            t.body(),
        );
        if y + 1 < p.h() {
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
        }
        p.highlight(y, 2);
    }
}

// Keep the selected project in view when the terminal shrinks or the ledger changes.
fn projects_rows(p: &mut Panel<'_>, state: &AppState, index: usize, y: u16) {
    let t = p.theme;
    let owners = &state.snapshot.owners;
    let room = p.h().saturating_sub(y) as usize;
    if room == 0 {
        return;
    }
    let first = (index + 1).saturating_sub(room);
    let column = ((p.w().saturating_sub(32)) / 2).clamp(23, 31);
    for (i, owner) in owners.iter().enumerate().skip(first).take(room) {
        let row = y + (i - first) as u16;
        let ink = if i == index { t.heading() } else { t.body() };
        p.text(row, 3, p.w().saturating_sub(column * 2 + 4), &owner.owner_id, ink);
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
