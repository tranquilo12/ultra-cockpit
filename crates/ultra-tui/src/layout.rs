//! Screen geometry for the status, task and command rows.
use ratatui::layout::Rect;

/// The smallest layout must show both complete job IDs and the stop controls.
pub const MIN_WIDTH: u16 = 64;
pub const MIN_HEIGHT: u16 = 12;

pub const fn fits(width: u16, height: u16) -> bool {
    width >= MIN_WIDTH && height >= MIN_HEIGHT
}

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

/// A remote terminal can expose only the left part of its reported grid.
pub(crate) fn viewport(mut area: Rect, width: Option<u16>) -> Rect {
    if let Some(limit) = width {
        area.width = area.width.min(limit);
    }
    area
}

/// All pages share these bounds. Neither tab selection nor a height-only
/// resize can change the side margins or the width of a row.
pub const MAX_PAGE_WIDTH: u16 = 112;
pub const MAX_PAGE_HEIGHT: u16 = 24;

pub fn page(area: Rect) -> Rect {
    let margin = if area.width < 80 { 1 } else { 2 };
    Rect::new(
        area.x + margin,
        area.y,
        area.width.saturating_sub(2 * margin).min(MAX_PAGE_WIDTH),
        area.height.min(MAX_PAGE_HEIGHT),
    )
}
