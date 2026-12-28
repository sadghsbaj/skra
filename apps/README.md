# Client Applications

Client apps are intentionally kept thin: all storage, schema, query, formula, scripting, sync, and Render-IR computation lives in `crates/skra-*`.

Planned clients (scaffolded once core foundations are in place):
- `apps/android/` — Native Kotlin + Jetpack Compose + Material 3 Expressive (connected via `crates/skra-ffi`)
- `apps/desktop/` — Tauri v2 Desktop App for Windows, Linux, and macOS
