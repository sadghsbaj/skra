# Plan 0004: M2b — QuickJS-ng Sandbox, Formel-DAG, Action-Skripte & `.d.ts`-Codegen

- **Status:** Completed
- **Datum:** 2026-12-29
- **Technische Spezifikation:** [03-scripting-and-formulas.md](../architecture/03-scripting-and-formulas.md)
- **ADR-Bezug:** [ADR-0004](../adrs/0004-scripting-formulas-and-mobile-efficiency.md)

## Ziel

Vollständige, gehärtete Implementierung der Skra-Scripting- und Formelschicht in `skra-script` (QuickJS-ng über `rquickjs` v0.15) inkl. exakter `Decimal`-Brücke, soundem Formel-DAG mit Materialisierung in `skra-storage`, Viewport-Auswertung volatiler Formeln in `skra-query`, transaktionalen Action-Skripten/Triggern (Engine-Migration v2 → v3) und deterministischem `.d.ts`-Generator (`skra schema types`).

---

## Umsetzung in 7 Phasen

### M2b.1 — Domain-Modell & Dependencies (`Cargo.toml`, `skra-model`)
- `rquickjs = { version = "0.15", default-features = true, features = ["classes", "properties"] }` (MIT-Lizenz, `deny.toml`-kompatibel, ohne experimentelles `parallel` und ohne `bindgen`) im Workspace ergänzen; MSRV ggf. auf `1.87` prüfen/angleichen.
- `skra-model`:
  - `FormulaResultType`, `FormulaDep`, `FormulaConfig` in `schema.rs` (`TypeConfig::formula: Option<FormulaConfig>`).
  - `ScriptId`, `ScriptKind`, `TriggerEvent`, `ScriptTrust`, `ScriptDef` in `ids.rs`/`schema.rs` (`CatalogSnapshot::scripts`).
  - `IssueKind::FormulaError` (`"formula_error"`), `SchemaOp::{CreateScript, UpdateScript, ArchiveScript, SetScriptTrust}`, `SchemaImpactReport::{affected_formulas, affected_scripts}`.
- **Tests:** JSON-Roundtrips und Rückwärtskompatibilität bestehender `TypeConfig`/`CatalogSnapshot`-Payloads.

### M2b.2 — Gehärtete QuickJS-ng Sandbox & `Decimal`-Brücke (`skra-script`)
- Modulstruktur (alle Dateien < 850 Zeilen):
  - `src/error.rs`: `ScriptError`, `FormulaError`, `ScriptLimits`, `ScriptCancelToken`.
  - `src/sandbox.rs`: `QuickJsRuntime` (`ScriptRuntime`-Impl) mit Memory-/Stack-/Interrupt-Limits, Default-Deny (`eval`/`Function`/`AsyncFunction`/`GeneratorFunction` deaktiviert), Deep-Freeze der Primordials, LRU-Bytecode-Cache und Runtime-Discard bei OOM/Timeout.
  - `src/bridge.rs`: Verlustfreie Konvertierung `CellValue <-> JS`, unveränderliche `SkraDecimal`-Klasse (`dec(x)` auf `skra_model::Decimal`), deterministische Datums-Helper (`dateAdd`, `dateAddMonths`, `dateDiffDays`, `today`, `now`) und `coalesce`/`clamp`/`round`.
- **Tests:** Sandbox-Escape-Suite (Endlosschleife, OOM, Stack-Overflow, `eval`/`Function`-Bypass, Prototype-Pollution zwischen Läufen), `proptest` für `Decimal`-Arithmetik gegen Rust-Referenz.

### M2b.3 — Statischer JS-Analyzer & Formel-DAG (`skra-script`)
- `src/analyzer.rs`: UTF-8-sicherer JS-Lexer (Kommentare, Strings, Template-Literale `${...}`, Regex-Literale), Extraktion von `row.<api>`, `row["api"]`, `const { a, b } = row`, 1-Hop-Relationen (`row.<rel>.<col>`, `rel.<rel>`), Ablehnung dynamischer `row[expr]`-Zugriffe, Volatilitätserkennung (`today`, `now`, `Date.now`, `Math.random`, 0-Arg `new Date()`) und sofortiger QuickJS-Bytecode-Syntaxcheck.
- `src/dag.rs`: `FormulaDag` mit Kahn-Zyklenerkennung (Intra-Table + 1-Hop Cross-Table), topologischer Sortierung und minimaler Invalidation (`affected_local_formulas_topo`, `affected_cross_table_formulas`).
- `src/eval.rs`: Formel-Evaluator, der `row` streng auf `FormulaConfig::dependencies` projiziert (Soundness by Construction) und Ergebnisse typgerecht in `CellValue` überführt.
- **Tests:** Zyklenerkennung, verschachtelte Template-Strings/Kommentare, verbotene dynamische Zugriffe, DAG-Property-Tests gegen Full-Recompute-Orakel.

### M2b.4 — Engine-Migration v2 → v3, Materialisierung & Schema-Guards (`skra-storage`)
- `CATALOG_SCHEMA_VERSION` auf `3`: atomare v2→v3-Migration (mit Online-Backup) legt `_skra_scripts` an und erweitert den `issue_kind`-CHECK in `_skra_cell_issues` um `'formula_error'`. Read-only-Kompatibilität für v1/v2-Bundles bleibt erhalten.
- `skra-storage::schema_ops`:
  - `formula_guards.rs`: Validierung von `FormulaConfig` via `skra-script`, Zyklusprüfung, Backfill materialisierter Formeln bei `AddColumn`/`UpdateColumnConfig`, Schutz referenzierter Spalten/Tabellen/Relationen bei Archive/Rename/TypeChange, Befüllung von `SchemaImpactReport.affected_formulas` / `affected_scripts`.
  - Script-CRUD (`CreateScript`, `UpdateScript`, `ArchiveScript`, `SetScriptTrust`).
- `skra-storage::records`:
  - Schreibschutz für `FieldType::Formula`-Spalten.
  - Inkrementeller DAG-Recalc (lokal + 1-Hop Cross-Table bis `MAX_CASCADE_RECALC_ROWS`) bei `Insert`/`Update`/`Restore`/`Link`/`Unlink`/`SoftDelete` + FTS5-Sync + `FormulaError`-Issue-Protokollierung statt Commit-Abbruch.
  - Undo/Redo stellt materialisierte Formelwerte und `FormulaError`-Issues atomar wieder her.
- `verify.rs`: Paritäts- & DAG-Azyklizitätsprüfung für Formeln und `_skra_scripts`.

### M2b.5 — Query-Engine-Integration für materialisierte & volatile Formeln (`skra-query`)
- Materialisierte Formeln (`!volatile`): Freischaltung in `filter.rs`, `keyset.rs`, `aggregate.rs` und `rollup.rs` anhand von `FormulaConfig::result_type` (+ `decimal_scale`).
- Volatile Formeln (`volatile == true`): Ablehnung in SQL-`WHERE`/`ORDER BY`/`GROUP BY`/`Rollup` mit `QueryError::IncompatiblePredicate`; On-Demand-Viewport-Auswertung in `QueryEngine::query_page` mit übergebenem `QueryContext`.
- **Tests:** Sortierung, Keyset-Pagination, `Decimal`-Aggregation und FTS5 auf materialisierten Formeln; deterministische Viewport-Auswertung von `today()`/`now()`-Formeln über wechselnde `QueryContext`-Daten.

### M2b.6 — Stufe-2 Action-Skripte, Trigger & `.d.ts`-Codegen (`skra-script`, `skra-storage`, `skra-cli`)
- `skra-script::action`: `ScriptDbHost`-Trait + `run_action_script` (frischer Context, 32 MiB / 2 s Budget, `MAX_SCRIPT_OPS_PER_RUN = 500`, `ScriptTrust::Trusted`-Zwang).
- `skra-storage`: Transaktionale Anbindung (`Database::run_action_script` mit gemeinsamer Undo-`TxId` + atomarem `ROLLBACK` bei Fehler/Timeout/Constraint-Fehler) sowie `AfterInsert`/`AfterUpdate`/`AfterSoftDelete`-Trigger mit hartem Re-Entrancy-Limit (`MAX_TRIGGER_DEPTH = 8`).
- `skra-script::codegen` + `skra-cli`: Deterministischer `.d.ts`-Generator + Read-Only-Befehl `skra schema types <db_dir> [--out <file>]`.

### M2b.7 — Benchmarks, Red-Team-Audit & Tier-2-Abnahme
- Criterion-Benchmarks in `crates/skra-script/benches/script_benchmarks.rs` (1.000-Zeilen-Batch-Eval, DAG-Recalc, `.d.ts`-Codegen).
- Paralleles Red-Team-Audit (Fokus: Sandbox-Escapes, Prototype-Pollution, DAG-Staleness, Cross-Table-Kaskaden, Trigger-Re-Entrancy, v2→v3-Migration, `deny.toml`).
- Vollständige Tier-2-Verifikation (`fmt`, `file-sizes`, `clippy -D warnings`, `test --workspace`, `doc-tests`, `cargo deny`).

---

## Abnahmekriterien (Definition of Done)

- [x] `cargo fmt --all -- --check`, `cargo xtask file-sizes` (alle Dateien ≤ 1.200 Zeilen) und `cargo clippy --workspace --all-targets -- -D warnings` mit 0 Warnungen.
- [x] `#![forbid(unsafe_code)]`, panic-frei, `cargo deny check` grün (`rquickjs` MIT).
- [x] Alle Sandbox-Escape-Tests (OOM, Endlosschleife, Stack-Overflow, `eval`/`Function`, Prototype-Pollution, Untrusted-Script, Trigger-Schleife > 8) bestehen deterministisch.
- [x] Materialisierte Formeln bestehen Filter/Sort/Keyset/Aggregate/FTS5/Undo-Tests; volatile Formeln werden strikt on-demand im Viewport ausgewertet.
- [x] `skra schema types` erzeugt deterministisches, gültiges `.d.ts` inkl. Select-Literal-Unions und `SkraDecimal`-Typen.
- [x] v2→v3-Migration und `Database::verify()` bestehen inklusive Read-Only-Kompatibilität auf v1/v2-Bundles.
