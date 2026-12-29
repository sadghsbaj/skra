//! Sync shield pre-flight estimators (`estimate_effective_deletions`) and read-only
//! status/conflict inspection helpers for `sync_bridge`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use rusqlite::{Connection, params};
use skra_model::{
    ColumnId, ConflictId, ConflictKind, HlcTimestamp, NodeId, OnDeletePolicy, OpId, RecordId,
    RelationDef, RelationKind, SchemaOp, SyncConflict, SyncOp, SyncOpKind, SyncStatusSummary,
    TableId,
};

use super::schema_v4::{
    has_sync_v4_tables, hlc_op_wins, is_op_applied, load_record_hlc, load_schema_hlc,
};
use crate::bundle::detect_cloud_sync_folder;
use crate::catalog;
use crate::ddl::quote_ident;
use crate::error::StorageError;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TableLifecycle {
    Archived,
    Purged,
    Restored,
}

/// Estimates the exact number of currently active local rows per table that `incoming_ops`
/// would newly delete (including `RecordTombstone`, net `SchemaOp::ArchiveTable`/`PurgeTable`,
/// and transitive `OnDeletePolicy::Cascade` children, while excluding already-applied ops,
/// already-deleted local rows, and tombstones/archives already superseded by newer local HLCs).
#[allow(clippy::too_many_lines)]
pub(super) fn estimate_effective_deletions_on_conn(
    conn: &Connection,
    incoming_ops: &[SyncOp],
) -> Result<HashMap<TableId, u64>, StorageError> {
    let has_v4 = has_sync_v4_tables(conn)?;
    let mut latest_rec_op: HashMap<(TableId, RecordId), (SyncOpKind, &HlcTimestamp, OpId)> =
        HashMap::new();
    let mut latest_table_lifecycle: HashMap<TableId, (TableLifecycle, &HlcTimestamp, OpId)> =
        HashMap::new();

    for op in incoming_ops {
        if has_v4 && is_op_applied(conn, op.op_id)? {
            continue;
        }
        match op.kind {
            SyncOpKind::RecordTombstone | SyncOpKind::RecordRestore => {
                if let (Some(tid), Some(rid)) = (op.target_table, op.target_record) {
                    latest_rec_op
                        .entry((tid, rid))
                        .and_modify(|e| {
                            if (&op.hlc, op.op_id) > (e.1, e.2) {
                                *e = (op.kind, &op.hlc, op.op_id);
                            }
                        })
                        .or_insert((op.kind, &op.hlc, op.op_id));
                }
            }
            SyncOpKind::SchemaOp => {
                if let Ok(schema_op) = serde_json::from_str::<SchemaOp>(&op.payload_json) {
                    let entry_opt = match schema_op {
                        SchemaOp::ArchiveTable { table_id } => {
                            Some((table_id, TableLifecycle::Archived))
                        }
                        SchemaOp::PurgeTable { table_id, .. } => {
                            Some((table_id, TableLifecycle::Purged))
                        }
                        SchemaOp::RestoreTable { table_id } => {
                            Some((table_id, TableLifecycle::Restored))
                        }
                        _ => None,
                    };
                    if let Some((tid, lifecycle)) = entry_opt {
                        latest_table_lifecycle
                            .entry(tid)
                            .and_modify(|e| {
                                if (&op.hlc, op.op_id) > (e.1, e.2) {
                                    *e = (lifecycle, &op.hlc, op.op_id);
                                }
                            })
                            .or_insert((lifecycle, &op.hlc, op.op_id));
                    }
                }
            }
            _ => {}
        }
    }

    let mut deleted_by_table: HashMap<TableId, HashSet<RecordId>> = HashMap::new();
    for ((tid, rid), (kind, hlc, op_id)) in latest_rec_op {
        if kind != SyncOpKind::RecordTombstone {
            continue;
        }
        if has_v4
            && let Some((_, prev_hlc, prev_op)) = load_record_hlc(conn, tid, rid)?
            && !hlc_op_wins(hlc, op_id, &prev_hlc, prev_op)
        {
            continue;
        }
        let Ok(tbl) = catalog::load_table(conn, tid) else {
            continue;
        };
        if tbl.archived_at.is_some() {
            continue;
        }
        let q = quote_ident(&tbl.physical_name);
        let is_active: bool = conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {q} WHERE _id = ?1 AND _deleted_at IS NULL)"),
            params![rid.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        if is_active {
            deleted_by_table.entry(tid).or_default().insert(rid);
        }
    }

    // Expand transitive 1:N Cascade children via a frontier worklist so deleting 1 parent with
    // 1,000 cascaded children cannot bypass Shield #2 and already-visited parents are never
    // re-queried.
    let rels = catalog::load_all_relations(conn)?;
    let mut cascade_by_target: HashMap<TableId, Vec<&RelationDef>> = HashMap::new();
    for rel in &rels {
        if rel.archived_at.is_none()
            && rel.on_delete == OnDeletePolicy::Cascade
            && matches!(
                rel.kind,
                RelationKind::Reference1ToN | RelationKind::Composition1ToN
            )
        {
            cascade_by_target
                .entry(rel.target_table_id)
                .or_default()
                .push(rel);
        }
    }

    let mut frontier: HashMap<TableId, Vec<RecordId>> = deleted_by_table
        .iter()
        .map(|(&tid, set)| (tid, set.iter().copied().collect()))
        .collect();

    while !frontier.is_empty() {
        let current = std::mem::take(&mut frontier);
        for (parent_tid, parent_rids) in current {
            let Some(child_rels) = cascade_by_target.get(&parent_tid) else {
                continue;
            };
            for rel in child_rels {
                let Ok(src_tbl) = catalog::load_table(conn, rel.source_table_id) else {
                    continue;
                };
                if src_tbl.archived_at.is_some() {
                    continue;
                }
                let Ok(src_col) =
                    crate::schema_ops::load_column(conn, rel.source_table_id, rel.source_column_id)
                else {
                    continue;
                };
                let sq = quote_ident(&src_tbl.physical_name);
                let cq = quote_ident(&src_col.physical_name);
                let mut stmt = conn.prepare(&format!(
                    "SELECT _id FROM {sq} WHERE _deleted_at IS NULL AND {cq} = ?1"
                ))?;
                for pid in &parent_rids {
                    let mut rows = stmt.query(params![pid.as_bytes().as_slice()])?;
                    while let Some(r) = rows.next()? {
                        let cb: Vec<u8> = r.get(0)?;
                        let crid = RecordId::from_slice(&cb)?;
                        if deleted_by_table
                            .entry(rel.source_table_id)
                            .or_default()
                            .insert(crid)
                        {
                            frontier.entry(rel.source_table_id).or_default().push(crid);
                        }
                    }
                }
            }
        }
    }

    let mut out: HashMap<TableId, u64> = deleted_by_table
        .into_iter()
        .map(|(tid, set)| (tid, u64::try_from(set.len()).unwrap_or(0)))
        .collect();

    // Count full active rows of any active table whose net batch lifecycle is Archived or Purged.
    for (tid, (lifecycle, hlc, op_id)) in latest_table_lifecycle {
        match lifecycle {
            TableLifecycle::Restored => continue,
            TableLifecycle::Archived => {
                if has_v4
                    && let Some((prev_hlc, prev_op)) =
                        load_schema_hlc(conn, "table", tid.as_bytes(), "archived_at")?
                    && !hlc_op_wins(hlc, op_id, &prev_hlc, prev_op)
                {
                    continue;
                }
            }
            TableLifecycle::Purged => {}
        }
        if let Ok(tbl) = catalog::load_table(conn, tid)
            && tbl.archived_at.is_none()
        {
            let q = quote_ident(&tbl.physical_name);
            let cnt: i64 = conn.query_row(
                &format!("SELECT COUNT(*) FROM {q} WHERE _deleted_at IS NULL"),
                [],
                |r| r.get(0),
            )?;
            let active_cnt = u64::try_from(cnt).unwrap_or(0);
            if active_cnt > 0 {
                out.insert(tid, active_cnt);
            }
        }
    }

    Ok(out)
}

pub(super) fn sync_status_on_conn(
    conn: &Connection,
    root: &Path,
) -> Result<SyncStatusSummary, StorageError> {
    let node_raw = catalog::get_meta(conn, "local_node_id")?;
    let local_node_id = NodeId::new(node_raw)
        .ok_or_else(|| StorageError::CorruptedCatalog("invalid local_node_id".to_owned()))?;
    let pending_local_ops: i64 = conn.query_row(
        "SELECT COUNT(*) FROM _skra_oplog WHERE synced_batch IS NULL",
        [],
        |r| r.get(0),
    )?;
    let open_conflicts: i64 = conn.query_row(
        "SELECT COUNT(*) FROM _skra_conflicts WHERE resolved_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    let (pending_remote_ops, known_peers, lazy_remote_blobs) = if has_sync_v4_tables(conn)? {
        let p: i64 = conn.query_row("SELECT COUNT(*) FROM _skra_sync_pending", [], |r| r.get(0))?;
        let peers: i64 =
            conn.query_row("SELECT COUNT(*) FROM _skra_sync_peers", [], |r| r.get(0))?;
        let lazy: i64 = conn.query_row(
            "SELECT COUNT(*) FROM _skra_sync_blobs WHERE remote_present = 1 AND local_present = 0",
            [],
            |r| r.get(0),
        )?;
        (p, peers, lazy)
    } else {
        (0, 0, 0)
    };
    Ok(SyncStatusSummary {
        local_node_id,
        pending_local_ops: u64::try_from(pending_local_ops).unwrap_or(0),
        pending_remote_ops: u64::try_from(pending_remote_ops).unwrap_or(0),
        open_conflicts: u64::try_from(open_conflicts).unwrap_or(0),
        known_peers: u64::try_from(known_peers).unwrap_or(0),
        lazy_remote_blobs: u64::try_from(lazy_remote_blobs).unwrap_or(0),
        cloud_folder_warning: detect_cloud_sync_folder(root).is_some(),
    })
}

pub(super) fn list_conflicts_on_conn(
    conn: &Connection,
    include_resolved: bool,
) -> Result<Vec<SyncConflict>, StorageError> {
    let sql = if include_resolved {
        "SELECT conflict_id, table_id, record_id, column_id, conflict_kind,
                winner_op_id, loser_op_id, loser_value_json, loser_hlc_json,
                resolved_at, created_at
         FROM _skra_conflicts
         ORDER BY created_at DESC"
    } else {
        "SELECT conflict_id, table_id, record_id, column_id, conflict_kind,
                winner_op_id, loser_op_id, loser_value_json, loser_hlc_json,
                resolved_at, created_at
         FROM _skra_conflicts
         WHERE resolved_at IS NULL
         ORDER BY created_at DESC"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let cid_b: Vec<u8> = r.get(0)?;
        let tid_b: Vec<u8> = r.get(1)?;
        let rid_b: Vec<u8> = r.get(2)?;
        let col_b: Option<Vec<u8>> = r.get(3)?;
        let kind_s: String = r.get(4)?;
        let win_b: Vec<u8> = r.get(5)?;
        let lose_b: Vec<u8> = r.get(6)?;
        let loser_value_json: String = r.get(7)?;
        let loser_hlc_json: String = r.get(8)?;
        let resolved_at: Option<i64> = r.get(9)?;
        let created_at: i64 = r.get(10)?;

        let kind = ConflictKind::from_tag(&kind_s).ok_or_else(|| {
            StorageError::CorruptedCatalog(format!("unknown conflict_kind `{kind_s}`"))
        })?;
        let loser_hlc: HlcTimestamp = serde_json::from_str(&loser_hlc_json)?;
        out.push(SyncConflict {
            id: ConflictId::from_slice(&cid_b)?,
            table_id: TableId::from_slice(&tid_b)?,
            record_id: RecordId::from_slice(&rid_b)?,
            column_id: col_b.as_deref().map(ColumnId::from_slice).transpose()?,
            kind,
            winner_op_id: OpId::from_slice(&win_b)?,
            loser_op_id: OpId::from_slice(&lose_b)?,
            loser_value_json,
            loser_hlc,
            resolved_at,
            created_at,
        });
    }
    Ok(out)
}
