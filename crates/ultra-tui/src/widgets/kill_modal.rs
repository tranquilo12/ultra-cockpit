use super::{Panel, cu, leases::device};
use crate::{AppState, KillFlowState};

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let KillFlowState::ConfirmTarget(target) = &state.kill_flow else {
        return;
    };
    let t = p.theme;
    let n = target.lease_ids.len();
    p.action(
        0,
        if n == 1 {
            "Stop this Colab job?"
        } else {
            "Stop both Colab jobs?"
        },
    );
    if state.demo {
        p.right(0, p.w(), 8, "DEMO", t.secondary());
    }
    p.line(
        1,
        if state.demo {
            "Simulation only. No command will leave this demo."
        } else {
            "Check each job and its ID before you confirm."
        },
        t.body(),
    );
    let step = match p.h() {
        0..=12 => 2,
        13..=19 => 3,
        _ => 4,
    };
    for (i, (id, label)) in target
        .lease_ids
        .iter()
        .zip(&target.summary_lines)
        .enumerate()
    {
        let y = 3 + i as u16 * step;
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
                p.w() - 36,
                format!("{}   {} CU/h", device(job), cu(job.rate_max_mcu_h)),
                t.secondary(),
            );
        }
    }
    let y = 3 + step * n as u16;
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
    p.rule(y + 2);
    p.line(y + 3, "Enter  Confirm stop     Esc  Cancel", p.focus);
}
