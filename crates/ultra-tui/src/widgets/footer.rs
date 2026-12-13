use super::{Panel, PanelSpec};
use crate::{AppState, InspectorTab, KillFlowState};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

pub fn help(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let stop = if state.offline() {
        "Stop control unavailable offline"
    } else {
        "Review all stop targets before confirmation"
    };
    let rows = [
        ("Tab / Shift-Tab", "Next or previous page"),
        ("0   J   1   2", "Home, Jobs, Usage or System"),
        ("j / k", "Select a Home panel or a row"),
        ("Enter / i / Esc", "Open a panel, show details or return"),
        ("z", "Toggle full-screen panel zoom on Home"),
        ("g", "Cycle meter & graph style (Arc / Blocks / Dots)"),
        ("T", "Change the color theme"),
        ("/   5", "Search titles in this record"),
        ("p   w", "Compare GPU rates or read history"),
        ("3   4", "Benchmarks or local checks"),
        ("d   r", "Run local checks or refresh data"),
        ("K", stop),
    ];

    let render_rows = |p: &mut Panel<'_>| {
        let mut y = 0u16;
        if p.h() >= rows.len() as u16 {
            for (keys, label) in rows {
                if y >= p.h() {
                    break;
                }
                p.text(y, 0, 16, keys, t.heading());
                p.text(y, 17, p.w().saturating_sub(17), label, t.body());
                y += 1;
            }
        } else {
            let compact = [
                ("Tab / Shift-Tab", "Next or previous page"),
                ("0   J   1   2", "Home, Jobs, Usage or System"),
                ("j / k", "Select a Home panel or a row"),
                ("Enter / i / Esc", "Open panel, show details or return"),
                ("z / g / T", "Zoom panel, cycle viz, change theme"),
                ("/   5   p   w", "Search, GPU rates or history"),
                ("3   4   d   r", "Bench, Mac checks or refresh"),
                ("K", stop),
            ];
            for (keys, label) in compact {
                if y >= p.h() {
                    break;
                }
                p.text(y, 0, 16, keys, t.heading());
                p.text(y, 17, p.w().saturating_sub(17), label, t.body());
                y += 1;
            }
        }
    };

    if p.h() >= 10 {
        let box_h = p.h().min(rows.len() as u16 + 2);
        let rect = Rect::new(p.area.x, p.area.y, p.w(), box_h);
        let inner = p.panel_box(
            rect,
            &PanelSpec {
                title: "Keyboard controls",
                right_title: Some("? or Esc to close"),
                badge_left: Some("T Theme · g Viz · z Zoom"),
                focused: true,
                emergency: state.is_emergency_active(),
                ..PanelSpec::default()
            },
        );
        p.with_area(inner, render_rows);
    } else {
        render_rows(p);
    }
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let w = p.w();
    let t = p.theme;
    let last = p.h() - 1;
    let first = last.saturating_sub(1);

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
        p.fill_surface_row(last);
        p.text(
            last,
            0,
            w.saturating_sub(23),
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
        p.fill_surface_row(0);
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
        p.text(0, 0, w.saturating_sub(38), hint, t.body());
        for (key, offset) in keys.into_iter().zip([37, 26, 14, 6]) {
            p.shortcut(0, w.saturating_sub(offset), 11, key);
        }
        return;
    }

    let local = match state.active_tab {
        InspectorTab::Overview if state.show_diagnostics => ["w History", "", "", "Esc Back"],
        InspectorTab::Overview if state.offline() => ["w History", "i Last record", "", ""],
        InspectorTab::Overview => match panel.as_deref() {
            Some(open) => [
                "j/k Panels",
                "i Details",
                open,
                if state.zoomed().is_some() {
                    "Esc Restore"
                } else {
                    "Esc Clear"
                },
            ],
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

    // Bottom row is the full-width Orbit surface command bar.
    p.fill_surface_row(last);

    let step = (w / 4).min(15);
    for (i, key) in keys.into_iter().enumerate() {
        p.shortcut(last, i as u16 * step, step, key);
    }
    // Jobs, and any row without a gap, keeps the 4-slot grid of the global keys. Other
    // rows pack their shortcuts left to right with a 3-cell gap, so no empty slot remains.
    if notice.is_none() {
        let grid = state.active_tab == InspectorTab::Jobs || local.iter().all(|a| !a.is_empty());
        let mut x = 0u16;
        for (i, action) in local.into_iter().enumerate() {
            if grid {
                p.shortcut(first, i as u16 * step, step, action);
            } else if !action.is_empty() {
                let aw = action.width() as u16;
                p.shortcut(first, x, aw.min(w.saturating_sub(x)), action);
                x = x.saturating_add(aw + 3);
            }
        }
    }

    // Right-hand Orbit status: `[panel]  <theme> · <viz>` with `T Theme  g Viz` before
    // it. When both do not fit, the keys carry the values: `T Tokyo Night  g Arc`.
    // Home without a focused panel: teach the zoom key early (`j/k Panels` sits above it).
    // `w` is the page width: 104 cells on a 108-column terminal.
    let zoom_label = if state.focused_panel().is_none() {
        if state.active_tab == InspectorTab::Overview
            && !state.show_diagnostics
            && !state.offline()
            && w >= 104
        {
            "z Zoom"
        } else {
            ""
        }
    } else if state.zoomed().is_some() {
        "z Restore"
    } else {
        "z Zoom"
    };
    let keys_end = 3 * step + 9;
    let sep = t.glyphs.sep_dot;
    let (theme_name, viz) = (t.name.label(), state.viz_style.label());
    let focus_tag = state
        .focused_panel()
        .unwrap_or(state.active_tab)
        .label()
        .to_lowercase();
    let wide = format!("[{focus_tag}]  {theme_name} {sep} {viz}");
    let pair = [format!("T {theme_name}"), format!("g {viz}")];
    let pair_w = (pair[0].width() + 2 + pair[1].width()) as u16;
    // `T Theme` (7) and `g Viz` (5), each with a 2-cell gap.
    let extras_w = 7 + 2 + 5 + 2;

    let (badge_start, extras): (u16, &[&str]) =
        if w >= 96 && keys_end + extras_w + wide.width() as u16 <= w {
            p.right(last, w, wide.width() as u16, &wide, t.body());
            (w - wide.width() as u16, &["T Theme", "g Viz", zoom_label])
        } else if keys_end + pair_w <= w {
            let x = w - pair_w;
            p.shortcut(last, x, pair[0].width() as u16, &pair[0]);
            let gx = x + pair[0].width() as u16 + 2;
            p.shortcut(last, gx, pair[1].width() as u16, &pair[1]);
            (x, &[zoom_label])
        } else {
            (w, &["T Theme", "g Viz", zoom_label])
        };

    // Fit the remaining view shortcuts in the middle space on row `last`.
    let mut cur_x = keys_end;
    for extra in extras {
        if extra.is_empty() {
            continue;
        }
        let ew = extra.len() as u16;
        if cur_x + ew + 2 <= badge_start {
            p.shortcut(last, cur_x, ew, extra);
            cur_x += ew + 2;
        }
    }
}
