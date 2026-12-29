# ADR-0002: SQLite-Dateiformat, Datenmodell, Typensystem & Migrationen

- **Status:** Accepted
- **Datum:** 2026-12-28
- **Entscheider:** Colin (Founder), Orchestrator (Architekt)
- **Bezug:** [ADR-0001](0001-stack-monorepo-and-rendering.md)

---

## Kontext

Skra benötigt ein lokales Speicher- und Datenmodell, das gleichzeitig:
1. **Unendlich flexibel & verzeihend** für Endnutzer ist (schnelle Datenerfassung, schmerzfreie Umbenennungen, sichere Typwechsel, Soft-Delete/Undo).
2. **Echt relational, extrem performant & absolut datensicher** bleibt (ACID, Indizes, Foreign Keys, 100k+ Zeilen ohne Einbruch).
3. **Sync-fähig von Tag 1** ist (Offline-Änderungen an Daten *und* Schema deterministisch mergebar).
4. **Erstklassige, atomare Migrationen** mit Dry-Run-Vorschau für Menschen und KI-Agenten unterstützt.

---

## Entscheidungen

### 1. Speicherformat: Ordner-Bundle mit Tiered Storage (Live) + `.skra`-ZIP (Export/Austausch)
- **Live-Arbeitsformat:** Jede Skra-Datenbank liegt als verwaltetes **Ordner-Bundle** vor:
  ```text
  <db-id>/
  ├── manifest.json          # Winzig: DB-ID, Name, Format-Version (schnelle DB-Liste ohne SQLite-Open)
  ├── data.sqlite            # ALLE Tabellen, Katalog, Views, Dashboards, Skripte, OpLog, Migrationen
  │                          # + kleine Inline-Blobs / Thumbnails (< 64 KB)
  └── blobs/
      └── <2-char>/<blake3>  # Unveränderliche Attachments (>= 64 KB), inhaltsadressiert & dedupliziert
  ```
- **Kein ZIP im Live-Betrieb:** SQLite schreibt immer direkt auf `data.sqlite` (ACID, WAL, sofortiges Öffnen, crash-sicher auf Android).
- **Crash-Sicherheit für externe Blobs:** Schreiben folgt strikt der Reihenfolge *Temp-Datei schreiben → `fsync` → atomares `rename` nach `blobs/<ab>/<hash>` → Referenz in `data.sqlite` committen*. Ein Absturz dazwischen hinterlässt höchstens eine unreferenzierte Datei für den periodischen Garbage-Collector — niemals kaputte Referenzen.
- **2-Zeichen-Prefix-Sharding (`blobs/<ab>/<hash>`):** Hält Einzelverzeichnisse selbst bei 1 Mio.+ Attachments klein (schnelles `readdir` für GC/Export, keine NTFS-/Android-F2FS-Verzeichnis-Bremse) bei minimalem, OS-gecachtem Lookup-Overhead.
- **Portables Export-/Backup-Format (`.skra`):** Beim Exportieren, Teilen oder Sichern packt Skra das Bundle in eine einzelne **`.skra`-Archivdatei (ZIP-basiert)** — optional zusätzlich flacher `.sqlite`-, CSV- oder Excel-Export.
- **Pflicht-PRAGMAs beim Öffnen von `data.sqlite`:**
  - Eigene `PRAGMA application_id` (4-Byte-Skra-Kennung) & `PRAGMA user_version` (Engine-Formatversion)
  - `PRAGMA journal_mode = WAL`
  - `PRAGMA foreign_keys = ON`
  - `PRAGMA synchronous = NORMAL` (bei Engine-/Schema-Migrationen `FULL`)
  - Schneller `PRAGMA quick_check` beim Öffnen; vollständiger `PRAGMA integrity_check` vor/nach Migrationen.

### 2. Zwei-Schichten-Schema in SQLite

#### Schicht A — System-Katalog (`_skra_*`)
- `_skra_meta` — DB-UUID, Format-Version, `schema_version`, globale DB-Einstellungen
- `_skra_tables` — `table_id` (UUIDv7), `physical_name` (`t_<short_id>`), `api_name` (stabiler Skript-/`.d.ts`-Bezeichner), `display_name`, `description`, `sort_order`, `archived_at`
- `_skra_columns` — `column_id` (UUIDv7), `table_id`, `physical_name` (`c_<short_id>`), `api_name` (stabiler Skript-/`.d.ts`-Bezeichner), `display_name`, `field_type`, `type_config_json`, `constraints_json`, `sort_order`, `archived_at`
- `_skra_relations` — `relation_id` (UUIDv7), `source_table_id`, `source_column_id`, `target_table_id`, `kind` (`reference_1_to_n` | `composition_1_to_n` | `many_to_many`), `join_table_name`, `on_delete` (`restrict` | `set_null` | `cascade`), `reverse_api_name`, `reverse_display_name`
- `_skra_views` / `_skra_dashboards` / `_skra_scripts` — Deklarative Ansichten, Dashboards, Formulare, Skripte/Trigger
- `_skra_blobs` — Inhaltsadressierter Attachment-Katalog (`blake3_hash BLOB PRIMARY KEY`, `mime_type`, `size_bytes`, `storage_tier` (`inline` | `external`), `inline_data BLOB NULL`, `thumbnail_blob BLOB NULL`, `created_at`) — kleine Dateien/Thumbnails `< 64 KB` liegen direkt inline, größere Dateien unveränderlich in `blobs/<2-char>/<blake3>` (ermöglicht späteres Lazy-Sync auf Smartphones)
- `_skra_oplog` & `_skra_conflicts` — Zellenbasiertes HLC-Operation-Log und konservierte unterlegene Konfliktwerte
- `_skra_cell_issues` — Validierungs- und Typwechsel-Quarantäne pro Zelle (`issue_id`, `table_id`, `record_id`, `column_id`, `raw_value_json`, `issue_kind`, `severity`, `details_json`, `created_at`)
- `_skra_migrations` — Chronologisches Protokoll aller Engine- und Nutzer-Schema-Migrationen

#### Schicht B — Physische Nutzertabellen + automatische SQLite-Views
- Jede Nutzertabelle ist eine **echte physische SQLite-Tabelle** mit stabilen internen Bezeichnern:
  - Tabellenname: `t_<short_id>` (z. B. `t_019b...`)
  - Spaltenname: `c_<short_id>`
- **Feste Systemspalten jeder Nutzertabelle:**
  - `_id BLOB PRIMARY KEY` — 16-Byte **UUIDv7** (global eindeutig, zeitlich sortierbar, optimal für B-Tree-Lokalität und Keyset-Pagination)
  - `_created_at INTEGER NOT NULL` (UTC Epoch-ms)
  - `_updated_at INTEGER NOT NULL` (UTC Epoch-ms)
  - `_deleted_at INTEGER NULL` (Soft-Delete / Tombstone für Papierkorb, Undo & CRDT-Sync)
- **Begründung für stabile physische Namen:** Umbenennungen, Umlaute/Sonderzeichen, reservierte SQL-Keywords (`Order`, `Select`, `Group`) sowie parallele Offline-Umbenennungen beim Sync brechen niemals Relationen, Indizes, Formeln, Dashboards oder OpLog-Einträge.
- **Offener SQLite-Zugriff ohne Lock-in:** Nach jeder Schema-Änderung generiert Skra automatisch SQLite-`VIEW`s mit den aktuellen Display-Namen (`CREATE VIEW "Kunden" AS SELECT _id, c_... AS "Name" FROM t_... WHERE _deleted_at IS NULL`). Externe SQLite-Tools sehen damit sofort lesbare Tabellen und Spalten.

### 3. Semantisches Typensystem
Alle Feldtypen mappen auf eindeutige SQLite-Speicherrepräsentationen:

| Skra-Feldtyp | SQLite-Speicherung | Besonderheiten |
| :--- | :--- | :--- |
| `Text` | `TEXT` | Subtypen: Plain, Markdown, E-Mail, URL, Telefon; optional FTS5-Index |
| `Integer` | `INTEGER` | 64-bit signed |
| `Decimal` | `TEXT` (kanonisch) oder skalierter `INTEGER` | **Exakte Festkomma-Arithmetik** (z. B. für Geld/Währungen; niemals IEEE-754 `REAL`) |
| `Float` | `REAL` | Wissenschaftliche/Messwerte |
| `Boolean` | `INTEGER` (`0`/`1`) | Strikt boolesch |
| `Date` | `TEXT` (`YYYY-MM-DD`) oder `INTEGER` (Julian/Epoch-Day) | Kalenderdatum ohne Zeitzonen-Drift |
| `DateTime` | `INTEGER` (UTC Epoch-ms) | Optionale Zeitzonen-Konfiguration in `type_config` |
| `Duration` | `INTEGER` (ms) | Formatierung im Core |
| `SingleSelect` | `TEXT` (stabile Option-ID) | Option-Umbenennung ist O(1) im Katalog |
| `MultiSelect` | `TEXT` (kanonisches JSON-Array aus Option-IDs) | Stabile Option-IDs |
| `Relation (1:N)` | `BLOB` (FK auf `_id` der Zieltabelle) + Index | Echte SQLite `FOREIGN KEY`-Integrität |
| `Relation (N:M)` | Dedizierte Join-Tabelle `r_<short_id>` | Zwei indexierte `FOREIGN KEY`s + `_deleted_at` für Sync |
| `Formula` | Virtuell oder materialisierte Cache-Spalte | Abhängigkeitsgraph (DAG) in `skra-script`; materialisiert für schnelles Sortieren/Filtern |
| `Rollup` / `Lookup` | Virtuell oder materialisiert über Relation | `COUNT`, `SUM`, `AVG`, `MIN`, `MAX` |
| `Attachment` | `TEXT` (JSON-Array aus `blake3_hash`-Referenzen) | Zeigt auf `_skra_blobs` |
| `Json` | `TEXT` (validiertes JSON) | Escape-Hatch für halbstrukturierte Daten |

*(Hinweis: Für `Decimal` verwenden wir kanonische dezimale String-Repräsentation oder `i128`/skaliertes Integer mit expliziter Skala — konkrete Sortier-Collation/Binärkodierung für schnelle SQLite-Range-Queries wird in der Storage-Implementierungsspec präzisiert.)*

### 4. „Verzeihend, aber robust“: Validierung & Quarantäne
- **Immer hart durch SQLite geschützt:** Primärschlüssel, Foreign Keys (keine verwaisten Relationen), atomare Transaktionen.
- **Konfigurierbare Spalten-Constraints (`Hard` vs. `Soft`):**
  - `Required`, `Unique`, `Min/Max`, `Regex`, `AllowedValues` können pro Spalte als **Hard** (blockiert Commit) oder **Soft** (Commit erlaubt, Verstoß wird in `_skra_cell_issues` protokolliert und in der UI markiert) konfiguriert werden.
  - Ermöglicht schnelle mobile Datenerfassung und Import unsauberer CSVs ohne Frust, während kritische Tabellen (z. B. Buchhaltung) strikt erzwungen werden können.
- **Kein stiller Datenverlust bei Typwechseln:**
  - Nicht-konvertierbare Werte (z. B. `"ca. 50€"` beim Wechsel `Text` → `Decimal`) werden niemals still zu `NULL` verworfen.
  - Der Originalwert bleibt in `_skra_cell_issues` (Quarantäne) erhalten, bis der Nutzer ihn bereinigt oder bestätigt.

### 5. Erstklassige, atomare Migrationen

#### Ebene 1 — Engine- & Katalog-Migrationen (Skra-Upgrades)
- Gesteuert über `PRAGMA user_version` und `_skra_meta`.
- Vor jeder Engine-Migration: automatisches Backup über die SQLite Online-Backup-API (`backups/pre-engine-v<old>-<ts>.sqlite`), `PRAGMA integrity_check`, atomare Forward-Migration, erneuter `PRAGMA integrity_check`.

#### Ebene 2 — Nutzer-Schema-Migrationen (`SchemaOp`-Commands)
- Jede Schema-Änderung läuft als typisierter `SchemaOp`-Command über die Command-Schicht (protokolliert in `_skra_migrations` und `_skra_oplog` → Undo- und Sync-fähig).
- **Dry-Run vor Ausführung (`preview_schema_op`):** Riskante Operationen (Typwechsel, neue `Unique`/`Required`-Constraints, Löschen/Umbenennen von Relationen/Spalten) werden über einen rein analytischen Read-Only-Durchlauf (ohne Datenbank-Mutation) simuliert und liefern einen strukturierten **Impact-Report** (konvertierbare Zeilen, Konfliktzeilen, betroffene Formeln/Skripte/Relationen) — für UI-Bestätigungen und KI-Agenten.
- **Atomarer SQLite-Table-Rebuild:** Für Änderungen, die SQLites `ALTER TABLE` nicht nativ erlaubt, führt `skra-storage` das offizielle SQLite-12-Schritte-Rebuild-Verfahren innerhalb von `BEGIN IMMEDIATE` aus, inklusive `PRAGMA foreign_key_check` vor `COMMIT` und Neu-Erstellung aller Indizes und lesbaren SQLite-`VIEW`s.
- **Undo-Log-Fencing:** Nach Table-Rebuilds, irreversiblen `Purge`-Operationen sowie Remote-Sync-Merges wird `_skra_undo_log` explizit gefenced/geleert, sodass lokale Undos niemals inkonsistente Vorzustände über inkompatible Schema- oder CRDT-Grenzen zurückspielen.
- **Soft-Delete vor `PURGE`:** Gelöschte Tabellen und Spalten werden zunächst nur archiviert (`archived_at`), sodass sofortiges Undo möglich ist. Physisches Entfernen + `VACUUM` erfolgt erst auf explizite Aktion oder nach Aufbewahrungsfrist.

---

## Konsequenzen

- **Positiv:** Echte SQLite-Performance (Indizes, Foreign Keys, WAL), volle Crash-Sicherheit auf Android und Desktop, offene Ein-Datei-Portabilität, sichere Umbenennungen, verlustfreie Typwechsel und vollständige Vorbereitung auf Sync und KI-Agenten.
- **Trade-offs:** Die Table-Rebuild-Engine, Quarantäne-Verwaltung (`_skra_cell_issues`) und automatische `VIEW`-Synchronisierung erfordern sehr sorgfältige Implementierung sowie intensive Property-, Fuzzing- und Mutation-Tests in `skra-storage`.
