//! Transactional `SchemaOp` engine: dry-run impact analysis, precondition enforcement,
//! fast-path DDL, and SQLite's atomic 12-step table rebuild with crash-safe pre-migration
//! Online Backups, quarantine preservation, and undo fencing.

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, TransactionBehavior, params};
use skra_model::{
    CellValue, ColumnConstraints, ColumnDef, ColumnId, ColumnSpec, CommandOutcome, Decimal,
    DecimalError, Enforcement, FieldType, IsoDate, IssueKind, IssueSeverity, MAX_DECIMAL_SCALE,
    MigrationId, PreviewIssue, RecordId, RelationDirection, RelationId, RelationKind, RollupAgg,
    SchemaImpactReport, SchemaOp, SyncOpKind, TableDef, TableId, TypeConfig, ValidationCode,
    ValidationIssue,
};

use crate::bundle::{BundlePaths, create_online_backup};
use crate::catalog::{self, now_ms};
use crate::convert::{ConversionResult, convert_cell_value, decode_sql_value, encode_cell_value};
use crate::ddl::{
    column_ddl_clause, create_join_table, create_physical_table, create_table_indexes,
    drop_all_readable_views, quote_ident, rebuild_readable_views, sync_column_fk_index,
    sync_column_unique_index,
};
use crate::error::StorageError;
use crate::fts;
use crate::records::{SoftWarning, record_constraint_violation, validate_value_constraints};
use crate::undo::{UndoAction, record_undo_tx};

const MAX_PREVIEW_SAMPLES: usize = 25;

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

/// Simulates a [`SchemaOp`] without mutating the database, returning a [`SchemaImpactReport`].
#[allow(clippy::too_many_lines)]
pub(crate) fn preview_schema_op(
    conn: &Connection,
    op: &SchemaOp,
) -> Result<SchemaImpactReport, StorageError> {
    let mut report = SchemaImpactReport::default();

    match op {
        SchemaOp::ChangeColumnType {
            table_id,
            column_id,
            new_type,
            new_config,
        } => {
            let table = catalog::load_table(conn, *table_id)?;
            if table.archived_at.is_some() {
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
            validate_type_config(*new_type, new_config)?;
            validate_rollup_type_config(conn, *table_id, *new_type, new_config)?;
            ensure_rollups_compatible_with_type_change(conn, *table_id, *column_id, *new_type)?;

            report.requires_table_rebuild = true;
            report.will_create_backup = true;
            let eff_constraints = effective_constraints_for_type(&col.constraints, *new_type);
            let _ = inspect_column_conversion(
                conn,
                &table,
                &col,
                *new_type,
                new_config,
                &eff_constraints,
                &mut report,
            )?;
        }
        SchemaOp::UpdateColumnConfig {
            table_id,
            column_id,
            new_config,
        } => {
            let table = catalog::load_table(conn, *table_id)?;
            if table.archived_at.is_some() {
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
            if is_relation_field(col.field_type)
                && (new_config.target_table_id != col.type_config.target_table_id
                    || new_config.relation_id != col.type_config.relation_id)
            {
                return Err(StorageError::InvalidState {
                    code: "cannot_mutate_relation_target",
                });
            }

            let needs_decimal_rebuild = col.field_type == FieldType::Decimal
                && col.type_config.decimal_scale != new_config.decimal_scale;
            let needs_select_rebuild = select_config_needs_rebuild(conn, &table, &col, new_config)?;

            if needs_decimal_rebuild || needs_select_rebuild {
                report.requires_table_rebuild = true;
                report.will_create_backup = true;
                let _ = inspect_column_conversion(
                    conn,
                    &table,
                    &col,
                    col.field_type,
                    new_config,
                    &col.constraints,
                    &mut report,
                )?;
            }
        }
        SchemaOp::UpdateColumnConstraints {
            table_id,
            column_id,
            new_constraints,
        } => {
            let table = catalog::load_table(conn, *table_id)?;
            if table.archived_at.is_some() {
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
            if col.field_type.has_physical_column() {
                let (total, hard_errors, _) =
                    evaluate_column_constraints(conn, &table, &col, new_constraints)?;
                report.total_rows = total;
                report.hard_constraint_violations =
                    u64::try_from(hard_errors.len()).unwrap_or(u64::MAX);
                push_preview_hard_samples(&mut report, hard_errors)?;
            }
        }
        SchemaOp::RestoreColumn {
            table_id,
            column_id,
        } => {
            let table = catalog::load_table(conn, *table_id)?;
            let col = load_column(conn, *table_id, *column_id)?;
            if col.field_type.has_physical_column() {
                let (total, hard_errors, _) =
                    evaluate_column_constraints(conn, &table, &col, &col.constraints)?;
                report.total_rows = total;
                report.hard_constraint_violations =
                    u64::try_from(hard_errors.len()).unwrap_or(u64::MAX);
                push_preview_hard_samples(&mut report, hard_errors)?;
            }
        }
        SchemaOp::AddColumn { table_id, column } => {
            let table = catalog::load_table(conn, *table_id)?;
            if table.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_is_archived",
                });
            }
            validate_column_spec(conn, Some(*table_id), column)?;
            let tbl_q = quote_ident(&table.physical_name);
            let mut stmt = conn.prepare(&format!(
                "SELECT _id FROM {tbl_q} WHERE _deleted_at IS NULL ORDER BY _id ASC"
            ))?;
            let mut rows = stmt.query([])?;
            let eff_val = column.default_value.as_ref().unwrap_or(&CellValue::Null);
            let col_id = column
                .column_id
                .unwrap_or_else(|| ColumnId::from_bytes([0u8; 16]));

            let mut hard_errors = Vec::new();
            let mut soft_dummy = Vec::new();
            let mut first_rid: Option<RecordId> = None;
            while let Some(r) = rows.next()? {
                report.total_rows = report.total_rows.saturating_add(1);
                let id_bytes: Vec<u8> = r.get(0)?;
                let rid = RecordId::from_slice(&id_bytes)?;
                validate_value_constraints(
                    *table_id,
                    rid,
                    col_id,
                    &column.constraints,
                    eff_val,
                    &mut hard_errors,
                    &mut soft_dummy,
                )?;
                if !eff_val.is_null() && column.constraints.unique == Some(Enforcement::Hard) {
                    if let Some(existing) = first_rid {
                        hard_errors.push(ValidationIssue {
                            table_id: *table_id,
                            record_id: Some(rid),
                            column_id: col_id,
                            code: ValidationCode::UniqueViolation {
                                existing_record_id: Some(existing),
                            },
                        });
                    } else {
                        first_rid = Some(rid);
                    }
                }
            }
            report.hard_constraint_violations =
                u64::try_from(hard_errors.len()).unwrap_or(u64::MAX);
            push_preview_hard_samples(&mut report, hard_errors)?;
        }
        SchemaOp::PurgeColumn {
            table_id,
            column_id,
            ..
        } => {
            let _ = catalog::load_table(conn, *table_id)?;
            let _ = load_column(conn, *table_id, *column_id)?;
            let rels = catalog::load_all_relations(conn)?;
            report.requires_table_rebuild = true;
            report.will_create_backup = true;
            report.affected_relations = rels
                .into_iter()
                .filter(|r| r.source_column_id == *column_id)
                .map(|r| r.id)
                .collect();
        }
        SchemaOp::PurgeTable { table_id, .. } | SchemaOp::ArchiveTable { table_id } => {
            let _ = catalog::load_table(conn, *table_id)?;
            let rels = catalog::load_all_relations(conn)?;
            report.will_create_backup = matches!(op, SchemaOp::PurgeTable { .. });
            report.affected_relations = rels
                .into_iter()
                .filter(|r| r.source_table_id == *table_id || r.target_table_id == *table_id)
                .map(|r| r.id)
                .collect();
        }
        SchemaOp::UpdateRelationOnDelete { relation_id, .. } => {
            let rel = catalog::load_relation(conn, *relation_id)?;
            if rel.kind != RelationKind::ManyToMany {
                report.requires_table_rebuild = true;
                report.will_create_backup = true;
            }
            report.affected_relations.push(*relation_id);
        }
        _ => {}
    }

    Ok(report)
}

fn push_preview_hard_samples(
    report: &mut SchemaImpactReport,
    hard_errors: Vec<ValidationIssue>,
) -> Result<(), StorageError> {
    for err in hard_errors {
        if report.sample_issues.len() >= MAX_PREVIEW_SAMPLES {
            break;
        }
        if let Some(record_id) = err.record_id {
            report.sample_issues.push(PreviewIssue {
                record_id,
                column_id: err.column_id,
                raw_value_json: serde_json::to_string(&err.code)?,
                issue_kind: validation_code_to_issue_kind(&err.code),
            });
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn inspect_column_conversion(
    conn: &Connection,
    table: &TableDef,
    col: &ColumnDef,
    target_type: FieldType,
    target_config: &TypeConfig,
    target_constraints: &ColumnConstraints,
    report: &mut SchemaImpactReport,
) -> Result<Vec<ValidationIssue>, StorageError> {
    if !col.field_type.has_physical_column() {
        return Ok(Vec::new());
    }
    let quarantine_map = load_column_quarantine_map(conn, table.id, col.id)?;
    let table_q = quote_ident(&table.physical_name);
    let col_q = quote_ident(&col.physical_name);
    let sql = format!("SELECT _id, {col_q} FROM {table_q} WHERE _deleted_at IS NULL");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;

    let mut seen_unique: HashMap<SqlValueKey, RecordId> = HashMap::new();
    let mut hard_errors: Vec<ValidationIssue> = Vec::new();
    let mut soft_warnings: Vec<SoftWarning> = Vec::new();

    while let Some(r) = rows.next()? {
        report.total_rows = report.total_rows.saturating_add(1);
        let id_bytes: Vec<u8> = r.get(0)?;
        let record_id = RecordId::from_slice(&id_bytes)?;
        let raw_sql: SqlValue = r.get(1)?;
        let decoded = decode_sql_value(raw_sql, col.field_type, &col.type_config)?;

        let effective_val = match convert_with_quarantine(
            &decoded,
            quarantine_map.get(&record_id).map(String::as_str),
            target_type,
            target_config,
        )? {
            ConversionResult::Converted(v) => {
                report.convertible_rows = report.convertible_rows.saturating_add(1);
                v
            }
            ConversionResult::Quarantine { raw_value_json, .. } => {
                report.quarantine_rows = report.quarantine_rows.saturating_add(1);
                if report.sample_issues.len() < MAX_PREVIEW_SAMPLES {
                    report.sample_issues.push(PreviewIssue {
                        record_id,
                        column_id: col.id,
                        raw_value_json,
                        issue_kind: IssueKind::TypeConversion,
                    });
                }
                CellValue::Null
            }
        };

        validate_value_constraints(
            table.id,
            record_id,
            col.id,
            target_constraints,
            &effective_val,
            &mut hard_errors,
            &mut soft_warnings,
        )?;

        if !effective_val.is_null()
            && let Some(enf) = target_constraints.unique
            && let Ok(enc) = encode_cell_value(&effective_val, target_type, target_config)
        {
            let key = SqlValueKey::from_sql(&enc);
            if let Some(&existing_rid) = seen_unique.get(&key) {
                record_constraint_violation(
                    enf,
                    table.id,
                    record_id,
                    col.id,
                    &effective_val,
                    IssueKind::Unique,
                    ValidationCode::UniqueViolation {
                        existing_record_id: Some(existing_rid),
                    },
                    &mut hard_errors,
                    &mut soft_warnings,
                )?;
            } else {
                seen_unique.insert(key, record_id);
            }
        }
    }

    report.hard_constraint_violations = u64::try_from(hard_errors.len()).unwrap_or(u64::MAX);
    push_preview_hard_samples(report, hard_errors.clone())?;

    Ok(hard_errors)
}

/// Applies a [`SchemaOp`] atomically, validating preconditions AND hard constraint checks
/// BEFORE creating any backup, recording migration history, OpLog, and Undo where reversible.
pub(crate) fn apply_schema_op(
    conn: &mut Connection,
    paths: &BundlePaths,
    op: &SchemaOp,
    record_undo: bool,
    undo_flag_update: Option<(i64, i64)>,
) -> Result<CommandOutcome, StorageError> {
    validate_schema_op_preconditions(conn, op)?;
    let preview = preview_schema_op(conn, op)?;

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
        return apply_rebuild_schema_op(conn, op, preview, backup_path.as_deref());
    }

    apply_fast_schema_op(
        conn,
        op,
        &preview,
        backup_path.as_deref(),
        record_undo,
        undo_flag_update,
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
fn validate_schema_op_preconditions(conn: &Connection, op: &SchemaOp) -> Result<(), StorageError> {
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
            validate_type_config(*new_type, new_config)?;
            validate_rollup_type_config(conn, *table_id, *new_type, new_config)?;
            ensure_rollups_compatible_with_type_change(conn, *table_id, *column_id, *new_type)?;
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
        }
        SchemaOp::ArchiveTable { table_id } => {
            let tbl = catalog::load_table(conn, *table_id)?;
            if tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_already_archived",
                });
            }
            ensure_no_active_rollup_depends_on_table(conn, *table_id)?;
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
        }
        _ => {}
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn apply_fast_schema_op(
    conn: &mut Connection,
    op: &SchemaOp,
    preview: &SchemaImpactReport,
    backup_path: Option<&std::path::Path>,
    record_undo: bool,
    undo_flag_update: Option<(i64, i64)>,
) -> Result<CommandOutcome, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ts = now_ms();
    let op_json = serde_json::to_string(op)?;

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
            validate_table_relations_on_restore(&tx, &tbl, ts)?;

            tx.execute(
                "UPDATE _skra_tables SET archived_at = NULL, updated_at = ?1 WHERE table_id = ?2",
                params![ts, table_id.as_bytes().as_slice()],
            )
            .map_err(|e| map_unique_err(e, tbl.display_name.as_str()))?;
            for col in catalog::load_table_columns(&tx, *table_id)? {
                if col.archived_at.is_none() && col.field_type == FieldType::Rollup {
                    validate_rollup_type_config(&tx, *table_id, col.field_type, &col.type_config)?;
                }
            }
            fts::rebuild_table_fts(&tx, *table_id)?;
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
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
        SchemaOp::AddColumn { table_id, column } => {
            let tbl = catalog::load_table(&tx, *table_id)?;
            if tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "table_is_archived",
                });
            }
            validate_column_spec(&tx, Some(*table_id), column)?;
            let sort_order: i64 = tx.query_row(
                "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM _skra_columns WHERE table_id = ?1",
                params![table_id.as_bytes().as_slice()],
                |r| r.get(0),
            )?;
            let col_def = insert_column_catalog(&tx, *table_id, column, sort_order, ts)?;
            if let Some(clause) = column_ddl_clause(&col_def, None, None) {
                let tbl_q = quote_ident(&tbl.physical_name);
                tx.execute_batch(&format!("ALTER TABLE {tbl_q} ADD COLUMN {clause};"))?;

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
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            outcome.column_id = Some(col_def.id);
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
            validate_type_config(old.field_type, new_config)?;
            if is_relation_field(old.field_type)
                && (new_config.target_table_id != old.type_config.target_table_id
                    || new_config.relation_id != old.type_config.relation_id)
            {
                return Err(StorageError::InvalidState {
                    code: "cannot_mutate_relation_target",
                });
            }
            let new_default =
                reconcile_default_value(old.default_value.as_ref(), old.field_type, new_config)?;
            let default_changed = new_default != old.default_value;
            let def_json = new_default
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let cfg_json = serde_json::to_string(new_config)?;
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
            if old.field_type.has_physical_column() {
                let (_, hard_errors, soft_warnings) =
                    evaluate_column_constraints(&tx, &tbl, &old, new_constraints)?;
                if !hard_errors.is_empty() {
                    return Err(StorageError::ValidationFailed(hard_errors));
                }

                // Refresh soft constraint warnings (leaving type_conversion quarantine intact).
                tx.execute(
                    "DELETE FROM _skra_cell_issues
                     WHERE table_id = ?1 AND column_id = ?2 AND issue_kind != 'type_conversion'",
                    params![
                        table_id.as_bytes().as_slice(),
                        column_id.as_bytes().as_slice(),
                    ],
                )?;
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
            tx.execute(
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
            undo_pair = Some((
                "schema.archive_column".to_owned(),
                vec![UndoAction::Schema(op.clone())],
                vec![UndoAction::Schema(SchemaOp::RestoreColumn {
                    table_id: *table_id,
                    column_id: *column_id,
                })],
            ));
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
            validate_column_relation_on_restore(&tx, &tbl, &col, ts)?;
            if col.field_type == FieldType::Rollup {
                validate_rollup_type_config(&tx, *table_id, col.field_type, &col.type_config)?;
            }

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
            tx.execute(
                "UPDATE _skra_relations SET archived_at = NULL
                 WHERE source_column_id = ?1",
                params![column_id.as_bytes().as_slice()],
            )?;
            let restored_col = load_column(&tx, *table_id, *column_id)?;
            if restored_col.field_type.has_physical_column() {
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
                     WHERE table_id = ?1 AND column_id = ?2 AND issue_kind != 'type_conversion'",
                    params![
                        table_id.as_bytes().as_slice(),
                        column_id.as_bytes().as_slice(),
                    ],
                )?;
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
            }
            sync_column_unique_index(&tx, &tbl.physical_name, &restored_col)?;
            sync_column_fk_index(&tx, &tbl.physical_name, &restored_col)?;
            fts::rebuild_table_fts(&tx, *table_id)?;
            rebuild_readable_views(&tx)?;
            outcome.table_id = Some(*table_id);
            outcome.column_id = Some(*column_id);
            undo_pair = Some((
                "schema.restore_column".to_owned(),
                vec![UndoAction::Schema(op.clone())],
                vec![UndoAction::Schema(SchemaOp::ArchiveColumn {
                    table_id: *table_id,
                    column_id: *column_id,
                })],
            ));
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
    catalog::record_sync_op(
        &tx,
        SyncOpKind::SchemaOp,
        outcome.table_id,
        None,
        outcome.column_id,
        &serde_json::to_value(op)?,
    )?;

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

/// Executes SQLite's documented 12-step atomic table rebuild (or `PurgeTable` with
/// self-referencing FKs) under `RebuildPragmaGuard` with pre-backup, quarantine preservation,
/// undo fencing, and mandatory `PRAGMA foreign_key_check`.
#[allow(clippy::too_many_lines)]
fn apply_rebuild_schema_op(
    conn: &mut Connection,
    op: &SchemaOp,
    mut preview: SchemaImpactReport,
    backup_path: Option<&std::path::Path>,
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

    // Fence Undo/Redo across rebuild/irreversible operations so prior typed actions never wedge.
    tx.execute("DELETE FROM _skra_undo_log", [])?;

    // Mandatory SQLite Step 10: verify zero foreign-key violations before COMMIT.
    let violations = count_fk_violations(&tx)?;
    if violations > 0 {
        return Err(StorageError::ForeignKeyCheckFailed { violations });
    }

    let next_ver = catalog::bump_schema_version(&tx)?;
    record_migration(&tx, next_ver.0, &op_json, &preview, backup_path, ts)?;
    catalog::record_sync_op(
        &tx,
        SyncOpKind::SchemaOp,
        target_table_id,
        None,
        target_column_id,
        &serde_json::to_value(op)?,
    )?;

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

// --- Restore referential-integrity helpers ---

fn validate_column_relation_on_restore(
    tx: &Connection,
    tbl: &TableDef,
    col: &ColumnDef,
    ts: i64,
) -> Result<(), StorageError> {
    let rels = catalog::load_all_relations(tx)?;
    let Some(rel) = rels.iter().find(|r| r.source_column_id == col.id) else {
        return Ok(());
    };
    let target_tbl = catalog::load_table(tx, rel.target_table_id)?;
    if target_tbl.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "relation_target_table_archived",
        });
    }
    match rel.kind {
        RelationKind::Reference1ToN | RelationKind::Composition1ToN => {
            check_no_dangling_active_fks(tx, tbl, col, &target_tbl)?;
        }
        RelationKind::ManyToMany => {
            if let Some(jname) = &rel.join_table_name {
                prune_stale_mn_links(tx, jname, &tbl.physical_name, &target_tbl.physical_name, ts)?;
            }
        }
    }
    Ok(())
}

fn validate_table_relations_on_restore(
    tx: &Connection,
    tbl: &TableDef,
    ts: i64,
) -> Result<(), StorageError> {
    let cols = catalog::load_table_columns(tx, tbl.id)?;
    let rels = catalog::load_all_relations(tx)?;

    for rel in rels.iter().filter(|r| r.archived_at.is_none()) {
        if rel.source_table_id == tbl.id
            && matches!(
                rel.kind,
                RelationKind::Reference1ToN | RelationKind::Composition1ToN
            )
        {
            let target_tbl = catalog::load_table(tx, rel.target_table_id)?;
            if target_tbl.id != tbl.id && target_tbl.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "relation_target_table_archived",
                });
            }
            if let Some(col) = cols
                .iter()
                .find(|c| c.id == rel.source_column_id && c.archived_at.is_none())
            {
                check_no_dangling_active_fks(tx, tbl, col, &target_tbl)?;
            }
        } else if rel.kind == RelationKind::ManyToMany
            && (rel.source_table_id == tbl.id || rel.target_table_id == tbl.id)
            && let Some(jname) = &rel.join_table_name
        {
            let src_tbl = catalog::load_table(tx, rel.source_table_id)?;
            let dst_tbl = catalog::load_table(tx, rel.target_table_id)?;
            prune_stale_mn_links(
                tx,
                jname,
                &src_tbl.physical_name,
                &dst_tbl.physical_name,
                ts,
            )?;
        }
    }
    Ok(())
}

fn check_no_dangling_active_fks(
    tx: &Connection,
    src_tbl: &TableDef,
    src_col: &ColumnDef,
    dst_tbl: &TableDef,
) -> Result<(), StorageError> {
    let src_q = quote_ident(&src_tbl.physical_name);
    let col_q = quote_ident(&src_col.physical_name);
    let dst_q = quote_ident(&dst_tbl.physical_name);
    let mut stmt = tx.prepare(&format!(
        "SELECT s._id, s.{col_q}
         FROM {src_q} AS s
         LEFT JOIN {dst_q} AS d ON s.{col_q} = d._id AND d._deleted_at IS NULL
         WHERE s._deleted_at IS NULL AND s.{col_q} IS NOT NULL AND d._id IS NULL"
    ))?;
    let mut rows = stmt.query([])?;
    let mut errors = Vec::new();
    while let Some(r) = rows.next()? {
        let rid_b: Vec<u8> = r.get(0)?;
        let target_b: Vec<u8> = r.get(1)?;
        errors.push(ValidationIssue {
            table_id: src_tbl.id,
            record_id: Some(RecordId::from_slice(&rid_b)?),
            column_id: src_col.id,
            code: ValidationCode::BrokenRelationTarget {
                target_record_id: RecordId::from_slice(&target_b)?,
            },
        });
    }
    if !errors.is_empty() {
        return Err(StorageError::ValidationFailed(errors));
    }
    Ok(())
}

fn prune_stale_mn_links(
    tx: &Connection,
    join_table_name: &str,
    src_phys: &str,
    dst_phys: &str,
    ts: i64,
) -> Result<(), StorageError> {
    let jq = quote_ident(join_table_name);
    let src_q = quote_ident(src_phys);
    let dst_q = quote_ident(dst_phys);
    tx.execute(
        &format!(
            "UPDATE {jq} SET _deleted_at = ?1
             WHERE _deleted_at IS NULL
               AND (
                   NOT EXISTS (SELECT 1 FROM {src_q} WHERE _id = {jq}._source_id AND _deleted_at IS NULL)
                   OR NOT EXISTS (SELECT 1 FROM {dst_q} WHERE _id = {jq}._target_id AND _deleted_at IS NULL)
               )"
        ),
        params![ts],
    )?;
    Ok(())
}

// --- Quarantine, constraint & config validation helpers ---

fn is_relation_field(ft: FieldType) -> bool {
    matches!(ft, FieldType::Relation1ToN | FieldType::RelationManyToMany)
}

fn validate_column_spec(
    conn: &Connection,
    table_id: Option<TableId>,
    spec: &ColumnSpec,
) -> Result<(), StorageError> {
    if is_relation_field(spec.field_type) {
        return Err(StorageError::InvalidState {
            code: "use_relation_ops_for_relations",
        });
    }
    validate_type_config(spec.field_type, &spec.type_config)?;
    if let Some(tid) = table_id {
        validate_rollup_type_config(conn, tid, spec.field_type, &spec.type_config)?;
    } else if spec.field_type == FieldType::Rollup || spec.type_config.rollup.is_some() {
        return Err(StorageError::InvalidState {
            code: "invalid_rollup_config",
        });
    }
    validate_constraints(spec.field_type, &spec.constraints)?;
    if let Some(default_val) = &spec.default_value
        && !default_val.is_null()
    {
        let cid = spec
            .column_id
            .unwrap_or_else(|| ColumnId::from_bytes([0u8; 16]));
        encode_cell_value(default_val, spec.field_type, &spec.type_config).map_err(|code| {
            StorageError::ValidationFailed(vec![ValidationIssue {
                table_id: TableId::from_bytes([0u8; 16]),
                record_id: None,
                column_id: cid,
                code,
            }])
        })?;
        validate_default_select_membership(spec.column_id, &spec.type_config, default_val)?;
        if let CellValue::Attachments(hashes) = default_val {
            for hash in hashes {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM _skra_blobs WHERE blake3_hash = ?1)",
                    params![hash.as_bytes().as_slice()],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Err(StorageError::ValidationFailed(vec![ValidationIssue {
                        table_id: TableId::from_bytes([0u8; 16]),
                        record_id: None,
                        column_id: cid,
                        code: ValidationCode::MissingBlob {
                            hash: hash.to_hex(),
                        },
                    }]));
                }
            }
        }
    }
    Ok(())
}

fn validate_default_select_membership(
    column_id: Option<ColumnId>,
    type_config: &TypeConfig,
    val: &CellValue,
) -> Result<(), StorageError> {
    let cid = column_id.unwrap_or_else(|| ColumnId::from_bytes([0u8; 16]));
    match val {
        CellValue::SingleSelect(id) => {
            if !type_config.select_options.iter().any(|o| &o.id == id) {
                return Err(StorageError::ValidationFailed(vec![ValidationIssue {
                    table_id: TableId::from_bytes([0u8; 16]),
                    record_id: None,
                    column_id: cid,
                    code: ValidationCode::UnknownSelectOption {
                        option_id: id.clone(),
                    },
                }]));
            }
        }
        CellValue::MultiSelect(ids) => {
            for id in ids {
                if !type_config.select_options.iter().any(|o| &o.id == id) {
                    return Err(StorageError::ValidationFailed(vec![ValidationIssue {
                        table_id: TableId::from_bytes([0u8; 16]),
                        record_id: None,
                        column_id: cid,
                        code: ValidationCode::UnknownSelectOption {
                            option_id: id.clone(),
                        },
                    }]));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_rollup_type_config(
    conn: &Connection,
    table_id: TableId,
    field_type: FieldType,
    config: &TypeConfig,
) -> Result<(), StorageError> {
    let Some(rc) = &config.rollup else {
        if field_type == FieldType::Rollup {
            return Err(StorageError::InvalidState {
                code: "rollup_missing_config",
            });
        }
        return Ok(());
    };
    if field_type != FieldType::Rollup {
        return Err(StorageError::InvalidState {
            code: "rollup_config_only_valid_on_rollup_column",
        });
    }
    let rel = catalog::load_relation(conn, rc.relation_id)?;
    if rel.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "relation_is_archived",
        });
    }
    let remote_table_id = match rc.direction {
        RelationDirection::Forward => {
            if rel.source_table_id != table_id {
                return Err(StorageError::InvalidState {
                    code: "invalid_rollup_direction",
                });
            }
            rel.target_table_id
        }
        RelationDirection::Reverse => {
            if rel.target_table_id != table_id {
                return Err(StorageError::InvalidState {
                    code: "invalid_rollup_direction",
                });
            }
            rel.source_table_id
        }
    };
    let remote_table = catalog::load_table(conn, remote_table_id)?;
    if remote_table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    if rc.agg != RollupAgg::Count {
        let tcid = rc.target_column_id.ok_or(StorageError::InvalidState {
            code: "rollup_requires_target_column",
        })?;
        let tc = load_column(conn, remote_table_id, tcid)?;
        if tc.archived_at.is_some() {
            return Err(StorageError::InvalidState {
                code: "column_is_archived",
            });
        }
        if !tc.field_type.has_physical_column()
            || matches!(tc.field_type, FieldType::Rollup | FieldType::Formula)
        {
            return Err(StorageError::InvalidState {
                code: "invalid_rollup_target_type",
            });
        }
        if matches!(rc.agg, RollupAgg::Sum | RollupAgg::Avg)
            && !matches!(
                tc.field_type,
                FieldType::Integer | FieldType::Decimal | FieldType::Float | FieldType::Duration
            )
        {
            return Err(StorageError::InvalidState {
                code: "invalid_rollup_numeric_target",
            });
        }
        if matches!(rc.agg, RollupAgg::Min | RollupAgg::Max)
            && tc.field_type == FieldType::Relation1ToN
        {
            return Err(StorageError::InvalidState {
                code: "invalid_rollup_target_type",
            });
        }
    }
    Ok(())
}

fn active_rollup_columns(conn: &Connection) -> Result<Vec<ColumnDef>, StorageError> {
    let tables = catalog::load_all_tables(conn)?;
    let active_tables: HashSet<TableId> = tables
        .iter()
        .filter(|t| t.archived_at.is_none())
        .map(|t| t.id)
        .collect();
    let cols = catalog::load_all_columns(conn)?;
    Ok(cols
        .into_iter()
        .filter(|c| {
            c.archived_at.is_none()
                && c.field_type == FieldType::Rollup
                && active_tables.contains(&c.table_id)
        })
        .collect())
}

fn ensure_no_active_rollup_depends_on_relation(
    conn: &Connection,
    relation_id: RelationId,
) -> Result<(), StorageError> {
    for col in active_rollup_columns(conn)? {
        if col
            .type_config
            .rollup
            .as_ref()
            .is_some_and(|rc| rc.relation_id == relation_id)
        {
            return Err(StorageError::InvalidState {
                code: "relation_referenced_by_rollup",
            });
        }
    }
    Ok(())
}

fn ensure_no_active_rollup_depends_on_table(
    conn: &Connection,
    table_id: TableId,
) -> Result<(), StorageError> {
    let rels = catalog::load_all_relations(conn)?;
    for col in active_rollup_columns(conn)? {
        if col.table_id == table_id {
            continue;
        }
        if let Some(rc) = &col.type_config.rollup
            && let Some(rel) = rels.iter().find(|r| r.id == rc.relation_id)
        {
            let remote = match rc.direction {
                RelationDirection::Forward => rel.target_table_id,
                RelationDirection::Reverse => rel.source_table_id,
            };
            if remote == table_id {
                return Err(StorageError::InvalidState {
                    code: "table_referenced_by_rollup",
                });
            }
        }
    }
    Ok(())
}

fn ensure_no_active_rollup_depends_on_column(
    conn: &Connection,
    table_id: TableId,
    column_id: ColumnId,
) -> Result<(), StorageError> {
    let rels = catalog::load_all_relations(conn)?;
    // If this column backs a relation, check rollups depending on that relation too.
    for rel in &rels {
        if rel.source_table_id == table_id && rel.source_column_id == column_id {
            ensure_no_active_rollup_depends_on_relation(conn, rel.id)?;
        }
    }
    for col in active_rollup_columns(conn)? {
        if let Some(rc) = &col.type_config.rollup
            && rc.target_column_id == Some(column_id)
            && let Some(rel) = rels.iter().find(|r| r.id == rc.relation_id)
        {
            let remote = match rc.direction {
                RelationDirection::Forward => rel.target_table_id,
                RelationDirection::Reverse => rel.source_table_id,
            };
            if remote == table_id {
                return Err(StorageError::InvalidState {
                    code: "column_referenced_by_rollup",
                });
            }
        }
    }
    Ok(())
}

fn ensure_rollups_compatible_with_type_change(
    conn: &Connection,
    table_id: TableId,
    column_id: ColumnId,
    new_type: FieldType,
) -> Result<(), StorageError> {
    let rels = catalog::load_all_relations(conn)?;
    for col in active_rollup_columns(conn)? {
        if let Some(rc) = &col.type_config.rollup
            && rc.target_column_id == Some(column_id)
            && let Some(rel) = rels.iter().find(|r| r.id == rc.relation_id)
        {
            let remote = match rc.direction {
                RelationDirection::Forward => rel.target_table_id,
                RelationDirection::Reverse => rel.source_table_id,
            };
            if remote == table_id {
                let incompatible = !new_type.has_physical_column()
                    || matches!(new_type, FieldType::Rollup | FieldType::Formula)
                    || (matches!(rc.agg, RollupAgg::Sum | RollupAgg::Avg)
                        && !matches!(
                            new_type,
                            FieldType::Integer
                                | FieldType::Decimal
                                | FieldType::Float
                                | FieldType::Duration
                        ))
                    || (matches!(rc.agg, RollupAgg::Min | RollupAgg::Max)
                        && new_type == FieldType::Relation1ToN);
                if incompatible {
                    return Err(StorageError::InvalidState {
                        code: "column_referenced_by_rollup",
                    });
                }
            }
        }
    }
    Ok(())
}

fn validate_type_config(field_type: FieldType, config: &TypeConfig) -> Result<(), StorageError> {
    if config.decimal_scale > MAX_DECIMAL_SCALE {
        return Err(StorageError::Decimal(DecimalError::ScaleOutOfRange(
            config.decimal_scale,
        )));
    }
    if matches!(field_type, FieldType::SingleSelect | FieldType::MultiSelect) {
        let mut seen = HashSet::new();
        for opt in &config.select_options {
            if opt.id.trim().is_empty() || !seen.insert(opt.id.as_str()) {
                return Err(StorageError::InvalidState {
                    code: "invalid_select_option_id",
                });
            }
        }
    }
    Ok(())
}

fn validate_constraints(
    field_type: FieldType,
    constraints: &ColumnConstraints,
) -> Result<(), StorageError> {
    if matches!(
        field_type,
        FieldType::Formula | FieldType::Rollup | FieldType::RelationManyToMany
    ) && (constraints.required.is_some() || constraints.unique.is_some())
    {
        return Err(StorageError::InvalidState {
            code: "constraint_not_supported_for_column_type",
        });
    }
    if let Some(regex_rule) = &constraints.regex {
        regex::Regex::new(&regex_rule.pattern).map_err(|e| StorageError::InvalidRegex {
            pattern: regex_rule.pattern.clone(),
            message: e.to_string(),
        })?;
    }
    if let Some(min_rule) = &constraints.min_value {
        validate_bound_syntax(field_type, &min_rule.value)?;
    }
    if let Some(max_rule) = &constraints.max_value {
        validate_bound_syntax(field_type, &max_rule.value)?;
    }
    if let (Some(min_rule), Some(max_rule)) = (&constraints.min_value, &constraints.max_value)
        && bound_exceeds(field_type, &min_rule.value, &max_rule.value)?
    {
        return Err(StorageError::InvalidState {
            code: "min_exceeds_max",
        });
    }
    Ok(())
}

fn validate_bound_syntax(field_type: FieldType, raw: &str) -> Result<(), StorageError> {
    let ok = match field_type {
        FieldType::Integer | FieldType::DateTime | FieldType::Duration => {
            raw.parse::<i64>().is_ok()
        }
        FieldType::Decimal => raw.parse::<Decimal>().is_ok(),
        FieldType::Float => raw.parse::<f64>().is_ok_and(f64::is_finite),
        FieldType::Date => raw.parse::<IsoDate>().is_ok(),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(StorageError::InvalidState {
            code: "invalid_bound_value",
        })
    }
}

fn bound_exceeds(
    field_type: FieldType,
    min_raw: &str,
    max_raw: &str,
) -> Result<bool, StorageError> {
    let exceeds = match field_type {
        FieldType::Integer | FieldType::DateTime | FieldType::Duration => {
            let min = min_raw
                .parse::<i64>()
                .map_err(|_| StorageError::InvalidState {
                    code: "invalid_bound_value",
                })?;
            let max = max_raw
                .parse::<i64>()
                .map_err(|_| StorageError::InvalidState {
                    code: "invalid_bound_value",
                })?;
            min > max
        }
        FieldType::Decimal => {
            let min = min_raw
                .parse::<Decimal>()
                .map_err(|_| StorageError::InvalidState {
                    code: "invalid_bound_value",
                })?;
            let max = max_raw
                .parse::<Decimal>()
                .map_err(|_| StorageError::InvalidState {
                    code: "invalid_bound_value",
                })?;
            min > max
        }
        FieldType::Float => {
            let min = min_raw
                .parse::<f64>()
                .map_err(|_| StorageError::InvalidState {
                    code: "invalid_bound_value",
                })?;
            let max = max_raw
                .parse::<f64>()
                .map_err(|_| StorageError::InvalidState {
                    code: "invalid_bound_value",
                })?;
            min > max
        }
        FieldType::Date => {
            let min = min_raw
                .parse::<IsoDate>()
                .map_err(|_| StorageError::InvalidState {
                    code: "invalid_bound_value",
                })?;
            let max = max_raw
                .parse::<IsoDate>()
                .map_err(|_| StorageError::InvalidState {
                    code: "invalid_bound_value",
                })?;
            min > max
        }
        _ => false,
    };
    Ok(exceeds)
}

/// Drops type-incompatible bounds/text constraints when changing a column's `FieldType`.
fn effective_constraints_for_type(
    old: &ColumnConstraints,
    new_type: FieldType,
) -> ColumnConstraints {
    let mut out = old.clone();
    if matches!(new_type, FieldType::Formula | FieldType::Rollup) {
        out.required = None;
        out.unique = None;
    }
    if new_type != FieldType::Text {
        out.max_length = None;
        out.regex = None;
    }
    if let Some(min_r) = &out.min_value
        && validate_bound_syntax(new_type, &min_r.value).is_err()
    {
        out.min_value = None;
    }
    if let Some(max_r) = &out.max_value
        && validate_bound_syntax(new_type, &max_r.value).is_err()
    {
        out.max_value = None;
    }
    out
}

fn reconcile_default_value(
    old_default: Option<&CellValue>,
    target_type: FieldType,
    target_config: &TypeConfig,
) -> Result<Option<CellValue>, StorageError> {
    let Some(val) = old_default else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    match convert_cell_value(val, target_type, target_config)? {
        ConversionResult::Converted(v) if !v.is_null() => Ok(Some(v)),
        _ => Ok(None),
    }
}

fn load_column_quarantine_map(
    conn: &Connection,
    table_id: TableId,
    column_id: ColumnId,
) -> Result<HashMap<RecordId, String>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT record_id, raw_value_json
         FROM _skra_cell_issues
         WHERE table_id = ?1 AND column_id = ?2 AND issue_kind = 'type_conversion'",
    )?;
    let mut rows = stmt.query(params![
        table_id.as_bytes().as_slice(),
        column_id.as_bytes().as_slice(),
    ])?;
    let mut map = HashMap::new();
    while let Some(r) = rows.next()? {
        let rid_bytes: Vec<u8> = r.get(0)?;
        let raw_json: String = r.get(1)?;
        map.insert(RecordId::from_slice(&rid_bytes)?, raw_json);
    }
    Ok(map)
}

/// Converts a cell value while preserving any prior quarantined raw value across consecutive
/// type/config migrations. If a previously quarantined value now converts cleanly, it is restored!
fn convert_with_quarantine(
    decoded: &CellValue,
    prev_quarantine_json: Option<&str>,
    target_type: FieldType,
    target_config: &TypeConfig,
) -> Result<ConversionResult, StorageError> {
    if decoded.is_null()
        && let Some(prev_raw) = prev_quarantine_json
    {
        if let Ok(prev_val) = serde_json::from_str::<CellValue>(prev_raw) {
            return match convert_cell_value(&prev_val, target_type, target_config)? {
                ConversionResult::Converted(v) => Ok(ConversionResult::Converted(v)),
                ConversionResult::Quarantine { reason, .. } => Ok(ConversionResult::Quarantine {
                    raw_value_json: prev_raw.to_owned(),
                    reason,
                }),
            };
        }
        return Ok(ConversionResult::Quarantine {
            raw_value_json: prev_raw.to_owned(),
            reason: "preserved_prior_quarantine".to_owned(),
        });
    }
    convert_cell_value(decoded, target_type, target_config)
}

/// Returns `true` when `SingleSelect`/`MultiSelect` option changes either invalidate an active
/// row's selection OR can recover previously quarantined values for this column.
fn select_config_needs_rebuild(
    conn: &Connection,
    table: &TableDef,
    col: &ColumnDef,
    new_config: &TypeConfig,
) -> Result<bool, StorageError> {
    if !matches!(
        col.field_type,
        FieldType::SingleSelect | FieldType::MultiSelect
    ) {
        return Ok(false);
    }

    // 1. Check if any previously quarantined value for this column can now be recovered.
    let quarantine_map = load_column_quarantine_map(conn, table.id, col.id)?;
    for raw_json in quarantine_map.values() {
        if let Ok(prev_val) = serde_json::from_str::<CellValue>(raw_json)
            && matches!(
                convert_cell_value(&prev_val, col.field_type, new_config)?,
                ConversionResult::Converted(_)
            )
        {
            return Ok(true);
        }
    }

    // 2. Check if any removed option is referenced by an active (non-deleted) row.
    let new_ids: HashSet<&str> = new_config
        .select_options
        .iter()
        .map(|o| o.id.as_str())
        .collect();
    let any_removed = col
        .type_config
        .select_options
        .iter()
        .any(|old| !new_ids.contains(old.id.as_str()));
    if !any_removed {
        return Ok(false);
    }

    let tbl_q = quote_ident(&table.physical_name);
    let col_q = quote_ident(&col.physical_name);
    let mut stmt = conn.prepare(&format!(
        "SELECT {col_q} FROM {tbl_q} WHERE _deleted_at IS NULL AND {col_q} IS NOT NULL"
    ))?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let sql_val: SqlValue = r.get(0)?;
        let decoded = decode_sql_value(sql_val, col.field_type, &col.type_config)?;
        match decoded {
            CellValue::SingleSelect(id) if !new_ids.contains(id.as_str()) => return Ok(true),
            CellValue::MultiSelect(ids) if ids.iter().any(|id| !new_ids.contains(id.as_str())) => {
                return Ok(true);
            }
            _ => {}
        }
    }
    Ok(false)
}

#[derive(Hash, PartialEq, Eq)]
enum SqlValueKey {
    Null,
    Integer(i64),
    RealBits(u64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlValueKey {
    fn from_sql(val: &SqlValue) -> Self {
        match val {
            SqlValue::Null => Self::Null,
            SqlValue::Integer(n) => Self::Integer(*n),
            SqlValue::Real(f) => {
                let norm = if *f == 0.0 { 0.0f64 } else { *f };
                Self::RealBits(norm.to_bits())
            }
            SqlValue::Text(s) => Self::Text(s.clone()),
            SqlValue::Blob(b) => Self::Blob(b.clone()),
        }
    }
}

type ConstraintEvalResult = (u64, Vec<ValidationIssue>, Vec<(RecordId, SoftWarning)>);

/// Evaluates `constraints` against all existing active rows of `col`.
fn evaluate_column_constraints(
    conn: &Connection,
    table: &TableDef,
    col: &ColumnDef,
    constraints: &ColumnConstraints,
) -> Result<ConstraintEvalResult, StorageError> {
    let tbl_q = quote_ident(&table.physical_name);
    let col_q = quote_ident(&col.physical_name);
    let mut stmt = conn.prepare(&format!(
        "SELECT _id, {col_q} FROM {tbl_q} WHERE _deleted_at IS NULL ORDER BY _id ASC"
    ))?;
    let mut rows = stmt.query([])?;

    let mut total = 0u64;
    let mut hard_errors = Vec::new();
    let mut soft_warnings: Vec<(RecordId, SoftWarning)> = Vec::new();
    let mut seen_unique: HashMap<SqlValueKey, RecordId> = HashMap::new();

    while let Some(r) = rows.next()? {
        total = total.saturating_add(1);
        let id_bytes: Vec<u8> = r.get(0)?;
        let rid = RecordId::from_slice(&id_bytes)?;
        let raw_sql: SqlValue = r.get(1)?;
        let decoded = decode_sql_value(raw_sql.clone(), col.field_type, &col.type_config)?;

        let mut row_soft = Vec::new();
        validate_value_constraints(
            table.id,
            rid,
            col.id,
            constraints,
            &decoded,
            &mut hard_errors,
            &mut row_soft,
        )?;

        if !decoded.is_null()
            && let Some(enf) = constraints.unique
        {
            let key = SqlValueKey::from_sql(&raw_sql);
            if let Some(&existing_rid) = seen_unique.get(&key) {
                record_constraint_violation(
                    enf,
                    table.id,
                    rid,
                    col.id,
                    &decoded,
                    IssueKind::Unique,
                    ValidationCode::UniqueViolation {
                        existing_record_id: Some(existing_rid),
                    },
                    &mut hard_errors,
                    &mut row_soft,
                )?;
            } else {
                seen_unique.insert(key, rid);
            }
        }

        for w in row_soft {
            soft_warnings.push((rid, w));
        }
    }

    Ok((total, hard_errors, soft_warnings))
}

const fn validation_code_to_issue_kind(code: &ValidationCode) -> IssueKind {
    match code {
        ValidationCode::Required => IssueKind::Required,
        ValidationCode::UniqueViolation { .. } => IssueKind::Unique,
        ValidationCode::BelowMinimum { .. }
        | ValidationCode::AboveMaximum { .. }
        | ValidationCode::MaxLengthExceeded { .. } => IssueKind::Range,
        ValidationCode::RegexMismatch { .. } => IssueKind::Regex,
        ValidationCode::UnknownSelectOption { .. } => IssueKind::AllowedValues,
        ValidationCode::TypeMismatch { .. }
        | ValidationCode::BrokenRelationTarget { .. }
        | ValidationCode::MissingBlob { .. } => IssueKind::TypeConversion,
    }
}

fn insert_column_catalog(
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

fn record_migration(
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

fn map_unique_err(err: rusqlite::Error, name: &str) -> StorageError {
    if let rusqlite::Error::SqliteFailure(inner, _) = &err
        && inner.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    {
        return StorageError::DuplicateName {
            name: name.to_owned(),
        };
    }
    StorageError::Sqlite(err)
}
