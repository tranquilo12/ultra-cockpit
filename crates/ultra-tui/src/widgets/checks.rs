//! Keep recorded tests separate from the current network observation.
use super::{Panel, sample_age};
use crate::AppState;
use ultra_contract::{GateRecordView, GateStatus, SocketEvidenceState};

fn name(g: &GateRecordView) -> &str {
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

fn result(g: &GateRecordView) -> &'static str {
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

pub(super) fn summary(state: &AppState) -> String {
    let gates = &state.snapshot.gates;
    if !state.complete_checks() {
        return "Incomplete set of checks".into();
    }
    let passed = gates
        .iter()
        .filter(|g| g.status == GateStatus::Pass)
        .count();
    format!("{passed} of 12 checks passed")
}

pub fn render(p: &mut Panel<'_>, state: &AppState, primary: bool) {
    let t = p.theme;
    let s = &state.snapshot;
    let gap = u16::from(p.h() >= 13);
    let title = if state.offline() {
        "Last record"
    } else {
        "Before the next job"
    };
    p.text(0, 0, 20, title, t.heading());
    p.right(0, p.w(), p.w() - 23, summary(state), t.secondary());
    let mut y = 1 + gap;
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
            y += 3 + gap;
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
        if !state.offline() {
            p.line(y + 3, &s.admission_reason, t.secondary());
        }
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
        return;
    }
    if !state.show_all_checks {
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
            if count > 1 {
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
            p.text(
                y,
                34,
                12,
                result(g),
                if g.status != GateStatus::Pass {
                    p.focus
                } else {
                    ink
                },
            );
            if g.status != GateStatus::Pending {
                p.text(y, 47, p.w() - 47, sample_age(&g.age_label), t.secondary());
            }
            y += 1;
        }
    }
    if s.colab_socket_evidence != SocketEvidenceState::Pass || !state.show_all_checks {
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
