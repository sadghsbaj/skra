//! Core asynchronous BYO-Storage [`SyncEngine`] implementing push, pull, bidirectional sync,
//! lazy/eager attachment blobs, compacted checkpoints, and all 4 mandatory ADR-0003 safety shields.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use skra_model::{
    BlobHash, ConflictId, DatabaseId, HlcTimestamp, NodeId, OpId, SchemaOp, SyncConflict, SyncOp,
    SyncOpKind, SyncShieldAlert, SyncStatusSummary, TableId,
};
use skra_storage::{
    BlobMeta, CellIssueEntry, CheckpointRebootstrapInput, ConflictResolution, Database,
    PurgedEntityEntry, SchemaHlcWatermark,
};
use uuid::Uuid;

use crate::backend::{
    SyncBackend, checkpoint_path, op_batch_path, parse_op_batch_path, sync_blob_path,
};
use crate::crypto::{EnvelopeKind, SyncKey, decrypt_envelope, encrypt_envelope};
use crate::error::{BlobSyncMode, SyncApproval, SyncError, SyncPolicy};

const WIRE_PAYLOAD_VERSION: u16 = 1;
/// Minimum plausible wall-clock timestamp (2020-01-01T00:00:00Z) used to catch catastrophic
/// past-clock corruption (e.g. CMOS reset to year 1970/2000) without rejecting legitimate
/// multi-hour or multi-day offline edits.
const MIN_PLAUSIBLE_EPOCH_MS: u64 = 1_577_836_800_000;

/// Reference to an encrypted attachment blob carried in `OpBatch` / Checkpoint payloads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobManifestRef {
    /// Content-addressed BLAKE3 digest of the unencrypted blob bytes.
    pub hash: BlobHash,
    /// MIME type persisted in `_skra_blobs`.
    pub mime_type: String,
    /// Optional user-facing original filename.
    pub original_name: Option<String>,
    /// Unencrypted byte size.
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct OpBatchPayload {
    format_version: u16,
    db_id: DatabaseId,
    node_id: NodeId,
    batch_seq: u64,
    #[serde(default)]
    max_op_seq: i64,
    created_at_ms: i64,
    ops: Vec<SyncOp>,
    #[serde(default)]
    op_seqs: Vec<i64>,
    #[serde(default)]
    blobs: Vec<BlobManifestRef>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CheckpointPayload {
    format_version: u16,
    db_id: DatabaseId,
    checkpoint_id: String,
    created_at_ms: i64,
    creator_node_id: NodeId,
    peer_watermarks: BTreeMap<String, u64>,
    #[serde(default)]
    peer_batch_max_op_seqs: BTreeMap<String, i64>,
    #[serde(default)]
    applied_batches: BTreeMap<String, Vec<(u64, i64, i64)>>,
    ops: Vec<SyncOp>,
    #[serde(default)]
    blobs: Vec<BlobManifestRef>,
    #[serde(default)]
    schema_hlcs: Vec<SchemaHlcWatermark>,
    #[serde(default)]
    purged_entities: Vec<PurgedEntityEntry>,
    #[serde(default)]
    cell_issues: Vec<CellIssueEntry>,
    #[serde(default)]
    lan_peer_watermarks: BTreeMap<String, i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BlobEnvelopeHeader {
    format_version: u16,
    db_id: DatabaseId,
    hash: BlobHash,
    mime_type: String,
    original_name: Option<String>,
}

/// Detailed summary of a `push()`, `pull()`, `sync()`, or checkpoint restore operation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    /// Number of local encrypted op batches uploaded.
    pub batches_pushed: u64,
    /// Total local operations uploaded.
    pub ops_pushed: u64,
    /// Number of remote peer op batches downloaded and verified.
    pub batches_pulled: u64,
    /// Total remote operations applied into SQLite.
    pub ops_applied: u64,
    /// Duplicate remote operations skipped idempotently.
    pub ops_skipped_duplicate: u64,
    /// Remote operations deferred to `_skra_sync_pending`.
    pub ops_deferred: u64,
    /// Conflicts recorded in `_skra_conflicts`.
    pub conflicts_recorded: u64,
    /// Cells quarantined into `_skra_cell_issues` due to schema-vs.-data mismatch.
    pub quarantined_cells: u64,
    /// Encrypted blobs uploaded to remote storage.
    pub blobs_uploaded: u64,
    /// Encrypted blobs downloaded & stored locally (Eager mode).
    pub blobs_downloaded: u64,
    /// Remote blobs indexed as lazy metadata only (Lazy mode).
    pub blobs_indexed_lazy: u64,
    /// Path to independent pre-merge SQLite Online Backup snapshot (Shield #1), if created.
    pub snapshot_created: Option<PathBuf>,
    /// Remote paths skipped because decryption/authentication failed (e.g. half-written Syncthing chunk).
    pub corrupted_remote_objects: Vec<String>,
}

/// High-level multi-device sync coordinator combining a local [`Database`], E2EE [`SyncKey`],
/// transport-independent [`SyncBackend`], and safety [`SyncPolicy`].
pub struct SyncEngine<'a, B: SyncBackend + ?Sized> {
    db: &'a Database,
    key: SyncKey,
    backend: &'a B,
    policy: SyncPolicy,
}

impl<'a, B: SyncBackend + ?Sized> SyncEngine<'a, B> {
    /// Creates a new [`SyncEngine`] bound to `db`, `key`, `backend`, and `policy`.
    #[must_use]
    pub const fn new(db: &'a Database, key: SyncKey, backend: &'a B, policy: SyncPolicy) -> Self {
        Self {
            db,
            key,
            backend,
            policy,
        }
    }

    /// Returns a read-only [`SyncStatusSummary`] snapshot.
    ///
    /// # Errors
    /// Returns [`SyncError::Storage`] on SQLite query failure.
    pub fn status(&self) -> Result<SyncStatusSummary, SyncError> {
        Ok(self.db.sync_status()?)
    }

    /// Lists conflicts recorded in `_skra_conflicts`.
    ///
    /// # Errors
    /// Returns [`SyncError::Storage`] on SQLite query failure.
    pub fn list_conflicts(&self, include_resolved: bool) -> Result<Vec<SyncConflict>, SyncError> {
        Ok(self.db.list_conflicts(include_resolved)?)
    }

    /// Resolves an open conflict by keeping the HLC winner or restoring the preserved loser.
    ///
    /// # Errors
    /// Returns [`SyncError::Storage`] if conflict resolution fails.
    pub fn resolve_conflict(
        &self,
        conflict_id: ConflictId,
        resolution: ConflictResolution,
    ) -> Result<(), SyncError> {
        Ok(self.db.resolve_conflict(conflict_id, resolution)?)
    }

    /// Runs a full bidirectional sync: **pull first** (safe against Start-Fresh), then **push**.
    ///
    /// # Errors
    /// Returns [`SyncError`] on shield trigger, crypto failure, or backend/storage error.
    pub fn sync(&self, approval: SyncApproval) -> Result<SyncReport, SyncError> {
        let mut pulled = self.pull(approval)?;
        let pushed = self.push(approval)?;
        pulled.batches_pushed = pushed.batches_pushed;
        pulled.ops_pushed = pushed.ops_pushed;
        pulled.blobs_uploaded = pushed.blobs_uploaded;
        Ok(pulled)
    }

    /// Uploads unpushed local OpLog entries and local attachment blobs as immutable encrypted
    /// objects. Enforces **Shield #3 (Start-Fresh Protection)** if this replica has never pulled
    /// from remote while remote peers already have data or checkpoints.
    ///
    /// # Errors
    /// Returns [`SyncError`] on shield trigger, encryption failure, or backend I/O error.
    #[allow(clippy::too_many_lines)]
    pub fn push(&self, approval: SyncApproval) -> Result<SyncReport, SyncError> {
        let mut report = SyncReport::default();
        let db_id = self.db.manifest().db_id;
        let local_node = self.db.local_node_id()?;

        // Shield #3: Start-Fresh Protection — never let an un-synced replica push before pulling
        // when remote already contains peer op batches or checkpoints!
        if !self.db.has_any_peer_history()? && !approval.allow_start_fresh_push {
            let remote_peer_ops = self
                .backend
                .list("ops/")?
                .into_iter()
                .filter(|p| parse_op_batch_path(p).is_some_and(|(n, _)| n != local_node))
                .count();
            let remote_ckpts = self.backend.list("checkpoints/")?.len();
            let remote_count =
                u64::try_from(remote_peer_ops.saturating_add(remote_ckpts)).unwrap_or(u64::MAX);
            if remote_count > 0 {
                return Err(SyncError::ShieldTriggered(
                    SyncShieldAlert::StartFreshPullRequired {
                        remote_batch_count: remote_count,
                    },
                ));
            }
        }

        // Short-circuit idle pushes before touching remote listings: blobs are only uploaded and
        // marked `remote_present` once announced inside a committed `OpBatch`.
        let has_unpushed_ops = !self.db.read_unpushed_ops(1)?.is_empty();
        if !has_unpushed_ops {
            return Ok(report);
        }

        // Upload ONLY unpushed local blobs (listing `blobs/` only when unpushed blobs exist!),
        // deferring `mark_blob_uploaded_remote` until the `OpBatch` carrying their
        // `BlobManifestRef`s succeeds at `put_atomic`.
        let unpushed_blobs = self.db.list_unpushed_local_blobs()?;
        let remote_blob_paths: HashSet<String> = if unpushed_blobs.is_empty() {
            HashSet::new()
        } else {
            self.backend.list("blobs/")?.into_iter().collect()
        };
        let mut blob_refs = Vec::with_capacity(unpushed_blobs.len());
        let mut pending_blob_marks = Vec::with_capacity(unpushed_blobs.len());
        for meta in unpushed_blobs {
            let bpath = sync_blob_path(meta.hash);
            if !remote_blob_paths.contains(&bpath) {
                let (_, bytes) = self.db.get_blob(meta.hash)?;
                let encoded = encode_encrypted_blob(db_id, &self.key, &meta, &bytes)?;
                self.backend.put_atomic(&bpath, &encoded)?;
                report.blobs_uploaded = report.blobs_uploaded.saturating_add(1);
            }
            blob_refs.push(BlobManifestRef {
                hash: meta.hash,
                mime_type: meta.mime_type.clone(),
                original_name: meta.original_name.clone(),
                size_bytes: meta.size_bytes,
            });
            pending_blob_marks.push(meta);
        }

        // Determine highest already-published remote batch seq for `local_node` so a prior crash
        // between `put_atomic` and `mark_ops_pushed` NEVER overwrites an immutable batch path!
        let local_prefix = format!("ops/{}/", local_node.as_str());
        let remote_local_max = self
            .backend
            .list(&local_prefix)?
            .into_iter()
            .filter_map(|p| parse_op_batch_path(&p).map(|(_, s)| s))
            .max()
            .unwrap_or(0);
        let mut next_batch_seq = self
            .db
            .next_local_batch_seq()?
            .max(remote_local_max.saturating_add(1));

        let batch_limit = self.policy.max_batch_ops.max(1);
        loop {
            let pending = self.db.read_unpushed_ops(batch_limit)?;
            if pending.is_empty() {
                break;
            }
            let max_seq = pending.last().map_or(0, |(s, _)| *s);
            let mut op_seqs = Vec::with_capacity(pending.len());
            let mut ops = Vec::with_capacity(pending.len());
            for (seq, op) in pending {
                op_seqs.push(seq);
                ops.push(op);
            }
            let ops_len = ops.len();
            let batch_seq = next_batch_seq;
            next_batch_seq = next_batch_seq.saturating_add(1);
            let path = op_batch_path(&local_node, batch_seq)?;

            let payload = OpBatchPayload {
                format_version: WIRE_PAYLOAD_VERSION,
                db_id,
                node_id: local_node.clone(),
                batch_seq,
                max_op_seq: max_seq,
                created_at_ms: now_ms_i64(),
                ops,
                op_seqs,
                blobs: std::mem::take(&mut blob_refs),
            };
            let plaintext = serde_json::to_vec(&payload)?;
            let encrypted =
                encrypt_envelope(db_id, &self.key, EnvelopeKind::OpBatch, &path, &plaintext)?;
            self.backend.put_atomic(&path, &encrypted)?;
            for meta in pending_blob_marks.drain(..) {
                self.db.mark_blob_uploaded_remote(&meta)?;
            }
            self.db.mark_ops_pushed(max_seq, batch_seq)?;

            report.batches_pushed = report.batches_pushed.saturating_add(1);
            report.ops_pushed = report
                .ops_pushed
                .saturating_add(u64::try_from(ops_len).unwrap_or(0));
        }

        Ok(report)
    }

    /// Pulls and applies all unseen encrypted peer op batches from `self.backend`, enforcing
    /// **Shield #1 (Auto-Snapshot)**, **Shield #2 (Mass-Deletion Fail-Safe)**, and
    /// **Shield #3 (Clock-Skew Guard + Defensive Validation)**.
    ///
    /// Tracks applied `(node_id, batch_seq)` pairs explicitly so out-of-order deliveries on
    /// Syncthing/cloud folders NEVER permanently skip an earlier missing batch!
    ///
    /// # Errors
    /// Returns [`SyncError`] on shield trigger, database ID mismatch, or storage failure.
    #[allow(clippy::too_many_lines)]
    pub fn pull(&self, approval: SyncApproval) -> Result<SyncReport, SyncError> {
        let mut report = SyncReport::default();
        let db_id = self.db.manifest().db_id;
        let local_node = self.db.local_node_id()?;

        let all_paths = self.backend.list("ops/")?;
        let mut per_peer: BTreeMap<NodeId, Vec<(u64, String)>> = BTreeMap::new();
        let mut peer_applied_cache: BTreeMap<NodeId, (u64, HashSet<u64>)> = BTreeMap::new();

        for path in all_paths {
            let Some((peer_node, seq)) = parse_op_batch_path(&path) else {
                continue;
            };
            if peer_node == local_node {
                continue;
            }
            let (watermark, applied) = match peer_applied_cache.entry(peer_node.clone()) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(v) => {
                    let wm = self.db.peer_watermark(&peer_node)?;
                    let app = self.db.applied_batch_seqs(&peer_node)?;
                    v.insert((wm, app))
                }
            };
            if seq > *watermark && !applied.contains(&seq) {
                per_peer.entry(peer_node).or_default().push((seq, path));
            }
        }

        // Download & authenticate all unseen peer batches BEFORE touching SQLite.
        let mut verified_batches: Vec<(NodeId, u64, OpBatchPayload)> = Vec::new();
        let mut all_incoming_ops: Vec<SyncOp> = Vec::new();
        let mut all_blob_refs: Vec<BlobManifestRef> = Vec::new();

        for (peer_node, mut items) in per_peer {
            items.sort_by_key(|(seq, _)| *seq);
            let peer_lan_wm = self.db.peer_lan_watermark(&peer_node)?;
            let peer_ooo_ranges = self.db.applied_batch_op_seq_ranges(&peer_node)?;
            for (seq, path) in items {
                let Some(raw) = self
                    .backend
                    .get_bounded(&path, self.policy.max_object_bytes)?
                else {
                    // Transiently absent batch: stop this peer's stream so later batches don't
                    // leapfrog a gap.
                    break;
                };
                let Ok(plaintext) =
                    decrypt_envelope(db_id, &self.key, EnvelopeKind::OpBatch, &path, &raw)
                else {
                    // Half-written or tampered chunk: never apply, never advance this peer's watermark!
                    report.corrupted_remote_objects.push(path);
                    break;
                };
                let Ok(payload) = serde_json::from_slice::<OpBatchPayload>(&plaintext) else {
                    report.corrupted_remote_objects.push(path);
                    break;
                };
                if payload.format_version != WIRE_PAYLOAD_VERSION {
                    return Err(SyncError::EnvelopeInvalid(format!(
                        "unsupported OpBatch format_version {}",
                        payload.format_version
                    )));
                }
                if payload.db_id != db_id {
                    return Err(SyncError::DatabaseIdMismatch {
                        expected: db_id,
                        found: payload.db_id,
                    });
                }
                if payload.node_id != peer_node || payload.batch_seq != seq {
                    report.corrupted_remote_objects.push(path);
                    break;
                }
                // Check batch header timestamp against Clock-Skew Guard as well.
                check_batch_timestamp_skew(
                    &peer_node,
                    payload.created_at_ms,
                    &self.policy,
                    approval,
                )?;
                all_blob_refs.extend(payload.blobs.iter().cloned());
                // Skip replaying individual ops already absorbed via LAN or a compacted checkpoint
                // (`0 < op_seq <= peer_lan_wm`) — including straddling batches that bundle older
                // LAN-synced ops with newer unpushed ops — falling back to batch-level `max_op_seq`
                // for legacy batches without per-op `op_seqs`.
                if payload.op_seqs.len() == payload.ops.len() {
                    for (op, &op_seq) in payload.ops.iter().zip(payload.op_seqs.iter()) {
                        let already_absorbed = u64::try_from(op_seq)
                            .is_ok_and(|s| s > 0 && s <= peer_lan_wm)
                            || (op_seq > 0
                                && peer_ooo_ranges
                                    .iter()
                                    .any(|&(lo, hi)| op_seq >= lo && op_seq <= hi));
                        if !already_absorbed {
                            all_incoming_ops.push(op.clone());
                        }
                    }
                } else {
                    let already_absorbed_via_lan =
                        u64::try_from(payload.max_op_seq).is_ok_and(|m| m > 0 && m <= peer_lan_wm);
                    if !already_absorbed_via_lan {
                        all_incoming_ops.extend(payload.ops.iter().cloned());
                    }
                }
                verified_batches.push((peer_node.clone(), seq, payload));
            }
        }

        if verified_batches.is_empty() {
            // Even when no new op batches arrived, retry any previously delayed Eager blobs!
            if self.policy.blob_mode == BlobSyncMode::Eager {
                self.retry_missing_eager_blobs(&mut report)?;
            }
            return Ok(report);
        }

        // Shield #3: Clock-Skew Guard + Shield #2: Mass-Deletion Fail-Safe.
        let total_eff_deletions =
            check_incoming_shields(self.db, &all_incoming_ops, &self.policy, approval, false)?;

        // Shield #1: Independent pre-merge Online Backup snapshot when merge is non-trivial,
        // includes schema mutations, has approved mass deletions, or effective deletions >= threshold.
        let pending_count = self.db.pending_sync_ops_count()?;
        let has_schema_op = all_incoming_ops
            .iter()
            .any(|o| o.kind == SyncOpKind::SchemaOp);
        let snap_thresh_u64 = u64::try_from(self.policy.snapshot_op_threshold).unwrap_or(u64::MAX);
        if approval.allow_mass_deletion
            || has_schema_op
            || all_incoming_ops.len().saturating_add(pending_count)
                >= self.policy.snapshot_op_threshold
            || total_eff_deletions >= snap_thresh_u64
        {
            let snap_path = self.db.create_sync_snapshot("pull")?;
            report.snapshot_created = Some(snap_path);
        }

        // Register (and eagerly download if configured) remote blob manifests BEFORE applying ops
        // so `Attachment` columns with non-null `default_value` blobs validate cleanly on pull!
        self.process_remote_blob_refs(&all_blob_refs, &mut report)?;

        // Apply all verified ops deterministically & atomically through `skra-storage`.
        let apply_res = self.db.apply_remote_ops(&all_incoming_ops)?;
        report.batches_pulled = u64::try_from(verified_batches.len()).unwrap_or(0);
        report.ops_applied = apply_res.applied_ops;
        report.ops_skipped_duplicate = apply_res.skipped_duplicates;
        report.ops_deferred = apply_res.deferred_ops;
        report.conflicts_recorded = apply_res.conflicts_recorded;
        report.quarantined_cells = apply_res.quarantined_cells;

        // Record every verified `(peer_node, seq)` in `_skra_sync_applied_batches`, and ONLY
        // advance the contiguous `last_batch_seq` prefix watermark when no earlier gap exists!
        let mut peer_max_hlc: BTreeMap<NodeId, HlcTimestamp> = BTreeMap::new();
        for (peer_node, seq, payload) in &verified_batches {
            let min_op = payload.op_seqs.first().copied().unwrap_or(0);
            self.db.mark_batch_applied_with_op_range(
                peer_node,
                *seq,
                min_op,
                payload.max_op_seq,
            )?;
            if let Some((_, applied_set)) = peer_applied_cache.get_mut(peer_node) {
                applied_set.insert(*seq);
            }
            if let Some(mh) = payload.ops.iter().map(|o| &o.hlc).max() {
                peer_max_hlc
                    .entry(peer_node.clone())
                    .and_modify(|cur| {
                        if mh > cur {
                            *cur = mh.clone();
                        }
                    })
                    .or_insert_with(|| mh.clone());
            }
        }
        for (peer_node, (prev_wm, applied_set)) in &peer_applied_cache {
            let mut next_wm = *prev_wm;
            while let Some(cand) = next_wm.checked_add(1) {
                if applied_set.contains(&cand) {
                    next_wm = cand;
                } else {
                    break;
                }
            }
            if next_wm > *prev_wm || peer_max_hlc.contains_key(peer_node) {
                self.db
                    .update_peer_watermark(peer_node, next_wm, peer_max_hlc.get(peer_node))?;
            }
            // Once the contiguous BYO batch prefix covers `next_wm`, monotonically advance
            // `last_lan_op_seq` to the highest `max_op_seq` within `1..=next_wm` (never
            // leapfrogging gaps!) so BYO-pulled peers match checkpoint/LAN op_seq watermarks.
            if next_wm > *prev_wm {
                let contiguous_op_seq = self
                    .db
                    .record_contiguous_batch_max_op_seq(peer_node, next_wm)?;
                if let Ok(seq_u64) = u64::try_from(contiguous_op_seq)
                    && seq_u64 > 0
                {
                    self.db
                        .update_peer_lan_watermark(peer_node, seq_u64, None)?;
                }
            }
        }

        // Retry any previously delayed Eager blobs!
        if self.policy.blob_mode == BlobSyncMode::Eager {
            self.retry_missing_eager_blobs(&mut report)?;
        }

        Ok(report)
    }

    /// Downloads, decrypts, verifies BLAKE3 integrity, and stores a specific remote blob on demand
    /// (used when `BlobSyncMode::Lazy` is active on mobile devices).
    ///
    /// # Errors
    /// Returns [`SyncError`] if the blob is missing remotely, fails AEAD auth, or hash mismatches.
    pub fn fetch_blob_on_demand(&self, hash: BlobHash) -> Result<(BlobMeta, Vec<u8>), SyncError> {
        if let Ok(found) = self.db.get_blob(hash) {
            return Ok(found);
        }
        let db_id = self.db.manifest().db_id;
        let path = sync_blob_path(hash);
        let raw = self
            .backend
            .get_bounded(&path, self.policy.max_object_bytes)?
            .ok_or_else(|| SyncError::Backend(format!("remote blob not found: {path}")))?;
        let (header, bytes) = decode_encrypted_blob(db_id, &self.key, hash, &raw)?;
        let meta = self.db.put_blob(
            &header.mime_type,
            header.original_name.as_deref(),
            &bytes,
            None,
        )?;
        self.db.mark_blob_uploaded_remote(&meta)?;
        Ok((meta, bytes))
    }

    /// Publishes an encrypted compacted checkpoint snapshot (`checkpoints/<id>.enc`) containing
    /// current live & archived catalog/table/record/tombstone/link state + peer watermarks.
    ///
    /// # Errors
    /// Returns [`SyncError`] on storage export, encryption, or backend failure.
    pub fn create_checkpoint(&self) -> Result<String, SyncError> {
        let db_id = self.db.manifest().db_id;
        let local_node = self.db.local_node_id()?;
        let ops = self.db.export_checkpoint_ops()?;

        // Ensure all local blobs are uploaded so checkpoint consumers can fetch them.
        let local_blobs = self.db.list_local_blobs()?;
        let remote_blob_paths: HashSet<String> = if local_blobs.is_empty() {
            HashSet::new()
        } else {
            self.backend.list("blobs/")?.into_iter().collect()
        };
        let mut blob_refs = Vec::with_capacity(local_blobs.len());
        let mut seen_blob_hashes = HashSet::with_capacity(local_blobs.len());
        for meta in &local_blobs {
            let bpath = sync_blob_path(meta.hash);
            if !remote_blob_paths.contains(&bpath) {
                let (_, bytes) = self.db.get_blob(meta.hash)?;
                let enc = encode_encrypted_blob(db_id, &self.key, meta, &bytes)?;
                self.backend.put_atomic(&bpath, &enc)?;
            }
            self.db.mark_blob_uploaded_remote(meta)?;
            if seen_blob_hashes.insert(meta.hash) {
                blob_refs.push(BlobManifestRef {
                    hash: meta.hash,
                    mime_type: meta.mime_type.clone(),
                    original_name: meta.original_name.clone(),
                    size_bytes: meta.size_bytes,
                });
            }
        }
        // Preserve lazy remote blob refs so a Lazy-mode replica never drops remote attachments!
        for lazy in self.db.list_lazy_remote_blobs()? {
            if seen_blob_hashes.insert(lazy.hash) {
                blob_refs.push(BlobManifestRef {
                    hash: lazy.hash,
                    mime_type: lazy.mime_type,
                    original_name: lazy.original_name,
                    size_bytes: lazy.size_bytes,
                });
            }
        }

        let mut peer_watermarks = self.db.list_peer_watermarks()?;
        let local_pushed_max = self.db.next_local_batch_seq()?.saturating_sub(1);
        if local_pushed_max > 0 {
            peer_watermarks.insert(local_node.as_str().to_owned(), local_pushed_max);
        }
        let schema_hlcs = self.db.list_schema_hlcs()?;
        let purged_entities = self.db.list_purged_entities()?;
        let cell_issues = self.db.list_cell_issues_for_checkpoint()?;
        let lan_peer_watermarks = self.db.list_lan_peer_watermarks()?;
        let peer_batch_max_op_seqs = self.db.list_peer_batch_max_op_seqs()?;
        let applied_batches = self.db.list_out_of_order_applied_batches()?;

        let now_u64 = now_ms_u64();
        let ckpt_id = format!("ckpt-{now_u64:016}-{}", Uuid::now_v7().simple());
        let path = checkpoint_path(&ckpt_id)?;
        let payload = CheckpointPayload {
            format_version: WIRE_PAYLOAD_VERSION,
            db_id,
            checkpoint_id: ckpt_id.clone(),
            created_at_ms: i64::try_from(now_u64).unwrap_or(i64::MAX),
            creator_node_id: local_node,
            peer_watermarks,
            peer_batch_max_op_seqs,
            applied_batches,
            ops,
            blobs: blob_refs,
            schema_hlcs,
            purged_entities,
            cell_issues,
            lan_peer_watermarks,
        };
        let plaintext = serde_json::to_vec(&payload)?;
        let encrypted = encrypt_envelope(
            db_id,
            &self.key,
            EnvelopeKind::Checkpoint,
            &path,
            &plaintext,
        )?;
        self.backend.put_atomic(&path, &encrypted)?;
        Ok(ckpt_id)
    }

    /// Restores/merges the latest encrypted checkpoint from `self.backend` through the exact same
    /// defensive CRDT applicator and sync shields.
    ///
    /// # Errors
    /// Returns [`SyncError`] if no checkpoint exists, decryption fails, or a shield triggers.
    #[allow(clippy::too_many_lines)]
    pub fn restore_latest_checkpoint(
        &self,
        approval: SyncApproval,
    ) -> Result<SyncReport, SyncError> {
        let mut ckpts = self.backend.list("checkpoints/")?;
        ckpts.sort();
        let Some(latest_path) = ckpts.pop() else {
            return Err(SyncError::Backend("no remote checkpoints found".to_owned()));
        };
        let raw = self
            .backend
            .get_bounded(&latest_path, self.policy.max_object_bytes)?
            .ok_or_else(|| SyncError::Backend(format!("checkpoint disappeared: {latest_path}")))?;

        let db_id = self.db.manifest().db_id;
        let plaintext = decrypt_envelope(
            db_id,
            &self.key,
            EnvelopeKind::Checkpoint,
            &latest_path,
            &raw,
        )?;
        let payload: CheckpointPayload = serde_json::from_slice(&plaintext)?;
        if payload.format_version != WIRE_PAYLOAD_VERSION {
            return Err(SyncError::EnvelopeInvalid(format!(
                "unsupported Checkpoint format_version {}",
                payload.format_version
            )));
        }
        if payload.db_id != db_id {
            return Err(SyncError::DatabaseIdMismatch {
                expected: db_id,
                found: payload.db_id,
            });
        }

        let is_fresh_empty = self.db.is_fresh_empty_database()?;
        // Include synthetic PurgeTable ops for checkpoint `purged_entities` strictly during
        // Shield #2 pre-flight checking so remote table purges can never bypass MassDeletion!
        let mut shield_ops = payload.ops.clone();
        if !is_fresh_empty {
            for pe in &payload.purged_entities {
                if pe.entity_kind == "table" {
                    let tid = TableId::from_bytes(pe.entity_id);
                    shield_ops.push(SyncOp {
                        op_id: OpId::new_v7(),
                        hlc: HlcTimestamp {
                            physical_ms: u64::try_from(pe.purged_at).unwrap_or(0),
                            counter: 0,
                            node_id: payload.creator_node_id.clone(),
                        },
                        kind: SyncOpKind::SchemaOp,
                        target_table: Some(tid),
                        target_record: None,
                        target_column: None,
                        payload_json: serde_json::to_string(&SchemaOp::PurgeTable {
                            table_id: tid,
                            confirm_irreversible: true,
                        })?,
                    });
                }
            }
        }
        let _ =
            check_incoming_shields(self.db, &shield_ops, &self.policy, approval, is_fresh_empty)?;

        if !is_fresh_empty
            && let Some(stale) = self.db.find_stale_checkpoint_peer(
                &payload.peer_watermarks,
                &payload.applied_batches,
                &payload.lan_peer_watermarks,
            )?
        {
            return Err(SyncError::StaleCheckpoint {
                peer_node_id: stale.peer_node_id,
                local_watermark: stale.local_watermark,
                checkpoint_watermark: stale.checkpoint_watermark,
            });
        }

        let mut report = SyncReport::default();
        if !is_fresh_empty {
            report.snapshot_created = Some(self.db.create_sync_snapshot("checkpoint")?);
        }

        // Register (and eagerly download if configured) blob manifests BEFORE applying schema ops
        // so `Attachment` columns with non-null `default_value` blobs validate cleanly on restore!
        self.process_remote_blob_refs(&payload.blobs, &mut report)?;

        let apply_res = if is_fresh_empty {
            if !payload.purged_entities.is_empty() {
                self.db.restore_purged_entities(&payload.purged_entities)?;
            }
            let res = self.db.apply_remote_ops(&payload.ops)?;
            self.db.restore_schema_hlcs(&payload.schema_hlcs)?;
            if !payload.cell_issues.is_empty() {
                self.db.restore_cell_issues(&payload.cell_issues)?;
            }
            let local_node = self.db.local_node_id()?;
            let filtered_wm: BTreeMap<String, u64> = payload
                .peer_watermarks
                .into_iter()
                .filter(|(n, _)| n != local_node.as_str())
                .collect();
            if !filtered_wm.is_empty() {
                self.db.restore_peer_watermarks(&filtered_wm)?;
            }
            if !payload.peer_batch_max_op_seqs.is_empty() {
                self.db
                    .restore_peer_batch_max_op_seqs(&payload.peer_batch_max_op_seqs)?;
            }
            let filtered_lan_wm: BTreeMap<String, i64> = payload
                .lan_peer_watermarks
                .into_iter()
                .filter(|(n, _)| n != local_node.as_str())
                .collect();
            if !filtered_lan_wm.is_empty() {
                self.db.restore_lan_peer_watermarks(&filtered_lan_wm)?;
            }
            if !payload.applied_batches.is_empty() {
                self.db.restore_applied_batches(&payload.applied_batches)?;
                self.db.collapse_contiguous_applied_batches()?;
            }
            res
        } else {
            let input = CheckpointRebootstrapInput {
                ops: &payload.ops,
                schema_hlcs: &payload.schema_hlcs,
                purged_entities: &payload.purged_entities,
                cell_issues: &payload.cell_issues,
                peer_watermarks: &payload.peer_watermarks,
                peer_batch_max_op_seqs: &payload.peer_batch_max_op_seqs,
                applied_batches: &payload.applied_batches,
                lan_peer_watermarks: &payload.lan_peer_watermarks,
            };
            self.db.rebootstrap_from_checkpoint(&input)?
        };

        report.ops_applied = apply_res.applied_ops;
        report.ops_skipped_duplicate = apply_res.skipped_duplicates;
        report.ops_deferred = apply_res.deferred_ops;
        report.conflicts_recorded = apply_res.conflicts_recorded;
        report.quarantined_cells = apply_res.quarantined_cells;

        Ok(report)
    }

    fn process_remote_blob_refs(
        &self,
        refs: &[BlobManifestRef],
        report: &mut SyncReport,
    ) -> Result<(), SyncError> {
        let mut seen = HashSet::new();
        for bref in refs {
            if !seen.insert(bref.hash) {
                continue;
            }
            self.db.record_remote_blob_manifest(
                bref.hash,
                &bref.mime_type,
                bref.original_name.as_deref(),
                bref.size_bytes,
            )?;
            if self.db.has_local_blob(bref.hash)? {
                continue;
            }
            match self.policy.blob_mode {
                BlobSyncMode::Eager => {
                    self.try_download_eager_blob(bref.hash, report)?;
                }
                BlobSyncMode::Lazy => {
                    report.blobs_indexed_lazy = report.blobs_indexed_lazy.saturating_add(1);
                }
            }
        }
        Ok(())
    }

    fn retry_missing_eager_blobs(&self, report: &mut SyncReport) -> Result<(), SyncError> {
        let missing = self.db.list_lazy_remote_blobs()?;
        for entry in missing {
            if self.db.has_local_blob(entry.hash)? {
                continue;
            }
            self.try_download_eager_blob(entry.hash, report)?;
        }
        Ok(())
    }

    fn try_download_eager_blob(
        &self,
        hash: BlobHash,
        report: &mut SyncReport,
    ) -> Result<(), SyncError> {
        let bpath = sync_blob_path(hash);
        match self
            .backend
            .get_bounded(&bpath, self.policy.max_object_bytes)
        {
            Ok(Some(raw)) => {
                match decode_encrypted_blob(self.db.manifest().db_id, &self.key, hash, &raw) {
                    Ok((hdr, bytes)) => {
                        let meta = self.db.put_blob(
                            &hdr.mime_type,
                            hdr.original_name.as_deref(),
                            &bytes,
                            None,
                        )?;
                        self.db.mark_blob_uploaded_remote(&meta)?;
                        report.blobs_downloaded = report.blobs_downloaded.saturating_add(1);
                    }
                    Err(e @ SyncError::DatabaseIdMismatch { .. }) => return Err(e),
                    Err(_) => {
                        if !report.corrupted_remote_objects.contains(&bpath) {
                            report.corrupted_remote_objects.push(bpath);
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(SyncError::ObjectTooLarge { .. }) => {
                if !report.corrupted_remote_objects.contains(&bpath) {
                    report.corrupted_remote_objects.push(bpath);
                }
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }
}

fn check_batch_timestamp_skew(
    peer_node: &NodeId,
    created_at_ms: i64,
    policy: &SyncPolicy,
    approval: SyncApproval,
) -> Result<(), SyncError> {
    if approval.allow_clock_skew || policy.max_clock_skew_ms == 0 || created_at_ms <= 0 {
        return Ok(());
    }
    let now_u64 = now_ms_u64();
    let phys = u64::try_from(created_at_ms).unwrap_or(0);
    if phys.saturating_sub(now_u64) > policy.max_clock_skew_ms {
        return Err(SyncError::ShieldTriggered(SyncShieldAlert::ClockSkew {
            peer_node_id: peer_node.clone(),
            drift_ms: phys.saturating_sub(now_u64),
            max_drift_ms: policy.max_clock_skew_ms,
        }));
    }
    if phys > 0 && phys < MIN_PLAUSIBLE_EPOCH_MS {
        return Err(SyncError::ShieldTriggered(SyncShieldAlert::ClockSkew {
            peer_node_id: peer_node.clone(),
            drift_ms: now_u64.saturating_sub(phys),
            max_drift_ms: policy.max_clock_skew_ms,
        }));
    }
    Ok(())
}

/// Evaluates Shield #2 (Mass-Deletion Fail-Safe) and Shield #3 (Clock-Skew Guard) on any
/// incoming batch of remote [`SyncOp`]s (shared between BYO-Storage pull and LAN-P2P sync).
///
/// Returns the total effective deletion count across all tables (used by Shield #1).
pub(crate) fn check_incoming_shields(
    db: &Database,
    ops: &[SyncOp],
    policy: &SyncPolicy,
    approval: SyncApproval,
    skip_mass_delete: bool,
) -> Result<u64, SyncError> {
    let now_u64 = now_ms_u64();

    // Shield #3a: Async Clock-Skew Guard — catches forward drift > `max_clock_skew_ms` AND
    // catastrophic past-clock corruption (< 2020-01-01 UTC), while allowing legitimate offline
    // edits and checkpoints older than 10 minutes!
    if !approval.allow_clock_skew && policy.max_clock_skew_ms > 0 {
        for op in ops {
            let phys = op.hlc.physical_ms;
            if phys == 0 {
                continue;
            }
            if phys.saturating_sub(now_u64) > policy.max_clock_skew_ms {
                return Err(SyncError::ShieldTriggered(SyncShieldAlert::ClockSkew {
                    peer_node_id: op.hlc.node_id.clone(),
                    drift_ms: phys.saturating_sub(now_u64),
                    max_drift_ms: policy.max_clock_skew_ms,
                }));
            }
            if phys < MIN_PLAUSIBLE_EPOCH_MS {
                return Err(SyncError::ShieldTriggered(SyncShieldAlert::ClockSkew {
                    peer_node_id: op.hlc.node_id.clone(),
                    drift_ms: now_u64.saturating_sub(phys),
                    max_drift_ms: policy.max_clock_skew_ms,
                }));
            }
        }
    }

    // Shield #2: Mass-Deletion Fail-Safe (Joplin lesson) — counts effective newly-deleted active
    // local rows (including ArchiveTable/PurgeTable & transitive Cascade children!).
    let mut total_deletions = 0u64;
    if !approval.allow_mass_deletion && !skip_mass_delete {
        let effective_deletions = db.estimate_effective_deletions(ops)?;
        if !effective_deletions.is_empty() {
            let active_counts = db.table_active_counts()?;
            for (tid, del_cnt) in effective_deletions {
                total_deletions = total_deletions.saturating_add(del_cnt);
                let active_cnt = active_counts.get(&tid).copied().unwrap_or(0);
                let exceeds_hard =
                    policy.mass_delete_hard_count > 0 && del_cnt >= policy.mass_delete_hard_count;
                let exceeds_ratio = active_cnt >= policy.mass_delete_min_count
                    && del_cnt >= policy.mass_delete_min_count
                    && del_cnt.saturating_mul(100)
                        > active_cnt.saturating_mul(policy.mass_delete_ratio_percent);
                // Also catch 100% full wipes of small tables (>= 3 active rows)!
                let small_table_full_wipe = active_cnt >= 3 && del_cnt >= active_cnt;
                if exceeds_hard || exceeds_ratio || small_table_full_wipe {
                    return Err(SyncError::ShieldTriggered(SyncShieldAlert::MassDeletion {
                        table_id: tid,
                        delete_count: del_cnt,
                        active_count: active_cnt,
                    }));
                }
            }
        }
    }

    Ok(total_deletions)
}

fn encode_encrypted_blob(
    db_id: DatabaseId,
    key: &SyncKey,
    meta: &BlobMeta,
    raw_bytes: &[u8],
) -> Result<Vec<u8>, SyncError> {
    let header = BlobEnvelopeHeader {
        format_version: WIRE_PAYLOAD_VERSION,
        db_id,
        hash: meta.hash,
        mime_type: meta.mime_type.clone(),
        original_name: meta.original_name.clone(),
    };
    let hdr_bytes = serde_json::to_vec(&header)?;
    let hdr_len = u32::try_from(hdr_bytes.len())
        .map_err(|_| SyncError::EnvelopeInvalid("blob header too large".to_owned()))?;
    let mut plaintext = Vec::with_capacity(4 + hdr_bytes.len() + raw_bytes.len());
    plaintext.extend_from_slice(&hdr_len.to_be_bytes());
    plaintext.extend_from_slice(&hdr_bytes);
    plaintext.extend_from_slice(raw_bytes);

    let path = sync_blob_path(meta.hash);
    encrypt_envelope(db_id, key, EnvelopeKind::Blob, &path, &plaintext)
}

fn decode_encrypted_blob(
    db_id: DatabaseId,
    key: &SyncKey,
    expected_hash: BlobHash,
    envelope: &[u8],
) -> Result<(BlobEnvelopeHeader, Vec<u8>), SyncError> {
    let path = sync_blob_path(expected_hash);
    let plaintext = decrypt_envelope(db_id, key, EnvelopeKind::Blob, &path, envelope)?;
    if plaintext.len() < 4 {
        return Err(SyncError::EnvelopeInvalid(
            "truncated blob header length".to_owned(),
        ));
    }
    let hdr_len = usize::try_from(u32::from_be_bytes([
        plaintext[0],
        plaintext[1],
        plaintext[2],
        plaintext[3],
    ]))
    .unwrap_or(usize::MAX);
    if plaintext.len() < 4usize.saturating_add(hdr_len) {
        return Err(SyncError::EnvelopeInvalid(
            "truncated blob header".to_owned(),
        ));
    }
    let header: BlobEnvelopeHeader = serde_json::from_slice(&plaintext[4..4 + hdr_len])?;
    if header.format_version != WIRE_PAYLOAD_VERSION {
        return Err(SyncError::EnvelopeInvalid(format!(
            "unsupported BlobEnvelopeHeader format_version {}",
            header.format_version
        )));
    }
    if header.db_id != db_id {
        return Err(SyncError::DatabaseIdMismatch {
            expected: db_id,
            found: header.db_id,
        });
    }
    if header.hash != expected_hash {
        return Err(SyncError::BlobHashMismatch);
    }
    let raw_bytes = plaintext[4 + hdr_len..].to_vec();
    let computed = BlobHash::from_bytes(*blake3::hash(&raw_bytes).as_bytes());
    if computed != expected_hash {
        return Err(SyncError::BlobHashMismatch);
    }
    Ok((header, raw_bytes))
}

pub(crate) fn now_ms_u64() -> u64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(dur.as_millis()).unwrap_or(u64::MAX)
}

fn now_ms_i64() -> i64 {
    i64::try_from(now_ms_u64()).unwrap_or(i64::MAX)
}
