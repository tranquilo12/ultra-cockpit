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
    let mut terminal = Terminal::new(backend).expect("test backend init");
    terminal
        .draw(|f| draw(f, state, theme))
        .expect("draw succeeds");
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
                // Every screen MUST keep operational ADMISSION state on Row 1
                assert!(
                    txt.lines().next().unwrap_or("").contains("ADMISSION"),
                    "{name} ({w}x{h} {:?}): Row 1 missing ADMISSION banner",
                    profile
                );
                // Every screen MUST expose ACTIVE LEASES operational status
                assert!(
                    txt.contains("ACTIVE LEASES"),
                    "{name} ({w}x{h} {:?}): missing ACTIVE LEASES",
                    profile
                );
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
    assert!(txt.contains("ADMISSION"));
    assert!(txt.contains("HOLD"));
    assert!(txt.contains("ACTIVE LEASES"));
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
        !buffer_text(&render_buf(&s, 80, 24, &theme))
            .lines()
            .next()
            .unwrap()
            .contains("ALLOW")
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
