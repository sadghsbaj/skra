# 04 — Sync Engine, CRDT Merging & Post-Quantum Encryption

- **Status:** Implemented (Engine v4)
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
    - `_skra_sync_peers(node_id PRIMARY KEY, last_batch_seq, last_lan_op_seq, last_hlc_phys_ms, last_hlc_counter, updated_at)` — tracks contiguous BYO-Storage batch watermarks (`last_batch_seq`) and isolated LAN-P2P watermarks (`last_lan_op_seq`) independently so both transports compose cleanly
    - `_skra_sync_applied_batches(node_id, batch_seq, applied_at, PRIMARY KEY (node_id, batch_seq))` — records applied remote batch sequences explicitly so out-of-order deliveries never leapfrog gaps
    - `_skra_sync_purged_entities` — tombstones permanently purged tables/columns so stale or out-of-order historical ops cannot resurrect purged entities or stall `_skra_sync_pending`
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
- Domain-separated subkeys via `BLAKE3::derive_key` using context `skra-sync-v1:<purpose>:<db_id_hex32>`:
  - `skra-sync-v1:op-batch:<db_id_hex32>` — OpLog batch encryption
  - `skra-sync-v1:blob:<db_id_hex32>` — Content-addressed blob encryption
  - `skra-sync-v1:checkpoint:<db_id_hex32>` — Compacted checkpoint encryption
  - `skra-sync-v1:mdns-discovery:<db_id_hex32>` — Blind hourly-rotating discovery tag (mDNS & `SKLP v2` `ClientHello`)
  - `skra-sync-v1:lan-ch-auth:<db_id_hex32>` — Pre-KEM `ClientHello` authenticator MAC key
  - `skra-sync-v1:lan-auth:<db_id_hex32>` — Mutual LAN-P2P hybrid master-secret key

### 2.2 Versioned AEAD Envelope (Data-at-Rest & BYO-Cloud)
Fixed binary header + authenticated ciphertext:
- `magic: [u8; 4]` = `b"SKRA"`
- `format_version: u16` (BE) = `1`
- `crypto_suite_id: u16` (BE) = `1` (`XChaCha20Poly1305` + `BLAKE3-KDF`, 128-bit PQ security against Grover)
- `nonce: [u8; 24]` (fresh CSPRNG 192-bit nonce per object)
- `ciphertext || poly1305_tag`
- **Mandatory Associated Data (AAD):** `magic (4B) || format_version (u16 BE) || crypto_suite_id (u16 BE) || db_id (16B) || object_kind_tag (u8) || path_len (u32 BE) || canonical_object_path`.
  - Prevents cross-database replay, object-kind confusion, prefix-ambiguity, and path-swap attacks on untrusted cloud storage.
  - Truncated or half-uploaded files fail Poly1305 authentication and are never applied to SQLite.

### 2.3 Recovery Key & Device Pairing
- **Recovery Envelope (`skra-recovery-v1:...`):** Derives a 256-bit KEK from user passphrase + 16-byte random salt using **Argon2id** (`m=64 MiB, t=3, p=1` default, validated against strict upper bounds `m <= 128 MiB`, `t <= 6`, `p <= 4`, `m*t <= 512 MiB-iter`) and wraps `(db_id, SyncKey)` with `XChaCha20-Poly1305` + AAD binding the 58-byte header (`magic "SKRR" || version || m || t || p || salt || nonce`).
- **Pairing Payload (`skra-pair-v1:...`):** Unpadded URL-safe Base64 encoding of the exact binary layout (wrapped in `Zeroizing`):
  `version (u8 = 1) || db_id (16B) || sync_key (32B) || created_at_ms (i64 BE, 8B) || issuer_node_len (u8) || issuer_node_id (UTF-8, 1..=64B) || keyed_blake3_tag (16B, keyed via blake3::derive_key("skra-pair-checksum-v1", sync_key))` — suitable for QR codes or desktop copy-paste, with optional expiry + 5-minute future-skew enforcement (`decode_with_max_age`).

### 2.4 Hybrid Post-Quantum LAN-P2P Protocol (`SKLP v2`: `X25519 + fips203 ML-KEM-768`)
- Runs over any `Read + Write` stream (`TcpStream` on local Wi-Fi), 100% pure Rust (`#![forbid(unsafe_code)]`, `x25519-dalek` + NIST FIPS 203 `fips203::ml_kem_768`).
- **Zero cleartext `db_id` or `node_id` on the wire** and strict pre-handshake frame caps prevent unauthenticated memory/CPU DoS and `db_id` existence oracles.
- **Handshake:**
  1. **Initiator → Responder (`ClientHello`, exact 1,302 B):**
     `magic (4B "SKLP") || version (u16 BE = 2) || blind_tag (16B hourly rotating BLAKE3 tag under skra-sync-v1:mdns-discovery:<db_id_hex32>) || client_nonce (32B) || x25519_pk (32B) || mlkem768_ek (1,184B) || ch_auth (32B pre-KEM keyed BLAKE3 MAC with domain "skra-lan-ch-auth-v2" under skra-sync-v1:lan-ch-auth:<db_id_hex32>)`.
  2. **Responder Validation & Response (`ServerHello`, exact 1,190 B):**
     Verifies `ch_auth` (constant-time) and `blind_tag` within `[hour - 1, hour, hour + 1]` **before** running `X25519` (with `was_contributory()` check) or `ML-KEM-768` encapsulation.
     Computes `transcript_hash = BLAKE3("skra-lan-transcript-v2" || len(ClientHello) || ClientHello || len(ServerHello_body) || ServerHello_body)` and `master = BLAKE3_keyed(lan_auth_key, "skra-lan-pq-hybrid-v2" || x25519_ss || mlkem_ss || transcript_hash)`.
     Sends `ServerHello`: `magic (4B) || version (2B) || server_nonce (32B) || x25519_pk (32B) || mlkem768_ct (1,088B) || server_mac (32B, BLAKE3_keyed(master, "server-auth" || transcript_hash))`.
  3. **Initiator → Responder (`ClientFinish`, exact 32 B):**
     Runs `X25519` (`was_contributory()`), decapsulates `mlkem768_ct`, derives `master`, verifies `server_mac` (constant-time), and sends `client_mac (32B, BLAKE3_keyed(master, "client-auth" || transcript_hash || server_mac))`.
  4. **Encrypted Post-Handshake `node_id` Exchange & Delta Streaming:**
     Derives directional keys via `BLAKE3::derive_key` with labels `skra-lan-session-c2s-v2` (32B), `skra-lan-session-s2c-v2` (32B), and `skra-lan-session-salt-v2` (15B). Both peers exchange `local_node_id` strictly inside the first encrypted frames (rejecting self-sync with identical `node_id`), then exchange paginated op chunks and raw binary blob chunks (`<= 2 MiB`) keyed by isolated `last_lan_op_seq` watermarks.
- **Properties:**
  - **Hybrid Post-Quantum Forward Secrecy** (FIPS 203 `ML-KEM-768` + `X25519`): recorded traffic stays confidential even if quantum computers break X25519 or `SyncKey` leaks later.
  - **Pre-KEM Mutual Authentication** bound to `SyncKey`: unauthorized LAN peers are rejected before any KEM work, metadata, or ops are exchanged.
  - **Directional Session Keys & Frame AEAD:** `c2s_key` and `s2c_key` with strict monotonic 64-bit frame counters, 24B `XChaCha20-Poly1305` nonce (`dir (0x01/0x02) || seq (u64 BE) || session_salt (15B)`), and 25B AAD (`dir || seq || db_id (16B)`) prevent reflection and replay attacks.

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
   - **Clock-Skew Guard (`SyncShieldAlert::ClockSkew`, default `max_clock_skew_ms = 10 min`):**
     - **Asynchronous BYO-Storage pull:** enforces a **forward-only** skew check (`remote_ts > now + max_clock_skew_ms`) so legitimate multi-day offline edits sync cleanly without false positives, combined with an **extreme-past sanity floor** rejecting corrupted/implausibly ancient timestamps (excluding synthetic genesis `physical_ms == 0` checkpoint ops).
     - **Live LAN-P2P sync:** enforces a **bidirectional** clock-skew check (`|now - remote_ts| > max_clock_skew_ms`) because both peers communicate live in real time.
     - Local HLC observation is forward-clamped (`15 min`) so manually approving a skewed peer once never virally poisons the local HLC mesh.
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
