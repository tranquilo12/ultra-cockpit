//! Orbit panel chrome: rounded boxes, inline titles and bottom-border badges.
//!
//! ```text
//! ╭─ Jobs ───────────────────── 2 running ─╮
//! │                                        │
//! ╰─ [Enter] Zoom · [K] Stop ──────────────╯
//! ```
//!
//! `--ascii` draws `+ - |`. All text goes through `truncate_cells`, so titles keep the
//! control filtering, grapheme clipping and ASCII fallback of every other string.

use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use ultra_contract::AdmissionBannerState;
use unicode_width::UnicodeWidthStr;

use crate::{Theme, truncate_cells};

/// Everything that describes one panel frame. `Default` gives an untitled, calm panel.
#[derive(Debug, Clone, Copy, Default)]
pub struct PanelSpec<'a> {
    /// Left title in the top border.
    pub title: &'a str,
    /// Right-aligned note in the top border (dropped first when space is short).
    pub right_title: Option<&'a str>,
    /// Left badge in the bottom border, such as `[Enter] Zoom · [K] Stop`.
    pub badge_left: Option<&'a str>,
    /// Right badge in the bottom border (dropped before the left badge).
    pub badge_right: Option<&'a str>,
    /// Keyboard focus: accent border and title.
    pub focused: bool,
    /// `Hold` paints a yellow border, `Blocked` a red border, focused or not.
    pub alert: Option<AdmissionBannerState>,
    /// Suppress the navigation accent in titles and badges.
    pub emergency: bool,
}

struct Glyphs {
    tl: &'static str,
    tr: &'static str,
    bl: &'static str,
    br: &'static str,
    h: &'static str,
    v: &'static str,
}

const ROUNDED: Glyphs = Glyphs {
    tl: "╭",
    tr: "╮",
    bl: "╰",
    br: "╯",
    h: "─",
    v: "│",
};
const ASCII: Glyphs = Glyphs {
    tl: "+",
    tr: "+",
    bl: "+",
    br: "+",
    h: "-",
    v: "|",
};

/// Fill `area` with the theme background. No-op on `Mono`, so the terminal default shows.
pub fn paint_backdrop(buf: &mut Buffer, area: Rect, theme: &Theme) {
    let area = area.intersection(buf.area);
    if let Some(style) = theme.canvas()
        && !area.is_empty()
    {
        buf.set_style(area, style);
    }
}

/// Write one symbol if the cell exists.
pub(crate) fn put(buf: &mut Buffer, x: u16, y: u16, symbol: &str, style: Style) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol(symbol).set_style(style);
    }
}

/// Write sanitized text clipped to `max` cells and to the buffer. Returns the cells used.
pub(crate) fn put_text(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max: u16,
    text: &str,
    style: Style,
    ascii_only: bool,
) -> u16 {
    let area = buf.area;
    if y < area.top() || y >= area.bottom() || x < area.left() || x >= area.right() {
        return 0;
    }
    let max = max.min(area.right() - x);
    if max == 0 {
        return 0;
    }
    let text = truncate_cells(text, max as usize, ascii_only);
    let width = (text.width() as u16).min(max);
    buf.set_stringn(x, y, &text, max as usize, style);
    width
}

/// Draw a rounded panel and return its interior.
///
/// The whole `area` is cleared first and, on color profiles, filled with `theme.bg`.
/// Areas narrower or shorter than 2 cells get the fill only and are returned unchanged.
pub fn render_panel(buf: &mut Buffer, area: Rect, spec: &PanelSpec<'_>, theme: &Theme) -> Rect {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return area;
    }
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.reset();
            }
        }
    }
    paint_backdrop(buf, area, theme);
    if area.width < 2 || area.height < 2 {
        return area;
    }

    let ascii = theme.glyphs.ascii_only;
    let g = if ascii { &ASCII } else { &ROUNDED };
    // An emergency without its own alert color still suppresses the focus accent.
    let calm = spec.alert.is_none_or(|a| a == AdmissionBannerState::Allow);
    let border = if spec.focused && spec.emergency && calm {
        theme.heading()
    } else {
        theme.panel_border(spec.focused, spec.alert)
    };
    let (left, right, top, bottom) = (area.left(), area.right() - 1, area.top(), area.bottom() - 1);

    for x in left + 1..right {
        put(buf, x, top, g.h, border);
        put(buf, x, bottom, g.h, border);
    }
    for y in top + 1..bottom {
        put(buf, left, y, g.v, border);
        put(buf, right, y, g.v, border);
    }
    put(buf, left, top, g.tl, border);
    put(buf, right, top, g.tr, border);
    put(buf, left, bottom, g.bl, border);
    put(buf, right, bottom, g.br, border);

    // `╭─ ` + text + ` ` … ` ` + text + ` ─╮`: keep two border cells at each end.
    let room = area.width.saturating_sub(4);
    let title_style = theme.panel_title(spec.focused, spec.emergency);
    let used = inline_label(buf, left + 2, top, room, spec.title, title_style, ascii);
    if let Some(note) = spec.right_title {
        inline_right(
            buf,
            right - 1,
            top,
            room.saturating_sub(used + 1),
            note,
            theme.secondary(),
            ascii,
        );
    }

    let badge_style = if spec.focused {
        theme.panel_title(true, spec.emergency)
    } else {
        theme.secondary()
    };
    let used = spec.badge_left.map_or(0, |b| {
        inline_label(buf, left + 2, bottom, room, b, badge_style, ascii)
    });
    if let Some(badge) = spec.badge_right {
        inline_right(
            buf,
            right - 1,
            bottom,
            room.saturating_sub(used + 1),
            badge,
            badge_style,
            ascii,
        );
    }

    Rect::new(left + 1, top + 1, area.width - 2, area.height - 2)
}

/// Write ` text ` starting at `x` when at least one text cell fits. Returns cells used.
fn inline_label(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    room: u16,
    text: &str,
    style: Style,
    ascii: bool,
) -> u16 {
    let text = text.trim();
    if text.is_empty() || room < 3 {
        return 0;
    }
    put(buf, x, y, " ", style);
    let n = put_text(buf, x + 1, y, room - 2, text, style, ascii);
    put(buf, x + 1 + n, y, " ", style);
    n + 2
}

/// Write ` text ` ending just before `end`, only when the whole text fits in `room`.
fn inline_right(
    buf: &mut Buffer,
    end: u16,
    y: u16,
    room: u16,
    text: &str,
    style: Style,
    ascii: bool,
) {
    let text = truncate_cells(text.trim(), usize::from(room), ascii);
    let width = text.width() as u16;
    if text.is_empty() || width + 2 > room {
        return;
    }
    let x = end - width - 2;
    inline_label(buf, x, y, width + 2, &text, style, ascii);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ThemeProfile;
    use ratatui::style::{Color, Modifier};

    fn row(buf: &Buffer, y: u16) -> String {
        (buf.area.left()..buf.area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn rounded_panel_with_titles_and_badges() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 4));
        let theme = Theme::new(ThemeProfile::Dark, false);
        let spec = PanelSpec {
            title: "Jobs",
            right_title: Some("2 running"),
            badge_left: Some("[Enter] Zoom · [K] Stop"),
            focused: true,
            ..PanelSpec::default()
        };
        let area = buf.area;
        let inner = render_panel(&mut buf, area, &spec, &theme);
        assert_eq!(inner, Rect::new(1, 1, 38, 2));
        assert_eq!(row(&buf, 0), "╭─ Jobs ─────────────────── 2 running ─╮");
        assert_eq!(row(&buf, 1), format!("│{}│", " ".repeat(38)));
        assert_eq!(row(&buf, 3), "╰─ [Enter] Zoom · [K] Stop ────────────╯");
        assert_eq!(buf[(0, 0)].fg, theme.palette.accent);
        assert_eq!(buf[(5, 1)].bg, theme.palette.bg);
    }

    #[test]
    fn ascii_panel_is_pure_ascii_and_sanitizes_titles() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 24, 3));
        let theme = Theme::new(ThemeProfile::Light, true);
        let spec = PanelSpec {
            title: "Usage\x1b[31m é",
            right_title: Some("very long right title"),
            ..PanelSpec::default()
        };
        let area = buf.area;
        render_panel(&mut buf, area, &spec, &theme);
        let text: String = (0..3).map(|y| row(&buf, y)).collect();
        assert!(text.is_ascii(), "{text}");
        assert!(row(&buf, 0).starts_with("+- Usage"), "{text}");
        assert!(
            !text.contains("very long"),
            "right title must drop when it cannot fit"
        );
    }

    #[test]
    fn alerts_override_focus_and_mono_stays_reset() {
        let dark = Theme::new(ThemeProfile::Dark, false);
        let mut buf = Buffer::empty(Rect::new(0, 0, 12, 3));
        let spec = PanelSpec {
            title: "Rate",
            focused: true,
            alert: Some(AdmissionBannerState::Blocked),
            emergency: true,
            ..PanelSpec::default()
        };
        let area = buf.area;
        render_panel(&mut buf, area, &spec, &dark);
        assert_eq!(buf[(0, 0)].fg, dark.palette.red);
        assert!(buf.content.iter().all(|c| c.fg != dark.palette.accent));

        // A stop request in flight is an emergency while admission still says Allow.
        for alert in [None, Some(AdmissionBannerState::Allow)] {
            let spec = PanelSpec { alert, ..spec };
            let area = buf.area;
            render_panel(&mut buf, area, &spec, &dark);
            assert!(buf.content.iter().all(|c| c.fg != dark.palette.accent));
            assert_eq!(buf[(0, 0)].fg, dark.palette.text);
        }

        let mono = Theme::new(ThemeProfile::Mono, false);
        let mut buf = Buffer::empty(Rect::new(0, 0, 12, 3));
        let area = buf.area;
        render_panel(&mut buf, area, &spec, &mono);
        for c in &buf.content {
            assert_eq!((c.fg, c.bg), (Color::Reset, Color::Reset));
            assert!(!c.modifier.contains(Modifier::DIM));
        }
    }

    #[test]
    fn degenerate_areas_never_panic() {
        let theme = Theme::new(ThemeProfile::Dark, false);
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 5));
        let spec = PanelSpec {
            title: "Title",
            right_title: Some("R"),
            badge_left: Some("B"),
            badge_right: Some("C"),
            ..PanelSpec::default()
        };
        for area in [
            Rect::new(0, 0, 0, 0),
            Rect::new(0, 0, 1, 1),
            Rect::new(0, 0, 2, 2),
            Rect::new(0, 0, 3, 5),
            Rect::new(8, 3, 30, 30),
            Rect::new(50, 50, 4, 4),
        ] {
            let inner = render_panel(&mut buf, area, &spec, &theme);
            assert!(inner.intersection(buf.area) == inner || inner.is_empty());
        }
    }

    #[test]
    fn backdrop_is_a_noop_on_mono() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 2));
        let area = buf.area;
        paint_backdrop(&mut buf, area, &Theme::new(ThemeProfile::Mono, false));
        assert!(buf.content.iter().all(|c| c.bg == Color::Reset));
        let dark = Theme::new(ThemeProfile::Dark, false);
        paint_backdrop(&mut buf, Rect::new(0, 0, 99, 99), &dark);
        assert!(buf.content.iter().all(|c| c.bg == dark.palette.bg));
    }
}
