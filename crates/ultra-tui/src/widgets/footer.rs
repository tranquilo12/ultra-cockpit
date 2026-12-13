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
        ("j / k", "Select a Home panel or a row"),
        ("Enter / i / Esc", "Open a panel, show details or return"),
        ("/   5", "Search titles in this record"),
        ("p   w", "Compare GPU rates or read history"),
        ("3   4", "Benchmarks or local checks"),
        ("d   r", "Run local checks or refresh data"),
        ("K", stop),
        ("z   g   T", "Zoom a Home panel, chart style or theme"),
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
        "K Stop all"
    } else {
        ""
    };
    let refresh = if state.offline_ro {
        "r Read file"
    } else {
        "r Refresh"
    };
    let notice = notice.as_ref().or(state.status_notice.as_ref());
    let keys = [refresh, stop, "? Help", "q Quit"];
    let panel = state
        .focused_panel()
        .map(|tab| format!("Enter {}", tab.label()));
    if last == 0 {
        if let Some(note) = notice {
            p.line(0, note, p.focus);
            return;
        }
        // Even with one row, reserve the right side for the global commands.
        let hint = match state.active_tab {
            InspectorTab::Overview if panel.is_some() => panel.as_deref().unwrap_or_default(),
            _ if state.show_diagnostics => "Esc Back",
            InspectorTab::Gates if state.show_all_checks => "j/k Select   i Details",
            InspectorTab::Gates => "a All checks  i Details",
            InspectorTab::Overview if state.offline() => "i Last record",
            InspectorTab::Overview if w >= 92 => "i Details    w History    / Search",
            InspectorTab::Overview => "i Details",
            InspectorTab::Jobs if state.offline() || state.snapshot.active_leases.is_empty() => {
                "Esc Back"
            }
            InspectorTab::Budget | InspectorTab::Jobs => "j/k Select   i Details",
            _ => "Esc Back",
        };
        p.text(0, 0, w - 38, hint, t.body());
        for (key, offset) in keys.into_iter().zip([37, 26, 14, 6]) {
            p.shortcut(0, w - offset, 11, key);
        }
        return;
    }

    let local = match state.active_tab {
        InspectorTab::Overview if state.show_diagnostics => ["w History", "", "", "Esc Back"],
        InspectorTab::Overview if state.offline() => ["w History", "i Last record", "", ""],
        InspectorTab::Overview => match panel.as_deref() {
            Some(open) => ["j/k Panels", "i Details", open, "Esc Clear"],
            None => ["j/k Panels", "i Details", "w History", "/ Search"],
        },
        InspectorTab::Jobs if state.offline() => ["", "", "", "Esc Back"],
        InspectorTab::Jobs => {
            let count = state.snapshot.active_leases.len();
            [
                if count > 1 { "j/k Select" } else { "" },
                if count > 0 { "i Details" } else { "" },
                "p GPU rates",
                "Esc Back",
            ]
        }
        InspectorTab::Budget => ["j/k Project", "i Details", "", "Esc Back"],
        InspectorTab::Gates => {
            let select = state.visible_checks().count() > 1;
            [
                if select { "j/k Select" } else { "" },
                if state.show_diagnostics {
                    ""
                } else {
                    "i Details"
                },
                if state.show_diagnostics {
                    ""
                } else if state.show_all_checks {
                    "a Issues"
                } else {
                    "a All checks"
                },
                "Esc Back",
            ]
        }
        InspectorTab::Doctor => [
            "j/k Select",
            if state.demo { "" } else { "d Run checks" },
            "",
            "Esc Back",
        ],
        InspectorTab::Preview | InspectorTab::Help => ["", "", "", "Esc Back"],
        _ => ["j/k Select", "", "", "Esc Back"],
    };
    if let Some(note) = notice {
        p.line(first, note, p.focus);
    }
    let step = w / 4;
    for (i, (action, key)) in local.into_iter().zip(keys).enumerate() {
        let x = i as u16 * step;
        if notice.is_none() {
            p.shortcut(first, x, step, action);
        }
        p.shortcut(last, x, step, key);
    }
}
