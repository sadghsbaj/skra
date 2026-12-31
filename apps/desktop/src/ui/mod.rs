//! Skra Desktop Base UI Component Kit (`apps/desktop/src/ui/`).
//!
//! Cohesive, accessible, GPU-animated desktop primitives built strictly around Skra's
//! `SkraTheme`, `n = 4.0` super-ellipses, analytical Gaussian shadows, continuous top-lit
//! Dark-Mode rims, Neutral Inverted discipline, native default arrow cursor, and `Reduced Motion`.

pub mod button;
pub mod checkbox;
pub mod input;
pub mod kbd;
pub mod menu;
pub mod segmented;
pub mod slider;
pub mod switch;
pub mod toast;
pub mod tooltip;

use gpui_kit::{
    Div, Hsla, LineCap, LineJoin, ParentElement as _, PathBuilder, PathStyle, Pixels,
    StrokeOptions, Styled as _, canvas, div, hsla, point, px,
};

use crate::theme::SkraTheme;
use crate::theme::squircle::{ShadowElevation, SquircleStyle, scale_alpha, squircle_canvas};

/// Shared desktop control sizing tiers calibrated at `100%` scale (`16 px` base body).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlSize {
    /// Compact control (`28 px` height, `8.5 px` squircle radius).
    Sm,
    /// Standard desktop control (`36 px` height, `11.0 px` squircle radius).
    #[default]
    Md,
    /// Prominent control (`42 px` height, `13.5 px` squircle radius).
    Lg,
}

impl ControlSize {
    /// Nominal unscaled control height in logical pixels.
    #[must_use]
    pub const fn height_px(self) -> f32 {
        match self {
            Self::Sm => 28.0,
            Self::Md => 36.0,
            Self::Lg => 42.0,
        }
    }

    /// Proportional `n = 4.0` super-ellipse radius (`r * 1.42 < h * 0.5`).
    #[must_use]
    pub const fn radius_px(self) -> f32 {
        match self {
            Self::Sm => 8.5,
            Self::Md => 11.0,
            Self::Lg => 13.5,
        }
    }

    /// Horizontal text padding in logical pixels.
    #[must_use]
    pub const fn pad_x_px(self) -> f32 {
        match self {
            Self::Sm => 11.0,
            Self::Md => 15.0,
            Self::Lg => 20.0,
        }
    }

    /// Label font size in logical pixels.
    #[must_use]
    pub const fn font_size_px(self) -> f32 {
        match self {
            Self::Sm => 13.5,
            Self::Md => 14.5,
            Self::Lg => 15.5,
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
            Self::Md => 7.0,
            Self::Lg => 8.0,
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
    let outer_r = theme.scaled(radius_px + total_off_px);
    let offset = theme.scaled(total_off_px);

    let mut ring = div()
        .absolute()
        .top(-offset)
        .bottom(-offset)
        .left(-offset)
        .right(-offset)
        .child(
            squircle_canvas(
                SquircleStyle::outline(outer_r, ring_color, px(ring_w_px)).with_exponent(exponent),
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
        ring = ring.child(
            squircle_canvas(
                SquircleStyle::outline(theme.scaled(radius_px + gap_px), sep, px(1.5))
                    .with_exponent(exponent),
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

/// Renders a GPU-stroked [`UiIcon`] centered inside a square `size` box.
#[must_use]
pub fn render_icon(icon: UiIcon, size: Pixels, stroke_px: f32, color: Hsla) -> Div {
    div().w(size).h(size).flex_shrink_0().child(
        canvas(
            move |_bounds, _window, _cx| (),
            move |bounds, (), window, _cx| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                if !w.is_finite() || !h.is_finite() || w <= 1.0 || h <= 1.0 {
                    return;
                }
                let x0 = f32::from(bounds.origin.x);
                let y0 = f32::from(bounds.origin.y);
                let pt = |nx: f32, ny: f32| point(px(x0 + nx * w), px(y0 + ny * h));
                let mut pb = rounded_stroke(stroke_px);
                trace_icon(&mut pb, icon, pt);
                if let Ok(path) = pb.build() {
                    window.paint_path(path, color);
                }
            },
        )
        .size_full(),
    )
}

fn trace_icon(
    pb: &mut PathBuilder,
    icon: UiIcon,
    pt: impl Fn(f32, f32) -> gpui_kit::Point<Pixels>,
) {
    match icon {
        UiIcon::Close
        | UiIcon::Check
        | UiIcon::ChevronDown
        | UiIcon::ChevronRight
        | UiIcon::ChevronLeft
        | UiIcon::ChevronsUpDown
        | UiIcon::Plus
        | UiIcon::Search => trace_navigation_icon(pb, icon, &pt),
        UiIcon::CheckCircle
        | UiIcon::InfoCircle
        | UiIcon::AlertTriangle
        | UiIcon::AlertCircle
        | UiIcon::Copy
        | UiIcon::Download
        | UiIcon::Folder
        | UiIcon::Trash => trace_action_icon(pb, icon, &pt),
    }
}

fn trace_navigation_icon(
    pb: &mut PathBuilder,
    icon: UiIcon,
    pt: &impl Fn(f32, f32) -> gpui_kit::Point<Pixels>,
) {
    match icon {
        UiIcon::Close => {
            pb.move_to(pt(0.24, 0.24));
            pb.line_to(pt(0.76, 0.76));
            pb.move_to(pt(0.76, 0.24));
            pb.line_to(pt(0.24, 0.76));
        }
        UiIcon::Check => {
            pb.move_to(pt(0.20, 0.53));
            pb.line_to(pt(0.42, 0.75));
            pb.line_to(pt(0.82, 0.28));
        }
        UiIcon::ChevronDown => {
            pb.move_to(pt(0.24, 0.38));
            pb.line_to(pt(0.50, 0.64));
            pb.line_to(pt(0.76, 0.38));
        }
        UiIcon::ChevronRight => {
            pb.move_to(pt(0.38, 0.24));
            pb.line_to(pt(0.64, 0.50));
            pb.line_to(pt(0.38, 0.76));
        }
        UiIcon::ChevronLeft => {
            pb.move_to(pt(0.62, 0.24));
            pb.line_to(pt(0.36, 0.50));
            pb.line_to(pt(0.62, 0.76));
        }
        UiIcon::ChevronsUpDown => {
            pb.move_to(pt(0.30, 0.38));
            pb.line_to(pt(0.50, 0.20));
            pb.line_to(pt(0.70, 0.38));
            pb.move_to(pt(0.30, 0.62));
            pb.line_to(pt(0.50, 0.80));
            pb.line_to(pt(0.70, 0.62));
        }
        UiIcon::Plus => {
            pb.move_to(pt(0.50, 0.20));
            pb.line_to(pt(0.50, 0.80));
            pb.move_to(pt(0.20, 0.50));
            pb.line_to(pt(0.80, 0.50));
        }
        UiIcon::Search => {
            trace_circle(pb, 0.44, 0.44, 0.26, pt);
            pb.move_to(pt(0.63, 0.63));
            pb.line_to(pt(0.84, 0.84));
        }
        _ => {}
    }
}

fn trace_action_icon(
    pb: &mut PathBuilder,
    icon: UiIcon,
    pt: &impl Fn(f32, f32) -> gpui_kit::Point<Pixels>,
) {
    match icon {
        UiIcon::CheckCircle => {
            trace_circle(pb, 0.50, 0.50, 0.39, pt);
            pb.move_to(pt(0.33, 0.51));
            pb.line_to(pt(0.45, 0.63));
            pb.line_to(pt(0.68, 0.38));
        }
        UiIcon::InfoCircle => {
            trace_circle(pb, 0.50, 0.50, 0.39, pt);
            pb.move_to(pt(0.50, 0.46));
            pb.line_to(pt(0.50, 0.68));
            pb.move_to(pt(0.50, 0.32));
            pb.line_to(pt(0.50, 0.33));
        }
        UiIcon::AlertTriangle => {
            pb.move_to(pt(0.50, 0.14));
            pb.line_to(pt(0.88, 0.82));
            pb.line_to(pt(0.12, 0.82));
            pb.close();
            pb.move_to(pt(0.50, 0.40));
            pb.line_to(pt(0.50, 0.58));
            pb.move_to(pt(0.50, 0.70));
            pb.line_to(pt(0.50, 0.71));
        }
        UiIcon::AlertCircle => {
            trace_circle(pb, 0.50, 0.50, 0.39, pt);
            pb.move_to(pt(0.50, 0.31));
            pb.line_to(pt(0.50, 0.54));
            pb.move_to(pt(0.50, 0.67));
            pb.line_to(pt(0.50, 0.68));
        }
        UiIcon::Copy => {
            pb.move_to(pt(0.22, 0.62));
            pb.line_to(pt(0.18, 0.62));
            pb.line_to(pt(0.18, 0.18));
            pb.line_to(pt(0.62, 0.18));
            pb.line_to(pt(0.62, 0.22));
            pb.move_to(pt(0.38, 0.38));
            pb.line_to(pt(0.82, 0.38));
            pb.line_to(pt(0.82, 0.82));
            pb.line_to(pt(0.38, 0.82));
            pb.close();
        }
        UiIcon::Download => {
            pb.move_to(pt(0.18, 0.64));
            pb.line_to(pt(0.18, 0.80));
            pb.line_to(pt(0.82, 0.80));
            pb.line_to(pt(0.82, 0.64));
            pb.move_to(pt(0.50, 0.18));
            pb.line_to(pt(0.50, 0.60));
            pb.move_to(pt(0.33, 0.44));
            pb.line_to(pt(0.50, 0.61));
            pb.line_to(pt(0.67, 0.44));
        }
        UiIcon::Folder => {
            pb.move_to(pt(0.16, 0.24));
            pb.line_to(pt(0.40, 0.24));
            pb.line_to(pt(0.48, 0.34));
            pb.line_to(pt(0.84, 0.34));
            pb.line_to(pt(0.84, 0.78));
            pb.line_to(pt(0.16, 0.78));
            pb.close();
        }
        UiIcon::Trash => {
            pb.move_to(pt(0.18, 0.28));
            pb.line_to(pt(0.82, 0.28));
            pb.move_to(pt(0.38, 0.28));
            pb.line_to(pt(0.38, 0.18));
            pb.line_to(pt(0.62, 0.18));
            pb.line_to(pt(0.62, 0.28));
            pb.move_to(pt(0.26, 0.28));
            pb.line_to(pt(0.30, 0.82));
            pb.line_to(pt(0.70, 0.82));
            pb.line_to(pt(0.74, 0.28));
            pb.move_to(pt(0.43, 0.44));
            pb.line_to(pt(0.44, 0.68));
            pb.move_to(pt(0.57, 0.44));
            pb.line_to(pt(0.56, 0.68));
        }
        _ => {}
    }
}

fn trace_circle(
    pb: &mut PathBuilder,
    cx: f32,
    cy: f32,
    radius: f32,
    pt: &impl Fn(f32, f32) -> gpui_kit::Point<Pixels>,
) {
    let steps = 16usize;
    for i in 0..=steps {
        let t = (f32::from(u16::try_from(i).unwrap_or(0)) / 16.0) * core::f32::consts::TAU;
        let (s, c) = t.sin_cos();
        let p = pt(cx + radius * c, cy + radius * s);
        if i == 0 {
            pb.move_to(p);
        } else {
            pb.line_to(p);
        }
    }
}
