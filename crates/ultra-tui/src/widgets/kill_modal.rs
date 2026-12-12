use super::Panel;
use crate::{AppState, KillFlowState};

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let KillFlowState::ConfirmTarget(target) = &state.kill_flow else {
        return;
    };
    let t = p.theme;
    let step = if p.h() >= 8 { 2 } else { 1 };
    let warning = if state.demo {
        "Simulation only. No command will leave this demo."
    } else {
        "Selected jobs and lease IDs"
    };
    p.line(0, warning, p.focus);
    for (i, description) in target.summary_lines.iter().enumerate() {
        p.line(step + i as u16 * step, description, t.heading());
    }
    let y = step * (1 + target.lease_ids.len() as u16);
    p.line(
        y,
        "Charges can continue until provider release.",
        t.secondary(),
    );
    if p.h() > y + 1 {
        p.line(
            y + 1,
            "Settlement starts at release and lasts 1,200 s.",
            t.secondary(),
        );
    }
}
