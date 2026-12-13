use super::{Panel, checks, cu, elapsed};
use crate::{AppState, InspectorTab};
use ultra_contract::{AdmissionBannerState, GateStatus, SocketEvidenceState};
use ultra_domain::{AdmissionPolicy, LeaseState};
use unicode_width::UnicodeWidthStr;

pub fn navigation(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let w = p.w();
    p.fill_surface_row(0);

    // Brand + semantic health indicator on the left of the Orbit top bar.
    p.text(0, 0, 5, "ultra", t.heading());
    let dot_style = if t.is_mono() {
        t.heading()
    } else if state.offline()
        || state.admission().0 == AdmissionBannerState::Blocked
        || state.snapshot.colab_socket_evidence == SocketEvidenceState::Violation
    {
        t.danger()
    } else if state.admission().0 == AdmissionBannerState::Hold {
        t.hold()
    } else {
        t.good()
    };
    p.text(0, 6, 1, p.dot(), dot_style);

    let gap = if w >= 104 { 3 } else { 2 };
    let mut x = 9u16;
    let mut active = None;
    for tab in InspectorTab::PRIMARY {
        let label = tab.label();
        let len = label.len() as u16;
        p.text(0, x, len, label, t.secondary());
        if state.active_tab == tab {
            active = Some((x, len));
        }
        x += len + gap;
    }
    let left_end = if !state.search_input_active {
        p.shortcut(0, x, 8, "Tab Next");
        x + 8
    } else {
        x
    };

    let mode = match (state.demo, state.offline(), state.demo_scene) {
        (true, true, _) => "DEMO  OFFLINE".into(),
        (false, true, _) => "OFFLINE".into(),
        (true, false, Some(n)) if w >= 104 => format!("DEMO {n:02}  [ ] Change scene"),
        (true, false, Some(n)) if w >= 72 => format!("DEMO {n:02}  [ ] Scene"),
        (true, false, Some(n)) => format!("DEMO {n:02}  [ ]"),
        (true, _, _) => "DEMO".into(),
        (false, false, _) if w >= 74 => {
            format!(
                "LOCAL LEDGER  {} UTC",
                super::clock(state.snapshot.captured_wall_s)
            )
        }
        _ => "LOCAL LEDGER".into(),
    };
    let mode_w = mode.width() as u16;
    let end = w.saturating_sub(mode_w);
    p.text(
        0,
        end,
        w.saturating_sub(end),
        &mode,
        if state.offline() {
            p.focus
        } else {
            t.secondary()
        },
    );

    // Keep a compact readout on every page. A missing or old balance is not current.
    let s = &state.snapshot;
    let room = end.saturating_sub(left_end + 4);
    if !state.offline() && room >= 6 {
        let count = s
            .active_leases
            .iter()
            .filter(|job| job.state.potentially_burning())
            .count();
        let mut summary = if s.reconciliation_pending
            || state.missing_release()
            || s.active_leases
                .iter()
                .any(|job| job.state == LeaseState::Unknown)
        {
            "Check jobs".to_owned()
        } else if count == 1 {
            "1 job".to_owned()
        } else {
            format!("{count} jobs")
        };
        if s.allowances.colab_balance_recorded
            && s.ledger_age_s <= AdmissionPolicy::default().max_balance_age_s.0
            && !s.settlement.awaiting_balance_refresh
            && s.settlement.cooldown_remaining_s.is_none()
        {
            let balance = format!(
                " {} {} CU left",
                t.glyphs.sep_dot,
                cu(s.allowances.colab_available_mcu)
            );
            if summary.width() + balance.width() <= room as usize {
                summary.push_str(&balance);
            }
        }
        if summary.width() <= room as usize {
            p.right(0, end.saturating_sub(2), room, &summary, t.heading());
        }
    }

    if let Some((left, len)) = active {
        let slot = ratatui::layout::Rect::new(p.area.x + left - 1, p.area.y, len + 2, 1);
        p.buf.set_style(
            slot,
            t.active_tab(
                state.admission().0 != AdmissionBannerState::Allow || state.is_emergency_active(),
            ),
        );
    }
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
