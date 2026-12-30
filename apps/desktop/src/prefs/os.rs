//! 100% `unsafe`-free OS accessibility, tiling window manager, and window chrome/backdrop
//! adapters for Linux (Wayland/XDG Portal), Windows (safe `WinRT`), and macOS.

use gpui_kit::{WindowBackgroundAppearance, WindowDecorations};

use crate::prefs::{WindowBackdropPref, WindowChromePref};

/// Explicit floating desktop environments that must not be overridden by stale tiling-WM
/// socket environment variables left in a systemd user session.
const FLOATING_DESKTOPS: &[&str] = &[
    "gnome", "kde", "plasma", "xfce", "cinnamon", "mate", "lxqt", "budgie", "cosmic", "pantheon",
];

/// Recognized Linux tiling window managers that default to `Borderless` chrome (Spec 09 §3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TilingWm {
    /// Hyprland Wayland compositor.
    Hyprland,
    /// Sway Wayland compositor.
    Sway,
    /// Niri scrollable-tiling Wayland compositor.
    Niri,
    /// i3 X11 tiling window manager.
    I3,
}

impl TilingWm {
    /// Human-readable display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hyprland => "Hyprland",
            Self::Sway => "Sway",
            Self::Niri => "Niri",
            Self::I3 => "i3",
        }
    }
}

/// Snapshot of OS-level accessibility and desktop environment signals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OsSignals {
    /// Whether the OS requests increased / high contrast.
    pub high_contrast: bool,
    /// Whether the OS requests reduced motion / disabled animations.
    pub reduced_motion: bool,
    /// Detected Linux tiling WM (if any).
    pub tiling_wm: Option<TilingWm>,
}

impl OsSignals {
    /// Detects synchronous environment and platform signals (instant, non-blocking).
    ///
    /// On Linux, XDG Desktop Portal signals (`contrast`, `reduced-motion`) are fetched
    /// asynchronously on a background executor via [`query_linux_portal_signals`].
    #[must_use]
    pub fn detect_sync() -> Self {
        let tiling_wm = detect_tiling_wm_env();
        let (high_contrast, reduced_motion) = query_platform_sync_accessibility();
        Self {
            high_contrast,
            reduced_motion,
            tiling_wm,
        }
    }

    /// Resolves `WindowChromePref::Auto` into a concrete chrome mode.
    #[must_use]
    pub const fn resolve_chrome(self, pref: WindowChromePref) -> ResolvedWindowChrome {
        match pref {
            WindowChromePref::Auto => {
                if self.tiling_wm.is_some() {
                    ResolvedWindowChrome::Borderless
                } else {
                    ResolvedWindowChrome::Integrated
                }
            }
            WindowChromePref::Integrated => ResolvedWindowChrome::Integrated,
            WindowChromePref::Native => ResolvedWindowChrome::Native,
            WindowChromePref::Borderless => ResolvedWindowChrome::Borderless,
        }
    }
}

/// Concrete window chrome mode after resolving [`WindowChromePref::Auto`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedWindowChrome {
    /// Integrated Skra titlebar (client-side decorations).
    Integrated,
    /// OS-drawn server-side titlebar.
    Native,
    /// Zero-height borderless chrome for tiling window managers.
    Borderless,
}

impl ResolvedWindowChrome {
    /// Maps the resolved chrome mode onto GPUI [`WindowDecorations`].
    ///
    /// Important Wayland invariant: GPUI hides `xdg_toplevel` `Tiled` state whenever
    /// `WindowDecorations::Server` is active, so both `Integrated` and `Borderless` MUST
    /// request `WindowDecorations::Client`.
    #[must_use]
    pub const fn gpui_decorations(self) -> WindowDecorations {
        match self {
            Self::Integrated | Self::Borderless => WindowDecorations::Client,
            Self::Native => WindowDecorations::Server,
        }
    }

    /// Short display label for status readouts.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Integrated => "Integrated (Client)",
            Self::Native => "Native (Server)",
            Self::Borderless => "Borderless (Client)",
        }
    }
}

/// Maps `WindowBackdropPref` onto GPUI's OS-specific [`WindowBackgroundAppearance`].
///
/// - Forces [`WindowBackgroundAppearance::Opaque`] whenever `effective_high_contrast` is `true`.
/// - On Linux Wayland, maps translucent modes to `Blurred` (`ext-background-effect` / `kde-blur`),
///   never `MicaBackdrop` (which would become transparent without blur on Linux).
/// - On Windows, maps `Sidebar` to `MicaBackdrop` and `FullWindow` to `Blurred`.
#[must_use]
pub const fn resolve_window_background(
    backdrop: WindowBackdropPref,
    effective_high_contrast: bool,
) -> WindowBackgroundAppearance {
    if effective_high_contrast {
        return WindowBackgroundAppearance::Opaque;
    }
    match backdrop {
        WindowBackdropPref::Solid => WindowBackgroundAppearance::Opaque,
        WindowBackdropPref::Sidebar => {
            #[cfg(target_os = "windows")]
            {
                WindowBackgroundAppearance::MicaBackdrop
            }
            #[cfg(not(target_os = "windows"))]
            {
                WindowBackgroundAppearance::Blurred
            }
        }
        WindowBackdropPref::FullWindow => WindowBackgroundAppearance::Blurred,
    }
}

/// Detects a Linux tiling WM from the current process environment (always `None` on
/// Windows and macOS so inherited `XDG_*` variables never force Linux borderless chrome).
#[cfg(target_os = "linux")]
#[must_use]
pub fn detect_tiling_wm_env() -> Option<TilingWm> {
    use std::env;

    detect_tiling_wm_from_vars(
        env::var("HYPRLAND_INSTANCE_SIGNATURE").ok().as_deref(),
        env::var("SWAYSOCK").ok().as_deref(),
        env::var("NIRI_SOCKET").ok().as_deref(),
        env::var("I3SOCK").ok().as_deref(),
        env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
        env::var("XDG_SESSION_DESKTOP").ok().as_deref(),
    )
}

#[cfg(not(target_os = "linux"))]
#[must_use]
pub const fn detect_tiling_wm_env() -> Option<TilingWm> {
    None
}

/// Pure, testable tiling-WM detector from explicit environment values.
///
/// Evaluates `XDG_CURRENT_DESKTOP` / `XDG_SESSION_DESKTOP` before socket environment variables
/// so explicit floating desktop sessions (`GNOME`, `KDE`, etc.) are not overridden by stale
/// tiling-WM socket variables inherited from systemd.
#[must_use]
pub fn detect_tiling_wm_from_vars(
    hyprland_sig: Option<&str>,
    swaysock: Option<&str>,
    niri_socket: Option<&str>,
    i3sock: Option<&str>,
    xdg_current_desktop: Option<&str>,
    xdg_session_desktop: Option<&str>,
) -> Option<TilingWm> {
    let mut saw_explicit_floating = false;
    for raw in [xdg_current_desktop, xdg_session_desktop]
        .into_iter()
        .flatten()
    {
        for token in raw.split(':') {
            let lower = token.trim().to_ascii_lowercase();
            match lower.as_str() {
                "hyprland" => return Some(TilingWm::Hyprland),
                "sway" => return Some(TilingWm::Sway),
                "niri" => return Some(TilingWm::Niri),
                "i3" => return Some(TilingWm::I3),
                other if FLOATING_DESKTOPS.contains(&other) => {
                    saw_explicit_floating = true;
                }
                _ => {}
            }
        }
    }

    if saw_explicit_floating {
        return None;
    }

    if hyprland_sig.is_some_and(|v| !v.trim().is_empty()) {
        return Some(TilingWm::Hyprland);
    }
    if swaysock.is_some_and(|v| !v.trim().is_empty()) {
        return Some(TilingWm::Sway);
    }
    if niri_socket.is_some_and(|v| !v.trim().is_empty()) {
        return Some(TilingWm::Niri);
    }
    if i3sock.is_some_and(|v| !v.trim().is_empty()) {
        return Some(TilingWm::I3);
    }
    None
}

#[cfg(target_os = "windows")]
fn query_platform_sync_accessibility() -> (bool, bool) {
    use windows::UI::ViewManagement::{AccessibilitySettings, UISettings};

    let high_contrast = AccessibilitySettings::new()
        .and_then(|settings| settings.HighContrast())
        .unwrap_or(false);
    let animations_enabled = UISettings::new()
        .and_then(|settings| settings.AnimationsEnabled())
        .unwrap_or(true);
    (high_contrast, !animations_enabled)
}

#[cfg(not(target_os = "windows"))]
const fn query_platform_sync_accessibility() -> (bool, bool) {
    (false, false)
}

/// Partial accessibility reading returned by Linux XDG Desktop Portal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PortalSignals {
    /// `Some(true/false)` if `org.freedesktop.appearance.contrast` was read successfully.
    pub high_contrast: Option<bool>,
    /// `Some(true/false)` if `org.freedesktop.appearance.reduced-motion` was read successfully.
    pub reduced_motion: Option<bool>,
}

/// Queries Linux XDG Desktop Portal (`org.freedesktop.portal.Settings`) asynchronously
/// for `contrast` and `reduced-motion`. Returns `None` if no portal daemon is running or
/// neither property is supported (preventing spurious refreshes on unsupported portals).
#[cfg(target_os = "linux")]
pub async fn query_linux_portal_signals() -> Option<PortalSignals> {
    use ashpd::desktop::settings::{Contrast, ReducedMotion, Settings};

    let settings = Settings::new().await.ok()?;
    let high_contrast = settings.contrast().await.ok().map(|c| c == Contrast::High);
    let reduced_motion = settings
        .reduced_motion()
        .await
        .ok()
        .map(|m| m == ReducedMotion::ReducedMotion);
    if high_contrast.is_none() && reduced_motion.is_none() {
        return None;
    }
    Some(PortalSignals {
        high_contrast,
        reduced_motion,
    })
}

/// No-op on non-Linux platforms (Windows uses synchronous `WinRT` in [`OsSignals::detect_sync`]).
#[cfg(not(target_os = "linux"))]
pub async fn query_linux_portal_signals() -> Option<PortalSignals> {
    std::future::ready(None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiling_wm_detection_covers_env_vars_session_and_floating_override() {
        assert_eq!(
            detect_tiling_wm_from_vars(Some("abc123"), None, None, None, None, None),
            Some(TilingWm::Hyprland)
        );
        assert_eq!(
            detect_tiling_wm_from_vars(None, Some("/run/sway.sock"), None, None, None, None),
            Some(TilingWm::Sway)
        );
        assert_eq!(
            detect_tiling_wm_from_vars(None, None, Some("/run/niri.sock"), None, None, None),
            Some(TilingWm::Niri)
        );
        assert_eq!(
            detect_tiling_wm_from_vars(None, None, None, Some("/run/i3.sock"), None, None),
            Some(TilingWm::I3)
        );
        assert_eq!(
            detect_tiling_wm_from_vars(None, None, None, None, None, Some("Hyprland")),
            Some(TilingWm::Hyprland)
        );
        // Stale Hyprland/i3 socket vars MUST NOT override an explicit GNOME/KDE session.
        assert_eq!(
            detect_tiling_wm_from_vars(Some("stale"), None, None, None, Some("GNOME"), None),
            None
        );
    }

    #[test]
    fn auto_chrome_uses_borderless_on_tiling_wm_and_client_decorations() {
        let hypr = OsSignals {
            high_contrast: false,
            reduced_motion: false,
            tiling_wm: Some(TilingWm::Hyprland),
        };
        let resolved = hypr.resolve_chrome(WindowChromePref::Auto);
        assert_eq!(resolved, ResolvedWindowChrome::Borderless);
        assert_eq!(resolved.gpui_decorations(), WindowDecorations::Client);

        let floating = OsSignals::default();
        let resolved_float = floating.resolve_chrome(WindowChromePref::Auto);
        assert_eq!(resolved_float, ResolvedWindowChrome::Integrated);
        assert_eq!(resolved_float.gpui_decorations(), WindowDecorations::Client);
        assert_eq!(
            floating
                .resolve_chrome(WindowChromePref::Native)
                .gpui_decorations(),
            WindowDecorations::Server
        );
    }

    #[test]
    fn high_contrast_forces_opaque_window_backdrop() {
        assert_eq!(
            resolve_window_background(WindowBackdropPref::FullWindow, true),
            WindowBackgroundAppearance::Opaque
        );
        assert_eq!(
            resolve_window_background(WindowBackdropPref::Sidebar, true),
            WindowBackgroundAppearance::Opaque
        );
        assert_eq!(
            resolve_window_background(WindowBackdropPref::Solid, false),
            WindowBackgroundAppearance::Opaque
        );
        assert_ne!(
            resolve_window_background(WindowBackdropPref::FullWindow, false),
            WindowBackgroundAppearance::Opaque
        );
    }
}
