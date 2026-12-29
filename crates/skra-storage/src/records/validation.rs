//! Record cell validation, constraint checks, soft-unique peer cleanup, and issue loading.

use std::collections::BTreeMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params};
use skra_model::{
    CellValue, ColumnConstraints, ColumnDef, ColumnId, Decimal, Enforcement, IsoDate, IssueKind,
    IssueSeverity, RecordId, TableDef, TableId, ValidationCode, ValidationIssue,
};

use super::get_record;
use crate::catalog;
use crate::convert::encode_cell_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::undo::{SavedCellIssue, UndoAction};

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
pub(super) fn validate_and_encode_row(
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
            let has_sync_blobs: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_sync_blobs')",
                [],
                |r| r.get(0),
            )?;
            for hash in hashes {
                let mut exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM _skra_blobs WHERE blake3_hash = ?1)",
                    params![hash.as_bytes().as_slice()],
                    |r| r.get(0),
                )?;
                if !exists && has_sync_blobs {
                    exists = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM _skra_sync_blobs WHERE blake3_hash = ?1 AND remote_present = 1)",
                        params![hash.as_bytes().as_slice()],
                        |r| r.get(0),
                    )?;
                }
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
pub(super) fn clear_stale_soft_unique_peer(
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

pub(super) fn load_cell_issues_for_cell(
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

pub(super) fn load_non_quarantine_issues_for_cell(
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

pub(super) fn load_non_quarantine_issues_for_record(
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

pub(super) fn active_physical_columns(
    conn: &Connection,
    table_id: TableId,
) -> Result<Vec<ColumnDef>, StorageError> {
    Ok(catalog::load_table_columns(conn, table_id)?
        .into_iter()
        .filter(|c| c.archived_at.is_none() && c.field_type.has_physical_column())
        .collect())
}
