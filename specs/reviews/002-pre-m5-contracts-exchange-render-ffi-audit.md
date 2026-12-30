# Audit 002: Pre-M5 Core Completion, Exchange, Schemas, Render-IR & UniFFI (M3b + M4)

- **Audit-ID:** `AUD-2026-12-30-002`
- **Datum:** `2026-12-30`
- **Status:** `closed`
- **Scope:** Engine Format v5 (`_skra_views`, `_skra_dashboards`, `_skra_import_profiles` + v5 Sync/Checkpoint), Import/Export (`skra-storage/src/exchange/`, `skra-cli`), Shared Contracts & OKLCH Token Codegen (`schemas/`, `xtask`), `skra-render` (Locale Formatting, Find Mode, 12-Col Reflow, Dashboard Render-IR, Vector Charts & SVG), `skra-ffi` (UniFFI), `deny.toml` & Android NDK CI Gate (`.github/workflows/ci.yml`).
- **Basis-Commit:** `d9a5bd2` (+ M3b/M4 Working Tree)
- **Abschluss-Commit:** `main` (SSH-signierter M3b/M4 + Audit-002-Abschluss-Commit)
- **Audit-Teams:** 5 parallele Red-Team-/Review-Subagenten (`Audit002-Sec-Exchange`, `Audit002-Data-V5-Sync`, `Audit002-Render-Math`, `Audit002-FFI-Arch-Perf`, `Audit002-Tests-Specs-CI`)
- **Re-Verifikation:** Abgeschlossen (`2026-12-30`, 8 Runden unabhängige Verifikation; 32/32 Findings `PASS`, 0 `open`, 0 `wontfix`)

## Zusammenfassung

| Severity | Gemeldet (verifiziert) | `open` | `fixed` | `closed` | `wontfix` |
| --- | ---: | ---: | ---: | ---: | ---: |
| CRITICAL | 5 | 0 | 0 | 5 | 0 |
| HIGH | 16 | 0 | 0 | 16 | 0 |
| MEDIUM | 10 | 0 | 0 | 10 | 0 |
| LOW | 1 | 0 | 0 | 1 | 0 |
| **Gesamt** | **32** | **0** | **0** | **32** | **0** |

## Befund-Übersicht

| ID | Severity | Kategorie | Status | Titel | Fundstelle |
| --- | --- | --- | --- | --- | --- |
| `F-001` | `CRITICAL` | `architecture` | `closed` | `rquickjs-sys` Android-NDK-Cross-Compile fehlt `bindgen` + Sysroot-Setup & CI-Pins | `.github/workflows/ci.yml`, `crates/skra-script/Cargo.toml` |
| `F-002` | `CRITICAL` | `security` | `closed` | `cargo deny check` schlägt auf `MPL-2.0` (`uniffi*`) fehl & `uniffi/cli` landet im Android-`cdylib` | `deny.toml`, `crates/skra-ffi/Cargo.toml`, `xtask/src/main.rs` |
| `F-003` | `CRITICAL` | `crdt-sync` | `closed` | Gelöschte Views/Dashboards/ImportProfiles ohne Checkpoint-Tombstones (Zombie-Auferstehung) | `crates/skra-storage/src/sync_bridge/{v5_sync,checkpoint}.rs` |
| `F-004` | `CRITICAL` | `crdt-sync` | `closed` | Checkpoint-Restore verliert Dashboards mit aktiver View + archivierter Referenz & `CreateScript`-Counter-Kollision | `crates/skra-storage/src/sync_bridge/{v5_sync,checkpoint}.rs` |
| `F-005` | `CRITICAL` | `crdt-sync` | `closed` | `DeleteView`/`Purge*`/`Archive*` vs. konkurrierende v5-Upserts verursachen permanente 2-Peer-Divergenz | `crates/skra-storage/src/{schema_v5,sync_bridge/v5_sync}.rs` |
| `F-006` | `HIGH` | `security` | `closed` | 2-Zellen-`.xlsx`-Sparse-Grid-OOM (>400 GiB) & Inner-ZIP-Decompression-Bomb in `read_xlsx_path` | `crates/skra-storage/src/exchange/xlsx_io.rs:142-194` |
| `F-007` | `HIGH` | `security` | `closed` | Multiplikative Row×Col-RAM-Erschöpfung (>3 GiB aus <1 MiB) in CSV/JSON-Import | `crates/skra-storage/src/exchange/{csv_io,json_io,mod}.rs` |
| `F-008` | `HIGH` | `security` | `closed` | Importierte `.skra`-Archive umgehen `ScriptTrust::Untrusted` & erlauben SQLite-Trigger / fremde Tabellen | `crates/skra-storage/src/{exchange/archive,verify}.rs` |
| `F-009` | `HIGH` | `security` | `closed` | Live-Bundle-Overwrite-Bypass via `..`-Collapse vor Symlink-Auflösung, Trailing-Slash, Ancestor-Symlinks & Case-Sensitivity | `crates/skra-storage/src/{exchange/mod,exchange/archive,bundle}.rs`, `skra-ffi/src/fs_guard.rs`, `skra-cli/` |
| `F-010` | `HIGH` | `data-integrity` | `closed` | `execute_commands_batch_json` ist nicht atomar (Teil-Commits bei Mid-Batch-Fehler) | `crates/skra-ffi/src/session.rs:391-418`, `crates/skra-storage/src/lib.rs` |
| `F-011` | `HIGH` | `data-integrity` | `closed` | Konkurrierende `sync_local_folder_json`-Aufrufe racen auf `batch_seq` & überschreiben `ops/`-Batches | `crates/skra-ffi/src/sync_ops.rs`, `crates/skra-sync/src/backend.rs` |
| `F-012` | `HIGH` | `data-integrity` | `closed` | `TabularExportOptions.filter` still ignoriert & `export_table_to_path` verwirft `options_json` für JSON/NDJSON | `crates/skra-storage/src/exchange/*.rs`, `crates/skra-ffi/src/exchange_ops.rs` |
| `F-013` | `HIGH` | `data-integrity` | `closed` | `parse_decimal_flexible` korrumpiert US-Zahlen (`"1,234.56"` → `"1.23456"`) um Faktor 1.000 | `crates/skra-storage/src/exchange/preview.rs:344-358` |
| `F-014` | `HIGH` | `data-integrity` | `closed` | `DateFormatHint::Auto` transponiert Monat/Tag zeilenweise bei eindeutigen US-`MM/DD/YYYY`-Dateien | `crates/skra-storage/src/exchange/{mod,importer}.rs` |
| `F-015` | `HIGH` | `data-integrity` | `closed` | `CreateRelatedStub` umgeht `ImportErrorPolicy`; `FkCache` bricht bei geteilter Zieltabelle, Self-Relation & unnormalisierten Keys | `crates/skra-storage/src/exchange/importer.rs:95,212-248,630-677` |
| `F-016` | `HIGH` | `performance` | `closed` | Full-Table-RAM-Export, ungestreamter Preview/Blob-FFI & Importer-N+1 (Catalog/QuickJS/FTS5 pro Zeile) | `crates/skra-storage/src/exchange/*.rs`, `crates/skra-ffi/src/session.rs` |
| `F-017` | `HIGH` | `security` | `closed` | Unbegrenzte `!`-Rekursion (Stack Overflow) & Volatile-Formel-Bypass in `skra-render` Find Mode | `crates/skra-render/src/find_form.rs:124-150` |
| `F-018` | `HIGH` | `rust-idioms` | `closed` | Endlosschleife & Überlappungsverletzung bei `u32::MAX`-Koordinaten & doppelte Widget-IDs in `layout.rs` | `crates/skra-render/src/{layout,dashboard}.rs` |
| `F-019` | `HIGH` | `rust-idioms` | `closed` | Nicht-finite (`NaN`/`±Inf`) Chart-Koordinaten bei extremen finiten `f64`-Werten | `crates/skra-render/src/{charts,charts_draw,charts_radial}.rs` |
| `F-020` | `HIGH` | `security` | `closed` | XML-1.0-verbotene Kontrollzeichen unescaped in SVG-Ausgabe (`svg.rs`) | `crates/skra-render/src/svg.rs:265-278` |
| `F-021` | `HIGH` | `spec-parity` | `closed` | `FilterControl` filtert nicht, `select_by`-Empty-Leak & `format_eval.rs`-Divergenzen zu `skra-query` | `crates/skra-render/src/{dashboard,dashboard_links,format_eval}.rs` |
| `F-022` | `MEDIUM` | `security` | `closed` | ZIP64-EOCD-Pre-Alloc, Orphan-Blobs in `.skra`-Archiven & stiller Manifest-Verify-Skip | `crates/skra-storage/src/{exchange/archive,verify}.rs` |
| `F-023` | `MEDIUM` | `security` | `closed` | CSV-Formula-Injection-Bypass (`|`, `\n`, `\u{FEFF}`, führende Kontrollzeichen) | `crates/skra-storage/src/exchange/mod.rs:166-189` |
| `F-024` | `MEDIUM` | `data-integrity` | `closed` | `verify_v5_tables` prüft Dashboard-/ImportProfile-Interna nicht & `UpsertImportProfile` erlaubt Formula/Rollup/M:N | `crates/skra-storage/src/schema_v5.rs:479-490,661-869` |
| `F-025` | `MEDIUM` | `data-integrity` | `closed` | Importer Upsert-Key-Kanonisierung (`MultiSelect`/`-0.0`), ungemappte Keys, NULL-Duplikate & verschluckte SQLite-Fehler | `crates/skra-storage/src/exchange/{importer,preview}.rs` |
| `F-026` | `MEDIUM` | `performance` | `closed` | `build_query_context` hardcodet `00:00 UTC`/Offset 0, fehlende Dashboard-Cancellation & Catalog-/Query-N+1 | `crates/skra-ffi/src/session.rs`, `skra-render/src/dashboard.rs`, `skra-query/src/volatile.rs` |
| `F-027` | `MEDIUM` | `rust-idioms` | `closed` | `FfiError`-Klassifikation (`SQLITE_FULL`/`ELOOP`), fehlende Params & interne Pfad-Leaks in UI-`params` | `crates/skra-ffi/src/{error,fs_guard}.rs` |
| `F-028` | `MEDIUM` | `architecture` | `closed` | Chart-X-Alignment (`Line`/`Area`), `apply_max_categories` bei `Avg`/`Min`/`Max`/`FilledPercent`, `Pie`/`Donut` `is_empty`, `fill_opacity`-IR, `-0` & 0-Segment-StackedBar | `crates/skra-render/src/{charts*,svg,format}.rs` |
| `F-029` | `MEDIUM` | `architecture` | `closed` | `dashboard_links.rs` SCC-Zyklen-Erkennung, Boolean-`select_by` & `layout.rs` Downward-Widget-Swap | `crates/skra-render/src/{dashboard_links,charts_query,layout}.rs` |
| `F-030` | `MEDIUM` | `spec-parity` | `closed` | `design-tokens.json` `$schema`, JSON-Schema-Striktness, OKLCH-Chroma-Clamp/Spring-Check, tote `skra-storage`-Dep & Doku-Drifts | `schemas/`, `xtask/src/tokens.rs`, `skra-render/`, `specs/`, `AGENTS.md` |
| `F-031` | `MEDIUM` | `testing` | `closed` | Fehlende Regressionstests (FFI Batch/Layout/Cancel, Exchange Composite-Upsert/Abort/Types, Render `selected_categories`/Schema-Recursion, CLI Exit-Codes & RO-Export) & `o_nofollow` Portabilität | `crates/*/tests/`, `crates/skra-cli/src/exchange_cmd.rs` |
| `F-032` | `LOW` | `architecture` | `closed` | `sync_bridge/mod.rs` (1.165 Zeilen) & `checkpoint.rs` (1.131 Zeilen) nahe 1.200-Zeilen-Cap | `crates/skra-storage/src/sync_bridge/{mod,checkpoint}.rs` |

---

## Widerlegte / Bestätigte Punkte

- **`Audit002-Sec-Exchange` (sauber):** Zip-Slip-/Symlink-Allowlist in `archive.rs`, XLSX-`write_string`-Formelsicherheit, CSV-Header (`ApiName`), CP1252-Tabelle, `sync_ops.rs`-Keyfile-Guards, `actions/checkout`-SHA-Pinning.
- **`Audit002-Data-V5-Sync` (sauber):** Atomare v4→v5-Migration inkl. Pre-Backup & Read-Only-v4-Kompatibilität, `Decimal`-Scale-Normalisierung in Upsert-Keys, `QuarantineCell` vs. `default_value`-Schutz.
- **`Audit002-Render-Math` (sauber):** OKLCH→OKLab→sRGB-Matrizen & IEC-Gamma, generierte Token-Parität (`tokens.css` / `SkraTokens.kt` / `ChartThemePalette`), `i128::MIN`/`i64::MIN`-Formatierung, JSON-Schema-Serde-Tag-Parität.
- **`Audit002-FFI-Arch-Perf` (sauber):** Null manuelles `unsafe`/`unwrap`/`expect`/`panic!`, `FfiCancelToken` SQLite-`progress_handler`-Cleanup, Writer-Lock nie über langsame I/O gehalten, Core-Crate-Dependency-Grenzen.

---

## Verifikations-Protokoll

- **Durchlauf 0 (`2026-12-30`):** 5 parallele Red-Team-/Review-Subagenten auf M3b + M4 abgeschlossen; 32 deduplizierte verifizierte Befunde erfasst (`5 CRITICAL`, `16 HIGH`, `10 MEDIUM`, `1 LOW`; 0 `wontfix`).
- **Durchlauf 1 (`2026-12-30`):** Erste unabhängige Re-Verifikation aller 32 Fixes durch 3 Verifier-Subagenten; 21/32 `PASS`, 11 Nachbesserungen inkl. 3 frühzeitig abgefangener Regressionen (`create_new`-Fallback in `backend.rs`, UTF-8-Char-Boundary in `format_eval.rs`, `ChangeColumnType(-> Rollup)` vs. `UpsertImportProfile`).
- **Durchlauf 2 (`2026-12-30`):** `F-011`, `F-014`, `F-018`, `F-021`, `F-030`, `F-031` unabhängig als `PASS` bestätigt (27/32 `PASS`).
- **Durchlauf 3 (`2026-12-30`):** `F-009` und `F-016` unabhängig als `PASS` bestätigt (29/32 `PASS`).
- **Durchlauf 4 (`2026-12-30`):** `F-027` unabhängig als `PASS` bestätigt (30/32 `PASS`).
- **Durchlauf 5 (`2026-12-30`):** `F-024` (inkl. 3-Peer-Out-of-Order-Pending-`CreateScript` + `PurgeTable`-Konvergenz) unabhängig als `PASS` bestätigt (31/32 `PASS`).
- **Durchläufe 6–8 (`2026-12-30`):** `F-022` gegen `zip-7.3.0` und `calamine-0.34.0` vollständig geschlossen (`zip_guard.rs`: `MaskedZipOpenReader`, CDFH-Walk, Tail-Signatur-Uniqueness, `may_be_zip64()`-Parität, `archive.offset() == 0`, Offset-0-ZIP-Magic gegen OLE/CFB-Polyglots; `xlsx_io.rs`: KMP-Streaming-`UniqueCountScanner` gegen `calamine` `self.strings.reserve(n)`-OOM). In Runde 8 unabhängig als `PASS` bestätigt (**32/32 `PASS`, 0 `open`, 0 Regressionen**).
- **Abschluss (`2026-12-30`):** Alle 32 Befunde auf `closed` gesetzt, vollständige Tier-2-Prüfungen (inkl. `codegen-tokens --check` & `check-ffi-bindings`) bestanden, SSH-signiert committet und gepusht.
