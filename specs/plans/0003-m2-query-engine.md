# Plan 0003: M2 — Query Engine, Rollups, FTS5 & Find Mode

- **Status:** Completed (implementiert, per 3-Agenten-Red-Team gehärtet und mit Tier-2-Checks verifiziert)
- **Datum:** 2026-12-29
- **Technische Spezifikation:** [02-query-engine.md](../architecture/02-query-engine.md)
- **Roadmap-Bezug:** Milestone M2 (Teil A: Query Engine) in [roadmap.md](../roadmap/roadmap.md)

## Ziel

Vollständige, panic-freie, SQL-Injection-sichere Umsetzung der Skra-Query-Engine (`skra-query`), inkl. Keyset-Pagination, typisiertem Filter-AST, exakten `Decimal`-Aggregationen (`i128`), Rollups, globalem FTS5-Volltextindex (Engine-Migration v1 → v2) und deterministischem Find-Mode-/Quick-Filter-Parser (DE/EN).

---

## Umsetzung in 7 Phasen

### M2.1 — Query-IR, `Record` & Kalender-Arithmetik (`skra-model`)
- `Record` aus `skra-storage` nach `skra-model` verschieben (Re-Export in `skra-storage`).
- `IsoDate`-Kalenderfunktionen ergänzen (`add_days`, `add_months`, `weekday`, `start_of_week`, `end_of_month`) — reine Rust-Arithmetik ohne Zusatz-Crate.
- Neues Modul `skra_model::query`: `Locale`, `QueryContext`, `QuerySpec`, `FilterExpr`, `Predicate`, `ColumnRef`, `SortClause`, `PaginationSpec`, `OpaqueCursor`, `CountMode`, `AggregateSpec`, `AggregateValue`, `RollupConfig`, `RollupAgg`, `RelationDirection`, `FindFormRequest`.
- `TypeConfig` um `#[serde(default)] pub rollup: Option<RollupConfig>` erweitern.
- **Tests:** JSON-Roundtrips, `IsoDate`-Schaltjahr-/Monatsende-/Wochenanfang-Property-Tests.

### M2.2 — Reader-Pool, Engine-Migration v1 → v2 & FTS5-Sync (`skra-storage`)
- `rusqlite`-Features im Workspace um `hooks`, `functions`, `collation` erweitern (keine neuen Crates).
- Leichtgewichtigen Reader-Pool (`PooledReader`, max. 4 Verbindungen) und Codec-Re-Exports (`encode_cell_value`, `decode_sql_value`, `quote_ident`) in `skra-storage` bereitstellen.
- Neues Modul `skra_storage::fts`: `_skra_fts_map` + `_skra_fts` (`unicode61 remove_diacritics 2`, `prefix = '2 3'`), O(log N)-Upsert/Delete pro Record, `rebuild_table`.
- Engine-Migration v1 → v2 in `bundle.rs` (`CATALOG_SCHEMA_VERSION = 2`) mit automatischem Online-Backup + Backfill bestehender v1-Datenbanken.
- Transaktionale FTS5-Sync-Hooks in `records.rs`, `schema_ops.rs` (inkl. `RollupConfig`-Validierung) und `undo.rs`; FTS5-Paritätsprüfung in `verify.rs`.
- **Tests:** v1→v2-Migration, FTS5-Parität über CRUD, Kaskaden, Typwechsel, Select-Label-Rename, Archive/Restore und Undo/Redo.

### M2.3 — SQLite-Funktionen, Collation & SQL-Compiler (`skra-query`)
- Registrierung von `SKRA_NOCASE`, `skra_contains`, `skra_starts_with`, `skra_ends_with`, `skra_dec_sum` und `skra_dec_avg` (16-Byte ordnungserhaltende `i128`-`BLOB`-Kodierung) pro Pooled-Reader.
- Reiner, seiteneffektfreier `SqlCompiler`:
  - Alle `Predicate`-Varianten inkl. `NOT COALESCE(..., 0)`, exakter `Decimal`-Grenzen, `MultiSelect`-JSON, Relation-Subqueries mit `_deleted_at IS NULL`, `HasIssue`, `FullTextMatch`.
  - Keyset-Pagination in Horner-Form inkl. `NULLS FIRST`/`LAST`, B-Tree-Fast-Path und Backward-Inversion.
  - Signierter BLAKE3-Cursor-Codec (`InvalidCursor` bei Schema-/Sort-Mismatch).
  - Kompilierung von `AggregateSpec` (inkl. `DateBucket` & exaktem `Decimal`) und 2-Modus-Rollups (Late-Materialization-CTE vs. Pre-Aggregated-CTE).
  - Durchsetzung aller AST- und Parameter-Limits vor SQLite-Ausführung.

### M2.4 — Executor, Cancellation & Globale FTS5-Suche (`skra-query`)
- `QueryEngine` mit `schema_version`-gecachtem `Arc<CatalogSnapshot>`, `QueryCancelToken` + `progress_handler`-RAII-Guard (Timeout/Cancel).
- Methoden: `query_page`, `query_aggregate`, `search_global` (BM25 + Snippets über alle aktiven Tabellen), `execute_find_form`.
- Sicheres FTS5-Query-Escaping (`body:(...)`).

### M2.5 — Find Mode & Quick-Filter-Parser DE/EN (`skra-query::parser`)
- Lexer & Parser für strukturierte Operatoren, Bereichsangaben (`10..50`), Negation, `AND`/`OR`/`ODER`, Klammern, Meta-Prädikate (`has:quarantine`, `hat:problem`, `is:empty`), DE/EN-Dezimalzahlen & -Daten, relative Datumsausdrücke und Freitext→FTS5.
- Ausgabe von `ParsedQuery` (`filter`, UTF-8-`HighlightSpan`s, `ResolvedChip`s, `ParseHint`s) + `FindFormRequest`-Compiler.

### M2.6 — CLI-Integration (`skra-cli`)
- Diagnose-Befehl `skra query <dir> <table> [--filter "..."] [--sort ...] [--limit N] [--locale de|en] [--json]` und `skra search <dir> "<query>" [--json]` zum direkten Testen und Debuggen.

### M2.7 — Orakel-Property-Tests, Fuzzing, Benchmarks & Red-Team-Audit
- In-Memory-Rust-Orakel gegen SQLite-Executor (`proptest` über zufällige Schemata, `NULL`s, Umlaute, `Decimal`s, Relationen, Rollups, Forward/Backward-Cursor).
- `proptest` + `cargo-fuzz`-Target für Quick-Filter-Parser & FTS5-Encoder.
- Criterion-Benchmarks auf 10k und 100k Zeilen gegen die ADR-0005-Latenzziele.
- Paralleles Red-Team-Audit vor Commit + vollständige Tier-2-Verifikation.

---

## Abnahmekriterien (Definition of Done)

- [ ] `cargo fmt --all -- --check` und `cargo clippy --workspace --all-targets -- -D warnings` mit 0 Warnungen.
- [ ] `#![forbid(unsafe_code)]`, panic-frei, keine neuen unvetteten Dependencies (`deny.toml`-kompatibel).
- [ ] 100 % Parität zwischen In-Memory-Orakel und SQLite-Executor in `proptest` über alle Feldtypen, `NULL`-Sortierungen, Forward/Backward-Cursor, Rollups und `Decimal`-Summen.
- [ ] v1→v2-Engine-Migration und FTS5-Parität bestehen `Database::verify()`.
- [ ] Criterion-Benchmarks erfüllen die Latenzziele (100k Keyset-Scroll `< 2 ms`, globale FTS5-Suche `< 50 ms`).
