//! Skra Desktop standalone animated GPU `Checkmark` primitive.
//!
//! Provides one canonical, optically balanced 3-vertex checkmark/indeterminate vector glyph with
//! rounded stroke caps & joins, continuous `Checked <-> Indeterminate` vertex morphing,
//! center-outward `Indeterminate` reveal, progressive arc-length drawing, and `Reduced Motion`
//! snap support. Reusable across `Checkbox`, `SkraButton` (`Success`), `Menu`, and inline feedback.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::{
    AnimationExt as _, AnyElement, ElementId, Hsla, InteractiveElement as _, IntoElement as _,
    ParentElement as _, Pixels, SharedString, SpringAnimation, SpringConfig, SpringPlayback,
    Styled as _, canvas, div, point, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::spring_from_token;
use crate::theme::palette::generated::SpringToken;
use crate::theme::squircle::scale_alpha;
use crate::ui::{IconStroke, rounded_stroke};

/// Visibility & shape state of a [`checkmark`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckmarkState {
    /// Retracted / invisible.
    #[default]
    Hidden,
    /// Classic 90-degree optically balanced checkmark.
    Checked,
    /// Centered horizontal indeterminate bar (morphs smoothly to/from `Checked`).
    Indeterminate,
}

impl CheckmarkState {
    /// Whether the glyph is currently visible (`Checked` or `Indeterminate`).
    #[must_use]
    pub const fn is_visible(self) -> bool {
        !matches!(self, Self::Hidden)
    }

    #[must_use]
    const fn morph_value(self) -> Option<f32> {
        match self {
            Self::Hidden => None,
            Self::Checked => Some(1.0),
            Self::Indeterminate => Some(0.0),
        }
    }
}

/// Optical size presets for [`checkmark`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum CheckmarkSize {
    /// `14 px` — compact menus, inline badges, small buttons.
    Sm,
    /// `16 px` — default desktop buttons, menus, toasts.
    #[default]
    Md,
    /// `20 px` — checkboxes and prominent inline confirmations.
    Lg,
    /// `28 px` — large empty-state or hero confirmation display.
    Xl,
    /// Custom logical pixel square size.
    Custom(f32),
}

impl CheckmarkSize {
    /// Logical square box size in pixels at 100% UI scale.
    #[must_use]
    pub const fn box_px(self) -> f32 {
        match self {
            Self::Sm => 14.0,
            Self::Md => 16.0,
            Self::Lg => 20.0,
            Self::Xl => 28.0,
            Self::Custom(v) => v,
        }
    }

    /// Default proportional stroke width in logical pixels when no explicit `IconStroke` is set.
    #[must_use]
    pub fn default_stroke_px(self) -> f32 {
        match self {
            Self::Sm => 2.0,
            Self::Md => 2.25,
            Self::Lg => 2.5,
            Self::Xl => 3.0,
            Self::Custom(v) => (v * 0.135).clamp(1.75, 4.0),
        }
    }
}

/// Draw-in motion feel presets (for Design Lab evaluation before locking a single Skra default).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckmarkCurve {
    /// Snappy, decisive draw (~165 ms, zero overshoot) — immediate utility feel.
    Crisp,
    /// Calligraphic sweep (~225 ms) — accelerates smoothly through the elbow and glides to rest.
    #[default]
    Fluid,
    /// Crisp draw (~195 ms) paired with a subtle ~4% micro-scale settle as the tip finishes.
    Tactile,
}

impl CheckmarkCurve {
    /// All motion curves offered for Design Lab comparison.
    pub const ALL: [Self; 3] = [Self::Crisp, Self::Fluid, Self::Tactile];

    /// Display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Crisp => "Crisp",
            Self::Fluid => "Fluid",
            Self::Tactile => "Tactile",
        }
    }

    /// Stable lowercase key for element IDs.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Crisp => "crisp",
            Self::Fluid => "fluid",
            Self::Tactile => "tactile",
        }
    }

    #[must_use]
    fn draw_spring(self) -> SpringConfig {
        let token = match self {
            Self::Crisp => SpringToken {
                stiffness: 560.0,
                damping_ratio: 0.94,
                duration_ms_fallback: 165,
            },
            Self::Fluid => SpringToken {
                stiffness: 350.0,
                damping_ratio: 0.92,
                duration_ms_fallback: 225,
            },
            Self::Tactile => SpringToken {
                stiffness: 460.0,
                damping_ratio: 0.90,
                duration_ms_fallback: 195,
            },
        };
        spring_from_token(token)
    }

    #[must_use]
    fn shape_progress(self, raw_t: f32) -> f32 {
        let t = raw_t.clamp(0.0, 1.0);
        match self {
            Self::Fluid => {
                // Blend linear with smoothstep (42%) for a calligraphic elbow acceleration.
                let smooth = t * t * (3.0 - 2.0 * t);
                t + (smooth - t) * 0.42
            }
            Self::Crisp | Self::Tactile => t,
        }
    }
}

#[must_use]
fn retract_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 720.0,
        damping_ratio: 0.98,
        duration_ms_fallback: 115,
    })
}

#[must_use]
fn morph_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 440.0,
        damping_ratio: 0.88,
        duration_ms_fallback: 190,
    })
}

#[must_use]
fn tactile_pop_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 480.0,
        damping_ratio: 0.68,
        duration_ms_fallback: 215,
    })
}

/// Normalized 3-vertex geometry inside a `0..1 × 0..1` square box:
/// - `Checked` (`morph = 1.0`): `(0.18, 0.53) -> (0.41, 0.74) -> (0.83, 0.27)` (~90° elbow,
///   34.5% down-leg, 65.5% up-leg, generous cap margin on all 4 edges).
/// - `Indeterminate` (`morph = 0.0`): `(0.20, 0.50) -> (0.50, 0.50) -> (0.80, 0.50)`.
const CHECK_PTS: [(f32, f32); 3] = [(0.18, 0.53), (0.41, 0.74), (0.83, 0.27)];
const INDET_PTS: [(f32, f32); 3] = [(0.20, 0.50), (0.50, 0.50), (0.80, 0.50)];

#[must_use]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Interpolates the 3-vertex glyph between `Indeterminate` (`morph = 0.0`) and `Checked`
/// (`morph = 1.0`), then trims total arc length to `draw_t` in `0.0..=1.0`.
///
/// When `morph <= 0.02` (pure `Indeterminate`), the bar expands/retracts symmetrically from its
/// center outward so it feels balanced rather than sliding from one edge.
#[must_use]
pub fn sample_checkmark_polyline(morph: f32, draw_t: f32) -> Option<Vec<(f32, f32)>> {
    if !morph.is_finite() || !draw_t.is_finite() {
        return None;
    }
    let m = morph.clamp(0.0, 1.0);
    let d = draw_t.clamp(0.0, 1.0);
    if d <= 0.015 {
        return None;
    }

    let p0 = (
        lerp(INDET_PTS[0].0, CHECK_PTS[0].0, m),
        lerp(INDET_PTS[0].1, CHECK_PTS[0].1, m),
    );
    let p1 = (
        lerp(INDET_PTS[1].0, CHECK_PTS[1].0, m),
        lerp(INDET_PTS[1].1, CHECK_PTS[1].1, m),
    );
    let p2 = (
        lerp(INDET_PTS[2].0, CHECK_PTS[2].0, m),
        lerp(INDET_PTS[2].1, CHECK_PTS[2].1, m),
    );

    if m <= 0.02 {
        let left = (lerp(p1.0, p0.0, d), p1.1);
        let right = (lerp(p1.0, p2.0, d), p1.1);
        return Some(vec![left, right]);
    }

    let len1 = (p1.0 - p0.0).hypot(p1.1 - p0.1);
    let len2 = (p2.0 - p1.0).hypot(p2.1 - p1.1);
    let total = len1 + len2;
    if total <= f32::EPSILON {
        return None;
    }
    let target = total * d;
    if target <= len1 {
        let u = (target / len1).clamp(0.0, 1.0);
        Some(vec![p0, (lerp(p0.0, p1.0, u), lerp(p0.1, p1.1, u))])
    } else {
        let u = ((target - len1) / len2).clamp(0.0, 1.0);
        Some(vec![p0, p1, (lerp(p1.0, p2.0, u), lerp(p1.1, p2.1, u))])
    }
}

/// Paints a single frame of the canonical Skra checkmark/indeterminate glyph at `(morph_t, draw_t)`
/// with optional center-anchored `scale` (e.g. `0.90..=1.04`).
///
/// Exposed for tight composite primitives (like `Checkbox`) that synchronize a background fill
/// and glyph draw on the exact same frame.
#[must_use]
pub fn paint_checkmark_frame(
    box_sz: Pixels,
    stroke_px: f32,
    color: Hsla,
    morph_t: f32,
    draw_t: f32,
    scale: f32,
) -> AnyElement {
    let clamped_draw = draw_t.clamp(0.0, 1.0);
    let clamped_scale = if scale.is_finite() {
        scale.clamp(0.5, 1.3)
    } else {
        1.0
    };
    let alpha = (clamped_draw * 3.5).clamp(0.0, 1.0);
    let paint_color = scale_alpha(color, alpha);

    div()
        .relative()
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
                    let Some(pts) = sample_checkmark_polyline(morph_t, clamped_draw) else {
                        return;
                    };
                    let ox = f32::from(bounds.origin.x);
                    let oy = f32::from(bounds.origin.y);
                    let mut pb = rounded_stroke(stroke_px);
                    for (idx, &(nx, ny)) in pts.iter().enumerate() {
                        let sx = 0.5 + (nx - 0.5) * clamped_scale;
                        let sy = 0.5 + (ny - 0.5) * clamped_scale;
                        let p_xy = point(px(ox + sx * w), px(oy + sy * h));
                        if idx == 0 {
                            pb.move_to(p_xy);
                        } else {
                            pb.line_to(p_xy);
                        }
                    }
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, paint_color);
                    }
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .into_any_element()
}

#[derive(Debug)]
struct CheckmarkStateInner {
    prev_state: Option<CheckmarkState>,
    last_visible_morph: f32,
    snap_morph: bool,
}

impl Default for CheckmarkStateInner {
    fn default() -> Self {
        Self {
            prev_state: None,
            last_visible_morph: 1.0,
            snap_morph: false,
        }
    }
}

/// Persistent per-instance transition memory for [`checkmark`].
///
/// Ensures `Indeterminate -> Hidden` retracts as a bar without morphing into a checkmark, and
/// `Hidden -> Indeterminate` (after previously being `Checked`) snaps the shape before drawing.
#[derive(Clone, Debug, Default)]
pub struct CheckmarkMotionState {
    inner: Rc<RefCell<CheckmarkStateInner>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TransitionPlan {
    draw_target: f32,
    draw_seed: Option<f32>,
    morph_target: f32,
    morph_snap: bool,
    entering: bool,
}

impl CheckmarkMotionState {
    /// Creates a fresh [`CheckmarkMotionState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn reconcile(&self, state: CheckmarkState, animate_on_mount: bool) -> TransitionPlan {
        let mut s = self.inner.borrow_mut();
        let prev = s.prev_state;
        let changed = prev != Some(state);

        if let Some(m) = state.morph_value() {
            s.last_visible_morph = m;
        }
        if changed {
            s.snap_morph = match (prev, state) {
                (None | Some(CheckmarkState::Hidden), _) => true,
                (Some(CheckmarkState::Checked), CheckmarkState::Indeterminate)
                | (Some(CheckmarkState::Indeterminate), CheckmarkState::Checked) => false,
                _ => s.snap_morph,
            };
            s.prev_state = Some(state);
        }

        let entering = state.is_visible();
        let draw_seed = if prev.is_none() && animate_on_mount && entering {
            Some(0.0)
        } else {
            None
        };

        TransitionPlan {
            draw_target: if entering { 1.0 } else { 0.0 },
            draw_seed,
            morph_target: s.last_visible_morph,
            morph_snap: s.snap_morph,
            entering,
        }
    }
}

/// Configuration for [`checkmark`].
#[derive(Clone, Debug)]
pub struct CheckmarkProps {
    /// Stable GPUI element ID scoping this checkmark's internal springs.
    pub id: ElementId,
    /// Current state (`Hidden`, `Checked`, or `Indeterminate`).
    pub state: CheckmarkState,
    /// Optical size tier (default [`CheckmarkSize::Md`] = `16 px`).
    pub size: CheckmarkSize,
    /// Optional explicit stroke weight (defaults to size-proportional width).
    pub stroke: Option<IconStroke>,
    /// Optional explicit stroke color (defaults to `theme.palette.on_surface`).
    pub color: Option<Hsla>,
    /// Motion feel preset (default [`CheckmarkCurve::Fluid`]).
    pub curve: CheckmarkCurve,
    /// When `true` and initially mounted in `Checked`/`Indeterminate`, draws in from `0 -> 1`
    /// immediately (use for dynamic confirmations like `ButtonStatus::Success`; leave `false`
    /// for already-selected menu items or initial checkbox states).
    pub animate_on_mount: bool,
}

impl CheckmarkProps {
    /// Creates a [`CheckmarkProps`] with sensible defaults (`Md`, `Fluid`, `animate_on_mount: false`).
    #[must_use]
    pub fn new(id: impl Into<ElementId>, state: CheckmarkState) -> Self {
        Self {
            id: id.into(),
            state,
            size: CheckmarkSize::Md,
            stroke: None,
            color: None,
            curve: CheckmarkCurve::Fluid,
            animate_on_mount: false,
        }
    }

    /// Sets the optical size tier.
    #[must_use]
    pub const fn size(mut self, size: CheckmarkSize) -> Self {
        self.size = size;
        self
    }

    /// Couples the checkmark stroke width to a typed [`IconStroke`].
    #[must_use]
    pub const fn stroke(mut self, stroke: IconStroke) -> Self {
        self.stroke = Some(stroke);
        self
    }

    /// Overrides the stroke color.
    #[must_use]
    pub const fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    /// Sets the draw-in motion curve preset.
    #[must_use]
    pub const fn curve(mut self, curve: CheckmarkCurve) -> Self {
        self.curve = curve;
        self
    }

    /// Animates from `0 -> 1` on initial mount when mounted directly in a visible state.
    #[must_use]
    pub const fn animate_on_mount(mut self, animate: bool) -> Self {
        self.animate_on_mount = animate;
        self
    }
}

fn build_checkmark_springs(
    box_sz: Pixels,
    stroke_px: f32,
    color: Hsla,
    curve: CheckmarkCurve,
    plan: TransitionPlan,
) -> AnyElement {
    let draw_cfg = if plan.entering {
        curve.draw_spring()
    } else {
        retract_spring()
    };
    let mut draw_anim = SpringAnimation::new(draw_cfg)
        .to(plan.draw_target)
        .with_epsilon(0.004);
    if let Some(seed) = plan.draw_seed {
        draw_anim = draw_anim.from(seed);
    }
    let morph_anim = SpringAnimation::new(morph_spring())
        .to(plan.morph_target)
        .with_epsilon(0.004)
        .playback(if plan.morph_snap {
            SpringPlayback::Completed
        } else {
            SpringPlayback::Running
        });
    let use_tactile_pop = curve == CheckmarkCurve::Tactile;
    let pop_target = if plan.entering { 1.0_f32 } else { 0.88_f32 };
    let pop_seed = plan.draw_seed.map(|_| 0.88_f32);

    div()
        .w(box_sz)
        .h(box_sz)
        .flex_shrink_0()
        .with_spring(
            SharedString::new_static("chk-draw"),
            draw_anim,
            move |el, raw_draw: f32| {
                let shaped_draw = if plan.entering {
                    curve.shape_progress(raw_draw)
                } else {
                    raw_draw.clamp(0.0, 1.0)
                };
                el.child(div().w(box_sz).h(box_sz).with_spring(
                    SharedString::new_static("chk-morph"),
                    morph_anim.clone(),
                    move |m_el, morph_t: f32| {
                        if !use_tactile_pop {
                            return m_el.child(paint_checkmark_frame(
                                box_sz,
                                stroke_px,
                                color,
                                morph_t,
                                shaped_draw,
                                1.0,
                            ));
                        }
                        let mut pop_anim = SpringAnimation::new(tactile_pop_spring())
                            .to(pop_target)
                            .with_epsilon(0.003);
                        if let Some(seed) = pop_seed {
                            pop_anim = pop_anim.from(seed);
                        }
                        m_el.child(div().w(box_sz).h(box_sz).with_spring(
                            SharedString::new_static("chk-pop"),
                            pop_anim,
                            move |p_el, scale: f32| {
                                p_el.child(paint_checkmark_frame(
                                    box_sz,
                                    stroke_px,
                                    color,
                                    morph_t,
                                    shaped_draw,
                                    scale,
                                ))
                            },
                        ))
                    },
                ))
            },
        )
        .into_any_element()
}

/// Renders Skra's standalone animated GPU checkmark / indeterminate glyph.
#[must_use]
pub fn checkmark(
    theme: &SkraTheme,
    props: &CheckmarkProps,
    state: &CheckmarkMotionState,
) -> AnyElement {
    let box_sz = theme.scaled(props.size.box_px());
    let stroke_px = f32::from(
        theme.scaled(
            props
                .stroke
                .map_or_else(|| props.size.default_stroke_px(), IconStroke::px),
        ),
    );
    let color = props.color.unwrap_or(theme.palette.on_surface);
    let plan = state.reconcile(props.state, props.animate_on_mount);

    let inner = if theme.reduced_motion {
        paint_checkmark_frame(
            box_sz,
            stroke_px,
            color,
            plan.morph_target,
            plan.draw_target,
            1.0,
        )
    } else {
        build_checkmark_springs(box_sz, stroke_px, color, props.curve, plan)
    };

    div()
        .id(props.id.clone())
        .relative()
        .w(box_sz)
        .h(box_sz)
        .flex_shrink_0()
        .child(inner)
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polyline_handles_hidden_checked_indeterminate_and_non_finite() {
        assert!(sample_checkmark_polyline(1.0, 0.0).is_none());
        assert!(sample_checkmark_polyline(f32::NAN, 1.0).is_none());
        assert!(sample_checkmark_polyline(1.0, f32::INFINITY).is_none());

        let full_check = sample_checkmark_polyline(1.0, 1.0);
        assert_eq!(full_check.as_ref().map(Vec::len), Some(3));

        let mid_first_leg = sample_checkmark_polyline(1.0, 0.15);
        assert_eq!(mid_first_leg.as_ref().map(Vec::len), Some(2));

        // Indeterminate bar expands symmetrically around x = 0.5.
        let half_indet = sample_checkmark_polyline(0.0, 0.5);
        assert_eq!(half_indet.as_ref().map(Vec::len), Some(2));
        if let Some(pts) = half_indet {
            assert!((f32::midpoint(pts[0].0, pts[1].0) - 0.5).abs() < 0.001);
            assert!((pts[0].1 - 0.5).abs() < 0.001);
        }
    }

    #[test]
    fn motion_state_snaps_morph_when_emerging_from_hidden_and_animates_direct_morph() {
        let st = CheckmarkMotionState::new();

        // Mount directly in Checked with animate_on_mount -> seeds draw from 0.0 and snaps morph.
        let p0 = st.reconcile(CheckmarkState::Checked, true);
        assert_eq!(p0.draw_seed, Some(0.0));
        assert!(p0.morph_snap);
        assert!((p0.morph_target - 1.0).abs() < f32::EPSILON);

        // Direct Checked -> Indeterminate morphs smoothly without snapping.
        let p1 = st.reconcile(CheckmarkState::Indeterminate, true);
        assert_eq!(p1.draw_seed, None);
        assert!(!p1.morph_snap);
        assert!(p1.morph_target.abs() < f32::EPSILON);

        // Indeterminate -> Hidden preserves last_visible_morph = 0.0 so it retracts as a bar.
        let p2 = st.reconcile(CheckmarkState::Hidden, true);
        assert!(p2.morph_target.abs() < f32::EPSILON);
        assert!(!p2.entering);

        // Hidden -> Checked snaps morph to 1.0 before drawing in as a checkmark.
        let p3 = st.reconcile(CheckmarkState::Checked, true);
        assert!(p3.morph_snap);
        assert!((p3.morph_target - 1.0).abs() < f32::EPSILON);
    }
}
