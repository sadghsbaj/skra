# 04 — Sync Engine, CRDT Merging & Post-Quantum Encryption

- **Status:** Accepted
- **Date:** 2026-12-29
- **References:** [ADR-0002](../adrs/0002-sqlite-data-model-and-migrations.md), [ADR-0003](../adrs/0003-sync-and-encryption.md), [01-storage-core.md](01-storage-core.md)

---

## 1. Crate Boundaries & Engine Format v4

- **`skra-model`**: Pure domain types (`HlcTimestamp`, `SyncOp`, `SyncOpKind`, `ConflictKind`, `SyncConflict`, `SyncStatusSummary`, `SyncShieldAlert`). Zero crypto or I/O dependencies.
- **`skra-storage` (Engine Format v4)**:
  - Preserves read-only compatibility on v1/v2/v3 bundles; automatically runs pre-backup + v3 → v4 migration on read-write open.
  - Adds deterministic CRDT state & sync bookkeeping tables (`STRICT`):
    - `_skra_cell_hlc(table_id, record_id, column_id)` → winning `(hlc_phys_ms, hlc_counter, hlc_node_id, op_id)`
    - `_skra_record_hlc(table_id, record_id)` → `(state, hlc_phys_ms, hlc_counter, hlc_node_id, op_id)`
    - `_skra_link_hlc(relation_id, source_id, target_id)` → `(is_linked, sort_order, hlc_phys_ms, hlc_counter, hlc_node_id, op_id)`
    - `_skra_schema_hlc(entity_kind, entity_id, attr)` → `(hlc_phys_ms, hlc_counter, hlc_node_id, op_id)`
    - `_skra_sync_applied(op_id PRIMARY KEY, applied_at)` — O(1) idempotency guard
    - `_skra_sync_peers(node_id PRIMARY KEY, last_batch_seq, last_hlc_phys_ms, last_hlc_counter, updated_at)`
    - `_skra_sync_blobs(blake3_hash PRIMARY KEY, remote_present, local_present, mime_type, original_name, size_bytes, updated_at)` — Lazy/On-Demand Blob tracking
    - `_skra_sync_pending(op_id PRIMARY KEY, op_json, reason, created_at)` — Causal deferral queue for out-of-order schema/FK ops
  - Canonicalizes every `SchemaOp` with explicit resolved IDs before writing to `_skra_oplog`.
  - Exposes `skra_storage::sync_bridge` for transactional remote batch application, conflict inspection/resolution, and independent Online-Backup auto-snapshots.
- **`skra-sync`** (`#![forbid(unsafe_code)]`, depends on `skra-model` + `skra-storage`):
  - Owns all cryptography, envelopes, Argon2id recovery, QR/copy pairing, `SyncBackend` adapters, `SyncEngine` (4 shields + compaction + lazy blobs), and Hybrid Post-Quantum LAN-P2P sync.

---

## 2. Cryptographic Architecture (Post-Quantum & Crypto-Agile)

### 2.1 Key Hierarchy (`SyncKey`)
- 256-bit CSPRNG master key per database (`ZeroizeOnDrop`, redacted `Debug`).
- Domain-separated subkeys via `BLAKE3::derive_key` bound to `db_id`:
  - `skra-v1-op-batch:<db_id>` — OpLog batch encryption
  - `skra-v1-blob:<db_id>` — Content-addressed blob encryption
  - `skra-v1-checkpoint:<db_id>` — Compacted checkpoint encryption
  - `skra-v1-discovery:<db_id>` — Blind rotating mDNS discovery tag
  - `skra-v1-lan-auth:<db_id>` — Mutual peer authentication MAC key for LAN-P2P

### 2.2 Versioned AEAD Envelope (Data-at-Rest & BYO-Cloud)
Fixed binary header + authenticated ciphertext:
- `magic: [u8; 4]` = `b"SKRA"`
- `format_version: u16` (BE) = `1`
- `crypto_suite_id: u16` (BE) = `1` (`XChaCha20Poly1305` + `BLAKE3-KDF`, 128-bit PQ security against Grover)
- `nonce: [u8; 24]` (fresh CSPRNG 192-bit nonce per object)
- `ciphertext || poly1305_tag`
- **Mandatory Associated Data (AAD):** `magic || format_version || crypto_suite_id || db_id (16B) || object_kind_tag || canonical_object_path`.
  - Prevents cross-database replay, object-kind confusion, and path-swap attacks on untrusted cloud storage.
  - Truncated or half-uploaded files fail Poly1305 authentication and are never applied to SQLite.

### 2.3 Recovery Key & Device Pairing
- **Recovery Envelope (`skra-recovery-v1:...`):** Derives a 256-bit KEK from user passphrase + 16-byte random salt using **Argon2id** (`m=64 MiB, t=3, p=1` default) and wraps `(db_id, SyncKey)` with `XChaCha20-Poly1305` + AAD binding Argon2 parameters and version.
- **Pairing Payload (`skra-pair-v1:...`):** Base64url-encoded `(version, db_id, sync_key, issuer_node_id, created_at_ms, blake3_checksum)` suitable for QR codes or desktop copy-paste.

### 2.4 Hybrid Post-Quantum LAN-P2P Protocol (`X25519 + ML-KEM-768`)
- Runs over any `Read + Write` stream (`TcpStream` on local Wi-Fi).
- **Handshake:**
  1. Initiator sends `ClientHello(version, db_id, node_id, client_nonce, x25519_pk, mlkem768_ek)`.
  2. Responder validates `db_id`, generates ephemeral `x25519_sk`, encapsulates `mlkem768_ct`, derives `shared_secret = BLAKE3_KDF("skra-lan-pq-v1", x25519_ss || mlkem_ss || sync_key || transcript_hash)`, and sends `ServerHello(node_id, server_nonce, x25519_pk, mlkem768_ct, server_mac)`.
  3. Initiator decapsulates `mlkem768_ct`, computes identical `shared_secret`, verifies `server_mac` (constant-time), and sends `ClientFinish(client_mac)`.
  4. Responder verifies `client_mac` (constant-time).
- **Properties:**
  - **Hybrid Post-Quantum Forward Secrecy** (FIPS 203 `ML-KEM-768` + `X25519`): recorded traffic stays confidential even if quantum computers break X25519 or `SyncKey` leaks later.
  - **Mutual Authentication** bound to `SyncKey`: unauthorized LAN peers are rejected before any metadata or ops are exchanged.
  - **Directional Session Keys:** `c2s_key` and `s2c_key` with strict monotonic 64-bit frame counters (24-byte XChaCha20 nonce constructed from direction byte + frame counter + session salt) prevent reflection and replay attacks.

---

## 3. Deterministic Cell-Level CRDT & Conflict Preservation

- **Total Order:** `(HlcTimestamp, OpId)` forms a strict total order (`(physical_ms, counter, node_id, op_id)`).
- **Commutativity, Associativity & Idempotency:**
  - Duplicate `op_id`s are skipped via `_skra_sync_applied`.
  - Out-of-order `CellSet` before `RecordInsert` creates the record skeleton cleanly; later `RecordInsert` updates creation metadata without overwriting newer cells.
  - Out-of-order ops referencing not-yet-arrived tables/columns/relations/parent FKs are held in `_skra_sync_pending` and automatically drained once dependencies arrive, keeping `PRAGMA foreign_key_check` at zero violations at all times.
- **Zero Silent Data Loss:**
  - Cell LWW conflicts record the losing op & value in `_skra_conflicts` (`cell_lww`).
  - Concurrent Update vs. Soft-Delete always records `update_vs_delete` in `_skra_conflicts`.
  - Schema-vs.-Data type mismatches convert deterministically or quarantine into `_skra_cell_issues` (`type_conversion`, `quarantine`) plus `schema` conflict record.
  - 1-click resolution (`KeepWinner` / `RestoreLoser`) resolves the conflict and emits a fresh local HLC op when restoring the loser.

---

## 4. The Four Mandatory Sync Shields (ADR-0003 §3.1)

1. **Independent Local Auto-Snapshots:** Before applying any remote merge containing schema ops or `>= snapshot_op_threshold` record ops (default `10`), `SyncEngine` creates an Online-Backup snapshot in `backups/` isolated from sync state.
2. **Mass-Deletion Fail-Safe:** Pre-scans incoming remote tombstones before touching SQLite. If any table would lose both `>= min_delete_count` (or `>= hard_delete_count`, default `50`) or `> max_delete_ratio` (default `20%` on non-trivial tables), sync pauses with `SyncError::ShieldTriggered(SyncShieldAlert::MassDeletion { .. })` until explicitly approved.
3. **Defensive Delta Validation, Clock-Skew Guard & Start-Fresh Protection:**
   - Rejects remote timestamps drifting more than `max_clock_skew_ms` (default 10 minutes) into the future (`SyncShieldAlert::ClockSkew`).
   - Validates every remote op against payload size limits, valid IDs, and syntax (remote scripts always validate syntax before storage).
   - Blocks an empty fresh device from pushing destructive/empty state when remote peers already have data (`SyncShieldAlert::StartFreshPullRequired`).
4. **Active Cloud-Folder Warning:** Propagated from `Database::open` into `SyncStatusSummary` so clients warn users immediately if `data.sqlite` resides in a live cloud-synced directory.

---

## 5. Transport Adapter (`SyncBackend`), Checkpoints & Lazy Blobs

- `SyncBackend` 4-method trait: `list(prefix)`, `get(path)`, `put_atomic(path, bytes)`, `delete(path)`.
- Canonical layout (immutable files, zero multi-writer file conflicts):
  - `ops/<node_id>/<seq_20>.enc`
  - `blobs/<2hex>/<64hex>.enc`
  - `checkpoints/<checkpoint_id>.enc`
- **Lazy / On-Demand Blobs:** When `BlobSyncMode::Lazy` is active, remote blob metadata is indexed in `_skra_sync_blobs` without downloading payload bytes; `SyncEngine::fetch_blob_on_demand` downloads, decrypts, verifies BLAKE3 integrity, and stores the blob locally when opened.
- **Compaction / Checkpoints:** `SyncEngine::create_checkpoint` writes a single encrypted snapshot of all live tables, catalog state, HLC watermarks, and applied-op watermark so newly paired devices bootstrap quickly without replaying millions of historical ops.
