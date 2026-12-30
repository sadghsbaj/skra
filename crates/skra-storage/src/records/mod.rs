//! Record CRUD operations, transactional validation, FTS5 sync, and relation links.

mod cascade;
mod links;
mod validation;

#[allow(unused_imports)]
pub(crate) use cascade::restore_record_in_tx;
pub(crate) use cascade::{
    restore_record, restore_record_actions_in_tx, soft_delete_record,
    soft_delete_record_with_budget_in_tx,
};
pub(crate) use links::{
    apply_link_raw, apply_patch_raw, apply_restore_raw, apply_soft_delete_raw, apply_unlink_raw,
    link_records, link_records_actions_in_tx, list_linked_targets, unlink_records,
    unlink_records_actions_in_tx,
};
pub(crate) use validation::{SoftWarning, record_constraint_violation, validate_value_constraints};

use std::collections::BTreeMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, TransactionBehavior, params};
use skra_model::{
    CellValue, ColumnDef, ColumnId, Command, CommandOutcome, Enforcement, FieldType, Record,
    RecordId, SyncOpKind, TableDef, TableId, ValidationCode, ValidationIssue,
};

use crate::catalog::{self, now_ms};
use crate::convert::decode_sql_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::fts;
use crate::undo::{SavedCellIssue, UndoAction, record_undo_tx};
use validation::{
    active_physical_columns, clear_stale_soft_unique_peer, load_cell_issues_for_cell,
    validate_and_encode_row,
};

/// (e.g., sorting & deduplicating `MultiSelect` option IDs to match SQLite storage).
pub(crate) fn canonicalize_cell_value(val: &CellValue) -> CellValue {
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
    get_record_with_schema(conn, &table, &cols, record_id, include_deleted)
}

/// Loads a single record using pre-loaded table and active physical column metadata, avoiding
/// repeated catalog lookups during batch operations.
pub(crate) fn get_record_with_schema(
    conn: &Connection,
    table: &TableDef,
    cols: &[ColumnDef],
    record_id: RecordId,
    include_deleted: bool,
) -> Result<Option<Record>, StorageError> {
    let mut select_cols = vec![
        "_id".to_owned(),
        "_created_at".to_owned(),
        "_updated_at".to_owned(),
        "_deleted_at".to_owned(),
    ];
    for c in cols {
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
        Some(row) => Ok(Some(decode_record_row(row, table.id, cols)?)),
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

pub(super) fn decode_record_row(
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

/// Executes a batch of composable record/link commands atomically inside a single
/// `BEGIN IMMEDIATE` transaction with one unified `_skra_undo_log` entry.
#[allow(clippy::too_many_lines)]
pub(crate) fn execute_record_batch(
    conn: &mut Connection,
    commands: &[Command],
) -> Result<Vec<CommandOutcome>, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut forward = Vec::new();
    let mut inverse = Vec::new();
    let budget = skra_script::ScriptExecutionBudget::new(
        skra_script::ScriptLimits::action_default(),
        skra_script::MAX_SCRIPT_OPS_PER_RUN,
        skra_script::DEFAULT_MAX_TRIGGERS_PER_TX,
        None,
    );

    let mut outcomes = Vec::with_capacity(commands.len());
    for cmd in commands {
        let outcome = match cmd {
            Command::InsertRecord {
                table_id,
                record_id,
                values,
            } => {
                let (rid, soft_warnings) = insert_record_with_budget_in_tx(
                    &tx,
                    *table_id,
                    *record_id,
                    values,
                    &mut forward,
                    &mut inverse,
                    0,
                    Some(&budget),
                )?;
                CommandOutcome {
                    tx_id: None,
                    table_id: Some(*table_id),
                    column_id: None,
                    relation_id: None,
                    record_id: Some(rid),
                    soft_warnings,
                    schema_impact: None,
                }
            }
            Command::UpdateRecord {
                table_id,
                record_id,
                patch,
            } => {
                let soft_warnings = update_record_with_budget_in_tx(
                    &tx,
                    *table_id,
                    *record_id,
                    patch,
                    &mut forward,
                    &mut inverse,
                    0,
                    Some(&budget),
                )?;
                CommandOutcome {
                    tx_id: None,
                    table_id: Some(*table_id),
                    column_id: None,
                    relation_id: None,
                    record_id: Some(*record_id),
                    soft_warnings,
                    schema_impact: None,
                }
            }
            Command::SoftDeleteRecord {
                table_id,
                record_id,
            } => {
                let soft_warnings = soft_delete_record_with_budget_in_tx(
                    &tx,
                    *table_id,
                    *record_id,
                    &mut forward,
                    &mut inverse,
                    0,
                    Some(&budget),
                )?;
                CommandOutcome {
                    tx_id: None,
                    table_id: Some(*table_id),
                    column_id: None,
                    relation_id: None,
                    record_id: Some(*record_id),
                    soft_warnings,
                    schema_impact: None,
                }
            }
            Command::RestoreRecord {
                table_id,
                record_id,
            } => {
                let soft_warnings = restore_record_actions_in_tx(
                    &tx,
                    *table_id,
                    *record_id,
                    &mut forward,
                    &mut inverse,
                )?;
                CommandOutcome {
                    tx_id: None,
                    table_id: Some(*table_id),
                    column_id: None,
                    relation_id: None,
                    record_id: Some(*record_id),
                    soft_warnings,
                    schema_impact: None,
                }
            }
            Command::LinkRecords {
                relation_id,
                source_id,
                target_id,
                sort_order,
            } => link_records_actions_in_tx(
                &tx,
                *relation_id,
                *source_id,
                *target_id,
                *sort_order,
                &mut forward,
                &mut inverse,
            )?,
            Command::UnlinkRecords {
                relation_id,
                source_id,
                target_id,
            } => unlink_records_actions_in_tx(
                &tx,
                *relation_id,
                *source_id,
                *target_id,
                &mut forward,
                &mut inverse,
            )?,
            Command::Schema(_) | Command::Undo | Command::Redo => {
                return Err(StorageError::InvalidState {
                    code: "command_not_batchable",
                });
            }
        };
        outcomes.push(outcome);
    }

    inverse.reverse();
    let tx_id = record_undo_tx(&tx, "record.batch", &forward, &inverse)?;
    tx.commit()?;
    for out in &mut outcomes {
        out.tx_id = Some(tx_id);
    }
    Ok(outcomes)
}

/// Inserts a new record, applying column defaults, hard/soft constraints, formulas, triggers,
/// Undo, and OpLog.
pub(crate) fn insert_record(
    conn: &mut Connection,
    table_id: TableId,
    record_id: Option<RecordId>,
    values: &BTreeMap<ColumnId, CellValue>,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut forward = Vec::new();
    let mut inverse = Vec::new();
    let (rid, soft_warnings) = insert_record_with_budget_in_tx(
        &tx,
        table_id,
        record_id,
        values,
        &mut forward,
        &mut inverse,
        0,
        None,
    )?;
    inverse.reverse();
    let tx_id = record_undo_tx(&tx, "record.insert", &forward, &inverse)?;
    tx.commit()?;
    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: Some(table_id),
        column_id: None,
        relation_id: None,
        record_id: Some(rid),
        soft_warnings,
        schema_impact: None,
    })
}

/// Inserts a new record inside an active SQLite transaction, appending Undo actions and firing
/// trusted `AfterInsert` triggers with re-entrancy depth & shared budget tracking.
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_record_with_budget_in_tx(
    tx: &Connection,
    table_id: TableId,
    record_id: Option<RecordId>,
    values: &BTreeMap<ColumnId, CellValue>,
    forward_out: &mut Vec<UndoAction>,
    inverse_out: &mut Vec<UndoAction>,
    trigger_depth: usize,
    script_budget: Option<&skra_script::ScriptExecutionBudget>,
) -> Result<(RecordId, u64), StorageError> {
    let table = catalog::load_table(tx, table_id)?;
    let cols = active_physical_columns(tx, table_id)?;
    insert_record_inner_in_tx(
        tx,
        &table,
        &cols,
        record_id,
        values,
        forward_out,
        inverse_out,
        trigger_depth,
        script_budget,
        false,
    )
}

/// Bulk-import fast path: inserts a record with full validation, cell issues, OpLog/HLC, and Undo
/// using pre-loaded table/column metadata while deferring FTS5 & materialized formula
/// recomputation until once right before `COMMIT`.
pub(crate) fn insert_record_deferred_in_tx(
    tx: &Connection,
    table: &TableDef,
    cols: &[ColumnDef],
    record_id: Option<RecordId>,
    values: &BTreeMap<ColumnId, CellValue>,
    forward_out: &mut Vec<UndoAction>,
    inverse_out: &mut Vec<UndoAction>,
) -> Result<(RecordId, u64), StorageError> {
    insert_record_inner_in_tx(
        tx,
        table,
        cols,
        record_id,
        values,
        forward_out,
        inverse_out,
        0,
        None,
        true,
    )
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn insert_record_inner_in_tx(
    tx: &Connection,
    table: &TableDef,
    cols: &[ColumnDef],
    record_id: Option<RecordId>,
    values: &BTreeMap<ColumnId, CellValue>,
    forward_out: &mut Vec<UndoAction>,
    inverse_out: &mut Vec<UndoAction>,
    trigger_depth: usize,
    script_budget: Option<&skra_script::ScriptExecutionBudget>,
    defer_post_hooks: bool,
) -> Result<(RecordId, u64), StorageError> {
    let table_id = table.id;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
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

    // Ensure every caller-supplied column exists, is active, and is not a read-only Formula/Rollup.
    for (col_id, val) in values {
        let col = cols
            .iter()
            .find(|c| &c.id == col_id)
            .ok_or(StorageError::ColumnNotFound {
                table_id,
                column_id: *col_id,
            })?;
        if matches!(col.field_type, FieldType::Formula | FieldType::Rollup) && !val.is_null() {
            return Err(StorageError::InvalidState {
                code: "formula_column_read_only",
            });
        }
    }

    // Materialize effective values (explicit input or column default or Null), canonicalized.
    let mut effective: BTreeMap<ColumnId, CellValue> = BTreeMap::new();
    for col in cols {
        let val = values
            .get(&col.id)
            .map(canonicalize_cell_value)
            .or_else(|| col.default_value.as_ref().map(canonicalize_cell_value))
            .unwrap_or(CellValue::Null);
        effective.insert(col.id, val);
    }

    let (encoded_vals, soft_warnings) = validate_and_encode_row(tx, table, cols, rid, &effective)?;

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

    let mut soft_count = u64::try_from(soft_warnings.len()).unwrap_or(0);
    let saved_warnings: Vec<SavedCellIssue> = soft_warnings
        .into_iter()
        .map(|w| w.into_saved(table_id, rid))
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

    catalog::record_sync_op(
        tx,
        SyncOpKind::RecordInsert,
        Some(table_id),
        Some(rid),
        None,
        &serde_json::json!({ "created_at": ts }),
    )?;
    for col in cols {
        let val = effective.get(&col.id).unwrap_or(&CellValue::Null);
        let has_non_null_default = col.default_value.as_ref().is_some_and(|d| !d.is_null());
        if !val.is_null() || has_non_null_default {
            catalog::record_sync_op(
                tx,
                SyncOpKind::CellSet,
                Some(table_id),
                Some(rid),
                Some(col.id),
                &serde_json::to_value(val)?,
            )?;
        }
    }

    // Push in forward order; caller reverses `inverse_out` once at top-level commit.
    forward_out.push(UndoAction::RestoreRecord {
        table_id,
        record_id: rid,
    });
    if !saved_warnings.is_empty() {
        forward_out.push(UndoAction::ReplaceCellIssues {
            table_id,
            record_id: rid,
            column_id: None,
            preserve_quarantine: true,
            issues: saved_warnings,
        });
    }
    inverse_out.push(UndoAction::SoftDeleteRaw {
        table_id,
        record_id: rid,
    });
    inverse_out.push(UndoAction::ReplaceCellIssues {
        table_id,
        record_id: rid,
        column_id: None,
        preserve_quarantine: true,
        issues: Vec::new(),
    });

    if !defer_post_hooks {
        let (local_fw, _) =
            crate::formulas::recompute_record_formulas(tx, table_id, rid, None, None)?;
        let cross_fw =
            crate::formulas::recompute_cross_table_formulas(tx, table_id, rid, None, &[])?;
        soft_count = soft_count.saturating_add(local_fw).saturating_add(cross_fw);
        fts::upsert_record_fts(tx, table_id, rid)?;

        crate::script_host::fire_record_triggers(
            tx,
            table_id,
            rid,
            skra_model::TriggerEvent::AfterInsert,
            forward_out,
            inverse_out,
            &mut soft_count,
            trigger_depth,
            script_budget,
        )?;
    }

    Ok((rid, soft_count))
}

/// Updates one or more cells on an active record, preserving prior cell issues/quarantine in
/// Undo, clearing resolved stale Soft Unique warnings on peer records, recomputing formulas,
/// firing trusted `AfterUpdate` triggers, and recording OpLog.
pub(crate) fn update_record(
    conn: &mut Connection,
    table_id: TableId,
    record_id: RecordId,
    patch: &BTreeMap<ColumnId, CellValue>,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let outcome = update_record_in_tx(&tx, table_id, record_id, patch)?;
    tx.commit()?;
    Ok(outcome)
}

/// Updates one or more cells on an active record inside an active SQLite transaction and records
/// its Undo entry (used by both [`update_record`] and atomic conflict resolution).
pub(crate) fn update_record_in_tx(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    patch: &BTreeMap<ColumnId, CellValue>,
) -> Result<CommandOutcome, StorageError> {
    let mut forward = Vec::new();
    let mut inverse = Vec::new();
    let soft_warnings = update_record_with_budget_in_tx(
        tx,
        table_id,
        record_id,
        patch,
        &mut forward,
        &mut inverse,
        0,
        None,
    )?;
    inverse.reverse();
    let tx_id = record_undo_tx(tx, "record.update", &forward, &inverse)?;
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

/// Updates one or more cells on an active record inside an active SQLite transaction,
/// appending Undo actions to the caller's accumulators and propagating a shared script budget.
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_record_with_budget_in_tx(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    patch: &BTreeMap<ColumnId, CellValue>,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
    trigger_depth: usize,
    script_budget: Option<&skra_script::ScriptExecutionBudget>,
) -> Result<u64, StorageError> {
    let table = catalog::load_table(tx, table_id)?;
    let cols = active_physical_columns(tx, table_id)?;
    update_record_inner_in_tx(
        tx,
        &table,
        &cols,
        record_id,
        patch,
        forward_actions,
        inverse_actions,
        trigger_depth,
        script_budget,
        false,
    )
}

/// Bulk-import fast path: updates a record with full validation, cell issues, OpLog/HLC, and Undo
/// using pre-loaded table/column metadata while deferring FTS5 & materialized formula
/// recomputation until once right before `COMMIT`.
pub(crate) fn update_record_deferred_in_tx(
    tx: &Connection,
    table: &TableDef,
    cols: &[ColumnDef],
    record_id: RecordId,
    patch: &BTreeMap<ColumnId, CellValue>,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
) -> Result<u64, StorageError> {
    update_record_inner_in_tx(
        tx,
        table,
        cols,
        record_id,
        patch,
        forward_actions,
        inverse_actions,
        0,
        None,
        true,
    )
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn update_record_inner_in_tx(
    tx: &Connection,
    table: &TableDef,
    cols: &[ColumnDef],
    record_id: RecordId,
    patch: &BTreeMap<ColumnId, CellValue>,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
    trigger_depth: usize,
    script_budget: Option<&skra_script::ScriptExecutionBudget>,
    defer_post_hooks: bool,
) -> Result<u64, StorageError> {
    let table_id = table.id;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let existing = get_record_with_schema(tx, table, cols, record_id, false)?.ok_or(
        StorageError::RecordNotFound {
            table_id,
            record_id,
        },
    )?;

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
        if matches!(col.field_type, FieldType::Formula | FieldType::Rollup) {
            return Err(StorageError::InvalidState {
                code: "formula_column_read_only",
            });
        }
        patched_cols.push(col.clone());
        canonical_patch.insert(*col_id, canonicalize_cell_value(val));
    }

    let (encoded_vals, soft_warnings) =
        validate_and_encode_row(tx, table, &patched_cols, record_id, &canonical_patch)?;

    // Snapshot existing issues (including Quarantine!) per patched column before clearing.
    let mut old_issues_by_col: BTreeMap<ColumnId, Vec<SavedCellIssue>> = BTreeMap::new();
    for col in &patched_cols {
        old_issues_by_col.insert(
            col.id,
            load_cell_issues_for_cell(tx, table_id, record_id, col.id)?,
        );
    }

    let ts = now_ms().max(existing.updated_at.saturating_add(1));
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
        catalog::clear_cell_issues(tx, table_id, record_id, col.id)?;
    }
    let mut soft_count = u64::try_from(soft_warnings.len()).unwrap_or(0);
    let mut new_issues_by_col: BTreeMap<ColumnId, Vec<SavedCellIssue>> = BTreeMap::new();
    for w in soft_warnings {
        let saved = w.into_saved(table_id, record_id);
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
        new_issues_by_col
            .entry(saved.column_id)
            .or_default()
            .push(saved);
    }

    forward_actions.push(UndoAction::PatchCellsRaw {
        table_id,
        record_id,
        values: canonical_patch.clone(),
    });
    let mut old_values = BTreeMap::new();
    for (col_id, new_val) in &canonical_patch {
        let prev = existing
            .values
            .get(col_id)
            .cloned()
            .unwrap_or(CellValue::Null);
        old_values.insert(*col_id, prev);
        catalog::record_sync_op(
            tx,
            SyncOpKind::CellSet,
            Some(table_id),
            Some(record_id),
            Some(*col_id),
            &serde_json::to_value(new_val)?,
        )?;
    }

    let mut local_inverse = vec![UndoAction::PatchCellsRaw {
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
            local_inverse.push(UndoAction::ReplaceCellIssues {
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
                tx,
                table,
                col,
                prev_val,
                forward_actions,
                &mut local_inverse,
            )?;
        }
    }
    // Push in reverse of local_inverse so reversing `inverse_actions` at commit restores `local_inverse` order.
    local_inverse.reverse();
    inverse_actions.extend(local_inverse);

    if !defer_post_hooks {
        let changed_col_ids: Vec<ColumnId> = patched_cols.iter().map(|c| c.id).collect();
        // If a 1:N FK cell changed from parent A -> parent B, include old parent A so reverse formulas update!
        let mut extra_cross_targets: Vec<(TableId, RecordId)> = Vec::new();
        for col in &patched_cols {
            if col.field_type == FieldType::Relation1ToN
                && let Some(target_tid) = col.type_config.target_table_id
                && let Some(CellValue::Relation(old_target_rid)) = old_values.get(&col.id)
            {
                extra_cross_targets.push((target_tid, *old_target_rid));
            }
        }
        let (local_fw, _) = crate::formulas::recompute_record_formulas(
            tx,
            table_id,
            record_id,
            Some(&changed_col_ids),
            None,
        )?;
        let cross_fw = crate::formulas::recompute_cross_table_formulas(
            tx,
            table_id,
            record_id,
            Some(&changed_col_ids),
            &extra_cross_targets,
        )?;
        soft_count = soft_count.saturating_add(local_fw).saturating_add(cross_fw);
        fts::upsert_record_fts(tx, table_id, record_id)?;

        crate::script_host::fire_record_triggers(
            tx,
            table_id,
            record_id,
            skra_model::TriggerEvent::AfterUpdate,
            forward_actions,
            inverse_actions,
            &mut soft_count,
            trigger_depth,
            script_budget,
        )?;
    }

    Ok(soft_count)
}
