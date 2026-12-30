//! Deterministic, idempotent, commutative CRDT applicator for remote [`SyncOp`] batches.
//!
//! Coordinates remote `SchemaOp`s (`schema_apply`), data/link CRDT merges, Hard-Unique collision
//! quarantine, Schema-vs.-Data quarantine preservation, fixed-point `_skra_sync_pending` retry,
//! transitive soft-delete FK reconciliation, incremental/batched materialized formula & FTS5
//! refresh, clamped HLC `observe`, and `PRAGMA foreign_key_check == 0`.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use skra_model::{
    CellValue, ConflictKind, Enforcement, FieldType, HlcTimestamp, IssueKind, IssueSeverity,
    NodeId, OpId, RecordId, RelationId, SyncOp, SyncOpKind, TableId,
};

use super::RemoteApplyOutcome;
use super::conflicts::{
    insert_conflict, reconcile_soft_deleted_fk_targets, record_update_vs_delete_if_concurrent_cells,
};
use super::post_apply::{
    quarantine_hard_unique_collisions_before_restore, refresh_formulas_and_fts_after_sync,
    resolve_hard_unique_collision,
};
use super::schema_apply::{SchemaApplyResult, apply_remote_schema_op};
use super::schema_v4::{
    hlc_op_wins, is_entity_purged, is_op_applied, load_cell_hlc, load_link_hlc, load_record_hlc,
    mark_op_applied, upsert_cell_hlc, upsert_link_hlc, upsert_record_hlc,
};
use crate::bundle::BundlePaths;
use crate::catalog::{self, now_ms, now_ms_u64};
use crate::convert::{ConversionResult, convert_cell_value, decode_sql_value, encode_cell_value};
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::schema_ops::{self, count_fk_violations};

/// Hard cap on `_skra_sync_pending` rows so unresolvable/poison ops can never grow unbounded.
const MAX_PENDING_SYNC_OPS: usize = 10_000;

/// Maximum forward physical-clock jump accepted by `observe_local_hlc` (15 minutes) so approving
/// a skewed peer once can never virally poison the local HLC mesh into the far future.
const MAX_SAFE_HLC_OBSERVE_AHEAD_MS: u64 = 15 * 60 * 1_000;

/// Applies a remote batch of [`SyncOp`]s + retries any previously deferred `_skra_sync_pending`
/// ops, guaranteeing zero silent data loss, deterministic convergence, and zero FK violations.
#[allow(clippy::too_many_lines)]
pub(super) fn apply_remote_ops_inner(
    conn: &mut Connection,
    paths: &BundlePaths,
    incoming_ops: &[SyncOp],
) -> Result<RemoteApplyOutcome, StorageError> {
    let mut outcome = RemoteApplyOutcome::default();

    // Load previously deferred pending ops even when `incoming_ops` is empty so pending retries
    // are never starved!
    let pending_ops = load_pending_ops(conn)?;
    if incoming_ops.is_empty() && pending_ops.is_empty() {
        return Ok(outcome);
    }

    let mut all_ops: Vec<SyncOp> = Vec::with_capacity(pending_ops.len() + incoming_ops.len());
    let mut seen_ids: HashSet<OpId> = HashSet::new();
    for op in pending_ops.into_iter().chain(incoming_ops.iter().cloned()) {
        if seen_ids.insert(op.op_id) {
            all_ops.push(op);
        }
    }

    let mut schema_ops: Vec<SyncOp> = Vec::new();
    let mut data_ops: Vec<SyncOp> = Vec::new();
    for op in all_ops {
        if op.kind == SyncOpKind::SchemaOp {
            schema_ops.push(op);
        } else {
            data_ops.push(op);
        }
    }

    schema_ops.sort_by(|a, b| (&a.hlc, a.op_id).cmp(&(&b.hlc, b.op_id)));
    data_ops.sort_by(|a, b| {
        (data_op_phase(a.kind), &a.hlc, a.op_id).cmp(&(data_op_phase(b.kind), &b.hlc, b.op_id))
    });

    let mut max_applied_hlc: Option<HlcTimestamp> = None;
    let mut deferred: Vec<(SyncOp, String)> = Vec::new();
    let mut touched_tables: HashSet<TableId> = HashSet::new();
    let mut touched_records: HashMap<TableId, HashSet<RecordId>> = HashMap::new();
    let mut schema_changed = false;

    // 1. Apply remote SchemaOps in a fixed-point retry loop (resolves same-batch dependencies
    //    like CreateTable -> CreateRelation -> Formula even when sharing equal HLCs!).
    let mut remaining_schema = schema_ops;
    loop {
        if remaining_schema.is_empty() {
            break;
        }
        let mut next_schema = Vec::new();
        let mut progressed = false;
        let mut last_reasons: Vec<String> = Vec::new();

        for op in remaining_schema {
            if is_op_applied(conn, op.op_id)? {
                outcome.skipped_duplicates += 1;
                continue;
            }
            match apply_remote_schema_op(conn, paths, &op)? {
                SchemaApplyResult::Applied {
                    table_id,
                    conflict_logged,
                } => {
                    let ts = now_ms();
                    mark_op_applied(conn, op.op_id, ts)?;
                    delete_pending_op(conn, op.op_id)?;
                    // Fence local Undo/Redo immediately when schema mutates!
                    conn.execute("DELETE FROM _skra_undo_log", [])?;
                    schema_changed = true;
                    if let Some(tid) = table_id {
                        touched_tables.insert(tid);
                    }
                    if conflict_logged {
                        outcome.conflicts_recorded += 1;
                    }
                    record_max_hlc(&mut max_applied_hlc, &op.hlc);
                    crate::schema_v6::append_change_event(conn, &op)?;
                    outcome.applied_ops += 1;
                    progressed = true;
                }
                SchemaApplyResult::Superseded => {
                    mark_op_applied(conn, op.op_id, now_ms())?;
                    delete_pending_op(conn, op.op_id)?;
                    record_max_hlc(&mut max_applied_hlc, &op.hlc);
                    crate::schema_v6::append_change_event(conn, &op)?;
                    outcome.applied_ops += 1;
                    progressed = true;
                }
                SchemaApplyResult::Defer(reason) => {
                    next_schema.push(op);
                    last_reasons.push(reason);
                }
            }
        }

        if !progressed {
            for (op, reason) in next_schema.into_iter().zip(last_reasons) {
                deferred.push((op, reason));
            }
            break;
        }
        remaining_schema = next_schema;
    }

    // 2. Apply all data & link ops inside a single atomic IMMEDIATE transaction (fixed-point loop
    //    handles arbitrary N-hop FK chains cleanly!).
    {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_ms();

        let mut remaining = data_ops;
        let mut batch_tombstone_ops: HashSet<OpId> = HashSet::new();
        loop {
            if remaining.is_empty() {
                break;
            }
            let mut next_pass = Vec::new();
            let mut next_reasons = Vec::new();
            let mut progressed = false;

            for op in remaining {
                if is_op_applied(&tx, op.op_id)? {
                    outcome.skipped_duplicates += 1;
                    continue;
                }
                match apply_single_data_op(
                    &tx,
                    &op,
                    ts,
                    &mut outcome,
                    &mut touched_tables,
                    &mut touched_records,
                    &mut batch_tombstone_ops,
                )? {
                    DataApplyResult::Applied => {
                        mark_op_applied(&tx, op.op_id, ts)?;
                        delete_pending_op(&tx, op.op_id)?;
                        record_max_hlc(&mut max_applied_hlc, &op.hlc);
                        crate::schema_v6::append_change_event(&tx, &op)?;
                        outcome.applied_ops += 1;
                        progressed = true;
                    }
                    DataApplyResult::Defer(reason) => {
                        next_pass.push(op);
                        next_reasons.push(reason);
                    }
                }
            }

            if !progressed {
                for (op, reason) in next_pass.into_iter().zip(next_reasons) {
                    deferred.push((op, reason));
                }
                break;
            }
            remaining = next_pass;
        }

        // Persist still-deferred ops cleanly into `_skra_sync_pending` (bounded to MAX_PENDING_SYNC_OPS).
        for (op, reason) in &deferred {
            upsert_pending_op(&tx, op, reason, ts)?;
        }
        enforce_pending_cap(&tx)?;
        outcome.deferred_ops = u64::try_from(deferred.len()).unwrap_or(0);

        // Transitive soft-delete FK reconciliation (mutates `touched_tables` & `touched_records`!).
        reconcile_soft_deleted_fk_targets(
            &tx,
            &mut touched_tables,
            &mut touched_records,
            ts,
            &mut outcome,
        )?;

        // Refresh materialized formulas, FTS5, and readable views incrementally when safe.
        refresh_formulas_and_fts_after_sync(
            &tx,
            &touched_tables,
            &touched_records,
            schema_changed,
        )?;

        if outcome.applied_ops > 0 {
            tx.execute("DELETE FROM _skra_undo_log", [])?;
        }

        // Advance local HLC via clamped `observe` only from actually applied ops!
        if let Some(ref remote_hlc) = max_applied_hlc {
            observe_local_hlc_clamped(&tx, remote_hlc)?;
        }

        let fk_violations = count_fk_violations(&tx)?;
        if fk_violations > 0 {
            return Err(StorageError::ForeignKeyCheckFailed {
                violations: fk_violations,
            });
        }

        tx.commit()?;
    }

    Ok(outcome)
}

enum DataApplyResult {
    Applied,
    Defer(String),
}

const fn data_op_phase(kind: SyncOpKind) -> u8 {
    match kind {
        SyncOpKind::RecordInsert => 0,
        SyncOpKind::RecordTombstone => 1,
        SyncOpKind::CellSet => 2,
        SyncOpKind::RelationLink => 3,
        SyncOpKind::RelationUnlink => 4,
        SyncOpKind::RecordRestore => 5,
        SyncOpKind::SchemaOp => 6,
    }
}

fn record_max_hlc(slot: &mut Option<HlcTimestamp>, candidate: &HlcTimestamp) {
    if slot.as_ref().is_none_or(|m| candidate > m) {
        *slot = Some(candidate.clone());
    }
}

#[allow(clippy::too_many_lines)]
fn apply_single_data_op(
    tx: &Connection,
    op: &SyncOp,
    ts: i64,
    outcome: &mut RemoteApplyOutcome,
    touched_tables: &mut HashSet<TableId>,
    touched_records: &mut HashMap<TableId, HashSet<RecordId>>,
    batch_tombstone_ops: &mut HashSet<OpId>,
) -> Result<DataApplyResult, StorageError> {
    match op.kind {
        SyncOpKind::RecordInsert => {
            let (Some(tid), Some(rid)) = (op.target_table, op.target_record) else {
                return Err(StorageError::CorruptedCatalog(
                    "RecordInsert missing target_table or target_record".to_owned(),
                ));
            };
            let tbl = match catalog::load_table(tx, tid) {
                Ok(t) => t,
                Err(StorageError::TableNotFound(_)) => {
                    if is_entity_purged(tx, "table", tid.as_bytes())? {
                        return Ok(DataApplyResult::Applied);
                    }
                    return Ok(DataApplyResult::Defer(format!("missing_table:{tid}")));
                }
                Err(e) => return Err(e),
            };
            let payload: serde_json::Value = serde_json::from_str(&op.payload_json)?;
            let created_at = payload
                .get("created_at")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(ts);

            let inserted_new = ensure_record_skeleton(tx, &tbl.physical_name, rid, created_at)?;
            if inserted_new {
                apply_column_defaults_for_new_remote_row(tx, tid, &tbl.physical_name, rid)?;
            }

            let prev = load_record_hlc(tx, tid, rid)?;
            let should_set_active = match prev {
                None => true,
                Some((_, ref prev_hlc, prev_op)) => {
                    hlc_op_wins(&op.hlc, op.op_id, prev_hlc, prev_op)
                }
            };
            let tbl_q = quote_ident(&tbl.physical_name);
            if should_set_active {
                // If an existing row is currently soft-deleted, quarantine Hard-Unique collisions
                // BEFORE reactivating `_deleted_at = NULL` so UNIQUE indexes never abort sync!
                if !inserted_new {
                    let is_deleted: bool = tx.query_row(
                        &format!("SELECT _deleted_at IS NOT NULL FROM {tbl_q} WHERE _id = ?1"),
                        params![rid.as_bytes().as_slice()],
                        |r| r.get(0),
                    )?;
                    if is_deleted {
                        quarantine_hard_unique_collisions_before_restore(
                            tx,
                            tid,
                            &tbl.physical_name,
                            rid,
                            &op.hlc,
                            op.op_id,
                            ts,
                            outcome,
                            touched_records,
                        )?;
                    }
                }
                tx.execute(
                    &format!(
                        "UPDATE {tbl_q}
                         SET _created_at = MIN(_created_at, ?1), _deleted_at = NULL, _updated_at = MAX(_updated_at, ?2)
                         WHERE _id = ?3"
                    ),
                    params![created_at, ts, rid.as_bytes().as_slice()],
                )?;
                upsert_record_hlc(tx, tid, rid, "active", &op.hlc, op.op_id)?;
            } else {
                tx.execute(
                    &format!(
                        "UPDATE {tbl_q} SET _created_at = MIN(_created_at, ?1) WHERE _id = ?2"
                    ),
                    params![created_at, rid.as_bytes().as_slice()],
                )?;
            }
            touched_tables.insert(tid);
            touched_records.entry(tid).or_default().insert(rid);
            Ok(DataApplyResult::Applied)
        }
        SyncOpKind::CellSet => {
            let (Some(tid), Some(rid), Some(cid)) =
                (op.target_table, op.target_record, op.target_column)
            else {
                return Err(StorageError::CorruptedCatalog(
                    "CellSet missing table/record/column".to_owned(),
                ));
            };
            let tbl = match catalog::load_table(tx, tid) {
                Ok(t) => t,
                Err(StorageError::TableNotFound(_)) => {
                    if is_entity_purged(tx, "table", tid.as_bytes())? {
                        return Ok(DataApplyResult::Applied);
                    }
                    return Ok(DataApplyResult::Defer(format!("missing_table:{tid}")));
                }
                Err(e) => return Err(e),
            };
            let col = match schema_ops::load_column(tx, tid, cid) {
                Ok(c) => c,
                Err(StorageError::ColumnNotFound { .. }) => {
                    if is_entity_purged(tx, "column", cid.as_bytes())? {
                        return Ok(DataApplyResult::Applied);
                    }
                    return Ok(DataApplyResult::Defer(format!("missing_column:{cid}")));
                }
                Err(e) => return Err(e),
            };
            if !col.field_type.has_physical_column() || col.field_type == FieldType::Formula {
                return Ok(DataApplyResult::Applied);
            }

            let val: CellValue = serde_json::from_str(&op.payload_json)?;

            // If 1:N FK target record has not arrived yet, defer cleanly to preserve FK invariant!
            if col.field_type == FieldType::Relation1ToN
                && let CellValue::Relation(target_rid) = val
                && let Some(target_tid) = col.type_config.target_table_id
            {
                let target_tbl = match catalog::load_table(tx, target_tid) {
                    Ok(t) => t,
                    Err(StorageError::TableNotFound(_)) => {
                        if is_entity_purged(tx, "table", target_tid.as_bytes())? {
                            return Ok(DataApplyResult::Applied);
                        }
                        return Ok(DataApplyResult::Defer(format!(
                            "missing_fk_table:{target_tid}"
                        )));
                    }
                    Err(e) => return Err(e),
                };
                let target_q = quote_ident(&target_tbl.physical_name);
                let exists: bool = tx.query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM {target_q} WHERE _id = ?1)"),
                    params![target_rid.as_bytes().as_slice()],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Ok(DataApplyResult::Defer(format!(
                        "missing_fk_target:{target_tid}:{target_rid}"
                    )));
                }
            }

            let inserted_new = ensure_record_skeleton(tx, &tbl.physical_name, rid, ts)?;
            if inserted_new {
                apply_column_defaults_for_new_remote_row(tx, tid, &tbl.physical_name, rid)?;
            }

            let tbl_q = quote_ident(&tbl.physical_name);
            let col_q = quote_ident(&col.physical_name);
            let cur_sql: rusqlite::types::Value = tx.query_row(
                &format!("SELECT {col_q} FROM {tbl_q} WHERE _id = ?1"),
                params![rid.as_bytes().as_slice()],
                |r| r.get(0),
            )?;
            let cur_val = decode_sql_value(cur_sql, col.field_type, &col.type_config)?;

            // Preserve quarantined raw value (e.g. from a prior ChangeColumnType in the same batch!)
            // when `cur_val` is NULL so we NEVER lose the prior incompatible text value!
            let existing_quarantine_raw: Option<String> = if matches!(cur_val, CellValue::Null) {
                tx.query_row(
                    "SELECT raw_value_json FROM _skra_cell_issues
                     WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3
                       AND issue_kind IN ('type_conversion', 'unique')
                     LIMIT 1",
                    params![
                        tid.as_bytes().as_slice(),
                        rid.as_bytes().as_slice(),
                        cid.as_bytes().as_slice(),
                    ],
                    |r| r.get(0),
                )
                .optional()?
            } else {
                None
            };

            if let Some((prev_hlc, prev_op)) = load_cell_hlc(tx, tid, rid, cid)? {
                let incoming_wins = hlc_op_wins(&op.hlc, op.op_id, &prev_hlc, prev_op);
                if !incoming_wins {
                    if (cur_val != val || existing_quarantine_raw.is_some())
                        && prev_hlc.node_id != op.hlc.node_id
                    {
                        insert_conflict(
                            tx,
                            tid,
                            rid,
                            Some(cid),
                            ConflictKind::CellLww,
                            prev_op,
                            op.op_id,
                            &op.payload_json,
                            &op.hlc,
                            ts,
                        )?;
                        outcome.conflicts_recorded += 1;
                    }
                    return Ok(DataApplyResult::Applied);
                }
                if (cur_val != val || existing_quarantine_raw.is_some())
                    && prev_hlc.node_id != op.hlc.node_id
                {
                    let prev_json = match existing_quarantine_raw {
                        Some(raw) => raw,
                        None => serde_json::to_string(&cur_val)?,
                    };
                    insert_conflict(
                        tx,
                        tid,
                        rid,
                        Some(cid),
                        ConflictKind::CellLww,
                        op.op_id,
                        prev_op,
                        &prev_json,
                        &prev_hlc,
                        ts,
                    )?;
                    outcome.conflicts_recorded += 1;
                }
            }

            // If overwriting a 1:N FK reference, mark the previous parent row as touched so
            // incremental cross-table formulas on the old parent recompute!
            if col.field_type == FieldType::Relation1ToN
                && cur_val != val
                && let CellValue::Relation(old_parent_rid) = cur_val
                && let Some(target_tid) = col.type_config.target_table_id
            {
                touched_tables.insert(target_tid);
                touched_records
                    .entry(target_tid)
                    .or_default()
                    .insert(old_parent_rid);
            }

            // Encode or gracefully convert/quarantine on Schema-vs.-Data conflict!
            let mut sql_encoded = match encode_cell_value(&val, col.field_type, &col.type_config) {
                Ok(enc) => {
                    catalog::clear_cell_issues(tx, tid, rid, cid)?;
                    enc
                }
                Err(_) => match convert_cell_value(&val, col.field_type, &col.type_config)? {
                    ConversionResult::Converted(conv) => {
                        match encode_cell_value(&conv, col.field_type, &col.type_config) {
                            Ok(enc) => {
                                catalog::clear_cell_issues(tx, tid, rid, cid)?;
                                enc
                            }
                            Err(enc_err) => quarantine_schema_mismatch_cell(
                                tx,
                                tid,
                                rid,
                                cid,
                                col.field_type,
                                op,
                                &op.payload_json,
                                &format!("post_conversion_encode_failed:{enc_err:?}"),
                                ts,
                                outcome,
                            )?,
                        }
                    }
                    ConversionResult::Quarantine {
                        raw_value_json,
                        reason,
                    } => quarantine_schema_mismatch_cell(
                        tx,
                        tid,
                        rid,
                        cid,
                        col.field_type,
                        op,
                        &raw_value_json,
                        &reason,
                        ts,
                        outcome,
                    )?,
                },
            };

            // Hard-Unique collision check on active rows: deterministically quarantine loser so
            // concurrent unique-column inserts across peers NEVER brick sync!
            if col.constraints.unique == Some(Enforcement::Hard)
                && !matches!(sql_encoded, rusqlite::types::Value::Null)
            {
                let row_is_active: bool = tx.query_row(
                    &format!("SELECT _deleted_at IS NULL FROM {tbl_q} WHERE _id = ?1"),
                    params![rid.as_bytes().as_slice()],
                    |r| r.get(0),
                )?;
                if row_is_active {
                    sql_encoded = resolve_hard_unique_collision(
                        tx,
                        tid,
                        &tbl_q,
                        cid,
                        &col_q,
                        rid,
                        sql_encoded,
                        &op.payload_json,
                        &op.hlc,
                        op.op_id,
                        ts,
                        outcome,
                        touched_records,
                    )?;
                }
            }

            tx.execute(
                &format!(
                    "UPDATE {tbl_q} SET {col_q} = ?1, _updated_at = MAX(_updated_at, ?2) WHERE _id = ?3"
                ),
                params![sql_encoded, ts, rid.as_bytes().as_slice()],
            )?;
            upsert_cell_hlc(tx, tid, rid, cid, &op.hlc, op.op_id)?;

            // Update-vs.-Delete detection: if record is soft-deleted by another node, record conflict
            // (skipping causally older CellSets that arrived in the same batch/checkpoint as the
            // RecordTombstone which moved to Phase 1 ahead of CellSet).
            if let Some((rec_state, del_hlc, del_op)) = load_record_hlc(tx, tid, rid)?
                && rec_state == "deleted"
                && del_hlc.node_id != op.hlc.node_id
                && (!batch_tombstone_ops.contains(&del_op) || op.hlc > del_hlc)
            {
                insert_conflict(
                    tx,
                    tid,
                    rid,
                    Some(cid),
                    ConflictKind::UpdateVsDelete,
                    del_op,
                    op.op_id,
                    &op.payload_json,
                    &op.hlc,
                    ts,
                )?;
                outcome.conflicts_recorded += 1;
            }

            touched_tables.insert(tid);
            touched_records.entry(tid).or_default().insert(rid);
            Ok(DataApplyResult::Applied)
        }
        SyncOpKind::RecordTombstone | SyncOpKind::RecordRestore => {
            let (Some(tid), Some(rid)) = (op.target_table, op.target_record) else {
                return Err(StorageError::CorruptedCatalog(
                    "Tombstone/Restore missing table or record".to_owned(),
                ));
            };
            let tbl = match catalog::load_table(tx, tid) {
                Ok(t) => t,
                Err(StorageError::TableNotFound(_)) => {
                    if is_entity_purged(tx, "table", tid.as_bytes())? {
                        return Ok(DataApplyResult::Applied);
                    }
                    return Ok(DataApplyResult::Defer(format!("missing_table:{tid}")));
                }
                Err(e) => return Err(e),
            };
            let inserted_new = ensure_record_skeleton(tx, &tbl.physical_name, rid, ts)?;
            if inserted_new {
                apply_column_defaults_for_new_remote_row(tx, tid, &tbl.physical_name, rid)?;
            }

            let target_state = if op.kind == SyncOpKind::RecordTombstone {
                "deleted"
            } else {
                "active"
            };

            let wins = match load_record_hlc(tx, tid, rid)? {
                None => true,
                Some((_, ref prev_hlc, prev_op)) => {
                    hlc_op_wins(&op.hlc, op.op_id, prev_hlc, prev_op)
                }
            };

            if wins {
                let tbl_q = quote_ident(&tbl.physical_name);
                if target_state == "deleted" {
                    let payload: serde_json::Value = serde_json::from_str(&op.payload_json)?;
                    let del_ts = payload
                        .get("deleted_at")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(ts);
                    tx.execute(
                        &format!(
                            "UPDATE {tbl_q} SET _deleted_at = ?1, _updated_at = MAX(_updated_at, ?1) WHERE _id = ?2"
                        ),
                        params![del_ts, rid.as_bytes().as_slice()],
                    )?;
                    batch_tombstone_ops.insert(op.op_id);
                    record_update_vs_delete_if_concurrent_cells(tx, tid, rid, op, ts, outcome)?;
                } else {
                    quarantine_hard_unique_collisions_before_restore(
                        tx,
                        tid,
                        &tbl.physical_name,
                        rid,
                        &op.hlc,
                        op.op_id,
                        ts,
                        outcome,
                        touched_records,
                    )?;
                    tx.execute(
                        &format!(
                            "UPDATE {tbl_q} SET _deleted_at = NULL, _updated_at = MAX(_updated_at, ?1) WHERE _id = ?2"
                        ),
                        params![ts, rid.as_bytes().as_slice()],
                    )?;
                }
                upsert_record_hlc(tx, tid, rid, target_state, &op.hlc, op.op_id)?;
                touched_tables.insert(tid);
                touched_records.entry(tid).or_default().insert(rid);
            }
            Ok(DataApplyResult::Applied)
        }
        SyncOpKind::RelationLink | SyncOpKind::RelationUnlink => {
            apply_relation_link_op(tx, op, ts, touched_tables, touched_records)
        }
        SyncOpKind::SchemaOp => Ok(DataApplyResult::Applied),
    }
}

#[allow(clippy::too_many_arguments)]
fn quarantine_schema_mismatch_cell(
    tx: &Connection,
    tid: TableId,
    rid: RecordId,
    cid: skra_model::ColumnId,
    field_type: FieldType,
    op: &SyncOp,
    raw_value_json: &str,
    reason: &str,
    ts: i64,
    outcome: &mut RemoteApplyOutcome,
) -> Result<rusqlite::types::Value, StorageError> {
    let details = serde_json::json!({
        "source": "remote_sync_schema_conflict",
        "to_type": field_type.as_tag(),
        "reason": reason,
    });
    catalog::upsert_cell_issue(
        tx,
        tid,
        rid,
        cid,
        raw_value_json,
        IssueKind::TypeConversion,
        IssueSeverity::Quarantine,
        &serde_json::to_string(&details)?,
    )?;
    insert_conflict(
        tx,
        tid,
        rid,
        Some(cid),
        ConflictKind::Schema,
        op.op_id,
        op.op_id,
        raw_value_json,
        &op.hlc,
        ts,
    )?;
    outcome.conflicts_recorded += 1;
    outcome.quarantined_cells += 1;
    Ok(rusqlite::types::Value::Null)
}

#[allow(clippy::too_many_lines)]
fn apply_relation_link_op(
    tx: &Connection,
    op: &SyncOp,
    ts: i64,
    touched_tables: &mut HashSet<TableId>,
    touched_records: &mut HashMap<TableId, HashSet<RecordId>>,
) -> Result<DataApplyResult, StorageError> {
    if let Some(tid) = op.target_table
        && is_entity_purged(tx, "table", tid.as_bytes())?
    {
        return Ok(DataApplyResult::Applied);
    }
    if let Some(cid) = op.target_column
        && is_entity_purged(tx, "column", cid.as_bytes())?
    {
        return Ok(DataApplyResult::Applied);
    }
    let Some(src_id) = op.target_record else {
        return Err(StorageError::CorruptedCatalog(
            "RelationLink/Unlink missing source record".to_owned(),
        ));
    };
    let v: serde_json::Value = serde_json::from_str(&op.payload_json)?;
    let rel_id: RelationId = v
        .get("relation_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StorageError::CorruptedCatalog("missing relation_id".to_owned()))?
        .parse()?;
    let dst_id: RecordId = v
        .get("target_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| StorageError::CorruptedCatalog("missing target_id".to_owned()))?
        .parse()?;
    let sort_order = v
        .get("sort_order")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);

    let rel = match catalog::load_relation(tx, rel_id) {
        Ok(r) => r,
        Err(StorageError::RelationNotFound(_)) => {
            return Ok(DataApplyResult::Defer(format!("missing_relation:{rel_id}")));
        }
        Err(e) => return Err(e),
    };
    let Some(ref jname) = rel.join_table_name else {
        return Ok(DataApplyResult::Applied);
    };
    let src_tbl = match catalog::load_table(tx, rel.source_table_id) {
        Ok(t) => t,
        Err(StorageError::TableNotFound(_)) => {
            if is_entity_purged(tx, "table", rel.source_table_id.as_bytes())? {
                return Ok(DataApplyResult::Applied);
            }
            return Ok(DataApplyResult::Defer(format!(
                "missing_table:{}",
                rel.source_table_id
            )));
        }
        Err(e) => return Err(e),
    };
    let dst_tbl = match catalog::load_table(tx, rel.target_table_id) {
        Ok(t) => t,
        Err(StorageError::TableNotFound(_)) => {
            if is_entity_purged(tx, "table", rel.target_table_id.as_bytes())? {
                return Ok(DataApplyResult::Applied);
            }
            return Ok(DataApplyResult::Defer(format!(
                "missing_table:{}",
                rel.target_table_id
            )));
        }
        Err(e) => return Err(e),
    };

    let src_exists: bool = tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM {} WHERE _id = ?1)",
            quote_ident(&src_tbl.physical_name)
        ),
        params![src_id.as_bytes().as_slice()],
        |r| r.get(0),
    )?;
    let dst_exists: bool = tx.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM {} WHERE _id = ?1)",
            quote_ident(&dst_tbl.physical_name)
        ),
        params![dst_id.as_bytes().as_slice()],
        |r| r.get(0),
    )?;
    if !src_exists || !dst_exists {
        return Ok(DataApplyResult::Defer(format!(
            "missing_link_endpoints:{src_id}:{dst_id}"
        )));
    }

    let wins = match load_link_hlc(tx, rel_id, src_id, dst_id)? {
        None => true,
        Some((_, _, ref prev_hlc, prev_op)) => hlc_op_wins(&op.hlc, op.op_id, prev_hlc, prev_op),
    };
    if wins {
        let jq = quote_ident(jname);
        let is_linked = op.kind == SyncOpKind::RelationLink;
        if is_linked {
            tx.execute(
                &format!(
                    "INSERT INTO {jq}(_source_id, _target_id, _sort_order, _created_at, _deleted_at)
                     VALUES (?1, ?2, ?3, ?4, NULL)
                     ON CONFLICT(_source_id, _target_id) DO UPDATE SET
                        _sort_order = excluded._sort_order,
                        _deleted_at = NULL"
                ),
                params![
                    src_id.as_bytes().as_slice(),
                    dst_id.as_bytes().as_slice(),
                    sort_order,
                    ts,
                ],
            )?;
        } else {
            tx.execute(
                &format!(
                    "INSERT INTO {jq}(_source_id, _target_id, _sort_order, _created_at, _deleted_at)
                     VALUES (?1, ?2, 0, ?3, ?3)
                     ON CONFLICT(_source_id, _target_id) DO UPDATE SET _deleted_at = ?3"
                ),
                params![
                    src_id.as_bytes().as_slice(),
                    dst_id.as_bytes().as_slice(),
                    ts,
                ],
            )?;
        }
        upsert_link_hlc(
            tx, rel_id, src_id, dst_id, is_linked, sort_order, &op.hlc, op.op_id,
        )?;
        touched_tables.insert(rel.source_table_id);
        touched_tables.insert(rel.target_table_id);
        touched_records
            .entry(rel.source_table_id)
            .or_default()
            .insert(src_id);
        touched_records
            .entry(rel.target_table_id)
            .or_default()
            .insert(dst_id);
    }
    Ok(DataApplyResult::Applied)
}

/// Inserts a row skeleton if absent, returning `true` when a brand-new row was inserted.
fn ensure_record_skeleton(
    tx: &Connection,
    physical_table: &str,
    record_id: RecordId,
    ts: i64,
) -> Result<bool, StorageError> {
    let tbl_q = quote_ident(physical_table);
    let inserted = tx.execute(
        &format!(
            "INSERT OR IGNORE INTO {tbl_q}(_id, _created_at, _updated_at, _deleted_at)
             VALUES (?1, ?2, ?2, NULL)"
        ),
        params![record_id.as_bytes().as_slice(), ts],
    )?;
    Ok(inserted > 0)
}

/// Populates active physical columns having a `default_value` on a newly inserted remote record
/// when no explicit `_skra_cell_hlc` exists yet, ensuring `AddColumn(default)` + concurrent
/// `RecordInsert` converge identically regardless of arrival order!
fn apply_column_defaults_for_new_remote_row(
    tx: &Connection,
    table_id: TableId,
    physical_table: &str,
    record_id: RecordId,
) -> Result<(), StorageError> {
    let cols = catalog::load_table_columns(tx, table_id)?;
    let tbl_q = quote_ident(physical_table);
    for col in cols {
        if col.archived_at.is_some()
            || !col.field_type.has_physical_column()
            || col.field_type == FieldType::Formula
            || col.constraints.unique == Some(Enforcement::Hard)
        {
            continue;
        }
        let Some(ref def_val) = col.default_value else {
            continue;
        };
        if matches!(def_val, CellValue::Null) {
            continue;
        }
        if load_cell_hlc(tx, table_id, record_id, col.id)?.is_some() {
            continue;
        }
        if let Ok(encoded) = encode_cell_value(def_val, col.field_type, &col.type_config) {
            let col_q = quote_ident(&col.physical_name);
            tx.execute(
                &format!("UPDATE {tbl_q} SET {col_q} = ?1 WHERE _id = ?2 AND {col_q} IS NULL"),
                params![encoded, record_id.as_bytes().as_slice()],
            )?;
        }
    }
    Ok(())
}

/// Advances the local HLC via `observe`, clamped to `now + MAX_SAFE_HLC_OBSERVE_AHEAD_MS` so
/// approving a far-future skewed peer can NEVER virally poison the healthy device's HLC clock.
fn observe_local_hlc_clamped(tx: &Connection, remote: &HlcTimestamp) -> Result<(), StorageError> {
    let node_raw = catalog::get_meta(tx, "local_node_id")?;
    let node_id = NodeId::new(node_raw)
        .ok_or_else(|| StorageError::CorruptedCatalog("invalid local_node_id".to_owned()))?;
    let phys: u64 = catalog::get_meta(tx, "last_hlc_phys_ms")?
        .parse()
        .map_err(|_| StorageError::CorruptedCatalog("invalid last_hlc_phys_ms".to_owned()))?;
    let counter: u32 = catalog::get_meta(tx, "last_hlc_counter")?
        .parse()
        .map_err(|_| StorageError::CorruptedCatalog("invalid last_hlc_counter".to_owned()))?;
    let local = HlcTimestamp {
        physical_ms: phys,
        counter,
        node_id,
    };
    let now = now_ms_u64();
    let max_safe_phys = now.saturating_add(MAX_SAFE_HLC_OBSERVE_AHEAD_MS);
    let clamped_remote = if remote.physical_ms > max_safe_phys {
        HlcTimestamp {
            physical_ms: max_safe_phys,
            counter: 0,
            node_id: remote.node_id.clone(),
        }
    } else {
        remote.clone()
    };
    let merged = local.observe(&clamped_remote, now)?;
    catalog::set_meta(tx, "last_hlc_phys_ms", &merged.physical_ms.to_string())?;
    catalog::set_meta(tx, "last_hlc_counter", &merged.counter.to_string())?;
    Ok(())
}

fn load_pending_ops(conn: &Connection) -> Result<Vec<SyncOp>, StorageError> {
    let mut stmt =
        conn.prepare("SELECT op_json FROM _skra_sync_pending ORDER BY created_at ASC")?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let json: String = r.get(0)?;
        let op = serde_json::from_str::<SyncOp>(&json).map_err(|e| {
            StorageError::CorruptedCatalog(format!("malformed _skra_sync_pending JSON: {e}"))
        })?;
        out.push(op);
    }
    Ok(out)
}

fn upsert_pending_op(
    tx: &Connection,
    op: &SyncOp,
    reason: &str,
    ts: i64,
) -> Result<(), StorageError> {
    let json = serde_json::to_string(op)?;
    tx.execute(
        "INSERT INTO _skra_sync_pending(op_id, op_json, reason, created_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(op_id) DO UPDATE SET reason = excluded.reason",
        params![op.op_id.as_bytes().as_slice(), json, reason, ts],
    )?;
    Ok(())
}

fn enforce_pending_cap(tx: &Connection) -> Result<(), StorageError> {
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM _skra_sync_pending", [], |r| r.get(0))?;
    let cap = i64::try_from(MAX_PENDING_SYNC_OPS).unwrap_or(10_000);
    if count > cap {
        let excess = count - cap;
        tx.execute(
            "DELETE FROM _skra_sync_pending
             WHERE op_id IN (
                 SELECT op_id FROM _skra_sync_pending ORDER BY created_at ASC LIMIT ?1
             )",
            params![excess],
        )?;
    }
    Ok(())
}

fn delete_pending_op(conn: &Connection, op_id: OpId) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM _skra_sync_pending WHERE op_id = ?1",
        params![op_id.as_bytes().as_slice()],
    )?;
    Ok(())
}
