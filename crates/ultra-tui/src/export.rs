//! Cell-accurate HTML preview exporter for `ratatui::buffer::Buffer`.
//!
//! Renders actual `TestBackend` terminal cells (symbol, foreground, background, bold,
//! underline, reversed) into a self-contained Edward Tufte HTML card so operators and
//! automated QA can visually inspect exact `ratatui` frames in dark and light themes.

use std::borrow::Cow;

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use crate::theme::ThemeProfile;

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn color_to_css(color: Color, profile: ThemeProfile, is_bg: bool) -> Cow<'static, str> {
    let css = match color {
        Color::Rgb(r, g, b) => return Cow::Owned(format!("#{r:02x}{g:02x}{b:02x}")),
        // Reset matches each profile's default palette (Tokyo Night / Dayfox).
        Color::Reset => match (profile, is_bg) {
            (ThemeProfile::Dark, false) => "#c0caf5",
            (ThemeProfile::Dark, true) => "#1a1b26",
            (ThemeProfile::Light, false) => "#3d2b5a",
            (ThemeProfile::Light, true) => "#f6f2ee",
            (ThemeProfile::Mono, false) => "#e6e4df",
            (ThemeProfile::Mono, true) => "#141618",
        },
        Color::Indexed(249) => "#9aa0a6",
        Color::Indexed(240) => "#5c636a",
        Color::Indexed(250) => "#c8c4bc",
        Color::Indexed(111) => "#87afff",
        Color::Indexed(25) => "#005faf",
        Color::Indexed(235) => "#262626",
        Color::Indexed(254) => "#e4e4e4",
        Color::Indexed(179) => "#d7a959",
        Color::Indexed(130) => "#9a5b13",
        Color::Indexed(203) => "#e06c64",
        Color::Indexed(124) => "#a82424",
        _ => return color_to_css(Color::Reset, profile, is_bg),
    };
    Cow::Borrowed(css)
}

/// Line, block and Braille glyphs carry their own weight. A bold fallback font can
/// double their width and break the cell grid.
fn keeps_regular_weight(sym: &str) -> bool {
    sym.chars().all(|c| {
        matches!(c as u32,
            0x2500..=0x257F // Box Drawing
            | 0x2580..=0x259F // Block Elements
            | 0x2800..=0x28FF // Braille Patterns
        )
    }) && !sym.is_empty()
}

/// True for one Braille Patterns glyph (`U+2800..=U+28FF`).
fn is_braille(sym: &str) -> bool {
    let mut chars = sym.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if ('\u{2800}'..='\u{28FF}').contains(&c))
}

/// Convert a rendered `ratatui::Buffer` into an HTML `<pre>` block preserving exact cell styles.
///
/// A monospace font often has no Braille glyphs. The browser then uses a fallback font
/// whose Braille advance is wider than one cell, and each row drifts right. Each Braille
/// glyph therefore goes in its own `inline-block` box of exactly `1ch`, so a row keeps
/// the same width as the terminal grid.
pub fn buffer_to_html_preview(title: &str, buf: &Buffer, profile: ThemeProfile) -> String {
    let area = buf.area;
    let base_bg = color_to_css(Color::Reset, profile, true);
    let base_fg = color_to_css(Color::Reset, profile, false);

    let mut html = String::new();
    for y in area.top()..area.bottom() {
        let mut skip = 0;
        let mut last = String::new();
        for x in area.left()..area.right() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let cell = &buf[(x, y)];
            let sym = cell.symbol();
            skip = unicode_width::UnicodeWidthStr::width(sym).saturating_sub(1);
            let reverse = cell.modifier.contains(Modifier::REVERSED);
            let (fg, bg) = if reverse {
                (
                    color_to_css(cell.bg, profile, true),
                    color_to_css(cell.fg, profile, false),
                )
            } else {
                (
                    color_to_css(cell.fg, profile, false),
                    color_to_css(cell.bg, profile, true),
                )
            };
            let mut style = String::new();
            if fg != base_fg {
                style.push_str(&format!("color:{fg};"))
            }
            if bg != base_bg {
                style.push_str(&format!("background:{bg};"))
            }
            // The line weight is part of the glyph. A bold fallback can double its width.
            if cell.modifier.contains(Modifier::BOLD) && !keeps_regular_weight(sym) {
                style.push_str("font-weight:700;")
            }
            if cell.modifier.contains(Modifier::UNDERLINED) {
                style.push_str("text-decoration:underline;")
            }
            if is_braille(sym) {
                if !last.is_empty() {
                    html.push_str("</span>");
                    last.clear();
                }
                html.push_str(&format!(
                    r#"<span style="display:inline-block;width:1ch;text-align:center;line-height:1;{style}">{sym}</span>"#
                ));
                continue;
            }
            if style != last {
                if !last.is_empty() {
                    html.push_str("</span>");
                }
                if !style.is_empty() {
                    html.push_str(&format!(r#"<span style="{style}">"#));
                }
                last = style;
            }
            html.push_str(&escape_html(sym));
        }
        if !last.is_empty() {
            html.push_str("</span>");
        }
        html.push('\n');
    }
    format!(
        r#"<pre aria-label="{}" data-theme="{}" data-width="{}" style="background:{base_bg};color:{base_fg}">{html}</pre>"#,
        escape_html(title),
        profile.as_str(),
        area.width
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{layout::Rect, style::Style};
    #[test]
    fn meter_strokes_do_not_use_wide_bold_fallback_fonts() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 1));
        buf.set_string(0, 0, "━━│─", Style::default().add_modifier(Modifier::BOLD));
        let html = buffer_to_html_preview("chart", &buf, ThemeProfile::Dark);
        assert!(!html.contains("font-weight:700;"));
    }

    #[test]
    fn wide_characters_and_markup_keep_their_cell_positions() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 1));
        buf.set_string(0, 0, "文<&AB", Style::default());
        let html = buffer_to_html_preview("x", &buf, ThemeProfile::Mono);
        assert!(html.contains("文&lt;&amp;AB"));
    }

    #[test]
    fn rgb_cells_export_as_hex_and_panel_glyphs_stay_regular_weight() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 8, 1));
        let style = Style::default()
            .fg(Color::Rgb(0x7a, 0xa2, 0xf7))
            .bg(Color::Rgb(0x1a, 0x1b, 0x26))
            .add_modifier(Modifier::BOLD);
        buf.set_string(0, 0, "╭─╮╰╯⣿▊A", style);
        let html = buffer_to_html_preview("panel", &buf, ThemeProfile::Dark);
        assert!(html.contains("color:#7aa2f7;"), "{html}");
        assert!(html.contains("╭─╮╰╯</span>"), "{html}");
        assert!(
            html.contains(">⣿</span><span style=\"color:#7aa2f7;\">▊"),
            "{html}"
        );
        // Only the trailing letter is bold.
        assert_eq!(html.matches("font-weight:700;").count(), 1, "{html}");
        assert!(html.contains("font-weight:700;\">A"), "{html}");
    }

    #[test]
    fn braille_glyphs_take_exactly_one_cell_in_the_browser() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 1));
        let ink = Style::default()
            .fg(Color::Rgb(0x9e, 0xce, 0x6a))
            .add_modifier(Modifier::BOLD);
        buf.set_string(0, 0, "a⣿⡀", ink);
        buf.set_string(3, 0, "⠁b", Style::default());
        let html = buffer_to_html_preview("arc", &buf, ThemeProfile::Dark);
        let cell = "display:inline-block;width:1ch;text-align:center;line-height:1;";
        // Every Braille glyph has its own fixed-width box, colored ones and plain ones.
        assert_eq!(html.matches(cell).count(), 3, "{html}");
        assert!(
            html.contains(&format!(r#"<span style="{cell}color:#9ece6a;">⣿</span>"#)),
            "{html}"
        );
        assert!(
            html.contains(&format!(r#"<span style="{cell}">⠁</span>b"#)),
            "{html}"
        );
        // Braille stays regular weight; only the letter `a` is bold.
        assert_eq!(html.matches("font-weight:700;").count(), 1, "{html}");
        // The open run closes before a Braille box, so no span nests in another.
        assert_eq!(
            html.matches("<span").count(),
            html.matches("</span>").count()
        );
        let mono = buffer_to_html_preview("arc", &buf, ThemeProfile::Mono);
        assert_eq!(mono.matches(cell).count(), 3, "{mono}");
    }
}
