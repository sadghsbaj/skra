//! Resolved runtime theme state (`SkraTheme`) synchronizing OKLCH tokens, High Contrast,
//! `uiScale`, Reduced Motion, typography, and window backdrop with GPUI & `gpui-component`.

pub mod motion;
pub mod palette;
pub mod squircle;

use std::path::Path;
use std::sync::{Arc, LazyLock};

use gpui_kit::base::TypographyTokens;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{
    App, FontFeatures, Pixels, SharedString, Window, WindowAppearance, WindowBackgroundAppearance,
    px,
};

use crate::assets::{DEFAULT_MONO_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY};
use crate::prefs::fonts::{font_family_is_available, try_register_imported_font_set};
use crate::prefs::os::{OsSignals, ResolvedWindowChrome, resolve_window_background};
use crate::prefs::{
    AppPreferences, AppearancePref, ContrastPref, FontChoice, MotionPref, WindowBackdropPref,
};
use crate::theme::palette::SkraPalette;

/// Base root font size (`16 px` at 100% scale; drives `Theme.font_size` and `window.rem_size`).
pub const BASE_ROOT_FONT_SIZE_PX: f32 = 16.0;

/// Base monospace font size (`13 px` at 100% scale).
pub const BASE_MONO_FONT_SIZE_PX: f32 = 13.0;

/// Cached OpenType `tnum` (Tabular Figures) feature list so UI Sans numbers (`Inter`) align
/// pixel-precisely in tables, ledgers, and KPIs without switching to a coding monospace font.
#[must_use]
pub fn tabular_nums() -> FontFeatures {
    static TNUM: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".to_owned(), 1)]));
    FontFeatures(Arc::clone(&TNUM))
}

/// Fully resolved desktop theme computed from [`AppPreferences`], [`OsSignals`], and GPUI's
/// [`WindowAppearance`].
#[derive(Clone, Debug)]
pub struct SkraTheme {
    /// Effective Light (`false`) or Dark (`true`) mode.
    pub is_dark: bool,
    /// Effective WCAG AAA High Contrast mode.
    pub is_high_contrast: bool,
    /// Effective Reduced Motion state.
    pub reduced_motion: bool,
    /// Effective UI scale factor (`0.85..=1.25`).
    pub scale_factor: f32,
    /// Effective window backdrop preference (forced `Solid` when `is_high_contrast` is `true`).
    pub backdrop: WindowBackdropPref,
    /// Effective GPUI window background appearance mapped for the current OS.
    pub window_background: WindowBackgroundAppearance,
    /// Resolved window chrome mode (`Integrated` | `Native` | `Borderless`).
    pub window_chrome: ResolvedWindowChrome,
    /// Resolved UI font family name.
    pub ui_font_family: SharedString,
    /// Resolved monospace font family name.
    pub mono_font_family: SharedString,
    /// Semantic color palette matching `(is_dark, is_high_contrast)`.
    pub palette: SkraPalette,
}

impl SkraTheme {
    /// Resolves a concrete [`SkraTheme`] from device preferences, OS signals, and window
    /// appearance. Registers imported custom fonts once per `App` (via `RegisteredImportedFonts`
    /// cache) and verifies font family availability in GPUI's text system, falling back cleanly
    /// to bundled `Inter` / `JetBrains Mono` on any error.
    #[must_use]
    pub fn resolve(
        prefs: &AppPreferences,
        os: OsSignals,
        window_appearance: WindowAppearance,
        fonts_dir: Option<&Path>,
        mut cx: Option<&mut App>,
    ) -> Self {
        let is_dark = match prefs.appearance {
            AppearancePref::System => matches!(
                window_appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            AppearancePref::Light => false,
            AppearancePref::Dark => true,
        };

        let is_high_contrast = match prefs.contrast {
            ContrastPref::System => os.high_contrast,
            ContrastPref::Standard => false,
            ContrastPref::Medium | ContrastPref::High => true,
        };

        let reduced_motion = match prefs.motion {
            MotionPref::System => os.reduced_motion,
            MotionPref::Full => false,
            MotionPref::Reduced => true,
        };

        let scale_factor = prefs.ui_scale.factor();
        let backdrop = if is_high_contrast {
            WindowBackdropPref::Solid
        } else {
            prefs.window_backdrop
        };
        let window_background = resolve_window_background(backdrop, is_high_contrast);
        let window_chrome = os.resolve_chrome(prefs.window_chrome);

        let ui_font_family = resolve_font_choice(
            &prefs.ui_font,
            DEFAULT_UI_FONT_FAMILY,
            SharedString::from(".SystemUIFont"),
            fonts_dir,
            cx.as_deref_mut(),
        );
        let mono_font_family = resolve_font_choice(
            &prefs.mono_font,
            DEFAULT_MONO_FONT_FAMILY,
            TypographyTokens::default().mono,
            fonts_dir,
            cx,
        );
        let palette = SkraPalette::for_theme(is_dark, is_high_contrast);

        Self {
            is_dark,
            is_high_contrast,
            reduced_motion,
            scale_factor,
            backdrop,
            window_background,
            window_chrome,
            ui_font_family,
            mono_font_family,
            palette,
        }
    }

    /// Root font size in logical pixels (`16.0 * scale_factor`), applied to `Theme.font_size`.
    #[must_use]
    pub fn root_font_size(&self) -> Pixels {
        px(BASE_ROOT_FONT_SIZE_PX * self.scale_factor)
    }

    /// Monospace font size in logical pixels (`13.0 * scale_factor`).
    #[must_use]
    pub fn mono_font_size(&self) -> Pixels {
        px(BASE_MONO_FONT_SIZE_PX * self.scale_factor)
    }

    /// Scales a base pixel metric by `self.scale_factor`.
    #[must_use]
    pub fn scaled(&self, base_px: f32) -> Pixels {
        px(base_px * self.scale_factor)
    }

    /// Applies this resolved theme to GPUI & `gpui-component` through `Theme::update(cx, ...)`.
    ///
    /// - Maps Skra's Neutral Inverted & WCAG AAA semantic colors onto `gpui-component`'s
    ///   `ThemeColor` (eliminating shadcn default blue accents across tables, lists, inputs,
    ///   selections, buttons, and popovers).
    /// - Uses translucent `background` when `backdrop != Solid` so `Root` does not block
    ///   native Wayland blur / Windows Mica translucency.
    /// - Updates `Theme.font_size`, `mono_font_size`, `font_family`, and `mono_font_family`
    ///   inside `Theme::update` so `tokens.reconcile` and `Theme::sync_base` stay synchronized
    ///   and `RootPlugin::prepare` preserves `uiScale` across every frame.
    pub fn apply_to_gpui(&self, window: Option<&mut Window>, cx: &mut App) {
        let mode = if self.is_dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, None, cx);

        let p = self.palette;
        let root_bg = match self.backdrop {
            WindowBackdropPref::Solid => p.surface,
            WindowBackdropPref::Sidebar | WindowBackdropPref::FullWindow => p.surface.opacity(0.86),
        };
        let root_font_size = self.root_font_size();
        let mono_font_size = self.mono_font_size();
        let ui_font = self.ui_font_family.clone();
        let mono_font = self.mono_font_family.clone();
        let border_col = if self.is_high_contrast {
            p.outline
        } else {
            p.outline_variant
        };

        Theme::update(cx, |theme| {
            theme.font_size = root_font_size;
            theme.mono_font_size = mono_font_size;
            theme.font_family = ui_font;
            theme.mono_font_family = mono_font;
            apply_palette_to_theme_colors(&p, root_bg, border_col, &mut theme.colors);
        });

        cx.set_reduce_motion(self.reduced_motion);

        if let Some(win) = window {
            win.set_rem_size(self.root_font_size());
            win.set_background_appearance(self.window_background);
            win.refresh();
        }
    }
}

fn apply_palette_to_theme_colors(
    p: &SkraPalette,
    root_bg: gpui_kit::Hsla,
    border_col: gpui_kit::Hsla,
    c: &mut gpui_kit::component::ThemeColor,
) {
    c.background = root_bg;
    c.foreground = p.on_surface;
    c.border = border_col;
    c.window_border = border_col;
    c.input = border_col;
    c.ring = p.primary;
    c.caret = p.primary;

    c.primary = p.primary;
    c.primary_foreground = p.on_primary;
    c.primary_hover = p.primary.opacity(0.9);
    c.primary_active = p.primary.opacity(0.82);

    c.secondary = p.secondary_container;
    c.secondary_foreground = p.on_secondary_container;
    c.secondary_hover = p.surface_container_high;
    c.secondary_active = p.surface_container_highest;

    c.accent = p.surface_container_high;
    c.accent_foreground = p.on_surface;
    c.muted = p.surface_container;
    c.muted_foreground = p.on_surface_variant;

    c.popover = p.surface_container_high;
    c.popover_foreground = p.on_surface;
    c.group_box = p.surface_container_low;
    c.group_box_foreground = p.on_surface;

    c.sidebar = p.surface_container_low;
    c.sidebar_foreground = p.on_surface;
    c.sidebar_border = border_col;
    c.sidebar_primary = p.primary;
    c.sidebar_primary_foreground = p.on_primary;
    c.sidebar_accent = p.surface_container_high;
    c.sidebar_accent_foreground = p.on_surface;

    c.title_bar = p.surface_container_low;
    c.title_bar_border = border_col;
    c.status_bar = p.surface_container_low;
    c.status_bar_border = border_col;

    c.list = p.surface;
    c.list_even = p.surface_container_low;
    c.list_head = p.surface_container_low;
    c.list_hover = p.surface_container;
    c.list_active = p.primary_container;
    c.list_active_border = p.primary;
    c.list_highlight_foreground = p.on_primary_container;

    c.table = p.surface;
    c.table_even = p.surface_container_low;
    c.table_head = p.surface_container_low;
    c.table_head_foreground = p.on_surface_variant;
    c.table_foot = p.surface_container_low;
    c.table_foot_foreground = p.on_surface_variant;
    c.table_hover = p.surface_container;
    c.table_active = p.primary_container;
    c.table_active_border = p.primary;
    c.table_row_border = border_col;

    c.tab_bar = p.surface_container_low;
    c.tab_bar_segmented = p.surface_container;
    c.tab = p.surface_container_low;
    c.tab_foreground = p.on_surface_variant;
    c.tab_active = p.surface_container_high;
    c.tab_active_foreground = p.on_surface;

    c.selection = p.primary_container;
    c.drag_border = p.primary;
    c.drop_target = p.primary_container.opacity(0.6);
    c.link = p.primary;
    c.link_hover = p.primary.opacity(0.85);
    c.link_active = p.primary.opacity(0.75);

    c.danger = p.error;
    c.danger_foreground = p.on_error;
    c.danger_hover = p.error.opacity(0.9);
    c.danger_active = p.error.opacity(0.82);

    c.warning = p.warning;
    c.warning_foreground = p.on_warning;
    c.warning_hover = p.warning.opacity(0.9);
    c.warning_active = p.warning.opacity(0.82);

    c.success = p.success;
    c.success_foreground = p.on_success;
    c.success_hover = p.success.opacity(0.9);
    c.success_active = p.success.opacity(0.82);

    c.info = p.tertiary;
    c.info_foreground = p.on_tertiary;
    c.info_hover = p.tertiary.opacity(0.9);
    c.info_active = p.tertiary.opacity(0.82);

    c.chart_1 = p.chart_series[0];
    c.chart_2 = p.chart_series[1];
    c.chart_3 = p.chart_series[2];
    c.chart_4 = p.chart_series[3];
    c.chart_5 = p.chart_series[4];
    c.chart_grid = p.outline_variant;
}

fn resolve_font_choice(
    choice: &FontChoice,
    bundled_default: &'static str,
    system_default: SharedString,
    fonts_dir: Option<&Path>,
    cx: Option<&mut App>,
) -> SharedString {
    match choice {
        FontChoice::Bundled => SharedString::from(bundled_default),
        FontChoice::System => system_default,
        FontChoice::Installed { family } => {
            let trimmed = family.trim();
            if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
                return SharedString::from(bundled_default);
            }
            match cx {
                Some(app) if font_family_is_available(trimmed, app) => {
                    SharedString::from(trimmed.to_owned())
                }
                None => SharedString::from(trimmed.to_owned()),
                Some(_) => SharedString::from(bundled_default),
            }
        }
        FontChoice::Imported { files } => {
            let trimmed = files.family_name.trim();
            if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
                return SharedString::from(bundled_default);
            }
            if let (Some(dir), Some(app)) = (fonts_dir, cx)
                && try_register_imported_font_set(dir, files, app)
            {
                return SharedString::from(trimmed.to_owned());
            }
            SharedString::from(bundled_default)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::UiScale;

    #[test]
    fn resolves_system_overrides_and_forces_solid_backdrop_on_high_contrast() {
        let prefs = AppPreferences {
            appearance: AppearancePref::System,
            contrast: ContrastPref::System,
            motion: MotionPref::System,
            ui_scale: UiScale::Pct125,
            window_backdrop: WindowBackdropPref::FullWindow,
            ui_font: FontChoice::System,
            mono_font: FontChoice::System,
            ..AppPreferences::default()
        };
        let os = OsSignals {
            high_contrast: true,
            reduced_motion: true,
            tiling_wm: None,
        };
        let theme = SkraTheme::resolve(&prefs, os, WindowAppearance::Dark, None, None);
        assert!(theme.is_dark);
        assert!(theme.is_high_contrast);
        assert!(theme.reduced_motion);
        assert_eq!(theme.backdrop, WindowBackdropPref::Solid);
        assert_eq!(theme.window_background, WindowBackgroundAppearance::Opaque);
        assert!((f32::from(theme.root_font_size()) - 20.0).abs() < f32::EPSILON);
        assert_eq!(theme.ui_font_family.as_ref(), ".SystemUIFont");
        assert_ne!(
            theme.mono_font_family.as_ref(),
            ".SystemUIFont",
            "system mono font must not map to proportional UI font"
        );
    }
}
