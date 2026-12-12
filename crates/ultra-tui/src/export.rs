//! Cell-accurate HTML preview exporter for `ratatui::buffer::Buffer`.
//!
//! Renders actual `TestBackend` terminal cells (symbol, foreground, background, bold,
//! underline, reversed) into a self-contained Edward Tufte HTML card so operators and
//! automated QA can visually inspect exact `ratatui` frames in dark and light themes.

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

fn color_to_css(color: Color, profile: ThemeProfile, is_bg: bool) -> &'static str {
    match color {
        Color::Reset => match (profile, is_bg) {
            (ThemeProfile::Dark, false) => "#e6e4df",
            (ThemeProfile::Dark, true) => "#141618",
            (ThemeProfile::Light, false) => "#1f2328",
            (ThemeProfile::Light, true) => "#faf8f4",
            (ThemeProfile::Mono, false) => "#e6e4df",
            (ThemeProfile::Mono, true) => "#141618",
        },
        Color::Indexed(249) => "#9aa0a6",
        Color::Indexed(240) => "#5c636a",
        Color::Indexed(250) => "#c8c4bc",
        Color::Indexed(72) => "#5fb39a",
        Color::Indexed(23) => "#1f5f4e",
        Color::Indexed(179) => "#d7a959",
        Color::Indexed(130) => "#9a5b13",
        Color::Indexed(203) => "#e06c64",
        Color::Indexed(124) => "#a82424",
        _ => match (profile, is_bg) {
            (ThemeProfile::Light, false) => "#1f2328",
            (ThemeProfile::Light, true) => "#faf8f4",
            (_, false) => "#e6e4df",
            (_, true) => "#141618",
        },
    }
}

/// Convert a rendered `ratatui::Buffer` into an HTML `<pre>` block preserving exact cell styles.
pub fn buffer_to_html_preview(
    title: &str,
    buf: &Buffer,
    profile: ThemeProfile,
) -> String {
    let area = buf.area;
    let base_bg = color_to_css(Color::Reset, profile, true);
    let base_fg = color_to_css(Color::Reset, profile, false);

    let mut rows_html = String::new();
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            let cell = &buf[(x, y)];
            let sym = cell.symbol();
            let reversed = cell.modifier.contains(Modifier::REVERSED);
            let fg_c = if reversed { cell.bg } else { cell.fg };
            let bg_c = if reversed { cell.fg } else { cell.bg };
            let fg = color_to_css(fg_c, profile, reversed);
            let bg = color_to_css(bg_c, profile, !reversed);
            let bold = cell.modifier.contains(Modifier::BOLD);
            let underline = cell.modifier.contains(Modifier::UNDERLINED);
            let needs_span = fg != base_fg || bg != base_bg || bold || underline;
            let escaped = escape_html(sym);
            if needs_span {
                let mut css = format!("color:{fg};");
                if bg != base_bg {
                    css.push_str(&format!("background:{bg};"));
                }
                if bold {
                    css.push_str("font-weight:700;");
                }
                if underline {
                    css.push_str("text-decoration:underline;");
                }
                rows_html.push_str(&format!("<span style=\"{css}\">{escaped}</span>"));
            } else {
                rows_html.push_str(&escaped);
            }
        }
        rows_html.push('\n');
    }

    let font_px = if area.width >= 120 { "8.8px" } else { "10px" };
    format!(
        "<div class=\"term-frame\" data-theme=\"{theme}\" style=\"background:{base_bg};color:{base_fg};padding:10px 12px;border-radius:6px;border:1px solid var(--border);margin-bottom:12px;\">\
         <div style=\"font-family:var(--font-sans);font-size:11px;letter-spacing:0.04em;text-transform:uppercase;opacity:0.75;margin-bottom:6px;\">{title} ({w}x{h} · {theme})</div>\
         <pre style=\"margin:0;font-family:ui-monospace,SFMono-Regular,Menlo,Monaco,monospace;font-size:{font_px};line-height:1.25;white-space:pre;overflow-x:auto;\">{rows_html}</pre>\
         </div>",
        title = escape_html(title),
        w = area.width,
        h = area.height,
        theme = profile.as_str(),
    )
}
