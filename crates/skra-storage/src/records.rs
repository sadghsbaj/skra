//! Record CRUD, hard/soft column constraint validation, relation integrity on soft-delete
//! (`Restrict`, `SetNull`, cycle- and diamond-safe recursive `Cascade`), M:N links, Undo &
//! OpLog emission, with guaranteed preservation of quarantined values.

use std::collections::{BTreeMap, HashSet, VecDeque};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use skra_model::{
    CellValue, ColumnConstraints, ColumnDef, ColumnId, CommandOutcome, Decimal, Enforcement,
    IsoDate, IssueKind, IssueSeverity, OnDeletePolicy, RecordId, RelationDef, RelationId,
    RelationKind, SyncOpKind, TableDef, TableId, ValidationCode, ValidationIssue,
};

use crate::catalog::{self, now_ms};
use crate::convert::{decode_sql_value, encode_cell_value};
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::undo::{SavedCellIssue, UndoAction, record_undo_tx};

/// Decoded user record read from a physical table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Stable 128-bit UUIDv7 primary key.
    pub id: RecordId,
    /// Owning logical table.
    pub table_id: TableId,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Last modification timestamp (UTC ms).
    pub updated_at: i64,
    /// Soft-delete timestamp (`None` when active).
    pub deleted_at: Option<i64>,
    /// Active column values keyed by [`ColumnId`].
    pub values: BTreeMap<ColumnId, CellValue>,
}

/// Canonicalizes a [`CellValue`] before persisting to `_skra_oplog` or `_skra_undo_log`
/// (e.g., sorting & deduplicating `MultiSelect` option IDs to match SQLite storage).
fn canonicalize_cell_value(val: &CellValue) -> CellValue {
    match val {
        CellValue::MultiSelect(ids) => {
            let mut canonical = ids.clone();
            canonical.sort();
            canonical.dedup();
            CellValue::MultiSelect(canonical)
        }
        other => other.clone(),
    }
}

/// Loads a single record by ID (including soft-deleted records when `include_deleted` is `true`).
pub(crate) fn get_record(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
    include_deleted: bool,
) -> Result<Option<Record>, StorageError> {
    let table = catalog::load_table(conn, table_id)?;
    let cols = active_physical_columns(conn, table_id)?;

    let mut select_cols = vec![
        "_id".to_owned(),
        "_created_at".to_owned(),
        "_updated_at".to_owned(),
        "_deleted_at".to_owned(),
    ];
    for c in &cols {
        select_cols.push(quote_ident(&c.physical_name));
    }

    let tbl_q = quote_ident(&table.physical_name);
    let filter = if include_deleted {
        "WHERE _id = ?1"
    } else {
        "WHERE _id = ?1 AND _deleted_at IS NULL"
    };
    let sql = format!("SELECT {} FROM {tbl_q} {filter}", select_cols.join(", "));
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![record_id.as_bytes().as_slice()])?;

    match rows.next()? {
        Some(row) => Ok(Some(decode_record_row(row, table_id, &cols)?)),
        None => Ok(None),
    }
}

/// Lists active records ordered by `_id ASC` (UUIDv7 time order).
pub(crate) fn list_active_records(
    conn: &Connection,
    table_id: TableId,
) -> Result<Vec<Record>, StorageError> {
    let table = catalog::load_table(conn, table_id)?;
    let cols = active_physical_columns(conn, table_id)?;

    let mut select_cols = vec![
        "_id".to_owned(),
        "_created_at".to_owned(),
        "_updated_at".to_owned(),
        "_deleted_at".to_owned(),
    ];
    for c in &cols {
        select_cols.push(quote_ident(&c.physical_name));
    }

    let tbl_q = quote_ident(&table.physical_name);
    let sql = format!(
        "SELECT {} FROM {tbl_q} WHERE _deleted_at IS NULL ORDER BY _id ASC",
        select_cols.join(", ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_record_row(r, table_id, &cols)?);
    }
    Ok(out)
}

fn decode_record_row(
    row: &rusqlite::Row<'_>,
    table_id: TableId,
    cols: &[ColumnDef],
) -> Result<Record, StorageError> {
    let id_bytes: Vec<u8> = row.get(0)?;
    let id = RecordId::from_slice(&id_bytes)?;
    let created_at: i64 = row.get(1)?;
    let updated_at: i64 = row.get(2)?;
    let deleted_at: Option<i64> = row.get(3)?;
    let mut values = BTreeMap::new();
    for (idx, col) in cols.iter().enumerate() {
        let sql_val: SqlValue = row.get(idx + 4)?;
        let decoded = decode_sql_value(sql_val, col.field_type, &col.type_config)?;
        values.insert(col.id, decoded);
    }
    Ok(Record {
        id,
        table_id,
        created_at,
        updated_at,
        deleted_at,
        values,
    })
}

/// Inserts a new record, applying column defaults, hard/soft constraints, Undo, and OpLog.
#[allow(clippy::too_many_lines)]
pub(crate) fn insert_record(
    conn: &mut Connection,
    table_id: TableId,
    record_id: Option<RecordId>,
    values: &BTreeMap<ColumnId, CellValue>,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let table = catalog::load_table(&tx, table_id)?;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let cols = active_physical_columns(&tx, table_id)?;
    let rid = record_id.unwrap_or_else(RecordId::new_v7);
    let ts = now_ms();

    // Reject duplicate primary key with a typed ValidationFailed error.
    let tbl_q = quote_ident(&table.physical_name);
    let id_exists: bool = tx.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {tbl_q} WHERE _id = ?1)"),
        params![rid.as_bytes().as_slice()],
        |r| r.get(0),
    )?;
    if id_exists {
        let sentinel_col = cols
            .first()
            .map_or_else(|| ColumnId::from_bytes([0u8; 16]), |c| c.id);
        return Err(StorageError::ValidationFailed(vec![ValidationIssue {
            table_id,
            record_id: Some(rid),
            column_id: sentinel_col,
            code: ValidationCode::UniqueViolation {
                existing_record_id: Some(rid),
            },
        }]));
    }

    // Ensure every caller-supplied column exists and is active.
    for col_id in values.keys() {
        if !cols.iter().any(|c| &c.id == col_id) {
            return Err(StorageError::ColumnNotFound {
                table_id,
                column_id: *col_id,
            });
        }
    }

    // Materialize effective values (explicit input or column default or Null), canonicalized.
    let mut effective: BTreeMap<ColumnId, CellValue> = BTreeMap::new();
    for col in &cols {
        let val = values
            .get(&col.id)
            .map(canonicalize_cell_value)
            .or_else(|| col.default_value.as_ref().map(canonicalize_cell_value))
            .unwrap_or(CellValue::Null);
        effective.insert(col.id, val);
    }

    let (encoded_vals, soft_warnings) =
        validate_and_encode_row(&tx, &table, &cols, rid, &effective)?;

    let mut col_names = vec![
        "_id".to_owned(),
        "_created_at".to_owned(),
        "_updated_at".to_owned(),
        "_deleted_at".to_owned(),
    ];
    let mut sql_params: Vec<SqlValue> = vec![
        SqlValue::Blob(rid.as_bytes().to_vec()),
        SqlValue::Integer(ts),
        SqlValue::Integer(ts),
        SqlValue::Null,
    ];
    for (col, encoded) in cols.iter().zip(encoded_vals) {
        col_names.push(quote_ident(&col.physical_name));
        sql_params.push(encoded);
    }

    let placeholders: Vec<String> = (1..=col_names.len()).map(|i| format!("?{i}")).collect();
    let insert_sql = format!(
        "INSERT INTO {tbl_q} ({}) VALUES ({})",
        col_names.join(", "),
        placeholders.join(", ")
    );
    tx.execute(&insert_sql, rusqlite::params_from_iter(sql_params.iter()))?;

    let soft_count = u64::try_from(soft_warnings.len()).unwrap_or(0);
    let saved_warnings: Vec<SavedCellIssue> = soft_warnings
        .into_iter()
        .map(|w| w.into_saved(table_id, rid))
        .collect();
    for issue in &saved_warnings {
        catalog::upsert_cell_issue(
            &tx,
            issue.table_id,
            issue.record_id,
            issue.column_id,
            &issue.raw_value_json,
            issue.issue_kind,
            issue.severity,
            &issue.details_json,
        )?;
    }

    catalog::record_sync_op(
        &tx,
        SyncOpKind::RecordInsert,
        Some(table_id),
        Some(rid),
        None,
        &serde_json::json!({ "created_at": ts }),
    )?;
    for (col_id, val) in &effective {
        if !val.is_null() {
            catalog::record_sync_op(
                &tx,
                SyncOpKind::CellSet,
                Some(table_id),
                Some(rid),
                Some(*col_id),
                &serde_json::to_value(val)?,
            )?;
        }
    }

    let mut forward = vec![UndoAction::RestoreRecord {
        table_id,
        record_id: rid,
    }];
    if !saved_warnings.is_empty() {
        forward.push(UndoAction::ReplaceCellIssues {
            table_id,
            record_id: rid,
            column_id: None,
            preserve_quarantine: true,
            issues: saved_warnings,
        });
    }
    let inverse = vec![
        UndoAction::ReplaceCellIssues {
            table_id,
            record_id: rid,
            column_id: None,
            preserve_quarantine: true,
            issues: Vec::new(),
        },
        UndoAction::SoftDeleteRaw {
            table_id,
            record_id: rid,
        },
    ];

    let tx_id = record_undo_tx(&tx, "record.insert", &forward, &inverse)?;

    tx.commit()?;
    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: Some(table_id),
        column_id: None,
        relation_id: None,
        record_id: Some(rid),
        soft_warnings: soft_count,
        schema_impact: None,
    })
}

/// Updates one or more cells on an active record, preserving prior cell issues/quarantine in
/// Undo, clearing resolved stale Soft Unique warnings on peer records, and recording OpLog.
#[allow(clippy::too_many_lines)]
pub(crate) fn update_record(
    conn: &mut Connection,
    table_id: TableId,
    record_id: RecordId,
    patch: &BTreeMap<ColumnId, CellValue>,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let table = catalog::load_table(&tx, table_id)?;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let existing =
        get_record(&tx, table_id, record_id, false)?.ok_or(StorageError::RecordNotFound {
            table_id,
            record_id,
        })?;

    let cols = active_physical_columns(&tx, table_id)?;
    let mut patched_cols: Vec<ColumnDef> = Vec::with_capacity(patch.len());
    let mut canonical_patch: BTreeMap<ColumnId, CellValue> = BTreeMap::new();
    for (col_id, val) in patch {
        let col = cols
            .iter()
            .find(|c| &c.id == col_id)
            .ok_or(StorageError::ColumnNotFound {
                table_id,
                column_id: *col_id,
            })?;
        patched_cols.push(col.clone());
        canonical_patch.insert(*col_id, canonicalize_cell_value(val));
    }

    let (encoded_vals, soft_warnings) =
        validate_and_encode_row(&tx, &table, &patched_cols, record_id, &canonical_patch)?;

    // Snapshot existing issues (including Quarantine!) per patched column before clearing.
    let mut old_issues_by_col: BTreeMap<ColumnId, Vec<SavedCellIssue>> = BTreeMap::new();
    for col in &patched_cols {
        old_issues_by_col.insert(
            col.id,
            load_cell_issues_for_cell(&tx, table_id, record_id, col.id)?,
        );
    }

    let ts = now_ms();
    let mut set_clauses = vec!["_updated_at = ?1".to_owned()];
    let mut sql_params: Vec<SqlValue> = vec![SqlValue::Integer(ts)];
    for (idx, (col, encoded)) in patched_cols.iter().zip(encoded_vals).enumerate() {
        let param_idx = idx + 2;
        set_clauses.push(format!(
            "{} = ?{param_idx}",
            quote_ident(&col.physical_name)
        ));
        sql_params.push(encoded);
    }
    let id_param_idx = sql_params.len() + 1;
    sql_params.push(SqlValue::Blob(record_id.as_bytes().to_vec()));

    let tbl_q = quote_ident(&table.physical_name);
    let sql = format!(
        "UPDATE {tbl_q} SET {} WHERE _id = ?{id_param_idx} AND _deleted_at IS NULL",
        set_clauses.join(", ")
    );
    tx.execute(&sql, rusqlite::params_from_iter(sql_params.iter()))?;

    // Clear stale issues (including quarantine) on every patched column, then record fresh warnings.
    for col in &patched_cols {
        catalog::clear_cell_issues(&tx, table_id, record_id, col.id)?;
    }
    let soft_count = u64::try_from(soft_warnings.len()).unwrap_or(0);
    let mut new_issues_by_col: BTreeMap<ColumnId, Vec<SavedCellIssue>> = BTreeMap::new();
    for w in soft_warnings {
        let saved = w.into_saved(table_id, record_id);
        catalog::upsert_cell_issue(
            &tx,
            saved.table_id,
            saved.record_id,
            saved.column_id,
            &saved.raw_value_json,
            saved.issue_kind,
            saved.severity,
            &saved.details_json,
        )?;
        new_issues_by_col
            .entry(saved.column_id)
            .or_default()
            .push(saved);
    }

    let mut forward_actions = vec![UndoAction::PatchCellsRaw {
        table_id,
        record_id,
        values: canonical_patch.clone(),
    }];
    let mut old_values = BTreeMap::new();
    for (col_id, new_val) in &canonical_patch {
        let prev = existing
            .values
            .get(col_id)
            .cloned()
            .unwrap_or(CellValue::Null);
        old_values.insert(*col_id, prev);
        catalog::record_sync_op(
            &tx,
            SyncOpKind::CellSet,
            Some(table_id),
            Some(record_id),
            Some(*col_id),
            &serde_json::to_value(new_val)?,
        )?;
    }

    let mut inverse_actions = vec![UndoAction::PatchCellsRaw {
        table_id,
        record_id,
        values: old_values.clone(),
    }];

    for col in &patched_cols {
        let new_list = new_issues_by_col.remove(&col.id).unwrap_or_default();
        let old_list = old_issues_by_col.remove(&col.id).unwrap_or_default();
        if !new_list.is_empty() || !old_list.is_empty() {
            forward_actions.push(UndoAction::ReplaceCellIssues {
                table_id,
                record_id,
                column_id: Some(col.id),
                preserve_quarantine: false,
                issues: new_list,
            });
            inverse_actions.push(UndoAction::ReplaceCellIssues {
                table_id,
                record_id,
                column_id: Some(col.id),
                preserve_quarantine: false,
                issues: old_list,
            });
        }

        // Reconcile stale Soft Unique warnings on peer records that previously collided with old_val.
        if col.constraints.unique == Some(Enforcement::Soft)
            && let Some(prev_val) = old_values.get(&col.id)
            && !prev_val.is_null()
            && canonical_patch.get(&col.id) != Some(prev_val)
        {
            clear_stale_soft_unique_peer(
                &tx,
                &table,
                col,
                prev_val,
                &mut forward_actions,
                &mut inverse_actions,
            )?;
        }
    }

    let tx_id = record_undo_tx(&tx, "record.update", &forward_actions, &inverse_actions)?;

    tx.commit()?;
    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: Some(table_id),
        column_id: None,
        relation_id: None,
        record_id: Some(record_id),
        soft_warnings: soft_count,
        schema_impact: None,
    })
}

/// Soft-deletes a record using two-phase diamond- and cycle-safe cascade planning
/// (`Restrict`, `SetNull`, `Cascade`), preserving `Quarantine` values and recording full Undo.
pub(crate) fn soft_delete_record(
    conn: &mut Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let table = catalog::load_table(&tx, table_id)?;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let _ = get_record(&tx, table_id, record_id, false)?.ok_or(StorageError::RecordNotFound {
        table_id,
        record_id,
    })?;

    // Phase 1: Compute the complete transitive `Cascade` closure up front so diamond
    // graphs with mixed `Cascade` + `Restrict` edges evaluate deterministically regardless
    // of relation creation order.
    let rels = catalog::load_all_relations(&tx)?;
    let cascade_set = collect_cascade_closure(&tx, &rels, table_id, record_id)?;

    // Phase 2: Execute referential rules & soft-deletes using `cascade_set`.
    let mut visited: HashSet<(TableId, RecordId)> = HashSet::new();
    let mut forward_actions: Vec<UndoAction> = Vec::new();
    let mut inverse_actions: Vec<UndoAction> = Vec::new();
    let mut soft_warnings_created: u64 = 0;

    soft_delete_recursive(
        &tx,
        &rels,
        &cascade_set,
        table_id,
        record_id,
        &mut visited,
        &mut forward_actions,
        &mut inverse_actions,
        &mut soft_warnings_created,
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
    let table = catalog::load_table(&tx, table_id)?;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let rec = get_record(&tx, table_id, record_id, true)?.ok_or(StorageError::RecordNotFound {
        table_id,
        record_id,
    })?;
    if rec.deleted_at.is_none() {
        return Err(StorageError::InvalidState {
            code: "record_not_deleted",
        });
    }

    let cols = active_physical_columns(&tx, table_id)?;
    let (_, soft_warnings) = validate_and_encode_row(&tx, &table, &cols, record_id, &rec.values)?;

    apply_restore_raw(&tx, table_id, record_id)?;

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
            &tx,
            issue.table_id,
            issue.record_id,
            issue.column_id,
            &issue.raw_value_json,
            issue.issue_kind,
            issue.severity,
            &issue.details_json,
        )?;
    }

    let mut forward = vec![UndoAction::RestoreRecord {
        table_id,
        record_id,
    }];
    if !saved_warnings.is_empty() {
        forward.push(UndoAction::ReplaceCellIssues {
            table_id,
            record_id,
            column_id: None,
            preserve_quarantine: true,
            issues: saved_warnings,
        });
    }
    let inverse = vec![
        UndoAction::ReplaceCellIssues {
            table_id,
            record_id,
            column_id: None,
            preserve_quarantine: true,
            issues: Vec::new(),
        },
        UndoAction::SoftDeleteRaw {
            table_id,
            record_id,
        },
    ];

    let tx_id = record_undo_tx(&tx, "record.restore", &forward, &inverse)?;
    tx.commit()?;

    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: Some(table_id),
        column_id: None,
        relation_id: None,
        record_id: Some(record_id),
        soft_warnings: soft_count,
        schema_impact: None,
    })
}

/// Creates or updates an M:N link between `source_id` and `target_id`.
pub(crate) fn link_records(
    conn: &mut Connection,
    relation_id: RelationId,
    source_id: RecordId,
    target_id: RecordId,
    sort_order: i64,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let rel = catalog::load_relation(&tx, relation_id)?;
    if rel.kind != RelationKind::ManyToMany || rel.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "relation_not_active_many_to_many",
        });
    }
    let src_tbl = catalog::load_table(&tx, rel.source_table_id)?;
    let dst_tbl = catalog::load_table(&tx, rel.target_table_id)?;
    if src_tbl.archived_at.is_some() || dst_tbl.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    if get_record(&tx, rel.source_table_id, source_id, false)?.is_none() {
        return Err(StorageError::RecordNotFound {
            table_id: rel.source_table_id,
            record_id: source_id,
        });
    }
    if get_record(&tx, rel.target_table_id, target_id, false)?.is_none() {
        return Err(StorageError::RecordNotFound {
            table_id: rel.target_table_id,
            record_id: target_id,
        });
    }

    // Check if an active link already exists so Undo restores its previous sort_order.
    let prev_sort: Option<i64> = if let Some(jname) = &rel.join_table_name {
        let jq = quote_ident(jname);
        tx.query_row(
            &format!(
                "SELECT _sort_order FROM {jq}
                 WHERE _source_id = ?1 AND _target_id = ?2 AND _deleted_at IS NULL"
            ),
            params![
                source_id.as_bytes().as_slice(),
                target_id.as_bytes().as_slice()
            ],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };

    apply_link_raw(&tx, relation_id, source_id, target_id, sort_order)?;
    let inverse_action = match prev_sort {
        Some(old_sort) => UndoAction::LinkRaw {
            relation_id,
            source_id,
            target_id,
            sort_order: old_sort,
        },
        None => UndoAction::UnlinkRaw {
            relation_id,
            source_id,
            target_id,
        },
    };
    let tx_id = record_undo_tx(
        &tx,
        "relation.link",
        &[UndoAction::LinkRaw {
            relation_id,
            source_id,
            target_id,
            sort_order,
        }],
        &[inverse_action],
    )?;
    tx.commit()?;

    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: Some(rel.source_table_id),
        column_id: Some(rel.source_column_id),
        relation_id: Some(relation_id),
        record_id: Some(source_id),
        soft_warnings: 0,
        schema_impact: None,
    })
}

/// Soft-removes an active M:N link.
pub(crate) fn unlink_records(
    conn: &mut Connection,
    relation_id: RelationId,
    source_id: RecordId,
    target_id: RecordId,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let rel = catalog::load_relation(&tx, relation_id)?;
    if rel.kind != RelationKind::ManyToMany || rel.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "relation_not_active_many_to_many",
        });
    }
    let src_tbl = catalog::load_table(&tx, rel.source_table_id)?;
    let dst_tbl = catalog::load_table(&tx, rel.target_table_id)?;
    if src_tbl.archived_at.is_some() || dst_tbl.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let Some(jname) = &rel.join_table_name else {
        return Err(StorageError::InvalidState {
            code: "relation_not_many_to_many",
        });
    };
    let jq = quote_ident(jname);
    let prev_sort: Option<i64> = tx
        .query_row(
            &format!(
                "SELECT _sort_order FROM {jq}
                 WHERE _source_id = ?1 AND _target_id = ?2 AND _deleted_at IS NULL"
            ),
            params![
                source_id.as_bytes().as_slice(),
                target_id.as_bytes().as_slice()
            ],
            |r| r.get(0),
        )
        .optional()?;

    let Some(sort_order) = prev_sort else {
        return Err(StorageError::InvalidState {
            code: "link_not_found",
        });
    };

    apply_unlink_raw(&tx, relation_id, source_id, target_id)?;
    let tx_id = record_undo_tx(
        &tx,
        "relation.unlink",
        &[UndoAction::UnlinkRaw {
            relation_id,
            source_id,
            target_id,
        }],
        &[UndoAction::LinkRaw {
            relation_id,
            source_id,
            target_id,
            sort_order,
        }],
    )?;
    tx.commit()?;

    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: Some(rel.source_table_id),
        column_id: Some(rel.source_column_id),
        relation_id: Some(relation_id),
        record_id: Some(source_id),
        soft_warnings: 0,
        schema_impact: None,
    })
}

/// Lists active target record IDs linked from `source_id` via an M:N relation.
pub(crate) fn list_linked_targets(
    conn: &Connection,
    relation_id: RelationId,
    source_id: RecordId,
) -> Result<Vec<RecordId>, StorageError> {
    let rel = catalog::load_relation(conn, relation_id)?;
    let Some(jname) = &rel.join_table_name else {
        return Err(StorageError::InvalidState {
            code: "relation_not_many_to_many",
        });
    };
    let jq = quote_ident(jname);
    let mut stmt = conn.prepare(&format!(
        "SELECT _target_id FROM {jq}
         WHERE _source_id = ?1 AND _deleted_at IS NULL
         ORDER BY _sort_order ASC, _created_at ASC"
    ))?;
    let mut rows = stmt.query(params![source_id.as_bytes().as_slice()])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let bytes: Vec<u8> = r.get(0)?;
        out.push(RecordId::from_slice(&bytes)?);
    }
    Ok(out)
}

// --- Raw low-level helpers shared with Undo/Redo ---

pub(crate) fn apply_soft_delete_raw(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<(), StorageError> {
    let table = catalog::load_table(tx, table_id)?;
    let tbl_q = quote_ident(&table.physical_name);
    let ts = now_ms();
    let changed = tx.execute(
        &format!("UPDATE {tbl_q} SET _deleted_at = ?1, _updated_at = ?1 WHERE _id = ?2"),
        params![ts, record_id.as_bytes().as_slice()],
    )?;
    if changed == 0 {
        return Err(StorageError::RecordNotFound {
            table_id,
            record_id,
        });
    }
    catalog::record_sync_op(
        tx,
        SyncOpKind::RecordTombstone,
        Some(table_id),
        Some(record_id),
        None,
        &serde_json::json!({ "deleted_at": ts }),
    )?;
    Ok(())
}

pub(crate) fn apply_restore_raw(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<(), StorageError> {
    let table = catalog::load_table(tx, table_id)?;
    let tbl_q = quote_ident(&table.physical_name);
    let ts = now_ms();
    let changed = tx.execute(
        &format!("UPDATE {tbl_q} SET _deleted_at = NULL, _updated_at = ?1 WHERE _id = ?2"),
        params![ts, record_id.as_bytes().as_slice()],
    )?;
    if changed == 0 {
        return Err(StorageError::RecordNotFound {
            table_id,
            record_id,
        });
    }
    catalog::record_sync_op(
        tx,
        SyncOpKind::RecordRestore,
        Some(table_id),
        Some(record_id),
        None,
        &serde_json::json!({ "restored_at": ts }),
    )?;
    Ok(())
}

pub(crate) fn apply_patch_raw(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    values: &BTreeMap<ColumnId, CellValue>,
) -> Result<(), StorageError> {
    if values.is_empty() {
        return Ok(());
    }
    let table = catalog::load_table(tx, table_id)?;
    let cols = catalog::load_table_columns(tx, table_id)?;
    let ts = now_ms();

    let mut set_clauses = vec!["_updated_at = ?1".to_owned()];
    let mut sql_params: Vec<SqlValue> = vec![SqlValue::Integer(ts)];
    for (col_id, val) in values {
        let col = cols
            .iter()
            .find(|c| &c.id == col_id)
            .ok_or(StorageError::ColumnNotFound {
                table_id,
                column_id: *col_id,
            })?;
        let encoded = encode_cell_value(val, col.field_type, &col.type_config).map_err(|code| {
            StorageError::ValidationFailed(vec![ValidationIssue {
                table_id,
                record_id: Some(record_id),
                column_id: *col_id,
                code,
            }])
        })?;
        let p_idx = sql_params.len() + 1;
        set_clauses.push(format!("{} = ?{p_idx}", quote_ident(&col.physical_name)));
        sql_params.push(encoded);
    }
    let id_idx = sql_params.len() + 1;
    sql_params.push(SqlValue::Blob(record_id.as_bytes().to_vec()));

    let tbl_q = quote_ident(&table.physical_name);
    let changed = tx.execute(
        &format!(
            "UPDATE {tbl_q} SET {} WHERE _id = ?{id_idx}",
            set_clauses.join(", ")
        ),
        rusqlite::params_from_iter(sql_params.iter()),
    )?;
    if changed == 0 {
        return Err(StorageError::RecordNotFound {
            table_id,
            record_id,
        });
    }

    for (col_id, val) in values {
        let canon = canonicalize_cell_value(val);
        catalog::record_sync_op(
            tx,
            SyncOpKind::CellSet,
            Some(table_id),
            Some(record_id),
            Some(*col_id),
            &serde_json::to_value(&canon)?,
        )?;
    }
    Ok(())
}

pub(crate) fn apply_link_raw(
    tx: &Connection,
    relation_id: RelationId,
    source_id: RecordId,
    target_id: RecordId,
    sort_order: i64,
) -> Result<(), StorageError> {
    let rel = catalog::load_relation(tx, relation_id)?;
    let Some(jname) = &rel.join_table_name else {
        return Err(StorageError::InvalidState {
            code: "relation_not_many_to_many",
        });
    };
    let jq = quote_ident(jname);
    let ts = now_ms();
    tx.execute(
        &format!(
            "INSERT INTO {jq}(_source_id, _target_id, _sort_order, _created_at, _deleted_at)
             VALUES (?1, ?2, ?3, ?4, NULL)
             ON CONFLICT(_source_id, _target_id) DO UPDATE SET
                _sort_order = excluded._sort_order,
                _deleted_at = NULL"
        ),
        params![
            source_id.as_bytes().as_slice(),
            target_id.as_bytes().as_slice(),
            sort_order,
            ts,
        ],
    )?;
    catalog::record_sync_op(
        tx,
        SyncOpKind::RelationLink,
        Some(rel.source_table_id),
        Some(source_id),
        Some(rel.source_column_id),
        &serde_json::json!({
            "relation_id": relation_id,
            "target_id": target_id,
            "sort_order": sort_order,
        }),
    )?;
    Ok(())
}

pub(crate) fn apply_unlink_raw(
    tx: &Connection,
    relation_id: RelationId,
    source_id: RecordId,
    target_id: RecordId,
) -> Result<(), StorageError> {
    let rel = catalog::load_relation(tx, relation_id)?;
    let Some(jname) = &rel.join_table_name else {
        return Err(StorageError::InvalidState {
            code: "relation_not_many_to_many",
        });
    };
    let jq = quote_ident(jname);
    let ts = now_ms();
    let changed = tx.execute(
        &format!(
            "UPDATE {jq} SET _deleted_at = ?1
             WHERE _source_id = ?2 AND _target_id = ?3"
        ),
        params![
            ts,
            source_id.as_bytes().as_slice(),
            target_id.as_bytes().as_slice(),
        ],
    )?;
    if changed == 0 {
        return Err(StorageError::InvalidState {
            code: "link_not_found",
        });
    }
    catalog::record_sync_op(
        tx,
        SyncOpKind::RelationUnlink,
        Some(rel.source_table_id),
        Some(source_id),
        Some(rel.source_column_id),
        &serde_json::json!({
            "relation_id": relation_id,
            "target_id": target_id,
        }),
    )?;
    Ok(())
}

// --- Validation engine ---

pub(crate) struct SoftWarning {
    pub column_id: ColumnId,
    pub raw_value_json: String,
    pub issue_kind: IssueKind,
    pub details_json: String,
}

impl SoftWarning {
    pub(crate) fn into_saved(self, table_id: TableId, record_id: RecordId) -> SavedCellIssue {
        SavedCellIssue {
            table_id,
            record_id,
            column_id: self.column_id,
            raw_value_json: self.raw_value_json,
            issue_kind: self.issue_kind,
            severity: IssueSeverity::Warning,
            details_json: self.details_json,
        }
    }
}

/// Validates non-uniqueness cell constraints (`Required`, `MaxLength`, `Regex`, `Min/Max`).
/// Shared between record writes and schema constraint checks.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_value_constraints(
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
    constraints: &ColumnConstraints,
    val: &CellValue,
    hard_errors: &mut Vec<ValidationIssue>,
    soft_warnings: &mut Vec<SoftWarning>,
) -> Result<(), StorageError> {
    let is_empty = match val {
        CellValue::Null => true,
        CellValue::Text(s) => s.is_empty(),
        _ => false,
    };
    if let Some(enf) = constraints.required
        && is_empty
    {
        record_constraint_violation(
            enf,
            table_id,
            record_id,
            column_id,
            val,
            IssueKind::Required,
            ValidationCode::Required,
            hard_errors,
            soft_warnings,
        )?;
    }

    if val.is_null() {
        return Ok(());
    }

    if let CellValue::Text(s) = val {
        if let Some(rule) = constraints.max_length {
            let len = s.chars().count();
            if len > rule.max_chars {
                record_constraint_violation(
                    rule.enforcement,
                    table_id,
                    record_id,
                    column_id,
                    val,
                    IssueKind::Range,
                    ValidationCode::MaxLengthExceeded {
                        max_len: rule.max_chars,
                        actual_len: len,
                    },
                    hard_errors,
                    soft_warnings,
                )?;
            }
        }
        if let Some(rule) = &constraints.regex {
            let re = regex::Regex::new(&rule.pattern).map_err(|e| StorageError::InvalidRegex {
                pattern: rule.pattern.clone(),
                message: e.to_string(),
            })?;
            if !re.is_match(s) {
                record_constraint_violation(
                    rule.enforcement,
                    table_id,
                    record_id,
                    column_id,
                    val,
                    IssueKind::Regex,
                    ValidationCode::RegexMismatch {
                        pattern: rule.pattern.clone(),
                    },
                    hard_errors,
                    soft_warnings,
                )?;
            }
        }
    }

    if let Some(min_rule) = &constraints.min_value
        && is_below_bound(val, &min_rule.value)
    {
        record_constraint_violation(
            min_rule.enforcement,
            table_id,
            record_id,
            column_id,
            val,
            IssueKind::Range,
            ValidationCode::BelowMinimum {
                min: min_rule.value.clone(),
            },
            hard_errors,
            soft_warnings,
        )?;
    }
    if let Some(max_rule) = &constraints.max_value
        && is_above_bound(val, &max_rule.value)
    {
        record_constraint_violation(
            max_rule.enforcement,
            table_id,
            record_id,
            column_id,
            val,
            IssueKind::Range,
            ValidationCode::AboveMaximum {
                max: max_rule.value.clone(),
            },
            hard_errors,
            soft_warnings,
        )?;
    }

    Ok(())
}

#[allow(clippy::too_many_lines)]
fn validate_and_encode_row(
    tx: &Connection,
    table: &TableDef,
    cols: &[ColumnDef],
    record_id: RecordId,
    values: &BTreeMap<ColumnId, CellValue>,
) -> Result<(Vec<SqlValue>, Vec<SoftWarning>), StorageError> {
    let mut hard_errors: Vec<ValidationIssue> = Vec::new();
    let mut soft_warnings: Vec<SoftWarning> = Vec::new();
    let mut encoded_vals: Vec<SqlValue> = Vec::with_capacity(cols.len());

    for col in cols {
        let val = values.get(&col.id).unwrap_or(&CellValue::Null);

        // 1. Type encoding (always hard — SQLite STRICT refuses mismatched types).
        let encoded = match encode_cell_value(val, col.field_type, &col.type_config) {
            Ok(v) => v,
            Err(code) => {
                hard_errors.push(ValidationIssue {
                    table_id: table.id,
                    record_id: Some(record_id),
                    column_id: col.id,
                    code,
                });
                encoded_vals.push(SqlValue::Null);
                continue;
            }
        };

        // 2. Referential checks (Relation1ToN target active & target table not archived; Attachment blobs exist).
        //    Self-references (`target_tid == table.id && *target_rid == record_id`) are valid when
        //    this record itself is active or being restored in the current transaction.
        if let CellValue::Relation(target_rid) = val
            && let Some(target_tid) = col.type_config.target_table_id
        {
            let is_self_ref = target_tid == table.id && *target_rid == record_id;
            if !is_self_ref {
                let target_tbl = catalog::load_table(tx, target_tid)?;
                if target_tbl.archived_at.is_some()
                    || get_record(tx, target_tid, *target_rid, false)?.is_none()
                {
                    hard_errors.push(ValidationIssue {
                        table_id: table.id,
                        record_id: Some(record_id),
                        column_id: col.id,
                        code: ValidationCode::BrokenRelationTarget {
                            target_record_id: *target_rid,
                        },
                    });
                }
            }
        }
        if let CellValue::Attachments(hashes) = val {
            for hash in hashes {
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM _skra_blobs WHERE blake3_hash = ?1)",
                    params![hash.as_bytes().as_slice()],
                    |r| r.get(0),
                )?;
                if !exists {
                    hard_errors.push(ValidationIssue {
                        table_id: table.id,
                        record_id: Some(record_id),
                        column_id: col.id,
                        code: ValidationCode::MissingBlob {
                            hash: hash.to_hex(),
                        },
                    });
                }
            }
        }

        // 3. Select option membership.
        if !val.is_null() {
            validate_select_options(table.id, record_id, col, val, &mut hard_errors);
        }

        // 4. Required, length, regex, min/max.
        validate_value_constraints(
            table.id,
            record_id,
            col.id,
            &col.constraints,
            val,
            &mut hard_errors,
            &mut soft_warnings,
        )?;

        // 5. Uniqueness check among active records excluding self.
        if !val.is_null()
            && let Some(enf) = col.constraints.unique
        {
            let tbl_q = quote_ident(&table.physical_name);
            let col_q = quote_ident(&col.physical_name);
            let conflict: Option<Vec<u8>> = tx
                .query_row(
                    &format!(
                        "SELECT _id FROM {tbl_q}
                         WHERE {col_q} = ?1 AND _id != ?2 AND _deleted_at IS NULL
                         LIMIT 1"
                    ),
                    params![encoded.clone(), record_id.as_bytes().as_slice()],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(existing_bytes) = conflict {
                let existing_rid = RecordId::from_slice(&existing_bytes)?;
                record_constraint_violation(
                    enf,
                    table.id,
                    record_id,
                    col.id,
                    val,
                    IssueKind::Unique,
                    ValidationCode::UniqueViolation {
                        existing_record_id: Some(existing_rid),
                    },
                    &mut hard_errors,
                    &mut soft_warnings,
                )?;
            }
        }

        encoded_vals.push(encoded);
    }

    if !hard_errors.is_empty() {
        return Err(StorageError::ValidationFailed(hard_errors));
    }
    Ok((encoded_vals, soft_warnings))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_constraint_violation(
    enforcement: Enforcement,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
    val: &CellValue,
    issue_kind: IssueKind,
    code: ValidationCode,
    hard_errors: &mut Vec<ValidationIssue>,
    soft_warnings: &mut Vec<SoftWarning>,
) -> Result<(), StorageError> {
    match enforcement {
        Enforcement::Hard => hard_errors.push(ValidationIssue {
            table_id,
            record_id: Some(record_id),
            column_id,
            code,
        }),
        Enforcement::Soft => soft_warnings.push(SoftWarning {
            column_id,
            raw_value_json: serde_json::to_string(val)?,
            issue_kind,
            details_json: serde_json::to_string(&code)?,
        }),
    }
    Ok(())
}

fn validate_select_options(
    table_id: TableId,
    record_id: RecordId,
    col: &ColumnDef,
    val: &CellValue,
    hard_errors: &mut Vec<ValidationIssue>,
) {
    match val {
        CellValue::SingleSelect(id) => {
            if !col.type_config.select_options.iter().any(|o| &o.id == id) {
                hard_errors.push(ValidationIssue {
                    table_id,
                    record_id: Some(record_id),
                    column_id: col.id,
                    code: ValidationCode::UnknownSelectOption {
                        option_id: id.clone(),
                    },
                });
            }
        }
        CellValue::MultiSelect(ids) => {
            for id in ids {
                if !col.type_config.select_options.iter().any(|o| &o.id == id) {
                    hard_errors.push(ValidationIssue {
                        table_id,
                        record_id: Some(record_id),
                        column_id: col.id,
                        code: ValidationCode::UnknownSelectOption {
                            option_id: id.clone(),
                        },
                    });
                }
            }
        }
        _ => {}
    }
}

fn is_below_bound(val: &CellValue, bound: &str) -> bool {
    match val {
        CellValue::Integer(n) | CellValue::DateTime(n) | CellValue::Duration(n) => {
            bound.parse::<i64>().is_ok_and(|min| *n < min)
        }
        CellValue::Decimal(d) => bound.parse::<Decimal>().is_ok_and(|min| *d < min),
        CellValue::Float(f) => bound.parse::<f64>().is_ok_and(|min| *f < min),
        CellValue::Date(d) => bound.parse::<IsoDate>().is_ok_and(|min| *d < min),
        _ => false,
    }
}

fn is_above_bound(val: &CellValue, bound: &str) -> bool {
    match val {
        CellValue::Integer(n) | CellValue::DateTime(n) | CellValue::Duration(n) => {
            bound.parse::<i64>().is_ok_and(|max| *n > max)
        }
        CellValue::Decimal(d) => bound.parse::<Decimal>().is_ok_and(|max| *d > max),
        CellValue::Float(f) => bound.parse::<f64>().is_ok_and(|max| *f > max),
        CellValue::Date(d) => bound.parse::<IsoDate>().is_ok_and(|max| *d > max),
        _ => false,
    }
}

/// If updating or soft-deleting a row leaves `<= 1` active row holding `old_val` on a
/// `Soft Unique` column, deletes any stale `IssueKind::Unique` warning on that surviving peer
/// and records Undo/Redo actions to restore/remove it symmetrically.
fn clear_stale_soft_unique_peer(
    tx: &Connection,
    table: &TableDef,
    col: &ColumnDef,
    old_val: &CellValue,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
) -> Result<(), StorageError> {
    let Ok(old_encoded) = encode_cell_value(old_val, col.field_type, &col.type_config) else {
        return Ok(());
    };
    let tbl_q = quote_ident(&table.physical_name);
    let col_q = quote_ident(&col.physical_name);
    let mut stmt = tx.prepare(&format!(
        "SELECT _id FROM {tbl_q} WHERE {col_q} = ?1 AND _deleted_at IS NULL LIMIT 2"
    ))?;
    let mut rows = stmt.query(params![old_encoded])?;
    let mut surviving = Vec::new();
    while let Some(r) = rows.next()? {
        let bytes: Vec<u8> = r.get(0)?;
        surviving.push(RecordId::from_slice(&bytes)?);
    }
    drop(rows);
    drop(stmt);

    if surviving.len() == 1 {
        let peer_id = surviving[0];
        let peer_issues = load_cell_issues_for_cell(tx, table.id, peer_id, col.id)?;
        let unique_issues: Vec<SavedCellIssue> = peer_issues
            .into_iter()
            .filter(|i| i.issue_kind == IssueKind::Unique)
            .collect();
        if !unique_issues.is_empty() {
            tx.execute(
                "DELETE FROM _skra_cell_issues
                 WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3 AND issue_kind = 'unique'",
                params![
                    table.id.as_bytes().as_slice(),
                    peer_id.as_bytes().as_slice(),
                    col.id.as_bytes().as_slice(),
                ],
            )?;
            forward_actions.push(UndoAction::DeleteCellIssueKind {
                table_id: table.id,
                record_id: peer_id,
                column_id: col.id,
                issue_kind: IssueKind::Unique,
            });
            inverse_actions.push(UndoAction::UpsertCellIssues {
                issues: unique_issues,
            });
        }
    }
    Ok(())
}

fn load_cell_issues_for_cell(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
) -> Result<Vec<SavedCellIssue>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT raw_value_json, issue_kind, severity, details_json
         FROM _skra_cell_issues
         WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3",
    )?;
    let mut rows = stmt.query(params![
        table_id.as_bytes().as_slice(),
        record_id.as_bytes().as_slice(),
        column_id.as_bytes().as_slice(),
    ])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let kind_s: String = r.get(1)?;
        let sev_s: String = r.get(2)?;
        out.push(SavedCellIssue {
            table_id,
            record_id,
            column_id,
            raw_value_json: r.get(0)?,
            issue_kind: IssueKind::from_tag(&kind_s).ok_or_else(|| {
                StorageError::CorruptedCatalog(format!("unknown issue_kind `{kind_s}`"))
            })?,
            severity: IssueSeverity::from_tag(&sev_s).ok_or_else(|| {
                StorageError::CorruptedCatalog(format!("unknown severity `{sev_s}`"))
            })?,
            details_json: r.get(3)?,
        });
    }
    Ok(out)
}

fn load_non_quarantine_issues_for_cell(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
) -> Result<Vec<SavedCellIssue>, StorageError> {
    Ok(
        load_cell_issues_for_cell(conn, table_id, record_id, column_id)?
            .into_iter()
            .filter(|i| i.issue_kind != IssueKind::TypeConversion)
            .collect(),
    )
}

fn load_non_quarantine_issues_for_record(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<Vec<SavedCellIssue>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT column_id, raw_value_json, issue_kind, severity, details_json
         FROM _skra_cell_issues
         WHERE table_id = ?1 AND record_id = ?2 AND issue_kind != 'type_conversion'",
    )?;
    let mut rows = stmt.query(params![
        table_id.as_bytes().as_slice(),
        record_id.as_bytes().as_slice(),
    ])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let col_b: Vec<u8> = r.get(0)?;
        let kind_s: String = r.get(2)?;
        let sev_s: String = r.get(3)?;
        out.push(SavedCellIssue {
            table_id,
            record_id,
            column_id: ColumnId::from_slice(&col_b)?,
            raw_value_json: r.get(1)?,
            issue_kind: IssueKind::from_tag(&kind_s).ok_or_else(|| {
                StorageError::CorruptedCatalog(format!("unknown issue_kind `{kind_s}`"))
            })?,
            severity: IssueSeverity::from_tag(&sev_s).ok_or_else(|| {
                StorageError::CorruptedCatalog(format!("unknown severity `{sev_s}`"))
            })?,
            details_json: r.get(4)?,
        });
    }
    Ok(out)
}

fn active_physical_columns(
    conn: &Connection,
    table_id: TableId,
) -> Result<Vec<ColumnDef>, StorageError> {
    Ok(catalog::load_table_columns(conn, table_id)?
        .into_iter()
        .filter(|c| c.archived_at.is_none() && c.field_type.has_physical_column())
        .collect())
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
