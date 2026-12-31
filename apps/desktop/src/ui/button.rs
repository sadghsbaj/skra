//! Skra Desktop `SkraButton` and `CloseButton` primitives.
//!
//! - Variants: `Primary` (Neutral Inverted CTA), `Secondary` (flat soft neutral — never white
//!   boxes on Level 2 in Light Mode), `Ghost` (transparent at rest), and `Destructive` (WCAG AA
//!   deepened crimson `#D63B4B` + `#FFFFFF` in Dark Mode).
//! - Native default arrow cursor (zero `.cursor_pointer()`).
//! - Proportional `n = 4.0` super-ellipses, keyboard `focus_visible` concentric ring, and
//!   zero-reflow GPU press squeeze (`extra_inset = 0.6 px`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    AnimationExt as _, AnyElement, App, ClickEvent, ElementId, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, LineCap, LineJoin, MouseButton,
    ParentElement as _, PathBuilder, PathStyle, SharedString, SpringAnimation, SpringConfig,
    SpringPlayback, StatefulInteractiveElement as _, StrokeOptions, Styled as _, Window, canvas,
    div, hsla, point, px, rgb,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{effects_transition, spring_from_token};
use crate::theme::palette::generated::SpringToken;
use crate::theme::squircle::{SquircleStyle, lerp_rgba, scale_alpha, squircle_canvas};
pub use crate::ui::close_button::{
    CloseButtonProps, CloseButtonSize, CloseButtonVariant, close_button,
};
use crate::ui::spinner::{SpinnerProps, SpinnerSize, SpinnerVariant, spinner};
use crate::ui::{
    ControlSize, IconStroke, UiIcon, focus_ring_overlay, inverted_surface_fill, is_focus_visible,
    render_icon,
};

/// Minimum squash impulse duration (`55 ms`) so even quick mouse taps reach a clean squash
/// peak before springing back into the rebound stretch.
const MIN_SQUASH_TAP_MS: u64 = 55;

/// Canonical zero-reflow squash-and-stretch tuning for mouse-clicked labeled buttons
/// (`+2.1 px` X / `-1.35 px` Y at `Md`, `k = 540`, `ζ = 0.64` -> ~225 ms settle, ~7% rebound).
const BUTTON_STRETCH_X_PX: f32 = 2.1;
const BUTTON_SQUASH_Y_PX: f32 = 1.35;

/// Proportional uniform inward scale inset for square icon-only buttons (`~91%` at `Md`) and
/// keyboard activations (`Enter`/`Space` with concentric focus ring).
const ICON_ONLY_UNIFORM_INSET_PX: f32 = 1.6;
const KEYBOARD_UNIFORM_INSET_PX: f32 = 1.35;

#[must_use]
fn button_squash_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 540.0,
        damping_ratio: 0.64,
        duration_ms_fallback: 225,
    })
}

#[must_use]
fn button_uniform_press_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 560.0,
        damping_ratio: 0.68,
        duration_ms_fallback: 210,
    })
}

/// Critically-damped smooth spatial-roll spring for status morph (`k = 360, ζ = 0.96`, ~225 ms,
/// zero bounce, 100% interruptible in every direction).
#[must_use]
fn button_loading_spring() -> SpringConfig {
    spring_from_token(SpringToken {
        stiffness: 360.0,
        damping_ratio: 0.96,
        duration_ms_fallback: 225,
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

/// Async feedback phase for [`skra_button`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ButtonStatus {
    /// Normal interactive button state.
    #[default]
    Idle,
    /// Active async work: locks clicks, preserves exact width, and smoothly morphs into a
    /// centered `Comet` spinner.
    Loading,
    /// Completion confirmation: locks clicks, preserves exact width, and smoothly morphs into an
    /// animated checkmark + optional short confirmation label (e.g. `"Saved"`).
    Success {
        /// Optional confirmation label beside the checkmark (`None` renders centered check only).
        label: Option<SharedString>,
    },
}

impl ButtonStatus {
    /// Returns `true` when the button is in [`Self::Idle`].
    #[must_use]
    pub const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    /// Returns `true` when the button is in [`Self::Loading`].
    #[must_use]
    pub const fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }

    /// Returns `true` when the button is in [`Self::Success`].
    #[must_use]
    pub const fn is_success(&self) -> bool {
        matches!(self, Self::Success { .. })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PressModality {
    #[default]
    Mouse,
    Keyboard,
}

/// Interactive state flags tracked per button instance.
#[derive(Clone, Debug, Default)]
pub struct ButtonInteractionState {
    pub(super) hovered: Rc<Cell<bool>>,
    pub(super) pressed: Rc<Cell<bool>>,
    /// Active spring press impulse (held at least `MIN_SQUASH_TAP_MS` for crisp tap feedback on
    /// both mouse clicks and keyboard `Enter`/`Space` activations).
    pub(super) squash_active: Rc<Cell<bool>>,
    press_modality: Rc<Cell<PressModality>>,
    mouse_down_at: Rc<Cell<Option<Instant>>>,
    squash_epoch: Rc<Cell<u64>>,
    /// Preserves the last `Success` label while fading smoothly back to `Idle`.
    last_success_label: Rc<RefCell<Option<SharedString>>>,
}

impl ButtonInteractionState {
    /// Creates a fresh hover/press state cell pair.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears hover, press, and squash cells (used when unmounting or disabling).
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonInteraction {
    Disabled,
    Idle,
    Hovered,
    Pressed,
}

#[must_use]
fn resolve_button_colors(
    theme: &SkraTheme,
    variant: ButtonVariant,
    interaction: ButtonInteraction,
) -> ButtonColors {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
    let disabled = interaction == ButtonInteraction::Disabled;
    let hovered = interaction == ButtonInteraction::Hovered;
    let pressed = interaction == ButtonInteraction::Pressed;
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
    /// Async feedback phase (`Idle`, `Loading`, or `Success { label }`).
    pub status: ButtonStatus,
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
            status: ButtonStatus::Idle,
            focus_handle: None,
        }
    }

    /// Creates a square icon-only `Md` button.
    #[must_use]
    pub fn icon_only(id: impl Into<ElementId>, icon: UiIcon) -> Self {
        Self {
            id: id.into(),
            label: None,
            leading_icon: Some(icon),
            trailing_icon: None,
            variant: ButtonVariant::Secondary,
            size: ControlSize::Md,
            disabled: false,
            status: ButtonStatus::Idle,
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

    /// Marks the button loading (locks clicks and smoothly morphs into a centered `Comet` spinner).
    #[must_use]
    pub fn loading(mut self, loading: bool) -> Self {
        self.status = if loading {
            ButtonStatus::Loading
        } else {
            ButtonStatus::Idle
        };
        self
    }

    /// Sets an explicit [`ButtonStatus`] (`Idle`, `Loading`, or `Success { label }`).
    #[must_use]
    pub fn status(mut self, status: ButtonStatus) -> Self {
        self.status = status;
        self
    }

    /// Attaches a keyboard [`FocusHandle`] (automatically configured with `tab_stop(!disabled)`).
    #[must_use]
    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }
}

#[derive(Clone)]
struct ButtonContentSpec {
    label: Option<SharedString>,
    leading_icon: Option<UiIcon>,
    trailing_icon: Option<UiIcon>,
    variant: ButtonVariant,
    size: ControlSize,
}

fn build_button_content(theme: &SkraTheme, spec: &ButtonContentSpec, fg: Hsla) -> gpui_kit::Div {
    let is_icon_only = spec.label.is_none();
    let pad_l = if is_icon_only {
        px(0.0)
    } else if spec.leading_icon.is_some() {
        theme.scaled(spec.size.pad_x_px() - 3.0)
    } else {
        theme.scaled(spec.size.pad_x_px())
    };
    let pad_r = if is_icon_only {
        px(0.0)
    } else if spec.trailing_icon.is_some() {
        theme.scaled(spec.size.pad_x_px() - 3.0)
    } else {
        theme.scaled(spec.size.pad_x_px())
    };
    let weight = match spec.variant {
        ButtonVariant::Primary | ButtonVariant::Destructive => FontWeight::SEMIBOLD,
        ButtonVariant::Secondary | ButtonVariant::Ghost => FontWeight::MEDIUM,
    };

    let mut content = h_flex()
        .items_center()
        .justify_center()
        .gap(theme.scaled(spec.size.gap_px()))
        .h_full()
        .pl(pad_l)
        .pr(pad_r);
    let icon_sz = theme.scaled(spec.size.icon_px());
    let icon_stroke = IconStroke::for_font_weight(weight);
    if let Some(icon) = spec.leading_icon {
        content = content.child(render_icon(icon, icon_sz, icon_stroke, fg));
    }
    if let Some(label) = &spec.label {
        content = content.child(
            div()
                .text_size(theme.scaled(spec.size.font_size_px()))
                .font_weight(weight)
                .text_color(fg)
                .child(label.clone()),
        );
    }
    if let Some(icon) = spec.trailing_icon {
        content = content.child(render_icon(icon, icon_sz, icon_stroke, fg));
    }
    content
}

fn build_animated_button_content(
    theme: &SkraTheme,
    id_key: &str,
    spec: ButtonContentSpec,
    idle_fg: Hsla,
    active_fg: Hsla,
    fg_target: f32,
    playback: SpringPlayback,
) -> AnyElement {
    if idle_fg == active_fg {
        return build_button_content(theme, &spec, active_fg).into_any_element();
    }
    let theme_cl = theme.clone();
    div()
        .h_full()
        .with_spring(
            SharedString::from(format!("{id_key}-fg")),
            SpringAnimation::new(effects_transition())
                .to(fg_target)
                .with_epsilon(0.005)
                .playback(playback),
            move |el, fg_t: f32| {
                let fg = lerp_rgba(idle_fg, active_fg, fg_t.clamp(0.0, 1.0));
                el.child(build_button_content(&theme_cl, &spec, fg))
            },
        )
        .into_any_element()
}

/// Computes `(alpha, y_offset_px)` for a one-way upward precision slot roll:
/// - Entering (`t: 0 -> 1`): glides smoothly from `+travel_px` below into `0`, fading in over
///   `[0.24..0.88]` so the last `~12%` of travel settles at full opacity.
/// - Exiting (`t: 1 -> 0`): glides smoothly from `0` to `-travel_px` above, fading out rapidly
///   over the first `52%` of travel so glyphs vanish cleanly before reaching the top edge.
#[must_use]
fn slot_roll_frame(t: f32, entering: bool, travel_px: f32, reduced: bool) -> (f32, f32) {
    let clamped = t.clamp(0.0, 1.0);
    if reduced {
        return (clamped, 0.0);
    }
    if entering {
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

#[must_use]
const fn slot_roll_travel_px(size: ControlSize) -> f32 {
    match size {
        ControlSize::Sm => 5.5,
        ControlSize::Md => 7.0,
        ControlSize::Lg => 8.0,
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

struct StatusMorphSpec {
    status: ButtonStatus,
    last_success_label: Option<SharedString>,
    variant: ButtonVariant,
    size: ControlSize,
    fg: Hsla,
    playback: SpringPlayback,
}

fn build_success_layer(
    theme: &SkraTheme,
    id_key: &str,
    spec: &StatusMorphSpec,
    entering: bool,
) -> AnyElement {
    let reduced = theme.reduced_motion;
    let target: f32 = if entering { 1.0 } else { 0.0 };
    let travel = f32::from(theme.scaled(slot_roll_travel_px(spec.size)));
    let label = spec.last_success_label.clone();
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
    let text_fg = spec.fg;

    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .with_spring(
            SharedString::from(format!("{id_key}-status-ok")),
            SpringAnimation::new(button_loading_spring())
                .to(target)
                .with_epsilon(0.004)
                .playback(spec.playback),
            move |el, ok_t: f32| {
                let (alpha, y_px) = slot_roll_frame(ok_t, entering, travel, reduced);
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
                            .whitespace_nowrap()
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

fn wrap_status_morph(
    theme: &SkraTheme,
    id_key: &str,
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
    let spin_id = SharedString::from(format!("{id_key}-load-spin"));
    let spinner_color = spec.fg;

    let content_layer = div().relative().h_full().child(content).with_spring(
        SharedString::from(format!("{id_key}-status-idle")),
        SpringAnimation::new(button_loading_spring())
            .to(idle_target)
            .with_epsilon(0.004)
            .playback(spec.playback),
        move |el, t: f32| {
            let (alpha, y_px) = slot_roll_frame(t, idle_enter, travel, reduced);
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
            SharedString::from(format!("{id_key}-status-load")),
            SpringAnimation::new(button_loading_spring())
                .to(load_target)
                .with_epsilon(0.004)
                .playback(spec.playback),
            move |el, t: f32| {
                let (alpha, y_px) = slot_roll_frame(t, load_enter, travel, reduced);
                if alpha <= 0.005 {
                    el
                } else {
                    el.opacity(alpha).child(
                        div().relative().top(px(y_px)).child(spinner(
                            &theme_cl,
                            &SpinnerProps::new(spin_id.clone())
                                .variant(SpinnerVariant::Comet)
                                .size(spinner_sz)
                                .color(spinner_color),
                        )),
                    )
                }
            },
        );

    let success_layer = build_success_layer(theme, id_key, spec, ok_enter);

    let min_slot_w = theme.scaled(spec.size.height_px());
    div()
        .relative()
        .min_w(min_slot_w)
        .h_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .child(content_layer)
        .child(spinner_layer)
        .child(success_layer)
        .into_any_element()
}

#[derive(Clone, Copy)]
pub(super) struct AnimatedSurfaceSpec {
    pub base_style: SquircleStyle,
    pub idle_bg: Hsla,
    pub hover_bg: Hsla,
    pub press_bg: Hsla,
    pub hover_target: f32,
    pub press_target: f32,
    pub impulse_target: f32,
    /// Horizontal inset delta when pressed (negative = squash-stretch outward, positive = uniform inward).
    pub press_inset_x: f32,
    /// Vertical inset delta when pressed (positive = inward).
    pub press_inset_y: f32,
    pub playback: SpringPlayback,
}

pub(super) fn build_animated_surface(id_key: &str, spec: AnimatedSurfaceSpec) -> AnyElement {
    let hover_id = SharedString::from(format!("{id_key}-bg-h"));
    let press_id = SharedString::from(format!("{id_key}-bg-p"));
    let impulse_id = SharedString::from(format!("{id_key}-sq"));
    let has_impulse = spec.press_inset_x.abs() > 0.001 || spec.press_inset_y.abs() > 0.001;
    let spring_cfg = if spec.press_inset_x < 0.0 {
        button_squash_spring()
    } else {
        button_uniform_press_spring()
    };

    div()
        .absolute()
        .inset_0()
        .size_full()
        .with_spring(
            hover_id,
            SpringAnimation::new(effects_transition())
                .to(spec.hover_target)
                .with_epsilon(0.005)
                .playback(spec.playback),
            move |el, h_t: f32| {
                let bg_h = lerp_rgba(spec.idle_bg, spec.hover_bg, h_t.clamp(0.0, 1.0));
                let p_id = press_id.clone();
                let s_id = impulse_id.clone();
                el.child(
                    div().absolute().inset_0().size_full().with_spring(
                        p_id,
                        SpringAnimation::new(effects_transition())
                            .to(spec.press_target)
                            .with_epsilon(0.005)
                            .playback(spec.playback),
                        move |inner, p_t: f32| {
                            let bg = lerp_rgba(bg_h, spec.press_bg, p_t.clamp(0.0, 1.0));
                            let mut styled = spec.base_style;
                            styled.fill = Some(bg);
                            if has_impulse {
                                inner.child(
                                    div().absolute().inset_0().size_full().with_spring(
                                        s_id.clone(),
                                        SpringAnimation::new(spring_cfg)
                                            .to(spec.impulse_target)
                                            .with_epsilon(0.004)
                                            .playback(spec.playback),
                                        move |sq_el, sq_t: f32| {
                                            let final_style = if sq_t.abs() > 0.002 {
                                                styled.with_inset_xy(
                                                    px(spec.press_inset_x * sq_t),
                                                    px(spec.press_inset_y * sq_t),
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

fn resolve_surface_spec(
    theme: &SkraTheme,
    props: &ButtonProps,
    state: &ButtonInteractionState,
    playback: SpringPlayback,
) -> (AnimatedSurfaceSpec, Hsla, Hsla) {
    let interactive = !props.disabled && props.status.is_idle();
    let hovered = interactive && state.hovered.get();
    let pressed = interactive && state.pressed.get();
    let press_visual = pressed || (interactive && state.squash_active.get());

    let resolve = |interaction: ButtonInteraction| {
        resolve_button_colors(
            theme,
            props.variant,
            if props.disabled {
                ButtonInteraction::Disabled
            } else {
                interaction
            },
        )
    };
    let idle_c = resolve(ButtonInteraction::Idle);
    let hover_c = resolve(ButtonInteraction::Hovered);
    let press_c = resolve(ButtonInteraction::Pressed);
    let active_c = resolve(if press_visual {
        ButtonInteraction::Pressed
    } else if hovered {
        ButtonInteraction::Hovered
    } else {
        ButtonInteraction::Idle
    });
    let base_fg = idle_c.fg;
    let bright_fg = hover_c.fg;

    let mut base_style = SquircleStyle::filled(theme.scaled(props.size.radius_px()), idle_c.bg);
    if let Some((bc, bw)) = active_c.border {
        base_style = base_style.with_border(bc, px(bw));
    }
    let animate_press = !props.disabled && !theme.is_high_contrast && !theme.reduced_motion;
    let mult = size_squash_multiplier(props.size);
    let (press_inset_x, press_inset_y) = if !animate_press {
        (0.0, 0.0)
    } else if props.label.is_none() {
        let u = f32::from(theme.scaled(ICON_ONLY_UNIFORM_INSET_PX * mult));
        (u, u)
    } else if state.press_modality.get() == PressModality::Keyboard {
        let u = f32::from(theme.scaled(KEYBOARD_UNIFORM_INSET_PX * mult));
        (u, u)
    } else {
        (
            -f32::from(theme.scaled(BUTTON_STRETCH_X_PX * mult)),
            f32::from(theme.scaled(BUTTON_SQUASH_Y_PX * mult)),
        )
    };

    let spec = AnimatedSurfaceSpec {
        base_style,
        idle_bg: idle_c.bg,
        hover_bg: hover_c.bg,
        press_bg: press_c.bg,
        hover_target: if hovered { 1.0 } else { 0.0 },
        press_target: if press_visual { 1.0 } else { 0.0 },
        impulse_target: if !props.disabled && state.squash_active.get() {
            1.0
        } else {
            0.0
        },
        press_inset_x,
        press_inset_y,
        playback,
    };
    (spec, base_fg, bright_fg)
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
    } else if !props.status.is_idle() {
        state.hovered.set(false);
        state.pressed.set(false);
    }
    if let ButtonStatus::Success { label } = &props.status {
        (*state.last_success_label.borrow_mut()).clone_from(label);
    }
    let interactive = !props.disabled && props.status.is_idle();
    let playback = if props.disabled || theme.reduced_motion || theme.is_high_contrast {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let (surface_spec, base_fg, bright_fg) = resolve_surface_spec(theme, &props, state, playback);
    let fg_active = surface_spec.hover_target > 0.5 || surface_spec.press_target > 0.5;
    let id_key = format!("{:?}", props.id);
    let content_el = build_animated_button_content(
        theme,
        &id_key,
        ButtonContentSpec {
            label: props.label.clone(),
            leading_icon: props.leading_icon,
            trailing_icon: props.trailing_icon,
            variant: props.variant,
            size: props.size,
        },
        base_fg,
        bright_fg,
        if fg_active { 1.0 } else { 0.0 },
        playback,
    );
    let effective_status = if props.disabled {
        ButtonStatus::Idle
    } else {
        props.status.clone()
    };
    let body = wrap_status_morph(
        theme,
        &id_key,
        &StatusMorphSpec {
            status: effective_status,
            last_success_label: state.last_success_label.borrow().clone(),
            variant: props.variant,
            size: props.size,
            fg: bright_fg,
            playback,
        },
        content_el,
    );
    let h = theme.scaled(props.size.height_px());
    let mut root = div()
        .id(props.id)
        .relative()
        .h(h)
        .flex()
        .items_center()
        .justify_center()
        .child(build_animated_surface(&id_key, surface_spec))
        .child(body);

    if props.label.is_none() {
        root = root.w(h);
    }
    let show_focus_ring = !props.disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| is_focus_visible(fh, window));
    if show_focus_ring {
        let on_inv = matches!(
            props.variant,
            ButtonVariant::Primary | ButtonVariant::Destructive
        );
        root = root.child(focus_ring_overlay(theme, props.size.radius_px(), on_inv));
    }
    if let Some(handle) = props.focus_handle {
        root = root.track_focus(&handle.tab_stop(!props.disabled));
    }
    if interactive {
        let animate_press = !theme.is_high_contrast && !theme.reduced_motion;
        root = attach_button_pointer(root, state, animate_press, on_click);
    }
    root.test_support()
}

pub(super) fn attach_button_pointer(
    root: gpui_kit::Stateful<gpui_kit::Div>,
    state: &ButtonInteractionState,
    animate_press: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let hov = Rc::clone(&state.hovered);
    let prs_down = Rc::clone(&state.pressed);
    let prs_up = Rc::clone(&state.pressed);
    let prs_out = Rc::clone(&state.pressed);
    let sq_down = Rc::clone(&state.squash_active);
    let sq_up = Rc::clone(&state.squash_active);
    let sq_out = Rc::clone(&state.squash_active);
    let mod_down = Rc::clone(&state.press_modality);
    let down_at_d = Rc::clone(&state.mouse_down_at);
    let down_at_u = Rc::clone(&state.mouse_down_at);
    let down_at_o = Rc::clone(&state.mouse_down_at);
    let epoch_d = Rc::clone(&state.squash_epoch);
    let epoch_u = Rc::clone(&state.squash_epoch);
    let epoch_o = Rc::clone(&state.squash_epoch);

    let key_press_down = Rc::clone(&state.pressed);
    let key_press_up = Rc::clone(&state.pressed);
    let key_mod = Rc::clone(&state.press_modality);
    let key_sq_d = Rc::clone(&state.squash_active);
    let key_sq_u = Rc::clone(&state.squash_active);
    let key_at_d = Rc::clone(&state.mouse_down_at);
    let key_at_u = Rc::clone(&state.mouse_down_at);
    let key_ep_d = Rc::clone(&state.squash_epoch);
    let key_ep_u = Rc::clone(&state.squash_epoch);

    root.on_hover(move |is_hov, window, _cx| {
        hov.set(*is_hov);
        window.refresh();
    })
    .on_mouse_down(MouseButton::Left, move |_ev, window, _cx| {
        prs_down.set(true);
        mod_down.set(PressModality::Mouse);
        if animate_press {
            epoch_d.set(epoch_d.get().wrapping_add(1));
            down_at_d.set(Some(Instant::now()));
            sq_down.set(true);
        }
        window.refresh();
    })
    .on_mouse_up(MouseButton::Left, move |_ev, window, cx| {
        prs_up.set(false);
        if animate_press {
            release_squash_with_tap_impulse(&sq_up, &down_at_u, &epoch_u, window, cx);
        }
        window.refresh();
    })
    .on_mouse_up_out(MouseButton::Left, move |_ev, window, cx| {
        prs_out.set(false);
        if animate_press {
            release_squash_with_tap_impulse(&sq_out, &down_at_o, &epoch_o, window, cx);
        }
        window.refresh();
    })
    .on_key_down(move |ev: &KeyDownEvent, window, _cx| {
        if matches!(ev.keystroke.key.as_str(), "enter" | "space") && !key_press_down.replace(true) {
            key_mod.set(PressModality::Keyboard);
            if animate_press {
                key_ep_d.set(key_ep_d.get().wrapping_add(1));
                key_at_d.set(Some(Instant::now()));
                key_sq_d.set(true);
            }
            window.refresh();
        }
    })
    .on_key_up(move |ev: &KeyUpEvent, window, cx| {
        if matches!(ev.keystroke.key.as_str(), "enter" | "space") && key_press_up.replace(false) {
            if animate_press {
                release_squash_with_tap_impulse(&key_sq_u, &key_at_u, &key_ep_u, window, cx);
            }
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
