# Plan 0005: M3 — Multi-Device Sync Engine, Cell-Level CRDT & Post-Quantum E2EE

- **Status:** Completed
- **Datum:** 2026-12-29
- **Technische Spezifikation:** [04-sync-and-encryption.md](../architecture/04-sync-and-encryption.md)
- **ADR-Bezug:** [ADR-0003](../adrs/0003-sync-and-encryption.md)

## Ziel

Vollständige, kryptografisch gehärtete, transportunabhängige Multi-Device-Sync-Engine in `skra-sync` + `skra-storage` (Engine-Format v4) + `skra-cli` inklusive zellenbasiertem HLC-CRDT, Konflikterhalt (`_skra_conflicts`), allen 4 Sync-Schutzschilden, Post-Quantum-sicherer E2EE (`XChaCha20-Poly1305` + `BLAKE3-KDF` + `Argon2id` + Hybrid `X25519`/`ML-KEM-768` LAN-P2P), Lazy-Blob-Sync, Checkpoints und Chaos-Property-Tests.

---

## Umsetzung in 7 Phasen

### M3.1 — Krypto-Dependencies & Domain-Modell (`Cargo.toml`, `skra-model`)
- Pure-Rust, geprüfte Krypto-Crates (MIT/Apache-2.0/BSD-3-Clause, `deny.toml`-konform): `chacha20poly1305`, `argon2`, `zeroize`, `base64`, `x25519-dalek`, `fips203`, `getrandom`.
- `skra-model`: `SyncOpKind::from_tag`, `ConflictKind`, `SyncConflict`, `SyncShieldAlert`, `SyncStatusSummary`.

### M3.2 — Storage Engine v3 → v4 & `sync_bridge` (`skra-storage`)
- Engine-Migration v3 → v4 (`_skra_cell_hlc`, `_skra_record_hlc`, `_skra_link_hlc`, `_skra_schema_hlc`, `_skra_sync_applied`, `_skra_sync_peers`, `_skra_sync_blobs`, `_skra_sync_pending`) inkl. Backfill bestehender Datenbanken und Read-Only-Kompatibilität für v1/v2/v3.
- Kanonisierung aller `SchemaOp`-IDs vor `_skra_oplog`-Schreibvorgängen; automatisches HLC-Watermark-Update bei lokalen Mutationen inkl. Undo/Redo.
- `skra_storage::sync_bridge`: Transaktionaler CRDT-Batch-Applikator (idempotent, kommutativ, kausale Deferral-Queue `_skra_sync_pending`, Konflikt-Recording, Quarantäne bei Schema-vs.-Daten-Konflikt, Formel-/FTS5-/View-Rebuild, `PRAGMA foreign_key_check`), 1-Klick-Konfliktauflösung, unabhängige Pre-Merge-Snapshots.

### M3.3 — Post-Quantum E2EE, Envelopes, Recovery & Pairing (`skra-sync`)
- `SyncKey` (`ZeroizeOnDrop`, redaktierte `Debug`-Ausgabe), `BLAKE3-KDF` Subkey-Ableitung pro `db_id`/Domain.
- Versionierter AEAD-Envelope (`SKRA` + `version` + `crypto_suite_id` + 24B Nonce + `XChaCha20-Poly1305` + strikte AAD auf `db_id`, Objekttyp & Pfad).
- `Argon2id`-Recovery-Envelope, QR-/Copy-Code-Pairing (`skra-pair-v1:...`) und rotierender blinder mDNS-Discovery-Tag.

### M3.4 — `SyncBackend`, `LocalFolderBackend`, `MemoryBackend` & `SyncEngine` (`skra-sync`)
- 4-Methoden-Trait `SyncBackend` (`list`, `get`, `put_atomic`, `delete`) + strikte Pfad-Validierung gegen Path-Traversal/Symlinks.
- Syncthing-/rsync-sicheres `LocalFolderBackend` (Temp-File + `fsync` + atomares Rename) und fehlereinjizierbares `MemoryBackend`.
- `SyncEngine` mit allen **4 Schutzschilden** (Auto-Snapshots, Massenlöschungs-Fail-Safe, Clock-Skew-/Delta-Validierung & Start-Fresh-Schutz, Cloud-Ordner-Warnung), Lazy/Eager-Blob-Sync und kompaktierten Checkpoints.

### M3.5 — Hybrid Post-Quantum LAN-P2P-Protokoll (`skra-sync`)
- Authentifizierter Hybrid-PQ-Handshake (`X25519` + FIPS-203 `ML-KEM-768` + gegenseitiger `SyncKey`-Transkript-MAC) über `Read + Write` / `TcpStream`.
- Direktionale `XChaCha20-Poly1305`-Frame-Verschlüsselung mit streng monotonem Frame-Counter gegen Replay/Reflection.
- Direkter Peer-to-Peer Watermark-, OpBatch- und On-Demand-Blob-Austausch (`sync_lan_initiator` / `sync_lan_responder`).

### M3.6 — CLI-Sync-Befehle (`skra-cli`)
- `skra sync keygen`, `skra sync status <db_dir>` (strictly read-only), `skra sync conflicts <db_dir>` (strictly read-only), `skra sync folder <db_dir> --sync-dir <path> --key-file <path> [--lazy-blobs] [--allow-mass-delete]`.

### M3.7 — Chaos-/Property-Tests, Benchmarks, Red-Team-Audit & Tier-2-Abnahme
- Multi-Node-`proptest` (Konvergenz, Kommutativität, Assoziativität, Idempotenz bei beliebiger Paket-Reihenfolge, Duplikaten, Korruption, Update-vs.-Delete, Schema-vs.-Daten).
- Integrationstests inkl. Live-Loopback-TCP-Sync mit Hybrid-PQ-Handshake, Lazy Blobs, Checkpoints, 4 Schutzschilden und v3→v4-Migration.
- Criterion-Benchmarks (`crates/skra-sync/benches/sync_benchmarks.rs`).
- Paralleles 2-Agenten-Red-Team-Audit (Krypto/LAN/Backend vs. CRDT/Storage/Shields), Behebung aller Befunde inkl. Regressionstests, Tier-2-Verifikation und signierter Push.

---

## Abnahmekriterien (Definition of Done)

- [x] `cargo fmt --all -- --check`, `cargo run -p xtask -- file-sizes` (alle Dateien ≤ 1.200 Zeilen), `cargo clippy --workspace --all-targets -- -D warnings` mit 0 Warnungen.
- [x] `#![forbid(unsafe_code)]`, panic-frei, alle Krypto-Dependencies `deny.toml`-konform.
- [x] Multi-Device-Chaos-`proptest` beweist deterministische Konvergenz ohne Datenverlust und mit 0 `PRAGMA foreign_key_check`-Verletzungen.
- [x] Tampering, Path-Swap, Cross-DB-Replay, abgeschnittene Chunks, falscher Key und MITM/ungültiger LAN-Peer werden deterministisch abgewiesen.
- [x] Alle 4 Sync-Schutzschilde (Auto-Snapshot, Massenlöschungs-Stopp, Clock-Skew/Start-Fresh, Cloud-Ordner-Warnung), Lazy Blobs, Checkpoints und 1-Klick-Konfliktauflösung sind getestet.
- [x] Live-TCP-LAN-Sync mit Hybrid `X25519 + ML-KEM-768` Handshake und v3→v4-Migration bestehen inkl. Read-Only-Kompatibilität auf v1/v2/v3-Bundles.
