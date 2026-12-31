//! Skra Desktop GPU-rendered `Spinner` primitive (`Comet` default, `Orbit` optional) with a calm
//! `Reduced Motion` opacity-pulse fallback.
//!
//! Designed as a standalone, composable indicator that can be placed anywhere (loading states,
//! sync indicators, overlays, or inline surfaces).

use std::f32::consts::{PI, TAU};
use std::time::Duration;

use gpui_kit::{
    Animation, AnimationExt as _, AnyElement, Hsla, IntoElement, LineCap, LineJoin,
    ParentElement as _, PathBuilder, PathStyle, SharedString, StrokeOptions, Styled as _, canvas,
    div, point, px,
};

use crate::theme::SkraTheme;
use crate::theme::squircle::scale_alpha;

/// Curated visual style options for [`spinner`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpinnerVariant {
    /// Open tapered ghost-veil comet arc (~266° sweep, ~94° open gap, zero closed track ring)
    /// gliding at steady cadence from a 0% ghost tail into a crisp 100% rounded head.
    #[default]
    Comet,
    /// Four harmonic dots orbiting with subtle phase compression and tapered opacity
    /// (reserved for standalone large loading states).
    Orbit,
}

impl SpinnerVariant {
    /// Human-readable English label for the Design Lab.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Comet => "Comet",
            Self::Orbit => "Orbit",
        }
    }

    /// Exhaustive list of all curated variants.
    pub const ALL: [Self; 2] = [Self::Comet, Self::Orbit];

    #[must_use]
    const fn cycle_duration(self) -> Duration {
        match self {
            Self::Comet => Duration::from_millis(800),
            Self::Orbit => Duration::from_millis(1120),
        }
    }
}

/// Optically calibrated sizing tiers for [`spinner`].
///
/// Open circular rings carry ~25% less optical visual mass than square icon boxes of the same
/// bounding dimension, so sizes sit ~15–20% above adjacent text/icon metrics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpinnerSize {
    /// `16 px` — inline inside compact `Sm` buttons and dense table cells.
    Sm,
    /// `20 px` — default `Md`/`Lg` buttons, inverted pills, toolbars, and cards.
    #[default]
    Md,
    /// `32 px` — prominent loading overlays and empty states (`2×` body scale).
    Lg,
}

impl SpinnerSize {
    /// Nominal unscaled box dimension in logical pixels.
    #[must_use]
    pub const fn px_size(self) -> f32 {
        match self {
            Self::Sm => 16.0,
            Self::Md => 20.0,
            Self::Lg => 32.0,
        }
    }

    /// Optically calibrated stroke width in logical pixels.
    #[must_use]
    const fn stroke_px(self) -> f32 {
        match self {
            Self::Sm => 2.0,
            Self::Md => 2.25,
            Self::Lg => 2.75,
        }
    }
}

/// Configuration for [`spinner`].
#[derive(Clone, Debug)]
pub struct SpinnerProps {
    /// Stable GPUI animation ID.
    pub id: SharedString,
    /// Visual style variant (`Comet` or `Orbit`).
    pub variant: SpinnerVariant,
    /// Proportional size tier (`Sm`, `Md`, `Lg`).
    pub size: SpinnerSize,
    /// Optional explicit foreground color (defaults to `theme.palette.on_surface`).
    pub color: Option<Hsla>,
    /// Internal subpixel vertical offset (in scaled pixels) for GPU-smooth slot rolls.
    pub(crate) y_offset_px: f32,
    /// Internal optical scale multiplier (`0.5..=1.25`) for depth-breathing entrance/exit.
    pub(crate) scale: f32,
}

impl SpinnerProps {
    /// Creates default `Md` `Comet` spinner props with the given stable ID.
    #[must_use]
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            variant: SpinnerVariant::Comet,
            size: SpinnerSize::Md,
            color: None,
            y_offset_px: 0.0,
            scale: 1.0,
        }
    }

    /// Sets the [`SpinnerVariant`].
    #[must_use]
    pub const fn variant(mut self, variant: SpinnerVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Sets the [`SpinnerSize`].
    #[must_use]
    pub const fn size(mut self, size: SpinnerSize) -> Self {
        self.size = size;
        self
    }

    /// Overrides the spinner foreground tint (e.g. `p.on_primary` inside Primary buttons).
    #[must_use]
    pub const fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    /// Applies a subpixel vertical offset inside the GPU canvas (bypassing Taffy integer snapping).
    #[must_use]
    pub(crate) fn y_offset_px(mut self, y_px: f32) -> Self {
        self.y_offset_px = if y_px.is_finite() {
            y_px.clamp(-64.0, 64.0)
        } else {
            0.0
        };
        self
    }

    /// Applies an optical scale factor (`0.5..=1.25`) to the painted GPU spinner radius.
    #[must_use]
    pub(crate) fn scale(mut self, scale: f32) -> Self {
        self.scale = if scale.is_finite() {
            scale.clamp(0.5, 1.25)
        } else {
            1.0
        };
        self
    }
}

/// Renders a smooth, GPU-accelerated Skra `Spinner`.
///
/// Honors `theme.reduced_motion` by rendering a crisp, full-contrast static indicator without
/// scheduling animation frames (avoiding GPUI's `reduce_motion` animation freeze at `delta = 0`).
#[must_use]
pub fn spinner(theme: &SkraTheme, props: &SpinnerProps) -> AnyElement {
    let box_sz = theme.scaled(props.size.px_size());
    let stroke_w = f32::from(theme.scaled(props.size.stroke_px()));
    let color = props.color.unwrap_or(theme.palette.on_surface);
    let variant = props.variant;
    let y_off = props.y_offset_px;
    let scale = props.scale;

    if theme.reduced_motion {
        let static_color = if theme.is_high_contrast {
            color
        } else {
            scale_alpha(color, 0.85)
        };
        return div()
            .w(box_sz)
            .h(box_sz)
            .flex_shrink_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _cx| {
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        if !w.is_finite() || !h.is_finite() || w <= 2.0 || h <= 2.0 {
                            return;
                        }
                        let cx = f32::from(bounds.origin.x) + w * 0.5;
                        let cy = f32::from(bounds.origin.y) + h * 0.5;
                        let radius = ((w.min(h) - stroke_w) * 0.5).max(1.0);
                        paint_spinner_frame(
                            window,
                            variant,
                            SpinnerFrame {
                                cx,
                                cy,
                                radius,
                                stroke_w,
                                delta: 0.15,
                                color: static_color,
                            },
                        );
                    },
                )
                .size_full(),
            )
            .into_any_element();
    }

    let dur = variant.cycle_duration();
    div()
        .w(box_sz)
        .h(box_sz)
        .flex_shrink_0()
        .with_animation(
            SharedString::from(format!("spin-{}-{variant:?}", props.id)),
            Animation::new(dur).repeat(),
            move |el, delta: f32| {
                let d = if delta.is_finite() {
                    delta.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, (), window, _cx| {
                            let w = f32::from(bounds.size.width);
                            let h = f32::from(bounds.size.height);
                            if !w.is_finite() || !h.is_finite() || w <= 2.0 || h <= 2.0 {
                                return;
                            }
                            let cx = f32::from(bounds.origin.x) + w * 0.5;
                            let cy = f32::from(bounds.origin.y) + h * 0.5 + y_off;
                            let radius = (((w.min(h) - stroke_w) * 0.5) * scale).max(1.0);
                            let eff_stroke = stroke_w * (0.85 + 0.15 * scale);
                            paint_spinner_frame(
                                window,
                                variant,
                                SpinnerFrame {
                                    cx,
                                    cy,
                                    radius,
                                    stroke_w: eff_stroke,
                                    delta: d,
                                    color,
                                },
                            );
                        },
                    )
                    .size_full(),
                )
            },
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
struct SpinnerFrame {
    cx: f32,
    cy: f32,
    radius: f32,
    stroke_w: f32,
    delta: f32,
    color: Hsla,
}

#[derive(Clone, Copy)]
struct ArcSpec {
    cx: f32,
    cy: f32,
    radius: f32,
    start_rad: f32,
    sweep_rad: f32,
    steps: usize,
    stroke_w: f32,
    color: Hsla,
}

fn paint_spinner_frame(window: &mut gpui_kit::Window, variant: SpinnerVariant, f: SpinnerFrame) {
    match variant {
        SpinnerVariant::Comet => paint_comet(window, f, TAU * 0.74, f.delta * TAU - PI * 0.5),
        SpinnerVariant::Orbit => paint_orbit(window, f),
    }
}

fn round_stroke(width: f32) -> PathBuilder {
    PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    }))
}

fn paint_arc(window: &mut gpui_kit::Window, arc: ArcSpec) {
    if arc.steps == 0 || arc.sweep_rad.abs() <= 0.001 || arc.color.a <= 0.003 {
        return;
    }
    let mut pb = round_stroke(arc.stroke_w);
    let steps_f = f32::from(u16::try_from(arc.steps).unwrap_or(1));
    for i in 0..=arc.steps {
        let t = f32::from(u16::try_from(i).unwrap_or(0)) / steps_f;
        let a = arc.start_rad + arc.sweep_rad * t;
        let (s, c) = a.sin_cos();
        let pt = point(px(arc.cx + arc.radius * c), px(arc.cy + arc.radius * s));
        if i == 0 {
            pb.move_to(pt);
        } else {
            pb.line_to(pt);
        }
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, arc.color);
    }
}

/// Open ghost-veil comet arc with zero closed track ring.
///
/// Uses concentric layered arcs all terminating at `head_rad` with monotonically increasing
/// opacity and slight width taper (`0.72x -> 1.0x`), producing a completely seamless, pearl-free
/// conic gradient fade from a faint 2% ghost tail into a crisp 100% rounded head with a clean
/// open gap behind it.
fn paint_comet(window: &mut gpui_kit::Window, f: SpinnerFrame, total_sweep: f32, head_rad: f32) {
    const LAYERS: usize = 26;
    const LAYERS_F: f32 = 25.0;

    for i in 0..LAYERS {
        let u = f32::from(u16::try_from(i).unwrap_or(0)) / LAYERS_F; // 0.0 = longest tail, 1.0 = head
        let sweep = total_sweep * (1.0 - 0.94 * u);
        let start = head_rad - sweep;
        // Progressive layer alpha builds a silky exponential glow into a fully opaque head.
        let alpha = (0.018 + 0.145 * u * u.sqrt()).clamp(0.0, 1.0);
        let width = f.stroke_w * (0.72 + 0.28 * u);
        let step_count = 3 + ((LAYERS - 1 - i) * 26) / LAYERS;

        paint_arc(
            window,
            ArcSpec {
                cx: f.cx,
                cy: f.cy,
                radius: f.radius,
                start_rad: start,
                sweep_rad: sweep,
                steps: step_count,
                stroke_w: width,
                color: scale_alpha(f.color, alpha),
            },
        );
    }

    // Crisp opaque rounded head cap guarantees 100% solid contrast at the leading tip.
    let head_sweep = (total_sweep * 0.05).max(0.08);
    paint_arc(
        window,
        ArcSpec {
            cx: f.cx,
            cy: f.cy,
            radius: f.radius,
            start_rad: head_rad - head_sweep,
            sweep_rad: head_sweep,
            steps: 3,
            stroke_w: f.stroke_w,
            color: f.color,
        },
    );
}

/// Four harmonic dots orbiting with subtle phase compression and tapered opacity.
fn paint_orbit(window: &mut gpui_kit::Window, frame: SpinnerFrame) {
    let orbit_r = (frame.radius - frame.stroke_w * 0.6).max(frame.radius * 0.68);
    let dots: [(f32, f32, f32); 4] = [
        (0.00, 1.00, frame.stroke_w * 2.10),
        (0.12, 0.62, frame.stroke_w * 1.75),
        (0.24, 0.34, frame.stroke_w * 1.42),
        (0.36, 0.16, frame.stroke_w * 1.12),
    ];

    for (lag, alpha, dot_diam) in dots {
        let phase = (frame.delta - lag).rem_euclid(1.0);
        // Subtle ease-in-out warp makes the leading dot pull slightly ahead then gather cleanly.
        let warped = phase + 0.08 * (phase * TAU).sin();
        let angle = warped * TAU - PI * 0.5;
        let (sin_a, cos_a) = angle.sin_cos();
        let dot_x = frame.cx + orbit_r * cos_a;
        let dot_y = frame.cy + orbit_r * sin_a;
        // Zero-length rounded stroke paints a crisp GPU anti-aliased circle.
        let mut pb = round_stroke(dot_diam);
        pb.move_to(point(px(dot_x), px(dot_y)));
        pb.line_to(point(px(dot_x + 0.01), px(dot_y)));
        if let Ok(path) = pb.build() {
            window.paint_path(path, scale_alpha(frame.color, alpha));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spinner_variants_and_sizes_have_valid_metrics() {
        assert_eq!(SpinnerVariant::ALL.len(), 2);
        for variant in SpinnerVariant::ALL {
            assert_ne!(variant.label(), "");
            assert!(variant.cycle_duration().as_millis() >= 600);
        }
        assert!(SpinnerSize::Sm.px_size() < SpinnerSize::Md.px_size());
        assert!(SpinnerSize::Md.px_size() < SpinnerSize::Lg.px_size());
        assert!(SpinnerSize::Sm.stroke_px() > 0.0);
    }
}
