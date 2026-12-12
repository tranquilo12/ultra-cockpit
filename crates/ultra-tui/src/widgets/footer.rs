use super::Panel;
use crate::{AppState, InspectorTab, KillFlowState};

pub(super) fn stop_notice(state: &AppState) -> Option<String> {
    match &state.kill_flow {
        KillFlowState::ConfirmTarget(_) => Some("Enter  Confirm stop     Esc  Cancel".to_owned()),
        KillFlowState::RequestSent { .. } => Some("Stop sent. Wait for the daemon.".into()),
        KillFlowState::Invalidated { reason } => Some(format!("Esc  Dismiss    {reason}")),
        KillFlowState::Outcome { detail, .. } => Some(format!("Esc  Dismiss    {detail}")),
        KillFlowState::Normal => None,
    }
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let w = p.w();
    let t = p.theme;
    let y = p.h() - 1;
    if y == 2 {
        p.rule(0)
    }
    let notice = stop_notice(state);
    let help = if notice.is_some() {
        String::new()
    } else if state.search_input_active {
        "Filter titles in this snapshot".into()
    } else if state.show_diagnostics {
        format!(
            "Snapshot #{}   Read {:.1} ms   Protocol {}   i Close",
            state.snapshot.snapshot_seq,
            state.snapshot.diagnostics_latency_ms_tenths as f64 / 10.,
            state.snapshot.protocol_version
        )
    } else if let Some(info) = &state.status_notice {
        info.clone()
    } else if state.active_tab == InspectorTab::Preview {
        "Esc Back    0 Overview".into()
    } else if state.active_tab == InspectorTab::Doctor {
        "j/k Select    d Run checks    Esc Back    0 Overview".into()
    } else if state.active_tab != InspectorTab::Overview {
        "j/k Select    Esc Back    0 Overview".into()
    } else if w >= 96 {
        "1 Budget    2 Checks    3 Bench    4 Doctor    / Search    p GPU preview    w History"
            .into()
    } else {
        "1 Budget  2 Checks  3 Bench  4 Doctor  / Find  p GPU  w Log".into()
    };
    p.line(y - 1, help, t.secondary());
    if let Some(note) = notice {
        p.line(y, note, p.focus);
    } else if state.search_input_active {
        p.text(
            y,
            0,
            w - 23,
            format!("/ {}_", state.search_buffer),
            t.heading(),
        );
        p.right(y, w, 22, "Enter Find  Esc Back", t.secondary());
    } else {
        if state.offline() {
            p.right(
                y,
                w,
                45,
                "Last record    r Refresh    i Info    q Quit",
                t.body(),
            );
            return;
        }
        let pending = state.snapshot.outbox_pending.len();
        if w >= 96 && pending > 0 {
            p.text(
                y,
                0,
                w - 44,
                format!("Queue   {pending} pending"),
                t.secondary(),
            );
        }
        p.right(
            y,
            w,
            43,
            "r Refresh    i Info    K Stop    q Quit",
            t.body(),
        );
    }
}
