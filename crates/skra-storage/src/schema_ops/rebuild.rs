//! Atomic 12-step SQLite table rebuilds with RAII pragma guards and quarantine preservation.

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, TransactionBehavior, params};
use skra_model::{
    ColumnDef, ColumnId, CommandOutcome, FieldType, IssueKind, IssueSeverity, RecordId,
    RelationKind, SchemaImpactReport, SchemaOp, SyncOpKind, TableId, TypeConfig,
};

use super::validation::{
    convert_with_quarantine, effective_constraints_for_type, evaluate_column_constraints,
    is_relation_field, load_column_quarantine_map, reconcile_default_value,
    validate_rollup_type_config, validate_type_config,
};
use super::{load_column, record_migration};
use crate::catalog::{self, now_ms};
use crate::convert::{ConversionResult, decode_sql_value, encode_cell_value};
use crate::ddl::{
    create_physical_table, create_table_indexes, drop_all_readable_views, quote_ident,
    rebuild_readable_views,
};
use crate::error::StorageError;
use crate::fts;

/// RAII guard guaranteeing `PRAGMA foreign_keys = ON` and `synchronous = NORMAL` are restored
/// immediately after a 12-step table rebuild or `PurgeTable` completes or rolls back.
struct RebuildPragmaGuard<'a> {
    conn: &'a mut Connection,
    restore_normal: bool,
}

impl<'a> RebuildPragmaGuard<'a> {
    fn enter(conn: &'a mut Connection) -> Result<Self, StorageError> {
        let prev_sync: i64 = conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
        let guard = Self {
            conn,
            restore_normal: prev_sync == 1,
        };
        guard.conn.execute_batch(
            "PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = OFF;
             PRAGMA legacy_alter_table = OFF;",
        )?;
        Ok(guard)
    }

    fn conn_mut(&mut self) -> &mut Connection {
        self.conn
    }
}

impl Drop for RebuildPragmaGuard<'_> {
    fn drop(&mut self) {
        if !self.conn.is_autocommit() {
            let _ = self.conn.execute_batch("ROLLBACK;");
        }
        let sync_mode = if self.restore_normal {
            "NORMAL"
        } else {
            "FULL"
        };
        let _ = self.conn.execute_batch(&format!(
            "PRAGMA foreign_keys = ON; PRAGMA synchronous = {sync_mode};"
        ));
    }
}

/// Executes SQLite's documented 12-step atomic table rebuild (or `PurgeTable` with
/// self-referencing FKs) under `RebuildPragmaGuard` with pre-backup, quarantine preservation,
/// undo fencing, and mandatory `PRAGMA foreign_key_check`.
#[allow(clippy::too_many_lines)]
pub(super) fn apply_rebuild_schema_op(
    conn: &mut Connection,
    op: &SchemaOp,
    mut preview: SchemaImpactReport,
    backup_path: Option<&std::path::Path>,
    undo_flag_update: Option<(i64, i64)>,
    record_sync: bool,
) -> Result<CommandOutcome, StorageError> {
    let ts = now_ms();
    let op_json = serde_json::to_string(op)?;

    let mut guard = RebuildPragmaGuard::enter(conn)?;
    let tx = guard
        .conn_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;

    let mut extra_soft_warnings = 0u64;

    let (target_table_id, target_column_id, target_relation_id) = match op {
        SchemaOp::ChangeColumnType {
            table_id,
            column_id,
            new_type,
            new_config,
        } => {
            extra_soft_warnings = rebuild_for_type_change(
                &tx,
                *table_id,
                *column_id,
                *new_type,
                new_config,
                &mut preview,
            )?;
            (Some(*table_id), Some(*column_id), None)
        }
        SchemaOp::UpdateColumnConfig {
            table_id,
            column_id,
            new_config,
        } => {
            let col = load_column(&tx, *table_id, *column_id)?;
            extra_soft_warnings = rebuild_for_type_change(
                &tx,
                *table_id,
                *column_id,
                col.field_type,
                new_config,
                &mut preview,
            )?;
            let fw = crate::formulas::backfill_dependent_formulas_for_column(
                &tx, *table_id, *column_id, true,
            )?;
            extra_soft_warnings = extra_soft_warnings.saturating_add(fw);
            (Some(*table_id), Some(*column_id), None)
        }
        SchemaOp::PurgeColumn {
            table_id,
            column_id,
            confirm_irreversible,
        } => {
            if !confirm_irreversible {
                return Err(StorageError::ConfirmationRequired);
            }
            let col = load_column(&tx, *table_id, *column_id)?;
            if col.archived_at.is_none() {
                return Err(StorageError::InvalidState {
                    code: "must_archive_before_purge",
                });
            }
            rebuild_for_purge_column(&tx, *table_id, *column_id)?;
            (Some(*table_id), Some(*column_id), None)
        }
        SchemaOp::PurgeTable {
            table_id,
            confirm_irreversible,
        } => {
            if !confirm_irreversible {
                return Err(StorageError::ConfirmationRequired);
            }
            let tbl = catalog::load_table(&tx, *table_id)?;
            if tbl.archived_at.is_none() {
                return Err(StorageError::InvalidState {
                    code: "must_archive_before_purge",
                });
            }
            let rels = catalog::load_all_relations(&tx)?;
            if rels
                .iter()
                .any(|r| r.source_table_id != *table_id && r.target_table_id == *table_id)
            {
                return Err(StorageError::InvalidState {
                    code: "table_referenced_by_relation",
                });
            }
            // Drop any M:N join tables owned by this table (including self-relations).
            for r in rels
                .iter()
                .filter(|r| r.source_table_id == *table_id || r.target_table_id == *table_id)
            {
                if let Some(join_name) = &r.join_table_name {
                    let q = quote_ident(join_name);
                    tx.execute_batch(&format!("DROP TABLE IF EXISTS {q};"))?;
                }
            }
            tx.execute(
                "DELETE FROM _skra_cell_issues WHERE table_id = ?1",
                params![table_id.as_bytes().as_slice()],
            )?;
            if crate::sync_bridge::schema_v4::has_sync_v4_tables(&tx)? {
                crate::sync_bridge::schema_v4::ensure_sync_v4_extensions(&tx)?;
                let mut stmt =
                    tx.prepare("SELECT script_id FROM _skra_scripts WHERE table_id = ?1")?;
                let mut rows = stmt.query(params![table_id.as_bytes().as_slice()])?;
                let mut script_ids: Vec<[u8; 16]> = Vec::new();
                while let Some(r) = rows.next()? {
                    let id_b: Vec<u8> = r.get(0)?;
                    if let Ok(arr) = <[u8; 16]>::try_from(id_b.as_slice()) {
                        script_ids.push(arr);
                    }
                }
                drop(rows);
                drop(stmt);
                for sid in &script_ids {
                    crate::sync_bridge::schema_v4::mark_entity_purged(&tx, "script", sid, ts)?;
                }
            }
            tx.execute(
                "DELETE FROM _skra_scripts WHERE table_id = ?1",
                params![table_id.as_bytes().as_slice()],
            )?;
            crate::schema_v5::delete_v5_rows_for_table(&tx, *table_id)?;
            tx.execute(
                "DELETE FROM _skra_relations WHERE source_table_id = ?1 OR target_table_id = ?1",
                params![table_id.as_bytes().as_slice()],
            )?;
            tx.execute(
                "DELETE FROM _skra_columns WHERE table_id = ?1",
                params![table_id.as_bytes().as_slice()],
            )?;
            tx.execute(
                "DELETE FROM _skra_tables WHERE table_id = ?1",
                params![table_id.as_bytes().as_slice()],
            )?;
            fts::delete_table_fts(&tx, *table_id)?;
            drop_all_readable_views(&tx)?;
            let phys_q = quote_ident(&tbl.physical_name);
            tx.execute_batch(&format!("DROP TABLE IF EXISTS {phys_q};"))?;
            (Some(*table_id), None, None)
        }
        SchemaOp::UpdateRelationOnDelete {
            relation_id,
            new_on_delete,
        } => {
            let rel = catalog::load_relation(&tx, *relation_id)?;
            tx.execute(
                "UPDATE _skra_relations SET on_delete = ?1 WHERE relation_id = ?2",
                params![new_on_delete.as_tag(), relation_id.as_bytes().as_slice()],
            )?;
            if rel.kind != RelationKind::ManyToMany {
                rebuild_table_preserve_rows(&tx, rel.source_table_id)?;
            }
            (
                Some(rel.source_table_id),
                Some(rel.source_column_id),
                Some(*relation_id),
            )
        }
        _ => {
            return Err(StorageError::CorruptedCatalog(
                "non-rebuild schema op routed to rebuild path".to_owned(),
            ));
        }
    };

    rebuild_readable_views(&tx)?;

    if let Some((tx_seq, new_undone_flag)) = undo_flag_update {
        // When replaying a reversible UpdateColumnConfig during Undo/Redo (e.g. Select option
        // quarantine/recovery on soft-deleted rows), preserve history and toggle `undone`.
        tx.execute(
            "UPDATE _skra_undo_log SET undone = ?1 WHERE tx_seq = ?2",
            params![new_undone_flag, tx_seq],
        )?;
    } else {
        // Fence Undo/Redo across forward rebuild/irreversible operations so prior typed actions never wedge.
        tx.execute("DELETE FROM _skra_undo_log", [])?;
    }

    // Mandatory SQLite Step 10: verify zero foreign-key violations before COMMIT.
    let violations = count_fk_violations(&tx)?;
    if violations > 0 {
        return Err(StorageError::ForeignKeyCheckFailed { violations });
    }

    let next_ver = catalog::bump_schema_version(&tx)?;
    record_migration(&tx, next_ver.0, &op_json, &preview, backup_path, ts)?;
    if record_sync {
        catalog::record_sync_op(
            &tx,
            SyncOpKind::SchemaOp,
            target_table_id,
            None,
            target_column_id,
            &serde_json::to_value(op)?,
        )?;
    }

    tx.commit()?;
    Ok(CommandOutcome {
        tx_id: None,
        table_id: target_table_id,
        column_id: target_column_id,
        relation_id: target_relation_id,
        record_id: None,
        soft_warnings: preview.quarantine_rows.saturating_add(extra_soft_warnings),
        schema_impact: Some(preview),
    })
}

#[allow(clippy::too_many_lines)]
fn rebuild_for_type_change(
    tx: &Connection,
    table_id: TableId,
    column_id: ColumnId,
    new_type: FieldType,
    new_config: &TypeConfig,
    report: &mut SchemaImpactReport,
) -> Result<u64, StorageError> {
    let table = catalog::load_table(tx, table_id)?;
    let old_col = load_column(tx, table_id, column_id)?;
    if is_relation_field(old_col.field_type) || is_relation_field(new_type) {
        return Err(StorageError::InvalidState {
            code: "use_relation_ops_for_relations",
        });
    }
    if old_col.field_type == FieldType::Formula || new_type == FieldType::Formula {
        return Err(StorageError::InvalidState {
            code: "cannot_change_formula_column_type",
        });
    }
    validate_type_config(new_type, new_config)?;
    validate_rollup_type_config(tx, table_id, new_type, new_config)?;

    // Load prior quarantine values BEFORE clearing `_skra_cell_issues` so chained
    // `ChangeColumnType` / `UpdateColumnConfig` never lose quarantined user data!
    let quarantine_map = load_column_quarantine_map(tx, table_id, column_id)?;

    let new_constraints = effective_constraints_for_type(&old_col.constraints, new_type);
    let new_default =
        reconcile_default_value(old_col.default_value.as_ref(), new_type, new_config)?;

    let ts = now_ms();
    let cfg_json = serde_json::to_string(new_config)?;
    let con_json = serde_json::to_string(&new_constraints)?;
    let def_json = new_default
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    tx.execute(
        "UPDATE _skra_columns
         SET field_type = ?1, type_config_json = ?2, constraints_json = ?3,
             default_value_json = ?4, updated_at = ?5
         WHERE table_id = ?6 AND column_id = ?7",
        params![
            new_type.as_tag(),
            cfg_json,
            con_json,
            def_json,
            ts,
            table_id.as_bytes().as_slice(),
            column_id.as_bytes().as_slice(),
        ],
    )?;

    let new_cols = catalog::load_table_columns(tx, table_id)?;
    let all_tables = catalog::load_all_tables(tx)?;
    let all_rels = catalog::load_all_relations(tx)?;

    // Drop views BEFORE creating `<phys>__rebuild` to prevent any view/table name collision.
    drop_all_readable_views(tx)?;

    let rebuild_name = format!("{}__rebuild", table.physical_name);
    create_physical_table(tx, &rebuild_name, &new_cols, &all_rels, &all_tables)?;

    // Build column selection & copy rows with deterministic conversion + quarantine preservation.
    let phys_cols: Vec<&ColumnDef> = new_cols
        .iter()
        .filter(|c| c.field_type.has_physical_column())
        .collect();

    let mut select_names = vec![
        "_id".to_owned(),
        "_created_at".to_owned(),
        "_updated_at".to_owned(),
        "_deleted_at".to_owned(),
    ];
    for c in &phys_cols {
        select_names.push(quote_ident(&c.physical_name));
    }

    let old_table_q = quote_ident(&table.physical_name);
    let new_table_q = quote_ident(&rebuild_name);
    let select_sql = format!("SELECT {} FROM {old_table_q}", select_names.join(", "));
    let placeholders: Vec<String> = (1..=select_names.len()).map(|i| format!("?{i}")).collect();
    let insert_sql = format!(
        "INSERT INTO {new_table_q} ({}) VALUES ({})",
        select_names.join(", "),
        placeholders.join(", ")
    );

    let mut read_stmt = tx.prepare(&select_sql)?;
    let mut rows = read_stmt.query([])?;
    let mut all_rows: Vec<Vec<SqlValue>> = Vec::new();
    while let Some(r) = rows.next()? {
        let mut vals = Vec::with_capacity(select_names.len());
        for i in 0..select_names.len() {
            vals.push(r.get::<_, SqlValue>(i)?);
        }
        all_rows.push(vals);
    }
    drop(rows);
    drop(read_stmt);

    // Clear stale issues for this column before writing fresh quarantine & soft warnings.
    tx.execute(
        "DELETE FROM _skra_cell_issues WHERE table_id = ?1 AND column_id = ?2",
        params![
            table_id.as_bytes().as_slice(),
            column_id.as_bytes().as_slice()
        ],
    )?;

    let target_col_pos = phys_cols
        .iter()
        .position(|c| c.id == column_id)
        .map(|i| i + 4);

    let mut insert_stmt = tx.prepare(&insert_sql)?;
    report.quarantine_rows = 0;
    report.convertible_rows = 0;
    report.total_rows = 0;

    for mut row_vals in all_rows {
        let record_id = match &row_vals[0] {
            SqlValue::Blob(b) => RecordId::from_slice(b)?,
            _ => {
                return Err(StorageError::CorruptedCatalog(
                    "non-blob _id during table rebuild".to_owned(),
                ));
            }
        };
        let is_active = matches!(row_vals[3], SqlValue::Null);
        if is_active {
            report.total_rows = report.total_rows.saturating_add(1);
        }

        if let Some(pos) = target_col_pos {
            let decoded = decode_sql_value(
                row_vals[pos].clone(),
                old_col.field_type,
                &old_col.type_config,
            )?;
            match convert_with_quarantine(
                &decoded,
                quarantine_map.get(&record_id).map(String::as_str),
                new_type,
                new_config,
            )? {
                ConversionResult::Converted(converted) => {
                    let encoded =
                        encode_cell_value(&converted, new_type, new_config).map_err(|code| {
                            StorageError::CorruptedCatalog(format!(
                                "failed to encode converted cell: {code:?}"
                            ))
                        })?;
                    row_vals[pos] = encoded;
                    if is_active {
                        report.convertible_rows = report.convertible_rows.saturating_add(1);
                    }
                }
                ConversionResult::Quarantine {
                    raw_value_json,
                    reason,
                } => {
                    row_vals[pos] = SqlValue::Null;
                    if is_active {
                        report.quarantine_rows = report.quarantine_rows.saturating_add(1);
                    }
                    let details = serde_json::json!({
                        "from_type": old_col.field_type.as_tag(),
                        "to_type": new_type.as_tag(),
                        "reason": reason,
                    });
                    catalog::upsert_cell_issue(
                        tx,
                        table_id,
                        record_id,
                        column_id,
                        &raw_value_json,
                        IssueKind::TypeConversion,
                        IssueSeverity::Quarantine,
                        &serde_json::to_string(&details)?,
                    )?;
                }
            }
        }

        insert_stmt.execute(rusqlite::params_from_iter(row_vals.iter()))?;
    }
    drop(insert_stmt);

    tx.execute_batch(&format!(
        "DROP TABLE {old_table_q};
         ALTER TABLE {new_table_q} RENAME TO {old_table_q};"
    ))?;

    // Validate converted active rows against column constraints BEFORE building UNIQUE index.
    let updated_col = load_column(tx, table_id, column_id)?;
    let (_, hard_errors, soft_warnings) =
        evaluate_column_constraints(tx, &table, &updated_col, &updated_col.constraints)?;
    if !hard_errors.is_empty() {
        return Err(StorageError::ValidationFailed(hard_errors));
    }
    let soft_count = u64::try_from(soft_warnings.len()).unwrap_or(0);
    for (rid, w) in soft_warnings {
        catalog::upsert_cell_issue(
            tx,
            table_id,
            rid,
            w.column_id,
            &w.raw_value_json,
            w.issue_kind,
            IssueSeverity::Warning,
            &w.details_json,
        )?;
    }

    create_table_indexes(tx, &table.physical_name, &new_cols)?;
    fts::rebuild_table_fts(tx, table_id)?;
    Ok(soft_count)
}

fn rebuild_for_purge_column(
    tx: &Connection,
    table_id: TableId,
    column_id: ColumnId,
) -> Result<(), StorageError> {
    let rels = catalog::load_all_relations(tx)?;
    for rel in rels.iter().filter(|r| r.source_column_id == column_id) {
        if let Some(jname) = &rel.join_table_name {
            let q = quote_ident(jname);
            tx.execute_batch(&format!("DROP TABLE IF EXISTS {q};"))?;
        }
    }
    tx.execute(
        "DELETE FROM _skra_cell_issues WHERE table_id = ?1 AND column_id = ?2",
        params![
            table_id.as_bytes().as_slice(),
            column_id.as_bytes().as_slice()
        ],
    )?;
    tx.execute(
        "DELETE FROM _skra_relations WHERE source_column_id = ?1",
        params![column_id.as_bytes().as_slice()],
    )?;
    tx.execute(
        "DELETE FROM _skra_columns WHERE table_id = ?1 AND column_id = ?2",
        params![
            table_id.as_bytes().as_slice(),
            column_id.as_bytes().as_slice()
        ],
    )?;

    rebuild_table_preserve_rows(tx, table_id)?;
    fts::rebuild_table_fts(tx, table_id)?;
    Ok(())
}

fn rebuild_table_preserve_rows(tx: &Connection, table_id: TableId) -> Result<(), StorageError> {
    let table = catalog::load_table(tx, table_id)?;
    let cols = catalog::load_table_columns(tx, table_id)?;
    let all_tables = catalog::load_all_tables(tx)?;
    let all_rels = catalog::load_all_relations(tx)?;

    drop_all_readable_views(tx)?;

    let rebuild_name = format!("{}__rebuild", table.physical_name);
    create_physical_table(tx, &rebuild_name, &cols, &all_rels, &all_tables)?;

    let mut col_names = vec![
        "_id".to_owned(),
        "_created_at".to_owned(),
        "_updated_at".to_owned(),
        "_deleted_at".to_owned(),
    ];
    for c in cols.iter().filter(|c| c.field_type.has_physical_column()) {
        col_names.push(quote_ident(&c.physical_name));
    }

    let old_q = quote_ident(&table.physical_name);
    let new_q = quote_ident(&rebuild_name);
    let list = col_names.join(", ");
    tx.execute_batch(&format!(
        "INSERT INTO {new_q} ({list}) SELECT {list} FROM {old_q};
         DROP TABLE {old_q};
         ALTER TABLE {new_q} RENAME TO {old_q};"
    ))?;
    create_table_indexes(tx, &table.physical_name, &cols)?;
    Ok(())
}

pub(crate) fn count_fk_violations(conn: &Connection) -> Result<usize, StorageError> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let mut rows = stmt.query([])?;
    let mut count = 0usize;
    while rows.next()?.is_some() {
        count = count.saturating_add(1);
    }
    Ok(count)
}
