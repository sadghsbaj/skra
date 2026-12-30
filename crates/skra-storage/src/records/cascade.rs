//! Recursive soft-delete cascade closure, referential policies, and record restoration.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use rusqlite::{Connection, TransactionBehavior, params};
use skra_model::{
    CellValue, ColumnId, CommandOutcome, Enforcement, IssueKind, IssueSeverity, OnDeletePolicy,
    RecordId, RelationDef, RelationKind, TableId, ValidationCode, ValidationIssue,
};

use super::get_record;
use super::links::{apply_patch_raw, apply_restore_raw, apply_soft_delete_raw, apply_unlink_raw};
use super::validation::{
    active_physical_columns, clear_stale_soft_unique_peer, load_non_quarantine_issues_for_cell,
    load_non_quarantine_issues_for_record, validate_and_encode_row,
};
use crate::catalog;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::undo::{SavedCellIssue, UndoAction, record_undo_tx};

/// Soft-deletes a record enforcing all referential policies (`Restrict`, `SetNull`, `Cascade`),
/// preserving `Quarantine` values, recomputing cross-table formulas, firing trusted
/// `AfterSoftDelete` triggers, and recording full Undo.
pub(crate) fn soft_delete_record(
    conn: &mut Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut forward_actions: Vec<UndoAction> = Vec::new();
    let mut inverse_actions: Vec<UndoAction> = Vec::new();
    let soft_warnings_created = soft_delete_record_with_budget_in_tx(
        &tx,
        table_id,
        record_id,
        &mut forward_actions,
        &mut inverse_actions,
        0,
        None,
    )?;

    // Reverse inverse order so parent records are restored BEFORE child FK/link/issue restorations.
    inverse_actions.reverse();

    let tx_id = record_undo_tx(
        &tx,
        "record.soft_delete",
        &forward_actions,
        &inverse_actions,
    )?;
    tx.commit()?;

    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: Some(table_id),
        column_id: None,
        relation_id: None,
        record_id: Some(record_id),
        soft_warnings: soft_warnings_created,
        schema_impact: None,
    })
}

/// Soft-deletes a record inside an active SQLite transaction (shared with Stage-2 script host).
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) fn soft_delete_record_with_budget_in_tx(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
    trigger_depth: usize,
    script_budget: Option<&skra_script::ScriptExecutionBudget>,
) -> Result<u64, StorageError> {
    let table = catalog::load_table(tx, table_id)?;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let _ = get_record(tx, table_id, record_id, false)?.ok_or(StorageError::RecordNotFound {
        table_id,
        record_id,
    })?;

    // Phase 1: Compute the complete transitive `Cascade` closure up front so diamond
    // graphs with mixed `Cascade` + `Restrict` edges evaluate deterministically regardless
    // of relation creation order.
    let rels = catalog::load_all_relations(tx)?;
    let cascade_set = collect_cascade_closure(tx, &rels, table_id, record_id)?;

    // Phase 2: Execute referential rules & soft-deletes using `cascade_set`.
    let mut visited: HashSet<(TableId, RecordId)> = HashSet::new();
    let mut set_null_children: Vec<(TableId, RecordId, ColumnId)> = Vec::new();
    let mut unlinked_mn_peers: HashMap<(TableId, RecordId), Vec<(TableId, RecordId)>> =
        HashMap::new();
    let mut soft_warnings_created: u64 = 0;

    soft_delete_recursive(
        tx,
        &rels,
        &cascade_set,
        table_id,
        record_id,
        &mut visited,
        &mut set_null_children,
        &mut unlinked_mn_peers,
        forward_actions,
        inverse_actions,
        &mut soft_warnings_created,
    )?;

    // Recompute local & cross-table materialized formulas + FTS5 on SetNull child rows.
    let mut updated_children: Vec<(TableId, RecordId)> = Vec::new();
    let mut seen_updated_children: HashSet<(TableId, RecordId)> = HashSet::new();
    for &(child_tbl, child_rid, fk_col) in &set_null_children {
        if visited.contains(&(child_tbl, child_rid)) {
            continue;
        }
        let (lw, lchanged) = crate::formulas::recompute_record_formulas(
            tx,
            child_tbl,
            child_rid,
            Some(&[fk_col]),
            None,
        )?;
        let cw = crate::formulas::recompute_cross_table_formulas(
            tx,
            child_tbl,
            child_rid,
            Some(&[fk_col]),
            &[],
        )?;
        soft_warnings_created = soft_warnings_created.saturating_add(lw).saturating_add(cw);
        if lchanged {
            crate::fts::upsert_record_fts(tx, child_tbl, child_rid)?;
        }
        if seen_updated_children.insert((child_tbl, child_rid)) {
            updated_children.push((child_tbl, child_rid));
        }
    }

    for &(vtbl, vrid) in &visited {
        let extra_peers: Vec<(TableId, RecordId)> = unlinked_mn_peers
            .get(&(vtbl, vrid))
            .map(|peers| {
                peers
                    .iter()
                    .copied()
                    .filter(|p| !visited.contains(p))
                    .collect()
            })
            .unwrap_or_default();
        let cw =
            crate::formulas::recompute_cross_table_formulas(tx, vtbl, vrid, None, &extra_peers)?;
        soft_warnings_created = soft_warnings_created.saturating_add(cw);
    }

    // Fire AfterUpdate triggers on surviving SetNull children, then AfterSoftDelete on deleted rows,
    // sharing ONE transaction-wide ScriptExecutionBudget so cascades cannot multiply trigger limits.
    let owned_budget;
    let active_budget = if let Some(b) = script_budget {
        b
    } else {
        owned_budget = skra_script::ScriptExecutionBudget::new(
            skra_script::ScriptLimits::action_default(),
            skra_script::MAX_SCRIPT_OPS_PER_RUN,
            skra_script::DEFAULT_MAX_TRIGGERS_PER_TX,
            None,
        );
        &owned_budget
    };

    for &(child_tbl, child_rid) in &updated_children {
        crate::script_host::fire_record_triggers(
            tx,
            child_tbl,
            child_rid,
            skra_model::TriggerEvent::AfterUpdate,
            forward_actions,
            inverse_actions,
            &mut soft_warnings_created,
            trigger_depth,
            Some(active_budget),
        )?;
    }

    for &(vtbl, vrid) in &visited {
        crate::script_host::fire_record_triggers(
            tx,
            vtbl,
            vrid,
            skra_model::TriggerEvent::AfterSoftDelete,
            forward_actions,
            inverse_actions,
            &mut soft_warnings_created,
            trigger_depth,
            Some(active_budget),
        )?;
    }

    Ok(soft_warnings_created)
}

/// Phase 1 BFS collecting every `(TableId, RecordId)` reachable via active `Cascade` edges.
fn collect_cascade_closure(
    tx: &Connection,
    rels: &[RelationDef],
    root_table: TableId,
    root_record: RecordId,
) -> Result<HashSet<(TableId, RecordId)>, StorageError> {
    let mut closure = HashSet::new();
    let mut queue = VecDeque::new();
    closure.insert((root_table, root_record));
    queue.push_back((root_table, root_record));

    while let Some((tid, rid)) = queue.pop_front() {
        for rel in rels.iter().filter(|r| {
            r.archived_at.is_none()
                && r.target_table_id == tid
                && r.on_delete == OnDeletePolicy::Cascade
                && matches!(
                    r.kind,
                    RelationKind::Reference1ToN | RelationKind::Composition1ToN
                )
        }) {
            let src_table = catalog::load_table(tx, rel.source_table_id)?;
            if src_table.archived_at.is_some() {
                continue;
            }
            let src_col =
                crate::schema_ops::load_column(tx, rel.source_table_id, rel.source_column_id)?;
            let child_ids = find_referencing_active_records(
                tx,
                &src_table.physical_name,
                &src_col.physical_name,
                rid,
            )?;
            for cid in child_ids {
                if closure.insert((rel.source_table_id, cid)) {
                    queue.push_back((rel.source_table_id, cid));
                }
            }
        }
    }

    Ok(closure)
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn soft_delete_recursive(
    tx: &Connection,
    rels: &[RelationDef],
    cascade_set: &HashSet<(TableId, RecordId)>,
    table_id: TableId,
    record_id: RecordId,
    visited: &mut HashSet<(TableId, RecordId)>,
    set_null_children: &mut Vec<(TableId, RecordId, ColumnId)>,
    unlinked_mn_peers: &mut HashMap<(TableId, RecordId), Vec<(TableId, RecordId)>>,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
    soft_warnings_created: &mut u64,
) -> Result<(), StorageError> {
    if !visited.insert((table_id, record_id)) {
        return Ok(());
    }

    // 1. Handle all incoming active 1:N / composition relations targeting `table_id`.
    for rel in rels
        .iter()
        .filter(|r| r.archived_at.is_none() && r.target_table_id == table_id)
    {
        match rel.kind {
            RelationKind::Reference1ToN | RelationKind::Composition1ToN => {
                let src_table = catalog::load_table(tx, rel.source_table_id)?;
                if src_table.archived_at.is_some() {
                    continue;
                }
                let src_col =
                    crate::schema_ops::load_column(tx, rel.source_table_id, rel.source_column_id)?;
                let mut child_ids = find_referencing_active_records(
                    tx,
                    &src_table.physical_name,
                    &src_col.physical_name,
                    record_id,
                )?;

                match rel.on_delete {
                    OnDeletePolicy::Restrict => {
                        // Ignore children already part of this delete's cascade closure.
                        child_ids.retain(|cid| !cascade_set.contains(&(rel.source_table_id, *cid)));
                        if !child_ids.is_empty() {
                            return Err(StorageError::DeleteRestricted {
                                relation_id: rel.id,
                                referencing_count: u64::try_from(child_ids.len())
                                    .unwrap_or(u64::MAX),
                            });
                        }
                    }
                    OnDeletePolicy::SetNull => {
                        // Ignore children already being cascaded in this delete.
                        child_ids.retain(|cid| !cascade_set.contains(&(rel.source_table_id, *cid)));
                        for child_id in child_ids {
                            if src_col.constraints.required == Some(Enforcement::Hard) {
                                return Err(StorageError::ValidationFailed(vec![
                                    ValidationIssue {
                                        table_id: rel.source_table_id,
                                        record_id: Some(child_id),
                                        column_id: rel.source_column_id,
                                        code: ValidationCode::Required,
                                    },
                                ]));
                            }

                            let prev_issues = load_non_quarantine_issues_for_cell(
                                tx,
                                rel.source_table_id,
                                child_id,
                                rel.source_column_id,
                            )?;

                            let mut null_patch = BTreeMap::new();
                            null_patch.insert(rel.source_column_id, CellValue::Null);
                            let mut restore_patch = BTreeMap::new();
                            restore_patch
                                .insert(rel.source_column_id, CellValue::Relation(record_id));

                            apply_patch_raw(tx, rel.source_table_id, child_id, &null_patch)?;
                            tx.execute(
                                "DELETE FROM _skra_cell_issues
                                 WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3
                                   AND issue_kind != 'type_conversion'",
                                params![
                                    rel.source_table_id.as_bytes().as_slice(),
                                    child_id.as_bytes().as_slice(),
                                    rel.source_column_id.as_bytes().as_slice(),
                                ],
                            )?;

                            let mut new_issues = Vec::new();
                            if src_col.constraints.required == Some(Enforcement::Soft) {
                                let saved = SavedCellIssue {
                                    table_id: rel.source_table_id,
                                    record_id: child_id,
                                    column_id: rel.source_column_id,
                                    raw_value_json: serde_json::to_string(&CellValue::Null)?,
                                    issue_kind: IssueKind::Required,
                                    severity: IssueSeverity::Warning,
                                    details_json: serde_json::to_string(&ValidationCode::Required)?,
                                };
                                catalog::upsert_cell_issue(
                                    tx,
                                    saved.table_id,
                                    saved.record_id,
                                    saved.column_id,
                                    &saved.raw_value_json,
                                    saved.issue_kind,
                                    saved.severity,
                                    &saved.details_json,
                                )?;
                                new_issues.push(saved);
                                *soft_warnings_created = soft_warnings_created.saturating_add(1);
                            }

                            forward_actions.push(UndoAction::PatchCellsRaw {
                                table_id: rel.source_table_id,
                                record_id: child_id,
                                values: null_patch,
                            });
                            if !prev_issues.is_empty() || !new_issues.is_empty() {
                                forward_actions.push(UndoAction::ReplaceCellIssues {
                                    table_id: rel.source_table_id,
                                    record_id: child_id,
                                    column_id: Some(rel.source_column_id),
                                    preserve_quarantine: true,
                                    issues: new_issues,
                                });
                                inverse_actions.push(UndoAction::ReplaceCellIssues {
                                    table_id: rel.source_table_id,
                                    record_id: child_id,
                                    column_id: Some(rel.source_column_id),
                                    preserve_quarantine: true,
                                    issues: prev_issues,
                                });
                            }
                            inverse_actions.push(UndoAction::PatchCellsRaw {
                                table_id: rel.source_table_id,
                                record_id: child_id,
                                values: restore_patch,
                            });
                            set_null_children.push((
                                rel.source_table_id,
                                child_id,
                                rel.source_column_id,
                            ));
                        }
                    }
                    OnDeletePolicy::Cascade => {
                        child_ids.retain(|cid| !visited.contains(&(rel.source_table_id, *cid)));
                        for child_id in child_ids {
                            soft_delete_recursive(
                                tx,
                                rels,
                                cascade_set,
                                rel.source_table_id,
                                child_id,
                                visited,
                                set_null_children,
                                unlinked_mn_peers,
                                forward_actions,
                                inverse_actions,
                                soft_warnings_created,
                            )?;
                        }
                    }
                }
            }
            RelationKind::ManyToMany => {}
        }
    }

    // 2. Soft-unlink any active M:N links involving `(table_id, record_id)`.
    for rel in rels.iter().filter(|r| {
        r.archived_at.is_none()
            && r.kind == RelationKind::ManyToMany
            && (r.source_table_id == table_id || r.target_table_id == table_id)
    }) {
        let Some(jname) = &rel.join_table_name else {
            continue;
        };
        let links = find_active_mn_links_for_record(
            tx,
            jname,
            rel.source_table_id == table_id,
            rel.target_table_id == table_id,
            record_id,
        )?;
        for (src_id, dst_id, sort_order) in links {
            apply_unlink_raw(tx, rel.id, src_id, dst_id)?;
            if rel.source_table_id == table_id && src_id == record_id {
                unlinked_mn_peers
                    .entry((table_id, record_id))
                    .or_default()
                    .push((rel.target_table_id, dst_id));
            }
            if rel.target_table_id == table_id && dst_id == record_id {
                unlinked_mn_peers
                    .entry((table_id, record_id))
                    .or_default()
                    .push((rel.source_table_id, src_id));
            }
            forward_actions.push(UndoAction::UnlinkRaw {
                relation_id: rel.id,
                source_id: src_id,
                target_id: dst_id,
            });
            inverse_actions.push(UndoAction::LinkRaw {
                relation_id: rel.id,
                source_id: src_id,
                target_id: dst_id,
                sort_order,
            });
        }
    }

    // 3. Snapshot non-quarantine warnings & record values before soft-deleting.
    //    CRITICAL: `Quarantine` (`type_conversion`) rows are NEVER deleted on soft-delete!
    let table = catalog::load_table(tx, table_id)?;
    let cols = active_physical_columns(tx, table_id)?;
    let prev_record = get_record(tx, table_id, record_id, false)?;
    let saved_warnings = load_non_quarantine_issues_for_record(tx, table_id, record_id)?;

    if !saved_warnings.is_empty() {
        tx.execute(
            "DELETE FROM _skra_cell_issues
             WHERE table_id = ?1 AND record_id = ?2 AND issue_kind != 'type_conversion'",
            params![
                table_id.as_bytes().as_slice(),
                record_id.as_bytes().as_slice(),
            ],
        )?;
    }

    apply_soft_delete_raw(tx, table_id, record_id)?;

    forward_actions.push(UndoAction::SoftDeleteRaw {
        table_id,
        record_id,
    });
    if !saved_warnings.is_empty() {
        forward_actions.push(UndoAction::ReplaceCellIssues {
            table_id,
            record_id,
            column_id: None,
            preserve_quarantine: true,
            issues: Vec::new(),
        });
    }

    // Reconcile stale Soft Unique warnings on peer records now that this row is soft-deleted.
    let mut peer_inverse = Vec::new();
    if let Some(rec) = prev_record {
        for col in cols
            .iter()
            .filter(|c| c.constraints.unique == Some(Enforcement::Soft))
        {
            if let Some(val) = rec.values.get(&col.id)
                && !val.is_null()
            {
                clear_stale_soft_unique_peer(
                    tx,
                    &table,
                    col,
                    val,
                    forward_actions,
                    &mut peer_inverse,
                )?;
            }
        }
    }

    // Inverse actions will be reversed at the end: push post-restore steps first, RestoreRecord last.
    inverse_actions.extend(peer_inverse);
    if !saved_warnings.is_empty() {
        inverse_actions.push(UndoAction::ReplaceCellIssues {
            table_id,
            record_id,
            column_id: None,
            preserve_quarantine: true,
            issues: saved_warnings,
        });
    }
    inverse_actions.push(UndoAction::RestoreRecord {
        table_id,
        record_id,
    });
    Ok(())
}

/// Restores a previously soft-deleted record after re-validating all active constraints and FKs
/// (including self-referencing FKs), while strictly preserving any `Quarantine` entries.
pub(crate) fn restore_record(
    conn: &mut Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let outcome = restore_record_in_tx(&tx, table_id, record_id)?;
    tx.commit()?;
    Ok(outcome)
}

/// Restores a previously soft-deleted record inside an active SQLite transaction (shared with
/// atomic conflict resolution).
pub(crate) fn restore_record_in_tx(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<CommandOutcome, StorageError> {
    let mut forward = Vec::new();
    let mut inverse = Vec::new();
    let soft_warnings =
        restore_record_actions_in_tx(tx, table_id, record_id, &mut forward, &mut inverse)?;
    inverse.reverse();
    let tx_id = record_undo_tx(tx, "record.restore", &forward, &inverse)?;
    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: Some(table_id),
        column_id: None,
        relation_id: None,
        record_id: Some(record_id),
        soft_warnings,
        schema_impact: None,
    })
}

/// Restores a previously soft-deleted record inside an active SQLite transaction, appending
/// Undo actions to caller accumulators (caller reverses `inverse_out` once at commit).
pub(crate) fn restore_record_actions_in_tx(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    forward_out: &mut Vec<UndoAction>,
    inverse_out: &mut Vec<UndoAction>,
) -> Result<u64, StorageError> {
    let table = catalog::load_table(tx, table_id)?;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let rec = get_record(tx, table_id, record_id, true)?.ok_or(StorageError::RecordNotFound {
        table_id,
        record_id,
    })?;
    if rec.deleted_at.is_none() {
        return Err(StorageError::InvalidState {
            code: "record_not_deleted",
        });
    }

    let cols = active_physical_columns(tx, table_id)?;
    let (_, soft_warnings) = validate_and_encode_row(tx, &table, &cols, record_id, &rec.values)?;

    apply_restore_raw(tx, table_id, record_id)?;

    // Preserve any `type_conversion` Quarantine rows created before or while in trash!
    tx.execute(
        "DELETE FROM _skra_cell_issues
         WHERE table_id = ?1 AND record_id = ?2 AND issue_kind != 'type_conversion'",
        params![
            table_id.as_bytes().as_slice(),
            record_id.as_bytes().as_slice(),
        ],
    )?;
    let soft_count = u64::try_from(soft_warnings.len()).unwrap_or(0);
    let saved_warnings: Vec<SavedCellIssue> = soft_warnings
        .into_iter()
        .map(|w| w.into_saved(table_id, record_id))
        .collect();
    for issue in &saved_warnings {
        catalog::upsert_cell_issue(
            tx,
            issue.table_id,
            issue.record_id,
            issue.column_id,
            &issue.raw_value_json,
            issue.issue_kind,
            issue.severity,
            &issue.details_json,
        )?;
    }

    forward_out.push(UndoAction::RestoreRecord {
        table_id,
        record_id,
    });
    if !saved_warnings.is_empty() {
        forward_out.push(UndoAction::ReplaceCellIssues {
            table_id,
            record_id,
            column_id: None,
            preserve_quarantine: true,
            issues: saved_warnings,
        });
    }
    // Push in forward order; caller reverses `inverse_out` once at commit.
    inverse_out.push(UndoAction::SoftDeleteRaw {
        table_id,
        record_id,
    });
    inverse_out.push(UndoAction::ReplaceCellIssues {
        table_id,
        record_id,
        column_id: None,
        preserve_quarantine: true,
        issues: Vec::new(),
    });

    let (local_fw, _) =
        crate::formulas::recompute_record_formulas(tx, table_id, record_id, None, None)?;
    let cross_fw =
        crate::formulas::recompute_cross_table_formulas(tx, table_id, record_id, None, &[])?;
    crate::fts::upsert_record_fts(tx, table_id, record_id)?;

    Ok(soft_count.saturating_add(local_fw).saturating_add(cross_fw))
}

fn find_referencing_active_records(
    tx: &Connection,
    src_physical_table: &str,
    src_physical_col: &str,
    target_id: RecordId,
) -> Result<Vec<RecordId>, StorageError> {
    let tbl_q = quote_ident(src_physical_table);
    let col_q = quote_ident(src_physical_col);
    let mut stmt = tx.prepare(&format!(
        "SELECT _id FROM {tbl_q} WHERE {col_q} = ?1 AND _deleted_at IS NULL"
    ))?;
    let mut rows = stmt.query(params![target_id.as_bytes().as_slice()])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let bytes: Vec<u8> = r.get(0)?;
        out.push(RecordId::from_slice(&bytes)?);
    }
    Ok(out)
}

fn find_active_mn_links_for_record(
    tx: &Connection,
    join_table_name: &str,
    match_source: bool,
    match_target: bool,
    record_id: RecordId,
) -> Result<Vec<(RecordId, RecordId, i64)>, StorageError> {
    let jq = quote_ident(join_table_name);
    let predicate = match (match_source, match_target) {
        (true, true) => "(_source_id = ?1 OR _target_id = ?1)",
        (true, false) => "_source_id = ?1",
        (false, true) => "_target_id = ?1",
        (false, false) => return Ok(Vec::new()),
    };
    let mut stmt = tx.prepare(&format!(
        "SELECT _source_id, _target_id, _sort_order FROM {jq}
         WHERE {predicate} AND _deleted_at IS NULL"
    ))?;
    let mut rows = stmt.query(params![record_id.as_bytes().as_slice()])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let s: Vec<u8> = r.get(0)?;
        let t: Vec<u8> = r.get(1)?;
        let order: i64 = r.get(2)?;
        out.push((RecordId::from_slice(&s)?, RecordId::from_slice(&t)?, order));
    }
    Ok(out)
}
