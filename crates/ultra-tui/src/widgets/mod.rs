mod allowances;
mod checks;
mod dashboard;
mod focus;
mod footer;
mod header;
mod inspector;
mod kill_modal;
mod leases;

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
    used: u16,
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
        self.used = self.used.max(y + 1);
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
    fn meter(&mut self, y: u16, x: u16, width: u16, n: i64, max: i64, style: Style) {
        let cells = if max > 0 {
            (i128::from(n.clamp(0, max)) * i128::from(width) / i128::from(max)) as u16
        } else {
            0
        };
        let ink = if self.theme.glyphs.ascii_only {
            "="
        } else {
            "━"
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
) {
    let mut area = frame.area();
    if layout::fits(area.width, area.height) {
        area = page(area);
    }
    area.width = area.width.min(76);
    let mut p = Panel {
        area,
        buf: frame.buffer_mut(),
        theme,
        focus: theme.hold(),
        used: 0,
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
    let area = frame.area();
    if area.is_empty() {
        return;
    }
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
        used: 0,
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
    let dashboard = state.active_tab == InspectorTab::Overview
        && !state.show_diagnostics
        && !state.offline()
        && !matches!(state.kill_flow, KillFlowState::ConfirmTarget(_));
    let mut full = page(area);
    let available = area.width - 2 * (full.x - area.x);
    if dashboard && area.width >= 96 {
        full.width = available.min(134);
    } else if state.active_tab == InspectorTab::Jobs {
        full.width = available.min(112);
    }
    pane.area = full;
    if matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)) && !state.offline() {
        kill_modal::render(&mut pane, state);
        return;
    }
    header::navigation(&mut pane, state);
    if dashboard {
        dashboard::render(&mut pane, state);
        return;
    }
    let home = state.active_tab == InspectorTab::Overview;
    // Save blank rows first. Keep eight rows for the two-job detail view.
    let mut start = if full.height < 15 { 1 } else { 2 };
    let footer_rows = (full.height - layout::MIN_HEIGHT + 1).min(3);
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
            pane.indent(start, &notice.reason, theme.body());
            start += 1;
        }
        if full.height >= 20 && !(home && notice.check) {
            start += 1;
        }
    }
    pane.area.y += start;
    pane.area.height -= start + footer_rows;
    pane.used = 0;
    match state.active_tab {
        InspectorTab::Overview => focus::render(&mut pane, state),
        InspectorTab::Jobs => leases::render(&mut pane, state),
        InspectorTab::Budget => allowances::render(&mut pane, state),
        InspectorTab::Gates => checks::render(&mut pane, state, notice.check),
        InspectorTab::Help => footer::help(&mut pane, state),
        _ => inspector::render(&mut pane, state),
    }
    let end = (start + pane.used + 1).min(full.height - footer_rows);
    pane.area = Rect::new(full.x, full.y + end, full.width, footer_rows);
    footer::render(&mut pane, state);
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
