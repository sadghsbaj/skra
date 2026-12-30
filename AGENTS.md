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

## Pre-Implementation Invariants

Apply these concrete invariants before writing production code:

1. **Bounded & streaming I/O:** Never materialize untrusted files, archives, spreadsheets, or blobs unbounded in memory. Stream in fixed chunks with explicit byte/entry/row/column/cell budgets.
2. **Symlink- and FIFO-safe filesystem access:** Never use raw `std::fs::read`/`write`/`copy`/`File::open`/`File::create` in production crates (blocked by `clippy.toml`). Open user paths with `O_NOFOLLOW | O_NONBLOCK`, `fstat` regular-file verification, and atomic `create_new` + `fsync` + `rename` writes.
3. **Fail closed on options, parsers, and errors:** Never silently drop, ignore, or downgrade unsupported options, unknown formats, malformed inputs, or non-`NotFound` filesystem errors.
4. **Atomic compound mutations & concurrency locks:** Multi-step state changes and batch commands must execute inside a single transaction/savepoint. Serialize concurrent sync/maintenance operations with an explicit lock rather than assuming single-threaded callers.
5. **Single source of truth for validation:** Enforce path guards, schema invariants, and entity references once in the owning layer (`skra-storage` / `skra-model`) instead of duplicating partial checks across CLI/FFI callers.
6. **Explicit time, timezone, and locale context:** Never read wall-clock system timezone or process locale implicitly in core/query/render logic; pass explicit `QueryContext` / `Locale` / UTC timestamps across API and FFI boundaries.
7. **Overflow-safe arithmetic & UTF-8 slicing:** Use checked/saturating arithmetic and `f64::is_finite()` guards on user-controlled dimensions, counts, and chart coordinates; never slice UTF-8 strings by raw byte offset without `char::len_utf8()`.
8. **CRDT & schema convergence hooks:** Every new persisted entity or schema op must wire into replay, checkpoints, tombstones, `verify()`, and out-of-order multi-peer convergence tests (including `PurgeTable` / `ChangeColumnType` interactions).
9. **FFI boundary & feature hygiene:** Keep FFI error messages free of raw host filesystem paths (pass sanitized parameters instead), keep `skra-ffi` default features free of CLI/bindgen crates, and verify cross-target feature/license compatibility (`deny.toml`, Android NDK).
10. **Strict lint & schema discipline:** Never add crate-level `#![allow(...)]` or non-test `#[allow(...)]` for denied safety lints; justified low-level IO primitives must use narrow `#[expect(clippy::disallowed_methods, reason = "...")]`. Keep JSON Schemas recursive across `$defs` and synchronized with Rust DTOs.

## Testing & Verification

- Write thorough, meaningful tests with high coverage on logic and invariants (unit, integration, property tests, mutation tests via `cargo-mutants`, fuzzing via `cargo-fuzz`). Do not write pointless tests just to pad coverage numbers.
- Run tiered checks via `xtask`:
  - `cargo tier1` — fast local check during development (`file-sizes`, `codegen-tokens --check`, `check-guardrails`, `rustfmt`, `clippy -D warnings`, tests).
  - `cargo tier2` — before committing/pushing (`tier1` + doc-tests + `check-ffi-bindings` + `cargo-deny`/`cargo-audit`).
  - `cargo tier3` — deep verification (`tier2` + mutation tests via `cargo-mutants` + fuzz target build check).

## Git

- Use clean, atomic Conventional Commits (`feat:`, `fix:`, `refactor:`, `test:`, `docs:`, `chore:`).
- All commits must be signed (SSH signing is configured globally).
- Never push unverified or broken code.
