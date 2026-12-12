//! Keep the decision, its cause and the relevant keys together. Additional
//! evidence is opt-in. Never present a cached job table as live telemetry.
use super::{Panel, footer, header::Message, inspector};
use crate::{AppState, InspectorTab};
use ultra_contract::{GateStatus, LeaseView, SocketEvidenceState};
use ultra_domain::{LeaseState, MilliCu};

/// Preserve all three decimal places when needed, including fractional rates.
fn cu(value: MilliCu) -> String {
    value
        .format_cu()
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn sample_age(label: &str) -> String {
    let Some((digits, unit)) = label.split_at_checked(label.len().saturating_sub(1)) else {
        return "Age unknown".into();
    };
    let Ok(n) = digits.parse::<u64>() else {
        return "Age unknown".into();
    };
    let unit = match unit {
        "d" => "day",
        "h" => "hour",
        "m" => "minute",
        "s" => "second",
        _ => return "Age unknown".into(),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

fn elapsed(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..86400 => format!("{} min", seconds / 60),
        _ => format!("{} d", seconds / 86400),
    }
}

fn field(p: &mut Panel<'_>, y: u16, label: &str, value: &str) {
    let w = p.w();
    p.text(y, 3, w - 25, label, p.theme.secondary());
    p.right(y, w, 21, value, p.theme.body());
}

fn action(p: &mut Panel<'_>, text: &str) {
    p.text(1, 0, 1, p.theme.glyphs.sel_mark, p.focus);
    p.indent(1, text, p.theme.heading());
}

fn stop_row(p: &mut Panel<'_>, state: &AppState, job: &LeaseView, y: u16) {
    let s = &state.snapshot;
    let t = p.theme;
    let device = job.accelerator.short_name().trim_start_matches("TPU ");
    p.text(
        y,
        3,
        13,
        format!("{device} {}", job.lane.as_str()),
        t.heading(),
    );
    p.text(y, 17, 21, &job.owner_id, t.body());
    p.text(y, 39, p.w() - 39, &job.job_label, t.body());
    // A lease's creation time is not the time of its stop request.
    let request = s
        .outbox_pending
        .iter()
        .filter(|e| {
            e.lease_id == job.lease_id
                && matches!(
                    e.effect_kind.as_str(),
                    "UNASSIGN_RUNTIME" | "EMERGENCY_KILL"
                )
        })
        .map(|e| e.created_wall_s)
        .max()
        .and_then(|ts| s.captured_wall_s.checked_sub(ts))
        .and_then(|dt| u64::try_from(dt).ok());
    if let Some(dt) = request {
        p.text(
            y + 1,
            3,
            21,
            format!("Request {} ago", elapsed(dt)),
            t.secondary(),
        );
    }
    p.right(
        y + 1,
        p.w(),
        p.w() - 24,
        format!("Up to {} CU/h until release", cu(job.rate_max_mcu_h)),
        t.body(),
    );
}

fn details(p: &mut Panel<'_>, state: &AppState, msg: &Message<'_>, mut y: u16) -> u16 {
    let s = &state.snapshot;
    let a = &s.allowances;
    let t = p.theme;
    let balance = a.colab_available_mcu;
    let floor = a.colab_floor_mcu;
    match msg {
        Message::Offline => {
            let passed = s
                .gates
                .iter()
                .filter(|g| g.status == GateStatus::Pass)
                .count();
            field(
                p,
                y,
                "Last record   /   Colab balance",
                &format!("{} CU", cu(balance)),
            );
            field(
                p,
                y + 1,
                "Jobs at last check",
                &s.active_leases.len().to_string(),
            );
            field(
                p,
                y + 2,
                "Checks passed",
                &format!("{passed} of {}", s.gates.len()),
            );
            field(
                p,
                y + 3,
                "Colab socket at last check",
                match s.colab_socket_evidence {
                    SocketEvidenceState::Stale => "Stale",
                    SocketEvidenceState::Pass => "Clear",
                    SocketEvidenceState::Unknown => "Unknown",
                    SocketEvidenceState::Violation => "Violation",
                },
            );
            p.indent(y + 4, "Current charges are unknown.", t.body());
            y += 5;
        }
        Message::Rate(_) => {
            field(p, y, "Colab balance", &format!("{} CU", cu(balance)));
            field(p, y + 1, "Minimum reserve", &format!("{} CU", cu(floor)));
            let above = MilliCu(balance.0.saturating_sub(floor.0));
            field(
                p,
                y + 2,
                "Above reserve before other deductions",
                &format!("{} CU", cu(above)),
            );
            p.indent(
                y + 3,
                "G11 measures compute unit (CU) use. Active jobs continue.",
                t.body(),
            );
            y += 4;
        }
        Message::Stop(_) => {
            for job in &s.active_leases {
                field(
                    p,
                    y,
                    &format!("{} job hold", job.lane.as_str()),
                    &format!("{} CU", cu(job.reserved_mcu)),
                );
                p.indent(y + 1, format!("Lease ID   {}", job.lease_id), t.secondary());
                y += 2;
            }
            field(
                p,
                y,
                "Separate minimum reserve",
                &format!("{} CU", cu(floor)),
            );
            p.indent(
                y + 1,
                "A job hold covers possible charges for that device.",
                t.body(),
            );
            y += 2;
        }
        Message::Standard(..) => unreachable!(),
    }
    p.indent(
        y,
        format!(
            "Snapshot #{}   Read {:.1} ms   Protocol {}",
            s.snapshot_seq,
            s.diagnostics_latency_ms_tenths as f64 / 10.,
            s.protocol_version
        ),
        t.secondary(),
    );
    y + 1
}

pub(super) fn render(p: &mut Panel<'_>, state: &AppState, msg: &Message<'_>) -> bool {
    let overview = state.active_tab == InspectorTab::Overview;
    let s = &state.snapshot;
    // Do not hide another running job, or the controls of an open inspector.
    match msg {
        Message::Offline => {}
        Message::Rate(_) if overview && s.active_leases.is_empty() => {}
        Message::Stop(_)
            if overview
                && s.active_leases
                    .iter()
                    .all(|j| j.state == LeaseState::StopRequested) => {}
        _ => return false,
    }
    let t = p.theme;
    let page = p.area;
    p.area.width = page.width.min(76);
    let w = p.w();
    p.text(0, 0, 5, "ULTRA", t.heading());
    p.text(0, 7, 1, "/", t.secondary());
    if state.demo {
        p.right(0, w, 4, "DEMO", t.secondary());
    } else if !state.offline() {
        p.right(0, w, 4, "LIVE", t.secondary());
    }
    let (mut y, keys) = match msg {
        Message::Offline => {
            p.text(0, 10, 7, "OFFLINE", p.focus);
            p.text(0, 20, 18, "Read only", t.body());
            action(
                p,
                if state.offline_ro {
                    "Open ultra tui without --offline-ro for live status."
                } else {
                    "Reconnect to the local service."
                },
            );
            p.text(2, 3, 20, "Job status unknown.", t.body());
            p.right(
                2,
                w,
                w - 24,
                format!("Balance age at last read  {}", elapsed(s.ledger_age_s)),
                t.secondary(),
            );
            (3, "i Last record    2 Checks    r Refresh    q Quit")
        }
        Message::Rate(gate) => {
            p.text(0, 10, 13, "NEW COLAB JOB", t.secondary());
            p.text(0, 25, 7, "BLOCKED", p.focus);
            action(p, "Measure CU use for 10 minutes.");
            p.text(2, 3, 31, "New GPU and TPU jobs must wait.", t.body());
            p.right(
                2,
                w,
                w - 35,
                format!("G11 rate  {}", sample_age(&gate.age_label)),
                t.secondary(),
            );
            (
                3,
                "i Balance and reserve    2 Checks    r Refresh    q Quit",
            )
        }
        Message::Stop(_) => {
            p.text(0, 10, 14, "STOP REQUESTED", p.focus);
            p.text(0, 27, 22, "New jobs on HOLD", t.secondary());
            action(p, "Wait for Colab to confirm release.");
            let mut row = 2;
            for job in &s.active_leases {
                stop_row(p, state, job, row);
                row += 2;
            }
            (
                row,
                "i Job details    w History    r Refresh    K Stop    q Quit",
            )
        }
        Message::Standard(..) => unreachable!(),
    };
    p.rule(y);
    y += 1;
    if !overview {
        // Only offline inspectors reach here. Keep the offline warning in view.
        p.area.y += y;
        p.area.height -= y + 2;
        inspector::render(p, state);
        p.area.y = page.bottom() - 2;
        p.area.height = 2;
        footer::render(p, state);
        return true;
    }
    if state.show_diagnostics {
        y = details(p, state, msg, y);
    }
    if let Some(notice) = footer::stop_notice(state) {
        p.line(y, notice, p.focus);
    } else {
        if let Some(info) = &state.status_notice {
            p.line(y, info, t.secondary());
            y += 1;
        }
        if state.show_diagnostics {
            p.line(
                y,
                if s.active_leases.is_empty() || state.offline() {
                    "Esc Back    2 Checks    r Refresh    q Quit"
                } else {
                    "Esc Back    2 Checks    r Refresh    K Stop    q Quit"
                },
                t.body(),
            );
        } else {
            p.line(y, keys, t.body());
        }
    }
    true
}
