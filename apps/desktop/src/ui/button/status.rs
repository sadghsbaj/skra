//! One-way upward precision slot-roll morph (`Idle -> Loading -> Success -> Idle`) and
//! progressive GPU checkmark animation for [`super::skra_button`].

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

use super::{ButtonInteractionState, ButtonStatus, ButtonVariant, LayerRollState};

const LAYER_IDLE: usize = 0;
const LAYER_LOAD: usize = 1;
const LAYER_OK: usize = 2;

/// Crisp, critically-damped lift-out spring (`k = 560, ζ = 1.0`, ~84 ms clear, zero undershoot).
#[must_use]
fn slot_exit_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 560.0,
        damping_ratio: 1.0,
        duration_ms_fallback: 120,
    })
}

/// Silky entrance spring (`k = 350, ζ = 0.92`, ~190 ms glide, monotonically decelerating pixel
/// steps at 1x DPI with zero late 1-px tail pop).
#[must_use]
fn slot_enter_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 350.0,
        damping_ratio: 0.92,
        duration_ms_fallback: 190,
    })
}

#[must_use]
const fn slot_roll_travel_px(size: ControlSize) -> f32 {
    match size {
        ControlSize::Sm => 9.0,
        ControlSize::Md => 11.0,
        ControlSize::Lg => 13.0,
    }
}

#[must_use]
fn smoothstep(u: f32) -> f32 {
    let x = u.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Per-frame visual parameters for one slot-roll layer.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SlotFrame {
    alpha: f32,
    y_px: f32,
    /// Subtle optical depth scale for GPU vector layers (e.g. `Spinner`: `0.84 -> 1.00 -> 0.86`).
    vector_scale: f32,
}

/// Computes `(alpha, y_px, vector_scale)` for an asymmetric whisper-handover slot roll:
/// - `ExitingUp` (`t: 1.0 -> 0.0`, `slot_exit_spring`): clears `0 -> -travel_px` with `smoothstep`
///   dissolve across `[1.0..0.40]` (~84 ms), contracting vector scale `1.00 -> 0.86`.
/// - `Entering` / `Settled` (`t: 0.0 -> 1.0`, `slot_enter_spring`): enters across `[0.24..0.94]`
///   (~50..190 ms) with zero-slope `smoothstep` opacity bloom (no 1-frame pop, <2% handover
///   product, ~16 px vertical separation at handover, zero empty-button blink), expanding vector
///   scale `0.84 -> 1.00`.
#[must_use]
fn slot_roll_frame(t: f32, roll_state: LayerRollState, travel_px: f32, reduced: bool) -> SlotFrame {
    let clamped = t.clamp(0.0, 1.0);
    if reduced {
        return SlotFrame {
            alpha: clamped,
            y_px: 0.0,
            vector_scale: 1.0,
        };
    }
    match roll_state {
        LayerRollState::Entering | LayerRollState::Settled => {
            let in_u = ((clamped - 0.24) / 0.70).clamp(0.0, 1.0);
            let alpha = smoothstep(in_u / 0.75);
            let y_px = (1.0 - in_u) * travel_px;
            let vector_scale = 0.84 + 0.16 * smoothstep(in_u);
            SlotFrame {
                alpha,
                y_px,
                vector_scale,
            }
        }
        LayerRollState::ExitingUp => {
            let exit_u = ((1.0 - clamped) / 0.60).clamp(0.0, 1.0);
            let eased = smoothstep(exit_u);
            let alpha = 1.0 - eased;
            let y_px = -exit_u * travel_px;
            let vector_scale = 1.0 - 0.14 * eased;
            SlotFrame {
                alpha,
                y_px,
                vector_scale,
            }
        }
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
        slot_enter_spring()
    } else {
        slot_exit_spring()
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
    let reduced = theme.reduced_motion;
    let target: f32 = if entering { 1.0 } else { 0.0 };
    let travel = f32::from(theme.scaled(slot_roll_travel_px(spec.size)));
    let label = if spec.is_icon_only {
        None
    } else {
        spec.last_success_label.clone()
    };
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
                let roll = st_ok.advance_layer_roll(LAYER_OK, ok_t, entering);
                let f = slot_roll_frame(ok_t, roll, travel, reduced);
                if f.alpha <= 0.005 {
                    if !entering {
                        st_ok.reset_ok_check_state();
                    }
                    return el;
                }
                // Inside cycling button states, the intact checkmark scales cleanly into place
                // (`ScalePop`: 0.56 -> 1.00) in rhythm with the rising row, and gently contracts
                // (`f.vector_scale`: 1.00 -> 0.86) on upward exit.
                let ext_scale = if entering { 1.0 } else { f.vector_scale };
                let mut chk_props = CheckmarkProps::new("btn-ok-chk", CheckmarkState::Checked)
                    .motion(CheckmarkMotion::ScalePop)
                    .size(CheckmarkSize::Custom(icon_px))
                    .stroke(check_stroke)
                    .color(check_color)
                    .animate_on_mount(animate_check)
                    .scale(ext_scale);
                if label.is_none() {
                    // Icon-only Success glides subpixel-smoothly inside the GPU canvas (like Spinner).
                    chk_props = chk_props.y_offset_px(f.y_px);
                    return el.opacity(f.alpha).child(checkmark(
                        &theme_ok,
                        &chk_props,
                        &ok_chk_state,
                    ));
                }
                let mut row = h_flex()
                    .relative()
                    .top(px(f.y_px))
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
    let travel = f32::from(theme.scaled(slot_roll_travel_px(spec.size)));
    let theme_cl = theme.clone();
    let spinner_color = spec.fg;
    let st_idle = state.clone();
    let st_load = state.clone();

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
                let roll = st_idle.advance_layer_roll(LAYER_IDLE, t, idle_enter);
                let f = slot_roll_frame(t, roll, travel, reduced);
                el.top(px(f.y_px)).opacity(f.alpha)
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
                let roll = st_load.advance_layer_roll(LAYER_LOAD, t, load_enter);
                let f = slot_roll_frame(t, roll, travel, reduced);
                if f.alpha <= 0.005 {
                    el
                } else {
                    el.opacity(f.alpha).child(spinner(
                        &theme_cl,
                        &SpinnerProps::new(SharedString::new_static("btn-load-spin"))
                            .variant(SpinnerVariant::Comet)
                            .size(spinner_sz)
                            .color(spinner_color)
                            .y_offset_px(f.y_px)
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
    fn slot_roll_frame_is_continuous_with_whisper_handover_and_zero_tail_pop() {
        let st = ButtonInteractionState::new();
        let travel = 10.0;

        // Mid-entry reversal stays in `Entering` (no vertical/alpha teleport).
        let r_in = st.advance_layer_roll(LAYER_OK, 0.55, true);
        let r_abort = st.advance_layer_roll(LAYER_OK, 0.55, false);
        assert_eq!(r_in, LayerRollState::Entering);
        assert_eq!(r_abort, LayerRollState::Entering);
        assert_eq!(
            slot_roll_frame(0.55, r_in, travel, false),
            slot_roll_frame(0.55, r_abort, travel, false)
        );

        // Whisper handover: across the dual-spring transition, no muddy double exposure
        // (`a_out * a_in <= 0.03`) and no empty-button blink (`a_out + a_in >= 0.20`).
        let mut s_out = gpui_kit::SpringState {
            position: 1.0,
            velocity: 0.0,
        };
        let mut s_in = gpui_kit::SpringState {
            position: 0.0,
            velocity: 0.0,
        };
        let exit_cfg = slot_exit_spring();
        let enter_cfg = slot_enter_spring();
        for _ in 0..30 {
            s_out = exit_cfg.step(s_out, 0.0, 1.0 / 120.0);
            s_in = enter_cfg.step(s_in, 1.0, 1.0 / 120.0);
            let f_out = slot_roll_frame(s_out.position, LayerRollState::ExitingUp, travel, false);
            let f_in = slot_roll_frame(s_in.position, LayerRollState::Entering, travel, false);
            assert!(
                f_out.alpha * f_in.alpha <= 0.03,
                "muddy overlap: out={}, in={}",
                f_out.alpha,
                f_in.alpha
            );
            assert!(
                f_out.alpha + f_in.alpha >= 0.20,
                "empty blink: out={}, in={}",
                f_out.alpha,
                f_in.alpha
            );
        }

        // Lands cleanly at exact y = 0.0 and alpha = 1.0 by t = 0.94 (zero late 1-px tail pop).
        let f_land = slot_roll_frame(0.94, LayerRollState::Entering, travel, false);
        assert!((f_land.alpha - 1.0).abs() < f32::EPSILON && f_land.y_px.abs() < f32::EPSILON);

        // Settled layer exits upward; mid-exit re-entry at t = 0.80 stays on `ExitingUp`.
        assert_eq!(
            st.advance_layer_roll(LAYER_OK, 1.0, true),
            LayerRollState::Settled
        );
        let r_exit = st.advance_layer_roll(LAYER_OK, 0.80, false);
        let r_reenter = st.advance_layer_roll(LAYER_OK, 0.80, true);
        assert_eq!(r_exit, LayerRollState::ExitingUp);
        assert_eq!(r_reenter, LayerRollState::ExitingUp);
        let f_exit = slot_roll_frame(0.80, r_exit, travel, false);
        let f_re = slot_roll_frame(0.80, r_reenter, travel, false);
        assert!(f_exit.y_px < 0.0);
        assert_eq!(f_exit, f_re);

        // Across `(0.24, 0.40]`, stays in `ExitingUp` with `alpha == 0.0` (zero phantom flash!),
        // then hands back to `Entering` at `t <= 0.24` where `Entering` is also `alpha == 0.0`.
        for t in [0.40_f32, 0.30, 0.25] {
            let r = st.advance_layer_roll(LAYER_OK, t, false);
            assert_eq!(r, LayerRollState::ExitingUp);
            assert_eq!(slot_roll_frame(t, r, travel, false).alpha, 0.0);
        }
        let r_reset = st.advance_layer_roll(LAYER_OK, 0.24, false);
        assert_eq!(r_reset, LayerRollState::Entering);
        assert_eq!(slot_roll_frame(0.24, r_reset, travel, false).alpha, 0.0);

        let f_red = slot_roll_frame(0.5, LayerRollState::ExitingUp, travel, true);
        assert!((f_red.alpha - 0.5).abs() < f32::EPSILON && f_red.y_px.abs() < f32::EPSILON);
    }
}
