//! Skra Desktop `Slider` primitive with NaN/Inf/step-safe [`SliderRange`], 1:1 pointer drag,
//! spring track-click jump, elongated squircle thumb matching `Switch` DNA, optional step ticks,
//! live `tabular_nums()` readout, and full keyboard navigation.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnimationExt as _, App, Bounds, DispatchPhase, ElementId, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, Pixels, SharedString, SpringAnimation, StatefulInteractiveElement as _,
    Styled as _, Window, canvas, div, hsla, px,
};

use crate::theme::motion::spatial_control;
use crate::theme::squircle::{ShadowElevation, SquircleStyle, scale_alpha, squircle_box};
use crate::theme::{SkraTheme, tabular_nums};
use crate::ui::focus_ring_overlay;

/// Validated, panic-free slider range (`min <= max`, finite bounds, optional positive step).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderRange {
    min: f32,
    max: f32,
    step: Option<f32>,
}

impl SliderRange {
    /// Constructs a sanitized [`SliderRange`]. Non-finite bounds fall back to `0.0..=1.0`,
    /// reversed bounds are swapped, and non-positive / non-finite steps become continuous (`None`).
    #[must_use]
    pub fn new(min: f32, max: f32, step: Option<f32>) -> Self {
        let (lo, hi) = if min.is_finite() && max.is_finite() {
            let ordered = if min <= max { (min, max) } else { (max, min) };
            if (ordered.1 - ordered.0).is_finite() {
                ordered
            } else {
                (0.0, 1.0)
            }
        } else {
            (0.0, 1.0)
        };
        let clean_step = step.filter(|s| s.is_finite() && *s > f32::EPSILON);
        Self {
            min: canonical_zero(lo),
            max: canonical_zero(hi),
            step: clean_step,
        }
    }

    /// Lower bound.
    #[must_use]
    pub const fn min(self) -> f32 {
        self.min
    }

    /// Upper bound.
    #[must_use]
    pub const fn max(self) -> f32 {
        self.max
    }

    /// Optional step increment.
    #[must_use]
    pub const fn step(self) -> Option<f32> {
        self.step
    }

    /// Clamps and snaps `value` safely into `[min, max]`, mapping non-finite inputs to `min`.
    #[must_use]
    pub fn clamp_and_snap(self, value: f32) -> f32 {
        if !value.is_finite() {
            return self.min;
        }
        let clamped = value.max(self.min).min(self.max);
        let snapped = if let Some(s) = self.step {
            let k = (clamped - self.min) / s;
            if k.is_finite() {
                (self.min + k.round() * s).max(self.min).min(self.max)
            } else {
                clamped
            }
        } else {
            clamped
        };
        canonical_zero(snapped)
    }

    /// Normalizes `value` to `0.0..=1.0` (returns `0.0` cleanly on zero-span ranges).
    #[must_use]
    pub fn normalize(self, value: f32) -> f32 {
        let span = self.max - self.min;
        if !span.is_finite() || span <= f32::EPSILON {
            return 0.0;
        }
        let v = self.clamp_and_snap(value);
        ((v - self.min) / span).clamp(0.0, 1.0)
    }

    /// Maps a normalized ratio in `0.0..=1.0` back to a snapped domain value.
    #[must_use]
    pub fn from_ratio(self, ratio: f32) -> f32 {
        if !ratio.is_finite() {
            return self.min;
        }
        let r = ratio.clamp(0.0, 1.0);
        self.clamp_and_snap(self.min + (self.max - self.min) * r)
    }

    /// Steps `value` by `steps` (positive or negative) using `step` or `1%` of span.
    #[must_use]
    pub fn step_by(self, value: f32, steps: i32) -> f32 {
        let delta_unit = self.step.unwrap_or((self.max - self.min) * 0.01);
        let steps_f = f32::from(i16::try_from(steps.clamp(-1000, 1000)).unwrap_or(0));
        self.clamp_and_snap(self.clamp_and_snap(value) + delta_unit * steps_f)
    }

    /// Computes normalized tick positions (`0.0..=1.0`) at exact step multiples when `step`
    /// produces `2..=21` stops inside `[min, max]`.
    #[must_use]
    pub fn tick_ratios(self) -> Vec<f32> {
        let Some(s) = self.step else {
            return Vec::new();
        };
        let span = self.max - self.min;
        if !span.is_finite() || span <= f32::EPSILON {
            return Vec::new();
        }
        let approx_steps = span / s;
        if !approx_steps.is_finite() || !(1.0..=20.0).contains(&approx_steps) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut idx = 0_u16;
        let eps = s * 1e-4;
        while idx <= 20 {
            let offset = f32::from(idx) * s;
            if offset > span + eps {
                break;
            }
            out.push((offset / span).clamp(0.0, 1.0));
            idx = idx.saturating_add(1);
        }
        out
    }
}

#[must_use]
fn canonical_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SliderDragPhase {
    #[default]
    Idle,
    /// Track click in progress (keeps spring animation active until pointer moves `>= 3 px`).
    Pressed,
    /// Active continuous drag (1:1 zero-lag tracking across the whole window).
    Dragging,
}

/// Interactive drag/hover/bounds state for a [`slider`] instance.
#[derive(Clone, Debug, Default)]
pub struct SliderUiState {
    hovered: Rc<Cell<bool>>,
    phase: Rc<Cell<SliderDragPhase>>,
    down_x: Rc<Cell<Pixels>>,
    track_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl SliderUiState {
    /// Creates fresh [`SliderUiState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    fn ratio_for_x(&self, pointer_x: Pixels, thumb_half_w: f32) -> Option<f32> {
        let b = self.track_bounds.get();
        let total_w = f32::from(b.size.width);
        let usable = total_w - thumb_half_w * 2.0;
        if !total_w.is_finite() || !usable.is_finite() || usable <= 0.5 {
            return None;
        }
        let start = f32::from(b.origin.x) + thumb_half_w;
        let x = f32::from(pointer_x);
        if !x.is_finite() || !start.is_finite() {
            return None;
        }
        Some(((x - start) / usable).clamp(0.0, 1.0))
    }
}

/// Configuration for [`slider`].
pub struct SliderProps {
    /// Stable GPUI ID prefix.
    pub id: &'static str,
    /// Optional label shown above-left.
    pub label: Option<SharedString>,
    /// Optional formatted value readout shown above-right (`tabular_nums()`).
    pub value_label: Option<SharedString>,
    /// Sanitized slider bounds and step.
    pub range: SliderRange,
    /// Current value.
    pub value: f32,
    /// Whether step tick marks are rendered inside the track.
    pub show_ticks: bool,
    /// Whether interaction is disabled.
    pub disabled: bool,
    /// Optional keyboard [`FocusHandle`].
    pub focus_handle: Option<FocusHandle>,
}

fn build_slider_track_bar(
    theme: &SkraTheme,
    props: &SliderProps,
    ratio: f32,
    bounds_w: f32,
    usable_w: f32,
    half_thumb_f: f32,
    dim: f32,
) -> gpui_kit::Div {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
    let dark = theme.is_dark;
    let inactive_bg = if hc {
        p.surface_container_highest
    } else if dark {
        hsla(0.0, 0.0, 1.0, 0.12 * dim)
    } else {
        hsla(0.0, 0.0, 0.0, 0.11 * dim)
    };
    let mut track_style = SquircleStyle::filled(theme.scaled(3.0), inactive_bg);
    if hc {
        track_style = track_style.with_border(p.outline, px(1.0));
    }
    let active_bg = if hc {
        scale_alpha(p.primary, dim)
    } else if dark {
        scale_alpha(p.primary, 0.78 * dim)
    } else {
        scale_alpha(p.primary, dim)
    };
    let fill_w = px(usable_w * ratio + half_thumb_f);
    let active_bar = squircle_box(SquircleStyle::filled(theme.scaled(3.0), active_bg))
        .absolute()
        .top_0()
        .left_0()
        .h_full()
        .w(if bounds_w > 1.0 { fill_w } else { px(0.0) });

    let mut bar = squircle_box(track_style)
        .w_full()
        .h(theme.scaled(6.0))
        .child(active_bar);
    if props.show_ticks && bounds_w > 24.0 {
        let thumb_cx = usable_w * ratio + half_thumb_f;
        for tick_r in props.range.tick_ratios() {
            let tick_x = usable_w * tick_r + half_thumb_f;
            if (tick_x - thumb_cx).abs() < 12.0 {
                continue;
            }
            let tick_color = match (dark, tick_r <= ratio) {
                (true, true) => hsla(0.0, 0.0, 0.0, 0.35),
                (true, false) => hsla(0.0, 0.0, 1.0, 0.24),
                (false, true) => hsla(0.0, 0.0, 1.0, 0.45),
                (false, false) => hsla(0.0, 0.0, 0.0, 0.22),
            };
            bar = bar.child(
                div()
                    .absolute()
                    .top_0()
                    .left(px((tick_x - 1.0).max(0.0)))
                    .w(px(2.0))
                    .h_full()
                    .rounded_sm()
                    .bg(tick_color),
            );
        }
    }
    bar
}

#[derive(Clone, Copy)]
struct ThumbMetrics {
    hovered: bool,
    dragging: bool,
    bounds_w: f32,
    target_left: Pixels,
    dim: f32,
}

fn thumb_dimensions_px(theme: &SkraTheme, hovered: bool, dragging: bool) -> (f32, f32) {
    if theme.reduced_motion {
        return (22.0, 16.0);
    }
    let width_px = if dragging {
        26.0
    } else if hovered {
        24.0
    } else {
        22.0
    };
    let height_px = if hovered && !dragging { 17.0 } else { 16.0 };
    (width_px, height_px)
}

fn build_slider_thumb(
    theme: &SkraTheme,
    props: &SliderProps,
    m: ThumbMetrics,
    window: &Window,
) -> gpui_kit::AnyElement {
    let p = theme.palette;
    let (width_px, height_px) = thumb_dimensions_px(theme, m.hovered, m.dragging);
    let thumb_w = theme.scaled(width_px);
    let thumb_h = theme.scaled(height_px);

    let thumb_style = if theme.is_high_contrast {
        SquircleStyle::filled(theme.scaled(7.2), p.surface).with_border(p.primary, px(2.0))
    } else if theme.is_dark {
        SquircleStyle::filled(theme.scaled(7.2), hsla(0.0, 0.0, 1.0, m.dim))
            .with_border(hsla(0.0, 0.0, 0.04, 0.28 * m.dim), px(1.0))
            .with_elevation_shadow(ShadowElevation::Micro, hsla(0.0, 0.0, 0.0, 0.45 * m.dim))
    } else {
        SquircleStyle::filled(theme.scaled(7.2), scale_alpha(p.surface_bright, m.dim))
            .with_border(hsla(0.0, 0.0, 0.0, 0.12 * m.dim), px(1.0))
            .with_elevation_shadow(ShadowElevation::Micro, hsla(0.0, 0.0, 0.0, 0.16 * m.dim))
    };

    let show_focus = !props.disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| fh.is_focused(window) && window.last_input_was_keyboard());
    let mut el = squircle_box(thumb_style)
        .id(SharedString::from(format!("{}-thumb", props.id)))
        .absolute()
        .top(px(
            (f32::from(theme.scaled(28.0)) - f32::from(thumb_h)) * 0.5
        ))
        .w(thumb_w)
        .h(thumb_h);
    if show_focus {
        el = el.child(focus_ring_overlay(theme, 7.2, false));
    }
    if m.dragging || m.bounds_w <= 1.0 {
        el.left(m.target_left).into_any_element()
    } else {
        el.with_spring(
            SharedString::from(format!("{}-thumb-x", props.id)),
            SpringAnimation::new(spatial_control())
                .to(m.target_left)
                .with_epsilon(0.15),
            gpui_kit::Styled::left,
        )
        .into_any_element()
    }
}

/// Renders an interactive Skra `Slider` with 1:1 pointer drag, spring click-jump, elongated
/// squircle thumb, optional step ticks, and keyboard navigation (`Left`/`Right`/`Shift`/`Home`/`End`).
pub fn slider(
    theme: &SkraTheme,
    props: SliderProps,
    ui_state: &SliderUiState,
    window: &Window,
    on_change: impl Fn(f32, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let p = theme.palette;
    if props.disabled {
        ui_state.hovered.set(false);
        ui_state.phase.set(SliderDragPhase::Idle);
    }
    let hovered = !props.disabled && ui_state.hovered.get();
    let dragging = !props.disabled && ui_state.phase.get() == SliderDragPhase::Dragging;
    let dim = if props.disabled {
        if theme.is_high_contrast { 0.55 } else { 0.42 }
    } else {
        1.0
    };

    let ratio = props.range.normalize(props.value);
    let (thumb_w_px, _) = thumb_dimensions_px(theme, hovered, dragging);
    let half_thumb_f = f32::from(theme.scaled(thumb_w_px * 0.5));
    let bounds_w = f32::from(ui_state.track_bounds.get().size.width);
    let usable_w = (bounds_w - half_thumb_f * 2.0).max(0.0);
    let target_left = px(usable_w * ratio);

    let track_bar =
        build_slider_track_bar(theme, &props, ratio, bounds_w, usable_w, half_thumb_f, dim);
    let thumb_el = build_slider_thumb(
        theme,
        &props,
        ThumbMetrics {
            hovered,
            dragging,
            bounds_w,
            target_left,
            dim,
        },
        window,
    );

    let bounds_sink = Rc::clone(&ui_state.track_bounds);
    let on_change: SliderChangeFn = Rc::new(on_change);
    let mut track_hit = div()
        .id(ElementId::from(SharedString::from(props.id)))
        .relative()
        .w_full()
        .h(theme.scaled(28.0))
        .flex()
        .items_center()
        .child(track_bar)
        .child(thumb_el)
        .on_prepaint(move |b, window, _cx| {
            if bounds_sink.get() != b {
                bounds_sink.set(b);
                window.on_next_frame(|w, _cx| w.refresh());
            }
        });

    if !props.disabled {
        track_hit = track_hit.child(build_window_drag_tracker(
            ui_state,
            props.range,
            half_thumb_f,
            &on_change,
        ));
        track_hit = attach_slider_pointer(
            track_hit,
            ui_state,
            props.range,
            half_thumb_f,
            props.focus_handle.clone(),
            &on_change,
        );
    }
    if let Some(fh) = props.focus_handle {
        track_hit = attach_slider_keyboard(
            track_hit,
            fh,
            props.range,
            props.value,
            props.disabled,
            &on_change,
        );
    }

    let mut container = v_flex().w_full().gap(theme.scaled(6.0));
    if props.label.is_some() || props.value_label.is_some() {
        container = container.child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(theme.scaled(14.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(scale_alpha(p.on_surface, dim))
                        .children(props.label),
                )
                .child(
                    div()
                        .font_features(tabular_nums())
                        .text_size(theme.scaled(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(scale_alpha(p.on_surface_variant, dim))
                        .children(props.value_label),
                ),
        );
    }
    container.child(track_hit.test_support())
}

fn attach_slider_keyboard(
    mut track_hit: gpui_kit::Stateful<gpui_kit::Div>,
    fh: FocusHandle,
    range: SliderRange,
    current_v: f32,
    disabled: bool,
    on_change: &SliderChangeFn,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    track_hit = track_hit.track_focus(&fh.tab_stop(!disabled));
    if !disabled {
        let cb = Rc::clone(on_change);
        track_hit = track_hit.on_key_down(move |ev: &KeyDownEvent, window, cx| {
            let mult = if ev.keystroke.modifiers.shift { 10 } else { 1 };
            let next = match ev.keystroke.key.as_str() {
                "left" | "down" => Some(range.step_by(current_v, -mult)),
                "right" | "up" => Some(range.step_by(current_v, mult)),
                "home" => Some(range.min()),
                "end" => Some(range.max()),
                _ => None,
            };
            if let Some(v) = next {
                cx.stop_propagation();
                window.prevent_default();
                cb(v, window, cx);
            }
        });
    }
    track_hit
}

type SliderChangeFn = Rc<dyn Fn(f32, &mut Window, &mut App)>;

/// Registers window-scoped pointer move/up listeners while a slider drag is active so
/// dragging outside the `28 px` track hitbox or past `0%` / `100%` never freezes.
fn build_window_drag_tracker(
    ui_state: &SliderUiState,
    range: SliderRange,
    half_thumb_f: f32,
    on_change: &SliderChangeFn,
) -> impl IntoElement {
    let phase_p = Rc::clone(&ui_state.phase);
    let down_x_p = Rc::clone(&ui_state.down_x);
    let st_p = ui_state.clone();
    let cb_p = Rc::clone(on_change);

    canvas(
        |_, _, _| (),
        move |_bounds, (), window, _cx| {
            if phase_p.get() == SliderDragPhase::Idle {
                return;
            }
            let phase_m = Rc::clone(&phase_p);
            let down_x_m = Rc::clone(&down_x_p);
            let st_m = st_p.clone();
            let cb_m = Rc::clone(&cb_p);
            window.on_mouse_event(move |ev: &MouseMoveEvent, dispatch, window, cx| {
                if dispatch != DispatchPhase::Bubble {
                    return;
                }
                let cur = phase_m.get();
                if cur == SliderDragPhase::Idle {
                    return;
                }
                if !ev.dragging() {
                    phase_m.set(SliderDragPhase::Idle);
                    window.refresh();
                    return;
                }
                if cur == SliderDragPhase::Pressed {
                    let dx = (f32::from(ev.position.x) - f32::from(down_x_m.get())).abs();
                    if dx >= 3.0 {
                        phase_m.set(SliderDragPhase::Dragging);
                    }
                }
                if phase_m.get() == SliderDragPhase::Dragging
                    && let Some(r) = st_m.ratio_for_x(ev.position.x, half_thumb_f)
                {
                    cb_m(range.from_ratio(r), window, cx);
                }
            });

            let phase_u = Rc::clone(&phase_p);
            window.on_mouse_event(move |ev: &MouseUpEvent, dispatch, window, _cx| {
                if dispatch == DispatchPhase::Bubble
                    && ev.button == MouseButton::Left
                    && phase_u.replace(SliderDragPhase::Idle) != SliderDragPhase::Idle
                {
                    window.refresh();
                }
            });
        },
    )
    .absolute()
    .inset_0()
    .size_0()
}

fn attach_slider_pointer(
    el: gpui_kit::Stateful<gpui_kit::Div>,
    ui_state: &SliderUiState,
    range: SliderRange,
    half_thumb_f: f32,
    focus_handle: Option<FocusHandle>,
    on_change: &SliderChangeFn,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let hov = Rc::clone(&ui_state.hovered);
    let phase_d = Rc::clone(&ui_state.phase);
    let down_x_d = Rc::clone(&ui_state.down_x);
    let st_d = ui_state.clone();
    let cb_d = Rc::clone(on_change);

    el.on_hover(move |is_hov, window, _cx| {
        hov.set(*is_hov);
        window.refresh();
    })
    .on_mouse_down(MouseButton::Left, move |ev, window, cx| {
        if let Some(fh) = &focus_handle {
            fh.focus(window, cx);
        }
        phase_d.set(SliderDragPhase::Pressed);
        down_x_d.set(ev.position.x);
        if let Some(r) = st_d.ratio_for_x(ev.position.x, half_thumb_f) {
            cb_d(range.from_ratio(r), window, cx);
        }
        window.refresh();
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_range_sanitizes_nan_inf_reversed_zero_span_and_steps() {
        let r = SliderRange::new(100.0, 0.0, Some(25.0));
        assert_eq!(r.min(), 0.0);
        assert_eq!(r.max(), 100.0);
        assert_eq!(r.clamp_and_snap(f32::NAN), 0.0);
        assert_eq!(r.clamp_and_snap(f32::INFINITY), 0.0);
        assert_eq!(r.clamp_and_snap(37.0), 25.0);
        assert_eq!(r.clamp_and_snap(38.0), 50.0);
        assert_eq!(r.clamp_and_snap(999.0), 100.0);
        assert_eq!(r.tick_ratios().len(), 5);

        let degenerate = SliderRange::new(5.0, 5.0, Some(0.0));
        assert_eq!(degenerate.normalize(5.0), 0.0);
        assert_eq!(degenerate.step(), None);

        let non_finite = SliderRange::new(f32::NAN, 10.0, Some(-1.0));
        assert_eq!(non_finite.min(), 0.0);
        assert_eq!(non_finite.max(), 1.0);
        assert_eq!(non_finite.clamp_and_snap(-0.0).to_bits(), 0.0_f32.to_bits());

        // Overflowing span (`-f32::MAX..=f32::MAX`) falls back safely to `0.0..=1.0`.
        let huge = SliderRange::new(-f32::MAX, f32::MAX, None);
        assert_eq!(huge.min(), 0.0);
        assert_eq!(huge.max(), 1.0);

        // Non-dividing step (`0..=100` step `30`) places ticks at exact multiples `0, 30, 60, 90`.
        let non_div = SliderRange::new(0.0, 100.0, Some(30.0));
        let ticks = non_div.tick_ratios();
        assert_eq!(ticks.len(), 4);
        assert!((ticks[1] - 0.3).abs() < 1e-4);
        assert!((ticks[2] - 0.6).abs() < 1e-4);
        assert!((ticks[3] - 0.9).abs() < 1e-4);
    }
}
