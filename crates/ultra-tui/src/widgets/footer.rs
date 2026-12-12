use super::Panel;
use crate::{AppState, InspectorTab, KillFlowState};

pub fn help(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let start = u16::from(p.h() >= 11) * 2;
    if start > 0 {
        p.line(0, "Keyboard controls", t.heading());
    }
    let stop = if state.offline() {
        "Stop control unavailable offline"
    } else {
        "Review all stop targets before confirmation"
    };
    for (i, (keys, label)) in [
        ("0   J   1   2", "Home, Jobs, Usage or System"),
        ("Tab / Shift-Tab", "Next or previous page"),
        ("j / k", "Select the next or previous row"),
        ("i / Esc", "Show details or return"),
        ("/   5", "Search titles in this record"),
        ("p   w", "Compare GPU rates or read history"),
        ("3   4", "Benchmarks or local checks"),
        ("d   r", "Run local checks or refresh data"),
        ("K", stop),
    ]
    .iter()
    .enumerate()
    {
        p.text(i as u16 + start, 0, 16, keys, t.heading());
        p.text(i as u16 + start, 17, p.w() - 17, label, t.body());
    }
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let w = p.w();
    let t = p.theme;
    p.rule(0);
    let notice = match &state.kill_flow {
        KillFlowState::RequestSent { .. } => Some("Stop request sent. Wait for a reply.".into()),
        KillFlowState::Invalidated { reason } => Some(format!("Esc  Dismiss    {reason}")),
        KillFlowState::Outcome { detail, .. } => Some(format!("Esc  Dismiss    {detail}")),
        _ => None,
    };
    if state.search_input_active {
        p.line(1, "Filter titles in this record", t.secondary());
        p.text(
            2,
            0,
            w - 23,
            format!("/ {}_", state.search_buffer),
            t.heading(),
        );
        p.right(2, w, 22, "Enter Find  Esc Back", t.secondary());
        return;
    }
    if let Some(note) = notice {
        p.line(1, note, p.focus);
    } else if let Some(note) = &state.status_notice {
        p.line(1, note, t.body());
    } else {
        let local = match state.active_tab {
            InspectorTab::Budget => "j/k Project    i Details    Esc Back",
            InspectorTab::Gates
                if state.show_diagnostics && state.visible_checks().count() <= 1 =>
            {
                "Esc Back"
            }
            InspectorTab::Gates if state.show_diagnostics => "j/k Select    Esc Back",
            InspectorTab::Gates if state.show_all_checks => {
                "j/k Select    i Details    a Issues    Esc Back"
            }
            InspectorTab::Gates if state.visible_checks().count() > 1 => {
                "j/k Select    i Details    a All checks    Esc Back"
            }
            InspectorTab::Gates => "a All checks    i Details    Esc Back",
            InspectorTab::Jobs if state.offline() => "Esc Back",
            InspectorTab::Jobs if state.snapshot.active_leases.is_empty() => {
                "p GPU rates    Esc Back"
            }
            InspectorTab::Jobs if state.snapshot.active_leases.len() == 1 => {
                "i Details    p GPU rates    Esc Back"
            }
            InspectorTab::Jobs => "j/k Select    i Details    p GPU rates    Esc Back",
            InspectorTab::Overview if state.show_diagnostics => "Esc Back    w History",
            InspectorTab::Overview if state.offline() => "i Last record    w History",
            InspectorTab::Overview => "i Details    w History    / Search",
            InspectorTab::Doctor => "j/k Select    d Run checks    Esc Back",
            InspectorTab::Preview | InspectorTab::Help => "Esc Back",
            _ => "j/k Select    Esc Back",
        };
        p.line(1, local, t.body());
    }
    let stop = if !state.offline()
        && state
            .snapshot
            .active_leases
            .iter()
            .any(|l| l.state.potentially_burning())
    {
        "K Stop all    "
    } else {
        ""
    };
    let refresh = if state.offline_ro {
        "r Read file"
    } else {
        "r Refresh"
    };
    p.line(
        2,
        format!("{refresh}    {stop}? Help    q Quit"),
        t.secondary(),
    );
}
