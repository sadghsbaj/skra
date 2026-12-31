//! Skra Desktop `Tooltip` with deterministic per-window `TooltipWarmGroup` behavior.
//!
//! - **Cold open:** `420 ms` hover delay (`200 ms` keyboard focus) + snappy `120 ms` fade/slide
//!   from the anchor edge.
//! - **Warm switch:** Moving to a neighboring tooltip within `300 ms` switches in **`0 ms`**
//!   with zero re-animation (no blink or re-scale).
//! - **Asymmetric Dark readability:** Light Mode uses `#17181B` (`inverse_surface`); Dark Mode
//!   uses elevated graphite `#282A2E` + subtle top-lit rim (never blinding white!).
//! - **Deterministic timers:** Uses GPUI executor timers (`cx.background_executor().timer`) +
//!   monotonic generation counters (zero `Instant::now()` flakes under `TestAppContext`).

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    Anchor, Animation, AnimationExt as _, App, Bounds, Context, ElementId, FontWeight, Global,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Pixels,
    Render, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Task, Window,
    WindowId, anchored, canvas, deferred, div, hsla, point, px, rgb,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{REDUCED_FADE_MS, ease_out_cubic};
use crate::theme::squircle::{ShadowElevation, SquircleStyle, squircle_box};
use crate::ui::kbd::{KbdVariant, Shortcut, kbd};

/// Cold hover delay before showing a tooltip (`420 ms`).
pub const TOOLTIP_COLD_DELAY: Duration = Duration::from_millis(420);

/// Keyboard focus delay before showing a tooltip (`200 ms`, WCAG 1.4.13).
pub const TOOLTIP_FOCUS_DELAY: Duration = Duration::from_millis(200);

/// Warm cooldown window (`300 ms`) during which adjacent tooltips open instantaneously (`0 ms`).
pub const TOOLTIP_WARM_COOLDOWN: Duration = Duration::from_millis(300);

/// Smooth exit fade/slide duration when leaving a tooltip without warm-switching (`85 ms`).
pub const TOOLTIP_EXIT_DURATION: Duration = Duration::from_millis(85);

/// Preferred side relative to the trigger element (auto-flips cleanly near viewport edges).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TooltipSide {
    /// Above the trigger (flips below near top edge).
    #[default]
    Top,
    /// Below the trigger (flips above near bottom edge).
    Bottom,
}

#[derive(Debug, Default)]
struct WindowWarmState {
    active_id: Option<SharedString>,
    warm: bool,
    cooldown_gen: u64,
    cooldown_task: Option<Task<()>>,
}

/// Per-`WindowId` GPUI Global tracking whether tooltips in a window are currently `Warm`.
#[derive(Default)]
pub struct TooltipWarmGroup {
    windows: HashMap<WindowId, WindowWarmState>,
}

impl Global for TooltipWarmGroup {}

impl TooltipWarmGroup {
    /// Returns whether a tooltip opened right now in `window_id` should appear instantaneously.
    #[must_use]
    pub fn is_warm(window_id: WindowId, cx: &App) -> bool {
        cx.try_global::<Self>()
            .and_then(|g| g.windows.get(&window_id))
            .is_some_and(|w| w.warm || w.active_id.is_some())
    }

    /// Returns the ID of the currently active tooltip in `window_id`, if any.
    #[must_use]
    pub fn active_id(window_id: WindowId, cx: &App) -> Option<SharedString> {
        cx.try_global::<Self>()
            .and_then(|g| g.windows.get(&window_id))
            .and_then(|w| w.active_id.clone())
    }

    /// Marks `tooltip_id` as actively shown in `window_id` (cancelling any pending cooldown).
    pub fn mark_shown(window_id: WindowId, tooltip_id: SharedString, cx: &mut App) {
        let group = cx.default_global::<Self>();
        let entry = group.windows.entry(window_id).or_default();
        entry.active_id = Some(tooltip_id);
        entry.warm = true;
        entry.cooldown_gen = entry.cooldown_gen.wrapping_add(1);
        entry.cooldown_task = None;
    }

    /// Marks `tooltip_id` closed and begins the `300 ms` warm cooldown on GPUI's executor.
    pub fn mark_hidden(window_id: WindowId, tooltip_id: &str, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let epoch = {
            let group = cx.global_mut::<Self>();
            let Some(entry) = group.windows.get_mut(&window_id) else {
                return;
            };
            if entry.active_id.as_deref() != Some(tooltip_id) {
                return;
            }
            entry.active_id = None;
            entry.warm = true;
            entry.cooldown_gen = entry.cooldown_gen.wrapping_add(1);
            entry.cooldown_gen
        };
        let task = cx.spawn(async move |cx| {
            cx.background_executor().timer(TOOLTIP_WARM_COOLDOWN).await;
            cx.update(|cx| {
                if cx.has_global::<Self>() {
                    let should_remove = cx
                        .global::<Self>()
                        .windows
                        .get(&window_id)
                        .is_some_and(|e| e.cooldown_gen == epoch && e.active_id.is_none());
                    if should_remove {
                        cx.global_mut::<Self>().windows.remove(&window_id);
                    }
                }
            });
        });
        if let Some(entry) = cx.global_mut::<Self>().windows.get_mut(&window_id) {
            entry.cooldown_task = Some(task);
        }
    }

    /// Clears warm state immediately and removes the window entry (e.g. on `Escape` or `MouseDown`).
    pub fn reset_window(window_id: WindowId, cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().windows.remove(&window_id);
        }
    }
}

/// Entity managing hover delay, warm-group handoff, and anchored tooltip rendering for one target.
pub struct TooltipController {
    id: SharedString,
    text: SharedString,
    shortcut: Option<Shortcut>,
    side: TooltipSide,
    visible: bool,
    opened_warm: bool,
    open_gen: u64,
    delay_task: Option<Task<()>>,
    closing_gen: Option<u64>,
    close_task: Option<Task<()>>,
    trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl TooltipController {
    /// Creates a new [`TooltipController`] with label and optional cross-platform [`Shortcut`].
    #[must_use]
    pub fn new(
        id: impl Into<SharedString>,
        text: impl Into<SharedString>,
        shortcut: Option<Shortcut>,
        side: TooltipSide,
    ) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            shortcut,
            side,
            visible: false,
            opened_warm: false,
            open_gen: 0,
            delay_task: None,
            closing_gen: None,
            close_task: None,
            trigger_bounds: Rc::new(Cell::new(Bounds::default())),
        }
    }

    /// Whether the tooltip is currently visible.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        self.visible
    }

    /// Whether the most recent open was an instant warm-group switch (`0 ms`).
    #[must_use]
    pub const fn opened_warm(&self) -> bool {
        self.opened_warm
    }

    /// Forces the tooltip visible (useful for deterministic headless preview captures).
    pub fn force_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        self.visible = visible;
        self.opened_warm = false;
        self.delay_task = None;
        self.closing_gen = None;
        self.close_task = None;
        cx.notify();
    }

    /// Handles pointer hover transitions on the wrapped target.
    pub fn set_hovered(&mut self, hovered: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.set_triggered(hovered, TOOLTIP_COLD_DELAY, window, cx);
    }

    /// Handles keyboard focus transitions on the wrapped target (`200 ms` delay, WCAG 1.4.13).
    pub fn set_focused(&mut self, focused: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.set_triggered(focused, TOOLTIP_FOCUS_DELAY, window, cx);
    }

    fn set_triggered(
        &mut self,
        active: bool,
        cold_delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let win_id = window.window_handle().window_id();
        self.open_gen = self.open_gen.wrapping_add(1);
        let epoch = self.open_gen;
        self.delay_task = None;

        if active {
            self.closing_gen = None;
            self.close_task = None;
            if TooltipWarmGroup::is_warm(win_id, cx) {
                self.visible = true;
                self.opened_warm = true;
                TooltipWarmGroup::mark_shown(win_id, self.id.clone(), cx);
                cx.notify();
            } else {
                let id_clone = self.id.clone();
                self.delay_task = Some(cx.spawn_in(window, async move |weak, cx| {
                    cx.background_executor().timer(cold_delay).await;
                    let _ = weak.update(cx, |this, cx| {
                        if this.open_gen != epoch {
                            return;
                        }
                        this.visible = true;
                        this.opened_warm = false;
                        TooltipWarmGroup::mark_shown(win_id, id_clone, cx);
                        cx.notify();
                    });
                }));
            }
        } else if self.visible {
            self.visible = false;
            TooltipWarmGroup::mark_hidden(win_id, self.id.as_ref(), cx);
            let exit_dur = if cx.reduce_motion() {
                Duration::from_millis(75)
            } else {
                TOOLTIP_EXIT_DURATION
            };
            self.closing_gen = Some(epoch);
            self.close_task = Some(cx.spawn_in(window, async move |weak, cx| {
                cx.background_executor().timer(exit_dur).await;
                let _ = weak.update(cx, |this, cx| {
                    if this.closing_gen == Some(epoch) {
                        this.closing_gen = None;
                        this.close_task = None;
                        cx.notify();
                    }
                });
            }));
            cx.notify();
        }
    }

    /// Immediately dismisses the tooltip in `0 ms` (called on click, scroll, or `Escape`).
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let win_id = window.window_handle().window_id();
        self.open_gen = self.open_gen.wrapping_add(1);
        self.delay_task = None;
        self.closing_gen = None;
        self.close_task = None;
        if self.visible {
            self.visible = false;
            TooltipWarmGroup::reset_window(win_id, cx);
            cx.notify();
        }
    }

    /// Wraps `child` with hover/click/Escape bindings and renders the deferred anchored tooltip popup.
    pub fn wrap_target(
        &self,
        theme: &SkraTheme,
        child: impl IntoElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui_kit::Div> {
        let bounds_sink = Rc::clone(&self.trigger_bounds);
        let visible_now = self.visible;
        let wrapper_id = ElementId::from(SharedString::from(format!("{}-wrap", self.id)));

        let mut wrapper = div()
            .id(wrapper_id)
            .relative()
            .child(child)
            .on_prepaint(move |b, window, _cx| {
                if bounds_sink.get() != b {
                    bounds_sink.set(b);
                    if visible_now {
                        window.on_next_frame(|w, _cx| w.refresh());
                    }
                }
            })
            .on_hover(cx.listener(|this, is_hov, window, cx| {
                this.set_hovered(*is_hov, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, window, cx| {
                    this.dismiss(window, cx);
                }),
            );

        if self.visible {
            let weak = cx.entity().downgrade();
            let esc_listener = canvas(
                |_, _, _| (),
                move |_, (), window, _cx| {
                    let weak_k = weak.clone();
                    window.on_key_event(move |ev: &KeyDownEvent, _phase, window, cx| {
                        if ev.keystroke.key == "escape" {
                            let _ = weak_k.update(cx, |this, cx| this.dismiss(window, cx));
                        }
                    });
                },
            )
            .absolute()
            .inset_0()
            .size_0();
            wrapper = wrapper
                .child(esc_listener)
                .child(self.render_popup(theme, None));
        } else if let Some(closing_epoch) = self.closing_gen {
            // Suppress outgoing ghost instantaneously when another tooltip took over via warm switch.
            let win_id = window.window_handle().window_id();
            let other_active =
                TooltipWarmGroup::active_id(win_id, cx).is_some_and(|other| other != self.id);
            if !other_active {
                wrapper = wrapper.child(self.render_popup(theme, Some(closing_epoch)));
            }
        }
        wrapper
    }

    fn render_popup(&self, theme: &SkraTheme, closing_epoch: Option<u64>) -> impl IntoElement {
        let p = theme.palette;
        let hc = theme.is_high_contrast;
        let dark = theme.is_dark;

        let (bg, fg) = if hc {
            (p.primary, p.on_primary)
        } else if dark {
            // Elevated graphite (never glaring white in Dark Mode).
            let fill: gpui_kit::Hsla = rgb(0x28_2A2E).into();
            (fill, p.on_surface)
        } else {
            let fill: gpui_kit::Hsla = rgb(0x17_181B).into();
            let text: gpui_kit::Hsla = rgb(0xF4_F3F1).into();
            (fill, text)
        };

        let mut style = SquircleStyle::filled(theme.scaled(9.0), bg);
        if hc {
            style = style.with_border(p.outline, px(1.5));
        } else if dark {
            style = style
                .with_elevation_shadow(ShadowElevation::Overlay, hsla(0.0, 0.0, 0.0, 0.56))
                .with_top_highlight(hsla(0.0, 0.0, 1.0, 0.14), hsla(0.0, 0.0, 1.0, 0.065));
        } else {
            style =
                style.with_elevation_shadow(ShadowElevation::Overlay, hsla(0.0, 0.0, 0.0, 0.18));
        }

        let mut body = h_flex().items_center().gap(theme.scaled(8.0)).child(
            div()
                .whitespace_nowrap()
                .text_size(theme.scaled(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(self.text.clone()),
        );

        if let Some(sc) = &self.shortcut {
            body = body.child(kbd(theme, sc, KbdVariant::Tooltip { fg }, false));
        }

        let bubble = squircle_box(style)
            .id(SharedString::from(format!("{}-popup", self.id)))
            .max_w(theme.scaled(280.0))
            .px(theme.scaled(10.0))
            .py(theme.scaled(6.0))
            .child(body);

        let (attach_anchor, self_anchor, offset_y, slide_sign) = match self.side {
            TooltipSide::Top => (Anchor::TopCenter, Anchor::BottomCenter, -7.0_f32, 3.5_f32),
            TooltipSide::Bottom => (Anchor::BottomCenter, Anchor::TopCenter, 7.0_f32, -3.5_f32),
        };

        let reduced = theme.reduced_motion;
        let animated = if let Some(epoch) = closing_epoch {
            let dur = if reduced {
                Duration::from_millis(75)
            } else {
                TOOLTIP_EXIT_DURATION
            };
            let exit_slide = if self.side == TooltipSide::Top {
                2.5
            } else {
                -2.5
            };
            bubble
                .with_animation(
                    SharedString::from(format!("{}-out-{epoch}", self.id)),
                    Animation::new(dur),
                    move |el, delta: f32| {
                        let eased = ease_out_cubic(delta);
                        let dy = if reduced { 0.0 } else { exit_slide * eased };
                        el.opacity((1.0 - eased).clamp(0.0, 1.0)).top(px(dy))
                    },
                )
                .into_any_element()
        } else if self.opened_warm {
            bubble.test_support().into_any_element()
        } else {
            let dur = if reduced {
                Duration::from_millis(REDUCED_FADE_MS)
            } else {
                Duration::from_millis(110)
            };
            let anim_id = SharedString::from(format!("{}-in-{}", self.id, self.open_gen));
            bubble
                .test_support()
                .with_animation(anim_id, Animation::new(dur), move |el, delta: f32| {
                    let eased = ease_out_cubic(delta);
                    let dy = if reduced {
                        0.0
                    } else {
                        slide_sign * (1.0 - eased)
                    };
                    el.opacity(0.15 + 0.85 * eased).top(px(dy))
                })
                .into_any_element()
        };

        let target_bounds = self.trigger_bounds.get();
        deferred(
            anchored()
                .attach(target_bounds, attach_anchor)
                .anchor(self_anchor)
                .offset(point(px(0.0), theme.scaled(offset_y)))
                .snap_to_window_with_margin(px(8.0))
                .child(animated),
        )
        .with_priority(60)
    }
}

impl Render for TooltipController {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
