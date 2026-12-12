//! Four sizes share a stable status line, task area and command line.
use ratatui::layout::Rect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    Compact,
    Narrow,
    Standard,
    Wide,
}

pub fn choose_layout_mode(area: Rect) -> LayoutMode {
    if area.width < 80 || area.height < 24 {
        LayoutMode::Compact
    } else if area.width < 108 || area.height < 30 {
        LayoutMode::Narrow
    } else if area.width < 148 {
        LayoutMode::Standard
    } else {
        LayoutMode::Wide
    }
}

pub struct Grid {
    pub page: Rect,
    pub leases: Rect,
    pub left: Rect,
    pub right: Rect,
    pub footer: Rect,
}

impl Grid {
    pub fn new(area: Rect) -> Self {
        let mode = choose_layout_mode(area);
        let (margin, start, rows, foot) = match mode {
            LayoutMode::Compact => (1, 3, 4, 2),
            LayoutMode::Narrow => (2, 4, 5, 2),
            LayoutMode::Standard => (3, 6, 7, 3),
            LayoutMode::Wide => (5, 7, 8, 3),
        };
        let page = Rect::new(
            area.x + margin,
            area.y,
            area.width.saturating_sub(margin * 2),
            area.height,
        );
        let leases = Rect::new(page.x, page.y + start, page.width, rows);
        let footer = Rect::new(page.x, page.bottom() - foot, page.width, foot);
        let y = leases.bottom();
        let h = footer.y.saturating_sub(y);
        let (left, right) = if matches!(mode, LayoutMode::Standard | LayoutMode::Wide) {
            let gap = if mode == LayoutMode::Wide { 8 } else { 5 };
            let w = (page.width - gap) * 45 / 100;
            (
                Rect::new(page.x, y, w, h),
                Rect::new(page.x + w + gap, y, page.width - w - gap, h),
            )
        } else {
            let full = Rect::new(page.x, y, page.width, h);
            (full, full)
        };
        Self {
            page,
            leases,
            left,
            right,
            footer,
        }
    }
}
