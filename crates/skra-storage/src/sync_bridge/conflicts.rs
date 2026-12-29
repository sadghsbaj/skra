//! Conflict preservation (`_skra_conflicts`), symmetric Update-vs.-Delete detection,
//! fixed-point transitive soft-delete FK reconciliation, and atomic 1-click conflict resolution.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use skra_model::{
    CellValue, ColumnId, ConflictId, ConflictKind, HlcTimestamp, NodeId, OnDeletePolicy, OpId,
    RecordId, RelationKind, TableId,
};

use super::RemoteApplyOutcome;
use super::schema_v4::{
    load_cell_hlc, load_link_hlc, load_record_hlc, upsert_cell_hlc, upsert_link_hlc,
    upsert_record_hlc,
};
use crate::catalog::{self, now_ms};
use crate::convert::decode_sql_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::schema_ops;

/// Inserts a deduplicated conflict record into `_skra_conflicts`.
#[allow(clippy::too_many_arguments)]
pub(super) fn insert_conflict(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: Option<ColumnId>,
    kind: ConflictKind,
    winner_op_id: OpId,
    loser_op_id: OpId,
    loser_value_json: &str,
    loser_hlc: &HlcTimestamp,
    created_at: i64,
) -> Result<(), StorageError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM _skra_conflicts
            WHERE table_id = ?1 AND record_id = ?2 AND conflict_kind = ?3
              AND winner_op_id = ?4 AND loser_op_id = ?5
         )",
        params![
            table_id.as_bytes().as_slice(),
            record_id.as_bytes().as_slice(),
            kind.as_tag(),
            winner_op_id.as_bytes().as_slice(),
            loser_op_id.as_bytes().as_slice(),
        ],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(());
    }
    let cid = ConflictId::new_v7();
    let hlc_json = serde_json::to_string(loser_hlc)?;
    tx.execute(
        "INSERT INTO _skra_conflicts(
            conflict_id, table_id, record_id, column_id, conflict_kind,
            winner_op_id, loser_op_id, loser_value_json, loser_hlc_json,
            resolved_at, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10)",
        params![
            cid.as_bytes().as_slice(),
            table_id.as_bytes().as_slice(),
            record_id.as_bytes().as_slice(),
            column_id.as_ref().map(|c| c.as_bytes().as_slice()),
            kind.as_tag(),
            winner_op_id.as_bytes().as_slice(),
            loser_op_id.as_bytes().as_slice(),
            loser_value_json,
            hlc_json,
            created_at,
        ],
    )?;
    Ok(())
}

/// Detects concurrent `UpdateVsDelete` conflicts symmetrically when a remote `RecordTombstone`
/// arrives on a record whose cells were edited concurrently by another node (either `cell_hlc >
/// del_op.hlc` OR the cell edit is a local op that `del_op.hlc.node_id` has not yet observed).
pub(super) fn record_update_vs_delete_if_concurrent_cells(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    del_op: &skra_model::SyncOp,
    ts: i64,
    outcome: &mut RemoteApplyOutcome,
) -> Result<(), StorageError> {
    let peer_observed_local_op_seq: i64 = tx
        .query_row(
            "SELECT last_sent_lan_op_seq
             FROM _skra_sync_peers
             WHERE node_id = ?1",
            params![del_op.hlc.node_id.as_str()],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);

    let mut stmt = tx.prepare(
        "SELECT c.column_id, c.hlc_phys_ms, c.hlc_counter, c.hlc_node_id, c.op_id,
                (
                    SELECT o.op_seq FROM _skra_oplog o
                    WHERE o.op_id = c.op_id AND o.synced_batch IS NULL
                    LIMIT 1
                ) AS unpushed_local_op_seq
         FROM _skra_cell_hlc c
         WHERE c.table_id = ?1 AND c.record_id = ?2 AND c.hlc_node_id != ?3",
    )?;
    let mut rows = stmt.query(params![
        table_id.as_bytes().as_slice(),
        record_id.as_bytes().as_slice(),
        del_op.hlc.node_id.as_str(),
    ])?;
    let mut cell_entries = Vec::new();
    while let Some(r) = rows.next()? {
        let col_b: Vec<u8> = r.get(0)?;
        let phys: i64 = r.get(1)?;
        let cnt: i64 = r.get(2)?;
        let node_s: String = r.get(3)?;
        let op_b: Vec<u8> = r.get(4)?;
        let unpushed_local_op_seq: Option<i64> = r.get(5)?;
        if let Some(node_id) = NodeId::new(node_s) {
            let cell_hlc = HlcTimestamp {
                physical_ms: u64::try_from(phys).unwrap_or(0),
                counter: u32::try_from(cnt).unwrap_or(0),
                node_id,
            };
            let unobserved_local = unpushed_local_op_seq
                .is_some_and(|cell_op_seq| cell_op_seq > peer_observed_local_op_seq);
            if cell_hlc > del_op.hlc || unobserved_local {
                cell_entries.push((
                    ColumnId::from_slice(&col_b)?,
                    cell_hlc,
                    OpId::from_slice(&op_b)?,
                ));
            }
        }
    }
    drop(rows);
    drop(stmt);

    let tbl = catalog::load_table(tx, table_id)?;
    let tbl_q = quote_ident(&tbl.physical_name);
    for (cid, cell_hlc, cell_op_id) in cell_entries {
        if let Ok(col) = schema_ops::load_column(tx, table_id, cid)
            && col.field_type.has_physical_column()
        {
            let col_q = quote_ident(&col.physical_name);
            let sql_v: rusqlite::types::Value = tx.query_row(
                &format!("SELECT {col_q} FROM {tbl_q} WHERE _id = ?1"),
                params![record_id.as_bytes().as_slice()],
                |r| r.get(0),
            )?;
            let decoded = decode_sql_value(sql_v, col.field_type, &col.type_config)?;
            insert_conflict(
                tx,
                table_id,
                record_id,
                Some(cid),
                ConflictKind::UpdateVsDelete,
                del_op.op_id,
                cell_op_id,
                &serde_json::to_string(&decoded)?,
                &cell_hlc,
                ts,
            )?;
            outcome.conflicts_recorded += 1;
        }
    }
    Ok(())
}

/// Fixed-point transitive reconciliation ensuring NO active child row points at a soft-deleted
/// parent after a concurrent multi-device merge.
///
/// Updates `touched_tables` and `touched_records` with every mutated child row (preserving FTS5
/// and formula parity), advances `_skra_record_hlc` / `_skra_cell_hlc` / `_skra_link_hlc`
/// monotonically (`max(existing, parent)` so child HLCs never regress!), unlinks M:N links of
/// cascaded children, and logs deduplicated `UpdateVsDelete` conflicts using real `OpId`s.
#[allow(clippy::too_many_lines)]
pub(super) fn reconcile_soft_deleted_fk_targets(
    tx: &Connection,
    touched_tables: &mut HashSet<TableId>,
    touched_records: &mut HashMap<TableId, HashSet<RecordId>>,
    ts: i64,
    outcome: &mut RemoteApplyOutcome,
) -> Result<(), StorageError> {
    if touched_tables.is_empty() {
        return Ok(());
    }
    let rels = catalog::load_all_relations(tx)?;
    let node_s = catalog::get_meta(tx, "local_node_id")?;
    let local_node = NodeId::new(node_s)
        .ok_or_else(|| StorageError::CorruptedCatalog("invalid local_node_id".to_owned()))?;
    let fallback_hlc = HlcTimestamp {
        physical_ms: u64::try_from(ts).unwrap_or(0),
        counter: 0,
        node_id: local_node,
    };

    let active_1ton: Vec<_> = rels
        .iter()
        .filter(|r| {
            r.archived_at.is_none()
                && matches!(
                    r.kind,
                    RelationKind::Reference1ToN | RelationKind::Composition1ToN
                )
        })
        .collect();
    let many_to_many_rels: Vec<_> = rels
        .iter()
        .filter(|r| r.archived_at.is_none() && r.kind == RelationKind::ManyToMany)
        .collect();

    // Run to a fixed point so arbitrary multi-hop cascades (C -> B -> A) settle cleanly!
    let max_rounds = active_1ton.len().saturating_add(2);
    for _ in 0..max_rounds {
        let mut mutated = false;
        for rel in &active_1ton {
            if !touched_tables.contains(&rel.source_table_id)
                && !touched_tables.contains(&rel.target_table_id)
            {
                continue;
            }
            let Ok(src_tbl) = catalog::load_table(tx, rel.source_table_id) else {
                continue;
            };
            let Ok(dst_tbl) = catalog::load_table(tx, rel.target_table_id) else {
                continue;
            };
            if src_tbl.archived_at.is_some() || dst_tbl.archived_at.is_some() {
                continue;
            }
            let Ok(src_col) =
                schema_ops::load_column(tx, rel.source_table_id, rel.source_column_id)
            else {
                continue;
            };
            let sq = quote_ident(&src_tbl.physical_name);
            let dq = quote_ident(&dst_tbl.physical_name);
            let cq = quote_ident(&src_col.physical_name);

            let mut stmt = tx.prepare(&format!(
                "SELECT s._id, s.{cq} FROM {sq} AS s
                 JOIN {dq} AS d ON s.{cq} = d._id
                 WHERE s._deleted_at IS NULL AND d._deleted_at IS NOT NULL"
            ))?;
            let mut rows = stmt.query([])?;
            let mut dangling = Vec::new();
            while let Some(r) = rows.next()? {
                let sid: Vec<u8> = r.get(0)?;
                let pid: Vec<u8> = r.get(1)?;
                dangling.push((RecordId::from_slice(&sid)?, RecordId::from_slice(&pid)?));
            }
            drop(rows);
            drop(stmt);

            for (child_rid, parent_rid) in dangling {
                let (parent_hlc, parent_op_id) =
                    match load_record_hlc(tx, rel.target_table_id, parent_rid)? {
                        Some((_, h, oid)) => (h, oid),
                        None => (
                            fallback_hlc.clone(),
                            OpId::from_bytes(*parent_rid.as_bytes()),
                        ),
                    };
                let existing_child_cell =
                    load_cell_hlc(tx, rel.source_table_id, child_rid, rel.source_column_id)?;
                let child_cell_op = existing_child_cell
                    .as_ref()
                    .map_or_else(|| OpId::from_bytes(*child_rid.as_bytes()), |(_, o)| *o);

                match rel.on_delete {
                    OnDeletePolicy::Cascade => {
                        tx.execute(
                            &format!(
                                "UPDATE {sq} SET _deleted_at = ?1, _updated_at = MAX(_updated_at, ?1) WHERE _id = ?2"
                            ),
                            params![ts, child_rid.as_bytes().as_slice()],
                        )?;
                        let (eff_hlc, eff_op) =
                            match load_record_hlc(tx, rel.source_table_id, child_rid)? {
                                Some((_, eh, eop)) if (&eh, eop) > (&parent_hlc, parent_op_id) => {
                                    (eh, eop)
                                }
                                _ => (parent_hlc.clone(), parent_op_id),
                            };
                        upsert_record_hlc(
                            tx,
                            rel.source_table_id,
                            child_rid,
                            "deleted",
                            &eff_hlc,
                            eff_op,
                        )?;
                        // Soft-unlink any active M:N links attached to the cascaded child row.
                        unlink_mton_links_for_record(
                            tx,
                            &many_to_many_rels,
                            rel.source_table_id,
                            child_rid,
                            ts,
                            &eff_hlc,
                            eff_op,
                            touched_tables,
                            touched_records,
                        )?;
                    }
                    OnDeletePolicy::SetNull | OnDeletePolicy::Restrict => {
                        tx.execute(
                            &format!(
                                "UPDATE {sq} SET {cq} = NULL, _updated_at = MAX(_updated_at, ?1) WHERE _id = ?2"
                            ),
                            params![ts, child_rid.as_bytes().as_slice()],
                        )?;
                        let (eff_hlc, eff_op) = match existing_child_cell {
                            Some((eh, eop)) if (&eh, eop) > (&parent_hlc, parent_op_id) => {
                                (eh, eop)
                            }
                            _ => (parent_hlc.clone(), parent_op_id),
                        };
                        upsert_cell_hlc(
                            tx,
                            rel.source_table_id,
                            child_rid,
                            rel.source_column_id,
                            &eff_hlc,
                            eff_op,
                        )?;
                    }
                }

                touched_tables.insert(rel.source_table_id);
                touched_records
                    .entry(rel.source_table_id)
                    .or_default()
                    .insert(child_rid);
                mutated = true;

                insert_conflict(
                    tx,
                    rel.source_table_id,
                    child_rid,
                    Some(rel.source_column_id),
                    ConflictKind::UpdateVsDelete,
                    parent_op_id,
                    child_cell_op,
                    &serde_json::to_string(&CellValue::Relation(parent_rid))?,
                    &parent_hlc,
                    ts,
                )?;
                outcome.conflicts_recorded += 1;
            }
        }
        if !mutated {
            break;
        }
    }

    // Clean up any active M:N links whose source or target record remains soft-deleted after
    // Phase 2 (e.g., after remote RestoreTable/RestoreColumn or concurrent RecordTombstone +
    // RelationLink), without emitting spurious local `_skra_oplog` entries.
    for rel in &many_to_many_rels {
        if !touched_tables.contains(&rel.source_table_id)
            && !touched_tables.contains(&rel.target_table_id)
        {
            continue;
        }
        let Some(ref jname) = rel.join_table_name else {
            continue;
        };
        let Ok(src_tbl) = catalog::load_table(tx, rel.source_table_id) else {
            continue;
        };
        let Ok(dst_tbl) = catalog::load_table(tx, rel.target_table_id) else {
            continue;
        };
        if src_tbl.archived_at.is_some() || dst_tbl.archived_at.is_some() {
            continue;
        }
        let jq = quote_ident(jname);
        let sq = quote_ident(&src_tbl.physical_name);
        let dq = quote_ident(&dst_tbl.physical_name);
        let mut stmt = tx.prepare(&format!(
            "SELECT j._source_id, j._target_id FROM {jq} AS j
             WHERE j._deleted_at IS NULL
               AND (
                   NOT EXISTS (SELECT 1 FROM {sq} WHERE _id = j._source_id AND _deleted_at IS NULL)
                   OR NOT EXISTS (SELECT 1 FROM {dq} WHERE _id = j._target_id AND _deleted_at IS NULL)
               )"
        ))?;
        let mut rows = stmt.query([])?;
        let mut stale = Vec::new();
        while let Some(r) = rows.next()? {
            let sb: Vec<u8> = r.get(0)?;
            let tb: Vec<u8> = r.get(1)?;
            stale.push((RecordId::from_slice(&sb)?, RecordId::from_slice(&tb)?));
        }
        drop(rows);
        drop(stmt);

        for (src, dst) in stale {
            tx.execute(
                &format!(
                    "UPDATE {jq} SET _deleted_at = ?1 WHERE _source_id = ?2 AND _target_id = ?3"
                ),
                params![ts, src.as_bytes().as_slice(), dst.as_bytes().as_slice()],
            )?;
            let src_del = load_record_hlc(tx, rel.source_table_id, src)?
                .filter(|(st, _, _)| st == "deleted")
                .map(|(_, h, oid)| (h, oid));
            let dst_del = load_record_hlc(tx, rel.target_table_id, dst)?
                .filter(|(st, _, _)| st == "deleted")
                .map(|(_, h, oid)| (h, oid));
            let (del_hlc, del_op) = match (src_del, dst_del) {
                (Some((sh, so)), Some((dh, doid))) => {
                    if (&sh, so) >= (&dh, doid) {
                        (sh, so)
                    } else {
                        (dh, doid)
                    }
                }
                (Some(s), None) => s,
                (None, Some(d)) => d,
                (None, None) => (fallback_hlc.clone(), OpId::from_bytes(*src.as_bytes())),
            };
            let (eff_hlc, eff_op) = match load_link_hlc(tx, rel.id, src, dst)? {
                Some((_, _, eh, eop)) if (&eh, eop) > (&del_hlc, del_op) => (eh, eop),
                _ => (del_hlc, del_op),
            };
            upsert_link_hlc(tx, rel.id, src, dst, false, 0, &eff_hlc, eff_op)?;
            touched_tables.insert(rel.source_table_id);
            touched_tables.insert(rel.target_table_id);
            touched_records
                .entry(rel.source_table_id)
                .or_default()
                .insert(src);
            touched_records
                .entry(rel.target_table_id)
                .or_default()
                .insert(dst);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn unlink_mton_links_for_record(
    tx: &Connection,
    mton_rels: &[&skra_model::RelationDef],
    table_id: TableId,
    record_id: RecordId,
    ts: i64,
    hlc: &HlcTimestamp,
    op_id: OpId,
    touched_tables: &mut HashSet<TableId>,
    touched_records: &mut HashMap<TableId, HashSet<RecordId>>,
) -> Result<(), StorageError> {
    for rel in mton_rels {
        let Some(ref jname) = rel.join_table_name else {
            continue;
        };
        if rel.source_table_id != table_id && rel.target_table_id != table_id {
            continue;
        }
        let jq = quote_ident(jname);
        let mut stmt = tx.prepare(&format!(
            "SELECT _source_id, _target_id FROM {jq}
             WHERE _deleted_at IS NULL AND (_source_id = ?1 OR _target_id = ?1)"
        ))?;
        let mut rows = stmt.query(params![record_id.as_bytes().as_slice()])?;
        let mut pairs = Vec::new();
        while let Some(r) = rows.next()? {
            let sb: Vec<u8> = r.get(0)?;
            let tb: Vec<u8> = r.get(1)?;
            pairs.push((RecordId::from_slice(&sb)?, RecordId::from_slice(&tb)?));
        }
        drop(rows);
        drop(stmt);

        for (src, dst) in pairs {
            tx.execute(
                &format!(
                    "UPDATE {jq} SET _deleted_at = ?1 WHERE _source_id = ?2 AND _target_id = ?3"
                ),
                params![ts, src.as_bytes().as_slice(), dst.as_bytes().as_slice()],
            )?;
            let (eff_hlc, eff_op) = match load_link_hlc(tx, rel.id, src, dst)? {
                Some((_, _, eh, eop)) if (&eh, eop) > (hlc, op_id) => (eh, eop),
                _ => (hlc.clone(), op_id),
            };
            upsert_link_hlc(tx, rel.id, src, dst, false, 0, &eff_hlc, eff_op)?;
            touched_tables.insert(rel.source_table_id);
            touched_tables.insert(rel.target_table_id);
            touched_records
                .entry(rel.source_table_id)
                .or_default()
                .insert(src);
            touched_records
                .entry(rel.target_table_id)
                .or_default()
                .insert(dst);
        }
    }
    Ok(())
}

/// Clears only quarantine cell issues (`type_conversion`, `unique`), preserving any active
/// soft validation warnings on the cell.
fn clear_quarantine_cell_issues(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
) -> Result<(), StorageError> {
    tx.execute(
        "DELETE FROM _skra_cell_issues
         WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3
           AND severity = 'quarantine'
           AND issue_kind IN ('type_conversion', 'unique')",
        params![
            table_id.as_bytes().as_slice(),
            record_id.as_bytes().as_slice(),
            column_id.as_bytes().as_slice(),
        ],
    )?;
    Ok(())
}

/// Resolves an open conflict atomically inside a single `BEGIN IMMEDIATE` transaction by
/// keeping the current winner or restoring the preserved loser.
#[allow(clippy::type_complexity)]
pub(super) fn resolve_conflict_inner(
    conn: &mut Connection,
    conflict_id: ConflictId,
    restore_loser: bool,
) -> Result<(), StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row: Option<(
        Vec<u8>,
        Vec<u8>,
        Option<Vec<u8>>,
        String,
        String,
        Option<i64>,
    )> = tx
        .query_row(
            "SELECT table_id, record_id, column_id, conflict_kind, loser_value_json, resolved_at
             FROM _skra_conflicts
             WHERE conflict_id = ?1",
            params![conflict_id.as_bytes().as_slice()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;

    let Some((tbl_b, rec_b, col_b, kind_s, loser_json, resolved_at)) = row else {
        return Err(StorageError::InvalidState {
            code: "conflict_not_found",
        });
    };
    if resolved_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "conflict_already_resolved",
        });
    }

    let table_id = TableId::from_slice(&tbl_b)?;
    let record_id = RecordId::from_slice(&rec_b)?;
    let col_id = col_b.as_deref().map(ColumnId::from_slice).transpose()?;
    let kind = ConflictKind::from_tag(&kind_s).ok_or_else(|| {
        StorageError::CorruptedCatalog(format!("unknown conflict_kind `{kind_s}`"))
    })?;

    if kind == ConflictKind::Schema {
        if restore_loser {
            let Some(cid) = col_id else {
                return Err(StorageError::InvalidState {
                    code: "schema_conflict_not_restorable",
                });
            };
            let loser_val: CellValue =
                serde_json::from_str(&loser_json).map_err(|_| StorageError::InvalidState {
                    code: "schema_conflict_not_restorable",
                })?;
            let mut patch = BTreeMap::new();
            patch.insert(cid, loser_val);
            let _ = crate::records::update_record_in_tx(&tx, table_id, record_id, &patch)?;
            clear_quarantine_cell_issues(&tx, table_id, record_id, cid)?;
        } else if let Some(cid) = col_id {
            clear_quarantine_cell_issues(&tx, table_id, record_id, cid)?;
        }
        tx.execute(
            "UPDATE _skra_conflicts SET resolved_at = ?1 WHERE conflict_id = ?2",
            params![now_ms(), conflict_id.as_bytes().as_slice()],
        )?;
        tx.commit()?;
        return Ok(());
    }

    if restore_loser {
        let loser_patch: Option<BTreeMap<ColumnId, CellValue>> = if let Some(cid) = col_id {
            let loser_val: CellValue = serde_json::from_str(&loser_json)?;
            let mut patch = BTreeMap::new();
            patch.insert(cid, loser_val);
            Some(patch)
        } else {
            None
        };

        let is_deleted = crate::records::get_record(&tx, table_id, record_id, true)?
            .is_some_and(|r| r.deleted_at.is_some());

        if is_deleted {
            if kind == ConflictKind::UpdateVsDelete {
                let _ = crate::records::restore_record_in_tx(&tx, table_id, record_id)?;
            } else {
                return Err(StorageError::InvalidState {
                    code: "record_is_soft_deleted",
                });
            }
        }

        if let Some(ref patch) = loser_patch {
            let _ = crate::records::update_record_in_tx(&tx, table_id, record_id, patch)?;
            if let Some(cid) = col_id {
                clear_quarantine_cell_issues(&tx, table_id, record_id, cid)?;
            }
        }
    }

    tx.execute(
        "UPDATE _skra_conflicts SET resolved_at = ?1 WHERE conflict_id = ?2",
        params![now_ms(), conflict_id.as_bytes().as_slice()],
    )?;
    tx.commit()?;
    Ok(())
}
