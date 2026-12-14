//! Keep recorded tests separate from the current network observation.
use super::{
    Panel, PanelSpec, balance_is_current, checks_severity, cu, dashboard, elapsed, sample_age,
};
use crate::AppState;
use ratatui::layout::Rect;
use ultra_contract::{AdmissionBannerState, GateRecordView, GateStatus, SocketEvidenceState};
use unicode_width::UnicodeWidthStr;

pub(super) fn name(g: &GateRecordView) -> &str {
    match g.gate_id.as_str() {
        "G1" => "Device release time",
        "G2" => "Process shutdown",
        "G3" => "Idle session timeout",
        "G4" => "Allowed network connections",
        "G5" => "Upload size and file version",
        "G6" => "Signing key validity",
        "G7" => "Single-use access token",
        "G8" => "Colab notebook tools",
        "G9" => "File compression",
        "G10" => "Local search",
        "G11" => "Colab usage rate",
        "G12" => "Coding status display",
        _ => "Unrecognized check",
    }
}

pub(super) fn result(g: &GateRecordView) -> &'static str {
    match g.status {
        GateStatus::Pass => "Passed",
        GateStatus::Pending => "No result",
        GateStatus::Stale => "Out of date",
        GateStatus::Fail => "Failed",
    }
}

pub(super) fn action(g: &GateRecordView) -> String {
    if g.gate_id == "G11" && g.status == GateStatus::Stale {
        return "Measure Colab usage for 10 minutes.".into();
    }
    format!("{}  /  {}", name(g), result(g))
}

pub(super) fn reason(g: &GateRecordView) -> String {
    let age = sample_age(&g.age_label);
    match g.status {
        GateStatus::Pending => "Run this check before the next job.".into(),
        GateStatus::Fail => "Review the failure before you repeat this check.".into(),
        GateStatus::Stale if g.gate_id == "G11" => format!("Last measurement   {age}"),
        GateStatus::Stale => format!("Repeat this check. Last result   {age}"),
        GateStatus::Pass => format!("Last check   {age}"),
    }
}

pub(super) fn network(state: &AppState) -> &'static str {
    match state.snapshot.colab_socket_evidence {
        SocketEvidenceState::Pass => "Network connections passed the last inspection.",
        SocketEvidenceState::Stale => "Old result. Check Colab network connections again.",
        SocketEvidenceState::Unknown => "No record of current Colab network connections.",
        SocketEvidenceState::Violation => "Unexpected network connection in Colab.",
    }
}

pub(super) fn network_status(evidence: SocketEvidenceState) -> &'static str {
    match evidence {
        SocketEvidenceState::Pass => "Checked",
        SocketEvidenceState::Stale => "Out of date",
        SocketEvidenceState::Unknown => "Unknown",
        SocketEvidenceState::Violation => "Failed",
    }
}

fn passed(state: &AppState) -> usize {
    state
        .snapshot
        .gates
        .iter()
        .filter(|g| g.status == GateStatus::Pass)
        .count()
}

pub(super) fn summary(state: &AppState) -> String {
    if !state.complete_checks() {
        return "Incomplete set of checks".into();
    }
    format!("{} of 12 checks passed", passed(state))
}

fn render_checks_body(p: &mut Panel<'_>, state: &AppState, primary: bool, framed: bool) {
    let t = p.theme;
    let s = &state.snapshot;
    let mut y = 0u16;

    if !framed {
        let title = if state.offline() {
            "Last record"
        } else {
            "Before the next job"
        };
        p.text(0, 0, 20, title, t.heading());
        if state.complete_checks() && p.w() >= 60 {
            let n = passed(state) as i64;
            let bar_style = match checks_severity(state) {
                Some(AdmissionBannerState::Blocked) => t.danger(),
                Some(AdmissionBannerState::Hold) => t.hold(),
                _ if !t.is_mono() => t.good(),
                _ => t.heading(),
            };
            p.track_meter(
                0,
                p.w().saturating_sub(36),
                12,
                n,
                12,
                None,
                bar_style,
                state.viz_style,
            );
        }
        p.right(
            0,
            p.w(),
            p.w().saturating_sub(23),
            summary(state),
            t.secondary(),
        );
        y = 1 + u16::from(p.h() >= 13);
    }

    let selected = state
        .visible_checks()
        .find(|g| Some(&g.gate_id) == state.selected_id.as_ref());

    if state.show_diagnostics {
        if let Some(g) = selected {
            p.line(
                y,
                format!("{}   {}   {}", name(g), result(g), sample_age(&g.age_label)),
                t.heading(),
            );
            p.line(
                y + 1,
                format!(
                    "{}   {}   Audit #{}",
                    g.gate_id, g.evidence_summary, g.gate_seq
                ),
                t.secondary(),
            );
            p.line(y + 2, &g.detail, t.body());
            y += 3 + u16::from(p.h() >= 10);
        }
        p.line(
            y,
            format!(
                "Mac   {}    Colab network   {:?}",
                s.mac_binding_status, s.colab_socket_evidence
            ),
            t.body(),
        );
        p.line(
            y + 1,
            format!("Last network check   {}", s.colab_socket_detail),
            t.secondary(),
        );
        p.line(
            y + 2,
            format!(
                "Snapshot #{}   Read {}.{} ms   Protocol {}",
                s.snapshot_seq,
                s.diagnostics_latency_ms_tenths / 10,
                s.diagnostics_latency_ms_tenths % 10,
                s.protocol_version
            ),
            t.secondary(),
        );
        if !state.offline() {
            p.line(y + 3, &s.admission_reason, t.secondary());
        }
        return;
    }

    let gap = u16::from(p.h() >= 8);

    if framed && !state.show_all_checks && state.complete_checks() && p.h() >= 5 {
        let n = passed(state) as i64;
        let sev = checks_severity(state);
        let bar_style = match sev {
            Some(AdmissionBannerState::Blocked) => t.danger(),
            Some(AdmissionBannerState::Hold) => t.hold(),
            _ if !t.is_mono() => t.good(),
            _ => t.heading(),
        };
        let status_note = if s.colab_socket_evidence == SocketEvidenceState::Violation {
            "Colab network failed".to_owned()
        } else if n == 12 && s.colab_socket_evidence != SocketEvidenceState::Pass {
            format!("Colab network: {}", network_status(s.colab_socket_evidence))
        } else if n == 12 {
            "All checks current".to_owned()
        } else if n == 11 {
            "1 check needs attention".to_owned()
        } else if n == 0 {
            "No checks recorded".to_owned()
        } else {
            format!("{} checks need attention", 12 - n)
        };
        let note_style = match sev {
            Some(AdmissionBannerState::Blocked) => t.danger(),
            Some(AdmissionBannerState::Hold) => t.hold(),
            _ if !t.is_mono() => t.good(),
            _ => t.secondary(),
        };
        let lw = status_note.width().min(p.w().saturating_sub(10) as usize) as u16;
        let bw = p.w().saturating_sub(lw + 2);
        if bw >= 8 {
            p.track_meter(y, 0, bw, n, 12, None, bar_style, state.viz_style);
        }
        p.right(y, p.w(), lw, &status_note, note_style);
        y += 1 + gap;
    }

    if !state.show_all_checks {
        if !state.complete_checks() && selected.is_none() {
            p.indent(y, "Some check results are missing.", p.focus);
            y += 1 + gap;
        }
        if let Some(g) = selected {
            if state.offline() {
                p.line(
                    y,
                    format!("{}   {}   {}", name(g), result(g), sample_age(&g.age_label)),
                    t.body(),
                );
            } else if primary {
                let sep = t.glyphs.sep_dot;
                p.indent(y, format!("{}  {sep}  {}", name(g), result(g)), t.heading());
                p.indent(y + 1, reason(g), t.secondary());
                y += 1;
                if framed && y + 2 < p.h() {
                    let next_step = if g.gate_id == "G11" && g.status == GateStatus::Stale {
                        "Repeat the 10-minute usage check before starting a new job."
                    } else {
                        "Repeat this check before starting a new job."
                    };
                    p.indent(y + 1, next_step, t.body());
                    y += 1;
                }
            } else {
                p.indent(y, action(g), t.heading());
                p.indent(y + 1, reason(g), t.secondary());
                y += 1;
            }
            y += 1 + gap;
            let count = state.visible_checks().count();
            if count > 1 && y < p.h() {
                let position = state
                    .visible_checks()
                    .position(|item| item.gate_id == g.gate_id)
                    .unwrap_or(0)
                    + 1;
                p.indent(
                    y,
                    format!("Issue {position} of {count}   j/k Select another issue"),
                    t.secondary(),
                );
                y += 1 + gap;
            }
        } else if state.complete_checks() && !state.offline() {
            p.indent(y, "All 12 checks are current.", t.heading());
            y += 1 + gap;
        }
    } else {
        let room = p.h().saturating_sub(y + 2).max(1) as usize;
        let index = state.selected_index().unwrap_or(0);
        let first = (index + 1).saturating_sub(room);
        for (i, g) in state.visible_checks().enumerate().skip(first).take(room) {
            let current = index == i;
            let ink = if current { t.heading() } else { t.body() };
            if current {
                p.text(y, 0, 2, t.glyphs.sel_mark, p.focus);
            }
            p.text(y, 3, 30, name(g), ink);
            let res_style = if g.status != GateStatus::Pass {
                p.focus
            } else if !t.is_mono() {
                t.good()
            } else {
                ink
            };
            p.text(y, 34, 12, result(g), res_style);
            if g.status != GateStatus::Pending {
                p.text(
                    y,
                    47,
                    p.w().saturating_sub(47),
                    sample_age(&g.age_label),
                    t.secondary(),
                );
            }
            if current {
                p.highlight(y, 1);
            }
            y += 1;
        }
    }

    if (s.colab_socket_evidence != SocketEvidenceState::Pass || !state.show_all_checks) && y < p.h()
    {
        if state.show_all_checks && y + 1 < p.h() {
            y += 1;
        }
        p.indent(
            y,
            if state.offline() {
                "Network status unknown."
            } else {
                network(state)
            },
            t.secondary(),
        );
        y += 1;
    }

    // Compact readiness overview on tall framed System screens (no raw IDs or pending check names).
    if framed && !state.show_all_checks && !state.offline() && y + 4 <= p.h() {
        let sep = t.glyphs.sep_dot;
        let a = &s.allowances;
        let mut ry = y + u16::from(y + 5 <= p.h());
        p.rule(ry);
        ry += 1;
        p.text(ry, 3, 24, "Readiness overview", t.heading());
        ry += 1;

        let balance_val = if !a.colab_balance_recorded {
            "No balance on record".to_owned()
        } else if !balance_is_current(state) {
            "Prior balance (refresh needed)".to_owned()
        } else {
            format!(
                "{} CU ({} CU reserve)",
                cu(a.colab_available_mcu),
                cu(a.colab_floor_mcu)
            )
        };
        let rate_val = format!(
            "{} / {} CU/h",
            cu(s.combined_rate_mcu_h),
            cu(s.max_combined_rate_mcu_h)
        );
        let pass_n = s
            .gates
            .iter()
            .filter(|g| g.status == GateStatus::Pass)
            .count();
        let stale_n = s
            .gates
            .iter()
            .filter(|g| g.status == GateStatus::Stale)
            .count();
        let fail_n = s
            .gates
            .iter()
            .filter(|g| g.status == GateStatus::Fail)
            .count();
        let pend_n = s
            .gates
            .iter()
            .filter(|g| g.status == GateStatus::Pending)
            .count();
        let mut parts = vec![format!("{pass_n} passed")];
        if stale_n > 0 {
            parts.push(format!("{stale_n} out of date"));
        }
        if fail_n > 0 {
            parts.push(format!("{fail_n} failed"));
        }
        if pend_n > 0 {
            parts.push(format!("{pend_n} pending"));
        }
        let tally_val = parts.join(&format!(" {sep} "));
        let settle_val = s.settlement.label.as_str();

        if p.w() >= 76 {
            let mid = p.w() / 2;
            if ry < p.h() {
                p.text(ry, 3, 12, "Balance", t.secondary());
                p.text(ry, 16, mid.saturating_sub(18), &balance_val, t.body());
                p.text(ry, mid + 1, 13, "Hourly rate", t.secondary());
                p.right(
                    ry,
                    p.w(),
                    p.w().saturating_sub(mid + 15),
                    &rate_val,
                    t.body(),
                );
                ry += 1;
            }
            if ry < p.h() {
                p.text(ry, 3, 12, "Check tally", t.secondary());
                p.text(ry, 16, mid.saturating_sub(18), &tally_val, t.body());
                p.text(ry, mid + 1, 14, "Settlement", t.secondary());
                p.right(
                    ry,
                    p.w(),
                    p.w().saturating_sub(mid + 16),
                    settle_val,
                    t.body(),
                );
            }
        } else if ry < p.h() {
            p.text(ry, 3, 12, "Check tally", t.secondary());
            p.right(ry, p.w(), p.w().saturating_sub(16), &tally_val, t.body());
        }
    }
}

fn render_service_panels(p: &mut Panel<'_>, state: &AppState, rect: Rect) {
    let t = p.theme;
    let s = &state.snapshot;
    let has_mac = !s.doctor.checks.is_empty();

    let draw_local = |p: &mut Panel<'_>, r: Rect| {
        let right = format!("Record #{}", s.snapshot_seq);
        let inner = p.panel_box(
            r,
            &PanelSpec {
                title: "Local service",
                right_title: Some(&right),
                emergency: state.is_emergency_active(),
                ..PanelSpec::default()
            },
        );
        p.with_area(inner, |p| {
            let age = if s.allowances.colab_balance_recorded {
                format!("Checked {} ago", elapsed(s.ledger_age_s))
            } else {
                "No balance on record".into()
            };
            let tenths = s.diagnostics_latency_ms_tenths;
            let svc_summary = if !s.local_services.is_empty() {
                let up = s.local_services.iter().filter(|x| x.ok).count();
                let total = s.local_services.len();
                let mlx = s
                    .local_services
                    .iter()
                    .find(|x| x.service_id == "mlx-dspark")
                    .map(|x| x.status_text.as_str())
                    .unwrap_or("checked");
                format!("{up}/{total} up · {mlx}")
            } else {
                s.colab_socket_detail.clone()
            };
            let bq_or_proto = match s.gcp_billing.as_ref().filter(|b| b.error.is_none()) {
                Some(b) => (
                    "BigQuery billing",
                    format!("{} gross ({})", b.gross_uusd.format_usd(), b.invoice_month),
                ),
                None => ("Protocol", format!("v{}", s.protocol_version)),
            };
            let facts: [(&str, String); 6] = [
                ("Colab balance", age),
                ("Last read", format!("{}.{} ms", tenths / 10, tenths % 10)),
                ("Mac binding", s.mac_binding_status.clone()),
                ("Local live", svc_summary),
                ("Coding window", s.allowances.coding_window_label.clone()),
                bq_or_proto,
            ];
            let mut y = 0u16;
            for (label, val) in facts {
                if y >= p.h() {
                    break;
                }
                p.line(y, label, t.body());
                p.right(y, p.w(), p.w().saturating_sub(16), &val, t.secondary());
                y += 1;
            }
            if y + 3 <= p.h() && !s.recent_events.is_empty() {
                y += u16::from(y + 4 <= p.h());
                p.rule(y);
                y += 1;
                p.line(y, "Recent service events", t.heading());
                y += 1;
                for event in s
                    .recent_events
                    .iter()
                    .take(p.h().saturating_sub(y) as usize)
                {
                    let dot_style = if t.is_mono() {
                        t.body()
                    } else {
                        match event.severity.as_str() {
                            "CRITICAL" => t.danger(),
                            "WARN" => t.hold(),
                            _ => t.secondary(),
                        }
                    };
                    p.text(y, 0, 1, p.dot(), dot_style);
                    let ev_age =
                        elapsed(s.captured_wall_s.saturating_sub(event.wall_s).max(0) as u64);
                    p.right(y, 9, 7, &ev_age, t.secondary());
                    p.text(y, 11, p.w().saturating_sub(11), &event.summary, t.body());
                    y += 1;
                }
            }
        });
    };

    let draw_mac = |p: &mut Panel<'_>, r: Rect| {
        let mac_right = if state.demo {
            "[4] Details"
        } else if r.width >= 44 {
            "[4] Details  [d] Run checks"
        } else {
            "[4] Details  [d] Run"
        };
        let mac_inner = p.panel_box(
            r,
            &PanelSpec {
                title: "Mac checks",
                right_title: Some(mac_right),
                emergency: state.is_emergency_active(),
                ..PanelSpec::default()
            },
        );
        p.with_area(mac_inner, |p| {
            let summary_rows = if p.h() >= 7 { 4 } else { p.h() };
            dashboard::mac_checks(p, &s.doctor, 0, summary_rows);
            if p.h() >= 7 && !s.doctor.checks.is_empty() {
                let mut y = 3u16;
                if s.doctor.checks.iter().any(|c| !c.ok) {
                    y = 4;
                }
                if y + 2 < p.h() {
                    p.rule(y);
                    y += 1;
                    let show_detail = p.h().saturating_sub(y) >= (s.doctor.checks.len() as u16) * 2;
                    for c in &s.doctor.checks {
                        if y >= p.h() {
                            break;
                        }
                        let dot_style = if t.is_mono() {
                            t.heading()
                        } else if c.ok {
                            t.good()
                        } else {
                            t.danger()
                        };
                        p.text(y, 0, 1, p.dot(), dot_style);
                        p.text(y, 2, p.w().saturating_sub(10), &c.summary, t.body());
                        let tag = if c.ok { "OK" } else { "Check" };
                        p.right(y, p.w(), 6, tag, dot_style);
                        y += 1;
                        if show_detail && y < p.h() {
                            p.text(y, 2, p.w().saturating_sub(2), &c.detail, t.secondary());
                            y += 1;
                        }
                    }
                }
            }
        });
    };

    if has_mac && rect.width >= 84 {
        let col_gap = if rect.width >= 96 { 2u16 } else { 1u16 };
        let left_w = (rect.width.saturating_sub(col_gap)) / 2;
        let right_w = rect.width.saturating_sub(left_w + col_gap);
        draw_local(p, Rect::new(rect.x, rect.y, left_w, rect.height));
        draw_mac(
            p,
            Rect::new(rect.x + left_w + col_gap, rect.y, right_w, rect.height),
        );
    } else if has_mac && rect.height >= 9 {
        let top_h = 4u16;
        draw_local(p, Rect::new(rect.x, rect.y, rect.width, top_h));
        draw_mac(
            p,
            Rect::new(rect.x, rect.y + top_h, rect.width, rect.height - top_h),
        );
    } else {
        draw_local(p, rect);
    }
}

pub fn render(p: &mut Panel<'_>, state: &AppState, primary: bool) {
    if p.h() < 11 {
        render_checks_body(p, state, primary, false);
        return;
    }

    let title = if state.offline() {
        "Last record"
    } else {
        "Before the next job"
    };
    let right = summary(state);
    let alert = if state.offline() {
        Some(AdmissionBannerState::Blocked)
    } else {
        checks_severity(state)
    };

    let bottom_gap = u16::from(p.h() >= 24);
    let usable_h = p.h().saturating_sub(bottom_gap);
    let show_service =
        !state.offline() && !state.show_all_checks && !state.show_diagnostics && usable_h >= 15;
    let panel_gap = u16::from(show_service && p.h() >= 22);
    let top_h = if !show_service {
        usable_h
    } else if usable_h >= 24 {
        if primary && state.visible_checks().next().is_some() {
            14
        } else {
            13
        }
    } else if usable_h >= 18 {
        10
    } else {
        usable_h.saturating_sub(5)
    };
    let service_h = usable_h.saturating_sub(top_h + panel_gap).min(15);

    let sep = p.theme.glyphs.sep_dot;
    let badge = if state.show_diagnostics {
        "Esc Back".to_owned()
    } else if state.show_all_checks {
        format!("[j/k] Select {sep} [i] Details")
    } else {
        "[i] Details".to_owned()
    };

    let top_rect = Rect::new(p.area.x, p.area.y, p.w(), top_h);
    let inner = p.panel_box(
        top_rect,
        &PanelSpec {
            title,
            right_title: Some(&right),
            badge_left: Some(&badge),
            focused: true,
            alert,
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| render_checks_body(p, state, primary, true));

    if show_service && service_h >= 4 {
        let svc_rect = Rect::new(p.area.x, p.area.y + top_h + panel_gap, p.w(), service_h);
        render_service_panels(p, state, svc_rect);
    }
}
