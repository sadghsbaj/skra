# 11 — Desktop UI Components Reference

Concise usage contract for approved primitives in `apps/desktop/src/ui/`.
Only founder-approved components belong here. Pixel sizes, colors, and spring constants live in `schemas/tokens/design-tokens.json` and `07-client-design-system-and-preferences.md` — never duplicate them here.

> **Anti-drift:** `xtask desktop-check` parses every `<!-- component-meta: ... -->` tag and `<!-- ui-modules-pending: ... -->` below. It fails CI if a listed `source` or public `symbol` no longer exists, or if a module in `apps/desktop/src/ui/` is neither documented nor explicitly marked pending.

<!-- ui-modules-pending: checkbox,input,kbd,menu,segmented,slider,switch,toast,tooltip -->

---

## Button (`SkraButton`)

<!-- component-meta: module=button source=apps/desktop/src/ui/button/mod.rs symbols=skra_button,ButtonProps,ButtonVariant,ButtonStatus,ButtonInteractionState,labeled,icon_only,variant,size,leading_icon,trailing_icon,full_width,disabled,status,focus_handle,accessibility_label -->

- **API:** `skra_button(theme, props, state, window, on_click)` with `ButtonProps::labeled(id, label)` or `ButtonProps::icon_only(id, icon)`. Keep one persistent `ButtonInteractionState` per button instance.
- **Options:** `.variant(Primary | Secondary | Ghost | Destructive)`, `.size(ControlSize::Sm | Md | Lg)`, `.leading_icon(...)`, `.trailing_icon(...)`, `.full_width(bool)`, `.disabled(bool)`, `.status(ButtonStatus::Idle | Loading | Success { label })`, `.focus_handle(...)`, `.accessibility_label(...)`.
- **When to use:**
  - `Primary`: at most 1 per view/dialog for the primary commit action.
  - `Secondary`: default peer actions.
  - `Ghost`: low-emphasis toolbar or inline actions.
  - `Destructive`: irreversible delete/purge actions.
- **Strict UX rules:**
  - **Short action labels only:** Ideally **1 short word**, max **2 short words** (e.g. `Save`, `Delete`, `Save Changes`). Never write long phrases or sentences inside buttons.
  - **No metadata in labels:** Never put counts, formats, shortcuts, or parenthetical info in a button label (no `Delete (3)`, no `Export (CSV)`). Put extra context next to the button, in a tooltip, or inside a menu.
  - **Actions only:** Never add toggle/selected state to `SkraButton` (toggle buttons are a separate component). Attach `Tooltip` externally when a hint or shortcut is needed.
  - **Icon-only buttons:** Always provide `.accessibility_label(...)`.
  - **Truncation:** Built in automatically (`min_w_0 + max_w_full + truncate()`) as a layout safety net — not an excuse for long labels.

---

## Close Button (`CloseButton`)

<!-- component-meta: module=close_button source=apps/desktop/src/ui/close_button.rs symbols=close_button,CloseButtonProps,CloseButtonVariant,CloseButtonSize,disabled,focus_handle,accessibility_label -->

- **API:** `close_button(theme, CloseButtonProps::new(id, variant, size), state, window, on_click)` with `.disabled(bool)`, `.focus_handle(...)`, `.accessibility_label(...)` (defaults to `"Close"`). Reuses `ButtonInteractionState` and shares 1:1 mouse/keyboard press physics with icon-only `SkraButton`.
- **When to use:**
  - `Ghost` (`Sm` / `Md`): inline dismiss surfaces (input clear, toast dismiss).
  - `Soft` (`Sm` / `Md`): overlay headers (dialogs, drawers, popovers).
- **Strict UX rules:**
  - Always use `close_button` instead of a manual `SkraButton::icon_only(..., UiIcon::Close)` so stroke weight, squircle radius, and hover tint stay consistent.

---

## Spinner (`Spinner`)

<!-- component-meta: module=spinner source=apps/desktop/src/ui/spinner.rs symbols=spinner,SpinnerProps,SpinnerVariant,SpinnerSize,variant,size,color -->

- **API:** `spinner(theme, SpinnerProps::new(id).variant(SpinnerVariant::Comet).size(SpinnerSize::Sm | Md | Lg))` with optional `.color(hsla)`.
- **When to use:**
  - `Comet`: default indicator for buttons, inline status, rows, and panels.
  - `Orbit`: reserved for deliberate empty-state or larger async loaders — do not force it everywhere.
- **Strict UX rules:**
  - Inside buttons, use `ButtonStatus::Loading` instead of manually swapping button children for `spinner(...)`.
  - Do not flash a spinner for operations expected to complete under ~150 ms.

---

## Checkmark (`Checkmark`)

<!-- component-meta: module=checkmark source=apps/desktop/src/ui/checkmark.rs symbols=checkmark,CheckmarkProps,CheckmarkState,CheckmarkMotion,CheckmarkSize,CheckmarkMotionState,paint_checkmark_frame,sample_checkmark_polyline,motion,size,stroke,color,animate_on_mount -->

- **API:** `checkmark(theme, &CheckmarkProps::new(id, state).motion(...).size(...).stroke(...).color(...).animate_on_mount(bool), &motion_state)`. Keep one persistent `CheckmarkMotionState` per instance.
- **States:** `CheckmarkState::{Hidden, Checked, Indeterminate}` with crisp retract, symmetric center-outward `Indeterminate` reveal, and continuous `Checked <-> Indeterminate` morphing.
- **Motion modes (`CheckmarkMotion`):**
  - `DrawPath` (default): progressive calligraphic stroke draw (`0% -> 100%`) — use in `Checkbox` and standalone deliberate confirmations.
  - `ScalePop`: full glyph intact from frame 1, scaling cleanly around its optical center (`0.56 -> 1.00`) — use inside cycling status transitions (`ButtonStatus::Success`) and compact indicators where path-drawing competes with vertical slot motion.
- **Low-level helper:** `paint_checkmark_frame(...)` and `sample_checkmark_polyline(...)` for composite controls (e.g. `Checkbox`) that synchronize fill and vector glyph on the same frame.
- **Strict UX rules:**
  - Always reuse `checkmark` (never draw ad-hoc check SVGs or custom check animations) so buttons, checkboxes, menus, and copy confirmations share one consistent glyph and timing.
  - Set `.animate_on_mount(true)` only for dynamic confirmations (`ButtonStatus::Success`, copy feedback); leave `false` for already-selected states (opening menus, initial checkbox renders).
