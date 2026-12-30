# Plan 0007 — M4b: Engine Format v6, `crates/skra-action` Unified Action Bus & Schema Parity Gates

- **Status:** Abgeschlossen
- **Datum:** 2026-12-30
- **Basis:** [08-automation-cli-ipc-and-mcp.md](../architecture/08-automation-cli-ipc-and-mcp.md), [09-shell-and-macro-layout.md](../architecture/09-shell-and-macro-layout.md), [AGENTS.md](../../AGENTS.md)

---

## Ziele

M4b baut das einheitliche Ausführungs-, Sicherheits- und Vertrags-Fundament direkt vor M5 (Desktop GPUI) und M6 (Android Compose), sodass alle Clients (Desktop, Android, CLI, MCP, opt-in HTTP) von Zeile 1 ohne Umbau auf dieselbe Schicht aufsetzen.

---

## Arbeitspakete

### 1. `skra-model` — Strikte Input-DTOs & M4b-Vertragstypen
- `#[serde(deny_unknown_fields)]` auf den Input-DTOs (`Command`, `SchemaOp`, `ColumnSpec`, `QuerySpec`, `AggregateSpec`, `FindFormRequest`, `ViewDef`, `DashboardDef`, `ImportProfileDef`) — schließt Invariante-#3-Lücke.
- Optionales `api_name: Option<ApiName>` (`#[serde(default)]`) auf `ViewDef`, `DashboardDef`, `ImportProfileDef` sowie den zugehörigen `SchemaOp::Upsert*`-Varianten (100 % abwärtskompatibel zu v5-Payloads).
- Neue plattformagnostische Vertragstypen: `CallerKind`, `AuditOutcome`, `AuditEntry`, `UndoStatus`, `UndoEntrySummary`, `ChangeEvent`, `Preconditions`, `DryRunReport`.

### 2. `skra-storage` — Engine Format v6, OCC, Idempotency, Audit-Log & Change-Feed
- **`CATALOG_SCHEMA_VERSION = 6`** mit atomarer Migration `v5 -> v6` in `crates/skra-storage/src/schema_v6.rs`:
  - `api_name TEXT` + partielle Unique-Indizes auf `_skra_views(table_id, lower(api_name))`, `_skra_dashboards(lower(api_name))`, `_skra_import_profiles(table_id, lower(api_name))`.
  - Gerätelokale `STRICT`-Tabelle `_skra_idempotency` (`scope_key`, `idempotency_key`, `action_id`, `request_hash` [32 B BLAKE3], `response_json`, `created_at`, `expires_at`; Cap 10.000 Zeilen / 256 KiB, nicht gesynct, in `verify()` & `rebootstrap.rs` verdrahtet).
  - Gerätelokale `STRICT`-Tabelle `_skra_audit_log` (`audit_seq`, `event_id`, `occurred_at`, `caller_kind`, `caller_id`, `action_kind`, `target_table`, `affected_rows`, `tx_id`, `outcome`, `summary_json` [char-safe <= 4 KiB]; Cap 50.000 Zeilen, atomar in derselben Write-Tx, nicht gesynct, in `verify()` verdrahtet).
  - `caller_kind` + `caller_id` auf `_skra_undo_log` zur Undo-Isolation (inkl. `undo_own_tx`).
  - Gerätelokale `STRICT`-Tabelle `_skra_change_feed` (`change_seq` monoton über lokale Commits und remote Sync-Applies).
- Strikt monotones `_updated_at` in `records/mod.rs` (`now_ms().max(existing.updated_at.saturating_add(1))`) + Precondition-Prüfung (`OptimisticLockConflict`, `SchemaVersionConflict`).
- Neue Core-Methoden: `upsert_record`, `execute_dry_run` / `execute_batch_dry_run` (`SAVEPOINT` + Rollback), `undo_status`, `list_undo_entries`, `undo_own_tx`, `list_audit_log`, `list_changes_since`, `wal_checkpoint_truncate`, `list_migrations`, `get_blob_meta` public.

### 3. `crates/skra-action` — Unified Action Bus, Policy-Engine & Shared Command Palette
- `#![forbid(unsafe_code)]`, panic-free, aufgeteilt in kohärente Module (< 600 Zeilen je Datei):
  - `registry.rs`: Geschlossenes `ActionId`-Enum, erschöpfende `command_action_id` / `schema_op_action_id` ohne Wildcard, `ActionMeta` (`scope`, `risk`, `idempotency`, `supports_dry_run`, `batchable`, `mcp`, `intent`, `cli_path`, `http_route`, `stability`).
  - `envelope.rs`: Adjacent-tagged `RequestEnvelope` (`deny_unknown_fields`), `ResponseEnvelope`, `CallerContext`, `EffectiveScope`, `ResponseMeta`.
  - `error.rs`: Einheitliches `ApiError` / `ApiErrorCode` (`SKRA_*`) mit permanenten HTTP- & POSIX-Exit-Codes (`0..7`), Pfad-Sanitisierung und `FieldErrorDetail`.
  - `resolver.rs`: `EntityRef<Id>` Dual-Addressing (`ApiName` vs. UUIDv7, lexikalisch disjunkt, kein implizites `display_name`-Matching bei Writes, Kollisions-Schutz `SKRA_AMBIGUOUS_REFERENCE`).
  - `policy.rs`: 4-Stufen-Risikomatrix, alle 9 Scope-Eskalations-Guards (`Purge*`, `ScriptTrust::Trusted`, Query-AST `RelationMatches`, Formel-`FormulaDep`, Cascade-Blast-Radius, 5-Minuten-Circuit-Breaker, `plan_hash` Two-Phase-Approval).
  - `dispatcher.rs`: `ActionDispatcher` mit atomarer Idempotency, Preconditions, `dry_run: true`, Audit-Log, `batch.execute` (inkl. `$ref` Parent->Child), `system.capabilities`, `schema.json_schema(table)` und Shared-Rust `palette.search` (Fuzzy + Frecency + FTS5).
  - `manifest.rs`: Deterministischer JSON-Schema- & `actions.manifest.json`-Generator (rein in Rust, null Proc-Macro-/FFI-Overhead).

### 4. `xtask` Parity Gates, `skra-cli`-Upgrade & Android NDK r30 Verifikation
- `xtask/src/schemas.rs`: `cargo xtask codegen-schemas [--check]` (erzeugt/prüft `schemas/protocol/{envelope,errors}.schema.json` und `schemas/protocol/actions.manifest.json`, fest in `tier1`) + `cargo xtask check-api-compat` gegen `schemas/compat/v0.1.baseline.json` (fest in `tier2`).
- `crates/skra-cli`: Neue Subcommands (`capabilities`, `exec --stdin`, `watch`, `audit`, `history`, `palette`), strukturierte `--json`-Ausgabe als `ResponseEnvelope` und deterministische POSIX-Exit-Codes `0..7`.
- Lokale NDK-r30-LTS-Cross-Compile-Verifikation (`cargo ndk -t arm64-v8a -t x86_64 -P 28 build -p skra-ffi`) + volles `cargo tier2` + Red-Team-Review.
