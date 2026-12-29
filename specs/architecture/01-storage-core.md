# Architecture Spec 01: Storage Core (`skra-model` & `skra-storage`)

- **Status:** Implemented (Engine v4)
- **Datum:** 2026-12-29
- **Bezug:** [ADR-0001](../adrs/0001-stack-monorepo-and-rendering.md), [ADR-0002](../adrs/0002-sqlite-data-model-and-migrations.md), [ADR-0003](../adrs/0003-sync-and-encryption.md), [ADR-0005](../adrs/0005-views-reports-i18n-and-parsing.md)

Dieses Dokument definiert das exakte On-Disk-Format, das SQLite-Katalog- und Tabellen-Schema, die Datentyp-Codierung, die atomare Migrations-Engine, den Command-/Undo-/OpLog-Layer sowie die Invarianten für Milestone 1 (`M1`).

---

## 1. Ordner-Bundle & Crash-sichere I/O

```text
<db-dir>/
├── manifest.json             # Winziges Metadaten-Manifest (atomar via tmp+rename geschrieben)
├── data.sqlite               # Haupt-Datenbank (WAL-Modus, -wal/-shm temporär im Betrieb)
├── blobs/
│   └── <2-hex>/<blake3-hex>  # Unveränderliche externe Blobs (>= 64 KiB)
├── backups/                  # Automatische Pre-Migration- & Auto-Snapshots (SQLite Online Backup)
└── tmp/                      # Atomares Staging für Blobs & manifest.json (beim Open bereinigt)
```

### 1.1 `manifest.json`
```json
{
  "format_version": 1,
  "db_id": "019b...",
  "name": "Finanzen",
  "created_at_ms": 1766960000000,
  "default_locale": "de"
}
```
- Zweck: Schnelles Auflisten aller lokalen Datenbanken ohne SQLite zu öffnen.
- `data.sqlite` bleibt immer die verbindliche Single Source of Truth (`_skra_meta`). Bei fehlender oder veralteter `manifest.json` regeneriert Skra sie automatisch aus `_skra_meta`.
- Atomares Schreiben: `tmp/manifest.<uuid>.tmp` schreiben → `sync_all()` → `rename()` → Parent-Dir `sync_all()` (POSIX).

### 1.2 Aktive Cloud-Ordner-Erkennung (Schutzschild aus ADR-0003)
- Beim Öffnen/Anlegen eines Bundles prüft `skra-storage` heuristisch Pfadsegmente und Marker-Dateien (z. B. `.stfolder`, `iCloud`, `Mobile Documents`, `Dropbox`, `OneDrive`, `Google Drive`, `Nextcloud`).
- Ergebnis: `OpenOutcome { db, warnings: Vec<OpenWarning> }` — blockiert das Öffnen nicht, aber liefert `OpenWarning::LiveDatabaseInCloudSyncFolder { detected_provider }`, sodass UI und CLI aktiv warnen können.

---

## 2. SQLite-Konfiguration & Verbindungsmodell

### 2.1 Verbindliche PRAGMAs (beim Anlegen & jedem Öffnen)
| PRAGMA | Wert | Zweck |
| :--- | :--- | :--- |
| `application_id` | `0x534B5241` (`1397445185`, ASCII `"SKRA"`) | Eindeutige Formatkennung im SQLite-Header |
| `user_version` | `4` (aktuell Engine v4; steigend pro Engine-Format) | Steuert automatische Engine-Migrationen (v1 Basis-Katalog, v2 FTS5, v3 `_skra_scripts` + `formula_error`, v4 Sync/CRDT) |
| `journal_mode` | `WAL` | Parallele Reader + schnelle, crash-sichere Writes |
| `foreign_keys` | `ON` | Harte referentielle Integrität |
| `synchronous` | `NORMAL` (bei DDL-/Engine-Migrationen `FULL`) | Optimaler Kompromiss aus Haltbarkeit & Flash-Schonung |
| `busy_timeout` | `5000` (ms) | Vermeidet transiente Lock-Fehler |
| `temp_store` | `MEMORY` | Schnelle temporäre Sortierungen/Indizes |

### 2.2 Öffnungs-Prüfungen
- Prüfen, ob Datei entweder leer/neu (bei `create`) oder gültige Skra-DB (`application_id == 0x534B5241`) ist; fremde SQLite-Dateien werden niemals still verändert (`StorageError::NotASkraDatabase`).
- Prüfen von `user_version`:
  - `user_version > CURRENT_ENGINE_VERSION` → hart ablehnen (`StorageError::UnsupportedNewerFormat`), niemals mit älterer Engine in neuere DB schreiben.
  - `user_version < CURRENT_ENGINE_VERSION` → Pre-Migration-Backup via SQLite Online-Backup-API (`backups/pre-engine-v<old>-<ts>.sqlite`) + `PRAGMA integrity_check` → atomare Forward-Migration → erneuter `PRAGMA integrity_check`.
- Beim regulären Öffnen: `PRAGMA quick_check(1)` (falls `StoragePolicy::verify_on_open` aktiv).

### 2.3 Concurrency-Modell (WAL: 1 Writer + parallele Reader)
- **Writer:** Eine dedizierte Schreibverbindung (gesichert über `Mutex<Connection>`), alle Mutationen laufen streng serialisiert in `BEGIN IMMEDIATE`-Transaktionen.
- **Reader:** Separate Read-Only-Verbindungen (`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`), sodass UI-Scrolls, Volltextsuche und Exporte niemals durch laufende Schreibtransaktionen blockieren.

---

## 3. System-Katalog (`_skra_*` DDL v1)

Alle Systemtabellen verwenden `STRICT`, um Typfehler auf Datenbankebene auszuschließen.

```sql
CREATE TABLE _skra_meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
) STRICT;
-- Pflichtschlüssel: db_id, schema_version, local_node_id, last_hlc_phys_ms, last_hlc_counter, default_locale, name, created_at_ms

CREATE TABLE _skra_tables (
    table_id      BLOB PRIMARY KEY NOT NULL CHECK(length(table_id) = 16),
    physical_name TEXT NOT NULL UNIQUE,      -- 't_' || lower(hex(table_id))
    api_name      TEXT NOT NULL,             -- validierter Bezeichner für JS / .d.ts
    display_name  TEXT NOT NULL,
    description   TEXT NOT NULL DEFAULT '',
    sort_order    INTEGER NOT NULL,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    archived_at   INTEGER NULL
) STRICT;

CREATE UNIQUE INDEX idx_skra_tables_active_api
    ON _skra_tables(lower(api_name)) WHERE archived_at IS NULL;
CREATE UNIQUE INDEX idx_skra_tables_active_display
    ON _skra_tables(lower(display_name)) WHERE archived_at IS NULL;

CREATE TABLE _skra_columns (
    column_id          BLOB PRIMARY KEY NOT NULL CHECK(length(column_id) = 16),
    table_id           BLOB NOT NULL REFERENCES _skra_tables(table_id),
    physical_name      TEXT NOT NULL,        -- 'c_' || lower(hex(column_id))
    api_name           TEXT NOT NULL,
    display_name       TEXT NOT NULL,
    field_type         TEXT NOT NULL,        -- Enum-Tag aus skra-model
    type_config_json   TEXT NOT NULL DEFAULT '{}',
    constraints_json   TEXT NOT NULL DEFAULT '{}',
    default_value_json TEXT NULL,
    sort_order         INTEGER NOT NULL,
    created_at         INTEGER NOT NULL,
    updated_at         INTEGER NOT NULL,
    archived_at        INTEGER NULL,
    UNIQUE(table_id, physical_name)
) STRICT;

CREATE UNIQUE INDEX idx_skra_columns_active_api
    ON _skra_columns(table_id, lower(api_name)) WHERE archived_at IS NULL;
CREATE UNIQUE INDEX idx_skra_columns_active_display
    ON _skra_columns(table_id, lower(display_name)) WHERE archived_at IS NULL;

CREATE TABLE _skra_relations (
    relation_id          BLOB PRIMARY KEY NOT NULL CHECK(length(relation_id) = 16),
    source_table_id      BLOB NOT NULL REFERENCES _skra_tables(table_id),
    source_column_id     BLOB NOT NULL REFERENCES _skra_columns(column_id),
    target_table_id      BLOB NOT NULL REFERENCES _skra_tables(table_id),
    kind                 TEXT NOT NULL CHECK(kind IN ('reference_1_to_n', 'composition_1_to_n', 'many_to_many')),
    join_table_name      TEXT NULL UNIQUE,   -- 'r_' || lower(hex(relation_id)) bei many_to_many
    on_delete            TEXT NOT NULL CHECK(on_delete IN ('restrict', 'set_null', 'cascade')),
    reverse_api_name     TEXT NULL,
    reverse_display_name TEXT NULL,
    created_at           INTEGER NOT NULL,
    archived_at          INTEGER NULL
) STRICT;

CREATE TABLE _skra_blobs (
    blake3_hash    BLOB PRIMARY KEY NOT NULL CHECK(length(blake3_hash) = 32),
    mime_type      TEXT NOT NULL,
    original_name  TEXT NULL,
    size_bytes     INTEGER NOT NULL CHECK(size_bytes >= 0),
    storage_tier   TEXT NOT NULL CHECK(storage_tier IN ('inline', 'external')),
    inline_data    BLOB NULL,
    thumbnail_blob BLOB NULL,
    created_at     INTEGER NOT NULL,
    CHECK(
        (storage_tier = 'inline'   AND inline_data IS NOT NULL) OR
        (storage_tier = 'external' AND inline_data IS NULL)
    )
) STRICT;

CREATE TABLE _skra_cell_issues (
    issue_id       BLOB PRIMARY KEY NOT NULL CHECK(length(issue_id) = 16),
    table_id       BLOB NOT NULL REFERENCES _skra_tables(table_id),
    record_id      BLOB NOT NULL CHECK(length(record_id) = 16),
    column_id      BLOB NOT NULL REFERENCES _skra_columns(column_id),
    raw_value_json TEXT NOT NULL,
    issue_kind     TEXT NOT NULL CHECK(issue_kind IN (
        'type_conversion', 'required', 'unique', 'range', 'regex', 'allowed_values'
    )),
    severity       TEXT NOT NULL CHECK(severity IN ('quarantine', 'warning')),
    details_json   TEXT NOT NULL DEFAULT '{}',
    created_at     INTEGER NOT NULL,
    UNIQUE(table_id, record_id, column_id, issue_kind)
) STRICT;

CREATE INDEX idx_skra_cell_issues_lookup
    ON _skra_cell_issues(table_id, record_id);

CREATE TABLE _skra_migrations (
    migration_seq  INTEGER PRIMARY KEY AUTOINCREMENT,
    migration_id   BLOB NOT NULL UNIQUE CHECK(length(migration_id) = 16),
    kind           TEXT NOT NULL CHECK(kind IN ('engine', 'user_schema')),
    schema_version INTEGER NOT NULL,
    op_json        TEXT NOT NULL,
    impact_json    TEXT NOT NULL,
    backup_path    TEXT NULL,
    applied_at     INTEGER NOT NULL
) STRICT;

CREATE TABLE _skra_undo_log (
    tx_seq           INTEGER PRIMARY KEY AUTOINCREMENT,
    tx_id            BLOB NOT NULL UNIQUE CHECK(length(tx_id) = 16),
    label_code       TEXT NOT NULL,
    forward_ops_json TEXT NOT NULL,
    inverse_ops_json TEXT NOT NULL,
    created_at       INTEGER NOT NULL,
    undone           INTEGER NOT NULL DEFAULT 0 CHECK(undone IN (0, 1))
) STRICT;

CREATE TABLE _skra_oplog (
    op_seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    op_id         BLOB NOT NULL UNIQUE CHECK(length(op_id) = 16),
    hlc_phys_ms   INTEGER NOT NULL,
    hlc_counter   INTEGER NOT NULL,
    hlc_node_id   TEXT NOT NULL,
    op_kind       TEXT NOT NULL,
    target_table  BLOB NULL,
    target_record BLOB NULL,
    target_column BLOB NULL,
    payload_json  TEXT NOT NULL,
    synced_batch  INTEGER NULL
) STRICT;

CREATE INDEX idx_skra_oplog_hlc
    ON _skra_oplog(hlc_phys_ms, hlc_counter, hlc_node_id);

CREATE TABLE _skra_conflicts (
    conflict_id     BLOB PRIMARY KEY NOT NULL CHECK(length(conflict_id) = 16),
    table_id        BLOB NOT NULL,
    record_id       BLOB NOT NULL,
    column_id       BLOB NULL,
    conflict_kind   TEXT NOT NULL CHECK(conflict_kind IN ('cell_lww', 'update_vs_delete', 'schema')),
    winner_op_id    BLOB NOT NULL,
    loser_op_id     BLOB NOT NULL,
    loser_value_json TEXT NOT NULL,
    loser_hlc_json  TEXT NOT NULL,
    resolved_at     INTEGER NULL,
    created_at      INTEGER NOT NULL
) STRICT;
```

*(Hinweis zu `_skra_blobs`: bewusst **kein** veränderlicher `ref_count`, der bei Crashes/Sync auseinanderlaufen kann — Bereinigung erfolgt über Mark-and-Sweep-GC gegen alle aktiven und archivierten Datensätze mit konfigurierbarer Schutzfrist.)*

---

## 4. Physische Nutzertabellen, Datentypen & lesbare SQLite-`VIEW`s

### 4.1 Physische Tabelle `t_<hex32>`
```sql
CREATE TABLE "t_<hex32>" (
    _id         BLOB PRIMARY KEY NOT NULL CHECK(length(_id) = 16),
    _created_at INTEGER NOT NULL,
    _updated_at INTEGER NOT NULL,
    _deleted_at INTEGER NULL,
    "c_<hex32>" <SQLiteStrictType> ...
) STRICT;

CREATE INDEX "idx_t_<hex32>_active_id"
    ON "t_<hex32>"(_id) WHERE _deleted_at IS NULL;
```
- **M:N-Join-Tabelle `r_<hex32>`:**
```sql
CREATE TABLE "r_<hex32>" (
    _source_id  BLOB NOT NULL REFERENCES "t_<src>"(_id) ON DELETE CASCADE,
    _target_id  BLOB NOT NULL REFERENCES "t_<dst>"(_id) ON DELETE CASCADE,
    _sort_order INTEGER NOT NULL DEFAULT 0,
    _created_at INTEGER NOT NULL,
    _deleted_at INTEGER NULL,
    PRIMARY KEY (_source_id, _target_id)
) STRICT;

CREATE INDEX "idx_r_<hex32>_target"
    ON "r_<hex32>"(_target_id) WHERE _deleted_at IS NULL;
```

### 4.2 Semantisches Typensystem & SQLite-`STRICT`-Mapping
| `FieldType` | SQLite `STRICT`-Typ | Repräsentation & Invarianten |
| :--- | :--- | :--- |
| `Text` | `TEXT` | Subtypen in `type_config`: `plain`, `markdown`, `email`, `url`, `phone`, `barcode` |
| `Integer` | `INTEGER` | 64-bit signed (`i64`) |
| `Decimal` | `INTEGER` | **Exakte Festkommazahl**: gespeichert als `i64` skaliert mit `type_config.scale` (`0..=6`, Default `4` → Bereich `±922 Billionen` mit 4 Nachkommastellen). In Rust als `Decimal { mantissa: i128, scale: u8 }`. Nativer SQLite-B-Tree-Index & `ORDER BY` ohne Custom-Collation! |
| `Float` | `REAL` | IEEE-754 `f64` (NaN/Infinity bei Validierung abgelehnt) |
| `Boolean` | `INTEGER` | `CHECK(col IS NULL OR col IN (0, 1))` |
| `Date` | `TEXT` | Kanonisches ISO-8601 `YYYY-MM-DD` (lexikografisch exakt sortierbar, null Zeitzonen-Drift) |
| `DateTime` | `INTEGER` | UTC Epoch-Millisekunden (`i64`), optionale Anzeige-Zeitzone in `type_config` |
| `Duration` | `INTEGER` | Dauer in Millisekunden (`i64`) |
| `SingleSelect` | `TEXT` | Stabile Option-ID (Optionen mit ID/Label/Farbe in `type_config`) |
| `MultiSelect` | `TEXT` | Kanonisches, sortiertes JSON-Array stabiler Option-IDs |
| `Relation1ToN` | `BLOB` | 16-Byte Ziel-`_id`, `REFERENCES "t_<target>"(_id)` + automatischer Index |
| `RelationManyToMany` | *(keine physische Spalte)* | Abgebildet über Join-Tabelle `r_<hex32>` |
| `Attachment` | `TEXT` | JSON-Array aus 64-Zeichen-BLAKE3-Hex-Hashes (referenzieren `_skra_blobs`) |
| `Json` | `TEXT` | Syntaktisch validiertes JSON |
| `Formula` / `Rollup` | *(M1: Katalog-Metadaten + optionale Cache-Spalte `ANY`/Zieltyp; Auswertung in M2/M3)* | Sauber im Typ-Enum reserviert |

### 4.3 Automatisch gepflegte lesbare SQLite-`VIEW`s
- Für jede aktive Nutzertabelle pflegt `skra-storage` automatisch eine SQLite-`VIEW` mit dem doppel-gequoteten `display_name`:
  ```sql
  CREATE VIEW "Rechnungen" AS
  SELECT
      lower(hex(_id)) AS "_id",
      _created_at,
      _updated_at,
      "c_..." AS "Nummer",
      CAST("c_..." AS REAL) / 10000.0 AS "Betrag"
  FROM "t_..."
  WHERE _deleted_at IS NULL;
  ```
- Reservierte Namen (`sqlite_*`, `_skra_*`, `t_<32hex>`, `r_<32hex>`) sind für `display_name` gesperrt, sodass Views niemals mit physischen Tabellen kollidieren.
- Ergebnis: Jede `.sqlite`-Datei lässt sich sofort in DB Browser, DuckDB oder Python mit echten deutschen/englischen Tabellen- und Spaltennamen lesen.

---

## 5. Validierung, Soft- vs. Hard-Constraints & Quarantäne

Jede Spalte trägt eine strukturierte `ColumnConstraints`-Konfiguration. Jede Regel hat explizit `enforcement: Hard | Soft`:
- `required: Option<Enforcement>`
- `unique: Option<Enforcement>` *(bei `Hard` zusätzlich partieller `CREATE UNIQUE INDEX ... WHERE _deleted_at IS NULL` in SQLite!)*
- `min_value` / `max_value` (`Integer`, `Decimal`, `Float`, `Date`, `DateTime`, `Duration`)
- `max_length` / `regex` (`Text`)
- `allowed_options` (`SingleSelect`, `MultiSelect`)

**Verhalten bei Verstoß:**
- **`Hard`:** Transaktion wird abgebrochen; `StorageError::ValidationFailed(Vec<ValidationIssue>)` mit typisierten Fehlercodes + Feld-/Wertparametern (i18n-fähig).
- **`Soft`:** Datensatz wird atomar gespeichert **und** der Verstoß wird in `_skra_cell_issues` (`severity = 'warning'`) protokolliert (und beim späteren Korrigieren automatisch wieder entfernt).
- **Typwechsel-Quarantäne (`severity = 'quarantine'`):** Kann ein Wert bei `ChangeColumnType` nicht verlustfrei konvertiert werden (z. B. `"ca. 50€"` bei `Text → Decimal`), wird der Originalwert als JSON in `_skra_cell_issues` konserviert und die typisierte Zielzelle auf `NULL` gesetzt — **kein stiller Datenverlust**.

---

## 6. Transaktionale `SchemaOp`- & Migrations-Engine

### 6.1 Unterstützte `SchemaOp`-Commands in M1
- Tabellen: `CreateTable`, `RenameTableDisplay`, `RenameTableApi`, `ArchiveTable`, `RestoreTable`, `PurgeTable`
- Spalten: `AddColumn`, `RenameColumnDisplay`, `RenameColumnApi`, `UpdateColumnConfig`, `UpdateColumnConstraints`, `ChangeColumnType`, `ReorderColumns`, `ArchiveColumn`, `RestoreColumn`, `PurgeColumn`
- Relationen: `CreateRelation`, `UpdateRelationOnDelete`, `ArchiveRelation`

### 6.2 Dry-Run-Simulation (`preview_schema_op`)
- Läuft über `Database::preview_schema_op` auf einer Read-Only-Verbindung (`open_reader()`) als rein analytischer Durchlauf ohne SQLite-Mutation (kein `SAVEPOINT`/Write-Lock) und hinterlässt die Datenbank bit-/zustandsgenau unverändert.
- Liefert einen strukturierten **`SchemaImpactReport`**:
  - `requires_table_rebuild: bool`
  - `total_rows: u64`, `convertible_rows: u64`, `quarantine_rows: u64`
  - `hard_constraint_violations: u64` (blockiert Ausführung, falls > 0)
  - `sample_issues: Vec<PreviewIssue>` (bis z. B. 25 konkrete Beispielzeilen für UI & KI)
  - `affected_relations: Vec<RelationId>`
  - `affected_formulas: Vec<ColumnId>` / `affected_scripts: Vec<ScriptId>`
  - `will_create_backup: bool`

### 6.3 Atomarer 12-Schritte-Table-Rebuild
Wann wird ein Rebuild ausgeführt? Bei `ChangeColumnType`, `PurgeColumn`, oder Änderungen an SQLite-Level `FOREIGN KEY`/`CHECK`-Definitionen (einfache Operationen wie `AddColumn` ohne FK-Umbau, Umbenennen oder Archivieren laufen O(1) ohne Rebuild).

Ablauf bei Rebuild (streng nach SQLite-Spezifikation):
1. Automatisches Pre-Migration-Backup via SQLite Online-Backup-API (`backups/pre-schema-v<n>-<ts>.sqlite`).
2. `PRAGMA synchronous = FULL;`
3. Außerhalb der Transaktion: `PRAGMA foreign_keys = OFF; PRAGMA legacy_alter_table = OFF;`
4. `BEGIN IMMEDIATE`:
   - Temporäre Zieltabelle `"t_<hex32>__rebuild"` mit neuem `STRICT`-Schema anlegen.
   - Zeilen per deterministischem Konverter kopieren; nicht-konvertierbare Zellen in `_skra_cell_issues` (`quarantine`) sichern.
   - Alte `"t_<hex32>"` droppen, `"t_<hex32>__rebuild"` → `"t_<hex32>"` umbenennen.
   - Alle Indizes (inkl. `Hard`-`UNIQUE`-Indizes und FK-Indizes) sowie lesbare SQLite-`VIEW`s neu erzeugen.
   - Katalog (`_skra_tables`, `_skra_columns`, `_skra_relations`, `_skra_meta.schema_version`), `_skra_migrations` und `_skra_oplog` aktualisieren sowie `_skra_undo_log` fencen (`DELETE FROM _skra_undo_log`).
   - **`PRAGMA foreign_key_check;`** ausführen — liefert es auch nur 1 Zeile zurück → sofortiger `ROLLBACK`!
   - `COMMIT`.
5. Unmittelbar nach `COMMIT` (auch im Fehlerpfad per RAII-Guard!): `PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;`

---

## 7. Command-Layer, Soft-Delete-Relationen & Undo/Redo

### 7.1 Einheitlicher Einstieg
Alle Mutationen laufen über `Database::execute(cmd: Command) -> Result<CommandOutcome, StorageError>`:
- `Command::Schema(SchemaOp)`
- `Command::InsertRecord { table_id, record_id: Option<RecordId>, values }`
- `Command::UpdateRecord { table_id, record_id, patch }`
- `Command::SoftDeleteRecord { table_id, record_id }`
- `Command::RestoreRecord { table_id, record_id }`
- `Command::LinkRecords { relation_id, source_id, target_id }`
- `Command::UnlinkRecords { relation_id, source_id, target_id }`
- `Command::Undo` / `Command::Redo`

### 7.2 Soft-Delete-Integrität auf Relationen (Belt-and-Suspenders!)
Da reguläres Löschen ein Soft-Delete (`_deleted_at = now_ms`) ist, greift SQLites physisches `ON DELETE` erst beim späteren Hard-`PURGE`. Deshalb setzt `skra-storage` die konfigurierten `on_delete`-Regeln beim `SoftDeleteRecord` innerhalb derselben Transaktion explizit durch:
- **`restrict`:** Existiert mindestens ein aktiver Kind-Datensatz mit FK auf `record_id` → Abbruch mit `StorageError::DeleteRestricted { relation_id, referencing_count }`.
- **`set_null`:** Setzt die FK-Spalte aller aktiven Kind-Datensätze atomar auf `NULL` (inkl. OpLog + Undo-Eintrag!).
- **`cascade`** (Standard für `composition_1_to_n`): Soft-löscht rekursiv (zyklensicher per Visited-Set!) alle Kind-Datensätze mit demselben Zeitstempel und protokolliert alle Kaskaden im selben `Undo`-Eintrag → ein einziges `Undo` stellt Rechnung **samt** aller Positionen wieder her!
- M:N-Links in `r_<hex32>` werden beim Soft-Delete ebenfalls sauber soft-gelöscht (und bei `Undo` wiederhergestellt).

### 7.3 Undo/Redo & OpLog
- Jede `Command`-Transaktion erzeugt einen Eintrag in `_skra_undo_log` (Vorwärts- und Inverse-Ops) und atomar die zugehörigen HLC-gestempelten `SyncOp`-Einträge in `_skra_oplog`.
- Ein neuer Schreib-Command nach einem `Undo` verwirft den abgezweigten Redo-Zweig (`DELETE FROM _skra_undo_log WHERE undone = 1`).
- Irreversible Operationen (`PurgeTable`, `PurgeColumn`) sind explizit als nicht-undo-fähig markiert und verlangen eine Bestätigungsflag + Pre-Backup.
- **Undo-Log-Fencing:** Bei Table-Rebuilds (z. B. `ChangeColumnType`, `PurgeColumn`, rebuild-pflichtiges `UpdateColumnConfig`), irreversiblen `Purge`-Operationen sowie bei Remote-Sync-Merges (`apply_remote_ops` für entfernte Schema- oder Daten-Ops) wird `_skra_undo_log` explizit geleert (`DELETE FROM _skra_undo_log`), damit ein lokales `Undo` niemals inkonsistente Vorzustände über inkompatible Schema- oder CRDT-Sync-Grenzen zurückspielt.

---

## 8. Tiered Blob Store (`blobs/<2-hex>/<blake3>`)

- **Schwellwert:** `INLINE_BLOB_THRESHOLD_BYTES = 64 * 1024` (64 KiB).
  - `< 64 KiB`: direkt in `_skra_blobs.inline_data` (0 Dateisystem-`open()`-Calls beim Scrollen).
  - `>= 64 KiB`: atomar nach `tmp/<uuid>.blob` schreiben → `BLAKE3` berechnen → `sync_all()` → atomares `rename` nach `blobs/<hash[0..2]>/<hash>` → Metadaten-Zeile in `_skra_blobs` committen (`INSERT OR IGNORE`, automatische Deduplizierung).
- **Integrität beim Lesen:** Optionale/standardmäßige BLAKE3-Prüfung bei `verify` (und beim Lesen kleinerer/mittlerer Blobs).
- **Garbage Collection (`gc_blobs(grace_period_ms)`):** Mark-and-Sweep über alle `Attachment`-Spalten (aktive + archivierte Tabellen, um `Restore` und `Undo` nicht zu brechen!) + Schutzfrist; entfernt nur wirklich unreferenzierte Blobs und verwaiste `tmp/`-Dateien.

---

## 9. Vetted Dependencies für M1 (minimal & `deny.toml`-konform)

**Produktion:**
- `rusqlite` (`bundled`, `backup`, `blob`, `limits`) — MIT
- `serde` (`derive`) & `serde_json` — MIT/Apache-2.0
- `uuid` (`v7`, `serde`) — MIT/Apache-2.0
- `blake3` — Apache-2.0/CC0-1.0
- `thiserror` — MIT/Apache-2.0

**Dev / Verification only:**
- `tempfile`, `proptest`, `criterion`

*(Hinweis: `deny.toml` wird ggf. um `"CC0-1.0"` für `blake3` ergänzt, falls die Dual-Lizenz-Erkennung es verlangt — `blake3` ist dual `CC0-1.0 OR Apache-2.0`, also bereits Apache-2.0-kompatibel.)*

---

## 10. Harte Invarianten & Test-Anforderungen (Definition of Done für M1)

Nach **jeder** Transaktion und jedem Property-Test-Schritt müssen ausnahmslos gelten:
1. `PRAGMA integrity_check` == `"ok"`.
2. `PRAGMA foreign_key_check` liefert 0 Zeilen.
3. Jede Tabelle/Spalte/Relation in `_skra_*` entspricht 1:1 den physischen Objekten in `sqlite_master` inkl. aller lesbaren `VIEW`s.
4. Kein `unwrap()`, `expect()`, `panic!()` und kein `unsafe` in `skra-model` und `skra-storage`.
5. `preview_schema_op` hinterlässt die Datenbank bit-/zustandsgenau unverändert.
6. Bei Typwechseln geht kein einziger nicht-konvertierbarer Originalwert verloren (Quarantäne-Nachweis).
7. `Undo` nach `Insert` / `Update` / `SoftDelete` (inkl. `cascade` und `set_null`) / `Archive` stellt den Ausgangszustand vollständig wieder her.
8. `cargo tier2` (inkl. `cargo-deny`), Property-Tests (`proptest`), Criterion-Benchmarks und `skra verify` laufen alle grün durch.
