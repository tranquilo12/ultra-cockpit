use super::Panel;
use super::leases::format_int;
use crate::{AppState, KillFlowState};
use ultra_contract::{AdmissionBannerState as Status, GateStatus, SocketEvidenceState};
use ultra_domain::LeaseState;

fn message(state: &AppState) -> (String, String) {
    let s = &state.snapshot;
    let (status, why) = state.admission();
    if matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)) {
        return (
            "Check the lease IDs before you stop compute.".into(),
            "A stop request cannot prove release.".into(),
        );
    }
    if state.disconnected || !s.daemon_connected {
        return (
            "Reconnect to the daemon.".into(),
            "Read only. The last snapshot can be out of date.".into(),
        );
    }
    if s.colab_socket_evidence == SocketEvidenceState::Violation {
        return (
            "Stop compute. Check the Colab sockets.".into(),
            format!(
                "Socket violation  /  Rate limit {} mCU/h",
                format_int(s.max_combined_rate_mcu_h.0)
            ),
        );
    }
    if s.reconciliation_pending
        || s.active_leases
            .iter()
            .any(|l| l.state == LeaseState::Unknown)
    {
        return (
            "Check the runtime with the provider.".into(),
            "Runtime status unknown. Charges can continue.  w History".into(),
        );
    }
    if let Some(l) = s
        .active_leases
        .iter()
        .find(|l| l.state == LeaseState::StopRequested)
    {
        return (
            format!(
                "Wait for the provider to release {}.",
                l.accelerator.short_name()
            ),
            "Charges can continue until release.".into(),
        );
    }
    if state.missing_release() {
        return (
            "Check release with the provider.".into(),
            "No release time on record. Charges can continue.".into(),
        );
    }
    if let Some(time) = s.settlement.cooldown_remaining_s
        && time > 0
    {
        return (
            format!("Wait {time} s before the next balance check."),
            "The settlement interval is 1,200 seconds.".into(),
        );
    }
    if s.settlement.awaiting_balance_refresh
        || (s.ledger_age_s > ultra_domain::AdmissionPolicy::default().max_balance_age_s.0
            && status == Status::Hold)
    {
        return (
            "Get a new Colab balance.".into(),
            "The last balance cannot authorize compute.".into(),
        );
    }
    let a = &s.allowances;
    if status == Status::Allow {
        return (
            "Ready for the next request.".into(),
            format!(
                "{} CU above the floor. Check the rate before launch.",
                ultra_domain::MilliCu(a.colab_available_mcu.0.saturating_sub(a.colab_floor_mcu.0))
                    .format_cu_short()
            ),
        );
    }
    if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h
        || a.colab_available_mcu <= a.colab_floor_mcu
    {
        return ("Check the compute limits.".into(), why.into());
    }
    if let Some(g) = s.gates.iter().find(|g| g.status != GateStatus::Pass) {
        let action = if g.gate_id == "G11" && g.status == GateStatus::Stale {
            "Take a new 10-minute rate sample.".into()
        } else {
            format!("Check gate {} before launch.", g.gate_id)
        };
        return (
            action,
            format!(
                "{}  /  {}  /  {}  /  {}",
                g.gate_id,
                g.status.as_str(),
                g.evidence_summary,
                g.age_label
            ),
        );
    }
    ("Check admission before launch.".into(), why.into())
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let status = match state.admission().0 {
        Status::Allow => "ALLOW",
        Status::Hold => "HOLD",
        Status::Blocked => "BLOCKED",
    };
    let mode = if state.demo {
        "DEMO"
    } else if state.disconnected || !state.snapshot.daemon_connected {
        "OFFLINE"
    } else {
        "LIVE"
    };
    p.text(0, 0, 5, "ULTRA", t.heading());
    p.text(0, 7, 13, "/  ADMISSION", t.secondary());
    p.text(0, 21, 8, status, p.focus);
    let age = state.snapshot.ledger_age_s;
    let age = if age >= 3600 {
        format!("{}h {:02}m", age / 3600, age % 3600 / 60)
    } else {
        format!("{age}s")
    };
    p.right(
        0,
        p.w(),
        32,
        format!("{mode}   /   Balance {age} ago"),
        t.secondary(),
    );
    let lead = if p.h() >= 6 { 2 } else { 1 };
    let (title, note) = message(state);
    let mark = if t.glyphs.ascii_only { ">" } else { "▸" };
    p.text(lead, 0, 2, mark, p.focus);
    let step = if state
        .snapshot
        .active_leases
        .iter()
        .any(|l| l.state == LeaseState::StopRequested)
    {
        Some(0)
    } else if state
        .snapshot
        .settlement
        .cooldown_remaining_s
        .is_some_and(|s| s > 0)
    {
        Some(1)
    } else if state.snapshot.settlement.awaiting_balance_refresh {
        Some(2)
    } else {
        None
    };
    let progress = step.filter(|_| {
        p.w() >= 102
            && state.snapshot.daemon_connected
            && !state.disconnected
            && !state.snapshot.reconciliation_pending
            && !state.missing_release()
            && !matches!(state.kill_flow, KillFlowState::ConfirmTarget(_))
    });
    let end = if progress.is_some() {
        p.w() - 36
    } else {
        p.w()
    };
    p.text(lead, 3, end - 3, title, t.heading());
    p.text(lead + 1, 3, end - 3, note, t.secondary());
    if let Some(current) = progress {
        let x = p.w() - 33;
        for (i, name) in ["Release", "Settle", "Balance"].iter().enumerate() {
            let left = x + i as u16 * 13;
            let style = if i == current { p.focus } else { t.secondary() };
            let point = match (i.cmp(&current), t.glyphs.ascii_only) {
                (std::cmp::Ordering::Less, true) => "+",
                (std::cmp::Ordering::Equal, true) => "*",
                (_, true) => "o",
                (std::cmp::Ordering::Less, false) => "✓",
                (std::cmp::Ordering::Equal, false) => "●",
                _ => "○",
            };
            p.text(lead, left + 3, 1, point, style);
            if i < 2 {
                p.text(lead, left + 5, 9, t.glyphs.h_rule.repeat(9), t.rule());
            }
            p.text(lead + 1, left, 7, name, style);
        }
    }
    if p.h() >= 6 {
        p.rule(lead + 2)
    }
}
