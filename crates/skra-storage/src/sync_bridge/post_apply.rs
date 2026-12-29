//! Post-application CRDT helpers: Hard-Unique collision quarantine (including pre-restore
//! cell-HLC lookup) and incremental/full-table materialized formula + FTS5 + view refresh.

use std::collections::{HashMap, HashSet, VecDeque};

use rusqlite::{Connection, OptionalExtension, params};
use skra_model::{
    ColumnId, ConflictKind, Enforcement, FieldType, FormulaDep, HlcTimestamp, IssueKind,
    IssueSeverity, OpId, RecordId, TableId,
};

use super::RemoteApplyOutcome;
use super::conflicts::insert_conflict;
use super::schema_v4::load_cell_hlc;
use crate::catalog;
use crate::convert::decode_sql_value;
use crate::ddl::{quote_ident, rebuild_readable_views};
use crate::error::StorageError;
use crate::fts;

/// Threshold above which per-table incremental FTS5 + formula updates switch to full-table
/// batch backfill (eliminating redundant per-row QuickJS/FTS5 overhead on bulk imports).
const INCREMENTAL_TOUCHED_RECORD_LIMIT: usize = 250;

/// Resolves a Hard-Unique collision on an active row deterministically using
/// `(hlc, op_id, record_id)` so concurrent unique-column writes converge identically on all peers.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_hard_unique_collision(
    tx: &Connection,
    tid: TableId,
    tbl_q: &str,
    cid: ColumnId,
    col_q: &str,
    rid: RecordId,
    sql_encoded: rusqlite::types::Value,
    incoming_json: &str,
    incoming_hlc: &HlcTimestamp,
    incoming_op_id: OpId,
    ts: i64,
    outcome: &mut RemoteApplyOutcome,
    touched_records: &mut HashMap<TableId, HashSet<RecordId>>,
) -> Result<rusqlite::types::Value, StorageError> {
    let existing_other: Option<Vec<u8>> = tx
        .query_row(
            &format!(
                "SELECT _id FROM {tbl_q}
                 WHERE _deleted_at IS NULL AND _id != ?1 AND {col_q} = ?2
                 LIMIT 1"
            ),
            params![rid.as_bytes().as_slice(), sql_encoded],
            |r| r.get(0),
        )
        .optional()?;
    let Some(other_b) = existing_other else {
        return Ok(sql_encoded);
    };
    let other_rid = RecordId::from_slice(&other_b)?;
    let other_hlc_op = load_cell_hlc(tx, tid, other_rid, cid)?;

    // Deterministic tie-break: higher `(hlc, op_id, record_id)` keeps the unique value;
    // the loser is nulled and quarantined into `_skra_cell_issues` + `_skra_conflicts`!
    let incoming_wins = match other_hlc_op {
        Some((ref oh, oop)) => (incoming_hlc, incoming_op_id, rid) > (oh, oop, other_rid),
        None => true,
    };

    if incoming_wins {
        tx.execute(
            &format!(
                "UPDATE {tbl_q} SET {col_q} = NULL, _updated_at = MAX(_updated_at, ?1) WHERE _id = ?2"
            ),
            params![ts, other_rid.as_bytes().as_slice()],
        )?;
        touched_records.entry(tid).or_default().insert(other_rid);
        let (other_hlc, other_op) = other_hlc_op.unwrap_or_else(|| {
            (
                incoming_hlc.clone(),
                OpId::from_bytes(*other_rid.as_bytes()),
            )
        });
        let details = serde_json::json!({
            "source": "remote_sync_hard_unique_collision",
            "winner_record_id": rid.to_string(),
        });
        catalog::upsert_cell_issue(
            tx,
            tid,
            other_rid,
            cid,
            incoming_json,
            IssueKind::Unique,
            IssueSeverity::Quarantine,
            &serde_json::to_string(&details)?,
        )?;
        insert_conflict(
            tx,
            tid,
            other_rid,
            Some(cid),
            ConflictKind::CellLww,
            incoming_op_id,
            other_op,
            incoming_json,
            &other_hlc,
            ts,
        )?;
        outcome.conflicts_recorded += 1;
        outcome.quarantined_cells += 1;
        Ok(sql_encoded)
    } else {
        let (_, other_op) = other_hlc_op.unwrap_or_else(|| {
            (
                incoming_hlc.clone(),
                OpId::from_bytes(*other_rid.as_bytes()),
            )
        });
        let details = serde_json::json!({
            "source": "remote_sync_hard_unique_collision",
            "winner_record_id": other_rid.to_string(),
        });
        catalog::upsert_cell_issue(
            tx,
            tid,
            rid,
            cid,
            incoming_json,
            IssueKind::Unique,
            IssueSeverity::Quarantine,
            &serde_json::to_string(&details)?,
        )?;
        insert_conflict(
            tx,
            tid,
            rid,
            Some(cid),
            ConflictKind::CellLww,
            other_op,
            incoming_op_id,
            incoming_json,
            incoming_hlc,
            ts,
        )?;
        outcome.conflicts_recorded += 1;
        outcome.quarantined_cells += 1;
        Ok(rusqlite::types::Value::Null)
    }
}

/// Checks every active Hard-Unique physical column on `rid` before reactivating a soft-deleted
/// row (`RecordRestore` or `RecordInsert` reactivation), using each cell's stored `_skra_cell_hlc`
/// so tie-breaking is 100% symmetric with `CellSet` regardless of operation arrival order.
#[allow(clippy::too_many_arguments)]
pub(super) fn quarantine_hard_unique_collisions_before_restore(
    tx: &Connection,
    tid: TableId,
    physical_table: &str,
    rid: RecordId,
    fallback_hlc: &HlcTimestamp,
    fallback_op_id: OpId,
    ts: i64,
    outcome: &mut RemoteApplyOutcome,
    touched_records: &mut HashMap<TableId, HashSet<RecordId>>,
) -> Result<(), StorageError> {
    let cols = catalog::load_table_columns(tx, tid)?;
    let tbl_q = quote_ident(physical_table);
    for col in cols {
        if col.archived_at.is_some()
            || !col.field_type.has_physical_column()
            || col.constraints.unique != Some(Enforcement::Hard)
        {
            continue;
        }
        let col_q = quote_ident(&col.physical_name);
        let cur_sql: rusqlite::types::Value = tx.query_row(
            &format!("SELECT {col_q} FROM {tbl_q} WHERE _id = ?1"),
            params![rid.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        if matches!(cur_sql, rusqlite::types::Value::Null) {
            continue;
        }
        let decoded = decode_sql_value(cur_sql.clone(), col.field_type, &col.type_config)?;
        let raw_json = serde_json::to_string(&decoded)?;
        let (cell_hlc, cell_op_id) = load_cell_hlc(tx, tid, rid, col.id)?
            .unwrap_or_else(|| (fallback_hlc.clone(), fallback_op_id));
        let resolved = resolve_hard_unique_collision(
            tx,
            tid,
            &tbl_q,
            col.id,
            &col_q,
            rid,
            cur_sql,
            &raw_json,
            &cell_hlc,
            cell_op_id,
            ts,
            outcome,
            touched_records,
        )?;
        if matches!(resolved, rusqlite::types::Value::Null) {
            tx.execute(
                &format!("UPDATE {tbl_q} SET {col_q} = NULL WHERE _id = ?1"),
                params![rid.as_bytes().as_slice()],
            )?;
        }
    }
    Ok(())
}

/// Refreshes materialized formulas, FTS5 search indexes, and readable SQL views after applying
/// a remote sync batch:
/// - Data-only batches (`!schema_changed`) with `<= 250` touched records per table update FTS5
///   and local/1-hop cross-table formulas incrementally without full-table rebuilds or view drops.
/// - Schema-mutating batches or bulk batches (`> 250` touched records) run topological
///   `backfill_table_formulas` (which already rebuilds FTS5) and only call `fts::rebuild_table_fts`
///   when a table has no materialized formulas (eliminating double FTS5 rebuilds).
pub(super) fn refresh_formulas_and_fts_after_sync(
    tx: &Connection,
    touched_tables: &HashSet<TableId>,
    touched_records: &HashMap<TableId, HashSet<RecordId>>,
    schema_changed: bool,
) -> Result<(), StorageError> {
    if !touched_tables.is_empty() {
        let cat = catalog::load_catalog(tx)?;
        let dag = skra_script::FormulaDag::from_catalog(&cat)?;
        let ordered_affected = transitive_dependent_tables_topo(&cat, touched_tables);

        let use_incremental = !schema_changed
            && touched_tables.iter().all(|tid| {
                touched_records
                    .get(tid)
                    .is_some_and(|rids| rids.len() <= INCREMENTAL_TOUCHED_RECORD_LIMIT)
            });

        if use_incremental {
            let mut one_hop_dependents: HashSet<TableId> = HashSet::new();
            for &tid in touched_tables {
                for target in dag.affected_cross_table_formulas(tid, None) {
                    one_hop_dependents.insert(target.formula_table_id);
                }
            }

            // Process touched tables in topological order so local formulas settle before cross-table.
            for &tid in &ordered_affected {
                let Some(rids) = touched_records.get(&tid) else {
                    continue;
                };
                let tbl = match catalog::load_table(tx, tid) {
                    Ok(t) => t,
                    Err(StorageError::TableNotFound(_)) => continue,
                    Err(e) => return Err(e),
                };
                if tbl.archived_at.is_some() {
                    continue;
                }
                let tbl_q = quote_ident(&tbl.physical_name);
                for &rid in rids {
                    let active: Option<bool> = tx
                        .query_row(
                            &format!("SELECT _deleted_at IS NULL FROM {tbl_q} WHERE _id = ?1"),
                            params![rid.as_bytes().as_slice()],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if active == Some(true) {
                        let _ =
                            crate::formulas::recompute_record_formulas(tx, tid, rid, None, None)?;
                        fts::upsert_record_fts(tx, tid, rid)?;
                    } else {
                        fts::delete_record_fts(tx, tid, rid)?;
                    }
                    let _ =
                        crate::formulas::recompute_cross_table_formulas(tx, tid, rid, None, &[])?;
                }
            }

            // If there are multi-hop (>= 2 hops) transitive formula tables outside touched_tables +
            // 1-hop dependents, backfill those remaining tables in topological order.
            for &tid in &ordered_affected {
                if touched_tables.contains(&tid) || one_hop_dependents.contains(&tid) {
                    continue;
                }
                let tbl = match catalog::load_table(tx, tid) {
                    Ok(t) => t,
                    Err(StorageError::TableNotFound(_)) => continue,
                    Err(e) => return Err(e),
                };
                if tbl.archived_at.is_some() {
                    continue;
                }
                let fcols = dag.all_materialized_formulas_topo(tid);
                if !fcols.is_empty() {
                    let _ = crate::formulas::backfill_table_formulas(tx, tid, &fcols)?;
                }
            }
        } else {
            for &tid in &ordered_affected {
                let tbl = match catalog::load_table(tx, tid) {
                    Ok(t) => t,
                    Err(StorageError::TableNotFound(_)) => continue,
                    Err(e) => return Err(e),
                };
                if tbl.archived_at.is_some() {
                    continue;
                }
                let fcols = dag.all_materialized_formulas_topo(tid);
                if fcols.is_empty() {
                    fts::rebuild_table_fts(tx, tid)?;
                } else {
                    // `backfill_table_formulas` already calls `fts::rebuild_table_fts`!
                    let _ = crate::formulas::backfill_table_formulas(tx, tid, &fcols)?;
                }
            }
        }
    }

    if schema_changed {
        rebuild_readable_views(tx)?;
    }

    Ok(())
}

/// Computes the transitive closure of tables that have materialized formulas depending on any
/// table in `touched`, ordered so dependency sources are recomputed before their dependents.
fn transitive_dependent_tables_topo(
    cat: &skra_model::CatalogSnapshot,
    touched: &HashSet<TableId>,
) -> Vec<TableId> {
    let mut dependents_of: HashMap<TableId, Vec<TableId>> = HashMap::new();
    for col in &cat.columns {
        if col.archived_at.is_some() || col.field_type != FieldType::Formula {
            continue;
        }
        let Some(ref fmeta) = col.type_config.formula else {
            continue;
        };
        if fmeta.volatile {
            continue;
        }
        for dep in &fmeta.dependencies {
            if let FormulaDep::RelationColumn {
                remote_table_id, ..
            } = dep
                && *remote_table_id != col.table_id
            {
                let entry = dependents_of.entry(*remote_table_id).or_default();
                if !entry.contains(&col.table_id) {
                    entry.push(col.table_id);
                }
            }
        }
    }

    let mut affected: HashSet<TableId> = touched.clone();
    let mut queue: VecDeque<TableId> = touched.iter().copied().collect();
    while let Some(src) = queue.pop_front() {
        if let Some(deps) = dependents_of.get(&src) {
            for &dep_tid in deps {
                if affected.insert(dep_tid) {
                    queue.push_back(dep_tid);
                }
            }
        }
    }

    let mut in_deg: HashMap<TableId, usize> = affected.iter().map(|&t| (t, 0)).collect();
    for (&src, deps) in &dependents_of {
        if !affected.contains(&src) {
            continue;
        }
        for &d in deps {
            if let Some(cnt) = in_deg.get_mut(&d) {
                *cnt += 1;
            }
        }
    }
    let mut ready: Vec<TableId> = in_deg
        .iter()
        .filter_map(|(&t, &deg)| (deg == 0).then_some(t))
        .collect();
    ready.sort();
    let mut ready_q: VecDeque<TableId> = ready.into_iter().collect();
    let mut ordered = Vec::with_capacity(affected.len());
    while let Some(t) = ready_q.pop_front() {
        ordered.push(t);
        if let Some(deps) = dependents_of.get(&t) {
            for &d in deps {
                if let Some(cnt) = in_deg.get_mut(&d) {
                    *cnt = cnt.saturating_sub(1);
                    if *cnt == 0 {
                        ready_q.push_back(d);
                    }
                }
            }
        }
    }
    if ordered.len() < affected.len() {
        let seen: HashSet<TableId> = ordered.iter().copied().collect();
        let mut rest: Vec<TableId> = affected.into_iter().filter(|t| !seen.contains(t)).collect();
        rest.sort();
        ordered.extend(rest);
    }
    ordered
}
