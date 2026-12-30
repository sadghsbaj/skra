//! Fast-path transactional schema operations (DDL without 12-step table rebuild).

use std::collections::HashSet;

use rusqlite::{Connection, TransactionBehavior, params};
use skra_model::{
    ColumnConstraints, ColumnId, ColumnSpec, CommandOutcome, FieldType, IssueSeverity, RelationId,
    RelationKind, SchemaImpactReport, SchemaOp, SyncOpKind, TableId, TypeConfig, ValidationIssue,
};

use super::formula_guards::{
    analyze_and_validate_formula_config, apply_script_schema_op,
    validate_formula_column_for_restore,
};
use super::validation::{
    evaluate_column_constraints, is_relation_field, reconcile_default_value,
    validate_column_relation_on_restore, validate_column_spec, validate_constraints,
    validate_rollup_type_config, validate_table_relations_on_restore, validate_type_config,
};
use super::{insert_column_catalog, load_column, map_unique_err, record_migration};
use crate::catalog::{self, now_ms};
use crate::convert::encode_cell_value;
use crate::ddl::{
    column_ddl_clause, create_join_table, create_physical_table, create_table_indexes, quote_ident,
    rebuild_readable_views, sync_column_fk_index, sync_column_unique_index,
};
use crate::error::StorageError;
use crate::fts;
use crate::undo::{UndoAction, record_undo_tx};

#[allow(clippy::too_many_lines)]
pub(super) fn apply_fast_schema_op(
    conn: &mut Connection,
    op: &SchemaOp,
    preview: &SchemaImpactReport,
    backup_path: Option<&std::path::Path>,
    record_undo: bool,
    undo_flag_update: Option<(i64, i64)>,
    record_sync: bool,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ts = now_ms();
    let op_json = serde_json::to_string(op)?;
    let mut canonical_op: Option<SchemaOp> = None;

    let mut outcome = CommandOutcome {
        tx_id: None,
        table_id: None,
        column_id: None,
        relation_id: None,
        record_id: None,
        soft_warnings: 0,
        schema_impact: Some(preview.clone()),
    };

    let mut undo_pair: Option<(String, Vec<UndoAction>, Vec<UndoAction>)> = None;

    match op {
        SchemaOp::CreateTable {
            table_id,
            api_name,
            display_name,
            description,
            columns,
        } => {
            for spec in columns {
                validate_column_spec(&tx, *table_id, spec)?;
            }
            let tid = table_id.unwrap_or_else(TableId::new_v7);
            let phys = tid.physical_name();
            let sort_order: i64 = tx.query_row(
                "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM _skra_tables",
                [],
                |r| r.get(0),
            )?;

            tx.execute(
                "INSERT INTO _skra_tables(
                    table_id, physical_name, api_name, display_name, description,
                    sort_order, created_at, updated_at, archived_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
                params![
                    tid.as_bytes().as_slice(),
                    phys,
                    api_name.as_str(),
                    display_name.as_str(),
                    description,
                    sort_order,
                    ts,
                    ts,
                ],
            )
            .map_err(|e| map_unique_err(e, api_name.as_str()))?;

            let mut col_defs = Vec::with_capacity(columns.len());
            for (idx, spec) in columns.iter().enumerate() {
                let col_def =
                    insert_column_catalog(&tx, tid, spec, i64::try_from(idx).unwrap_or(0), ts)?;
                col_defs.push(col_def);
            }

            let all_tables = catalog::load_all_tables(&tx)?;
            let all_rels = catalog::load_all_relations(&tx)?;
            create_physical_table(&tx, &phys, &col_defs, &all_rels, &all_tables)?;
            create_table_indexes(&tx, &phys, &col_defs)?;
            rebuild_readable_views(&tx)?;

            outcome.table_id = Some(tid);
            canonical_op = Some(SchemaOp::CreateTable {
                table_id: Some(tid),
                api_name: api_name.clone(),
                display_name: display_name.clone(),
                description: description.clone(),
                columns: col_defs
                    .iter()
                    .map(|c| ColumnSpec {
                        column_id: Some(c.id),
                        api_name: c.api_name.clone(),
                        display_name: c.display_name.clone(),
                        field_type: c.field_type,
                        type_config: c.type_config.clone(),
                        constraints: c.constraints.clone(),
                        default_value: c.default_value.clone(),
                    })
                    .collect(),
            });
            undo_pair = Some((
                "schema.create_table".to_owned(),
                vec![UndoAction::Schema(SchemaOp::RestoreTable { table_id: tid })],
                vec![UndoAction::Schema(SchemaOp::ArchiveTable { table_id: tid })],
            ));
        }
        SchemaOp::RenameTableDisplay {
            table_id,
            new_display_name,
        } => {
            let old = catalog::load_table(&tx, *table_id)?;
            tx.execute(
                "UPDATE _skra_tables SET display_name = ?1, updated_at = ?2 WHERE table_id = ?3",
                params![
                    new_display_name.as_str(),
                    ts,
                    table_id.as_bytes().as_slice()
                ],
            )
            .map_err(|e| map_unique_err(e, new_display_name.as_str()))?;
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            undo_pair = Some((
                "schema.rename_table_display".to_owned(),
                vec![UndoAction::Schema(op.clone())],
                vec![UndoAction::Schema(SchemaOp::RenameTableDisplay {
                    table_id: *table_id,
                    new_display_name: old.display_name,
                })],
            ));
        }
        SchemaOp::RenameTableApi {
            table_id,
            new_api_name,
        } => {
            let old = catalog::load_table(&tx, *table_id)?;
            tx.execute(
                "UPDATE _skra_tables SET api_name = ?1, updated_at = ?2 WHERE table_id = ?3",
                params![new_api_name.as_str(), ts, table_id.as_bytes().as_slice()],
            )
            .map_err(|e| map_unique_err(e, new_api_name.as_str()))?;
            outcome.table_id = Some(*table_id);
            undo_pair = Some((
                "schema.rename_table_api".to_owned(),
                vec![UndoAction::Schema(op.clone())],
                vec![UndoAction::Schema(SchemaOp::RenameTableApi {
                    table_id: *table_id,
                    new_api_name: old.api_name,
                })],
            ));
        }
        SchemaOp::ArchiveTable { table_id } => {
            let tbl = catalog::load_table(&tx, *table_id)?;
            if tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_already_archived",
                });
            }
            tx.execute(
                "UPDATE _skra_tables SET archived_at = ?1, updated_at = ?1 WHERE table_id = ?2",
                params![ts, table_id.as_bytes().as_slice()],
            )?;
            fts::delete_table_fts(&tx, *table_id)?;
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            undo_pair = Some((
                "schema.archive_table".to_owned(),
                vec![UndoAction::Schema(SchemaOp::ArchiveTable {
                    table_id: *table_id,
                })],
                vec![UndoAction::Schema(SchemaOp::RestoreTable {
                    table_id: *table_id,
                })],
            ));
        }
        SchemaOp::RestoreTable { table_id } => {
            let tbl = catalog::load_table(&tx, *table_id)?;
            if tbl.archived_at.is_none() {
                return Err(StorageError::InvalidState {
                    code: "table_not_archived",
                });
            }

            // Re-validate active outgoing 1:N FKs and prune stale M:N links pointing to deleted rows.
            let pruned_mn = validate_table_relations_on_restore(&tx, &tbl, record_sync)?;

            tx.execute(
                "UPDATE _skra_tables SET archived_at = NULL, updated_at = ?1 WHERE table_id = ?2",
                params![ts, table_id.as_bytes().as_slice()],
            )
            .map_err(|e| map_unique_err(e, tbl.display_name.as_str()))?;
            let mut restored_materialized_formulas = Vec::new();
            for col in catalog::load_table_columns(&tx, *table_id)? {
                if col.archived_at.is_none() && col.field_type == FieldType::Rollup {
                    validate_rollup_type_config(&tx, *table_id, col.field_type, &col.type_config)?;
                }
                if col.archived_at.is_none() && col.field_type == FieldType::Formula {
                    let refreshed = validate_formula_column_for_restore(
                        &tx,
                        *table_id,
                        col.id,
                        &col.type_config,
                    )?;
                    let mut updated_cfg = col.type_config.clone();
                    let is_materialized = !refreshed.volatile;
                    updated_cfg.formula = Some(refreshed);
                    let cfg_json = serde_json::to_string(&updated_cfg)?;
                    tx.execute(
                        "UPDATE _skra_columns SET type_config_json = ?1, updated_at = ?2
                         WHERE table_id = ?3 AND column_id = ?4",
                        params![
                            cfg_json,
                            ts,
                            table_id.as_bytes().as_slice(),
                            col.id.as_bytes().as_slice(),
                        ],
                    )?;
                    if is_materialized {
                        restored_materialized_formulas.push(col.id);
                    }
                }
            }
            if !restored_materialized_formulas.is_empty() {
                let fw = crate::formulas::backfill_table_formulas(
                    &tx,
                    *table_id,
                    &restored_materialized_formulas,
                )?;
                outcome.soft_warnings = outcome.soft_warnings.saturating_add(fw);
            }
            fts::rebuild_table_fts(&tx, *table_id)?;
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            if pruned_mn > 0 {
                tx.execute("DELETE FROM _skra_undo_log", [])?;
            } else {
                undo_pair = Some((
                    "schema.restore_table".to_owned(),
                    vec![UndoAction::Schema(SchemaOp::RestoreTable {
                        table_id: *table_id,
                    })],
                    vec![UndoAction::Schema(SchemaOp::ArchiveTable {
                        table_id: *table_id,
                    })],
                ));
            }
        }
        SchemaOp::AddColumn { table_id, column } => {
            let tbl = catalog::load_table(&tx, *table_id)?;
            if tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_is_archived",
                });
            }
            validate_column_spec(&tx, Some(*table_id), column)?;
            let mut effective_col_spec = (**column).clone();
            let cand_cid = effective_col_spec
                .column_id
                .unwrap_or_else(ColumnId::new_v7);
            effective_col_spec.column_id = Some(cand_cid);
            if let Some(enriched_formula) = analyze_and_validate_formula_config(
                &tx,
                *table_id,
                cand_cid,
                effective_col_spec.field_type,
                &effective_col_spec.type_config,
            )? {
                effective_col_spec.type_config.formula = Some(enriched_formula);
            }
            let sort_order: i64 = tx.query_row(
                "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM _skra_columns WHERE table_id = ?1",
                params![table_id.as_bytes().as_slice()],
                |r| r.get(0),
            )?;
            let col_def =
                insert_column_catalog(&tx, *table_id, &effective_col_spec, sort_order, ts)?;
            if let Some(clause) = column_ddl_clause(&col_def, None, None) {
                let tbl_q = quote_ident(&tbl.physical_name);
                tx.execute_batch(&format!("ALTER TABLE {tbl_q} ADD COLUMN {clause};"))?;

                if col_def.field_type == FieldType::Formula {
                    if col_def
                        .type_config
                        .formula
                        .as_ref()
                        .is_some_and(|f| !f.volatile)
                    {
                        let fw = crate::formulas::backfill_table_formulas(
                            &tx,
                            *table_id,
                            &[col_def.id],
                        )?;
                        outcome.soft_warnings = outcome.soft_warnings.saturating_add(fw);
                    }
                } else {
                    // Backfill existing active rows with default_value if configured.
                    if let Some(def_val) = &col_def.default_value
                        && !def_val.is_null()
                    {
                        let encoded =
                            encode_cell_value(def_val, col_def.field_type, &col_def.type_config)
                                .map_err(|code| {
                                    StorageError::ValidationFailed(vec![ValidationIssue {
                                        table_id: *table_id,
                                        record_id: None,
                                        column_id: col_def.id,
                                        code,
                                    }])
                                })?;
                        let col_q = quote_ident(&col_def.physical_name);
                        tx.execute(
                            &format!("UPDATE {tbl_q} SET {col_q} = ?1 WHERE _deleted_at IS NULL"),
                            params![encoded],
                        )?;
                    }

                    // Validate all existing active rows against the new column's constraints.
                    let (_, hard_errors, soft_warnings) =
                        evaluate_column_constraints(&tx, &tbl, &col_def, &col_def.constraints)?;
                    if !hard_errors.is_empty() {
                        return Err(StorageError::ValidationFailed(hard_errors));
                    }
                    outcome.soft_warnings = u64::try_from(soft_warnings.len()).unwrap_or(0);
                    for (rid, w) in soft_warnings {
                        catalog::upsert_cell_issue(
                            &tx,
                            *table_id,
                            rid,
                            w.column_id,
                            &w.raw_value_json,
                            w.issue_kind,
                            IssueSeverity::Warning,
                            &w.details_json,
                        )?;
                    }

                    sync_column_unique_index(&tx, &tbl.physical_name, &col_def)?;
                    if col_def.default_value.as_ref().is_some_and(|v| !v.is_null()) {
                        fts::rebuild_table_fts(&tx, *table_id)?;
                    }
                }
            }
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            outcome.column_id = Some(col_def.id);
            canonical_op = Some(SchemaOp::AddColumn {
                table_id: *table_id,
                column: Box::new(effective_col_spec),
            });
            undo_pair = Some((
                "schema.add_column".to_owned(),
                vec![UndoAction::Schema(SchemaOp::RestoreColumn {
                    table_id: *table_id,
                    column_id: col_def.id,
                })],
                vec![UndoAction::Schema(SchemaOp::ArchiveColumn {
                    table_id: *table_id,
                    column_id: col_def.id,
                })],
            ));
        }
        SchemaOp::RenameColumnDisplay {
            table_id,
            column_id,
            new_display_name,
        } => {
            let old = load_column(&tx, *table_id, *column_id)?;
            tx.execute(
                "UPDATE _skra_columns SET display_name = ?1, updated_at = ?2
                 WHERE table_id = ?3 AND column_id = ?4",
                params![
                    new_display_name.as_str(),
                    ts,
                    table_id.as_bytes().as_slice(),
                    column_id.as_bytes().as_slice(),
                ],
            )
            .map_err(|e| map_unique_err(e, new_display_name.as_str()))?;
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            outcome.column_id = Some(*column_id);
            undo_pair = Some((
                "schema.rename_column_display".to_owned(),
                vec![UndoAction::Schema(op.clone())],
                vec![UndoAction::Schema(SchemaOp::RenameColumnDisplay {
                    table_id: *table_id,
                    column_id: *column_id,
                    new_display_name: old.display_name,
                })],
            ));
        }
        SchemaOp::RenameColumnApi {
            table_id,
            column_id,
            new_api_name,
        } => {
            let old = load_column(&tx, *table_id, *column_id)?;
            tx.execute(
                "UPDATE _skra_columns SET api_name = ?1, updated_at = ?2
                 WHERE table_id = ?3 AND column_id = ?4",
                params![
                    new_api_name.as_str(),
                    ts,
                    table_id.as_bytes().as_slice(),
                    column_id.as_bytes().as_slice(),
                ],
            )
            .map_err(|e| map_unique_err(e, new_api_name.as_str()))?;
            outcome.table_id = Some(*table_id);
            outcome.column_id = Some(*column_id);
            undo_pair = Some((
                "schema.rename_column_api".to_owned(),
                vec![UndoAction::Schema(op.clone())],
                vec![UndoAction::Schema(SchemaOp::RenameColumnApi {
                    table_id: *table_id,
                    column_id: *column_id,
                    new_api_name: old.api_name,
                })],
            ));
        }
        SchemaOp::UpdateColumnConfig {
            table_id,
            column_id,
            new_config,
        } => {
            let old = load_column(&tx, *table_id, *column_id)?;
            let mut effective_cfg = new_config.clone();
            validate_type_config(old.field_type, &effective_cfg)?;
            if let Some(enriched_formula) = analyze_and_validate_formula_config(
                &tx,
                *table_id,
                *column_id,
                old.field_type,
                &effective_cfg,
            )? {
                effective_cfg.formula = Some(enriched_formula);
            }
            if is_relation_field(old.field_type)
                && (effective_cfg.target_table_id != old.type_config.target_table_id
                    || effective_cfg.relation_id != old.type_config.relation_id)
            {
                return Err(StorageError::InvalidState {
                    code: "cannot_mutate_relation_target",
                });
            }
            let new_default = reconcile_default_value(
                old.default_value.as_ref(),
                old.field_type,
                &effective_cfg,
            )?;
            let default_changed = new_default != old.default_value;
            let def_json = new_default
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let cfg_json = serde_json::to_string(&effective_cfg)?;
            tx.execute(
                "UPDATE _skra_columns
                 SET type_config_json = ?1, default_value_json = ?2, updated_at = ?3
                 WHERE table_id = ?4 AND column_id = ?5",
                params![
                    cfg_json,
                    def_json,
                    ts,
                    table_id.as_bytes().as_slice(),
                    column_id.as_bytes().as_slice(),
                ],
            )?;
            if old.field_type == FieldType::Formula {
                let tbl = catalog::load_table(&tx, *table_id)?;
                let tbl_q = quote_ident(&tbl.physical_name);
                let col_q = quote_ident(&old.physical_name);
                if effective_cfg.formula.as_ref().is_some_and(|f| f.volatile) {
                    tx.execute(&format!("UPDATE {tbl_q} SET {col_q} = NULL"), [])?;
                    tx.execute(
                        "DELETE FROM _skra_cell_issues
                         WHERE table_id = ?1 AND column_id = ?2 AND issue_kind = 'formula_error'",
                        params![
                            table_id.as_bytes().as_slice(),
                            column_id.as_bytes().as_slice()
                        ],
                    )?;
                    fts::rebuild_table_fts(&tx, *table_id)?;
                } else {
                    // Null out stale values on BOTH active and soft-deleted rows before backfill
                    // so changing `result_type` never fails decoding old values in `get_record`
                    // or during subsequent `RestoreRecord`.
                    tx.execute(&format!("UPDATE {tbl_q} SET {col_q} = NULL"), [])?;
                    let fw =
                        crate::formulas::backfill_table_formulas(&tx, *table_id, &[*column_id])?;
                    let cfw = crate::formulas::backfill_dependent_formulas_for_column(
                        &tx, *table_id, *column_id, false,
                    )?;
                    outcome.soft_warnings =
                        outcome.soft_warnings.saturating_add(fw).saturating_add(cfw);
                }
            }
            if matches!(
                old.field_type,
                FieldType::SingleSelect | FieldType::MultiSelect
            ) {
                fts::rebuild_table_fts(&tx, *table_id)?;
            }
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            outcome.column_id = Some(*column_id);
            if default_changed {
                // Fence undo if clearing an invalidated default value would otherwise be lossy.
                tx.execute("DELETE FROM _skra_undo_log", [])?;
            } else {
                undo_pair = Some((
                    "schema.update_column_config".to_owned(),
                    vec![UndoAction::Schema(op.clone())],
                    vec![UndoAction::Schema(SchemaOp::UpdateColumnConfig {
                        table_id: *table_id,
                        column_id: *column_id,
                        new_config: old.type_config,
                    })],
                ));
            }
        }
        SchemaOp::UpdateColumnConstraints {
            table_id,
            column_id,
            new_constraints,
        } => {
            let tbl = catalog::load_table(&tx, *table_id)?;
            let old = load_column(&tx, *table_id, *column_id)?;
            validate_constraints(old.field_type, new_constraints)?;

            // Validate all active rows BEFORE persisting constraints or creating UNIQUE index.
            if old.field_type.has_physical_column() && old.field_type != FieldType::Formula {
                let (_, hard_errors, soft_warnings) =
                    evaluate_column_constraints(&tx, &tbl, &old, new_constraints)?;
                if !hard_errors.is_empty() {
                    return Err(StorageError::ValidationFailed(hard_errors));
                }

                // Refresh soft constraint warnings (leaving type_conversion & formula_error intact).
                tx.execute(
                    "DELETE FROM _skra_cell_issues
                     WHERE table_id = ?1 AND column_id = ?2
                       AND issue_kind NOT IN ('type_conversion', 'formula_error')",
                    params![
                        table_id.as_bytes().as_slice(),
                        column_id.as_bytes().as_slice(),
                    ],
                )?;
                outcome.soft_warnings = outcome
                    .soft_warnings
                    .saturating_add(u64::try_from(soft_warnings.len()).unwrap_or(0));
                for (rid, w) in soft_warnings {
                    catalog::upsert_cell_issue(
                        &tx,
                        *table_id,
                        rid,
                        w.column_id,
                        &w.raw_value_json,
                        w.issue_kind,
                        IssueSeverity::Warning,
                        &w.details_json,
                    )?;
                }
            }

            let con_json = serde_json::to_string(new_constraints)?;
            tx.execute(
                "UPDATE _skra_columns SET constraints_json = ?1, updated_at = ?2
                 WHERE table_id = ?3 AND column_id = ?4",
                params![
                    con_json,
                    ts,
                    table_id.as_bytes().as_slice(),
                    column_id.as_bytes().as_slice(),
                ],
            )?;
            let updated_col = load_column(&tx, *table_id, *column_id)?;
            sync_column_unique_index(&tx, &tbl.physical_name, &updated_col)?;
            outcome.table_id = Some(*table_id);
            outcome.column_id = Some(*column_id);
            undo_pair = Some((
                "schema.update_column_constraints".to_owned(),
                vec![UndoAction::Schema(op.clone())],
                vec![UndoAction::Schema(SchemaOp::UpdateColumnConstraints {
                    table_id: *table_id,
                    column_id: *column_id,
                    new_constraints: old.constraints,
                })],
            ));
        }
        SchemaOp::ReorderColumns {
            table_id,
            ordered_column_ids,
        } => {
            let _ = catalog::load_table(&tx, *table_id)?;
            let old_cols = catalog::load_table_columns(&tx, *table_id)?;
            let known_ids: HashSet<ColumnId> = old_cols.iter().map(|c| c.id).collect();
            let mut seen = HashSet::new();
            for cid in ordered_column_ids {
                if !known_ids.contains(cid) {
                    return Err(StorageError::ColumnNotFound {
                        table_id: *table_id,
                        column_id: *cid,
                    });
                }
                if !seen.insert(*cid) {
                    return Err(StorageError::InvalidState {
                        code: "duplicate_column_in_reorder",
                    });
                }
            }
            let old_order: Vec<ColumnId> = old_cols
                .iter()
                .filter(|c| c.archived_at.is_none())
                .map(|c| c.id)
                .collect();
            for (idx, cid) in ordered_column_ids.iter().enumerate() {
                tx.execute(
                    "UPDATE _skra_columns SET sort_order = ?1, updated_at = ?2
                     WHERE table_id = ?3 AND column_id = ?4",
                    params![
                        i64::try_from(idx).unwrap_or(0),
                        ts,
                        table_id.as_bytes().as_slice(),
                        cid.as_bytes().as_slice(),
                    ],
                )?;
            }
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            undo_pair = Some((
                "schema.reorder_columns".to_owned(),
                vec![UndoAction::Schema(op.clone())],
                vec![UndoAction::Schema(SchemaOp::ReorderColumns {
                    table_id: *table_id,
                    ordered_column_ids: old_order,
                })],
            ));
        }
        SchemaOp::ArchiveColumn {
            table_id,
            column_id,
        } => {
            let tbl = catalog::load_table(&tx, *table_id)?;
            let col = load_column(&tx, *table_id, *column_id)?;
            if col.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "column_already_archived",
                });
            }
            tx.execute(
                "UPDATE _skra_columns SET archived_at = ?1, updated_at = ?1
                 WHERE table_id = ?2 AND column_id = ?3",
                params![
                    ts,
                    table_id.as_bytes().as_slice(),
                    column_id.as_bytes().as_slice()
                ],
            )?;
            // Clear soft constraint warnings for archived column (leaving Quarantine intact).
            tx.execute(
                "DELETE FROM _skra_cell_issues
                 WHERE table_id = ?1 AND column_id = ?2 AND issue_kind != 'type_conversion'",
                params![
                    table_id.as_bytes().as_slice(),
                    column_id.as_bytes().as_slice(),
                ],
            )?;
            // Keep owning relation in sync if this column backs a relation.
            let rel_archived = tx.execute(
                "UPDATE _skra_relations SET archived_at = ?1
                 WHERE source_column_id = ?2 AND archived_at IS NULL",
                params![ts, column_id.as_bytes().as_slice()],
            )?;
            let archived_col = load_column(&tx, *table_id, *column_id)?;
            sync_column_unique_index(&tx, &tbl.physical_name, &archived_col)?;
            fts::rebuild_table_fts(&tx, *table_id)?;
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            outcome.column_id = Some(*column_id);
            if is_relation_field(col.field_type) || rel_archived > 0 {
                // Fence Undo/Redo just like ArchiveRelation so relation links/columns never replay inconsistently.
                tx.execute("DELETE FROM _skra_undo_log", [])?;
            } else {
                undo_pair = Some((
                    "schema.archive_column".to_owned(),
                    vec![UndoAction::Schema(op.clone())],
                    vec![UndoAction::Schema(SchemaOp::RestoreColumn {
                        table_id: *table_id,
                        column_id: *column_id,
                    })],
                ));
            }
        }
        SchemaOp::RestoreColumn {
            table_id,
            column_id,
        } => {
            let tbl = catalog::load_table(&tx, *table_id)?;
            let col = load_column(&tx, *table_id, *column_id)?;
            if col.archived_at.is_none() {
                return Err(StorageError::InvalidState {
                    code: "column_not_archived",
                });
            }

            // If this column backs a relation, verify target table is active and references are live!
            let pruned_mn = validate_column_relation_on_restore(&tx, &tbl, &col, record_sync)?;
            if col.field_type == FieldType::Rollup {
                validate_rollup_type_config(&tx, *table_id, col.field_type, &col.type_config)?;
            }
            let refreshed_formula = if col.field_type == FieldType::Formula {
                Some(validate_formula_column_for_restore(
                    &tx,
                    *table_id,
                    *column_id,
                    &col.type_config,
                )?)
            } else {
                None
            };

            tx.execute(
                "UPDATE _skra_columns SET archived_at = NULL, updated_at = ?1
                 WHERE table_id = ?2 AND column_id = ?3",
                params![
                    ts,
                    table_id.as_bytes().as_slice(),
                    column_id.as_bytes().as_slice()
                ],
            )
            .map_err(|e| map_unique_err(e, col.display_name.as_str()))?;
            if let Some(fcfg) = refreshed_formula {
                let mut updated_cfg = col.type_config.clone();
                let is_materialized = !fcfg.volatile;
                updated_cfg.formula = Some(fcfg);
                let cfg_json = serde_json::to_string(&updated_cfg)?;
                tx.execute(
                    "UPDATE _skra_columns SET type_config_json = ?1, updated_at = ?2
                     WHERE table_id = ?3 AND column_id = ?4",
                    params![
                        cfg_json,
                        ts,
                        table_id.as_bytes().as_slice(),
                        column_id.as_bytes().as_slice(),
                    ],
                )?;
                if is_materialized {
                    let fw =
                        crate::formulas::backfill_table_formulas(&tx, *table_id, &[*column_id])?;
                    outcome.soft_warnings = outcome.soft_warnings.saturating_add(fw);
                } else {
                    let tbl_q = quote_ident(&tbl.physical_name);
                    let col_q = quote_ident(&col.physical_name);
                    tx.execute(&format!("UPDATE {tbl_q} SET {col_q} = NULL"), [])?;
                }
            }
            tx.execute(
                "UPDATE _skra_relations SET archived_at = NULL
                 WHERE source_column_id = ?1",
                params![column_id.as_bytes().as_slice()],
            )?;
            let restored_col = load_column(&tx, *table_id, *column_id)?;
            if restored_col.field_type.has_physical_column()
                && restored_col.field_type != FieldType::Formula
            {
                let (_, hard_errors, soft_warnings) = evaluate_column_constraints(
                    &tx,
                    &tbl,
                    &restored_col,
                    &restored_col.constraints,
                )?;
                if !hard_errors.is_empty() {
                    return Err(StorageError::ValidationFailed(hard_errors));
                }
                tx.execute(
                    "DELETE FROM _skra_cell_issues
                     WHERE table_id = ?1 AND column_id = ?2
                       AND issue_kind NOT IN ('type_conversion', 'formula_error')",
                    params![
                        table_id.as_bytes().as_slice(),
                        column_id.as_bytes().as_slice(),
                    ],
                )?;
                outcome.soft_warnings = outcome
                    .soft_warnings
                    .saturating_add(u64::try_from(soft_warnings.len()).unwrap_or(0));
                for (rid, w) in soft_warnings {
                    catalog::upsert_cell_issue(
                        &tx,
                        *table_id,
                        rid,
                        w.column_id,
                        &w.raw_value_json,
                        w.issue_kind,
                        IssueSeverity::Warning,
                        &w.details_json,
                    )?;
                }
            }
            sync_column_unique_index(&tx, &tbl.physical_name, &restored_col)?;
            sync_column_fk_index(&tx, &tbl.physical_name, &restored_col)?;
            fts::rebuild_table_fts(&tx, *table_id)?;
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            outcome.column_id = Some(*column_id);
            if pruned_mn > 0 {
                tx.execute("DELETE FROM _skra_undo_log", [])?;
            } else {
                undo_pair = Some((
                    "schema.restore_column".to_owned(),
                    vec![UndoAction::Schema(op.clone())],
                    vec![UndoAction::Schema(SchemaOp::ArchiveColumn {
                        table_id: *table_id,
                        column_id: *column_id,
                    })],
                ));
            }
        }
        SchemaOp::CreateRelation {
            relation_id,
            source_column_id,
            source_table_id,
            target_table_id,
            api_name,
            display_name,
            kind,
            on_delete,
            reverse_api_name,
            reverse_display_name,
        } => {
            let src_tbl = catalog::load_table(&tx, *source_table_id)?;
            let dst_tbl = catalog::load_table(&tx, *target_table_id)?;
            if src_tbl.archived_at.is_some() || dst_tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_is_archived",
                });
            }
            let rid = relation_id.unwrap_or_else(RelationId::new_v7);
            let cid = source_column_id.unwrap_or_else(ColumnId::new_v7);

            let field_type = match kind {
                RelationKind::Reference1ToN | RelationKind::Composition1ToN => {
                    FieldType::Relation1ToN
                }
                RelationKind::ManyToMany => FieldType::RelationManyToMany,
            };

            let sort_order: i64 = tx.query_row(
                "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM _skra_columns WHERE table_id = ?1",
                params![source_table_id.as_bytes().as_slice()],
                |r| r.get(0),
            )?;

            let spec = ColumnSpec {
                column_id: Some(cid),
                api_name: api_name.clone(),
                display_name: display_name.clone(),
                field_type,
                type_config: TypeConfig {
                    target_table_id: Some(*target_table_id),
                    relation_id: Some(rid),
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            };

            let col_def = insert_column_catalog(&tx, *source_table_id, &spec, sort_order, ts)?;
            let join_table_name = match kind {
                RelationKind::ManyToMany => Some(rid.join_table_name()),
                RelationKind::Reference1ToN | RelationKind::Composition1ToN => None,
            };

            tx.execute(
                "INSERT INTO _skra_relations(
                    relation_id, source_table_id, source_column_id, target_table_id,
                    kind, join_table_name, on_delete, reverse_api_name, reverse_display_name,
                    created_at, archived_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL)",
                params![
                    rid.as_bytes().as_slice(),
                    source_table_id.as_bytes().as_slice(),
                    cid.as_bytes().as_slice(),
                    target_table_id.as_bytes().as_slice(),
                    kind.as_tag(),
                    join_table_name,
                    on_delete.as_tag(),
                    reverse_api_name.as_ref().map(skra_model::ApiName::as_str),
                    reverse_display_name
                        .as_ref()
                        .map(skra_model::DisplayName::as_str),
                    ts,
                ],
            )?;

            let rel_def = catalog::load_relation(&tx, rid)?;
            match kind {
                RelationKind::Reference1ToN | RelationKind::Composition1ToN => {
                    if let Some(clause) =
                        column_ddl_clause(&col_def, Some(&rel_def), Some(&dst_tbl.physical_name))
                    {
                        let src_q = quote_ident(&src_tbl.physical_name);
                        tx.execute_batch(&format!("ALTER TABLE {src_q} ADD COLUMN {clause};"))?;
                        sync_column_fk_index(&tx, &src_tbl.physical_name, &col_def)?;
                    }
                }
                RelationKind::ManyToMany => {
                    if let Some(jname) = &join_table_name {
                        create_join_table(
                            &tx,
                            jname,
                            &src_tbl.physical_name,
                            &dst_tbl.physical_name,
                        )?;
                    }
                }
            }

            // Fence Undo/Redo across non-undoable CreateRelation so prior renames/archives
            // cannot collide with the new relation's column name and wedge Undo.
            tx.execute("DELETE FROM _skra_undo_log", [])?;
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*source_table_id);
            outcome.column_id = Some(cid);
            outcome.relation_id = Some(rid);
            canonical_op = Some(SchemaOp::CreateRelation {
                relation_id: Some(rid),
                source_column_id: Some(cid),
                source_table_id: *source_table_id,
                target_table_id: *target_table_id,
                api_name: api_name.clone(),
                display_name: display_name.clone(),
                kind: *kind,
                on_delete: *on_delete,
                reverse_api_name: reverse_api_name.clone(),
                reverse_display_name: reverse_display_name.clone(),
            });
        }
        SchemaOp::UpdateRelationOnDelete {
            relation_id,
            new_on_delete,
        } => {
            // Fast path for ManyToMany relations (join table already uses ON DELETE CASCADE).
            let rel = catalog::load_relation(&tx, *relation_id)?;
            if rel.kind != RelationKind::ManyToMany {
                return Err(StorageError::CorruptedCatalog(
                    "1:N UpdateRelationOnDelete routed to fast path".to_owned(),
                ));
            }
            tx.execute(
                "UPDATE _skra_relations SET on_delete = ?1 WHERE relation_id = ?2",
                params![new_on_delete.as_tag(), relation_id.as_bytes().as_slice()],
            )?;
            outcome.relation_id = Some(*relation_id);
            outcome.table_id = Some(rel.source_table_id);
            outcome.column_id = Some(rel.source_column_id);
            undo_pair = Some((
                "schema.update_relation_on_delete".to_owned(),
                vec![UndoAction::Schema(op.clone())],
                vec![UndoAction::Schema(SchemaOp::UpdateRelationOnDelete {
                    relation_id: *relation_id,
                    new_on_delete: rel.on_delete,
                })],
            ));
        }
        SchemaOp::ArchiveRelation { relation_id } => {
            let rel = catalog::load_relation(&tx, *relation_id)?;
            if rel.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "relation_already_archived",
                });
            }
            let src_tbl = catalog::load_table(&tx, rel.source_table_id)?;
            tx.execute(
                "UPDATE _skra_relations SET archived_at = ?1 WHERE relation_id = ?2",
                params![ts, relation_id.as_bytes().as_slice()],
            )?;
            tx.execute(
                "UPDATE _skra_columns SET archived_at = ?1, updated_at = ?1 WHERE column_id = ?2",
                params![ts, rel.source_column_id.as_bytes().as_slice()],
            )?;
            tx.execute(
                "DELETE FROM _skra_cell_issues
                 WHERE table_id = ?1 AND column_id = ?2 AND issue_kind != 'type_conversion'",
                params![
                    rel.source_table_id.as_bytes().as_slice(),
                    rel.source_column_id.as_bytes().as_slice(),
                ],
            )?;
            let archived_col = load_column(&tx, rel.source_table_id, rel.source_column_id)?;
            sync_column_unique_index(&tx, &src_tbl.physical_name, &archived_col)?;
            // Fence Undo/Redo so archived relation links/columns are never replayed inconsistently.
            tx.execute("DELETE FROM _skra_undo_log", [])?;
            rebuild_readable_views(&tx)?;
            outcome.relation_id = Some(*relation_id);
            outcome.table_id = Some(rel.source_table_id);
        }
        SchemaOp::CreateScript { .. }
        | SchemaOp::UpdateScript { .. }
        | SchemaOp::SetScriptTrust { .. }
        | SchemaOp::ArchiveScript { .. } => {
            let (tid, canon_script_op) = apply_script_schema_op(&tx, op, ts)?;
            outcome.table_id = tid;
            canonical_op = canon_script_op;
            // Fence Undo/Redo across non-undoable script mutations.
            tx.execute("DELETE FROM _skra_undo_log", [])?;
        }
        SchemaOp::UpsertView { .. }
        | SchemaOp::DeleteView { .. }
        | SchemaOp::UpsertDashboard { .. }
        | SchemaOp::DeleteDashboard { .. }
        | SchemaOp::UpsertImportProfile { .. }
        | SchemaOp::DeleteImportProfile { .. } => {
            outcome.table_id = crate::schema_v5::apply_v5_schema_op(&tx, op, ts)?;
            // Fence Undo/Redo across non-undoable v5 metadata mutations.
            tx.execute("DELETE FROM _skra_undo_log", [])?;
        }
        SchemaOp::ChangeColumnType { .. }
        | SchemaOp::PurgeColumn { .. }
        | SchemaOp::PurgeTable { .. } => {
            return Err(StorageError::CorruptedCatalog(
                "rebuild schema op routed to fast path".to_owned(),
            ));
        }
    }

    let next_ver = catalog::bump_schema_version(&tx)?;
    record_migration(&tx, next_ver.0, &op_json, preview, backup_path, ts)?;
    if record_sync {
        let sync_op_ref = canonical_op.as_ref().unwrap_or(op);
        catalog::record_sync_op(
            &tx,
            SyncOpKind::SchemaOp,
            outcome.table_id,
            None,
            outcome.column_id,
            &serde_json::to_value(sync_op_ref)?,
        )?;
    }

    if record_undo && let Some((label, fwd, inv)) = undo_pair {
        let tx_id = record_undo_tx(&tx, &label, &fwd, &inv)?;
        outcome.tx_id = Some(tx_id);
    }

    if let Some((tx_seq, new_undone_flag)) = undo_flag_update {
        tx.execute(
            "UPDATE _skra_undo_log SET undone = ?1 WHERE tx_seq = ?2",
            params![new_undone_flag, tx_seq],
        )?;
    }

    tx.commit()?;
    Ok(outcome)
}
