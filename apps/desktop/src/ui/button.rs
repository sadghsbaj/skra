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
use std::time::{Duration, Instant};

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    AnimationExt as _, App, ClickEvent, ElementId, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, MouseButton,
    ParentElement as _, SharedString, SpringAnimation, SpringConfig,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px, rgb,
};

use crate::theme::SkraTheme;
use crate::theme::motion::spring_from_token;
use crate::theme::palette::generated::SpringToken;
use crate::theme::squircle::{SquircleStyle, scale_alpha, squircle_canvas};
use crate::ui::{
    ControlSize, IconStroke, UiIcon, focus_ring_overlay, focus_ring_overlay_custom,
    inverted_surface_fill, is_focus_visible, render_icon,
};

/// Minimum squash impulse duration (`55 ms`) so even quick mouse taps reach a clean squash
/// peak before springing back into the rebound stretch.
const MIN_SQUASH_TAP_MS: u64 = 55;

/// Optional zero-reflow squash-and-stretch spring tuning for mouse-clicked labeled buttons.
///
/// Never applies to icon-only buttons, [`close_button`], keyboard-triggered activations,
/// `High Contrast`, or `Reduced Motion`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SquashPreset {
    /// Display name for interactive Lab comparisons.
    pub name: &'static str,
    /// Horizontal outward expansion per side in logical px at full press (`t = 1.0`).
    pub stretch_x_px: f32,
    /// Vertical inward compression per side in logical px at full press (`t = 1.0`).
    pub squash_y_px: f32,
    /// Spring stiffness `k` (higher = snappier).
    pub stiffness: f32,
    /// Spring damping ratio `zeta` (`< 1.0` produces a subtle organic rebound stretch on release).
    pub damping_ratio: f32,
}

impl SquashPreset {
    /// Subtle, disciplined Linear-style micro-squash (`+1.8 px` X / `-1.2 px` Y, `k=580, ζ=0.68`).
    pub const CRISP: Self = Self {
        name: "Crisp",
        stretch_x_px: 1.8,
        squash_y_px: 1.2,
        stiffness: 580.0,
        damping_ratio: 0.68,
    };

    /// Balanced Apple-tactile squash & stretch (`+2.6 px` X / `-1.6 px` Y, `k=460, ζ=0.58`).
    pub const BALANCED: Self = Self {
        name: "Balanced",
        stretch_x_px: 2.6,
        squash_y_px: 1.6,
        stiffness: 460.0,
        damping_ratio: 0.58,
    };

    /// Lively gel-like spring squash & stretch (`+3.5 px` X / `-2.1 px` Y, `k=390, ζ=0.48`).
    pub const BOUNCY: Self = Self {
        name: "Bouncy",
        stretch_x_px: 3.5,
        squash_y_px: 2.1,
        stiffness: 390.0,
        damping_ratio: 0.48,
    };

    /// Deeper, heavier mechanical cushion (`+2.8 px` X / `-1.8 px` Y, `k=320, ζ=0.60`).
    pub const HEAVY: Self = Self {
        name: "Heavy",
        stretch_x_px: 2.8,
        squash_y_px: 1.8,
        stiffness: 320.0,
        damping_ratio: 0.60,
    };

    #[must_use]
    fn spring_config(self) -> SpringConfig {
        spring_from_token(SpringToken {
            stiffness: self.stiffness,
            damping_ratio: self.damping_ratio,
            duration_ms_fallback: 220,
        })
    }
}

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
            Self::Sm => 13.0,
            Self::Md => 15.0,
        }
    }

    #[must_use]
    const fn stroke(self) -> IconStroke {
        match self {
            Self::Sm => IconStroke::CompactClose,
            Self::Md => IconStroke::Semibold,
        }
    }
}

/// Interactive state flags tracked per button instance (<= 3 bools).
#[derive(Clone, Debug, Default)]
pub struct ButtonInteractionState {
    hovered: Rc<Cell<bool>>,
    pressed: Rc<Cell<bool>>,
    /// True ONLY while pressed by pointer (incl. brief tap-impulse hold) so keyboard activation
    /// (`Enter`/`Space` with focus-visible ring) always stays on uniform press scale.
    squash_active: Rc<Cell<bool>>,
    mouse_down_at: Rc<Cell<Option<Instant>>>,
    squash_epoch: Rc<Cell<u64>>,
}

impl ButtonInteractionState {
    /// Creates a fresh hover/press state cell pair.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears hover, press, and squash cells (used when unmounting or disabling a button).
    pub fn reset(&self) {
        self.hovered.set(false);
        self.pressed.set(false);
        self.squash_active.set(false);
        self.mouse_down_at.set(None);
        self.squash_epoch
            .set(self.squash_epoch.get().wrapping_add(1));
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
            rgb(0xEC_5B6A).into()
        } else if hovered {
            rgb(0xE1_4958).into()
        } else {
            rgb(0xD6_3B4B).into()
        }
    } else if pressed {
        rgb(0xE0_5263).into()
    } else if hovered {
        rgb(0xD4_4253).into()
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
    /// Optional mouse-only squash-and-stretch spring preset (auto-disabled for icon-only buttons,
    /// keyboard activations, `High Contrast`, and `Reduced Motion`).
    pub squash: Option<SquashPreset>,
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
            squash: None,
        }
    }

    /// Enables mouse-only zero-reflow squash-and-stretch physics with the given [`SquashPreset`].
    #[must_use]
    pub const fn squash(mut self, preset: SquashPreset) -> Self {
        self.squash = Some(preset);
        self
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
    let icon_stroke = IconStroke::for_font_weight(weight);
    if let Some(icon) = props.leading_icon {
        content = content.child(render_icon(icon, icon_sz, icon_stroke, fg));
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
        content = content.child(render_icon(icon, icon_sz, icon_stroke, fg));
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

    // Squash & Stretch applies ONLY to mouse-pressed buttons with a text label under full motion.
    // Icon-only buttons, keyboard activations (`Enter`/`Space`), High Contrast, and Reduced Motion
    // strictly use the calm uniform press inset so focus rings stay concentric and square icons
    // never warp awkwardly.
    let active_squash = props.squash.filter(|_| {
        props.label.is_some() && !props.disabled && !theme.is_high_contrast && !theme.reduced_motion
    });
    let keyboard_uniform_press = pressed && !state.squash_active.get();
    if (active_squash.is_none() || keyboard_uniform_press)
        && pressed
        && !theme.is_high_contrast
        && !theme.reduced_motion
    {
        style = style.with_inset(px(0.6));
    }

    let show_focus_ring = !props.disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| is_focus_visible(fh, window));
    let content = build_button_content(theme, &props, colors.fg);

    let bg_layer = if let Some(preset) = active_squash {
        let target: f32 = if state.squash_active.get() { 1.0 } else { 0.0 };
        let stretch_x = f32::from(theme.scaled(preset.stretch_x_px));
        let squash_y = f32::from(theme.scaled(preset.squash_y_px));
        let spring_id = SharedString::from(format!("{:?}-squash", props.id));
        div()
            .absolute()
            .inset_0()
            .size_full()
            .with_spring(
                spring_id,
                SpringAnimation::new(preset.spring_config())
                    .to(target)
                    .with_epsilon(0.004),
                move |el, t: f32| {
                    let s = if t.abs() > 0.002 {
                        style.with_inset_xy(px(-stretch_x * t), px(squash_y * t))
                    } else {
                        style
                    };
                    el.child(squircle_canvas(s).absolute().inset_0().size_full())
                },
            )
            .into_any_element()
    } else {
        squircle_canvas(style)
            .absolute()
            .inset_0()
            .size_full()
            .into_any_element()
    };

    let mut root = div()
        .id(props.id)
        .relative()
        .h(h)
        .flex()
        .items_center()
        .justify_center()
        .child(bg_layer)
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
        root = attach_button_pointer(root, state, active_squash.is_some(), on_click);
    }
    root.test_support()
}

fn attach_button_pointer(
    root: gpui_kit::Stateful<gpui_kit::Div>,
    state: &ButtonInteractionState,
    use_squash: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let hov = Rc::clone(&state.hovered);
    let prs_down = Rc::clone(&state.pressed);
    let prs_up = Rc::clone(&state.pressed);
    let prs_out = Rc::clone(&state.pressed);
    let sq_down = Rc::clone(&state.squash_active);
    let sq_up = Rc::clone(&state.squash_active);
    let sq_out = Rc::clone(&state.squash_active);
    let down_at_d = Rc::clone(&state.mouse_down_at);
    let down_at_u = Rc::clone(&state.mouse_down_at);
    let down_at_o = Rc::clone(&state.mouse_down_at);
    let epoch_d = Rc::clone(&state.squash_epoch);
    let epoch_u = Rc::clone(&state.squash_epoch);
    let epoch_o = Rc::clone(&state.squash_epoch);

    let key_press_down = Rc::clone(&state.pressed);
    let key_press_up = Rc::clone(&state.pressed);

    root.on_hover(move |is_hov, window, _cx| {
        hov.set(*is_hov);
        window.refresh();
    })
    .on_mouse_down(MouseButton::Left, move |_ev, window, _cx| {
        prs_down.set(true);
        if use_squash {
            epoch_d.set(epoch_d.get().wrapping_add(1));
            down_at_d.set(Some(Instant::now()));
            sq_down.set(true);
        }
        window.refresh();
    })
    .on_mouse_up(MouseButton::Left, move |_ev, window, cx| {
        prs_up.set(false);
        if use_squash {
            release_squash_with_tap_impulse(&sq_up, &down_at_u, &epoch_u, window, cx);
        }
        window.refresh();
    })
    .on_mouse_up_out(MouseButton::Left, move |_ev, window, cx| {
        prs_out.set(false);
        if use_squash {
            release_squash_with_tap_impulse(&sq_out, &down_at_o, &epoch_o, window, cx);
        }
        window.refresh();
    })
    .on_key_down(move |ev: &KeyDownEvent, window, _cx| {
        if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
            key_press_down.set(true);
            window.refresh();
        }
    })
    .on_key_up(move |ev: &KeyUpEvent, window, _cx| {
        if matches!(ev.keystroke.key.as_str(), "enter" | "space") && key_press_up.replace(false) {
            window.refresh();
        }
    })
    .on_click(on_click)
}

fn release_squash_with_tap_impulse(
    squash_active: &Rc<Cell<bool>>,
    mouse_down_at: &Rc<Cell<Option<Instant>>>,
    squash_epoch: &Rc<Cell<u64>>,
    window: &mut Window,
    cx: &mut App,
) {
    let min_hold = Duration::from_millis(MIN_SQUASH_TAP_MS);
    let remaining = mouse_down_at
        .take()
        .and_then(|started| min_hold.checked_sub(started.elapsed()));
    let Some(wait) = remaining else {
        squash_active.set(false);
        return;
    };
    let expected_epoch = squash_epoch.get();
    let sq_later = Rc::clone(squash_active);
    let ep_later = Rc::clone(squash_epoch);
    window
        .spawn(cx, async move |cx| {
            cx.background_executor().timer(wait).await;
            let _ = cx.update(|window, _cx| {
                if ep_later.get() == expected_epoch {
                    sq_later.set(false);
                    window.refresh();
                }
            });
        })
        .detach();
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
        .is_some_and(|fh| is_focus_visible(fh, window));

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
            props.size.stroke(),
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
