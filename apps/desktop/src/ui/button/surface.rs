//! GPU surface rendering, color resolution, press-impulse physics, and truncating content layout
//! for [`super::skra_button`] and [`crate::ui::close_button::close_button`].

use gpui_kit::component::h_flex;
use gpui_kit::{
    AnimationExt as _, AnyElement, FontWeight, Hsla, IntoElement as _, ParentElement as _,
    SharedString, SpringAnimation, SpringConfig, SpringPlayback, Styled as _, div, hsla, px, rgb,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{effects_transition, spring_from_token};
use crate::theme::palette::generated::SpringToken;
use crate::theme::squircle::{SquircleStyle, lerp_rgba, scale_alpha, squircle_canvas};
use crate::ui::{ControlSize, IconStroke, UiIcon, inverted_surface_fill, render_icon};

use super::{ButtonInteractionState, ButtonProps, ButtonVariant, PressModality};

/// Canonical zero-reflow squash-and-stretch tuning for mouse-clicked labeled buttons
/// (`+2.1 px` X / `-1.35 px` Y at `Md`, `k = 540`, `ζ = 0.64` -> ~225 ms settle, ~7% rebound).
const BUTTON_STRETCH_X_PX: f32 = 2.1;
const BUTTON_SQUASH_Y_PX: f32 = 1.35;

/// Proportional uniform inward scale inset for square icon-only buttons (`~91%` at `Md`) and
/// keyboard activations (`Enter`/`Space` with concentric focus ring).
const ICON_ONLY_UNIFORM_INSET_PX: f32 = 1.6;
const KEYBOARD_UNIFORM_INSET_PX: f32 = 1.35;

#[must_use]
fn button_squash_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 540.0,
        damping_ratio: 0.64,
        duration_ms_fallback: 225,
    })
}

#[must_use]
fn button_uniform_press_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 560.0,
        damping_ratio: 0.68,
        duration_ms_fallback: 210,
    })
}

#[must_use]
const fn size_squash_multiplier(size: ControlSize) -> f32 {
    match size {
        ControlSize::Sm => 0.80,
        ControlSize::Md => 1.00,
        ControlSize::Lg => 1.10,
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ButtonColors {
    pub bg: Hsla,
    pub fg: Hsla,
    pub border: Option<(Hsla, f32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ButtonInteraction {
    Disabled,
    Idle,
    Hovered,
    Pressed,
}

#[must_use]
pub(super) fn resolve_button_colors(
    theme: &SkraTheme,
    variant: ButtonVariant,
    interaction: ButtonInteraction,
) -> ButtonColors {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
    let disabled = interaction == ButtonInteraction::Disabled;
    let hovered = interaction == ButtonInteraction::Hovered;
    let pressed = interaction == ButtonInteraction::Pressed;
    let (bg, fg, border) = match variant {
        ButtonVariant::Primary => resolve_primary_colors(theme, hovered, pressed),
        ButtonVariant::Secondary => resolve_secondary_colors(theme, hovered, pressed),
        ButtonVariant::Ghost => resolve_ghost_colors(theme, hovered, pressed),
        ButtonVariant::Destructive => resolve_destructive_colors(theme, hovered, pressed),
    };

    if disabled {
        let dim = if hc { 0.55 } else { 0.42 };
        ButtonColors {
            bg: scale_alpha(bg, dim),
            fg: scale_alpha(fg, dim),
            border: if hc {
                Some((p.outline_variant, 1.0))
            } else {
                border.map(|(c, w)| (scale_alpha(c, dim), w))
            },
        }
    } else {
        ButtonColors { bg, fg, border }
    }
}

#[must_use]
fn resolve_primary_colors(
    theme: &SkraTheme,
    hovered: bool,
    pressed: bool,
) -> (Hsla, Hsla, Option<(Hsla, f32)>) {
    let p = theme.palette;
    let fill = inverted_surface_fill(theme, hovered, pressed);
    (
        fill,
        p.on_primary,
        theme.is_high_contrast.then_some((p.primary, 1.5)),
    )
}

#[must_use]
fn resolve_secondary_colors(
    theme: &SkraTheme,
    hovered: bool,
    pressed: bool,
) -> (Hsla, Hsla, Option<(Hsla, f32)>) {
    let p = theme.palette;
    if theme.is_high_contrast {
        let bg = if pressed {
            p.surface_container_highest
        } else {
            p.surface_container_high
        };
        (bg, p.on_surface, Some((p.outline, 1.25)))
    } else if theme.is_dark {
        let a = if pressed {
            0.158
        } else if hovered {
            0.125
        } else {
            0.085
        };
        (hsla(0.0, 0.0, 1.0, a), p.on_surface, None)
    } else {
        let a = if pressed {
            0.135
        } else if hovered {
            0.102
        } else {
            0.068
        };
        (hsla(0.0, 0.0, 0.0, a), p.on_surface, None)
    }
}

#[must_use]
fn resolve_ghost_colors(
    theme: &SkraTheme,
    hovered: bool,
    pressed: bool,
) -> (Hsla, Hsla, Option<(Hsla, f32)>) {
    let p = theme.palette;
    let bg = if theme.is_dark {
        let a = if pressed {
            0.108
        } else if hovered {
            0.070
        } else {
            0.0
        };
        hsla(0.0, 0.0, 1.0, a)
    } else {
        let a = if pressed {
            0.092
        } else if hovered {
            0.055
        } else {
            0.0
        };
        hsla(0.0, 0.0, 0.0, a)
    };
    let fg = if hovered || pressed {
        p.on_surface
    } else {
        p.on_surface_variant
    };
    let border = (theme.is_high_contrast && (hovered || pressed)).then_some((p.outline, 1.0));
    (bg, fg, border)
}

/// Destructive crimson ramp calibrated to lighten slightly on hover/press while preserving
/// WCAG AA >= 4.5:1 contrast against `#FFFFFF` in every state (Idle, Hover, Press):
/// - Dark:  `#BE2D3E` (5.75:1) -> `#CB3445` (5.05:1) -> `#D63B4B` (4.58:1)
/// - Light: `#B83848` (5.42:1) -> `#C44252` (4.80:1) -> `#CB4757` (4.56:1)
#[must_use]
fn resolve_destructive_colors(
    theme: &SkraTheme,
    hovered: bool,
    pressed: bool,
) -> (Hsla, Hsla, Option<(Hsla, f32)>) {
    let p = theme.palette;
    let fill: Hsla = if theme.is_high_contrast {
        p.error
    } else if theme.is_dark {
        if pressed {
            rgb(0xD6_3B4B).into()
        } else if hovered {
            rgb(0xCB_3445).into()
        } else {
            rgb(0xBE_2D3E).into()
        }
    } else if pressed {
        rgb(0xCB_4757).into()
    } else if hovered {
        rgb(0xC4_4252).into()
    } else {
        rgb(0xB8_3848).into()
    };
    let fg = if theme.is_high_contrast {
        p.on_error
    } else {
        hsla(0.0, 0.0, 1.0, 1.0)
    };
    (
        fill,
        fg,
        theme.is_high_contrast.then_some((p.outline, 1.25)),
    )
}

#[derive(Clone)]
pub(super) struct ButtonContentSpec {
    pub label: Option<SharedString>,
    pub leading_icon: Option<UiIcon>,
    pub trailing_icon: Option<UiIcon>,
    pub variant: ButtonVariant,
    pub size: ControlSize,
}

fn build_button_content(theme: &SkraTheme, spec: &ButtonContentSpec, fg: Hsla) -> gpui_kit::Div {
    let is_icon_only = spec.label.is_none();
    let pad_l = if is_icon_only {
        px(0.0)
    } else if spec.leading_icon.is_some() {
        theme.scaled(spec.size.pad_x_px() - 3.0)
    } else {
        theme.scaled(spec.size.pad_x_px())
    };
    let pad_r = if is_icon_only {
        px(0.0)
    } else if spec.trailing_icon.is_some() {
        theme.scaled(spec.size.pad_x_px() - 3.0)
    } else {
        theme.scaled(spec.size.pad_x_px())
    };
    let weight = match spec.variant {
        ButtonVariant::Primary | ButtonVariant::Destructive => FontWeight::SEMIBOLD,
        ButtonVariant::Secondary | ButtonVariant::Ghost => FontWeight::MEDIUM,
    };

    let mut content = h_flex()
        .min_w_0()
        .max_w_full()
        .items_center()
        .justify_center()
        .gap(theme.scaled(spec.size.gap_px()))
        .h_full()
        .pl(pad_l)
        .pr(pad_r);
    let icon_sz = theme.scaled(spec.size.icon_px());
    let icon_stroke = IconStroke::for_font_weight(weight);
    if let Some(icon) = spec.leading_icon {
        content = content.child(render_icon(icon, icon_sz, icon_stroke, fg));
    }
    if let Some(label) = &spec.label {
        content = content.child(
            div()
                .min_w_0()
                .truncate()
                .text_size(theme.scaled(spec.size.font_size_px()))
                .font_weight(weight)
                .text_color(fg)
                .child(label.clone()),
        );
    }
    if let Some(icon) = spec.trailing_icon {
        content = content.child(render_icon(icon, icon_sz, icon_stroke, fg));
    }
    content
}

pub(super) fn build_animated_button_content(
    theme: &SkraTheme,
    spec: ButtonContentSpec,
    idle_fg: Hsla,
    active_fg: Hsla,
    fg_target: f32,
    playback: SpringPlayback,
) -> AnyElement {
    if idle_fg == active_fg || playback == SpringPlayback::Completed {
        let fg = if fg_target > 0.5 { active_fg } else { idle_fg };
        return build_button_content(theme, &spec, fg).into_any_element();
    }
    let theme_cl = theme.clone();
    div()
        .min_w_0()
        .max_w_full()
        .h_full()
        .with_spring(
            SharedString::new_static("btn-fg"),
            SpringAnimation::new(effects_transition())
                .to(fg_target)
                .with_epsilon(0.005)
                .playback(playback),
            move |el, fg_t: f32| {
                let fg = lerp_rgba(idle_fg, active_fg, fg_t.clamp(0.0, 1.0));
                el.child(build_button_content(&theme_cl, &spec, fg))
            },
        )
        .into_any_element()
}

/// GPU surface animation configuration shared by `SkraButton` and `CloseButton`.
#[derive(Clone, Copy)]
pub(in crate::ui) struct AnimatedSurfaceSpec {
    pub base_style: SquircleStyle,
    pub idle_bg: Hsla,
    pub hover_bg: Hsla,
    pub press_bg: Hsla,
    pub hover_target: f32,
    pub press_target: f32,
    pub impulse_target: f32,
    /// Horizontal inset delta when pressed (negative = squash-stretch outward, positive = uniform inward).
    pub press_inset_x: f32,
    /// Vertical inset delta when pressed (positive = inward).
    pub press_inset_y: f32,
    pub playback: SpringPlayback,
}

pub(in crate::ui) fn build_animated_surface(spec: AnimatedSurfaceSpec) -> AnyElement {
    let has_impulse = spec.press_inset_x.abs() > 0.001 || spec.press_inset_y.abs() > 0.001;
    let static_colors = spec.idle_bg == spec.hover_bg && spec.hover_bg == spec.press_bg;
    if spec.playback == SpringPlayback::Completed || (static_colors && !has_impulse) {
        let bg_h = lerp_rgba(spec.idle_bg, spec.hover_bg, spec.hover_target);
        let bg = lerp_rgba(bg_h, spec.press_bg, spec.press_target);
        let mut styled = spec.base_style;
        styled.fill = Some(bg);
        if has_impulse && spec.impulse_target > 0.002 {
            styled = styled.with_inset_xy(
                px(spec.press_inset_x * spec.impulse_target),
                px(spec.press_inset_y * spec.impulse_target),
            );
        }
        return squircle_canvas(styled)
            .absolute()
            .inset_0()
            .size_full()
            .into_any_element();
    }

    let spring_cfg = if spec.press_inset_x < 0.0 {
        button_squash_spring()
    } else {
        button_uniform_press_spring()
    };

    div()
        .absolute()
        .inset_0()
        .size_full()
        .with_spring(
            SharedString::new_static("btn-bg-h"),
            SpringAnimation::new(effects_transition())
                .to(spec.hover_target)
                .with_epsilon(0.005)
                .playback(spec.playback),
            move |el, h_t: f32| {
                let bg_h = lerp_rgba(spec.idle_bg, spec.hover_bg, h_t.clamp(0.0, 1.0));
                el.child(
                    div().absolute().inset_0().size_full().with_spring(
                        SharedString::new_static("btn-bg-p"),
                        SpringAnimation::new(effects_transition())
                            .to(spec.press_target)
                            .with_epsilon(0.005)
                            .playback(spec.playback),
                        move |inner, p_t: f32| {
                            let bg = lerp_rgba(bg_h, spec.press_bg, p_t.clamp(0.0, 1.0));
                            let mut styled = spec.base_style;
                            styled.fill = Some(bg);
                            if has_impulse {
                                inner.child(
                                    div().absolute().inset_0().size_full().with_spring(
                                        SharedString::new_static("btn-sq"),
                                        SpringAnimation::new(spring_cfg)
                                            .to(spec.impulse_target)
                                            .with_epsilon(0.004)
                                            .playback(spec.playback),
                                        move |sq_el, sq_t: f32| {
                                            let final_style = if sq_t.abs() > 0.002 {
                                                styled.with_inset_xy(
                                                    px(spec.press_inset_x * sq_t),
                                                    px(spec.press_inset_y * sq_t),
                                                )
                                            } else {
                                                styled
                                            };
                                            sq_el.child(
                                                squircle_canvas(final_style)
                                                    .absolute()
                                                    .inset_0()
                                                    .size_full(),
                                            )
                                        },
                                    ),
                                )
                            } else {
                                inner
                                    .child(squircle_canvas(styled).absolute().inset_0().size_full())
                            }
                        },
                    ),
                )
            },
        )
        .into_any_element()
}

pub(super) fn resolve_surface_spec(
    theme: &SkraTheme,
    props: &ButtonProps,
    state: &ButtonInteractionState,
    playback: SpringPlayback,
) -> (AnimatedSurfaceSpec, Hsla, Hsla) {
    let interactive = !props.disabled && props.status.is_idle();
    let hovered = interactive && state.hovered();
    let pressed = interactive && state.pressed();
    let impulse_active = !props.disabled && state.impulse_active();
    let press_visual = pressed || (interactive && impulse_active);

    let resolve = |interaction: ButtonInteraction| {
        resolve_button_colors(
            theme,
            props.variant,
            if props.disabled {
                ButtonInteraction::Disabled
            } else {
                interaction
            },
        )
    };
    let idle_c = resolve(ButtonInteraction::Idle);
    let hover_c = resolve(ButtonInteraction::Hovered);
    let press_c = resolve(ButtonInteraction::Pressed);
    let active_c = resolve(if press_visual {
        ButtonInteraction::Pressed
    } else if hovered {
        ButtonInteraction::Hovered
    } else {
        ButtonInteraction::Idle
    });

    let mut base_style = SquircleStyle::filled(theme.scaled(props.size.radius_px()), idle_c.bg);
    if let Some((bc, bw)) = active_c.border {
        base_style = base_style.with_border(bc, px(bw));
    }
    let animate_press = !props.disabled && !theme.is_high_contrast && !theme.reduced_motion;
    let mult = size_squash_multiplier(props.size);
    let (press_inset_x, press_inset_y) = if !animate_press {
        (0.0, 0.0)
    } else if props.label.is_none() {
        let u = f32::from(theme.scaled(ICON_ONLY_UNIFORM_INSET_PX * mult));
        (u, u)
    } else if state.press_modality() == PressModality::Keyboard {
        let u = f32::from(theme.scaled(KEYBOARD_UNIFORM_INSET_PX * mult));
        (u, u)
    } else {
        (
            -f32::from(theme.scaled(BUTTON_STRETCH_X_PX * mult)),
            f32::from(theme.scaled(BUTTON_SQUASH_Y_PX * mult)),
        )
    };

    let spec = AnimatedSurfaceSpec {
        base_style,
        idle_bg: idle_c.bg,
        hover_bg: hover_c.bg,
        press_bg: press_c.bg,
        hover_target: if hovered { 1.0 } else { 0.0 },
        press_target: if press_visual { 1.0 } else { 0.0 },
        impulse_target: if impulse_active { 1.0 } else { 0.0 },
        press_inset_x,
        press_inset_y,
        playback,
    };
    (spec, idle_c.fg, hover_c.fg)
}
