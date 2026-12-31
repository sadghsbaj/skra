//! Skra Desktop Base UI Component Kit (`apps/desktop/src/ui/`).
//!
//! Cohesive, accessible, GPU-animated desktop primitives built strictly around Skra's
//! `SkraTheme`, `n = 4.0` super-ellipses, analytical Gaussian shadows, continuous top-lit
//! Dark-Mode rims, Neutral Inverted discipline, native default arrow cursor, and `Reduced Motion`.

pub mod button;
pub mod checkbox;
pub mod checkmark;
pub mod close_button;
pub mod input;
pub mod kbd;
pub mod menu;
pub mod segmented;
pub mod slider;
pub mod spinner;
pub mod switch;
pub mod toast;
pub mod tooltip;

use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{
    DispatchPhase, Div, FocusHandle, FontWeight, Hsla, IntoElement, KeyDownEvent, LineCap,
    LineJoin, MouseDownEvent, ParentElement as _, PathBuilder, PathStyle, Pixels, SharedString,
    StrokeOptions, Styled as _, Window, canvas, div, hsla, px, rgb, svg,
};

use crate::theme::SkraTheme;
use crate::theme::squircle::{ShadowElevation, SquircleStyle, scale_alpha, squircle_canvas};

static KEYBOARD_FOCUS_VISIBLE: AtomicBool = AtomicBool::new(false);

/// Returns whether `focus_handle` should display a keyboard focus-visible ring.
///
/// Unlike GPUI's `window.last_input_was_keyboard()`, which clears on every `MouseMoveEvent`,
/// this follows W3C `:focus-visible`: keyboard input (`KeyDown`) enables focus rings and keeps
/// them visible across incidental pointer movement until an actual pointer click (`MouseDown`).
#[must_use]
pub fn is_focus_visible(focus_handle: &FocusHandle, window: &Window) -> bool {
    if !focus_handle.is_focused(window) {
        return false;
    }
    if window.last_input_was_keyboard() {
        KEYBOARD_FOCUS_VISIBLE.store(true, Ordering::Relaxed);
        return true;
    }
    KEYBOARD_FOCUS_VISIBLE.load(Ordering::Relaxed)
}

/// Zero-size window-level listener element that enables keyboard focus-visible mode on
/// `KeyDownEvent` and clears it only on `MouseDownEvent` (never on `MouseMoveEvent`).
#[must_use]
pub fn focus_modality_tracker() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_bounds, (), window, _cx| {
            window.on_key_event(|_ev: &KeyDownEvent, phase, window, _cx| {
                if phase == DispatchPhase::Capture
                    && !KEYBOARD_FOCUS_VISIBLE.swap(true, Ordering::Relaxed)
                {
                    window.refresh();
                }
            });
            window.on_mouse_event(|_ev: &MouseDownEvent, phase, window, _cx| {
                if phase == DispatchPhase::Capture
                    && KEYBOARD_FOCUS_VISIBLE.swap(false, Ordering::Relaxed)
                {
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// Shared desktop control sizing tiers calibrated at `100%` scale (`16 px` base body).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlSize {
    /// Compact control (`28 px` height, `8 px` squircle radius).
    Sm,
    /// Standard desktop control (`36 px` height, `10 px` squircle radius).
    #[default]
    Md,
    /// Prominent control (`42 px` height, `12 px` squircle radius).
    Lg,
}

impl ControlSize {
    /// Nominal unscaled control height in logical pixels (`4 px` / `2 px` desktop ladder).
    #[must_use]
    pub const fn height_px(self) -> f32 {
        match self {
            Self::Sm => 28.0,
            Self::Md => 36.0,
            Self::Lg => 42.0,
        }
    }

    /// Proportional `n = 4.0` super-ellipse radius (`≈ 0.29 * h`, strictly `< 0.35 * h`).
    #[must_use]
    pub const fn radius_px(self) -> f32 {
        match self {
            Self::Sm => 8.0,
            Self::Md => 10.0,
            Self::Lg => 12.0,
        }
    }

    /// Horizontal text padding in logical pixels (even `2 px` steps).
    #[must_use]
    pub const fn pad_x_px(self) -> f32 {
        match self {
            Self::Sm => 10.0,
            Self::Md => 14.0,
            Self::Lg => 18.0,
        }
    }

    /// Label font size in logical pixels (integer ramp for crisp fractional-DPI rendering).
    #[must_use]
    pub const fn font_size_px(self) -> f32 {
        match self {
            Self::Sm => 14.0,
            Self::Md => 15.0,
            Self::Lg => 16.0,
        }
    }

    /// Leading/trailing icon box size in logical pixels.
    #[must_use]
    pub const fn icon_px(self) -> f32 {
        match self {
            Self::Sm => 14.0,
            Self::Md => 16.0,
            Self::Lg => 18.0,
        }
    }

    /// Gap between icon and label in logical pixels.
    #[must_use]
    pub const fn gap_px(self) -> f32 {
        match self {
            Self::Sm => 6.0,
            Self::Md | Self::Lg => 8.0,
        }
    }
}

/// Builds a WCAG 2.2 SC 2.4.13 double-ring GPU super-ellipse focus-visible overlay (`2 px`
/// clear canvas gap + `2 px` high-contrast outer ring) without shifting layout.
#[must_use]
pub fn focus_ring_overlay(theme: &SkraTheme, radius_px: f32, on_inverted: bool) -> Div {
    focus_ring_overlay_custom(
        theme,
        radius_px,
        crate::theme::squircle::DEFAULT_SQUIRCLE_EXPONENT,
        2.0,
        on_inverted,
    )
}

/// Customizable variant of [`focus_ring_overlay`] supporting custom super-ellipse `exponent`
/// and `gap_px` (used by `CloseButton`, `Switch`, and flush-track `SegmentedControl` pills).
#[must_use]
pub fn focus_ring_overlay_custom(
    theme: &SkraTheme,
    radius_px: f32,
    exponent: f32,
    gap_px: f32,
    on_inverted: bool,
) -> Div {
    let p = theme.palette;
    let ring_color = if theme.is_high_contrast {
        p.primary
    } else if theme.is_dark {
        scale_alpha(p.primary, 0.88)
    } else {
        scale_alpha(p.primary, 0.82)
    };
    let ring_w_px = if theme.is_high_contrast { 2.5 } else { 2.0 };
    let total_off_px = gap_px + ring_w_px;
    // Scale super-ellipse corner radius by `1 / 1.42` of the outward offset so the outer focus
    // shoulder tracks the control's `n = 4.0` / `3.4` corner concentrically at every UI scale.
    let outer_r = theme.scaled(radius_px + total_off_px / 1.42);
    let offset = theme.scaled(total_off_px);
    let ring_stroke = theme.scaled(ring_w_px);

    let mut ring = div()
        .absolute()
        .top(-offset)
        .bottom(-offset)
        .left(-offset)
        .right(-offset)
        .child(
            squircle_canvas(
                SquircleStyle::outline(outer_r, ring_color, ring_stroke).with_exponent(exponent),
            )
            .absolute()
            .inset_0()
            .size_full(),
        );

    if on_inverted {
        let sep = if theme.is_high_contrast {
            p.surface
        } else if theme.is_dark {
            hsla(0.0, 0.0, 0.035, 0.92)
        } else {
            hsla(0.0, 0.0, 1.0, 0.95)
        };
        let moat_inset = theme.scaled(ring_w_px);
        let moat_r = theme.scaled(radius_px + gap_px / 1.42);
        ring = ring.child(
            squircle_canvas(
                SquircleStyle::outline(moat_r, sep, theme.scaled(gap_px)).with_exponent(exponent),
            )
            .absolute()
            .top(moat_inset)
            .bottom(moat_inset)
            .left(moat_inset)
            .right(moat_inset),
        );
    }

    ring
}

/// Unified Neutral Inverted fill ramp shared across Primary `SkraButton`, checked `Checkbox`,
/// and active `Switch` tracks:
/// - Dark Mode: calm off-white (`#E0E2E6`) -> lighter on hover (`#F1F3F6`) -> pure white on press (`#FFFFFF`)
/// - Light Mode: deep neutral ink (`p.primary`) -> lighter on hover (`#282B33`) -> lighter on press (`#393E49`)
/// - High Contrast: pinned to `p.primary` for maximum contrast.
#[must_use]
pub fn inverted_surface_fill(theme: &SkraTheme, hovered: bool, pressed: bool) -> Hsla {
    if theme.is_high_contrast {
        theme.palette.primary
    } else if theme.is_dark {
        if pressed {
            rgb(0xFF_FFFF).into()
        } else if hovered {
            rgb(0xF1_F3F6).into()
        } else {
            rgb(0xE0_E2E6).into()
        }
    } else if pressed {
        rgb(0x39_3E49).into()
    } else if hovered {
        rgb(0x28_2B33).into()
    } else {
        theme.palette.primary
    }
}

/// Builds Skra's elevated solid overlay surface style for `DropdownMenu`, `Select`, and `Toast`.
///
/// Light Mode (Standard) uses pure white + our 3-layer analytical Gaussian elevation shadow with
/// **zero border lines**; Dark Mode uses stepped graphite + subtle top-lit Lichtkante.
#[must_use]
pub fn overlay_panel_style(theme: &SkraTheme, radius_px: f32) -> SquircleStyle {
    let p = theme.palette;
    let r = theme.scaled(radius_px);
    if theme.is_high_contrast {
        SquircleStyle::filled(r, p.surface).with_border(p.outline, px(1.5))
    } else if theme.is_dark {
        SquircleStyle::filled(r, p.surface_container_high)
            .with_elevation_shadow(ShadowElevation::Overlay, hsla(0.0, 0.0, 0.0, 0.56))
            .with_top_highlight(hsla(0.0, 0.0, 1.0, 0.13), hsla(0.0, 0.0, 1.0, 0.055))
    } else {
        SquircleStyle::filled(r, p.surface_bright)
            .with_elevation_shadow(ShadowElevation::Overlay, hsla(0.0, 0.0, 0.0, 0.14))
    }
}

/// Creates a `PathBuilder` configured with silky rounded caps and rounded joins.
#[must_use]
pub fn rounded_stroke(width_px: f32) -> PathBuilder {
    let w = if width_px.is_finite() && width_px > 0.0 {
        width_px
    } else {
        1.5
    };
    PathBuilder::stroke(px(w)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: w,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    }))
}

/// Crisp vector icons rendered directly via GPU `PathBuilder` with rounded caps and joins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiIcon {
    /// `×` close / clear glyph.
    Close,
    /// `✓` checkmark glyph.
    Check,
    /// Downward chevron (`DropdownMenu`).
    ChevronDown,
    /// Rightward chevron (`Submenu`).
    ChevronRight,
    /// Leftward chevron (`Morph Submenu` back button).
    ChevronLeft,
    /// Stacked up/down chevrons (`Select` trigger).
    ChevronsUpDown,
    /// `+` add glyph.
    Plus,
    /// Magnifying glass search glyph.
    Search,
    /// Circled checkmark (`ToastSeverity::Success`).
    CheckCircle,
    /// Circled `i` (`ToastSeverity::Info` / `Neutral`).
    InfoCircle,
    /// Rounded warning triangle (`ToastSeverity::Warning`).
    AlertTriangle,
    /// Circled exclamation (`ToastSeverity::Error`).
    AlertCircle,
    /// Overlapping sheets duplicate icon (`MenuItem`).
    Copy,
    /// Arrow-into-tray export/download icon (`MenuItem`).
    Download,
    /// Folder icon (`MenuItem`).
    Folder,
    /// Trash bin destructive icon (`MenuItem`).
    Trash,
}

/// Optically balanced Lucide SVG stroke weight paired with adjacent text [`FontWeight`].
///
/// Compile-time enforcement of Skra's canonical icon/font pairing:
/// - `Regular` (`2.0`)   <-> `FontWeight::NORMAL` (400)
/// - `Medium` (`2.25`)   <-> `FontWeight::MEDIUM` (500)
/// - `Semibold` (`2.5`)  <-> `FontWeight::SEMIBOLD` (600) & `CloseButton`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconStroke {
    /// Lucide `stroke-width="2"` (paired with `FontWeight::NORMAL` / 400).
    Regular,
    /// Lucide `stroke-width="2.25"` (paired with `FontWeight::MEDIUM` / 500).
    Medium,
    /// Lucide `stroke-width="2.5"` (paired with `FontWeight::SEMIBOLD` / 600 & `CloseButton`).
    Semibold,
}

impl IconStroke {
    /// Maps a typographic [`FontWeight`] to the canonical Lucide stroke weight
    /// (`400 -> Regular (2.0)`, `500 -> Medium (2.25)`, `600+ -> Semibold (2.5)`).
    #[must_use]
    pub fn for_font_weight(weight: FontWeight) -> Self {
        if weight.0 >= FontWeight::SEMIBOLD.0 {
            Self::Semibold
        } else if weight.0 >= FontWeight::MEDIUM.0 {
            Self::Medium
        } else {
            Self::Regular
        }
    }

    /// Numeric logical stroke width (`2.0` / `2.25` / `2.5`) matching the Lucide SVG asset.
    #[must_use]
    pub const fn px(self) -> f32 {
        match self {
            Self::Regular => 2.0,
            Self::Medium => 2.25,
            Self::Semibold => 2.5,
        }
    }

    #[must_use]
    const fn path_weight_tag(self) -> Option<&'static str> {
        match self {
            Self::Regular => None,
            Self::Medium => Some("2.25"),
            Self::Semibold => Some("2.5"),
        }
    }
}

impl UiIcon {
    /// Canonical Lucide SVG path resolved via [`crate::assets::SkraAssets`].
    #[must_use]
    pub const fn asset_path(self) -> &'static str {
        match self {
            Self::Close => "icons/x.svg",
            Self::Check => "icons/check.svg",
            Self::ChevronDown => "icons/chevron-down.svg",
            Self::ChevronRight => "icons/chevron-right.svg",
            Self::ChevronLeft => "icons/chevron-left.svg",
            Self::ChevronsUpDown => "icons/chevrons-up-down.svg",
            Self::Plus => "icons/plus.svg",
            Self::Search => "icons/search.svg",
            Self::CheckCircle => "icons/circle-check.svg",
            Self::InfoCircle => "icons/info.svg",
            Self::AlertTriangle => "icons/triangle-alert.svg",
            Self::AlertCircle => "icons/circle-alert.svg",
            Self::Copy => "icons/copy.svg",
            Self::Download => "icons/download.svg",
            Self::Folder => "icons/folder.svg",
            Self::Trash => "icons/trash.svg",
        }
    }

    /// Asset path with a typed Lucide [`IconStroke`] weight (`2.0`, `2.25`, `2.5`, `2.75`).
    #[must_use]
    pub fn weighted_asset_path(self, stroke: IconStroke) -> SharedString {
        let base = self.asset_path();
        match stroke.path_weight_tag() {
            None => SharedString::from(base),
            Some(weight) => {
                let filename = base.strip_prefix("icons/").unwrap_or(base);
                SharedString::from(format!("icons@{weight}/{filename}"))
            }
        }
    }

    /// Exhaustive icon catalog verified by unit tests against embedded Lucide assets.
    pub const ALL: [Self; 16] = [
        Self::Close,
        Self::Check,
        Self::ChevronDown,
        Self::ChevronRight,
        Self::ChevronLeft,
        Self::ChevronsUpDown,
        Self::Plus,
        Self::Search,
        Self::CheckCircle,
        Self::InfoCircle,
        Self::AlertTriangle,
        Self::AlertCircle,
        Self::Copy,
        Self::Download,
        Self::Folder,
        Self::Trash,
    ];
}

/// Renders a crisp Lucide SVG [`UiIcon`] via GPUI's native vector asset pipeline using a
/// compile-time-enforced [`IconStroke`] paired with adjacent text weight.
#[must_use]
pub fn render_icon(icon: UiIcon, size: Pixels, stroke: IconStroke, color: Hsla) -> Div {
    div()
        .w(size)
        .h(size)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(icon.weighted_asset_path(stroke))
                .size(size)
                .text_color(color),
        )
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AssetSource as _, FontWeight};

    use super::{IconStroke, UiIcon};
    use crate::assets::SkraAssets;

    #[test]
    fn all_ui_icons_resolve_to_valid_embedded_lucide_svgs() {
        assert_eq!(
            IconStroke::for_font_weight(FontWeight::NORMAL),
            IconStroke::Regular
        );
        assert_eq!(
            IconStroke::for_font_weight(FontWeight::MEDIUM),
            IconStroke::Medium
        );
        assert_eq!(
            IconStroke::for_font_weight(FontWeight::SEMIBOLD),
            IconStroke::Semibold
        );

        for icon in UiIcon::ALL {
            let loaded = SkraAssets.load(icon.asset_path());
            assert!(
                loaded.is_ok(),
                "failed loading icon {:?} ({})",
                icon,
                icon.asset_path()
            );
            let bytes = loaded.ok().flatten();
            assert!(
                bytes
                    .as_deref()
                    .is_some_and(|b| b.windows(4).any(|w| w == b"<svg")),
                "missing or invalid Lucide SVG payload for {:?} ({})",
                icon,
                icon.asset_path()
            );
        }

        for (stroke, expected) in [
            (IconStroke::Medium, "stroke-width=\"2.25\""),
            (IconStroke::Semibold, "stroke-width=\"2.5\""),
        ] {
            let weighted = SkraAssets
                .load(UiIcon::Close.weighted_asset_path(stroke).as_ref())
                .ok()
                .flatten();
            assert!(
                weighted
                    .as_deref()
                    .and_then(|b| core::str::from_utf8(b).ok())
                    .is_some_and(|s| s.contains(expected)),
                "weighted Lucide SVG for {stroke:?} must contain {expected}"
            );
        }
    }
}
