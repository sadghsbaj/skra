//! GPU continuous-corner Super-Ellipse (`|u|^n + |v|^n = 1`) geometry helper built directly
//! on GPUI's `PathBuilder`, with native support for a subtle 1-px top **Lichtkante** (inset
//! highlight) and squircle-matched soft elevation shadows (Light Mode floating white islands).
//!
//! ## Clipping Note (GPUI Single-Pass Forward Renderer)
//! GPUI's `ContentMask` clipping is rectangular, so `PathBuilder` squircles render crisp
//! **backgrounds, shadows, Lichtkanten, borders, and focus rings**. Child content needing
//! corner clipping (scroll containers, Gallery thumbnails) uses inset padding + `rounded(...)`
//! or CPU-side corner masking.

use gpui_kit::{
    Bounds, Canvas, Div, Hsla, ParentElement as _, Path, PathBuilder, Pixels, Point, Styled as _,
    canvas, div, point, px,
};

/// Default super-ellipse exponent (`n = 4.0` produces smooth Apple/iOS continuous corners
/// without looking boxy or overly sharp).
pub const DEFAULT_SQUIRCLE_EXPONENT: f32 = 4.0;

/// Smooth sampling resolution per corner quadrant (12 segments × 4 corners = 48 vertices).
const CORNER_STEPS: usize = 12;

/// Number of soft vertical fade steps down each upper side wall for Dark-Mode Lichtkante.
const SIDE_FADE_STEPS: usize = 6;

/// Visual styling specification for a painted [`Squircle`] surface.
#[derive(Clone, Copy, Debug)]
pub struct SquircleStyle {
    /// Nominal corner radius in logical pixels (clamped cleanly to half the shorter edge).
    pub radius: Pixels,
    /// Super-ellipse exponent (`2.0` = circular arc, `4.6` = organic squircle, `> 6` = boxy).
    pub exponent: f32,
    /// Optional interior fill color.
    pub fill: Option<Hsla>,
    /// Optional subtle perimeter or High-Contrast outline stroke color.
    pub border_color: Option<Hsla>,
    /// Perimeter border stroke width in logical pixels.
    pub border_width: Pixels,
    /// Optional 1-px top inset highlight ("Lichtkante") following the top squircle contour.
    pub top_highlight: Option<Hsla>,
    /// Optional soft squircle-shaped drop shadow (used for Light-Mode floating white islands).
    pub shadow_color: Option<Hsla>,
}

impl SquircleStyle {
    /// Creates a filled squircle surface with Skra's default `n = 4.6` super-ellipse geometry.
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
        }
    }

    /// Attaches a perimeter squircle border stroke (subtle hairline or WCAG AAA HC outline).
    #[must_use]
    pub const fn with_border(mut self, color: Hsla, width: Pixels) -> Self {
        self.border_color = Some(color);
        self.border_width = width;
        self
    }

    /// Attaches a 1-px curved top **Lichtkante** (inset light edge) for Dark-Mode depth.
    #[must_use]
    pub const fn with_top_highlight(mut self, color: Hsla) -> Self {
        self.top_highlight = Some(color);
        self
    }

    /// Attaches a soft squircle-matched elevation shadow for Light-Mode floating islands.
    #[must_use]
    pub const fn with_shadow(mut self, color: Hsla) -> Self {
        self.shadow_color = Some(color);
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
        // Standard Lamé super-ellipse parameterization:
        // x(θ) = cos(θ)^(2/n), y(θ) = sin(θ)^(2/n)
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
    let (x0, y0, x1, y1, corner_w, corner_h, exp) =
        resolve_geometry(bounds, radius, exponent, extra_inset, stroke_width)?;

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

    // Start at top-left straight edge entry, walk clockwise around all 4 super-ellipse corners.
    pb.move_to(point(px(left_inner), px(y0)));
    pb.line_to(point(px(right_inner), px(y0)));

    // Top-right corner: θ goes from PI/2 (top) -> 0 (right)
    for &(dx, dy) in pts.iter().rev() {
        pb.line_to(point(px(right_inner + dx), px(top_inner - dy)));
    }
    pb.line_to(point(px(x1), px(bottom_inner)));

    // Bottom-right corner: θ goes from 0 (right) -> PI/2 (bottom)
    for &(dx, dy) in &pts {
        pb.line_to(point(px(right_inner + dx), px(bottom_inner + dy)));
    }
    pb.line_to(point(px(left_inner), px(y1)));

    // Bottom-left corner: θ goes from PI/2 (bottom) -> 0 (left)
    for &(dx, dy) in pts.iter().rev() {
        pb.line_to(point(px(left_inner - dx), px(bottom_inner + dy)));
    }
    pb.line_to(point(px(x0), px(top_inner)));

    // Top-left corner: θ goes from 0 (left) -> PI/2 (top)
    for &(dx, dy) in &pts {
        pb.line_to(point(px(left_inner - dx), px(top_inner - dy)));
    }

    pb.close();
    pb.build().ok()
}

/// Builds a graduated set of `(Path, alpha_multiplier)` strokes for a smooth-fading top-to-side
/// **Lichtkante** (inset highlight): full intensity across the top edge, smoothly attenuating
/// around both upper super-ellipse shoulders, and dissolving seamlessly down the upper side walls
/// with zero abrupt cutoff and zero bottom edge.
#[must_use]
fn build_top_highlight_segments(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    exponent: f32,
    extra_inset: Pixels,
) -> Vec<(Path, f32)> {
    let Some((x0, y0, x1, y1, corner_w, corner_h, exp)) =
        resolve_geometry(bounds, radius, exponent, extra_inset, Some(px(1.0)))
    else {
        return Vec::new();
    };

    let mut segments = Vec::with_capacity(1 + CORNER_STEPS * 2 + SIDE_FADE_STEPS * 2);
    let push_line = |out: &mut Vec<(Path, f32)>, a: Point<Pixels>, b: Point<Pixels>, mul: f32| {
        if mul <= 0.01 {
            return;
        }
        let mut pb = PathBuilder::stroke(px(1.0));
        pb.move_to(a);
        pb.line_to(b);
        if let Ok(path) = pb.build() {
            out.push((path, mul));
        }
    };

    let ih = (y1 - y0).max(0.0);
    if corner_w <= 0.25 || corner_h <= 0.25 {
        push_line(
            &mut segments,
            point(px(x0), px(y0)),
            point(px(x1), px(y0)),
            1.0,
        );
        return segments;
    }

    let pts = sample_corner_offsets(corner_w, corner_h, exp);
    let left_inner = x0 + corner_w;
    let right_inner = x1 - corner_w;
    let top_inner = y0 + corner_h;

    // 1. Crisp top straight edge at full alpha.
    push_line(
        &mut segments,
        point(px(left_inner), px(y0)),
        point(px(right_inner), px(y0)),
        1.0,
    );

    // 2. Graduated super-ellipse corner shoulders (top -> side tangent: 1.0 -> 0.34).
    let steps_f = f32::from(u16::try_from(CORNER_STEPS).unwrap_or(12));
    for idx in 0..CORNER_STEPS {
        let mid_t = (f32::from(u16::try_from(idx).unwrap_or(0)) + 0.5) / steps_f;
        let alpha_mul = 0.34 + 0.66 * mid_t.powf(1.25);
        let (dx0, dy0) = pts[idx];
        let (dx1, dy1) = pts[idx + 1];

        push_line(
            &mut segments,
            point(px(left_inner - dx0), px(top_inner - dy0)),
            point(px(left_inner - dx1), px(top_inner - dy1)),
            alpha_mul,
        );
        push_line(
            &mut segments,
            point(px(right_inner + dx0), px(top_inner - dy0)),
            point(px(right_inner + dx1), px(top_inner - dy1)),
            alpha_mul,
        );
    }

    // 3. Soft vertical fade down the upper side walls (0.34 -> 0.0) so no edge cuts off harshly.
    let available_side = (y1 - top_inner - corner_h).max(0.0);
    let fade_len = (ih * 0.30).min(36.0).min(available_side);
    if fade_len > 1.0 {
        let side_f = f32::from(u16::try_from(SIDE_FADE_STEPS).unwrap_or(6));
        for step in 0..SIDE_FADE_STEPS {
            let s0 = f32::from(u16::try_from(step).unwrap_or(0)) / side_f;
            let s1 = f32::from(u16::try_from(step + 1).unwrap_or(1)) / side_f;
            let mid_s = f32::midpoint(s0, s1);
            let alpha_mul = 0.34 * (1.0 - mid_s).powf(1.8);
            let sy0 = top_inner + fade_len * s0;
            let sy1 = top_inner + fade_len * s1;

            push_line(
                &mut segments,
                point(px(x0), px(sy0)),
                point(px(x0), px(sy1)),
                alpha_mul,
            );
            push_line(
                &mut segments,
                point(px(x1), px(sy0)),
                point(px(x1), px(sy1)),
                alpha_mul,
            );
        }
    }

    segments
}

fn resolve_geometry(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    exponent: f32,
    extra_inset: Pixels,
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
        (raw_r - inset).max(0.0)
    } else {
        0.0
    };
    // Extend corner shoulder by 1.42x so super-ellipse visual curvature feels generous and
    // organic (Apple continuous corners), clamped cleanly to half each side.
    let corner_w = (r * 1.42).min(iw * 0.5);
    let corner_h = (r * 1.42).min(ih * 0.5);
    let exp = if exponent.is_finite() {
        exponent.clamp(2.0, 8.0)
    } else {
        DEFAULT_SQUIRCLE_EXPONENT
    };

    Some((x0, y0, x1, y1, corner_w, corner_h, exp))
}

fn offset_bounds(bounds: Bounds<Pixels>, dx: f32, dy: f32, expand: f32) -> Bounds<Pixels> {
    Bounds::new(
        Point {
            x: px(f32::from(bounds.origin.x) + dx - expand),
            y: px(f32::from(bounds.origin.y) + dy - expand),
        },
        gpui_kit::size(
            px(f32::from(bounds.size.width) + expand * 2.0),
            px(f32::from(bounds.size.height) + expand * 2.0),
        ),
    )
}

/// Linearly scales `color.a` by `factor` in `0.0..=1.0`.
///
/// Use this instead of passing `color.a * factor` into GPUI's `Hsla::opacity`, because GPUI's
/// `opacity(f)` multiplies `self.a * f` and would otherwise silently square the alpha.
#[must_use]
pub fn scale_alpha(color: Hsla, factor: f32) -> Hsla {
    let mut out = color;
    out.a = (color.a * factor.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    out
}

/// Paints a GPU super-ellipse background, optional soft shadow, 1-px top Lichtkante, and
/// optional perimeter border filling its layout bounds.
#[must_use]
pub fn squircle_canvas(style: SquircleStyle) -> Canvas<()> {
    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            // Soft Tailwind `shadow-sm` style layered squircle drop shadow behind Light-Mode
            // floating white islands (zero border required).
            if let Some(shadow) = style.shadow_color {
                for (dy, expand, alpha_mul) in [
                    (1.0_f32, 0.0_f32, 0.85_f32),
                    (2.5, 1.5, 0.45),
                    (5.5, 3.5, 0.22),
                ] {
                    let sb = offset_bounds(bounds, 0.0, dy, expand);
                    if let Some(path) = build_squircle_path(
                        sb,
                        px(f32::from(style.radius) + expand),
                        style.exponent,
                        None,
                    ) {
                        window.paint_path(path, scale_alpha(shadow, alpha_mul));
                    }
                }
            }

            let bw: f32 = style.border_width.into();
            let has_valid_border = style.border_color.is_some() && bw.is_finite() && bw > 0.0;
            let fill_inset = if has_valid_border {
                px(bw * 0.5)
            } else {
                px(0.0)
            };

            if let Some(fill) = style.fill
                && let Some(path) = build_squircle_path_inset(
                    bounds,
                    style.radius,
                    style.exponent,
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
                    style.exponent,
                    Some(style.border_width),
                )
            {
                window.paint_path(path, border_color);
            }

            if let Some(highlight) = style.top_highlight {
                let hi_inset = if has_valid_border { px(bw) } else { px(0.0) };
                for (path, mul) in
                    build_top_highlight_segments(bounds, style.radius, style.exponent, hi_inset)
                {
                    window.paint_path(path, scale_alpha(highlight, mul));
                }
            }
        },
    )
}

/// Creates a positioned `Div` whose background, shadow, top Lichtkante, and optional border
/// are GPU-painted as a mathematical super-ellipse behind its children.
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
    fn builds_valid_super_ellipse_paths_and_top_highlight() {
        let normal = Bounds::new(point(px(0.0), px(0.0)), size(px(280.0), px(120.0)));
        assert!(build_squircle_path(normal, px(16.0), DEFAULT_SQUIRCLE_EXPONENT, None).is_some());
        assert!(
            build_squircle_path(normal, px(16.0), DEFAULT_SQUIRCLE_EXPONENT, Some(px(1.5)))
                .is_some()
        );
        assert!(
            !build_top_highlight_segments(normal, px(16.0), DEFAULT_SQUIRCLE_EXPONENT, px(0.0))
                .is_empty()
        );
        assert!(build_squircle_path(normal, px(999.0), 5.0, None).is_some());
        assert!(build_squircle_path(normal, px(0.0), 4.6, None).is_some());
    }

    #[test]
    fn scale_alpha_is_linear_and_never_squares() {
        let base = gpui_kit::hsla(0.0, 0.0, 1.0, 0.10);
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
