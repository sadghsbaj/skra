//! Skra Desktop `Checkbox` primitive with thick `3.3 px` rounded GPU vector strokes and full
//! 6-pair state-transition animations (`Unchecked <-> Checked <-> Indeterminate`).
//!
//! Both `Checked` and `Indeterminate` share the same 3-vertex polyline `(A, B, C)` inside the
//! `20 × 20 px` (`r = 6.2 px`) squircle box so morphing between `Checked` and `Indeterminate`
//! keeps the fill continuously solid while smoothly interpolating vertices via
//! `motion::spatial_control()`.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    AnimationExt as _, App, ClickEvent, ElementId, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, SharedString,
    SpringAnimation, SpringPlayback, StatefulInteractiveElement as _, Styled as _, Window, canvas,
    div, hsla, point, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{effects_transition, spatial_control, spatial_exit};
use crate::theme::squircle::{SquircleStyle, lerp_rgba, scale_alpha, squircle_canvas};
use crate::ui::{focus_ring_overlay, inverted_surface_fill, is_focus_visible, rounded_stroke};

/// Tri-state value for [`checkbox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckboxState {
    /// Empty recessed squircle track.
    #[default]
    Unchecked,
    /// Filled `primary` squircle with thick `3.3 px` checkmark.
    Checked,
    /// Filled `primary` squircle with thick `3.3 px` centered horizontal bar.
    Indeterminate,
}

impl CheckboxState {
    /// Whether the checkbox fill is active (`Checked` or `Indeterminate`).
    #[must_use]
    pub const fn is_filled(self) -> bool {
        matches!(self, Self::Checked | Self::Indeterminate)
    }

    /// Standard next state on click/Space (`Indeterminate` promotes to `Checked`).
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Unchecked | Self::Indeterminate => Self::Checked,
            Self::Checked => Self::Unchecked,
        }
    }
}

/// Interactive hover, press & transition state for a [`checkbox`] instance.
#[derive(Clone, Debug)]
pub struct CheckboxUiState {
    hovered: Rc<Cell<bool>>,
    pressed: Rc<Cell<bool>>,
    last_filled_morph: Rc<Cell<f32>>,
    prev_state: Rc<Cell<Option<CheckboxState>>>,
    snap_morph: Rc<Cell<bool>>,
}

impl Default for CheckboxUiState {
    fn default() -> Self {
        Self {
            hovered: Rc::new(Cell::new(false)),
            pressed: Rc::new(Cell::new(false)),
            last_filled_morph: Rc::new(Cell::new(1.0)),
            prev_state: Rc::new(Cell::new(None)),
            snap_morph: Rc::new(Cell::new(false)),
        }
    }
}

impl CheckboxUiState {
    /// Creates a new [`CheckboxUiState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// Normalized 3-vertex glyph geometry inside a `20 × 20` box:
/// - `Checked` (`morph = 1.0`): `(5.2, 10.5) -> (8.7, 13.9) -> (14.9, 6.9)`
/// - `Indeterminate` (`morph = 0.0`): `(5.2, 10.0) -> (10.0, 10.0) -> (14.8, 10.0)`
const CHECK_PTS: [(f32, f32); 3] = [
    (5.2 / 20.0, 10.5 / 20.0),
    (8.7 / 20.0, 13.9 / 20.0),
    (14.9 / 20.0, 6.9 / 20.0),
];
const INDET_PTS: [(f32, f32); 3] = [
    (5.2 / 20.0, 10.0 / 20.0),
    (10.0 / 20.0, 10.0 / 20.0),
    (14.8 / 20.0, 10.0 / 20.0),
];

#[must_use]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Interpolates the 3-vertex glyph between Indeterminate (`morph = 0`) and Checkmark (`morph = 1`),
/// then trims the polyline arc length to `draw_t` in `0.0..=1.0`.
#[must_use]
pub fn sample_checkbox_polyline(morph: f32, draw_t: f32) -> Option<Vec<(f32, f32)>> {
    if !morph.is_finite() || !draw_t.is_finite() {
        return None;
    }
    let m = morph.clamp(0.0, 1.0);
    let d = draw_t.clamp(0.0, 1.0);
    if d <= 0.02 {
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

    // When purely indeterminate (`m <= 0.02`), expand/collapse symmetrically from the center.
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

#[derive(Clone, Copy)]
struct CheckboxPaintFrame {
    disabled: bool,
    draw_t: f32,
    morph_t: f32,
    hover_t: f32,
    press_t: f32,
}

fn paint_checkbox_box(theme: &SkraTheme, f: CheckboxPaintFrame) -> gpui_kit::Div {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
    let dark = theme.is_dark;
    let box_sz = theme.scaled(20.0);
    let r_px = 6.0_f32;
    let dim = if f.disabled {
        if hc { 0.55 } else { 0.42 }
    } else {
        1.0
    };

    let fill_t = (f.draw_t * 1.28).clamp(0.0, 1.0);
    let on_idle = scale_alpha(inverted_surface_fill(theme, false, false), dim);
    let on_hover = scale_alpha(inverted_surface_fill(theme, true, false), dim);
    let on_press = scale_alpha(inverted_surface_fill(theme, true, true), dim);
    let on_bg = lerp_rgba(lerp_rgba(on_idle, on_hover, f.hover_t), on_press, f.press_t);

    // Borderless recessed surface matching Skra's Switch OFF track (High-Contrast keeps border).
    let off_bg = if hc {
        p.surface
    } else if dark {
        let base_a = 0.14 + 0.07 * f.hover_t + 0.06 * f.press_t;
        hsla(0.0, 0.0, 1.0, base_a * dim)
    } else {
        let base_a = 0.13 + 0.055 * f.hover_t + 0.055 * f.press_t;
        hsla(0.0, 0.0, 0.0, base_a * dim)
    };

    let bg = lerp_rgba(off_bg, on_bg, fill_t);
    let mut style = SquircleStyle::filled(theme.scaled(r_px), bg);
    if hc {
        let bc = lerp_rgba(p.outline, p.primary, fill_t);
        style = style.with_border(bc, px(1.5));
    }

    let glyph_alpha = (f.draw_t * 1.65).clamp(0.0, 1.0);
    let glyph_color = scale_alpha(p.on_primary, dim * glyph_alpha);
    let stroke_w = f32::from(theme.scaled(2.45));
    let draw_t = f.draw_t;
    let morph_t = f.morph_t;

    div()
        .relative()
        .w(box_sz)
        .h(box_sz)
        .flex_shrink_0()
        .child(squircle_canvas(style).absolute().inset_0().size_full())
        .child(
            canvas(
                move |_bounds, _window, _cx| (),
                move |bounds, (), window, _cx| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    if !w.is_finite() || !h.is_finite() || w <= 2.0 || h <= 2.0 {
                        return;
                    }
                    let Some(pts) = sample_checkbox_polyline(morph_t, draw_t) else {
                        return;
                    };
                    let x0 = f32::from(bounds.origin.x);
                    let y0 = f32::from(bounds.origin.y);
                    let mut pb = rounded_stroke(stroke_w);
                    for (idx, &(nx, ny)) in pts.iter().enumerate() {
                        let p_xy = point(px(x0 + nx * w), px(y0 + ny * h));
                        if idx == 0 {
                            pb.move_to(p_xy);
                        } else {
                            pb.line_to(p_xy);
                        }
                    }
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, glyph_color);
                    }
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
}

/// Configuration for [`checkbox`].
pub struct CheckboxProps {
    /// Stable GPUI ID prefix.
    pub id: &'static str,
    /// Current tri-state value.
    pub state: CheckboxState,
    /// Optional trailing label.
    pub label: Option<SharedString>,
    /// Whether interaction is disabled.
    pub disabled: bool,
    /// Optional keyboard [`FocusHandle`].
    pub focus_handle: Option<FocusHandle>,
}

#[derive(Clone)]
struct CheckboxFxSpec {
    theme: SkraTheme,
    hover_id: SharedString,
    press_id: SharedString,
    hover_target: f32,
    press_target: f32,
    disabled: bool,
    playback: SpringPlayback,
}

fn build_checkbox_fx_layer(fx: &CheckboxFxSpec, draw_t: f32, morph_t: f32) -> gpui_kit::AnyElement {
    let theme_h = fx.theme.clone();
    let press_id = fx.press_id.clone();
    let press_target = fx.press_target;
    let disabled = fx.disabled;
    let playback = fx.playback;
    div()
        .size_full()
        .with_spring(
            fx.hover_id.clone(),
            SpringAnimation::new(effects_transition())
                .to(fx.hover_target)
                .with_epsilon(0.005)
                .playback(playback),
            move |h_el, h_v: f32| {
                let theme_p = theme_h.clone();
                h_el.child(
                    div().size_full().with_spring(
                        press_id.clone(),
                        SpringAnimation::new(effects_transition())
                            .to(press_target)
                            .with_epsilon(0.005)
                            .playback(playback),
                        move |p_el, p_v: f32| {
                            p_el.child(paint_checkbox_box(
                                &theme_p,
                                CheckboxPaintFrame {
                                    disabled,
                                    draw_t,
                                    morph_t,
                                    hover_t: h_v.clamp(0.0, 1.0),
                                    press_t: p_v.clamp(0.0, 1.0),
                                },
                            ))
                        },
                    ),
                )
            },
        )
        .into_any_element()
}

fn build_animated_checkbox_box(
    theme: &SkraTheme,
    props: &CheckboxProps,
    ui_state: &CheckboxUiState,
    hovered: bool,
    pressed: bool,
) -> gpui_kit::AnyElement {
    let draw_target: f32 = if props.state.is_filled() { 1.0 } else { 0.0 };
    let morph_target: f32 = match props.state {
        CheckboxState::Checked => {
            ui_state.last_filled_morph.set(1.0);
            1.0
        }
        CheckboxState::Indeterminate => {
            ui_state.last_filled_morph.set(0.0);
            0.0
        }
        CheckboxState::Unchecked => ui_state.last_filled_morph.get(),
    };
    let draw_spring = if props.state.is_filled() {
        spatial_control()
    } else {
        spatial_exit()
    };
    let morph_playback = if ui_state.snap_morph.get() {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let fx_spec = CheckboxFxSpec {
        theme: theme.clone(),
        hover_id: SharedString::from(format!("{}-hov", props.id)),
        press_id: SharedString::from(format!("{}-prs", props.id)),
        hover_target: if hovered { 1.0 } else { 0.0 },
        press_target: if pressed { 1.0 } else { 0.0 },
        disabled: props.disabled,
        playback: if props.disabled || theme.reduced_motion || theme.is_high_contrast {
            SpringPlayback::Completed
        } else {
            SpringPlayback::Running
        },
    };
    let snap_clear = Rc::clone(&ui_state.snap_morph);
    let draw_id = SharedString::from(format!("{}-draw", props.id));
    let morph_id = SharedString::from(format!("{}-morph", props.id));

    div()
        .w(theme.scaled(20.0))
        .h(theme.scaled(20.0))
        .with_spring(
            draw_id,
            SpringAnimation::new(draw_spring)
                .to(draw_target)
                .with_epsilon(0.01),
            move |el, draw_v: f32| {
                let fx_m = fx_spec.clone();
                let snap_m = Rc::clone(&snap_clear);
                el.child(
                    div().size_full().with_spring(
                        morph_id.clone(),
                        SpringAnimation::new(spatial_control())
                            .to(morph_target)
                            .with_epsilon(0.01)
                            .playback(morph_playback),
                        move |inner, morph_v: f32| {
                            if (morph_v - morph_target).abs() <= 0.01 {
                                snap_m.set(false);
                            }
                            inner.child(build_checkbox_fx_layer(
                                &fx_m,
                                draw_v.clamp(0.0, 1.0),
                                morph_v.clamp(0.0, 1.0),
                            ))
                        },
                    ),
                )
            },
        )
        .into_any_element()
}

/// Renders an interactive borderless tri-state Skra `Checkbox` with optional label, `2.45 px`
/// animated vector stroke, keyboard support (`Space`/`Enter`), and `focus_visible` ring.
pub fn checkbox(
    theme: &SkraTheme,
    props: CheckboxProps,
    ui_state: &CheckboxUiState,
    window: &Window,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    if props.disabled {
        ui_state.hovered.set(false);
        ui_state.pressed.set(false);
    }
    let prev = ui_state.prev_state.replace(Some(props.state));
    if props.state.is_filled() && matches!(prev, None | Some(CheckboxState::Unchecked)) {
        ui_state.snap_morph.set(true);
    }

    let disabled = props.disabled;
    let hovered = !disabled && ui_state.hovered.get();
    let pressed = !disabled && ui_state.pressed.get();
    let animated_box = build_animated_checkbox_box(theme, &props, ui_state, hovered, pressed);

    let show_focus = !disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| is_focus_visible(fh, window));

    let mut box_slot = div()
        .relative()
        .w(theme.scaled(20.0))
        .h(theme.scaled(20.0))
        .child(animated_box);
    if show_focus {
        box_slot = box_slot.child(focus_ring_overlay(theme, 6.0, props.state.is_filled()));
    }

    let mut row = h_flex()
        .id(ElementId::from(SharedString::from(props.id)))
        .min_h(theme.scaled(28.0))
        .items_center()
        .gap(theme.scaled(10.0))
        .child(box_slot);

    if let Some(text) = props.label {
        let fg = if disabled {
            scale_alpha(theme.palette.on_surface, 0.42)
        } else {
            theme.palette.on_surface
        };
        row = row.child(
            div()
                .text_size(theme.scaled(15.0))
                .font_weight(FontWeight::NORMAL)
                .text_color(fg)
                .child(text),
        );
    }

    if let Some(fh) = props.focus_handle {
        row = row.track_focus(&fh.tab_stop(!disabled));
    }
    if !disabled {
        let hov = Rc::clone(&ui_state.hovered);
        let prs_d = Rc::clone(&ui_state.pressed);
        let prs_u = Rc::clone(&ui_state.pressed);
        let prs_o = Rc::clone(&ui_state.pressed);
        row = row
            .on_hover(move |is_hov, window, _cx| {
                hov.set(*is_hov);
                window.refresh();
            })
            .on_mouse_down(MouseButton::Left, move |_ev, window, _cx| {
                prs_d.set(true);
                window.refresh();
            })
            .on_mouse_up(MouseButton::Left, move |_ev, window, _cx| {
                if prs_u.replace(false) {
                    window.refresh();
                }
            })
            .on_mouse_up_out(MouseButton::Left, move |_ev, window, _cx| {
                if prs_o.replace(false) {
                    window.refresh();
                }
            })
            .on_click(on_toggle);
    }

    row.test_support()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkbox_polyline_handles_unchecked_checked_and_indeterminate() {
        assert!(sample_checkbox_polyline(1.0, 0.0).is_none());
        assert!(sample_checkbox_polyline(f32::NAN, 1.0).is_none());
        assert!(sample_checkbox_polyline(1.0, f32::NAN).is_none());
        assert!(sample_checkbox_polyline(f32::INFINITY, 1.0).is_none());
        let indet = sample_checkbox_polyline(0.0, 1.0);
        assert!(indet.as_ref().is_some_and(|pts| pts.len() == 2));
        let full_check = sample_checkbox_polyline(1.0, 1.0);
        assert!(full_check.as_ref().is_some_and(|pts| pts.len() == 3));
        assert_eq!(
            CheckboxState::Indeterminate.toggled(),
            CheckboxState::Checked
        );
        assert_eq!(CheckboxState::Checked.toggled(), CheckboxState::Unchecked);
    }
}
