//! Keep recorded tests separate from the current network observation.
use super::{Panel, PanelSpec, dashboard, elapsed, sample_age};
use crate::AppState;
use ratatui::layout::Rect;
use ultra_contract::{AdmissionBannerState, GateRecordView, GateStatus, SocketEvidenceState};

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
            let bar_style = if n == 12 && !t.is_mono() {
                t.good()
            } else if n >= 10 {
                t.hold()
            } else {
                t.danger()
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
        p.right(0, p.w(), p.w().saturating_sub(23), summary(state), t.secondary());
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
        let bar_style = if n == 12 && !t.is_mono() {
            t.good()
        } else if n >= 10 {
            t.hold()
        } else if !t.is_mono() {
            t.danger()
        } else {
            t.heading()
        };
        let label = summary(state);
        let lw = label.len() as u16;
        let bw = p.w().saturating_sub(lw + 2);
        if bw >= 8 {
            p.track_meter(y, 0, bw, n, 12, None, bar_style, state.viz_style);
        }
        p.right(y, p.w(), lw, &label, t.secondary());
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
            } else {
                if primary {
                    p.action(y, &action(g));
                } else {
                    p.indent(y, action(g), t.heading());
                }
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

    if (s.colab_socket_evidence != SocketEvidenceState::Pass || !state.show_all_checks)
        && y < p.h()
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
            p.line(0, "Colab balance", t.body());
            let age = if s.allowances.colab_balance_recorded {
                format!("Checked {} ago", elapsed(s.ledger_age_s))
            } else {
                "No balance on record".into()
            };
            p.right(0, p.w(), p.w().saturating_sub(15), &age, t.secondary());
            if p.h() >= 2 {
                p.line(1, "Last read", t.body());
                let tenths = s.diagnostics_latency_ms_tenths;
                p.right(
                    1,
                    p.w(),
                    20,
                    format!("{}.{} ms", tenths / 10, tenths % 10),
                    t.secondary(),
                );
            }
            if p.h() >= 3 {
                p.line(2, "Mac binding", t.body());
                p.right(2, p.w(), 24, &s.mac_binding_status, t.secondary());
            }
        });
    };

    if has_mac && rect.width >= 84 {
        let left_w = (rect.width.saturating_sub(1)) / 2;
        let right_w = rect.width.saturating_sub(left_w + 1);
        draw_local(p, Rect::new(rect.x, rect.y, left_w, rect.height));
        let mac_right = if state.demo {
            "[4] Details"
        } else {
            "[4] Details  [d] Run checks"
        };
        let mac_rect = Rect::new(rect.x + left_w + 1, rect.y, right_w, rect.height);
        let mac_inner = p.panel_box(
            mac_rect,
            &PanelSpec {
                title: "Mac checks",
                right_title: Some(mac_right),
                emergency: state.is_emergency_active(),
                ..PanelSpec::default()
            },
        );
        p.with_area(mac_inner, |p| {
            dashboard::mac_checks(p, &s.doctor, 0, p.h());
        });
    } else if has_mac && rect.height >= 9 {
        let top_h = 4u16;
        draw_local(p, Rect::new(rect.x, rect.y, rect.width, top_h));
        let mac_rect = Rect::new(rect.x, rect.y + top_h, rect.width, rect.height - top_h);
        let mac_inner = p.panel_box(
            mac_rect,
            &PanelSpec {
                title: "Mac checks",
                right_title: Some(if state.demo { "[4] Details" } else { "[4] Details  [d] Run" }),
                emergency: state.is_emergency_active(),
                ..PanelSpec::default()
            },
        );
        p.with_area(mac_inner, |p| {
            dashboard::mac_checks(p, &s.doctor, 0, p.h());
        });
    } else {
        draw_local(p, rect);
    }
}

pub fn render(p: &mut Panel<'_>, state: &AppState, primary: bool) {
    let s = &state.snapshot;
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
    let alert = if s.colab_socket_evidence == SocketEvidenceState::Violation
        || s.gates.iter().any(|g| g.status == GateStatus::Fail)
    {
        Some(AdmissionBannerState::Blocked)
    } else if !state.complete_checks()
        || s.gates.iter().any(|g| g.status != GateStatus::Pass)
        || s.colab_socket_evidence != SocketEvidenceState::Pass
    {
        Some(AdmissionBannerState::Hold)
    } else {
        None
    };

    let show_service =
        !state.offline() && !state.show_all_checks && !state.show_diagnostics && p.h() >= 15;
    let service_h = if show_service {
        if p.w() >= 84 {
            p.h().saturating_sub(9).clamp(5, 8)
        } else if p.h() >= 19 {
            9
        } else {
            5
        }
    } else {
        0
    };
    let top_h = p.h().saturating_sub(service_h);

    let sep = p.theme.glyphs.sep_dot;
    let badge = if state.show_diagnostics {
        "Esc Back".to_owned()
    } else if state.show_all_checks {
        format!("[j/k] Select {sep} [i] Details {sep} [a] Issues")
    } else {
        format!("[a] All checks {sep} [i] Details")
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
        let svc_rect = Rect::new(p.area.x, p.area.y + top_h, p.w(), service_h);
        render_service_panels(p, state, svc_rect);
    }
}
