//! Orbit-style RGB palette engine with three compatible profiles: `Dark`, `Light`, and
//! `Mono` (respecting `NO_COLOR`).
//!
//! Rules enforced:
//! - `Mono` emits `Color::Reset` only. Every palette slot is `Reset`, so blends and ramps
//!   fall through to `Reset` in the same code path.
//! - Color profiles keep text styles foreground-only. `paint_backdrop` and panel fills own
//!   the background, so text never punches `Reset` holes into a painted surface.
//! - Never use `Modifier::DIM` for operationally required information.
//! - The navigation accent is suppressed during active emergencies, so the single alert
//!   signal carries unambiguous priority.

use ratatui::style::{Color, Modifier, Style};
use ultra_contract::AdmissionBannerState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThemeProfile {
    Dark,
    Light,
    Mono,
}

impl ThemeProfile {
    pub const ALL: [ThemeProfile; 3] = [Self::Dark, Self::Light, Self::Mono];

    pub fn from_name_and_env(name: Option<&str>) -> Self {
        if no_color() {
            return Self::Mono;
        }
        match name.and_then(ThemeName::parse) {
            Some(theme) => theme.profile(),
            None => Self::Dark,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Mono => "mono",
        }
    }
}

/// True when the operator asked for no color (<https://no-color.org>).
pub fn no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some()
}

/// Named palettes. `Dark` resolves to `TokyoNight`, `Light` to `Dayfox`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemeName {
    #[default]
    TokyoNight,
    Catppuccin,
    RosePine,
    Dayfox,
    Mono,
}

impl ThemeName {
    /// Cycle order for the `T` key.
    pub const ALL: [Self; 5] = [
        Self::TokyoNight,
        Self::Catppuccin,
        Self::RosePine,
        Self::Dayfox,
        Self::Mono,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TokyoNight => "tokyo-night",
            Self::Catppuccin => "catppuccin",
            Self::RosePine => "rose-pine",
            Self::Dayfox => "dayfox",
            Self::Mono => "mono",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::TokyoNight => "Tokyo Night",
            Self::Catppuccin => "Catppuccin",
            Self::RosePine => "Rose Pine",
            Self::Dayfox => "Dayfox",
            Self::Mono => "Mono",
        }
    }

    pub const fn profile(self) -> ThemeProfile {
        match self {
            Self::TokyoNight | Self::Catppuccin | Self::RosePine => ThemeProfile::Dark,
            Self::Dayfox => ThemeProfile::Light,
            Self::Mono => ThemeProfile::Mono,
        }
    }

    pub const fn default_for(profile: ThemeProfile) -> Self {
        match profile {
            ThemeProfile::Dark => Self::TokyoNight,
            ThemeProfile::Light => Self::Dayfox,
            ThemeProfile::Mono => Self::Mono,
        }
    }

    /// Accepts `tokyo-night|catppuccin|rose-pine|dayfox|dark|light|mono` (case and `_`/` `
    /// separators ignored).
    pub fn parse(name: &str) -> Option<Self> {
        let key: String = name
            .trim()
            .chars()
            .filter(|c| !matches!(c, '-' | '_' | ' '))
            .flat_map(char::to_lowercase)
            .collect();
        Some(match key.as_str() {
            "tokyonight" | "dark" => Self::TokyoNight,
            "catppuccin" | "catppuccinmacchiato" | "macchiato" => Self::Catppuccin,
            "rosepine" | "rosepinemoon" => Self::RosePine,
            "dayfox" | "light" => Self::Dayfox,
            "mono" | "monochrome" => Self::Mono,
            _ => return None,
        })
    }

    /// Next palette in `ALL`. `NO_COLOR` pins `Mono`.
    pub fn next(self) -> Self {
        if no_color() {
            return Self::Mono;
        }
        let i = Self::ALL.iter().position(|n| *n == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

/// The ten Orbit palette slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub bg: Color,
    pub surface: Color,
    pub border: Color,
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub secondary: Color,
    pub green: Color,
    pub yellow: Color,
    pub red: Color,
}

const fn hex(c: u32) -> Color {
    Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

#[rustfmt::skip]
const fn palette(c: [u32; 10]) -> Palette {
    Palette {
        bg: hex(c[0]), surface: hex(c[1]), border: hex(c[2]), text: hex(c[3]), muted: hex(c[4]),
        accent: hex(c[5]), secondary: hex(c[6]), green: hex(c[7]), yellow: hex(c[8]), red: hex(c[9]),
    }
}

/// `muted` is brightened (dark) or darkened (Dayfox) from the upstream palettes so
/// secondary labels on the raised `surface` reach WCAG AA (4.5:1).
#[rustfmt::skip]
impl Palette {
    //                                    bg        surface   border    text      muted     accent    secondary green     yellow    red
    pub const TOKYO_NIGHT: Self = palette([0x1a1b26, 0x24283b, 0x3b4261, 0xc0caf5, 0x8c97c6, 0x7aa2f7, 0xbb9af7, 0x9ece6a, 0xe0af68, 0xf7768e]);
    pub const CATPPUCCIN: Self = palette([0x24273a, 0x363a4f, 0x494d64, 0xcad3f5, 0xa5adcb, 0x8aadf4, 0xc6a0f6, 0xa6da95, 0xeed49f, 0xed8796]);
    pub const ROSE_PINE: Self = palette([0x232136, 0x2a273f, 0x44415a, 0xe0def4, 0x9f9bb8, 0xea9a97, 0xc4a7e7, 0x9ccfd8, 0xf6c177, 0xeb6f92]);
    pub const DAYFOX: Self = palette([0xf6f2ee, 0xe7dfd6, 0xc9bfb2, 0x3d2b5a, 0x554d60, 0x2848a9, 0x6e33ce, 0x396847, 0xac5402, 0xa5222f]);
    pub const MONO: Self = Self {
        bg: Color::Reset,
        surface: Color::Reset,
        border: Color::Reset,
        text: Color::Reset,
        muted: Color::Reset,
        accent: Color::Reset,
        secondary: Color::Reset,
        green: Color::Reset,
        yellow: Color::Reset,
        red: Color::Reset,
    };

    pub const fn of(name: ThemeName) -> Self {
        match name {
            ThemeName::TokyoNight => Self::TOKYO_NIGHT,
            ThemeName::Catppuccin => Self::CATPPUCCIN,
            ThemeName::RosePine => Self::ROSE_PINE,
            ThemeName::Dayfox => Self::DAYFOX,
            ThemeName::Mono => Self::MONO,
        }
    }
}

/// Linear RGB blend from `a` (t = 0) to `b` (t = 1). Non-RGB inputs (such as `Reset`)
/// snap to the nearer end, so `Mono` stays `Reset`.
pub fn blend(a: Color, b: Color, t: f64) -> Color {
    let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
    match (a, b) {
        (Color::Rgb(ar, ag, ab), Color::Rgb(br, bg, bb)) => {
            let mix = |x: u8, y: u8| {
                (f64::from(x) + (f64::from(y) - f64::from(x)) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            Color::Rgb(mix(ar, br), mix(ag, bg), mix(ab, bb))
        }
        _ if t < 0.5 => a,
        _ => b,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphSet {
    pub ascii_only: bool,
    pub h_rule: &'static str,
    pub v_rule: &'static str,
    pub sep_dot: &'static str,
    pub sel_mark: &'static str,
}

impl GlyphSet {
    pub const UNICODE: Self = Self {
        ascii_only: false,
        h_rule: "─",
        v_rule: "│",
        sep_dot: "·",
        sel_mark: "▸",
    };

    pub const ASCII: Self = Self {
        ascii_only: true,
        h_rule: "-",
        v_rule: "|",
        sep_dot: "*",
        sel_mark: ">",
    };
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub profile: ThemeProfile,
    pub name: ThemeName,
    pub palette: Palette,
    pub glyphs: GlyphSet,
}

impl Theme {
    /// Backward-compatible constructor: the default palette of `profile`.
    pub const fn new(profile: ThemeProfile, ascii_only: bool) -> Self {
        Self::from_profile(profile, ascii_only)
    }

    pub const fn from_profile(profile: ThemeProfile, ascii_only: bool) -> Self {
        Self::from_name(ThemeName::default_for(profile), ascii_only)
    }

    pub const fn from_name(name: ThemeName, ascii_only: bool) -> Self {
        Self {
            profile: name.profile(),
            name,
            palette: Palette::of(name),
            glyphs: if ascii_only {
                GlyphSet::ASCII
            } else {
                GlyphSet::UNICODE
            },
        }
    }

    /// Resolve a `--theme` value. `NO_COLOR` forces `Mono`; unknown names use Tokyo Night.
    pub fn with_name_str(name: Option<&str>, ascii_only: bool) -> Self {
        let name = if no_color() {
            ThemeName::Mono
        } else {
            name.and_then(ThemeName::parse).unwrap_or_default()
        };
        Self::from_name(name, ascii_only)
    }

    /// Next palette, same glyph set. `NO_COLOR` keeps `Mono`.
    pub fn next_theme(self) -> Self {
        Self::from_name(self.name.next(), self.glyphs.ascii_only)
    }

    /// Apply a runtime palette choice (the `T` key). `NO_COLOR` keeps `Mono`.
    pub fn with_override(self, name: Option<ThemeName>) -> Self {
        match name {
            Some(name) if name != self.name && !(no_color() && self.is_mono()) => {
                Self::from_name(name, self.glyphs.ascii_only)
            }
            _ => self,
        }
    }

    pub const fn is_mono(&self) -> bool {
        matches!(self.profile, ThemeProfile::Mono)
    }

    /// Foreground-only on color profiles; explicit `Reset` on `Mono`.
    fn ink(&self, color: Color) -> Style {
        if self.is_mono() {
            Style::default().fg(Color::Reset).bg(Color::Reset)
        } else {
            Style::default().fg(color)
        }
    }

    /// Ordinary body text.
    pub fn body(&self) -> Style {
        self.ink(self.palette.text)
    }

    /// Primary heading / operational state emphasis (bold body ink).
    pub fn heading(&self) -> Style {
        self.body().add_modifier(Modifier::BOLD)
    }

    /// Secondary label / table column header (palette `muted`; never `DIM`).
    pub fn secondary(&self) -> Style {
        self.ink(self.palette.muted)
    }

    /// Palette `secondary` hue (Orbit's second accent). Plain body ink on `Mono`.
    pub fn secondary_accent(&self) -> Style {
        self.ink(self.palette.secondary)
    }

    /// Subtle structural divider rule.
    pub fn rule(&self) -> Style {
        self.ink(self.palette.border)
    }

    /// Unfilled part of a meter or gauge: 40 % of the way from `border` to `muted`.
    ///
    /// Plain `surface` (Orbit's choice) measured 1.1–1.3:1 against `bg` and vanished in
    /// screenshots. Thin antialiased `─` tracks also faded at a 25 % mix. This mix stays
    /// quieter than any secondary text but reaches at least 2.2:1 on `bg`.
    pub fn track(&self) -> Style {
        self.ink(blend(self.palette.border, self.palette.muted, 0.40))
    }

    /// Positive / healthy reading.
    pub fn good(&self) -> Style {
        self.ink(self.palette.green)
    }

    /// Navigation accent. Suppressed to neutral bold when `emergency_active` is true.
    pub fn accent(&self, emergency_active: bool) -> Style {
        if emergency_active {
            return self.heading();
        }
        if self.is_mono() {
            return self.heading().add_modifier(Modifier::UNDERLINED);
        }
        self.ink(self.palette.accent).add_modifier(Modifier::BOLD)
    }

    /// Hold / warning state (yellow on color profiles, bold+underline in mono).
    pub fn hold(&self) -> Style {
        if self.is_mono() {
            return self.heading().add_modifier(Modifier::UNDERLINED);
        }
        self.ink(self.palette.yellow).add_modifier(Modifier::BOLD)
    }

    /// Emergency / blocked / violation signal (owns attention; suppresses normal accent).
    pub fn danger(&self) -> Style {
        if self.is_mono() {
            return self.heading().add_modifier(Modifier::REVERSED);
        }
        self.ink(self.palette.red).add_modifier(Modifier::BOLD)
    }

    /// Style for an admission state: calm accent, yellow hold, or red block.
    pub fn alert(&self, state: AdmissionBannerState) -> Style {
        match state {
            AdmissionBannerState::Allow => self.accent(false),
            AdmissionBannerState::Hold => self.hold(),
            AdmissionBannerState::Blocked => self.danger(),
        }
    }

    /// Smooth green → yellow → red ramp for a load fraction `t` in 0..=1.
    /// `Reset` on `Mono`.
    pub fn usage_ramp(&self, t: f64) -> Color {
        let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
        let p = &self.palette;
        if t < 0.5 {
            blend(p.green, p.yellow, t * 2.0)
        } else {
            blend(p.yellow, p.red, (t - 0.5) * 2.0)
        }
    }

    /// Panel border. An alert colors the border even when the panel is not focused.
    /// Focus uses the accent only when no alert is present.
    pub fn panel_border(&self, focused: bool, alert: Option<AdmissionBannerState>) -> Style {
        let alert = alert.filter(|a| *a != AdmissionBannerState::Allow);
        if self.is_mono() {
            let base = Style::default().fg(Color::Reset).bg(Color::Reset);
            return if focused || alert.is_some() {
                base.add_modifier(Modifier::BOLD)
            } else {
                base
            };
        }
        let fg = match (alert, focused) {
            (Some(AdmissionBannerState::Blocked), _) => self.palette.red,
            (Some(_), _) => self.palette.yellow,
            (None, true) => self.palette.accent,
            (None, false) => self.palette.border,
        };
        Style::default().fg(fg)
    }

    /// Panel title. Focus uses the accent, or bold body ink during an emergency.
    pub fn panel_title(&self, focused: bool, emergency: bool) -> Style {
        match (focused, emergency) {
            (true, false) => self.accent(false),
            (true, true) => self.heading(),
            (false, _) => self.body(),
        }
    }

    /// Header / footer bar: body ink on the raised `surface`.
    pub fn surface_bar(&self) -> Style {
        if self.is_mono() {
            return self.body();
        }
        Style::default()
            .fg(self.palette.text)
            .bg(self.palette.surface)
    }

    /// Apply after writing the row so labels, numbers and gaps stay together.
    pub fn selected_row(&self) -> Style {
        if self.is_mono() {
            return Style::default().add_modifier(Modifier::BOLD);
        }
        Style::default().bg(self.palette.surface)
    }

    /// Active tab: rendered as `fg = bg, bg = accent` (yellow during an emergency).
    ///
    /// Encoded as `fg = <fill>, bg = theme.bg` plus `REVERSED`, which the terminal and the
    /// HTML exporter both swap. The `REVERSED` bit stays the stable "this is active" marker.
    pub fn active_tab(&self, emergency_active: bool) -> Style {
        if self.is_mono() {
            return self.heading().add_modifier(Modifier::REVERSED);
        }
        let fill = if emergency_active {
            self.palette.yellow
        } else {
            self.palette.accent
        };
        Style::default()
            .fg(fill)
            .bg(self.palette.bg)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED)
    }

    /// Active tab colored by the admission verdict: red when blocked or during an
    /// emergency, yellow on hold, accent when new jobs can start.
    ///
    /// Same encoding as [`Theme::active_tab`]: `fg = fill`, `bg = theme.bg`, `REVERSED`.
    pub fn active_tab_for(&self, admission: AdmissionBannerState, emergency: bool) -> Style {
        if self.is_mono() {
            return self.heading().add_modifier(Modifier::REVERSED);
        }
        let fill = if admission == AdmissionBannerState::Blocked || emergency {
            self.palette.red
        } else if admission == AdmissionBannerState::Hold {
            self.palette.yellow
        } else {
            self.palette.accent
        };
        Style::default()
            .fg(fill)
            .bg(self.palette.bg)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED)
    }

    /// Meter ink for a used fraction: green below 70 %, amber from 70 % to 100 %, and red
    /// only above 100 % (over the limit). Bold body ink on `Mono`.
    pub fn ratio_style(&self, ratio: f64) -> Style {
        if ratio.is_finite() && ratio > 1.0 {
            self.danger()
        } else if ratio.is_finite() && ratio >= 0.70 {
            self.hold()
        } else if self.is_mono() {
            self.body()
        } else {
            self.good()
        }
    }

    /// Whole-canvas fill style, `None` on `Mono` (terminal default stays visible).
    pub fn canvas(&self) -> Option<Style> {
        (!self.is_mono()).then(|| Style::default().fg(self.palette.text).bg(self.palette.bg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_hits_both_ends_exactly_and_mono_stays_reset() {
        let a = Color::Rgb(0, 0, 0);
        let b = Color::Rgb(200, 100, 50);
        assert_eq!(blend(a, b, 0.0), a);
        assert_eq!(blend(a, b, 1.0), b);
        assert_eq!(blend(a, b, 0.5), Color::Rgb(100, 50, 25));
        assert_eq!(blend(a, b, f64::NAN), a);
        assert_eq!(blend(Color::Reset, Color::Reset, 0.7), Color::Reset);
    }

    #[test]
    fn names_parse_and_cycle() {
        for name in ThemeName::ALL {
            assert_eq!(ThemeName::parse(name.as_str()), Some(name));
        }
        assert_eq!(ThemeName::parse("Dark"), Some(ThemeName::TokyoNight));
        assert_eq!(ThemeName::parse("light"), Some(ThemeName::Dayfox));
        assert_eq!(ThemeName::parse("rose_pine"), Some(ThemeName::RosePine));
        assert_eq!(ThemeName::parse("neon"), None);
        if !no_color() {
            let mut seen = vec![ThemeName::TokyoNight];
            let mut n = ThemeName::TokyoNight.next();
            while n != ThemeName::TokyoNight {
                seen.push(n);
                n = n.next();
            }
            assert_eq!(seen, ThemeName::ALL);
        }
    }

    #[test]
    fn profiles_keep_their_default_palettes() {
        assert_eq!(
            Theme::new(ThemeProfile::Dark, false).name,
            ThemeName::TokyoNight
        );
        assert_eq!(
            Theme::new(ThemeProfile::Light, false).name,
            ThemeName::Dayfox
        );
        assert_eq!(Theme::new(ThemeProfile::Mono, true).palette, Palette::MONO);
        assert_eq!(
            Theme::new(ThemeProfile::Dark, false).palette.bg,
            Color::Rgb(0x1a, 0x1b, 0x26)
        );
    }

    #[test]
    fn mono_styles_never_carry_color_or_dim() {
        let t = Theme::new(ThemeProfile::Mono, false);
        let styles = [
            t.body(),
            t.heading(),
            t.secondary(),
            t.secondary_accent(),
            t.rule(),
            t.track(),
            t.good(),
            t.accent(false),
            t.accent(true),
            t.hold(),
            t.danger(),
            t.selected_row(),
            t.active_tab(false),
            t.active_tab(true),
            t.active_tab_for(AdmissionBannerState::Allow, false),
            t.active_tab_for(AdmissionBannerState::Hold, false),
            t.active_tab_for(AdmissionBannerState::Blocked, true),
            t.ratio_style(0.2),
            t.ratio_style(0.9),
            t.ratio_style(1.5),
            t.surface_bar(),
            t.panel_border(true, Some(AdmissionBannerState::Blocked)),
            t.panel_title(true, false),
        ];
        for s in styles {
            assert!(matches!(s.fg, None | Some(Color::Reset)), "{s:?}");
            assert!(matches!(s.bg, None | Some(Color::Reset)), "{s:?}");
            assert!(!s.add_modifier.contains(Modifier::DIM));
        }
        assert_eq!(t.usage_ramp(0.9), Color::Reset);
        assert!(t.canvas().is_none());
    }

    #[test]
    fn color_styles_never_set_reset_background_or_dim() {
        for name in ThemeName::ALL.into_iter().filter(|n| *n != ThemeName::Mono) {
            let t = Theme::from_name(name, false);
            for s in [
                t.body(),
                t.heading(),
                t.secondary(),
                t.rule(),
                t.hold(),
                t.danger(),
                t.track(),
                t.ratio_style(0.5),
                t.ratio_style(0.91),
                t.ratio_style(1.2),
            ] {
                assert_eq!(s.bg, None, "{name:?}");
                assert!(!s.add_modifier.contains(Modifier::DIM));
            }
            assert_eq!(t.usage_ramp(0.0), t.palette.green);
            assert_eq!(t.usage_ramp(0.5), t.palette.yellow);
            assert_eq!(t.usage_ramp(1.0), t.palette.red);
        }
    }

    #[test]
    fn emergencies_suppress_the_accent() {
        let t = Theme::new(ThemeProfile::Dark, false);
        let accent = Some(t.palette.accent);
        for s in [
            t.accent(true),
            t.active_tab(true),
            t.panel_title(true, true),
        ] {
            assert_ne!(s.fg, accent);
            assert_ne!(s.bg, accent);
        }
        let blocked = t.panel_border(true, Some(AdmissionBannerState::Blocked));
        assert_eq!(blocked.fg, Some(t.palette.red));
        let hold = t.panel_border(false, Some(AdmissionBannerState::Hold));
        assert_eq!(hold.fg, Some(t.palette.yellow));
        assert_eq!(t.panel_border(true, None).fg, accent);
        assert!(
            t.active_tab(false)
                .add_modifier
                .contains(Modifier::REVERSED)
        );
    }

    fn luminance(c: Color) -> f64 {
        let Color::Rgb(r, g, b) = c else {
            panic!("not RGB: {c:?}")
        };
        let ch = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.039_28 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b)
    }

    fn contrast(a: Color, b: Color) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn tracks_are_visible_and_secondary_labels_meet_aa_on_bars() {
        for name in ThemeName::ALL.into_iter().filter(|n| *n != ThemeName::Mono) {
            let t = Theme::from_name(name, false);
            let p = t.palette;
            let track = t.track().fg.unwrap_or(Color::Reset);
            let tc = contrast(track, p.bg);
            assert!(tc >= 2.2, "{name:?} track {tc:.2}:1");
            // The track stays quieter than secondary text.
            assert!(contrast(p.muted, p.bg) > tc, "{name:?}");
            let mc = contrast(p.muted, p.surface);
            assert!(mc >= 5.0, "{name:?} muted on surface {mc:.2}:1");
        }
        assert_eq!(
            Theme::new(ThemeProfile::Mono, false).track().fg,
            Some(Color::Reset)
        );
    }

    #[test]
    fn active_tab_and_meters_follow_the_verdict() {
        let t = Theme::new(ThemeProfile::Dark, false);
        let p = t.palette;
        let fill = |a, e| t.active_tab_for(a, e).fg;
        assert_eq!(fill(AdmissionBannerState::Allow, false), Some(p.accent));
        assert_eq!(fill(AdmissionBannerState::Hold, false), Some(p.yellow));
        assert_eq!(fill(AdmissionBannerState::Blocked, false), Some(p.red));
        assert_eq!(fill(AdmissionBannerState::Allow, true), Some(p.red));
        for a in [AdmissionBannerState::Allow, AdmissionBannerState::Hold] {
            let s = t.active_tab_for(a, false);
            assert!(s.add_modifier.contains(Modifier::REVERSED | Modifier::BOLD));
            assert_eq!(s.bg, Some(p.bg));
        }
        assert_eq!(t.ratio_style(0.0).fg, Some(p.green));
        assert_eq!(t.ratio_style(0.69).fg, Some(p.green));
        assert_eq!(t.ratio_style(0.70).fg, Some(p.yellow));
        assert_eq!(t.ratio_style(0.91).fg, Some(p.yellow));
        assert_eq!(t.ratio_style(1.0).fg, Some(p.yellow));
        assert_eq!(t.ratio_style(1.01).fg, Some(p.red));
        assert_eq!(t.ratio_style(f64::NAN).fg, Some(p.green));
    }
}
