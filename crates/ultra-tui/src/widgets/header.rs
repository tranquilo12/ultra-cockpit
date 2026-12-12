use super::Panel;
use super::leases::format_int;
use crate::{AppState, KillFlowState};
use ultra_contract::{
    AdmissionBannerState as Status, GateRecordView, GateStatus, LeaseView, SocketEvidenceState,
};
use ultra_domain::LeaseState;

/// Select the most important condition once, before choosing a layout.
pub(super) enum Message<'a> {
    Offline,
    Rate(&'a GateRecordView),
    Stop(&'a LeaseView),
    Standard(String, String),
}

pub(super) fn message(state: &AppState) -> Message<'_> {
    let s = &state.snapshot;
    let (status, why) = state.admission();
    if state.offline() {
        return Message::Offline;
    }
    if matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)) {
        return Message::Standard(
            "Check the lease IDs for the selected jobs.".into(),
            "A stop request cannot prove release.".into(),
        );
    }
    if s.colab_socket_evidence == SocketEvidenceState::Violation {
        return Message::Standard(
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
        return Message::Standard(
            "Check the runtime with the provider.".into(),
            "Runtime status unknown. Charges can continue.  w History".into(),
        );
    }
    if let Some(job) = s
        .active_leases
        .iter()
        .find(|l| l.state == LeaseState::StopRequested)
    {
        return Message::Stop(job);
    }
    if state.missing_release() {
        return Message::Standard(
            "Check release with the provider.".into(),
            "No release time on record. Charges can continue.".into(),
        );
    }
    if let Some(time) = s.settlement.cooldown_remaining_s
        && time > 0
    {
        return Message::Standard(
            format!("Wait {time} s before the next balance check."),
            "The settlement interval is 1,200 seconds.".into(),
        );
    }
    if s.settlement.awaiting_balance_refresh
        || (s.ledger_age_s > ultra_domain::AdmissionPolicy::default().max_balance_age_s.0
            && status == Status::Hold)
    {
        return Message::Standard(
            "Get a new Colab balance.".into(),
            "The last balance cannot authorize compute.".into(),
        );
    }
    let a = &s.allowances;
    if status == Status::Allow {
        return Message::Standard(
            "Ready for a new Colab job.".into(),
            format!(
                "{} CU above the reserve. Check the rate before launch.",
                ultra_domain::MilliCu(a.colab_available_mcu.0.saturating_sub(a.colab_floor_mcu.0))
                    .format_cu_short()
            ),
        );
    }
    if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h
        || a.colab_available_mcu <= a.colab_floor_mcu
    {
        return Message::Standard("Check the compute limits.".into(), why.into());
    }
    if let Some(g) = s.gates.iter().find(|g| g.status != GateStatus::Pass) {
        if g.gate_id == "G11" && g.status == GateStatus::Stale {
            return Message::Rate(g);
        }
        return Message::Standard(
            format!("Check gate {} before launch.", g.gate_id),
            format!(
                "{}  /  {}  /  {}  /  {}",
                g.gate_id,
                g.status.as_str(),
                g.evidence_summary,
                g.age_label
            ),
        );
    }
    Message::Standard("Check the job requirements.".into(), why.into())
}

pub(super) fn render(p: &mut Panel<'_>, state: &AppState, message: Message<'_>) {
    let t = p.theme;
    let status = match state.admission().0 {
        Status::Allow => "ALLOW",
        Status::Hold => "HOLD",
        Status::Blocked => "BLOCKED",
    };
    let mode = if state.demo { "DEMO" } else { "LIVE" };
    p.text(0, 0, 5, "ULTRA", t.heading());
    p.text(0, 7, 16, "/  NEW COLAB JOB", t.secondary());
    p.text(0, 25, 7, status, p.focus);
    let age = state.snapshot.ledger_age_s;
    let age = if age >= 3600 {
        format!("{}h {:02}m", age / 3600, age % 3600 / 60)
    } else {
        format!("{age}s")
    };
    p.right(
        0,
        p.w(),
        29,
        format!("{mode}  /  Balance {age} ago"),
        t.secondary(),
    );
    let lead = if p.h() >= 6 { 2 } else { 1 };
    let (title, note) = match message {
        Message::Standard(title, note) => (title, note),
        Message::Stop(job) => {
            let jobs = &state.snapshot.active_leases;
            if jobs.len() > 1 && jobs.iter().all(|j| j.state == LeaseState::StopRequested) {
                (
                    "Wait for Colab to release both devices.".into(),
                    "Charges can continue until release.".into(),
                )
            } else {
                (
                    format!(
                        "Wait for {} release. Charges can continue.",
                        job.accelerator.short_name()
                    ),
                    format!("{}  /  {}", job.owner_id, job.job_label),
                )
            }
        }
        Message::Rate(gate) => (
            "Measure CU use for 10 minutes.".into(),
            format!(
                "New GPU and TPU jobs must wait. G11 age  {}",
                gate.age_label
            ),
        ),
        Message::Offline => unreachable!("offline records use the read-only view"),
    };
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
