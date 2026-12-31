//! Skra Desktop `Toast` overlay with newest-first bounded `ToastQueue`, crisp `16 px` semantic
//! vector icons, pixel-centered 1-line & 2-line alignment, spring `bottom` stack reflow, and
//! smooth non-interactive slide-right exit animations.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    Animation, AnimationExt as _, App, Context, Div, ElementId, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, SharedString,
    SpringAnimation, StatefulInteractiveElement as _, Styled as _, Task, Window, deferred, div, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{REDUCED_FADE_MS, ease_out_cubic, spatial_toast};
use crate::theme::squircle::squircle_box;
use crate::ui::button::{
    ButtonInteractionState, ButtonProps, ButtonVariant, CloseButtonProps, CloseButtonSize,
    CloseButtonVariant, close_button, skra_button,
};
use crate::ui::{ControlSize, UiIcon, overlay_panel_style, render_icon};

/// Maximum simultaneously visible toasts in the bottom-right stack.
pub const MAX_VISIBLE_TOASTS: usize = 3;

/// Hard upper bound on active + queued persistent error toasts.
pub const MAX_QUEUED_TOASTS: usize = 16;

/// Smooth slide-right + fade exit duration for dismissed/evicted toasts (`160 ms`).
pub const TOAST_EXIT_DURATION: Duration = Duration::from_millis(160);

/// Semantic severity communicating tone via a crisp `16 px` vector icon (never tinted cards!).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToastSeverity {
    /// Neutral calm feedback (`4.5 s`).
    #[default]
    Neutral,
    /// Informational accent (`4.5 s`).
    Info,
    /// Positive completion (`4.5 s`).
    Success,
    /// Attention warning (`6.0 s`).
    Warning,
    /// Critical error (persistent until dismissed).
    Error,
}

impl ToastSeverity {
    /// Default auto-dismiss duration (`None` = persistent until manually dismissed).
    #[must_use]
    pub const fn default_duration(self, has_action: bool) -> Option<Duration> {
        match self {
            Self::Error => None,
            Self::Warning => Some(Duration::from_millis(if has_action { 7500 } else { 6000 })),
            Self::Neutral | Self::Info | Self::Success => {
                Some(Duration::from_millis(if has_action { 7000 } else { 4500 }))
            }
        }
    }

    #[must_use]
    const fn icon(self) -> UiIcon {
        match self {
            Self::Success => UiIcon::CheckCircle,
            Self::Info | Self::Neutral => UiIcon::InfoCircle,
            Self::Warning => UiIcon::AlertTriangle,
            Self::Error => UiIcon::AlertCircle,
        }
    }

    #[must_use]
    fn icon_color(self, theme: &SkraTheme) -> Hsla {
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

/// Callback invoked when a toast's optional action button (e.g. `Undo`) is clicked.
pub type ToastActionCallback = Rc<dyn Fn(&mut Window, &mut App)>;

/// Optional action button attached to a toast.
#[derive(Clone)]
pub struct ToastAction {
    /// Short label (e.g. `"Undo"`).
    pub label: SharedString,
    /// Action callback.
    pub on_trigger: ToastActionCallback,
}

/// Input specification for enqueueing a toast.
#[derive(Clone)]
pub struct ToastSpec {
    /// Primary short message.
    pub title: SharedString,
    /// Optional secondary detail line.
    pub description: Option<SharedString>,
    /// Semantic severity.
    pub severity: ToastSeverity,
    /// Optional deduplication key; matching visible toasts increment `(×N)` & promote to front.
    pub dedupe_key: Option<SharedString>,
    /// Optional single action button (e.g. `Undo`).
    pub action: Option<ToastAction>,
}

/// Active toast record stored inside [`ToastQueue`].
#[derive(Clone)]
pub struct ToastRecord {
    /// Unique monotonic ID.
    pub id: u64,
    /// Primary title.
    pub title: SharedString,
    /// Optional description.
    pub description: Option<SharedString>,
    /// Semantic severity.
    pub severity: ToastSeverity,
    /// Optional deduplication key.
    pub dedupe_key: Option<SharedString>,
    /// Repeat count for collapsed duplicates (`>= 1`).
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
pub struct ToastPushOutcome {
    /// Assigned or deduped toast ID.
    pub id: u64,
    /// Active timer generation counter for this toast.
    pub timer_gen: u64,
    /// Auto-dismiss duration (`None` for persistent Error toasts).
    pub duration: Option<Duration>,
    /// Evicted visible toast record (when pushing a 4th toast displaces the oldest transient toast).
    pub evicted: Option<ToastRecord>,
}

/// Bounded newest-first toast queue:
/// - `items[0]` is ALWAYS the newest toast (anchored at bottom-right so new toasts appear immediately).
/// - When > `MAX_VISIBLE_TOASTS` (3) exist, the oldest visible non-`Error` toast is evicted cleanly
///   into the exit animation instead of hiding the newest toast behind an aging backlog.
/// - Only simultaneous persistent `Error` toasts (>3) queue in the hidden backlog (up to `16`).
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

    /// Returns the currently visible slice (up to [`MAX_VISIBLE_TOASTS`], newest at index `0`).
    #[must_use]
    pub fn visible(&self) -> Vec<&ToastRecord> {
        self.items.iter().take(MAX_VISIBLE_TOASTS).collect()
    }

    /// Enqueues a toast at index `0` (immediately visible!) or collapses it into a matching visible
    /// toast and promotes it to index `0`.
    pub fn push(&mut self, spec: ToastSpec) -> ToastPushOutcome {
        if let Some(pos) = self.find_visible_dedupe(&spec)
            && let Some(mut existing) = self.items.remove(pos)
        {
            existing.repeat_count = existing.repeat_count.saturating_add(1);
            existing.timer_gen = existing.timer_gen.wrapping_add(1);
            let out = ToastPushOutcome {
                id: existing.id,
                timer_gen: existing.timer_gen,
                duration: existing.duration,
                evicted: None,
            };
            self.items.push_front(existing);
            return out;
        }

        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let duration = spec.severity.default_duration(spec.action.is_some());
        self.items.push_front(ToastRecord {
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

        let evicted = self.enforce_visible_and_queue_caps();
        ToastPushOutcome {
            id,
            timer_gen: 1,
            duration,
            evicted,
        }
    }

    fn find_visible_dedupe(&self, spec: &ToastSpec) -> Option<usize> {
        self.items
            .iter()
            .take(MAX_VISIBLE_TOASTS)
            .position(|existing| match (&existing.dedupe_key, &spec.dedupe_key) {
                (Some(a), Some(b)) => a == b,
                (None, None) => {
                    existing.severity == spec.severity
                        && existing.title == spec.title
                        && existing.description == spec.description
                }
                _ => false,
            })
    }

    fn enforce_visible_and_queue_caps(&mut self) -> Option<ToastRecord> {
        // When > MAX_VISIBLE_TOASTS exist, evict the oldest non-Error toast that just fell off
        // the visible stack (index 3 down to 1) so newest toasts replace oldest transient ones.
        if self.items.len() > MAX_VISIBLE_TOASTS {
            let overflow_idx = self
                .items
                .iter()
                .enumerate()
                .skip(MAX_VISIBLE_TOASTS)
                .rev()
                .find(|(_, t)| t.severity != ToastSeverity::Error)
                .map(|(i, _)| i);
            if let Some(idx) = overflow_idx {
                return self.items.remove(idx);
            }
        }
        if self.items.len() > MAX_QUEUED_TOASTS {
            return self.items.pop_back();
        }
        None
    }

    /// Removes and returns `(was_visible, record)` for `id` if present.
    pub fn take(&mut self, id: u64) -> Option<(bool, ToastRecord)> {
        let pos = self.items.iter().position(|t| t.id == id)?;
        let was_visible = pos < MAX_VISIBLE_TOASTS;
        self.items.remove(pos).map(|rec| (was_visible, rec))
    }

    /// Removes the toast with `id` if present.
    pub fn dismiss(&mut self, id: u64) -> bool {
        self.take(id).is_some()
    }

    /// Clears all toasts.
    pub fn clear(&mut self) {
        self.items.clear();
    }
}

struct ExitingToast {
    record: ToastRecord,
    frozen_bottom: Pixels,
    exit_epoch: u64,
    _task: Task<()>,
}

/// Entity owning a [`ToastQueue`], hover-pausing auto-dismiss tasks, measured card heights for
/// spring reflow, and non-interactive exit ghosts.
pub struct ToastHost {
    queue: ToastQueue,
    hovered_id: Option<u64>,
    timers: Vec<(u64, u64, Task<()>)>,
    card_heights: Rc<RefCell<HashMap<u64, Pixels>>>,
    exiting: Vec<ExitingToast>,
    exit_gen: u64,
}

impl ToastHost {
    /// Creates an empty [`ToastHost`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            queue: ToastQueue::new(),
            hovered_id: None,
            timers: Vec::new(),
            card_heights: Rc::new(RefCell::new(HashMap::new())),
            exiting: Vec::new(),
            exit_gen: 0,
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

    /// Enqueues a toast at index `0` (immediately visible!) and syncs visible timers.
    pub fn push(&mut self, spec: ToastSpec, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        if let Some(dk) = &spec.dedupe_key {
            self.exiting
                .retain(|e| e.record.dedupe_key.as_ref() != Some(dk));
        }
        let prev_positions = self.compute_visible_bottoms(1.0);
        let out = self.queue.push(spec);
        if let Some(evicted) = out.evicted {
            self.timers.retain(|(tid, _, _)| *tid != evicted.id);
            if self.hovered_id == Some(evicted.id) {
                self.hovered_id = None;
            }
            let frozen = prev_positions
                .get(&evicted.id)
                .copied()
                .unwrap_or_else(|| px(150.0));
            self.spawn_exit_ghost(evicted, frozen, window, cx);
        }
        self.sync_visible_timers(window, cx);
        cx.notify();
        out.id
    }

    /// Dismisses a single toast by ID (immediate, without exit animation).
    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.timers.retain(|(tid, _, _)| *tid != id);
        if self.hovered_id == Some(id) {
            self.hovered_id = None;
        }
        self.card_heights.borrow_mut().remove(&id);
        if self.queue.dismiss(id) {
            cx.notify();
        }
    }

    /// Dismisses a toast by ID with a smooth non-interactive slide-right exit animation and
    /// promotes timers for any newly visible queued toast.
    pub fn dismiss_in(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let prev_positions = self.compute_visible_bottoms(1.0);
        self.timers.retain(|(tid, _, _)| *tid != id);
        if self.hovered_id == Some(id) {
            self.hovered_id = None;
        }
        if let Some((was_visible, record)) = self.queue.take(id) {
            if was_visible {
                let frozen = prev_positions.get(&id).copied().unwrap_or_else(|| px(0.0));
                self.spawn_exit_ghost(record, frozen, window, cx);
            }
            self.card_heights.borrow_mut().remove(&id);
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

    /// Atomically dismisses `id` and defers its action callback (re-entrancy safe).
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

    fn spawn_exit_ghost(
        &mut self,
        record: ToastRecord,
        frozen_bottom: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.exit_gen = self.exit_gen.wrapping_add(1);
        let epoch = self.exit_gen;
        let id = record.id;
        let dur = if cx.reduce_motion() {
            Duration::from_millis(120)
        } else {
            TOAST_EXIT_DURATION
        };
        let task = cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(dur).await;
            let _ = weak.update(cx, |this, cx| {
                let before = this.exiting.len();
                this.exiting
                    .retain(|e| !(e.record.id == id && e.exit_epoch == epoch));
                if this.exiting.len() != before {
                    cx.notify();
                }
            });
        });
        if self.exiting.len() >= MAX_VISIBLE_TOASTS {
            let _ = self.exiting.remove(0);
        }
        self.exiting.push(ExitingToast {
            record,
            frozen_bottom,
            exit_epoch: epoch,
            _task: task,
        });
    }

    fn bump_timer_gen(&mut self, id: u64) {
        if let Some(rec) = self.queue.items.iter_mut().find(|t| t.id == id) {
            rec.timer_gen = rec.timer_gen.wrapping_add(1);
        }
    }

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

    fn compute_visible_bottoms(&self, scale: f32) -> HashMap<u64, Pixels> {
        let heights = self.card_heights.borrow();
        let gap = 10.0 * scale;
        let mut cursor_y = 0.0_f32;
        let mut out = HashMap::with_capacity(MAX_VISIBLE_TOASTS);
        for rec in self.queue.visible() {
            out.insert(rec.id, px(cursor_y));
            let est_h = if rec.description.is_some() {
                68.0 * scale
            } else {
                48.0 * scale
            };
            let h = heights.get(&rec.id).map_or(est_h, |p| f32::from(*p));
            cursor_y += h + gap;
        }
        out
    }

    /// Renders the deferred bottom-right toast stack overlay (`priority = 100`).
    pub fn render_overlay(
        &self,
        theme: &SkraTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let visible = self.queue.visible();
        if visible.is_empty() && self.exiting.is_empty() {
            return None;
        }

        let bottoms = self.compute_visible_bottoms(theme.scale_factor);
        let mut stack = div()
            .id("skra-toast-stack")
            .relative()
            .w(theme.scaled(400.0))
            .h(theme.scaled(320.0));

        // Render exiting ghosts behind active cards so remaining toasts glide smoothly over them.
        for ghost in &self.exiting {
            stack = stack.child(Self::render_exiting_toast(theme, ghost, window));
        }

        // Render visible toasts positioned via spring `bottom` coordinates (newest at bottom = 0).
        for rec in visible {
            let target_bottom = bottoms.get(&rec.id).copied().unwrap_or_else(|| px(0.0));
            stack = stack.child(self.render_toast_card(theme, rec, target_bottom, window, cx));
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

    fn render_exiting_toast(
        theme: &SkraTheme,
        ghost: &ExitingToast,
        window: &Window,
    ) -> impl IntoElement {
        let id = ghost.record.id;
        let epoch = ghost.exit_epoch;
        let reduced = theme.reduced_motion;
        let dur = if reduced {
            Duration::from_millis(120)
        } else {
            TOAST_EXIT_DURATION
        };
        let has_desc = ghost.record.description.is_some();

        let card = squircle_box(overlay_panel_style(theme, 15.0))
            .min_w(theme.scaled(312.0))
            .max_w(theme.scaled(400.0))
            .pl(theme.scaled(14.0))
            .pr(theme.scaled(10.0))
            .py(theme.scaled(if has_desc { 12.0 } else { 10.0 }))
            .child(Self::render_toast_inner_static(
                theme,
                &ghost.record,
                window,
            ));

        div()
            .absolute()
            .right_0()
            .bottom(ghost.frozen_bottom)
            .child(card)
            .with_animation(
                SharedString::from(format!("toast-out-{id}-{epoch}")),
                Animation::new(dur),
                move |el, delta: f32| {
                    let eased = ease_out_cubic(delta);
                    let dx = if reduced { 0.0 } else { 24.0 * eased };
                    el.opacity((1.0 - eased).clamp(0.0, 1.0)).left(px(dx))
                },
            )
    }

    fn render_toast_card(
        &self,
        theme: &SkraTheme,
        rec: &ToastRecord,
        target_bottom: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = rec.id;
        let has_desc = rec.description.is_some();
        let reduced = theme.reduced_motion;
        let dur = if reduced {
            Duration::from_millis(REDUCED_FADE_MS)
        } else {
            Duration::from_millis(220)
        };
        let heights_sink = Rc::clone(&self.card_heights);

        let card = squircle_box(overlay_panel_style(theme, 15.0))
            .id(ElementId::from(SharedString::from(format!(
                "toast-card-{id}"
            ))))
            .min_w(theme.scaled(312.0))
            .max_w(theme.scaled(400.0))
            .min_h(theme.scaled(if has_desc { 58.0 } else { 46.0 }))
            .pl(theme.scaled(14.0))
            .pr(theme.scaled(10.0))
            .py(theme.scaled(if has_desc { 12.0 } else { 10.0 }))
            .occlude()
            .on_prepaint(move |b, window, _cx| {
                let mut map = heights_sink.borrow_mut();
                if map.get(&id).copied() != Some(b.size.height) {
                    map.insert(id, b.size.height);
                    window.on_next_frame(|w, _cx| w.refresh());
                }
            })
            .on_hover(cx.listener(move |this, is_hov, window, cx| {
                this.set_hovered(id, *is_hov, window, cx);
            }))
            .child(Self::render_toast_inner(theme, rec, window, cx))
            .with_animation(
                SharedString::from(format!("toast-in-{id}")),
                Animation::new(dur),
                move |el, delta: f32| {
                    let eased = ease_out_cubic(delta);
                    let dy = if reduced { 0.0 } else { 16.0 * (1.0 - eased) };
                    el.opacity(0.15 + 0.85 * eased).top(px(dy))
                },
            );

        div().absolute().right_0().child(card).with_spring(
            SharedString::from(format!("toast-y-{id}")),
            SpringAnimation::new(spatial_toast())
                .to(target_bottom)
                .with_epsilon(0.25),
            gpui_kit::Styled::bottom,
        )
    }

    fn render_toast_copy(theme: &SkraTheme, rec: &ToastRecord) -> Div {
        let p = theme.palette;
        let title_text = if rec.repeat_count > 1 {
            SharedString::from(format!("{} (×{})", rec.title, rec.repeat_count))
        } else {
            rec.title.clone()
        };
        let mut copy = v_flex().flex_1().min_w_0().gap(theme.scaled(2.0)).child(
            div()
                .text_size(theme.scaled(14.5))
                .line_height(theme.scaled(20.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.on_surface)
                .child(title_text),
        );
        if let Some(desc) = &rec.description {
            copy = copy.child(
                div()
                    .text_size(theme.scaled(13.0))
                    .line_height(theme.scaled(18.0))
                    .text_color(p.on_surface_variant)
                    .child(desc.clone()),
            );
        }
        copy
    }

    fn render_toast_inner_static(theme: &SkraTheme, rec: &ToastRecord, window: &Window) -> Div {
        let has_desc = rec.description.is_some();
        let icon = div()
            .mt(theme.scaled(if has_desc { 2.0 } else { 0.0 }))
            .child(render_icon(
                rec.severity.icon(),
                theme.scaled(16.0),
                1.85,
                rec.severity.icon_color(theme),
            ));

        let mut actions = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(theme.scaled(4.0));
        if let Some(act) = &rec.action {
            actions = actions.child(skra_button(
                theme,
                ButtonProps::labeled(
                    SharedString::from(format!("toast-ghost-{}-action", rec.id)),
                    act.label.clone(),
                )
                .variant(ButtonVariant::Secondary)
                .size(ControlSize::Sm),
                &rec.action_btn_state,
                window,
                |_, _, _| {},
            ));
        }
        actions = actions.child(close_button(
            theme,
            CloseButtonProps::new(
                SharedString::from(format!("toast-ghost-{}-close", rec.id)),
                CloseButtonVariant::Ghost,
                CloseButtonSize::Sm,
            ),
            &rec.close_btn_state,
            window,
            |_, _, _| {},
        ));

        let row = if has_desc {
            h_flex().items_start()
        } else {
            h_flex().items_center()
        };
        row.w_full()
            .gap(theme.scaled(10.0))
            .child(icon)
            .child(Self::render_toast_copy(theme, rec))
            .child(div().flex_shrink_0().self_center().child(actions))
    }

    fn render_toast_inner(
        theme: &SkraTheme,
        rec: &ToastRecord,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = rec.id;
        let has_desc = rec.description.is_some();
        let icon = div()
            .mt(theme.scaled(if has_desc { 2.0 } else { 0.0 }))
            .child(render_icon(
                rec.severity.icon(),
                theme.scaled(16.0),
                1.85,
                rec.severity.icon_color(theme),
            ));

        let mut actions = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(theme.scaled(4.0));
        if let Some(act) = &rec.action {
            let dismiss_handle = cx.entity().downgrade();
            actions = actions.child(skra_button(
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
        actions = actions.child(close_button(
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
        ));

        let row = if has_desc {
            h_flex().items_start()
        } else {
            h_flex().items_center()
        };
        row.w_full()
            .gap(theme.scaled(10.0))
            .child(icon)
            .child(Self::render_toast_copy(theme, rec))
            .child(div().flex_shrink_0().self_center().child(actions))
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
    fn toast_queue_dedupes_newest_first_and_evicts_oldest_transient() {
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
        assert_eq!(q.visible()[0].repeat_count, 2);

        // Push 3 more transient toasts: newest is ALWAYS visible at index 0, and oldest transient
        // toast is evicted cleanly once > MAX_VISIBLE_TOASTS.
        let _ = q.push(ToastSpec {
            title: "Second".into(),
            description: None,
            severity: ToastSeverity::Info,
            dedupe_key: None,
            action: None,
        });
        let _ = q.push(ToastSpec {
            title: "Third".into(),
            description: None,
            severity: ToastSeverity::Info,
            dedupe_key: None,
            action: None,
        });
        let out4 = q.push(ToastSpec {
            title: "Fourth".into(),
            description: None,
            severity: ToastSeverity::Info,
            dedupe_key: None,
            action: None,
        });
        assert_eq!(q.visible().len(), MAX_VISIBLE_TOASTS);
        assert_eq!(q.visible()[0].title.as_ref(), "Fourth");
        assert!(
            out4.evicted
                .as_ref()
                .is_some_and(|e| e.title.as_ref() == "Saved")
        );
    }
}
