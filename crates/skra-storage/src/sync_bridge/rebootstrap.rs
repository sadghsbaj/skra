//! Purged-entity checkpoint transfer, cell-issue preservation, and atomic non-empty
//! checkpoint re-bootstrap.
//!
//! When restoring a compacted checkpoint onto an already-populated database, replaying a
//! synthetic snapshot directly onto a divergent local schema cannot faithfully represent
//! arbitrary historical schema diffs (`ChangeColumnType`, `RestoreTable`/`RestoreColumn`,
//! base-column `AddColumn`, `Purge*`, entity name reuse, etc.).
//!
//! Instead, [`rebootstrap_database_from_checkpoint`] builds the exact checkpoint state inside a
//! clean temporary SQLite bundle, preserves purged-entity tombstones, remote-peer carry-over
//! state (newer BYO peer batches and LAN-P2P data), `_skra_cell_issues` quarantine entries,
//! replays ONLY this replica's own uncheckpointed `_skra_oplog` delta operations via normal
//! CRDT LWW merging, preserves local identity (`local_node_id`), monotonic HLC / `op_seq` /
//! strictly-bumped `schema_version` / `_skra_sync_peers` (BYO + LAN) / `_skra_sync_applied_batches`
//! / blob manifests / conflict history, and atomically replaces the live database via SQLite's
//! Online Backup API.

#[path = "rebootstrap_carryover.rs"]
mod carryover;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use skra_model::{ColumnId, HlcTimestamp, NodeId, OpId, RecordId, SyncOp, SyncOpKind, TableId};

pub use carryover::{AppliedBatchRange, CellIssueEntry, StaleCheckpointPeer};
pub(super) use carryover::{
    applied_batch_op_seq_ranges_on_conn, collapse_contiguous_applied_batches_on_conn,
    find_stale_checkpoint_peer_on_conn, list_cell_issues_on_conn,
    list_out_of_order_applied_batches_on_conn, list_peer_batch_max_op_seqs_on_conn,
    mark_batch_applied_with_op_range_on_conn, record_contiguous_batch_max_op_seq_on_conn,
    restore_applied_batches_on_conn, restore_cell_issues_on_conn,
    restore_lan_peer_watermarks_on_conn, restore_peer_batch_max_op_seqs_on_conn,
};

use super::schema_v4::{ensure_sync_v4_extensions, has_sync_v4_tables};
use super::{RemoteApplyOutcome, SchemaHlcWatermark};
use crate::Database;
use crate::bundle::{CreateConfig, StoragePolicy};
use crate::catalog;
use crate::error::StorageError;
use carryover::{
    load_saved_applied_batches, load_saved_peers, merge_saved_peers, restore_saved_applied_batches,
};

/// One row from `_skra_sync_purged_entities` exported into checkpoints so irreversible
/// `PurgeTable` / `PurgeColumn` tombstones survive compaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgedEntityEntry {
    /// `"table"`, `"column"`, or `"script"`.
    pub entity_kind: String,
    /// 16-byte entity UUID.
    pub entity_id: [u8; 16],
    /// Millisecond UTC timestamp when purged.
    pub purged_at: i64,
}

/// Bundled checkpoint payload components passed to [`Database::rebootstrap_from_checkpoint`].
pub struct CheckpointRebootstrapInput<'a> {
    /// Compacted checkpoint operations.
    pub ops: &'a [SyncOp],
    /// Exact `_skra_schema_hlc` watermarks from the checkpoint creator.
    pub schema_hlcs: &'a [SchemaHlcWatermark],
    /// Irreversible `_skra_sync_purged_entities` tombstones from the checkpoint creator.
    pub purged_entities: &'a [PurgedEntityEntry],
    /// Quarantined raw values and soft constraint warnings (`_skra_cell_issues`).
    pub cell_issues: &'a [CellIssueEntry],
    /// BYO-Storage peer batch watermarks (`node_id -> last_batch_seq`).
    pub peer_watermarks: &'a BTreeMap<String, u64>,
    /// Known `max_op_seq` upper bounds for contiguous BYO batches (`node_id -> last_batch_max_op_seq`).
    pub peer_batch_max_op_seqs: &'a BTreeMap<String, i64>,
    /// Out-of-order applied BYO batches (`node_id -> sorted (batch_seq, min_op_seq, max_op_seq)`).
    pub applied_batches: &'a BTreeMap<String, Vec<(u64, i64, i64)>>,
    /// LAN-P2P peer op-seq watermarks (`node_id -> last_lan_op_seq`).
    pub lan_peer_watermarks: &'a BTreeMap<String, i64>,
}

/// Exports all rows from `_skra_sync_purged_entities`.
pub(super) fn list_purged_entities_on_conn(
    conn: &Connection,
) -> Result<Vec<PurgedEntityEntry>, StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(Vec::new());
    }
    ensure_sync_v4_extensions(conn)?;
    let mut stmt = conn.prepare(
        "SELECT entity_kind, entity_id, purged_at
         FROM _skra_sync_purged_entities
         ORDER BY entity_kind ASC, entity_id ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let kind: String = r.get(0)?;
        let id_b: Vec<u8> = r.get(1)?;
        let purged_at: i64 = r.get(2)?;
        if let Ok(entity_id) = <[u8; 16]>::try_from(id_b.as_slice()) {
            out.push(PurgedEntityEntry {
                entity_kind: kind,
                entity_id,
                purged_at,
            });
        }
    }
    Ok(out)
}

/// Restores `_skra_sync_purged_entities` rows from a checkpoint (`INSERT OR IGNORE`).
pub(super) fn restore_purged_entities_on_conn(
    conn: &Connection,
    entries: &[PurgedEntityEntry],
) -> Result<(), StorageError> {
    if entries.is_empty() || !has_sync_v4_tables(conn)? {
        return Ok(());
    }
    ensure_sync_v4_extensions(conn)?;
    for e in entries {
        if !matches!(e.entity_kind.as_str(), "table" | "column" | "script") {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO _skra_sync_purged_entities(entity_kind, entity_id, purged_at)
             VALUES (?1, ?2, ?3)",
            params![e.entity_kind, e.entity_id.as_slice(), e.purged_at],
        )?;
    }
    Ok(())
}

/// Lists all persisted LAN-P2P peer op-seq watermarks (`node_id -> last_lan_op_seq`) plus
/// this replica's own `MAX(op_seq)` for embedding inside compacted checkpoints.
pub(super) fn list_lan_peer_watermarks_on_conn(
    conn: &Connection,
) -> Result<BTreeMap<String, i64>, StorageError> {
    let mut out = BTreeMap::new();
    if !has_sync_v4_tables(conn)? {
        return Ok(out);
    }
    let mut stmt = conn.prepare(
        "SELECT node_id, last_lan_op_seq FROM _skra_sync_peers WHERE last_lan_op_seq > 0",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let n: String = r.get(0)?;
        let s: i64 = r.get(1)?;
        if s > 0 {
            out.insert(n, s);
        }
    }
    let local_node = catalog::get_meta(conn, "local_node_id")?;
    let local_max: Option<i64> =
        conn.query_row("SELECT MAX(op_seq) FROM _skra_oplog", [], |r| r.get(0))?;
    if let Some(seq) = local_max
        && seq > 0
    {
        out.insert(local_node, seq);
    }
    Ok(out)
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct SavedOplogRow {
    op_seq: i64,
    op_id: Vec<u8>,
    hlc_phys_ms: i64,
    hlc_counter: i64,
    hlc_node_id: String,
    op_kind: String,
    target_table: Option<Vec<u8>>,
    target_record: Option<Vec<u8>>,
    target_column: Option<Vec<u8>>,
    payload_json: String,
    synced_batch: Option<i64>,
}

struct SavedBlobRow {
    blake3_hash: Vec<u8>,
    mime_type: String,
    original_name: Option<String>,
    size_bytes: i64,
    storage_tier: String,
    inline_data: Option<Vec<u8>>,
    thumbnail_blob: Option<Vec<u8>>,
    created_at: i64,
}

struct SavedSyncBlobRow {
    blake3_hash: Vec<u8>,
    remote_present: i64,
    local_present: i64,
    mime_type: String,
    original_name: Option<String>,
    size_bytes: i64,
    updated_at: i64,
}

struct SavedConflictRow {
    conflict_id: Vec<u8>,
    table_id: Vec<u8>,
    record_id: Vec<u8>,
    column_id: Option<Vec<u8>>,
    conflict_kind: String,
    winner_op_id: Vec<u8>,
    loser_op_id: Vec<u8>,
    loser_value_json: String,
    loser_hlc_json: String,
    resolved_at: Option<i64>,
    created_at: i64,
}

/// Atomically rebuilds a non-empty [`Database`] from a compacted checkpoint while preserving
/// local identity, monotonic HLC / `op_seq` / strictly-bumped `schema_version` / `synced_batch`
/// / `_skra_sync_peers` (BYO + LAN) / `_skra_sync_applied_batches` / `_skra_sync_purged_entities`
/// / `_skra_cell_issues` / blob manifests, non-checkpoint remote-peer carry-over data, and
/// CRDT-merged uncheckpointed local `_skra_oplog` operations.
#[allow(clippy::too_many_lines)]
pub(super) fn rebootstrap_database_from_checkpoint(
    db: &Database,
    input: &CheckpointRebootstrapInput<'_>,
) -> Result<RemoteApplyOutcome, StorageError> {
    let mut live_writer = db.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
    let mut live_readers = db.readers.lock().map_err(|_| StorageError::LockPoisoned)?;
    // Close all pooled readers before replacing the underlying database pages.
    live_readers.clear();

    // 1. Fail-closed under the writer lock if this checkpoint lags behind any already-synced
    //    remote peer watermark (preventing silent loss of newer BYO batches or LAN-P2P state).
    if find_stale_checkpoint_peer_on_conn(
        &live_writer,
        input.peer_watermarks,
        input.applied_batches,
        input.lan_peer_watermarks,
    )?
    .is_some()
    {
        return Err(StorageError::InvalidState {
            code: "checkpoint_stale_behind_local_peer_watermarks",
        });
    }

    // 2. Snapshot local identity, watermarks, blobs, oplog, peers, purged tombstones, and conflicts.
    let local_node_raw = catalog::get_meta(&live_writer, "local_node_id")?;
    let local_node = NodeId::new(local_node_raw)
        .ok_or_else(|| StorageError::CorruptedCatalog("invalid local_node_id".to_owned()))?;
    let old_phys: u64 = catalog::get_meta(&live_writer, "last_hlc_phys_ms")?
        .parse()
        .map_err(|_| StorageError::CorruptedCatalog("invalid last_hlc_phys_ms".to_owned()))?;
    let old_counter: u32 = catalog::get_meta(&live_writer, "last_hlc_counter")?
        .parse()
        .map_err(|_| StorageError::CorruptedCatalog("invalid last_hlc_counter".to_owned()))?;
    let old_created_at = catalog::get_meta(&live_writer, "created_at_ms")?;
    let old_schema_ver = catalog::read_schema_version(&live_writer)?;

    let saved_blobs = load_saved_blobs(&live_writer)?;
    let saved_sync_blobs = load_saved_sync_blobs(&live_writer)?;
    let saved_oplog = load_saved_oplog(&live_writer)?;
    let saved_conflicts = load_saved_conflicts(&live_writer)?;
    let saved_purged = list_purged_entities_on_conn(&live_writer)?;
    let saved_peers = load_saved_peers(&live_writer)?;
    let saved_applied_batches = load_saved_applied_batches(&live_writer)?;
    let old_max_change_seq = crate::schema_v6::current_change_revision(&live_writer)?;
    let saved_idempotency = crate::schema_v6::snapshot_active_idempotency(&live_writer)?;
    let saved_audit = crate::schema_v6::snapshot_audit_log(&live_writer)?;

    // 2. Build the clean converged database inside a temporary bundle under `backups/`.
    fs::create_dir_all(&db.paths.backups).map_err(|e| StorageError::io(&db.paths.backups, e))?;
    let temp_dir = db
        .paths
        .backups
        .join(format!(".rebootstrap-{}", OpId::new_v7()));
    let _guard = TempDirGuard(temp_dir.clone());

    let cfg = CreateConfig {
        name: db.manifest.name.clone(),
        default_locale: db.manifest.default_locale.clone(),
        db_id: Some(db.manifest.db_id),
        local_node_id: Some(local_node.clone()),
        policy: StoragePolicy {
            wal_mode: true,
            enforce_foreign_keys: true,
            verify_on_open: false,
        },
    };
    let temp_db = Database::create(&temp_dir, &cfg)?;

    // Copy blob manifests AND all known purged-entity tombstones BEFORE applying checkpoint ops
    // so Attachment defaults validate cleanly and irreversibly purged entities are NEVER resurrected!
    {
        let tw = temp_db
            .writer
            .lock()
            .map_err(|_| StorageError::LockPoisoned)?;
        restore_saved_blobs(&tw, &saved_blobs, &saved_sync_blobs)?;
        restore_purged_entities_on_conn(&tw, &saved_purged)?;
        restore_purged_entities_on_conn(&tw, input.purged_entities)?;
        catalog::set_meta(&tw, "created_at_ms", &old_created_at)?;
    }

    // 3. Apply checkpoint onto the fresh empty temp DB (100% exact schema & data), then replace
    //    `_skra_schema_hlc` with the exact checkpoint watermarks (wiping synthetic ReorderColumns /
    //    Phase-B HLCs!) and restore checkpoint `_skra_cell_issues` quarantine entries.
    let mut total_outcome = temp_db.apply_remote_ops(input.ops)?;
    temp_db.restore_schema_hlcs(input.schema_hlcs)?;
    temp_db.restore_cell_issues(input.cell_issues)?;

    let filtered_wm: BTreeMap<String, u64> = input
        .peer_watermarks
        .iter()
        .filter(|(n, _)| n.as_str() != local_node.as_str())
        .map(|(n, &seq)| (n.clone(), seq))
        .collect();
    if !filtered_wm.is_empty() {
        temp_db.restore_peer_watermarks(&filtered_wm)?;
    }
    if !input.peer_batch_max_op_seqs.is_empty() {
        temp_db.restore_peer_batch_max_op_seqs(input.peer_batch_max_op_seqs)?;
    }
    let filtered_lan_wm: BTreeMap<String, i64> = input
        .lan_peer_watermarks
        .iter()
        .filter(|(n, _)| n.as_str() != local_node.as_str())
        .map(|(n, &seq)| (n.clone(), seq))
        .collect();
    if !filtered_lan_wm.is_empty() {
        temp_db.restore_lan_peer_watermarks(&filtered_lan_wm)?;
    }
    if !input.applied_batches.is_empty() {
        temp_db.restore_applied_batches(input.applied_batches)?;
    }

    // 4. Replay ONLY this replica's own local `_skra_oplog` ops NOT yet covered by the checkpoint
    //    (checking BOTH BYO batch watermark AND LAN op_seq watermark!). Because the checkpoint
    //    dominates every remote peer on `live_writer`, all remote peer state is already present.
    let ckpt_local_batch_wm = input
        .peer_watermarks
        .get(local_node.as_str())
        .copied()
        .unwrap_or(0);
    let ckpt_local_batch_wm_i64 = i64::try_from(ckpt_local_batch_wm).unwrap_or(i64::MAX);
    let ckpt_local_lan_op_wm = input
        .lan_peer_watermarks
        .get(local_node.as_str())
        .copied()
        .unwrap_or(0);
    let ckpt_local_applied_batches: HashSet<i64> = input
        .applied_batches
        .get(local_node.as_str())
        .map(|v| {
            v.iter()
                .filter_map(|&(b, _, _)| i64::try_from(b).ok())
                .collect()
        })
        .unwrap_or_default();
    let mut uncheckpointed_ops = Vec::new();
    for row in &saved_oplog {
        let included_in_ckpt = row.synced_batch.is_some_and(|b| {
            b <= ckpt_local_batch_wm_i64 || ckpt_local_applied_batches.contains(&b)
        }) || row.op_seq <= ckpt_local_lan_op_wm;
        if !included_in_ckpt {
            uncheckpointed_ops.push(saved_oplog_to_sync_op(row)?);
        }
    }
    if !uncheckpointed_ops.is_empty() {
        let local_res = temp_db.apply_remote_ops(&uncheckpointed_ops)?;
        accumulate_outcome(&mut total_outcome, &local_res);
    }

    // 5. Restore full local `_skra_oplog` (preserving `op_seq` AUTOINCREMENT & `synced_batch`),
    //    monotonically merged `_skra_sync_peers` (BYO + LAN), `_skra_sync_applied_batches`,
    //    deduplicated `_skra_conflicts`, monotonic HLC, and STRICTLY advanced `schema_version`
    //    (invalidating `QueryEngine` catalog cache!). Note: stale pre-checkpoint `saved_cell_issues`
    //    are NOT re-inserted because `input.cell_issues` already holds authoritative checkpoint
    //    quarantine state and Step 4 re-generates any issues from local uncheckpointed ops.
    {
        let tw = temp_db
            .writer
            .lock()
            .map_err(|_| StorageError::LockPoisoned)?;
        restore_saved_oplog(&tw, &saved_oplog)?;
        merge_saved_peers(&tw, &saved_peers)?;
        restore_saved_applied_batches(&tw, &saved_applied_batches)?;
        collapse_contiguous_applied_batches_on_conn(&tw)?;
        restore_saved_conflicts(&tw, &saved_conflicts)?;

        let new_phys: u64 = catalog::get_meta(&tw, "last_hlc_phys_ms")?
            .parse()
            .unwrap_or(0);
        let new_counter: u32 = catalog::get_meta(&tw, "last_hlc_counter")?
            .parse()
            .unwrap_or(0);
        if (old_phys, old_counter) > (new_phys, new_counter) {
            catalog::set_meta(&tw, "last_hlc_phys_ms", &old_phys.to_string())?;
            catalog::set_meta(&tw, "last_hlc_counter", &old_counter.to_string())?;
        }
        let new_schema_ver = catalog::read_schema_version(&tw)?;
        let bumped_ver = old_schema_ver.0.max(new_schema_ver.0).saturating_add(1);
        catalog::set_meta(&tw, "schema_version", &bumped_ver.to_string())?;

        // Preserve device-local v6 operational state (`_skra_idempotency`, `_skra_audit_log`)
        // and guarantee `_skra_change_feed.change_seq` advances strictly past `old_max_change_seq`
        // so watchers never miss events and stale cursors receive `resync_required: true`.
        crate::schema_v6::restore_idempotency_snapshot(&tw, &saved_idempotency)?;
        crate::schema_v6::restore_audit_snapshot(&tw, &saved_audit)?;
        crate::schema_v6::advance_change_feed_after_rebootstrap(
            &tw,
            old_max_change_seq,
            &local_node,
        )?;

        // 6. Atomically copy the converged temp DB pages into the live database connection!
        let backup = Backup::new(&tw, &mut live_writer)?;
        backup.run_to_completion(256, Duration::from_millis(5), None)?;
    }

    drop(temp_db);
    live_readers.clear();
    drop(live_readers);
    drop(live_writer);

    Ok(total_outcome)
}

const fn accumulate_outcome(dst: &mut RemoteApplyOutcome, src: &RemoteApplyOutcome) {
    dst.applied_ops = dst.applied_ops.saturating_add(src.applied_ops);
    dst.skipped_duplicates = dst
        .skipped_duplicates
        .saturating_add(src.skipped_duplicates);
    dst.deferred_ops = dst.deferred_ops.saturating_add(src.deferred_ops);
    dst.conflicts_recorded = dst
        .conflicts_recorded
        .saturating_add(src.conflicts_recorded);
    dst.quarantined_cells = dst.quarantined_cells.saturating_add(src.quarantined_cells);
}

fn load_saved_blobs(conn: &Connection) -> Result<Vec<SavedBlobRow>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT blake3_hash, mime_type, original_name, size_bytes, storage_tier,
                inline_data, thumbnail_blob, created_at
         FROM _skra_blobs",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(SavedBlobRow {
            blake3_hash: r.get(0)?,
            mime_type: r.get(1)?,
            original_name: r.get(2)?,
            size_bytes: r.get(3)?,
            storage_tier: r.get(4)?,
            inline_data: r.get(5)?,
            thumbnail_blob: r.get(6)?,
            created_at: r.get(7)?,
        });
    }
    Ok(out)
}

fn load_saved_sync_blobs(conn: &Connection) -> Result<Vec<SavedSyncBlobRow>, StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT blake3_hash, remote_present, local_present, mime_type, original_name,
                size_bytes, updated_at
         FROM _skra_sync_blobs",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(SavedSyncBlobRow {
            blake3_hash: r.get(0)?,
            remote_present: r.get(1)?,
            local_present: r.get(2)?,
            mime_type: r.get(3)?,
            original_name: r.get(4)?,
            size_bytes: r.get(5)?,
            updated_at: r.get(6)?,
        });
    }
    Ok(out)
}

fn restore_saved_blobs(
    conn: &Connection,
    blobs: &[SavedBlobRow],
    sync_blobs: &[SavedSyncBlobRow],
) -> Result<(), StorageError> {
    for b in blobs {
        conn.execute(
            "INSERT OR IGNORE INTO _skra_blobs(
                blake3_hash, mime_type, original_name, size_bytes, storage_tier,
                inline_data, thumbnail_blob, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                b.blake3_hash,
                b.mime_type,
                b.original_name,
                b.size_bytes,
                b.storage_tier,
                b.inline_data,
                b.thumbnail_blob,
                b.created_at,
            ],
        )?;
    }
    for sb in sync_blobs {
        conn.execute(
            "INSERT OR IGNORE INTO _skra_sync_blobs(
                blake3_hash, remote_present, local_present, mime_type, original_name,
                size_bytes, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                sb.blake3_hash,
                sb.remote_present,
                sb.local_present,
                sb.mime_type,
                sb.original_name,
                sb.size_bytes,
                sb.updated_at,
            ],
        )?;
    }
    Ok(())
}

fn load_saved_oplog(conn: &Connection) -> Result<Vec<SavedOplogRow>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT op_seq, op_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_kind,
                target_table, target_record, target_column, payload_json, synced_batch
         FROM _skra_oplog
         ORDER BY op_seq ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(SavedOplogRow {
            op_seq: r.get(0)?,
            op_id: r.get(1)?,
            hlc_phys_ms: r.get(2)?,
            hlc_counter: r.get(3)?,
            hlc_node_id: r.get(4)?,
            op_kind: r.get(5)?,
            target_table: r.get(6)?,
            target_record: r.get(7)?,
            target_column: r.get(8)?,
            payload_json: r.get(9)?,
            synced_batch: r.get(10)?,
        });
    }
    Ok(out)
}

fn saved_oplog_to_sync_op(row: &SavedOplogRow) -> Result<SyncOp, StorageError> {
    let node_id = NodeId::new(row.hlc_node_id.clone())
        .ok_or_else(|| StorageError::CorruptedCatalog("invalid hlc_node_id in oplog".to_owned()))?;
    let kind = SyncOpKind::from_tag(&row.op_kind).ok_or_else(|| {
        StorageError::CorruptedCatalog(format!("unknown op_kind '{}'", row.op_kind))
    })?;
    Ok(SyncOp {
        op_id: OpId::from_slice(&row.op_id)?,
        hlc: HlcTimestamp {
            physical_ms: u64::try_from(row.hlc_phys_ms).unwrap_or(0),
            counter: u32::try_from(row.hlc_counter).unwrap_or(0),
            node_id,
        },
        kind,
        target_table: row
            .target_table
            .as_deref()
            .map(TableId::from_slice)
            .transpose()?,
        target_record: row
            .target_record
            .as_deref()
            .map(RecordId::from_slice)
            .transpose()?,
        target_column: row
            .target_column
            .as_deref()
            .map(ColumnId::from_slice)
            .transpose()?,
        payload_json: row.payload_json.clone(),
    })
}

fn restore_saved_oplog(conn: &Connection, rows: &[SavedOplogRow]) -> Result<(), StorageError> {
    for r in rows {
        conn.execute(
            "INSERT OR IGNORE INTO _skra_oplog(
                op_seq, op_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_kind,
                target_table, target_record, target_column, payload_json, synced_batch
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                r.op_seq,
                r.op_id,
                r.hlc_phys_ms,
                r.hlc_counter,
                r.hlc_node_id,
                r.op_kind,
                r.target_table,
                r.target_record,
                r.target_column,
                r.payload_json,
                r.synced_batch,
            ],
        )?;
    }
    Ok(())
}

fn load_saved_conflicts(conn: &Connection) -> Result<Vec<SavedConflictRow>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT conflict_id, table_id, record_id, column_id, conflict_kind,
                winner_op_id, loser_op_id, loser_value_json, loser_hlc_json,
                resolved_at, created_at
         FROM _skra_conflicts",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(SavedConflictRow {
            conflict_id: r.get(0)?,
            table_id: r.get(1)?,
            record_id: r.get(2)?,
            column_id: r.get(3)?,
            conflict_kind: r.get(4)?,
            winner_op_id: r.get(5)?,
            loser_op_id: r.get(6)?,
            loser_value_json: r.get(7)?,
            loser_hlc_json: r.get(8)?,
            resolved_at: r.get(9)?,
            created_at: r.get(10)?,
        });
    }
    Ok(out)
}

fn restore_saved_conflicts(
    conn: &Connection,
    conflicts: &[SavedConflictRow],
) -> Result<(), StorageError> {
    if conflicts.is_empty() {
        return Ok(());
    }
    let mut existing_tables: HashSet<Vec<u8>> = HashSet::new();
    let mut stmt = conn.prepare("SELECT table_id FROM _skra_tables")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let tid: Vec<u8> = r.get(0)?;
        existing_tables.insert(tid);
    }
    drop(rows);
    drop(stmt);

    for c in conflicts {
        if !existing_tables.contains(&c.table_id) {
            continue;
        }
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM _skra_conflicts
                 WHERE conflict_id = ?1
                    OR (table_id = ?2 AND record_id = ?3 AND conflict_kind = ?4
                        AND winner_op_id = ?5 AND loser_op_id = ?6)
                 LIMIT 1",
                params![
                    c.conflict_id,
                    c.table_id,
                    c.record_id,
                    c.conflict_kind,
                    c.winner_op_id,
                    c.loser_op_id,
                ],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO _skra_conflicts(
                conflict_id, table_id, record_id, column_id, conflict_kind,
                winner_op_id, loser_op_id, loser_value_json, loser_hlc_json,
                resolved_at, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                c.conflict_id,
                c.table_id,
                c.record_id,
                c.column_id,
                c.conflict_kind,
                c.winner_op_id,
                c.loser_op_id,
                c.loser_value_json,
                c.loser_hlc_json,
                c.resolved_at,
                c.created_at,
            ],
        )?;
    }
    Ok(())
}
