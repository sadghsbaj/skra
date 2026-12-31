//! Centered asymmetric depth-fade choreography (`Idle -> Loading -> Success -> Idle`) and
//! intact `ScalePop` GPU checkmark confirmation for [`super::skra_button`].

use gpui_kit::component::h_flex;
use gpui_kit::{
    AnimationExt as _, AnyElement, FontWeight, Hsla, IntoElement as _, ParentElement as _,
    SharedString, SpringAnimation, SpringConfig, SpringPlayback, Styled as _, div, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::spring_from_token;
use crate::theme::palette::generated::SpringToken;
use crate::ui::checkmark::{
    CheckmarkMotion, CheckmarkProps, CheckmarkSize, CheckmarkState, checkmark,
};
use crate::ui::spinner::{SpinnerProps, SpinnerSize, SpinnerVariant, spinner};
use crate::ui::{ControlSize, IconStroke};

use super::{ButtonInteractionState, ButtonStatus, ButtonVariant};

/// Crisp, critically-damped dissolve-out spring (`k = 650, ζ = 1.0`, ~75 ms quiet exit).
#[must_use]
fn status_exit_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 650.0,
        damping_ratio: 1.0,
        duration_ms_fallback: 100,
    })
}

/// Silky centered bloom-in spring (`k = 380, ζ = 0.92`, ~155 ms calm arrival, zero bounce).
#[must_use]
fn status_enter_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 380.0,
        damping_ratio: 0.92,
        duration_ms_fallback: 160,
    })
}

#[must_use]
fn smoothstep(u: f32) -> f32 {
    let x = u.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Per-frame visual parameters for one centered status layer.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StatusLayerFrame {
    alpha: f32,
    /// Subtle optical depth scale (`0.72 -> 1.00`) for GPU vectors (`Spinner` enter/exit and
    /// `Checkmark` exit recession).
    vector_scale: f32,
}

/// Single $C^1$-continuous curve shared by exit (`status_exit_spring`) and enter
/// (`status_enter_spring`):
/// - Zero vertical travel (`y = 0` always — rock-solid baseline with zero 1x-DPI pixel stepping).
/// - Outgoing dissolves cleanly in ~70 ms while incoming blooms smoothly across ~65..155 ms,
///   meeting at an ultra-clean ~6% luminance bridge (product `< 0.008`, zero readable letter-on-
///   letter ghosting and zero dead multi-frame blink).
/// - Because the curve depends strictly on `t`, arbitrary mid-flight reversals are guaranteed
///   $C^1$-continuous with zero extra state machine.
#[must_use]
fn status_layer_frame(t: f32, reduced: bool) -> StatusLayerFrame {
    let clamped = t.clamp(0.0, 1.0);
    if reduced {
        return StatusLayerFrame {
            alpha: clamped,
            vector_scale: 1.0,
        };
    }
    let alpha = smoothstep(((clamped - 0.36) / 0.58).clamp(0.0, 1.0));
    let scale_u = smoothstep(((clamped - 0.32) / 0.68).clamp(0.0, 1.0));
    StatusLayerFrame {
        alpha,
        vector_scale: 0.72 + 0.28 * scale_u,
    }
}

pub(super) struct StatusMorphSpec {
    pub status: ButtonStatus,
    pub last_success_label: Option<SharedString>,
    pub variant: ButtonVariant,
    pub size: ControlSize,
    pub is_icon_only: bool,
    pub full_width: bool,
    pub seed_from_idle: bool,
    pub fg: Hsla,
    pub playback: SpringPlayback,
}

fn make_layer_spring(
    entering: bool,
    target: f32,
    seed_from: Option<f32>,
    playback: SpringPlayback,
) -> SpringAnimation<f32> {
    let cfg = if entering {
        status_enter_spring()
    } else {
        status_exit_spring()
    };
    let mut anim = SpringAnimation::new(cfg)
        .to(target)
        .with_epsilon(0.004)
        .playback(playback);
    if let Some(initial) = seed_from {
        anim = anim.from(initial);
    }
    anim
}

fn build_success_layer(
    theme: &SkraTheme,
    state: &ButtonInteractionState,
    spec: &StatusMorphSpec,
    entering: bool,
) -> AnyElement {
    let target: f32 = if entering { 1.0 } else { 0.0 };
    let label = if spec.is_icon_only {
        None
    } else {
        match &spec.status {
            ButtonStatus::Success { label } => label.clone(),
            _ => spec.last_success_label.clone(),
        }
    };
    let reduced = theme.reduced_motion;
    let weight = match spec.variant {
        ButtonVariant::Primary | ButtonVariant::Destructive => FontWeight::SEMIBOLD,
        ButtonVariant::Secondary | ButtonVariant::Ghost => FontWeight::MEDIUM,
    };
    let check_stroke = IconStroke::for_font_weight(weight);
    let check_color = match spec.variant {
        ButtonVariant::Primary | ButtonVariant::Destructive => spec.fg,
        ButtonVariant::Secondary | ButtonVariant::Ghost => theme.palette.success,
    };
    let icon_px = spec.size.icon_px();
    let font_sz = theme.scaled(spec.size.font_size_px());
    let gap = theme.scaled(spec.size.gap_px());
    let pad_l = if label.is_some() {
        theme.scaled(spec.size.pad_x_px() - 3.0)
    } else {
        px(0.0)
    };
    let pad_r = if label.is_some() {
        theme.scaled(spec.size.pad_x_px())
    } else {
        px(0.0)
    };
    let text_fg = spec.fg;
    let st_ok = state.clone();
    let ok_chk_state = state.ok_check_state();
    let theme_ok = theme.clone();
    let animate_check = state.should_animate_ok_check();
    let seed = spec.seed_from_idle.then_some(0.0);

    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .with_spring(
            SharedString::new_static("btn-status-ok"),
            make_layer_spring(entering, target, seed, spec.playback),
            move |el, ok_t: f32| {
                let f = status_layer_frame(ok_t, reduced);
                if f.alpha <= 0.005 {
                    if !entering {
                        st_ok.reset_ok_check_state();
                    }
                    return el;
                }
                // Centered arrival: intact checkmark scales smoothly into focus (`ScalePop`:
                // 0.56 -> 1.00) while `"Saved"` blooms in place; on exit, recedes (`1.00 -> 0.72`).
                let ext_scale = if entering { 1.0 } else { f.vector_scale };
                let chk_props = CheckmarkProps::new("btn-ok-chk", CheckmarkState::Checked)
                    .motion(CheckmarkMotion::ScalePop)
                    .size(CheckmarkSize::Custom(icon_px))
                    .stroke(check_stroke)
                    .color(check_color)
                    .animate_on_mount(animate_check)
                    .scale(ext_scale);
                if label.is_none() {
                    return el.opacity(f.alpha).child(checkmark(
                        &theme_ok,
                        &chk_props,
                        &ok_chk_state,
                    ));
                }
                let mut row = h_flex()
                    .min_w_0()
                    .max_w_full()
                    .pl(pad_l)
                    .pr(pad_r)
                    .items_center()
                    .justify_center()
                    .gap(gap)
                    .child(checkmark(&theme_ok, &chk_props, &ok_chk_state));
                if let Some(lbl) = &label {
                    row = row.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(font_sz)
                            .font_weight(weight)
                            .text_color(text_fg)
                            .child(lbl.clone()),
                    );
                }
                el.opacity(f.alpha).child(row)
            },
        )
        .into_any_element()
}

pub(super) fn wrap_status_morph(
    theme: &SkraTheme,
    state: &ButtonInteractionState,
    spec: &StatusMorphSpec,
    content: AnyElement,
) -> AnyElement {
    let idle_enter = spec.status.is_idle();
    let load_enter = spec.status.is_loading();
    let ok_enter = spec.status.is_success();
    let idle_target: f32 = if idle_enter { 1.0 } else { 0.0 };
    let load_target: f32 = if load_enter { 1.0 } else { 0.0 };
    let spinner_sz = match spec.size {
        ControlSize::Sm => SpinnerSize::Sm,
        ControlSize::Md | ControlSize::Lg => SpinnerSize::Md,
    };
    let reduced = theme.reduced_motion;
    let theme_cl = theme.clone();
    let spinner_color = spec.fg;

    let content_layer = div()
        .relative()
        .min_w_0()
        .max_w_full()
        .h_full()
        .child(content)
        .with_spring(
            SharedString::new_static("btn-status-idle"),
            make_layer_spring(
                idle_enter,
                idle_target,
                spec.seed_from_idle.then_some(1.0),
                spec.playback,
            ),
            move |el, t: f32| {
                let f = status_layer_frame(t, reduced);
                el.opacity(f.alpha)
            },
        );

    let spinner_layer = div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .with_spring(
            SharedString::new_static("btn-status-load"),
            make_layer_spring(
                load_enter,
                load_target,
                spec.seed_from_idle.then_some(0.0),
                spec.playback,
            ),
            move |el, t: f32| {
                let f = status_layer_frame(t, reduced);
                if f.alpha <= 0.005 {
                    el
                } else {
                    el.opacity(f.alpha).child(spinner(
                        &theme_cl,
                        &SpinnerProps::new(SharedString::new_static("btn-load-spin"))
                            .variant(SpinnerVariant::Comet)
                            .size(spinner_sz)
                            .color(spinner_color)
                            .scale(f.vector_scale),
                    ))
                }
            },
        );

    let success_layer = build_success_layer(theme, state, spec, ok_enter);

    let min_slot_w = theme.scaled(spec.size.height_px());
    let mut slot = div()
        .relative()
        .min_w(min_slot_w)
        .max_w_full()
        .h_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .child(content_layer)
        .child(spinner_layer)
        .child(success_layer);
    if spec.full_width {
        slot = slot.w_full();
    }
    slot.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centered_depth_fade_has_whisper_handover_zero_mud_and_clean_vector_scale() {
        let mut s_out = gpui_kit::SpringState {
            position: 1.0,
            velocity: 0.0,
        };
        let mut s_in = gpui_kit::SpringState {
            position: 0.0,
            velocity: 0.0,
        };
        let exit_cfg = status_exit_spring();
        let enter_cfg = status_enter_spring();
        let mut min_sum = f32::INFINITY;
        let mut max_prod = 0.0_f32;

        for _ in 0..30 {
            s_out = exit_cfg.step(s_out, 0.0, 1.0 / 120.0);
            s_in = enter_cfg.step(s_in, 1.0, 1.0 / 120.0);
            let f_out = status_layer_frame(s_out.position, false);
            let f_in = status_layer_frame(s_in.position, false);
            max_prod = max_prod.max(f_out.alpha * f_in.alpha);
            min_sum = min_sum.min(f_out.alpha + f_in.alpha);
        }

        assert!(
            max_prod <= 0.01,
            "muddy overlap product too high: {max_prod}"
        );
        assert!(min_sum >= 0.08, "empty blink sum too low: {min_sum}");

        // Settled frame reaches full opacity and exact 1.0 vector scale.
        let rest = status_layer_frame(1.0, false);
        assert!((rest.alpha - 1.0).abs() < f32::EPSILON);
        assert!((rest.vector_scale - 1.0).abs() < f32::EPSILON);

        // Hidden frame is fully invisible and retracted to minimum depth scale.
        let hidden = status_layer_frame(0.0, false);
        assert_eq!(hidden.alpha, 0.0);
        assert!((hidden.vector_scale - 0.72).abs() < f32::EPSILON);

        // Reduced motion uses linear opacity fade with zero scale change.
        let red = status_layer_frame(0.5, true);
        assert!((red.alpha - 0.5).abs() < f32::EPSILON);
        assert!((red.vector_scale - 1.0).abs() < f32::EPSILON);
    }
}
