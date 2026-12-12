//! Responsive geometry engine using BOTH terminal width and height.
//!
//! - `Compact`  (`< 80` cols OR `< 24` rows): emergency-preserving compact mode (never blank!)
//! - `Narrow`   (`80×24` / `< 108` cols): single-column explicit row budget
//! - `Standard` (`120×36` / `108..148` cols): 52-col operational pane + 1-col rule + right inspector
//! - `Wide`     (`160×48` / `>= 148` cols): expanded evidence & full owner/gate tables

use ratatui::layout::{Constraint, Direction, Layout, Rect};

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

pub struct SplitAreas {
    pub header: Rect,
    pub body: Rect,
    pub footer: Rect,
}

pub fn split_chrome(area: Rect) -> SplitAreas {
    let header_h = if area.height >= 10 { 2 } else { 1 };
    let footer_h = if area.height >= 6 { 1 } else { 0 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h),
            Constraint::Min(1),
            Constraint::Length(footer_h),
        ])
        .split(area);
    SplitAreas {
        header: chunks[0],
        body: chunks[1],
        footer: chunks[2],
    }
}

pub struct TwoColumnAreas {
    pub left: Rect,
    pub divider: Rect,
    pub right: Rect,
}

/// Split standard (`120×36`) or wide (`160×48`) body into operational left pane + 1-cell rule + inspector right pane.
pub fn split_two_columns(body: Rect, mode: LayoutMode) -> TwoColumnAreas {
    let left_w = match mode {
        LayoutMode::Wide => 56.min(body.width.saturating_sub(20)),
        _ => 52.min(body.width.saturating_sub(20)),
    };
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(left_w),
            Constraint::Length(1),
            Constraint::Min(10),
        ])
        .split(body);
    TwoColumnAreas {
        left: cols[0],
        divider: cols[1],
        right: cols[2],
    }
}
