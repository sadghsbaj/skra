# Desktop Client Guidelines (`apps/desktop`)

Applies to all agents and contributors working in the native GPUI desktop client.

## Mandatory Lookup Before Writing UI

- Read [`specs/architecture/11-ui-components.md`](../../specs/architecture/11-ui-components.md) before building views, dialogs, toolbars, or controls. Always reuse Skra primitives from `src/ui/` instead of building ad-hoc `div()` controls.
- For GPUI lifecycle/rendering traps and design tokens, refer to [`specs/architecture/06-desktop-gpui-patterns.md`](../../specs/architecture/06-desktop-gpui-patterns.md) and [`specs/architecture/07-client-design-system-and-preferences.md`](../../specs/architecture/07-client-design-system-and-preferences.md).

## Hard Desktop UI Invariants

1. **Native cursor only:** Never call `.cursor_pointer()` on buttons or interactive controls (enforced by `xtask desktop-check`). Only external web links may opt in with `// skra-allow-external-link-cursor`.
2. **Icon-to-text stroke coupling:** Match Lucide stroke width to adjacent text weight via `IconStroke` (`400 -> 2.0`, `500 -> 2.25`, `600 -> 2.5`).
3. **Universal smooth transitions:** Animate every visual state change (background, text/icon tint, transform) with `motion::effects_transition()` + `lerp_rgba` — no 0-ms jumps. Snap via `SpringPlayback::Completed` when `theme.reduced_motion || theme.is_high_contrast`.
4. **Squircle overflow hygiene:** Never chain `.overflow_*()` directly on `squircle_box(...)`, `level1_card(...)`, `level1_surface_with_fill(...)`, or `workspace_frame(...)` (enforced by `xtask desktop-check`). Clip on an inner child `div()`.
5. **Zero-alloc static spring IDs:** Inside any `div().id(...)` scope, use `SharedString::new_static("...")` for child spring IDs — GPUI scopes child element IDs hierarchically.
6. **Reduced motion on repeating animations:** GPUI freezes repeating `AnimationElement`s at `delta = 0.0` under `reduce_motion`. Render an explicit high-contrast static fallback instead of `.with_animation(...).repeat()`.
7. **Accessibility & keyboard parity:** Interactive controls must expose `Role::*`, `aria_label` (mandatory for icon-only controls), `a11y_disabled`, keyboard activation (`Enter`/`Space`), and `focus_ring_overlay*`.

## Anti-Drift Rule

- Whenever you add, rename, or change the public API of a module in `src/ui/`, update `specs/architecture/11-ui-components.md` (`<!-- component-meta: ... -->`) in the same commit and verify with `cargo run --offline -p xtask -- desktop-check`.
