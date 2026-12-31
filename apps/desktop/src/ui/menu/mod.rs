//! Skra Desktop `DropdownMenu` & `Select` state machine supporting:
//! - Pointer-down-open + drag-over-item + pointer-up-direct-select (with quick-click hysteresis)
//! - Unified single active highlight index (pointer hover and keyboard arrows never collide)
//! - **Flyout Submenu** (anchored beside parent row, native flip/clamp, hover intent)
//! - **Morph Submenu** (in-place height-morphing drilldown with Back header + horizontal slide)
//! - Strict depth cap (`MAX_SUBMENU_DEPTH = 4`), callback re-entrancy guards, and Escape priority.

mod render;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{App, Bounds, Context, FocusHandle, Pixels, Point, SharedString, Task, Window};

/// Grace period (`180 ms`) before closing an open Flyout when pointer crosses a sibling row
/// diagonally toward the Flyout panel.
pub(crate) const FLYOUT_HOVER_INTENT: Duration = Duration::from_millis(180);

use crate::ui::UiIcon;
use crate::ui::kbd::Shortcut;

/// Maximum nested submenu depth to prevent cyclic or runaway stacks.
pub const MAX_SUBMENU_DEPTH: usize = 4;

/// Smooth exit fade/lift duration for closing menus (`95 ms`).
pub(crate) const MENU_EXIT_DURATION: Duration = Duration::from_millis(95);

/// How a submenu opens when activated or hovered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubmenuMode {
    /// Traditional side flyout panel anchored beside the parent row (auto-flips near edges).
    #[default]
    Flyout,
    /// In-place morphing panel that animates height + slides in with a Back header.
    Morph,
}

/// Visual tone for a menu action item.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuItemTone {
    /// Standard neutral item.
    #[default]
    Default,
    /// Destructive red accent item.
    Destructive,
}

/// Trigger styling mode for [`MenuController`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuTriggerKind {
    /// Action dropdown trigger (`ChevronDown`).
    #[default]
    Dropdown,
    /// Single-choice select trigger (`ChevronsUpDown`, shows current selection).
    Select,
}

/// Single entry inside a menu or submenu.
#[derive(Clone, Debug)]
pub enum MenuItem {
    /// Selectable action or select option.
    Action {
        /// Stable action identifier returned to `on_select`.
        id: SharedString,
        /// Display label.
        label: SharedString,
        /// Optional trailing cross-platform keyboard shortcut hint.
        shortcut: Option<Shortcut>,
        /// Optional leading icon.
        icon: Option<UiIcon>,
        /// Standard or destructive visual tone.
        tone: MenuItemTone,
        /// Whether this item displays a leading checkmark.
        checked: bool,
        /// Whether this item is non-interactive.
        disabled: bool,
    },
    /// Horizontal hairline separator.
    Separator,
    /// Non-interactive section heading (Title Case).
    Header(SharedString),
    /// Nested submenu opening either as a side [`SubmenuMode::Flyout`] or in-place
    /// [`SubmenuMode::Morph`].
    Submenu {
        /// Stable submenu identifier.
        id: SharedString,
        /// Display label and Morph back-header title.
        label: SharedString,
        /// Optional leading icon.
        icon: Option<UiIcon>,
        /// Flyout vs. Morph presentation.
        mode: SubmenuMode,
        /// Child menu items.
        items: Vec<MenuItem>,
        /// Whether this submenu entry is disabled.
        disabled: bool,
    },
}

impl MenuItem {
    /// Convenience constructor for a standard enabled action item.
    #[must_use]
    pub fn action(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self::Action {
            id: id.into(),
            label: label.into(),
            shortcut: None,
            icon: None,
            tone: MenuItemTone::Default,
            checked: false,
            disabled: false,
        }
    }

    /// Convenience constructor for a submenu entry.
    #[must_use]
    pub fn submenu(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        mode: SubmenuMode,
        items: Vec<Self>,
    ) -> Self {
        Self::Submenu {
            id: id.into(),
            label: label.into(),
            icon: None,
            mode,
            items,
            disabled: false,
        }
    }

    /// Returns whether this item can be highlighted and activated via pointer or keyboard.
    #[must_use]
    pub const fn is_interactive(&self) -> bool {
        match self {
            Self::Action { disabled, .. } | Self::Submenu { disabled, .. } => !*disabled,
            Self::Separator | Self::Header(_) => false,
        }
    }
}

/// Lifecycle phase of pointer-down-open / drag-to-select gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenGesture {
    /// Menu is closed.
    #[default]
    Closed,
    /// Opened via pointer-down on trigger; holding button lets user drag onto an item and
    /// release to commit, while quick release on trigger keeps menu open in click mode.
    PressHold {
        /// Pointer coordinate at `mouse_down`.
        origin: Point<Pixels>,
        /// Whether pointer has entered any interactive menu item while button stayed down.
        entered_item: bool,
    },
    /// Opened and latched in standard click / keyboard mode.
    Latched,
}

/// Direction of the most recent Morph Submenu transition (drives slide direction).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MorphDirection {
    /// No morph slide active.
    #[default]
    None,
    /// Drilling deeper into a submenu (new page slides in from right).
    Forward,
    /// Stepping back to parent menu (parent page slides in from left).
    Backward,
}

/// Callback invoked when the user commits a [`MenuItem::Action`].
pub type MenuSelectCallback = Rc<dyn Fn(&SharedString, &mut Window, &mut App)>;

/// Stateful controller entity for a `DropdownMenu` or `Select` control.
pub struct MenuController {
    pub(crate) id: SharedString,
    pub(crate) kind: MenuTriggerKind,
    pub(crate) trigger_label: SharedString,
    pub(crate) items: Vec<MenuItem>,
    pub(crate) selected_id: Option<SharedString>,
    pub(crate) gesture: OpenGesture,
    pub(crate) highlighted: Option<usize>,
    /// Active drilldown path for `SubmenuMode::Morph` (indices into nested `items`).
    pub(crate) morph_path: Vec<usize>,
    pub(crate) morph_dir: MorphDirection,
    pub(crate) morph_epoch: u64,
    /// Active flyout submenu index on the current visible page + its highlight index.
    pub(crate) flyout_idx: Option<usize>,
    pub(crate) flyout_highlighted: Option<usize>,
    pub(crate) open_epoch: u64,
    pub(crate) trigger_focus: FocusHandle,
    pub(crate) menu_focus: FocusHandle,
    pub(crate) trigger_hovered: Rc<Cell<bool>>,
    pub(crate) trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) flyout_row_bounds: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    pub(crate) flyout_panel_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) flyout_close_gen: u64,
    pub(crate) flyout_close_task: Option<Task<()>>,
    pub(crate) closing_epoch: Option<u64>,
    pub(crate) close_anim_gen: u64,
    pub(crate) close_anim_task: Option<Task<()>>,
    pub(crate) back_hovered: Rc<Cell<bool>>,
    pub(crate) back_pressed: Rc<Cell<bool>>,
    /// Currently pressed row `(in_flyout, item_index)` for tactile mouse-down feedback.
    pub(crate) pressed_item: Rc<Cell<Option<(bool, usize)>>>,
    pub(crate) on_select: Option<MenuSelectCallback>,
}

impl MenuController {
    /// Creates a new [`MenuController`] (either `Dropdown` or `Select`).
    #[must_use]
    pub fn new(
        id: impl Into<SharedString>,
        kind: MenuTriggerKind,
        trigger_label: impl Into<SharedString>,
        items: Vec<MenuItem>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            trigger_label: trigger_label.into(),
            items,
            selected_id: None,
            gesture: OpenGesture::Closed,
            highlighted: None,
            morph_path: Vec::new(),
            morph_dir: MorphDirection::None,
            morph_epoch: 0,
            flyout_idx: None,
            flyout_highlighted: None,
            open_epoch: 0,
            trigger_focus: cx.focus_handle().tab_stop(true),
            menu_focus: cx.focus_handle().tab_stop(false),
            trigger_hovered: Rc::new(Cell::new(false)),
            trigger_bounds: Rc::new(Cell::new(Bounds::default())),
            flyout_row_bounds: Rc::new(RefCell::new(HashMap::new())),
            flyout_panel_bounds: Rc::new(Cell::new(Bounds::default())),
            flyout_close_gen: 0,
            flyout_close_task: None,
            closing_epoch: None,
            close_anim_gen: 0,
            close_anim_task: None,
            back_hovered: Rc::new(Cell::new(false)),
            back_pressed: Rc::new(Cell::new(false)),
            pressed_item: Rc::new(Cell::new(None)),
            on_select: None,
        }
    }

    /// Sets the initially selected item ID (used for `MenuTriggerKind::Select`).
    pub fn set_selected_id(&mut self, id: Option<SharedString>) {
        self.selected_id = id;
    }

    /// Sets the callback invoked when an action item is committed.
    pub fn set_on_select(&mut self, cb: MenuSelectCallback) {
        self.on_select = Some(cb);
    }

    /// Returns whether the menu popover is currently open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        !matches!(self.gesture, OpenGesture::Closed)
    }

    /// Returns the currently selected item ID (for `Select`).
    #[must_use]
    pub fn selected_id(&self) -> Option<&SharedString> {
        self.selected_id.as_ref()
    }

    /// Returns the active Morph drilldown depth (`0` = root menu).
    #[must_use]
    pub fn morph_depth(&self) -> usize {
        self.morph_path.len()
    }

    /// Returns the active Flyout submenu index, if open.
    #[must_use]
    pub const fn flyout_index(&self) -> Option<usize> {
        self.flyout_idx
    }

    fn cancel_close_anim(&mut self) {
        self.close_anim_gen = self.close_anim_gen.wrapping_add(1);
        self.closing_epoch = None;
        self.close_anim_task = None;
    }

    /// Opens the menu in latched mode (for keyboard open or headless preview captures).
    pub fn open_latched(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_close_anim();
        self.back_hovered.set(false);
        self.back_pressed.set(false);
        self.pressed_item.set(None);
        self.gesture = OpenGesture::Latched;
        self.open_epoch = self.open_epoch.wrapping_add(1);
        self.morph_path.clear();
        self.morph_dir = MorphDirection::None;
        self.clear_flyout();
        self.highlighted = first_interactive_index(&self.items);
        self.menu_focus.focus(window, cx);
        cx.notify();
    }

    /// Opens the menu via pointer-down on the trigger (enabling drag-to-select on release).
    pub fn open_from_pointer_down(
        &mut self,
        origin: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_open() {
            self.close(false, window, cx);
            return;
        }
        self.cancel_close_anim();
        self.back_hovered.set(false);
        self.back_pressed.set(false);
        self.pressed_item.set(None);
        self.gesture = OpenGesture::PressHold {
            origin,
            entered_item: false,
        };
        self.open_epoch = self.open_epoch.wrapping_add(1);
        self.morph_path.clear();
        self.morph_dir = MorphDirection::None;
        self.clear_flyout();
        self.highlighted = None;
        self.menu_focus.focus(window, cx);
        cx.notify();
    }

    /// Finishes a pointer-up outside menu items: keeps the menu latched if it was a quick
    /// trigger click (`< 6 px` movement without entering an item), otherwise closes cleanly.
    pub fn handle_pointer_up_outside(
        &mut self,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let OpenGesture::PressHold {
            origin,
            entered_item,
        } = self.gesture
        {
            let dx = f32::from(pos.x) - f32::from(origin.x);
            let dy = f32::from(pos.y) - f32::from(origin.y);
            let moved = dx.hypot(dy);
            let on_trigger = self.trigger_bounds.get().contains(&pos);
            if !entered_item && (on_trigger || moved < 6.0) {
                self.gesture = OpenGesture::Latched;
                cx.notify();
            } else {
                self.close(false, window, cx);
            }
        }
    }

    /// Resets all Flyout submenu state and cancels any pending hover-intent close timer.
    pub(crate) fn clear_flyout(&mut self) {
        self.flyout_idx = None;
        self.flyout_highlighted = None;
        self.flyout_panel_bounds.set(Bounds::default());
        self.flyout_close_gen = self.flyout_close_gen.wrapping_add(1);
        self.flyout_close_task = None;
    }

    /// Cancels any pending hover-intent flyout close timer (e.g. pointer entered the flyout).
    pub(crate) fn cancel_flyout_close(&mut self) {
        self.flyout_close_gen = self.flyout_close_gen.wrapping_add(1);
        self.flyout_close_task = None;
    }

    /// Schedules closing the active flyout after [`FLYOUT_HOVER_INTENT`] so diagonal pointer
    /// movement across sibling rows toward the flyout panel does not prematurely destroy it.
    pub(crate) fn schedule_flyout_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flyout_idx.is_none() || self.flyout_close_task.is_some() {
            return;
        }
        self.flyout_close_gen = self.flyout_close_gen.wrapping_add(1);
        let epoch = self.flyout_close_gen;
        self.flyout_close_task = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(FLYOUT_HOVER_INTENT).await;
            let _ = weak.update(cx, |this, cx| {
                if this.flyout_close_gen == epoch && this.flyout_idx.is_some() {
                    this.clear_flyout();
                    cx.notify();
                }
            });
        }));
    }

    /// Transitions an active `PressHold` gesture into `Latched` (used when releasing over a
    /// submenu trigger, back header, or non-action area inside the menu panel).
    pub(crate) fn latch_if_press_hold(&mut self) {
        if matches!(self.gesture, OpenGesture::PressHold { .. }) {
            self.gesture = OpenGesture::Latched;
        }
    }

    /// Opens the menu in latched mode, optionally highlighting the last interactive item
    /// (for `ArrowUp` on the trigger).
    pub fn open_latched_at_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_latched(window, cx);
        self.highlighted = last_interactive_index(&self.items);
        cx.notify();
    }

    /// Closes the menu immediately (logically), starts a short non-interactive ghost fade-out
    /// animation, and optionally restores focus to the trigger.
    pub fn close(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_open() {
            return;
        }
        self.gesture = OpenGesture::Closed;
        self.back_hovered.set(false);
        self.back_pressed.set(false);
        self.pressed_item.set(None);
        self.clear_flyout();
        self.flyout_row_bounds.borrow_mut().clear();
        self.highlighted = None;
        if restore_focus {
            self.trigger_focus.focus(window, cx);
        }

        self.close_anim_gen = self.close_anim_gen.wrapping_add(1);
        let epoch = self.close_anim_gen;
        self.closing_epoch = Some(epoch);
        let dur = if cx.reduce_motion() {
            Duration::from_millis(75)
        } else {
            MENU_EXIT_DURATION
        };
        self.close_anim_task = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(dur).await;
            let _ = weak.update(cx, |this, cx| {
                if this.close_anim_gen == epoch {
                    this.closing_epoch = None;
                    this.close_anim_task = None;
                    this.morph_path.clear();
                    this.morph_dir = MorphDirection::None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Handles `Escape` with strict inner-to-outer priority:
    /// 1. Close active Flyout submenu
    /// 2. Pop one Morph submenu level
    /// 3. Close root menu and restore focus to trigger
    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.is_open() {
            return false;
        }
        if self.flyout_idx.is_some() {
            self.clear_flyout();
            cx.notify();
            return true;
        }
        if self.pop_morph(cx) {
            return true;
        }
        self.close(true, window, cx);
        true
    }

    /// Drills into a `SubmenuMode::Morph` submenu at `item_idx` (enforcing `MAX_SUBMENU_DEPTH`).
    pub fn push_morph(&mut self, item_idx: usize, cx: &mut Context<Self>) -> bool {
        if self.morph_path.len() >= MAX_SUBMENU_DEPTH {
            return false;
        }
        let is_morph = self.current_page_items().get(item_idx).is_some_and(|it| {
            matches!(
                it,
                MenuItem::Submenu {
                    mode: SubmenuMode::Morph,
                    disabled: false,
                    ..
                }
            )
        });
        if !is_morph {
            return false;
        }
        self.latch_if_press_hold();
        self.clear_flyout();
        self.flyout_row_bounds.borrow_mut().clear();
        self.morph_path.push(item_idx);
        self.morph_dir = MorphDirection::Forward;
        self.morph_epoch = self.morph_epoch.wrapping_add(1);
        self.highlighted = first_interactive_index(self.current_page_items());
        cx.notify();
        true
    }

    /// Pops one level of the Morph submenu stack, restoring highlight on the parent submenu row.
    pub fn pop_morph(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(prev_idx) = self.morph_path.pop() {
            self.latch_if_press_hold();
            self.clear_flyout();
            self.flyout_row_bounds.borrow_mut().clear();
            self.morph_dir = MorphDirection::Backward;
            self.morph_epoch = self.morph_epoch.wrapping_add(1);
            self.highlighted = Some(prev_idx);
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Opens a `SubmenuMode::Flyout` submenu on the current page.
    pub fn open_flyout(&mut self, item_idx: usize, cx: &mut Context<Self>) {
        let is_flyout = self.current_page_items().get(item_idx).is_some_and(|it| {
            matches!(
                it,
                MenuItem::Submenu {
                    mode: SubmenuMode::Flyout,
                    disabled: false,
                    ..
                }
            )
        });
        if !is_flyout {
            return;
        }
        self.cancel_flyout_close();
        if self.flyout_idx != Some(item_idx) {
            self.flyout_panel_bounds.set(Bounds::default());
            self.flyout_idx = Some(item_idx);
            self.flyout_highlighted = self.flyout_items().and_then(first_interactive_index);
            cx.notify();
        }
    }

    /// Commits an action item by ID safely: closes & resets state and defers `on_select` until
    /// after the `MenuController` entity lease ends (zero GPUI double-lease re-entrancy panics).
    pub fn commit_action(
        &mut self,
        action_id: &SharedString,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind == MenuTriggerKind::Select {
            self.selected_id = Some(action_id.clone());
        }
        let cb = self.on_select.clone();
        self.close(restore_focus, window, cx);
        if let Some(callback) = cb {
            let id = action_id.clone();
            window.defer(cx, move |window, cx| callback(&id, window, cx));
        }
    }

    /// Returns `(optional_back_title, slice_of_items)` for the currently visible Morph page,
    /// validating `morph_path` cleanly against mutations.
    #[must_use]
    pub fn current_page(&self) -> (Option<&SharedString>, &[MenuItem]) {
        let mut slice: &[MenuItem] = &self.items;
        let mut title: Option<&SharedString> = None;
        for &idx in &self.morph_path {
            match slice.get(idx) {
                Some(MenuItem::Submenu { label, items, .. }) => {
                    title = Some(label);
                    slice = items;
                }
                _ => break,
            }
        }
        (title, slice)
    }

    /// Returns the items on the currently visible Morph page.
    #[must_use]
    pub fn current_page_items(&self) -> &[MenuItem] {
        self.current_page().1
    }

    /// Returns the active Flyout submenu's items, if a Flyout submenu is open.
    #[must_use]
    pub fn flyout_items(&self) -> Option<&[MenuItem]> {
        let idx = self.flyout_idx?;
        match self.current_page_items().get(idx) {
            Some(MenuItem::Submenu {
                mode: SubmenuMode::Flyout,
                items,
                disabled: false,
                ..
            }) => Some(items),
            _ => None,
        }
    }

    /// Resolves the trigger display label (active option label for `Select`, static label for `Dropdown`).
    #[must_use]
    pub fn resolved_trigger_label(&self) -> SharedString {
        if self.kind == MenuTriggerKind::Select
            && let Some(sel_id) = &self.selected_id
            && let Some(lbl) = find_action_label(&self.items, sel_id)
        {
            return lbl;
        }
        self.trigger_label.clone()
    }
}

#[must_use]
pub(crate) fn find_action_label(items: &[MenuItem], target_id: &str) -> Option<SharedString> {
    for item in items {
        match item {
            MenuItem::Action { id, label, .. } if id.as_ref() == target_id => {
                return Some(label.clone());
            }
            MenuItem::Submenu { items: sub, .. } => {
                if let Some(found) = find_action_label(sub, target_id) {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

#[must_use]
pub(crate) fn first_interactive_index(items: &[MenuItem]) -> Option<usize> {
    items.iter().position(MenuItem::is_interactive)
}

#[must_use]
pub(crate) fn last_interactive_index(items: &[MenuItem]) -> Option<usize> {
    items.iter().rposition(MenuItem::is_interactive)
}

#[must_use]
pub(crate) fn step_interactive_index(
    items: &[MenuItem],
    current: Option<usize>,
    delta: isize,
) -> Option<usize> {
    let len = items.len();
    if len == 0 {
        return None;
    }
    let start = match current {
        Some(c) if c < len => c,
        _ => {
            return if delta >= 0 {
                first_interactive_index(items)
            } else {
                items.iter().rposition(MenuItem::is_interactive)
            };
        }
    };
    for step in 1..=len {
        let cand = if delta >= 0 {
            (start + step) % len
        } else {
            (start + len - (step % len)) % len
        };
        if items.get(cand).is_some_and(MenuItem::is_interactive) {
            return Some(cand);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_interactive_stepping_skips_separators_headers_and_disabled() {
        let items = vec![
            MenuItem::Header("Group".into()),
            MenuItem::action("a", "Alpha"),
            MenuItem::Separator,
            MenuItem::Action {
                id: "b".into(),
                label: "Disabled".into(),
                shortcut: None,
                icon: None,
                tone: MenuItemTone::Default,
                checked: false,
                disabled: true,
            },
            MenuItem::action("c", "Gamma"),
        ];
        assert_eq!(first_interactive_index(&items), Some(1));
        assert_eq!(step_interactive_index(&items, Some(1), 1), Some(4));
        assert_eq!(step_interactive_index(&items, Some(4), 1), Some(1));
        assert_eq!(step_interactive_index(&items, Some(1), -1), Some(4));
    }
}
