//! Skra Desktop borderless tri-state `Checkbox` primitive (`20 × 20 px`, `r = 6.0 px`) backed by
//! the canonical [`crate::ui::checkmark`] vector geometry & motion curves (`2.45 px` stroke).
//!
//! Features full 6-pair `Unchecked <-> Checked <-> Indeterminate` transitions, AccessKit
//! `Role::CheckBox` + `aria_toggled` (`False`/`True`/`Mixed`) semantics, unmodified `Space`/`Enter`
//! activation with `prevent_default()`, hover persistence across disable/enable cycles, ellipsis
//! label truncation without squishing the box, and instant snap under `Reduced Motion` / `High Contrast`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    AnimationExt as _, App, ClickEvent, ElementId, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, MouseButton,
    ParentElement as _, Role, SharedString, SpringAnimation, SpringPlayback,
    StatefulInteractiveElement as _, Styled as _, Toggled, Window, div, hsla, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::effects_transition;
use crate::theme::squircle::{SquircleStyle, lerp_rgba, scale_alpha, squircle_canvas};
use crate::ui::button::PressModality;
use crate::ui::checkmark::{
    CheckmarkState, CheckmarkTransitionPlan, CheckmarkTransitionState, checkmark_draw_spring,
    checkmark_morph_spring, checkmark_retract_spring, paint_checkmark_frame, shape_checkmark_draw,
};
use crate::ui::{focus_ring_overlay, inverted_surface_fill, is_focus_visible};

/// Tri-state value for [`checkbox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckboxState {
    /// Empty recessed squircle track.
    #[default]
    Unchecked,
    /// Filled `primary` squircle with canonical checkmark.
    Checked,
    /// Filled `primary` squircle with canonical centered horizontal bar.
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

    #[must_use]
    const fn to_checkmark_state(self) -> CheckmarkState {
        match self {
            Self::Unchecked => CheckmarkState::Hidden,
            Self::Checked => CheckmarkState::Checked,
            Self::Indeterminate => CheckmarkState::Indeterminate,
        }
    }

    /// Maps tri-state value to GPUI / AccessKit [`Toggled`] (`False` / `True` / `Mixed`).
    #[must_use]
    pub const fn a11y_toggled(self) -> Toggled {
        match self {
            Self::Unchecked => Toggled::False,
            Self::Checked => Toggled::True,
            Self::Indeterminate => Toggled::Mixed,
        }
    }
}

#[derive(Debug, Default)]
struct CheckboxStateInner {
    hovered: bool,
    pressed: bool,
    press_modality: PressModality,
    motion: CheckmarkTransitionState,
}

/// Consolidated single-allocation interactive & transition state for a [`checkbox`] instance.
#[derive(Clone, Debug, Default)]
pub struct CheckboxUiState {
    inner: Rc<RefCell<CheckboxStateInner>>,
}

impl CheckboxUiState {
    /// Creates a new [`CheckboxUiState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears transient press state while keeping `hovered` synced with GPUI's persistent hover
    /// listener so re-enabling under a stationary cursor works immediately.
    pub fn reset(&self) {
        let mut s = self.inner.borrow_mut();
        s.pressed = false;
        s.press_modality = PressModality::Mouse;
    }

    fn hovered(&self) -> bool {
        self.inner.borrow().hovered
    }

    fn pressed(&self) -> bool {
        self.inner.borrow().pressed
    }

    fn set_hovered(&self, hovered: bool) {
        self.inner.borrow_mut().hovered = hovered;
    }

    fn begin_press(&self, modality: PressModality) {
        let mut s = self.inner.borrow_mut();
        s.pressed = true;
        s.press_modality = modality;
    }

    fn end_press(&self) -> bool {
        let mut s = self.inner.borrow_mut();
        let was = s.pressed;
        s.pressed = false;
        was
    }

    fn sync_lifecycle(&self, disabled: bool, is_focused: bool, window_active: bool) {
        if disabled || !window_active {
            self.reset();
            return;
        }
        let mut s = self.inner.borrow_mut();
        if s.pressed && s.press_modality == PressModality::Keyboard && !is_focused {
            s.pressed = false;
        }
    }

    fn reconcile_motion(&self, state: CheckboxState) -> CheckmarkTransitionPlan {
        self.inner
            .borrow_mut()
            .motion
            .reconcile(state.to_checkmark_state(), false)
    }

    fn record_draw_frame(&self, raw_draw: f32) {
        self.inner.borrow_mut().motion.record_draw_frame(raw_draw);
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

    let glyph_color = scale_alpha(p.on_primary, dim);
    let stroke_w = f32::from(theme.scaled(2.45));
    let glyph_sz = theme.scaled(16.0);

    div()
        .relative()
        .w(box_sz)
        .h(box_sz)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(squircle_canvas(style).absolute().inset_0().size_full())
        .child(paint_checkmark_frame(
            glyph_sz,
            stroke_w,
            glyph_color,
            f.morph_t,
            f.draw_t,
        ))
}

/// Configuration for [`checkbox`].
#[derive(Clone, Debug)]
pub struct CheckboxProps {
    /// Stable GPUI element ID (supports static strings or dynamic tuple IDs like `("row-cb", idx)`).
    pub id: ElementId,
    /// Current tri-state value.
    pub state: CheckboxState,
    /// Optional trailing label (truncates cleanly with ellipsis in constrained containers).
    pub label: Option<SharedString>,
    /// Optional explicit screen-reader label (required for standalone label-less checkboxes).
    pub accessibility_label: Option<SharedString>,
    /// Whether interaction is disabled.
    pub disabled: bool,
    /// Optional keyboard [`FocusHandle`].
    pub focus_handle: Option<FocusHandle>,
}

impl CheckboxProps {
    /// Creates a [`CheckboxProps`] for `id` and `state`.
    #[must_use]
    pub fn new(id: impl Into<ElementId>, state: CheckboxState) -> Self {
        Self {
            id: id.into(),
            state,
            label: None,
            accessibility_label: None,
            disabled: false,
            focus_handle: None,
        }
    }

    /// Sets the trailing label text.
    #[must_use]
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Overrides the AccessKit `aria_label` (falls back to `label` when unset).
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Sets the disabled state.
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Binds a keyboard [`FocusHandle`].
    #[must_use]
    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }
}

#[derive(Clone)]
struct CheckboxFxSpec {
    theme: SkraTheme,
    hover_target: f32,
    press_target: f32,
    disabled: bool,
    playback: SpringPlayback,
}

fn build_checkbox_fx_layer(fx: &CheckboxFxSpec, draw_t: f32, morph_t: f32) -> gpui_kit::AnyElement {
    let theme_h = fx.theme.clone();
    let press_target = fx.press_target;
    let disabled = fx.disabled;
    let playback = fx.playback;
    div()
        .size_full()
        .with_spring(
            SharedString::new_static("cb-hov"),
            SpringAnimation::new(effects_transition())
                .to(fx.hover_target)
                .with_epsilon(0.005)
                .playback(playback),
            move |h_el, h_v: f32| {
                let theme_p = theme_h.clone();
                h_el.child(
                    div().size_full().with_spring(
                        SharedString::new_static("cb-prs"),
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
    let plan = ui_state.reconcile_motion(props.state);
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
    let fx_playback = if props.disabled || snap {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let draw_spring = if plan.entering {
        checkmark_draw_spring()
    } else {
        checkmark_retract_spring()
    };
    let fx_spec = CheckboxFxSpec {
        theme: theme.clone(),
        hover_target: if hovered { 1.0 } else { 0.0 },
        press_target: if pressed { 1.0 } else { 0.0 },
        disabled: props.disabled,
        playback: fx_playback,
    };
    let st_draw = ui_state.clone();
    let box_sz = theme.scaled(20.0);

    div()
        .w(box_sz)
        .h(box_sz)
        .flex_shrink_0()
        .with_spring(
            SharedString::new_static("cb-draw"),
            SpringAnimation::new(draw_spring)
                .to(plan.draw_target)
                .with_epsilon(0.004)
                .playback(draw_playback),
            move |el, draw_v: f32| {
                st_draw.record_draw_frame(draw_v);
                let shaped_draw = shape_checkmark_draw(draw_v);
                let fx_m = fx_spec.clone();
                el.child(
                    div().size_full().with_spring(
                        SharedString::new_static("cb-morph"),
                        SpringAnimation::new(checkmark_morph_spring())
                            .to(plan.morph_target)
                            .with_epsilon(0.004)
                            .playback(morph_playback),
                        move |inner, morph_v: f32| {
                            inner.child(build_checkbox_fx_layer(
                                &fx_m,
                                shaped_draw,
                                morph_v.clamp(0.0, 1.0),
                            ))
                        },
                    ),
                )
            },
        )
        .into_any_element()
}

fn attach_checkbox_pointer(
    row: gpui_kit::Stateful<gpui_kit::Div>,
    ui_state: &CheckboxUiState,
    disabled: bool,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    // Always keep `on_hover` attached so GPUI's cached `was_hovered` stays synced across
    // `disabled: true -> false` under a stationary cursor.
    let hov = ui_state.clone();
    let row = row.on_hover(move |is_hov, window, _cx| {
        hov.set_hovered(*is_hov);
        window.refresh();
    });

    if disabled {
        return row.on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        });
    }

    let down_st = ui_state.clone();
    let up_st = ui_state.clone();
    let out_st = ui_state.clone();
    let key_down_st = ui_state.clone();
    let key_up_st = ui_state.clone();
    let click_st = ui_state.clone();

    row.on_mouse_down(MouseButton::Left, move |_ev, window, _cx| {
        down_st.begin_press(PressModality::Mouse);
        window.refresh();
    })
    .on_mouse_up(MouseButton::Left, move |_ev, window, _cx| {
        if up_st.end_press() {
            window.refresh();
        }
    })
    .on_mouse_up_out(MouseButton::Left, move |_ev, window, _cx| {
        if out_st.end_press() {
            window.refresh();
        }
    })
    .on_key_down(move |ev: &KeyDownEvent, window, _cx| {
        if !ev.keystroke.modifiers.modified()
            && matches!(ev.keystroke.key.as_str(), "enter" | "space")
        {
            window.prevent_default();
            if !key_down_st.pressed() {
                key_down_st.begin_press(PressModality::Keyboard);
                window.refresh();
            }
        }
    })
    .on_key_up(move |ev: &KeyUpEvent, window, _cx| {
        if !ev.keystroke.modifiers.modified()
            && matches!(ev.keystroke.key.as_str(), "enter" | "space")
            && key_up_st.end_press()
        {
            window.refresh();
        }
    })
    .on_click(move |ev, window, cx| {
        if click_st.end_press() {
            window.refresh();
        }
        on_toggle(ev, window, cx);
    })
}

/// Renders an interactive borderless tri-state Skra `Checkbox` backed by Skra's canonical
/// `Checkmark` geometry & motion curves, with AccessKit `Role::CheckBox` semantics, keyboard
/// `Space`/`Enter` support, ellipsis label truncation, and `focus_visible` ring.
pub fn checkbox(
    theme: &SkraTheme,
    props: CheckboxProps,
    ui_state: &CheckboxUiState,
    window: &Window,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let is_focused = props
        .focus_handle
        .as_ref()
        .is_some_and(|fh| fh.is_focused(window));
    let disabled = props.disabled;
    ui_state.sync_lifecycle(disabled, is_focused, window.is_window_active());

    let hovered = !disabled && ui_state.hovered();
    let pressed = !disabled && ui_state.pressed();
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
        .flex_shrink_0()
        .child(animated_box);
    if show_focus {
        box_slot = box_slot.child(focus_ring_overlay(theme, 6.0, props.state.is_filled()));
    }

    let a11y_label = props
        .accessibility_label
        .clone()
        .or_else(|| props.label.clone());

    let mut row = h_flex()
        .id(props.id)
        .role(Role::CheckBox)
        .aria_toggled(props.state.a11y_toggled())
        .min_w_0()
        .max_w_full()
        .min_h(theme.scaled(28.0))
        .items_center()
        .gap(theme.scaled(10.0))
        .child(box_slot);

    if let Some(lbl) = a11y_label {
        row = row.aria_label(lbl);
    }

    if let Some(text) = props.label {
        let disabled_alpha = if theme.is_high_contrast { 0.55 } else { 0.42 };
        let fg = if disabled {
            scale_alpha(theme.palette.on_surface, disabled_alpha)
        } else {
            theme.palette.on_surface
        };
        row = row.child(
            div()
                .min_w_0()
                .truncate()
                .text_size(theme.scaled(15.0))
                .font_weight(FontWeight::NORMAL)
                .text_color(fg)
                .child(text),
        );
    }

    if let Some(fh) = props.focus_handle
        && (!disabled || is_focused)
    {
        row = row.track_focus(&fh.tab_stop(!disabled));
    }

    attach_checkbox_pointer(row, ui_state, disabled, on_toggle)
        .test_support()
        .a11y_disabled(disabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkbox_state_toggle_and_a11y_toggled_mapping() {
        assert_eq!(CheckboxState::Unchecked.toggled(), CheckboxState::Checked);
        assert_eq!(
            CheckboxState::Indeterminate.toggled(),
            CheckboxState::Checked
        );
        assert_eq!(CheckboxState::Checked.toggled(), CheckboxState::Unchecked);
        assert_eq!(CheckboxState::Unchecked.a11y_toggled(), Toggled::False);
        assert_eq!(CheckboxState::Checked.a11y_toggled(), Toggled::True);
        assert_eq!(CheckboxState::Indeterminate.a11y_toggled(), Toggled::Mixed);
    }

    #[test]
    fn checkbox_lifecycle_clears_stuck_press_and_preserves_hover() {
        let st = CheckboxUiState::new();
        st.set_hovered(true);

        // Keyboard focus loss clears pressed while keeping hover mirror intact.
        st.begin_press(PressModality::Keyboard);
        assert!(st.pressed());
        st.sync_lifecycle(false, false, true);
        assert!(!st.pressed());
        assert!(st.hovered());

        // Window blur clears pressed.
        st.begin_press(PressModality::Mouse);
        st.sync_lifecycle(false, true, false);
        assert!(!st.pressed());

        // Disabling clears pressed while keeping hover mirror synced for re-enable.
        st.begin_press(PressModality::Mouse);
        st.sync_lifecycle(true, true, true);
        assert!(!st.pressed());
        assert!(st.hovered());
    }
}
