//! Deterministic Ratatui visual verification suite (Astra 6.3 Section 3):
//! - 11 canonical fixtures × 3 terminal sizes (80x24, 120x36, 160x48) × 3 theme profiles (dark, light, mono)
//!   = 99 integrated TestBackend visual matrix checks.
//! - Asserts cell coordinates, symbols, fg/bg colors, modifiers (ZERO `DIM`), sanitization of
//!   untrusted ANSI/BiDi strings, emergency accent suppression, and state-transition safety.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use ultra_tui::fixtures::{
    all_eleven_fixtures, fixture_both_lanes_active, fixture_kill_confirmation,
    fixture_long_search_mixed_width, fixture_shutdown_awaiting_provider,
};
use ultra_tui::{AppState, KillFlowState, Theme, ThemeProfile, UiAction, draw, handle_key_event};

fn render_buf(state: &AppState, width: u16, height: u16, theme: &Theme) -> Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend)
        .unwrap_or_else(|e| panic!("Cannot open {width}x{height} terminal: {e}"));
    terminal
        .draw(|f| draw(f, state, theme))
        .unwrap_or_else(|e| panic!("Cannot draw {width}x{height} terminal: {e}"));
    terminal.backend().buffer().clone()
}

fn buffer_text(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn assert_tufte_cell_invariants(
    fixture_name: &str,
    buf: &Buffer,
    profile: ThemeProfile,
    emergency: bool,
) {
    let mut non_space_cells = 0usize;
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let cell = &buf[(x, y)];
            // 1. Never depend on DIM anywhere in the TUI (Astra 6.3 rule).
            assert!(
                !cell.modifier.contains(Modifier::DIM),
                "{fixture_name} ({:?} {}x{}): cell ({x},{y}) used forbidden Modifier::DIM",
                profile,
                buf.area.width,
                buf.area.height
            );
            // 2. Never emit raw escape or BiDi override codepoints into terminal cells.
            for ch in cell.symbol().chars() {
                assert_ne!(
                    ch, '\x1b',
                    "{fixture_name}: unescaped ESC reached terminal cell ({x},{y})"
                );
                assert!(
                    !matches!(ch as u32, 0x202A..=0x202E | 0x2066..=0x2069),
                    "{fixture_name}: BiDi override U+{:04X} reached cell ({x},{y})",
                    ch as u32
                );
            }
            // 3. In Mono profile, never emit indexed/RGB colors (pure Color::Reset only).
            if profile == ThemeProfile::Mono {
                assert_eq!(
                    cell.fg,
                    Color::Reset,
                    "{fixture_name}: Mono profile emitted non-Reset fg {:?} at ({x},{y})",
                    cell.fg
                );
                assert_eq!(
                    cell.bg,
                    Color::Reset,
                    "{fixture_name}: Mono profile emitted non-Reset bg {:?} at ({x},{y})",
                    cell.bg
                );
            }
            // 4. During active emergencies, suppress the regular navigation accent.
            if emergency {
                assert!(
                    !matches!(cell.fg, Color::Indexed(72 | 23 | 111 | 25)),
                    "{fixture_name}: normal accent leaked during emergency at ({x},{y})"
                );
                // The same rule for the RGB palettes: the accent is neither ink nor fill.
                if profile != ThemeProfile::Mono {
                    let accent = Theme::new(profile, false).palette.accent;
                    assert!(
                        cell.fg != accent && cell.bg != accent,
                        "{fixture_name} ({profile:?}): RGB accent leaked during emergency at ({x},{y})"
                    );
                }
            }
            if cell.symbol().trim() != "" {
                non_space_cells += 1;
            }
        }
    }
    assert!(
        non_space_cells > 20,
        "{fixture_name} ({}x{}): frame appeared empty ({non_space_cells} cells)",
        buf.area.width,
        buf.area.height
    );
}

fn assert_operational_state(name: &str, text: &str) {
    let columns: &[&str] = match &name[..2] {
        "01" => &[
            "No balance on record",
            "No Colab checks",
            "0 of 12 checks passed",
        ],
        "02" => &["Ready for", "710 CU left", "80 CU reserve"],
        "03" => &[
            "New jobs must wait",
            "10 minutes",
            "8 days ago",
            "11 of 12 checks passed",
        ],
        "04" => &[
            "Colab jobs",
            "G4 GPU",
            "v5e-1 TPU",
            "Max. CU/h",
            "CU set aside",
            "16.315",
            "4.502",
        ],
        "05" => &[
            "Stop the jobs",
            "network connections",
            "12.88 CU/h",
            "7.004 CU/h",
            "Status unknown",
        ],
        "06" => &["Ready for", "112 CU left", "40 CU reserve"],
        "07" => &[
            "G4 GPU",
            "Stop requested",
            "TPSExperiments",
            "DSpark D1-D8 judge",
            "12.88 compute units per hour",
            "K Stop all",
            "Before the next job",
        ],
        "08" => &["Get a new Colab balance", "Released", "final charges"],
        "09" => &[
            "OFFLINE",
            "Read only",
            "Job status unknown",
            "i Last record",
            "System",
        ],
        "10" => &[
            "Stop both",
            "l-gpu-01",
            "l-tpu-02",
            "Enter  Confirm stop",
            "Esc  Cancel",
        ],
        "11" => &["Exp 12", "Search", "Esc Back"],
        _ => unreachable!(),
    };
    for word in columns {
        assert!(text.contains(word), "{name}: missing {word}\n{text}");
    }
}

#[test]
fn visual_matrix_99_deterministic_fixtures() {
    let fixtures = all_eleven_fixtures();
    assert_eq!(fixtures.len(), 11);
    let sizes: [(u16, u16); 3] = [(80, 24), (120, 36), (160, 48)];
    let mut total_rendered = 0usize;

    for (name, state) in &fixtures {
        for &(w, h) in &sizes {
            for profile in ThemeProfile::ALL {
                let theme = Theme::new(profile, false);
                let buf = render_buf(state, w, h, &theme);
                assert_eq!(buf.area.width, w);
                assert_eq!(buf.area.height, h);
                assert_tufte_cell_invariants(name, &buf, profile, state.is_emergency_active());

                let txt = buffer_text(&buf);
                assert_operational_state(name, &txt);
                // Verify determinism: re-rendering identical state produces cell-for-cell identical Buffer
                let buf2 = render_buf(state, w, h, &theme);
                assert_eq!(
                    buf, buf2,
                    "{name} ({w}x{h} {:?}): non-deterministic render detected",
                    profile
                );
                total_rendered += 1;
            }
        }
    }
    assert_eq!(total_rendered, 99);
}

#[test]
fn compact_sub_80x24_retains_operational_state_and_kill_action() {
    let state = fixture_shutdown_awaiting_provider();
    let theme = Theme::new(ThemeProfile::Dark, false);
    let buf = render_buf(&state, 64, 16, &theme);
    let txt = buffer_text(&buf);
    assert!(txt.contains("Stop requested"));
    assert!(txt.contains("Wait for Colab"));
    assert!(txt.contains("i Details"));
    assert!(txt.contains("G4"));
    assert!(txt.contains("K Stop"));
}

#[test]
fn ascii_fallback_emits_zero_non_ascii_glyphs() {
    let state = fixture_shutdown_awaiting_provider();
    let theme = Theme::new(ThemeProfile::Dark, true);
    let buf = render_buf(&state, 120, 36, &theme);
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            assert!(
                buf[(x, y)].symbol().is_ascii(),
                "ASCII fallback emitted non-ASCII '{}' at ({x},{y})",
                buf[(x, y)].symbol()
            );
        }
    }
}

#[test]
fn hostile_ansi_and_bidi_search_results_are_sanitized_in_buffer() {
    let state = fixture_long_search_mixed_width();
    let theme = Theme::new(ThemeProfile::Dark, false);
    let buf = render_buf(&state, 120, 36, &theme);
    let txt = buffer_text(&buf);
    assert!(txt.contains("Exp 12"));
    assert!(!txt.contains("\x1b[31m"));
    assert!(!txt.contains('\u{202E}'));
}

#[test]
fn kill_switch_state_machine_resists_repeat_paste_and_target_drift() {
    let mut state = fixture_both_lanes_active();

    // 1. Key-repeat `K` MUST NOT open confirmation modal.
    let rep_k = KeyEvent {
        code: KeyCode::Char('K'),
        modifiers: KeyModifiers::SHIFT,
        kind: KeyEventKind::Repeat,
        state: crossterm::event::KeyEventState::NONE,
    };
    assert_eq!(handle_key_event(&mut state, rep_k), UiAction::None);
    assert_eq!(state.kill_flow, KillFlowState::Normal);

    // 2. Deliberate `K` opens confirmation modal with frozen target.
    let press_k = KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT);
    assert_eq!(handle_key_event(&mut state, press_k), UiAction::None);
    assert!(matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)));

    // 3. Repeated `K` while modal open MUST NOT confirm shutdown.
    assert_eq!(handle_key_event(&mut state, press_k), UiAction::None);
    assert!(matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)));

    // 4. Target drift while modal open MUST invalidate confirmation automatically!
    let mut changed = state.snapshot.clone();
    changed.active_leases.pop();
    state.apply_snapshot(changed);
    assert!(matches!(state.kill_flow, KillFlowState::Invalidated { .. }));

    // 5. Pressing `Esc` dismisses invalidation banner cleanly.
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(handle_key_event(&mut state, esc), UiAction::None);
    assert_eq!(state.kill_flow, KillFlowState::Normal);

    // 6. Typing `K` inside search mode MUST NOT trigger kill switch.
    let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
    handle_key_event(&mut state, slash);
    assert!(state.search_input_active);
    handle_key_event(&mut state, press_k);
    assert_eq!(state.kill_flow, KillFlowState::Normal);
    assert_eq!(state.search_buffer, "K");

    // 7. Real `K` -> `Enter` dispatches exact frozen targets.
    let mut st2 = fixture_kill_confirmation();
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let act = handle_key_event(&mut st2, enter);
    assert!(
        matches!(act, UiAction::DispatchEmergencyStop { lease_ids, .. } if lease_ids.len() == 2)
    );
    assert!(matches!(
        st2.kill_flow,
        KillFlowState::RequestSent { target_count: 2 }
    ));
}

#[test]
fn no_stale_allow_and_no_empty_stop() {
    let mut s = ultra_tui::fixtures::fixture_all_gates_current();
    s.snapshot.ledger_age_s = 901;
    let theme = Theme::new(ThemeProfile::Dark, false);
    let text = buffer_text(&render_buf(&s, 80, 24, &theme));
    assert!(text.contains("Get a new Colab balance") && !text.contains("Ready for"));
    handle_key_event(
        &mut s,
        KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT),
    );
    assert_eq!(
        handle_key_event(&mut s, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        UiAction::None
    );
}

#[test]
fn confirmation_shows_exact_ids_and_both_controls_even_in_compact_mode() {
    for (w, h) in [(64, 12), (64, 16), (80, 24), (120, 36)] {
        let state = fixture_kill_confirmation();
        let buf = render_buf(&state, w, h, &Theme::new(ThemeProfile::Mono, true));
        let txt = buffer_text(&buf);
        for token in ["l-gpu-01", "l-tpu-02", "Enter", "Esc"] {
            assert!(txt.contains(token), "{w}x{h} missing {token}\n{txt}");
        }
        assert_eq!(
            txt.matches("Confirm stop").count(),
            1,
            "{w}x{h} duplicated confirmation controls\n{txt}"
        );
    }
}

fn press(state: &mut AppState, key: KeyCode) -> UiAction {
    handle_key_event(state, KeyEvent::new(key, KeyModifiers::NONE))
}

#[test]
fn every_case_in_six_sizes_three_themes_and_both_glyph_sets() {
    for (name, mut state) in all_eleven_fixtures() {
        state.demo = true;
        for (w, h) in [
            (64, 12),
            (110, 15),
            (64, 16),
            (80, 24),
            (120, 36),
            (160, 48),
        ] {
            for profile in ThemeProfile::ALL {
                for ascii in [false, true] {
                    let buf = render_buf(&state, w, h, &Theme::new(profile, ascii));
                    assert_tufte_cell_invariants(name, &buf, profile, state.is_emergency_active());
                    let txt = buffer_text(&buf);
                    let lines: Vec<_> = txt.lines().collect();
                    let palette: std::collections::BTreeSet<_> = buf
                        .content
                        .iter()
                        .filter_map(|c| match c.fg {
                            Color::Indexed(i) if !matches!(i, 240 | 249 | 250) => Some(i),
                            _ => None,
                        })
                        .collect();
                    assert!(palette.len() <= 1);
                    assert!(!ascii || txt.is_ascii(), "{name} {w}");
                    assert!(lines[0].contains("DEMO"));
                    assert!(
                        lines
                            .iter()
                            .take(5)
                            .any(|l| l.contains("▸") || l.contains('>'))
                    );
                    assert!(
                        lines[0..4]
                            .iter()
                            .all(|l| !l.contains('…') && !l.contains("...")),
                        "{name} {w}"
                    );
                    assert_operational_state(name, &txt);
                    if name.starts_with("10") {
                        assert!(txt.contains("Confirm stop") && !txt.contains("j/k Select"));
                        assert!(!txt.contains("q Quit"));
                    } else {
                        assert!(txt.contains("r Refresh") && txt.contains("q Quit"));
                        let stoppable = state
                            .snapshot
                            .active_leases
                            .iter()
                            .any(|l| l.state.potentially_burning());
                        assert_eq!(txt.contains("K Stop all"), stoppable);
                        assert!(lines[0].contains("Tab Next"));
                    }
                    assert!(txt.matches("PASS").count() <= 1, "{name} {w}");
                    let expected = match &name[..2] {
                        "01" => "No balance",
                        "02" | "06" => "Ready for",
                        "04" => "Colab jobs",
                        "11" => "Search",
                        "03" => "New jobs must wait",
                        "05" => "network connections",
                        "07" => "Wait for Colab",
                        "08" => "Get a new Colab balance",
                        "09" => "Reconnect",
                        "10" => "Stop both Colab jobs?",
                        _ => unreachable!(),
                    };
                    assert!(
                        lines[..3].iter().any(|l| l.contains(expected)),
                        "{name} {w} {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn one_cell_change_and_stable_selection() {
    let mut s = fixture_both_lanes_active();
    let theme = Theme::new(ThemeProfile::Dark, false);
    let mut next = s.snapshot.clone();
    press(&mut s, KeyCode::Char('1'));
    press(&mut s, KeyCode::Char('i'));
    next.allowances.gcp_hourly_uusd.0 += 10_000;
    let before = render_buf(&s, 120, 36, &theme);
    s.apply_snapshot(next);
    let after = render_buf(&s, 120, 36, &theme);
    let changed: Vec<_> = before
        .content
        .iter()
        .zip(&after.content)
        .filter(|(a, b)| a != b)
        .collect();
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0.symbol(), "2");
    assert_eq!(changed[0].1.symbol(), "3");
    press(&mut s, KeyCode::Char('J'));
    let after = render_buf(&s, 120, 36, &theme);
    let text = buffer_text(&after);
    let end = |line: &str, value: &str| {
        let (prefix, _) = line
            .split_once(value)
            .unwrap_or_else(|| panic!("Missing {value} in {line}"));
        unicode_width::UnicodeWidthStr::width(prefix) + value.len()
    };
    let row = |rate: &str| {
        text.lines()
            .find(|l| l.contains(rate))
            .unwrap_or_else(|| panic!("Missing job rate {rate} in {text}"))
    };
    let gpu = row("12.88");
    let tpu = row("3.554");
    assert_eq!(end(gpu, "12.880"), end(tpu, "3.554"));
    assert_eq!(end(gpu, "16.315"), end(tpu, "4.502"));
    let job = s.selected_id.clone();
    let mut updated = s.snapshot.clone();
    updated.active_leases.reverse();
    s.apply_snapshot(updated);
    assert_eq!(s.selected_id, job);
    press(&mut s, KeyCode::Char('1'));
    let id = s.selected_id.clone();
    let mut next = s.snapshot.clone();
    next.owners.reverse();
    s.apply_snapshot(next);
    assert_eq!(s.selected_id, id);
    assert!(buffer_text(&render_buf(&s, 64, 16, &theme)).contains("TPSExperiments"));
}

#[test]
fn title_search_and_escape_restore_the_owner_and_selection() {
    let mut state = ultra_tui::fixtures::fixture_one_failed_gate();
    press(&mut state, KeyCode::Char('2'));
    assert_eq!(state.selected_id.as_deref(), Some("G11"));
    press(&mut state, KeyCode::Char('1'));
    press(&mut state, KeyCode::Char('j'));
    let selected = state.selected_id.clone();
    let t = Theme::new(ThemeProfile::Dark, false);
    let text = buffer_text(&render_buf(&state, 80, 24, &t));
    assert!(text.contains("320 CU") && text.contains("GCP") && text.contains("$0.00"));
    for ch in "/nVFp4".chars() {
        press(&mut state, KeyCode::Char(ch));
    }
    press(&mut state, KeyCode::Enter);
    assert_eq!(state.selected_id.as_deref(), Some("bench:r-exp12"));
    assert_eq!(state.results().len(), 1);
    assert!(buffer_text(&render_buf(&state, 64, 16, &t)).contains("Exp 12"));
    press(&mut state, KeyCode::Esc);
    assert_eq!(state.selected_id, selected);
    assert_eq!(state.active_tab, ultra_tui::InspectorTab::Budget);
}

#[test]
fn preview_compares_rates_and_cannot_submit() {
    let mut state = fixture_both_lanes_active();
    let original = state.snapshot.clone();
    assert_eq!(press(&mut state, KeyCode::Char('p')), UiAction::None);
    assert_eq!(press(&mut state, KeyCode::Enter), UiAction::None);
    for (w, h) in [(64, 16), (80, 24), (108, 30), (120, 36), (160, 48)] {
        let text = buffer_text(&render_buf(
            &state,
            w,
            h,
            &Theme::new(ThemeProfile::Mono, false),
        ));
        for word in [
            "GPU rate preview",
            "18.711",
            "0.711 over",
            "Over limit",
            "16.434",
            "1.566 free",
            "Fits rate",
            "L4",
            "Current",
        ] {
            assert!(text.contains(word), "{w} missing {word}");
        }
    }
    assert_eq!(state.snapshot, original);
}

#[test]
fn resize_at_breakpoints_preserves_critical_text() {
    for w in [64, 79, 80, 107, 108, 147, 148, 160] {
        for h in [16, 23, 24, 29, 30, 36, 48] {
            let mut st = fixture_shutdown_awaiting_provider();
            let theme = Theme::new(ThemeProfile::Light, false);
            let txt = buffer_text(&render_buf(&st, w, h, &theme));
            for token in [
                "Wait for Colab",
                "until Colab releases",
                "TPSExperiments",
                "Stop requested",
                "12.88 compute units per hour",
                "K Stop",
            ] {
                assert!(txt.contains(token), "{w}x{h} {token}");
            }
            press(&mut st, KeyCode::Char('K'));
            let txt = buffer_text(&render_buf(&st, w, h, &theme));
            assert!(txt.contains("l-gpu-812") && txt.contains("Esc  Cancel"));
        }
    }
}

#[test]
fn interruption_restores_prior_status_from_audit_after_restart() {
    let mut s = fixture_shutdown_awaiting_provider().snapshot;
    s.reconciliation_pending = true;
    s.active_leases[0].state = ultra_domain::LeaseState::Unknown;
    s.recent_events.insert(
        0,
        ultra_contract::AuditEventView {
            event_id: 813,
            wall_s: 1_797_000_000,
            severity: "INFO".into(),
            summary: "Before interruption: GPU STOP_REQUESTED | 12880 mCU/h".into(),
        },
    );
    let mut st = AppState::new(s);
    press(&mut st, KeyCode::Char('w'));
    for (w, h) in [(64, 16), (80, 24), (120, 36), (160, 48)] {
        let txt = buffer_text(&render_buf(
            &st,
            w,
            h,
            &Theme::new(ThemeProfile::Mono, false),
        ));
        for word in [
            "GPU STOP_REQUESTED",
            "Job status unknown",
            "14:40:00 UTC",
            "12880 mCU/h",
            "Check the job status in Colab",
        ] {
            assert!(txt.contains(word), "{w} {word}");
        }
    }
}

#[test]
fn release_needs_confirmation_and_stale_snapshots_cannot_allow() {
    let mut state = ultra_tui::fixtures::fixture_settlement_awaiting_balance();
    let theme = Theme::new(ThemeProfile::Dark, false);
    state.snapshot.active_leases[0].release_confirmed_wall_s = None;
    let text = buffer_text(&render_buf(&state, 120, 36, &theme));
    assert!(text.contains("No release time") && text.contains("Status unknown"));
    assert!(!text.contains("✓") && !text.contains("Released"));
    let mut state = fixture_both_lanes_active();
    state.disconnected = true;
    let text = buffer_text(&render_buf(&state, 120, 36, &theme));
    assert!(text.contains("Reconnect") && !text.contains("ALLOW"));
}

#[test]
fn repeat_enter_cannot_stop_confirmed_targets() {
    let mut state = fixture_kill_confirmation();
    let mut event = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    event.kind = KeyEventKind::Repeat;
    assert_eq!(handle_key_event(&mut state, event), UiAction::None);
    assert!(matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)));
}

fn overview_text(state: &AppState, w: u16, h: u16) -> String {
    buffer_text(&render_buf(
        state,
        w,
        h,
        &Theme::new(ThemeProfile::Dark, false),
    ))
}

#[test]
fn dashboard_groups_usage_and_keeps_raw_details_one_key_away() {
    for (w, h) in [(64, 16), (80, 24), (120, 36), (160, 48)] {
        for (mut state, words, more) in [
            (
                ultra_tui::fixtures::fixture_one_failed_gate(),
                &[
                    "New jobs must wait",
                    "11 of 12 checks passed",
                    "10 minutes",
                    "8 days ago",
                ][..],
                &["710 CU", "80 CU", "630 CU", "before other deductions"][..],
            ),
            (
                fixture_shutdown_awaiting_provider(),
                &[
                    "Stop requested",
                    "G4",
                    "GPU",
                    "TPSExperiments",
                    "DSpark D1-D8 judge",
                    "15 s ago",
                    "12.88 compute units per hour",
                    "releases",
                    "K Stop",
                ][..],
                &["l-gpu-812", "32.2 CU", "80 CU", "job"][..],
            ),
            (
                ultra_tui::fixtures::fixture_stale_disconnected(),
                &[
                    "OFFLINE",
                    "Read only",
                    "Reconnect",
                    "70 min",
                    "Job status unknown",
                ][..],
                &["710 CU", "12 of 12", "70 min", "Last record"][..],
            ),
        ] {
            let text = overview_text(&state, w, h);
            for word in words {
                assert!(text.contains(word), "{w}x{h} {word}\n{text}");
            }
            if !state.offline() {
                for row in ["Cloud", "Video", "Music", "Before the next job"] {
                    assert!(text.contains(row), "{row}\n{text}");
                }
            } else {
                assert!(!text.contains("Recent activity"));
            }
            for hidden in [
                "Monthly limits",
                "ADMISSION",
                "mCU",
                "G11",
                "lease ID",
                "ACTIVE LEASES",
                "Recent events",
                "Idle",
                "PASS",
            ] {
                assert!(!text.contains(hidden), "{hidden}\n{text}");
            }
            assert_eq!(press(&mut state, KeyCode::Char('i')), UiAction::None);
            let details = overview_text(&state, w, h);
            for word in more {
                assert!(details.contains(word), "{w}x{h} {word}\n{details}");
            }
            press(&mut state, KeyCode::Esc);
            assert_eq!(text, overview_text(&state, w, h));
        }
    }
}

#[test]
fn disconnection_hides_cached_lanes_and_keeps_checks_read_only() {
    let mut st = fixture_both_lanes_active();
    let original = st.snapshot.clone();
    st.disconnected = true;
    for key in ['0', 'i', '2', 'a', 'J', '1', 'w', 'p', '0'] {
        press(&mut st, KeyCode::Char(key));
        let text = overview_text(&st, 64, 16);
        for word in ["OFFLINE", "Read only", "Job status unknown"] {
            assert!(text.contains(word), "{key} {word}\n{text}");
        }
        for hidden in [
            "K Stop",
            "ALLOW",
            "ACTIVE LEASES",
            "GPU   Idle",
            "TPU   Idle",
            "16.434 /",
            "Pallas telemetry",
            "Enter  Confirm",
        ] {
            assert!(!text.contains(hidden), "{key} {hidden}\n{text}");
        }
        assert!(
            !text
                .lines()
                .any(|line| line.split_whitespace().last() == Some("Idle"))
        );
        if key == '2' {
            assert!(text.contains("Last record") && text.contains("12 of 12 checks passed"));
        }
        if key == 'a' {
            assert!(text.contains("Device release time") && text.contains("Passed"));
        }
    }
    press(&mut st, KeyCode::Char('K'));
    assert_eq!(press(&mut st, KeyCode::Enter), UiAction::None);
    press(&mut st, KeyCode::Esc);
    st.apply_snapshot(original);
    assert!(overview_text(&st, 64, 16).contains("K Stop"));
}

#[test]
fn details_follow_actual_reserves_and_stop_targets() {
    let mut st = ultra_tui::fixtures::fixture_one_failed_gate();
    st.snapshot.allowances.colab_floor_mcu.0 = 40_000;
    st.snapshot.allowances.colab_available_mcu.0 = 97_321;
    st.snapshot.gates[10].age_label = "3h".into();
    press(&mut st, KeyCode::Char('i'));
    let text = overview_text(&st, 64, 16);
    for word in ["40 CU", "97.321 CU", "57.321 CU", "3 hours ago"] {
        assert!(text.contains(word), "{word}\n{text}");
    }
    let mut st = fixture_shutdown_awaiting_provider();
    let job = &mut st.snapshot.active_leases[0];
    job.lease_id = "other-42".into();
    job.owner_id = "OtherOwner".into();
    job.job_label = "\x1b[32mFresh task\u{202e}".into();
    job.rate_max_mcu_h.0 = 15_157;
    job.reserved_mcu.0 = 1_203;
    press(&mut st, KeyCode::Char('i'));
    let text = overview_text(&st, 64, 16);
    for word in [
        "other-42",
        "OtherOwner",
        "Fresh task",
        "15.157 CU/h",
        "1.203 CU",
    ] {
        assert!(text.contains(word), "{word}\n{text}");
    }
    assert!(!text.contains("15 s ago") && !text.contains('\x1b') && !text.contains('\u{202e}'));
}

#[test]
fn a_stop_on_one_lane_does_not_hide_the_other_lane() {
    let mut state = fixture_both_lanes_active();
    press(&mut state, KeyCode::Char('0'));
    state.snapshot.active_leases[0].state = ultra_domain::LeaseState::StopRequested;
    for (w, h) in [(64, 16), (80, 24), (120, 36)] {
        let text = overview_text(&state, w, h);
        for word in [
            "TPSExperiments",
            "DSpark D1-D8 judge",
            "G4",
            "TPU",
            "Active",
            "3.554",
            "K Stop",
        ] {
            assert!(text.contains(word), "{w}: {word}\n{text}");
        }
    }
    state.snapshot.active_leases[1].state = ultra_domain::LeaseState::StopRequested;
    press(&mut state, KeyCode::Char('i'));
    let text = overview_text(&state, 64, 16);
    for word in [
        "l-gpu-01",
        "l-tpu-02",
        "12.88 CU/h",
        "3.554 CU/h",
        "Pallas telemetry",
        "Esc Back",
        "K Stop",
    ] {
        assert!(text.contains(word), "{word}\n{text}");
    }
}

#[test]
fn explicit_read_only_session_never_suggests_a_live_refresh_or_stop() {
    let mut state = fixture_both_lanes_active();
    press(&mut state, KeyCode::Char('0'));
    state.offline_ro = true;
    let text = overview_text(&state, 64, 16);
    assert!(text.contains("without --offline-ro") && !text.contains("K Stop"));
    press(&mut state, KeyCode::Char('K'));
    assert_eq!(press(&mut state, KeyCode::Enter), UiAction::None);
    assert!(matches!(state.kill_flow, KillFlowState::Invalidated { .. }));
}

#[test]
fn socket_and_recovery_warnings_take_priority_over_a_stop() {
    let mut state = fixture_shutdown_awaiting_provider();
    state.snapshot.colab_socket_evidence = ultra_contract::SocketEvidenceState::Violation;
    assert!(overview_text(&state, 64, 16).contains("Check Colab network connections"));
    state.snapshot.colab_socket_evidence = ultra_contract::SocketEvidenceState::Stale;
    state.snapshot.reconciliation_pending = true;
    assert!(overview_text(&state, 64, 16).contains("Check the job status in Colab"));
}

#[test]
fn ipad_system_explains_the_stop_and_the_next_check_separately() {
    let mut s = fixture_shutdown_awaiting_provider();
    s.demo = true;
    let original = s.snapshot.clone();
    for key in ['0', '2'] {
        press(&mut s, KeyCode::Char(key));
        let text = overview_text(&s, 108, 26);
        for term in [
            "Wait for Colab to confirm the stop.",
            "Measure Colab usage for 10 minutes.",
            "8 days ago",
            "11 of 12 checks passed",
        ] {
            assert!(text.contains(term), "{key} {term}\n{text}");
        }
        for raw in [
            "G11",
            "SIGTERM",
            "G1 ",
            "mCU",
            "HOLD",
            "11 / 12",
            "Admission",
            "Settle",
            "5,120 free",
            "Idle",
        ] {
            assert!(!text.contains(raw), "{key} {raw}\n{text}");
        }
    }
    press(&mut s, KeyCode::Char('i'));
    let audit = overview_text(&s, 108, 26);
    assert!(audit.contains("G11") && audit.contains("Audit #11"));
    assert!(audit.contains("Colab network   Stale") && audit.contains("Last network check"));
    press(&mut s, KeyCode::Esc);
    press(&mut s, KeyCode::Char('a'));
    let all = overview_text(&s, 108, 26);
    assert!(all.contains("Device release") && all.contains("Coding status"));
    press(&mut s, KeyCode::Up);
    assert!(overview_text(&s, 108, 26).contains("11 of 12 checks passed"));
    press(&mut s, KeyCode::Esc);
    assert_eq!(s.selected_id.as_deref(), Some("G11"));
    assert_eq!(s.snapshot, original);
}

#[test]
fn primary_pages_use_real_units_and_return_to_the_same_selection() {
    use ultra_tui::InspectorTab;
    let mut st = fixture_shutdown_awaiting_provider();
    let snap = st.snapshot.clone();
    for (key, tab) in [
        (KeyCode::Tab, InspectorTab::Jobs),
        (KeyCode::Right, InspectorTab::Budget),
        (KeyCode::Tab, InspectorTab::Gates),
        (KeyCode::Right, InspectorTab::Overview),
        (KeyCode::BackTab, InspectorTab::Gates),
        (KeyCode::Left, InspectorTab::Budget),
        (KeyCode::Char('J'), InspectorTab::Jobs),
    ] {
        assert_eq!(press(&mut st, key), UiAction::None);
        assert_eq!(st.active_tab, tab);
        for (w, h) in [
            (64, 12),
            (110, 15),
            (64, 16),
            (80, 24),
            (108, 26),
            (120, 36),
            (160, 48),
        ] {
            let text = overview_text(&st, w, h);
            assert!(text.contains("Wait for Colab") && text.contains("K Stop all"));
            assert!(!text.contains("mCU") && !text.contains("G11") && !text.contains("Idle"));
            let words: &[&str] = match tab {
                InspectorTab::Jobs => &[
                    "Max. CU/h",
                    "CU set aside",
                    "12.88",
                    "32.2",
                    "TPSExperiments",
                    "DSpark D1-D8 judge",
                ],
                InspectorTab::Budget => &[
                    "710 CU",
                    "80 CU",
                    "630 CU",
                    "12.88 / 18 CU/h",
                    "5.12 CU/h left",
                    "$12.40",
                    "$23.60",
                    "3,400",
                    "13,600",
                ],
                InspectorTab::Gates => &[
                    "11 of 12 checks passed",
                    "8 days ago",
                    "10 minutes",
                    "network connections",
                    "a All checks",
                ],
                InspectorTab::Overview => &[
                    "15 s ago",
                    "12.88 compute units per hour",
                    "Before the next job",
                ],
                _ => unreachable!(),
            };
            for word in words {
                assert!(text.contains(word), "{tab:?} {word}\n{text}");
            }
        }
    }
    press(&mut st, KeyCode::Char('i'));
    press(&mut st, KeyCode::Char('?'));
    assert!(overview_text(&st, 64, 16).contains("Shift-Tab"));
    press(&mut st, KeyCode::Esc);
    assert!(st.show_diagnostics);
    assert!(overview_text(&st, 64, 16).contains("l-gpu-812"));
    assert_eq!(snap, st.snapshot);
}

#[test]
fn system_follows_unresolved_checks_without_counting_the_cursor() {
    use ultra_contract::GateStatus;
    let mut st = ultra_tui::fixtures::fixture_empty_ledger();
    press(&mut st, KeyCode::Char('2'));
    let first = overview_text(&st, 64, 16);
    assert!(first.contains("Issue 1 of 12") && !first.contains("Process shutdown"));
    press(&mut st, KeyCode::Down);
    let second = overview_text(&st, 64, 16);
    assert!(second.contains("Process shutdown") && second.contains("0 of 12 checks passed"));
    let mut snap = st.snapshot.clone();
    snap.gates[0].status = GateStatus::Pass;
    st.apply_snapshot(snap);
    assert_eq!(st.selected_id.as_deref(), Some("G2"));
    assert!(overview_text(&st, 64, 16).contains("Issue 1 of 11"));
    press(&mut st, KeyCode::Char('a'));
    press(&mut st, KeyCode::Up);
    press(&mut st, KeyCode::Char('/'));
    press(&mut st, KeyCode::Esc);
    assert!(st.show_all_checks);
    assert_eq!(st.selected_id.as_deref(), Some("G1"));
    press(&mut st, KeyCode::Esc);
    assert_eq!(st.selected_id.as_deref(), Some("G2"));
    let mut snap = ultra_tui::fixtures::fixture_all_gates_current().snapshot;
    st.apply_snapshot(snap.clone());
    assert!(st.selected_id.is_none());
    assert!(overview_text(&st, 64, 16).contains("12 of 12 checks passed"));
    snap.gates[11].gate_id = "G1".into();
    st.apply_snapshot(snap);
    assert!(overview_text(&st, 64, 16).contains("Incomplete set"));
    press(&mut st, KeyCode::Char('0'));
    assert!(!overview_text(&st, 64, 16).contains("Ready for"));
}

#[test]
fn one_cent_spent_changes_only_the_two_related_amounts() {
    let mut st = fixture_both_lanes_active();
    press(&mut st, KeyCode::Char('1'));
    let before = overview_text(&st, 108, 26);
    st.snapshot.allowances.gcp_spent_uusd.0 += 10_000;
    let after = overview_text(&st, 108, 26);
    assert!(after.contains("$12.41") && after.contains("$23.59"));
    assert_eq!(
        before
            .replace("$12.40", "$12.41")
            .replace("$23.60", "$23.59"),
        after
    );
}

#[test]
fn confirmation_requires_a_complete_stable_list_of_jobs() {
    let mut st = fixture_kill_confirmation();
    let mut snap = st.snapshot.clone();
    snap.active_leases[0].job_label = "Other job".into();
    st.apply_snapshot(snap);
    assert!(matches!(st.kill_flow, KillFlowState::Invalidated { .. }));
    for duplicate in [true, false] {
        let mut st = fixture_both_lanes_active();
        let job = st.snapshot.active_leases[0].clone();
        if duplicate {
            st.snapshot.active_leases[1] = job;
        } else {
            st.snapshot.active_leases.push(job);
        }
        press(&mut st, KeyCode::Char('K'));
        assert_eq!(press(&mut st, KeyCode::Enter), UiAction::None);
        assert!(matches!(st.kill_flow, KillFlowState::Invalidated { .. }));
    }
}

#[test]
fn short_terminal_opens_demo_07_without_a_resize() {
    let mut state = fixture_shutdown_awaiting_provider();
    state.demo = true;
    for (w, h) in [(110, 15), (108, 14), (80, 13), (64, 12)] {
        let text = overview_text(&state, w, h);
        for term in [
            "Home",
            "Jobs",
            "Usage",
            "System",
            "DEMO",
            "Wait for Colab",
            "Charges can continue",
            "TPSExperiments",
            "12.88 compute units per hour",
            "10 minutes",
            "8 days ago",
            "11 of 12 checks passed",
            "i Details",
            "K Stop all",
            "q Quit",
        ] {
            assert!(text.contains(term), "{w}x{h}: missing {term}\n{text}");
        }
        assert!(!text.contains("Resize"));
        press(&mut state, KeyCode::Char('i'));
        let details = overview_text(&state, w, h);
        for term in ["32.2 CU", "l-gpu-812", "80 CU", "Esc Back"] {
            assert!(details.contains(term), "{w}x{h}: missing {term}\n{details}");
        }
        press(&mut state, KeyCode::Esc);
    }
}

#[test]
fn short_terminal_shows_both_full_ids_or_no_confirmation() {
    let mut state = fixture_both_lanes_active();
    let ids = ["a".repeat(32), "b".repeat(32)];
    for (job, id) in state.snapshot.active_leases.iter_mut().zip(&ids) {
        job.lease_id = id.clone();
    }
    press(&mut state, KeyCode::Char('K'));
    for (w, h) in [(64, 12), (80, 13), (110, 14), (110, 15)] {
        let text = overview_text(&state, w, h);
        for term in [
            &ids[0][..],
            &ids[1][..],
            "Charges can continue",
            "Enter  Confirm stop",
            "Esc  Cancel",
        ] {
            assert!(text.contains(term), "{w}x{h}: missing {term}\n{text}");
        }
    }
    for (w, h) in [(63, 15), (110, 11), (40, 8)] {
        let text = overview_text(&state, w, h);
        assert!(
            text.contains(&format!("{w} x {h}")) && text.contains("64 x 12"),
            "{text}"
        );
        assert!(!text.contains("Confirm stop"));
    }
}

#[test]
fn home_is_a_status_dashboard_in_a_short_wide_terminal() {
    let mut st = fixture_shutdown_awaiting_provider();
    st.demo = true;
    for (w, h) in [
        (88, 22),
        (90, 28),
        (110, 15),
        (108, 26),
        (120, 36),
        (160, 48),
    ] {
        let text = overview_text(&st, w, h);
        for label in [
            "Colab jobs",
            "Budget",
            "710 CU",
            "$12.40",
            "6,100",
            "15,400 / 29,000",
            "11 of 12 checks passed",
            "Recent activity",
            "GPU stop",
            "New jobs paused",
            "DEMO",
        ] {
            assert!(text.contains(label), "{label}\n{text}");
        }
        assert!(
            text.lines()
                .any(|l| l.contains("Colab jobs") && l.contains("Budget"))
        );
        assert!(
            text.lines()
                .any(|l| l.contains("checks passed") && l.contains("Recent activity"))
        );
    }
}

#[test]
fn new_ledger_never_reports_seed_values_as_account_observations() {
    let mut st = ultra_tui::fixtures::fixture_empty_ledger();
    for key in ['0', 'i', '1', 'i'] {
        press(&mut st, KeyCode::Char(key));
        let text = overview_text(&st, 110, 15);
        assert!(
            !text.contains("1000 CU")
                && !text.contains("1,000 CU")
                && !text.contains("920 CU above"),
            "{text}"
        );
        if !st.show_diagnostics {
            assert!(text.contains("No balance"), "{text}");
        }
    }
}

#[test]
fn initial_database_event_does_not_displace_mac_diagnostics() {
    let mut state = ultra_tui::fixtures::fixture_empty_ledger();
    state
        .snapshot
        .recent_events
        .push(ultra_contract::AuditEventView {
            event_id: 1,
            wall_s: state.snapshot.captured_wall_s,
            severity: "INFO".into(),
            summary: "Initialized cockpit.db".into(),
        });
    let network = state
        .snapshot
        .doctor
        .checks
        .iter_mut()
        .find(|c| c.check_id == "litellm-loopback")
        .unwrap_or_else(|| panic!("missing sample network check"));
    network.ok = false;
    let text = overview_text(&state, 110, 15);
    for label in [
        "LOCAL LEDGER",
        "No balance on record",
        "Mac checks",
        "LiteLLM",
        "Press 2",
    ] {
        assert!(text.contains(label), "{label}\n{text}");
    }
}

#[test]
fn scene_keys_only_change_demo_data_and_respect_modal_input() {
    let mut local = fixture_shutdown_awaiting_provider();
    let before = local.snapshot.clone();
    press(&mut local, KeyCode::Char(']'));
    assert_eq!(local.snapshot, before);
    let mut scene = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("missing sample 04"));
    for id in [7, 8, 3, 5, 6, 9, 1, 2, 4] {
        assert_eq!(press(&mut scene, KeyCode::Char(']')), UiAction::None);
        assert_eq!(scene.demo_scene, Some(id));
        assert!(scene.demo);
        assert!(matches!(scene.kill_flow, KillFlowState::Normal));
        for (w, h) in [(64, 12), (80, 24), (96, 12), (110, 15), (120, 36)] {
            let text = overview_text(&scene, w, h);
            assert!(
                text.contains("DEMO") && text.contains("q Quit"),
                "{id} {w}x{h}\n{text}"
            );
            if !scene.offline() {
                assert!(text.contains("Video") && text.contains("Music"), "{text}");
            }
        }
    }
    press(&mut scene, KeyCode::Char('K'));
    press(&mut scene, KeyCode::Char(']'));
    assert!(matches!(scene.kill_flow, KillFlowState::ConfirmTarget(_)));
    press(&mut scene, KeyCode::Esc);
    press(&mut scene, KeyCode::Char('/'));
    press(&mut scene, KeyCode::Char('['));
    assert_eq!(scene.search_buffer, "[");
    assert_eq!(scene.demo_scene, Some(4));
}

#[test]
fn jobs_align_labels_values_and_totals_in_the_same_columns() {
    let mut state = fixture_both_lanes_active();
    for (w, h) in [(64, 12), (80, 24), (88, 22), (110, 15), (120, 36)] {
        let text = overview_text(&state, w, h);
        let lines: Vec<_> = text.lines().collect();
        let row = |word: &str| {
            lines
                .iter()
                .position(|l| l.contains(word))
                .unwrap_or_else(|| panic!("Missing {word} in {w}x{h}\n{text}"))
        };
        let x = |y: usize, word: &str| {
            let (prefix, _) = lines[y]
                .split_once(word)
                .unwrap_or_else(|| panic!("Missing {word} on row {y} in {w}x{h}\n{text}"));
            unicode_width::UnicodeWidthStr::width(prefix)
        };
        let headers = row("Max. CU/h");
        let total = row("Total");
        let end_rate = x(headers, "Max. CU/h") + 9;
        let end_held = x(headers, "CU set aside") + 12;
        for (name, project, device, rate, held) in [
            (
                "DSpark D1-D8 judge",
                "TPSExperiments",
                "G4 GPU",
                "12.880",
                "16.315",
            ),
            (
                "Pallas telemetry",
                "abliteration-studio",
                "v5e-1 TPU",
                "3.554",
                "4.502",
            ),
        ] {
            let y = row(name);
            assert_eq!(x(y, name), x(headers, "Colab jobs"));
            assert_eq!(x(y, "Active"), x(headers, "Status"));
            assert_eq!(x(y, rate) + rate.len(), end_rate);
            assert_eq!(x(y, held) + held.len(), end_held);
            if w >= 80 {
                assert_eq!(x(y, device), x(headers, "Device"));
            } else {
                assert!(lines[y + 1].contains("Device") && lines[y + 1].contains(device));
            }
            if w >= 110 {
                assert_eq!(x(y, project), x(headers, "Project"));
            } else {
                assert!(lines[y + 1].contains("Project") && lines[y + 1].contains(project));
            }
        }
        assert_eq!(x(total, "16.434") + 6, end_rate);
        assert_eq!(x(total, "20.817") + 6, end_held);
        assert!(text.contains("1.566 CU/h below limit"));
        if h >= 15 {
            let local = row("j/k Select");
            let global = row("r Refresh");
            for (a, b) in [
                ("j/k Select", "r Refresh"),
                ("i Details", "K Stop all"),
                ("p GPU rates", "? Help"),
                ("Esc Back", "q Quit"),
            ] {
                assert_eq!(x(local, a), x(global, b));
            }
        }
        press(&mut state, KeyCode::Char('j'));
        press(&mut state, KeyCode::Char('i'));
        let expanded = overview_text(&state, w, h);
        assert!(
            expanded.contains("l-tpu-02") && expanded.contains("Time limit"),
            "{expanded}"
        );
        assert!(
            expanded
                .lines()
                .nth(row("Pallas telemetry"))
                .is_some_and(|l| l.contains("Pallas telemetry") && l.contains('▸')),
            "{expanded}"
        );
        press(&mut state, KeyCode::Esc);
        press(&mut state, KeyCode::Char('k'));
    }
}

#[test]
fn stop_age_stays_with_its_job_before_the_rate_limit() {
    let mut st = fixture_shutdown_awaiting_provider();
    press(&mut st, KeyCode::Char('J'));
    for w in [64, 77, 78, 80, 88, 102, 104, 110, 120] {
        let text = overview_text(&st, w, 15);
        let lines: Vec<_> = text.lines().collect();
        let row = |word: &str| {
            lines
                .iter()
                .position(|l| l.contains(word))
                .unwrap_or_else(|| panic!("missing {word} for {w}\n{text}"))
        };
        let stop = row("Stop requested");
        let age = row("15 s ago");
        assert!(stop < age && age < row("Hourly limit"), "{text}");
        if w >= 78 {
            assert_eq!(stop + 1, age);
            assert_eq!(
                lines[stop].find("Stop requested"),
                lines[age].find("15 s ago"),
                "{text}"
            );
        }
    }
}

#[test]
fn job_columns_hold_at_resize_boundaries_with_long_names_and_over_limit_rates() {
    let mut st = ultra_tui::fixtures::fixture_rate_limit_exceeded();
    press(&mut st, KeyCode::Char('J'));
    st.snapshot.active_leases[0].job_label = "長い題名".repeat(20);
    st.snapshot.active_leases[0].owner_id = "project".repeat(15);
    st.snapshot.active_leases[0].accelerator = ultra_domain::Accelerator::A100_80G;
    st.snapshot.active_leases[0].rate_max_mcu_h = ultra_domain::MilliCu(15_157);
    st.snapshot.combined_rate_mcu_h = ultra_domain::MilliCu(22_161);
    for w in [64, 77, 78, 79, 80, 81, 88, 101, 102, 103, 104, 105, 120] {
        for h in [12, 15, 24] {
            let text = overview_text(&st, w, h);
            for label in [
                "A100-80G GPU",
                "Status unknown",
                "15.157",
                "7.004",
                "22.161",
                "4.161 CU/h over limit",
                "K Stop all",
            ] {
                assert!(text.contains(label), "{w}x{h} {label}\n{text}");
            }
        }
    }
}

#[test]
fn switching_tabs_keeps_the_same_frame_and_global_keys() {
    for (width, height) in [
        (140, 28),
        (90, 28),
        (88, 22),
        (64, 12),
        (64, 16),
        (80, 24),
        (108, 26),
        (110, 15),
        (120, 36),
        (160, 48),
    ] {
        for sample in ["04", "07"] {
            let mut state =
                ultra_tui::fixtures::demo(sample).unwrap_or_else(|| panic!("sample {sample}"));
            let mut reference = None;
            for tab in ultra_tui::InspectorTab::PRIMARY {
                state.select_tab(tab);
                for details in [false, true] {
                    state.show_diagnostics = details;
                    let text = overview_text(&state, width, height);
                    let mut lines = text.lines();
                    let header = lines.next().unwrap_or_default();
                    let (row, commands) = text
                        .lines()
                        .enumerate()
                        .find(|(_, line)| line.contains("q Quit"))
                        .unwrap_or_else(|| {
                            panic!("No quit control on {tab:?} at {width}x{height}\n{text}")
                        });
                    let keys = ["r Refresh", "K Stop all", "? Help", "q Quit"]
                        .map(|key| commands.find(key));
                    assert!(keys.iter().all(Option::is_some), "{text}");
                    let frame = (header.to_owned(), row, keys);
                    assert_eq!(
                        reference.get_or_insert_with(|| frame.clone()),
                        &frame,
                        "{width}x{height} {tab:?} details={details}"
                    );
                    if height >= 14 {
                        let right = unicode_width::UnicodeWidthStr::width(header.trim_end());
                        assert!(
                            text.lines().all(|line| {
                                unicode_width::UnicodeWidthStr::width(line.trim_end()) <= right
                            }),
                            "{text}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn the_budget_and_system_summary_use_the_same_right_edge_as_home() {
    let mut st = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("sample 04"));
    for (w, h) in [
        (88, 22),
        (90, 28),
        (108, 26),
        (120, 36),
        (140, 28),
        (160, 48),
    ] {
        for (key, label) in [
            ('0', "Recorded / limit"),
            ('J', "CU set aside"),
            ('1', "Left"),
            ('2', "12 of 12 checks passed"),
        ] {
            press(&mut st, KeyCode::Char(key));
            let text = overview_text(&st, w, h);
            let edge =
                unicode_width::UnicodeWidthStr::width(text.lines().next().unwrap_or_default().trim_end());
            let line = text
                .lines()
                .find(|l| l.contains(label) && (l.trim_end().ends_with('╮') || l.trim_end().ends_with('│')))
                .unwrap_or_else(|| panic!("Missing framed {label} at {w}x{h}\n{text}"));
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(line.trim_end()),
                edge,
                "{w}x{h} {key}\n{text}"
            );
        }
    }
}

#[test]
fn home_panel_navigation_opens_the_actual_page_and_returns_to_the_same_panel() {
    use ultra_tui::InspectorTab::{Budget, Doctor, Gates, History, Jobs, Overview};
    for (scene, fourth) in [("04", History), ("01", Doctor)] {
        let mut st = ultra_tui::fixtures::demo(scene)
            .unwrap_or_else(|| panic!("missing demo or navigation"));
        let original = st.snapshot.clone();
        let initial = overview_text(&st, 88, 22);
        for page in [Jobs, Budget, Gates, fourth, Jobs] {
            assert_eq!(press(&mut st, KeyCode::Down), UiAction::None);
            assert_eq!(st.active_tab, Overview);
            for (w, h) in [(64, 12), (88, 22), (120, 36)] {
                let text = overview_text(&st, w, h);
                assert!(text.contains(&format!("Enter {}", page.label())), "{text}");
            }
            let focused = overview_text(&st, 88, 22);
            assert_eq!(press(&mut st, KeyCode::Enter), UiAction::None);
            assert_eq!(st.active_tab, page);
            press(&mut st, KeyCode::Esc);
            assert_eq!(overview_text(&st, 88, 22), focused);
        }
        press(&mut st, KeyCode::Char('k'));
        press(&mut st, KeyCode::Enter);
        assert_eq!(st.active_tab, fourth);
        press(&mut st, KeyCode::Esc);
        press(&mut st, KeyCode::Esc);
        assert_eq!(overview_text(&st, 88, 22), initial);
        assert_eq!(st.snapshot, original);
    }
}

#[test]
fn home_never_opens_a_replacement_panel_after_a_refresh_or_disconnect() {
    use ultra_tui::InspectorTab::Overview;
    let mut st =
        ultra_tui::fixtures::demo("01").unwrap_or_else(|| panic!("missing demo or navigation"));
    press(&mut st, KeyCode::Up);
    assert!(overview_text(&st, 88, 22).contains("Enter Doctor"));
    st.apply_snapshot(fixture_both_lanes_active().snapshot);
    press(&mut st, KeyCode::Enter);
    assert_eq!(st.active_tab, Overview);
    press(&mut st, KeyCode::Char('j'));
    assert!(overview_text(&st, 88, 22).contains("Enter Jobs"));
    st.disconnected = true;
    assert!(!overview_text(&st, 88, 22).contains("Enter Jobs"));
    press(&mut st, KeyCode::Enter);
    assert_eq!(st.active_tab, Overview);
}

#[test]
fn the_active_tab_and_selected_job_have_unambiguous_focus() {
    let mut st =
        ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("missing demo or navigation"));
    for profile in ThemeProfile::ALL {
        let theme = Theme::new(profile, false);
        for tab in ultra_tui::InspectorTab::PRIMARY {
            st.select_tab(tab);
            let buf = render_buf(&st, 88, 22, &theme);
            let text = buffer_text(&buf);
            let nav = text
                .lines()
                .next()
                .unwrap_or_else(|| panic!("missing demo or navigation"));
            for page in ultra_tui::InspectorTab::PRIMARY {
                let x = nav
                    .find(page.label())
                    .unwrap_or_else(|| panic!("missing {page:?}")) as u16;
                assert_eq!(
                    buf[(x, 0)].modifier.contains(Modifier::REVERSED),
                    page == tab
                );
            }
        }
    }
    st.select_tab(ultra_tui::InspectorTab::Jobs);
    for selection in ["DSpark", "Pallas"] {
        let buf = render_buf(&st, 88, 22, &Theme::new(ThemeProfile::Dark, false));
        let text = buffer_text(&buf);
        let y = text
            .lines()
            .position(|l| l.contains(selection))
            .unwrap_or_else(|| panic!("missing {selection}")) as u16;
        assert_ne!(buf[(4, y)].bg, Color::Reset);
        // Selected row highlight spans the padded interior of the rounded Jobs panel.
        for x in 4..84 {
            assert_eq!(buf[(x, y)].bg, buf[(4, y)].bg);
        }
        press(&mut st, KeyCode::Down);
    }
}

#[test]
fn usage_scrolls_to_the_selected_project_and_returns_from_details() {
    let mut st = fixture_both_lanes_active();
    press(&mut st, KeyCode::Char('1'));
    let top = overview_text(&st, 88, 22);
    assert!(top.contains("TPSExperiments") && top.contains("abliteration-studio"));
    let count = st.snapshot.owners.len();
    for i in 0..count {
        let title = &st.snapshot.owners[i].owner_id;
        let list = overview_text(&st, 88, 22);
        assert!(list.contains(&format!("▸  {title}")), "{title}\n{list}");
        assert_eq!(press(&mut st, KeyCode::Enter), UiAction::None);
        assert!(overview_text(&st, 88, 22).contains("Use and limits"));
        press(&mut st, KeyCode::Esc);
        assert_eq!(overview_text(&st, 88, 22), list);
        press(&mut st, KeyCode::Down);
    }
}

#[test]
fn system_shows_recorded_data_and_drops_service_readings_on_disconnect() {
    let mut st = fixture_shutdown_awaiting_provider();
    press(&mut st, KeyCode::Char('2'));
    let text = overview_text(&st, 88, 22);
    for fact in [
        "11 of 12 checks passed",
        "10 minutes",
        "8 days ago",
        "Local service",
        "Credential folders",
        "Local tools",
        "1.4 ms",
    ] {
        assert!(text.contains(fact), "{fact}\n{text}");
    }
    st.disconnected = true;
    let offline = overview_text(&st, 88, 22);
    for fact in [
        "Local service",
        "Credential folders",
        "1.4 ms",
        "710 CU left",
    ] {
        assert!(!offline.contains(fact), "{fact}\n{offline}");
    }
}

#[test]
fn color_themes_paint_every_visible_cell_and_mono_paints_none() {
    use ultra_tui::ThemeName;
    for (name, state) in all_eleven_fixtures() {
        for (w, h) in [(64, 12), (80, 24), (120, 36), (160, 48), (40, 8)] {
            for theme_name in ThemeName::ALL {
                let theme = Theme::from_name(theme_name, false);
                let buf = render_buf(&state, w, h, &theme);
                // A wide glyph covers the next cell, which ratatui resets and terminals skip.
                let mut hidden = 0;
                for (i, cell) in buf.content.iter().enumerate() {
                    if i % usize::from(w) == 0 {
                        hidden = 0;
                    }
                    if hidden > 0 {
                        hidden -= 1;
                        continue;
                    }
                    hidden = unicode_width::UnicodeWidthStr::width(cell.symbol()).saturating_sub(1);
                    if theme_name == ThemeName::Mono {
                        assert_eq!(cell.bg, Color::Reset, "{name} {w}x{h} cell {i}");
                    } else {
                        assert_ne!(
                            cell.bg,
                            Color::Reset,
                            "{name} {theme_name:?} {w}x{h} cell {i}"
                        );
                        assert_ne!(
                            cell.fg,
                            Color::Reset,
                            "{name} {theme_name:?} {w}x{h} cell {i}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn theme_key_cycles_palettes_without_contacting_the_daemon() {
    use ultra_tui::ThemeName;
    let mut st = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("sample 04"));
    let base = Theme::new(ThemeProfile::Dark, false);
    let original = st.snapshot.clone();
    assert_eq!(render_buf(&st, 88, 22, &base)[(0, 0)].bg, base.palette.bg);
    for expected in [
        ThemeName::Catppuccin,
        ThemeName::RosePine,
        ThemeName::Dayfox,
    ] {
        assert_eq!(press(&mut st, KeyCode::Char('T')), UiAction::None);
        assert_eq!(st.theme_override, Some(expected));
        let buf = render_buf(&st, 88, 22, &base);
        assert_eq!(buf[(0, 0)].bg, Theme::from_name(expected, false).palette.bg);
        assert!(buffer_text(&buf).contains(expected.label()), "theme notice");
    }
    assert_eq!(press(&mut st, KeyCode::Char('T')), UiAction::None);
    assert_eq!(st.theme_override, Some(ThemeName::Mono));
    let mono = render_buf(&st, 88, 22, &base);
    assert_tufte_cell_invariants("04", &mono, ThemeProfile::Mono, st.is_emergency_active());
    assert_eq!(st.snapshot, original);
}

#[test]
fn chart_and_zoom_keys_change_only_local_view_state() {
    use ultra_tui::InspectorTab::{Jobs, Overview};
    use ultra_tui::VizStyle;
    let mut st = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("sample 04"));
    assert_eq!(st.viz_style, VizStyle::ArcBraille);
    for expected in [VizStyle::Blocks, VizStyle::Tracks, VizStyle::ArcBraille] {
        assert_eq!(press(&mut st, KeyCode::Char('g')), UiAction::None);
        assert_eq!(st.viz_style, expected);
    }
    // Without a focused panel, z does nothing.
    press(&mut st, KeyCode::Char('z'));
    assert_eq!(st.zoomed(), None);
    press(&mut st, KeyCode::Char('j'));
    press(&mut st, KeyCode::Char('z'));
    assert_eq!(st.zoomed(), Some(Jobs));
    assert_eq!(st.active_tab, Overview);
    // Esc restores the grid first and keeps the panel focus.
    press(&mut st, KeyCode::Esc);
    assert_eq!(st.zoomed(), None);
    assert!(overview_text(&st, 88, 22).contains("Enter Jobs"));
    press(&mut st, KeyCode::Char('z'));
    press(&mut st, KeyCode::Char('z'));
    assert_eq!(st.zoomed(), None);
    // The zoom follows j/k, so Enter opens the panel that fills the screen.
    press(&mut st, KeyCode::Char('z'));
    press(&mut st, KeyCode::Char('j'));
    assert_eq!(st.zoomed(), Some(ultra_tui::InspectorTab::Budget));
    press(&mut st, KeyCode::Enter);
    assert_eq!(st.active_tab, ultra_tui::InspectorTab::Budget);
    assert_eq!(st.zoomed_panel, None);
    press(&mut st, KeyCode::Char('0'));
    // Leaving Home or losing the connection drops the zoom.
    press(&mut st, KeyCode::Char('z'));
    press(&mut st, KeyCode::Char('1'));
    assert_eq!(st.zoomed_panel, None);
    press(&mut st, KeyCode::Char('0'));
    press(&mut st, KeyCode::Char('j'));
    press(&mut st, KeyCode::Char('z'));
    st.disconnected = true;
    assert_eq!(st.zoomed(), None);
    // Enter still opens the focused page.
    st.disconnected = false;
    press(&mut st, KeyCode::Esc);
    press(&mut st, KeyCode::Enter);
    assert_eq!(st.active_tab, Jobs);
}

#[test]
fn view_keys_are_text_in_search_and_ignored_in_stop_confirmation() {
    use ultra_tui::VizStyle;
    let mut st = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("sample 04"));
    press(&mut st, KeyCode::Char('/'));
    for c in ['g', 'T', 'z'] {
        press(&mut st, KeyCode::Char(c));
    }
    assert_eq!(st.search_buffer, "gTz");
    assert_eq!(
        (st.viz_style, st.theme_override),
        (VizStyle::ArcBraille, None)
    );
    press(&mut st, KeyCode::Esc);
    press(&mut st, KeyCode::Char('K'));
    assert!(matches!(st.kill_flow, KillFlowState::ConfirmTarget(_)));
    for c in ['g', 'T', 'z'] {
        assert_eq!(press(&mut st, KeyCode::Char(c)), UiAction::None);
    }
    assert!(matches!(st.kill_flow, KillFlowState::ConfirmTarget(_)));
    assert_eq!(
        (st.viz_style, st.theme_override),
        (VizStyle::ArcBraille, None)
    );
}

#[test]
fn ascii_frames_stay_ascii_in_every_palette() {
    use ultra_tui::ThemeName;
    for (name, state) in all_eleven_fixtures() {
        for theme_name in ThemeName::ALL {
            let buf = render_buf(&state, 120, 36, &Theme::from_name(theme_name, true));
            assert!(buffer_text(&buf).is_ascii(), "{name} {theme_name:?}");
        }
    }
}

#[test]
fn orbit_panels_use_rounded_borders_and_ascii_fallback() {
    use ultra_tui::{InspectorTab, ThemeName};
    let mut st = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("sample 04"));
    for tab in InspectorTab::PRIMARY {
        st.select_tab(tab);
        let unicode_buf = render_buf(&st, 120, 36, &Theme::from_name(ThemeName::TokyoNight, false));
        let unicode_txt = buffer_text(&unicode_buf);
        for corner in ['╭', '╮', '╰', '╯'] {
            assert!(
                unicode_txt.contains(corner),
                "{tab:?}: missing Orbit rounded corner {corner}\n{unicode_txt}"
            );
        }
        let ascii_buf = render_buf(&st, 120, 36, &Theme::from_name(ThemeName::TokyoNight, true));
        let ascii_txt = buffer_text(&ascii_buf);
        assert!(ascii_txt.is_ascii(), "{tab:?}: non-ASCII leaked\n{ascii_txt}");
        assert!(ascii_txt.contains("+-"), "{tab:?}: missing ASCII panel corner\n{ascii_txt}");
        for corner in ['╭', '╮', '╰', '╯'] {
            assert!(!ascii_txt.contains(corner), "{tab:?}: Unicode corner leaked in ASCII mode");
        }
    }
}

#[test]
fn zoom_key_toggles_fullscreen_panel_and_esc_restores() {
    use ultra_tui::ThemeName;
    let mut st = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("sample 04"));
    let theme = Theme::from_name(ThemeName::TokyoNight, false);

    // Focus the Jobs panel on Home and zoom it full-screen.
    press(&mut st, KeyCode::Char('j'));
    let mosaic = buffer_text(&render_buf(&st, 120, 36, &theme));
    assert!(mosaic.contains("Colab jobs") && mosaic.contains("Budget") && mosaic.contains("Recent activity"));

    press(&mut st, KeyCode::Char('z'));
    let zoomed_jobs = buffer_text(&render_buf(&st, 120, 36, &theme));
    assert!(zoomed_jobs.contains("Colab jobs") && zoomed_jobs.contains("[z] Restore"));
    assert!(zoomed_jobs.contains("l-gpu-01"), "zoomed Jobs should reveal full lease detail\n{zoomed_jobs}");
    assert!(!zoomed_jobs.contains("Recent activity"), "zoomed view should show only the focused panel\n{zoomed_jobs}");

    // Moving focus while zoomed switches the zoomed panel to Budget.
    press(&mut st, KeyCode::Char('j'));
    let zoomed_budget = buffer_text(&render_buf(&st, 120, 36, &theme));
    assert!(zoomed_budget.contains("Budget") && zoomed_budget.contains("Top projects"));
    assert!(!zoomed_budget.contains("l-gpu-01"));

    // Esc restores the multi-panel mosaic while keeping panel focus.
    press(&mut st, KeyCode::Esc);
    let restored = buffer_text(&render_buf(&st, 120, 36, &theme));
    assert!(restored.contains("Colab jobs") && restored.contains("Budget") && restored.contains("Recent activity"));
    assert!(restored.contains("Enter Usage"));
}

#[test]
fn viz_style_key_changes_rendered_meters_and_graphs() {
    use ultra_tui::{ThemeName, VizStyle};
    let mut st = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("sample 04"));
    let theme = Theme::from_name(ThemeName::TokyoNight, false);

    assert_eq!(st.viz_style, VizStyle::ArcBraille);
    let arc_txt = buffer_text(&render_buf(&st, 120, 36, &theme));
    assert!(
        arc_txt.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)),
        "ArcBraille mode should render Braille arcs and meters\n{arc_txt}"
    );
    assert!(arc_txt.contains("Arc"), "{arc_txt}");
    assert!(
        arc_txt.contains('━'),
        "Arc mode should render Orbit's thin track meters\n{arc_txt}"
    );

    press(&mut st, KeyCode::Char('g'));
    assert_eq!(st.viz_style, VizStyle::Blocks);
    let blocks_txt = buffer_text(&render_buf(&st, 120, 36, &theme));
    assert!(
        blocks_txt.chars().any(|c| matches!(c, '▏' | '▎' | '▍' | '▌' | '▋' | '▊' | '▉' | '█')),
        "Blocks mode should render eighth-block bars\n{blocks_txt}"
    );
    assert_ne!(arc_txt, blocks_txt);

    press(&mut st, KeyCode::Char('g'));
    assert_eq!(st.viz_style, VizStyle::Tracks);
    let tracks_txt = buffer_text(&render_buf(&st, 120, 36, &theme));
    assert!(
        tracks_txt.contains('⡀') && !tracks_txt.contains('━'),
        "Dots mode should render Braille-dot meters\n{tracks_txt}"
    );
    assert!(tracks_txt.contains("Dots"), "{tracks_txt}");
    assert_ne!(blocks_txt, tracks_txt);
    assert_ne!(arc_txt, tracks_txt);
}

#[test]
fn over_limit_gauge_displays_unclamped_percentage() {
    use ultra_tui::ThemeName;
    let mut st = ultra_tui::fixtures::fixture_rate_limit_exceeded();
    press(&mut st, KeyCode::Char('J'));
    let theme = Theme::from_name(ThemeName::TokyoNight, false);
    let buf = render_buf(&st, 120, 36, &theme);
    let txt = buffer_text(&buf);
    assert!(
        txt.contains("110%"),
        "over-limit 19.884 / 18 CU/h gauge must show 110%, not clamp to 100%\n{txt}"
    );
    assert!(
        !txt.contains("100%"),
        "over-limit rate gauge should not clamp display to 100%\n{txt}"
    );
    let (row_idx, line) = txt
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("110%"))
        .unwrap_or_else(|| panic!("missing 110% row\n{txt}"));
    let col = unicode_width::UnicodeWidthStr::width(
        line.split_once("110%").map_or("", |(prefix, _)| prefix),
    ) as u16;
    assert_eq!(
        buf[(col, row_idx as u16)].fg,
        theme.palette.red,
        "over-limit 110% gauge value must render in red"
    );

    // Over-limit Cloud spend on Usage tab also displays unclamped red percentage.
    let mut usage = fixture_both_lanes_active();
    usage.snapshot.allowances.gcp_spent_uusd = ultra_domain::MicroUsd(40_000_000);
    press(&mut usage, KeyCode::Char('1'));
    let ubuf = render_buf(&usage, 120, 36, &theme);
    let utxt = buffer_text(&ubuf);
    assert!(utxt.contains("111%"), "expected unclamped 111% Cloud gauge\n{utxt}");
    let (urow, uline) = utxt
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("111%"))
        .unwrap_or_else(|| panic!("missing 111% row\n{utxt}"));
    let ucol = unicode_width::UnicodeWidthStr::width(
        uline.split_once("111%").map_or("", |(prefix, _)| prefix),
    ) as u16;
    assert_eq!(ubuf[(ucol, urow as u16)].fg, theme.palette.red);
}

#[test]
fn zoomed_panel_keeps_safety_headline_when_not_allow() {
    use ultra_tui::ThemeName;
    let theme = Theme::from_name(ThemeName::TokyoNight, false);

    // Hold state (Fixture 07) zoomed on Budget must preserve the stop confirmation alert.
    let mut hold = fixture_shutdown_awaiting_provider();
    press(&mut hold, KeyCode::Char('j'));
    press(&mut hold, KeyCode::Char('j'));
    press(&mut hold, KeyCode::Char('z'));
    assert_eq!(hold.zoomed(), Some(ultra_tui::InspectorTab::Budget));
    for (w, h) in [(88, 22), (120, 36)] {
        let txt = buffer_text(&render_buf(&hold, w, h, &theme));
        assert!(
            txt.contains("Wait for Colab to confirm the stop.")
                && txt.contains("New jobs paused")
                && txt.contains("[z] Restore")
                && txt.contains("Budget"),
            "{w}x{h} zoomed Hold lost safety banner\n{txt}"
        );
    }

    // Blocked state (Fixture 03) zoomed on Budget must preserve the blocked verdict.
    let mut blocked = ultra_tui::fixtures::fixture_one_failed_gate();
    press(&mut blocked, KeyCode::Char('j'));
    press(&mut blocked, KeyCode::Char('j'));
    press(&mut blocked, KeyCode::Char('z'));
    let txt = buffer_text(&render_buf(&blocked, 120, 36, &theme));
    assert!(
        txt.contains("New jobs must wait")
            && txt.contains("Measure Colab usage for 10 minutes.")
            && txt.contains("[z] Restore"),
        "zoomed Blocked lost safety banner\n{txt}"
    );
}

#[test]
fn settling_balance_is_marked_stale_not_current_funds() {
    use ultra_tui::{InspectorTab, ThemeName};
    let theme = Theme::from_name(ThemeName::TokyoNight, false);
    let mut st = ultra_tui::fixtures::demo("08").unwrap_or_else(|| panic!("missing demo 08"));

    for tab in [InspectorTab::Overview, InspectorTab::Budget] {
        st.select_tab(tab);
        for (w, h) in [(88, 22), (120, 36)] {
            let txt = buffer_text(&render_buf(&st, w, h, &theme));
            assert!(
                !txt.contains("710 CU left") && !txt.contains("630 free"),
                "{tab:?} {w}x{h}: settling balance falsely reported as current funds\n{txt}"
            );
            assert!(
                txt.contains("Prior balance"),
                "{tab:?} {w}x{h}: missing 'Prior balance' label\n{txt}"
            );
            if w == 120 && h == 36 {
                assert!(
                    txt.contains("Stale"),
                    "{tab:?} {w}x{h}: missing 'Stale' arc gauge label\n{txt}"
                );
            }
        }
    }
}

#[test]
fn two_busy_lanes_headline_never_says_all_clear() {
    use ultra_tui::ThemeName;
    let theme = Theme::from_name(ThemeName::TokyoNight, false);
    let st = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("missing demo 04"));

    for (w, h) in [(80, 24), (88, 22), (108, 26), (120, 36), (160, 48)] {
        let txt = buffer_text(&render_buf(&st, w, h, &theme));
        assert!(
            txt.contains("Both devices busy"),
            "{w}x{h}: two busy lanes missing 'Both devices busy' headline\n{txt}"
        );
        // Decision headline must never claim "All clear" when both devices are busy.
        let top_lines: String = txt.lines().take(4).collect::<Vec<_>>().join("\n");
        assert!(
            !top_lines.contains("All clear"),
            "{w}x{h}: decision headline falsely said 'All clear' while both devices busy\n{top_lines}"
        );
    }
}

#[test]
fn jobs_gpu_comparison_bars_share_one_ceiling_column() {
    use ultra_tui::{InspectorTab, ThemeName};
    let theme = Theme::from_name(ThemeName::TokyoNight, false);
    let mut st = ultra_tui::fixtures::demo("04").unwrap_or_else(|| panic!("missing demo 04"));
    st.select_tab(InspectorTab::Jobs);

    let buf = render_buf(&st, 120, 36, &theme);
    let txt = buffer_text(&buf);
    let lines: Vec<&str> = txt.lines().collect();

    let header_idx = lines
        .iter()
        .position(|l| l.contains("GPU rate comparison"))
        .unwrap_or_else(|| panic!("missing GPU rate comparison section\n{txt}"));

    let mut marker_cols = Vec::new();
    for gpu in ["G4", "A100-80G", "L4"] {
        let row_idx = (header_idx + 1..lines.len())
            .find(|&y| lines[y].contains(gpu) && lines[y].contains("CU/h"))
            .unwrap_or_else(|| panic!("missing comparison row for {gpu}\n{txt}"));
        // Find the `│` ceiling marker inside the panel interior (skipping outer border cols).
        let x = (4..buf.area.width.saturating_sub(4))
            .find(|&col| buf[(col, row_idx as u16)].symbol() == "│")
            .unwrap_or_else(|| panic!("missing ceiling marker '│' on {gpu} row\n{}", lines[row_idx]));
        marker_cols.push((gpu, x));
    }

    assert_eq!(marker_cols.len(), 3);
    assert_eq!(
        marker_cols[0].1, marker_cols[1].1,
        "G4 and A100-80G ceiling markers misaligned: {marker_cols:?}\n{txt}"
    );
    assert_eq!(
        marker_cols[1].1, marker_cols[2].1,
        "A100-80G and L4 ceiling markers misaligned: {marker_cols:?}\n{txt}"
    );
}

#[test]
fn offline_fresh_balance_never_renders_as_current_funds() {
    use ultra_tui::{InspectorTab, ThemeName};
    let theme = Theme::from_name(ThemeName::TokyoNight, false);
    let mut st = fixture_both_lanes_active();
    assert_eq!(st.snapshot.ledger_age_s, 2);
    st.disconnected = true;
    st.select_tab(InspectorTab::Budget);

    let txt = buffer_text(&render_buf(&st, 120, 36, &theme));
    assert!(
        txt.contains("Last record (offline)") && txt.contains("Offline"),
        "Offline Usage must mark fresh cached balance as offline\n{txt}"
    );
    assert!(
        !txt.contains("710 CU left") && !txt.contains("630 CU above"),
        "Offline Usage must never display cached balance as current funds\n{txt}"
    );
    assert!(
        txt.contains("— = no allocation"),
        "Usage Projects legend must clarify zero allocation\n{txt}"
    );
}
