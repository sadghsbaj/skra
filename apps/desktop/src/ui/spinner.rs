//! Skra Desktop GPU-rendered `Spinner` primitive (`Comet`, `CometFluid`, `Orbit`) with a calm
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
    /// Open tapered ghost-veil comet arc (~270° sweep, 90° open gap, zero closed track ring)
    /// gliding smoothly from a 0% ghost tail into a crisp 100% rounded head.
    #[default]
    Comet,
    /// Open ghost-veil comet arc whose tail organically stretches and gathers with subtle
    /// rotational momentum while always keeping an open gap.
    CometFluid,
    /// Four harmonic dots orbiting with subtle phase compression and tapered opacity.
    Orbit,
}

impl SpinnerVariant {
    /// Human-readable English label for the Design Lab.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Comet => "Comet",
            Self::CometFluid => "Comet Fluid",
            Self::Orbit => "Orbit",
        }
    }

    /// Exhaustive list of all curated variants.
    pub const ALL: [Self; 3] = [Self::Comet, Self::CometFluid, Self::Orbit];

    #[must_use]
    const fn cycle_duration(self) -> Duration {
        match self {
            Self::Comet => Duration::from_millis(860),
            Self::CometFluid => Duration::from_millis(1120),
            Self::Orbit => Duration::from_millis(1150),
        }
    }
}

/// Proportional sizing tiers for [`spinner`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpinnerSize {
    /// `14 px` — inline inside `Sm`/`Md` buttons and compact table cells.
    Sm,
    /// `18 px` — default toolbar, `Lg` button, and card indicator.
    #[default]
    Md,
    /// `24 px` — prominent loading overlays and empty states.
    Lg,
}

impl SpinnerSize {
    /// Nominal unscaled box dimension in logical pixels.
    #[must_use]
    pub const fn px_size(self) -> f32 {
        match self {
            Self::Sm => 14.0,
            Self::Md => 18.0,
            Self::Lg => 24.0,
        }
    }

    /// Optically calibrated stroke width in logical pixels.
    #[must_use]
    const fn stroke_px(self) -> f32 {
        match self {
            Self::Sm => 1.75,
            Self::Md => 2.0,
            Self::Lg => 2.35,
        }
    }
}

/// Configuration for [`spinner`].
#[derive(Clone, Debug)]
pub struct SpinnerProps {
    /// Stable GPUI animation ID.
    pub id: SharedString,
    /// Visual style variant (`Comet`, `BreathingArc`, `Petal`, `Orbit`).
    pub variant: SpinnerVariant,
    /// Proportional size tier (`Sm`, `Md`, `Lg`).
    pub size: SpinnerSize,
    /// Optional explicit foreground color (defaults to `theme.palette.on_surface`).
    pub color: Option<Hsla>,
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
}

/// Renders a smooth, GPU-accelerated Skra `Spinner`.
///
/// Honors `theme.reduced_motion` by replacing rotation with a calm, slow opacity pulse.
#[must_use]
pub fn spinner(theme: &SkraTheme, props: &SpinnerProps) -> AnyElement {
    let box_sz = theme.scaled(props.size.px_size());
    let stroke_w = f32::from(theme.scaled(props.size.stroke_px()));
    let color = props.color.unwrap_or(theme.palette.on_surface);
    let variant = props.variant;
    let reduced = theme.reduced_motion;
    let dur = if reduced {
        Duration::from_millis(1600)
    } else {
        variant.cycle_duration()
    };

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
                            let cy = f32::from(bounds.origin.y) + h * 0.5;
                            let radius = (w.min(h) * 0.5 - stroke_w * 0.75).max(1.0);
                            let frame = if reduced {
                                let pulse = 0.38 + 0.50 * (0.5 - 0.5 * (d * TAU).cos());
                                SpinnerFrame {
                                    cx,
                                    cy,
                                    radius,
                                    stroke_w,
                                    delta: 0.15,
                                    color: scale_alpha(color, pulse),
                                }
                            } else {
                                SpinnerFrame {
                                    cx,
                                    cy,
                                    radius,
                                    stroke_w,
                                    delta: d,
                                    color,
                                }
                            };
                            paint_spinner_frame(window, variant, frame);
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
        SpinnerVariant::CometFluid => paint_comet_fluid(window, f),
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

/// Variant 2: Open ghost-veil comet with subtle rotational momentum — the tail stretches slightly
/// as the head pulls forward and gathers smoothly without ever closing the ring.
fn paint_comet_fluid(window: &mut gpui_kit::Window, f: SpinnerFrame) {
    let phase = f.delta * TAU;
    let warped = f.delta + 0.095 * phase.sin();
    let head_rad = warped * TAU - PI * 0.5;
    // Sweep breathes between ~205° and ~285° (leaving a 75°..155° open gap at all times).
    let velocity = 0.5 + 0.5 * phase.cos();
    let sweep = TAU * (0.57 + 0.22 * velocity);
    paint_comet(window, f, sweep, head_rad);
}

/// Variant 4: Four harmonic dots orbiting with subtle phase compression and tapered opacity.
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
        assert_eq!(SpinnerVariant::ALL.len(), 3);
        for variant in SpinnerVariant::ALL {
            assert_ne!(variant.label(), "");
            assert!(variant.cycle_duration().as_millis() >= 600);
        }
        assert!(SpinnerSize::Sm.px_size() < SpinnerSize::Md.px_size());
        assert!(SpinnerSize::Md.px_size() < SpinnerSize::Lg.px_size());
        assert!(SpinnerSize::Sm.stroke_px() > 0.0);
    }
}
