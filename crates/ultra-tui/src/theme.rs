//! Edward Tufte terminal theme profiles: `Dark`, `Light`, and `Mono` (respecting `NO_COLOR`).
//!
//! Rules enforced:
//! - Ordinary ink and background use `Color::Reset` (no forced opaque boxes).
//! - Never depend on `Modifier::DIM` for operationally required information.
//! - At most ONE muted accent color, suppressed completely during active emergencies so the
//!   single alert signal carries unambiguous priority.

use ratatui::style::{Color, Modifier, Style};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThemeProfile {
    Dark,
    Light,
    Mono,
}

impl ThemeProfile {
    pub const ALL: [ThemeProfile; 3] = [Self::Dark, Self::Light, Self::Mono];

    pub fn from_name_and_env(name: Option<&str>) -> Self {
        if std::env::var_os("NO_COLOR").is_some() {
            return Self::Mono;
        }
        match name.map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("light") => Self::Light,
            Some("mono") | Some("monochrome") => Self::Mono,
            _ => Self::Dark,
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
    pub glyphs: GlyphSet,
}

impl Theme {
    pub const fn new(profile: ThemeProfile, ascii_only: bool) -> Self {
        Self {
            profile,
            glyphs: if ascii_only {
                GlyphSet::ASCII
            } else {
                GlyphSet::UNICODE
            },
        }
    }

    /// Ordinary body text: strictly terminal default fg/bg.
    pub fn body(&self) -> Style {
        Style::default().fg(Color::Reset).bg(Color::Reset)
    }

    /// Primary heading / operational state emphasis (bold, default ink).
    pub fn heading(&self) -> Style {
        Style::default()
            .fg(Color::Reset)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD)
    }

    /// Secondary label / table column header (explicit readable neutral gray; never `DIM`).
    pub fn secondary(&self) -> Style {
        match self.profile {
            ThemeProfile::Dark => Style::default().fg(Color::Indexed(249)).bg(Color::Reset),
            ThemeProfile::Light => Style::default().fg(Color::Indexed(240)).bg(Color::Reset),
            ThemeProfile::Mono => Style::default().fg(Color::Reset).bg(Color::Reset),
        }
    }

    /// Subtle structural divider rule (whitespace is primary; rule only where helpful).
    pub fn rule(&self) -> Style {
        match self.profile {
            ThemeProfile::Dark => Style::default().fg(Color::Indexed(240)).bg(Color::Reset),
            ThemeProfile::Light => Style::default().fg(Color::Indexed(250)).bg(Color::Reset),
            ThemeProfile::Mono => Style::default().fg(Color::Reset).bg(Color::Reset),
        }
    }

    /// Single muted focal accent (pine/teal tuned separately for dark vs light terminals).
    /// Suppressed to neutral bold when `emergency_active` is true!
    pub fn accent(&self, emergency_active: bool) -> Style {
        if emergency_active {
            return self.heading();
        }
        match self.profile {
            ThemeProfile::Dark => Style::default()
                .fg(Color::Indexed(72)) // readable muted pine-teal on dark bg
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
            ThemeProfile::Light => Style::default()
                .fg(Color::Indexed(23)) // deep pine #005f5f on light paper
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
            ThemeProfile::Mono => Style::default()
                .fg(Color::Reset)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        }
    }

    /// Hold / warning state (amber-ochre on color profiles, bold+underline in mono).
    pub fn hold(&self) -> Style {
        match self.profile {
            ThemeProfile::Dark => Style::default()
                .fg(Color::Indexed(179))
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
            ThemeProfile::Light => Style::default()
                .fg(Color::Indexed(130))
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
            ThemeProfile::Mono => Style::default()
                .fg(Color::Reset)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        }
    }

    /// Emergency / blocked / violation signal (owns attention; suppresses normal accent).
    pub fn danger(&self) -> Style {
        match self.profile {
            ThemeProfile::Dark => Style::default()
                .fg(Color::Indexed(203))
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
            ThemeProfile::Light => Style::default()
                .fg(Color::Indexed(124))
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD),
            ThemeProfile::Mono => Style::default()
                .fg(Color::Reset)
                .bg(Color::Reset)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
        }
    }

    /// Selected row highlight (high-contrast clean reversal without gaudy background fills).
    pub fn selected_row(&self) -> Style {
        Style::default()
            .fg(Color::Reset)
            .bg(Color::Reset)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED)
    }

    /// Active tab indicator.
    pub fn active_tab(&self, emergency_active: bool) -> Style {
        self.accent(emergency_active)
            .add_modifier(Modifier::UNDERLINED)
    }
}
