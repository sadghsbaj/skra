//! Skra Desktop `TextInput` wrapper around headless `gpui_kit::base::input::{Input, InputState}`.
//!
//! Preserves full platform IME, UTF-8/UTF-16 rope editing, selection, word-navigation, undo/redo,
//! and clipboard support while painting Skra's recessed `n = 4.0` super-ellipse container,
//! crisp focus ring, trailing `CloseButton(Ghost, Sm)` clear control (`Arrow` cursor on clear,
//! `IBeam` in text area), and Validate-on-Commit error ring with `motion::validation_pulse_alpha`.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    Animation, AnimationExt as _, App, ElementId, Entity, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{validation_feedback_duration, validation_pulse_alpha};
use crate::theme::squircle::{SquircleStyle, scale_alpha, squircle_canvas};
use crate::ui::button::{
    ButtonInteractionState, CloseButtonProps, CloseButtonSize, CloseButtonVariant, close_button,
};
use crate::ui::{ControlSize, IconStroke, UiIcon, render_icon};

/// Interactive hover/clear/pulse state for a [`skra_text_input`] instance.
#[derive(Clone, Debug, Default)]
pub struct TextInputUiState {
    hovered: Rc<Cell<bool>>,
    clear_btn: ButtonInteractionState,
    pulse_epoch: u64,
}

impl TextInputUiState {
    /// Creates fresh [`TextInputUiState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Triggers a new validate-on-commit attention pulse animation (`400 ms` under full motion,
    /// `150 ms` calm monotonic fade under reduced motion).
    pub const fn trigger_error_pulse(&mut self) {
        self.pulse_epoch = self.pulse_epoch.wrapping_add(1);
    }

    /// Current monotonic pulse animation epoch.
    #[must_use]
    pub const fn pulse_epoch(&self) -> u64 {
        self.pulse_epoch
    }
}

/// Surface border style for [`skra_text_input`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputVariant {
    /// Clean borderless recessed surface (focus/error ring appears only when active).
    #[default]
    Borderless,
    /// Subtle hairline-bordered recessed surface.
    Outlined,
}

/// Configuration for [`skra_text_input`].
pub struct TextInputProps {
    /// Stable element ID prefix.
    pub id: &'static str,
    /// Optional label displayed above the field.
    pub label: Option<SharedString>,
    /// Visual surface style (`Borderless` default or `Outlined`).
    pub variant: InputVariant,
    /// Size tier (`Sm`, `Md`, `Lg`).
    pub size: ControlSize,
    /// Optional leading [`UiIcon`] (e.g. `UiIcon::Search`).
    pub leading_icon: Option<UiIcon>,
    /// Whether the field displays a trailing clear [`CloseButton`] when non-empty.
    pub clearable: bool,
    /// Whether interaction is disabled.
    pub disabled: bool,
    /// Validate-on-commit error message (`Some(...)` activates the error ring + pulse).
    pub error: Option<SharedString>,
}

impl TextInputProps {
    /// Creates standard `Md` clearable borderless [`TextInputProps`].
    #[must_use]
    pub const fn new(id: &'static str) -> Self {
        Self {
            id,
            label: None,
            variant: InputVariant::Borderless,
            size: ControlSize::Md,
            leading_icon: None,
            clearable: true,
            disabled: false,
            error: None,
        }
    }
}

#[must_use]
fn resolve_input_surface(
    theme: &SkraTheme,
    variant: InputVariant,
    focused: bool,
    hovered: bool,
    has_error: bool,
    dim: f32,
    r_px: f32,
) -> SquircleStyle {
    let p = theme.palette;
    let dark = theme.is_dark;
    let (bg, border) = if theme.is_high_contrast {
        let bc = if has_error {
            p.error
        } else if focused || hovered {
            p.primary
        } else {
            p.outline
        };
        (
            p.surface,
            Some((bc, if focused || has_error { 2.0 } else { 1.5 })),
        )
    } else if has_error {
        let fill = if dark {
            hsla(0.0, 0.0, 1.0, if focused { 0.088 } else { 0.062 })
        } else if focused {
            p.surface_bright
        } else {
            hsla(0.0, 0.0, 0.0, 0.052)
        };
        (fill, Some((p.error, 1.5)))
    } else if focused {
        if dark {
            (
                hsla(0.0, 0.0, 1.0, 0.088),
                Some((scale_alpha(p.primary, 0.82), 1.5)),
            )
        } else {
            (p.surface_bright, Some((scale_alpha(p.primary, 0.78), 1.5)))
        }
    } else if dark {
        let bg = hsla(0.0, 0.0, 1.0, if hovered { 0.085 } else { 0.062 });
        let border = (variant == InputVariant::Outlined)
            .then_some((hsla(0.0, 0.0, 1.0, if hovered { 0.16 } else { 0.10 }), 1.0));
        (bg, border)
    } else {
        let bg = hsla(0.0, 0.0, 0.0, if hovered { 0.072 } else { 0.052 });
        let border = (variant == InputVariant::Outlined)
            .then_some((hsla(0.0, 0.0, 0.0, if hovered { 0.16 } else { 0.10 }), 1.0));
        (bg, border)
    };
    let mut style = SquircleStyle::filled(theme.scaled(r_px), scale_alpha(bg, dim));
    if let Some((bc, bw)) = border {
        style = style.with_border(scale_alpha(bc, dim), px(bw));
    }
    style
}

fn build_error_pulse_halo(
    theme: &SkraTheme,
    id: &'static str,
    r_px: f32,
    pulse_epoch: u64,
) -> impl IntoElement {
    let err_color = theme.palette.error;
    let reduced = theme.reduced_motion;
    let dur = validation_feedback_duration(reduced);
    let pulse_r = theme.scaled(r_px + 3.5);
    let off = theme.scaled(3.5);
    div()
        .absolute()
        .top(-off)
        .bottom(-off)
        .left(-off)
        .right(-off)
        .with_animation(
            SharedString::from(format!("{id}-pulse-{pulse_epoch}")),
            Animation::new(dur),
            move |el, delta: f32| {
                let alpha = 0.36 * validation_pulse_alpha(delta, reduced);
                if alpha <= 0.005 {
                    el
                } else {
                    el.child(
                        squircle_canvas(SquircleStyle::outline(
                            pulse_r,
                            scale_alpha(err_color, alpha),
                            px(3.5),
                        ))
                        .absolute()
                        .inset_0()
                        .size_full(),
                    )
                }
            },
        )
}

fn build_focus_halo(theme: &SkraTheme, r_px: f32) -> impl IntoElement {
    let halo_a = if theme.is_dark { 0.15 } else { 0.11 };
    let off = theme.scaled(3.0);
    squircle_canvas(SquircleStyle::outline(
        theme.scaled(r_px + 3.0),
        scale_alpha(theme.palette.primary, halo_a),
        px(3.0),
    ))
    .absolute()
    .top(-off)
    .bottom(-off)
    .left(-off)
    .right(-off)
}

#[derive(Clone, Copy)]
struct InputRowMetrics {
    font_px: f32,
    dim: f32,
    show_clear: bool,
}

fn build_input_inner_row(
    theme: &SkraTheme,
    props: &TextInputProps,
    state: &Entity<InputState>,
    ui_state: &TextInputUiState,
    window: &Window,
    m: InputRowMetrics,
    on_clear: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui_kit::Div {
    let p = theme.palette;
    let mut inner = h_flex()
        .w_full()
        .h_full()
        .items_center()
        .gap(theme.scaled(8.0))
        .pl(theme.scaled(if props.leading_icon.is_some() {
            10.0
        } else {
            12.0
        }))
        .pr(theme.scaled(if m.show_clear { 7.0 } else { 12.0 }));

    if let Some(icon) = props.leading_icon {
        inner = inner.child(render_icon(
            icon,
            theme.scaled(15.5),
            IconStroke::Regular,
            scale_alpha(p.on_surface_variant, m.dim),
        ));
    }
    inner = inner.child(
        div()
            .id(SharedString::from(format!("{}-input", props.id)))
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .text_size(theme.scaled(m.font_px))
            .text_color(scale_alpha(p.on_surface, m.dim))
            .child(Input::new(state)),
    );
    if m.show_clear {
        let clear_state = ui_state.clear_btn.clone();
        inner = inner.child(close_button(
            theme,
            CloseButtonProps::new(
                SharedString::from(format!("{}-clear", props.id)),
                CloseButtonVariant::Ghost,
                CloseButtonSize::Sm,
            ),
            &ui_state.clear_btn,
            window,
            move |_ev, window, cx| {
                clear_state.reset();
                on_clear(window, cx);
            },
        ));
    }
    inner
}

/// Renders Skra's recessed squircle `TextInput` around a caller-owned `Entity<InputState>`.
pub fn skra_text_input(
    theme: &SkraTheme,
    props: TextInputProps,
    state: &Entity<InputState>,
    ui_state: &TextInputUiState,
    window: &Window,
    cx: &mut App,
    on_clear: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let p = theme.palette;
    state.update(cx, |s, cx| s.set_disabled(props.disabled, cx));
    if props.disabled {
        ui_state.hovered.set(false);
        ui_state.clear_btn.reset();
    }
    let hovered = !props.disabled && ui_state.hovered.get();
    let input_read = state.read(cx);
    let focus_handle = input_read.focus_handle(cx);
    let focused = !props.disabled && focus_handle.is_focused(window);
    let has_value = !input_read.value().is_empty();
    let has_error = props.error.is_some();

    let (h_px, r_px, font_px) = match props.size {
        ControlSize::Sm => (30.0, 9.0, 14.0),
        ControlSize::Md => (36.0, 11.0, 15.0),
        ControlSize::Lg => (42.0, 13.0, 15.5),
    };
    let dim = if props.disabled {
        if theme.is_high_contrast { 0.55 } else { 0.42 }
    } else {
        1.0
    };
    let box_style =
        resolve_input_surface(theme, props.variant, focused, hovered, has_error, dim, r_px);
    let show_clear = props.clearable && has_value && !props.disabled;
    if !show_clear {
        ui_state.clear_btn.reset();
    }

    let inner = build_input_inner_row(
        theme,
        &props,
        state,
        ui_state,
        window,
        InputRowMetrics {
            font_px,
            dim,
            show_clear,
        },
        on_clear,
    );

    let mut field = div()
        .id(ElementId::from(SharedString::from(props.id)))
        .relative()
        .w_full()
        .h(theme.scaled(h_px))
        .child(squircle_canvas(box_style).absolute().inset_0().size_full())
        .child(inner);

    if focused && !has_error && !theme.is_high_contrast {
        field = field.child(build_focus_halo(theme, r_px));
    }
    if has_error && ui_state.pulse_epoch > 0 && !theme.reduced_motion && !theme.is_high_contrast {
        field = field.child(build_error_pulse_halo(
            theme,
            props.id,
            r_px,
            ui_state.pulse_epoch,
        ));
    }
    if !props.disabled {
        let hov = Rc::clone(&ui_state.hovered);
        let fh = focus_handle;
        let fh_out = fh.clone();
        field = field
            .on_hover(move |is_hov, window, _cx| {
                hov.set(*is_hov);
                window.refresh();
            })
            .on_mouse_down(MouseButton::Left, move |_ev, window, cx| {
                fh.focus(window, cx);
            })
            .on_mouse_down_out(move |_ev, window, cx| {
                if fh_out.is_focused(window) {
                    window.blur(cx);
                }
            });
    }

    let mut wrapper = v_flex().w_full().gap(theme.scaled(6.0));
    if let Some(lbl) = props.label {
        wrapper = wrapper.child(
            div()
                .text_size(theme.scaled(14.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(scale_alpha(p.on_surface, dim))
                .child(lbl),
        );
    }
    wrapper = wrapper.child(field.test_support());
    if let Some(err) = props.error
        && !err.is_empty()
    {
        wrapper = wrapper.child(
            div()
                .text_size(theme.scaled(13.0))
                .text_color(p.error)
                .child(err),
        );
    }
    wrapper
}
