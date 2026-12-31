//! Skra Desktop standalone animated GPU `Checkmark` primitive.
//!
//! Single source of truth for checkmark & indeterminate vector geometry and motion across
//! `Checkbox`, `SkraButton` (`Success`), `Menu`, and inline feedback:
//! - Optically balanced 3-vertex geometry with rounded caps & joins (zero per-frame heap allocs).
//! - Canonical draw-in spring (`k = 440, ζ = 0.90`, ~190 ms with subtle elbow acceleration),
//!   crisp retract spring (`k = 720, ζ = 0.98`, ~115 ms), and smooth `Checked <-> Indeterminate`
//!   vertex morph (`k = 440, ζ = 0.88`, ~190 ms).
//! - Symmetric center-outward reveal/retract when `Indeterminate`.
//! - Instant synchronized snap under `Reduced Motion` or `High Contrast`.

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

/// Entrance & exit motion style for [`checkmark`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckmarkMotion {
    /// Progressive calligraphic path drawing along the polyline (`0% -> 100%`).
    /// Default for `Checkbox` and standalone confirmation reveals.
    #[default]
    DrawPath,
    /// Full glyph is immediately intact and scales cleanly around its optical center
    /// (`0.56 -> 1.00`, smoothstep opacity) — ideal inside cycling status transitions
    /// (e.g. `SkraButton::Success`) where path-drawing competes with vertical slot motion.
    ScalePop,
}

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
    /// `16 px` — default desktop buttons, menus, checkboxes, toasts.
    #[default]
    Md,
    /// `20 px` — prominent inline confirmations.
    Lg,
    /// `28 px` — large empty-state or hero confirmation display.
    Xl,
    /// Custom logical pixel square size (sanitized to finite `4.0..=512.0 px`).
    Custom(f32),
}

impl CheckmarkSize {
    /// Sanitized logical square box size in pixels at 100% UI scale.
    #[must_use]
    pub fn box_px(self) -> f32 {
        match self {
            Self::Sm => 14.0,
            Self::Md => 16.0,
            Self::Lg => 20.0,
            Self::Xl => 28.0,
            Self::Custom(v) => {
                if v.is_finite() {
                    v.clamp(4.0, 512.0)
                } else {
                    Self::Md.box_px()
                }
            }
        }
    }

    /// Default proportional stroke width in logical pixels when no explicit [`IconStroke`] is set.
    #[must_use]
    pub fn default_stroke_px(self) -> f32 {
        match self {
            Self::Sm => 2.0,
            Self::Md => 2.25,
            Self::Lg => 2.5,
            Self::Xl => 3.0,
            Self::Custom(_) => (self.box_px() * 0.135).clamp(1.75, 4.0),
        }
    }
}

/// Canonical draw-in spring shared by [`checkmark`] and `Checkbox` (`k = 440, ζ = 0.90`, ~190 ms).
#[must_use]
pub(crate) fn checkmark_draw_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 440.0,
        damping_ratio: 0.90,
        duration_ms_fallback: 190,
    })
}

/// Crisp tactile scale-in spring for [`CheckmarkMotion::ScalePop`] (`k = 460, ζ = 0.78`,
/// ~175 ms with a subtle ~2% micro-settle).
#[must_use]
pub(crate) fn checkmark_scale_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 460.0,
        damping_ratio: 0.78,
        duration_ms_fallback: 175,
    })
}

/// Crisp retract spring for `Checked / Indeterminate -> Hidden` (`k = 720, ζ = 0.98`, ~115 ms).
#[must_use]
pub(crate) fn checkmark_retract_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 720.0,
        damping_ratio: 0.98,
        duration_ms_fallback: 115,
    })
}

/// Smooth vertex-morph spring for `Checked <-> Indeterminate` (`k = 440, ζ = 0.88`, ~190 ms).
#[must_use]
pub(crate) fn checkmark_morph_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 440.0,
        damping_ratio: 0.88,
        duration_ms_fallback: 190,
    })
}

/// Applies Skra's subtle calligraphic elbow shaping (`30%` smoothstep blend) symmetrically so
/// mid-flight draw/retract reversals stay $C^0$-continuous.
#[must_use]
pub(crate) fn shape_checkmark_draw(raw_t: f32) -> f32 {
    let t = raw_t.clamp(0.0, 1.0);
    let smooth = t * t * (3.0 - 2.0 * t);
    t + (smooth - t) * 0.30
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

/// Allocation-free stack sampler returning `([(x, y); 3], len)` (`len` in `2..=3`).
#[must_use]
fn sample_checkmark_points(morph: f32, draw_t: f32) -> Option<([(f32, f32); 3], usize)> {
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
        return Some(([left, right, (0.0, 0.0)], 2));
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
        let mid = (lerp(p0.0, p1.0, u), lerp(p0.1, p1.1, u));
        Some(([p0, mid, (0.0, 0.0)], 2))
    } else {
        let u = ((target - len1) / len2).clamp(0.0, 1.0);
        let tip = (lerp(p1.0, p2.0, u), lerp(p1.1, p2.1, u));
        Some(([p0, p1, tip], 3))
    }
}

/// Interpolates the 3-vertex glyph between `Indeterminate` (`morph = 0.0`) and `Checked`
/// (`morph = 1.0`), then trims total arc length to `draw_t` in `0.0..=1.0`.
#[must_use]
pub fn sample_checkmark_polyline(morph: f32, draw_t: f32) -> Option<Vec<(f32, f32)>> {
    let (pts, len) = sample_checkmark_points(morph, draw_t)?;
    Some(pts[..len].to_vec())
}

#[must_use]
fn smoothstep(u: f32) -> f32 {
    let x = u.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Resolved per-frame `(draw_t, scale, alpha, stroke_px)` for [`CheckmarkMotion`].
#[must_use]
fn resolve_checkmark_frame(
    motion: CheckmarkMotion,
    raw_t: f32,
    base_stroke_px: f32,
    ext_scale: f32,
) -> Option<(f32, f32, f32, f32)> {
    if !raw_t.is_finite() || !base_stroke_px.is_finite() || !ext_scale.is_finite() {
        return None;
    }
    let ext = ext_scale.clamp(0.5, 1.25);
    match motion {
        CheckmarkMotion::DrawPath => {
            let shaped = shape_checkmark_draw(raw_t);
            if shaped <= 0.015 {
                return None;
            }
            let alpha = (shaped * 3.5).clamp(0.0, 1.0);
            let eff_stroke = base_stroke_px * (0.85 + 0.15 * ext);
            Some((shaped, ext, alpha, eff_stroke))
        }
        CheckmarkMotion::ScalePop => {
            if raw_t <= 0.015 {
                return None;
            }
            let t_scale = raw_t.clamp(0.0, 1.12);
            let pop_scale = 0.56 + 0.44 * t_scale;
            let final_scale = (pop_scale * ext).clamp(0.35, 1.35);
            let alpha = smoothstep(raw_t / 0.45);
            let eff_stroke = base_stroke_px * (0.82 + 0.18 * final_scale.clamp(0.5, 1.15));
            Some((1.0, final_scale, alpha, eff_stroke))
        }
    }
}

/// Paints a single frame of the canonical Skra checkmark/indeterminate glyph at `(morph_t, draw_t)`.
///
/// Zero heap allocations per frame: skips canvas creation when hidden and uses stack-allocated
/// vertices when visible. Exposed for tight composite primitives (like `Checkbox`) that
/// synchronize a background fill and glyph draw on the exact same frame.
#[must_use]
pub fn paint_checkmark_frame(
    box_sz: Pixels,
    stroke_px: f32,
    color: Hsla,
    morph_t: f32,
    draw_t: f32,
) -> AnyElement {
    if !draw_t.is_finite() || !morph_t.is_finite() || !stroke_px.is_finite() {
        return div().w(box_sz).h(box_sz).flex_shrink_0().into_any_element();
    }
    let clamped_draw = draw_t.clamp(0.0, 1.0);
    if clamped_draw <= 0.015 {
        return div().w(box_sz).h(box_sz).flex_shrink_0().into_any_element();
    }
    let alpha = (clamped_draw * 3.5).clamp(0.0, 1.0);
    paint_checkmark_transformed(CheckmarkPaintSpec {
        box_sz,
        stroke_px,
        color,
        morph_t,
        draw_t: clamped_draw,
        scale: 1.0,
        y_offset_px: 0.0,
        alpha,
    })
}

#[derive(Clone, Copy)]
struct CheckmarkPaintSpec {
    box_sz: Pixels,
    stroke_px: f32,
    color: Hsla,
    morph_t: f32,
    draw_t: f32,
    scale: f32,
    y_offset_px: f32,
    alpha: f32,
}

#[must_use]
fn paint_checkmark_transformed(spec: CheckmarkPaintSpec) -> AnyElement {
    let CheckmarkPaintSpec {
        box_sz,
        stroke_px,
        color,
        morph_t,
        draw_t,
        scale,
        y_offset_px,
        alpha,
    } = spec;
    if !draw_t.is_finite()
        || !morph_t.is_finite()
        || !stroke_px.is_finite()
        || !scale.is_finite()
        || !y_offset_px.is_finite()
        || !alpha.is_finite()
        || alpha <= 0.004
    {
        return div().w(box_sz).h(box_sz).flex_shrink_0().into_any_element();
    }
    let paint_color = scale_alpha(color, alpha.clamp(0.0, 1.0));
    let y_off = y_offset_px.clamp(-64.0, 64.0);

    canvas(
        |_, _, _| (),
        move |bounds, (), window, _cx| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            if !w.is_finite() || !h.is_finite() || w <= 2.0 || h <= 2.0 {
                return;
            }
            let Some((pts, len)) = sample_checkmark_points(morph_t, draw_t) else {
                return;
            };
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y) + y_off;
            let mut pb = rounded_stroke(stroke_px);
            for (idx, &(nx, ny)) in pts[..len].iter().enumerate() {
                let sx = 0.5 + (nx - 0.5) * scale;
                let sy = 0.5 + (ny - 0.5) * scale;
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
    .w(box_sz)
    .h(box_sz)
    .flex_shrink_0()
    .into_any_element()
}

/// Shared value-type transition state machine for `Checkmark` and `Checkbox`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CheckmarkTransitionState {
    prev_state: Option<CheckmarkState>,
    last_visible_morph: f32,
    snap_morph: bool,
    last_draw: f32,
    has_laid_out: bool,
}

impl Default for CheckmarkTransitionState {
    fn default() -> Self {
        Self {
            prev_state: None,
            last_visible_morph: 1.0,
            snap_morph: false,
            last_draw: 0.0,
            has_laid_out: false,
        }
    }
}

/// Resolved spring targets for one render pass of a checkmark or checkbox glyph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CheckmarkTransitionPlan {
    pub draw_target: f32,
    pub draw_seed: Option<f32>,
    pub morph_target: f32,
    pub morph_snap: bool,
    pub entering: bool,
}

impl CheckmarkTransitionState {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn record_draw_frame(&mut self, raw_draw: f32) {
        self.has_laid_out = true;
        self.last_draw = raw_draw.clamp(0.0, 1.0);
    }

    pub(crate) fn reconcile(
        &mut self,
        state: CheckmarkState,
        animate_on_mount: bool,
    ) -> CheckmarkTransitionPlan {
        let prev = self.prev_state;
        let changed = prev != Some(state);

        if let Some(m) = state.morph_value() {
            self.last_visible_morph = m;
        }
        if changed {
            self.snap_morph = match (prev, state) {
                (None, _) => true,
                // Only snap morph on `Hidden -> Visible` if the retract actually reached invisible;
                // reversing mid-retract smoothly morphs so there is never a 0-ms jump.
                (Some(CheckmarkState::Hidden), _) => self.last_draw <= 0.015,
                (Some(CheckmarkState::Checked), CheckmarkState::Indeterminate)
                | (Some(CheckmarkState::Indeterminate), CheckmarkState::Checked) => false,
                _ => self.snap_morph,
            };
            self.prev_state = Some(state);
        }

        let entering = state.is_visible();
        // Keep emitting `.from(0.0)` until the first `request_layout` actually executes so
        // discarded pre-layout `Render::render` passes never swallow `animate_on_mount`.
        let draw_seed = if animate_on_mount && entering && !self.has_laid_out {
            Some(0.0)
        } else {
            None
        };

        CheckmarkTransitionPlan {
            draw_target: if entering { 1.0 } else { 0.0 },
            draw_seed,
            morph_target: self.last_visible_morph,
            morph_snap: self.snap_morph,
            entering,
        }
    }
}

/// Persistent per-instance transition memory for [`checkmark`].
///
/// Ensures `Indeterminate -> Hidden` retracts as a bar without morphing into a checkmark, and
/// `Hidden -> Indeterminate` (once fully retracted) snaps the shape cleanly before drawing.
#[derive(Clone, Debug, Default)]
pub struct CheckmarkMotionState {
    inner: Rc<RefCell<CheckmarkTransitionState>>,
}

impl CheckmarkMotionState {
    /// Creates a fresh [`CheckmarkMotionState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets transition memory so the next visible render behaves like a fresh mount.
    pub fn reset(&self) {
        self.inner.borrow_mut().reset();
    }

    fn reconcile(&self, state: CheckmarkState, animate_on_mount: bool) -> CheckmarkTransitionPlan {
        self.inner.borrow_mut().reconcile(state, animate_on_mount)
    }

    fn record_draw_frame(&self, raw_draw: f32) {
        self.inner.borrow_mut().record_draw_frame(raw_draw);
    }
}

/// Configuration for [`checkmark`].
#[derive(Clone, Debug, PartialEq)]
pub struct CheckmarkProps {
    /// Stable GPUI element ID scoping this checkmark's internal springs.
    pub id: ElementId,
    /// Current state (`Hidden`, `Checked`, or `Indeterminate`).
    pub state: CheckmarkState,
    /// Entrance & exit motion style (`DrawPath` default, `ScalePop` for intact scale-in).
    pub motion: CheckmarkMotion,
    /// Optical size tier (default [`CheckmarkSize::Md`] = `16 px`).
    pub size: CheckmarkSize,
    /// Optional explicit stroke weight (defaults to size-proportional width).
    pub stroke: Option<IconStroke>,
    /// Optional explicit stroke color (defaults to `theme.palette.on_surface`).
    pub color: Option<Hsla>,
    /// When `true` and initially mounted in `Checked`/`Indeterminate`, animates in from `0 -> 1`
    /// immediately (use for dynamic confirmations like `ButtonStatus::Success`; leave `false`
    /// for already-selected menu items or initial checkbox states).
    pub animate_on_mount: bool,
    /// Internal external scale multiplier (`0.5..=1.25`) for parent slot-roll exit contraction.
    pub(crate) scale: f32,
    /// Internal subpixel vertical offset (in scaled pixels) for GPU-smooth slot rolls.
    pub(crate) y_offset_px: f32,
}

impl CheckmarkProps {
    /// Creates a [`CheckmarkProps`] with sensible defaults (`DrawPath`, `Md`, `animate_on_mount: false`).
    #[must_use]
    pub fn new(id: impl Into<ElementId>, state: CheckmarkState) -> Self {
        Self {
            id: id.into(),
            state,
            motion: CheckmarkMotion::DrawPath,
            size: CheckmarkSize::Md,
            stroke: None,
            color: None,
            animate_on_mount: false,
            scale: 1.0,
            y_offset_px: 0.0,
        }
    }

    /// Selects the entrance & exit motion style (`DrawPath` or `ScalePop`).
    #[must_use]
    pub const fn motion(mut self, motion: CheckmarkMotion) -> Self {
        self.motion = motion;
        self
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

    /// Animates from `0 -> 1` on initial mount when mounted directly in a visible state.
    #[must_use]
    pub const fn animate_on_mount(mut self, animate: bool) -> Self {
        self.animate_on_mount = animate;
        self
    }

    /// Sets an external optical scale multiplier (`0.5..=1.25`) for slot-roll choreography.
    #[must_use]
    pub(crate) fn scale(mut self, scale: f32) -> Self {
        self.scale = if scale.is_finite() {
            scale.clamp(0.5, 1.25)
        } else {
            1.0
        };
        self
    }

    /// Sets an internal subpixel vertical offset (scaled pixels) for GPU-smooth slot rolls.
    #[must_use]
    pub(crate) fn y_offset_px(mut self, y_offset_px: f32) -> Self {
        self.y_offset_px = if y_offset_px.is_finite() {
            y_offset_px.clamp(-64.0, 64.0)
        } else {
            0.0
        };
        self
    }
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
    let motion = props.motion;
    let ext_scale = props.scale;
    let y_off = props.y_offset_px;
    let plan = state.reconcile(props.state, props.animate_on_mount);

    let snap = theme.reduced_motion || theme.is_high_contrast;
    let draw_playback = if snap {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let morph_playback = if snap || plan.morph_snap {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };

    let draw_cfg = if plan.entering {
        match motion {
            CheckmarkMotion::DrawPath => checkmark_draw_spring(),
            CheckmarkMotion::ScalePop => checkmark_scale_spring(),
        }
    } else {
        checkmark_retract_spring()
    };
    let mut draw_anim = SpringAnimation::new(draw_cfg)
        .to(plan.draw_target)
        .with_epsilon(0.004)
        .playback(draw_playback);
    if !snap && let Some(seed) = plan.draw_seed {
        draw_anim = draw_anim.from(seed);
    }
    let morph_anim = SpringAnimation::new(checkmark_morph_spring())
        .to(plan.morph_target)
        .with_epsilon(0.004)
        .playback(morph_playback);
    let st_draw = state.clone();

    div()
        .id(props.id.clone())
        .relative()
        .w(box_sz)
        .h(box_sz)
        .flex_shrink_0()
        .child(div().w(box_sz).h(box_sz).flex_shrink_0().with_spring(
            SharedString::new_static("chk-draw"),
            draw_anim,
            move |el, raw_t: f32| {
                st_draw.record_draw_frame(raw_t);
                el.child(div().w(box_sz).h(box_sz).with_spring(
                    SharedString::new_static("chk-morph"),
                    morph_anim.clone(),
                    move |m_el, morph_t: f32| {
                        let Some((draw_t, scale, alpha, eff_stroke)) =
                            resolve_checkmark_frame(motion, raw_t, stroke_px, ext_scale)
                        else {
                            return m_el.child(div().w(box_sz).h(box_sz).flex_shrink_0());
                        };
                        m_el.child(paint_checkmark_transformed(CheckmarkPaintSpec {
                            box_sz,
                            stroke_px: eff_stroke,
                            color,
                            morph_t,
                            draw_t,
                            scale,
                            y_offset_px: y_off,
                            alpha,
                        }))
                    },
                ))
            },
        ))
        .test_support()
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_size_and_stroke_sanitize_non_finite_and_negative_inputs() {
        assert!((CheckmarkSize::Custom(f32::NAN).box_px() - 16.0).abs() < f32::EPSILON);
        assert!((CheckmarkSize::Custom(f32::INFINITY).box_px() - 16.0).abs() < f32::EPSILON);
        assert!((CheckmarkSize::Custom(-12.0).box_px() - 4.0).abs() < f32::EPSILON);
        assert!(
            CheckmarkSize::Custom(f32::NAN)
                .default_stroke_px()
                .is_finite()
        );
        assert!(CheckmarkSize::Custom(0.0).default_stroke_px() >= 1.75);
    }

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
    fn transition_state_survives_double_render_and_avoids_mid_retract_morph_snap() {
        let mut st = CheckmarkTransitionState::default();

        // Double render before first request_layout preserves draw_seed = Some(0.0).
        let p0 = st.reconcile(CheckmarkState::Checked, true);
        let p0_repeat = st.reconcile(CheckmarkState::Checked, true);
        assert_eq!(p0.draw_seed, Some(0.0));
        assert_eq!(p0_repeat.draw_seed, Some(0.0));
        st.record_draw_frame(1.0);
        assert_eq!(st.reconcile(CheckmarkState::Checked, true).draw_seed, None);

        // Direct Checked -> Indeterminate morphs smoothly.
        let p1 = st.reconcile(CheckmarkState::Indeterminate, true);
        assert!(!p1.morph_snap);
        assert!(p1.morph_target.abs() < f32::EPSILON);

        // Reversing mid-retract (last_draw = 0.65) keeps smooth morph instead of 0-ms jump.
        let _ = st.reconcile(CheckmarkState::Hidden, true);
        st.record_draw_frame(0.65);
        let p_mid = st.reconcile(CheckmarkState::Checked, true);
        assert!(!p_mid.morph_snap);

        // Once fully retracted (last_draw = 0.0), Hidden -> Indeterminate snaps cleanly.
        let _ = st.reconcile(CheckmarkState::Hidden, true);
        st.record_draw_frame(0.0);
        let p_full = st.reconcile(CheckmarkState::Indeterminate, true);
        assert!(p_full.morph_snap);
        assert!(p_full.morph_target.abs() < f32::EPSILON);
    }

    #[test]
    fn scale_pop_keeps_full_path_intact_and_scales_cleanly_around_center() {
        assert!(resolve_checkmark_frame(CheckmarkMotion::ScalePop, 0.0, 2.25, 1.0).is_none());
        assert!(resolve_checkmark_frame(CheckmarkMotion::ScalePop, f32::NAN, 2.25, 1.0).is_none());

        // Mid-pop: full path is intact (`draw_t == 1.0`), scale starts compact and grows smoothly.
        let early = resolve_checkmark_frame(CheckmarkMotion::ScalePop, 0.25, 2.25, 1.0);
        assert!(early.is_some());
        let Some((draw_early, scale_early, alpha_early, stroke_early)) = early else {
            return;
        };
        assert!((draw_early - 1.0).abs() < f32::EPSILON);
        assert!((0.60..0.75).contains(&scale_early));
        assert!((0.40..0.75).contains(&alpha_early));
        assert!(stroke_early < 2.25);

        // Rest (`raw_t = 1.0`): full size, full alpha, exact base stroke.
        let rest = resolve_checkmark_frame(CheckmarkMotion::ScalePop, 1.0, 2.25, 1.0);
        assert!(rest.is_some());
        let Some((draw_rest, scale_rest, alpha_rest, stroke_rest)) = rest else {
            return;
        };
        assert!((draw_rest - 1.0).abs() < f32::EPSILON);
        assert!((scale_rest - 1.0).abs() < f32::EPSILON);
        assert!((alpha_rest - 1.0).abs() < f32::EPSILON);
        assert!((stroke_rest - 2.25).abs() < 0.001);
    }
}
