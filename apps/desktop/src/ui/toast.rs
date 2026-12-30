//! Calm, focused `Toast` notification queue and bottom-right GPU overlay stack.
//!
//! - Neutral elevated squircle surface (`r = 15 px`, `ShadowElevation::Overlay`) + crisp `9 px`
//!   semantic status dot (never loud full-bleed colored banners).
//! - Bounded queue (`MAX_VISIBLE_TOASTS = 3`, `MAX_QUEUED_TOASTS = 16`, FIFO eviction, dedupe
//!   repeat counter `×2`).
//! - Hover pauses auto-dismiss timers; deterministic GPUI executor timers (zero `Instant::now()`).
//! - `spatial_toast()` entrance/stack motion + `Reduced Motion` opacity fade.

use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    Animation, AnimationExt as _, App, Context, Div, ElementId, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, Window, deferred, div, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{REDUCED_FADE_MS, ease_out_cubic};
use crate::theme::squircle::squircle_box;
use crate::ui::button::{
    ButtonInteractionState, ButtonProps, ButtonVariant, CloseButtonProps, CloseButtonSize,
    CloseButtonVariant, close_button, skra_button,
};
use crate::ui::{ControlSize, overlay_panel_style};

/// Maximum number of simultaneously visible toast cards.
pub const MAX_VISIBLE_TOASTS: usize = 3;

/// Hard cap on total visible + queued toasts (prevents unbounded toast spam).
pub const MAX_QUEUED_TOASTS: usize = 16;

/// Semantic severity driving the `9 px` status dot and default auto-dismiss duration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToastSeverity {
    /// Quiet neutral notification (`4.5 s`).
    #[default]
    Neutral,
    /// Informational accent (`4.5 s`).
    Info,
    /// Positive confirmation (`4.5 s`).
    Success,
    /// Caution (`5.5 s`).
    Warning,
    /// Persistent error (stays until dismissed).
    Error,
}

impl ToastSeverity {
    /// Default auto-dismiss duration (`None` = persistent until manually dismissed).
    #[must_use]
    pub const fn default_duration(self, has_action: bool) -> Option<Duration> {
        match self {
            Self::Error => None,
            Self::Warning => Some(Duration::from_millis(5_500)),
            Self::Neutral | Self::Info | Self::Success => {
                if has_action {
                    Some(Duration::from_millis(6_500))
                } else {
                    Some(Duration::from_millis(4_500))
                }
            }
        }
    }

    #[must_use]
    fn dot_color(self, theme: &SkraTheme) -> Hsla {
        let p = theme.palette;
        match self {
            Self::Neutral => p.on_surface_variant,
            Self::Info => p.tertiary,
            Self::Success => p.success,
            Self::Warning => p.warning,
            Self::Error => p.error,
        }
    }
}

/// Callback invoked when a toast's optional action button is clicked.
pub type ToastActionCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Optional inline action button on a toast (e.g. `Undo`).
#[derive(Clone)]
pub struct ToastAction {
    /// Short button label (e.g. `"Undo"`).
    pub label: SharedString,
    /// Callback invoked when the user clicks the action button.
    pub on_trigger: ToastActionCallback,
}

/// Input specification for enqueueing a toast.
pub struct ToastSpec {
    /// Primary title line.
    pub title: SharedString,
    /// Optional concise secondary description (max 2 lines).
    pub description: Option<SharedString>,
    /// Semantic severity.
    pub severity: ToastSeverity,
    /// Optional deduplication key (collapses duplicate visible toasts with `×N`).
    pub dedupe_key: Option<SharedString>,
    /// Optional inline action button (e.g. `Undo`).
    pub action: Option<ToastAction>,
}

/// Internal toast entry stored in [`ToastQueue`].
pub struct ToastRecord {
    /// Monotonic unique ID.
    pub id: u64,
    /// Title text.
    pub title: SharedString,
    /// Optional description text.
    pub description: Option<SharedString>,
    /// Severity level.
    pub severity: ToastSeverity,
    /// Optional dedupe key.
    pub dedupe_key: Option<SharedString>,
    /// Repeat counter (`>= 1`).
    pub repeat_count: u32,
    /// Optional action button.
    pub action: Option<ToastAction>,
    /// Auto-dismiss duration.
    pub duration: Option<Duration>,
    /// Generation counter for timer cancellation on dedupe/hover-resume.
    pub timer_gen: u64,
    action_btn_state: ButtonInteractionState,
    close_btn_state: ButtonInteractionState,
}

/// Outcome of [`ToastQueue::push`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToastPushOutcome {
    /// Assigned or deduped toast ID.
    pub id: u64,
    /// Active timer generation counter for this toast.
    pub timer_gen: u64,
    /// Auto-dismiss duration (`None` for persistent Error toasts).
    pub duration: Option<Duration>,
    /// ID of the toast evicted due to `MAX_QUEUED_TOASTS`, if any.
    pub evicted_id: Option<u64>,
}

/// Pure, bounded toast queue with dedupe collapse and deterministic FIFO eviction.
#[derive(Default)]
pub struct ToastQueue {
    next_id: u64,
    items: VecDeque<ToastRecord>,
}

impl ToastQueue {
    /// Creates an empty [`ToastQueue`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of active + queued toasts.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the queue has no toasts.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Returns the currently visible slice (up to [`MAX_VISIBLE_TOASTS`]).
    #[must_use]
    pub fn visible(&self) -> Vec<&ToastRecord> {
        self.items.iter().take(MAX_VISIBLE_TOASTS).collect()
    }

    /// Enqueues a toast or collapses it into an existing matching visible toast.
    pub fn push(&mut self, spec: ToastSpec) -> ToastPushOutcome {
        // Dedupe against visible toasts.
        for existing in self.items.iter_mut().take(MAX_VISIBLE_TOASTS) {
            let matches_key = match (&existing.dedupe_key, &spec.dedupe_key) {
                (Some(a), Some(b)) => a == b,
                (None, None) => {
                    existing.severity == spec.severity
                        && existing.title == spec.title
                        && existing.description == spec.description
                }
                _ => false,
            };
            if matches_key {
                existing.repeat_count = existing.repeat_count.saturating_add(1);
                existing.timer_gen = existing.timer_gen.wrapping_add(1);
                return ToastPushOutcome {
                    id: existing.id,
                    timer_gen: existing.timer_gen,
                    duration: existing.duration,
                    evicted_id: None,
                };
            }
        }

        // Enforce hard queue cap via FIFO eviction (preferring oldest non-error toast).
        let evicted_id = if self.items.len() >= MAX_QUEUED_TOASTS {
            let evict_idx = self
                .items
                .iter()
                .position(|t| t.severity != ToastSeverity::Error)
                .unwrap_or(0);
            self.items.remove(evict_idx).map(|t| t.id)
        } else {
            None
        };

        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let duration = spec.severity.default_duration(spec.action.is_some());
        self.items.push_back(ToastRecord {
            id,
            title: spec.title,
            description: spec.description,
            severity: spec.severity,
            dedupe_key: spec.dedupe_key,
            repeat_count: 1,
            action: spec.action,
            duration,
            timer_gen: 1,
            action_btn_state: ButtonInteractionState::new(),
            close_btn_state: ButtonInteractionState::new(),
        });
        ToastPushOutcome {
            id,
            timer_gen: 1,
            duration,
            evicted_id,
        }
    }

    /// Removes the toast with `id` if present.
    pub fn dismiss(&mut self, id: u64) -> bool {
        if let Some(pos) = self.items.iter().position(|t| t.id == id) {
            let _ = self.items.remove(pos);
            true
        } else {
            false
        }
    }

    /// Clears all toasts.
    pub fn clear(&mut self) {
        self.items.clear();
    }
}

/// Entity owning a [`ToastQueue`], hover-pausing auto-dismiss tasks, and rendering the overlay.
pub struct ToastHost {
    queue: ToastQueue,
    hovered_id: Option<u64>,
    timers: Vec<(u64, u64, Task<()>)>,
}

impl ToastHost {
    /// Creates an empty [`ToastHost`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            queue: ToastQueue::new(),
            hovered_id: None,
            timers: Vec::new(),
        }
    }

    /// Read-only access to the underlying [`ToastQueue`].
    #[must_use]
    pub const fn queue(&self) -> &ToastQueue {
        &self.queue
    }

    /// Number of currently live auto-dismiss timer tasks (for testing leak-freedom).
    #[must_use]
    pub fn active_timer_count(&self) -> usize {
        self.timers.len()
    }

    /// Enqueues a toast and syncs auto-dismiss timers for currently visible toasts.
    pub fn push(&mut self, spec: ToastSpec, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        let out = self.queue.push(spec);
        if let Some(evicted) = out.evicted_id {
            self.timers.retain(|(tid, _, _)| *tid != evicted);
            if self.hovered_id == Some(evicted) {
                self.hovered_id = None;
            }
        }
        self.sync_visible_timers(window, cx);
        cx.notify();
        out.id
    }

    /// Dismisses a single toast by ID (without window promotion).
    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.timers.retain(|(tid, _, _)| *tid != id);
        if self.hovered_id == Some(id) {
            self.hovered_id = None;
        }
        if self.queue.dismiss(id) {
            cx.notify();
        }
    }

    /// Dismisses a toast by ID and immediately starts timers for any newly promoted queued toast.
    pub fn dismiss_in(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.timers.retain(|(tid, _, _)| *tid != id);
        if self.hovered_id == Some(id) {
            self.hovered_id = None;
        }
        if self.queue.dismiss(id) {
            self.sync_visible_timers(window, cx);
            cx.notify();
        }
    }

    /// Atomically extracts a toast's action callback and dismisses it (preventing double-invoke
    /// races and allowing callers to invoke the callback outside the `ToastHost` entity lease).
    pub fn take_action_and_dismiss(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<ToastActionCallback> {
        let cb = self
            .queue
            .items
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.action.as_ref().map(|a| Rc::clone(&a.on_trigger)));
        self.dismiss_in(id, window, cx);
        cb
    }

    /// Atomically dismisses `id` and defers its action callback (re-entrancy safe: callbacks may
    /// push new toasts onto `ToastHost` without GPUI double-lease panics).
    pub fn trigger_action(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(callback) = self.take_action_and_dismiss(id, window, cx) {
            window.defer(cx, move |window, cx| callback(window, cx));
            true
        } else {
            false
        }
    }

    /// Pauses or resumes auto-dismiss when pointer enters/leaves a toast card.
    pub fn set_hovered(
        &mut self,
        id: u64,
        hovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if hovered {
            let prev = self.hovered_id.replace(id);
            self.timers.retain(|(tid, _, _)| *tid != id);
            if let Some(prev_id) = prev
                && prev_id != id
            {
                self.bump_timer_gen(prev_id);
                self.sync_visible_timers(window, cx);
            }
        } else if self.hovered_id == Some(id) {
            self.hovered_id = None;
            self.bump_timer_gen(id);
            self.sync_visible_timers(window, cx);
        }
    }

    fn bump_timer_gen(&mut self, id: u64) {
        if let Some(rec) = self.queue.items.iter_mut().find(|t| t.id == id) {
            rec.timer_gen = rec.timer_gen.wrapping_add(1);
        }
    }

    /// Ensures only currently visible (`0..MAX_VISIBLE_TOASTS`), non-hovered toasts have active
    /// auto-dismiss timers, and prunes any stale timer handles.
    fn sync_visible_timers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible_specs: Vec<(u64, u64, Option<Duration>)> = self
            .queue
            .items
            .iter()
            .take(MAX_VISIBLE_TOASTS)
            .map(|t| (t.id, t.timer_gen, t.duration))
            .collect();

        self.timers.retain(|(tid, epoch, _)| {
            Some(*tid) != self.hovered_id
                && visible_specs
                    .iter()
                    .any(|(vid, vep, dur)| *vid == *tid && *vep == *epoch && dur.is_some())
        });

        for (id, epoch, duration) in visible_specs {
            if Some(id) == self.hovered_id {
                continue;
            }
            let Some(dur) = duration else {
                continue;
            };
            let already_armed = self
                .timers
                .iter()
                .any(|(tid, ep, _)| *tid == id && *ep == epoch);
            if !already_armed {
                self.schedule_dismiss(id, epoch, dur, window, cx);
            }
        }
    }

    fn schedule_dismiss(
        &mut self,
        id: u64,
        epoch: u64,
        dur: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.timers.retain(|(tid, _, _)| *tid != id);
        let task = cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(dur).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.timers
                    .retain(|(tid, ep, _)| !(*tid == id && *ep == epoch));
                if this.hovered_id == Some(id) {
                    return;
                }
                let still_matches = this
                    .queue
                    .items
                    .iter()
                    .take(MAX_VISIBLE_TOASTS)
                    .any(|t| t.id == id && t.timer_gen == epoch);
                if still_matches {
                    this.dismiss_in(id, window, cx);
                }
            });
        });
        self.timers.push((id, epoch, task));
    }

    /// Renders the deferred bottom-right toast stack overlay (`priority = 100`).
    pub fn render_overlay(
        &self,
        theme: &SkraTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let visible = self.queue.visible();
        if visible.is_empty() {
            return None;
        }

        let mut stack = v_flex()
            .id("skra-toast-stack")
            .gap(theme.scaled(10.0))
            .items_end();
        for rec in visible {
            stack = stack.child(Self::render_toast_card(theme, rec, window, cx));
        }

        let inset = theme.scaled(20.0);
        Some(
            deferred(
                div()
                    .absolute()
                    .bottom(inset)
                    .right(inset)
                    .child(stack.test_support()),
            )
            .with_priority(100)
            .into_any_element(),
        )
    }

    fn render_toast_card(
        theme: &SkraTheme,
        rec: &ToastRecord,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = rec.id;
        let reduced = theme.reduced_motion;
        let dur = if reduced {
            Duration::from_millis(REDUCED_FADE_MS)
        } else {
            Duration::from_millis(200)
        };

        div().child(
            squircle_box(overlay_panel_style(theme, 15.0))
                .id(ElementId::from(SharedString::from(format!(
                    "toast-card-{id}"
                ))))
                .min_w(theme.scaled(300.0))
                .max_w(theme.scaled(400.0))
                .pl(theme.scaled(14.0))
                .pr(theme.scaled(12.0))
                .py(theme.scaled(12.0))
                .occlude()
                .on_hover(cx.listener(move |this, is_hov, window, cx| {
                    this.set_hovered(id, *is_hov, window, cx);
                }))
                .child(Self::render_toast_inner(theme, rec, window, cx))
                .with_animation(
                    SharedString::from(format!("toast-in-{id}")),
                    Animation::new(dur),
                    move |el, delta: f32| {
                        let eased = ease_out_cubic(delta);
                        let dy = if reduced { 0.0 } else { 14.0 * (1.0 - eased) };
                        el.opacity(0.15 + 0.85 * eased).top(px(dy))
                    },
                ),
        )
    }

    fn render_toast_inner(
        theme: &SkraTheme,
        rec: &ToastRecord,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = theme.palette;
        let id = rec.id;
        let title_text = if rec.repeat_count > 1 {
            SharedString::from(format!("{} (×{})", rec.title, rec.repeat_count))
        } else {
            rec.title.clone()
        };

        let mut copy = v_flex().flex_1().min_w_0().gap(theme.scaled(2.0)).child(
            div()
                .text_size(theme.scaled(14.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.on_surface)
                .child(title_text),
        );
        if let Some(desc) = &rec.description {
            copy = copy.child(
                div()
                    .text_size(theme.scaled(13.5))
                    .text_color(p.on_surface_variant)
                    .child(desc.clone()),
            );
        }

        let mut row = h_flex()
            .w_full()
            .items_start()
            .gap(theme.scaled(10.0))
            .child(
                div()
                    .mt(theme.scaled(5.5))
                    .size(theme.scaled(9.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rec.severity.dot_color(theme)),
            )
            .child(copy);

        if let Some(act) = &rec.action {
            let dismiss_handle = cx.entity().downgrade();
            row = row.child(skra_button(
                theme,
                ButtonProps::labeled(
                    SharedString::from(format!("toast-{id}-action")),
                    act.label.clone(),
                )
                .variant(ButtonVariant::Secondary)
                .size(ControlSize::Sm),
                &rec.action_btn_state,
                window,
                move |_ev, window, cx| {
                    let taken = dismiss_handle
                        .update(cx, |this, cx| this.take_action_and_dismiss(id, window, cx))
                        .ok()
                        .flatten();
                    if let Some(cb) = taken {
                        cb(window, cx);
                    }
                },
            ));
        }

        let close_handle = cx.entity().downgrade();
        row.child(close_button(
            theme,
            CloseButtonProps::new(
                SharedString::from(format!("toast-{id}-close")),
                CloseButtonVariant::Ghost,
                CloseButtonSize::Sm,
            ),
            &rec.close_btn_state,
            window,
            move |_ev, window, cx| {
                let _ = close_handle.update(cx, |this, cx| this.dismiss_in(id, window, cx));
            },
        ))
    }
}

impl Default for ToastHost {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_queue_dedupes_visible_and_caps_via_fifo() {
        let mut q = ToastQueue::new();
        let out1 = q.push(ToastSpec {
            title: "Saved".into(),
            description: None,
            severity: ToastSeverity::Success,
            dedupe_key: Some("save".into()),
            action: None,
        });
        let out2 = q.push(ToastSpec {
            title: "Saved".into(),
            description: None,
            severity: ToastSeverity::Success,
            dedupe_key: Some("save".into()),
            action: None,
        });
        assert_eq!(out1.id, out2.id);
        assert_eq!(q.len(), 1);
        assert_eq!(q.visible()[0].repeat_count, 2);

        for i in 0..25 {
            let _ = q.push(ToastSpec {
                title: format!("Notice {i}").into(),
                description: None,
                severity: ToastSeverity::Info,
                dedupe_key: None,
                action: None,
            });
        }
        assert_eq!(q.len(), MAX_QUEUED_TOASTS);
        assert_eq!(q.visible().len(), MAX_VISIBLE_TOASTS);
    }
}
