//! Skra Desktop `SkraButton` primitive (with re-exported [`close_button`] facade).
//!
//! Cohesive split:
//! - [`mod.rs`]: Public API (`ButtonProps`, `ButtonVariant`, `ButtonStatus`,
//!   `ButtonInteractionState`), consolidated single-allocation interaction lifecycle, AccessKit
//!   button semantics, keyboard/mouse event wiring, and `skra_button` entrypoint.
//! - [`surface`]: Theme color resolution (WCAG AA >= 4.5:1 across all states), zero-reflow
//!   anisotropic squash-and-stretch / concentric uniform press physics, and truncating content.
//! - [`status`]: One-way upward precision slot-roll morph (`Idle -> Loading -> Success -> Idle`),
//!   progressive GPU checkmark stroke, and static-`Idle` zero-spring fast path.

mod status;
mod surface;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::A11yDisabledExt as _;
use gpui_kit::{
    App, ClickEvent, ElementId, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    KeyUpEvent, MouseButton, ParentElement as _, Role, SharedString, SpringPlayback,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::theme::SkraTheme;
use crate::ui::checkmark::CheckmarkMotionState;
pub use crate::ui::close_button::{
    CloseButtonProps, CloseButtonSize, CloseButtonVariant, close_button,
};
use crate::ui::{ControlSize, UiIcon, focus_ring_overlay, is_focus_visible};

use self::status::{StatusMorphSpec, wrap_status_morph};
pub(in crate::ui) use self::surface::{AnimatedSurfaceSpec, build_animated_surface};
use self::surface::{ButtonContentSpec, build_animated_button_content, resolve_surface_spec};

/// Minimum press-impulse duration (`55 ms`) so even quick mouse taps and keyboard `Enter`/`Space`
/// presses reach a crisp tactile peak before springing back.
const MIN_PRESS_TAP_MS: u64 = 55;

/// Visual hierarchy variants for [`skra_button`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonVariant {
    /// Neutral Inverted primary call-to-action (`p.primary` / `p.on_primary`).
    Primary,
    /// Flat soft-neutral secondary action that adapts cleanly across Light & Dark surfaces.
    #[default]
    Secondary,
    /// Transparent at rest with a calm neutral hover pill.
    Ghost,
    /// High-attention destructive action (WCAG AA >= 4.5:1 across idle, hover, and press).
    Destructive,
}

/// Async feedback phase for [`skra_button`].
///
/// Button width remains locked to the `Idle` content across every transition (zero layout shift).
/// On short-label or icon-only buttons, prefer `Success { label: None }` so the checkmark stays
/// cleanly centered without truncating a longer confirmation label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ButtonStatus {
    /// Normal interactive button state.
    #[default]
    Idle,
    /// Active async work: locks activation while staying keyboard-focusable (`Tab`), preserves
    /// exact width, and rolls smoothly into a centered `Comet` spinner.
    Loading,
    /// Completion confirmation: locks activation while staying keyboard-focusable, preserves exact
    /// width, and rolls smoothly into an animated checkmark + optional confirmation label.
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
pub(in crate::ui) enum PressModality {
    #[default]
    Mouse,
    Keyboard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum ButtonLifecycleMode {
    Disabled,
    Locked,
    Interactive,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum StatusMorphPhase {
    #[default]
    Unseen,
    IdleStatic,
    Armed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LayerRollState {
    #[default]
    Entering,
    Settled,
    ExitingUp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum OkCheckPhase {
    /// Has not yet mounted a priming `Hidden` frame for `Checkmark`.
    #[default]
    Armed,
    /// Rendered at least one `Hidden` frame so GPUI seeded `progress = 0.0`; waiting for
    /// `ok_t >= trigger_at` to latch `Triggered` for a frame-rate-independent `0 -> 1` draw.
    Primed,
    /// Checkmark has been triggered (stays `Checked` through rest & upward exit).
    Triggered,
    /// Mounted directly in `ButtonStatus::Success` — renders immediately settled at `Checked`.
    SnapMounted,
}

#[derive(Debug, Default)]
struct ButtonStateInner {
    hovered: bool,
    pressed: bool,
    impulse_active: bool,
    press_modality: PressModality,
    down_at: Option<Instant>,
    impulse_epoch: u64,
    last_success_label: Option<SharedString>,
    morph_phase: StatusMorphPhase,
    /// Per-layer `[idle, load, ok]` roll states guaranteeing C0 continuity on mid-exit reversals.
    layer_rolls: [LayerRollState; 3],
    /// Transition memory for the canonical `Checkmark` inside `ButtonStatus::Success`.
    ok_check_state: CheckmarkMotionState,
    /// Delayed-draw lifecycle phase for the `Success` checkmark.
    ok_check_phase: OkCheckPhase,
}

/// Consolidated single-allocation interactive state tracked per button instance.
#[derive(Clone, Debug, Default)]
pub struct ButtonInteractionState {
    inner: Rc<RefCell<ButtonStateInner>>,
}

impl ButtonInteractionState {
    /// Creates a fresh button interaction state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all transient press, impulse, and confirmation state while keeping `hovered` synced
    /// with GPUI's persistent hover listener so re-enabling under a stationary cursor works.
    pub fn reset(&self) {
        let mut s = self.inner.borrow_mut();
        s.pressed = false;
        s.impulse_active = false;
        s.press_modality = PressModality::Mouse;
        s.down_at = None;
        s.impulse_epoch = s.impulse_epoch.wrapping_add(1);
        s.last_success_label = None;
        s.ok_check_state.reset();
        s.ok_check_phase = OkCheckPhase::Armed;
    }

    pub(in crate::ui) fn hovered(&self) -> bool {
        self.inner.borrow().hovered
    }

    pub(in crate::ui) fn pressed(&self) -> bool {
        self.inner.borrow().pressed
    }

    pub(in crate::ui) fn impulse_active(&self) -> bool {
        self.inner.borrow().impulse_active
    }

    pub(in crate::ui) fn press_modality(&self) -> PressModality {
        self.inner.borrow().press_modality
    }

    pub(in crate::ui) fn set_hovered(&self, hovered: bool) {
        self.inner.borrow_mut().hovered = hovered;
    }

    pub(in crate::ui) fn begin_press(&self, modality: PressModality, animate_press: bool) {
        let mut s = self.inner.borrow_mut();
        s.pressed = true;
        s.press_modality = modality;
        if animate_press {
            s.impulse_epoch = s.impulse_epoch.wrapping_add(1);
            s.down_at = Some(Instant::now());
            s.impulse_active = true;
        }
    }

    pub(in crate::ui) fn end_press(&self, animate_press: bool, window: &mut Window, cx: &mut App) {
        let release_wait = {
            let mut s = self.inner.borrow_mut();
            s.pressed = false;
            if !animate_press || !s.impulse_active {
                s.down_at = None;
                return;
            }
            let min_hold = Duration::from_millis(MIN_PRESS_TAP_MS);
            if let Some(wait) = s
                .down_at
                .take()
                .and_then(|started| min_hold.checked_sub(started.elapsed()))
            {
                Some((wait, s.impulse_epoch))
            } else {
                s.impulse_active = false;
                None
            }
        };

        if let Some((wait, expected_epoch)) = release_wait {
            let state = self.clone();
            window
                .spawn(cx, async move |cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = cx.update(|window, _cx| {
                        let mut s = state.inner.borrow_mut();
                        if s.impulse_epoch == expected_epoch && !s.pressed {
                            s.impulse_active = false;
                            window.refresh();
                        }
                    });
                })
                .detach();
        }
    }

    /// Reconciles transient press/impulse cells against current lifecycle signals so blur,
    /// disabling, or mid-press status switches never leave a button visually stuck.
    pub(in crate::ui) fn sync_lifecycle(
        &self,
        mode: ButtonLifecycleMode,
        is_focused: bool,
        window_active: bool,
    ) {
        if mode == ButtonLifecycleMode::Disabled {
            self.reset();
            return;
        }
        let mut s = self.inner.borrow_mut();
        if !window_active {
            s.pressed = false;
            s.impulse_active = false;
            s.down_at = None;
            s.impulse_epoch = s.impulse_epoch.wrapping_add(1);
            return;
        }
        if mode == ButtonLifecycleMode::Locked {
            s.pressed = false;
            // If press was still held down when entering `Loading`/`Success` (pointer/key never
            // released), clear the impulse so it cannot stay jammed for the entire async phase.
            if s.down_at.is_some() {
                s.impulse_active = false;
                s.down_at = None;
                s.impulse_epoch = s.impulse_epoch.wrapping_add(1);
            }
            return;
        }
        if s.pressed && s.press_modality == PressModality::Keyboard && !is_focused {
            s.pressed = false;
            s.impulse_active = false;
            s.down_at = None;
            s.impulse_epoch = s.impulse_epoch.wrapping_add(1);
        }
    }

    fn record_success_label(&self, label: Option<&SharedString>) {
        self.inner.borrow_mut().last_success_label = label.cloned();
    }

    fn last_success_label(&self) -> Option<SharedString> {
        self.inner.borrow().last_success_label.clone()
    }

    fn arm_status_morph(&self, status: &ButtonStatus) -> (bool, bool) {
        let is_idle = status.is_idle();
        let mut s = self.inner.borrow_mut();
        if is_idle {
            if s.morph_phase == StatusMorphPhase::Armed {
                return (true, false);
            }
            s.morph_phase = StatusMorphPhase::IdleStatic;
            s.layer_rolls = [
                LayerRollState::Settled,
                LayerRollState::Entering,
                LayerRollState::Entering,
            ];
            return (false, false);
        }
        let first_morph_from_idle = s.morph_phase == StatusMorphPhase::IdleStatic;
        if s.morph_phase == StatusMorphPhase::Unseen {
            s.ok_check_phase = if status.is_success() {
                OkCheckPhase::SnapMounted
            } else {
                OkCheckPhase::Armed
            };
            if status.is_success() {
                s.layer_rolls[2] = LayerRollState::Settled;
            } else {
                s.layer_rolls[1] = LayerRollState::Settled;
            }
        } else if !status.is_success() && s.ok_check_phase == OkCheckPhase::SnapMounted {
            s.ok_check_phase = OkCheckPhase::Triggered;
        }
        s.morph_phase = StatusMorphPhase::Armed;
        if first_morph_from_idle {
            s.layer_rolls = [
                LayerRollState::Settled,
                LayerRollState::Entering,
                LayerRollState::Entering,
            ];
        }
        (true, first_morph_from_idle)
    }

    pub(super) fn advance_layer_roll(&self, idx: usize, t: f32, entering: bool) -> LayerRollState {
        let mut s = self.inner.borrow_mut();
        let next = match s.layer_rolls[idx] {
            LayerRollState::Entering => {
                if entering && t >= 0.995 {
                    LayerRollState::Settled
                } else {
                    LayerRollState::Entering
                }
            }
            LayerRollState::Settled => {
                if entering {
                    LayerRollState::Settled
                } else {
                    LayerRollState::ExitingUp
                }
            }
            LayerRollState::ExitingUp => {
                // Only hand back to `Entering` at `t <= 0.24` where BOTH curves have `alpha == 0.0`
                // so crossing the exit tail never causes a phantom opacity flash below center.
                if t <= 0.24 {
                    LayerRollState::Entering
                } else if entering && t >= 0.995 {
                    LayerRollState::Settled
                } else {
                    LayerRollState::ExitingUp
                }
            }
        };
        s.layer_rolls[idx] = next;
        next
    }

    pub(super) fn ok_check_state(&self) -> CheckmarkMotionState {
        self.inner.borrow().ok_check_state.clone()
    }

    /// Advances the delayed-draw `Checkmark` state machine while the `Success` layer is visible.
    ///
    /// Guarantees at least one `Hidden` priming frame before transitioning to `Checked` (unless
    /// `snap_immediate` or `SnapMounted`), so `Checkmark` always draws `0 -> 1` smoothly even
    /// across frame drops or low refresh rates.
    pub(super) fn step_ok_check_state(
        &self,
        entering: bool,
        ready_to_draw: bool,
        snap_immediate: bool,
    ) -> crate::ui::checkmark::CheckmarkState {
        use crate::ui::checkmark::CheckmarkState;
        let mut s = self.inner.borrow_mut();
        match s.ok_check_phase {
            OkCheckPhase::SnapMounted | OkCheckPhase::Triggered => CheckmarkState::Checked,
            OkCheckPhase::Armed => {
                if entering && snap_immediate {
                    s.ok_check_phase = OkCheckPhase::Triggered;
                    CheckmarkState::Checked
                } else {
                    s.ok_check_phase = OkCheckPhase::Primed;
                    CheckmarkState::Hidden
                }
            }
            OkCheckPhase::Primed => {
                if entering && (snap_immediate || ready_to_draw) {
                    s.ok_check_phase = OkCheckPhase::Triggered;
                    CheckmarkState::Checked
                } else {
                    CheckmarkState::Hidden
                }
            }
        }
    }

    pub(super) fn reset_ok_check_state(&self) {
        let mut s = self.inner.borrow_mut();
        s.ok_check_state.reset();
        s.ok_check_phase = OkCheckPhase::Armed;
    }
}

/// Configuration for rendering a [`skra_button`].
#[derive(Clone, Debug)]
pub struct ButtonProps {
    /// Stable GPUI element ID for deterministic tests and interaction state.
    pub id: ElementId,
    /// Optional button label (`None` renders a fixed-square icon-only button).
    pub label: Option<SharedString>,
    /// Optional leading vector icon.
    pub leading_icon: Option<UiIcon>,
    /// Optional trailing vector icon.
    pub trailing_icon: Option<UiIcon>,
    /// Visual variant (`Primary`, `Secondary`, `Ghost`, `Destructive`).
    pub variant: ButtonVariant,
    /// Control size tier (`Sm`, `Md`, `Lg`).
    pub size: ControlSize,
    /// Stretches a labeled button to fill its parent container width when `true`.
    pub full_width: bool,
    /// Whether interaction and focus are disabled.
    pub disabled: bool,
    /// Async feedback phase (`Idle`, `Loading`, or `Success { label }`).
    pub status: ButtonStatus,
    /// Optional explicit AccessKit label (recommended for icon-only buttons).
    pub accessibility_label: Option<SharedString>,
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
            full_width: false,
            disabled: false,
            status: ButtonStatus::Idle,
            accessibility_label: None,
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
            full_width: false,
            disabled: false,
            status: ButtonStatus::Idle,
            accessibility_label: None,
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

    /// Stretches a labeled button to fill its parent container width.
    #[must_use]
    pub const fn full_width(mut self, full_width: bool) -> Self {
        self.full_width = full_width;
        self
    }

    /// Marks the button disabled.
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Marks the button loading (locks clicks and smoothly rolls into a centered `Comet` spinner).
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

    /// Sets an explicit AccessKit screen-reader label (especially important for icon-only buttons).
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Attaches a keyboard [`FocusHandle`] (automatically configured with `tab_stop(!disabled)`).
    #[must_use]
    pub fn focus_handle(mut self, handle: FocusHandle) -> Self {
        self.focus_handle = Some(handle);
        self
    }
}

#[must_use]
fn resolve_a11y_label(props: &ButtonProps) -> Option<SharedString> {
    let base = props
        .accessibility_label
        .as_ref()
        .or(props.label.as_ref())
        .cloned();
    match &props.status {
        ButtonStatus::Idle => base,
        ButtonStatus::Loading => Some(match base {
            Some(b) => SharedString::from(format!("{b}, loading")),
            None => SharedString::new_static("Loading"),
        }),
        ButtonStatus::Success { label } => Some(match (label, base) {
            (Some(ok), _) => ok.clone(),
            (None, Some(b)) => SharedString::from(format!("{b}, completed")),
            (None, None) => SharedString::new_static("Completed"),
        }),
    }
}

fn build_button_body(
    theme: &SkraTheme,
    props: &ButtonProps,
    state: &ButtonInteractionState,
    base_fg: gpui_kit::Hsla,
    bright_fg: gpui_kit::Hsla,
    fg_active: bool,
    playback: SpringPlayback,
) -> gpui_kit::AnyElement {
    let content_el = build_animated_button_content(
        theme,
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
    let (morph_armed, seed_from_idle) = state.arm_status_morph(&effective_status);
    if morph_armed {
        wrap_status_morph(
            theme,
            state,
            &StatusMorphSpec {
                status: effective_status,
                last_success_label: state.last_success_label(),
                variant: props.variant,
                size: props.size,
                is_icon_only: props.label.is_none(),
                full_width: props.full_width,
                seed_from_idle,
                fg: bright_fg,
                playback,
            },
            content_el,
        )
    } else {
        content_el
    }
}

/// Renders a cohesive Skra desktop button with GPU super-ellipse surface, smooth hover/press
/// transitions, zero-reflow squash-and-stretch / uniform press physics, ellipsis truncation in
/// constrained containers, AccessKit button semantics, and `Idle -> Loading -> Success` slot-roll.
pub fn skra_button(
    theme: &SkraTheme,
    props: ButtonProps,
    state: &ButtonInteractionState,
    window: &Window,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let is_focused = props
        .focus_handle
        .as_ref()
        .is_some_and(|fh| fh.is_focused(window));
    let lifecycle_mode = if props.disabled {
        ButtonLifecycleMode::Disabled
    } else if props.status.is_idle() {
        ButtonLifecycleMode::Interactive
    } else {
        ButtonLifecycleMode::Locked
    };
    let interactive = lifecycle_mode == ButtonLifecycleMode::Interactive;
    state.sync_lifecycle(lifecycle_mode, is_focused, window.is_window_active());
    if !props.disabled
        && let ButtonStatus::Success { label } = &props.status
    {
        state.record_success_label(label.as_ref());
    }

    let playback = if props.disabled || theme.reduced_motion || theme.is_high_contrast {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let (surface_spec, base_fg, bright_fg) = resolve_surface_spec(theme, &props, state, playback);
    let fg_active = surface_spec.hover_target > 0.5 || surface_spec.press_target > 0.5;
    let body = build_button_body(
        theme, &props, state, base_fg, bright_fg, fg_active, playback,
    );

    let h = theme.scaled(props.size.height_px());
    let mut root = div()
        .id(props.id.clone())
        .role(Role::Button)
        .relative()
        .h(h)
        .flex()
        .items_center()
        .justify_center()
        .child(build_animated_surface(surface_spec))
        .child(body);

    if let Some(lbl) = resolve_a11y_label(&props) {
        root = root.aria_label(lbl);
    }
    if props.label.is_none() {
        root = root.w(h).flex_shrink_0();
    } else if props.full_width {
        root = root.w_full().min_w_0();
    } else {
        root = root.min_w_0().max_w_full();
    }

    if !props.disabled
        && props
            .focus_handle
            .as_ref()
            .is_some_and(|fh| is_focus_visible(fh, window))
    {
        let on_inv = matches!(
            props.variant,
            ButtonVariant::Primary | ButtonVariant::Destructive
        );
        root = root.child(focus_ring_overlay(theme, props.size.radius_px(), on_inv));
    }
    if let Some(handle) = props.focus_handle
        && (!props.disabled || is_focused)
    {
        root = root.track_focus(&handle.tab_stop(!props.disabled));
    }

    let animate_press = !theme.is_high_contrast && !theme.reduced_motion;
    root = attach_button_pointer(root, state, interactive, animate_press, on_click);
    root.test_support().a11y_disabled(!interactive)
}

pub(in crate::ui) fn attach_button_pointer(
    root: gpui_kit::Stateful<gpui_kit::Div>,
    state: &ButtonInteractionState,
    interactive: bool,
    animate_press: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    // Always keep `on_hover` attached so GPUI's persistent `was_hovered` state never desyncs
    // while disabled or loading under a stationary cursor.
    let hov_st = state.clone();
    let root = root.on_hover(move |is_hov, window, _cx| {
        hov_st.set_hovered(*is_hov);
        window.refresh();
    });

    if !interactive {
        return root.on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        });
    }

    let down_st = state.clone();
    let up_st = state.clone();
    let out_st = state.clone();
    let key_down_st = state.clone();
    let key_up_st = state.clone();
    let click_st = state.clone();

    root.on_mouse_down(MouseButton::Left, move |_ev, window, _cx| {
        down_st.begin_press(PressModality::Mouse, animate_press);
        window.refresh();
    })
    .on_mouse_up(MouseButton::Left, move |_ev, window, cx| {
        up_st.end_press(animate_press, window, cx);
        window.refresh();
    })
    .on_mouse_up_out(MouseButton::Left, move |_ev, window, cx| {
        out_st.end_press(animate_press, window, cx);
        window.refresh();
    })
    .on_key_down(move |ev: &KeyDownEvent, window, _cx| {
        if !ev.keystroke.modifiers.modified()
            && matches!(ev.keystroke.key.as_str(), "enter" | "space")
        {
            window.prevent_default();
            if !key_down_st.pressed() {
                key_down_st.begin_press(PressModality::Keyboard, animate_press);
                window.refresh();
            }
        }
    })
    .on_key_up(move |ev: &KeyUpEvent, window, cx| {
        if !ev.keystroke.modifiers.modified()
            && matches!(ev.keystroke.key.as_str(), "enter" | "space")
            && key_up_st.pressed()
        {
            key_up_st.end_press(animate_press, window, cx);
            window.refresh();
        }
    })
    .on_click(move |ev, window, cx| {
        // Release press state even if the caller's `on_click` calls `cx.stop_propagation()`,
        // because GPUI dispatches `on_click` before `on_mouse_up` / `on_key_up`.
        if click_st.pressed() {
            click_st.end_press(animate_press, window, cx);
        }
        on_click(ev, window, cx);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_clears_stuck_press_on_blur_disabled_and_mid_press_loading() {
        let st = ButtonInteractionState::new();
        st.set_hovered(true);

        // Keyboard focus loss clears pressed + impulse while preserving hover sync.
        st.begin_press(PressModality::Keyboard, true);
        assert!(st.pressed() && st.impulse_active());
        st.sync_lifecycle(ButtonLifecycleMode::Interactive, false, true);
        assert!(!st.pressed() && !st.impulse_active());
        assert!(st.hovered());

        // Window blur clears pressed + impulse.
        st.begin_press(PressModality::Mouse, true);
        st.sync_lifecycle(ButtonLifecycleMode::Interactive, true, false);
        assert!(!st.pressed() && !st.impulse_active());

        // Mid-press transition to Loading clears unreleased press + impulse.
        st.begin_press(PressModality::Mouse, true);
        st.sync_lifecycle(ButtonLifecycleMode::Locked, true, true);
        assert!(!st.pressed() && !st.impulse_active());

        // Disabling clears success label & press while retaining GPUI hover mirror.
        let saved = SharedString::from("Saved");
        st.record_success_label(Some(&saved));
        st.begin_press(PressModality::Mouse, true);
        st.sync_lifecycle(ButtonLifecycleMode::Disabled, true, true);
        assert!(!st.pressed() && !st.impulse_active());
        assert!(st.last_success_label().is_none());
        assert!(st.hovered());
    }

    #[test]
    fn status_morph_arms_only_after_leaving_idle_and_seeds_first_transition() {
        let st = ButtonInteractionState::new();
        assert_eq!(st.arm_status_morph(&ButtonStatus::Idle), (false, false));
        assert_eq!(st.arm_status_morph(&ButtonStatus::Loading), (true, true));
        assert_eq!(st.arm_status_morph(&ButtonStatus::Idle), (true, false));

        // Initially mounted in Success skips seeding from Idle AND keeps SnapMounted across double render.
        let fresh = ButtonInteractionState::new();
        assert_eq!(
            fresh.arm_status_morph(&ButtonStatus::Success { label: None }),
            (true, false)
        );
        assert_eq!(
            fresh.inner.borrow().ok_check_phase,
            OkCheckPhase::SnapMounted
        );
        assert_eq!(
            fresh.arm_status_morph(&ButtonStatus::Success { label: None }),
            (true, false)
        );
        assert_eq!(
            fresh.inner.borrow().ok_check_phase,
            OkCheckPhase::SnapMounted
        );
        assert_eq!(
            fresh.step_ok_check_state(true, false, false),
            crate::ui::checkmark::CheckmarkState::Checked
        );
        let _ = fresh.arm_status_morph(&ButtonStatus::Loading);
        assert_eq!(fresh.inner.borrow().ok_check_phase, OkCheckPhase::Triggered);
        fresh.reset_ok_check_state();
        assert_eq!(fresh.inner.borrow().ok_check_phase, OkCheckPhase::Armed);

        // Armed always emits one Hidden priming frame even if `ready_to_draw` is already true
        // (e.g. after a frame drop), then triggers `Checked` on the next ready frame.
        assert_eq!(
            fresh.step_ok_check_state(true, true, false),
            crate::ui::checkmark::CheckmarkState::Hidden
        );
        assert_eq!(fresh.inner.borrow().ok_check_phase, OkCheckPhase::Primed);
        assert_eq!(
            fresh.step_ok_check_state(true, true, false),
            crate::ui::checkmark::CheckmarkState::Checked
        );
        assert_eq!(fresh.inner.borrow().ok_check_phase, OkCheckPhase::Triggered);

        // Reduced Motion / High Contrast snaps directly to Checked without waiting for priming.
        fresh.reset_ok_check_state();
        assert_eq!(
            fresh.step_ok_check_state(true, false, true),
            crate::ui::checkmark::CheckmarkState::Checked
        );
    }
}
