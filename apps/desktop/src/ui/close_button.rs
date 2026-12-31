//! Skra Desktop `CloseButton` primitive (`Ghost` or `Soft`, `Sm` or `Md`).
//!
//! Uses a balanced `n = 3.4` squircle with smooth `effects_transition()` hover/press
//! background and icon-tint animations, proportional Lucide `x.svg` sizing, AccessKit button
//! semantics, and 1:1 identical keyboard/mouse press physics as icon-only `SkraButton`.

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::{
    AnimationExt as _, App, ClickEvent, ElementId, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Role, SharedString, SpringAnimation, SpringPlayback,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::effects_transition;
use crate::theme::squircle::{SquircleStyle, lerp_rgba, scale_alpha};
use crate::ui::button::{
    AnimatedSurfaceSpec, ButtonInteractionState, ButtonLifecycleMode, attach_button_pointer,
    build_animated_surface,
};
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
/// are sized at `16 px` (`Sm`) / `18 px` (`Md`) to yield balanced `8.0 px` / `9.0 px` visible crosses.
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
#[derive(Clone, Debug)]
pub struct CloseButtonProps {
    /// Stable GPUI element ID.
    pub id: ElementId,
    /// `Ghost` or `Soft` visual style.
    pub variant: CloseButtonVariant,
    /// `Sm` (`24 px`) or `Md` (`28 px`) size.
    pub size: CloseButtonSize,
    /// Whether interaction and focus are disabled.
    pub disabled: bool,
    /// AccessKit screen-reader label (defaults to `"Close"`).
    pub accessibility_label: SharedString,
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
            disabled: false,
            accessibility_label: SharedString::new_static("Close"),
            focus_handle: None,
        }
    }

    /// Marks the close button disabled.
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Overrides the default `"Close"` AccessKit screen-reader label (e.g. `"Clear input"`).
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = label.into();
        self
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
    disabled: bool,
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
    if disabled {
        let dim = if hc { 0.55 } else { 0.42 };
        (scale_alpha(bg, dim), scale_alpha(fg, dim))
    } else {
        (bg, fg)
    }
}

fn build_close_icon(
    theme: &SkraTheme,
    size: CloseButtonSize,
    idle_tint: Hsla,
    active_tint: Hsla,
    is_active: bool,
    playback: SpringPlayback,
) -> gpui_kit::AnyElement {
    let glyph_sz = theme.scaled(size.glyph_px());
    let glyph_stroke = size.stroke();
    if idle_tint == active_tint || playback == SpringPlayback::Completed {
        let tint = if is_active { active_tint } else { idle_tint };
        return render_icon(UiIcon::Close, glyph_sz, glyph_stroke, tint).into_any_element();
    }
    div()
        .flex()
        .items_center()
        .justify_center()
        .with_spring(
            SharedString::new_static("close-fg"),
            SpringAnimation::new(effects_transition())
                .to(if is_active { 1.0 } else { 0.0 })
                .with_epsilon(0.005)
                .playback(playback),
            move |el, fg_t: f32| {
                let tint = lerp_rgba(idle_tint, active_tint, fg_t.clamp(0.0, 1.0));
                el.child(render_icon(UiIcon::Close, glyph_sz, glyph_stroke, tint))
            },
        )
        .into_any_element()
}

fn resolve_close_surface_spec(
    theme: &SkraTheme,
    props: &CloseButtonProps,
    hovered: bool,
    pressed: bool,
    impulse: bool,
    playback: SpringPlayback,
) -> (AnimatedSurfaceSpec, Hsla, Hsla) {
    let (idle_bg, idle_tint) =
        resolve_close_colors(theme, props.variant, false, false, props.disabled);
    let (hover_bg, active_tint) =
        resolve_close_colors(theme, props.variant, true, false, props.disabled);
    let (press_bg, _) = resolve_close_colors(theme, props.variant, hovered, true, props.disabled);

    let mut base_style =
        SquircleStyle::filled(theme.scaled(props.size.radius_px()), idle_bg).with_exponent(3.4);
    if theme.is_high_contrast {
        let bc = if props.disabled {
            theme.palette.outline_variant
        } else {
            theme.palette.outline
        };
        base_style = base_style.with_border(bc, px(1.0));
    }
    let press_inset = if playback == SpringPlayback::Running {
        let base_in = match props.size {
            CloseButtonSize::Sm => 1.35,
            CloseButtonSize::Md => 1.50,
        };
        f32::from(theme.scaled(base_in))
    } else {
        0.0
    };
    let spec = AnimatedSurfaceSpec {
        base_style,
        idle_bg,
        hover_bg,
        press_bg,
        hover_target: if hovered { 1.0 } else { 0.0 },
        press_target: if pressed { 1.0 } else { 0.0 },
        impulse_target: if impulse { 1.0 } else { 0.0 },
        press_inset_x: press_inset,
        press_inset_y: press_inset,
        playback,
    };
    (spec, idle_tint, active_tint)
}

/// Renders Skra's refined squircle `CloseButton` (`Ghost` or `Soft`, `Sm` or `Md`).
pub fn close_button(
    theme: &SkraTheme,
    props: CloseButtonProps,
    state: &ButtonInteractionState,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let is_focused = props
        .focus_handle
        .as_ref()
        .is_some_and(|fh| fh.is_focused(window));
    let interactive = !props.disabled;
    let mode = if props.disabled {
        ButtonLifecycleMode::Disabled
    } else {
        ButtonLifecycleMode::Interactive
    };
    state.sync_lifecycle(mode, is_focused, window.is_window_active());

    let hovered = interactive && state.hovered();
    let impulse = interactive && state.impulse_active();
    let pressed = interactive && (state.pressed() || impulse);
    let animate_press = interactive && !theme.reduced_motion && !theme.is_high_contrast;
    let playback = if animate_press {
        SpringPlayback::Running
    } else {
        SpringPlayback::Completed
    };
    let (surface_spec, idle_tint, active_tint) =
        resolve_close_surface_spec(theme, &props, hovered, pressed, impulse, playback);

    let box_sz = theme.scaled(props.size.box_px());
    let fg_icon = build_close_icon(
        theme,
        props.size,
        idle_tint,
        active_tint,
        hovered || pressed,
        playback,
    );

    let mut el = attach_button_pointer(
        div()
            .id(props.id)
            .role(Role::Button)
            .aria_label(props.accessibility_label)
            .relative()
            .w(box_sz)
            .h(box_sz)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(build_animated_surface(surface_spec))
            .child(fg_icon),
        state,
        interactive,
        animate_press,
        on_click,
    );

    if !props.disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| is_focus_visible(fh, window))
    {
        el = el.child(focus_ring_overlay_custom(
            theme,
            props.size.radius_px(),
            3.4,
            2.0,
            false,
        ));
    }
    if let Some(fh) = props.focus_handle
        && (!props.disabled || is_focused)
    {
        el = el.track_focus(&fh.tab_stop(!props.disabled));
    }
    el.test_support().a11y_disabled(props.disabled)
}
