# Architecture 05: Shared Contracts, Exchange, Render-IR, Vector Charts & UniFFI

- **Status:** Accepted
- **Date:** 2026-12-30
- **Related ADRs:** [ADR-0001](../adrs/0001-stack-monorepo-and-rendering.md), [ADR-0002](../adrs/0002-sqlite-data-model-and-migrations.md), [ADR-0003](../adrs/0003-sync-and-encryption.md), [ADR-0005](../adrs/0005-views-reports-i18n-and-parsing.md)
- **Scope:** Engine Format v5 (`_skra_views`, `_skra_dashboards`, `_skra_import_profiles`), Import/Export Engine (`skra-storage/src/exchange/`), `schemas/` Contracts & Token Codegen (`xtask`), `skra-render` (Locale Formatting, 12-Col Grid Reflow, Dashboard Render-IR, Vector Chart Scene), Coarse-Grained `skra-ffi` (UniFFI) & Android NDK CI Gate.

---

## 1. Engine Format v5 (Atomic v4 → v5 Migration)

`CATALOG_SCHEMA_VERSION` advances from `4` to `5`. Opening any v1–v4 bundle runs an idempotent, transactional upgrade adding three `STRICT` catalog tables plus defensive indexes:

1. `_skra_views`:
   - `id BLOB PRIMARY KEY CHECK(length(id) = 16)` (`ViewId`)
   - `table_id BLOB NOT NULL REFERENCES _skra_tables(table_id) ON DELETE CASCADE`
   - `name TEXT NOT NULL` (`DisplayName`)
   - `view_kind TEXT NOT NULL` (`list | grid | form | kanban | calendar | timeline | gallery | summary`)
   - `config_json TEXT NOT NULL` (`ViewConfig`)
   - `sort_order INTEGER NOT NULL DEFAULT 0`
   - `created_at INTEGER NOT NULL`, `updated_at INTEGER NOT NULL`
2. `_skra_dashboards`:
   - `id BLOB PRIMARY KEY CHECK(length(id) = 16)` (`DashboardId`)
   - `name TEXT NOT NULL` (`DisplayName`)
   - `description TEXT NOT NULL DEFAULT ''`
   - `config_json TEXT NOT NULL` (`DashboardConfig` — 12-column widgets, `select_by` widget links, global filters)
   - `sort_order INTEGER NOT NULL DEFAULT 0`
   - `created_at INTEGER NOT NULL`, `updated_at INTEGER NOT NULL`
3. `_skra_import_profiles`:
   - `id BLOB PRIMARY KEY CHECK(length(id) = 16)` (`ImportProfileId`)
   - `table_id BLOB NOT NULL REFERENCES _skra_tables(table_id) ON DELETE CASCADE`
   - `name TEXT NOT NULL` (`DisplayName`)
   - `config_json TEXT NOT NULL` (`ImportProfileConfig` — format, delimiter, encoding, date format, column mappings, upsert mode, FK lookup strategy)
   - `created_at INTEGER NOT NULL`, `updated_at INTEGER NOT NULL`

### Sync & Checkpoint Integration

- Six new `SchemaOp` variants: `UpsertView`, `DeleteView`, `UpsertDashboard`, `DeleteDashboard`, `UpsertImportProfile`, `DeleteImportProfile`.
- Each records an HLC entry in `_skra_schema_hlc` keyed by `("view", view_id, "def")`, `("dashboard", dashboard_id, "def")`, `("import_profile", profile_id, "def")` with LWW tie-breaking by `(hlc, op_id)`.
- `Delete*` records a schema tombstone HLC so stale remote `Upsert*` cannot resurrect deleted views/dashboards/profiles; newer `Upsert*` supersedes deletion.
- `checkpoint.rs` exports all active views, dashboards, and import profiles plus their exact `_skra_schema_hlc` entries; `verify.rs` validates all three v5 tables, JSON integrity, and FK references.

---

## 2. Import / Export & Data Portability (`skra-storage/src/exchange/`)

Zero lock-in, streaming/bounded I/O, strict security guards, and data preservation:

1. **`.skra` Portable Archive (ZIP):**
   - **Export (`export_skra_archive`):** Takes an online SQLite backup to a temporary file inside `tmp/`, writes `manifest.json`, `data.sqlite`, and all external files under `blobs/<ab>/<hash>` with SHA/BLAKE3 manifest verification into an atomic temp-then-rename `.skra` ZIP.
   - **Import (`import_skra_archive`):** Strict security validation before extraction:
     - Rejects path traversal (`..`, absolute paths, backslashes, Windows device names, symlink entries via Unix mode bits).
     - Enforces entry count cap, per-entry uncompressed size cap, and total uncompressed archive size cap (decompression-bomb guard via `std::io::Read::take`).
     - Extracts into a staging directory, verifies `manifest.json`, every external blob's BLAKE3 hash, and runs `verify_database()` before atomically moving/committing to the target bundle directory.
2. **Flat SQLite Export (`export_flat_sqlite`):**
   - Clean single-file SQLite snapshot via Online Backup API (with optional WAL checkpointing into rollback journal mode so the exported `.sqlite` is completely self-contained without `-wal`/`-shm` sidecars) directly readable by any third-party SQLite tool.
3. **CSV Export & Import:**
   - **Export:** Streaming RFC 4180 writer (`csv` crate), configurable delimiter (`,`, `;`, `\t`), optional UTF-8 BOM, locale-formatted or canonical values, and **CSV Formula Injection Protection** (enabled by default: prefixes cells starting with `=`, `+`, `-`, `@`, `\t`, `\r` — unless a pure numeric literal — with a single quote `'` so Excel/Calc cannot execute formulas).
   - **Import Detection & Dry-Run Preview (`preview_tabular_import`):**
     - Detects UTF-8 BOM, UTF-8, or Windows-1252/Latin-1 fallback.
     - Detects delimiter (`,`, `;`, `\t`, `|`) via consistent column-count scoring across sample rows.
     - **Leading-Zero Protection:** Any token matching `^0[0-9]+$` (e.g. `"01234"`, postal codes, IBAN fragments) is inferred as `FieldType::Text`, never `Number`.
     - Explicit date format ambiguity flagging (`DD.MM.YYYY` vs `MM/DD/YYYY` vs `YYYY-MM-DD`) so the caller confirms date parsing before writing.
4. **Excel `.xlsx` Export & Import:**
   - **Export (`rust_xlsxwriter`):** Typed Excel columns (text, numeric, ISO dates, booleans, formulas neutralized as plain strings) with frozen header row.
   - **Import (`calamine`):** Reads selected worksheet (default first sheet), preserves string cells / leading zeros, enforces row & cell size caps, feeds into the exact same mapping/upsert/quarantine pipeline as CSV.
5. **JSON / NDJSON Data Export & Deterministic Schema/App Dump:**
   - Streaming JSON array or NDJSON record export & import.
   - **Deterministic Schema/App Dump (`export_schema_dump`):** Stable canonical JSON sorted by `(api_name, id)` containing tables, columns, relations, scripts, views, dashboards, and import profiles (zero ephemeral timestamps or volatile ordering) — ideal for Git diffs and AI context.
6. **Saved Import Profiles & Upsert Pipeline (`run_tabular_import`):**
   - Modes: `InsertOnly`, `UpdateOnly`, `Upsert` keyed on one or more non-formula columns (with indexed/cached lookup map).
   - Relation FK resolution: resolves referenced table values by target column (`api_name` or display/unique column) with policy `QuarantineMissing`, `SkipRow`, or `CreateRelatedStub`.
   - Invalid cell values do **not** abort the entire import or silently drop data: depending on `ImportErrorPolicy`, cells are quarantined into `_skra_cell_issues` (`IssueKind::TypeConversion`) while preserving the raw input string, and full row-level diagnostics are returned in `ImportReport`.
   - Runs in a single atomic transaction (or bounded batches with Undo fence) and records proper `_skra_oplog` + HLC watermarks so imported records sync cleanly to other devices.

---

## 3. Shared Contracts (`schemas/`) & Token Codegen (`xtask`)

1. **`schemas/tokens/design-tokens.json`:**
   - Single Source of Truth for Material 3 Expressive semantic color roles (light & dark schemes + chart series palette), spacing scale, corner radii, typography scale, elevation levels, and **Motion Springs** (`spatial.fast`, `spatial.default`, `spatial.slow`, `effects.fast`, `effects.default`, `effects.slow` with `stiffness`, `dampingRatio`, `durationMsFallback`).
2. **Codegen & Drift Check (`cargo xtask codegen-tokens [--check]`):**
   - Generates deterministic CSS Custom Properties (`schemas/generated/tokens.css`) and Kotlin Compose tokens (`schemas/generated/SkraTokens.kt`) from `design-tokens.json`.
   - `--check` verifies generated outputs are strictly up to date with zero drift (wired into `tier1`/`tier2`).
3. **JSON Schemas (`schemas/views/` & `schemas/commands/`):**
   - Formal JSON Schema (Draft 2020-12) files for `view.schema.json`, `dashboard.schema.json`, `import-profile.schema.json`, and `command.schema.json`, validated in Rust integration tests against serialized `skra-model` fixtures to prevent schema drift.

---

## 4. `skra-render` — Render-IR, Grid Reflow & Vector Charts

Pure-Rust crate (`#![forbid(unsafe_code)]`, depends on `skra-model` and `skra-query`, zero storage/UI/FFI deps):

1. **Locale-Aware Formatting (`format.rs`):**
   - Formats every `CellValue` + `TypeConfig` + `Locale` (`En` / `De`) deterministically:
     - Exact `Decimal` with locale thousands/decimal grouping (`1,234.56` vs `1.234,56`), currency placement (`$1,234.56` vs `1.234,56 €`), percentage, custom unit suffix.
     - `Date` (`2026-12-30` → `Dec 30, 2026` / `30.12.2026`), `DateTime` (UTC offset-aware), `Duration`, `Boolean`, `Select`/`MultiSelect` option badges, `Relation` display labels, `Attachment` summary.
   - Evaluates `ConditionalFormatRule` lists into semantic M3 tone tokens (`Surface`, `Primary`, `Secondary`, `Tertiary`, `Success`, `Warning`, `Error`).
2. **Query-by-Form Compiler (`find_form.rs`):**
   - Compiles `FindFormRequest` (FileMaker Find Mode rows: OR across rows, AND across fields within a row, omit-flag negation, operator prefixes `>500`, `<=100`, `10..50`, `!archived`, smart dates) directly into `FilterExpr` for `QueryEngine`.
3. **12-Column Dashboard Grid & Reflow Engine (`layout.rs`):**
   - Canonical 12-column coordinate space `(x: 0..12, y: 0.., w: 1..12, h: 1..)`.
   - `ViewportClass`: `Expanded` (12 cols), `Medium` (6 cols), `Compact` (2 cols) / `CompactSingle` (1 col).
   - Pure mathematical functions shared by all clients:
     - `normalize_and_compact` (collision resolution + vertical gravity compaction).
     - `preview_widget_move` & `preview_widget_resize` (live DnD ghost placement without mutating persisted state).
     - `reflow_for_viewport` (deterministic reading-order `(y, x, widget_id)` reflow to narrower viewports).
4. **Dashboard & View Render-IR Evaluator (`dashboard.rs`):**
   - Evaluates a `DashboardDef` + `DashboardInteractionState` (selected record IDs per widget for **Widget-Linking `select_by`** + active **Global Filter** values) + `ViewportClass` + `Locale` into a coarse-grained `DashboardRenderIr`.
   - Cycle-safe topological propagation of `select_by` links (detects and ignores/reports cyclic links without infinite loops).
5. **Vector Chart Scene Engine (`charts.rs`):**
   - Chart types: `Bar` (vertical/horizontal, grouped/stacked), `Line`, `Area`, `Donut`, `Pie`, `Scatter`, `Sparkline`.
   - Pure mathematical layout in Rust:
     - Nice axis tick calculation (clean 1/2/5×10^n intervals, zero NaN/infinity).
     - Normalized coordinate space (`width`, `height`) with safe padding & label truncation.
     - Semantic M3 color roles (`ChartColorRole::ChartSeries(usize)`, `OnSurface`, `OutlineVariant`, `Primary`, ...).
     - Vector primitives (`Rect`, `Path`, `Circle`, `Line`, `Text`), legend entries, and **Hit-Test Regions** (`HitRegion { id, x, y, w, h, series_label, category_label, raw_value, formatted_value, category_filter_value }`) for cross-platform tooltips & click-to-filter (`select_by`).
   - Deterministic `render_chart_to_svg(&ChartScene, &ChartThemePalette)` serializer for Desktop, CLI preview, and visual golden tests.

---

## 5. Coarse-Grained `skra-ffi` (UniFFI) & Android NDK CI Gate

1. **Typed i18n Error Contract (`FfiError`):**
   - Stable `FfiErrorCode` enum (covering storage, validation, query, script, sync, shield alerts, exchange, render, cancellation) + `params: Vec<FfiErrorParam>` (`key`, `value`) + diagnostic technical detail (never shown directly as localized user prose).
2. **Coarse-Grained UniFFI Object (`SkraSession`):**
   - `#[derive(uniffi::Object)]` wrapping `Arc<Database>` + `QueryEngine` + `RenderEngine`.
   - `#[derive(uniffi::Object)]` `FfiCancelToken` wrapping `Arc<AtomicBool>` so Android Coroutines / Desktop UI can cancel long queries cleanly.
   - All payloads are coarse-grained DTOs (or canonical typed JSON envelopes for deeply nested extensible IR structs like `QuerySpec`, `SchemaOp`, `DashboardRenderIr`, `ChartScene`) so UniFFI generates clean, compact Kotlin bindings without hundreds of per-cell crossings.
   - Isolation of FFI macro glue: `#![allow(unsafe_code)]` scoped strictly inside `crates/skra-ffi` (required by UniFFI scaffolding); all 6 core crates (`skra-model`, `skra-storage`, `skra-query`, `skra-script`, `skra-sync`, `skra-render`) remain `#![forbid(unsafe_code)]`.
   - `uniffi-bindgen` binary target in `crates/skra-ffi/src/bin/uniffi_bindgen.rs` (gated behind `--features bindgen-cli`) + `xtask check-ffi-bindings` (wired into `tier2`) verifying Kotlin bindings generate cleanly.
3. **Android NDK Cross-Compile Gate (`.github/workflows/ci.yml`):**
   - Dedicated `android-ndk` CI job on `ubuntu-latest` using the preinstalled Android NDK (`API 28`) to compile `skra-ffi` (transitively compiling `skra-model`, `skra-storage`+`rusqlite`, `skra-query`, `skra-script`+`rquickjs`, `skra-sync`, `skra-render`) for `aarch64-linux-android` and `x86_64-linux-android`.
