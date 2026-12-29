# Architektur-Spezifikation 02: Query Engine, Rollups, FTS5 & Find Mode (`skra-query`)

- **Status:** Implemented (Engine v4)
- **Datum:** 2026-12-29
- **Geltungsbereich:** `crates/skra-model` (Query-IR & Kalender-Arithmetik), `crates/skra-storage` (Reader-Pool & FTS5-Sync-Hooks, Engine-Migration v1 → v2), `crates/skra-query` (SQL-Compiler, Executor, Keyset-Pagination, Rollups, FTS5-Suche, Find-Mode- & Quick-Filter-Parser)
- **Referenzen:** [ADR-0002](../adrs/0002-sqlite-data-model-and-migrations.md), [ADR-0004](../adrs/0004-scripting-formulas-and-mobile-efficiency.md), [ADR-0005](../adrs/0005-views-reports-i18n-and-parsing.md), [01-storage-core.md](01-storage-core.md), [Roadmap](../roadmap/roadmap.md)

*(Scope-Abgrenzung: Import/Export aus M2 wird sauber als M2b auf genau derselben `QuerySpec`-IR aufgesetzt, sodass gefilterte/sortierte Exporte keine eigene Abfragelogik duplizieren.)*

---

## 1. Crate-Abhängigkeiten & Verbindungsarchitektur

Strikt azyklischer Abhängigkeitsgraph:

```text
skra-model   (reine Domain-Typen + Query-IR + RollupConfig + Record; 0 DB/UI/FFI-Deps)
    ▲
skra-storage (SQLite-Writer, Migrationen v1→v2, FTS5-Sync, Reader-Pool, Codec-Helper)
    ▲
skra-query   (SQL-Compiler, SQLite-Funktionen/Collation, Executor, Cursor-Codec,
              FTS5-Query-Builder, Find-Mode-/Quick-Filter-Parser, In-Memory-Test-Orakel)
    ▲
skra-cli / skra-ffi / apps/desktop
```

### Verbindliche Schnittstellen-Regeln
1. **Serialisierbare Query-IR in `skra-model::query`:**
   - `QuerySpec`, `FilterExpr`, `Predicate`, `SortClause`, `PaginationSpec`, `AggregateSpec`, `RollupConfig`, `QueryContext` und `Record` liegen in `skra-model` (`Serialize`/`Deserialize`, keine `rusqlite`-Abhängigkeit).
   - `TypeConfig` erhält `#[serde(default)] pub rollup: Option<RollupConfig>`.
   - `skra_storage::Record` wird als Re-Export von `skra_model::Record` beibehalten.
2. **Kein Codec-Duplikat:**
   - `skra-storage` stellt `encode_cell_value`, `decode_sql_value`, `quote_ident` und die FTS5-Konstanten für `skra-query` bereit (`skra-storage` hängt niemals von `skra-query` ab).
3. **Reader-Pools (`Database::with_reader` & `QueryEngine`):**
   - `skra-storage::Database` bietet eine leichtgewichtige Closure-API `Database::with_reader(|conn| ...)` über einen internen Read-Only-Pool (`Mutex<Vec<Connection>>`, max. 4 Reader, automatische Rückgabe bei Autocommit-Zustand) sowie `Database::open_reader()`.
   - `skra-query::QueryEngine` verwaltet einen eigenen dedizierten Read-Only-Verbindungspool (`MAX_QUERY_READERS = 4`), auf dem die Skra-SQLite-Erweiterungen (`skra_contains`, `skra_starts_with`, `skra_ends_with`, `skra_dec_sum`, `skra_dec_avg`, `SKRA_NOCASE`) einmalig pro Verbindung registriert werden, kombiniert mit einem `schema_version`-validierten `CatalogSnapshot`-Cache. Vermeidet 0,5–2 ms Connection-Setup und Page-Cache-Verlust bei jedem Scroll-Frame.
4. **Zero-Dependency `rusqlite`-Features:**
   - `rusqlite 0.44` (`bundled`) kompiliert bereits mit `SQLITE_ENABLE_FTS5`, `SQLITE_ENABLE_JSON1` und `SQLITE_ENABLE_STAT4`.
   - Ergänzt werden nur die drei internen Cargo-Features `hooks` (`progress_handler`), `functions` (Skalar-/Aggregatfunktionen) und `collation` (`SKRA_NOCASE`) — **null neue externe Crates**.

---

## 2. Typisierte Query-IR (`skra-model::query`)

### 2.1 Deterministischer Kontext & Anfrage-Typen
SQLite-Funktionen wie `date('now')` sind in kompiliertem SQL verboten. Zeit- und Locale-Kontext wird immer explizit injiziert:

```rust
pub enum Locale { En, De }

pub struct QueryContext {
    pub now_utc_ms: i64,
    pub local_today: IsoDate,
    pub utc_offset_minutes: i16,
    pub week_start: Weekday, // Monday für De, konfigurierbar für En
    pub locale: Locale,
}

pub struct QuerySpec {
    pub table_id: TableId,
    pub columns: Option<Vec<ColumnId>>, // None = alle aktiven Spalten (physisch + Rollups)
    pub filter: Option<FilterExpr>,
    pub sort: Vec<SortClause>,
    pub pagination: PaginationSpec,
    pub count_mode: CountMode,          // None | Exact | ExactCapped { max }
    pub include_deleted: bool,          // Default: false
    pub include_cell_issues: bool,      // Default: false
}
```

`IsoDate` in `skra-model` wird um ~80 Zeilen reine Kalender-Arithmetik (Howard-Hinnant-Algorithmus, ohne externe Crate) erweitert: `add_days`, `add_months`, `weekday`, `start_of_week`, `end_of_month`.

### 2.2 Filter-AST (`FilterExpr` & `Predicate`)
Unterstützt alle 16 `FieldType`s, Systemspalten (`_id`, `_created_at`, `_updated_at`), Zell-Issues und FTS5:

- **Logik:** `And(Vec<FilterExpr>)`, `Or(Vec<FilterExpr>)`, `Not(Box<FilterExpr>)`, `Predicate(Predicate)`.
- **Universell:** `IsNull`, `IsNotNull`, `IsEmpty` (`NULL`, `''`, `'[]'` oder 0 M:N-Links), `IsNotEmpty`.
- **Text:** `TextEq`, `TextContains`, `TextStartsWith`, `TextEndsWith`, `TextIn` (jeweils `case_sensitive: bool`).
- **Geordnet / Numerisch / Zeitlich:** `Compare { column, op, value }`, `Between { low, high, inclusive_low, inclusive_high }`, `InValues`, `RelativeDate { column, range }`.
- **Boolean:** `BoolIs { column, value }`.
- **Select / MultiSelect:** `SelectEq`, `SelectIn`, `MultiSelectHasAny`, `MultiSelectHasAll`, `MultiSelectExact`.
- **Relationen (1:N & M:N, `Forward` & `Reverse`):** `RelationEq`, `RelationIn`, `RelationHasAll`, `RelationMatches { relation_id, direction, filter }`.
- **Attachments:** `HasAttachments`, `AttachmentCount`, `AttachmentContainsBlob`.
- **JSON:** `JsonPathExists`, `JsonPathEq` (strikt validierter JSONPath `^\$(\.[A-Za-z_][A-Za-z0-9_]*|\[\d+\])*$`).
- **Quarantäne & Soft-Warnings:** `HasIssue { column, severity, kind }` (nutzt `idx_skra_cell_issues_lookup`).
- **Volltext:** `FullTextMatch { query, columns }`.

### 2.3 Verbindliche SQL-Kompilierungs-Invarianten
1. **3-wertige `NOT`-Falle entschärft:** `FilterExpr::Not(inner)` wird **immer** als `NOT COALESCE((<inner>), 0)` kompiliert, damit `NULL`-Zellen bei negierten Filtern (z. B. `-status:archiv`) nicht fälschlich verschwinden.
2. **Unicode-Case-Insensitive ohne ICU-Bloat (und ohne DDL-Kopplung):**
   - Auf Read-Connections registriert `skra-query` die Rust-Funktionen `skra_contains`, `skra_starts_with`, `skra_ends_with` sowie die Collation `SKRA_NOCASE` (ASCII-Fast-Path, Fallback `str::to_lowercase()`).
   - **Verbot:** `COLLATE SKRA_NOCASE` darf **niemals** in physischen Tabellen- oder Index-DDLs gespeichert werden, damit externe SQLite-Tools die Datei jederzeit lesen und schreiben können (ADR-0002).
3. **Exakte `Decimal`-Grenzen bei Skalen-Mismatch:**
   - Filtert der Nutzer auf einer `scale = 2`-Spalte mit `> 10.005`, kompiliert der Compiler mathematisch exakt auf `>= 1001` (und `= 10.005` direkt auf Konstante `0`), statt mit `PrecisionLoss` abzubrechen.
4. **`MultiSelect`-JSON-Filter:**
   - `HasAny` / `HasAll` über `json_each(col)`, `Exact` über kanonisierte (sortierte, deduplizierte) JSON-Gleichheit.
5. **Soft-Delete-Schutz in Relation-Subqueries:**
   - Jede `EXISTS`-Subquery über Relationen/M:N-Join-Tabellen erzwingt `AND target._deleted_at IS NULL` (sowie `AND j._deleted_at IS NULL`).

---

## 3. Sortierung & Keyset-Pagination (`Cursor`)

### 3.1 Deterministische Ordnung
- Bis zu `MAX_SORT_CLAUSES = 8` Sortierklauseln (`Asc`/`Desc`, `NullsFirst`/`NullsLast` — Default: `NullsLast`, optional `case_insensitive` für `Text`).
- Der Compiler hängt deterministisch `_id ASC` als Tie-Breaker an (falls nicht bereits letzter Key).

### 3.2 Exakte Keyset-Prädikate inkl. `NULL`s & gemischter Richtungen
SQLites Tupelvergleich `(c1, c2, _id) > (?1, ?2, ?3)` versagt bei gemischten Richtungen und bei `NULL`-Cursorwerten.

Für effektive Keys $K_0, \dots, K_m$ ($K_m = \text{\_id ASC}$) und Cursorwerte $(v_0, \dots, v_m)$:
- **$EQ_i$:** `e_i IS NULL` (falls $v_i$ null) sonst `e_i [COLLATE SKRA_NOCASE] = ?v_i`.
- **$GT_i$ (Forward `After`):**
  - `NullsFirst` + $v_i$ null → `e_i IS NOT NULL`
  - `NullsFirst` + $v_i$ non-null → `e_i > ?v_i` (`Asc`) bzw. `e_i < ?v_i` (`Desc`)
  - `NullsLast` + $v_i$ null → `FALSE` (nur Ties laufen weiter zu $K_{i+1}$)
  - `NullsLast` + $v_i$ non-null → `(e_i > ?v_i OR e_i IS NULL)` (`Asc`) bzw. `(e_i < ?v_i OR e_i IS NULL)` (`Desc`)

Kompilierung in verschachtelter Horner-Form von $m$ nach $0$:
- $P_m = GT_m$
- $P_i = (EQ_i \text{ AND } P_{i+1})$ falls $GT_i \equiv \text{FALSE}$, sonst $(GT_i \text{ OR } (EQ_i \text{ AND } P_{i+1}))$.

**B-Tree-Seek-Fast-Path:** Sind alle Cursorwerte non-null, richtungsgleich und ohne Collation-Mix (insbesondere Default `_id ASC`), wird direkt `(e0, ..., _id) > (?0, ..., ?id)` emittiert → echter O(log N)-Index-Seek.

**Backward-Pagination (`PageDirection::Backward`):**
Alle Sortierkeys inklusive `_id` werden invertiert (`Asc ↔ Desc`, `NullsFirst ↔ NullsLast`), mit `LIMIT (limit + 1)` abgefragt, `has_more` bestimmt, auf `limit` gekürzt und in Rust umgekehrt.

### 3.3 Signierter Opaker Cursor
- Payload: `{ v: 1, table_id, schema_version, sort_fingerprint: [u8; 8], sort_values, record_id }`.
- Kodierung: JSON + 8-Byte-BLAKE3-Integritätstag → URL-sicheres Base64 (ohne Padding).
- Bei Manipulation, Schema-Änderung (`schema_version`) oder abweichendem `sort_fingerprint` liefert der Executor den typisierten Fehler `QueryError::InvalidCursor` statt stiller Datenlücken.

---

## 4. Gruppierung & Exakte `Decimal`-Aggregationen

### 4.1 `AggregateSpec`
- `group_by`: `0..=4` Klauseln (0 = Tabellen-Footer-Summary; optional `DateBucket`: `Day | Week | Month | Quarter | Year`).
- `aggregates`: `1..=16` Klauseln (`CountRows`, `CountNonEmpty`, `EmptyCount`, `FilledPercent`, `Sum`, `Avg`, `Min`, `Max`).
- Ergebniswerte nutzen ein eigenes typsicheres `AggregateValue`-Enum (`Null`, `Count(u64)`, `Integer(i128)`, `Decimal(Decimal)`, `Float(f64)`, `Date(IsoDate)`, `DateTime(i64)`, `Duration(i64)`, `Text(String)`, `List(Vec<CellValue>)`) — keine `i64`-Überläufe bei Summen.

### 4.2 Exakte `i128`-Aggregatfunktionen in Rust (`#![forbid(unsafe_code)]`)
SQLites `SUM()` läuft bei `i64::MAX` über; `TOTAL()` und `AVG()` konvertieren still in `f64` (Float-Drift).
- **`skra_dec_sum(scaled_i64)`:** Akkumuliert per `checked_add` in `i128` und liefert einen **16-Byte ordnungserhaltenden Big-Endian-`BLOB`**: `(sum as u128 ^ (1u128 << 127)).to_be_bytes()`.
  - Vorteil: SQLites unsigned `memcmp` sortiert und vergleicht diesen `BLOB` in **exakter mathematischer `i128`-Ordnung** (inkl. negativer Zahlen) für `ORDER BY`, `WHERE`, `BETWEEN` und Keyset-Cursor!
- **`skra_dec_avg(scaled_i64)`:** Akkumuliert `(sum: i128, count: i128)` und liefert exakte **Half-to-Even-Rundung** im selben 16-Byte-`BLOB`-Format.
- **`FilledPercent`:** Aus `(non_empty, total)` in Rust exakt als `Decimal` (Skala 2, `0.00..=100.00`) berechnet.

---

## 5. Rollups (`FieldType::Rollup`) & Relation-Lookup

```rust
pub enum RelationDirection { Forward, Reverse }

pub enum RollupAgg {
    Count, CountNonEmpty, Sum, Avg, Min, Max,
    LookupSingle, LookupList, // max. 50 Werte geordnet nach _sort_order / _id
}

pub struct RollupConfig {
    pub relation_id: RelationId,
    pub direction: RelationDirection,
    pub target_column_id: Option<ColumnId>,
    pub agg: RollupAgg,
    pub filter: Option<Box<FilterExpr>>,
}
```

- **Speicherung:** Die physische `ANY`-Spalte aus M1 bleibt in M2 `NULL`; Rollups werden zur Abfragezeit konsistent berechnet (keine Cache-Invalidierungs-Bugs bei Writes/Undo).
- **Validierung (`schema_ops` & `SqlCompiler`):** Relation muss aktiv sein und zur Tabelle/Richtung passen; Zielspalte darf in M2 selbst kein `Rollup` oder `Formula` sein (Ketten-Tiefe 1; mehrstufige DAGs gehören in M3).
- **Zweistufige SQL-Kompilierung:**
  - **Modus A (nur Projektion — 95 % aller Scroll-Frames):** *Late Materialization* — zuerst paginierte Basiszeilen in CTE `_page` (`<= 501` Zeilen), danach korrelierte Subqueries über die vorhandenen FK-/M:N-Indizes → **O(page_size × log N)**.
  - **Modus B (Rollup in `WHERE`, `ORDER BY` oder `GROUP BY`):** Voraggregierte CTE `_rollup_k` gruppiert nach Parent-`_id` + `LEFT JOIN` (mit `COALESCE(..., 0)` für `Count`/`CountNonEmpty`).
  - Bei `WHERE`-Vergleichen gegen `Sum`/`Avg`-Rollups kodiert der Compiler die Filtergrenze ins identische 16-Byte-`i128`-`BLOB`-Format.

---

## 6. Volltextsuche (FTS5) & Engine-Migration v1 → v2

### 6.1 Architektur-Entscheidung: Einheitlicher zeilengranularer Index
Ein gemeinsamer FTS5-Index `_skra_fts` + Rowid-Mapping `_skra_fts_map` schlägt Pro-Tabelle-FTS5 (komplexe Rebuild-Kopplung, keine globale BM25-Rangfolge) und zellgranulares FTS5 (Cross-Column-AND bricht):

```sql
CREATE TABLE _skra_fts_map (
    fts_rowid INTEGER PRIMARY KEY AUTOINCREMENT,
    table_id  BLOB NOT NULL CHECK(length(table_id) = 16),
    record_id BLOB NOT NULL CHECK(length(record_id) = 16),
    UNIQUE(table_id, record_id)
) STRICT;
CREATE INDEX idx_skra_fts_map_table ON _skra_fts_map(table_id);

CREATE VIRTUAL TABLE _skra_fts USING fts5(
    table_tok,   -- 32-Zeichen Hex der TableId (einzelnes Token)
    body,        -- aktive Suchtexte + aufgelöste Select-Option-Labels
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '2 3'
);
```

- **Global (`Ctrl+K`):** `WHERE _skra_fts MATCH 'body:(...)' ORDER BY bm25(_skra_fts, 0.0, 1.0) ASC` (Gewicht `0.0` auf `table_tok`, `snippet(_skra_fts, 1, ...)` nur über `body`).
- **Tabellenbezogen:** `WHERE _skra_fts MATCH 'table_tok:<hex32> AND body:(...)'` — native Posting-List-Schnittmenge.
- **Spaltenbegrenzt (`columns: Some(cols)`):** `_skra_fts` dient als schneller O(log N)-Kandidatenfilter, gefolgt von exakter Prüfung per `skra_contains` auf den gewünschten Spalten (keine False Positives).
- **Synchronisation in `skra-storage` (Rust-Hooks, keine SQLite-Trigger):**
  - Trigger können keine Select-Option-Labels aus `_skra_columns.type_config_json` auflösen und brechen bei 12-Step-Rebuilds.
  - Alle Mutationen (`insert`, `update`, `soft_delete` inkl. Kaskaden, `restore`, `undo`/`redo`, `archive`/`restore`/`purge` von Tabellen/Spalten, `ChangeColumnType`, Select-Label-Änderungen) aktualisieren `_skra_fts_map` + `_skra_fts` atomar in derselben `BEGIN IMMEDIATE`-Transaktion über O(log N)-`rowid`-Lookups.
- **Engine-Migration v1 → v2 (`bundle.rs`):**
  - `CATALOG_SCHEMA_VERSION` wird auf `2` angehoben. Bestehende v1-Datenbanken erhalten beim Öffnen automatisch ein Online-Backup, die neuen FTS5-Tabellen, vollständigen Backfill aller aktiven Records, `PRAGMA user_version = 2` und `integrity_check`.
- **`verify.rs`-Erweiterung:**
  - Prüft FTS5-Parität (`COUNT(_skra_fts) == COUNT(_skra_fts_map) == aktive Records in aktiven Tabellen`) sowie SQLites eingebautes `INSERT INTO _skra_fts(_skra_fts) VALUES('integrity-check')` (auf beschreibbarer bzw. dedizierter Prüfverbindung) und ignoriert FTS5-Shadow-Tabellen (`_skra_fts_*`).
- **Sicheres FTS5-Query-Escaping (`skra-query`):**
  - Nutzereingaben werden tokenisiert, `"` zu `""` verdoppelt, Steuerzeichen entfernt und immer in `body:(...)` gekapselt — keine `table_tok:`-Injection, keine FTS5-Syntaxfehler.

---

## 7. Find Mode & Deterministischer Quick-Filter-Parser (ADR-0005)

Reiner Rust-Parser in `skra-query::parser` (`Locale::En` & `Locale::De`, null LLM):

- **Syntax:**
  - Feld-Operatoren: `feld:wert`, `feld:>100`, `feld>=100,50`, `feld:10..50`, `feld:"mit leerzeichen"`, `"Anzeigename":wert`.
  - Negation & Logik: `-feld:wert`, `-begriff`, `NOT (...)`, `OR`/`ODER`, implizites `AND`, Klammern `(...)`.
  - Meta-Prädikate: `has:issue`/`hat:problem`, `has:quarantine`/`hat:quarantäne`, `has:warning`/`hat:warnung`, `feld:empty`/`feld:leer`/`feld:!`, `created:`/`erstellt:`, `updated:`/`geändert:`.
  - Locale-Werte: DE-Dezimalzahlen (`1.234,56`), DE/EN-Daten (`DD.MM.YYYY`, `DD.MM.`, `MM/DD/YYYY`, ISO), relative Daten (`today`/`heute`, `this week`/`diese woche`, `next 7 days`/`nächste 7 tage`, `in 3 monaten`, `+7d`/`+7t`, `heute+7d`).
  - Freitext: ungebundene Wörter und `"Phrasen"` werden automatisch zu `Predicate::FullTextMatch` zusammengefasst und mit strukturierten Prädikaten per `AND` verknüpft.
- **UI-Ausgabe (`ParsedQuery`):**
  - Liefert neben `Option<FilterExpr>` UTF-8-sichere `HighlightSpan`s, `ResolvedChip`s (für die verbindlichen ADR-0005-Vorschau-Chips wie `fällig:diese woche` → `28.12.2026 – 03.01.2027`) und typsichere `ParseHint`s (`UnknownField`, `AmbiguousSelectOption`, `InvalidValueForType`, `UnclosedQuote`).
- **Find Mode ("Query by Form"):**
  - `FindFormRequest { table_id, rows: Vec<FindFormRow> }` mit `omit: bool` und `criteria: BTreeMap<ColumnId, String>`.
  - Nutzt denselben Feld-Kriteriums-Parser (`>500`, `10..50`, `heute..+7d`, `!`, `*`); positive Zeilen kombinieren per `OR`, `omit`-Zeilen schränken per `AND NOT (...)` ein.

---

## 8. Sicherheit, Ressourcen-Limits & Abbruch (ADR-0004)

- **Zero SQL Injection:** 100 % gebundene `?N`-Parameter; alle physischen Namen ausschließlich aus `CatalogSnapshot` und validiert gegen `^[tcr]_[0-9a-f]{32}$` + `quote_ident`.
- **Harte Compile-Limits (vor SQLite-Aufruf geprüft):**
  - `MAX_PAGE_SIZE = 500`, `MAX_FILTER_DEPTH = 16`, `MAX_FILTER_NODES = 256`, `MAX_IN_LIST_LEN = 500`, `MAX_SORT_CLAUSES = 8`, `MAX_GROUP_BY_COLS = 4`, `MAX_AGGREGATES = 16`, `MAX_RELATION_DEPTH = 3`, `MAX_ROLLUPS_PER_QUERY = 16`, `MAX_SQL_PARAMS = 900`, `MAX_QUERY_INPUT_BYTES = 4096`.
- **Kooperativer Abbruch & Timeout (`QueryCancelToken`):**
  - `QueryCancelToken(Arc<AtomicBool>)` + Deadline via `conn.progress_handler(2_000, ...)` mit verpflichtendem RAII-Drop-Guard zum Deregistrieren vor Pool-Rückgabe. Default-Timeout für interaktive Queries: `2_000 ms`.

---

## 9. Verifikations- & Benchmark-Strategie

1. **In-Memory-Referenz-Orakel (`proptest`):** Reiner Rust-Evaluator ohne SQL gegen den echten SQLite-Compiler/Executor über zufällige Schemata, `NULL`s (~30 %), deutsche Umlaute, SQL-Sonderzeichen, `Decimal`-Skalen, Relationen, Rollups, Forward-/Backward-Cursor und `GroupBy`-Summen — bitgenaue Parität.
2. **Parser-Property- & Fuzz-Tests:** Beliebiges UTF-8, gültige Span-Offsets, Schaltjahre und Jahreswechsel.
3. **FTS5-Migrations- & Sync-Tests:** v1→v2-Upgrade mit Online-Backup, vollständige Parität über CRUD, Kaskaden, Typwechsel, Select-Label-Renames und Undo/Redo.
4. **Criterion-Benchmarks (10k / 100k Zeilen):**
   - Keyset-Scroll 100k (`_id ASC`): `< 1 ms` / 100er-Seite.
   - Globale FTS5-Suche 100k: `< 50 ms` (ADR-0005-Gate).
   - Rollup-Viewport (10k Parents / 100k Children): `< 5 ms` / 100er-Seite.
   - `GroupBy` + `skra_dec_sum` über 100k Zeilen: `< 30 ms`.
   - Quick-Filter-Parser (DE/EN): `< 50 µs`.
