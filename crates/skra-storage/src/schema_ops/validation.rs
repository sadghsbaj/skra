//! Schema precondition, rollup dependency, restore integrity, and constraint validation helpers.

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params};
use skra_model::{
    CellValue, ColumnConstraints, ColumnDef, ColumnId, ColumnSpec, Decimal, DecimalError,
    FieldType, IsoDate, IssueKind, MAX_DECIMAL_SCALE, RecordId, RelationId, RelationKind, TableDef,
    TableId, TypeConfig, ValidationCode, ValidationIssue,
};

pub(super) use super::rollup_guards::{
    ensure_no_active_rollup_depends_on_column, ensure_no_active_rollup_depends_on_relation,
    ensure_no_active_rollup_depends_on_table, ensure_rollups_compatible_with_type_change,
    validate_rollup_type_config,
};
use crate::catalog;
use crate::convert::{ConversionResult, convert_cell_value, decode_sql_value, encode_cell_value};
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::records::{SoftWarning, record_constraint_violation, validate_value_constraints};

// --- Restore referential-integrity helpers ---

pub(super) fn validate_column_relation_on_restore(
    tx: &Connection,
    tbl: &TableDef,
    col: &ColumnDef,
    record_sync: bool,
) -> Result<usize, StorageError> {
    let rels = catalog::load_all_relations(tx)?;
    let Some(rel) = rels.iter().find(|r| r.source_column_id == col.id) else {
        return Ok(0);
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
            Ok(0)
        }
        RelationKind::ManyToMany => {
            if let Some(jname) = &rel.join_table_name {
                prune_stale_mn_links(
                    tx,
                    rel.id,
                    jname,
                    &tbl.physical_name,
                    &target_tbl.physical_name,
                    record_sync,
                )
            } else {
                Ok(0)
            }
        }
    }
}

pub(super) fn validate_table_relations_on_restore(
    tx: &Connection,
    tbl: &TableDef,
    record_sync: bool,
) -> Result<usize, StorageError> {
    let cols = catalog::load_table_columns(tx, tbl.id)?;
    let rels = catalog::load_all_relations(tx)?;
    let mut pruned_total = 0usize;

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
            pruned_total = pruned_total.saturating_add(prune_stale_mn_links(
                tx,
                rel.id,
                jname,
                &src_tbl.physical_name,
                &dst_tbl.physical_name,
                record_sync,
            )?);
        }
    }
    Ok(pruned_total)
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
    relation_id: RelationId,
    join_table_name: &str,
    src_phys: &str,
    dst_phys: &str,
    record_sync: bool,
) -> Result<usize, StorageError> {
    // During remote CRDT Phase 1 SchemaOp replay (`record_sync == false`), never emit local
    // `_skra_oplog` unlinks or overwrite `_skra_link_hlc`: Phase 2 may restore endpoints in the
    // same batch, and post-Phase-2 reconciliation cleans up any still-soft-deleted M:N endpoints.
    if !record_sync {
        return Ok(0);
    }
    let jq = quote_ident(join_table_name);
    let src_q = quote_ident(src_phys);
    let dst_q = quote_ident(dst_phys);
    let mut stmt = tx.prepare(&format!(
        "SELECT _source_id, _target_id FROM {jq}
         WHERE _deleted_at IS NULL
           AND (
               NOT EXISTS (SELECT 1 FROM {src_q} WHERE _id = {jq}._source_id AND _deleted_at IS NULL)
               OR NOT EXISTS (SELECT 1 FROM {dst_q} WHERE _id = {jq}._target_id AND _deleted_at IS NULL)
           )"
    ))?;
    let mut rows = stmt.query([])?;
    let mut pairs = Vec::new();
    while let Some(r) = rows.next()? {
        let sb: Vec<u8> = r.get(0)?;
        let tb: Vec<u8> = r.get(1)?;
        pairs.push((RecordId::from_slice(&sb)?, RecordId::from_slice(&tb)?));
    }
    drop(rows);
    drop(stmt);

    for &(src_id, dst_id) in &pairs {
        crate::records::apply_unlink_raw(tx, relation_id, src_id, dst_id)?;
    }
    Ok(pairs.len())
}

// --- Quarantine, constraint & config validation helpers ---

pub(super) fn is_relation_field(ft: FieldType) -> bool {
    matches!(ft, FieldType::Relation1ToN | FieldType::RelationManyToMany)
}

pub(super) fn validate_column_spec(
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
    } else if spec.field_type == FieldType::Formula || spec.type_config.formula.is_some() {
        return Err(StorageError::InvalidState {
            code: "invalid_formula_config",
        });
    }
    if spec.field_type == FieldType::Formula
        && spec.default_value.as_ref().is_some_and(|v| !v.is_null())
    {
        return Err(StorageError::InvalidState {
            code: "formula_cannot_have_default_value",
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
                if !crate::blobs::blob_exists_local_or_remote(conn, *hash)? {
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

pub(super) fn validate_type_config(
    field_type: FieldType,
    config: &TypeConfig,
) -> Result<(), StorageError> {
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

pub(super) fn validate_constraints(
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
pub(super) fn effective_constraints_for_type(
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

pub(super) fn reconcile_default_value(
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

pub(super) fn load_column_quarantine_map(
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
pub(super) fn convert_with_quarantine(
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
pub(super) fn select_config_needs_rebuild(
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

    // 2. Check if any removed option is referenced by ANY row (active or soft-deleted) so
    //    soft-deleted rows also go through quarantine-preserving rebuild before future RestoreRecord.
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
        "SELECT {col_q} FROM {tbl_q} WHERE {col_q} IS NOT NULL"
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
pub(super) enum SqlValueKey {
    Null,
    Integer(i64),
    RealBits(u64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlValueKey {
    pub(super) fn from_sql(val: &SqlValue) -> Self {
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
pub(super) fn evaluate_column_constraints(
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

pub(super) const fn validation_code_to_issue_kind(code: &ValidationCode) -> IssueKind {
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
