//! Sanitization and grapheme-accurate terminal display-width truncation.
//!
//! Never passes raw logs, search snippets, or external strings with ANSI escapes,
//! control characters, or BiDi overrides to the terminal backend.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Strip ANSI CSI/OSC escape sequences, C0/C1 control chars, and BiDi override codepoints.
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    // CSI sequence: ESC [ ... final byte 0x40..=0x7E
                    let _ = chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                    continue;
                }
                Some(']') => {
                    // OSC sequence: ESC ] ... BEL or ST (ESC \)
                    let _ = chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            let _ = chars.next();
                            break;
                        }
                    }
                    continue;
                }
                _ => continue,
            }
        }
        // Reject C0/C1 controls (replace tabs/newlines with single space) and BiDi overrides.
        if ch == '\n' || ch == '\r' || ch == '\t' {
            out.push(' ');
            continue;
        }
        let code = ch as u32;
        let is_ctrl = code < 0x20 || (0x7F..=0x9F).contains(&code);
        let is_bidi_override = matches!(
            code,
            0x200E..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0x061C
        );
        if !is_ctrl && !is_bidi_override {
            out.push(ch);
        }
    }
    out
}

/// Sanitize and truncate text strictly to `max_cells` terminal display columns
/// using grapheme clusters and `UnicodeWidthStr::width`.
pub fn truncate_cells(input: &str, max_cells: usize, ascii_only: bool) -> String {
    if max_cells == 0 {
        return String::new();
    }
    let mut clean = sanitize_terminal_text(input);
    if ascii_only && !clean.is_ascii() {
        clean = clean
            .chars()
            .map(|ch| if ch.is_ascii() { ch } else { '?' })
            .collect();
    }
    if UnicodeWidthStr::width(clean.as_str()) <= max_cells {
        return clean;
    }
    let ellipsis = if ascii_only { "..." } else { "…" };
    let ell_w = UnicodeWidthStr::width(ellipsis);
    if max_cells <= ell_w {
        return ".".repeat(max_cells);
    }
    let budget = max_cells - ell_w;
    let mut out = String::new();
    let mut used = 0usize;
    for g in clean.graphemes(true) {
        let gw = UnicodeWidthStr::width(g);
        if used + gw > budget {
            break;
        }
        out.push_str(g);
        used += gw;
    }
    out.push_str(ellipsis);
    out
}

/// Pad or truncate text on the right to an exact terminal cell width (for tabular alignment).
pub fn pad_left_cells(input: &str, width: usize, ascii_only: bool) -> String {
    let truncated = truncate_cells(input, width, ascii_only);
    let w = UnicodeWidthStr::width(truncated.as_str());
    if w >= width {
        truncated
    } else {
        format!("{}{}", truncated, " ".repeat(width - w))
    }
}

/// Right-align tabular numeric text cleanly to `width` terminal cells.
pub fn pad_right_cells(input: &str, width: usize, ascii_only: bool) -> String {
    let truncated = truncate_cells(input, width, ascii_only);
    let w = UnicodeWidthStr::width(truncated.as_str());
    if w >= width {
        truncated
    } else {
        format!("{}{}", " ".repeat(width - w), truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_escapes_and_bidi_overrides() {
        let hostile = "\x1b[31mDANGER\x1b[0m \x1b]0;title\x07\u{202E}spoof\nnext";
        assert_eq!(sanitize_terminal_text(hostile), "DANGER spoof next");
    }

    #[test]
    fn truncates_cjk_and_mixed_width_by_display_cells() {
        let mixed = "repo-日本語-العربية-long-name";
        let out = truncate_cells(mixed, 12, false);
        assert!(UnicodeWidthStr::width(out.as_str()) <= 12);
        assert!(out.ends_with('…'));
    }
}
