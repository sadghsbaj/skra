//! Record CRUD operations, transactional validation, FTS5 sync, and relation links.

mod cascade;
mod links;
mod validation;

pub(crate) use cascade::{restore_record, soft_delete_record};
pub(crate) use links::{
    apply_link_raw, apply_patch_raw, apply_restore_raw, apply_soft_delete_raw, apply_unlink_raw,
    link_records, list_linked_targets, unlink_records,
};
pub(crate) use validation::{SoftWarning, record_constraint_violation, validate_value_constraints};

use std::collections::BTreeMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, TransactionBehavior, params};
use skra_model::{
    CellValue, ColumnDef, ColumnId, CommandOutcome, Enforcement, Record, RecordId, SyncOpKind,
    TableId, ValidationCode, ValidationIssue,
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
pub(super) fn canonicalize_cell_value(val: &CellValue) -> CellValue {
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
    fts::upsert_record_fts(&tx, table_id, rid)?;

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
    fts::upsert_record_fts(&tx, table_id, record_id)?;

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
