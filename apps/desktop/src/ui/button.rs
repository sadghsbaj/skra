//! Skra Desktop `SkraButton` and `CloseButton` primitives.
//!
//! - Variants: `Primary` (Neutral Inverted CTA), `Secondary` (flat soft neutral — never white
//!   boxes on Level 2 in Light Mode), `Ghost` (transparent at rest), and `Destructive` (WCAG AA
//!   deepened crimson `#D63B4B` + `#FFFFFF` in Dark Mode).
//! - Native default arrow cursor (zero `.cursor_pointer()`).
//! - Proportional `n = 4.0` super-ellipses, keyboard `focus_visible` concentric ring, and
//!   zero-reflow GPU press squeeze (`extra_inset = 0.6 px`).

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    App, ClickEvent, ElementId, FocusHandle, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, hsla, px, rgb,
};

use crate::theme::SkraTheme;
use crate::theme::squircle::{SquircleStyle, scale_alpha, squircle_canvas};
use crate::ui::{ControlSize, UiIcon, focus_ring_overlay, focus_ring_overlay_custom, render_icon};

/// Visual hierarchy variants for [`SkraButton`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    /// Neutral Inverted primary call-to-action (`p.primary` / `p.on_primary`).
    Primary,
    /// Flat soft-neutral secondary action that adapts cleanly across Light & Dark surfaces.
    #[default]
    Secondary,
    /// Transparent at rest with a calm neutral hover pill.
    Ghost,
    /// High-attention destructive action (WCAG AA >= 4.5:1 in both Light & Dark).
    Destructive,
}

/// Visual variants for [`CloseButton`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseButtonVariant {
    /// Transparent at rest (`TextInput` clear, `Toast` dismiss).
    #[default]
    Ghost,
    /// Subtle soft-neutral background from rest (Dialogs, Drawers, Popovers).
    Soft,
}

/// Compact size options for [`CloseButton`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseButtonSize {
    /// `24 × 24 px` visual (`r = 8.5 px`, `n = 2.8` smooth squircle, `11.5 px` glyph).
    #[default]
    Sm,
    /// `28 × 28 px` visual (`r = 10.0 px`, `n = 2.8` smooth squircle, `13.5 px` glyph).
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
            Self::Sm => 8.5,
            Self::Md => 10.0,
        }
    }

    #[must_use]
    const fn glyph_px(self) -> f32 {
        match self {
            Self::Sm => 11.5,
            Self::Md => 13.5,
        }
    }

    #[must_use]
    const fn stroke_px(self) -> f32 {
        match self {
            Self::Sm => 1.75,
            Self::Md => 1.85,
        }
    }
}

/// Interactive state flags tracked per button instance (<= 3 bools).
#[derive(Clone, Debug, Default)]
pub struct ButtonInteractionState {
    hovered: Rc<Cell<bool>>,
    pressed: Rc<Cell<bool>>,
}

impl ButtonInteractionState {
    /// Creates a fresh hover/press state cell pair.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears hover and press cells (used when unmounting or disabling an interactive button).
    pub fn reset(&self) {
        self.hovered.set(false);
        self.pressed.set(false);
    }
}

/// Interaction visual colors computed from `(SkraTheme, ButtonVariant, hovered, pressed, disabled)`.
#[derive(Clone, Copy, Debug)]
struct ButtonColors {
    bg: Hsla,
    fg: Hsla,
    border: Option<(Hsla, f32)>,
}

#[must_use]
fn resolve_button_colors(
    theme: &SkraTheme,
    variant: ButtonVariant,
    hovered: bool,
    pressed: bool,
    disabled: bool,
) -> ButtonColors {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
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
    let fill = if theme.is_high_contrast {
        p.primary
    } else if theme.is_dark {
        if pressed {
            rgb(0xDC_DBD8).into()
        } else if hovered {
            rgb(0xFF_FFFF).into()
        } else {
            p.primary
        }
    } else if pressed {
        rgb(0x08_090A).into()
    } else if hovered {
        rgb(0x24_262A).into()
    } else {
        p.primary
    };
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
            0.168
        } else if hovered {
            0.128
        } else {
            0.085
        };
        (hsla(0.0, 0.0, 1.0, a), p.on_surface, None)
    } else {
        let a = if pressed {
            0.145
        } else if hovered {
            0.105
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
            0.115
        } else if hovered {
            0.070
        } else {
            0.0
        };
        hsla(0.0, 0.0, 1.0, a)
    } else {
        let a = if pressed {
            0.095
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
            rgb(0xBD_303F).into()
        } else if hovered {
            rgb(0xE2_4A59).into()
        } else {
            rgb(0xD6_3B4B).into()
        }
    } else if pressed {
        rgb(0x9D_3442).into()
    } else if hovered {
        rgb(0xB4_404F).into()
    } else {
        p.error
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

/// Configuration for rendering a [`skra_button`].
pub struct ButtonProps {
    /// Stable GPUI element ID for deterministic tests and interaction state.
    pub id: ElementId,
    /// Optional button label (`None` renders an icon-only square button).
    pub label: Option<SharedString>,
    /// Optional leading vector icon.
    pub leading_icon: Option<UiIcon>,
    /// Optional trailing vector icon.
    pub trailing_icon: Option<UiIcon>,
    /// Visual variant (`Primary`, `Secondary`, `Ghost`, `Destructive`).
    pub variant: ButtonVariant,
    /// Control size tier (`Sm`, `Md`, `Lg`).
    pub size: ControlSize,
    /// Whether interaction and focus are disabled.
    pub disabled: bool,
    /// Optional caller-owned focus handle (enables keyboard tabbing and focus-visible ring).
    pub focus_handle: Option<FocusHandle>,
}

impl ButtonProps {
    /// Creates standard `Md` button props with a label.
    #[must_use]
    pub fn labeled(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: Some(label.into()),
            leading_icon: None,
            trailing_icon: None,
            variant: ButtonVariant::Secondary,
            size: ControlSize::Md,
            disabled: false,
            focus_handle: None,
        }
    }

    /// Sets the [`ButtonVariant`].
    #[must_use]
    pub const fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Sets the [`ControlSize`].
    #[must_use]
    pub const fn size(mut self, size: ControlSize) -> Self {
        self.size = size;
        self
    }

    /// Attaches a leading [`UiIcon`].
    #[must_use]
    pub const fn leading_icon(mut self, icon: UiIcon) -> Self {
        self.leading_icon = Some(icon);
        self
    }

    /// Attaches a trailing [`UiIcon`].
    #[must_use]
    pub const fn trailing_icon(mut self, icon: UiIcon) -> Self {
        self.trailing_icon = Some(icon);
        self
    }

    /// Marks the button disabled.
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Attaches a keyboard [`FocusHandle`] (automatically configured with `tab_stop(!disabled)`).
    #[must_use]
    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }
}

fn build_button_content(theme: &SkraTheme, props: &ButtonProps, fg: Hsla) -> gpui_kit::Div {
    let is_icon_only = props.label.is_none();
    let pad_l = if is_icon_only {
        px(0.0)
    } else if props.leading_icon.is_some() {
        theme.scaled(props.size.pad_x_px() - 3.0)
    } else {
        theme.scaled(props.size.pad_x_px())
    };
    let pad_r = if is_icon_only {
        px(0.0)
    } else if props.trailing_icon.is_some() {
        theme.scaled(props.size.pad_x_px() - 3.0)
    } else {
        theme.scaled(props.size.pad_x_px())
    };
    let weight = match props.variant {
        ButtonVariant::Primary | ButtonVariant::Destructive => FontWeight::SEMIBOLD,
        ButtonVariant::Secondary | ButtonVariant::Ghost => FontWeight::MEDIUM,
    };

    let mut content = h_flex()
        .items_center()
        .justify_center()
        .gap(theme.scaled(props.size.gap_px()))
        .h_full()
        .pl(pad_l)
        .pr(pad_r);
    let icon_sz = theme.scaled(props.size.icon_px());
    if let Some(icon) = props.leading_icon {
        content = content.child(render_icon(icon, icon_sz, 1.85, fg));
    }
    if let Some(label) = &props.label {
        content = content.child(
            div()
                .text_size(theme.scaled(props.size.font_size_px()))
                .font_weight(weight)
                .text_color(fg)
                .child(label.clone()),
        );
    }
    if let Some(icon) = props.trailing_icon {
        content = content.child(render_icon(icon, icon_sz, 1.85, fg));
    }
    content
}

/// Renders a cohesive Skra desktop button with GPU super-ellipse background, hover/press state,
/// zero-reflow press squeeze, and keyboard `focus_visible` concentric ring.
pub fn skra_button(
    theme: &SkraTheme,
    props: ButtonProps,
    state: &ButtonInteractionState,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    if props.disabled {
        state.hovered.set(false);
        state.pressed.set(false);
    }
    let hovered = !props.disabled && state.hovered.get();
    let pressed = !props.disabled && state.pressed.get();
    let colors = resolve_button_colors(theme, props.variant, hovered, pressed, props.disabled);
    let r_px = props.size.radius_px();
    let h = theme.scaled(props.size.height_px());

    let mut style = SquircleStyle::filled(theme.scaled(r_px), colors.bg);
    if let Some((bc, bw)) = colors.border {
        style = style.with_border(bc, px(bw));
    }
    if pressed && !theme.is_high_contrast && !theme.reduced_motion {
        style = style.with_inset(px(0.6));
    }

    let show_focus_ring = !props.disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| fh.is_focused(window) && window.last_input_was_keyboard());
    let content = build_button_content(theme, &props, colors.fg);

    let mut root = div()
        .id(props.id)
        .relative()
        .h(h)
        .flex()
        .items_center()
        .justify_center()
        .child(squircle_canvas(style).absolute().inset_0().size_full())
        .child(content);

    if props.label.is_none() {
        root = root.w(h);
    }
    if show_focus_ring {
        let on_inv = matches!(
            props.variant,
            ButtonVariant::Primary | ButtonVariant::Destructive
        );
        root = root.child(focus_ring_overlay(theme, r_px, on_inv));
    }
    if let Some(handle) = props.focus_handle {
        root = root.track_focus(&handle.tab_stop(!props.disabled));
    }
    if !props.disabled {
        let hov = Rc::clone(&state.hovered);
        let prs_down = Rc::clone(&state.pressed);
        let prs_up = Rc::clone(&state.pressed);
        let prs_out = Rc::clone(&state.pressed);
        root = root
            .on_hover(move |is_hov, window, _cx| {
                hov.set(*is_hov);
                window.refresh();
            })
            .on_mouse_down(MouseButton::Left, move |_ev, window, _cx| {
                prs_down.set(true);
                window.refresh();
            })
            .on_mouse_up(MouseButton::Left, move |_ev, window, _cx| {
                prs_up.set(false);
                window.refresh();
            })
            .on_mouse_up_out(MouseButton::Left, move |_ev, window, _cx| {
                prs_out.set(false);
                window.refresh();
            })
            .on_click(on_click);
    }
    root.test_support()
}

/// Configuration for [`close_button`].
pub struct CloseButtonProps {
    /// Stable GPUI element ID.
    pub id: ElementId,
    /// `Ghost` or `Soft` visual style.
    pub variant: CloseButtonVariant,
    /// `Sm` (`22 px`) or `Md` (`28 px`) size.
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
        scale_alpha(p.on_surface_variant, 0.78)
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
    let (bg, fg) = resolve_close_colors(theme, props.variant, hovered, pressed);

    let box_sz = theme.scaled(props.size.box_px());
    let r_px = props.size.radius_px();
    let close_exp = 2.8_f32;
    let mut style = SquircleStyle::filled(theme.scaled(r_px), bg).with_exponent(close_exp);
    if theme.is_high_contrast {
        style = style.with_border(theme.palette.outline, px(1.0));
    }
    if pressed && !theme.is_high_contrast && !theme.reduced_motion {
        style = style.with_inset(px(0.5));
    }

    let show_focus = props
        .focus_handle
        .as_ref()
        .is_some_and(|fh| fh.is_focused(window) && window.last_input_was_keyboard());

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
        .child(squircle_canvas(style).absolute().inset_0().size_full())
        .child(render_icon(
            UiIcon::Close,
            theme.scaled(props.size.glyph_px()),
            props.size.stroke_px(),
            fg,
        ))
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
