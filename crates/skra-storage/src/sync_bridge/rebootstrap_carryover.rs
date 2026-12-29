//! Checkpoint cell-issue (`_skra_cell_issues`) transfer, peer/batch preservation, and
//! stale-checkpoint watermark checks for non-empty database re-bootstrap.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use skra_model::{ColumnId, RecordId, TableId};

use super::super::schema_v4::has_sync_v4_tables;
use crate::catalog::{self, now_ms};
use crate::error::StorageError;

/// One row from `_skra_cell_issues` exported into checkpoints so quarantined raw values
/// (e.g. from `ChangeColumnType` or Hard-Unique collisions) and soft constraint warnings
/// survive checkpoint restoration without silent data loss.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellIssueEntry {
    /// 16-byte issue UUID.
    pub issue_id: [u8; 16],
    /// Owning table ID.
    pub table_id: TableId,
    /// Owning record ID.
    pub record_id: RecordId,
    /// Owning column ID.
    pub column_id: ColumnId,
    /// Original uncoerced raw JSON value.
    pub raw_value_json: String,
    /// Issue kind tag (`"type_conversion"`, `"unique"`, `"required"`, ...).
    pub issue_kind: String,
    /// Severity tag (`"quarantine"` or `"warning"`).
    pub severity: String,
    /// Structured JSON metadata.
    pub details_json: String,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
}

/// `(batch_seq, min_op_seq, max_op_seq)` tuple for one applied BYO batch.
pub type AppliedBatchRange = (u64, i64, i64);

/// Details returned when a checkpoint's peer watermarks lag behind a non-empty local replica.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleCheckpointPeer {
    /// Remote peer node ID ahead of the checkpoint.
    pub peer_node_id: String,
    /// Local replica's watermark (BYO batch or LAN `op_seq`).
    pub local_watermark: u64,
    /// Checkpoint's watermark for that peer.
    pub checkpoint_watermark: u64,
}

pub(super) struct SavedPeerRow {
    pub(super) node_id: String,
    pub(super) last_batch_seq: i64,
    pub(super) last_batch_max_op_seq: i64,
    pub(super) last_lan_op_seq: i64,
    pub(super) last_sent_lan_op_seq: i64,
    pub(super) last_hlc_phys_ms: i64,
    pub(super) last_hlc_counter: i64,
    pub(super) updated_at: i64,
}

pub(super) struct SavedAppliedBatch {
    pub(super) node_id: String,
    pub(super) batch_seq: i64,
    pub(super) applied_at: i64,
    pub(super) min_op_seq: i64,
    pub(super) max_op_seq: i64,
}

/// Checks whether ANY remote peer (`node_id != local_node_id`) on `conn` has a BYO batch
/// (contiguous `last_batch_seq` OR out-of-order `_skra_sync_applied_batches`) not covered by
/// `(ckpt_peer_watermarks, ckpt_applied_batches)`, or a higher LAN `last_lan_op_seq` than
/// `ckpt_lan_watermarks`. Returns `Some(StaleCheckpointPeer)` if restoring the checkpoint onto
/// this non-empty replica would silently discard already-synced remote peer state.
#[allow(clippy::too_many_lines)]
pub(in crate::sync_bridge) fn find_stale_checkpoint_peer_on_conn(
    conn: &Connection,
    ckpt_peer_watermarks: &BTreeMap<String, u64>,
    ckpt_applied_batches: &BTreeMap<String, Vec<(u64, i64, i64)>>,
    ckpt_lan_watermarks: &BTreeMap<String, i64>,
) -> Result<Option<StaleCheckpointPeer>, StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(None);
    }
    let local_node = catalog::get_meta(conn, "local_node_id")?;
    let peers = load_saved_peers(conn)?;
    let applied_batches = load_saved_applied_batches(conn)?;

    let mut local_contiguous: HashMap<String, u64> = HashMap::new();
    let mut local_contiguous_max_op: HashMap<String, u64> = HashMap::new();
    let mut local_extra_batches: HashMap<String, Vec<u64>> = HashMap::new();
    let mut local_batch_op_seq: HashMap<(String, u64), u64> = HashMap::new();
    let mut local_max_lan: HashMap<String, u64> = HashMap::new();
    for p in &peers {
        if p.node_id == local_node {
            continue;
        }
        if let Ok(b) = u64::try_from(p.last_batch_seq)
            && b > 0
        {
            local_contiguous
                .entry(p.node_id.clone())
                .and_modify(|cur| *cur = (*cur).max(b))
                .or_insert(b);
            if let Ok(bm) = u64::try_from(p.last_batch_max_op_seq)
                && bm > 0
            {
                local_contiguous_max_op
                    .entry(p.node_id.clone())
                    .and_modify(|cur| *cur = (*cur).max(bm))
                    .or_insert(bm);
            }
        }
        if let Ok(l) = u64::try_from(p.last_lan_op_seq)
            && l > 0
        {
            local_max_lan
                .entry(p.node_id.clone())
                .and_modify(|cur| *cur = (*cur).max(l))
                .or_insert(l);
        }
    }
    for b in &applied_batches {
        if b.node_id == local_node {
            continue;
        }
        if let Ok(seq) = u64::try_from(b.batch_seq)
            && seq > 0
        {
            local_extra_batches
                .entry(b.node_id.clone())
                .or_default()
                .push(seq);
            if let Ok(op_seq) = u64::try_from(b.max_op_seq)
                && op_seq > 0
            {
                local_batch_op_seq
                    .entry((b.node_id.clone(), seq))
                    .and_modify(|cur| *cur = (*cur).max(op_seq))
                    .or_insert(op_seq);
            }
        }
    }

    let mut peer_ids: Vec<String> = local_contiguous
        .keys()
        .chain(local_extra_batches.keys())
        .chain(local_max_lan.keys())
        .cloned()
        .collect();
    peer_ids.sort();
    peer_ids.dedup();

    for peer_id in peer_ids {
        let ckpt_b = ckpt_peer_watermarks.get(&peer_id).copied().unwrap_or(0);
        let ckpt_extra: HashSet<u64> = ckpt_applied_batches
            .get(&peer_id)
            .map(|v| v.iter().map(|&(s, _, _)| s).collect())
            .unwrap_or_default();
        let ckpt_l = ckpt_lan_watermarks
            .get(&peer_id)
            .and_then(|&v| u64::try_from(v).ok())
            .unwrap_or(0);
        let loc_c = local_contiguous.get(&peer_id).copied().unwrap_or(0);
        let loc_c_max_op = local_contiguous_max_op.get(&peer_id).copied().unwrap_or(0);
        let batch_covered = |seq: u64| -> bool {
            seq <= ckpt_b
                || ckpt_extra.contains(&seq)
                || local_batch_op_seq
                    .get(&(peer_id.clone(), seq))
                    .is_some_and(|&op_seq| op_seq > 0 && op_seq <= ckpt_l)
                || (seq <= loc_c && loc_c_max_op > 0 && loc_c_max_op <= ckpt_l)
        };

        if loc_c > ckpt_b {
            for needed in (ckpt_b + 1)..=loc_c {
                if !batch_covered(needed) {
                    return Ok(Some(StaleCheckpointPeer {
                        peer_node_id: peer_id,
                        local_watermark: loc_c,
                        checkpoint_watermark: ckpt_b,
                    }));
                }
            }
        }
        if let Some(extras) = local_extra_batches.get(&peer_id) {
            for &seq in extras {
                if !batch_covered(seq) {
                    return Ok(Some(StaleCheckpointPeer {
                        peer_node_id: peer_id,
                        local_watermark: seq,
                        checkpoint_watermark: ckpt_b,
                    }));
                }
            }
        }
        if let Some(&loc_l) = local_max_lan.get(&peer_id)
            && loc_l > ckpt_l
        {
            return Ok(Some(StaleCheckpointPeer {
                peer_node_id: peer_id,
                local_watermark: loc_l,
                checkpoint_watermark: ckpt_l,
            }));
        }
    }

    Ok(None)
}

/// Lists all out-of-order applied BYO batches `(batch_seq, min_op_seq, max_op_seq)`
/// (`batch_seq > last_batch_seq`) per remote peer for embedding in checkpoints so out-of-order
/// Syncthing batches preserve batch coverage AND exact op-seq ranges across LAN/BYO sync.
pub(in crate::sync_bridge) fn list_out_of_order_applied_batches_on_conn(
    conn: &Connection,
) -> Result<BTreeMap<String, Vec<AppliedBatchRange>>, StorageError> {
    let mut out: BTreeMap<String, Vec<(u64, i64, i64)>> = BTreeMap::new();
    if !has_sync_v4_tables(conn)? {
        return Ok(out);
    }
    super::super::schema_v4::ensure_sync_v4_extensions(conn)?;
    let local_node = catalog::get_meta(conn, "local_node_id")?;
    let mut stmt = conn.prepare(
        "SELECT b.node_id, b.batch_seq, b.min_op_seq, b.max_op_seq
         FROM _skra_sync_applied_batches b
         WHERE b.node_id != ?1
           AND b.batch_seq > COALESCE(
               (SELECT p.last_batch_seq FROM _skra_sync_peers p WHERE p.node_id = b.node_id),
               0
           )
         ORDER BY b.node_id ASC, b.batch_seq ASC",
    )?;
    let mut rows = stmt.query(params![local_node])?;
    while let Some(r) = rows.next()? {
        let n: String = r.get(0)?;
        let s: i64 = r.get(1)?;
        let min_op: i64 = r.get(2)?;
        let max_op: i64 = r.get(3)?;
        if let Ok(u) = u64::try_from(s)
            && u > 0
        {
            out.entry(n)
                .or_default()
                .push((u, min_op.max(0), max_op.max(0)));
        }
    }
    Ok(out)
}

/// Restores out-of-order applied BYO batch markers `(batch_seq, min_op_seq, max_op_seq)` from
/// a checkpoint into `_skra_sync_applied_batches`.
pub(in crate::sync_bridge) fn restore_applied_batches_on_conn(
    conn: &Connection,
    applied: &BTreeMap<String, Vec<(u64, i64, i64)>>,
) -> Result<(), StorageError> {
    if applied.is_empty() || !has_sync_v4_tables(conn)? {
        return Ok(());
    }
    super::super::schema_v4::ensure_sync_v4_extensions(conn)?;
    let local_node = catalog::get_meta(conn, "local_node_id")?;
    let ts = now_ms();
    for (node_s, seqs) in applied {
        if node_s == &local_node {
            continue;
        }
        for &(seq, min_op, max_op) in seqs {
            if seq == 0 {
                continue;
            }
            let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
            conn.execute(
                "INSERT INTO _skra_sync_applied_batches(
                    node_id, batch_seq, applied_at, min_op_seq, max_op_seq
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(node_id, batch_seq) DO UPDATE SET
                    min_op_seq = CASE
                        WHEN min_op_seq > 0 AND excluded.min_op_seq > 0
                            THEN MIN(min_op_seq, excluded.min_op_seq)
                        ELSE MAX(min_op_seq, excluded.min_op_seq)
                    END,
                    max_op_seq = MAX(max_op_seq, excluded.max_op_seq)",
                params![node_s, seq_i64, ts, min_op.max(0), max_op.max(0)],
            )?;
        }
    }
    Ok(())
}

pub(in crate::sync_bridge) fn mark_batch_applied_with_op_range_on_conn(
    conn: &Connection,
    peer_node_id: &str,
    batch_seq: u64,
    min_op_seq: i64,
    max_op_seq: i64,
) -> Result<(), StorageError> {
    super::super::schema_v4::ensure_sync_v4_extensions(conn)?;
    let b_i64 = i64::try_from(batch_seq).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO _skra_sync_applied_batches(
            node_id, batch_seq, applied_at, min_op_seq, max_op_seq
         ) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(node_id, batch_seq) DO UPDATE SET
            min_op_seq = CASE
                WHEN min_op_seq > 0 AND excluded.min_op_seq > 0
                    THEN MIN(min_op_seq, excluded.min_op_seq)
                ELSE MAX(min_op_seq, excluded.min_op_seq)
            END,
            max_op_seq = MAX(max_op_seq, excluded.max_op_seq)",
        params![
            peer_node_id,
            b_i64,
            now_ms(),
            min_op_seq.max(0),
            max_op_seq.max(0),
        ],
    )?;
    Ok(())
}

pub(in crate::sync_bridge) fn record_contiguous_batch_max_op_seq_on_conn(
    conn: &Connection,
    peer_node_id: &str,
    contiguous_batch_seq: u64,
) -> Result<i64, StorageError> {
    if contiguous_batch_seq == 0 || !has_sync_v4_tables(conn)? {
        return Ok(0);
    }
    super::super::schema_v4::ensure_sync_v4_extensions(conn)?;
    let b_i64 = i64::try_from(contiguous_batch_seq).unwrap_or(i64::MAX);
    let max_seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(max_op_seq), 0)
         FROM _skra_sync_applied_batches
         WHERE node_id = ?1 AND batch_seq <= ?2",
        params![peer_node_id, b_i64],
        |r| r.get(0),
    )?;
    let tail_seq: i64 = conn
        .query_row(
            "SELECT COALESCE(max_op_seq, 0)
             FROM _skra_sync_applied_batches
             WHERE node_id = ?1 AND batch_seq = ?2",
            params![peer_node_id, b_i64],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let bound = if tail_seq > 0 {
        max_seq.max(tail_seq)
    } else {
        0
    };
    conn.execute(
        "UPDATE _skra_sync_peers
         SET last_batch_max_op_seq = ?1
         WHERE node_id = ?2",
        params![bound, peer_node_id],
    )?;
    Ok(max_seq)
}

/// Returns all known `(min_op_seq, max_op_seq)` ranges recorded in `_skra_sync_applied_batches`
/// for `peer_node_id` (where `min_op_seq > 0 && max_op_seq >= min_op_seq`) so LAN and BYO sync
/// skip already-absorbed out-of-order batch ops even after checkpoint compaction.
pub(in crate::sync_bridge) fn applied_batch_op_seq_ranges_on_conn(
    conn: &Connection,
    peer_node_id: &str,
) -> Result<Vec<(i64, i64)>, StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT min_op_seq, max_op_seq
         FROM _skra_sync_applied_batches
         WHERE node_id = ?1 AND min_op_seq > 0 AND max_op_seq >= min_op_seq",
    )?;
    let mut rows = stmt.query(params![peer_node_id])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push((r.get(0)?, r.get(1)?));
    }
    Ok(out)
}

/// Lists known `last_batch_max_op_seq` upper bounds per peer (plus this replica's own highest
/// pushed `op_seq` across pushed batches) for embedding in checkpoints so checkpoint-bootstrapped
/// replicas retain hybrid LAN+BYO coverage proof for their contiguous batch prefix.
pub(in crate::sync_bridge) fn list_peer_batch_max_op_seqs_on_conn(
    conn: &Connection,
) -> Result<BTreeMap<String, i64>, StorageError> {
    let mut out = BTreeMap::new();
    if !has_sync_v4_tables(conn)? {
        return Ok(out);
    }
    super::super::schema_v4::ensure_sync_v4_extensions(conn)?;
    let mut stmt = conn.prepare(
        "SELECT node_id, last_batch_max_op_seq
         FROM _skra_sync_peers
         WHERE last_batch_seq > 0 AND last_batch_max_op_seq > 0",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let n: String = r.get(0)?;
        let m: i64 = r.get(1)?;
        if m > 0 {
            out.insert(n, m);
        }
    }
    let local_node = catalog::get_meta(conn, "local_node_id")?;
    let local_pushed_op: Option<i64> = conn.query_row(
        "SELECT MAX(op_seq) FROM _skra_oplog WHERE synced_batch IS NOT NULL",
        [],
        |r| r.get(0),
    )?;
    if let Some(m) = local_pushed_op
        && m > 0
    {
        out.insert(local_node, m);
    }
    Ok(out)
}

/// Restores `last_batch_max_op_seq` bounds from a checkpoint into `_skra_sync_peers`.
pub(in crate::sync_bridge) fn restore_peer_batch_max_op_seqs_on_conn(
    conn: &Connection,
    bounds: &BTreeMap<String, i64>,
) -> Result<(), StorageError> {
    if bounds.is_empty() || !has_sync_v4_tables(conn)? {
        return Ok(());
    }
    super::super::schema_v4::ensure_sync_v4_extensions(conn)?;
    let local_node = catalog::get_meta(conn, "local_node_id")?;
    for (node_s, &m) in bounds {
        if node_s == &local_node || m <= 0 {
            continue;
        }
        conn.execute(
            "UPDATE _skra_sync_peers
             SET last_batch_max_op_seq = MAX(last_batch_max_op_seq, ?1)
             WHERE node_id = ?2 AND last_batch_seq > 0",
            params![m, node_s],
        )?;
    }
    Ok(())
}

/// Collapses any newly-contiguous applied BYO batch runs in `_skra_sync_applied_batches` into
/// `_skra_sync_peers` (`last_batch_seq`, `last_batch_max_op_seq`, and `last_lan_op_seq`).
pub(in crate::sync_bridge) fn collapse_contiguous_applied_batches_on_conn(
    conn: &Connection,
) -> Result<(), StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(());
    }
    super::super::schema_v4::ensure_sync_v4_extensions(conn)?;
    let local_node = catalog::get_meta(conn, "local_node_id")?;
    let peers = load_saved_peers(conn)?;
    let applied = load_saved_applied_batches(conn)?;

    let mut cur_wm: HashMap<String, u64> = HashMap::new();
    for p in &peers {
        if p.node_id != local_node {
            cur_wm.insert(
                p.node_id.clone(),
                u64::try_from(p.last_batch_seq).unwrap_or(0),
            );
        }
    }
    let mut by_peer: HashMap<String, HashMap<u64, i64>> = HashMap::new();
    for b in &applied {
        if b.node_id == local_node {
            continue;
        }
        if let Ok(seq) = u64::try_from(b.batch_seq)
            && seq > 0
        {
            by_peer
                .entry(b.node_id.clone())
                .or_default()
                .entry(seq)
                .and_modify(|m| *m = (*m).max(b.max_op_seq))
                .or_insert(b.max_op_seq);
            cur_wm.entry(b.node_id.clone()).or_insert(0);
        }
    }

    let ts = now_ms();
    for (peer_id, prev_wm) in cur_wm {
        let Some(batches) = by_peer.get(&peer_id) else {
            continue;
        };
        let mut next_wm = prev_wm;
        while let Some(cand) = next_wm.checked_add(1) {
            if batches.contains_key(&cand) {
                next_wm = cand;
            } else {
                break;
            }
        }
        if next_wm > prev_wm {
            let next_i64 = i64::try_from(next_wm).unwrap_or(i64::MAX);
            let max_op_up_to: i64 = conn.query_row(
                "SELECT COALESCE(MAX(max_op_seq), 0)
                 FROM _skra_sync_applied_batches
                 WHERE node_id = ?1 AND batch_seq <= ?2",
                params![peer_id, next_i64],
                |r| r.get(0),
            )?;
            let tail_max_op = batches.get(&next_wm).copied().unwrap_or(0);
            let next_batch_max_op = if tail_max_op > 0 {
                max_op_up_to.max(tail_max_op)
            } else {
                0
            };
            conn.execute(
                "INSERT INTO _skra_sync_peers(
                    node_id, last_batch_seq, last_batch_max_op_seq, last_lan_op_seq,
                    last_hlc_phys_ms, last_hlc_counter, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, 0, 0, ?5)
                 ON CONFLICT(node_id) DO UPDATE SET
                    last_batch_seq        = excluded.last_batch_seq,
                    last_batch_max_op_seq = excluded.last_batch_max_op_seq,
                    last_lan_op_seq       = MAX(last_lan_op_seq, excluded.last_lan_op_seq),
                    updated_at            = excluded.updated_at",
                params![peer_id, next_i64, next_batch_max_op, max_op_up_to, ts],
            )?;
        }
    }
    Ok(())
}

/// Restores LAN-P2P peer op-seq watermarks (`node_id -> last_lan_op_seq`) into `_skra_sync_peers`
/// so post-checkpoint LAN sync skips historical ops already captured in the checkpoint.
pub(in crate::sync_bridge) fn restore_lan_peer_watermarks_on_conn(
    conn: &Connection,
    watermarks: &BTreeMap<String, i64>,
) -> Result<(), StorageError> {
    if watermarks.is_empty() || !has_sync_v4_tables(conn)? {
        return Ok(());
    }
    let ts = now_ms();
    for (node_s, &seq) in watermarks {
        if seq <= 0 {
            continue;
        }
        conn.execute(
            "INSERT INTO _skra_sync_peers(
                node_id, last_batch_seq, last_lan_op_seq, last_hlc_phys_ms, last_hlc_counter, updated_at
             ) VALUES (?1, 0, ?2, 0, 0, ?3)
             ON CONFLICT(node_id) DO UPDATE SET
                last_lan_op_seq = MAX(last_lan_op_seq, excluded.last_lan_op_seq),
                updated_at      = excluded.updated_at",
            params![node_s, seq, ts],
        )?;
    }
    Ok(())
}

/// Exports all rows from `_skra_cell_issues` for checkpoint serialization.
pub(in crate::sync_bridge) fn list_cell_issues_on_conn(
    conn: &Connection,
) -> Result<Vec<CellIssueEntry>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT issue_id, table_id, record_id, column_id, raw_value_json,
                issue_kind, severity, details_json, created_at
         FROM _skra_cell_issues
         ORDER BY created_at ASC, issue_id ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let iid_b: Vec<u8> = r.get(0)?;
        let tid_b: Vec<u8> = r.get(1)?;
        let rid_b: Vec<u8> = r.get(2)?;
        let cid_b: Vec<u8> = r.get(3)?;
        if let Ok(issue_id) = <[u8; 16]>::try_from(iid_b.as_slice()) {
            out.push(CellIssueEntry {
                issue_id,
                table_id: TableId::from_slice(&tid_b)?,
                record_id: RecordId::from_slice(&rid_b)?,
                column_id: ColumnId::from_slice(&cid_b)?,
                raw_value_json: r.get(4)?,
                issue_kind: r.get(5)?,
                severity: r.get(6)?,
                details_json: r.get(7)?,
                created_at: r.get(8)?,
            });
        }
    }
    Ok(out)
}

/// Restores `_skra_cell_issues` entries whose owning `(table_id, column_id)` exist in the
/// target catalog, deduplicating by `(table_id, record_id, column_id, issue_kind)`.
pub(in crate::sync_bridge) fn restore_cell_issues_on_conn(
    conn: &Connection,
    entries: &[CellIssueEntry],
) -> Result<(), StorageError> {
    if entries.is_empty() {
        return Ok(());
    }
    let cat = catalog::load_catalog(conn)?;
    let existing_cols: HashSet<(TableId, ColumnId)> =
        cat.columns.iter().map(|c| (c.table_id, c.id)).collect();
    for e in entries {
        if !existing_cols.contains(&(e.table_id, e.column_id)) {
            continue;
        }
        let dup: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM _skra_cell_issues
                 WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3 AND issue_kind = ?4
                 LIMIT 1",
                params![
                    e.table_id.as_bytes().as_slice(),
                    e.record_id.as_bytes().as_slice(),
                    e.column_id.as_bytes().as_slice(),
                    e.issue_kind,
                ],
                |r| r.get(0),
            )
            .optional()?;
        if dup.is_some() {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO _skra_cell_issues(
                issue_id, table_id, record_id, column_id, raw_value_json,
                issue_kind, severity, details_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                e.issue_id.as_slice(),
                e.table_id.as_bytes().as_slice(),
                e.record_id.as_bytes().as_slice(),
                e.column_id.as_bytes().as_slice(),
                e.raw_value_json,
                e.issue_kind,
                e.severity,
                e.details_json,
                e.created_at,
            ],
        )?;
    }
    Ok(())
}

pub(super) fn load_saved_peers(conn: &Connection) -> Result<Vec<SavedPeerRow>, StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(Vec::new());
    }
    super::super::schema_v4::ensure_sync_v4_extensions(conn)?;
    let mut stmt = conn.prepare(
        "SELECT node_id, last_batch_seq, last_batch_max_op_seq, last_lan_op_seq,
                last_sent_lan_op_seq, last_hlc_phys_ms, last_hlc_counter, updated_at
         FROM _skra_sync_peers",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(SavedPeerRow {
            node_id: r.get(0)?,
            last_batch_seq: r.get(1)?,
            last_batch_max_op_seq: r.get(2)?,
            last_lan_op_seq: r.get(3)?,
            last_sent_lan_op_seq: r.get(4)?,
            last_hlc_phys_ms: r.get(5)?,
            last_hlc_counter: r.get(6)?,
            updated_at: r.get(7)?,
        });
    }
    Ok(out)
}

/// Monotonically merges saved `_skra_sync_peers` rows (preserving higher BYO batch watermarks
/// AND LAN `last_lan_op_seq` / `last_sent_lan_op_seq` watermarks) into `conn`.
pub(super) fn merge_saved_peers(
    conn: &Connection,
    peers: &[SavedPeerRow],
) -> Result<(), StorageError> {
    for p in peers {
        conn.execute(
            "INSERT INTO _skra_sync_peers(
                node_id, last_batch_seq, last_batch_max_op_seq, last_lan_op_seq,
                last_sent_lan_op_seq, last_hlc_phys_ms, last_hlc_counter, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(node_id) DO UPDATE SET
                last_batch_seq        = MAX(last_batch_seq, excluded.last_batch_seq),
                last_batch_max_op_seq = CASE
                    WHEN excluded.last_batch_seq > last_batch_seq THEN excluded.last_batch_max_op_seq
                    WHEN excluded.last_batch_seq = last_batch_seq THEN MAX(last_batch_max_op_seq, excluded.last_batch_max_op_seq)
                    ELSE last_batch_max_op_seq
                END,
                last_lan_op_seq       = MAX(last_lan_op_seq, excluded.last_lan_op_seq),
                last_sent_lan_op_seq  = MAX(last_sent_lan_op_seq, excluded.last_sent_lan_op_seq),
                last_hlc_phys_ms      = MAX(last_hlc_phys_ms, excluded.last_hlc_phys_ms),
                last_hlc_counter      = CASE
                    WHEN excluded.last_hlc_phys_ms > last_hlc_phys_ms THEN excluded.last_hlc_counter
                    WHEN excluded.last_hlc_phys_ms = last_hlc_phys_ms THEN MAX(last_hlc_counter, excluded.last_hlc_counter)
                    ELSE last_hlc_counter
                END,
                updated_at            = MAX(updated_at, excluded.updated_at)",
            params![
                p.node_id,
                p.last_batch_seq,
                p.last_batch_max_op_seq,
                p.last_lan_op_seq,
                p.last_sent_lan_op_seq,
                p.last_hlc_phys_ms,
                p.last_hlc_counter,
                p.updated_at,
            ],
        )?;
    }
    Ok(())
}

pub(super) fn load_saved_applied_batches(
    conn: &Connection,
) -> Result<Vec<SavedAppliedBatch>, StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(Vec::new());
    }
    super::super::schema_v4::ensure_sync_v4_extensions(conn)?;
    let mut stmt = conn.prepare(
        "SELECT node_id, batch_seq, applied_at, min_op_seq, max_op_seq
         FROM _skra_sync_applied_batches",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(SavedAppliedBatch {
            node_id: r.get(0)?,
            batch_seq: r.get(1)?,
            applied_at: r.get(2)?,
            min_op_seq: r.get(3)?,
            max_op_seq: r.get(4)?,
        });
    }
    Ok(out)
}

pub(super) fn restore_saved_applied_batches(
    conn: &Connection,
    batches: &[SavedAppliedBatch],
) -> Result<(), StorageError> {
    for b in batches {
        conn.execute(
            "INSERT INTO _skra_sync_applied_batches(
                node_id, batch_seq, applied_at, min_op_seq, max_op_seq
             ) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(node_id, batch_seq) DO UPDATE SET
                min_op_seq = CASE
                    WHEN min_op_seq > 0 AND excluded.min_op_seq > 0
                        THEN MIN(min_op_seq, excluded.min_op_seq)
                    ELSE MAX(min_op_seq, excluded.min_op_seq)
                END,
                max_op_seq = MAX(max_op_seq, excluded.max_op_seq)",
            params![
                b.node_id,
                b.batch_seq,
                b.applied_at,
                b.min_op_seq,
                b.max_op_seq
            ],
        )?;
    }
    Ok(())
}
