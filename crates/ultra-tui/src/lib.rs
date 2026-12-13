//! Edward Tufte Ratatui TUI for Google AI Ultra 5x.
//!
//! Pure presentation layer: ZERO SQLite, ZERO HTTP, ZERO credentials, ZERO blocking I/O.
//! Consumes immutable `CockpitSnapshot` structs and emits typed `UiAction` commands.

pub mod export;
pub mod fixtures;
pub mod input;
pub mod layout;
pub mod sanitize;
pub mod state;
pub mod theme;
pub mod widgets;

pub use export::buffer_to_html_preview;
pub use input::{UiAction, handle_key_event};
pub use layout::{LayoutMode, choose_layout_mode};
pub use sanitize::{sanitize_terminal_text, truncate_cells};
pub use state::{AppState, FrozenKillTarget, InspectorTab, KillFlowState};
pub use theme::{GlyphSet, Palette, Theme, ThemeName, ThemeProfile};
pub use widgets::{
    PanelSpec, VizStyle, draw, paint_backdrop, render_arc_gauge, render_braille_history,
    render_history, render_panel, render_track_meter,
};
