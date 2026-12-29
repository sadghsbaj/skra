# Architektur-Spezifikation 03: Scripting-Sandbox, Formel-DAG & `.d.ts`-Codegen (M2b)

- **Status:** Implemented (Engine v4)
- **Datum:** 2026-12-29
- **Bezug:** [ADR-0002](../adrs/0002-sqlite-data-model-and-migrations.md), [ADR-0004](../adrs/0004-scripting-formulas-and-mobile-efficiency.md), [01-storage-core.md](01-storage-core.md), [02-query-engine.md](02-query-engine.md)

---

## 1. Ziele & Nicht-Ziele

### Ziele
1. **Standard-JavaScript-Sandbox (`skra-script`):** Sichere Ausführung von Formeln (Stufe 1) und transaktionalen Action-Skripten / Triggern (Stufe 2) über QuickJS-ng (`rquickjs` v0.15, MIT-Lizenz) hinter einem austauschbaren `ScriptRuntime`-Trait.
2. **Soundness by Construction für den Formel-DAG:** Statische Abhängigkeitsanalyse + **Laufzeit-Projektion** (das `row`-Objekt enthält zur Laufzeit ausschließlich die statisch deklarierten Abhängigkeiten) garantieren, dass materialisierte Formeln niemals stillschweigend veralten.
3. **Null Float-Drift bei Finanzformeln:** Eingebauter, unveränderlicher `dec(...)`-Typ in JS, direkt gestützt auf `skra_model::Decimal` (`i128`-Arithmetik).
4. **Materialisiert vs. Volatil:** Deterministische Formeln schreiben typisiert in ihre physische SQLite-Spalte → sofort nutzbar in `skra-query` (`WHERE`, `ORDER BY`, Keyset-Pagination, `GROUP BY`, `Rollup`, FTS5) mit **0 JS beim Scrollen**. Volatile Formeln (`today()`, `now()`, `Math.random()`) werden ausschließlich on-demand für die sichtbare Viewport-Page ausgewertet.
5. **Datenintegrität vor Formel-Fehlern:** Ein Laufzeitfehler in einer Formel blockiert **niemals** das Speichern echter Nutzerdaten — die Formelzelle wird auf `NULL` gesetzt und der strukturierte Fehler als `IssueKind::FormulaError` (`Warning`) in `_skra_cell_issues` protokolliert.
6. **Deterministischer `.d.ts`-Codegen:** Automatisch generierte TypeScript-Definitionen aus jedem `CatalogSnapshot` (`skra schema types`).

### Explizite Nicht-Ziele in M2b
- Keine Stufe-3-Netzwerk-/HTTP-/BYOK-Capabilities (bleibt strikt deaktiviert bis späterer Milestone).
- Kein nativer Rust-Expression-Fast-Path (Single-Semantic-Engine QuickJS-ng; Fast-Path erst datengetrieben, falls Benchmarks echte Hotspots zeigen).
- Keine Mehr-Hop-Formelketten über mehr als 1 Relation (1-Hop-Relationen direkt unterstützt; mehrstufige Aggregationen laufen über komponierbare Rollups/Formeln).

---

## 2. Crate-Abhängigkeitsgraph (zyklenfrei)

```text
skra-model          (FormulaConfig, FormulaResultType, FormulaDep, ScriptDef, IssueKind::FormulaError)
    ▲
    ├── skra-script (rquickjs / QuickJS-ng, Sandbox, Decimal-Bridge, Analyzer, FormulaDag,
    │                .d.ts-Codegen, ActionRunner mit ScriptDbHost-Trait — KEIN SQLite-Dep!)
    │       ▲
    ├── skra-storage (v2→v3 Migration `_skra_scripts`, Formel-Validierung, Materialisierung,
    │       ▲         inkrementeller DAG-Recalc, Schema-Guards, transaktionale Action-/Trigger-Ausführung)
    │       │
    └── skra-query   (SQL-Support für materialisierte Formeln + Viewport-Eval für volatile Formeln)
            ▲
        skra-cli     (`skra schema types <db_dir> [--out <file>]`)
```

**Warum diese Schichtung entscheidend ist:**
- `skra-script` hängt weder von `rusqlite` noch von `skra-storage` ab → isolierte Unit-/Fuzz-/Mutation-Tests der Sandbox in Millisekunden.
- Action-Skripte (`db.*`) sprechen über einen schmalen Host-Trait (`ScriptDbHost`) mit `skra-storage` / `skra-query`, ohne zirkuläre Crate-Abhängigkeiten einzuführen.
- `rquickjs` wird ohne `parallel` (experimentell) und ohne `bindgen` (Prebuilt-Bindings für Linux/Windows/macOS/Android) eingebunden; unser eigener Rust-Code bleibt strikt `#![forbid(unsafe_code)]`.

---

## 3. Domain-Modell-Erweiterungen (`skra-model`)

### 3.1 `FormulaConfig` & `FormulaResultType`

```rust
/// Concrete scalar/JSON storage type produced by a Formula column.
/// Required so materialized formulas map cleanly to typed SQLite encoding,
/// `ORDER BY`, keyset cursors, `Decimal` aggregates, and `.d.ts` output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormulaResultType {
    Text,
    Integer,
    Decimal,
    Float,
    Boolean,
    Date,
    DateTime,
    Duration,
    Json,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FormulaDep {
    /// Dependency on a column in the same table (`row.<api_name>`).
    LocalColumn { column_id: ColumnId },
    /// Dependency on a 1-hop related table column (`row.<rel>.<col>` or `rel.<rel>`).
    RelationColumn {
        relation_id: RelationId,
        direction: RelationDirection,
        remote_table_id: TableId,
        remote_column_id: Option<ColumnId>, // None => depends on link existence/count
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormulaConfig {
    /// JavaScript expression source (evaluated in strict mode).
    pub source: String,
    /// Declared result type (determines SQLite encoding & query operators).
    pub result_type: FormulaResultType,
    /// Decimal scale (`0..=6`, default `4` via `DEFAULT_DECIMAL_SCALE`) when `result_type == FormulaResultType::Decimal`.
    #[serde(default = "default_decimal_scale")]
    pub decimal_scale: u8,
    /// Computed by static analyzer (`true` => never materialized, viewport-only).
    #[serde(default)]
    pub volatile: bool,
    /// Resolved dependency edges persisted in catalog for O(1) schema guards & DAG lookup.
    #[serde(default)]
    pub dependencies: Vec<FormulaDep>,
}
```

- `TypeConfig` erhält `#[serde(default)] pub formula: Option<FormulaConfig>` (das bestehende `formula_source: Option<String>` bleibt aus Rückwärtskompatibilität erhalten oder wird beim Lesen sauber gemappt).
- `IssueKind` erhält `FormulaError` (`"formula_error"`).

### 3.2 Persistierte Skripte & Trigger (`_skra_scripts`)

```rust
pub struct ScriptId(Uuid); // UUIDv7, analog zu TableId / ColumnId

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptKind {
    Action,  // Manuell / per Button / CLI ausgelöst
    Trigger, // Automatisch bei Record-Mutation ausgelöst
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerEvent {
    AfterInsert,
    AfterUpdate,
    AfterSoftDelete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptTrust {
    Trusted,
    Untrusted, // Default für importierte .skra-Vorlagen; Ausführung wird blockiert bis Freigabe
}
```

- `CatalogSnapshot` wird um `#[serde(default)] pub scripts: Vec<ScriptDef>` erweitert.
- `SchemaOp` erhält `CreateScript`, `UpdateScript`, `ArchiveScript`, `SetScriptTrust`.
- `SchemaImpactReport` erhält `#[serde(default)] pub affected_formulas: Vec<ColumnId>` und `#[serde(default)] pub affected_scripts: Vec<ScriptId>`.

---

## 4. QuickJS-ng Sandbox & Härtung (`skra-script::sandbox`)

### 4.1 Ressourcenbudgets & Lifecycle
| Profil | Memory Limit | Stack Limit | Timeout | Context-Reuse |
| :--- | :--- | :--- | :--- | :--- |
| **Stufe 1 (Formeln)** | 4 MiB | 256 KiB | 50 ms | Gehärteter Thread-Local-Pool (mit gefrorenen Primordials) |
| **Stufe 2 (Actions / Trigger)** | 32 MiB | 512 KiB | 2.000 ms | Frischer `Context` pro Ausführung (100 % Isolation) |

- **Interrupt-Handler:** Prüft sowohl `Instant`-Deadline als auch einen kooperativen `ScriptCancelToken` (`Arc<AtomicBool>`). Endlosschleifen (`while (true) {}`) brechen deterministisch mit `ScriptError::Timeout` bzw. `ScriptError::Cancelled` ab.
- **Poisoning-Schutz:** Tritt `MemoryLimitExceeded`, `Timeout` oder `Cancelled` in einem gepoolten Runtime-Slot auf, wird diese `Runtime` sofort verworfen und beim nächsten Aufruf sauber neu initialisiert.
- **Bytecode-Cache:** Geprüfte Formeln werden einmalig in QuickJS-Bytecode (`Vec<u8>`) kompiliert und in einem begrenzten LRU-Cache (z. B. 256 Einträge, Key = BLAKE3-Hash der Quelle) gehalten.

### 4.2 Default-Deny & Prototype-Pollution-Schutz
Beim Initialisieren jedes Sandbox-Contexts laufen verbindlich folgende Härtungsschritte:
1. Kein Laden von QuickJS-`std`-/`os`-Modulen, kein `fetch`, kein `setTimeout`, kein `WebAssembly`, kein `SharedArrayBuffer`.
2. Entfernung bzw. Neutralisierung dynamischer Code-Ausführung:
   - `delete globalThis.eval`
   - Überschreiben von `Function.prototype.constructor` sowie den Konstruktoren von `AsyncFunction`, `GeneratorFunction` und `AsyncGeneratorFunction` auf eine werfende Guard-Funktion (`"dynamic code evaluation is disabled in Skra sandbox"`).
3. **Deep Freeze aller Primordials** (für gepoolte Formel-Contexts): `Object.prototype`, `Array.prototype`, `String.prototype`, `Number.prototype`, `Boolean.prototype`, `Date.prototype`, `RegExp.prototype`, `Map.prototype`, `Set.prototype`, `Math`, `JSON`, `Function.prototype` sowie alle eingebauten `skra`/`dec`/`date`-Helper werden eingefroren.
4. Jede Formel läuft in `"use strict"`-Funktion `(function(row, rel, ctx) { "use strict"; return (<expr>); })`.

---

## 5. Typ-Brücke & eingebaute Standardbibliothek (`skra-script::bridge`)

### 5.1 `CellValue <-> JS`-Abbildung
| Skra `CellValue` | JS-Eingangswert | JS-Rückgabe -> `FormulaResultType` |
| :--- | :--- | :--- |
| `Null` | `null` | `null` / `undefined` -> `CellValue::Null` |
| `Text` | `string` | `string` (oder `Decimal.toString()` / Zahl -> String) |
| `Integer` | `number` (safe int) oder `BigInt` (`|n| > 2^53 - 1`) | Finite Ganzzahl / `BigInt` im `i64`-Bereich |
| `Decimal` | **`SkraDecimal`-Objekt** (plus `.toNumber()` / `.toString()`) | `SkraDecimal`, kanonischer Decimal-String, oder finite Zahl (exakt auf `decimal_scale` gerundet, Half-to-Even) |
| `Float` | `number` | Finite `number` (`NaN`/`Infinity` -> `FormulaError`) |
| `Boolean` | `boolean` | `boolean` |
| `Date` | ISO-String `"YYYY-MM-DD"` | Gültiger ISO-String `"YYYY-MM-DD"` |
| `DateTime` | `number` (UTC-ms) | Ganzzahlige UTC-ms oder `Date`-Objekt (`.getTime()`) |
| `Duration` | `number` (ms) | Ganzzahlige ms (`i64`) |
| `SingleSelect` | Option-ID `string` | `string` |
| `MultiSelect` | `string[]` (eingefroren) | `Json` / `Text` |
| `Json` | Geklontes JS-Objekt/Array (eingefroren) | JSON-serialisierbarer Wert (Zyklus-/Größenlimit 256 KiB) |

### 5.2 Eingebaute Sandbox-Helper (global eingefroren)
- **`dec(v)`:** Erzeugt ein unveränderliches `SkraDecimal` (backed by Rust `skra_model::Decimal`, exakte `i128`-Arithmetik):
  - `.add(x)`, `.sub(x)`, `.mul(x)`, `.div(x, scale?)` (Banker's Rounding / Half-to-Even), `.round(scale)`, `.abs()`, `.neg()`, `.cmp(x)`, `.eq(x)`, `.gt(x)`, `.gte(x)`, `.lt(x)`, `.lte(x)`, `.isZero()`, `.toNumber()`, `.toString()`.
- **Datums-Helper (deterministisch über `QueryContext`):**
  - `today()` → `ctx.local_today` (`"YYYY-MM-DD"`, markiert Formel automatisch als **`volatile`**!).
  - `now()` → `ctx.now_ms` (UTC-ms, markiert Formel automatisch als **`volatile`**!).
  - `dateAdd(isoDate, days)` / `dateAddMonths(isoDate, months)` / `dateDiffDays(a, b)` → rein deterministisch über `skra_model::IsoDate` (nicht volatil!).
- **Hilfsfunktionen:** `coalesce(...args)`, `clamp(val, min, max)`, `round(num, digits)`.

---

## 6. Statische Analyse, Soundness & Formel-DAG (`analyzer.rs` + `dag.rs`)

### 6.1 Statischer JS-Lexer & Abhängigkeits-Extraktor
Ein dedizierter, UTF-8-sicherer JS-Lexer (zero extra heavy parser deps) überspringt sauber `//`-Kommentare, `/* ... */`-Kommentare, `'...'`/`"..."`-Strings (mit Escapes), Regex-Literale und analysiert Ausdrücke innerhalb von Template-Literalen `` `${...}` `` rekursiv.

Erkannte Zugriffsmuster:
1. `row.<api_name>` und `row["<api_name>"]` / `row['<api_name>']` → `FormulaDep::LocalColumn` (oder `RelationColumn` bei Forward-1:N `row.<rel_api>.<col_api>`).
2. Destructuring: `const { a, b: alias } = row` → `FormulaDep::LocalColumn` für `a` und `b`.
3. Reverse-1:N / M:N-Relationen: `rel.<rel_api_name>` (oder `rel["<rel_api_name>"]`) → `FormulaDep::RelationColumn`.
4. **Dynamische / opake `row`- und `rel`-Zugriffe verboten:** `row[expr]` / `rel[expr]` (nicht-statischer Key), `{ ...row }`, `Object.keys(row)` oder Weitergabe des rohen `row`-/`rel`-Identifikators an beliebige Funktionen werden beim Speichern mit `FormulaError::DynamicAccessNotAllowed { ident, detail }` abgewiesen.
5. **Volatilitätserkennung:** Aufrufe von `today()`, `now()`, `Date.now()`, `Math.random()`, `new Date()` (ohne Argumente) setzen `volatile = true`.
6. **Syntax- & Compile-Prüfung:** Anschließend kompiliert QuickJS-ng die Formel sofort zu Bytecode — Syntaxfehler werden bereits bei `AddColumn`/`UpdateColumnConfig` abgewiesen, nie erst beim Lesen.

### 6.2 Soundness-Garantie zur Laufzeit
Bei der Auswertung erhält `row` **ausschließlich die Properties aus `FormulaConfig::dependencies`** (und `rel` ausschließlich die deklarierten Relationen, gedeckelt auf `MAX_FORMULA_REL_ROWS = 1_000` Zeilen pro Relation). Eine vergessene Abhängigkeit ist damit strukturell unmöglich.

### 6.3 Formel-DAG & Zyklenerkennung
- `FormulaDag::from_catalog(&CatalogSnapshot)` baut den gerichteten Graphen über alle aktiven `FieldType::Formula`-Spalten (sowohl Intra-Table als auch 1-Hop Cross-Table).
- **Kahn-Algorithmus:** Erkennt Zyklen (`A → B → A` sowie Cross-Table-Zyklen `T1.f1 → T2.f2 → T1.f1`) beim Speichern und liefert den exakten Zykluspfad zurück (`FormulaError::CycleDetected`).
- **Inkrementeller Recalc:** `affected_local_formulas_topo(table_id, changed_cols)` liefert exakt die transitiv abhängigen, nicht-volatilen Formelspalten in topologischer Reihenfolge.

---

## 7. Storage- & Query-Integration

### 7.1 Engine-Migration v2 → v3 (`skra-storage`)
- `CATALOG_SCHEMA_VERSION` wird von `2` auf `3` erhöht.
- Automatisches Online-Backup vor Upgrade; Read-Only-Öffnen alter v1/v2-Bundles bleibt ohne Mutation möglich (Scripts-Liste wird bei `< v3` als leer behandelt).
- Neue Systemtabelle `_skra_scripts`:
  ```sql
  CREATE TABLE IF NOT EXISTS _skra_scripts (
      script_id BLOB PRIMARY KEY,
      table_id BLOB,
      api_name TEXT NOT NULL,
      display_name TEXT NOT NULL,
      kind TEXT NOT NULL CHECK (kind IN ('action', 'trigger')),
      trigger_event TEXT CHECK (trigger_event IS NULL OR trigger_event IN ('after_insert', 'after_update', 'after_soft_delete')),
      source TEXT NOT NULL,
      trust_state TEXT NOT NULL CHECK (trust_state IN ('trusted', 'untrusted')),
      enabled INTEGER NOT NULL DEFAULT 1,
      created_at INTEGER NOT NULL,
      updated_at INTEGER NOT NULL,
      archived_at INTEGER,
      FOREIGN KEY (table_id) REFERENCES _skra_tables(table_id)
  ) STRICT;
  ```
- `_skra_cell_issues`: `issue_kind`-CHECK-Constraint wird für `formula_error` erweitert (oder in Migration v2→v3 sauber via 12-Step-Rebuild der kleinen Systemtabelle aktualisiert).

### 7.2 Lebenszyklus materialisierter Formeln (`skra-storage`)
- **Direkte Schreibzugriffe blockieren:** `InsertRecord` / `UpdateRecord` lehnen explizite Nutzerwerte in `FieldType::Formula`-Spalten mit `StorageError::InvalidState { code: "formula_column_read_only" }` ab.
- **Anlegen / Ändern (`AddColumn` / `UpdateColumnConfig`):**
  1. Statische Analyse + QuickJS-Bytecode-Check + DAG-Zyklusprüfung.
  2. Falls `!volatile`: Backfill aller aktiven Zeilen in topologischer Reihenfolge (inkl. transitiv abhängiger Formeln) + FTS5-Update.
  3. Laufzeitfehler einer Zeile → Zelle = `NULL`, Eintrag in `_skra_cell_issues` (`issue_kind = 'formula_error'`, `severity = 'warning'`, `details_json` mit Fehlermeldung).
- **Record-Mutationen (`Insert`, `Update`, `Restore`, `Link`, `Unlink`, `SoftDelete`):**
  - Berechnen nur die über den DAG betroffenen materialisierten Formelspalten (lokal + 1-Hop Cross-Table, gedeckelt durch `MAX_CASCADE_RECALC_ROWS = 5_000`) innerhalb derselben SQLite-Transaktion.
  - Die materialisierten Zelländerungen werden im Undo-Snapshot der Transaktion mitgesichert → `Undo`/`Redo` stellen exakte Vorwerte + Issues ohne erneuten JS-Lauf wieder her.
- **Schema-Guards & `preview_schema_op`:**
  - `ArchiveColumn`, `ArchiveTable`, `ArchiveRelation`, `RenameColumnApi`, `ChangeColumnType` prüfen aktive Formelabhängigkeiten:
    - Destruktive Ops (`ArchiveColumn`/`ArchiveTable`/`ArchiveRelation`) auf aktiv referenzierte Ziele werden geblockt (`column_referenced_by_formula` / `relation_referenced_by_formula` / `table_referenced_by_formula`), analog zu unseren Rollup-Guards.
    - `RenameColumnApi` meldet betroffene Formeln im `SchemaImpactReport.affected_formulas` und blockt, solange Formeln noch auf den alten `api_name` verweisen (oder erst nach Formel-Update).

### 7.3 `skra-query`-Integration
- **Materialisierte Formeln (`!volatile`):**
  - Werden in `compiler/filter.rs`, `compiler/keyset.rs`, `compiler/aggregate.rs` und `compiler/rollup.rs` anhand ihres `FormulaConfig.result_type` (+ `decimal_scale`) exakt wie native physische Spalten behandelt!
  - Volle Unterstützung für `WHERE`, `ORDER BY`, Keyset-Pagination, `GROUP BY`, `SUM`/`AVG`/`MIN`/`MAX`, `DateBucket`, `Rollup` und FTS5.
- **Volatile Formeln (`volatile == true`):**
  - Im SQL-Compiler für `WHERE`, `ORDER BY`, `GROUP BY` und `Rollup` sauber mit `QueryError::IncompatiblePredicate` abgewiesen (weil sie keinen konsistenten Indexwert in SQLite besitzen).
  - In `QueryEngine::query_page` werden projizierte volatile Formelspalten nach dem Keyset-Fetch (maximal `effective_limit <= 500` Zeilen) über `skra-script` mit dem übergebenen `QueryContext` ausgewertet und direkt in `QueryRow.record.values` (bzw. bei Fehler `CellValue::Null` + transientes Issue) eingetragen.

### 7.4 Stufe-2 Action-Skripte & Trigger
- `Database::run_action_script(script_id, input, qctx, cancel_token)`:
  - Prüft `trust_state == ScriptTrust::Trusted` (sonst `StorageError::Script(ScriptError::UntrustedScript)`).
  - Öffnet eine atomare SQLite-Transaktion (gemeinsame `TxId` im Undo-Log!).
  - Stellt im JS-Context `db.get(tableApi, id)`, `db.insert(tableApi, values)`, `db.update(tableApi, id, patch)`, `db.softDelete(tableApi, id)` und `input` bereit (mit `MAX_SCRIPT_OPS_PER_RUN = 500`).
  - Bei JS-Fehler, Timeout, OOM oder Hard-Constraint-Verletzung erfolgt ein vollständiger `ROLLBACK` — null halbe Zustände!
- **Trigger (`AfterInsert`, `AfterUpdate`, `AfterSoftDelete`):**
  - Laufen innerhalb derselben Transaktion mit einem `trigger_depth`-Zähler; bei `trigger_depth >= MAX_TRIGGER_DEPTH (8)` sofortiger Abbruch + `ROLLBACK` (`StorageError::Script(ScriptError::TriggerReentrancyExceeded { max_depth })`).

---

## 8. Deterministischer `.d.ts`-Codegen (`skra-script::codegen` + `skra-cli`)

- Sortiert Tabellen, Spalten, Select-Optionen und Relationen deterministisch nach `api_name` (damit `.d.ts`-Diffs reproduzierbar bleiben).
- Erzeugt pro aktiver Tabelle vier klar getrennte Interfaces:
  - `export interface <PascalApiName>Row { readonly _id: RecordId; ... }` — read-only Formel-`row`-Ansicht (`SkraDecimal` für `Decimal`, aktive 1:N-Relationen auf Ziel-`*Row` aufgelöst, ohne `Rollup`/`RelationManyToMany`, exakte String-Literal-Unions für `SingleSelect` und `MultiSelect`, `IsoDate` für `Date`).
  - `export interface <PascalApiName>Record { readonly _id: RecordId; ... }` — Stage-2 `db.get()`-JSON-Rückgabeformat (`Decimal` als `string`, `Relation1ToN` als `RecordId`).
  - `export interface <PascalApiName>Write { ... }` — Stage-2 `db.insert()`/`db.update()`-Schreib-Payload (optionale Felder, `Decimal` als `string | number`, ohne `Formula`/`Rollup`/`RelationManyToMany`).
  - `export interface <PascalApiName>Relations { ... }` — typisierte 1-Hop-Relationen für `rel.*`.
- Erzeugt globale Maps `export interface SkraTableMap` (`api_name -> <PascalApiName>Record`) und `export interface SkraWriteMap` (`api_name -> <PascalApiName>Write`) für `SkraDbHost` (`get`, `insert`, `update`, `softDelete`).
- Vollständige Deklaration der Sandbox-Globals (`dec`, `today`, `now`, `dateAdd`, `dateAddMonths`, `dateDiffDays`, `coalesce`, `clamp`, `round`, `FormulaContext`, `SkraDbHost`).
- CLI-Command (strictly read-only):
  - `skra schema types <db_dir> [--out <path>]`

---

## 9. Verifikation, Sicherheit & Performance-Ziele

- **Sandbox-Escape-Suite:** Endlosschleifen, OOM (`new Array(1e8)`, `"x".repeat(1e8)`), Stack-Overflow, `eval("1")`, `(() => {}).constructor("return 1")()`, Prototype-Pollution-Versuche zwischen zwei Läufen, Untrusted-Script-Sperre, Trigger-Endlosschleife (Tiefe > 8).
- **Orakel- & Property-Tests:** `Decimal`-JS-Arithmetik gegen Rust-`Decimal`-Orakel (`proptest`); zufällige DAG-Topologien (inkl. Zyklen & Cross-Table-Updates) gegen naiven Full-Recompute-Orakel.
- **Benchmarks (`cargo bench -p skra-script`):**
  - Prekompilierte Formel-Auswertung (1.000 Zeilen Batch): `< 15 ms`
  - Inkrementeller DAG-Recalc (1 Zelländerung mit 5 abhängigen Formeln): `< 1 ms`
  - `.d.ts`-Generierung (50 Tabellen, 500 Spalten): `< 5 ms`
- **Modulgrößen-Limit:** Jede neue Datei strikt im Zielbereich 300–850 Zeilen (`cargo xtask file-sizes` grün).
