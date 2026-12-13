mod allowances;
mod checks;
pub mod chrome;
mod dashboard;
mod focus;
mod footer;
mod header;
mod inspector;
mod kill_modal;
mod leases;
pub mod orbit_viz;

pub use chrome::{PanelSpec, paint_backdrop, render_panel};
pub use orbit_viz::{
    VizStyle, render_arc_gauge, render_braille_history, render_history, render_track_meter,
};

use crate::{
    AppState, InspectorTab, KillFlowState, Theme,
    layout::{self, page},
    truncate_cells,
};
use ratatui::{Frame, buffer::Buffer, layout::Rect, style::Style};
use ultra_contract::AdmissionBannerState;
use ultra_domain::MilliCu;
use unicode_width::UnicodeWidthStr;

/// Only these methods write cells. All strings, including local event text, use
/// the same control filtering, grapheme clipping and ASCII fallback.
struct Panel<'a> {
    buf: &'a mut Buffer,
    area: Rect,
    theme: &'a Theme,
    focus: Style,
}
impl Panel<'_> {
    fn w(&self) -> u16 {
        self.area.width
    }
    fn h(&self) -> u16 {
        self.area.height
    }
    fn text(&mut self, y: u16, x: u16, width: u16, text: impl AsRef<str>, style: Style) {
        let width = width.min(self.w().saturating_sub(x));
        if y >= self.h() || width == 0 {
            return;
        }
        let text = truncate_cells(text.as_ref(), width as usize, self.theme.glyphs.ascii_only);
        self.buf.set_stringn(
            self.area.x + x,
            self.area.y + y,
            text,
            width as usize,
            style,
        );
    }
    fn action(&mut self, y: u16, label: &str) {
        self.text(y, 0, 2, self.theme.glyphs.sel_mark, self.focus);
        self.indent(y, label, self.focus);
    }
    fn line(&mut self, y: u16, text: impl AsRef<str>, style: Style) {
        self.text(y, 0, self.w(), text, style);
    }
    fn indent(&mut self, y: u16, text: impl AsRef<str>, style: Style) {
        self.text(y, 3, self.w().saturating_sub(3), text, style);
    }
    fn right(&mut self, y: u16, end: u16, width: u16, text: impl AsRef<str>, style: Style) {
        let clipped = truncate_cells(
            text.as_ref(),
            width.min(end) as usize,
            self.theme.glyphs.ascii_only,
        );
        self.text(
            y,
            end.saturating_sub(clipped.width() as u16),
            width,
            clipped,
            style,
        );
    }
    fn rule(&mut self, y: u16) {
        self.line(
            y,
            self.theme.glyphs.h_rule.repeat(self.w() as usize),
            self.theme.rule(),
        );
    }

    fn dot(&self) -> &'static str {
        if self.theme.glyphs.ascii_only {
            "*"
        } else {
            "●"
        }
    }

    fn fill_surface_row(&mut self, y: u16) {
        if y < self.h() && self.w() > 0 {
            let band = Rect::new(self.area.x, self.area.y + y, self.w(), 1);
            self.buf.set_style(band, self.theme.surface_bar());
        }
    }

    fn panel_box(&mut self, rect: Rect, spec: &PanelSpec<'_>) -> Rect {
        chrome::render_panel(self.buf, rect, spec, self.theme)
    }

    fn with_area(&mut self, area: Rect, f: impl FnOnce(&mut Panel<'_>)) {
        let saved = self.area;
        self.area = area;
        f(self);
        self.area = saved;
    }

    /// Green below 70 %, amber up to the limit, red only over the limit.
    fn usage_style(&self, ratio: f64) -> Style {
        self.theme.ratio_style(ratio)
    }

    #[allow(clippy::too_many_arguments)]
    fn track_meter(
        &mut self,
        y: u16,
        x: u16,
        width: u16,
        n: i64,
        max: i64,
        marker: Option<f64>,
        bar_style: Style,
        viz: VizStyle,
    ) {
        let width = width.min(self.w().saturating_sub(x));
        if y >= self.h() || width == 0 {
            return;
        }
        let ratio = if max > 0 {
            (n.max(0) as f64 / max as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        orbit_viz::render_track_meter(
            self.buf,
            Rect::new(self.area.x + x, self.area.y + y, width, 1),
            ratio,
            marker,
            bar_style,
            self.theme.track(),
            viz,
            self.theme.glyphs.ascii_only,
        );
    }

    fn highlight(&mut self, y: u16, rows: u16) {
        let height = rows.min(self.h().saturating_sub(y));
        if height > 0 {
            let band = Rect::new(self.area.x, self.area.y + y, self.w(), height);
            self.buf.set_style(band, self.theme.selected_row());
        }
    }
    /// `key action`: bold key, body-ink action (legible on the raised bars).
    fn shortcut(&mut self, y: u16, x: u16, width: u16, label: &str) {
        let Some((key, action)) = label.split_once(' ') else {
            return;
        };
        let offset = key.len() as u16 + 1;
        self.text(y, x, width, key, self.theme.heading());
        self.text(
            y,
            x + offset,
            width.saturating_sub(offset),
            action,
            self.theme.body(),
        );
    }
}

/// Before the first snapshot, there are no trustworthy jobs or balances.
pub fn draw_no_record(
    frame: &mut Frame,
    theme: &Theme,
    fetching: bool,
    doctor: Option<&ultra_contract::DoctorReport>,
    width: Option<u16>,
) {
    let mut area = layout::viewport(frame.area(), width);
    // Paint only the visible viewport: a clipped client must match a native terminal.
    paint_backdrop(frame.buffer_mut(), area, theme);
    if layout::fits(area.width, area.height) {
        area = page(area);
    }
    let mut p = Panel {
        area,
        buf: frame.buffer_mut(),
        theme,
        focus: theme.hold(),
    };
    if fetching {
        if area.width >= 32 && area.height >= 5 {
            let box_rect = Rect::new(area.x, area.y, area.width, area.height.min(5));
            let inner = p.panel_box(
                box_rect,
                &PanelSpec {
                    title: "ULTRA",
                    right_title: Some("Checking local service"),
                    badge_left: Some("q Quit"),
                    alert: Some(AdmissionBannerState::Hold),
                    emergency: true,
                    ..PanelSpec::default()
                },
            );
            p.with_area(inner, |p| {
                p.line(0, "Checking local service", theme.heading());
                p.line(1, "q Quit", theme.secondary());
            });
        } else {
            p.line(0, "ULTRA  /  Checking local service", theme.heading());
            p.line(1, "q Quit", theme.body());
        }
        return;
    }
    if area.width >= 60 && area.height >= 14 {
        let box_rect = Rect::new(area.x, area.y, area.width, area.height.min(15));
        let inner = p.panel_box(
            box_rect,
            &PanelSpec {
                title: "ULTRA  Mac status",
                right_title: Some("OFFLINE"),
                badge_left: Some("d Check Mac    r Retry    q Quit"),
                alert: Some(AdmissionBannerState::Hold),
                emergency: true,
                ..PanelSpec::default()
            },
        );
        p.with_area(inner, |p| {
            p.line(
                0,
                "Local service unavailable. Job status unknown.",
                theme.heading(),
            );
            p.line(
                1,
                "Run this command in another terminal in ultra-cockpit.",
                theme.body(),
            );
            p.line(
                2,
                "ULTRA_BIND_HTTP=0 ./target/release/ultra-daemon",
                theme.heading(),
            );
            p.rule(3);
            if let Some(report) = doctor {
                p.line(4, dashboard::mac_summary(report), theme.heading());
                dashboard::mac_checks(p, report, 5, p.h().saturating_sub(6).min(5));
            } else {
                p.line(4, "Mac checks in progress", theme.secondary());
            }
            if p.h() >= 11 {
                p.line(
                    p.h().saturating_sub(1),
                    "d Check Mac    r Retry    q Quit",
                    theme.secondary(),
                );
            }
        });
        return;
    }
    p.line(
        0,
        "ULTRA    Mac status                            OFFLINE",
        p.focus,
    );
    p.line(
        2,
        "Local service unavailable. Job status unknown.",
        theme.heading(),
    );
    p.line(
        3,
        "Run this command in another terminal in ultra-cockpit.",
        theme.body(),
    );
    p.line(
        4,
        "ULTRA_BIND_HTTP=0 ./target/release/ultra-daemon",
        theme.heading(),
    );
    p.rule(5);
    if let Some(report) = doctor {
        p.line(6, dashboard::mac_summary(report), theme.heading());
        dashboard::mac_checks(&mut p, report, 7, 4);
    } else {
        p.line(6, "Mac checks in progress", theme.secondary());
    }
    p.line(
        11.min(area.height.saturating_sub(1)),
        "d Check Mac    r Retry    q Quit",
        theme.body(),
    );
}

pub fn draw(frame: &mut Frame, state: &AppState, theme: &Theme) {
    draw_with_width(frame, state, theme, None);
}

/// Apply the terminal's visible width before layout, including on every resize.
pub fn draw_with_width(frame: &mut Frame, state: &AppState, theme: &Theme, width: Option<u16>) {
    let area = layout::viewport(frame.area(), width);
    if area.is_empty() {
        return;
    }
    let theme = &theme.with_override(state.theme_override);
    paint_backdrop(frame.buffer_mut(), area, theme);
    // Blocked and emergencies are red, a hold is yellow: the two never share a color.
    let focus = match state.admission().0 {
        _ if state.is_emergency_active() => theme.danger(),
        AdmissionBannerState::Blocked => theme.danger(),
        AdmissionBannerState::Hold => theme.hold(),
        AdmissionBannerState::Allow => theme.accent(false),
    };
    let mut pane = Panel {
        area,
        buf: frame.buffer_mut(),
        theme,
        focus,
    };
    if !layout::fits(area.width, area.height) {
        let mode = if state.demo {
            "DEMO"
        } else if state.offline() {
            "OFFLINE"
        } else {
            "ULTRA"
        };
        pane.line(
            0,
            format!(
                "{mode}   {} x {}   Need {} x {}",
                area.width,
                area.height,
                layout::MIN_WIDTH,
                layout::MIN_HEIGHT
            ),
            theme.heading(),
        );
        let notice = header::notice(state);
        pane.line(1, notice.action, focus);
        pane.line(2, notice.reason, theme.body());
        pane.line(3, "Enlarge the terminal.   q Quit", theme.secondary());
        return;
    }
    let full = page(area);
    pane.area = full;
    if matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)) && !state.offline() {
        kill_modal::render(&mut pane, state);
        return;
    }

    // Reserve the same command rows before drawing any page or detail view.
    let footer_rows = if full.height <= layout::MIN_HEIGHT {
        1
    } else {
        2
    };
    pane.area.height -= footer_rows;
    header::navigation(&mut pane, state);
    if state.on_dashboard() {
        dashboard::render(&mut pane, state, full.height);
    } else {
        draw_page(&mut pane, state, full.height);
    }
    pane.area = Rect::new(full.x, full.bottom() - footer_rows, full.width, footer_rows);
    footer::render(&mut pane, state);
}

/// One verdict row for a page other than Home: the admission result, then the action.
/// The verdict word is dropped when both do not fit, so the action is never clipped.
fn verdict_line(pane: &Panel<'_>, state: &AppState, action: &str) -> String {
    let title = match state.admission().0 {
        AdmissionBannerState::Allow => return action.to_owned(),
        AdmissionBannerState::Hold => "New jobs paused",
        AdmissionBannerState::Blocked => "New jobs must wait",
    };
    let line = format!("{title} {} {action}", pane.theme.glyphs.sep_dot);
    if line.width() + 3 <= usize::from(pane.w()) {
        line
    } else {
        action.to_owned()
    }
}

fn draw_page(pane: &mut Panel<'_>, state: &AppState, height: u16) {
    let home = state.active_tab == InspectorTab::Overview;
    // Start directly below the Orbit row-0 bar so panels align cleanly on row 1.
    let mut start = 1u16;
    let notice = header::notice(state);
    // System already explains an open check in its own panel. It still gets the verdict,
    // but as exactly one row, so the check panel keeps its height.
    let check_page = notice.check && state.active_tab == InspectorTab::Gates;
    if home || state.admission().0 != AdmissionBannerState::Allow {
        if home {
            pane.action(start, &notice.action);
        } else {
            let line = verdict_line(pane, state, &notice.action);
            pane.action(start, &line);
        }
        start += 1;
        // The System check page gets one row only: no reason row and no spacer.
        let explain = home
            || state.offline()
            || state.snapshot.colab_socket_evidence
                == ultra_contract::SocketEvidenceState::Violation
            || state.missing_release()
            || state.snapshot.reconciliation_pending;
        if explain && !check_page {
            pane.indent(start, &notice.reason, pane.theme.body());
            start += 1;
        }
        if height >= 20 && !(home && notice.check) && !check_page {
            start += 1;
        }
    }
    pane.area.y += start;
    pane.area.height = pane.area.height.saturating_sub(start);
    match state.active_tab {
        InspectorTab::Overview => focus::render(pane, state),
        InspectorTab::Jobs => leases::render(pane, state),
        InspectorTab::Budget => allowances::render(pane, state),
        InspectorTab::Gates => checks::render(pane, state, notice.check),
        InspectorTab::Help => footer::help(pane, state),
        _ => inspector::render(pane, state),
    }
}

/// Preserve all three decimal places when needed, including fractional rates.
fn cu(value: MilliCu) -> String {
    value
        .format_cu()
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

/// Unclamped `value / limit` ratio when `limit > 0`.
pub(super) fn raw_ratio(value: i64, limit: i64) -> Option<f64> {
    (limit > 0).then(|| value.max(0) as f64 / limit as f64)
}

/// Unclamped percentage text (`"110%"`, or `"--"` when no limit is configured).
pub(super) fn pct_label(ratio: Option<f64>) -> String {
    match ratio {
        Some(r) if r.is_finite() => format!("{}%", (r * 100.0).round() as u64),
        _ => "--".into(),
    }
}

/// Colab reserve cushion gauge `(arc_fill, label, accent_override)`.
/// Strictly honest when no balance is recorded (`0.0` fill, `"--"`, muted ink).
pub(super) fn colab_cushion_gauge(
    a: &ultra_contract::AllowanceSummaryView,
    theme: &Theme,
) -> (f64, String, Option<ratatui::style::Color>) {
    if !a.colab_balance_recorded {
        return (0.0, "--".into(), Some(theme.palette.muted));
    }
    let span = a.colab_active_cap_mcu.0.saturating_sub(a.colab_floor_mcu.0);
    if span <= 0 {
        return (0.0, "--".into(), Some(theme.palette.muted));
    }
    let free = a.colab_available_mcu.0.saturating_sub(a.colab_floor_mcu.0);
    let ratio = free.max(0) as f64 / span as f64;
    let label = format!("{}%", (ratio * 100.0).round() as u64);
    let color = if free <= 0 {
        theme.palette.red
    } else if ratio <= 0.25 {
        theme.palette.yellow
    } else {
        theme.palette.green
    };
    (ratio.clamp(0.0, 1.0), label, Some(color))
}

fn sample_age(label: &str) -> String {
    let Some((digits, unit)) = label.split_at_checked(label.len().saturating_sub(1)) else {
        return "Age unknown".into();
    };
    let Ok(n) = digits.parse::<u64>() else {
        return "Age unknown".into();
    };
    let unit = match unit {
        "d" => "day",
        "h" => "hour",
        "m" => "minute",
        "s" => "second",
        _ => return "Age unknown".into(),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

fn elapsed(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..86400 => format!("{} min", seconds / 60),
        _ => format!("{} d", seconds / 86400),
    }
}

fn clock(t: i64) -> String {
    let s = t.rem_euclid(86400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ThemeName, ThemeProfile, fixtures};
    use ratatui::{Terminal, backend::TestBackend, style::Modifier};

    fn frame(state: &AppState, w: u16, h: u16, theme: &Theme) -> Buffer {
        let mut term =
            Terminal::new(TestBackend::new(w, h)).unwrap_or_else(|e| panic!("backend: {e}"));
        term.draw(|f| draw(f, state, theme))
            .unwrap_or_else(|e| panic!("draw: {e}"));
        term.backend().buffer().clone()
    }

    fn rows(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    /// Fill color of the active (reversed) tab on row 0.
    fn tab_fill(buf: &Buffer) -> Option<ratatui::style::Color> {
        (0..buf.area.width)
            .map(|x| &buf[(x, 0)])
            .find(|c| c.modifier.contains(Modifier::REVERSED))
            .map(|c| c.fg)
    }

    #[test]
    fn blocked_is_red_and_hold_is_yellow_on_tabs_and_markers() {
        let theme = Theme::new(ThemeProfile::Dark, false);
        let p = theme.palette;
        let blocked = fixtures::demo("03").unwrap_or_else(|| panic!("missing demo 03"));
        assert_eq!(blocked.admission().0, AdmissionBannerState::Blocked);
        assert_eq!(tab_fill(&frame(&blocked, 88, 22, &theme)), Some(p.red));
        // Sample 11 shows the search page, which has no primary tab.
        let mut seen = std::collections::BTreeSet::new();
        for name in ["01", "02", "04", "05", "06", "07", "08", "09"] {
            let st = fixtures::demo(name).unwrap_or_else(|| panic!("missing demo"));
            let want = match st.admission().0 {
                _ if st.is_emergency_active() => p.red,
                AdmissionBannerState::Blocked => p.red,
                AdmissionBannerState::Hold => p.yellow,
                AdmissionBannerState::Allow => p.accent,
            };
            assert_eq!(tab_fill(&frame(&st, 88, 22, &theme)), Some(want), "{name}");
            seen.insert(format!("{want:?}"));
        }
        // The samples cover more than one verdict color.
        assert!(seen.len() >= 2, "{seen:?}");
    }

    #[test]
    fn mono_row_zero_reverses_only_the_active_tab() {
        let theme = Theme::new(ThemeProfile::Mono, false);
        for name in ["03", "05", "07", "09"] {
            let st = fixtures::demo(name).unwrap_or_else(|| panic!("missing demo {name}"));
            let buf = frame(&st, 88, 22, &theme);
            let flags: Vec<bool> = (0..buf.area.width)
                .map(|x| buf[(x, 0)].modifier.contains(Modifier::REVERSED))
                .collect();
            let runs = flags.windows(2).filter(|w| !w[0] && w[1]).count()
                + usize::from(flags.first() == Some(&true));
            assert_eq!(runs, 1, "{name} {}", rows(&buf)[0]);
        }
    }

    #[test]
    fn system_keeps_the_blocked_verdict_on_one_row() {
        let theme = Theme::new(ThemeProfile::Dark, false);
        let mut st = fixtures::demo("03").unwrap_or_else(|| panic!("missing demo 03"));
        st.select_tab(InspectorTab::Gates);
        for (w, h) in [(64, 12), (80, 24), (108, 26), (120, 36)] {
            let buf = frame(&st, w, h, &theme);
            let r = rows(&buf);
            assert!(
                r[1].contains("New jobs must wait") || r[1].contains("Measure Colab usage"),
                "{w}x{h}\n{}",
                r.join("\n")
            );
            // The verdict row uses the red focus ink.
            let x = r[1]
                .chars()
                .position(|c| c == '▸')
                .unwrap_or_else(|| panic!("missing marker")) as u16;
            assert_eq!(buf[(buf.area.x + x, 1)].fg, theme.palette.red);
        }
        let wide = rows(&frame(&st, 120, 36, &theme));
        assert!(wide[1].contains("New jobs must wait · Measure Colab usage for 10 minutes."));
    }

    #[test]
    fn narrow_footer_keeps_theme_and_viz_keys_with_their_values() {
        for name in [
            ThemeName::TokyoNight,
            ThemeName::Catppuccin,
            ThemeName::Dayfox,
        ] {
            let theme = Theme::from_name(name, false);
            for viz in VizStyle::ALL {
                let mut st = fixtures::demo("04").unwrap_or_else(|| panic!("missing demo 04"));
                st.viz_style = viz;
                let r = rows(&frame(&st, 88, 22, &theme));
                let last = r.last().unwrap_or_else(|| panic!("missing footer"));
                assert!(
                    last.contains(&format!("T {}", name.label()))
                        && last.contains(&format!("g {}", viz.label()))
                        && last.contains("q Quit"),
                    "{last}"
                );
            }
        }
    }
}
