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
    AnimationExt as _, AnyElement, App, ClickEvent, ElementId, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, MouseButton,
    ParentElement as _, SharedString, SpringAnimation, SpringConfig, SpringPlayback,
    StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px, rgb,
};

use crate::theme::SkraTheme;
use crate::theme::motion::spring_from_token;
use crate::theme::palette::generated::SpringToken;
use crate::theme::squircle::{SquircleStyle, lerp_rgba, scale_alpha, squircle_canvas};
use crate::ui::{
    ControlSize, IconStroke, UiIcon, focus_ring_overlay, focus_ring_overlay_custom,
    inverted_surface_fill, is_focus_visible, render_icon,
};

/// Minimum squash impulse duration (`55 ms`) so even quick mouse taps reach a clean squash
/// peak before springing back into the rebound stretch.
const MIN_SQUASH_TAP_MS: u64 = 55;

/// Canonical zero-reflow squash-and-stretch tuning for mouse-clicked labeled buttons
/// (`+2.1 px` X / `-1.35 px` Y at `Md`, `k = 540`, `ζ = 0.64` -> ~225 ms settle, ~7% rebound).
const BUTTON_STRETCH_X_PX: f32 = 2.1;
const BUTTON_SQUASH_Y_PX: f32 = 1.35;

#[must_use]
fn button_squash_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 540.0,
        damping_ratio: 0.64,
        duration_ms_fallback: 225,
    })
}

/// Critically-damped smooth color transition spring (`k = 720, ζ = 1.0`, ~115 ms, zero overshoot)
/// eliminating harsh 0-ms color flashes on hover and rapid clicks.
#[must_use]
fn button_color_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 720.0,
        damping_ratio: 1.0,
        duration_ms_fallback: 115,
    })
}

#[must_use]
const fn size_squash_multiplier(size: ControlSize) -> f32 {
    match size {
        ControlSize::Sm => 0.80,
        ControlSize::Md => 1.00,
        ControlSize::Lg => 1.10,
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
///
/// Lucide's `x.svg` draws its cross across `50%` of its `24×24` viewBox (`6..18`), so icon boxes
/// are sized at `16 px` (`Sm`) / `19 px` (`Md`) to yield balanced `8.0 px` / `9.5 px` visible crosses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseButtonSize {
    /// `24 × 24 px` visual (`r = 8.0 px`, `n = 3.4` squircle, `16 px` Lucide `x.svg`).
    #[default]
    Sm,
    /// `28 × 28 px` visual (`r = 9.5 px`, `n = 3.4` squircle, `19 px` Lucide `x.svg`).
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
            Self::Sm => 8.0,
            Self::Md => 9.5,
        }
    }

    #[must_use]
    const fn glyph_px(self) -> f32 {
        match self {
            Self::Sm => 16.0,
            Self::Md => 19.0,
        }
    }

    #[must_use]
    const fn stroke(self) -> IconStroke {
        let _ = self;
        IconStroke::Semibold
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
            0.158
        } else if hovered {
            0.125
        } else {
            0.085
        };
        (hsla(0.0, 0.0, 1.0, a), p.on_surface, None)
    } else {
        let a = if pressed {
            0.135
        } else if hovered {
            0.102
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
            0.108
        } else if hovered {
            0.070
        } else {
            0.0
        };
        hsla(0.0, 0.0, 1.0, a)
    } else {
        let a = if pressed {
            0.092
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
            rgb(0xE8_5463).into()
        } else if hovered {
            rgb(0xDF_4756).into()
        } else {
            rgb(0xD6_3B4B).into()
        }
    } else if pressed {
        rgb(0xDC_4D5E).into()
    } else if hovered {
        rgb(0xD3_4051).into()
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

#[derive(Clone, Copy)]
struct AnimatedSurfaceSpec {
    base_style: SquircleStyle,
    idle_bg: Hsla,
    hover_bg: Hsla,
    press_bg: Hsla,
    hover_target: f32,
    press_target: f32,
    squash_target: f32,
    stretch_x: f32,
    squash_y: f32,
    playback: SpringPlayback,
}

fn build_animated_surface(id_key: &str, spec: AnimatedSurfaceSpec) -> AnyElement {
    let hover_id = SharedString::from(format!("{id_key}-bg-h"));
    let press_id = SharedString::from(format!("{id_key}-bg-p"));
    let squash_id = SharedString::from(format!("{id_key}-sq"));
    let use_squash = spec.stretch_x > 0.0 || spec.squash_y > 0.0;

    div()
        .absolute()
        .inset_0()
        .size_full()
        .with_spring(
            hover_id,
            SpringAnimation::new(button_color_spring())
                .to(spec.hover_target)
                .with_epsilon(0.005)
                .playback(spec.playback),
            move |el, h_t: f32| {
                let bg_h = lerp_rgba(spec.idle_bg, spec.hover_bg, h_t.clamp(0.0, 1.0));
                let p_id = press_id.clone();
                let s_id = squash_id.clone();
                el.child(
                    div().absolute().inset_0().size_full().with_spring(
                        p_id,
                        SpringAnimation::new(button_color_spring())
                            .to(spec.press_target)
                            .with_epsilon(0.005)
                            .playback(spec.playback),
                        move |inner, p_t: f32| {
                            let bg = lerp_rgba(bg_h, spec.press_bg, p_t.clamp(0.0, 1.0));
                            let mut styled = spec.base_style;
                            styled.fill = Some(bg);
                            if use_squash {
                                inner.child(
                                    div().absolute().inset_0().size_full().with_spring(
                                        s_id.clone(),
                                        SpringAnimation::new(button_squash_spring())
                                            .to(spec.squash_target)
                                            .with_epsilon(0.004)
                                            .playback(spec.playback),
                                        move |sq_el, sq_t: f32| {
                                            let final_style = if sq_t.abs() > 0.002 {
                                                styled.with_inset_xy(
                                                    px(-spec.stretch_x * sq_t),
                                                    px(spec.squash_y * sq_t),
                                                )
                                            } else {
                                                styled
                                            };
                                            sq_el.child(
                                                squircle_canvas(final_style)
                                                    .absolute()
                                                    .inset_0()
                                                    .size_full(),
                                            )
                                        },
                                    ),
                                )
                            } else {
                                inner
                                    .child(squircle_canvas(styled).absolute().inset_0().size_full())
                            }
                        },
                    ),
                )
            },
        )
        .into_any_element()
}

/// Renders a cohesive Skra desktop button with GPU super-ellipse background, smooth hover/press
/// color transitions, zero-reflow squash-and-stretch physics on mouse-clicked labeled buttons,
/// and keyboard `focus_visible` concentric ring.
pub fn skra_button(
    theme: &SkraTheme,
    props: ButtonProps,
    state: &ButtonInteractionState,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    if props.disabled {
        state.reset();
    }
    let hovered = !props.disabled && state.hovered.get();
    let pressed = !props.disabled && state.pressed.get();
    let press_visual = pressed || (!props.disabled && state.squash_active.get());

    let idle_c = resolve_button_colors(theme, props.variant, false, false, props.disabled);
    let hover_c = resolve_button_colors(theme, props.variant, true, false, props.disabled);
    let press_c = resolve_button_colors(theme, props.variant, hovered, true, props.disabled);
    let active_c =
        resolve_button_colors(theme, props.variant, hovered, press_visual, props.disabled);

    let r_px = props.size.radius_px();
    let h = theme.scaled(props.size.height_px());

    let mut base_style = SquircleStyle::filled(theme.scaled(r_px), idle_c.bg);
    if let Some((bc, bw)) = active_c.border {
        base_style = base_style.with_border(bc, px(bw));
    }

    // Squash & Stretch is enabled by default for mouse-pressed labeled buttons under full motion.
    // Icon-only buttons, keyboard activations (`Enter`/`Space`), High Contrast, and Reduced Motion
    // strictly use the calm uniform press inset so focus rings stay concentric and square icons
    // never warp awkwardly.
    let use_squash = props.label.is_some()
        && !props.disabled
        && !theme.is_high_contrast
        && !theme.reduced_motion;
    let keyboard_uniform_press = pressed && !state.squash_active.get();
    if (!use_squash || keyboard_uniform_press)
        && pressed
        && !theme.is_high_contrast
        && !theme.reduced_motion
    {
        base_style = base_style.with_inset(px(0.6));
    }

    let show_focus_ring = !props.disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| is_focus_visible(fh, window));
    let content = build_button_content(theme, &props, active_c.fg);

    let mult = size_squash_multiplier(props.size);
    let playback = if props.disabled || theme.reduced_motion || theme.is_high_contrast {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let id_key = format!("{:?}", props.id);
    let bg_layer = build_animated_surface(
        &id_key,
        AnimatedSurfaceSpec {
            base_style,
            idle_bg: idle_c.bg,
            hover_bg: hover_c.bg,
            press_bg: press_c.bg,
            hover_target: if hovered { 1.0 } else { 0.0 },
            press_target: if press_visual { 1.0 } else { 0.0 },
            squash_target: if state.squash_active.get() { 1.0 } else { 0.0 },
            stretch_x: if use_squash {
                f32::from(theme.scaled(BUTTON_STRETCH_X_PX * mult))
            } else {
                0.0
            },
            squash_y: if use_squash {
                f32::from(theme.scaled(BUTTON_SQUASH_Y_PX * mult))
            } else {
                0.0
            },
            playback,
        },
    );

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
        root = attach_button_pointer(root, state, use_squash, on_click);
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
    let (idle_bg, _) = resolve_close_colors(theme, props.variant, false, false);
    let (hover_bg, _) = resolve_close_colors(theme, props.variant, true, false);
    let (press_bg, _) = resolve_close_colors(theme, props.variant, hovered, true);
    let (_, fg) = resolve_close_colors(theme, props.variant, hovered, pressed);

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
