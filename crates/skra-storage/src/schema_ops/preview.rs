//! Dry-run `SchemaOp` impact analysis and column conversion simulation.

use std::collections::HashMap;

use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;
use skra_model::{
    CellValue, ColumnConstraints, ColumnDef, ColumnId, Enforcement, FieldType, IssueKind,
    PreviewIssue, RecordId, RelationKind, SchemaImpactReport, SchemaOp, TableDef, TypeConfig,
    ValidationCode, ValidationIssue,
};

use super::formula_guards::{
    populate_preview_formula_script_impact, validate_formula_column_for_restore,
};
use super::validation::{
    SqlValueKey, convert_with_quarantine, effective_constraints_for_type,
    ensure_rollups_compatible_with_type_change, evaluate_column_constraints, is_relation_field,
    load_column_quarantine_map, select_config_needs_rebuild, validate_column_spec,
    validate_constraints, validate_rollup_type_config, validate_type_config,
    validation_code_to_issue_kind,
};
use super::{MAX_PREVIEW_SAMPLES, load_column, validate_schema_op_preconditions_with_mode};
use crate::catalog;
use crate::convert::{ConversionResult, decode_sql_value, encode_cell_value};
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::records::{SoftWarning, record_constraint_violation, validate_value_constraints};

fn is_dependency_guard_err(err: &StorageError) -> bool {
    matches!(
        err,
        StorageError::InvalidState {
            code: "column_referenced_by_formula"
                | "relation_referenced_by_formula"
                | "table_referenced_by_formula"
                | "formula_referenced_by_materialized_formula"
                | "formula_referenced_by_relation_formula"
                | "column_referenced_by_rollup"
                | "relation_referenced_by_rollup"
                | "table_referenced_by_rollup"
        }
    )
}

pub(crate) fn preview_schema_op(
    conn: &Connection,
    op: &SchemaOp,
) -> Result<SchemaImpactReport, StorageError> {
    preview_schema_op_with_mode(conn, op, false)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn preview_schema_op_with_mode(
    conn: &Connection,
    op: &SchemaOp,
    is_remote_v5: bool,
) -> Result<SchemaImpactReport, StorageError> {
    let mut dependency_guard_hits = 0u64;
    if let Err(err) = validate_schema_op_preconditions_with_mode(conn, op, is_remote_v5) {
        if is_dependency_guard_err(&err) {
            dependency_guard_hits = dependency_guard_hits.saturating_add(1);
        } else {
            return Err(err);
        }
    }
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
            if col.field_type == FieldType::Formula || *new_type == FieldType::Formula {
                return Err(StorageError::InvalidState {
                    code: "cannot_change_formula_column_type",
                });
            }
            validate_type_config(*new_type, new_config)?;
            validate_rollup_type_config(conn, *table_id, *new_type, new_config)?;
            if let Err(err) =
                ensure_rollups_compatible_with_type_change(conn, *table_id, *column_id, *new_type)
            {
                if is_dependency_guard_err(&err) {
                    if dependency_guard_hits == 0 {
                        dependency_guard_hits = 1;
                    }
                } else {
                    return Err(err);
                }
            }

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
            if col.archived_at.is_none() {
                return Err(StorageError::InvalidState {
                    code: "column_not_archived",
                });
            }
            if col.field_type == FieldType::Rollup {
                validate_rollup_type_config(conn, *table_id, col.field_type, &col.type_config)?;
            }
            if col.field_type == FieldType::Formula {
                let _ = validate_formula_column_for_restore(
                    conn,
                    *table_id,
                    *column_id,
                    &col.type_config,
                )?;
            }
            if col.field_type.has_physical_column() {
                let (total, hard_errors, _) =
                    evaluate_column_constraints(conn, &table, &col, &col.constraints)?;
                report.total_rows = total;
                report.hard_constraint_violations =
                    u64::try_from(hard_errors.len()).unwrap_or(u64::MAX);
                push_preview_hard_samples(&mut report, hard_errors)?;
            }
        }
        SchemaOp::RestoreTable { table_id } => {
            let table = catalog::load_table(conn, *table_id)?;
            if table.archived_at.is_none() {
                return Err(StorageError::InvalidState {
                    code: "table_not_archived",
                });
            }
            for col in catalog::load_table_columns(conn, *table_id)? {
                if col.archived_at.is_none() && col.field_type == FieldType::Rollup {
                    validate_rollup_type_config(conn, *table_id, col.field_type, &col.type_config)?;
                }
                if col.archived_at.is_none() && col.field_type == FieldType::Formula {
                    let _ = validate_formula_column_for_restore(
                        conn,
                        *table_id,
                        col.id,
                        &col.type_config,
                    )?;
                }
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

    report.hard_constraint_violations = report
        .hard_constraint_violations
        .saturating_add(dependency_guard_hits);
    populate_preview_formula_script_impact(conn, op, &mut report)?;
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
pub(super) fn inspect_column_conversion(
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
