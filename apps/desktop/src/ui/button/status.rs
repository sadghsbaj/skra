//! One-way upward precision slot-roll morph (`Idle -> Loading -> Success -> Idle`) and
//! progressive GPU checkmark animation for [`super::skra_button`].

use gpui_kit::component::h_flex;
use gpui_kit::{
    AnimationExt as _, AnyElement, FontWeight, Hsla, IntoElement as _, LineCap, LineJoin,
    ParentElement as _, PathBuilder, PathStyle, SharedString, SpringAnimation, SpringConfig,
    SpringPlayback, StrokeOptions, Styled as _, canvas, div, point, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::spring_from_token;
use crate::theme::palette::generated::SpringToken;
use crate::ui::ControlSize;
use crate::ui::spinner::{SpinnerProps, SpinnerSize, SpinnerVariant, spinner};

use super::{ButtonInteractionState, ButtonStatus, ButtonVariant};

const LAYER_IDLE: usize = 0;
const LAYER_LOAD: usize = 1;
const LAYER_OK: usize = 2;

/// Critically-damped smooth spatial-roll spring for status transitions (`k = 360, ζ = 0.96`,
/// ~225 ms, zero bounce, interruptible in every direction without position teleports).
#[must_use]
fn button_loading_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 360.0,
        damping_ratio: 0.96,
        duration_ms_fallback: 225,
    })
}

#[must_use]
const fn slot_roll_travel_px(size: ControlSize) -> f32 {
    match size {
        ControlSize::Sm => 5.5,
        ControlSize::Md => 7.0,
        ControlSize::Lg => 8.0,
    }
}

/// Computes `(alpha, y_offset_px)` for a continuous precision slot roll:
/// - Entering (`t: 0 -> 1`): glides smoothly from `+travel_px` below into `0`, fading in over
///   `[0.24..0.88]` so the last `~12%` of travel settles at full opacity.
/// - Exiting after reaching settled visibility (`exit_upward == true`, `t: 1 -> 0`): glides
///   upward from `0` to `-travel_px`, fading out rapidly over the first `52%` of travel.
/// - Interrupted mid-entry (`exit_upward == false`): smoothly retracts along the entry curve
///   (`+travel_px`) with zero vertical teleport or alpha jump.
#[must_use]
fn slot_roll_frame(
    t: f32,
    entering: bool,
    exit_upward: bool,
    travel_px: f32,
    reduced: bool,
) -> (f32, f32) {
    let clamped = t.clamp(0.0, 1.0);
    if reduced {
        return (clamped, 0.0);
    }
    if entering || !exit_upward {
        let alpha = ((clamped - 0.24) / 0.64).clamp(0.0, 1.0);
        let y_px = (1.0 - clamped) * travel_px;
        (alpha, y_px)
    } else {
        let exit_p = 1.0 - clamped;
        let alpha = (1.0 - exit_p / 0.52).clamp(0.0, 1.0);
        let y_px = -exit_p * travel_px;
        (alpha, y_px)
    }
}

/// Paints a crisp rounded checkmark drawn progressively along `draw_t` in `[0.0, 1.0]`.
fn paint_animated_check(
    box_sz: gpui_kit::Pixels,
    stroke_px: f32,
    color: Hsla,
    draw_t: f32,
) -> AnyElement {
    let p_draw = draw_t.clamp(0.0, 1.0);
    div()
        .w(box_sz)
        .h(box_sz)
        .flex_shrink_0()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _cx| {
                    let w = f32::from(bounds.size.width);
                    let h = f32::from(bounds.size.height);
                    if !w.is_finite() || !h.is_finite() || w <= 2.0 || h <= 2.0 || p_draw <= 0.01 {
                        return;
                    }
                    let ox = f32::from(bounds.origin.x);
                    let oy = f32::from(bounds.origin.y);
                    let p0 = (ox + w * 0.19, oy + h * 0.53);
                    let p1 = (ox + w * 0.41, oy + h * 0.75);
                    let p2 = (ox + w * 0.82, oy + h * 0.28);

                    // Split path length ~34% first leg, ~66% second leg for constant tip velocity.
                    let mut pb = PathBuilder::stroke(px(stroke_px)).with_style(PathStyle::Stroke(
                        StrokeOptions {
                            line_width: stroke_px,
                            line_cap: LineCap::Round,
                            line_join: LineJoin::Round,
                            ..Default::default()
                        },
                    ));
                    pb.move_to(point(px(p0.0), px(p0.1)));
                    if p_draw <= 0.34 {
                        let u = p_draw / 0.34;
                        pb.line_to(point(
                            px(p0.0 + (p1.0 - p0.0) * u),
                            px(p0.1 + (p1.1 - p0.1) * u),
                        ));
                    } else {
                        let u = ((p_draw - 0.34) / 0.66).clamp(0.0, 1.0);
                        pb.line_to(point(px(p1.0), px(p1.1)));
                        pb.line_to(point(
                            px(p1.0 + (p2.0 - p1.0) * u),
                            px(p1.1 + (p2.1 - p1.1) * u),
                        ));
                    }
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, color);
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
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
    let check_stroke = f32::from(theme.scaled(match weight {
        FontWeight::SEMIBOLD => 2.5,
        _ => 2.25,
    }));
    let check_color = match spec.variant {
        ButtonVariant::Primary | ButtonVariant::Destructive => spec.fg,
        ButtonVariant::Secondary | ButtonVariant::Ghost => theme.palette.success,
    };
    let icon_sz = theme.scaled(spec.size.icon_px());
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
                st_ok.mark_layer_progress(LAYER_OK, ok_t);
                let exit_up = st_ok.layer_settled(LAYER_OK);
                let (alpha, y_px) = slot_roll_frame(ok_t, entering, exit_up, travel, reduced);
                if alpha <= 0.005 {
                    return el;
                }
                let draw_t = if reduced || !entering {
                    1.0
                } else {
                    ((ok_t.clamp(0.0, 1.0) - 0.26) / 0.74).clamp(0.0, 1.0)
                };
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
                    .child(paint_animated_check(
                        icon_sz,
                        check_stroke,
                        check_color,
                        draw_t,
                    ));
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
                st_idle.mark_layer_progress(LAYER_IDLE, t);
                let exit_up = st_idle.layer_settled(LAYER_IDLE);
                let (alpha, y_px) = slot_roll_frame(t, idle_enter, exit_up, travel, reduced);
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
                st_load.mark_layer_progress(LAYER_LOAD, t);
                let exit_up = st_load.layer_settled(LAYER_LOAD);
                let (alpha, y_px) = slot_roll_frame(t, load_enter, exit_up, travel, reduced);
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
    fn slot_roll_frame_is_continuous_on_mid_flight_interruption() {
        let travel = 7.0;
        let t = 0.55;
        let (a_enter, y_enter) = slot_roll_frame(t, true, false, travel, false);
        let (a_abort, y_abort) = slot_roll_frame(t, false, false, travel, false);
        assert!((a_enter - a_abort).abs() < 1e-6);
        assert!((y_enter - y_abort).abs() < 1e-6);
        assert!(y_enter > 0.0);

        // Settled exit moves cleanly upward (-y) and vanishes before top clip.
        let (a_mid, y_mid) = slot_roll_frame(0.70, false, true, travel, false);
        assert!(y_mid < 0.0);
        assert!(a_mid > 0.0 && a_mid < 1.0);
        let (a_gone, _) = slot_roll_frame(0.45, false, true, travel, false);
        assert_eq!(a_gone, 0.0);

        // Reduced motion disables vertical travel completely.
        let (a_red, y_red) = slot_roll_frame(0.5, true, true, travel, true);
        assert_eq!(a_red, 0.5);
        assert_eq!(y_red, 0.0);
    }
}
