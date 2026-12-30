//! GPU continuous-corner Super-Ellipse (`Squircle`) geometry helper built directly on
//! GPUI's `PathBuilder::cubic_bezier_to` (zero external UI crates).
//!
//! ## Clipping Note (GPUI Single-Pass Forward Renderer)
//! GPUI's `ContentMask` clipping is rectangular, so `PathBuilder` squircles render crisp
//! **backgrounds, borders, and focus rings** for islands, cards, buttons, menus, and modals.
//! Child content that needs corner clipping (scroll containers, Gallery image thumbnails)
//! uses inset padding + standard `rounded(...)` or CPU-side corner masking before texture upload.

use gpui_kit::{
    Bounds, Canvas, Div, Hsla, ParentElement as _, Path, PathBuilder, Pixels, Styled as _, canvas,
    div, point, px,
};

/// Default corner smoothing factor (`0.6` matches iOS / Figma continuous-corner squircles).
pub const DEFAULT_SQUIRCLE_SMOOTHING: f32 = 0.6;

/// Visual styling specification for a painted [`Squircle`] surface.
#[derive(Clone, Copy, Debug)]
pub struct SquircleStyle {
    /// Nominal corner radius in logical pixels (clamped to `min(width, height) / 2`).
    pub radius: Pixels,
    /// Continuous-corner smoothing factor in `0.0..=1.0` (0.0 ≈ circular arc, 0.6 = squircle).
    pub smoothing: f32,
    /// Optional interior fill color.
    pub fill: Option<Hsla>,
    /// Optional outline stroke color (used e.g. in High Contrast mode or focus/pulse rings).
    pub border_color: Option<Hsla>,
    /// Border stroke width in logical pixels (ignored if `border_color` is `None` or `<= 0`).
    pub border_width: Pixels,
}

impl SquircleStyle {
    /// Creates a filled borderless squircle surface (Neutral Inverted island default).
    #[must_use]
    pub const fn filled(radius: Pixels, fill: Hsla) -> Self {
        Self {
            radius,
            smoothing: DEFAULT_SQUIRCLE_SMOOTHING,
            fill: Some(fill),
            border_color: None,
            border_width: px(0.0),
        }
    }

    /// Attaches a continuous squircle border stroke (e.g. for High Contrast or focus rings).
    #[must_use]
    pub const fn with_border(mut self, color: Hsla, width: Pixels) -> Self {
        self.border_color = Some(color);
        self.border_width = width;
        self
    }

    /// Overrides corner smoothing (`0.0..=1.0`).
    #[must_use]
    pub const fn with_smoothing(mut self, smoothing: f32) -> Self {
        self.smoothing = smoothing;
        self
    }
}

/// Builds a closed continuous-corner squircle [`Path`] inside `bounds` (for fill or stroke).
///
/// - `inset_px`: explicit inward inset (e.g. `border_width * 0.5` when painting a fill under a
///   stroke to prevent fill-colored AA fringing outside the stroke).
/// - `stroke_width`: when `Some(sw)`, `sw` MUST be finite and `> 0.0` (otherwise returns `None`
///   instead of silently falling through to a fill path).
///
/// Returns `None` if `bounds` has non-positive or non-finite dimensions.
#[must_use]
pub fn build_squircle_path(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    smoothing: f32,
    stroke_width: Option<Pixels>,
) -> Option<Path> {
    build_squircle_path_inset(bounds, radius, smoothing, px(0.0), stroke_width)
}

/// Internal builder supporting explicit inward `extra_inset` for AA-clean fill+stroke pairs.
#[must_use]
fn build_squircle_path_inset(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    smoothing: f32,
    extra_inset: Pixels,
    stroke_width: Option<Pixels>,
) -> Option<Path> {
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }

    let stroke_inset = match stroke_width {
        Some(sw) => {
            let s: f32 = sw.into();
            if !s.is_finite() || s <= 0.0 {
                return None;
            }
            s * 0.5
        }
        None => 0.0,
    };
    let raw_extra: f32 = extra_inset.into();
    let extra = if raw_extra.is_finite() && raw_extra > 0.0 {
        raw_extra
    } else {
        0.0
    };
    let inset = stroke_inset + extra;

    let x0 = f32::from(bounds.origin.x) + inset;
    let y0 = f32::from(bounds.origin.y) + inset;
    let iw = (w - inset * 2.0).max(0.0);
    let ih = (h - inset * 2.0).max(0.0);
    if iw <= 0.0 || ih <= 0.0 {
        return None;
    }
    let x1 = x0 + iw;
    let y1 = y0 + ih;

    let raw_r: f32 = radius.into();
    let r = if raw_r.is_finite() && raw_r > 0.0 {
        (raw_r - inset).max(0.0).min(iw * 0.5).min(ih * 0.5)
    } else {
        0.0
    };
    let smooth = if smoothing.is_finite() {
        smoothing.clamp(0.0, 1.0)
    } else {
        DEFAULT_SQUIRCLE_SMOOTHING
    };

    let mut pb = match stroke_width {
        Some(sw) => PathBuilder::stroke(sw),
        None => PathBuilder::fill(),
    };

    if r <= 0.25 {
        pb.move_to(point(px(x0), px(y0)));
        pb.line_to(point(px(x1), px(y0)));
        pb.line_to(point(px(x1), px(y1)));
        pb.line_to(point(px(x0), px(y1)));
        pb.close();
        return pb.build().ok();
    }

    // Continuous-corner super-ellipse approximation:
    // Extend corner tangent start by `p = min(r * (1 + 0.45 * smooth), half_edge)` while keeping
    // the cubic Bézier handles pulled inward for smooth curvature transition (G2-like feel).
    let ext = 1.0 + 0.45 * smooth;
    let corner_w = (r * ext).min(iw * 0.5);
    let corner_h = (r * ext).min(ih * 0.5);
    let ratio = 0.552_284_8 + 0.22 * smooth;
    let handle_w = (corner_w * ratio).min(corner_w);
    let handle_h = (corner_h * ratio).min(corner_h);

    pb.move_to(point(px(x0 + corner_w), px(y0)));
    pb.line_to(point(px(x1 - corner_w), px(y0)));

    // Top-right squircle corner
    pb.cubic_bezier_to(
        point(px(x1), px(y0 + corner_h)),
        point(px(x1 - corner_w + handle_w), px(y0)),
        point(px(x1), px(y0 + corner_h - handle_h)),
    );
    pb.line_to(point(px(x1), px(y1 - corner_h)));

    // Bottom-right squircle corner
    pb.cubic_bezier_to(
        point(px(x1 - corner_w), px(y1)),
        point(px(x1), px(y1 - corner_h + handle_h)),
        point(px(x1 - corner_w + handle_w), px(y1)),
    );
    pb.line_to(point(px(x0 + corner_w), px(y1)));

    // Bottom-left squircle corner
    pb.cubic_bezier_to(
        point(px(x0), px(y1 - corner_h)),
        point(px(x0 + corner_w - handle_w), px(y1)),
        point(px(x0), px(y1 - corner_h + handle_h)),
    );
    pb.line_to(point(px(x0), px(y0 + corner_h)));

    // Top-left squircle corner
    pb.cubic_bezier_to(
        point(px(x0 + corner_w), px(y0)),
        point(px(x0), px(y0 + corner_h - handle_h)),
        point(px(x0 + corner_w - handle_w), px(y0)),
    );

    pb.close();
    pb.build().ok()
}

/// Paints a GPU squircle background + optional border filling its layout bounds.
#[must_use]
pub fn squircle_canvas(style: SquircleStyle) -> Canvas<()> {
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let bw: f32 = style.border_width.into();
            let has_valid_border = style.border_color.is_some() && bw.is_finite() && bw > 0.0;
            // When both fill and border are active, inset the fill to the stroke centerline
            // so fill pixels never bleed past curved borders as outer AA fringes.
            let fill_inset = if has_valid_border {
                px(bw * 0.5)
            } else {
                px(0.0)
            };

            if let Some(fill) = style.fill
                && let Some(path) = build_squircle_path_inset(
                    bounds,
                    style.radius,
                    style.smoothing,
                    fill_inset,
                    None,
                )
            {
                window.paint_path(path, fill);
            }
            if has_valid_border
                && let Some(border_color) = style.border_color
                && let Some(path) = build_squircle_path(
                    bounds,
                    style.radius,
                    style.smoothing,
                    Some(style.border_width),
                )
            {
                window.paint_path(path, border_color);
            }
        },
    )
}

/// Creates a positioned `Div` whose background and optional border are GPU-painted as a
/// continuous-corner squircle behind its children.
#[must_use]
pub fn squircle_box(style: SquircleStyle) -> Div {
    div()
        .relative()
        .child(squircle_canvas(style).absolute().inset_0().size_full())
}

#[cfg(test)]
mod tests {
    use gpui_kit::size;

    use super::*;

    #[test]
    fn builds_valid_paths_for_normal_pill_and_zero_radius_bounds() {
        let normal = Bounds::new(point(px(0.0), px(0.0)), size(px(240.0), px(120.0)));
        assert!(build_squircle_path(normal, px(16.0), DEFAULT_SQUIRCLE_SMOOTHING, None).is_some());
        assert!(
            build_squircle_path(normal, px(16.0), DEFAULT_SQUIRCLE_SMOOTHING, Some(px(1.5)))
                .is_some()
        );
        assert!(build_squircle_path(normal, px(999.0), 1.0, None).is_some());
        assert!(build_squircle_path(normal, px(0.0), 0.6, None).is_some());
    }

    #[test]
    fn rejects_empty_non_finite_and_invalid_stroke_widths() {
        let empty = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(100.0)));
        assert!(build_squircle_path(empty, px(12.0), 0.6, None).is_none());

        let nan_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(f32::NAN), px(100.0)));
        assert!(build_squircle_path(nan_bounds, px(12.0), 0.6, None).is_none());

        let valid = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(40.0)));
        assert!(build_squircle_path(valid, px(f32::NAN), f32::INFINITY, None).is_some());
        assert!(build_squircle_path(valid, px(12.0), 0.6, Some(px(0.0))).is_none());
        assert!(build_squircle_path(valid, px(12.0), 0.6, Some(px(-2.0))).is_none());
        assert!(build_squircle_path(valid, px(12.0), 0.6, Some(px(f32::INFINITY))).is_none());
    }
}
