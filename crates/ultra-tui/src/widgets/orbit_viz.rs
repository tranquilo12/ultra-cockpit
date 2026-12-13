//! Orbit visualizations: Braille arc gauges, thin track meters and sub-cell history graphs.
//!
//! Every primitive:
//! - clips to the buffer and accepts empty or off-screen areas;
//! - treats NaN and out-of-range ratios as 0 or clamps them;
//! - emits ASCII only when `ascii_only` is set;
//! - emits `Color::Reset` only on `Mono` (fill and track then differ by glyph, not color).

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
};
use unicode_width::UnicodeWidthStr;

use super::chrome::{put, put_text};
use crate::{Theme, theme::blend, truncate_cells};

/// Operator-selectable look for meters and graphs (`g` key).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VizStyle {
    /// Braille arcs for gauges, Braille dots for meters and graphs.
    #[default]
    ArcBraille,
    /// Eighth-block bars and block-column graphs.
    Blocks,
    /// Thin `━`/`─` tracks and Braille graphs.
    Tracks,
}

impl VizStyle {
    pub const ALL: [Self; 3] = [Self::ArcBraille, Self::Blocks, Self::Tracks];

    pub const fn cycle(self) -> Self {
        match self {
            Self::ArcBraille => Self::Blocks,
            Self::Blocks => Self::Tracks,
            Self::Tracks => Self::ArcBraille,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ArcBraille => "Arc",
            Self::Blocks => "Blocks",
            Self::Tracks => "Tracks",
        }
    }
}

const H_EIGHTHS: [&str; 9] = [" ", "▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];
const BRAILLE_EIGHTHS: [&str; 9] = [" ", "⡀", "⡄", "⡆", "⡇", "⣇", "⣧", "⣷", "⣿"];
const V_EIGHTHS: [&str; 9] = [" ", " ", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
const ASCII_QUARTERS: [&str; 5] = [" ", ".", "-", "=", "#"];
/// Dot bits of one Braille cell, `[row][column]`, top row first.
const BRAILLE_BITS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
/// Inner radius of the arc ring, as a fraction of the outer radius.
const RING_INNER: f64 = 0.70;

fn unit(r: f64) -> f64 {
    if r.is_finite() {
        r.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn braille(bits: u8) -> String {
    char::from_u32(0x2800 + u32::from(bits))
        .unwrap_or(' ')
        .to_string()
}

/// Foreground style for a computed color. `Mono` gets bold default ink instead.
fn ink(theme: &Theme, color: Color) -> Style {
    if theme.is_mono() {
        theme.heading()
    } else {
        Style::default().fg(color)
    }
}

/// Semicircular gauge with `label` and `value` in its hollow.
///
/// Uses a 16×4 Braille ring when the area allows, 12×3 when narrow, and falls back to a
/// label row plus a horizontal track when `height < 3`, `width < 12`, or `--ascii`.
/// Arc dots follow `theme.usage_ramp`; `accent_override` paints the fill one color.
pub fn render_arc_gauge(
    buf: &mut Buffer,
    area: Rect,
    label: &str,
    ratio: f64,
    value: &str,
    accent_override: Option<Color>,
    theme: &Theme,
) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    let ratio = unit(ratio);
    let tip = accent_override.unwrap_or_else(|| theme.usage_ramp(ratio));
    let (w, h) = if area.width >= 16 && area.height >= 4 {
        (16, 4)
    } else if area.width >= 12 && area.height >= 3 {
        (12, 3)
    } else {
        (0, 0)
    };
    if w == 0 || theme.glyphs.ascii_only {
        gauge_fallback(buf, area, label, ratio, value, tip, theme);
        return;
    }

    let x0 = area.x + (area.width - w) / 2;
    let (w_px, h_px) = (f64::from(w) * 2.0, f64::from(h) * 4.0);
    let sweep = ratio * 180.0;
    let track = theme.track();
    // Dot-free cells per row; the labels go in the run around the centre.
    let mut empty = vec![vec![true; usize::from(w)]; usize::from(h)];
    for cy in 0..h {
        for cx in 0..w {
            let (mut fill, mut rest, mut ang_sum, mut n) = (0u8, 0u8, 0.0, 0.0);
            for (dy, bits) in BRAILLE_BITS.iter().enumerate() {
                for (dx, bit) in bits.iter().enumerate() {
                    let px = f64::from(cx) * 2.0 + dx as f64 + 0.5;
                    let py = f64::from(cy) * 4.0 + dy as f64 + 0.5;
                    let fx = (px - w_px / 2.0) / (w_px / 2.0);
                    let fy = (h_px - py) / h_px;
                    let r = (fx * fx + fy * fy).sqrt();
                    if !(RING_INNER..=1.0).contains(&r) {
                        continue;
                    }
                    // 0° at the left end of the arc, 180° at the right end.
                    let ang = (-fy).atan2(fx).to_degrees() + 180.0;
                    if ratio > 0.0 && ang <= sweep {
                        fill |= bit;
                        ang_sum += ang;
                        n += 1.0;
                    } else {
                        rest |= bit;
                    }
                }
            }
            let (x, y) = (x0 + cx, area.y + cy);
            if fill != 0 {
                let color =
                    accent_override.unwrap_or_else(|| theme.usage_ramp(ang_sum / n / 180.0));
                put(buf, x, y, &braille(fill), ink(theme, color));
            } else if rest != 0 && !theme.is_mono() {
                put(buf, x, y, &braille(rest), track);
            }
            empty[usize::from(cy)][usize::from(cx)] = fill == 0 && rest == 0;
        }
    }
    let hollow = |cy: u16| -> (u16, u16) {
        let row = &empty[usize::from(cy)];
        let mid = usize::from(w / 2);
        if !row[mid] {
            return (w / 2, w / 2);
        }
        let start = (0..mid).rev().take_while(|&i| row[i]).last().unwrap_or(mid);
        let end = (mid..row.len())
            .take_while(|&i| row[i])
            .last()
            .unwrap_or(mid)
            + 1;
        (start as u16, end as u16)
    };

    let value_style = if theme.is_mono() {
        theme.heading()
    } else {
        Style::default().fg(tip).add_modifier(Modifier::BOLD)
    };
    let rows = [
        (h - 2, value, value_style),
        (h - 1, label, theme.secondary()),
    ];
    for (cy, text, style) in rows {
        let (s, e) = hollow(cy);
        centered(buf, x0 + s, area.y + cy, e - s, text, style, theme);
    }
}

fn centered(buf: &mut Buffer, x: u16, y: u16, width: u16, text: &str, style: Style, theme: &Theme) {
    let text = truncate_cells(text, usize::from(width), theme.glyphs.ascii_only);
    let pad = width.saturating_sub(text.width() as u16) / 2;
    put_text(
        buf,
        x + pad,
        y,
        width - pad,
        &text,
        style,
        theme.glyphs.ascii_only,
    );
}

/// `label … value` over a full-width track, or one line when only one row exists.
fn gauge_fallback(
    buf: &mut Buffer,
    area: Rect,
    label: &str,
    ratio: f64,
    value: &str,
    tip: Color,
    theme: &Theme,
) {
    let ascii = theme.glyphs.ascii_only;
    let bar = ink(theme, tip);
    let value_style = if theme.is_mono() {
        theme.heading()
    } else {
        bar.add_modifier(Modifier::BOLD)
    };
    let value = truncate_cells(value, usize::from(area.width / 2), ascii);
    let vw = value.width() as u16;
    let value_x = area.right() - vw;
    if area.height >= 2 {
        put_text(
            buf,
            area.x,
            area.y,
            area.width.saturating_sub(vw + 1),
            label,
            theme.secondary(),
            ascii,
        );
        put_text(buf, value_x, area.y, vw, &value, value_style, ascii);
        let meter = Rect::new(area.x, area.y + 1, area.width, 1);
        render_track_meter(
            buf,
            meter,
            ratio,
            None,
            bar,
            theme.track(),
            VizStyle::Tracks,
            ascii,
        );
        return;
    }
    let lw = put_text(
        buf,
        area.x,
        area.y,
        area.width / 3,
        label,
        theme.secondary(),
        ascii,
    );
    put_text(buf, value_x, area.y, vw, &value, value_style, ascii);
    let start = area.x + lw + u16::from(lw > 0);
    let end = value_x.saturating_sub(u16::from(vw > 0));
    if end > start + 2 {
        let meter = Rect::new(start, area.y, end - start, 1);
        render_track_meter(
            buf,
            meter,
            ratio,
            None,
            bar,
            theme.track(),
            VizStyle::Tracks,
            ascii,
        );
    }
}

/// One-row meter on the first row of `area`.
///
/// - `Tracks`: `━` fill, `─` track. `ArcBraille`: `⣿` fill with eighth-step Braille tip,
///   `⡀` track. `Blocks`: eighth-block fill, `─` track. `ascii_only`: `=` fill, `-` track.
/// - `marker_ratio` draws a `│` (`|`) tick, such as a reserve floor or rate ceiling, in
///   `bar_style` plus bold.
#[allow(clippy::too_many_arguments)]
pub fn render_track_meter(
    buf: &mut Buffer,
    area: Rect,
    ratio: f64,
    marker_ratio: Option<f64>,
    bar_style: Style,
    track_style: Style,
    viz: VizStyle,
    ascii_only: bool,
) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    let (y, width) = (area.y, area.width);
    let ratio = unit(ratio);
    let whole = |r: f64| ((r * f64::from(width)).round() as u16).min(width);
    match (ascii_only, viz) {
        (true, _) | (false, VizStyle::Tracks) => {
            let (fill, rest) = if ascii_only {
                ("=", "-")
            } else {
                ("━", "─")
            };
            let filled = whole(ratio);
            for i in 0..width {
                let (sym, style) = if i < filled {
                    (fill, bar_style)
                } else {
                    (rest, track_style)
                };
                put(buf, area.x + i, y, sym, style);
            }
        }
        (false, viz) => {
            let (glyphs, empty) = match viz {
                VizStyle::Blocks => (&H_EIGHTHS, "─"),
                _ => (&BRAILLE_EIGHTHS, "⡀"),
            };
            let lit = (ratio * f64::from(width) * 8.0).round() as usize;
            for i in 0..width {
                let level = lit.saturating_sub(usize::from(i) * 8).min(8);
                let (sym, style) = if level == 0 {
                    (empty, track_style)
                } else {
                    (glyphs[level], bar_style)
                };
                put(buf, area.x + i, y, sym, style);
            }
        }
    }
    if let Some(marker) = marker_ratio.filter(|m| m.is_finite()) {
        let i = ((unit(marker) * f64::from(width)).floor() as u16).min(width - 1);
        let sym = if ascii_only { "|" } else { "│" };
        put(
            buf,
            area.x + i,
            y,
            sym,
            bar_style.add_modifier(Modifier::BOLD),
        );
    }
}

/// Braille history graph (2×4 dots per cell). See [`render_history`].
pub fn render_braille_history(
    buf: &mut Buffer,
    area: Rect,
    samples: &[f64],
    max_val: f64,
    threshold: Option<f64>,
    theme: &Theme,
) {
    render_history(
        buf,
        area,
        samples,
        max_val,
        threshold,
        VizStyle::ArcBraille,
        theme,
    );
}

/// Right-aligned history graph: the newest sample sits at the right edge.
///
/// - `Blocks` draws one sample per column with `▂▃▄▅▆▇█`; other styles draw two samples
///   per column with Braille dots; `--ascii` draws one sample per column with `.-=#`.
/// - Columns with no sample yet (or a NaN sample) show a dotted baseline `┈` (`-`).
/// - `threshold` draws a `┄` (`~`) line in the hold style through empty cells.
/// - `max_val <= 0` or non-finite uses the largest sample (or 1).
pub fn render_history(
    buf: &mut Buffer,
    area: Rect,
    samples: &[f64],
    max_val: f64,
    threshold: Option<f64>,
    viz: VizStyle,
    theme: &Theme,
) {
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    let ascii = theme.glyphs.ascii_only;
    let max = if max_val.is_finite() && max_val > 0.0 {
        max_val
    } else {
        samples
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .fold(0.0, f64::max)
            .max(f64::EPSILON)
    };
    let (cols, rows) = (usize::from(area.width), usize::from(area.height));
    let braille_mode = !ascii && viz != VizStyle::Blocks;
    let per_cell = if braille_mode { 2 } else { 1 };
    let steps_per_row = if braille_mode || ascii { 4 } else { 8 };
    let sub_w = cols * per_cell;
    let sub_h = rows * steps_per_row;

    // Fraction (0..=1) for each sub-column, `None` where no sample exists yet.
    let start = sub_w.saturating_sub(samples.len());
    let skip = samples.len().saturating_sub(sub_w);
    let frac: Vec<Option<f64>> = (0..sub_w)
        .map(|sx| {
            let i = sx.checked_sub(start)? + skip;
            samples
                .get(i)
                .copied()
                .filter(|v| v.is_finite())
                .map(|v| unit(v / max))
        })
        .collect();
    let lit = |f: Option<f64>| f.map_or(0, |t| (t * sub_h as f64).round() as usize);

    let threshold_row = threshold
        .filter(|t| t.is_finite() && *t > 0.0 && *t <= max)
        .map(|t| {
            let level = ((t / max) * sub_h as f64).round() as usize;
            rows - 1 - (level.saturating_sub(1) / steps_per_row).min(rows - 1)
        });
    let pending = theme.secondary();
    let base = theme.usage_ramp(0.0);

    for cx in 0..cols {
        let fs = &frac[cx * per_cell..cx * per_cell + per_cell];
        let col_t = fs.iter().flatten().copied().fold(0.0, f64::max);
        let col_lit = fs.iter().map(|f| lit(*f)).max().unwrap_or(0);
        let filled_rows = (col_lit as f64 / steps_per_row as f64).max(f64::EPSILON);
        let no_data = fs.iter().all(Option::is_none);
        for row in 0..rows {
            let from_bottom = rows - 1 - row;
            let floor = from_bottom * steps_per_row;
            let sym = if braille_mode {
                let mut bits = 0u8;
                for (dy, pair) in BRAILLE_BITS.iter().enumerate() {
                    for (dx, bit) in pair.iter().enumerate() {
                        if floor + (3 - dy) < lit(fs[dx]) {
                            bits |= bit;
                        }
                    }
                }
                (bits != 0).then(|| braille(bits))
            } else {
                let level = col_lit.saturating_sub(floor).min(steps_per_row);
                let table: &[&str] = if ascii { &ASCII_QUARTERS } else { &V_EIGHTHS };
                (level > 0 && table[level] != " ").then(|| table[level].to_string())
            };
            let (x, y) = (area.x + cx as u16, area.y + row as u16);
            if let Some(sym) = sym {
                let cf = (from_bottom as f64 + 0.5) / filled_rows;
                let color = blend(base, theme.usage_ramp(col_t), cf);
                put(buf, x, y, &sym, ink(theme, color));
            } else if Some(row) == threshold_row {
                put(buf, x, y, if ascii { "~" } else { "┄" }, theme.hold());
            } else if no_data && from_bottom == 0 {
                put(buf, x, y, if ascii { "-" } else { "┈" }, pending);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ThemeProfile;

    fn text(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in buf.area.top()..buf.area.bottom() {
            for x in buf.area.left()..buf.area.right() {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn assert_mono(buf: &Buffer) {
        for c in &buf.content {
            assert_eq!((c.fg, c.bg), (Color::Reset, Color::Reset));
            assert!(!c.modifier.contains(Modifier::DIM));
        }
    }

    #[test]
    fn viz_style_cycles_through_all_three() {
        let mut v = VizStyle::default();
        for expected in [VizStyle::Blocks, VizStyle::Tracks, VizStyle::ArcBraille] {
            v = v.cycle();
            assert_eq!(v, expected);
        }
        assert_eq!(VizStyle::ArcBraille.label(), "Arc");
    }

    #[test]
    fn arc_gauge_draws_a_braille_ring_with_labels_in_the_hollow() {
        let theme = Theme::new(ThemeProfile::Dark, false);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 4));
        let area = buf.area;
        render_arc_gauge(&mut buf, area, "Rate", 0.6, "12.9", None, &theme);
        let t = text(&buf);
        assert!(
            t.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)),
            "{t}"
        );
        assert!(t.contains("12.9") && t.contains("Rate"), "{t}");
        // Left end is filled (ramp color), right end is unfilled track.
        let lit: Vec<_> = buf
            .content
            .iter()
            .filter(|c| c.fg != Color::Reset)
            .map(|c| c.fg)
            .collect();
        assert!(lit.contains(&theme.palette.surface), "track present");
        assert!(
            lit.contains(&theme.usage_ramp(0.0)) || lit.iter().any(|c| *c != theme.palette.surface)
        );

        let mut narrow = Buffer::empty(Rect::new(0, 0, 13, 3));
        let area = narrow.area;
        render_arc_gauge(&mut narrow, area, "CU", 1.0, "99", None, &theme);
        let t = text(&narrow);
        assert!(t.contains("99"), "{t}");
    }

    #[test]
    fn arc_gauge_falls_back_in_ascii_and_short_areas() {
        let theme = Theme::new(ThemeProfile::Dark, true);
        let mut buf = Buffer::empty(Rect::new(0, 0, 24, 4));
        let area = buf.area;
        render_arc_gauge(&mut buf, area, "Rate é", 0.5, "7.004", None, &theme);
        let t = text(&buf);
        assert!(t.is_ascii(), "{t}");
        assert!(
            t.lines()
                .next()
                .is_some_and(|l| l.starts_with("Rate") && l.trim_end().ends_with("7.004")),
            "{t}"
        );
        assert!(t.contains("============------------"), "{t}");

        let unicode = Theme::new(ThemeProfile::Light, false);
        let mut one = Buffer::empty(Rect::new(0, 0, 30, 1));
        let area = one.area;
        render_arc_gauge(&mut one, area, "CU", 0.25, "80", None, &unicode);
        let t = text(&one);
        assert!(
            t.starts_with("CU ") && t.trim_end().ends_with("80") && t.contains('━'),
            "{t}"
        );
    }

    #[test]
    fn mono_gauges_meters_and_graphs_emit_reset_only() {
        let theme = Theme::new(ThemeProfile::Mono, false);
        let mut buf = Buffer::empty(Rect::new(0, 0, 32, 8));
        render_arc_gauge(
            &mut buf,
            Rect::new(0, 0, 16, 4),
            "Rate",
            0.7,
            "9",
            None,
            &theme,
        );
        render_arc_gauge(
            &mut buf,
            Rect::new(16, 0, 16, 4),
            "Rate",
            0.7,
            "9",
            Some(Color::Rgb(1, 2, 3)),
            &theme,
        );
        render_track_meter(
            &mut buf,
            Rect::new(0, 4, 32, 1),
            0.4,
            Some(0.8),
            theme.heading(),
            theme.track(),
            VizStyle::Blocks,
            false,
        );
        render_braille_history(
            &mut buf,
            Rect::new(0, 5, 32, 3),
            &[1.0, 3.0, 2.0],
            4.0,
            Some(3.0),
            &theme,
        );
        assert_mono(&buf);
    }

    #[test]
    fn track_meter_styles_and_marker() {
        let style = Style::default();
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        let area = buf.area;
        render_track_meter(
            &mut buf,
            area,
            0.5,
            Some(0.8),
            style,
            style,
            VizStyle::Tracks,
            false,
        );
        assert_eq!(text(&buf).trim_end(), "━━━━━───│─");
        let area = buf.area;
        render_track_meter(
            &mut buf,
            area,
            0.55,
            None,
            style,
            style,
            VizStyle::ArcBraille,
            false,
        );
        assert_eq!(text(&buf).trim_end(), "⣿⣿⣿⣿⣿⡇⡀⡀⡀⡀");
        let area = buf.area;
        render_track_meter(
            &mut buf,
            area,
            0.55,
            None,
            style,
            style,
            VizStyle::Blocks,
            false,
        );
        assert_eq!(text(&buf).trim_end(), "█████▌────");
        let area = buf.area;
        render_track_meter(
            &mut buf,
            area,
            0.3,
            Some(1.0),
            style,
            style,
            VizStyle::Blocks,
            true,
        );
        assert_eq!(text(&buf).trim_end(), "===------|");
        let area = buf.area;
        render_track_meter(
            &mut buf,
            area,
            f64::NAN,
            Some(f64::NAN),
            style,
            style,
            VizStyle::Tracks,
            false,
        );
        assert_eq!(text(&buf).trim_end(), "──────────");
        let area = buf.area;
        render_track_meter(
            &mut buf,
            area,
            7.0,
            Some(-3.0),
            style,
            style,
            VizStyle::Tracks,
            false,
        );
        assert_eq!(text(&buf).trim_end(), "│━━━━━━━━━");
    }

    #[test]
    fn history_aligns_right_and_shows_pending_baseline() {
        let theme = Theme::new(ThemeProfile::Dark, false);
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 2));
        let area = buf.area;
        render_braille_history(&mut buf, area, &[8.0, 8.0], 8.0, None, &theme);
        let t = text(&buf);
        let bottom = t.lines().nth(1).unwrap_or_default();
        assert_eq!(bottom, "┈┈┈┈┈⣿", "{t}");
        assert_eq!(t.lines().next().unwrap_or_default(), "     ⣿", "{t}");

        let mut blocks = Buffer::empty(Rect::new(0, 0, 4, 1));
        let area = blocks.area;
        render_history(
            &mut blocks,
            area,
            &[2.0, 4.0, 6.0, 8.0],
            8.0,
            None,
            VizStyle::Blocks,
            &theme,
        );
        assert_eq!(text(&blocks).trim_end(), "▂▄▆█");

        let ascii = Theme::new(ThemeProfile::Dark, true);
        let mut a = Buffer::empty(Rect::new(0, 0, 6, 2));
        let area = a.area;
        render_braille_history(&mut a, area, &[1.0, 4.0, 8.0], 8.0, Some(6.0), &ascii);
        let t = text(&a);
        assert!(t.is_ascii(), "{t}");
        assert_eq!(t, "~~~~~#\n---.##\n", "{t}");
    }

    #[test]
    fn degenerate_inputs_never_panic() {
        let theme = Theme::new(ThemeProfile::Dark, false);
        let mut buf = Buffer::empty(Rect::new(0, 0, 8, 3));
        let style = Style::default();
        for area in [
            Rect::new(0, 0, 0, 0),
            Rect::new(0, 0, 1, 1),
            Rect::new(7, 2, 40, 40),
            Rect::new(90, 90, 5, 5),
        ] {
            for ratio in [f64::NAN, f64::INFINITY, -1.0, 0.0, 1.0, 2.0] {
                render_arc_gauge(&mut buf, area, "Label", ratio, "Value", None, &theme);
                render_track_meter(
                    &mut buf,
                    area,
                    ratio,
                    Some(ratio),
                    style,
                    style,
                    VizStyle::ArcBraille,
                    false,
                );
                render_history(
                    &mut buf,
                    area,
                    &[ratio, f64::NAN],
                    ratio,
                    Some(ratio),
                    VizStyle::Blocks,
                    &theme,
                );
                render_braille_history(&mut buf, area, &[], 0.0, None, &theme);
            }
        }
    }
}
