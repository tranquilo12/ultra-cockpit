use super::{Panel, checks, cu, elapsed};
use crate::{AppState, InspectorTab};
use ultra_contract::{AdmissionBannerState, GateStatus, SocketEvidenceState};
use ultra_domain::{AdmissionPolicy, LeaseState};

pub fn navigation(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let mut x = 0;
    for tab in InspectorTab::PRIMARY {
        let label = tab.label();
        let active = state.active_tab == tab;
        let style = if active {
            t.heading()
                .add_modifier(ratatui::style::Modifier::UNDERLINED)
        } else {
            t.secondary()
        };
        p.text(0, x, 10, label, style);
        x += label.len() as u16 + if p.w() >= 74 { 5 } else { 3 };
    }
    if !state.search_input_active {
        p.text(0, x + 2, 10, "Tab Next", t.secondary());
    }
    if state.demo
        && !state.offline()
        && let Some(n) = state.demo_scene
    {
        let tag = if p.w() >= 79 {
            format!("DEMO {n:02}   [ ] Change scene")
        } else if p.w() >= 68 {
            format!("DEMO {n:02}   [ ] Scene")
        } else {
            format!("DEMO {n:02}   [ ]")
        };
        p.right(0, p.w(), p.w() - x - 11, tag, t.secondary());
        return;
    }
    if !state.demo && !state.offline() && p.w() >= 76 {
        let time = super::clock(state.snapshot.captured_wall_s);
        p.right(
            0,
            p.w(),
            30,
            format!("LOCAL LEDGER   {time} UTC"),
            t.secondary(),
        );
        return;
    }
    let tag = match (state.demo, state.offline()) {
        (true, true) => "DEMO   OFFLINE",
        (true, _) => "DEMO",
        (_, true) => "OFFLINE",
        _ => "LOCAL LEDGER",
    };
    p.right(0, p.w(), 16, tag, t.secondary());
}

pub struct Notice {
    pub action: String,
    pub reason: String,
    pub check: bool,
}

impl Notice {
    fn new(action: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            action: action.into(),
            reason: reason.into(),
            check: false,
        }
    }
}

/// Keep the same urgent instruction when the operator changes pages.
pub fn notice(state: &AppState) -> Notice {
    let s = &state.snapshot;
    let a = &s.allowances;
    if state.offline() {
        return Notice::new(
            if state.offline_ro {
                "Restart without --offline-ro for live data."
            } else {
                "Reconnect to the local service."
            },
            "Read only. Job status unknown. Charges can continue.",
        );
    }
    if s.colab_socket_evidence == SocketEvidenceState::Violation {
        return Notice::new(
            "Stop the jobs. Check Colab network connections.",
            "Colab reported an unexpected network connection.",
        );
    }
    if s.reconciliation_pending
        || s.active_leases
            .iter()
            .any(|l| l.state == LeaseState::Unknown)
    {
        return Notice::new(
            "Check the job status in Colab.",
            "Job status unknown. Charges can continue.",
        );
    }
    if s.active_leases
        .iter()
        .any(|l| l.state == LeaseState::StopRequested)
    {
        return Notice::new(
            "Wait for Colab to confirm the stop.",
            "Charges can continue until Colab releases the device.",
        );
    }
    if state.missing_release() {
        return Notice::new(
            "Check the stop with Colab.",
            "No release time on record. Job status unknown.",
        );
    }
    if let Some(time) = s.settlement.cooldown_remaining_s
        && time > 0
    {
        return Notice::new(
            format!("Wait {time} s before the next balance check."),
            "Allow 20 minutes for final charges after release.",
        );
    }
    if s.settlement.awaiting_balance_refresh || s.settlement.cooldown_remaining_s == Some(0) {
        return Notice::new(
            "Get a new Colab balance.",
            "Colab released the device. Verify the final charges.",
        );
    }
    if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h {
        return Notice::new(
            "Reduce the combined Colab rate.",
            format!(
                "Up to {} CU/h exceeds the {} CU/h limit.",
                cu(s.combined_rate_mcu_h),
                cu(s.max_combined_rate_mcu_h)
            ),
        );
    }
    if a.colab_balance_recorded && a.colab_available_mcu <= a.colab_floor_mcu {
        return Notice::new(
            "Keep the Colab reserve intact.",
            format!(
                "Balance {} CU. Reserve {} CU. No new jobs.",
                cu(a.colab_available_mcu),
                cu(a.colab_floor_mcu)
            ),
        );
    }
    if let Some(g) = s.gates.iter().find(|g| g.status != GateStatus::Pass) {
        return Notice {
            action: checks::action(g),
            reason: checks::reason(g),
            check: true,
        };
    }
    if !a.colab_balance_recorded {
        return Notice::new("Get a new Colab balance.", "No balance on record.");
    }
    if s.ledger_age_s > AdmissionPolicy::default().max_balance_age_s.0 {
        return Notice::new(
            "Get a new Colab balance.",
            format!("The last balance is {} old.", elapsed(s.ledger_age_s)),
        );
    }
    if s.colab_socket_evidence != SocketEvidenceState::Pass {
        return Notice::new("Check Colab network connections.", checks::network(state));
    }
    if state.admission().0 == AdmissionBannerState::Allow {
        if s.active_leases.len() >= 2 {
            return Notice::new(
                "Both Colab devices are in use.",
                "Wait for a free device before the next job.",
            );
        }
        return Notice::new(
            "Ready for a new Colab job.",
            "Check the device rate before you start.",
        );
    }
    Notice::new(
        "Review System before the next job.",
        "Colab cannot start a new job yet.",
    )
}
