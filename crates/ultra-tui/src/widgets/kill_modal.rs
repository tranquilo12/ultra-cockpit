use super::{Panel, PanelSpec, cu, leases::device};
use crate::{AppState, KillFlowState};
use ratatui::layout::Rect;
use ultra_contract::AdmissionBannerState;

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let KillFlowState::ConfirmTarget(target) = &state.kill_flow else {
        return;
    };
    let t = p.theme;
    let n = target.lease_ids.len();

    let box_h = p.h().min(if p.h() >= 18 { 17 } else { p.h() });
    let rect = Rect::new(p.area.x, p.area.y, p.w(), box_h);
    let right = if state.demo {
        "DEMO"
    } else {
        "CONFIRM TARGETS"
    };
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title: "EMERGENCY STOP",
            right_title: Some(right),
            badge_left: Some("Enter Confirm stop   Esc Cancel"),
            focused: true,
            alert: Some(AdmissionBannerState::Blocked),
            emergency: true,
            ..PanelSpec::default()
        },
    );

    p.with_area(inner, |p| {
        let prompt = if n == 1 {
            "Stop this Colab job?"
        } else {
            "Stop both Colab jobs?"
        };
        p.text(0, 0, 2, t.glyphs.sel_mark, t.danger());
        p.text(0, 2, p.w().saturating_sub(2), prompt, t.danger());
        p.line(
            1,
            if state.demo {
                "Simulation only. No command will leave this demo."
            } else {
                "Check each job and its ID before you confirm."
            },
            t.body(),
        );

        let gap_top = u16::from(p.h() >= 12);
        let step = if p.h() >= 14 { 3 } else { 2 };
        let start = 2 + gap_top;

        for (i, (id, label)) in target
            .lease_ids
            .iter()
            .zip(&target.summary_lines)
            .enumerate()
        {
            let y = start + i as u16 * step;
            p.line(y, label, t.heading());
            p.text(y + 1, 0, 36, format!("ID  {id}"), t.body());
            if let Some(job) = state
                .snapshot
                .active_leases
                .iter()
                .find(|j| j.lease_id == *id)
            {
                p.right(
                    y + 1,
                    p.w(),
                    p.w().saturating_sub(36),
                    format!("{}  {} CU/h", device(job), cu(job.rate_max_mcu_h)),
                    t.secondary(),
                );
            }
        }

        let y = start + step * n as u16;
        p.line(
            y,
            "Charges can continue until Colab releases each device.",
            t.body(),
        );
        p.line(
            y + 1,
            "Allow 20 minutes after release for final charges.",
            t.secondary(),
        );
        if y + 3 < p.h() {
            p.rule(y + 2);
            p.line(y + 3, "Enter  Confirm stop     Esc  Cancel", t.danger());
        } else if y + 2 < p.h() {
            p.line(y + 2, "Enter  Confirm stop     Esc  Cancel", t.danger());
        }
    });
}
