# Audit 001: Full Rust Core Red-Team & Architecture Review (M0–M3)

- **Audit-ID:** `AUD-2026-12-29-001`
- **Datum:** `2026-12-29`
- **Status:** `closed`
- **Scope:** Gesamter Rust-Core (`skra-model`, `skra-storage`, `skra-query`, `skra-script`, `skra-sync`, `skra-ffi`, `skra-cli`, `xtask`, `fuzz`, `Cargo.toml`, `deny.toml`, `.github/workflows/ci.yml`, `specs/`)
- **Basis-Commit:** `8d75827`
- **Abschluss-Commit:** `main` (SSH-signierter Audit-001-Abschluss-Commit)
- **Audit-Teams:** 10 parallele Subagenten (5 Teams × 2 Winkel: `Sec-A/B`, `Data-A/B`, `Perf-A/B`, `Arch-A/B`, `Test-A/B`)
- **Re-Verifikation:** Abgeschlossen (`2026-12-30`, 21 Runden unabhängige Verifikation; 38/38 Findings `PASS`, 2 `wontfix` für M4, 0 `open`)

## Zusammenfassung

| Severity | Gemeldet (verifiziert) | `open` | `fixed` | `closed` | `wontfix` |
| --- | ---: | ---: | ---: | ---: | ---: |
| CRITICAL | 10 | 0 | 0 | 10 | 0 |
| HIGH | 19 | 0 | 0 | 18 | 1 |
| MEDIUM | 9 | 0 | 0 | 9 | 0 |
| LOW | 2 | 0 | 0 | 1 | 1 |
| **Gesamt** | **40** | **0** | **0** | **38** | **2** |

## Befund-Übersicht

| ID | Severity | Kategorie | Status | Titel | Fundstelle |
| --- | --- | --- | --- | --- | --- |
| `F-001` | `CRITICAL` | `security` | `closed` | Symlink-Following auf `tmp/`, `blobs/` und `blobs/<ab>` in Storage & Verify | `crates/skra-storage/src/{bundle,blobs,verify}.rs` |
| `F-002` | `CRITICAL` | `crdt-sync` | `closed` | Clock-Skew-Schild blockiert legitime Offline-Edits > 10 min (`abs_diff`) | `crates/skra-sync/src/engine.rs:696,725` |
| `F-003` | `CRITICAL` | `crdt-sync` | `closed` | `created_in_batch` umgeht Shield #2 (Massenlöschung) bei jedem Checkpoint | `crates/skra-storage/src/sync_bridge/mod.rs:480-499` |
| `F-004` | `CRITICAL` | `crdt-sync` | `closed` | Asymmetrische `DuplicateName`-Disambiguierung divergiert permanent | `crates/skra-storage/src/sync_bridge/schema_apply.rs:112-147` |
| `F-005` | `CRITICAL` | `crdt-sync` | `closed` | Hard-Unique-Quarantäne divergiert bei `RecordRestore` & fehlt bei `RecordInsert` | `crates/skra-storage/src/sync_bridge/apply.rs:451,695,823` |
| `F-006` | `CRITICAL` | `crdt-sync` | `closed` | `reconcile_soft_deleted_fk_targets` setzt Child-HLCs rückwärts auf `parent_hlc` | `crates/skra-storage/src/sync_bridge/conflicts.rs:226-273` |
| `F-007` | `CRITICAL` | `crdt-sync` | `closed` | `observe_local_hlc_clamped` + unbedingtes lokales Watermark-Überschreiben divergiert nach Skew-Approval | `crates/skra-storage/src/sync_bridge/{apply,schema_v4}.rs` |
| `F-008` | `CRITICAL` | `performance` | `closed` | Full-Table-Formel-Backfill + doppelter Full-Table-FTS5-Rebuild bei 1 Remote-Op | `crates/skra-storage/src/sync_bridge/apply.rs:196-214` |
| `F-009` | `CRITICAL` | `performance` | `closed` | `process_remote_blob_refs` liest & hasht lokale Blobs komplett bei jedem Pull + Push re-broadcasted alle Blobs | `crates/skra-sync/src/engine.rs:186-239,602-637` |
| `F-010` | `CRITICAL` | `performance` | `closed` | Fehlende Hot-SQLite-Indizes, ungestreamtes Blob-Verify-RAM & Full-Table-RAM-Load in `rebuild_table_fts` | `crates/skra-storage/src/{ddl,catalog,verify,blobs,fts}.rs` |
| `F-011` | `HIGH` | `security` | `closed` | JS-Lexer Regex-vs-Division-Desync (`if (1) /"/`) ermöglicht Formula-Wrapper-Breakout & Compile-Time-Exec | `crates/skra-script/src/{lexer,bridge,sandbox}.rs` |
| `F-012` | `HIGH` | `security` | `closed` | Formel-Analyzer überspringt Default-Parameter & Destructuring-Initializer (Volatility-/Dynamic-Access-Bypass) | `crates/skra-script/src/analyzer.rs:116-188` |
| `F-013` | `HIGH` | `security` | `closed` | Exponentielle Trigger-Fan-Out-Amplifikation ($500^8$) ohne geteiltes Transaktions-Budget/Cancel-Token | `crates/skra-script/src/action.rs`, `script_host.rs:106-163` |
| `F-014` | `HIGH` | `security` | `closed` | `recv_lan_delta` 64-MiB-Pre-Alloc-Amplifikation, unbegrenztes RAM-Buffering & 0-Byte-Endlosschleife | `crates/skra-sync/src/lan.rs:690-807` |
| `F-015` | `HIGH` | `security` | `closed` | `PqLanChannel` ohne `poisoned`-State ermöglicht AEAD-Nonce-Reuse bei Write-Retry | `crates/skra-sync/src/lan.rs:370-423` |
| `F-016` | `HIGH` | `security` | `closed` | CI überspringt still `cargo-deny`/`cargo-audit`; `deny.toml` ohne `yanked`/`unsound`; bitrottetes Fuzz-Target | `.github/workflows/ci.yml`, `xtask/src/main.rs`, `deny.toml`, `fuzz/` |
| `F-017` | `HIGH` | `data-integrity` | `closed` | `result_type`-Änderung einer Formel lässt Alttyp in Soft-Deleted-Zeilen und zerstört `RestoreRecord` | `crates/skra-storage/src/schema_ops/fast_ops.rs:491-515` |
| `F-018` | `HIGH` | `data-integrity` | `closed` | `SelectOption`-Entfernung überspringt Rebuild/Quarantäne für Soft-Deleted-Zeilen (`RestoreRecord` bricht) | `crates/skra-storage/src/schema_ops/validation.rs:536-565` |
| `F-019` | `HIGH` | `data-integrity` | `closed` | `open_readonly_connection` fällt bei jedem Fehler (inkl. `SQLITE_BUSY` / Hot-Journal) auf `immutable=1` zurück | `crates/skra-storage/src/bundle.rs:328-368` |
| `F-020` | `HIGH` | `data-integrity` | `closed` | `gc_blobs` vs `put_blob` Cross-Process-Race + ungeschütztes `cleanup_tmp()` ohne Altersprüfung | `crates/skra-storage/src/{blobs,bundle}.rs` |
| `F-021` | `HIGH` | `data-integrity` | `closed` | `ArchiveColumn` auf Relation ohne Undo-Fence, `prune_stale_mn_links` ohne OpLog/HLC & `RestoreColumn` löscht `FormulaError` | `crates/skra-storage/src/schema_ops/{fast_ops,validation}.rs` |
| `F-022` | `HIGH` | `crdt-sync` | `closed` | Checkpoints verlieren aktive `_skra_schema_hlc`/Pending-Ops/1:N-Constraints/Lazy-Blobs & Defaults überschreiben `NULL` | `crates/skra-storage/src/sync_bridge/checkpoint.rs`, `records/mod.rs:301` |
| `F-023` | `HIGH` | `crdt-sync` | `closed` | Fehlende `SchemaOp`-Deferral-Codes, `ChangeColumnType`-HLC-Lücke & `PurgeTable`-Pending-Poisoning | `crates/skra-storage/src/sync_bridge/{schema_apply,schema_v4,apply}.rs` |
| `F-024` | `HIGH` | `crdt-sync` | `closed` | LAN-P2P prüft `BlobSyncMode` des Senders statt des Empfängers (Mobile→Desktop verliert Anhänge) | `crates/skra-sync/src/lan.rs:550,679` |
| `F-025` | `HIGH` | `rust-idioms` | `closed` | Nicht-atomare `resolve_conflict_inner` mit verschlucktem Rollback-Fehler & OpLog-Verschmutzung | `crates/skra-storage/src/sync_bridge/conflicts.rs:413-502` |
| `F-026` | `HIGH` | `rust-idioms` | `closed` | Public Panic (`count == 0`, `(i128::MIN, -1)`) & Vorzeichen-Bug in `div_round_half_to_even` | `crates/skra-query/src/sqlite_ext.rs:60-80` |
| `F-027` | `HIGH` | `architecture` | `closed` | `FormulaDag::build` meldet False-Positive-`CycleDetected` bei Self-Relations (`rel.*`) | `crates/skra-script/src/dag.rs:190-206` |
| `F-028` | `HIGH` | `performance` | `closed` | Umgangener `with_reader`-Pool, `writer`-Lock bei Backup/Blob/GC, `ORDER BY` im Boundary-Probe, N+1-Issues/Formeln/Triggers | `crates/skra-storage/src/{lib,formulas,script_host,catalog}.rs`, `skra-query/` |
| `F-029` | `HIGH` | `spec-parity` | `closed` | `preview_schema_op` bricht vor `affected_formulas` ab + materialisierte Formeln in Rollups abgelehnt | `crates/skra-storage/src/schema_ops/{preview,rollup_guards}.rs`, `skra-query/` |
| `F-030` | `HIGH` | `architecture` | `wontfix` | `skra-ffi` UniFFI-Fassade & `Arc`-Handle-Design (geplanter Milestone M4 Scope) | `crates/skra-ffi/src/lib.rs` |
| `F-031` | `MEDIUM` | `security` | `closed` | 3 ungefrorene QuickJS-ng-Iterator-Prototypen, fehlende Batch-Deadline & verschluckte Interrupts in `try_unwrap_dec` | `crates/skra-script/src/{bridge,sandbox}.rs`, `skra-query/src/volatile.rs` |
| `F-032` | `MEDIUM` | `security` | `closed` | `O_NONBLOCK`/`O_NOFOLLOW`-Portabilität, Windows-Device-Namen, `read_from_file`-TOCTOU, WAL-Backup-Guard & CLI-Overlap-Reihenfolge | `crates/skra-sync/src/{backend,crypto}.rs`, `skra-storage/src/bundle.rs`, `skra-cli/` |
| `F-033` | `MEDIUM` | `rust-idioms` | `closed` | Verschluckte Fehler (`apply`, `schema_apply`, `undo`, `backend`, `progress_handler`), ungeprüfte `format_version`, `verify()`-Lücken & doppelte Aggregate-Aliases | `crates/skra-storage/src/{verify,sync_bridge,undo}.rs`, `skra-query/`, `skra-sync/` |
| `F-034` | `MEDIUM` | `crdt-sync` | `closed` | False-Positive-`UpdateVsDelete` nach LAN-Sync (`synced_batch IS NULL`) & fehlender Shield-#1-Snapshot bei Cascade-Approve | `crates/skra-storage/src/sync_bridge/conflicts.rs`, `skra-sync/src/{engine,lan}.rs` |
| `F-035` | `MEDIUM` | `performance` | `closed` | `SKRA_NOCASE`/UDF-Allokationen, `InValues`-`OR`-Kette, `DESC`-Keyset-Tuple, doppeltes `decBridge`, `checkpoint`-HLC-N+1 & `backfill_sync_v4`-RAM | `crates/skra-query/`, `crates/skra-script/src/bridge.rs`, `crates/skra-storage/` |
| `F-036` | `MEDIUM` | `testing` | `closed` | Kaputter CRDT-Benchmark (`CellValue`-JSON), falscher CLI-Sentinel (`tmp_trash/`), flaky `sleep(5ms)` & Testlücken (`resolve_conflict`, `Undo`+Sync, LAN >1k Ops, `decimal_proptest`, Empty/Min-Queries) | `crates/*/tests/`, `crates/*/benches/` |
| `F-037` | `MEDIUM` | `spec-parity` | `closed` | Veraltete Wire-/Schema-/API-Doku in `specs/architecture/01..04`, `specs/adrs/0001..0004` & `AGENTS.md` | `specs/`, `AGENTS.md` |
| `F-038` | `MEDIUM` | `architecture` | `closed` | Dead Code (`PageRequest`, ungenutztes `load_all_relations` in `ddl.rs`, `formula_result_type_config`), non-kommutatives `resolve_lww` & Files nahe 1.200-Cap | `crates/skra-{query,storage,sync}/src/` |
| `F-039` | `MEDIUM` | `security` | `closed` | Unzeroisierter Base64-Temp-String in `PairingPayload::encode`, Stack-Key-Arrays & unpadded Checkpoint-Timestamps / `u64::MAX`-Loop | `crates/skra-sync/src/{crypto,engine}.rs` |
| `F-040` | `LOW` | `security` | `wontfix` | Descriptor-basiertes `openat` (`cap-std`), PAKE-Pairing & `argon2`/`blake3` `zeroize`-Crate-Features (Offline-Lockfile / M4-Hardening) | `Cargo.toml`, `crates/skra-sync/src/{backend,crypto,lan}.rs` |

---

## Befunde im Detail

### `F-001` — Symlink-Following auf `tmp/`, `blobs/` und `blobs/<ab>` in Storage & Verify
- **Severity:** `CRITICAL`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-B`
- **Fundstelle(n):** `crates/skra-storage/src/bundle.rs:133-189, 514`, `crates/skra-storage/src/blobs.rs:117-145, 247-255, 355-427`, `crates/skra-storage/src/verify.rs:343-366`
- **Problem & Nachweis:** `cleanup_tmp`, `gc_blobs`, `put_blob`, `get_blob` und `verify_database` prüfen Symlinks nur auf Kind-Einträgen, nicht aber auf `paths.tmp`, `paths.blobs`, `blobs/<ab>` oder gelesenen External-Blobs selbst (`fs::read` ohne `symlink_metadata`/`is_file()`/`len()`-Check).
- **Auswirkung:** Ein präpariertes Bundle mit Symlink auf `tmp/` oder `blobs/` löscht beim Öffnen/GC beliebige Nutzerdateien, liest beliebige Dateien über `get_blob`/`verify` (inkl. Größen-/BLAKE3-Oracle) oder hängt/OOMt auf `/dev/zero`/FIFOs.
- **Maßnahme / Fix:** Gemeinsamer Symlink-freier Verzeichnis- und Datei-Guard (`verify_real_dir_chain`, `open_regular_file_nofollow`) in `bundle.rs`, `blobs.rs` und `verify.rs` inkl. `is_file()`- und Größenprüfung vor dem Streaming-Lesen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-002` — Clock-Skew-Schild blockiert legitime Offline-Edits > 10 min (`abs_diff`)
- **Severity:** `CRITICAL`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`, `Test-B`
- **Fundstelle(n):** `crates/skra-sync/src/engine.rs:696, 725`, `crates/skra-sync/src/lan.rs:550`
- **Problem & Nachweis:** `check_batch_timestamp_skew` und `check_incoming_shields` nutzen `now_u64.abs_diff(...) > 10 min` für asynchrone Op-Batches und Checkpoints. Jeder legitime Offline-Edit oder Checkpoint, der älter als 10 Minuten ist, wird abgelehnt.
- **Auswirkung:** Asynchroner Offline-Sync und Checkpoint-Restore brechen im Realbetrieb nach 10 Minuten Offline-Zeit.
- **Maßnahme / Fix:** In asynchronem `pull`/`checkpoint` nur Forward-Drift (`op_phys.saturating_sub(now_u64) > max_clock_skew_ms`) sowie eine unplausible Vergangenheits-Untergrenze (z. B. `< 2020-01-01` = korrupte 1970/2000-Uhr) prüfen; für Echtzeit-LAN-Sync zusätzlich Live-`now_ms` in `LanHelloMsg` bidirektional gegen `abs_diff` prüfen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-003` — `created_in_batch` umgeht Shield #2 (Massenlöschung) bei jedem Checkpoint
- **Severity:** `CRITICAL`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/mod.rs:449-453, 480-499`, `crates/skra-storage/src/sync_bridge/checkpoint.rs:289-339`
- **Problem & Nachweis:** Checkpoints emittieren für gelöschte Zeilen sowohl `RecordInsert` (mit neuer `OpId`) als auch `RecordTombstone`. `estimate_effective_deletions` trägt alle `RecordInsert`-IDs in `created_in_batch` ein und überspringt deren `RecordTombstone`, obwohl die Zeilen lokal aktiv existieren.
- **Auswirkung:** Vollständige Umgehung von Shield #2 auf nicht-leeren Datenbanken bei Checkpoint-Restore oder manipulierten Batches.
- **Maßnahme / Fix:** `created_in_batch` entfernen (die SQLite-Abfrage `EXISTS(... WHERE _deleted_at IS NULL)` schließt echt neu erstellte Zeilen bereits korrekt aus); zusätzlich `ArchiveTable`/`RestoreTable` netto pro Tabelle nach `(hlc, op_id)` auswerten und bereits überschriebene Tombstones gegen `_skra_record_hlc` filtern.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-004` — Asymmetrische `DuplicateName`-Disambiguierung divergiert permanent
- **Severity:** `CRITICAL`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/schema_apply.rs:112-147, 208-348`
- **Problem & Nachweis:** Bei gleichzeitiger Erstellung oder Umbenennung zweier Entitäten mit identischem Namen auf Peer A und Peer B benennt jeder Peer jeweils die *eingehende* Entität um → Peer A behält `T_A="projects", T_B="projects_<sfxB>"`, Peer B behält `T_A="projects_<sfxA>", T_B="projects"`.
- **Auswirkung:** Permanenter Schema-Split-Brain zwischen allen Peers; Formeln/Skripte brechen permanent.
- **Maßnahme / Fix:** Symmetrischer deterministischer Tie-Break (kleinere Entity-UUID für `Create*` bzw. höheres `(hlc, op_id)` für `Rename*` behält den kanonischen Namen; gewinnt der eingehende Op, wird zuerst die kollidierende lokale Entität deterministisch auf ihren Suffix umbenannt und dann der eingehende Op mit dem kanonischen Namen angewandt).
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-005` — Hard-Unique-Quarantäne divergiert bei `RecordRestore` & fehlt bei `RecordInsert`
- **Severity:** `CRITICAL`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/apply.rs:451-458, 695-705, 823-856`
- **Problem & Nachweis:** `quarantine_hard_unique_collisions_before_restore` nutzt den HLC des `RecordRestore` statt des Zell-HLCs (`load_cell_hlc`), wodurch Peers je nach Reihenfolge unterschiedliche Gewinner wählen; `RecordInsert` auf reaktivierten Zeilen prüft gar keine Hard-Unique-Kollision und crasht mit `SQLITE_CONSTRAINT_UNIQUE`.
- **Auswirkung:** Divergenz bei konkurrierendem Restore/Insert und Sync-Abbruch bei Checkpoints/Reordering.
- **Maßnahme / Fix:** Zell-HLC aus `load_cell_hlc` in `quarantine_hard_unique_collisions_before_restore` verwenden und diese Funktion auch in `RecordInsert` vor `SET _deleted_at = NULL` aufrufen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-006` — `reconcile_soft_deleted_fk_targets` setzt Child-HLCs rückwärts auf `parent_hlc`
- **Severity:** `CRITICAL`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/conflicts.rs:226-273`
- **Problem & Nachweis:** Bei `SetNull`/`Cascade` überschreibt die FK-Reconciliation das Child-Watermark mit `parent_hlc`, auch wenn `existing_child_hlc > parent_hlc`, sodass ältere Ops nachrücken können und die Reihenfolge das Ergebnis ändert.
- **Auswirkung:** Verletzung der CRDT-Kommutativität und dauerhafte Divergenz.
- **Maßnahme / Fix:** Monotones Maximum `max((existing_hlc, existing_op), (parent_hlc, parent_op_id))` schreiben.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-007` — `observe_local_hlc_clamped` + unbedingtes lokales Watermark-Überschreiben divergiert nach Skew-Approval
- **Severity:** `CRITICAL`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/apply.rs:38, 887-916`, `crates/skra-storage/src/sync_bridge/schema_v4.rs:192-231`
- **Problem & Nachweis:** Wird ein um > 15 min vorgehender Peer manuell genehmigt, klemmt `observe_local_hlc_clamped` die lokale Uhr auf `now + 15m`. Ein anschließender lokaler Edit erhält `hlc < remote_hlc`, überschreibt aber lokal `_skra_cell_hlc` unbedingt und wird von allen anderen Peers verworfen.
- **Auswirkung:** Permanente Divergenz nach manuellem Clock-Skew-Approval.
- **Maßnahme / Fix:** Beim Ausstellen lokaler Ops gegen das bestehende Ziel-Entity-Watermark prüfen und für *nur diesen Op* `counter + 1` über dem Ziel-HLC vergeben (ohne `_skra_meta.last_hlc_phys_ms` zu vergiften) sowie `record_local_watermark_from_op` mit `hlc_op_wins` schützen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-008` — Full-Table-Formel-Backfill + doppelter Full-Table-FTS5-Rebuild bei 1 Remote-Op
- **Severity:** `CRITICAL`
- **Kategorie:** `performance`
- **Status:** `closed`
- **Gemeldet von:** `Perf-B`, `Arch-A`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/apply.rs:196-214`, `crates/skra-storage/src/formulas.rs:545`
- **Problem & Nachweis:** Jeder noch so kleine Remote-Merge triggert `backfill_table_formulas` (inkl. Full-Table-FTS5-Rebuild) plus einen **zweiten** Full-Table-`fts::rebuild_table_fts` und `rebuild_readable_views` über alle berührten Tabellen.
- **Auswirkung:** Massive UI-Freezes, Flash-Abnutzung und Akkuverbrauch auf großen Tabellen bei 1-Zellen-Syncs.
- **Maßnahme / Fix:** `touched_records: HashMap<TableId, HashSet<RecordId>>` & `schema_changed: bool` tracken; bei reinen Daten-Merges inkrementell nur betroffene Zeilen (und deren 1-Hop-Cross-Table-Empfänger) neu berechnen + per-Record-FTS5-Upsert/Delete ausführen; doppeltes `rebuild_table_fts` entfernen; Views nur bei `schema_changed` neu bauen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-009` — `process_remote_blob_refs` liest & hasht lokale Blobs komplett bei jedem Pull + Push re-broadcasted alle Blobs
- **Severity:** `CRITICAL`
- **Kategorie:** `performance`
- **Status:** `closed`
- **Gemeldet von:** `Perf-B`
- **Fundstelle(n):** `crates/skra-sync/src/engine.rs:186-239, 602-637`
- **Problem & Nachweis:** `push()` listet und meldet alle historischen Blobs auf jedem Push erneut, und `process_remote_blob_refs` prüft lokale Existenz via `self.db.get_blob(hash).is_ok()` — was jede externe Datei komplett in den RAM liest und komplett mit BLAKE3 hasht.
- **Auswirkung:** Gigabytes unnötiger Flash-Reads & CPU-Last pro 1-Zellen-Sync auf Mobilgeräten.
- **Maßnahme / Fix:** Metadaten-Check `Database::has_local_blob(hash)` ohne Datei-Read; in `push()` nur lokal noch nicht hochgeladene (`remote_present = 0`) Blobs hochladen und referenzieren; frühzeitiger Exit wenn keine Ops/Blobs anstehen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-010` — Fehlende Hot-SQLite-Indizes, ungestreamtes Blob-Verify-RAM & Full-Table-RAM-Load in `rebuild_table_fts`
- **Severity:** `CRITICAL`
- **Kategorie:** `performance`
- **Status:** `closed`
- **Gemeldet von:** `Perf-A`, `Perf-B`
- **Fundstelle(n):** `crates/skra-storage/src/{ddl,catalog,verify,blobs,fts}.rs`, `sync_bridge/schema_v4.rs`
- **Problem & Nachweis:** Fehlende Indizes für Soft-Unique, `_skra_undo_log(undone)`, `_skra_oplog(synced_batch)`, `_skra_conflicts` (Dedup + Open), `_skra_sync_blobs` (Lazy), `_skra_scripts(table_id, trigger_event)`; `verify.rs` & `blobs.rs::external_file_is_intact` laden ganze externe Blobs via `fs::read` in den RAM; `fts::rebuild_table_fts` lädt die ganze Tabelle in `Vec<Record>`.
- **Auswirkung:** O(N²)-Skalierung bei Writes/Sync/Undo und Mobile-OOM bei großen Blobs/Tabellen.
- **Maßnahme / Fix:** Partielle Indizes anlegen (inkl. defensivem `CREATE INDEX IF NOT EXISTS` beim Öffnen bestehender v4-DBs), 64-KiB-Streaming-BLAKE3-Verifikation und gestreamtes Keyset-Chunking in `rebuild_table_fts`.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-011` — JS-Lexer Regex-vs-Division-Desync (`if (1) /"/`) ermöglicht Formula-Wrapper-Breakout & Compile-Time-Exec
- **Severity:** `HIGH`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-B`
- **Fundstelle(n):** `crates/skra-script/src/{lexer,bridge,sandbox}.rs`
- **Problem & Nachweis:** `prev_expects_expr` behandelt `/` nach `)`, `}`, `else`, `do`, `yield`, `await` als Division statt RegExp. `if (1) /"/` desynchronisiert Lexer vs. QuickJS-Parser und ermöglicht Wrapper-Breakout aus `new _Function("return (row, rel, ctx) => (...)")()`, Compile-Time-Codeausführung und zustandsbehaftete Cross-Row-Closures.
- **Auswirkung:** Compile-Time-Ausführung, Cross-Row-State-Leak und Volatility-/Dynamic-Access-Bypass.
- **Maßnahme / Fix:** `compileFormula` direkt über `new _Function("row", "rel", "ctx", "\"use strict\"; return (\n" + exprSrc + "\n);")` kompilieren (keine sofortige `factory()`-Ausführung, kein Cross-Row-Closure-Wrapping mehr!) und `lex_js` / `prev_expects_expr` für `if`/`while`/`for`/`with (...)`, `else`/`do`/`yield`/`await` sowie Block-`}` korrigieren; synchrone Formeln lehnen zudem `async` und `class` vorab im Lexer ab (`lexer_context.rs`).
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runde 11; Regressionstests grün, keine Folgefehler).

### `F-012` — Formel-Analyzer überspringt Default-Parameter & Destructuring-Initializer
- **Severity:** `HIGH`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-B`, `Arch-B`
- **Fundstelle(n):** `crates/skra-script/src/analyzer.rs:116-188, 460-505`
- **Problem & Nachweis:** `extract_from_tokens` springt über Funktions-/Arrow-Parameterlisten und `{ a = ... } = row`-Destructuring hinweg ohne Default-Ausdrücke (`= today()`, `= Math.random()`, `= row[k]`) zu scannen.
- **Auswirkung:** Nicht-deterministische/dynamische Ausdrücke werden als `volatile: false` materialisiert oder umgehen `DynamicAccessNotAllowed`.
- **Maßnahme / Fix:** Alle Default-Initializer-Subslices in Funktions-/Arrow-Parametern und Destructuring-Patterns rekursiv mit `extract_from_tokens` scannen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-013` — Exponentielle Trigger-Fan-Out-Amplifikation ($500^8$) ohne geteiltes Transaktions-Budget
- **Severity:** `HIGH`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-B`
- **Fundstelle(n):** `crates/skra-script/src/action.rs:156,207-272`, `crates/skra-storage/src/script_host.rs:106-163`
- **Problem & Nachweis:** Jeder rekursive Trigger bekommt ein frisches 500-Op-Budget, frisches 2s-Timeout und `cancel_token = None`, während Eltern-Threads blockieren.
- **Auswirkung:** Transaktions-Lock-DoS und exponentielle CPU-/RAM-/Thread-Erschöpfung.
- **Maßnahme / Fix:** Gemeinsames `TransactionScriptBudget` (`Arc<AtomicUsize>` kumulierte Ops, kumulierte Trigger-Starts, feste Transaktions-Deadline, durchgereichtes `ScriptCancelToken`) über `TxScriptHost` und `fire_record_triggers`.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-014` — `recv_lan_delta` 64-MiB-Pre-Alloc-Amplifikation, unbegrenztes RAM-Buffering & 0-Byte-Endlosschleife
- **Severity:** `HIGH`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-A`, `Arch-B`, `Perf-B`
- **Fundstelle(n):** `crates/skra-sync/src/lan.rs:690-807`
- **Problem & Nachweis:** `Vec::with_capacity(total_size)` allokiert sofort bis 64 MiB aus einem 52-Byte-Header; `in_flight` und `ops` haben kein Session-Limit; 0-Byte-Chunks und leere `has_more: true`-Chunks laufen unendlich; `total_size`-Mismatches auf Folge-Chunks werden ignoriert.
- **Auswirkung:** OOM-Abbruch und CPU-Endlosschleife durch böswilligen/fehlerhaften LAN-Peer.
- **Maßnahme / Fix:** Lazy Buffer-Wachstum, harte Session-Limits (`MAX_LAN_SESSION_OPS`, `MAX_LAN_SESSION_BLOB_BYTES`, `MAX_LAN_IN_FLIGHT_BLOBS`), 0-Byte-Progress-Check, `total_size`-Konsistenzprüfung, leere `has_more`-Chunks ablehnen, ungenutztes `blob_refs` entfernen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-015` — `PqLanChannel` ohne `poisoned`-State ermöglicht AEAD-Nonce-Reuse bei Write-Retry
- **Severity:** `HIGH`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-A`
- **Fundstelle(n):** `crates/skra-sync/src/lan.rs:370-423`
- **Problem & Nachweis:** `send_seq` wird erst nach `write_raw_frame` inkrementiert und Fehler vergiften den Kanal nicht; ein Retry nach partiellem Write verschlüsselt mit identischer Nonce.
- **Auswirkung:** Nonce-Reuse unter `XChaCha20-Poly1305` und Stream-Desynchronisation.
- **Maßnahme / Fix:** `poisoned: bool`-Feld einführen, `send_seq`/`recv_seq` vor I/O verbrauchen und bei jedem I/O- oder AEAD-Fehler den Kanal permanent vergiften.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-016` — CI überspringt `cargo-deny`/`cargo-audit`, `deny.toml`-Lücken & bitrottetes Fuzz-Target
- **Severity:** `HIGH`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-A`, `Test-A`, `Test-B`, `Arch-B`
- **Fundstelle(n):** `.github/workflows/ci.yml:36-37`, `xtask/src/main.rs:82-140`, `deny.toml:1-34`, `fuzz/fuzz_targets/fuzz_quick_filter_and_fts.rs:47-140`
- **Problem & Nachweis:** `xtask::run_tier2` kehrt auch unter `CI=true` mit `Ok(())` zurück, wenn `cargo-deny`/`cargo-audit` fehlen; `deny.toml` fehlt `yanked = "deny"` und `unsound = "all"`; `fuzz_quick_filter_and_fts.rs` fehlt `scripts: vec![]` und kompiliert nicht.
- **Auswirkung:** Ungeprüfte Supply-Chain in CI und kaputtes Fuzzing.
- **Maßnahme / Fix:** `fuzz_quick_filter_and_fts.rs` reparieren, `deny.toml` härten (`yanked = "deny"`, `unsound = "all"`), in `xtask` unter `CI` hart fehlschlagen, `read_dir`-Fehler in `check_file_sizes` propagieren, Fuzz-Compile-Check in `tier2`/`tier3` aufnehmen und `ci.yml` mit gepinnten Security-Checks ergänzen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-017` — `result_type`-Änderung einer Formel zerstört `RestoreRecord` auf Soft-Deleted-Zeilen
- **Severity:** `HIGH`
- **Kategorie:** `data-integrity`
- **Status:** `closed`
- **Gemeldet von:** `Data-A`
- **Fundstelle(n):** `crates/skra-storage/src/schema_ops/fast_ops.rs:491-515`, `crates/skra-storage/src/formulas.rs:465-467`
- **Problem & Nachweis:** Beim Ändern des `result_type` einer materialisierten Formel aktualisiert `backfill_table_formulas` nur `WHERE _deleted_at IS NULL`; Soft-Deleted-Zeilen behalten den Alttyp und crashen `decode_sql_value` bei `get_record(..., true)` / `RestoreRecord`.
- **Auswirkung:** Soft-Deleted-Zeilen werden dauerhaft unlesbar und unwiederherstellbar.
- **Maßnahme / Fix:** Vor/bei Formel-Re-Backfill `UPDATE {tbl_q} SET {col_q} = NULL WHERE _deleted_at IS NOT NULL` ausführen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-018` — `SelectOption`-Entfernung überspringt Rebuild/Quarantäne für Soft-Deleted-Zeilen
- **Severity:** `HIGH`
- **Kategorie:** `data-integrity`
- **Status:** `closed`
- **Gemeldet von:** `Data-A`
- **Fundstelle(n):** `crates/skra-storage/src/schema_ops/validation.rs:536-565`
- **Problem & Nachweis:** `select_config_needs_rebuild` filtert `WHERE _deleted_at IS NULL`, wodurch Soft-Deleted-Zeilen mit entfernter Option nicht in Quarantäne wandern und später `RestoreRecord` blockieren.
- **Auswirkung:** Datenverlust/Wiederherstellungs-Blocker auf gelöschten Zeilen.
- **Maßnahme / Fix:** `WHERE _deleted_at IS NULL` aus der Prüf-Query entfernen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-019` — `open_readonly_connection` fällt bei `SQLITE_BUSY` / Hot-Journal auf `immutable=1` zurück
- **Severity:** `HIGH`
- **Kategorie:** `data-integrity`
- **Status:** `closed`
- **Gemeldet von:** `Data-A`
- **Fundstelle(n):** `crates/skra-storage/src/bundle.rs:328-368`, `crates/skra-storage/src/lib.rs:169-185`
- **Problem & Nachweis:** Der `immutable=1`-Fallback greift auf *jeden* Fehler (inkl. `SQLITE_BUSY`) und ignoriert `-journal`-Dateien; `with_reader` kann eine `immutable=1`-Verbindung dauerhaft im Pool behalten.
- **Auswirkung:** Torn/uncommitted Pages oder `SQLITE_CORRUPT` auf Live-DBs.
- **Maßnahme / Fix:** `immutable=1`-Fallback ausschließlich für reine Read-Only-CLI-Pfade bei `ReadOnly`/`CantOpen`/`Permission`-Fehlern (ohne `-wal` und ohne `-journal`), niemals für `Database::open_reader()` / `with_reader`.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-020` — `gc_blobs` vs `put_blob` Cross-Process-Race & ungeschütztes `cleanup_tmp()`
- **Severity:** `HIGH`
- **Kategorie:** `data-integrity`
- **Status:** `closed`
- **Gemeldet von:** `Data-A`
- **Fundstelle(n):** `crates/skra-storage/src/blobs.rs:317-426`, `crates/skra-storage/src/bundle.rs:135-150`
- **Problem & Nachweis:** Zwischen `gc_blobs` Schritt 1 und Unlink in Schritt 2/3 kann ein zweiter Prozess denselben Hash per `put_blob` neu referenzieren; `cleanup_tmp()` löscht bei `Database::open` ohne Altersgrenze aktive Staging-Dateien.
- **Auswirkung:** Verlust referenzierter Blobs oder fehlgeschlagene atomare Writes.
- **Maßnahme / Fix:** Vor dem Unlink jeder externen Blob-Datei in `gc_blobs` unter `BEGIN IMMEDIATE` erneut `!EXISTS(_skra_blobs)` prüfen; `cleanup_tmp()` nur Dateien älter als eine Grace-Zeit (z. B. 60s) löschen lassen und `NotFound` ignorieren.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-021` — `ArchiveColumn` auf Relation ohne Undo-Fence, `prune_stale_mn_links` ohne OpLog/HLC & `RestoreColumn` löscht `FormulaError`
- **Severity:** `HIGH`
- **Kategorie:** `data-integrity`
- **Status:** `closed`
- **Gemeldet von:** `Data-A`
- **Fundstelle(n):** `crates/skra-storage/src/schema_ops/fast_ops.rs:557-566, 684-702, 758-795`, `crates/skra-storage/src/schema_ops/validation.rs:135-156`
- **Problem & Nachweis:** `ArchiveColumn` auf Relations-Spalten löscht `_skra_undo_log` nicht, `prune_stale_mn_links` mutiert Join-Tabellen ohne `apply_unlink_raw`/HLC, und `RestoreColumn`/`UpdateColumnConstraints` löschen `formula_error`-Issues.
- **Auswirkung:** M:N-Linkverlust bei Undo, `_skra_link_hlc`-Desync und verschluckte Formel-Warnungen.
- **Maßnahme / Fix:** Undo-Fence bei Relation-`ArchiveColumn`, `apply_unlink_raw` + Undo-Fence in `prune_stale_mn_links`, `issue_kind NOT IN ('type_conversion', 'formula_error')` + `saturating_add` in `RestoreColumn`/`UpdateColumnConstraints`.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-022` — Checkpoints verlieren aktive `_skra_schema_hlc`/Pending-Ops/1:N-Constraints/Lazy-Blobs & Defaults überschreiben `NULL`
- **Severity:** `HIGH`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/checkpoint.rs`, `crates/skra-storage/src/records/mod.rs:301`, `crates/skra-sync/src/engine.rs:527-545, 602-620`
- **Problem & Nachweis:** Aktive Schema-Attribute verlieren ihre `_skra_schema_hlc` im Checkpoint, `_skra_sync_pending`-Ops fallen hinter `peer_watermarks` weg, 1:N-Constraints werden nicht exportiert, archivierte kaputte Formeln lassen Checkpoint-Restore crashen, Lazy-Blobs fehlen im Checkpoint-Manifest und explizites `CellValue::Null` bei Spalten mit `default_value` wird nicht als `CellSet(Null)` geloggt.
- **Auswirkung:** Schema-Divergenz, Datenverlust bei Checkpoint-Restore und Default-Auferstehung auf `NULL`-Zellen.
- **Maßnahme / Fix:** `CellSet(Null)` bei Spalten mit non-null `default_value` emittieren; 1:N-Constraints, `_skra_schema_hlc`, `_skra_sync_pending`-Ops, `PurgedEntityEntry`, `CellIssueEntry` & Lazy-Blob-Refs im Checkpoint erhalten; archivierte Rollups/Formeln kollisionssicher exportieren und defekte archivierte Formeln überspringen; atomarer Non-Empty-DB-Checkpoint-Re-Bootstrap über die SQLite Online Backup API (`rebootstrap.rs`) mit fail-closed `SyncError::StaleCheckpoint`-Guard, Phase-1-`RecordTombstone` vor `CellSet` sowie `(batch_seq, min_op_seq, max_op_seq)`- und Per-Op-`op_seq`-Deduplizierung.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runde 21; 34 Red-Team-Regressionstests grün, keine Folgefehler).

### `F-023` — Fehlende `SchemaOp`-Deferral-Codes, `ChangeColumnType`-HLC-Lücke & `PurgeTable`-Pending-Poisoning
- **Severity:** `HIGH`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`, `Arch-A`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/{schema_apply,schema_v4,apply}.rs`
- **Problem & Nachweis:** 6 echte Formula-/Rollup-Dependency-Guard-Codes und Archiv-Rennen fehlen in `schema_apply.rs`; `ChangeColumnType` aktualisiert nur `"field_type"` und nicht `"type_config"`/`"constraints"` in `_skra_schema_hlc`; nach `PurgeTable`/`PurgeColumn` bleiben zugehörige Daten-Ops für immer in `_skra_sync_pending` und lösen bei jedem Sync einen Voll-Snapshot aus.
- **Auswirkung:** Sync-Abbruch bei konkurrierenden Schema-Edits und unendliche Snapshot-Schleifen nach Purge.
- **Maßnahme / Fix:** Alle Dependency-/Archiv-Codes sauber behandeln, `ChangeColumnType` alle 3 Schema-HLC-Keys schreiben lassen und `_skra_sync_purged_entities` einführen, um Ops auf gepurgte Tabellen/Spalten sauber zu verwerfen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-024` — LAN-P2P prüft `BlobSyncMode` des Senders statt des Empfängers
- **Severity:** `HIGH`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`
- **Fundstelle(n):** `crates/skra-sync/src/lan.rs:550-555, 677-686`
- **Problem & Nachweis:** `send_lan_delta` prüft das eigene `policy.blob_mode` statt das des Empfängers. Ein Lazy-Handy sendet dadurch 0 Anhänge an einen Eager-Desktop, und ein Eager-Desktop flutet ein Lazy-Handy mit Blobs.
- **Auswirkung:** Fehlende Anhänge auf Desktop bzw. unnötiger Speicherverbrauch auf Mobile.
- **Maßnahme / Fix:** `blob_mode: BlobSyncMode` in `LanHelloMsg` mitsenden und Blob-Versand an `peer_hello.blob_mode == BlobSyncMode::Eager` koppeln.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-025` — Nicht-atomare `resolve_conflict_inner` mit verschlucktem Rollback-Fehler
- **Severity:** `HIGH`
- **Kategorie:** `rust-idioms`
- **Status:** `closed`
- **Gemeldet von:** `Arch-A`, `Data-B`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/conflicts.rs:413-502`
- **Problem & Nachweis:** Restore, Update, Issue-Clear und `resolved_at`-Update laufen in 3–4 getrennten Transaktionen; schlägt `update_record` fehl, kompensiert ein verschlucktes `let _ = soft_delete_record(...)` und verschmutzt `_skra_oplog`/`_skra_undo_log`; `clear_cell_issues` löscht neue Soft-Warnungen.
- **Auswirkung:** Halb-committete Konfliktauflösungen, falsche Sync-Ops und verschluckte Fehler.
- **Maßnahme / Fix:** Gesamte `resolve_conflict_inner` atomar in einer `BEGIN IMMEDIATE`-Transaktion über `restore_record_in_tx` / `update_record_in_tx` ausführen, gezielt nur Quarantäne-Issues (`type_conversion`/`unique`) löschen und unbekanntes `conflict_kind` als `CorruptedCatalog` melden.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-026` — Public Panic & Vorzeichen-Bug in `skra_query::div_round_half_to_even`
- **Severity:** `HIGH`
- **Kategorie:** `rust-idioms`
- **Status:** `closed`
- **Gemeldet von:** `Arch-A`
- **Fundstelle(n):** `crates/skra-query/src/sqlite_ext.rs:60-80`
- **Problem & Nachweis:** Ungeprüfte Division `sum / count` panikt bei `count == 0` und `(i128::MIN, -1)`; `step` ignoriert das Vorzeichen von `count` (`div_round_half_to_even(3, -2) == 0` statt `-2`).
- **Auswirkung:** Panic-Vektor in einer `pub`-Funktion und falsche Rundung bei negativem Divisor.
- **Maßnahme / Fix:** Checked-Division mit sicherer Handhabung (`count == 0` → `0` oder `checked_div` + `checked_rem` + korrektes Vorzeichen `(sum >= 0) == (count > 0)`), vollständig panic-frei.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-027` — `FormulaDag::build` meldet False-Positive-`CycleDetected` bei Self-Relations (`rel.*`)
- **Severity:** `HIGH`
- **Kategorie:** `architecture`
- **Status:** `closed`
- **Gemeldet von:** `Arch-B`
- **Fundstelle(n):** `crates/skra-script/src/dag.rs:190-206`
- **Problem & Nachweis:** Bei `remote_table_id == node.table_id && remote_column_id.is_none()` erzeugt `FormulaDag::build` Kanten von *jeder* anderen Formel derselben Tabelle zu `node`, wodurch zwei `rel.children`-Formeln auf derselben Tabelle fälschlich als Zyklus abgelehnt werden.
- **Auswirkung:** Gültige Self-Relation-Schemas mit >1 Formel werden mit `CycleDetected` blockiert.
- **Maßnahme / Fix:** Intra-Table-Kanten bei `remote_table_id == node.table_id && remote_column_id.is_none()` überspringen (Self-Relation-Collections lesen persistierte Werte anderer Zeilen, keine Nachbar-Formel derselben Zeile).
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-028` — Umgangener `with_reader`-Pool, `writer`-Lock bei Backup/Blob/GC, `ORDER BY` im Boundary-Probe & N+1-Hotspots
- **Severity:** `HIGH`
- **Kategorie:** `performance`
- **Status:** `closed`
- **Gemeldet von:** `Perf-A`, `Perf-B`, `Arch-A`
- **Fundstelle(n):** `crates/skra-storage/src/{lib,blobs,bundle,catalog,formulas,script_host}.rs`, `crates/skra-query/src/{compiler/mod.rs,executor.rs,volatile.rs}`
- **Problem & Nachweis:** 9 Public-Read-Methoden in `lib.rs` umgehen `with_reader`; `create_backup`/`put_blob`/`gc_blobs` halten den globalen `writer`-Lock während langsamer Disk-I/O; `compile_boundary_probe` sortiert die gesamte Tabelle für ein 1-Bit-Flag; `list_cell_issues` macht N+1-Queries; `recompute_cross_table_formulas` erzeugt N×F QuickJS-Runtimes; `fire_record_triggers` scannt `_skra_scripts` bei jedem Write.
- **Auswirkung:** Hohe Latenz, Lock-Contention und mobile Akku-Last.
- **Maßnahme / Fix:** Alle Read-Methoden auf `with_reader`, `create_backup` auf Reader-Verbindung, `put_blob`/`gc_blobs` Disk-I/O außerhalb `writer`-Lock, `compile_boundary_probe` als `SELECT 1 ... LIMIT 1` ohne `ORDER BY`, `list_cell_issues` als SQL-`JOIN`, `recompute_cross_table_formulas` gebatcht via `eval_formula_batch` pro Spalte + Fast-Path bei 0 Formeln, `fire_record_triggers` gezielt per SQL-Index filtern.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runde 3; Regressionstests grün, keine Folgefehler).

### `F-029` — `preview_schema_op` bricht vor `affected_formulas` ab + materialisierte Formeln in Rollups abgelehnt
- **Severity:** `HIGH`
- **Kategorie:** `spec-parity`
- **Status:** `closed`
- **Gemeldet von:** `Test-B`
- **Fundstelle(n):** `crates/skra-storage/src/schema_ops/{preview,rollup_guards}.rs`, `crates/skra-query/src/compiler/rollup.rs:124-130`
- **Problem & Nachweis:** `preview_schema_op` ruft `validate_schema_op_preconditions` auf und bricht mit `Err` ab, bevor `affected_formulas`/`affected_scripts` befüllt werden; `rollup_guards.rs` und `compiler/rollup.rs` lehnen materialisierte (`!volatile`) `FieldType::Formula`-Ziel-/Filterspalten pauschal ab.
- **Auswirkung:** Impact-Preview für Formeln ist nicht erreichbar; Spec 03 Rollup-Unterstützung für materialisierte Formeln fehlt.
- **Maßnahme / Fix:** In `preview_schema_op` Dependency-Guard-Fehler abfangen und dennoch `affected_formulas`/`affected_scripts` sauber befüllen; materialisierte Formeln in `rollup_guards.rs` und `compiler/rollup.rs` via `effective_sql_field_type` freischalten (inkl. Guard bei Formel-Typänderung/Archivierung).
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-030` — `skra-ffi` UniFFI-Fassade & `Arc`-Handle-Design
- **Severity:** `HIGH`
- **Kategorie:** `architecture`
- **Status:** `wontfix`
- **Gemeldet von:** `Arch-B`
- **Fundstelle(n):** `crates/skra-ffi/src/lib.rs:1-23`
- **Problem & Nachweis:** `skra-ffi` ist aktuell ein 23-Zeilen-Stub ohne UniFFI-Bindings.
- **Auswirkung:** Kein M0–M3-Core-Fehler — `skra-ffi` ist planmäßiger Bestandteil von **Milestone M4** (Clients & FFI). `SyncEngine<'a, B: SyncBackend + ?Sized>` wird dennoch direkt vorbereitet.
- **Maßnahme / Fix:** `wontfix` für Audit 001 (geplant für M4); `?Sized`-Relaxation auf `SyncEngine` wird bereits umgesetzt.
- **Re-Verifikation:** N/A (`wontfix`).

### `F-031` — 3 ungefrorene QuickJS-ng-Iterator-Prototypen, fehlende Batch-Deadline & verschluckte Interrupts in `try_unwrap_dec`
- **Severity:** `MEDIUM`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-B`, `Arch-B`
- **Fundstelle(n):** `crates/skra-script/src/{bridge,sandbox}.rs`, `crates/skra-query/src/volatile.rs`
- **Problem & Nachweis:** `%RegExpStringIteratorPrototype%`, `%IteratorHelperPrototype%` und `%WrapForValidIteratorPrototype%` sind nicht eingefroren; `eval_formula_batch` setzt das 50-ms-Timeout pro Zeile zurück statt kumulativ gegen `QueryOptions::timeout_ms`; `try_unwrap_dec` schluckt OOM/Timeout-Exceptions via `.ok()?`.
- **Auswirkung:** Cross-Row-Prototype-Pollution, 22,5s-Query-DoS trotz 2s-Timeout und Weiterverwendung vergifteter QuickJS-Contexts.
- **Maßnahme / Fix:** Alle 3+ Iterator-Prototypen einfrieren, `batch_deadline: Option<Instant>` in `eval_formula_batch` + `volatile.rs` + `backfill_table_formulas` erzwingen, `try_unwrap_dec` Fehler per `Result` propagieren.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-032` — `O_NONBLOCK`/`O_NOFOLLOW`-Portabilität, Windows-Device-Namen, `read_from_file`-TOCTOU, WAL-Backup-Guard & CLI-Overlap
- **Severity:** `MEDIUM`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-A`, `Sec-B`, `Arch-B`
- **Fundstelle(n):** `crates/skra-sync/src/{backend,crypto}.rs`, `crates/skra-storage/src/bundle.rs`, `crates/skra-cli/src/{sync_cmd,main}.rs`
- **Problem & Nachweis:** `libc_o_nofollow()` hat falsche Werte auf PowerPC/DragonFlyBSD; `get_bounded` & `read_from_file` fehlt `O_NONBLOCK` (FIFO-Hang) bzw. Post-Open-`fstat`; Windows-Namen `con`/`nul`/`aux`/`prn`/`com1..9`/`lpt1..9` erlaubt; `create_online_backup` schützt `data.sqlite-wal`/`-shm` nicht; `cmd_sync_folder` legt `--sync-dir` vor Overlap-Check an und prüft `--key-file`-in-`--sync-dir` nicht; `cmd_schema_types` nutzt `fs::write` + `skra_storage::codec` direkt.
- **Auswirkung:** Plattform-Inkompatibilität, FIFO-Hänger, versehentliches Überschreiben von WAL/Keys.
- **Maßnahme / Fix:** Architektur-korrekte `O_NOFOLLOW | O_NONBLOCK`, `fstat` + vorallokiertes `Zeroizing<String>` in `read_from_file`, Windows-Device-Namen sperren, WAL/SHM-Backup-Schutz, Overlap-/Keyfile-Check vor `open()`, `cmd_schema_types` über `QueryEngine::open_readonly` + atomares Schreiben.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-033` — Verschluckte Fehler, ungeprüfte `format_version`, `verify()`-Lücken & doppelte Aggregate-Aliases
- **Severity:** `MEDIUM`
- **Kategorie:** `rust-idioms`
- **Status:** `closed`
- **Gemeldet von:** `Arch-A`, `Arch-B`, `Data-A`, `Test-B`
- **Fundstelle(n):** `crates/skra-storage/src/{verify,sync_bridge,undo,schema_ops/validation}.rs`, `crates/skra-query/src/{executor,compiler/aggregate}.rs`, `crates/skra-sync/src/{engine,backend}.rs`
- **Problem & Nachweis:** `apply.rs`/`schema_apply.rs`/`undo.rs`/`backend.rs`/`ProgressGuard` schlucken echte SQLite-/IO-Fehler; `engine.rs` prüft `format_version` nicht und schluckt `DatabaseIdMismatch` in `try_download_eager_blob`; `verify.rs` fehlt `manifest.json`-Check in `verify_database`, M:N-FK-/Soft-Delete-Check, FTS5-`integrity-check`, v3/v4-Systemtabellen-Check & `u32`-`last_hlc_counter`-Prüfung; `schema_ops/validation.rs` ignoriert Lazy-Blobs bei Attachment-Defaults; `compile_aggregate_query` erlaubt doppelte Aliase.
- **Auswirkung:** Stille Korruption, übersehene DB-Schäden und falsche Aggregat-Ergebnisse.
- **Maßnahme / Fix:** Alle Fehler explizit matchen/propagieren, `format_version == WIRE_PAYLOAD_VERSION` erzwingen, `verify.rs` um alle genannten Checks erweitern, `blob_exists_local_or_remote` teilen, eindeutige Aggregat-Aliases validieren.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-034` — False-Positive-`UpdateVsDelete` nach LAN-Sync & fehlender Shield-#1-Snapshot bei Cascade-Approve
- **Severity:** `MEDIUM`
- **Kategorie:** `crdt-sync`
- **Status:** `closed`
- **Gemeldet von:** `Data-B`
- **Fundstelle(n):** `crates/skra-storage/src/sync_bridge/conflicts.rs:94-118`, `crates/skra-sync/src/{engine,lan}.rs`
- **Problem & Nachweis:** `record_update_vs_delete_if_concurrent_cells` prüft `o.synced_batch IS NULL` (wird von LAN-Sync nie gesetzt → kausale Deletes nach LAN-Sync erzeugen Konflikte); bei genehmigten Cascade-Massenlöschungen (<10 Ops) wird kein Shield-#1-Snapshot erstellt.
- **Auswirkung:** Konflikt-Spam bei LAN-Nutzern und fehlender Rollback-Punkt vor großen Cascade-Löschungen.
- **Maßnahme / Fix:** In `conflicts.rs` zusätzlich Peer-`last_hlc_phys_ms` / `op_seq` berücksichtigen; Shield #1 immer auslösen, wenn `allow_mass_deletion` aktiv oder effektive Löschzahl >= `snapshot_op_threshold`.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runde 4; Regressionstests grün, keine Folgefehler).

### `F-035` — Query-, Script- und Sync-Allokations-/Algorithmus-Hotspots
- **Severity:** `MEDIUM`
- **Kategorie:** `performance`
- **Status:** `closed`
- **Gemeldet von:** `Perf-A`, `Perf-B`, `Arch-B`
- **Fundstelle(n):** `crates/skra-query/src/{sqlite_ext,compiler/filter,compiler/mod,cursor,executor}.rs`, `crates/skra-script/src/{bridge,sandbox,analyzer}.rs`, `crates/skra-storage/src/sync_bridge/{schema_v4,checkpoint}.rs`, `crates/skra-sync/src/engine.rs`
- **Problem & Nachweis:** Heap-Allokationen pro Zeile in `SKRA_NOCASE`/UDFs, `InValues` als O(K)-`OR`-Kette, `DESC`-Sortierung verliert Tuple-Seek, doppeltes `decBridge("parse")` in `SkraDecimal`, per-Row-`qctx`-Allokation, 3-faches Lexing in `analyze_formula`, `backfill_sync_v4` lädt gesamte `_skra_oplog` in RAM, `checkpoint.rs` fragt HLCs pro Zelle einzeln ab + totes `load_link_hlc`, unnötiges `ops.clone()` in `push()`.
- **Auswirkung:** Deutlich höhere CPU-/RAM-Last bei großen Tabellen, Formeln und Sync-Migrationen.
- **Maßnahme / Fix:** Zero-Alloc-`SKRA_NOCASE` & Zero-Copy-`ctx.get_raw`, `IN (...)` für `InValues`, angeglichene `_id`-Tie-Break-Richtung, 1× `sort_fingerprint` pro Seite, `makeDecCanonical` + wiederverwendetes gefrorenes `qctx`, `ensure_balanced_tokens`, gepagetes `backfill_sync_v4`, Bulk-HLC-Load in `checkpoint.rs`, `ops.len()` vor Move in `push()`.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-036` — Test-, Benchmark- und Fuzz-Qualitätslücken
- **Severity:** `MEDIUM`
- **Kategorie:** `testing`
- **Status:** `closed`
- **Gemeldet von:** `Test-A`
- **Fundstelle(n):** `crates/skra-sync/benches/sync_benchmarks.rs:147`, `crates/skra-cli/tests/cli_integration.rs:345`, `crates/skra-sync/tests/{sync_integration,chaos_proptest,redteam_regressions}.rs`, `crates/skra-script/tests/decimal_proptest.rs`, `crates/skra-query/tests/query_integration.rs`, `crates/skra-script/src/lib.rs:88`
- **Problem & Nachweis:** `bench_crdt_merge_200_remote_ops` benchmarkt JSON-Fehler+Rollback; CLI-Sentinel liegt im falschen Ordner `tmp_trash/` statt `tmp/`; `db_desktop` bleibt doppelt geöffnet im LAN-Test; `sleep(5ms)` potenziell flaky; `resolve_conflict`-Matrix, `Undo`+Sync, LAN >1.000 Ops/Shields/Lazy, `decimal_proptest` (`mul`/`div`/`round`), Empty/`i64::MIN`-Queries und strenge `MemoryLimitExceeded`-Assertion fehlen.
- **Auswirkung:** Falsche Benchmark-Zahlen und ungetestete Fehler-/Sync-Pfade.
- **Maßnahme / Fix:** Benchmarks und Sentinel reparieren, deterministische Tests & alle genannten Lücken ergänzen.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-037` — Veraltete Wire-/Schema-/API-Dokumentation in Specs & `AGENTS.md`
- **Severity:** `MEDIUM`
- **Kategorie:** `spec-parity`
- **Status:** `closed`
- **Gemeldet von:** `Test-B`
- **Fundstelle(n):** `specs/architecture/01..04`, `specs/adrs/0001..0004`, `AGENTS.md`
- **Problem & Nachweis:** `04-sync-and-encryption.md` & `ADR-0003:73` beschreiben noch altes v1-LAN-Protokoll, alte KDF-Kontexte, fehlendes `path_len` in AAD, altes `PairingPayload`-Layout und fehlendes `_skra_sync_applied_batches`/`last_lan_op_seq`; `03-scripting-and-formulas.md` listet veraltete `run_action_script`-Signatur/Error-Varianten; `AGENTS.md`/ADRs verorten Formel-DAG noch in `skra-query` statt `skra-script`; `01-storage-core.md` zeigt noch `Status: Proposed` / `user_version = 1`.
- **Auswirkung:** Interop- und Bindings-Fallen bei M4-Client-Entwicklung.
- **Maßnahme / Fix:** Alle genannten Spec-Abschnitte synchron zur Engine-v4-/`SKLP v2`-Implementierung aktualisieren.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-038` — Dead Code, non-kommutatives `resolve_lww` & Dateien nahe dem 1.200-Zeilen-Limit
- **Severity:** `MEDIUM`
- **Kategorie:** `architecture`
- **Status:** `closed`
- **Gemeldet von:** `Arch-A`, `Arch-B`
- **Fundstelle(n):** `crates/skra-query/src/lib.rs:38-68`, `crates/skra-storage/src/{ddl,formulas}.rs`, `crates/skra-sync/src/lib.rs:58-76`, `Cargo.toml:54`
- **Problem & Nachweis:** Ungenutztes `PageRequest`, verworfenes `load_all_relations` in `ddl.rs:212`, totes `formula_result_type_config`, ungenutztes `x25519-dalek/static_secrets`, non-kommutatives `resolve_lww` bei `local.hlc == remote.hlc`, sowie Dateien knapp unter 1.200 Zeilen (`executor.rs`, `apply.rs`, `bridge.rs`, `lan.rs`).
- **Auswirkung:** Wartungsballast und Risiko das Hard-Cap beim nächsten Feature zu reißen.
- **Maßnahme / Fix:** Dead Code bereinigen, `resolve_lww` deterministisch kommutativ über `(hlc, value)` machen und kritische Dateien beim Fixen sauber unterhalb des Caps halten (ggf. splitten).
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-039` — Heap-Leak in `PairingPayload::encode`, Stack-Key-Arrays & ungepaddete Checkpoint-Timestamps / `u64::MAX`-Loop
- **Severity:** `MEDIUM`
- **Kategorie:** `security`
- **Status:** `closed`
- **Gemeldet von:** `Sec-A`, `Arch-B`
- **Fundstelle(n):** `crates/skra-sync/src/crypto.rs:88-92,130,528,570,616`, `crates/skra-sync/src/engine.rs:423-425,507`
- **Problem & Nachweis:** `PairingPayload::encode` erzeugt einen temporären unzeroisierten Base64-`String`; lokale `[u8; 32]`-Stack-Keys werden nicht gezeroized; Checkpoint-IDs nutzen ungepaddetes `now_ms_i64()` (bricht lexikographisches `sort/pop`); `next_wm.saturating_add(1)` kann bei `u64::MAX` endlos loopen.
- **Auswirkung:** Rest-Schlüsselmaterial im Heap/Stack und fehlerhafte Checkpoint-Auswahl.
- **Maßnahme / Fix:** `URL_SAFE_NO_PAD.encode_string` direkt in vorallokiertes `Zeroizing<String>`, Stack-Arrays via `Zeroizing`/`zeroize()` löschen, `ckpt-{:016}-...` nutzen, `checked_add(1)` in der Watermark-Schleife.
- **Re-Verifikation:** `PASS` (unabhängige Re-Verifikation, Runden 1–2; Regressionstests grün, keine Folgefehler).

### `F-040` — Descriptor-basiertes `openat` (`cap-std`), PAKE-Pairing & `argon2`/`blake3` `zeroize`-Features
- **Severity:** `LOW`
- **Kategorie:** `security`
- **Status:** `wontfix`
- **Gemeldet von:** `Sec-A`
- **Fundstelle(n):** `Cargo.toml:37,39`, `crates/skra-sync/src/{backend,crypto,lan}.rs`
- **Problem & Nachweis:** Weiterführende Defense-in-Depth-Härtungen, die neue externe Crates (`cap-std`/`rustix`) oder Lockfile-Änderungen bzw. ein Online-PAKE-Protokoll erfordern.
- **Auswirkung:** Geringes Restrisiko unter dem lokalen Single-User-Threat-Model; wird gezielt beim M4-Platform-Hardening (Android/Desktop-Keystore & Netzwerk-Adapter) aufgegriffen.
- **Maßnahme / Fix:** `wontfix` für Audit 001; für M4 vorgemerkt.
- **Re-Verifikation:** N/A (`wontfix`).

---

## Widerlegte Meldungen (`false_positive`)

- **`Sec-B` (verifiziert sauber):** SQL-Identifier-Quoting (`quote_ident`), SQLite-View-Generierung (`ddl.rs`), JSONPath-Validierung, FTS5-Term-Quoting, Quick-Filter-Parser-Rekursionslimit, QuickJS-ng-ReDoS (`lre_check_timeout`) und `WeakMap`-`SkraDecimal`-Branding wurden geprüft und als sicher bestätigt.
- **`Sec-A` (verifiziert sauber):** AEAD-Envelope-Header/AAD-Konstruktion, `X25519`-`was_contributory()`-Check, `SKLP v2`-Transkript-Bindung, `actions/checkout`-SHA-Pinning und Workspace-`forbid(unsafe_code)`/`deny(unwrap_used)` wurden geprüft und als sicher bestätigt.

---

## Verifikations-Protokoll

- **Durchlauf 0 (`2026-12-29`):** Initiales 10-Subagenten-Audit (5 Teams × 2 Winkel) auf Commit `8d75827` abgeschlossen; 40 deduplizierte Befunde erfasst (38 `open`, 2 `wontfix`).
- **Durchläufe 1–2 (`2026-12-29`):** Erste unabhängige Re-Verifikation aller 38 Fixes durch 3 Verifier-Subagenten; 34/38 Findings `PASS` (`F-001`–`F-010`, `F-012`–`F-021`, `F-023`–`F-027`, `F-029`, `F-031`–`F-033`, `F-035`–`F-039`), 4 Findings (`F-011`, `F-022`, `F-028`, `F-034`) in gezielten Nachbesserungs-Loop geschickt.
- **Durchlauf 3 (`2026-12-29`):** `F-028` unabhängig als `PASS` bestätigt (35/38).
- **Durchlauf 4 (`2026-12-29`):** `F-034` unabhängig als `PASS` bestätigt (36/38).
- **Durchläufe 5–11 (`2026-12-29`):** `F-011` iterativ gegen sämtliche JS-Lexer-Kontext-Edge-Cases gehärtet; synchrone Formeln lehnen `async`- und `class`-Konstrukte vorab ab (`crates/skra-script/src/{lexer,lexer_context}.rs`). In Runde 11 unabhängig als `PASS` bestätigt (37/38).
- **Durchläufe 12–21 (`2026-12-29`–`2026-12-30`):** `F-022` architektonisch sauber neu aufgebaut: atomarer Non-Empty-DB-Checkpoint-Re-Bootstrap über die SQLite Online Backup API (`rebootstrap.rs`), fail-closed `SyncError::StaleCheckpoint`-Guard gegen veraltete BYO-/OOO-/LAN-Checkpoints, exakte `_skra_schema_hlc`-Wiederherstellung, `PurgedEntityEntry`- & `CellIssueEntry`-Transfer, Phase-1-`RecordTombstone` vor `CellSet` für `Unique(Hard)`-Kollisionsfreiheit sowie `(batch_seq, min_op_seq, max_op_seq)`- und Per-Op-`op_seq`-Deduplizierung in BYO-`pull()` und LAN-`apply_lan_delta()`. In Runde 21 unabhängig als `PASS` bestätigt (38/38, 0 `open`, 0 Regressionen).
- **Abschluss (`2026-12-30`):** Alle 38 behobenen Befunde auf `closed` gesetzt, Tier-2-Prüfungen erfolgreich abgeschlossen, SSH-signiert committet und gepusht.
