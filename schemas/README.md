# Shared Schemas & Design Tokens

This directory is the cross-platform **Single Source of Truth** shared between:
- Rust Core (`crates/skra-model`, `crates/skra-render`)
- Android Native Client (`apps/android` — Kotlin / Jetpack Compose / Material 3 Expressive)
- Desktop Client (`apps/desktop` — Tauri v2)

## Contents

- `views/` — Strict JSON Schema (Draft 2020-12) definitions for `ViewDef` (`view.schema.json`), `DashboardDef` (`dashboard.schema.json`), and `ImportProfileDef` (`import-profile.schema.json`).
- `commands/` — Unified Command & `SchemaOp` JSON Schema (`command.schema.json`) for UI, scripting, CLI, and AI agents.
- `tokens/` — Shared Material 3 Expressive OKLCH design tokens (`design-tokens.json`: color roles, chart series palette, spacing, radii, typography, elevation, Spatial/Effects motion springs, responsive breakpoints).
- `generated/` — Deterministic platform token files generated from `tokens/design-tokens.json` (`tokens.css` for Desktop CSS Custom Properties, `SkraTokens.kt` for Jetpack Compose). Never edit manually; regenerate and verify parity via:
  ```bash
  cargo xtask codegen-tokens
  cargo xtask codegen-tokens --check
  ```
