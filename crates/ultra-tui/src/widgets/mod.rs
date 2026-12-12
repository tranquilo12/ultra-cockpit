mod allowances;
mod focus;
mod footer;
mod header;
mod inspector;
mod kill_modal;
mod leases;

use crate::{AppState, InspectorTab, KillFlowState, Theme, layout::Grid, truncate_cells};
use ratatui::{Frame, buffer::Buffer, layout::Rect, style::Style};
use ultra_contract::AdmissionBannerState;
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
pub fn draw_no_record(frame: &mut Frame, theme: &Theme, fetching: bool) {
    let mut area = frame.area();
    if area.width >= 64 && area.height >= 16 {
        area = Grid::new(area).page;
    }
    area.width = area.width.min(76);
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
    p.line(0, "ULTRA  /  OFFLINE   Read only", p.focus);
    p.line(1, "Reconnect to the local service.", theme.heading());
    p.line(2, "No record available. Job status unknown.", theme.body());
    p.rule(3);
    p.line(4, "r Retry    q Quit", theme.body());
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
    };
    if area.width < 64 || area.height < 16 {
        pane.line(
            0,
            format!(
                "NEW COLAB JOB   {:?}  {}",
                state.admission().0,
                state.admission().1
            ),
            focus,
        );
        pane.line(1, "Resize to 64 x 16.  Esc cancel   q quit", theme.body());
        return;
    }
    let grid = Grid::new(area);
    pane.area = grid.page;
    let message = header::message(state);
    if focus::render(&mut pane, state, &message) {
        return;
    }
    pane.area.height = grid.leases.y - grid.page.y;
    header::render(&mut pane, state, message);
    pane.area = grid.leases;
    leases::render(&mut pane, state);
    let dual = grid.left != grid.right;
    if dual {
        pane.area = grid.left;
        allowances::render(&mut pane, state);
    }
    pane.area = grid.right;
    if matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)) {
        kill_modal::render(&mut pane, state);
    } else if state.active_tab == InspectorTab::Overview {
        inspector::overview(&mut pane, state, dual);
    } else {
        inspector::render(&mut pane, state);
    }
    pane.area = grid.footer;
    footer::render(&mut pane, state);
}

fn clock(t: i64) -> String {
    let s = t.rem_euclid(86400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}
