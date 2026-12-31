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
use crate::ui::checkmark::{CheckmarkProps, CheckmarkSize, CheckmarkState, checkmark};
use crate::ui::spinner::{SpinnerProps, SpinnerSize, SpinnerVariant, spinner};
use crate::ui::{ControlSize, IconStroke};

use super::{ButtonInteractionState, ButtonStatus, ButtonVariant, LayerRollState};

const LAYER_IDLE: usize = 0;
const LAYER_LOAD: usize = 1;
const LAYER_OK: usize = 2;

/// Snappy, critically-damped precision spring for status slot rolls (`k = 500, ζ = 0.95`,
/// ~175 ms). Combined with the `0.90` landing window in [`slot_roll_frame`], every integer pixel
/// step decelerates monotonically (`20 -> 20 -> 25 -> 25 -> 28 ms`) with zero late 1-px tail pop.
#[must_use]
fn button_loading_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 500.0,
        damping_ratio: 0.95,
        duration_ms_fallback: 175,
    })
}

#[must_use]
const fn slot_roll_travel_px(size: ControlSize) -> f32 {
    match size {
        ControlSize::Sm => 5.0,
        ControlSize::Md => 6.0,
        ControlSize::Lg => 7.0,
    }
}

/// Computes `(alpha, y_offset_px)` for a continuous precision slot roll with exact $C^0$
/// continuity and zero subpixel/integer-rounding tail snap:
/// - `Entering` / `Settled`: glides along `+travel_px -> 0` over `[0.0..0.90]` so `y_px` lands at
///   exact `0.0` while the spring still has momentum (eliminating Taffy's late 1-px rounding pop),
///   fading in across `[0.18..0.80]`.
/// - `ExitingUp`: glides upward `0 -> -travel_px` and fades out completely over the first `50%`
///   of exit travel (`t: 1.0 -> 0.50`); if re-entered before disappearing, reverses smoothly down
///   along the same upward curve with zero jump.
#[must_use]
fn slot_roll_frame(
    t: f32,
    roll_state: LayerRollState,
    travel_px: f32,
    reduced: bool,
) -> (f32, f32) {
    let clamped = t.clamp(0.0, 1.0);
    if reduced {
        return (clamped, 0.0);
    }
    match roll_state {
        LayerRollState::Entering | LayerRollState::Settled => {
            let alpha = ((clamped - 0.18) / 0.62).clamp(0.0, 1.0);
            let y_u = (clamped / 0.90).clamp(0.0, 1.0);
            let y_px = (1.0 - y_u) * travel_px;
            (alpha, y_px)
        }
        LayerRollState::ExitingUp => {
            let exit_p = ((1.0 - clamped) / 0.50).clamp(0.0, 1.0);
            let alpha = (1.0 - exit_p).clamp(0.0, 1.0);
            let y_px = -exit_p * travel_px;
            (alpha, y_px)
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
    target: f32,
    seed_from: Option<f32>,
    playback: SpringPlayback,
) -> SpringAnimation<f32> {
    let mut anim = SpringAnimation::new(button_loading_spring())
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
    let animate_ok_check = state.ok_check_animates();
    let theme_ok = theme.clone();
    let seed = spec.seed_from_idle.then_some(0.0);

    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .with_spring(
            SharedString::new_static("btn-status-ok"),
            make_layer_spring(target, seed, spec.playback),
            move |el, ok_t: f32| {
                let roll = st_ok.advance_layer_roll(LAYER_OK, ok_t, entering);
                let (alpha, y_px) = slot_roll_frame(ok_t, roll, travel, reduced);
                if alpha <= 0.005 {
                    if !entering {
                        st_ok.reset_ok_check_state();
                    }
                    return el;
                }
                let chk_props = CheckmarkProps::new("btn-ok-chk", CheckmarkState::Checked)
                    .size(CheckmarkSize::Custom(icon_px))
                    .stroke(check_stroke)
                    .color(check_color)
                    .animate_on_mount(entering && animate_ok_check);
                let mut row = h_flex()
                    .relative()
                    .top(px(y_px))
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
                el.opacity(alpha).child(row)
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
                idle_target,
                spec.seed_from_idle.then_some(1.0),
                spec.playback,
            ),
            move |el, t: f32| {
                let roll = st_idle.advance_layer_roll(LAYER_IDLE, t, idle_enter);
                let (alpha, y_px) = slot_roll_frame(t, roll, travel, reduced);
                el.top(px(y_px)).opacity(alpha)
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
                load_target,
                spec.seed_from_idle.then_some(0.0),
                spec.playback,
            ),
            move |el, t: f32| {
                let roll = st_load.advance_layer_roll(LAYER_LOAD, t, load_enter);
                let (alpha, y_px) = slot_roll_frame(t, roll, travel, reduced);
                if alpha <= 0.005 {
                    el
                } else {
                    el.opacity(alpha).child(
                        div().relative().top(px(y_px)).child(spinner(
                            &theme_cl,
                            &SpinnerProps::new(SharedString::new_static("btn-load-spin"))
                                .variant(SpinnerVariant::Comet)
                                .size(spinner_sz)
                                .color(spinner_color),
                        )),
                    )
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
    fn slot_roll_frame_is_continuous_on_mid_entry_and_mid_exit_reversals() {
        let st = ButtonInteractionState::new();
        let travel = 7.0;

        // Mid-entry reversal stays in `Entering` (no vertical/alpha teleport).
        let r_in = st.advance_layer_roll(LAYER_OK, 0.55, true);
        let r_abort = st.advance_layer_roll(LAYER_OK, 0.55, false);
        assert_eq!(r_in, LayerRollState::Entering);
        assert_eq!(r_abort, LayerRollState::Entering);
        assert_eq!(
            slot_roll_frame(0.55, r_in, travel, false),
            slot_roll_frame(0.55, r_abort, travel, false)
        );

        // Settled layer exits upward; mid-exit re-entry at t = 0.65 stays on the same upward
        // curve (`ExitingUp`) so reversing before disappearing has zero jump.
        assert_eq!(
            st.advance_layer_roll(LAYER_OK, 1.0, true),
            LayerRollState::Settled
        );
        let r_exit = st.advance_layer_roll(LAYER_OK, 0.65, false);
        let r_reenter = st.advance_layer_roll(LAYER_OK, 0.65, true);
        assert_eq!(r_exit, LayerRollState::ExitingUp);
        assert_eq!(r_reenter, LayerRollState::ExitingUp);
        let (a_exit, y_exit) = slot_roll_frame(0.65, r_exit, travel, false);
        let (a_re, y_re) = slot_roll_frame(0.65, r_reenter, travel, false);
        assert!(y_exit < 0.0);
        assert!((y_exit - y_re).abs() < f32::EPSILON);
        assert!((a_exit - a_re).abs() < f32::EPSILON);

        // Lands cleanly at exact y = 0.0 and alpha = 1.0 by t = 0.90 (zero late 1-px tail pop).
        let (a_land, y_land) = slot_roll_frame(0.90, LayerRollState::Entering, travel, false);
        assert!((a_land - 1.0).abs() < f32::EPSILON && y_land.abs() < f32::EPSILON);

        // Across `(0.18, 0.50]`, stays in `ExitingUp` with `alpha == 0.0` (zero phantom flash!),
        // then hands back to `Entering` at `t <= 0.18` where `Entering` is also `alpha == 0.0`.
        for t in [0.50_f32, 0.35, 0.19] {
            let r = st.advance_layer_roll(LAYER_OK, t, false);
            assert_eq!(r, LayerRollState::ExitingUp);
            assert_eq!(slot_roll_frame(t, r, travel, false).0, 0.0);
        }
        let r_reset = st.advance_layer_roll(LAYER_OK, 0.18, false);
        assert_eq!(r_reset, LayerRollState::Entering);
        assert_eq!(slot_roll_frame(0.18, r_reset, travel, false).0, 0.0);

        let (a_red, y_red) = slot_roll_frame(0.5, LayerRollState::ExitingUp, travel, true);
        assert!((a_red - 0.5).abs() < f32::EPSILON && y_red.abs() < f32::EPSILON);
    }
}
