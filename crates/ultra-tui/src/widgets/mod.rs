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
    // Both Home and System align their panes to this divider.
    fn columns(&mut self, start: u16, end: u16) -> (Rect, Rect) {
        debug_assert!(self.w() >= 84);
        let gap = if self.w() >= 100 { 5 } else { 3 };
        let left = ((self.w() - gap) / 2).max(41);
        for row in start..end {
            self.text(
                row,
                left + gap / 2,
                1,
                self.theme.glyphs.v_rule,
                self.theme.rule(),
            );
        }
        let right = left + gap;
        (
            Rect {
                width: left,
                ..self.area
            },
            Rect {
                x: self.area.x + right,
                width: self.w() - right,
                ..self.area
            },
        )
    }

    fn highlight(&mut self, y: u16, rows: u16) {
        let height = rows.min(self.h().saturating_sub(y));
        if height > 0 {
            let band = Rect::new(self.area.x, self.area.y + y, self.w(), height);
            self.buf.set_style(band, self.theme.selected_row());
        }
    }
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
            self.theme.secondary(),
        );
    }
    fn meter(&mut self, y: u16, x: u16, width: u16, n: i64, max: i64, style: Style) {
        let cells = if max > 0 {
            (i128::from(n.clamp(0, max)) * i128::from(width) / i128::from(max)) as u16
        } else {
            0
        };
        let ink = if self.theme.glyphs.ascii_only {
            "="
        } else {
            "▮"
        };
        self.text(y, x, cells, ink.repeat(cells as usize), style);
        self.text(
            y,
            x + cells,
            width - cells,
            self.theme.glyphs.h_rule.repeat((width - cells) as usize),
            self.theme.rule(),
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
        p.line(0, "ULTRA  /  Checking local service", theme.heading());
        p.line(1, "q Quit", theme.body());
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
    let focus = if state.is_emergency_active() || state.admission().0 != AdmissionBannerState::Allow
    {
        theme.hold()
    } else {
        theme.accent(false)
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
    let footer_rows = (full.height - layout::MIN_HEIGHT + 1).min(3);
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

fn draw_page(pane: &mut Panel<'_>, state: &AppState, height: u16) {
    let home = state.active_tab == InspectorTab::Overview;
    // Save blank rows first. Keep eight rows for the two-job detail view.
    let mut start = if height < 15 { 1 } else { 2 };
    let notice = header::notice(state);
    if home
        || (state.admission().0 != AdmissionBannerState::Allow
            && !(notice.check && state.active_tab == InspectorTab::Gates))
    {
        pane.action(start, &notice.action);
        start += 1;
        if home
            || state.offline()
            || state.snapshot.colab_socket_evidence
                == ultra_contract::SocketEvidenceState::Violation
            || state.missing_release()
            || state.snapshot.reconciliation_pending
        {
            pane.indent(start, &notice.reason, pane.theme.body());
            start += 1;
        }
        if height >= 20 && !(home && notice.check) {
            start += 1;
        }
    }
    pane.area.y += start;
    pane.area.height -= start;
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
