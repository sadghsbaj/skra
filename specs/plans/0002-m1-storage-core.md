# Plan 0002: M1 — Storage Core, Datenmodell & Atomare Migrationen

- **Status:** Completed (implementiert, adversarial auditiert & verifiziert)
- **Datum:** 2026-12-29
- **Technische Spezifikation:** [01-storage-core.md](../architecture/01-storage-core.md)
- **Roadmap-Bezug:** Milestone M1 in [roadmap.md](../roadmap/roadmap.md)

## Ziel

Vollständige, produktionsreife, panic-freie Umsetzung von `skra-model` und `skra-storage` (plus Diagnose-CLI in `skra-cli`) mit maximaler Datenintegrität, atomaren Migrationen, Tiered Blobs, Undo/Redo, OpLog-Protokollierung und breiter Absicherung durch Unit-, Integrations-, Property-, Fuzz- und Benchmark-Tests.

---

## Umsetzung in 7 sauber testbaren Phasen

### M1.1 — Dependencies & Domain-Modell (`skra-model`)
- Vetted Workspace-Dependencies im Root-`Cargo.toml` ergänzen (`rusqlite`, `serde`, `serde_json`, `uuid`, `blake3`, `thiserror`; dev: `tempfile`, `proptest`, `criterion`).
- Vollständige Domain-Typen in `skra-model`:
  - `DatabaseId`, `TableId`, `ColumnId`, `RelationId`, `RecordId` (UUIDv7), `BlobHash` (32-Byte BLAKE3)
  - `ApiName` (strikter Bezeichner-Validator), `DisplayName` (inkl. Schutz gegen reservierte Präfixe)
  - `FieldType`, `TypeConfig` (u. a. `DecimalScale(0..=6)`, Select-Optionen mit stabilen IDs, Text-Subtypen)
  - `Decimal` (exakte `i128`-Mantisse + `scale: u8`, Parser, Formatter, Verlust-Check beim Skalenwechsel)
  - `CellValue`, `ColumnConstraints` (`Hard` vs. `Soft`), `RelationKind`, `OnDeletePolicy`
  - `SchemaOp`, `Command`, `SchemaImpactReport`, `CellIssue`, `SyncOp`
  - Strukturierte, i18n-fähige `ModelError`- / `ValidationIssue`-Codes (keine UI-Sätze)
- **Tests:** Umfassende Unit- und `proptest`-Tests für `Decimal`-Arithmetik/Parsing, `ApiName`-Validierung, `HlcTimestamp`-Monotonie, `RecordId`-UUIDv7-Sortierung und JSON-Roundtrips.

### M1.2 — Ordner-Bundle, SQLite-Bootstrap & Engine-Migrationen (`skra-storage`)
- `DatabaseBundle::create(dir, config)` und `DatabaseBundle::open(dir, policy)`:
  - Verzeichnisstruktur (`manifest.json`, `data.sqlite`, `blobs/`, `backups/`, `tmp/`), Bereinigung verwaister `tmp/`-Dateien beim Start.
  - Verpflichtende PRAGMAs (`application_id = 0x534B5241`, `user_version`, WAL, `foreign_keys = ON`, `quick_check`).
  - System-Katalog-DDL v1 (`_skra_*` mit `STRICT`).
  - Engine-Migrations-Runner mit automatischem Online-Backup + `PRAGMA integrity_check` vorher/nachher + Ablehnung neuerer `user_version`.
  - Aktive Cloud-Ordner-Heuristik (`OpenWarning::LiveDatabaseInCloudSyncFolder`).
  - Sauberes Writer-/Reader-Verbindungsmanagement (WAL: 1 serialisierter Writer + Read-Only-Reader).
- **Tests:** Create/Reopen, fremde SQLite-Datei abgelehnt, neuere `user_version` abgelehnt, kaputtes/fehlendes `manifest.json` wird regeneriert, Cloud-Ordner-Warnung, Online-Backup-Wiederherstellung.

### M1.3 — Physische Nutzertabellen, lesbare `VIEW`s & `SchemaOp`-Migrations-Engine
- Physische `STRICT`-Tabellen (`t_<hex32>`) und M:N-Join-Tabellen (`r_<hex32>`) inkl. Indizes.
- Automatischer `VIEW`-Generator für alle aktiven Nutzertabellen (inkl. sauberer Escaping- & `Decimal`-Darstellung).
- `preview_schema_op(&SchemaOp) -> SchemaImpactReport` über `SAVEPOINT` + `ROLLBACK`.
- `apply_schema_op(&SchemaOp)`:
  - Fast-Path für O(1)-Operationen (Umbenennen, Archivieren, einfache neue Spalte).
  - Vollständiger **atomarer 12-Schritte-Table-Rebuild** mit Pre-Backup, RAII-Guard für `PRAGMA foreign_keys = ON`, Typkonvertierungs-Matrix (`Text ↔ Integer ↔ Decimal ↔ Float ↔ Boolean ↔ Date ↔ DateTime ↔ Select`), verlustfreier Quarantäne in `_skra_cell_issues` und verpflichtendem `PRAGMA foreign_key_check` vor `COMMIT`.
- **Tests:** Komplette Typwechsel-Matrix (verlustfrei + verlustbehaftet → Quarantäne-Verifikation), Table-Rebuild bei aktiven Eltern- und Kind-Foreign-Keys, Rollback bei injizierter FK-Verletzung, `preview_schema_op` hinterlässt DB unverändert, externe SQLite-Queries gegen die generierten `VIEW`s.

### M1.4 — Record-CRUD, Constraints, Relationen, Undo/Redo & OpLog
- `Database::execute(Command)` für `InsertRecord`, `UpdateRecord`, `SoftDeleteRecord`, `RestoreRecord`, `LinkRecords`, `UnlinkRecords`, `Undo`, `Redo`.
- Vollständige Validierung von `Hard`- (Rollback + `ValidationFailed`) und `Soft`-Constraints (Commit + `_skra_cell_issues`-Tracking + automatisches Clearing bei Reparatur).
- Explizite Durchsetzung von `restrict`, `set_null` und rekursivem, zyklensicherem `cascade` bei `SoftDeleteRecord` (plus Undo-Wiederherstellung der gesamten Kaskade).
- Atomares Schreiben in `_skra_undo_log` und HLC-gestempeltes `_skra_oplog`.
- **Tests:** Alle Feldtypen-CRUD, Hard- vs. Soft-`Unique`/`Required`/`Range`/`Regex`, Soft-Delete-Kaskaden & Zyklen, Multi-Step-Undo/Redo (inkl. Branch-Trimming), OpLog-Vollständigkeit & HLC-Monotonie.

### M1.5 — Tiered Content-Addressed Blob Store
- `put_blob`, `get_blob`, `delete_or_gc_blobs`:
  - Schwellwert `64 KiB` (inline in `_skra_blobs` vs. extern in `blobs/<2-hex>/<blake3>`).
  - Crash-sicherer Write-Pfad (`tmp/` → `sync_all` → atomares `rename` → SQLite-Commit), Deduplizierung per BLAKE3.
  - Mark-and-Sweep-GC mit Schutzfrist (respektiert aktive + archivierte Tabellen & Undo-Referenzen).
- **Tests:** 63 KiB / 64 KiB / 65 KiB Grenze, identische Blobs werden dedupliziert, korrumpierter externer Blob wird per BLAKE3-Check erkannt, GC löscht nur wirklich unreferenzierte Blobs und lässt archivierte/Undo-Blobs unangetastet.

### M1.6 — CLI-Diagnose- & Integritätsbefehle (`skra-cli`)
- Erweiterung von `skra-cli`:
  - `skra init <dir> --name <name>`
  - `skra inspect <dir>` (Katalog-Übersicht: Tabellen, Spalten, Zeilen, Blobs, Schema-Version, offene Quarantäne-Issues)
  - `skra verify <dir>` (prüft `PRAGMA integrity_check`, `foreign_key_check`, Katalog-vs.-`sqlite_master`-Parität, `VIEW`-Konsistenz und BLAKE3-Checksummen aller Blobs)
  - `skra backup <dir> <target.sqlite>` (Online-Backup-API)
- **Tests:** CLI-Integrationstests gegen temporäre Bundles.

### M1.7 — Hardening, Property-Tests, Fuzzing, Mutation & Benchmarks
- **Stateful `proptest`-Maschine:** Führt zufällige Folgen aus Schema-, CRUD-, Relations-, Typwechsel-, Soft-Delete-, Restore- und Undo/Redo-Commands aus und prüft nach jedem Schritt sämtliche Invarianten aus Spec 01 §10.
- **Criterion-Benchmarks (`benches/`):** Kalt-Öffnen + `quick_check`, 10k/100k Bulk-Insert, Einzel-Update inkl. OpLog, Table-Rebuild auf 50k Zeilen, Blob-Read/Write.
- **Fuzz-Targets (`fuzz/`):** `Decimal`-Parser, `ApiName`-Validator, `ChangeColumnType`-Konverter, `manifest.json`-Parser.
- **Mutation- & Supply-Chain-Abnahme:** `cargo tier2`, `cargo deny check` (sobald lokal/in CI), gezielte `cargo-mutants`-Läufe auf Kern-Invarianten.

---

## Geplante Arbeitsweise & Parallelisierung

- **M1.1** wird zuerst sauber im Haupt-Workspace abgeschlossen (stabile Typen & Verträge).
- Sobald **M1.1 + M1.2** stehen, können unabhängige Module (**M1.3 SchemaOp/Rebuild**, **M1.5 Blob Store** und Teile von **M1.4**) bei Bedarf gezielt parallel über Subagenten/Worktrees entwickelt und anschließend integriert werden.
- Jede Teilphase (`M1.1` bis `M1.7`) endet mit `cargo tier2` (0 Warnings) und einem eigenen, sauberen, signierten Conventional Commit.
