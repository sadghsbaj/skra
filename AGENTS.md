# AGENTS.md

Guidelines for agents and contributors working in this repository.

## Language & Tone

- **Code, identifiers, comments, commits, and public docs:** English.
- **Chat with the founder (Colin):** German.
- **Style:** Short, direct, factual. No emojis, no hype, no filler.

## Working Model

- The human user is the founder; the primary agent acts as orchestrator and technical architect.
- Push back clearly on ideas that introduce hidden complexity, data-integrity risks, or scaling problems.
- Use subagents (including parallel runs or git worktrees) when they genuinely improve speed or quality, not out of habit.
- Record significant architectural choices in `specs/adrs/` before implementing them.

## Repository Structure

```text
crates/
  skra-model/     Innermost domain types (no UI, FFI, or DB driver deps)
  skra-storage/   SQLite engine, migrations, integrity checks, export
  skra-query/     Keyset-paginated queries, filters, sorting, rollups, aggregates
  skra-script/    Sandboxed JS runtime, formula DAG & static analyzer, .d.ts codegen
  skra-sync/      Operation log, HLC ordering, cell-level CRDT merging
  skra-render/    Locale formatting, Find Mode, 12-col grid reflow, Dashboard Render-IR, Vector Charts
  skra-ffi/       Coarse-grained UniFFI facade for Android
  skra-cli/       CLI entrypoint
xtask/            Tiered checks and workspace automation
schemas/          Cross-platform JSON Schemas and design tokens
apps/             Thin platform clients (Android Kotlin/Compose, Desktop Tauri)
specs/            Braindumps, ADRs, architecture docs, roadmap, plans
```

### Dependency Rules

- Core crates (`skra-model`, `skra-storage`, `skra-query`, `skra-script`, `skra-sync`, `skra-render`) must stay `#![forbid(unsafe_code)]` and must never depend on `skra-ffi`, Tauri, Android, or UI frameworks.
- `skra-model` stays minimal and platform-agnostic.
- Keep FFI boundaries coarse-grained (batched/windowed queries and high-level commands, never per-cell calls).

## Code Quality

- Write clean, idiomatic code in every language we use (Rust, Kotlin, TypeScript).
- Production Rust code must stay `#![forbid(unsafe_code)]` (unless explicitly justified in an isolated FFI/binding boundary), panic-free (`unwrap`, `expect`, and `panic!` denied via Clippy), and warning-free under `-D warnings`.
- Keep production source files focused: target 400–900 lines per file and enforce a 1,200-line cap on `crates/*/src/**/*.rs` via `cargo tier1` (`xtask file-sizes`). Split larger modules into cohesive submodules rather than monolithic files or overly fragmented micro-files.
- Data integrity is non-negotiable: preserve superseded conflict data, use atomic migrations, never silently drop user data.
- Keep dependencies minimal and vetted (`deny.toml`). Pin GitHub Actions to full commit SHAs.

## Testing & Verification

- Write thorough, meaningful tests with high coverage on logic and invariants (unit, integration, property tests, mutation tests via `cargo-mutants`, fuzzing via `cargo-fuzz`). Do not write pointless tests just to pad coverage numbers.
- Run tiered checks via `xtask`:
  - `cargo tier1` — fast local check during development (`file-sizes`, `codegen-tokens --check`, `rustfmt`, `clippy -D warnings`, tests).
  - `cargo tier2` — before committing/pushing (`tier1` + doc-tests + `check-ffi-bindings` + `cargo-deny`/`cargo-audit`).
  - `cargo tier3` — deep verification (`tier2` + mutation tests via `cargo-mutants` + fuzz target build check).

## Git

- Use clean, atomic Conventional Commits (`feat:`, `fix:`, `refactor:`, `test:`, `docs:`, `chore:`).
- All commits must be signed (SSH signing is configured globally).
- Never push unverified or broken code.
