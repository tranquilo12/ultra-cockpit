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
            // 4. During active emergencies, normal accent (72 dark / 23 light) must be suppressed.
            if emergency {
                assert!(
                    cell.fg != Color::Indexed(72) && cell.fg != Color::Indexed(23),
                    "{fixture_name}: normal accent leaked during emergency at ({x},{y})"
                );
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
    let first = text.lines().next().unwrap_or_default();
    let (status, columns): (&str, &[&str]) = match &name[..2] {
        "03" => (
            "BLOCKED",
            &[
                "NEW COLAB JOB",
                "GPU",
                "TPU",
                "G11",
                "i Balance and reserve",
            ],
        ),
        "07" => (
            "STOP REQUESTED",
            &[
                "G4 GPU",
                "HOLD",
                "TPSExperiments",
                "DSpark D1-D8 judge",
                "12.88 CU/h",
                "K Stop",
            ],
        ),
        "09" => (
            "OFFLINE",
            &[
                "Read only",
                "Job status unknown",
                "i Last record",
                "2 Checks",
            ],
        ),
        _ => (
            "NEW COLAB JOB",
            &["COLAB JOBS", "Reserved CU", "mCU/h", "GPU", "TPU"],
        ),
    };
    assert!(first.contains(status), "{name}: {first}");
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
    assert!(txt.contains("STOP REQUESTED"));
    assert!(txt.contains("HOLD"));
    assert!(txt.contains("i Job details"));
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
    assert!(
        buffer_text(&render_buf(&s, 80, 24, &theme))
            .lines()
            .next()
            .is_some_and(|line| line.contains("HOLD") && !line.contains("ALLOW"))
    );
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
    for (w, h) in [(64, 16), (80, 24), (120, 36)] {
        let state = fixture_kill_confirmation();
        let buf = render_buf(&state, w, h, &Theme::new(ThemeProfile::Mono, true));
        let txt = buffer_text(&buf);
        for token in ["l-gpu-01", "l-tpu-02", "Enter", "Esc"] {
            assert!(txt.contains(token), "{w} missing {token}");
        }
    }
}

fn press(state: &mut AppState, key: KeyCode) -> UiAction {
    handle_key_event(state, KeyEvent::new(key, KeyModifiers::NONE))
}

#[test]
fn every_case_in_four_sizes_three_themes_and_both_glyph_sets() {
    for (name, mut state) in all_eleven_fixtures() {
        state.demo = true;
        for (w, h) in [(64, 16), (80, 24), (120, 36), (160, 48)] {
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
                        lines[0..4]
                            .iter()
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
                        assert!(lines[h as usize - 1].contains("Confirm stop"));
                        assert!(!txt.contains("j/k Select"));
                        assert!(txt.contains("l-gpu-01") && txt.contains("l-tpu-02"));
                    } else if matches!(&name[..2], "03" | "07" | "09") {
                        assert!(txt.contains("r Refresh") && txt.contains("q Quit"));
                        assert_eq!(txt.contains("K Stop"), name.starts_with("07"));
                    } else {
                        assert!(lines[h as usize - 1].contains("K Stop"));
                    }
                    assert!(txt.matches("PASS").count() <= 1, "{name} {w}");
                    let expected = match &name[..2] {
                        "01" => "Check gate G1",
                        "02" | "04" | "06" | "11" => "Ready for",
                        "03" => "Measure CU use for 10 minutes",
                        "05" => "Colab sockets",
                        "07" => "Wait for Colab",
                        "08" => "Get a new Colab balance",
                        "09" => "Reconnect",
                        "10" => "Check the lease IDs",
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
    next.allowances.gcp_spent_uusd.0 += 10_000;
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
    assert_eq!(changed[0].0.symbol(), "0");
    assert_eq!(changed[0].1.symbol(), "1");
    let text = buffer_text(&after);
    let end = |line: &str, value: &str| {
        line.find(value)
            .unwrap_or_else(|| panic!("Missing {value} in {line}"))
            + value.len()
    };
    let row = |rate: &str| {
        text.lines()
            .find(|l| l.contains(rate))
            .unwrap_or_else(|| panic!("Missing job rate {rate} in {text}"))
    };
    let gpu = row("12,880");
    let tpu = row("3,554");
    assert_eq!(end(gpu, "12,880"), end(tpu, "3,554"));
    assert_eq!(end(gpu, "16.315"), end(tpu, "4.502"));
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
    assert!(text.contains("320.0 CU") && text.contains("GCP $0.00"));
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
            "18,711",
            "711 over",
            "Over limit",
            "16,434",
            "1,566 free",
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
                "until release",
                "TPSExperiments",
                "STOP REQUESTED",
                "12.88 CU/h",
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
            "UNKNOWN",
            "14:40:00 UTC",
            "12880 mCU/h",
            "Check the runtime with the provider",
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
    assert!(text.contains("No release time") && text.contains("UNKNOWN"));
    assert!(!text.contains("✓") && !text.contains("SETTLING"));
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
fn focused_views_keep_the_action_and_hide_unrelated_panels() {
    for (w, h) in [(64, 16), (80, 24), (120, 36), (160, 48)] {
        for (mut state, words, more) in [
            (
                ultra_tui::fixtures::fixture_one_failed_gate(),
                &[
                    "NEW COLAB JOB",
                    "BLOCKED",
                    "GPU",
                    "TPU",
                    "10 minutes",
                    "G11",
                    "8 days ago",
                ][..],
                &["710 CU", "80 CU", "630 CU", "before other deductions"][..],
            ),
            (
                fixture_shutdown_awaiting_provider(),
                &[
                    "STOP REQUESTED",
                    "G4",
                    "GPU",
                    "TPSExperiments",
                    "DSpark D1-D8 judge",
                    "15 s ago",
                    "12.88 CU/h",
                    "release",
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
                &["710 CU", "12 of 12", "Stale", "Last record"][..],
            ),
        ] {
            let text = overview_text(&state, w, h);
            for word in words {
                assert!(text.contains(word), "{w}x{h} {word}\n{text}");
            }
            assert!(text.lines().filter(|line| !line.trim().is_empty()).count() <= 7);
            for hidden in [
                "Monthly limits",
                "ADMISSION",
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
    for key in ['0', 'i', '2', 'w', 'p', '0'] {
        press(&mut st, KeyCode::Char(key));
        let text = overview_text(&st, 64, 16);
        for word in ["OFFLINE", "Read only", "Job status unknown"] {
            assert!(text.contains(word), "{key} {word}\n{text}");
        }
        for hidden in [
            "K Stop",
            "ALLOW",
            "ACTIVE LEASES",
            "Idle",
            "16,434 /",
            "Enter  Confirm",
        ] {
            assert!(!text.contains(hidden), "{key} {hidden}\n{text}");
        }
        if key == '2' {
            assert!(text.contains("Checks") && text.contains("G1 "));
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
            "ACTIVE",
            "3,554",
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
    assert!(overview_text(&state, 64, 16).contains("Check the Colab sockets"));
    state.snapshot.colab_socket_evidence = ultra_contract::SocketEvidenceState::Stale;
    state.snapshot.reconciliation_pending = true;
    assert!(overview_text(&state, 64, 16).contains("Check the runtime with the provider"));
}
