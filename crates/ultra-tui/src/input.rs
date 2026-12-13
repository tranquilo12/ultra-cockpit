//! Operator key handling with strict kill-switch guardrails:
//! - Ignores `KeyEventKind::Repeat` on destructive actions (`K`, `Enter`).
//! - Search input (`/` mode) can never trigger or confirm shutdown.
//! - `Esc` cancels unsubmitted kill confirmation or search input cleanly.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::state::{AppState, InspectorTab, KillFlowState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    None,
    Quit,
    RefreshSnapshot,
    RunDoctor,
    SubmitSearch(String),
    DispatchEmergencyStop {
        lease_ids: Vec<String>,
        reason: String,
    },
}

pub fn handle_key_event(state: &mut AppState, key: KeyEvent) -> UiAction {
    // Only process Press events for safety (reject Repeat/Release on destructive or modal keys).
    if key.kind == KeyEventKind::Release {
        return UiAction::None;
    }

    // Ctrl+C always exits cleanly.
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        return UiAction::Quit;
    }

    // 1. Active kill confirmation modal owns input exclusively until Enter or Esc.
    if let KillFlowState::ConfirmTarget(frozen) = &state.kill_flow {
        if key.kind == KeyEventKind::Repeat {
            return UiAction::None;
        }
        match key.code {
            KeyCode::Esc => {
                state.kill_flow = KillFlowState::Normal;
                state.status_notice = Some("Stop cancelled.".to_string());
                return UiAction::None;
            }
            KeyCode::Enter => {
                if frozen.lease_ids.is_empty()
                    || state.offline()
                    || frozen.target_fingerprint
                        != AppState::compute_target_fingerprint(&state.snapshot)
                {
                    state.kill_flow = KillFlowState::Invalidated {
                        reason: "No current target".into(),
                    };
                    return UiAction::None;
                }
                let lease_ids = frozen.lease_ids.clone();
                let count = lease_ids.len();
                state.kill_flow = KillFlowState::RequestSent {
                    target_count: count,
                };
                return UiAction::DispatchEmergencyStop {
                    lease_ids,
                    reason: "Operator confirmed K stop in ultra TUI".to_string(),
                };
            }
            // Repeated `K` or any other stray/pasted key MUST NOT confirm shutdown!
            _ => return UiAction::None,
        }
    }

    // Dismiss invalidated/outcome kill banner with Esc.
    if matches!(
        state.kill_flow,
        KillFlowState::Invalidated { .. } | KillFlowState::Outcome { .. }
    ) && key.code == KeyCode::Esc
    {
        state.kill_flow = KillFlowState::Normal;
        return UiAction::None;
    }

    // 2. Active search input mode captures characters and NEVER fires `K` kill-switch.
    if state.search_input_active {
        match key.code {
            KeyCode::Esc => {
                state.back();
                return UiAction::None;
            }
            KeyCode::Enter => {
                state.search_input_active = false;
                state.query = state.search_buffer.clone();
                state.ensure_valid_selection();
                return UiAction::SubmitSearch(state.search_buffer.clone());
            }
            KeyCode::Backspace => {
                state.search_buffer.pop();
                state.ensure_valid_selection();
                return UiAction::None;
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if state.search_buffer.len() < 120 {
                    state.search_buffer.push(c);
                    state.ensure_valid_selection();
                }
                return UiAction::None;
            }
            _ => return UiAction::None,
        }
    }

    // 3. Normal cockpit navigation & actions.
    state.status_notice = None;
    match key.code {
        KeyCode::Char('q') => UiAction::Quit,
        KeyCode::Char(c @ ('[' | ']')) if state.demo => {
            crate::fixtures::change_scene(state, c == ']');
            UiAction::None
        }
        KeyCode::Esc if state.show_diagnostics => {
            state.show_diagnostics = false;
            UiAction::None
        }
        KeyCode::Esc if state.show_all_checks => {
            state.show_all_checks = false;
            state.ensure_valid_selection();
            UiAction::None
        }
        KeyCode::Esc if state.zoomed().is_some() => {
            state.zoomed_panel = None;
            UiAction::None
        }
        KeyCode::Esc if state.focused_panel().is_some() => {
            state.clear_panel();
            UiAction::None
        }
        KeyCode::Enter if key.kind == KeyEventKind::Press => {
            if let Some(tab) = state.focused_panel() {
                state.select_tab(tab);
            } else if matches!(
                state.active_tab,
                InspectorTab::Jobs | InspectorTab::Budget | InspectorTab::Gates
            ) {
                state.toggle_details();
            }
            UiAction::None
        }
        KeyCode::Esc => {
            state.back();
            UiAction::None
        }
        KeyCode::Tab | KeyCode::BackTab | KeyCode::Right | KeyCode::Left => {
            state.cycle_page(matches!(key.code, KeyCode::Tab | KeyCode::Right));
            UiAction::None
        }
        KeyCode::Char('J') => {
            state.select_tab(InspectorTab::Jobs);
            UiAction::None
        }
        KeyCode::Char('?') => {
            if state.active_tab == InspectorTab::Help {
                state.back();
            } else {
                state.select_tab(InspectorTab::Help);
            }
            UiAction::None
        }
        KeyCode::Char('a') if state.active_tab == InspectorTab::Gates => {
            state.show_diagnostics = false;
            state.show_all_checks = !state.show_all_checks;
            state.ensure_valid_selection();
            UiAction::None
        }
        KeyCode::Char('0') => {
            state.select_tab(InspectorTab::Overview);
            UiAction::None
        }
        KeyCode::Char('p') => {
            state.select_tab(InspectorTab::Preview);
            UiAction::None
        }
        KeyCode::Char('w') => {
            state.select_tab(InspectorTab::History);
            UiAction::None
        }
        KeyCode::Char('1') => {
            state.select_tab(InspectorTab::Budget);
            UiAction::None
        }
        KeyCode::Char('2') => {
            state.select_tab(InspectorTab::Gates);
            UiAction::None
        }
        KeyCode::Char('3') => {
            state.select_tab(InspectorTab::Bench);
            UiAction::None
        }
        KeyCode::Char('4') => {
            state.select_tab(InspectorTab::Doctor);
            UiAction::None
        }
        KeyCode::Char('5') => {
            state.select_tab(InspectorTab::Search);
            UiAction::None
        }
        KeyCode::Char('/') => {
            state.search_buffer.clear();
            state.search_input_active = true;
            state.select_tab(InspectorTab::Search);
            UiAction::None
        }
        KeyCode::Up | KeyCode::Down | KeyCode::Char('k' | 'j') => {
            let forward = matches!(key.code, KeyCode::Down | KeyCode::Char('j'));
            if state.on_dashboard() {
                state.cycle_panel(forward);
            } else {
                state.move_selection(if forward { 1 } else { -1 });
            }
            UiAction::None
        }
        KeyCode::Char('z') if state.on_dashboard() => {
            state.toggle_zoom();
            UiAction::None
        }
        KeyCode::Char('g') => {
            state.viz_style = state.viz_style.cycle();
            state.status_notice = Some(format!("Charts: {}", state.viz_style.label()));
            UiAction::None
        }
        KeyCode::Char('T') => {
            let next = state.theme_override.unwrap_or_default().next();
            state.theme_override = Some(next);
            state.status_notice = Some(format!("Theme: {}", next.label()));
            UiAction::None
        }
        KeyCode::Char('r') => {
            state.status_notice = Some("Refreshing snapshot…".to_string());
            UiAction::RefreshSnapshot
        }
        KeyCode::Char('d') => {
            state.select_tab(InspectorTab::Doctor);
            UiAction::RunDoctor
        }
        KeyCode::Char('i') if InspectorTab::PRIMARY.contains(&state.active_tab) => {
            state.toggle_details();
            UiAction::None
        }
        KeyCode::Char('K') => {
            if key.kind == KeyEventKind::Repeat {
                return UiAction::None;
            }
            if matches!(state.kill_flow, KillFlowState::RequestSent { .. }) {
                return UiAction::None;
            }
            let frozen = state.build_frozen_kill_target();
            if frozen.lease_ids.is_empty() || state.offline() {
                state.kill_flow = KillFlowState::Invalidated {
                    reason: "No current target".into(),
                };
            } else if frozen.lease_ids.len() > 2
                || (frozen.lease_ids.len() == 2 && frozen.lease_ids[0] == frozen.lease_ids[1])
            {
                state.kill_flow = KillFlowState::Invalidated {
                    reason: "Check the list of jobs.".into(),
                };
            } else if frozen.lease_ids.iter().any(|id| {
                id.is_empty()
                    || id.len() > 32
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            }) {
                state.kill_flow = KillFlowState::Invalidated {
                    reason: "Cannot display the complete lease ID".into(),
                };
            } else {
                state.kill_flow = KillFlowState::ConfirmTarget(frozen);
            }
            UiAction::None
        }
        _ => UiAction::None,
    }
}
