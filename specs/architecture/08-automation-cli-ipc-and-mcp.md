# 08 — Programmatic Interfaces, Unified Action Bus, CLI, IPC, MCP & Automation Security

Verbindliche Architektur- und Sicherheits-Spezifikation für alle programmatischen Schnittstellen von Skra (**CLI**, **Desktop Local IPC**, **MCP `stdio`**, **opt-in Local HTTP**, **Android Share/Intents** und **AI/BYOK**).

Entworfen nach einem 3-teiligen Red-Team- & Codebase-Audit gegen `skra-model`, `skra-storage`, `skra-query`, `skra-script`, `skra-sync`, `skra-render`, `skra-cli` und `skra-ffi` mit drei Zielen:
1. **Volle Parität statt „80 %-API“:** Jede Kernfähigkeit der App läuft über denselben `ActionDispatcher` — kein Funktionsloch zwischen UI, KI und Automatisierung.
2. **Zero-Breaking-Change-Vertrag:** Strikte Envelope-Versionierung, Idempotency, Optimistic Concurrency, permanente Fehler-/Exit-Codes und CI-Kompatibilitäts-Gate.
3. **Fail-Closed-Sicherheit & Nebenläufigkeit:** Keine offenen Ports per Default, keine Scope-Eskalation über Formeln/Skripte/Undo, kein Prompt-Injection-Bypass, kein Live-Desktop-vs.-CLI-Race.

---

## 1. Unified Action Bus (`crates/skra-action`) & Compile-Time-Parität

UI, KI/BYOK, CLI, Local IPC, MCP, opt-in HTTP und Android-Automation sind ausschließlich dünne Transport-Adapter über eine einzige Kern-Schicht **`crates/skra-action`** (`#![forbid(unsafe_code)]`, panic-free):

```text
  Manual UI (GPUI / Compose) ──┐
  AI / BYOK Tool Calls ────────┤
  skra CLI (JSON / NDJSON) ────┼──▶ ActionDispatcher (CallerContext + Scope + Risk + Audit)
  Desktop Local IPC / MCP ─────┤         │
  Opt-in Local HTTP (127.0.0.1)┤         ├──▶ skra-query / skra-render (Reads & Views)
  Android Share / Tasker ──────┘         ├──▶ skra-storage (Atomic TX + OCC + Idempotency + Audit)
                                         ├──▶ skra-script (Scoped TxScriptHost / Formulas)
                                         └──▶ skra-sync (Serialized Sync / Conflicts / Checkpoints)
```

### 1.1 `CallerContext` & 4-Stufen-Risikomatrix
Jeder Aufruf trägt einen nicht fälschbaren `CallerContext` (vom Transport gesetzt, nie vom Payload):
- `ManualUi` (direkte Nutzerinteraktion in Desktop/Android)
- `Cli { interactive_tty: bool }`
- `AiAssistant { client_id, approval_policy }` (BYOK oder MCP)
- `ExternalApi { token_id, scopes }` (opt-in HTTP oder Android-Automation)
- `Script { script_id, depth }` (Stage-2-Trigger / Action-Skripte)

Jede Aktion ist statisch einer von vier Risikostufen zugeordnet:
- **Tier 0 (`Read`):** Queries, Suche, Katalog, `.d.ts`, `schema.json_schema`, `dry_run` / `preview`.
- **Tier 1 (`Write` — begrenzt, reversibel):** `record.insert`, `record.update`, `record.upsert`, `relation.link/unlink` innerhalb harter Blast-Radius-Limits.
- **Tier 2 (`HighImpact` — Schema / Bulk / Soft-Delete / Script):** Alle reversiblen `SchemaOp`s, `record.soft_delete`, Bulk-Batches oberhalb Tier-1-Limit, `script.create` (immer `Untrusted`). Erfordert für `AiAssistant`/`ExternalApi` out-of-band Bestätigung (s. §5.3) + automatisches Pre-Mutation-Online-Backup.
- **Tier 3 (`Irreversible` / Privilege-Bearing — HARD-DENIED für `AiAssistant`, `ExternalApi`, `Script`):** `PurgeTable`, `PurgeColumn`, `SetScriptTrust(Trusted)`, `blob.gc`, Sync-Key-Ops, Host-Pfad-Export/Backup, globales `Undo`/`Redo`. Ausschließlich `ManualUi` (oder interaktives `/dev/tty` in der CLI).

### 1.2 Compile-Time- & CI-Paritätsgarantie (kein Drift möglich)
- Ein geschlossenes Enum `ActionId` + erschöpfendes `command_action_id(&Command)` / `schema_op_action_id(&SchemaOp)` **ohne `_ =>`-Wildcard** erzwingt zur Compile-Zeit, dass jede neue `Command`- oder `SchemaOp`-Variante explizit `Scope`, `RiskTier`, `McpExposure`, `IntentExposure`, `IdempotencyPolicy`, `supports_dry_run`, `batchable`, `cli_path` und `http_route` deklariert.
- **Codegen-Gate (`schemars` hinter Feature `json-schema`):**
  - `schemars` / `schemars_derive` werden in `xtask/src/guardrails.rs` explizit zu `FORBIDDEN_FFI_LIB_CRATES` hinzugefügt, damit die Android-`.so` minimal bleibt.
  - `cargo xtask codegen-schemas --check` (in **`cargo tier1`**) erzeugt und prüft deterministisch Draft-2020-12-Schemas mit rekursivem `"additionalProperties": false`:
    - `schemas/commands/command.schema.json` (ersetzt handgepflegte Datei)
    - `schemas/protocol/envelope.schema.json`
    - `schemas/protocol/errors.schema.json`
    - `schemas/protocol/actions.manifest.json` (einzige Quelle für MCP-Tool-Registrierung, CLI-Help, OpenAPI & Client-Codegen)
  - `cargo xtask check-api-compat` (in **`cargo tier2`**) prüft gegen eingefrorene `schemas/compat/v1.baseline.json` und blockt Breaking Changes (entfernte Action/Error-Codes, neue Pflichtfelder, veränderte Exit-Codes).

---

## 2. Vollständige Capability-Matrix (schließt die „20 %-Lücke“)

Zusätzlich zu den bestehenden `Command`- und `QuerySpec`-Operationen deckt der Action Bus explizit alle Power-User- und Automatisierungs-Bedürfnisse ab:

| Domäne | Aktionen | Hinweise / notwendige Core-Ergänzungen (Engine v6) |
| :--- | :--- | :--- |
| **Discovery & Meta** | `system.capabilities`, `db.info`, `db.stats`, `db.migrations`, `schema.catalog`, `schema.dts`, `schema.dump`, `schema.json_schema` | Runtime JSON-Schema pro Tabelle (für LLM-Extraktion & Webhook-Validierung); erweitertes `.d.ts` inkl. Rollups, Views, Scripts & Constraints |
| **Query & Search** | `record.get`, `record.query`, `record.aggregate`, `record.search`, `record.find_form`, `relation.list_links`, `issues.list` | Dual-Addressing (`api_name` oder UUIDv7), `key_format: "api_name" \| "id"`, Keyset-Pagination + NDJSON-Streaming |
| **Data Mutations** | `record.insert`, `record.update`, `record.upsert`, `record.soft_delete`, `record.restore`, `relation.link`, `relation.unlink`, `batch.execute` | **`record.upsert`** (`match_by` auf Unique-Spalten); **`dry_run: true`** via `SAVEPOINT`-Rollback (gibt Diff, Cascade-Anzahl & Formel-Updates zurück); **`batch.execute`** (`all_or_nothing` Default + `$ref` für atomare Parent+Child-Inserts, opt-in `continue_on_error`) |
| **Schema** | `schema.preview`, `schema.apply` | `expected_schema_version` CAS-Guard; `Purge*` auf Tier 3 |
| **Views & Dashboards** | `view.{list,get,upsert,delete,query,render}`, `dashboard.{list,get,upsert,delete,render}`, `chart.render_{scene,svg}` | **Engine v6:** `api_name` + Unique-Index für `_skra_views`, `_skra_dashboards`, `_skra_import_profiles`; eigenständiges `RenderEngine::render_view` |
| **Scripts & Formeln** | `formula.{analyze,eval_preview}`, `script.{list,get,upsert,set_trust,archive,run}` | `script.run` mit `dry_run: true` (`SAVEPOINT`) + in FFI/CLI freischalten; `ScriptDbHost` um `query`, `link`, `upsert` erweitern (mit `EffectiveScope`!) |
| **Blobs (Out-of-Band)** | `blob.{meta,list,gc}`, `blob.put_stream` / `put_file`, `blob.get_stream` / `export_file` | **Nie** >64 KiB Base64 in JSON! 64-KiB-Chunk-Streaming (Limit 64 MiB); `get_blob_meta` public machen |
| **Import / Export** | `import.{preview,run}`, `import.profile.{list,upsert,delete}`, `export.{table,archive,sqlite}`, `import.archive` | Gespeicherte Profile per `api_name` ausführbar; HTTP/MCP streamen Bytes statt Host-Dateipfade anzunehmen |
| **History & Wartung** | `history.{status,list,undo,redo}`, `history.undo_own_tx`, `maintenance.{verify,backup,wal_checkpoint}` | `_skra_undo_log` auslesbar; eigene `caller_kind`/`caller_id`-Spalten gegen Undo-Hijacking |
| **Change Feed** | `changes.since`, `changes.watch` | Einheitliche monotone `revision` (`change_seq`) über lokale Commits **und** remote Sync-Applies; `skra watch` / IPC / SSE mit `resync_required`-Fail-Closed |
| **Sync & Konflikte** | `sync.{status,push,pull,run,lan}`, `sync.conflicts.{list,resolve}`, `sync.checkpoint.{create,restore}`, `sync.blobs.{list_lazy,fetch}` | Volle Parität zwischen Rust-Core, CLI und FFI |
| **Reports (M8 reserviert)** | `report.{list,upsert,render}` | Namespace für Typst-Reports (PDF / PDF-A3 / ZUGFeRD) von Anfang an reserviert |

### 2.1 Dual Addressing (`EntityRef`: UUIDv7 oder `api_name`)
- `ApiName` (`^[a-z][a-z0-9_]{0,63}$`, nie Bindestrich) und UUIDv7 (36 Zeichen mit 4 Bindestrichen) sind **mathematisch disjunkt**.
- Ein zentraler `CatalogResolver` in `skra-action` akzeptiert `{ "id": "..." }`, `{ "api_name": "..." }` oder eindeutige Kurzstrings (`"invoices"` vs. `"0194..."`).
- **Strikte Regeln:**
  1. **Kein implizites `display_name`-Matching** in programmatischen APIs (verhindert stille Fehlzuordnungen nach Umbenennungen).
  2. `ByApiName` löst ausschließlich aktive Entitäten (`archived_at IS NULL`) auf; archivierte Entitäten nur per UUIDv7.
  3. Gibt ein Payload dieselbe Spalte gleichzeitig per UUID und per `api_name` an, schlägt die Validierung fail-closed mit `SKRA_AMBIGUOUS_REFERENCE` fehl.
  4. Antworten enthalten immer sowohl die stabile UUIDv7 als auch den aktuellen `api_name`.

---

## 3. Wire-Vertrag, Zero-Breaking-Change-Versionierung, Idempotency & Fehler-Taxonomie

### 3.1 Vier orthogonale Versionsachsen
1. **Wire Protocol Version** (`api_version`: `"v0.1"` → `"v1"`): Envelope, Actions, Error-Codes.
2. **Engine Storage Format** (`PRAGMA user_version`: `5` → `6`): SQLite `_skra_*`-DDL.
3. **Logical Schema Version** (`_skra_meta.schema_version`): User-Tabellen-/Spalten-Version.
4. **Binary SemVer** (`CARGO_PKG_VERSION`).

### 3.2 Adjacent-Tagged Envelopes & Evolutionsregeln
- **Adjacent Tagging** (`"action": "record.insert"` + `"payload": { ... }`) statt `#[serde(flatten)]`, damit `#[serde(deny_unknown_fields)]` auf **allen** Input-DTOs (inkl. bestehender `Command`/`SchemaOp`/`QuerySpec`-Structs — schließt Invariante-#3-Lücke!) sauber greift.
- **RequestEnvelope:** `api_version`, `request_id` (max 128 ASCII), `action`, `idempotency_key?`, `dry_run`, `caller_context` (explizite `locale`, `utc_offset_minutes`, `local_today`, `now_utc_ms` — Invariante #6!), `preconditions` (`expected_schema_version`, `expected_updated_at`, `expected_revision`), `payload`.
- **ResponseEnvelope:** `api_version`, `request_id`, `ok`, `data`, `error`, `warnings`, `meta` (`db_id`, `schema_version`, `revision`, `hlc`, `dry_run`, `idempotency`, `pagination`, `duration_ms`).
- **Strikte Regeln innerhalb einer Major-Version (`v1`):**
  - **Inputs fail-closed:** Unbekannte Felder → `SKRA_UNKNOWN_FIELD` (Exit 2, HTTP 400); unbekannte `api_version` → `SKRA_UNSUPPORTED_PROTOCOL`.
  - **Outputs additiv:** Clients müssen unbekannte Felder in Antworten ignorieren. Keine entfernten/umbenannten Felder, keine Typänderungen, keine neuen Pflichtfelder.
  - **Pre-1.0 → `v1`:** Solange vor Stable entwickelt wird, läuft der Vertrag explizit unter `"v0.1"` (`stability: "alpha"`); vor `v1`-Freeze wird `schemas/compat/v1.baseline.json` eingefroren, `"v0.x"` läuft mindestens einen Minor-Zyklus mit `SKRA_DEPRECATED`-Warnung + `Sunset`-Header weiter.

### 3.3 Crash-Atomare Idempotency & Optimistic Concurrency (Engine v6)
- **Lokale Tabelle `_skra_idempotency`** (`STRICT`, **nicht gesynct**, beim Checkpoint-Rebootstrap leer neu angelegt, in `verify()` geprüft):
  - Key: `(scope_key, idempotency_key)` + `request_hash` (`BLAKE3` über kanonisches JSON vor `api_name`-Auflösung) + `response_json` + `expires_at`.
  - Läuft in **derselben `BEGIN IMMEDIATE`-Transaktion** wie die Mutation (Invariante #4):
    - Gleicher Key + gleicher Hash → cached Replay (`status: "replayed"`), null doppelte Zeilen/OpLog/Undo-Einträge.
    - Gleicher Key + anderer Hash → **`SKRA_IDEMPOTENCY_CONFLICT`** (HTTP 409, Exit 5, `retryable: false`).
    - Nur erfolgreiche Commits werden gecacht; gebunden auf Default-TTL `24 h`, max `10.000` Zeilen, max `256 KiB` pro gecachter Antwort, opportunistisches Pruning (max 256 Zeilen/Tx).
- **Strikt monotones `_updated_at`:** In `crates/skra-storage/src/records/mod.rs` wird `now_ms()` durch `now_ms().max(existing.updated_at.saturating_add(1))` ersetzt — damit sind sub-Millisekunden-Kollisionen beim Optimistic Locking (`expected_updated_at` / HTTP `If-Match: "r1:<updated_at>"`) ohne User-Tabellen-DDL-Änderung ausgeschlossen.

### 3.4 Permanente Fehler-Codes & POSIX-CLI-Exit-Codes
Eine einzige `ApiError`-Struktur (`code: SKRA_*`, `category`, `http_status`, `exit_code`, `retryable`, `retry_after_ms?`, `message` ohne Host-Pfade, `params`, `details: Vec<FieldErrorDetail>`) speist FFI, CLI, IPC, MCP und HTTP:

| Exit | Kategorie | HTTP | Beispiele |
| :---: | :--- | :---: | :--- |
| `0` | Success | `200`/`201` | `ok: true` |
| `2` | Usage / Protocol | `400` | `SKRA_USAGE`, `SKRA_INVALID_JSON`, `SKRA_UNKNOWN_FIELD`, `SKRA_UNSUPPORTED_PROTOCOL`, `SKRA_INVALID_CURSOR` |
| `3` | Validation / Semantic | `422` | `SKRA_VALIDATION`, `SKRA_AMBIGUOUS_REFERENCE`, `SKRA_FORMULA_CYCLE`, `SKRA_CONFIRMATION_REQUIRED` |
| `4` | Not Found | `404` | `SKRA_TABLE_NOT_FOUND`, `SKRA_RECORD_NOT_FOUND`, `SKRA_VIEW_NOT_FOUND`, `SKRA_BLOB_NOT_FOUND` |
| `5` | Conflict / OCC / Shield | `409`/`412` | `SKRA_OPTIMISTIC_LOCK_CONFLICT`, `SKRA_SCHEMA_VERSION_CONFLICT`, `SKRA_IDEMPOTENCY_CONFLICT`, `SKRA_DELETE_RESTRICTED`, `SKRA_SYNC_SHIELD_*` |
| `6` | Permission / Security | `401`/`403` | `SKRA_UNAUTHENTICATED`, `SKRA_PERMISSION_DENIED`, `SKRA_READ_ONLY_MODE`, `SKRA_UNTRUSTED_SCRIPT`, `SKRA_APPROVAL_REQUIRED` |
| `7` | Transient / Locked / Budget | `503`/`408`/`429` | `SKRA_LOCKED_RETRYABLE`, `SKRA_QUERY_TIMEOUT`, `SKRA_SCRIPT_TIMEOUT`, `SKRA_RATE_LIMITED` |
| `1` | Internal / Corrupt / I/O | `500` | `SKRA_INTERNAL`, `SKRA_IO_ERROR`, `SKRA_CORRUPTED_DATABASE`, `SKRA_VERIFICATION_FAILED` |

### 3.5 Streaming (`NDJSON`) & Resumable `watch`
- Große Queries/Exporte streamen in Keyset-Seiten (`limit = 500`) innerhalb eines WAL-Read-Snapshots als **Framed NDJSON** (`meta` → `row`* → `done` | `error`) oder `jq`-freundliches `--flat` (Fehler auf `stderr` + Exit-Code, nie stilles Abschneiden).
- **`changes.watch` (`skra watch` / IPC / HTTP SSE `Last-Event-ID`):** Arbeitet cursor-basiert auf der monotonen `revision` (In-Process-Commit-Broadcast + begrenztes Chunk-Lesen `LIMIT 256`; Cross-Process über WAL-Wakeup). Ist `since_revision` bereits kompaktiert oder `db_id` nach Rebootstrap geändert, sendet der Stream fail-closed `{"type":"resync_required", ...}` statt stiller Datenlücken.

---

## 4. Desktop Live-Instance IPC vs. CLI/MCP-Nebenläufigkeit

Red-Team-Befund: Direkte CLI-Schreibzugriffe parallel zu einer offenen `skra-desktop`-Instanz würden `QueryEngine`-Caches veralten lassen, `cleanup_tmp()` laufende Uploads löschen, prozesslokale `sync_lock`s umgehen und die globale `_skra_undo_log`-Redo-Queue zerstören.

### Verbindliche Lösung (Zero-`unsafe` im Core; dünne OS-Glue-Crate `skra-ipc`)
1. **Ein Multiplexer-Socket pro Benutzer + OS-Kernel-Lock (keine PID-Dateien, kein `/tmp`):**
   - **Runtime-Dir:** Linux `$XDG_RUNTIME_DIR/skra` (per `lstat` verifiziert: echtes Verzeichnis, kein Symlink, `uid == geteuid()`, `mode & 0o077 == 0`), Fallback `$HOME/.local/state/skra/run` (`0700`); macOS `~/Library/Application Support/skra/run` (`0700`); Windows `\\.\pipe\skra-ipc-<blake3_16hex(user_sid)>-v1` mit `FILE_FLAG_FIRST_PIPE_INSTANCE | PIPE_REJECT_REMOTE_CLIENTS` und Owner-SID-DACL.
   - **Fester kurzer Socket-Name:** `<run_dir>/ipc-v1.sock` (sicher < 80 Bytes gegen das 104-Byte-`sun_path`-Limit).
   - **Crash-sicheres Lock:** `skra-desktop` holt beim Start **`std::fs::File::try_lock()`** (Rust 1.89 stdlib, automatisch vom OS bei `SIGKILL` freigegeben) auf `<run_dir>/desktop.lock`, entfernt erst dann ggf. einen verwaisten Socket und bindet `ipc-v1.sock` (`0600`). Jede Verbindung prüft `SO_PEERCRED` / `getpeereid` (`peer_uid == geteuid()`).
2. **Zwei-Faktor-`BundleIdentity` (`sqlite_file_id` + `db_id`):**
   - Identifiziert jedes offene Bundle über `(dev, ino)` bzw. Windows `(vol_serial, file_index)` der `O_NOFOLLOW`-geöffneten `data.sqlite` **UND** `manifest.json::db_id`.
   - Verhindert zuverlässig Fehlrouting nach `cp -r Finanzen Finanzen-Test` (gleiche `db_id`, andere `sqlite_file_id`) sowie Symlink-/Case-Probleme.
   - Desktop verwaltet pro Prozess eine zentrale `OpenBundleRegistry: HashMap<BundleIdentity, Arc<LiveBundle>>` (Multi-Window auf dieselbe DB teilt eine `Arc<Database>`).
3. **Verbindliches Routing & Cross-Process-Bundle-Lock:**
   - Exklusive Writer-Locks liegen im lokalen Runtime-Dir (`<run_dir>/locks/<blake3(sqlite_file_id)>.lock`) — **niemals** im Bundle-Ordner (hält Cloud-Sync-Ordner sauber).
   - **CLI / MCP-Ablauf:**
     1. Kurzer Connect (200 ms Timeout) zu `ipc-v1.sock` + `Hello { sqlite_file_id, db_id, canonical_path }`.
     2. Hat `skra-desktop` das Bundle offen → **100 % aller Reads, Writes, Syncs und Maintenance-Ops routen über den Live-Desktop-`ActionDispatcher`** (sofortiges `cx.notify()`-UI-Update, gemeinsamer `writer`, gemeinsamer `sync_lock`, kein `cleanup_tmp()`-Race).
     3. Ist das Bundle nicht offen: reine Reads laufen über `open_readonly_validated`; Writes/Sync holen erst das Cross-Process-Bundle-Lock (`try_lock` mit sauberem Retry/`SKRA_LOCKED_RETRYABLE`).
   - **Graceful Window Close:** Beim Schließen setzt `LiveBundle` ein `closing`-Flag, lehnt neue IPC-Calls mit `BUNDLE_CLOSING` ab (Client fällt sauber zurück) und wartet laufende Transaktionen ab.
   - **Defense-in-Depth:** Desktop prüft bei Window-Focus `PRAGMA data_version`, um selbst externe Dritt-SQLite-Zugriffe sofort im UI nachzuladen.

---

## 5. Sicherheits-Härtung (Scope-Eskalation, KI-Schutz, HTTP & Android)

### 5.1 Schließung aller 9 Scope- & Eskalationspfade im `ActionDispatcher`
1. **Script-Trust-Sperre:** Nicht-`ManualUi`-Caller können niemals `ScriptTrust::Trusted` setzen (`CreateScript` wird auf `Untrusted` gezwungen; `SetScriptTrust(Trusted)` und `UpdateScript` auf bestehenden `Trusted`-Skripten sind gesperrt bzw. degradieren auf `Untrusted`).
2. **Scoped `TxScriptHost`:** `EffectiveScope` wird tief in `TxScriptHost` durchgereicht; jeder Trigger- oder Action-Skript-Zugriff auf eine fremde Tabelle schlägt fail-closed mit `SKRA_PERMISSION_DENIED` fehl (sanitierte Fehlermeldungen ohne Tabellen-/Datenleak).
3. **Formel-Exfiltrationsschutz:** `analyze_formula()` prüft vor Ausführung, ob der Caller `read`-Scope auf jede referenzierte `FormulaDep::RelationColumn.remote_table_id` hat; kumulatives Batch-Deadline-Cap (z. B. 1.500 ms) gegen Lock-DoS.
4. **Query-AST-Prüfung gegen Blind-Oracles:** `FilterExpr`-Walker blockt `RelationMatches` / `RelationIn` / `RelationHasAll` auf Tabellen außerhalb des `read`-Scopes; projizierte Cross-Table-Rollups/Formeln werden fail-closed abgewiesen.
5. **Scope-gefilterte Metadaten & Blobs:** `catalog`, `search_global`, `list_cell_issues`, `list_views`/`dashboards` filtern strikt auf erlaubte `table_id`s; `blob.get` unter Table-Scope prüft aktive Referenz in einer erlaubten Tabelle.
6. **Kein Host-Dateipfad über HTTP oder MCP:** Externe HTTP-/MCP-Caller dürfen **niemals** beliebige lokale Dateipfade an `export`/`import`/`backup`/`blob` übergeben (verhindert `/etc/passwd`-Read oder `~/.ssh/authorized_keys`-Write). Daten fließen ausschließlich gebunden als Stream; Voll-DB-Exporte (`export_skra_archive`, `export_flat_sqlite`, `backup`) sind für Table-Scoped- und AI-Caller gesperrt.
7. **Cascade- & FK-Scope-Check:** `collect_cascade_closure` prüft vor Commit alle betroffenen Zieltabellen gegen den `write`-Scope; `CreateRelatedStub` / `LinkRecords` erfordern expliziten Target-Scope.
8. **Undo-Isolation:** Globales `Undo`/`Redo` ist für `ExternalApi` und `Script` gesperrt; `AiAssistant` darf nur `history.undo_own_tx { tx_id }` (gleiche `(caller_kind, caller_id)` + erneute Scope-Prüfung).
9. **Purge-Sperre:** `PurgeTable` / `PurgeColumn` sind für `AiAssistant`, `ExternalApi`, `Script` hart gesperrt (kein JSON-Boolean-Bypass über `confirm_irreversible: true`).

### 5.2 Schutz gegen Indirect Prompt Injection (MCP & BYOK)
Untrusted Daten in einer Skra-Zelle dürfen eine angeschlossene KI niemals zu Massenlöschungen oder Schema-Zerstörung verleiten:
- **MCP Standard = `--read-only`:** Schreib-Tools (`--allow-writes`) und Schema-Tools (`--allow-schema`) sind explizites Opt-in.
- **Kaskaden-sensitiver Blast-Radius & Rolling Circuit Breaker:** `collect_cascade_closure` zählt alle indirekt betroffenen Kindzeilen mit (1 Parent-Delete mit 500 Kindern zählt als **500**). Harte Limits pro Request (z. B. max 25 Schreibzeilen / max 5 Soft-Deletes) **und** rollierendes 5-Minuten-Fenster pro `(caller_id, db_id)` (z. B. max 200 Writes / 20 Deletes) — Überschreitung sperrt weitere Mutationen bis zur expliziten Freigabe durch den Menschen.
- **Nicht fälschbares Two-Phase-Approval (`plan_hash`):** Tier-2-Aktionen erzeugen ein Dry-Run-Ergebnis samt `plan_hash = BLAKE3(canonical_action || schema_version || db_id)`. Läuft `skra-desktop`, öffnet sich ein natives **Desktop-Approval-Sheet**; nur ein echter Klick erteilt eine 60 s gültige Einmal-Freigabe genau für diesen `plan_hash` (TOCTOU-sicher).
- **Atomares, gerätelokales `_skra_audit_log` (Engine v6):** Wird in derselben `BEGIN IMMEDIATE`-Transaktion geschrieben (nicht gesynct, bei portablen Exporten entfernt, auf 50.000 Einträge begrenzt) und verlinkt über `tx_id` auf `_skra_undo_log` für **1-Klick-Revert** in der UI.

### 5.3 Opt-in Local HTTP Härtung (`127.0.0.1`, standardmäßig AUS)
- Bindet ausschließlich an `127.0.0.1:<port>`.
- **DNS-Rebinding-Schutz:** Strikt genau ein `Host`-Header `== 127.0.0.1:<port>` (sonst `421 Misdirected Request`, auch kein `localhost`-Alias).
- **CSRF-/CORS-/PNA-Schutz:** Jeder Request mit `Origin`-Header oder cross-site `Sec-Fetch-Site` wird sofort mit `403` abgelehnt; niemals CORS-Header senden; `Authorization: Bearer <token>` auf **100 %** aller Routen (nie `?token=` in URLs); striktes `Content-Type: application/json` bei JSON-Writes.
- **Stored-XSS-Schutz bei Blobs:** `Content-Disposition: attachment`, `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox`, `Cache-Control: no-store`.
- **Token-Hygiene:** Format `skra_tok_v1_<8hex_id>_<256bit_secret>` (in `Zeroizing`, einmalig bei Erstellung angezeigt), gebunden an genau eine `db_id` + explizite Scopes. Gerätelokale Speicherung ausschließlich als `blake3::keyed_hash(os_keychain_pepper, secret)` in `~/.config/skra/api_tokens.json` (`0600`, atomar geschrieben, **niemals** in der gesyncten SQLite-DB!). Prüfung via `subtle::ConstantTimeEq` mit Dummy-Hash gegen Timing-Oracles.
- **Limits:** Max 32 TCP-Verbindungen, max 4 parallele Requests/Token, Header-Timeout 5 s, Body-Limit 2 MiB JSON / 64 MiB Streaming-Blob, Per-Token Rate-Limiter + Auth-Backoff (`429`).

### 5.4 Android-Automatisierung (Share Sheet, Deep Links & Opt-in Tasker/MacroDroid)
1. **Share Sheet (`ShareCaptureActivity`, `exported="true"`):** Öffnet immer ein sichtbares Compose-Bestätigungs-Sheet (nie stilles Auto-Speichern). Akzeptiert ausschließlich `content://`-URIs (blockt `file://` **und** Skras eigenen `FileProvider`, damit keine fremde App Skra dazu bringt, seine eigene `data.sqlite` als Attachment einzubinden!), 64-MiB-Streaming-Cap.
2. **Deep Links (`skra://open/...`):** Ausschließlich **Read-Only-Navigation** (Tabelle/View/Datensatz öffnen). Keine Mutationen, keine Skripte, keine Secrets in URIs.
3. **Opt-in Automation (Tasker / MacroDroid):** Im Manifest standardmäßig deaktiviert (`android:enabled="false"`), nur über Settings freischaltbar. Nutzt kein `skra://`-URL-Schema (blockt Browser-`intent://`), sondern verifizierte Caller-Identität (`Binder.getCallingUid()` / `getLaunchedFromPackage()` + gepinnter `(packageName, signingCertSha256)`) plus ein in **Android Keystore** hinterlegtes Per-Automation-Secret. Unbeaufsichtigt nur nicht-destruktive, eng gescopte Aktionen; Rückgabe ausschließlich synchron (`setResult()` / Binder, nie implizite Broadcasts, alle `PendingIntent`s `FLAG_IMMUTABLE`, null Logging von Extras/Zellwerten).
4. **Prozessweite `SessionRegistry` in `Application`:** `MainActivity` und Background-Automation teilen dieselbe `Arc<SkraSession>` (gemeinsamer `writer`, gemeinsamer `sync_lock`, Live-Compose-`SharedFlow`-Updates).

---

## 6. Umsetzungs-Reihenfolge (sauber in die Roadmap eingehängt)

1. **Stufe A (Core-Fundament vor/parallel zu M5 — Engine Format v6):**
   - `#[serde(deny_unknown_fields)]` auf Input-DTOs (`skra-model`), strikt monotones `_updated_at` (`skra-storage`), Migration v6 (`api_name` für Views/Dashboards/ImportProfiles + lokale Tabellen `_skra_idempotency` und `_skra_audit_log` + `caller_kind`/`caller_id` auf `_skra_undo_log` + unified `change_seq`).
2. **Stufe B (`crates/skra-action` + `xtask` Parity Gates):**
   - `ActionId`/`ActionMeta`, `CatalogResolver` (`EntityRef`), `RequestEnvelope`/`ResponseEnvelope`, `ApiError`, `ActionDispatcher` (Scopes, Blast-Radius, Dry-Run-`SAVEPOINT`, Idempotency, Audit) + `cargo xtask codegen-schemas --check` in `tier1` + `check-api-compat` in `tier2`.
3. **Stufe C (Desktop M5 Integration):**
   - `crates/skra-ipc` (UDS/Named-Pipe Multiplexer + `try_lock()` + `BundleIdentity`), `skra-cli` auf `skra-action` + POSIX-Exit-Codes + `watch` + NDJSON umstellen, `skra mcp <bundle>` (`stdio`, Read-Only-Default), natives Desktop-Approval-Sheet & Activity/Revert-Timeline, optionales Opt-in Local HTTP.
4. **Stufe D (Android M6 Integration):**
   - `SessionRegistry`, `ShareCaptureActivity`, Read-Only-Deep-Links, opt-in Tasker/MacroDroid-Plugin mit Keystore-Secret.
