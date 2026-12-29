//! Transactional SQLite sync bridge shared with `skra-sync` and `skra-cli`.
//!
//! Exposes OpLog extraction, peer watermark persistence, lazy-blob metadata tracking,
//! independent pre-merge Online-Backup snapshots, compacted checkpoint op export,
//! deterministic CRDT remote batch application, and 1-click conflict resolution.

mod apply;
mod checkpoint;
mod conflicts;
mod post_apply;
mod rebootstrap;
mod schema_apply;
pub(crate) mod schema_v4;
mod shields;

pub use rebootstrap::{
    AppliedBatchRange, CellIssueEntry, CheckpointRebootstrapInput, PurgedEntityEntry,
    StaleCheckpointPeer,
};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use skra_model::{
    BlobHash, ColumnId, ConflictId, HlcTimestamp, NodeId, OpId, RecordId, SyncConflict, SyncOp,
    SyncOpKind, SyncStatusSummary, TableId,
};
use uuid::Uuid;

use crate::Database;
use crate::blobs::{self, BlobMeta};
use crate::bundle::{BundlePaths, create_online_backup, validate_header_readonly};
use crate::catalog::{self, now_ms};
use crate::ddl::quote_ident;
use crate::error::StorageError;

use apply::apply_remote_ops_inner;
use checkpoint::export_checkpoint_ops_on_conn;
use conflicts::resolve_conflict_inner;
use rebootstrap::{
    applied_batch_op_seq_ranges_on_conn, collapse_contiguous_applied_batches_on_conn,
    find_stale_checkpoint_peer_on_conn, list_cell_issues_on_conn, list_lan_peer_watermarks_on_conn,
    list_out_of_order_applied_batches_on_conn, list_peer_batch_max_op_seqs_on_conn,
    list_purged_entities_on_conn, mark_batch_applied_with_op_range_on_conn,
    rebootstrap_database_from_checkpoint, record_contiguous_batch_max_op_seq_on_conn,
    restore_applied_batches_on_conn, restore_cell_issues_on_conn,
    restore_lan_peer_watermarks_on_conn, restore_peer_batch_max_op_seqs_on_conn,
    restore_purged_entities_on_conn,
};
use schema_v4::{has_sync_v4_tables, upsert_schema_hlc_monotonic};
use shields::{estimate_effective_deletions_on_conn, list_conflicts_on_conn, sync_status_on_conn};

/// Persisted schema-attribute HLC watermark exported inside compacted checkpoints so
/// active schema attributes survive checkpoint restoration without losing LWW precedence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaHlcWatermark {
    /// Catalog entity kind (`"table"`, `"column"`, `"relation"`, `"script"`).
    pub entity_kind: String,
    /// Raw 16-byte entity UUID.
    pub entity_id: [u8; 16],
    /// Schema attribute name (e.g. `"display_name"`, `"field_type"`, `"archived_at"`).
    pub attr: String,
    /// Winning HLC timestamp.
    pub hlc: HlcTimestamp,
    /// Winning operation ID.
    pub op_id: OpId,
}

/// Summary returned after applying a batch of remote [`SyncOp`]s into SQLite.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteApplyOutcome {
    /// Number of new remote operations applied (including unblocked deferred ops).
    pub applied_ops: u64,
    /// Number of duplicate operations ignored idempotently via `_skra_sync_applied`.
    pub skipped_duplicates: u64,
    /// Number of operations deferred to `_skra_sync_pending` awaiting missing dependencies.
    pub deferred_ops: u64,
    /// Number of conflicts recorded in `_skra_conflicts` (`CellLww`, `UpdateVsDelete`, `Schema`).
    pub conflicts_recorded: u64,
    /// Number of cells quarantined into `_skra_cell_issues` due to schema-vs.-data mismatch.
    pub quarantined_cells: u64,
}

/// Resolution choice for an open entry in `_skra_conflicts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    /// Keep the winning HLC value and mark the conflict resolved.
    KeepWinner,
    /// Restore the preserved superseded value (and record if deleted) as a fresh local edit.
    RestoreLoser,
}

/// Metadata entry for a remote blob tracked in `_skra_sync_blobs` (supports lazy on-demand fetch).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBlobEntry {
    /// Content-addressed BLAKE3 hash.
    pub hash: BlobHash,
    /// Whether the blob is known to exist in remote sync storage.
    pub remote_present: bool,
    /// Whether the blob bytes are stored locally on this device.
    pub local_present: bool,
    /// MIME type metadata.
    pub mime_type: String,
    /// Optional original filename.
    pub original_name: Option<String>,
    /// Uncompressed payload size in bytes.
    pub size_bytes: u64,
}

/// Low-level sync bridge methods on [`Database`] consumed by `skra-sync`.
impl Database {
    /// Returns this replica's persistent [`NodeId`] from `_skra_meta`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if `_skra_meta.local_node_id` is missing or invalid.
    pub fn local_node_id(&self) -> Result<NodeId, StorageError> {
        self.with_reader(|conn| {
            let raw = catalog::get_meta(conn, "local_node_id")?;
            NodeId::new(raw)
                .ok_or_else(|| StorageError::CorruptedCatalog("invalid local_node_id".to_owned()))
        })
    }

    /// Reads up to `limit` local `_skra_oplog` entries that have not yet been assigned to a
    /// pushed batch (`synced_batch IS NULL`), returning `(op_seq, SyncOp)` in causal order.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or decode failures.
    pub fn read_unpushed_ops(&self, limit: usize) -> Result<Vec<(i64, SyncOp)>, StorageError> {
        let lim = i64::try_from(limit).unwrap_or(1_000);
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT op_seq, op_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_kind,
                        target_table, target_record, target_column, payload_json
                 FROM _skra_oplog
                 WHERE synced_batch IS NULL
                 ORDER BY op_seq ASC
                 LIMIT ?1",
            )?;
            let mut rows = stmt.query(params![lim])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let seq: i64 = r.get(0)?;
                let op_id_b: Vec<u8> = r.get(1)?;
                let phys: i64 = r.get(2)?;
                let cnt: i64 = r.get(3)?;
                let node_s: String = r.get(4)?;
                let kind_s: String = r.get(5)?;
                let tbl_b: Option<Vec<u8>> = r.get(6)?;
                let rec_b: Option<Vec<u8>> = r.get(7)?;
                let col_b: Option<Vec<u8>> = r.get(8)?;
                let payload_json: String = r.get(9)?;
                let kind = SyncOpKind::from_tag(&kind_s).ok_or_else(|| {
                    StorageError::CorruptedCatalog(format!("unknown op_kind `{kind_s}`"))
                })?;
                let node_id = NodeId::new(node_s).ok_or_else(|| {
                    StorageError::CorruptedCatalog("invalid hlc_node_id".to_owned())
                })?;
                out.push((
                    seq,
                    SyncOp {
                        op_id: OpId::from_slice(&op_id_b)?,
                        hlc: HlcTimestamp {
                            physical_ms: u64::try_from(phys).unwrap_or(0),
                            counter: u32::try_from(cnt).unwrap_or(0),
                            node_id,
                        },
                        kind,
                        target_table: tbl_b.as_deref().map(TableId::from_slice).transpose()?,
                        target_record: rec_b.as_deref().map(RecordId::from_slice).transpose()?,
                        target_column: col_b.as_deref().map(ColumnId::from_slice).transpose()?,
                        payload_json,
                    },
                ));
            }
            Ok(out)
        })
    }

    /// Reads all local `_skra_oplog` entries with `op_seq > after_seq` (for direct LAN P2P sync).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or decode failures.
    pub fn read_local_ops_since(
        &self,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<(i64, SyncOp)>, StorageError> {
        let lim = i64::try_from(limit).unwrap_or(2_000);
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT op_seq, op_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_kind,
                        target_table, target_record, target_column, payload_json
                 FROM _skra_oplog
                 WHERE op_seq > ?1
                 ORDER BY op_seq ASC
                 LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![after_seq, lim])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let seq: i64 = r.get(0)?;
                let op_id_b: Vec<u8> = r.get(1)?;
                let phys: i64 = r.get(2)?;
                let cnt: i64 = r.get(3)?;
                let node_s: String = r.get(4)?;
                let kind_s: String = r.get(5)?;
                let tbl_b: Option<Vec<u8>> = r.get(6)?;
                let rec_b: Option<Vec<u8>> = r.get(7)?;
                let col_b: Option<Vec<u8>> = r.get(8)?;
                let payload_json: String = r.get(9)?;
                let kind = SyncOpKind::from_tag(&kind_s).ok_or_else(|| {
                    StorageError::CorruptedCatalog(format!("unknown op_kind `{kind_s}`"))
                })?;
                let node_id = NodeId::new(node_s).ok_or_else(|| {
                    StorageError::CorruptedCatalog("invalid hlc_node_id".to_owned())
                })?;
                out.push((
                    seq,
                    SyncOp {
                        op_id: OpId::from_slice(&op_id_b)?,
                        hlc: HlcTimestamp {
                            physical_ms: u64::try_from(phys).unwrap_or(0),
                            counter: u32::try_from(cnt).unwrap_or(0),
                            node_id,
                        },
                        kind,
                        target_table: tbl_b.as_deref().map(TableId::from_slice).transpose()?,
                        target_record: rec_b.as_deref().map(RecordId::from_slice).transpose()?,
                        target_column: col_b.as_deref().map(ColumnId::from_slice).transpose()?,
                        payload_json,
                    },
                ));
            }
            Ok(out)
        })
    }

    /// Returns the next monotonic local batch sequence number (1-indexed).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn next_local_batch_seq(&self) -> Result<u64, StorageError> {
        self.with_reader(|conn| {
            let max_batch: Option<i64> =
                conn.query_row("SELECT MAX(synced_batch) FROM _skra_oplog", [], |r| {
                    r.get(0)
                })?;
            let next = max_batch.unwrap_or(0).saturating_add(1);
            Ok(u64::try_from(next).unwrap_or(1))
        })
    }

    /// Marks local `_skra_oplog` entries with `op_seq <= max_op_seq` as pushed in `batch_seq`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn mark_ops_pushed(&self, max_op_seq: i64, batch_seq: u64) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let b_i64 = i64::try_from(batch_seq).unwrap_or(i64::MAX);
        conn.execute(
            "UPDATE _skra_oplog SET synced_batch = ?1
             WHERE synced_batch IS NULL AND op_seq <= ?2",
            params![b_i64, max_op_seq],
        )?;
        Ok(())
    }

    /// Returns the last applied batch sequence number for `peer_node_id` (`0` if unseen).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn peer_watermark(&self, peer_node_id: &NodeId) -> Result<u64, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(0);
            }
            let seq: Option<i64> = conn
                .query_row(
                    "SELECT last_batch_seq FROM _skra_sync_peers WHERE node_id = ?1",
                    params![peer_node_id.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(u64::try_from(seq.unwrap_or(0)).unwrap_or(0))
        })
    }

    /// Advances the persisted BYO-Storage batch watermark in `_skra_sync_peers`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn update_peer_watermark(
        &self,
        peer_node_id: &NodeId,
        batch_seq: u64,
        max_hlc: Option<&HlcTimestamp>,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let b_i64 = i64::try_from(batch_seq).unwrap_or(i64::MAX);
        let phys = max_hlc.map_or(0, |h| i64::try_from(h.physical_ms).unwrap_or(i64::MAX));
        let cnt = max_hlc.map_or(0, |h| i64::from(h.counter));
        conn.execute(
            "INSERT INTO _skra_sync_peers(
                node_id, last_batch_seq, last_lan_op_seq, last_hlc_phys_ms, last_hlc_counter, updated_at
             ) VALUES (?1, ?2, 0, ?3, ?4, ?5)
             ON CONFLICT(node_id) DO UPDATE SET
                last_batch_seq   = MAX(last_batch_seq, excluded.last_batch_seq),
                last_hlc_counter = CASE
                    WHEN excluded.last_hlc_phys_ms > last_hlc_phys_ms THEN excluded.last_hlc_counter
                    WHEN excluded.last_hlc_phys_ms = last_hlc_phys_ms THEN MAX(last_hlc_counter, excluded.last_hlc_counter)
                    ELSE last_hlc_counter
                END,
                last_hlc_phys_ms = MAX(last_hlc_phys_ms, excluded.last_hlc_phys_ms),
                updated_at       = excluded.updated_at",
            params![peer_node_id.as_str(), b_i64, phys, cnt, now_ms()],
        )?;
        Ok(())
    }

    /// Returns the last applied LAN-P2P `op_seq` watermark for `peer_node_id` (`0` if unseen).
    /// Stored separately from BYO-Storage `last_batch_seq` so both transports compose cleanly.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn peer_lan_watermark(&self, peer_node_id: &NodeId) -> Result<u64, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(0);
            }
            let seq: Option<i64> = conn
                .query_row(
                    "SELECT last_lan_op_seq FROM _skra_sync_peers WHERE node_id = ?1",
                    params![peer_node_id.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(u64::try_from(seq.unwrap_or(0)).unwrap_or(0))
        })
    }

    /// Advances the persisted LAN-P2P `op_seq` watermark in `_skra_sync_peers`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn update_peer_lan_watermark(
        &self,
        peer_node_id: &NodeId,
        op_seq: u64,
        max_hlc: Option<&HlcTimestamp>,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let seq_i64 = i64::try_from(op_seq).unwrap_or(i64::MAX);
        let phys = max_hlc.map_or(0, |h| i64::try_from(h.physical_ms).unwrap_or(i64::MAX));
        let cnt = max_hlc.map_or(0, |h| i64::from(h.counter));
        conn.execute(
            "INSERT INTO _skra_sync_peers(
                node_id, last_batch_seq, last_lan_op_seq, last_hlc_phys_ms, last_hlc_counter, updated_at
             ) VALUES (?1, 0, ?2, ?3, ?4, ?5)
             ON CONFLICT(node_id) DO UPDATE SET
                last_lan_op_seq  = MAX(last_lan_op_seq, excluded.last_lan_op_seq),
                last_hlc_counter = CASE
                    WHEN excluded.last_hlc_phys_ms > last_hlc_phys_ms THEN excluded.last_hlc_counter
                    WHEN excluded.last_hlc_phys_ms = last_hlc_phys_ms THEN MAX(last_hlc_counter, excluded.last_hlc_counter)
                    ELSE last_hlc_counter
                END,
                last_hlc_phys_ms = MAX(last_hlc_phys_ms, excluded.last_hlc_phys_ms),
                updated_at       = excluded.updated_at",
            params![peer_node_id.as_str(), seq_i64, phys, cnt, now_ms()],
        )?;
        Ok(())
    }

    /// Records the highest local `_skra_oplog.op_seq` confirmed as observed by `peer_node_id`
    /// over LAN-P2P (`last_sent_lan_op_seq`), enabling causally exact `UpdateVsDelete` detection.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn update_peer_observed_local_op_seq(
        &self,
        peer_node_id: &NodeId,
        observed_local_op_seq: u64,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let max_local_op_seq: i64 = conn.query_row(
            "SELECT COALESCE(MAX(op_seq), 0) FROM _skra_oplog",
            [],
            |r| r.get(0),
        )?;
        let seq_i64 = i64::try_from(observed_local_op_seq)
            .unwrap_or(i64::MAX)
            .min(max_local_op_seq);
        if seq_i64 <= 0 {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO _skra_sync_peers(
                node_id, last_batch_seq, last_lan_op_seq, last_sent_lan_op_seq,
                last_hlc_phys_ms, last_hlc_counter, updated_at
             ) VALUES (?1, 0, 0, ?2, 0, 0, ?3)
             ON CONFLICT(node_id) DO UPDATE SET
                last_sent_lan_op_seq = MAX(last_sent_lan_op_seq, excluded.last_sent_lan_op_seq),
                updated_at           = excluded.updated_at",
            params![peer_node_id.as_str(), seq_i64, now_ms()],
        )?;
        Ok(())
    }

    /// Returns the set of BYO-Storage batch sequence numbers already applied for `peer_node_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn applied_batch_seqs(&self, peer_node_id: &NodeId) -> Result<HashSet<u64>, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(HashSet::new());
            }
            let mut stmt = conn
                .prepare("SELECT batch_seq FROM _skra_sync_applied_batches WHERE node_id = ?1")?;
            let mut rows = stmt.query(params![peer_node_id.as_str()])?;
            let mut out = HashSet::new();
            while let Some(r) = rows.next()? {
                let s: i64 = r.get(0)?;
                if let Ok(u) = u64::try_from(s) {
                    out.insert(u);
                }
            }
            Ok(out)
        })
    }

    /// Records `(peer_node_id, batch_seq)` as applied in `_skra_sync_applied_batches`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn mark_batch_applied(
        &self,
        peer_node_id: &NodeId,
        batch_seq: u64,
    ) -> Result<(), StorageError> {
        self.mark_batch_applied_with_op_range(peer_node_id, batch_seq, 0, 0)
    }

    /// Records `(peer_node_id, batch_seq)` with its `[min_op_seq, max_op_seq]` range.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn mark_batch_applied_with_op_range(
        &self,
        peer_node_id: &NodeId,
        batch_seq: u64,
        min_op_seq: i64,
        max_op_seq: i64,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        mark_batch_applied_with_op_range_on_conn(
            &conn,
            peer_node_id.as_str(),
            batch_seq,
            min_op_seq,
            max_op_seq,
        )
    }

    /// Returns recorded `(min_op_seq, max_op_seq)` ranges for applied BYO batches of `peer_node_id`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn applied_batch_op_seq_ranges(
        &self,
        peer_node_id: &NodeId,
    ) -> Result<Vec<(i64, i64)>, StorageError> {
        self.with_reader(|c| applied_batch_op_seq_ranges_on_conn(c, peer_node_id.as_str()))
    }

    /// Returns the maximum recorded `max_op_seq` across contiguous BYO batches `<= contiguous_batch_seq`
    /// and updates `_skra_sync_peers.last_batch_max_op_seq`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn record_contiguous_batch_max_op_seq(
        &self,
        peer_node_id: &NodeId,
        contiguous_batch_seq: u64,
    ) -> Result<i64, StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        record_contiguous_batch_max_op_seq_on_conn(
            &conn,
            peer_node_id.as_str(),
            contiguous_batch_seq,
        )
    }

    /// Lists all persisted BYO-Storage peer batch watermarks (`node_id -> last_batch_seq`)
    /// for embedding inside compacted checkpoints.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_peer_watermarks(&self) -> Result<BTreeMap<String, u64>, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(BTreeMap::new());
            }
            let mut stmt = conn.prepare(
                "SELECT node_id, last_batch_seq FROM _skra_sync_peers WHERE last_batch_seq > 0",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = BTreeMap::new();
            while let Some(r) = rows.next()? {
                let n: String = r.get(0)?;
                let s: i64 = r.get(1)?;
                if let Ok(u) = u64::try_from(s) {
                    out.insert(n, u);
                }
            }
            Ok(out)
        })
    }

    /// Restores peer BYO-Storage batch watermarks from a checkpoint payload.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn restore_peer_watermarks(
        &self,
        watermarks: &BTreeMap<String, u64>,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let ts = now_ms();
        for (node_s, &seq) in watermarks {
            if seq == 0 {
                continue;
            }
            let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
            conn.execute(
                "INSERT INTO _skra_sync_peers(
                    node_id, last_batch_seq, last_lan_op_seq, last_hlc_phys_ms, last_hlc_counter, updated_at
                 ) VALUES (?1, ?2, 0, 0, 0, ?3)
                 ON CONFLICT(node_id) DO UPDATE SET
                    last_batch_seq = MAX(last_batch_seq, excluded.last_batch_seq),
                    updated_at     = excluded.updated_at",
                params![node_s, seq_i64, ts],
            )?;
        }
        Ok(())
    }

    /// Returns `true` if this replica has previously synced with at least one peer or applied
    /// remote operations (used by Shield #3 Start-Fresh Protection).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn has_any_peer_history(&self) -> Result<bool, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(false);
            }
            let peer_cnt: i64 =
                conn.query_row("SELECT COUNT(*) FROM _skra_sync_peers", [], |r| r.get(0))?;
            if peer_cnt > 0 {
                return Ok(true);
            }
            let remote_applied: i64 = conn.query_row(
                "SELECT COUNT(*) FROM _skra_sync_applied a
                 WHERE NOT EXISTS (SELECT 1 FROM _skra_oplog o WHERE o.op_id = a.op_id)",
                [],
                |r| r.get(0),
            )?;
            Ok(remote_applied > 0)
        })
    }

    /// Returns the number of deferred operations currently waiting in `_skra_sync_pending`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn pending_sync_ops_count(&self) -> Result<usize, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(0);
            }
            let cnt: i64 =
                conn.query_row("SELECT COUNT(*) FROM _skra_sync_pending", [], |r| r.get(0))?;
            Ok(usize::try_from(cnt).unwrap_or(0))
        })
    }

    /// Estimates the exact number of currently active local rows per table that `incoming_ops`
    /// would newly delete (including `RecordTombstone`, net `SchemaOp::ArchiveTable`/`PurgeTable`,
    /// and transitive `OnDeletePolicy::Cascade` children, while excluding already-applied ops,
    /// already-deleted local rows, and ops superseded by newer local HLCs).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn estimate_effective_deletions(
        &self,
        incoming_ops: &[SyncOp],
    ) -> Result<HashMap<TableId, u64>, StorageError> {
        self.with_reader(|conn| estimate_effective_deletions_on_conn(conn, incoming_ops))
    }

    /// Applies a batch of remote [`SyncOp`]s deterministically and idempotently into SQLite.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite, catalog, or foreign-key verification failure.
    pub fn apply_remote_ops(&self, ops: &[SyncOp]) -> Result<RemoteApplyOutcome, StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        apply_remote_ops_inner(&mut conn, &self.paths, ops)
    }

    /// Lists entries in `_skra_conflicts` (open only when `include_resolved == false`).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or decode failure.
    pub fn list_conflicts(
        &self,
        include_resolved: bool,
    ) -> Result<Vec<SyncConflict>, StorageError> {
        self.with_reader(|conn| list_conflicts_on_conn(conn, include_resolved))
    }

    /// Resolves an open conflict by keeping the HLC winner or restoring the preserved loser.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the conflict does not exist, is already resolved, or restoring fails.
    pub fn resolve_conflict(
        &self,
        conflict_id: ConflictId,
        resolution: ConflictResolution,
    ) -> Result<(), StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        resolve_conflict_inner(
            &mut conn,
            conflict_id,
            resolution == ConflictResolution::RestoreLoser,
        )
    }

    /// Creates an independent pre-merge point-in-time SQLite Online Backup inside `backups/`
    /// (Sync Shield #1 — physically isolated from sync state).
    ///
    /// # Errors
    /// Returns [`StorageError`] on I/O or backup failure.
    pub fn create_sync_snapshot(&self, label: &str) -> Result<PathBuf, StorageError> {
        let safe_label: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .take(32)
            .collect();
        let dest = self.paths.backups.join(format!(
            "pre-sync-{safe_label}-{}-{}.sqlite",
            now_ms(),
            Uuid::now_v7()
        ));
        self.with_reader(|conn| create_online_backup(conn, &self.paths.sqlite, &dest))?;
        Ok(dest)
    }

    /// Returns active row counts for every non-archived table (for Mass-Deletion Fail-Safe).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn table_active_counts(&self) -> Result<HashMap<TableId, u64>, StorageError> {
        self.with_reader(|conn| {
            let tables = catalog::load_all_tables(conn)?;
            let mut out = HashMap::with_capacity(tables.len());
            for tbl in tables.into_iter().filter(|t| t.archived_at.is_none()) {
                let q = quote_ident(&tbl.physical_name);
                let cnt: i64 = conn.query_row(
                    &format!("SELECT COUNT(*) FROM {q} WHERE _deleted_at IS NULL"),
                    [],
                    |r| r.get(0),
                )?;
                out.insert(tbl.id, u64::try_from(cnt).unwrap_or(0));
            }
            Ok(out)
        })
    }

    /// Returns `true` if this database is brand-new and completely empty (0 tables, 0 oplog ops,
    /// 0 known peers — used by Start-Fresh Protection Shield #3).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn is_fresh_empty_database(&self) -> Result<bool, StorageError> {
        self.with_reader(|conn| {
            let tbl_cnt: i64 =
                conn.query_row("SELECT COUNT(*) FROM _skra_tables", [], |r| r.get(0))?;
            let op_cnt: i64 =
                conn.query_row("SELECT COUNT(*) FROM _skra_oplog", [], |r| r.get(0))?;
            let peer_cnt: i64 = if has_sync_v4_tables(conn)? {
                conn.query_row("SELECT COUNT(*) FROM _skra_sync_peers", [], |r| r.get(0))?
            } else {
                0
            };
            Ok(tbl_cnt == 0 && op_cnt == 0 && peer_cnt == 0)
        })
    }

    /// Returns a read-only [`SyncStatusSummary`] snapshot for UI status badges & CLI.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn sync_status(&self) -> Result<SyncStatusSummary, StorageError> {
        self.with_reader(|conn| sync_status_on_conn(conn, &self.paths.root))
    }

    /// Lists all locally stored blobs in `_skra_blobs`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_local_blobs(&self) -> Result<Vec<BlobMeta>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT blake3_hash, mime_type, original_name, size_bytes, storage_tier, created_at
                 FROM _skra_blobs
                 ORDER BY created_at ASC",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let hb: Vec<u8> = r.get(0)?;
                let tier_s: String = r.get(4)?;
                out.push(BlobMeta {
                    hash: BlobHash::from_slice(&hb)?,
                    mime_type: r.get(1)?,
                    original_name: r.get(2)?,
                    size_bytes: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                    tier: if tier_s == "inline" {
                        blobs::BlobTier::Inline
                    } else {
                        blobs::BlobTier::External
                    },
                    created_at: r.get(5)?,
                });
            }
            Ok(out)
        })
    }

    /// Returns `true` if `hash` is present locally (metadata-only check on `_skra_blobs` plus
    /// `symlink_metadata` file presence check for external tier, zero file reads or re-hashing).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn has_local_blob(&self, hash: BlobHash) -> Result<bool, StorageError> {
        let tier_opt: Option<String> = self.with_reader(|conn| {
            conn.query_row(
                "SELECT storage_tier FROM _skra_blobs WHERE blake3_hash = ?1",
                params![hash.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .optional()
            .map_err(StorageError::from)
        })?;
        let Some(tier) = tier_opt else {
            return Ok(false);
        };
        if tier == "external" {
            let path = blobs::external_blob_path(&self.paths, hash);
            Ok(std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()))
        } else {
            Ok(true)
        }
    }

    /// Lists locally stored blobs not yet marked `remote_present = 1` in `_skra_sync_blobs`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_unpushed_local_blobs(&self) -> Result<Vec<BlobMeta>, StorageError> {
        self.with_reader(|conn| {
            let sql = if has_sync_v4_tables(conn)? {
                "SELECT b.blake3_hash, b.mime_type, b.original_name, b.size_bytes,
                        b.storage_tier, b.created_at
                 FROM _skra_blobs b
                 LEFT JOIN _skra_sync_blobs s ON s.blake3_hash = b.blake3_hash
                 WHERE COALESCE(s.remote_present, 0) = 0
                 ORDER BY b.created_at ASC"
            } else {
                "SELECT blake3_hash, mime_type, original_name, size_bytes, storage_tier, created_at
                 FROM _skra_blobs
                 ORDER BY created_at ASC"
            };
            let mut stmt = conn.prepare(sql)?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let hb: Vec<u8> = r.get(0)?;
                let tier_s: String = r.get(4)?;
                out.push(BlobMeta {
                    hash: BlobHash::from_slice(&hb)?,
                    mime_type: r.get(1)?,
                    original_name: r.get(2)?,
                    size_bytes: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                    tier: if tier_s == "inline" {
                        blobs::BlobTier::Inline
                    } else {
                        blobs::BlobTier::External
                    },
                    created_at: r.get(5)?,
                });
            }
            Ok(out)
        })
    }

    /// Lists all persisted `_skra_schema_hlc` watermarks for embedding inside checkpoints.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or decode failure.
    pub fn list_schema_hlcs(&self) -> Result<Vec<SchemaHlcWatermark>, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(Vec::new());
            }
            let mut stmt = conn.prepare(
                "SELECT entity_kind, entity_id, attr, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
                 FROM _skra_schema_hlc
                 ORDER BY entity_kind ASC, entity_id ASC, attr ASC",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let entity_kind: String = r.get(0)?;
                let id_b: Vec<u8> = r.get(1)?;
                let entity_id: [u8; 16] = id_b.try_into().map_err(|_| {
                    StorageError::CorruptedCatalog("invalid schema_hlc entity_id".to_owned())
                })?;
                let attr: String = r.get(2)?;
                let phys: i64 = r.get(3)?;
                let cnt: i64 = r.get(4)?;
                let node_s: String = r.get(5)?;
                let op_b: Vec<u8> = r.get(6)?;
                let node_id = NodeId::new(node_s).ok_or_else(|| {
                    StorageError::CorruptedCatalog("invalid schema_hlc node_id".to_owned())
                })?;
                out.push(SchemaHlcWatermark {
                    entity_kind,
                    entity_id,
                    attr,
                    hlc: HlcTimestamp {
                        physical_ms: u64::try_from(phys).unwrap_or(0),
                        counter: u32::try_from(cnt).unwrap_or(0),
                        node_id,
                    },
                    op_id: OpId::from_slice(&op_b)?,
                });
            }
            Ok(out)
        })
    }

    /// Replaces `_skra_schema_hlc` with the exact watermarks exported in a checkpoint
    /// (clearing any synthetic `ReorderColumns` / Phase-B HLC entries written during replay).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn restore_schema_hlcs(&self, entries: &[SchemaHlcWatermark]) -> Result<(), StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM _skra_schema_hlc", [])?;
        for entry in entries {
            upsert_schema_hlc_monotonic(
                &tx,
                &entry.entity_kind,
                &entry.entity_id,
                &entry.attr,
                &entry.hlc,
                entry.op_id,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Tracks a remote blob's metadata in `_skra_sync_blobs` without downloading bytes (Lazy Sync).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn record_remote_blob_manifest(
        &self,
        hash: BlobHash,
        mime_type: &str,
        original_name: Option<&str>,
        size_bytes: u64,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let local_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM _skra_blobs WHERE blake3_hash = ?1)",
            params![hash.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        let sz = i64::try_from(size_bytes).unwrap_or(i64::MAX);
        conn.execute(
            "INSERT INTO _skra_sync_blobs(
                blake3_hash, remote_present, local_present, mime_type, original_name, size_bytes, updated_at
             ) VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(blake3_hash) DO UPDATE SET
                remote_present = 1,
                local_present  = MAX(local_present, excluded.local_present),
                mime_type      = excluded.mime_type,
                original_name  = COALESCE(excluded.original_name, original_name),
                size_bytes     = excluded.size_bytes,
                updated_at     = excluded.updated_at",
            params![
                hash.as_bytes().as_slice(),
                i64::from(local_exists),
                mime_type,
                original_name,
                sz,
                now_ms(),
            ],
        )?;
        Ok(())
    }

    /// Marks a local blob as uploaded to remote storage in `_skra_sync_blobs`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn mark_blob_uploaded_remote(&self, meta: &BlobMeta) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let sz = i64::try_from(meta.size_bytes).unwrap_or(i64::MAX);
        conn.execute(
            "INSERT INTO _skra_sync_blobs(
                blake3_hash, remote_present, local_present, mime_type, original_name, size_bytes, updated_at
             ) VALUES (?1, 1, 1, ?2, ?3, ?4, ?5)
             ON CONFLICT(blake3_hash) DO UPDATE SET
                remote_present = 1,
                local_present  = 1,
                updated_at     = excluded.updated_at",
            params![
                meta.hash.as_bytes().as_slice(),
                meta.mime_type,
                meta.original_name,
                sz,
                now_ms(),
            ],
        )?;
        Ok(())
    }

    /// Lists all remote blobs not yet downloaded locally (`remote_present = 1 AND local_present = 0`).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_lazy_remote_blobs(&self) -> Result<Vec<SyncBlobEntry>, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(Vec::new());
            }
            let mut stmt = conn.prepare(
                "SELECT blake3_hash, remote_present, local_present, mime_type, original_name, size_bytes
                 FROM _skra_sync_blobs
                 WHERE remote_present = 1 AND local_present = 0
                 ORDER BY updated_at ASC",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let hb: Vec<u8> = r.get(0)?;
                out.push(SyncBlobEntry {
                    hash: BlobHash::from_slice(&hb)?,
                    remote_present: r.get::<_, i64>(1)? != 0,
                    local_present: r.get::<_, i64>(2)? != 0,
                    mime_type: r.get(3)?,
                    original_name: r.get(4)?,
                    size_bytes: u64::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
                });
            }
            Ok(out)
        })
    }

    /// Exports a minimal compacted snapshot of all current catalog objects, active/tombstoned
    /// records, winning cell HLCs, and M:N links as canonical [`SyncOp`]s (for Checkpoints).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or serialization failure.
    pub fn export_checkpoint_ops(&self) -> Result<Vec<SyncOp>, StorageError> {
        self.with_reader(export_checkpoint_ops_on_conn)
    }

    /// Exports all `_skra_sync_purged_entities` tombstones for embedding in checkpoints.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_purged_entities(&self) -> Result<Vec<PurgedEntityEntry>, StorageError> {
        self.with_reader(list_purged_entities_on_conn)
    }

    /// Restores `_skra_sync_purged_entities` tombstones from a checkpoint payload.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn restore_purged_entities(
        &self,
        entries: &[PurgedEntityEntry],
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        restore_purged_entities_on_conn(&conn, entries)
    }

    /// Exports all `_skra_cell_issues` rows (quarantined raw values & soft warnings) for checkpoints.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_cell_issues_for_checkpoint(&self) -> Result<Vec<CellIssueEntry>, StorageError> {
        self.with_reader(list_cell_issues_on_conn)
    }

    /// Restores `_skra_cell_issues` rows from a checkpoint payload.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn restore_cell_issues(&self, entries: &[CellIssueEntry]) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        restore_cell_issues_on_conn(&conn, entries)
    }

    /// Lists persisted LAN-P2P peer op-seq watermarks (`node_id -> last_lan_op_seq`) plus this
    /// replica's own `MAX(op_seq)` for embedding in checkpoints.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_lan_peer_watermarks(&self) -> Result<BTreeMap<String, i64>, StorageError> {
        self.with_reader(list_lan_peer_watermarks_on_conn)
    }

    /// Restores LAN-P2P peer op-seq watermarks (`node_id -> last_lan_op_seq`) from a checkpoint
    /// into `_skra_sync_peers` so post-checkpoint LAN sync skips already-captured historical ops.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn restore_lan_peer_watermarks(
        &self,
        watermarks: &BTreeMap<String, i64>,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        restore_lan_peer_watermarks_on_conn(&conn, watermarks)
    }

    /// Checks whether a checkpoint's BYO (contiguous + out-of-order) or LAN peer watermarks lag
    /// behind any already-synced remote peer on this non-empty replica.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn find_stale_checkpoint_peer(
        &self,
        ckpt_peer_watermarks: &BTreeMap<String, u64>,
        ckpt_applied_batches: &BTreeMap<String, Vec<(u64, i64, i64)>>,
        ckpt_lan_watermarks: &BTreeMap<String, i64>,
    ) -> Result<Option<StaleCheckpointPeer>, StorageError> {
        self.with_reader(|conn| {
            find_stale_checkpoint_peer_on_conn(
                conn,
                ckpt_peer_watermarks,
                ckpt_applied_batches,
                ckpt_lan_watermarks,
            )
        })
    }

    /// Exports out-of-order applied BYO batch markers `(batch_seq, min_op_seq, max_op_seq)`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_out_of_order_applied_batches(
        &self,
    ) -> Result<BTreeMap<String, Vec<AppliedBatchRange>>, StorageError> {
        self.with_reader(list_out_of_order_applied_batches_on_conn)
    }

    /// Restores out-of-order applied BYO batch markers `(batch_seq, min_op_seq, max_op_seq)`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn restore_applied_batches(
        &self,
        applied: &BTreeMap<String, Vec<(u64, i64, i64)>>,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        restore_applied_batches_on_conn(&conn, applied)
    }

    /// Exports known `last_batch_max_op_seq` bounds per peer for embedding in checkpoints.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_peer_batch_max_op_seqs(&self) -> Result<BTreeMap<String, i64>, StorageError> {
        self.with_reader(list_peer_batch_max_op_seqs_on_conn)
    }

    /// Restores `last_batch_max_op_seq` bounds from a checkpoint payload.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn restore_peer_batch_max_op_seqs(
        &self,
        bounds: &BTreeMap<String, i64>,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        restore_peer_batch_max_op_seqs_on_conn(&conn, bounds)
    }

    /// Collapses any contiguous applied BYO batches in `_skra_sync_applied_batches` into
    /// `_skra_sync_peers` (`last_batch_seq`, `last_batch_max_op_seq`, and `last_lan_op_seq`).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn collapse_contiguous_applied_batches(&self) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        collapse_contiguous_applied_batches_on_conn(&conn)
    }

    /// Atomically rebuilds a non-empty database from a compacted checkpoint while preserving
    /// local identity, monotonic HLC / `op_seq` / strictly-bumped `schema_version` / `synced_batch`
    /// / BYO+LAN peer watermarks / purged tombstones / cell issues / blob manifests, remote-peer
    /// carry-over data, and CRDT-merged uncheckpointed local `_skra_oplog` delta operations.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite, backup, or replay failure (leaving the live DB intact).
    pub fn rebootstrap_from_checkpoint(
        &self,
        input: &CheckpointRebootstrapInput<'_>,
    ) -> Result<RemoteApplyOutcome, StorageError> {
        rebootstrap_database_from_checkpoint(self, input)
    }

    /// Reads [`SyncStatusSummary`] strictly read-only from `bundle_dir` without mutating any files.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the bundle is invalid or unreadable.
    pub fn sync_status_readonly(
        bundle_dir: impl AsRef<Path>,
    ) -> Result<SyncStatusSummary, StorageError> {
        let paths = BundlePaths::new(bundle_dir.as_ref());
        let (conn, _ver) = validate_header_readonly(&paths.sqlite)?;
        sync_status_on_conn(&conn, &paths.root)
    }

    /// Lists sync conflicts strictly read-only from `bundle_dir` without mutating any files.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the bundle is invalid or unreadable.
    pub fn list_conflicts_readonly(
        bundle_dir: impl AsRef<Path>,
        include_resolved: bool,
    ) -> Result<Vec<SyncConflict>, StorageError> {
        let paths = BundlePaths::new(bundle_dir.as_ref());
        let (conn, _ver) = validate_header_readonly(&paths.sqlite)?;
        list_conflicts_on_conn(&conn, include_resolved)
    }
}
