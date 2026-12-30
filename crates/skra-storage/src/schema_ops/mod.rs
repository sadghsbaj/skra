//! Transactional `SchemaOp` engine: dry-run impact analysis, precondition enforcement,
//! fast-path DDL, and SQLite's atomic 12-step table rebuild with crash-safe backups.

mod fast_ops;
mod formula_guards;
mod preview;
mod rebuild;
mod rollup_guards;
mod validation;

pub(crate) use preview::preview_schema_op;
use preview::preview_schema_op_with_mode;
pub(crate) use rebuild::count_fk_violations;

use rusqlite::{Connection, params};
use skra_model::{
    ColumnDef, ColumnId, ColumnSpec, CommandOutcome, MigrationId, SchemaImpactReport, SchemaOp,
    TableId, ValidationIssue,
};

use crate::bundle::{BundlePaths, create_online_backup};
use crate::catalog::{self, now_ms};
use crate::error::StorageError;
use fast_ops::apply_fast_schema_op;
use formula_guards::{
    analyze_and_validate_formula_config, ensure_no_active_formula_depends_on_column,
    ensure_no_active_formula_depends_on_relation, ensure_no_active_formula_depends_on_table,
    ensure_no_materialized_formula_depends_on_column, validate_script_schema_op,
};
use preview::inspect_column_conversion;
use rebuild::apply_rebuild_schema_op;
use rollup_guards::formula_result_field_type;
use validation::{
    effective_constraints_for_type, ensure_no_active_rollup_depends_on_column,
    ensure_no_active_rollup_depends_on_relation, ensure_no_active_rollup_depends_on_table,
    ensure_rollups_compatible_with_type_change, is_relation_field, validate_column_spec,
    validate_constraints, validate_rollup_type_config, validate_type_config,
};

pub(super) const MAX_PREVIEW_SAMPLES: usize = 25;

/// BEFORE creating any backup, recording migration history, OpLog, and Undo where reversible.
pub(crate) fn apply_schema_op(
    conn: &mut Connection,
    paths: &BundlePaths,
    op: &SchemaOp,
    record_undo: bool,
    undo_flag_update: Option<(i64, i64)>,
) -> Result<CommandOutcome, StorageError> {
    apply_schema_op_with_sync_flag(conn, paths, op, record_undo, undo_flag_update, true)
}

/// Applies a [`SchemaOp`] with optional `_skra_oplog` recording (`record_sync = false` when
/// replaying an already-logged remote sync op).
pub(crate) fn apply_schema_op_with_sync_flag(
    conn: &mut Connection,
    paths: &BundlePaths,
    op: &SchemaOp,
    record_undo: bool,
    undo_flag_update: Option<(i64, i64)>,
    record_sync: bool,
) -> Result<CommandOutcome, StorageError> {
    validate_schema_op_preconditions_with_mode(conn, op, !record_sync)?;
    let preview = preview_schema_op_with_mode(conn, op, !record_sync)?;

    // Reject rebuild migrations that will fail hard constraints BEFORE creating any backup!
    if preview.will_create_backup && preview.hard_constraint_violations > 0 {
        let issues = collect_preview_hard_errors(conn, op)?;
        if !issues.is_empty() {
            return Err(StorageError::ValidationFailed(issues));
        }
    }

    let backup_path = if preview.will_create_backup {
        let ver = catalog::read_schema_version(conn)?.0;
        let uid = MigrationId::new_v7();
        let path = paths
            .backups
            .join(format!("pre-schema-v{ver}-{}-{uid}.sqlite", now_ms()));
        create_online_backup(conn, &paths.sqlite, &path)?;
        Some(path)
    } else {
        None
    };

    if preview.requires_table_rebuild || matches!(op, SchemaOp::PurgeTable { .. }) {
        return apply_rebuild_schema_op(
            conn,
            op,
            preview,
            backup_path.as_deref(),
            undo_flag_update,
            record_sync,
        );
    }

    apply_fast_schema_op(
        conn,
        op,
        &preview,
        backup_path.as_deref(),
        record_undo,
        undo_flag_update,
        record_sync,
    )
}

fn collect_preview_hard_errors(
    conn: &Connection,
    op: &SchemaOp,
) -> Result<Vec<ValidationIssue>, StorageError> {
    let mut dummy = SchemaImpactReport::default();
    match op {
        SchemaOp::ChangeColumnType {
            table_id,
            column_id,
            new_type,
            new_config,
        } => {
            let table = catalog::load_table(conn, *table_id)?;
            let col = load_column(conn, *table_id, *column_id)?;
            let eff = effective_constraints_for_type(&col.constraints, *new_type);
            inspect_column_conversion(conn, &table, &col, *new_type, new_config, &eff, &mut dummy)
        }
        SchemaOp::UpdateColumnConfig {
            table_id,
            column_id,
            new_config,
        } => {
            let table = catalog::load_table(conn, *table_id)?;
            let col = load_column(conn, *table_id, *column_id)?;
            inspect_column_conversion(
                conn,
                &table,
                &col,
                col.field_type,
                new_config,
                &col.constraints,
                &mut dummy,
            )
        }
        _ => Ok(Vec::new()),
    }
}

/// Validates structural preconditions up front so rejected ops never produce orphan backups.
#[allow(clippy::too_many_lines)]
pub(super) fn validate_schema_op_preconditions_with_mode(
    conn: &Connection,
    op: &SchemaOp,
    is_remote_v5: bool,
) -> Result<(), StorageError> {
    match op {
        SchemaOp::CreateTable { columns, .. } => {
            for spec in columns {
                validate_column_spec(conn, None, spec)?;
            }
        }
        SchemaOp::AddColumn { table_id, column } => {
            let tbl = catalog::load_table(conn, *table_id)?;
            if tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_is_archived",
                });
            }
            validate_column_spec(conn, Some(*table_id), column)?;
            let cand_cid = column.column_id.unwrap_or_else(ColumnId::new_v7);
            let _ = analyze_and_validate_formula_config(
                conn,
                *table_id,
                cand_cid,
                column.field_type,
                &column.type_config,
            )?;
        }
        SchemaOp::PurgeTable {
            table_id,
            confirm_irreversible,
        } => {
            if !confirm_irreversible {
                return Err(StorageError::ConfirmationRequired);
            }
            let tbl = catalog::load_table(conn, *table_id)?;
            if tbl.archived_at.is_none() {
                return Err(StorageError::InvalidState {
                    code: "must_archive_before_purge",
                });
            }
            let rels = catalog::load_all_relations(conn)?;
            if rels
                .iter()
                .any(|r| r.source_table_id != *table_id && r.target_table_id == *table_id)
            {
                return Err(StorageError::InvalidState {
                    code: "table_referenced_by_relation",
                });
            }
        }
        SchemaOp::PurgeColumn {
            table_id,
            column_id,
            confirm_irreversible,
        } => {
            if !confirm_irreversible {
                return Err(StorageError::ConfirmationRequired);
            }
            let col = load_column(conn, *table_id, *column_id)?;
            if col.archived_at.is_none() {
                return Err(StorageError::InvalidState {
                    code: "must_archive_before_purge",
                });
            }
        }
        SchemaOp::ChangeColumnType {
            table_id,
            column_id,
            new_type,
            new_config,
        } => {
            let tbl = catalog::load_table(conn, *table_id)?;
            if tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_is_archived",
                });
            }
            let col = load_column(conn, *table_id, *column_id)?;
            if col.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "column_is_archived",
                });
            }
            if is_relation_field(col.field_type) || is_relation_field(*new_type) {
                return Err(StorageError::InvalidState {
                    code: "use_relation_ops_for_relations",
                });
            }
            if col.field_type == skra_model::FieldType::Formula
                || *new_type == skra_model::FieldType::Formula
            {
                return Err(StorageError::InvalidState {
                    code: "cannot_change_formula_column_type",
                });
            }
            validate_type_config(*new_type, new_config)?;
            validate_rollup_type_config(conn, *table_id, *new_type, new_config)?;
            ensure_rollups_compatible_with_type_change(conn, *table_id, *column_id, *new_type)?;
            ensure_no_active_formula_depends_on_column(conn, *table_id, *column_id)?;
        }
        SchemaOp::RenameColumnApi {
            table_id,
            column_id,
            new_api_name,
        } => {
            let col = load_column(conn, *table_id, *column_id)?;
            if col.api_name != *new_api_name {
                ensure_no_active_formula_depends_on_column(conn, *table_id, *column_id)?;
            }
        }
        SchemaOp::UpdateColumnConfig {
            table_id,
            column_id,
            new_config,
        } => {
            let tbl = catalog::load_table(conn, *table_id)?;
            if tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_is_archived",
                });
            }
            let col = load_column(conn, *table_id, *column_id)?;
            if col.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "column_is_archived",
                });
            }
            validate_type_config(col.field_type, new_config)?;
            validate_rollup_type_config(conn, *table_id, col.field_type, new_config)?;
            if let Some(analyzed_cfg) = analyze_and_validate_formula_config(
                conn,
                *table_id,
                *column_id,
                col.field_type,
                new_config,
            )? {
                let was_materialized = col
                    .type_config
                    .formula
                    .as_ref()
                    .is_some_and(|f| !f.volatile);
                if was_materialized && analyzed_cfg.volatile {
                    ensure_no_materialized_formula_depends_on_column(conn, *table_id, *column_id)?;
                    ensure_no_active_rollup_depends_on_column(conn, *table_id, *column_id)?;
                } else if was_materialized
                    && col.type_config.formula.as_ref().map(|f| f.result_type)
                        != Some(analyzed_cfg.result_type)
                {
                    ensure_rollups_compatible_with_type_change(
                        conn,
                        *table_id,
                        *column_id,
                        formula_result_field_type(analyzed_cfg.result_type),
                    )?;
                }
            }
            if is_relation_field(col.field_type)
                && (new_config.target_table_id != col.type_config.target_table_id
                    || new_config.relation_id != col.type_config.relation_id)
            {
                return Err(StorageError::InvalidState {
                    code: "cannot_mutate_relation_target",
                });
            }
        }
        SchemaOp::UpdateColumnConstraints {
            table_id,
            column_id,
            new_constraints,
        } => {
            let tbl = catalog::load_table(conn, *table_id)?;
            if tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_is_archived",
                });
            }
            let col = load_column(conn, *table_id, *column_id)?;
            if col.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "column_is_archived",
                });
            }
            validate_constraints(col.field_type, new_constraints)?;
        }
        SchemaOp::CreateRelation {
            source_table_id,
            target_table_id,
            ..
        } => {
            let src = catalog::load_table(conn, *source_table_id)?;
            let dst = catalog::load_table(conn, *target_table_id)?;
            if src.archived_at.is_some() || dst.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_is_archived",
                });
            }
        }
        SchemaOp::UpdateRelationOnDelete { relation_id, .. } => {
            let _ = catalog::load_relation(conn, *relation_id)?;
        }
        SchemaOp::ArchiveRelation { relation_id } => {
            let rel = catalog::load_relation(conn, *relation_id)?;
            if rel.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "relation_already_archived",
                });
            }
            ensure_no_active_rollup_depends_on_relation(conn, *relation_id)?;
            ensure_no_active_rollup_depends_on_column(
                conn,
                rel.source_table_id,
                rel.source_column_id,
            )?;
            ensure_no_active_formula_depends_on_relation(conn, *relation_id)?;
            ensure_no_active_formula_depends_on_column(
                conn,
                rel.source_table_id,
                rel.source_column_id,
            )?;
        }
        SchemaOp::ArchiveTable { table_id } => {
            let tbl = catalog::load_table(conn, *table_id)?;
            if tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_already_archived",
                });
            }
            ensure_no_active_rollup_depends_on_table(conn, *table_id)?;
            ensure_no_active_formula_depends_on_table(conn, *table_id)?;
        }
        SchemaOp::ArchiveColumn {
            table_id,
            column_id,
        } => {
            let col = load_column(conn, *table_id, *column_id)?;
            if col.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "column_already_archived",
                });
            }
            ensure_no_active_rollup_depends_on_column(conn, *table_id, *column_id)?;
            ensure_no_active_formula_depends_on_column(conn, *table_id, *column_id)?;
        }
        SchemaOp::CreateScript { .. }
        | SchemaOp::UpdateScript { .. }
        | SchemaOp::SetScriptTrust { .. }
        | SchemaOp::ArchiveScript { .. } => {
            validate_script_schema_op(conn, op)?;
        }
        SchemaOp::UpsertView { .. }
        | SchemaOp::DeleteView { .. }
        | SchemaOp::UpsertDashboard { .. }
        | SchemaOp::DeleteDashboard { .. }
        | SchemaOp::UpsertImportProfile { .. }
        | SchemaOp::DeleteImportProfile { .. } => {
            crate::schema_v5::validate_v5_schema_op(conn, op, is_remote_v5)?;
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn insert_column_catalog(
    tx: &Connection,
    table_id: TableId,
    spec: &ColumnSpec,
    sort_order: i64,
    ts: i64,
) -> Result<ColumnDef, StorageError> {
    validate_type_config(spec.field_type, &spec.type_config)?;
    validate_constraints(spec.field_type, &spec.constraints)?;
    let cid = spec.column_id.unwrap_or_else(ColumnId::new_v7);
    let phys = cid.physical_name();
    let cfg_json = serde_json::to_string(&spec.type_config)?;
    let con_json = serde_json::to_string(&spec.constraints)?;
    let def_json = spec
        .default_value
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    tx.execute(
        "INSERT INTO _skra_columns(
            column_id, table_id, physical_name, api_name, display_name, field_type,
            type_config_json, constraints_json, default_value_json,
            sort_order, created_at, updated_at, archived_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL)",
        params![
            cid.as_bytes().as_slice(),
            table_id.as_bytes().as_slice(),
            phys,
            spec.api_name.as_str(),
            spec.display_name.as_str(),
            spec.field_type.as_tag(),
            cfg_json,
            con_json,
            def_json,
            sort_order,
            ts,
            ts,
        ],
    )
    .map_err(|e| map_unique_err(e, spec.api_name.as_str()))?;

    load_column(tx, table_id, cid)
}

pub(crate) fn load_column(
    conn: &Connection,
    table_id: TableId,
    column_id: ColumnId,
) -> Result<ColumnDef, StorageError> {
    let cols = catalog::load_table_columns(conn, table_id)?;
    cols.into_iter()
        .find(|c| c.id == column_id)
        .ok_or(StorageError::ColumnNotFound {
            table_id,
            column_id,
        })
}

pub(super) fn record_migration(
    tx: &Connection,
    schema_version: u32,
    op_json: &str,
    impact: &SchemaImpactReport,
    backup_path: Option<&std::path::Path>,
    ts: i64,
) -> Result<(), StorageError> {
    let mid = MigrationId::new_v7();
    let impact_json = serde_json::to_string(impact)?;
    let backup_str = backup_path.map(|p| p.to_string_lossy().into_owned());
    tx.execute(
        "INSERT INTO _skra_migrations(
            migration_id, kind, schema_version, op_json, impact_json, backup_path, applied_at
         ) VALUES (?1, 'user_schema', ?2, ?3, ?4, ?5, ?6)",
        params![
            mid.as_bytes().as_slice(),
            i64::from(schema_version),
            op_json,
            impact_json,
            backup_str,
            ts,
        ],
    )?;
    Ok(())
}

pub(super) fn map_unique_err(err: rusqlite::Error, name: &str) -> StorageError {
    if let rusqlite::Error::SqliteFailure(inner, _) = &err
        && inner.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    {
        return StorageError::DuplicateName {
            name: name.to_owned(),
        };
    }
    StorageError::Sqlite(err)
}
