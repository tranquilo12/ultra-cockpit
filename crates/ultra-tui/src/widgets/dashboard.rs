//! Orbit-inspired multi-panel Home dashboard with full-screen panel zoom (`z`)
//! and operator-selectable visualizations (`g`).
//!
//! A single snapshot drives every section. The meter scale is the configured
//! limit. Never compute a usage percentage from a balance or a reservation.

use super::{
    Panel, PanelSpec, VizStyle, balance_is_current, checks, checks_severity, clock,
    colab_balance_bar_style, colab_balance_gauge, cu, elapsed, header, leases, leases::format_int,
    orbit_viz, pct_label, raw_ratio,
};
use crate::{AppState, InspectorTab};
use ratatui::layout::Rect;
use ultra_contract::{AdmissionBannerState, DoctorReport, GateStatus, LeaseView};
use ultra_domain::{Accelerator, LeaseState, MicroUsd, MilliCu};
use unicode_width::UnicodeWidthStr;

fn format_signed_usd(micro: i64) -> String {
    if micro < 0 {
        format!("-{}", MicroUsd(micro.saturating_abs()).format_usd())
    } else {
        MicroUsd(micro).format_usd()
    }
}

fn live_services_summary(s: &ultra_contract::CockpitSnapshot) -> String {
    let up = s.local_services.iter().filter(|x| x.ok).count();
    let total = s.local_services.len();
    let names: Vec<&str> = s
        .local_services
        .iter()
        .filter(|x| x.ok)
        .map(|x| match x.service_id.as_str() {
            "mlx-dspark" => "mlx",
            "litellm-proxy" => "litellm",
            "prometheus" => "prom",
            "cockpit-mcp" => "mcp",
            other => other,
        })
        .collect();
    if names.is_empty() {
        format!("{up}/{total} up (all offline)")
    } else {
        format!("{up}/{total} up ({})", names.join(", "))
    }
}

pub(super) fn mac_summary(doctor: &DoctorReport) -> String {
    let count = doctor.checks.len();
    if count == 0 {
        return "Mac not checked".into();
    }
    let passed = doctor.checks.iter().filter(|c| c.ok).count();
    format!("Mac {passed}/{count} passed")
}

fn mac_issue(c: &ultra_contract::DoctorCheckView) -> &str {
    match c.check_id.as_str() {
        "litellm-loopback" => "Check the LiteLLM port configuration.",
        _ => &c.summary,
    }
}

/// The same Mac checks are available even before the first ledger read.
pub(super) fn mac_checks(p: &mut Panel<'_>, report: &DoctorReport, y: u16, rows: u16) {
    if rows == 0 {
        return;
    }
    let t = p.theme;
    let mut row = y;
    for c in report.checks.iter().filter(|c| !c.ok).take(2) {
        p.line(row, mac_issue(c), p.focus);
        row += 1;
        if row >= y + rows {
            return;
        }
    }
    for (key, label) in [
        ("credentials", "Credential folders"),
        ("network", "Network"),
        ("toolchain", "Local tools"),
    ] {
        let checks = report.checks.iter().filter(|c| c.category == key);
        let count = checks.clone().count();
        if count == 0 {
            continue;
        }
        let passed = checks.filter(|c| c.ok).count();
        p.text(row, 0, 20, label, t.body());
        let style = if passed == count && !t.is_mono() {
            t.good()
        } else if passed < count {
            p.focus
        } else {
            t.body()
        };
        p.right(row, p.w(), 18, format!("{passed} of {count} passed"), style);
        row += 1;
        if row >= y + rows {
            return;
        }
    }
}

fn job_dot_style(p: &Panel<'_>, job: &LeaseView) -> ratatui::style::Style {
    let t = p.theme;
    if t.is_mono() {
        return t.heading();
    }
    match job.state {
        LeaseState::Active => t.good(),
        LeaseState::Unknown => t.danger(),
        LeaseState::StopRequested | LeaseState::Starting | LeaseState::Reserved => t.hold(),
        _ if job.release_confirmed_wall_s.is_none() => t.danger(),
        _ => t.secondary(),
    }
}

fn balance_label(state: &AppState, show_cushion: bool, sep: &str) -> String {
    let a = &state.snapshot.allowances;
    if !a.colab_balance_recorded {
        return "No balance on record".into();
    }
    if state.offline() {
        return "Last record (offline)".into();
    }
    if !balance_is_current(state) {
        return "Prior balance (refresh needed)".into();
    }
    if show_cushion {
        let above = a.colab_available_mcu.0.saturating_sub(a.colab_floor_mcu.0);
        if above >= 0 {
            return format!(
                "{} CU left {sep} {} CU above {} CU reserve",
                cu(a.colab_available_mcu),
                cu(MilliCu(above)),
                cu(a.colab_floor_mcu)
            );
        }
        return format!(
            "{} CU left {sep} {} CU below {} CU reserve",
            cu(a.colab_available_mcu),
            cu(MilliCu(above.saturating_abs())),
            cu(a.colab_floor_mcu)
        );
    }
    format!(
        "{} CU left   {} CU reserve",
        cu(a.colab_available_mcu),
        cu(a.colab_floor_mcu)
    )
}

fn decision_copy(state: &AppState) -> (&'static str, &'static str, String, header::Notice) {
    let msg = header::notice(state);
    let (title, verdict) = match state.admission().0 {
        AdmissionBannerState::Allow if state.snapshot.active_leases.len() >= 2 => {
            ("Both devices busy", "")
        }
        AdmissionBannerState::Allow => ("All clear", "Allow"),
        AdmissionBannerState::Hold => ("New jobs paused", "Hold"),
        AdmissionBannerState::Blocked => ("New jobs must wait", "Blocked"),
    };
    let action = if msg.check && !state.snapshot.allowances.colab_balance_recorded {
        "No balance yet. Check Colab setup.".to_owned()
    } else {
        msg.action.clone()
    };
    (title, verdict, action, msg)
}

/// Compact 1-or-2-row decision headline for short terminals (`height < 18`) and zoomed alerts.
fn headline_compact(p: &mut Panel<'_>, state: &AppState, y: u16) -> u16 {
    let (title, _verdict, action, msg) = decision_copy(state);
    p.text(y, 0, 2, p.theme.glyphs.sel_mark, p.focus);
    p.text(y, 2, 19, title, p.focus);
    let x = if title.len() <= 15 && action.len() + 19 <= p.w() as usize {
        19
    } else if action.len() + 21 <= p.w() as usize {
        21
    } else {
        3
    };
    let next = y + u16::from(x == 3);
    p.text(next, x, p.w().saturating_sub(x), &action, p.theme.heading());
    if !msg.check && state.admission().0 != AdmissionBannerState::Allow {
        let start = x + action.len() as u16 + 2;
        if start + msg.reason.len() as u16 <= p.w() {
            p.text(next, start, p.w() - start, &msg.reason, p.theme.body());
        } else if next == y {
            let left = if msg.reason.len() + x as usize <= p.w() as usize {
                x
            } else {
                3
            };
            p.text(
                y + 1,
                left,
                p.w().saturating_sub(left),
                &msg.reason,
                p.theme.body(),
            );
            return y + 2;
        }
    }
    next + 1
}

/// Rounded Orbit decision strip for standard and tall terminals (`height >= 18`).
fn headline_panel(p: &mut Panel<'_>, state: &AppState, y: u16) -> u16 {
    let (base_title, verdict, action, msg) = decision_copy(state);
    let s = &state.snapshot;
    let t = p.theme;
    let sep = t.glyphs.sep_dot;
    let inner_w = p.w().saturating_sub(if p.w() >= 44 { 4 } else { 2 }) as usize;

    let action_w = 2 + action.width();
    let has_distinct_reason = !msg.reason.is_empty() && msg.reason != action;
    let needs_reason = !msg.check && state.admission().0 != AdmissionBannerState::Allow;
    let combined_fits = has_distinct_reason && action_w + 3 + msg.reason.width() <= inner_w;
    let box_h = if needs_reason && !combined_fits { 4 } else { 3 };

    let title = if verdict.is_empty() {
        base_title.to_owned()
    } else {
        format!("{base_title} {sep} {verdict}")
    };

    let burning = s
        .active_leases
        .iter()
        .any(|l| l.state.potentially_burning());
    let has_unrequested_burning = s
        .active_leases
        .iter()
        .any(|l| l.state.potentially_burning() && l.state != LeaseState::StopRequested);
    let right_title = if msg.check || !s.allowances.colab_balance_recorded {
        format!("[2] System checks {sep} [i] Details")
    } else if state.admission().0 != AdmissionBannerState::Allow {
        if has_unrequested_burning {
            format!("[J] Jobs {sep} [K] Stop all")
        } else if burning {
            format!("[J] Jobs {sep} [i] Details")
        } else {
            format!("[2] System {sep} [1] Usage")
        }
    } else if s.active_leases.len() >= 2 {
        format!("[J] Jobs {sep} [p] GPU rates")
    } else {
        format!("[1] Usage {sep} [p] GPU rates")
    };

    let rect = Rect::new(p.area.x, p.area.y + y, p.w(), box_h);
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title: &title,
            right_title: Some(&right_title),
            alert: Some(state.admission().0),
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| {
        p.text(0, 0, 2, t.glyphs.sel_mark, p.focus);
        let aw = action.width() as u16;
        p.text(0, 2, aw, &action, t.heading());
        if combined_fits {
            let rx = 2 + aw;
            p.text(0, rx, 3, format!(" {sep} "), t.secondary());
            p.text(
                0,
                rx + 3,
                p.w().saturating_sub(rx + 3),
                &msg.reason,
                t.body(),
            );
        } else if box_h >= 4 {
            p.text(1, 2, p.w().saturating_sub(2), &msg.reason, t.body());
        }
    });
    y + box_h
}

fn focus_badge(p: &Panel<'_>, focused: bool) -> Option<String> {
    if !focused {
        return None;
    }
    let sep = p.theme.glyphs.sep_dot;
    Some(format!("[Enter] Open {sep} [z] Zoom"))
}

fn jobs_alert(state: &AppState) -> Option<AdmissionBannerState> {
    let s = &state.snapshot;
    if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h
        || s.reconciliation_pending
        || s.active_leases
            .iter()
            .any(|l| l.state == LeaseState::Unknown)
    {
        Some(AdmissionBannerState::Blocked)
    } else if s
        .active_leases
        .iter()
        .any(|l| l.state == LeaseState::StopRequested)
        || state.missing_release()
    {
        Some(AdmissionBannerState::Hold)
    } else {
        None
    }
}

fn budget_alert(state: &AppState) -> Option<AdmissionBannerState> {
    let a = &state.snapshot.allowances;
    if !a.colab_balance_recorded || !balance_is_current(state) {
        Some(AdmissionBannerState::Hold)
    } else if a.colab_available_mcu <= a.colab_floor_mcu {
        Some(AdmissionBannerState::Blocked)
    } else {
        None
    }
}

fn render_jobs_body(p: &mut Panel<'_>, state: &AppState, zoomed: bool) {
    let s = &state.snapshot;
    let t = p.theme;
    let count = s.active_leases.len();
    let h = p.h();
    if h == 0 {
        return;
    }

    let mut y = 0u16;
    let burning = s
        .active_leases
        .iter()
        .any(|job| job.state.potentially_burning());
    let show_rate_bar = (zoomed || h >= 5)
        && s.max_combined_rate_mcu_h.0 > 0
        && !state.missing_release()
        && !s.reconciliation_pending
        && (burning || (zoomed && count == 0));

    if show_rate_bar {
        let limit = s.max_combined_rate_mcu_h.0;
        let rate = s.combined_rate_mcu_h.0;
        let delta = limit.saturating_sub(rate);
        let ratio = raw_ratio(rate, limit).unwrap_or(0.0);
        let margin = leases::rate_margin(delta);
        let bar_style = p.usage_style(ratio);
        let margin_style = if delta < 0 {
            t.danger()
        } else if ratio >= 0.95 {
            t.hold()
        } else {
            t.secondary()
        };
        let label_w = margin.width().min(24) as u16;
        let bar_w = p.w().saturating_sub(label_w + 2);
        if bar_w >= 8 {
            p.track_meter(y, 0, bar_w, rate, limit, None, bar_style, state.viz_style);
        }
        p.right(y, p.w(), label_w, &margin, margin_style);
        y += 1;
        if h >= 8 {
            y += 1;
        }
    }

    if count == 0 {
        p.line(y, "No jobs in the local record.", t.body());
        if y + 1 < h {
            p.line(y + 1, "Open Jobs to compare device rates.", t.secondary());
        }
        let limit = s.max_combined_rate_mcu_h.0;
        if limit > 0 && h >= y + 8 {
            let mut ry = y + 3;
            p.rule(ry);
            ry += 1;
            p.text(ry, 0, 24, "Device rate reference", t.heading());
            p.right(
                ry,
                p.w(),
                20,
                format!("Ceiling {} CU/h", cu(s.max_combined_rate_mcu_h)),
                t.secondary(),
            );
            ry += 1;
            let devices = [
                ("G4", Accelerator::G4Blackwell),
                ("A100-80G", Accelerator::A100_80G),
                ("L4", Accelerator::L4Ada),
                ("v5e-1", Accelerator::TpuV5e1),
                ("v6e-1", Accelerator::TpuV6e1),
            ];
            for (label, acc) in devices {
                if ry >= h {
                    break;
                }
                let rate = acc.surged_rate_mcu_h();
                let ratio = raw_ratio(rate.0, limit).unwrap_or(0.0);
                let rate_txt = format!("{} CU/h", cu(rate));
                p.text(ry, 0, 10, label, t.body());
                let bar_x = 11u16;
                let right_w = 12u16;
                let bar_w = p.w().saturating_sub(bar_x + right_w + 2);
                if bar_w >= 8 {
                    let ref_style = if ratio > 1.0 {
                        t.danger()
                    } else if t.is_mono() {
                        t.body()
                    } else {
                        t.secondary()
                    };
                    p.track_meter(
                        ry,
                        bar_x,
                        bar_w,
                        rate.0,
                        limit,
                        None,
                        ref_style,
                        state.viz_style,
                    );
                }
                p.right(ry, p.w(), right_w, &rate_txt, t.secondary());
                ry += 1;
            }
        }
        return;
    }

    let step = if zoomed {
        5
    } else if h >= y + 6 && count > 1 {
        3
    } else {
        2
    };
    let mut after_jobs = y;
    for (i, job) in s.active_leases.iter().take(2).enumerate() {
        let row = y + i as u16 * step;
        if row >= h {
            break;
        }
        p.text(row, 0, 1, p.dot(), job_dot_style(p, job));
        p.text(row, 2, 13, leases::device(job), t.heading());
        let rate_str = format!("{} CU/h", leases::rate(job));
        let show_rate_right = count > 1 || zoomed;
        let right_reserve = if show_rate_right {
            rate_str.len() as u16 + 2
        } else {
            0
        };
        let status_x = 16u16;
        let status_w = p.w().saturating_sub(status_x + right_reserve);
        let full_status = leases::status_label(state, job);
        let shown_status = if full_status.len() > status_w as usize {
            leases::status(job)
        } else {
            &full_status
        };
        p.text(row, status_x, status_w, shown_status, t.body());
        if show_rate_right {
            p.right(row, p.w(), rate_str.len() as u16, &rate_str, t.heading());
        }
        after_jobs = (row + 1).min(h);
        if row + 1 < h {
            p.text(
                row + 1,
                2,
                p.w().saturating_sub(2),
                format!("{}  /  {}", job.owner_id, job.job_label),
                t.secondary(),
            );
            after_jobs = (row + 2).min(h);
        }
        if count == 1 {
            if job.state.potentially_burning() || job.release_confirmed_wall_s.is_none() {
                if row + 2 < h {
                    p.text(
                        row + 2,
                        2,
                        p.w().saturating_sub(2),
                        format!("Up to {} compute units per hour", leases::rate(job)),
                        t.body(),
                    );
                    after_jobs = (row + 3).min(h);
                }
                if row + 3 < h {
                    p.text(
                        row + 3,
                        2,
                        p.w().saturating_sub(2),
                        format!("{} CU set aside for this job", cu(job.reserved_mcu)),
                        t.secondary(),
                    );
                    after_jobs = (row + 4).min(h);
                }
                if (zoomed || h >= row + 6) && row + 4 < h {
                    p.text(
                        row + 4,
                        2,
                        p.w().saturating_sub(2),
                        format!(
                            "Time limit {}   Safety margin {}",
                            elapsed(job.ttl_s.0),
                            elapsed(job.tail_s.0)
                        ),
                        t.secondary(),
                    );
                    after_jobs = (row + 5).min(h);
                }
                if zoomed && row + 5 < h {
                    p.text(
                        row + 5,
                        2,
                        p.w().saturating_sub(2),
                        format!("ID  {}", job.lease_id),
                        t.secondary(),
                    );
                    after_jobs = (row + 6).min(h);
                }
            } else if row + 2 < h {
                p.text(
                    row + 2,
                    2,
                    p.w().saturating_sub(2),
                    "Final charges need a new balance.",
                    t.secondary(),
                );
                after_jobs = (row + 3).min(h);
            }
        } else if step >= 3 && row + 2 < h {
            p.text(
                row + 2,
                2,
                p.w().saturating_sub(2),
                format!("{} CU set aside", cu(job.reserved_mcu)),
                t.secondary(),
            );
            after_jobs = (row + 3).min(h);
            if zoomed && row + 3 < h {
                p.text(
                    row + 3,
                    2,
                    p.w().saturating_sub(2),
                    format!(
                        "ID  {}   Time limit {}   Safety margin {}",
                        job.lease_id,
                        elapsed(job.ttl_s.0),
                        elapsed(job.tail_s.0)
                    ),
                    t.secondary(),
                );
                after_jobs = (row + 4).min(h);
            }
        }
    }

    // Compact lane summary footer on tall Home panels to eliminate bottom voids.
    if !zoomed && after_jobs + 3 <= h {
        let mut ry = after_jobs + u16::from(after_jobs + 4 <= h);
        p.rule(ry);
        ry += 1;
        let held: i64 = s.active_leases.iter().map(|j| j.reserved_mcu.0).sum();
        let lane_summary = if count >= 2 {
            "2 of 2 (GPU + TPU)".to_owned()
        } else {
            format!("1 of 2 ({})", s.active_leases[0].lane.as_str())
        };
        let release_note = if s.settlement.awaiting_balance_refresh {
            "Needs new balance"
        } else if s
            .active_leases
            .iter()
            .any(|l| l.state == LeaseState::StopRequested)
        {
            "Waiting for Colab confirmation"
        } else if s
            .active_leases
            .iter()
            .any(|l| l.state == LeaseState::Unknown)
            || state.missing_release()
        {
            "Check status in Colab"
        } else {
            "Clear"
        };
        let facts = [
            ("Active lanes", lane_summary),
            ("Set aside total", format!("{} CU", cu(MilliCu(held)))),
            ("Release status", release_note.to_owned()),
        ];
        for (label, val) in facts {
            if ry >= h {
                break;
            }
            p.text(ry, 0, 18, label, t.secondary());
            p.right(ry, p.w(), p.w().saturating_sub(19), &val, t.body());
            ry += 1;
        }
    }
}

fn render_budget_body(p: &mut Panel<'_>, state: &AppState, zoomed: bool, allow_arcs: bool) {
    let t = p.theme;
    let s = &state.snapshot;
    let a = &s.allowances;
    let h = p.h();
    if h == 0 {
        return;
    }

    let mut y = 0u16;

    // Orbit Braille arc gauges when tall & wide in ArcBraille mode.
    // Every arc uses a real value / configured_limit ratio (never an unrecorded Colab balance).
    let show_arcs = allow_arcs
        && state.viz_style == VizStyle::ArcBraille
        && !t.glyphs.ascii_only
        && h >= 9
        && p.w() >= 42;

    if show_arcs {
        let (colab_ratio, colab_val, colab_accent) = colab_balance_gauge(state, t);
        let gcp_raw = raw_ratio(a.gcp_spent_uusd.0, a.gcp_active_cap_uusd.0);
        let vid_raw = raw_ratio(a.flow_video_used.0, a.flow_video_cap.0);
        let gauges = [
            ("Colab", colab_ratio, colab_val, colab_accent),
            (
                "Cloud",
                gcp_raw.unwrap_or(0.0).clamp(0.0, 1.0),
                pct_label(gcp_raw),
                gcp_raw.filter(|r| *r > 1.0).map(|_| t.palette.red),
            ),
            (
                "Video",
                vid_raw.unwrap_or(0.0).clamp(0.0, 1.0),
                pct_label(vid_raw),
                vid_raw.filter(|r| *r > 1.0).map(|_| t.palette.red),
            ),
        ];
        let slot = p.w() / 3;
        let start_x = p.area.x + (p.w().saturating_sub(slot * 3)) / 2;
        for (idx, (label, ratio, val, accent)) in gauges.iter().enumerate() {
            let gx = start_x + idx as u16 * slot;
            orbit_viz::render_arc_gauge(
                p.buf,
                Rect::new(gx, p.area.y + y, slot, 4),
                label,
                *ratio,
                val,
                *accent,
                t,
            );
        }
        y += if h >= 11 { 5 } else { 4 };
    }

    // Colab balance row — strictly honest when unrecorded or stale!
    let balance = balance_label(state, p.w() >= 47, t.glyphs.sep_dot);
    p.text(y, 0, 7, "Colab", t.heading());
    let colab_style = if !a.colab_balance_recorded || !balance_is_current(state) {
        t.hold()
    } else if a.colab_available_mcu <= a.colab_floor_mcu {
        t.danger()
    } else {
        t.body()
    };
    p.right(y, p.w(), p.w().saturating_sub(7), &balance, colab_style);
    y += 1;

    // Optional reserve floor tick bar only when Colab balance IS current and room allows.
    if balance_is_current(state) && a.colab_active_cap_mcu.0 > 0 && (zoomed || h >= y + 6) {
        let cap = a.colab_active_cap_mcu.0;
        let avail = a.colab_available_mcu.0.clamp(0, cap);
        let floor_ratio = (a.colab_floor_mcu.0.max(0) as f64 / cap as f64).clamp(0.0, 1.0);
        let bar_style = colab_balance_bar_style(a, t);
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

    // Ultra-compact 3-row mode (`108x14` top-right box has `h == 3`).
    if h <= 3 {
        if y < h {
            p.text(y, 0, 7, "Cloud", t.body());
            let ratio = if a.gcp_active_cap_uusd.0 > 0 {
                a.gcp_spent_uusd.0.max(0) as f64 / a.gcp_active_cap_uusd.0 as f64
            } else {
                0.0
            };
            let mw = p.w().saturating_sub(26);
            if mw >= 6 && (a.gcp_spent_uusd.0 > 0 || state.demo) {
                p.track_meter(
                    y,
                    8,
                    mw,
                    a.gcp_spent_uusd.0,
                    a.gcp_active_cap_uusd.0,
                    None,
                    p.usage_style(ratio),
                    state.viz_style,
                );
            }
            p.right(
                y,
                p.w(),
                18,
                format!(
                    "{} / {}",
                    a.gcp_spent_uusd.format_usd(),
                    a.gcp_active_cap_uusd.format_usd()
                ),
                t.body(),
            );
            y += 1;
        }
        if y < h {
            let sep = t.glyphs.sep_dot;
            p.line(
                y,
                format!(
                    "Video {} / {} {sep} Music {} / {}",
                    format_int(a.flow_video_used.0),
                    format_int(a.flow_video_cap.0),
                    format_int(a.flow_music_used.0),
                    format_int(a.flow_music_cap.0),
                ),
                t.body(),
            );
        }
        return;
    }

    let entries = [
        (
            "Cloud",
            a.gcp_spent_uusd.0,
            a.gcp_active_cap_uusd.0,
            a.gcp_spent_uusd.format_usd(),
            a.gcp_active_cap_uusd.format_usd(),
        ),
        (
            "Video",
            a.flow_video_used.0,
            a.flow_video_cap.0,
            format_int(a.flow_video_used.0),
            format_int(a.flow_video_cap.0),
        ),
        (
            "Music",
            a.flow_music_used.0,
            a.flow_music_cap.0,
            format_int(a.flow_music_used.0),
            format_int(a.flow_music_cap.0),
        ),
    ];

    for (name, value, limit, label, cap) in entries {
        if y >= h {
            break;
        }
        p.text(y, 0, 7, name, t.body());
        let amount = format!("{label} / {cap}");
        let right_w = amount.len().max(16) as u16;
        let bar_w = p.w().saturating_sub(right_w + 9);
        if bar_w >= 6 {
            if value > 0 || state.demo {
                let ratio = raw_ratio(value, limit).unwrap_or(0.0);
                p.track_meter(
                    y,
                    8,
                    bar_w,
                    value,
                    limit,
                    None,
                    p.usage_style(ratio),
                    state.viz_style,
                );
            } else {
                p.text(y, 8, bar_w, "No entries", t.secondary());
            }
        }
        p.right(y, p.w(), right_w, &amount, t.body());
        y += 1;
    }

    if !zoomed && y + 2 < h {
        let sep = t.glyphs.sep_dot;
        let gcp_hr = format!(
            "{} / {}",
            a.gcp_hourly_uusd.format_usd(),
            a.gcp_hourly_stop_uusd.format_usd()
        );
        let right = if a.colab_balance_recorded {
            format!("{gcp_hr} {sep} Oldest {}d", a.oldest_tranche_age_days)
        } else {
            gcp_hr
        };
        p.text(y + 1, 0, 12, "GCP / hour", t.secondary());
        p.right(
            y + 1,
            p.w(),
            p.w().saturating_sub(13),
            &right,
            t.secondary(),
        );
        y += 2;
    } else if y + 1 < h {
        y += 1;
    }
    if y < h {
        let note = match s.gcp_billing.as_ref().filter(|b| b.error.is_none()) {
            Some(b) => {
                let sep = t.glyphs.sep_dot;
                format!(
                    "BQ {} {sep} Net {} ({} cr)",
                    b.invoice_month,
                    format_signed_usd(b.net_uusd),
                    format_signed_usd(b.credits_uusd),
                )
            }
            None if state.demo => "Video and music use credits.".to_owned(),
            None => "Local records only. Cloud includes holds.".to_owned(),
        };
        p.line(y, note, t.secondary());
        y += 1;
    }

    if zoomed && y + 2 < h && !s.owners.is_empty() {
        y += 1;
        p.line(y, "Top projects   Used / limit", t.heading());
        y += 1;
        let dash = if t.glyphs.ascii_only { "--" } else { "—" };
        for owner in s.owners.iter().take((h - y) as usize) {
            p.text(y, 0, p.w().saturating_sub(38), &owner.owner_id, t.body());
            let colab_col = if owner.colab_used_mcu.0 == 0 && owner.colab_limit_mcu.0 == 0 {
                format!("Colab {dash}")
            } else {
                format!(
                    "Colab {} / {} CU",
                    cu(owner.colab_used_mcu),
                    cu(owner.colab_limit_mcu)
                )
            };
            let gcp_col = if owner.gcp_used_uusd.0 == 0 && owner.gcp_limit_uusd.0 == 0 {
                format!("GCP {dash}")
            } else {
                format!(
                    "GCP {} / {}",
                    owner.gcp_used_uusd.format_usd(),
                    owner.gcp_limit_uusd.format_usd()
                )
            };
            p.right(y, p.w().saturating_sub(20), 17, colab_col, t.secondary());
            p.right(y, p.w(), 18, gcp_col, t.secondary());
            y += 1;
        }
    }
}

fn render_checks_body(p: &mut Panel<'_>, state: &AppState, zoomed: bool) {
    let t = p.theme;
    let s = &state.snapshot;
    let h = p.h();
    if h == 0 {
        return;
    }

    let mut y = 0u16;
    let mut showed_network_in_bar = false;
    if (zoomed || h >= 5) && state.complete_checks() {
        let passed = s
            .gates
            .iter()
            .filter(|g| g.status == GateStatus::Pass)
            .count() as i64;
        let sev = checks_severity(state);
        let bar_style = match sev {
            Some(AdmissionBannerState::Blocked) => t.danger(),
            Some(AdmissionBannerState::Hold) => t.hold(),
            _ if !t.is_mono() => t.good(),
            _ => t.heading(),
        };
        let net_status = checks::network_status(s.colab_socket_evidence);
        let fully_clear =
            state.admission().0 == AdmissionBannerState::Allow && s.active_leases.len() < 2;
        let label = if passed == 12
            && s.colab_socket_evidence == ultra_contract::SocketEvidenceState::Pass
        {
            if fully_clear {
                "All clear".to_owned()
            } else {
                "Checks passed".to_owned()
            }
        } else if s.colab_socket_evidence != ultra_contract::SocketEvidenceState::Pass {
            showed_network_in_bar = true;
            format!("Colab network: {net_status}")
        } else if passed == 11 {
            "1 needs attention".to_owned()
        } else {
            format!("{} need attention", 12 - passed)
        };
        let label_style = match sev {
            Some(AdmissionBannerState::Blocked) => t.danger(),
            Some(AdmissionBannerState::Hold) => t.hold(),
            _ if !fully_clear => t.secondary(),
            _ if !t.is_mono() => t.good(),
            _ => t.secondary(),
        };
        let lw = label.width().min(p.w() as usize) as u16;
        let bw = p.w().saturating_sub(lw + 2);
        if bw >= 8 {
            p.track_meter(y, 0, bw, passed, 12, None, bar_style, state.viz_style);
        }
        p.right(y, p.w(), lw, &label, label_style);
        y += 1;
        if h >= 7 {
            y += 1;
        }
    }

    let network = checks::network_status(s.colab_socket_evidence);
    let mut show_summary = y + 2 < h;
    let mut after_y = y;
    let all_pending =
        !s.gates.is_empty() && s.gates.iter().all(|g| g.status == GateStatus::Pending);
    if all_pending {
        p.line(y, "No Colab checks on record.", t.heading());
        after_y = y + 1;
        if y + 1 < h {
            p.line(y + 1, "Press 2 to see the required checks.", t.secondary());
            after_y = y + 2;
        }
    } else if let Some(g) = s.gates.iter().find(|g| g.status != GateStatus::Pass) {
        if header::notice(state).check && s.allowances.colab_balance_recorded {
            p.line(
                y,
                format!("{}   {}", checks::name(g), checks::result(g)),
                t.heading(),
            );
        } else {
            p.line(y, checks::action(g), t.heading());
        }
        after_y = y + 1;
        if y + 1 < h {
            p.line(y + 1, checks::reason(g), t.secondary());
            after_y = y + 2;
        }
    } else if !state.complete_checks() {
        p.line(y, "Some check results are missing.", t.body());
        after_y = y + 1;
    } else if !s.allowances.colab_balance_recorded {
        p.line(y, "Record the Colab balance.", t.body());
        after_y = y + 1;
    } else {
        let age = format!("{} ago", elapsed(s.ledger_age_s));
        if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h
            || s.settlement.awaiting_balance_refresh
        {
            let note = if s.settlement.awaiting_balance_refresh {
                "The last balance predates the release."
            } else {
                "The jobs exceed the hourly limit."
            };
            p.line(y, note, t.body());
            after_y = y + 1;
            if y + 1 < h {
                p.line(y + 1, format!("Last balance check   {age}"), t.secondary());
                after_y = y + 2;
            }
        } else {
            let mac = mac_summary(&s.doctor);
            let facts = [
                ("Balance check", age.as_str()),
                ("Mac checks", mac.trim_start_matches("Mac ")),
                ("Colab network", network),
            ];
            for (i, (key, value)) in facts.into_iter().enumerate() {
                let row = y + i as u16;
                if row >= h {
                    break;
                }
                p.line(row, key, t.body());
                p.right(row, p.w(), 24, value, t.secondary());
                after_y = row + 1;
            }
            show_summary = false;
        }
    }

    if show_summary && y + 2 < h {
        let mac = mac_summary(&s.doctor);
        if showed_network_in_bar {
            p.line(y + 2, &mac, t.secondary());
            after_y = (y + 3).max(after_y);
        } else {
            let full = format!("{mac}  Colab network: {network}");
            if full.width() <= usize::from(p.w()) {
                p.line(y + 2, &full, t.secondary());
                after_y = (y + 3).max(after_y);
            } else if y + 3 < h {
                p.line(y + 2, &mac, t.secondary());
                p.line(y + 3, format!("Colab network: {network}"), t.secondary());
                after_y = (y + 4).max(after_y);
            } else {
                p.line(y + 2, format!("Colab network: {network}"), t.secondary());
                after_y = (y + 3).max(after_y);
            }
        }
    }
    if after_y < h
        && state.home_panels()[3] != InspectorTab::Doctor
        && let Some(c) = s.doctor.checks.iter().find(|c| !c.ok)
    {
        p.line(after_y, mac_issue(c), t.body());
        after_y += 1;
    }

    if !zoomed
        && (!all_pending || s.agy_quota.is_some() || !s.local_services.is_empty())
        && after_y + 4 <= h
    {
        let mut cy = after_y + u16::from(after_y + 5 <= h);
        p.rule(cy);
        cy += 1;
        let sep = t.glyphs.sep_dot;
        let tenths = s.diagnostics_latency_ms_tenths;
        let local_line = if !s.local_services.is_empty() {
            ("Local services", live_services_summary(s))
        } else {
            (
                "Local service",
                format!(
                    "Record #{} {sep} {}.{} ms",
                    s.snapshot_seq,
                    tenths / 10,
                    tenths % 10
                ),
            )
        };
        let posture = [
            ("Mac binding", s.mac_binding_status.clone()),
            local_line,
            ("Coding window", s.allowances.coding_window_label.clone()),
        ];
        for (label, val) in posture {
            if cy >= h {
                break;
            }
            p.text(cy, 0, 16, label, t.secondary());
            p.right(cy, p.w(), p.w().saturating_sub(17), &val, t.body());
            cy += 1;
        }
        if cy < h
            && let Some(c) = &s.colab_api
        {
            p.text(cy, 0, 16, "Colab APIs", t.secondary());
            p.right(
                cy,
                p.w(),
                p.w().saturating_sub(17),
                &c.summary,
                if c.colaboratory_enabled {
                    t.good()
                } else {
                    t.secondary()
                },
            );
            cy += 1;
        }
        if cy + 2 <= h
            && state.home_panels()[3] != InspectorTab::Doctor
            && !s.doctor.checks.is_empty()
        {
            mac_checks(p, &s.doctor, cy, h.saturating_sub(cy));
        }
    }

    if zoomed && y + 5 < h {
        let mut cy = y + 5;
        p.line(cy, "Unresolved & recent checks", t.heading());
        cy += 1;
        for g in s.gates.iter().take((h - cy) as usize) {
            let style = if g.status != GateStatus::Pass {
                p.focus
            } else {
                t.body()
            };
            p.text(cy, 0, 30, checks::name(g), style);
            p.text(cy, 32, 12, checks::result(g), style);
            if g.status != GateStatus::Pending {
                p.right(
                    cy,
                    p.w(),
                    20,
                    super::sample_age(&g.age_label),
                    t.secondary(),
                );
            }
            cy += 1;
        }
    }
}

fn render_activity_body(p: &mut Panel<'_>, state: &AppState, zoomed: bool) {
    let t = p.theme;
    let s = &state.snapshot;
    let h = p.h();
    if h == 0 {
        return;
    }

    if state.home_panels()[3] == InspectorTab::Doctor {
        mac_checks(p, &s.doctor, 0, h);
        return;
    }

    if s.recent_events.is_empty() {
        p.line(0, "No events on record.", t.secondary());
        return;
    }

    // Prioritize all recorded audit events first; never bury events under project allocations.
    let mut shown = 0u16;
    for (i, event) in s.recent_events.iter().take(h as usize).enumerate() {
        let row = i as u16;
        let dot_style = if t.is_mono() {
            t.body()
        } else {
            match event.severity.as_str() {
                "CRITICAL" => t.danger(),
                "WARN" => t.hold(),
                _ => t.secondary(),
            }
        };
        p.text(row, 0, 1, p.dot(), dot_style);
        let age = elapsed(s.captured_wall_s.saturating_sub(event.wall_s).max(0) as u64);
        if zoomed && p.w() >= 60 {
            p.text(
                row,
                2,
                10,
                format!("{} UTC", clock(event.wall_s)),
                t.secondary(),
            );
            p.right(row, 22, 9, format!("{age} ago"), t.secondary());
            p.text(row, 24, p.w().saturating_sub(24), &event.summary, t.body());
        } else if p.w() < 42 {
            p.right(row, 9, 7, &age, t.secondary());
            p.text(row, 11, p.w().saturating_sub(11), &event.summary, t.body());
        } else {
            p.right(row, 10, 8, &age, t.secondary());
            p.text(row, 11, 3, "ago", t.secondary());
            p.text(row, 15, p.w().saturating_sub(15), &event.summary, t.body());
        }
        shown = row + 1;
    }

    // Only show top allocated projects below a subtle hairline if spare rows remain.
    if !zoomed && shown + 5 <= h && !s.owners.is_empty() {
        let mut ay = shown + 1;
        p.rule(ay);
        ay += 1;
        p.text(ay, 0, 22, "Top project limits", t.heading());
        p.right(ay, p.w(), 24, "Colab CU   GCP USD", t.secondary());
        ay += 1;
        let dash = if t.glyphs.ascii_only { "--" } else { "—" };
        let limit_rows = (h.saturating_sub(ay) as usize).min(4);
        for owner in s
            .owners
            .iter()
            .filter(|o| o.colab_limit_mcu.0 > 0 || o.gcp_limit_uusd.0 > 0)
            .take(limit_rows)
        {
            p.text(ay, 0, p.w().saturating_sub(26), &owner.owner_id, t.body());
            let colab = if owner.colab_limit_mcu.0 > 0 {
                format!("{} CU", cu(owner.colab_limit_mcu))
            } else {
                dash.into()
            };
            let gcp = if owner.gcp_limit_uusd.0 > 0 {
                owner.gcp_limit_uusd.format_usd()
            } else {
                dash.into()
            };
            p.right(ay, p.w().saturating_sub(11), 11, &colab, t.secondary());
            p.right(ay, p.w(), 10, &gcp, t.secondary());
            ay += 1;
        }
    }
}

/// Render a single Home panel zoomed across the full content area (`z` key).
fn render_zoomed(p: &mut Panel<'_>, state: &AppState, tab: InspectorTab, top: u16, end: u16) {
    let s = &state.snapshot;
    let sep = p.theme.glyphs.sep_dot;
    let badge_left = format!("[z] Restore {sep} [Enter] Open tab {sep} [j/k] Switch panel");
    let badge_right = p.theme.name.label();
    let rect = Rect::new(p.area.x, p.area.y + top, p.w(), end.saturating_sub(top));

    let (title, right_title, alert): (&str, String, Option<AdmissionBannerState>) = match tab {
        InspectorTab::Jobs => {
            let rates = format!(
                "{} / {} CU/h",
                cu(s.combined_rate_mcu_h),
                cu(s.max_combined_rate_mcu_h)
            );
            let label = if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h {
                "Over limit"
            } else {
                "Max rate"
            };
            (
                "[J] Colab jobs",
                format!("{label} {rates}"),
                jobs_alert(state),
            )
        }
        InspectorTab::Budget => ("[1] Budget", "Recorded / limit".into(), budget_alert(state)),
        InspectorTab::Gates => (
            "[2] Before the next job",
            checks::summary(state),
            checks_severity(state),
        ),
        InspectorTab::Doctor => ("[4] Mac checks", mac_summary(&s.doctor), None),
        _ => ("[w] Recent activity", "Age / event".into(), None),
    };

    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title,
            right_title: Some(&right_title),
            badge_left: Some(&badge_left),
            badge_right: Some(badge_right),
            focused: true,
            alert,
            emergency: state.is_emergency_active(),
        },
    );

    p.with_area(inner, |p| match tab {
        InspectorTab::Jobs => render_jobs_body(p, state, true),
        InspectorTab::Budget => render_budget_body(p, state, true, true),
        InspectorTab::Gates => render_checks_body(p, state, true),
        _ => render_activity_body(p, state, true),
    });
}

fn draw_jobs_panel(p: &mut Panel<'_>, state: &AppState, rect: Rect) {
    let s = &state.snapshot;
    let focused = state.focused_panel() == Some(InspectorTab::Jobs);
    let rates = format!(
        "{} / {} CU/h",
        cu(s.combined_rate_mcu_h),
        cu(s.max_combined_rate_mcu_h)
    );
    let rate_label = if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h {
        "Over limit"
    } else {
        "Max rate"
    };
    let title = if rect.width >= 40 {
        "[J] Colab jobs"
    } else {
        "Colab jobs"
    };
    let right_title = if rect.width >= 46 {
        format!("{rate_label} {rates}")
    } else {
        rates
    };
    let badge = focus_badge(p, focused);
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title,
            right_title: Some(&right_title),
            badge_left: badge.as_deref(),
            focused,
            alert: jobs_alert(state),
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| render_jobs_body(p, state, false));
}

fn draw_budget_panel(p: &mut Panel<'_>, state: &AppState, rect: Rect, allow_arcs: bool) {
    let focused = state.focused_panel() == Some(InspectorTab::Budget);
    let title = if rect.width >= 40 {
        "[1] Budget"
    } else {
        "Budget"
    };
    let badge = focus_badge(p, focused);
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title,
            right_title: Some("Recorded / limit"),
            badge_left: badge.as_deref(),
            focused,
            alert: budget_alert(state),
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| render_budget_body(p, state, false, allow_arcs));
}

fn draw_checks_panel(p: &mut Panel<'_>, state: &AppState, rect: Rect) {
    let focused = state.focused_panel() == Some(InspectorTab::Gates);
    let right_title = checks::summary(state);
    // Keep both the title and `X of 12 checks passed` fitting inside `rect.width`.
    let title = if rect.width >= 55 {
        "[2] Before the next job"
    } else if rect.width >= 50 {
        "Before the next job"
    } else if rect.width >= 41 {
        "[2] Checks"
    } else {
        "Next job"
    };
    let badge = focus_badge(p, focused);
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title,
            right_title: Some(&right_title),
            badge_left: badge.as_deref(),
            focused,
            alert: checks_severity(state),
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| render_checks_body(p, state, false));
}

fn draw_activity_panel(p: &mut Panel<'_>, state: &AppState, rect: Rect) {
    let s = &state.snapshot;
    let is_doctor = state.home_panels()[3] == InspectorTab::Doctor;
    let tab = if is_doctor {
        InspectorTab::Doctor
    } else {
        InspectorTab::History
    };
    let focused = state.focused_panel() == Some(tab);
    let title = if is_doctor {
        if rect.width >= 40 {
            "[4] Mac checks"
        } else {
            "Mac checks"
        }
    } else if rect.width >= 40 {
        "[w] Recent activity"
    } else {
        "Recent activity"
    };
    let right_title = if is_doctor {
        mac_summary(&s.doctor)
    } else {
        "Age / event".into()
    };
    let badge = focus_badge(p, focused);
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title,
            right_title: Some(&right_title),
            badge_left: badge.as_deref(),
            focused,
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| render_activity_body(p, state, false));
}

/// 2x2 Orbit rounded mosaic for `p.w() >= 84` (`88x22`, `108x14`, `110x15`, `120x36`, `160x48`).
fn wide_mosaic(p: &mut Panel<'_>, state: &AppState, top: u16, end: u16, full_h: u16) {
    let avail = end.saturating_sub(top);
    if avail < 8 {
        return;
    }
    let col_gap = if p.w() >= 96 { 2u16 } else { 1u16 };
    let left_w = (p.w().saturating_sub(col_gap)) / 2;
    let right_w = p.w().saturating_sub(left_w + col_gap);
    let left_x = p.area.x;
    let right_x = p.area.x + left_w + col_gap;

    let row_gap = u16::from(full_h >= 26);
    let content_h = avail.saturating_sub(row_gap);
    let upper_h = if content_h >= 24 {
        content_h.div_ceil(2).clamp(13, 17)
    } else if content_h >= 14 {
        (content_h * 54 / 100).max(8)
    } else if content_h >= 10 {
        6
    } else {
        5
    };
    let lower_h = content_h.saturating_sub(upper_h);
    let allow_arcs = full_h >= 24 && p.w() >= 96;

    let tl = Rect::new(left_x, p.area.y + top, left_w, upper_h);
    let tr = Rect::new(right_x, p.area.y + top, right_w, upper_h);
    let lower_y = p.area.y + top + upper_h + row_gap;
    let bl = Rect::new(left_x, lower_y, left_w, lower_h);
    let br = Rect::new(right_x, lower_y, right_w, lower_h);

    draw_jobs_panel(p, state, tl);
    draw_budget_panel(p, state, tr, allow_arcs);
    draw_checks_panel(p, state, bl);
    draw_activity_panel(p, state, br);
}

/// Single-column Orbit stacked panels for narrow tall terminals (`p.w() < 84 && height >= 20`, e.g. `80x24`).
fn narrow_stacked(p: &mut Panel<'_>, state: &AppState, top: u16, end: u16) {
    let avail = end.saturating_sub(top);
    let jobs_h = if state.snapshot.active_leases.len() > 1 {
        6
    } else {
        5
    };
    let budget_h = 6u16;
    let rem = avail.saturating_sub(jobs_h + budget_h);
    let (checks_h, act_h) = if rem >= 7 { (4, rem - 4) } else { (rem, 0) };
    let x = p.area.x;
    let w = p.w();
    let y0 = p.area.y + top;

    draw_jobs_panel(p, state, Rect::new(x, y0, w, jobs_h));
    draw_budget_panel(p, state, Rect::new(x, y0 + jobs_h, w, budget_h), false);
    if checks_h >= 3 {
        draw_checks_panel(p, state, Rect::new(x, y0 + jobs_h + budget_h, w, checks_h));
    }
    if act_h >= 3 {
        draw_activity_panel(
            p,
            state,
            Rect::new(x, y0 + jobs_h + budget_h + checks_h, w, act_h),
        );
    }
}

/// Borderless high-density fallback for very short narrow terminals (`64x12`, `64x16`, `80x13`).
fn narrow_compact(p: &mut Panel<'_>, state: &AppState, top: u16, end: u16) {
    let s = &state.snapshot;
    let a = &s.allowances;
    let t = p.theme;
    let mut y = top;

    if s.active_leases.is_empty() {
        p.line(y, "Colab jobs    No jobs in the local record.", t.body());
        y += 1;
    }
    for job in s.active_leases.iter().take(2) {
        if y >= end {
            break;
        }
        let status = leases::status_label(state, job);
        p.text(y, 0, 1, p.dot(), job_dot_style(p, job));
        p.text(y, 2, 13, leases::device(job), t.heading());
        p.text(y, 16, 26, &status, t.body());
        if s.active_leases.len() > 1 {
            p.right(
                y,
                p.w(),
                17,
                format!("{} CU/h", leases::rate(job)),
                t.body(),
            );
        }
        if y + 1 < end {
            p.text(
                y + 1,
                2,
                p.w().saturating_sub(2),
                format!("{}  /  {}", job.owner_id, job.job_label),
                t.secondary(),
            );
        }
        y += 2;
        if s.active_leases.len() == 1 && job.state.potentially_burning() && y < end {
            p.text(
                y,
                2,
                p.w().saturating_sub(2),
                format!("Up to {} compute units per hour", leases::rate(job)),
                t.body(),
            );
            y += 1;
        }
    }
    if state.focused_panel() == Some(InspectorTab::Jobs) && y > top {
        p.highlight(top, y - top);
    }

    if y + 2 <= end {
        let balance = balance_label(state, false, t.glyphs.sep_dot);
        p.line(y, format!("Colab    {balance}"), t.heading());
        p.line(
            y + 1,
            format!(
                "Recorded    Cloud {}    Video {}    Music {}",
                a.gcp_spent_uusd.format_usd(),
                format_int(a.flow_video_used.0),
                format_int(a.flow_music_used.0)
            ),
            t.body(),
        );
        if state.focused_panel() == Some(InspectorTab::Budget) {
            p.highlight(y, 2);
        }
        y += 2;
    }

    if y < end {
        let rem = end - y;
        let checks_h = if rem >= 7 { 4 } else { rem };
        if checks_h >= 4 {
            draw_checks_panel(p, state, Rect::new(p.area.x, p.area.y + y, p.w(), checks_h));
        } else {
            // 1-3 rows remaining (e.g. 64x12)
            p.text(y, 0, 22, "Before the next job", t.heading());
            p.right(
                y,
                p.w(),
                p.w().saturating_sub(23),
                checks::summary(state),
                t.secondary(),
            );
            if y + 1 < end {
                let inner = Rect::new(p.area.x, p.area.y + y + 1, p.w(), checks_h - 1);
                p.with_area(inner, |p| render_checks_body(p, state, false));
            }
            if state.focused_panel() == Some(InspectorTab::Gates) {
                p.highlight(y, checks_h);
            }
        }
        y += checks_h;
    }

    if y + 3 <= end {
        draw_activity_panel(p, state, Rect::new(p.area.x, p.area.y + y, p.w(), end - y));
    }
}

pub(super) fn render(p: &mut Panel<'_>, state: &AppState, height: u16) {
    let breathing = height >= 26;
    let end = if breathing {
        p.h().saturating_sub(1)
    } else {
        p.h()
    };
    if let Some(tab) = state.zoomed() {
        let top =
            if state.admission().0 != AdmissionBannerState::Allow || state.is_emergency_active() {
                headline_compact(p, state, 1) + u16::from(breathing)
            } else {
                1 + u16::from(breathing)
            };
        render_zoomed(p, state, tab, top, end);
        return;
    }
    let next = if height >= 18 {
        headline_panel(p, state, 1)
    } else {
        headline_compact(p, state, 1)
    };
    let top = next + u16::from(breathing || (height == 15 && next == 2));
    if p.w() >= 84 && end.saturating_sub(top) >= 8 {
        wide_mosaic(p, state, top, end, height);
    } else if height >= 20 && end.saturating_sub(top) >= 14 {
        narrow_stacked(p, state, top, end);
    } else {
        narrow_compact(p, state, top, end);
    }
}
