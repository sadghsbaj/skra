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
    AnimationExt as _, App, ClickEvent, ElementId, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, SharedString,
    SpringAnimation, StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px, rgb,
};

use crate::theme::SkraTheme;
use crate::theme::motion::spatial_control;
use crate::theme::squircle::{ShadowElevation, SquircleStyle, scale_alpha, squircle_box};
use crate::ui::focus_ring_overlay;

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

#[must_use]
fn resolve_switch_palette(
    theme: &SkraTheme,
    checked: bool,
    hovered: bool,
    disabled: bool,
) -> SwitchPalette {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
    let dark = theme.is_dark;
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
            if hovered && !disabled {
                rgb(0xFF_FFFF).into()
            } else {
                p.primary
            }
        } else {
            hsla(
                0.0,
                0.0,
                1.0,
                if hovered && !disabled { 0.18 } else { 0.13 },
            )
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
            if hovered && !disabled {
                rgb(0x24_262A).into()
            } else {
                p.primary
            }
        } else {
            hsla(
                0.0,
                0.0,
                0.0,
                if hovered && !disabled { 0.20 } else { 0.145 },
            )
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

fn build_switch_track(
    theme: &SkraTheme,
    props: &SwitchProps,
    hovered: bool,
    pressed: bool,
    window: &Window,
) -> gpui_kit::Div {
    let sw = resolve_switch_palette(theme, props.checked, hovered, props.disabled);

    let mut track_style = SquircleStyle::filled(theme.scaled(12.5), sw.track_bg);
    if let Some((bc, bw)) = sw.track_border {
        track_style = track_style.with_border(bc, px(bw));
    }

    let mut thumb_style = SquircleStyle::filled(theme.scaled(9.5), sw.thumb_bg);
    if let Some(sc) = sw.thumb_shadow {
        thumb_style = thumb_style.with_elevation_shadow(ShadowElevation::Micro, sc);
    }
    if let Some((bc, bw)) = sw.thumb_border {
        thumb_style = thumb_style.with_border(bc, px(bw));
    }

    let thumb_w = theme.scaled(if pressed { 28.0 } else { 24.0 });
    let thumb_x = theme.scaled(if props.checked {
        if pressed { 19.0 } else { 23.0 }
    } else {
        3.0
    });

    let thumb_body = squircle_box(thumb_style).h_full().with_spring(
        SharedString::from(format!("{}-thumb-w", props.id)),
        SpringAnimation::new(spatial_control())
            .to(thumb_w)
            .with_epsilon(0.15),
        gpui_kit::Styled::w,
    );

    let thumb = div()
        .absolute()
        .top(theme.scaled(3.0))
        .h(theme.scaled(22.0))
        .child(thumb_body)
        .with_spring(
            SharedString::from(format!("{}-thumb-x", props.id)),
            SpringAnimation::new(spatial_control())
                .to(thumb_x)
                .with_epsilon(0.15),
            gpui_kit::Styled::left,
        );

    let show_focus = !props.disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| fh.is_focused(window) && window.last_input_was_keyboard());

    let mut track = squircle_box(track_style)
        .w(theme.scaled(50.0))
        .h(theme.scaled(28.0))
        .flex_shrink_0()
        .child(thumb);

    if show_focus {
        track = track.child(focus_ring_overlay(theme, 12.5, props.checked));
    }
    track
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
        .items_center()
        .gap(theme.scaled(12.0))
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
