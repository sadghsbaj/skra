//! Modern iOS-inspired `Switch` primitive with a horizontally stretched squircle thumb.
//!
//! - Track: `48 × 28 px`, `r = 9.8 px` (`n = 4.0`).
//! - Thumb: `26 × 22 px` (`r = 6.8 px`, wider than tall!) stretching `+4 px` inward to
//!   `30 × 22 px` while pressed, settling smoothly via `motion::spatial_control()`.
//! - Neutral Inverted colors: Light `#121315` On track + `#FFFFFF` thumb; Dark `#F4F3F1` On
//!   track + `#141518` lifted obsidian thumb (Off thumb calm `#CBCAC7` so On pops cleanly).

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    AnimationExt as _, AnimationPhase, App, ClickEvent, ElementId, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, SharedString,
    SpringAnimation, SpringPlayback, StatefulInteractiveElement as _, Styled as _, Window, div,
    hsla, px, rgb,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{effects_transition, spatial_control};
use crate::theme::squircle::{
    ShadowElevation, SquircleStyle, lerp_rgba, scale_alpha, squircle_box,
};
use crate::ui::{focus_ring_overlay_custom, inverted_surface_fill, is_focus_visible};

/// Interactive hover/press state for a [`switch`] instance.
#[derive(Clone, Debug, Default)]
pub struct SwitchUiState {
    hovered: Rc<Cell<bool>>,
    pressed: Rc<Cell<bool>>,
}

impl SwitchUiState {
    /// Creates a new [`SwitchUiState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Clone, Copy)]
struct SwitchPalette {
    track_bg: Hsla,
    track_border: Option<(Hsla, f32)>,
    thumb_bg: Hsla,
    thumb_shadow: Option<Hsla>,
    thumb_border: Option<(Hsla, f32)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SwitchInteraction {
    Disabled,
    Idle,
    Hovered,
    Pressed,
}

#[must_use]
fn resolve_switch_triad(
    theme: &SkraTheme,
    checked: bool,
    disabled: bool,
) -> (SwitchPalette, SwitchPalette, SwitchPalette) {
    let base = if disabled {
        SwitchInteraction::Disabled
    } else {
        SwitchInteraction::Idle
    };
    (
        resolve_switch_palette(theme, checked, base),
        resolve_switch_palette(theme, checked, SwitchInteraction::Hovered),
        resolve_switch_palette(theme, checked, SwitchInteraction::Pressed),
    )
}

#[must_use]
fn resolve_switch_palette(
    theme: &SkraTheme,
    checked: bool,
    interaction: SwitchInteraction,
) -> SwitchPalette {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
    let dark = theme.is_dark;
    let disabled = interaction == SwitchInteraction::Disabled;
    let hovered = interaction == SwitchInteraction::Hovered;
    let pressed = interaction == SwitchInteraction::Pressed;
    let dim = if disabled {
        if hc { 0.55 } else { 0.42 }
    } else {
        1.0
    };

    if hc {
        let track = if checked { p.primary } else { p.surface };
        let thumb = if checked {
            p.on_primary
        } else {
            p.on_surface_variant
        };
        return SwitchPalette {
            track_bg: scale_alpha(track, dim),
            track_border: Some((p.outline, 1.5)),
            thumb_bg: scale_alpha(thumb, dim),
            thumb_shadow: None,
            thumb_border: Some((p.outline, 1.0)),
        };
    }

    if dark {
        let track = if checked {
            inverted_surface_fill(theme, hovered, pressed)
        } else {
            let a = match interaction {
                SwitchInteraction::Pressed => 0.23,
                SwitchInteraction::Hovered => 0.18,
                SwitchInteraction::Idle | SwitchInteraction::Disabled => 0.13,
            };
            hsla(0.0, 0.0, 1.0, a)
        };
        let thumb: Hsla = if checked {
            rgb(0x14_1518).into()
        } else {
            rgb(0xCB_CAC7).into()
        };
        SwitchPalette {
            track_bg: scale_alpha(track, dim),
            track_border: None,
            thumb_bg: scale_alpha(thumb, dim),
            thumb_shadow: (!checked).then_some(hsla(0.0, 0.0, 0.0, 0.42)),
            thumb_border: checked.then_some((hsla(0.0, 0.0, 1.0, 0.08), 0.5)),
        }
    } else {
        let track = if checked {
            inverted_surface_fill(theme, hovered, pressed)
        } else {
            let a = match interaction {
                SwitchInteraction::Pressed => 0.24,
                SwitchInteraction::Hovered => 0.195,
                SwitchInteraction::Idle | SwitchInteraction::Disabled => 0.145,
            };
            hsla(0.0, 0.0, 0.0, a)
        };
        let shadow_a = if checked { 0.24 } else { 0.15 };
        SwitchPalette {
            track_bg: scale_alpha(track, dim),
            track_border: None,
            thumb_bg: scale_alpha(p.surface_bright, dim),
            thumb_shadow: Some(hsla(0.0, 0.0, 0.0, shadow_a)),
            thumb_border: None,
        }
    }
}

/// Configuration for [`switch`].
pub struct SwitchProps {
    /// Stable GPUI ID prefix.
    pub id: &'static str,
    /// Current on/off state.
    pub checked: bool,
    /// Optional trailing label.
    pub label: Option<SharedString>,
    /// Whether interaction is disabled.
    pub disabled: bool,
    /// Optional keyboard [`FocusHandle`].
    pub focus_handle: Option<FocusHandle>,
}

#[must_use]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn build_switch_track(
    theme: &SkraTheme,
    props: &SwitchProps,
    hovered: bool,
    pressed: bool,
    window: &Window,
) -> gpui_kit::Div {
    let (off_idle, off_hover, off_press) = resolve_switch_triad(theme, false, props.disabled);
    let (on_idle, on_hover, on_press) = resolve_switch_triad(theme, true, props.disabled);
    let show_focus = !props.disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| is_focus_visible(fh, window));
    let fx_playback = if props.disabled || theme.reduced_motion || theme.is_high_contrast {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let theme_copy = theme.clone();
    let checked = props.checked;
    let state_id = SharedString::from(format!("{}-phase", props.id));
    let press_id = SharedString::from(format!("{}-press", props.id));
    let hover_id = SharedString::from(format!("{}-hover", props.id));
    let hover_target: f32 = if hovered { 1.0 } else { 0.0 };

    let animated = div()
        .relative()
        .w(theme.scaled(40.0))
        .h(theme.scaled(22.0))
        .flex_shrink_0()
        .with_spring(
            state_id,
            SpringAnimation::new(spatial_control())
                .to(checked)
                .with_epsilon(0.003),
            move |el, phase: AnimationPhase| {
                let t_inner = theme_copy.clone();
                let pid = press_id.clone();
                let hid = hover_id.clone();
                el.child(
                    div().size_full().with_spring(
                        pid,
                        SpringAnimation::new(spatial_control())
                            .to(pressed)
                            .with_epsilon(0.005),
                        move |inner, press_phase: AnimationPhase| {
                            let t_h = t_inner.clone();
                            let p_t = press_phase.0.clamp(0.0, 1.0);
                            inner.child(
                                div().size_full().with_spring(
                                    hid.clone(),
                                    SpringAnimation::new(effects_transition())
                                        .to(hover_target)
                                        .with_epsilon(0.005)
                                        .playback(fx_playback),
                                    move |h_el, h_v: f32| {
                                        let h_t = h_v.clamp(0.0, 1.0);
                                        let mut off_p = off_idle;
                                        off_p.track_bg = lerp_rgba(
                                            lerp_rgba(off_idle.track_bg, off_hover.track_bg, h_t),
                                            off_press.track_bg,
                                            p_t,
                                        );
                                        let mut on_p = on_idle;
                                        on_p.track_bg = lerp_rgba(
                                            lerp_rgba(on_idle.track_bg, on_hover.track_bg, h_t),
                                            on_press.track_bg,
                                            p_t,
                                        );
                                        h_el.child(paint_switch_frame(
                                            &t_h, off_p, on_p, phase.0, p_t,
                                        ))
                                    },
                                ),
                            )
                        },
                    ),
                )
            },
        );

    let mut host = div()
        .relative()
        .w(theme.scaled(40.0))
        .h(theme.scaled(22.0))
        .flex_shrink_0()
        .child(animated);

    if show_focus {
        host = host.child(focus_ring_overlay_custom(theme, 8.0, 3.2, 2.0, checked));
    }
    host
}

fn paint_switch_frame(
    theme: &SkraTheme,
    off_pal: SwitchPalette,
    on_pal: SwitchPalette,
    raw_t: f32,
    press_t: f32,
) -> gpui_kit::Div {
    let t_c = raw_t.clamp(0.0, 1.0);
    let track_bg = lerp_rgba(off_pal.track_bg, on_pal.track_bg, t_c);
    let thumb_bg = lerp_rgba(
        off_pal.thumb_bg,
        on_pal.thumb_bg,
        smoothstep(0.20, 0.80, t_c),
    );

    let mut track_style = SquircleStyle::filled(theme.scaled(8.0), track_bg).with_exponent(3.2);
    if let Some((bc, bw)) = if t_c >= 0.5 {
        on_pal.track_border
    } else {
        off_pal.track_border
    } {
        track_style = track_style.with_border(bc, px(bw));
    }

    let mut thumb_style = SquircleStyle::filled(theme.scaled(6.0), thumb_bg).with_exponent(3.2);
    let off_sh = off_pal
        .thumb_shadow
        .unwrap_or_else(|| hsla(0.0, 0.0, 0.0, 0.0));
    let on_sh = on_pal
        .thumb_shadow
        .unwrap_or_else(|| hsla(0.0, 0.0, 0.0, 0.0));
    let sh = lerp_rgba(off_sh, on_sh, t_c);
    if sh.a > 0.01 {
        thumb_style = thumb_style.with_elevation_shadow(ShadowElevation::Micro, sh);
    }
    if let Some((bc, bw)) = if t_c >= 0.5 {
        on_pal.thumb_border
    } else {
        off_pal.thumb_border
    } {
        thumb_style = thumb_style.with_border(bc, px(bw));
    }

    // Desktop-proportioned wide-thumb geometry: 40x22 track (checkbox + 2 px), 22x18 thumb
    // (+4 px inward press stretch, 14 px travel).
    let extra_w = 4.0 * press_t;
    let cur_w = theme.scaled(22.0 + extra_w);
    let cur_left = theme.scaled(2.0 + raw_t * (14.0 - extra_w));

    squircle_box(track_style).size_full().child(
        squircle_box(thumb_style)
            .absolute()
            .top(theme.scaled(2.0))
            .left(cur_left)
            .w(cur_w)
            .h(theme.scaled(18.0)),
    )
}

/// Renders a modern Skra `Switch` with horizontally stretched squircle thumb and press stretch.
pub fn switch(
    theme: &SkraTheme,
    props: SwitchProps,
    ui_state: &SwitchUiState,
    window: &Window,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    if props.disabled {
        ui_state.hovered.set(false);
        ui_state.pressed.set(false);
    }
    let hovered = !props.disabled && ui_state.hovered.get();
    let pressed = !props.disabled && ui_state.pressed.get() && !theme.reduced_motion;
    let track = build_switch_track(theme, &props, hovered, pressed, window);

    let mut row = h_flex()
        .id(ElementId::from(SharedString::from(props.id)))
        .min_h(theme.scaled(28.0))
        .items_center()
        .gap(theme.scaled(10.0))
        .child(track);

    if let Some(text) = props.label {
        let fg = if props.disabled {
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
        row = row.track_focus(&fh.tab_stop(!props.disabled));
    }
    if !props.disabled {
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
                prs_u.set(false);
                window.refresh();
            })
            .on_mouse_up_out(MouseButton::Left, move |_ev, window, _cx| {
                prs_o.set(false);
                window.refresh();
            })
            .on_click(on_toggle);
    }

    row.test_support()
}
