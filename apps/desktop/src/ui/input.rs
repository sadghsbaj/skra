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
    Animation, AnimationExt as _, AnyElement, App, ElementId, Entity, Focusable as _, FontWeight,
    Hsla, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, SharedString,
    SpringAnimation, SpringPlayback, StatefulInteractiveElement as _, Styled as _, Window, div,
    hsla, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{
    effects_transition, validation_feedback_duration, validation_pulse_alpha,
};
use crate::theme::squircle::{SquircleStyle, lerp_rgba, scale_alpha, squircle_canvas};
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

#[derive(Clone, Copy)]
struct InputSurfaceColors {
    bg: Hsla,
    border_color: Hsla,
    border_width: f32,
}

#[must_use]
fn resolve_input_colors(
    theme: &SkraTheme,
    variant: InputVariant,
    focused: bool,
    hovered: bool,
    has_error: bool,
    dim: f32,
) -> InputSurfaceColors {
    let p = theme.palette;
    let dark = theme.is_dark;
    let (bg, border_color, border_width) = if theme.is_high_contrast {
        let bc = if has_error {
            p.error
        } else if focused || hovered {
            p.primary
        } else {
            p.outline
        };
        (p.surface, bc, if focused || has_error { 2.0 } else { 1.5 })
    } else if has_error {
        let fill = if dark {
            hsla(0.0, 0.0, 1.0, if focused { 0.088 } else { 0.062 })
        } else if focused {
            p.surface_bright
        } else {
            hsla(0.0, 0.0, 0.0, 0.052)
        };
        (fill, p.error, 1.5)
    } else if focused {
        if dark {
            (
                hsla(0.0, 0.0, 1.0, 0.088),
                scale_alpha(p.primary, 0.82),
                1.5,
            )
        } else {
            (p.surface_bright, scale_alpha(p.primary, 0.78), 1.5)
        }
    } else if dark {
        let bg = hsla(0.0, 0.0, 1.0, if hovered { 0.085 } else { 0.062 });
        let (bc, bw) = if variant == InputVariant::Outlined {
            (hsla(0.0, 0.0, 1.0, if hovered { 0.16 } else { 0.10 }), 1.0)
        } else {
            (hsla(0.0, 0.0, 1.0, 0.0), 1.5)
        };
        (bg, bc, bw)
    } else {
        let bg = hsla(0.0, 0.0, 0.0, if hovered { 0.072 } else { 0.052 });
        let (bc, bw) = if variant == InputVariant::Outlined {
            (hsla(0.0, 0.0, 0.0, if hovered { 0.16 } else { 0.10 }), 1.0)
        } else {
            (hsla(0.0, 0.0, 0.0, 0.0), 1.5)
        };
        (bg, bc, bw)
    };
    InputSurfaceColors {
        bg: scale_alpha(bg, dim),
        border_color: scale_alpha(border_color, dim),
        border_width,
    }
}

#[derive(Clone, Copy)]
struct InputBackdropSpec {
    idle: InputSurfaceColors,
    hover: InputSurfaceColors,
    focus: InputSurfaceColors,
    hover_target: f32,
    focus_target: f32,
    radius: gpui_kit::Pixels,
    halo_radius: gpui_kit::Pixels,
    halo_offset: gpui_kit::Pixels,
    halo_color: Hsla,
    show_halo: bool,
    playback: SpringPlayback,
}

fn build_animated_input_backdrop(id: &'static str, spec: InputBackdropSpec) -> AnyElement {
    let hover_id = SharedString::from(format!("{id}-bg-h"));
    let focus_id = SharedString::from(format!("{id}-bg-f"));
    div()
        .absolute()
        .inset_0()
        .size_full()
        .with_spring(
            hover_id,
            SpringAnimation::new(effects_transition())
                .to(spec.hover_target)
                .with_epsilon(0.005)
                .playback(spec.playback),
            move |el, h_t: f32| {
                let h = h_t.clamp(0.0, 1.0);
                let fill_h = lerp_rgba(spec.idle.bg, spec.hover.bg, h);
                let stroke_h = lerp_rgba(spec.idle.border_color, spec.hover.border_color, h);
                let width_h =
                    spec.idle.border_width + (spec.hover.border_width - spec.idle.border_width) * h;
                el.child(
                    div().absolute().inset_0().size_full().with_spring(
                        focus_id.clone(),
                        SpringAnimation::new(effects_transition())
                            .to(spec.focus_target)
                            .with_epsilon(0.005)
                            .playback(spec.playback),
                        move |inner, f_t: f32| {
                            let f = f_t.clamp(0.0, 1.0);
                            let fill = lerp_rgba(fill_h, spec.focus.bg, f);
                            let stroke = lerp_rgba(stroke_h, spec.focus.border_color, f);
                            let width = width_h + (spec.focus.border_width - width_h) * f;
                            let mut style = SquircleStyle::filled(spec.radius, fill);
                            if stroke.a > 0.003 && width > 0.05 {
                                style = style.with_border(stroke, px(width));
                            }
                            let mut out = inner
                                .child(squircle_canvas(style).absolute().inset_0().size_full());
                            if spec.show_halo && f > 0.01 {
                                let off = spec.halo_offset;
                                out = out.child(
                                    squircle_canvas(SquircleStyle::outline(
                                        spec.halo_radius,
                                        scale_alpha(spec.halo_color, f),
                                        px(3.0),
                                    ))
                                    .absolute()
                                    .top(-off)
                                    .bottom(-off)
                                    .left(-off)
                                    .right(-off),
                                );
                            }
                            out
                        },
                    ),
                )
            },
        )
        .into_any_element()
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

fn attach_input_pointer(
    field: gpui_kit::Stateful<gpui_kit::Div>,
    ui_state: &TextInputUiState,
    focus_handle: gpui_kit::FocusHandle,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let hov = Rc::clone(&ui_state.hovered);
    let fh_out = focus_handle.clone();
    field
        .on_hover(move |is_hov, window, _cx| {
            hov.set(*is_hov);
            window.refresh();
        })
        .on_mouse_down(MouseButton::Left, move |_ev, window, cx| {
            focus_handle.focus(window, cx);
        })
        .on_mouse_down_out(move |_ev, window, cx| {
            if fh_out.is_focused(window) {
                window.blur(cx);
            }
        })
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
    let playback = if props.disabled || theme.reduced_motion || theme.is_high_contrast {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let backdrop = build_animated_input_backdrop(
        props.id,
        InputBackdropSpec {
            idle: resolve_input_colors(theme, props.variant, false, false, has_error, dim),
            hover: resolve_input_colors(theme, props.variant, false, true, has_error, dim),
            focus: resolve_input_colors(theme, props.variant, true, hovered, has_error, dim),
            hover_target: if hovered { 1.0 } else { 0.0 },
            focus_target: if focused { 1.0 } else { 0.0 },
            radius: theme.scaled(r_px),
            halo_radius: theme.scaled(r_px + 3.0),
            halo_offset: theme.scaled(3.0),
            halo_color: scale_alpha(p.primary, if theme.is_dark { 0.15 } else { 0.11 }),
            show_halo: !has_error && !theme.is_high_contrast,
            playback,
        },
    );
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
        .child(backdrop)
        .child(inner);

    if has_error && ui_state.pulse_epoch > 0 && !theme.reduced_motion && !theme.is_high_contrast {
        field = field.child(build_error_pulse_halo(
            theme,
            props.id,
            r_px,
            ui_state.pulse_epoch,
        ));
    }
    if !props.disabled {
        field = attach_input_pointer(field, ui_state, focus_handle);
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
