//! Many-to-many link mutations and raw low-level undo/redo record applicators.

use std::collections::BTreeMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use skra_model::{
    CellValue, ColumnId, CommandOutcome, RecordId, RelationId, RelationKind, SyncOpKind, TableId,
    ValidationIssue,
};

use super::{canonicalize_cell_value, get_record};
use crate::catalog::{self, now_ms};
use crate::convert::encode_cell_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::fts;
use crate::undo::{UndoAction, record_undo_tx};

/// Creates or updates an M:N link between `source_id` and `target_id`.
pub(crate) fn link_records(
    conn: &mut Connection,
    relation_id: RelationId,
    source_id: RecordId,
    target_id: RecordId,
    sort_order: i64,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut forward = Vec::new();
    let mut inverse = Vec::new();
    let mut outcome = link_records_actions_in_tx(
        &tx,
        relation_id,
        source_id,
        target_id,
        sort_order,
        &mut forward,
        &mut inverse,
    )?;
    inverse.reverse();
    let tx_id = record_undo_tx(&tx, "relation.link", &forward, &inverse)?;
    tx.commit()?;
    outcome.tx_id = Some(tx_id);
    Ok(outcome)
}

/// Creates or updates an M:N link inside an active SQLite transaction, appending Undo actions.
pub(crate) fn link_records_actions_in_tx(
    tx: &Connection,
    relation_id: RelationId,
    source_id: RecordId,
    target_id: RecordId,
    sort_order: i64,
    forward_out: &mut Vec<UndoAction>,
    inverse_out: &mut Vec<UndoAction>,
) -> Result<CommandOutcome, StorageError> {
    let rel = catalog::load_relation(tx, relation_id)?;
    if rel.kind != RelationKind::ManyToMany || rel.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "relation_not_active_many_to_many",
        });
    }
    let src_tbl = catalog::load_table(tx, rel.source_table_id)?;
    let dst_tbl = catalog::load_table(tx, rel.target_table_id)?;
    if src_tbl.archived_at.is_some() || dst_tbl.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    if get_record(tx, rel.source_table_id, source_id, false)?.is_none() {
        return Err(StorageError::RecordNotFound {
            table_id: rel.source_table_id,
            record_id: source_id,
        });
    }
    if get_record(tx, rel.target_table_id, target_id, false)?.is_none() {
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

    apply_link_raw(tx, relation_id, source_id, target_id, sort_order)?;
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
    forward_out.push(UndoAction::LinkRaw {
        relation_id,
        source_id,
        target_id,
        sort_order,
    });
    inverse_out.push(inverse_action);

    let fw1 = crate::formulas::recompute_cross_table_formulas(
        tx,
        rel.source_table_id,
        source_id,
        None,
        &[(rel.target_table_id, target_id)],
    )?;
    let fw2 = crate::formulas::recompute_cross_table_formulas(
        tx,
        rel.target_table_id,
        target_id,
        None,
        &[(rel.source_table_id, source_id)],
    )?;

    Ok(CommandOutcome {
        tx_id: None,
        table_id: Some(rel.source_table_id),
        column_id: Some(rel.source_column_id),
        relation_id: Some(relation_id),
        record_id: Some(source_id),
        soft_warnings: fw1.saturating_add(fw2),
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
    let mut forward = Vec::new();
    let mut inverse = Vec::new();
    let mut outcome = unlink_records_actions_in_tx(
        &tx,
        relation_id,
        source_id,
        target_id,
        &mut forward,
        &mut inverse,
    )?;
    inverse.reverse();
    let tx_id = record_undo_tx(&tx, "relation.unlink", &forward, &inverse)?;
    tx.commit()?;
    outcome.tx_id = Some(tx_id);
    Ok(outcome)
}

/// Soft-removes an active M:N link inside an active SQLite transaction, appending Undo actions.
pub(crate) fn unlink_records_actions_in_tx(
    tx: &Connection,
    relation_id: RelationId,
    source_id: RecordId,
    target_id: RecordId,
    forward_out: &mut Vec<UndoAction>,
    inverse_out: &mut Vec<UndoAction>,
) -> Result<CommandOutcome, StorageError> {
    let rel = catalog::load_relation(tx, relation_id)?;
    if rel.kind != RelationKind::ManyToMany || rel.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "relation_not_active_many_to_many",
        });
    }
    let src_tbl = catalog::load_table(tx, rel.source_table_id)?;
    let dst_tbl = catalog::load_table(tx, rel.target_table_id)?;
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

    apply_unlink_raw(tx, relation_id, source_id, target_id)?;
    forward_out.push(UndoAction::UnlinkRaw {
        relation_id,
        source_id,
        target_id,
    });
    inverse_out.push(UndoAction::LinkRaw {
        relation_id,
        source_id,
        target_id,
        sort_order,
    });
    let fw1 = crate::formulas::recompute_cross_table_formulas(
        tx,
        rel.source_table_id,
        source_id,
        None,
        &[(rel.target_table_id, target_id)],
    )?;
    let fw2 = crate::formulas::recompute_cross_table_formulas(
        tx,
        rel.target_table_id,
        target_id,
        None,
        &[(rel.source_table_id, source_id)],
    )?;

    Ok(CommandOutcome {
        tx_id: None,
        table_id: Some(rel.source_table_id),
        column_id: Some(rel.source_column_id),
        relation_id: Some(relation_id),
        record_id: Some(source_id),
        soft_warnings: fw1.saturating_add(fw2),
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
        &format!(
            "UPDATE {tbl_q} SET _deleted_at = ?1, _updated_at = MAX(?1, _updated_at + 1) WHERE _id = ?2"
        ),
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
    fts::delete_record_fts(tx, table_id, record_id)?;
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
        &format!(
            "UPDATE {tbl_q} SET _deleted_at = NULL, _updated_at = MAX(?1, _updated_at + 1) WHERE _id = ?2"
        ),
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
    fts::upsert_record_fts(tx, table_id, record_id)?;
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

    let mut set_clauses = vec!["_updated_at = MAX(?1, _updated_at + 1)".to_owned()];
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
    fts::upsert_record_fts(tx, table_id, record_id)?;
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
