//! GPU continuous-corner Super-Ellipse (`|u|^n + |v|^n = 1`) geometry helper built directly
//! on GPUI's `PathBuilder`, paired with:
//! - True per-pixel GPU `linear_gradient` top-to-side **Lichtkante** (inset highlight) for
//!   Dark-Mode Level-1 surfaces — zero stepped banding, zero corner seam, single draw call.
//! - True analytical GPU Gaussian `BoxShadow` (`window.paint_drop_shadows`) for silky
//!   Tailwind `shadow-sm`-grade elevation on Light-Mode white floating cards — zero dirty
//!   polygonal shadow edges, zero borders.
//!
//! ## Clipping Note (GPUI Single-Pass Forward Renderer)
//! GPUI's `ContentMask` clipping is rectangular, so `PathBuilder` squircles render crisp
//! **backgrounds, Gaussian shadows, gradient Lichtkanten, borders, and focus rings**. Child
//! content needing corner clipping (scroll containers, Gallery thumbnails) uses inset padding
//! + `rounded(...)` or CPU-side corner masking.

use gpui_kit::{
    Bounds, BoxShadow, Canvas, Corners, Div, Hsla, ParentElement as _, Path, PathBuilder, Pixels,
    Styled as _, canvas, div, linear_color_stop, linear_gradient, point, px,
};

/// Default super-ellipse exponent (`n = 4.0` produces smooth Apple/iOS continuous corners
/// without looking boxy or overly sharp).
pub const DEFAULT_SQUIRCLE_EXPONENT: f32 = 4.0;

/// Smooth sampling resolution per corner quadrant (12 segments × 4 corners = 48 vertices).
const CORNER_STEPS: usize = 12;

/// Analytical GPU Gaussian drop-shadow tier for [`SquircleStyle`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShadowElevation {
    /// No drop shadow.
    #[default]
    None,
    /// Tight, subtle lift for thumbs (`Switch`, `Slider`) and Light-Mode segmented pills.
    Micro,
    /// Soft Tailwind `shadow-sm` lift for Light-Mode Level-1 floating cards.
    Card,
    /// Deep floating elevation for `DropdownMenu`, `Select`, `Tooltip`, and `Toast` overlays.
    Overlay,
}

/// Visual styling specification for a painted [`Squircle`] surface.
#[derive(Clone, Copy, Debug)]
pub struct SquircleStyle {
    /// Nominal corner radius in logical pixels (clamped cleanly to half the shorter edge).
    pub radius: Pixels,
    /// Super-ellipse exponent (`2.0` = circular arc, `4.0` = organic squircle, `> 6` = boxy).
    pub exponent: f32,
    /// Optional interior fill color.
    pub fill: Option<Hsla>,
    /// Optional subtle perimeter or High-Contrast outline stroke color.
    pub border_color: Option<Hsla>,
    /// Perimeter border stroke width in logical pixels.
    pub border_width: Pixels,
    /// Optional 1-px top-to-side GPU gradient **Lichtkante** (inset highlight) for Dark Mode:
    /// `(top_color, base_rim_color)`. Starts at `top_color` along the top edge and fades
    /// seamlessly down into the continuous subtle `base_rim_color` around the sides and bottom
    /// (never dying to 0% mid-edge, matching Linear/Raycast/Apple dark cards).
    pub top_highlight: Option<(Hsla, Hsla)>,
    /// Optional analytical GPU Gaussian drop shadow tint.
    pub shadow_color: Option<Hsla>,
    /// Elevation preset controlling blur/offset/spread when `shadow_color` is set.
    pub shadow_elevation: ShadowElevation,
    /// Optional horizontal inset in logical pixels (positive shrinks inward; negative stretches
    /// symmetrically outward for zero-reflow squash-and-stretch button physics).
    pub extra_inset_x: Pixels,
    /// Optional vertical inset in logical pixels (positive squashes inward; negative rebounds
    /// slightly taller on spring overshoot).
    pub extra_inset_y: Pixels,
}

impl SquircleStyle {
    /// Creates a filled squircle surface with Skra's default `n = 4.0` super-ellipse geometry.
    #[must_use]
    pub const fn filled(radius: Pixels, fill: Hsla) -> Self {
        Self {
            radius,
            exponent: DEFAULT_SQUIRCLE_EXPONENT,
            fill: Some(fill),
            border_color: None,
            border_width: px(0.0),
            top_highlight: None,
            shadow_color: None,
            shadow_elevation: ShadowElevation::None,
            extra_inset_x: px(0.0),
            extra_inset_y: px(0.0),
        }
    }

    /// Creates a stroke-only squircle outline (ideal for concentric focus-visible rings and
    /// validation pulse halos).
    #[must_use]
    pub const fn outline(radius: Pixels, border_color: Hsla, border_width: Pixels) -> Self {
        Self {
            radius,
            exponent: DEFAULT_SQUIRCLE_EXPONENT,
            fill: None,
            border_color: Some(border_color),
            border_width,
            top_highlight: None,
            shadow_color: None,
            shadow_elevation: ShadowElevation::None,
            extra_inset_x: px(0.0),
            extra_inset_y: px(0.0),
        }
    }

    /// Attaches a perimeter squircle border stroke (used for WCAG AAA High-Contrast outlines
    /// or crisp light-mode overlay hairlines).
    #[must_use]
    pub const fn with_border(mut self, color: Hsla, width: Pixels) -> Self {
        self.border_color = Some(color);
        self.border_width = width;
        self
    }

    /// Attaches a smooth per-pixel GPU vertical-gradient 1-px rim for Dark-Mode depth:
    /// luminous `top` highlight fading seamlessly into a subtle continuous `base_rim` all around
    /// the super-ellipse (so the edge never abruptly dies to zero mid-side).
    #[must_use]
    pub const fn with_top_highlight(mut self, top: Hsla, base_rim: Hsla) -> Self {
        self.top_highlight = Some((top, base_rim));
        self
    }

    /// Attaches a silky analytical GPU Gaussian drop shadow (`Card` elevation) for Light-Mode
    /// floating white cards.
    #[must_use]
    pub const fn with_shadow(mut self, color: Hsla) -> Self {
        self.shadow_color = Some(color);
        self.shadow_elevation = ShadowElevation::Card;
        self
    }

    /// Attaches an analytical GPU Gaussian drop shadow with an explicit [`ShadowElevation`].
    #[must_use]
    pub const fn with_elevation_shadow(mut self, elevation: ShadowElevation, color: Hsla) -> Self {
        self.shadow_color = Some(color);
        self.shadow_elevation = elevation;
        self
    }

    /// Insets the painted squircle uniformly inward without altering layout metrics.
    #[must_use]
    pub const fn with_inset(mut self, inset: Pixels) -> Self {
        self.extra_inset_x = inset;
        self.extra_inset_y = inset;
        self
    }

    /// Sets independent horizontal and vertical painted insets without altering layout metrics
    /// (negative values expand outward for zero-reflow squash-and-stretch spring physics).
    #[must_use]
    pub const fn with_inset_xy(mut self, inset_x: Pixels, inset_y: Pixels) -> Self {
        self.extra_inset_x = inset_x;
        self.extra_inset_y = inset_y;
        self
    }

    /// Overrides the super-ellipse exponent (`2.0..=8.0`).
    #[must_use]
    pub const fn with_exponent(mut self, exponent: f32) -> Self {
        self.exponent = exponent;
        self
    }
}

/// Evaluates the quarter-circle super-ellipse corner points (`angle` from `0..=PI/2`) using
/// `(|u|^n + |v|^n = 1)` mapped into a corner shoulder of width `corner_w` and height `corner_h`.
fn sample_corner_offsets(
    corner_w: f32,
    corner_h: f32,
    exponent: f32,
) -> [(f32, f32); CORNER_STEPS + 1] {
    let inv_n = 2.0 / exponent;
    let mut out = [(0.0_f32, 0.0_f32); CORNER_STEPS + 1];
    let steps_f = f32::from(u16::try_from(CORNER_STEPS).unwrap_or(12));
    for (idx, slot) in out.iter_mut().enumerate() {
        let idx_f = f32::from(u16::try_from(idx).unwrap_or(0));
        let theta = (idx_f / steps_f) * core::f32::consts::FRAC_PI_2;
        let (sin_t, cos_t) = theta.sin_cos();
        let u = cos_t.max(0.0).powf(inv_n);
        let v = sin_t.max(0.0).powf(inv_n);
        *slot = (corner_w * u, corner_h * v);
    }
    out
}

/// Builds a closed mathematical Super-Ellipse [`Path`] inside `bounds` (for fill or stroke).
///
/// - When `stroke_width` is `Some(sw)`, `sw` MUST be finite and `> 0.0` (else returns `None`).
/// - Returns `None` if `bounds` has non-positive or non-finite dimensions.
#[must_use]
pub fn build_squircle_path(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    exponent: f32,
    stroke_width: Option<Pixels>,
) -> Option<Path> {
    build_squircle_path_inset(bounds, radius, exponent, px(0.0), stroke_width)
}

#[must_use]
fn build_squircle_path_inset(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    exponent: f32,
    extra_inset: Pixels,
    stroke_width: Option<Pixels>,
) -> Option<Path> {
    build_squircle_path_inset_xy(
        bounds,
        radius,
        exponent,
        extra_inset,
        extra_inset,
        stroke_width,
    )
}

#[must_use]
fn build_squircle_path_inset_xy(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    exponent: f32,
    extra_inset_x: Pixels,
    extra_inset_y: Pixels,
    stroke_width: Option<Pixels>,
) -> Option<Path> {
    let (x0, y0, x1, y1, corner_w, corner_h, exp) = resolve_geometry_xy(
        bounds,
        radius,
        exponent,
        extra_inset_x,
        extra_inset_y,
        stroke_width,
    )?;

    let mut pb = match stroke_width {
        Some(sw) => PathBuilder::stroke(sw),
        None => PathBuilder::fill(),
    };

    if corner_w <= 0.25 || corner_h <= 0.25 {
        pb.move_to(point(px(x0), px(y0)));
        pb.line_to(point(px(x1), px(y0)));
        pb.line_to(point(px(x1), px(y1)));
        pb.line_to(point(px(x0), px(y1)));
        pb.close();
        return pb.build().ok();
    }

    let pts = sample_corner_offsets(corner_w, corner_h, exp);
    let left_inner = x0 + corner_w;
    let right_inner = x1 - corner_w;
    let top_inner = y0 + corner_h;
    let bottom_inner = y1 - corner_h;

    pb.move_to(point(px(left_inner), px(y0)));
    pb.line_to(point(px(right_inner), px(y0)));

    for &(dx, dy) in pts.iter().rev() {
        pb.line_to(point(px(right_inner + dx), px(top_inner - dy)));
    }
    pb.line_to(point(px(x1), px(bottom_inner)));

    for &(dx, dy) in &pts {
        pb.line_to(point(px(right_inner + dx), px(bottom_inner + dy)));
    }
    pb.line_to(point(px(left_inner), px(y1)));

    for &(dx, dy) in pts.iter().rev() {
        pb.line_to(point(px(left_inner - dx), px(bottom_inner + dy)));
    }
    pb.line_to(point(px(x0), px(top_inner)));

    for &(dx, dy) in &pts {
        pb.line_to(point(px(left_inner - dx), px(top_inner - dy)));
    }

    pb.close();
    pb.build().ok()
}

fn resolve_geometry_xy(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    exponent: f32,
    extra_inset_x: Pixels,
    extra_inset_y: Pixels,
    stroke_width: Option<Pixels>,
) -> Option<(f32, f32, f32, f32, f32, f32, f32)> {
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
    let raw_horiz: f32 = extra_inset_x.into();
    let raw_vert: f32 = extra_inset_y.into();
    let horiz = if raw_horiz.is_finite() {
        raw_horiz.clamp(-12.0, w * 0.45)
    } else {
        0.0
    };
    let vert = if raw_vert.is_finite() {
        raw_vert.clamp(-12.0, h * 0.45)
    } else {
        0.0
    };
    let inset_x = stroke_inset + horiz;
    let inset_y = stroke_inset + vert;

    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    if !ox.is_finite() || !oy.is_finite() {
        return None;
    }
    let x0 = ox + inset_x;
    let y0 = oy + inset_y;
    let iw = (w - inset_x * 2.0).max(0.0);
    let ih = (h - inset_y * 2.0).max(0.0);
    if iw <= 0.0 || ih <= 0.0 {
        return None;
    }
    let x1 = x0 + iw;
    let y1 = y0 + ih;
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return None;
    }

    let raw_r: f32 = radius.into();
    let r = if raw_r.is_finite() && raw_r > 0.0 {
        (raw_r - (stroke_inset + vert.max(0.0))).max(0.0)
    } else {
        0.0
    };
    let corner_w = (r * 1.42).min(iw * 0.5);
    let corner_h = (r * 1.42).min(ih * 0.5);
    let exp = if exponent.is_finite() {
        exponent.clamp(2.0, 8.0)
    } else {
        DEFAULT_SQUIRCLE_EXPONENT
    };

    Some((x0, y0, x1, y1, corner_w, corner_h, exp))
}

/// Linearly scales `color.a` by `factor` in `0.0..=1.0`.
///
/// Use this instead of passing `color.a * factor` into GPUI's `Hsla::opacity`, because GPUI's
/// `opacity(f)` multiplies `self.a * f` and would otherwise silently square the alpha.
#[must_use]
pub fn scale_alpha(color: Hsla, factor: f32) -> Hsla {
    let mut out = color;
    let base_a = if color.a.is_finite() { color.a } else { 0.0 };
    let safe_f = if factor.is_finite() {
        factor.clamp(0.0, 1.0)
    } else {
        0.0
    };
    out.a = (base_a * safe_f).clamp(0.0, 1.0);
    out
}

/// Linearly interpolates two `Hsla` colors in sRGB (`Rgba`) space clamped to `t` in `0.0..=1.0`.
///
/// Avoids HSLA shortest-arc hue swings when blending neutral translucent tracks (`s = 0`) into
/// tinted surfaces such as `#121315` or `#F4F3F1`.
#[must_use]
pub fn lerp_rgba(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let u = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ra = a.to_rgb();
    let rb = b.to_rgb();
    gpui_kit::Rgba {
        r: ra.r + (rb.r - ra.r) * u,
        g: ra.g + (rb.g - ra.g) * u,
        b: ra.b + (rb.b - ra.b) * u,
        a: ra.a + (rb.a - ra.a) * u,
    }
    .into()
}

/// Computes the vertical gradient fade-out stop (`0.28..=0.65`) so the Dark-Mode top Lichtkante
/// dissolves smoothly over roughly ~56 logical pixels regardless of card height.
#[must_use]
fn highlight_fade_stop(bounds: Bounds<Pixels>) -> f32 {
    let h = f32::from(bounds.size.height);
    if h.is_finite() && h > 1.0 {
        (56.0 / h).clamp(0.28, 0.65)
    } else {
        0.45
    }
}

/// Builds analytical GPU Gaussian [`BoxShadow`] layers calibrated for [`ShadowElevation`].
#[must_use]
fn gaussian_shadows(elevation: ShadowElevation, shadow: Hsla) -> Vec<BoxShadow> {
    match elevation {
        ShadowElevation::None => Vec::new(),
        ShadowElevation::Micro => vec![
            BoxShadow {
                color: scale_alpha(shadow, 1.0),
                offset: point(px(0.0), px(1.0)),
                blur_radius: px(3.0),
                spread_radius: px(0.0),
                inset: false,
            },
            BoxShadow {
                color: scale_alpha(shadow, 0.58),
                offset: point(px(0.0), px(0.5)),
                blur_radius: px(1.0),
                spread_radius: px(0.0),
                inset: false,
            },
        ],
        ShadowElevation::Card => vec![
            BoxShadow {
                color: scale_alpha(shadow, 0.85),
                offset: point(px(0.0), px(2.0)),
                blur_radius: px(10.0),
                spread_radius: px(-2.0),
                inset: false,
            },
            BoxShadow {
                color: scale_alpha(shadow, 0.60),
                offset: point(px(0.0), px(1.0)),
                blur_radius: px(3.0),
                spread_radius: px(-1.0),
                inset: false,
            },
        ],
        // 3-layer borderless atmospheric elevation: contact halo + mid key + deep penumbra.
        ShadowElevation::Overlay => vec![
            BoxShadow {
                color: scale_alpha(shadow, 0.65),
                offset: point(px(0.0), px(0.5)),
                blur_radius: px(2.0),
                spread_radius: px(0.0),
                inset: false,
            },
            BoxShadow {
                color: scale_alpha(shadow, 0.65),
                offset: point(px(0.0), px(4.0)),
                blur_radius: px(12.0),
                spread_radius: px(-2.0),
                inset: false,
            },
            BoxShadow {
                color: scale_alpha(shadow, 0.90),
                offset: point(px(0.0), px(14.0)),
                blur_radius: px(36.0),
                spread_radius: px(-6.0),
                inset: false,
            },
        ],
    }
}

/// Paints a GPU super-ellipse background, analytical GPU Gaussian drop shadow, per-pixel
/// gradient top-to-side Lichtkante, and optional perimeter border filling its layout bounds.
#[must_use]
pub fn squircle_canvas(style: SquircleStyle) -> Canvas<()> {
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            // True analytical GPU Gaussian drop shadow behind floating surfaces/thumbs/overlays.
            let box_w = f32::from(bounds.size.width);
            let box_h = f32::from(bounds.size.height);
            let origin_x = f32::from(bounds.origin.x);
            let origin_y = f32::from(bounds.origin.y);
            let raw_r = f32::from(style.radius);
            let valid_shadow_bounds = box_w.is_finite()
                && box_h.is_finite()
                && origin_x.is_finite()
                && origin_y.is_finite()
                && box_w > 0.0
                && box_h > 0.0;
            if valid_shadow_bounds && let Some(shadow) = style.shadow_color {
                let shadows = gaussian_shadows(style.shadow_elevation, shadow);
                if !shadows.is_empty() {
                    let safe_r = if raw_r.is_finite() && raw_r > 0.0 {
                        px(raw_r.min(box_w.min(box_h) * 0.5))
                    } else {
                        px(0.0)
                    };
                    let radii = Corners::all(safe_r);
                    window.paint_drop_shadows(bounds, radii, &shadows);
                }
            }

            let raw_horiz: f32 = style.extra_inset_x.into();
            let raw_vert: f32 = style.extra_inset_y.into();
            let horiz_px = if raw_horiz.is_finite() {
                raw_horiz
            } else {
                0.0
            };
            let vert_px = if raw_vert.is_finite() { raw_vert } else { 0.0 };

            let bw: f32 = style.border_width.into();
            let has_valid_border = style.border_color.is_some() && bw.is_finite() && bw > 0.0;
            let border_pad = if has_valid_border { bw * 0.5 } else { 0.0 };

            if let Some(fill) = style.fill
                && let Some(path) = build_squircle_path_inset_xy(
                    bounds,
                    style.radius,
                    style.exponent,
                    px(horiz_px + border_pad),
                    px(vert_px + border_pad),
                    None,
                )
            {
                window.paint_path(path, fill);
            }

            if has_valid_border
                && let Some(border_color) = style.border_color
                && let Some(path) = build_squircle_path_inset_xy(
                    bounds,
                    style.radius,
                    style.exponent,
                    px(horiz_px),
                    px(vert_px),
                    Some(style.border_width),
                )
            {
                window.paint_path(path, border_color);
            }

            // Single continuous 1-px squircle stroke shaded by a per-pixel GPU vertical linear
            // gradient (180deg = top -> bottom): starts at `top_color` along the top edge and
            // smoothly settles into the subtle continuous `base_rim` around the lower sides and
            // bottom so the contour stays cohesive without dying mid-edge.
            if let Some((top_color, base_rim)) = style.top_highlight {
                let hi_pad = if has_valid_border { bw } else { 0.0 };
                if let Some(path) = build_squircle_path_inset_xy(
                    bounds,
                    style.radius,
                    style.exponent,
                    px(horiz_px + hi_pad),
                    px(vert_px + hi_pad),
                    Some(px(1.0)),
                ) {
                    let fade_stop = highlight_fade_stop(bounds);
                    let grad = linear_gradient(
                        180.0,
                        linear_color_stop(top_color, 0.0),
                        linear_color_stop(base_rim, fade_stop),
                    );
                    window.paint_path(path, grad);
                }
            }
        },
    )
}

/// Creates a positioned `Div` whose Gaussian shadow paints natively on the outer `Div`
/// (outside GPUI's `with_content_mask` clip so shadows are never clipped into rectangles),
/// while the mathematical super-ellipse fill, gradient Lichtkante, and optional border paint
/// via GPU `PathBuilder` behind its children.
#[must_use]
pub fn squircle_box(mut style: SquircleStyle) -> Div {
    let mut box_div = div().relative();
    if let Some(shadow) = style.shadow_color.take() {
        let shadows = gaussian_shadows(style.shadow_elevation, shadow);
        if !shadows.is_empty() {
            let raw_r = f32::from(style.radius);
            let safe_r = if raw_r.is_finite() && raw_r > 0.0 {
                px(raw_r)
            } else {
                px(0.0)
            };
            box_div = box_div.rounded(safe_r).shadow(shadows);
        }
    }
    box_div.child(squircle_canvas(style).absolute().inset_0().size_full())
}

#[cfg(test)]
mod tests {
    use gpui_kit::{hsla, size};

    use super::*;

    #[test]
    fn builds_valid_super_ellipse_paths_and_fade_stops() {
        let normal = Bounds::new(point(px(0.0), px(0.0)), size(px(280.0), px(120.0)));
        assert!(build_squircle_path(normal, px(16.0), DEFAULT_SQUIRCLE_EXPONENT, None).is_some());
        assert!(
            build_squircle_path(normal, px(16.0), DEFAULT_SQUIRCLE_EXPONENT, Some(px(1.5)))
                .is_some()
        );
        let stop = highlight_fade_stop(normal);
        assert!((0.28..=0.65).contains(&stop));
        assert!(build_squircle_path(normal, px(999.0), 5.0, None).is_some());
        assert!(build_squircle_path(normal, px(0.0), 4.0, None).is_some());

        // Anisotropic outward horizontal stretch + vertical squash builds cleanly and clamps safely.
        assert!(
            build_squircle_path_inset_xy(normal, px(11.0), 4.0, px(-2.6), px(1.6), None).is_some()
        );
        assert!(
            build_squircle_path_inset_xy(normal, px(11.0), 4.0, px(-999.0), px(999.0), None)
                .is_some()
        );
    }

    #[test]
    fn scale_alpha_is_linear_and_never_squares() {
        let base = hsla(0.0, 0.0, 1.0, 0.10);
        let half = scale_alpha(base, 0.5);
        assert!((half.a - 0.05).abs() < 1e-6);
        assert!((scale_alpha(base, 1.0).a - 0.10).abs() < 1e-6);
        assert!(scale_alpha(base, 0.0).a.abs() < 1e-6);
    }

    #[test]
    fn rejects_empty_non_finite_and_invalid_stroke_widths() {
        let empty = Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(100.0)));
        assert!(build_squircle_path(empty, px(12.0), DEFAULT_SQUIRCLE_EXPONENT, None).is_none());

        let nan_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(f32::NAN), px(100.0)));
        assert!(
            build_squircle_path(nan_bounds, px(12.0), DEFAULT_SQUIRCLE_EXPONENT, None).is_none()
        );

        let valid = Bounds::new(point(px(0.0), px(0.0)), size(px(100.0), px(40.0)));
        assert!(build_squircle_path(valid, px(f32::NAN), f32::INFINITY, None).is_some());
        assert!(
            build_squircle_path(valid, px(12.0), DEFAULT_SQUIRCLE_EXPONENT, Some(px(0.0)))
                .is_none()
        );
        assert!(
            build_squircle_path(valid, px(12.0), DEFAULT_SQUIRCLE_EXPONENT, Some(px(-2.0)))
                .is_none()
        );
        assert!(
            build_squircle_path(
                valid,
                px(12.0),
                DEFAULT_SQUIRCLE_EXPONENT,
                Some(px(f32::INFINITY)),
            )
            .is_none()
        );
    }
}
