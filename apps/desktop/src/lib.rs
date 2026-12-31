//! Skra native GPUI Desktop library.

pub mod app_view;
pub mod assets;
pub mod chart_canvas;
pub mod data;
pub mod gallery;
mod gallery_buttons;
mod gallery_components;
mod gallery_sections;
pub mod prefs;
pub mod theme;
pub mod tokens;
pub mod ui;

/// Canonical Action Bus protocol version linked in-process by `skra-desktop`.
#[must_use]
pub const fn action_protocol_version() -> &'static str {
    skra_action::PROTOCOL_VERSION
}
