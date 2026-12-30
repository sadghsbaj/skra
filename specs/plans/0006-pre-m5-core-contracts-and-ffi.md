# Plan 0006: Pre-M5 Core Completion, Shared Contracts, Render-IR & UniFFI (M3b + M4)

- **Status:** In Progress
- **Date:** 2026-12-30
- **Spec:** [Architecture 05](../architecture/05-render-ir-contracts-and-ffi.md)

## Goal

Complete every client-agnostic Rust Core capability, shared contract, Render-IR / Vector Chart engine, and UniFFI boundary (including Android NDK CI verification) before committing to a Desktop UI framework in M5. Conclude with a full multi-subagent Red-Team & Architecture Review (**Audit 002**) verified to 0 `open` findings.

## Phases & Parallel Workstreams

### Phase 1: Dependencies & Workspace Scaffold
1. Add `crates/skra-render` to root `Cargo.toml` (`members`, `default-members`, `workspace.dependencies`).
2. Add vetted pure-Rust workspace dependencies (`csv`, `zip` with minimal `deflate` features, `calamine`, `rust_xlsxwriter`, `uniffi`), enable `zeroize` feature on `argon2` and `blake3`, and update `Cargo.lock`.
3. Verify `cargo check --workspace` compiles cleanly with zero warnings and passes `deny.toml` license rules.

### Phase 2: Model Foundation, Engine v5 Migration & Sync Support
1. `skra-model`:
   - Add `ViewId`, `DashboardId`, `ImportProfileId` in `ids.rs`.
   - Add `views.rs`: `ViewDef`, `ViewKind`, `ViewConfig`, `FormLayout`, `ConditionalFormatRule`, `DashboardDef`, `DashboardConfig`, `DashboardWidget`, `WidgetKind`, `WidgetGridRect`, `WidgetLink`, `GlobalDashboardFilter`, `ChartConfig`, `ChartKind`, `ViewportClass`.
   - Add `exchange.rs`: `ImportProfileDef`, `ImportProfileConfig`, `ImportFormat`, `ImportUpsertMode`, `FkLookupPolicy`, `ImportErrorPolicy`, `ImportPreview`, `ImportReport`, `ExportFormat`, `CsvExportOptions`, `TabularExportOptions`, `SchemaDump`.
   - Add `UpsertView`, `DeleteView`, `UpsertDashboard`, `DeleteDashboard`, `UpsertImportProfile`, `DeleteImportProfile` to `SchemaOp` (`command.rs`) and `CatalogSnapshot` (`schema.rs`).
2. `skra-storage` + `skra-sync`:
   - Upgrade `CATALOG_SCHEMA_VERSION` from `4` to `5` with atomic, idempotent v4 → v5 migration creating `_skra_views`, `_skra_dashboards`, `_skra_import_profiles`.
   - Implement SchemaOp execution, catalog loading, LWW `_skra_schema_hlc` sync apply, checkpoint export/rebootstrap preservation, and `verify()` checks for all v5 tables.
   - Add migration & sync convergence tests (including v4 → v5 upgrade).

### Phase 3: Parallel Implementation Tracks
- **Track A (Subagent — Import/Export & CLI):**
  - Implement `crates/skra-storage/src/exchange/{mod,archive,csv_io,xlsx_io,json_io,importer,schema_dump}.rs` (each file kept well under 1,200 lines).
  - Full `.skra` ZIP export/import (zip-slip, symlink, decompression-bomb guards + BLAKE3 verification), flat `.sqlite` export, CSV export/import (formula-injection guard, BOM, encoding/delimiter/leading-zero/date-ambiguity detection), `.xlsx` export/import, JSON/NDJSON export/import, deterministic Schema/App JSON dump, saved Import Profiles with Upsert + FK resolution + quarantine.
  - Wire CLI subcommands in `skra-cli` (`export`, `import`, `dump-schema`) + thorough unit & integration tests.
- **Track B (Subagent — Shared Contracts, Token Codegen & `skra-render`):**
  - Create `schemas/tokens/design-tokens.json`, `schemas/views/{view,dashboard,import-profile}.schema.json`, `schemas/commands/command.schema.json`.
  - Add `xtask codegen-tokens [--check]` generating `schemas/generated/tokens.css` and `schemas/generated/SkraTokens.kt` and wire `--check` into `tier1`/`tier2`.
  - Implement `crates/skra-render/src/{lib,format,find_form,layout,dashboard,charts,svg}.rs` (`#![forbid(unsafe_code)]`) with full unit, property, and SVG golden tests.

### Phase 4: Coarse-Grained `skra-ffi` (UniFFI), Docs & Android NDK CI Gate
1. Implement `crates/skra-ffi/src/{lib,error,session,dto,exchange_ops,sync_ops,fs_guard}.rs` + `src/bin/uniffi_bindgen.rs` (gated behind `--features bindgen-cli`) with `uniffi` proc-macros, typed i18n `FfiError`, `FfiCancelToken`, and coarse-grained `SkraSession` facade.
2. Add integration tests exercising the FFI facade end-to-end + `uniffi-bindgen` Kotlin generation check.
3. Add `android-ndk` cross-compile job (`aarch64-linux-android`, `x86_64-linux-android`) to `.github/workflows/ci.yml` and update `AGENTS.md`, `specs/README.md`, and `specs/roadmap/roadmap.md`.

### Phase 5: Audit 002 (Multi-Subagent Red-Team & Review) + Re-Verification Loop
1. Run 4–5 specialized Red-Team/Review subagents across all new/changed M3b + M4 code (Security, Data Integrity & Sync, Render-IR/Charts/Math, FFI/Architecture/Testing).
2. Triage & log all verified findings in `specs/reviews/002-pre-m5-contracts-exchange-render-ffi-audit.md`.
3. Fix all verified findings + add regression tests; run independent Re-Verification Loop until 0 `open` findings remain.
4. Run full Tier-2 verification, close Audit 002, SSH-sign commit, and push to `origin/main`.
