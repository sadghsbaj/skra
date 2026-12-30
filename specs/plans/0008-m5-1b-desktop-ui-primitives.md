# Plan 0008 — M5.1b Desktop Base UI Component Kit (`apps/desktop/src/ui/`)

**Status:** Approved & In Progress (Red-Teamed by Design Systems Director, GPUI Interaction Architect, and Edge-Case & Guardrail Red-Teamer).
**Scope:** Production-grade, reusable, accessible, GPU-animated desktop primitives in `apps/desktop/src/ui/` plus full interactive showcase & Lavapipe visual verification in `skra-desktop-gallery` / `skra-desktop-preview`.

---

## 1. Module Layout & Ownership (File-Size Cap <= 650 lines/file)

```text
apps/desktop/src/
├── theme/
│   ├── squircle.rs        # ShadowElevation (Micro/Card/Overlay), extra_inset press squeeze, focus ring helper
│   └── motion.rs          # spatial_control (k=560, ζ=0.84), spatial_overlay (k=640, ζ=0.92), spatial_toast (k=460, ζ=0.86)
└── ui/
    ├── mod.rs             # Public re-exports + shared ControlSize, FocusRing, icon path helpers
    ├── button.rs          # SkraButton (Primary/Secondary/Ghost/Destructive, Sm/Md/Lg) + CloseButton (Ghost/Soft, Sm/Md)
    ├── segmented.rs       # SegmentedControl (animated sliding neutral soft pill, keyboard nav, zero text flash)
    ├── checkbox.rs        # Checkbox (Unchecked/Checked/Indeterminate, 3.3px rounded GPU stroke draw & 3-vertex morph)
    ├── switch.rs          # Switch (48x28 track, horizontally stretched 26x22 squircle thumb + press stretch, Neutral Inverted)
    ├── slider.rs          # Slider (SliderRange NaN/Inf/step safety, 1:1 drag, spring track-click, elongated thumb, keyboard)
    ├── input.rs           # TextInput (wraps headless gpui_kit::base::InputState for native IME/UTF-16/clipboard + Skra squircle, clear CloseButton, validate-on-commit pulse)
    ├── menu/
    │   ├── mod.rs         # MenuState, MenuItem, SubmenuMode (Flyout | Morph), pointer-down/up hysteresis, Escape & re-entrancy guards
    │   └── render.rs      # Anchored DropdownMenu & Select, Flyout Submenu + safe hover triangle, Morph Submenu (inline back-header + spring height/slide)
    ├── tooltip.rs         # Tooltip + per-WindowId TooltipWarmGroup (executor timer, 420ms cold / 0ms warm switch, dark graphite surface)
    └── toast.rs           # ToastQueue (bounded max 3 visible / 16 queued, dedupe, hover pause) + ToastHost overlay
```

## 2. Shared Design & Engineering Invariants

1. **Proportional `n = 4.0` Super-Ellipses (never accidental pills):** Every control keeps `r * 1.42 < height * 0.5`:
   - `Sm (28 px)` → `8.5 px`, `Md (36 px)` → `11.0 px`, `Lg (42 px)` → `13.5 px`
   - `CloseButton`: `Sm (22 px)` → `6.8 px`, `Md (28 px)` → `8.8 px`
   - `Checkbox (20 px)` → `6.2 px`; `Switch (48×28)` → `9.8 px` track / `6.8 px` thumb; `Slider (22×16 thumb)` → `5.5 px`
   - `Popover/Menu` → `14.0 px` outer (`5 px` padding) / `9.0 px` item; `Tooltip` → `9.0 px`; `Toast` → `15.0 px`
2. **Shadow Elevation System (`ShadowElevation`):**
   - `Micro`: thumbs & light-mode segmented pill (`blur 3 px` + `1 px`).
   - `Card`: Level-1 Light cards (`blur 10 px` + `3 px`).
   - `Overlay`: Dropdowns, Tooltips, Toasts (`blur 28–32 px` + `8–10 px`).
3. **Neutral Inverted Discipline & WCAG AA/AAA:**
   - Primary CTA & Checked/On states use Neutral Inverted (`p.primary` / `p.on_primary`); Dark `Destructive` uses `#D63B4B` + `#FFFFFF` (`4.64:1`).
   - Secondary controls, Segmented pills, and Menu highlights use translucent soft neutrals (zero polarity flash, zero Light-Mode white-on-grey buttons).
   - High Contrast (`theme.is_high_contrast`) renders explicit opaque fills + `outline`/`primary` borders + `2.5 px` focus rings on **all 10 components**.
4. **Native Desktop Haptics & Guardrails:**
   - Zero `.cursor_pointer()` (enforced by `xtask desktop-check`); `IBeam` strictly inside `TextInput` text area.
   - `.track_focus(&handle)` always configures `.tab_stop(!disabled)` on `FocusHandle` itself (GPUI 0.3 invariant).
   - All timers use `WeakEntity` + monotonic `generation` + GPUI executor timers (no `Instant::now()` for cooldowns/auto-dismiss, 100% deterministic in `TestAppContext`).
   - Strict `#![forbid(unsafe_code)]`, panic-free (`unwrap`/`expect`/`panic!` denied), `< 100 lines/fn`, `<= 3 bools/struct`, stable `ElementId`s on every interactive sub-element for `TestWindowExt`.

## 3. Verification Gates

- Unit tests covering `SliderRange` NaN/Inf/step/zero-span, `MenuState` pointer-down/up hysteresis & re-entrancy & depth cap, `ToastQueue` FIFO/dedupe/hover-pause, `TooltipWarmGroup` cold/warm transitions, `CheckboxState` transitions, and `SquircleStyle` elevations.
- Cross-platform `TestWindowExt` semantic UI tests exercising focus, keyboard navigation, Escape priority, Light/Dark/High-Contrast rendering, and Design Lab tabs.
- Headless Lavapipe PNG visual audit of every component tab (`Buttons`, `Controls`, `Inputs`, `Menus` with open dropdown/morph/flyout, `Feedback` with toast + tooltip) in Dark & Light modes.
- Post-implementation 2-agent Red-Team review + fix loop, followed by `cargo tier2` + `xtask desktop-check` + CI verification.
