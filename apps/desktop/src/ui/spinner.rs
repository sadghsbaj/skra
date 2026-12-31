//! Skra Desktop GPU-rendered `Spinner` primitive with 4 refined, non-Bootstrap variants
//! (`Comet`, `BreathingArc`, `Petal`, `Orbit`) and calm `Reduced Motion` pulsing fallback.
//!
//! Designed to compose cleanly standalone (queries, sync status, empty states) or inside
//! `SkraButton` (`loading: true`, zero width jump).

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
    /// Tapered ghost-veil comet arc fading smoothly from `0%` tail to `100%` head over a
    /// faint spatial guide ring.
    #[default]
    Comet,
    /// Dynamic rounded arc whose sweep angle breathes smoothly between `48°` and `250°`
    /// while rotating.
    BreathingArc,
    /// Eight crisp rounded radial spokes driven by a continuous liquid-smooth opacity wave.
    Petal,
    /// Three harmonic dots orbiting with subtle lead/lag phase compression and tapered alpha.
    Orbit,
}

impl SpinnerVariant {
    /// Human-readable English label for the Design Lab.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Comet => "Comet",
            Self::BreathingArc => "Breathing Arc",
            Self::Petal => "Petal",
            Self::Orbit => "Orbit",
        }
    }

    /// Exhaustive list of all curated variants.
    pub const ALL: [Self; 4] = [Self::Comet, Self::BreathingArc, Self::Petal, Self::Orbit];

    #[must_use]
    const fn cycle_duration(self) -> Duration {
        match self {
            Self::Comet => Duration::from_millis(900),
            Self::BreathingArc => Duration::from_millis(1350),
            Self::Petal => Duration::from_millis(850),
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
        SpinnerVariant::Comet => paint_comet(window, f),
        SpinnerVariant::BreathingArc => paint_breathing_arc(window, f),
        SpinnerVariant::Petal => paint_petals(window, f),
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

/// Variant 1: Tapered ghost-veil comet arc (subtle `11%` guide ring + 24 alpha-ramped segments).
fn paint_comet(window: &mut gpui_kit::Window, f: SpinnerFrame) {
    // Faint spatial anchor ring so the spinner feels grounded without heavy contrast.
    paint_arc(
        window,
        ArcSpec {
            cx: f.cx,
            cy: f.cy,
            radius: f.radius,
            start_rad: 0.0,
            sweep_rad: TAU,
            steps: 28,
            stroke_w: f.stroke_w,
            color: scale_alpha(f.color, 0.11),
        },
    );

    let head = f.delta * TAU - PI * 0.5;
    let total_sweep = TAU * 0.78;
    let segs: usize = 24;
    let segs_f = 24.0_f32;
    let seg_sweep = total_sweep / segs_f;

    for i in 0..segs {
        let idx_f = f32::from(u16::try_from(i).unwrap_or(0));
        let u = (idx_f + 1.0) / segs_f;
        // Smooth power ramp creates a silky ghost tail brightening into a crisp head.
        let alpha = (u * u * u.sqrt()).clamp(0.0, 1.0);
        let a0 = head - total_sweep + seg_sweep * idx_f;
        // Slight overlap (1.18x) prevents subpixel seams between adjacent rounded segments.
        paint_arc(
            window,
            ArcSpec {
                cx: f.cx,
                cy: f.cy,
                radius: f.radius,
                start_rad: a0,
                sweep_rad: seg_sweep * 1.18,
                steps: 2,
                stroke_w: f.stroke_w * (0.72 + 0.28 * u),
                color: scale_alpha(f.color, alpha),
            },
        );
    }
}

/// Variant 2: Dynamic breathing arc whose sweep expands and contracts organically while rotating.
fn paint_breathing_arc(window: &mut gpui_kit::Window, f: SpinnerFrame) {
    paint_arc(
        window,
        ArcSpec {
            cx: f.cx,
            cy: f.cy,
            radius: f.radius,
            start_rad: 0.0,
            sweep_rad: TAU,
            steps: 28,
            stroke_w: f.stroke_w,
            color: scale_alpha(f.color, 0.12),
        },
    );

    let wave = 0.5 - 0.5 * (f.delta * TAU).cos();
    let sweep = (0.28 + 1.12 * wave) * PI; // ~50° .. ~252°
    let phase_lead = 0.35 * (f.delta * TAU).sin();
    let start = f.delta * TAU * 1.5 - PI * 0.5 + phase_lead - sweep * 0.5;
    paint_arc(
        window,
        ArcSpec {
            cx: f.cx,
            cy: f.cy,
            radius: f.radius,
            start_rad: start,
            sweep_rad: sweep,
            steps: 28,
            stroke_w: f.stroke_w,
            color: f.color,
        },
    );
}

/// Variant 3: Eight crisp rounded radial petals with a continuous liquid-smooth traveling wave.
fn paint_petals(window: &mut gpui_kit::Window, f: SpinnerFrame) {
    let count: usize = 8;
    let count_f = 8.0_f32;
    let inner_r = f.radius * 0.48;
    let outer_r = f.radius * 0.98;
    let spoke_w = (f.stroke_w * 0.88).max(1.35);

    for i in 0..count {
        let idx_f = f32::from(u16::try_from(i).unwrap_or(0));
        let angle = (idx_f / count_f) * TAU - PI * 0.5;
        // Continuous fractional distance behind the wave crest in [0, 1).
        let dist = (f.delta - idx_f / count_f).rem_euclid(1.0);
        let intensity = (1.0 - dist).powf(2.2);
        let alpha = 0.15 + 0.85 * intensity;

        let (s, c) = angle.sin_cos();
        let mut pb = round_stroke(spoke_w);
        pb.move_to(point(px(f.cx + inner_r * c), px(f.cy + inner_r * s)));
        pb.line_to(point(px(f.cx + outer_r * c), px(f.cy + outer_r * s)));
        if let Ok(path) = pb.build() {
            window.paint_path(path, scale_alpha(f.color, alpha));
        }
    }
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
        assert_eq!(SpinnerVariant::ALL.len(), 4);
        for variant in SpinnerVariant::ALL {
            assert_ne!(variant.label(), "");
            assert!(variant.cycle_duration().as_millis() >= 600);
        }
        assert!(SpinnerSize::Sm.px_size() < SpinnerSize::Md.px_size());
        assert!(SpinnerSize::Md.px_size() < SpinnerSize::Lg.px_size());
        assert!(SpinnerSize::Sm.stroke_px() > 0.0);
    }
}
