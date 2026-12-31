//! Skra Desktop `CloseButton` primitive (`Ghost` or `Soft`, `Sm` or `Md`).
//!
//! Uses a balanced `n = 3.4` squircle with smooth `effects_transition()` hover/press
//! background and icon-tint animations, plus proportional Lucide `x.svg` sizing.

use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::{
    AnimationExt as _, App, ClickEvent, ElementId, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, SharedString, SpringAnimation, SpringPlayback,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::effects_transition;
use crate::theme::squircle::{SquircleStyle, lerp_rgba, scale_alpha};
use crate::ui::button::{AnimatedSurfaceSpec, ButtonInteractionState, build_animated_surface};
use crate::ui::{IconStroke, UiIcon, focus_ring_overlay_custom, is_focus_visible, render_icon};

/// Visual variants for [`close_button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseButtonVariant {
    /// Transparent at rest (`TextInput` clear, `Toast` dismiss).
    #[default]
    Ghost,
    /// Subtle soft-neutral background from rest (Dialogs, Drawers, Popovers).
    Soft,
}

/// Compact size options for [`close_button`].
///
/// Lucide's `x.svg` draws its cross across `50%` of its `24×24` viewBox (`6..18`), so icon boxes
/// are sized at `16 px` (`Sm`) / `19 px` (`Md`) to yield balanced `8.0 px` / `9.5 px` visible crosses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseButtonSize {
    /// `24 × 24 px` visual (`r = 8.0 px`, `n = 3.4` squircle, `16 px` Lucide `x.svg`).
    #[default]
    Sm,
    /// `28 × 28 px` visual (`r = 8.0 px`, `n = 3.4` squircle, `18 px` Lucide `x.svg`, matches `ControlSize::Sm`).
    Md,
}

impl CloseButtonSize {
    #[must_use]
    const fn box_px(self) -> f32 {
        match self {
            Self::Sm => 24.0,
            Self::Md => 28.0,
        }
    }

    #[must_use]
    const fn radius_px(self) -> f32 {
        match self {
            Self::Sm | Self::Md => 8.0,
        }
    }

    #[must_use]
    const fn glyph_px(self) -> f32 {
        match self {
            Self::Sm => 16.0,
            Self::Md => 18.0,
        }
    }

    #[must_use]
    const fn stroke(self) -> IconStroke {
        let _ = self;
        IconStroke::Semibold
    }
}

/// Configuration for [`close_button`].
pub struct CloseButtonProps {
    /// Stable GPUI element ID.
    pub id: ElementId,
    /// `Ghost` or `Soft` visual style.
    pub variant: CloseButtonVariant,
    /// `Sm` (`24 px`) or `Md` (`28 px`) size.
    pub size: CloseButtonSize,
    /// Optional keyboard [`FocusHandle`].
    pub focus_handle: Option<FocusHandle>,
}

impl CloseButtonProps {
    /// Creates [`CloseButtonProps`] with explicit ID, variant, and size.
    #[must_use]
    pub fn new(
        id: impl Into<ElementId>,
        variant: CloseButtonVariant,
        size: CloseButtonSize,
    ) -> Self {
        Self {
            id: id.into(),
            variant,
            size,
            focus_handle: None,
        }
    }

    /// Attaches a keyboard [`FocusHandle`].
    #[must_use]
    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }
}

#[must_use]
fn resolve_close_colors(
    theme: &SkraTheme,
    variant: CloseButtonVariant,
    hovered: bool,
    pressed: bool,
) -> (Hsla, Hsla) {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
    let bg = match (variant, theme.is_dark, hc) {
        (_, _, true) => {
            if hovered || pressed {
                p.surface_container_highest
            } else {
                p.surface_container
            }
        }
        (CloseButtonVariant::Ghost, true, false) => hsla(
            0.0,
            0.0,
            1.0,
            if pressed {
                0.14
            } else if hovered {
                0.085
            } else {
                0.0
            },
        ),
        (CloseButtonVariant::Ghost, false, false) => hsla(
            0.0,
            0.0,
            0.0,
            if pressed {
                0.11
            } else if hovered {
                0.065
            } else {
                0.0
            },
        ),
        (CloseButtonVariant::Soft, true, false) => hsla(
            0.0,
            0.0,
            1.0,
            if pressed {
                0.18
            } else if hovered {
                0.135
            } else {
                0.085
            },
        ),
        (CloseButtonVariant::Soft, false, false) => hsla(
            0.0,
            0.0,
            0.0,
            if pressed {
                0.15
            } else if hovered {
                0.105
            } else {
                0.060
            },
        ),
    };
    let fg = if hovered || pressed || hc {
        p.on_surface
    } else if variant == CloseButtonVariant::Ghost {
        scale_alpha(p.on_surface_variant, 0.88)
    } else {
        p.on_surface_variant
    };
    (bg, fg)
}

/// Renders Skra's refined squircle `CloseButton` (`Ghost` or `Soft`, `Sm` or `Md`).
pub fn close_button(
    theme: &SkraTheme,
    props: CloseButtonProps,
    state: &ButtonInteractionState,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let hovered = state.hovered.get();
    let pressed = state.pressed.get();
    let (idle_bg, idle_tint) = resolve_close_colors(theme, props.variant, false, false);
    let (hover_bg, active_tint) = resolve_close_colors(theme, props.variant, true, false);
    let (press_bg, _) = resolve_close_colors(theme, props.variant, hovered, true);

    let box_sz = theme.scaled(props.size.box_px());
    let r_px = props.size.radius_px();
    let close_exp = 3.4_f32;
    let mut base_style =
        SquircleStyle::filled(theme.scaled(r_px), idle_bg).with_exponent(close_exp);
    if theme.is_high_contrast {
        base_style = base_style.with_border(theme.palette.outline, px(1.0));
    }
    if pressed && !theme.is_high_contrast && !theme.reduced_motion {
        base_style = base_style.with_inset(px(0.5));
    }

    let show_focus = props
        .focus_handle
        .as_ref()
        .is_some_and(|fh| is_focus_visible(fh, window));

    let playback = if theme.reduced_motion || theme.is_high_contrast {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let id_key = format!("{:?}", props.id);
    let bg_layer = build_animated_surface(
        &id_key,
        AnimatedSurfaceSpec {
            base_style,
            idle_bg,
            hover_bg,
            press_bg,
            hover_target: if hovered { 1.0 } else { 0.0 },
            press_target: if pressed { 1.0 } else { 0.0 },
            squash_target: 0.0,
            stretch_x: 0.0,
            squash_y: 0.0,
            playback,
        },
    );
    let glyph_sz = theme.scaled(props.size.glyph_px());
    let glyph_stroke = props.size.stroke();
    let fg_icon = div().flex().items_center().justify_center().with_spring(
        SharedString::from(format!("{id_key}-fg")),
        SpringAnimation::new(effects_transition())
            .to(if hovered || pressed { 1.0 } else { 0.0 })
            .with_epsilon(0.005)
            .playback(playback),
        move |el, fg_t: f32| {
            let tint = lerp_rgba(idle_tint, active_tint, fg_t.clamp(0.0, 1.0));
            el.child(render_icon(UiIcon::Close, glyph_sz, glyph_stroke, tint))
        },
    );

    let hov = Rc::clone(&state.hovered);
    let prs_d = Rc::clone(&state.pressed);
    let prs_u = Rc::clone(&state.pressed);
    let prs_o = Rc::clone(&state.pressed);

    let mut el = div()
        .id(props.id)
        .relative()
        .w(box_sz)
        .h(box_sz)
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(bg_layer)
        .child(fg_icon)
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
        .on_click(on_click);

    if show_focus {
        el = el.child(focus_ring_overlay_custom(
            theme, r_px, close_exp, 2.0, false,
        ));
    }
    if let Some(fh) = props.focus_handle {
        el = el.track_focus(&fh.tab_stop(true));
    }
    el.test_support()
}
