# Shared Schemas & Design Tokens

This directory is the cross-platform **Single Source of Truth** shared between:
- Rust Core (`crates/skra-model`)
- Android Native Client (`apps/android` — Kotlin / Jetpack Compose / Material 3 Expressive)
- Desktop Client (`apps/desktop` — Tauri v2)

Planned contents:
- `views/` — Strict JSON Schema definitions for declarative dashboards, forms, and views
- `tokens/` — Shared Material 3 Expressive design tokens (spacing, radii, typography, color roles)
- `commands/` — Structured Command/Action schemas for UI, scripting, CLI, and AI agents
