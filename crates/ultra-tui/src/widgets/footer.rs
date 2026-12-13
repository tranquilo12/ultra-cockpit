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
    let mut y = start;
    if p.h() >= 9 {
        p.text(y, 0, 16, "Tab / Shift-Tab", t.heading());
        p.text(y, 17, p.w() - 17, "Next or previous page", t.body());
        y += 1;
    }
    for (keys, label) in [
        ("0   J   1   2", "Home, Jobs, Usage or System"),
        ("j / k", "Select the next or previous row"),
        ("i / Esc", "Show details or return"),
        ("/   5", "Search titles in this record"),
        ("p   w", "Compare GPU rates or read history"),
        ("3   4", "Benchmarks or local checks"),
        ("d   r", "Run local checks or refresh data"),
        ("K", stop),
    ] {
        p.text(y, 0, 16, keys, t.heading());
        p.text(y, 17, p.w() - 17, label, t.body());
        y += 1;
    }
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let w = p.w();
    let t = p.theme;
    let last = p.h() - 1;
    let first = last.saturating_sub(1);
    if first > 0 {
        p.rule(0);
    }
    let notice = match &state.kill_flow {
        KillFlowState::RequestSent { .. } => Some("Stop request sent. Wait for a reply.".into()),
        KillFlowState::Invalidated { reason } => Some(format!("Esc  Dismiss    {reason}")),
        KillFlowState::Outcome { detail, .. } => Some(format!("Esc  Dismiss    {detail}")),
        _ => None,
    };
    if state.search_input_active {
        if last > 0 {
            p.line(first, "Filter titles in this record", t.secondary());
        }
        p.text(
            last,
            0,
            w - 23,
            format!("/ {}_", state.search_buffer),
            t.heading(),
        );
        p.right(last, w, 22, "Enter Find  Esc Back", t.secondary());
        return;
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
    if last == 0 {
        if let Some(note) = notice.or_else(|| state.status_notice.clone()) {
            p.line(0, note, p.focus);
            return;
        }
        let hint = match state.active_tab {
            _ if state.show_diagnostics => "Esc Back",
            InspectorTab::Gates if state.show_all_checks => "j/k Select   i Details",
            InspectorTab::Gates => "a All checks  i Details",
            InspectorTab::Overview if state.offline() => "i Last record",
            InspectorTab::Overview if w >= 92 => "i Details    w History    / Search  ",
            InspectorTab::Overview => "i Details",
            InspectorTab::Jobs if state.offline() || state.snapshot.active_leases.is_empty() => {
                "Esc Back"
            }
            InspectorTab::Budget | InspectorTab::Jobs => "j/k Select   i Details",
            _ => "Esc Back",
        };
        p.line(
            0,
            format!("{hint}  {refresh}  {}  ? Help  q Quit", stop.trim_end()),
            t.body(),
        );
        return;
    }
    if state.active_tab == InspectorTab::Jobs
        && !state.offline()
        && !state.snapshot.active_leases.is_empty()
        && notice.is_none()
        && state.status_notice.is_none()
    {
        let local = if state.snapshot.active_leases.len() > 1 {
            ["j/k Select", "i Details", "p GPU rates", "Esc Back"]
        } else {
            ["i Details", "p GPU rates", "", "Esc Back"]
        };
        let global = [refresh, stop.trim_end(), "? Help", "q Quit"];
        let step = (w / 4).min(22);
        for (i, (action, key)) in local.into_iter().zip(global).enumerate() {
            let x = i as u16 * step;
            p.text(first, x, step, action, t.body());
            p.text(last, x, step, key, t.secondary());
        }
        return;
    }
    if let Some(note) = notice {
        p.line(first, note, p.focus);
    } else if let Some(note) = &state.status_notice {
        p.line(first, note, t.body());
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
            InspectorTab::Jobs => "p GPU rates    Esc Back",
            InspectorTab::Overview if state.show_diagnostics => "Esc Back    w History",
            InspectorTab::Overview if state.offline() => "i Last record    w History",
            InspectorTab::Overview => "i Details    w History    / Search",
            InspectorTab::Doctor => "j/k Select    d Run checks    Esc Back",
            InspectorTab::Preview | InspectorTab::Help => "Esc Back",
            _ => "j/k Select    Esc Back",
        };
        p.line(first, local, t.body());
    }
    p.line(
        last,
        format!("{refresh}    {stop}? Help    q Quit"),
        t.secondary(),
    );
}
