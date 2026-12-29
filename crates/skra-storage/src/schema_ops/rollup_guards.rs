//! Rollup configuration validation and active-dependency guards for schema operations.

use std::collections::HashSet;

use rusqlite::Connection;
use skra_model::{
    ColumnDef, ColumnId, ColumnRef, FieldType, FilterExpr, FormulaResultType, Predicate,
    RelationDef, RelationDirection, RelationId, RollupAgg, RollupConfig, TableId, TypeConfig,
};

use super::load_column;
use crate::catalog;
use crate::error::StorageError;

const MAX_ROLLUP_FILTER_DEPTH: usize = 16;

/// Maps a [`FormulaResultType`] to its physical SQLite [`FieldType`] equivalent.
pub(super) const fn formula_result_field_type(rt: FormulaResultType) -> FieldType {
    match rt {
        FormulaResultType::Text => FieldType::Text,
        FormulaResultType::Integer => FieldType::Integer,
        FormulaResultType::Decimal => FieldType::Decimal,
        FormulaResultType::Float => FieldType::Float,
        FormulaResultType::Boolean => FieldType::Boolean,
        FormulaResultType::Date => FieldType::Date,
        FormulaResultType::DateTime => FieldType::DateTime,
        FormulaResultType::Duration => FieldType::Duration,
        FormulaResultType::Json => FieldType::Json,
    }
}

/// Resolves the effective SQLite [`FieldType`] for a column usable in a rollup target or filter,
/// permitting materialized (`!volatile`) formulas while rejecting volatile formulas and rollups.
pub(super) fn effective_sql_field_type(col: &ColumnDef) -> Option<FieldType> {
    match col.field_type {
        FieldType::Rollup | FieldType::RelationManyToMany => None,
        FieldType::Formula => {
            let fcfg = col.type_config.formula.as_ref()?;
            if fcfg.volatile {
                return None;
            }
            Some(formula_result_field_type(fcfg.result_type))
        }
        other if other.has_physical_column() => Some(other),
        _ => None,
    }
}

struct RollupFilterDeps {
    tables: HashSet<TableId>,
    relations: HashSet<RelationId>,
    columns: HashSet<(TableId, ColumnId)>,
}

pub(super) fn validate_rollup_type_config(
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
        let Some(eff_type) = effective_sql_field_type(&tc) else {
            return Err(StorageError::InvalidState {
                code: "invalid_rollup_target_type",
            });
        };
        if matches!(rc.agg, RollupAgg::Sum | RollupAgg::Avg)
            && !matches!(
                eff_type,
                FieldType::Integer | FieldType::Decimal | FieldType::Float | FieldType::Duration
            )
        {
            return Err(StorageError::InvalidState {
                code: "invalid_rollup_numeric_target",
            });
        }
        if matches!(rc.agg, RollupAgg::Min | RollupAgg::Max) && eff_type == FieldType::Relation1ToN
        {
            return Err(StorageError::InvalidState {
                code: "invalid_rollup_target_type",
            });
        }
    }
    if let Some(ref filter) = rc.filter {
        validate_rollup_filter_expr(conn, remote_table_id, filter, 0)?;
    }
    Ok(())
}

fn validate_rollup_filter_expr(
    conn: &Connection,
    table_id: TableId,
    expr: &FilterExpr,
    depth: usize,
) -> Result<(), StorageError> {
    if depth > MAX_ROLLUP_FILTER_DEPTH {
        return Err(StorageError::InvalidState {
            code: "invalid_rollup_filter",
        });
    }
    match expr {
        FilterExpr::And(items) | FilterExpr::Or(items) => {
            for item in items {
                validate_rollup_filter_expr(conn, table_id, item, depth + 1)?;
            }
            Ok(())
        }
        FilterExpr::Not(inner) => validate_rollup_filter_expr(conn, table_id, inner, depth + 1),
        FilterExpr::Predicate(pred) => validate_rollup_filter_pred(conn, table_id, pred, depth),
    }
}

fn validate_rollup_filter_pred(
    conn: &Connection,
    table_id: TableId,
    pred: &Predicate,
    depth: usize,
) -> Result<(), StorageError> {
    let check_col = |cid: ColumnId| -> Result<ColumnDef, StorageError> {
        let c = load_column(conn, table_id, cid)?;
        if c.archived_at.is_some() || effective_sql_field_type(&c).is_none() {
            return Err(StorageError::InvalidState {
                code: "invalid_rollup_filter",
            });
        }
        Ok(c)
    };
    let check_col_ref = |cr: ColumnRef| -> Result<(), StorageError> {
        if let ColumnRef::User(cid) = cr {
            let _ = check_col(cid)?;
        }
        Ok(())
    };
    match pred {
        Predicate::IsNull { column }
        | Predicate::IsNotNull { column }
        | Predicate::IsEmpty { column }
        | Predicate::IsNotEmpty { column }
        | Predicate::Compare { column, .. }
        | Predicate::Between { column, .. }
        | Predicate::InValues { column, .. }
        | Predicate::RelativeDate { column, .. } => check_col_ref(*column),
        Predicate::TextEq { column, .. }
        | Predicate::TextContains { column, .. }
        | Predicate::TextStartsWith { column, .. }
        | Predicate::TextEndsWith { column, .. }
        | Predicate::TextIn { column, .. }
        | Predicate::BoolIs { column, .. }
        | Predicate::SelectEq { column, .. }
        | Predicate::SelectIn { column, .. }
        | Predicate::MultiSelectHasAny { column, .. }
        | Predicate::MultiSelectHasAll { column, .. }
        | Predicate::MultiSelectExact { column, .. }
        | Predicate::HasAttachments { column }
        | Predicate::AttachmentCount { column, .. }
        | Predicate::AttachmentContainsBlob { column, .. }
        | Predicate::JsonPathExists { column, .. }
        | Predicate::JsonPathEq { column, .. } => {
            let _ = check_col(*column)?;
            Ok(())
        }
        Predicate::HasIssue { column, .. } => {
            if let Some(cid) = column {
                let _ = check_col(*cid)?;
            }
            Ok(())
        }
        Predicate::FullTextMatch { columns, .. } => {
            if let Some(cids) = columns {
                for &cid in cids {
                    let _ = check_col(cid)?;
                }
            }
            Ok(())
        }
        Predicate::RelationEq {
            relation_id,
            direction,
            ..
        }
        | Predicate::RelationIn {
            relation_id,
            direction,
            ..
        }
        | Predicate::RelationHasAll {
            relation_id,
            direction,
            ..
        } => {
            let _ = validate_filter_relation(conn, table_id, *relation_id, *direction)?;
            Ok(())
        }
        Predicate::RelationMatches {
            relation_id,
            direction,
            filter,
        } => {
            let next_tid = validate_filter_relation(conn, table_id, *relation_id, *direction)?;
            validate_rollup_filter_expr(conn, next_tid, filter, depth + 1)
        }
    }
}

fn validate_filter_relation(
    conn: &Connection,
    table_id: TableId,
    relation_id: RelationId,
    direction: RelationDirection,
) -> Result<TableId, StorageError> {
    let rel = catalog::load_relation(conn, relation_id)?;
    if rel.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "relation_is_archived",
        });
    }
    let next_tid = match direction {
        RelationDirection::Forward if rel.source_table_id == table_id => rel.target_table_id,
        RelationDirection::Reverse if rel.target_table_id == table_id => rel.source_table_id,
        _ => {
            return Err(StorageError::InvalidState {
                code: "invalid_rollup_filter",
            });
        }
    };
    let next_tbl = catalog::load_table(conn, next_tid)?;
    if next_tbl.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    Ok(next_tid)
}

fn collect_filter_deps(
    rels: &[RelationDef],
    table_id: TableId,
    expr: &FilterExpr,
    out: &mut RollupFilterDeps,
    depth: usize,
) {
    if depth > MAX_ROLLUP_FILTER_DEPTH {
        return;
    }
    match expr {
        FilterExpr::And(items) | FilterExpr::Or(items) => {
            for item in items {
                collect_filter_deps(rels, table_id, item, out, depth + 1);
            }
        }
        FilterExpr::Not(inner) => collect_filter_deps(rels, table_id, inner, out, depth + 1),
        FilterExpr::Predicate(pred) => match pred {
            Predicate::IsNull { column }
            | Predicate::IsNotNull { column }
            | Predicate::IsEmpty { column }
            | Predicate::IsNotEmpty { column }
            | Predicate::Compare { column, .. }
            | Predicate::Between { column, .. }
            | Predicate::InValues { column, .. }
            | Predicate::RelativeDate { column, .. } => {
                if let ColumnRef::User(cid) = *column {
                    out.columns.insert((table_id, cid));
                }
            }
            Predicate::TextEq { column, .. }
            | Predicate::TextContains { column, .. }
            | Predicate::TextStartsWith { column, .. }
            | Predicate::TextEndsWith { column, .. }
            | Predicate::TextIn { column, .. }
            | Predicate::BoolIs { column, .. }
            | Predicate::SelectEq { column, .. }
            | Predicate::SelectIn { column, .. }
            | Predicate::MultiSelectHasAny { column, .. }
            | Predicate::MultiSelectHasAll { column, .. }
            | Predicate::MultiSelectExact { column, .. }
            | Predicate::HasAttachments { column }
            | Predicate::AttachmentCount { column, .. }
            | Predicate::AttachmentContainsBlob { column, .. }
            | Predicate::JsonPathExists { column, .. }
            | Predicate::JsonPathEq { column, .. } => {
                out.columns.insert((table_id, *column));
            }
            Predicate::HasIssue {
                column: Some(cid), ..
            } => {
                out.columns.insert((table_id, *cid));
            }
            Predicate::FullTextMatch {
                columns: Some(cids),
                ..
            } => {
                for &cid in cids {
                    out.columns.insert((table_id, cid));
                }
            }
            Predicate::RelationEq {
                relation_id,
                direction,
                ..
            }
            | Predicate::RelationIn {
                relation_id,
                direction,
                ..
            }
            | Predicate::RelationHasAll {
                relation_id,
                direction,
                ..
            } => {
                out.relations.insert(*relation_id);
                if let Some(r) = rels.iter().find(|r| r.id == *relation_id) {
                    let remote = match direction {
                        RelationDirection::Forward => r.target_table_id,
                        RelationDirection::Reverse => r.source_table_id,
                    };
                    out.tables.insert(remote);
                }
            }
            Predicate::RelationMatches {
                relation_id,
                direction,
                filter,
            } => {
                out.relations.insert(*relation_id);
                if let Some(r) = rels.iter().find(|r| r.id == *relation_id) {
                    let remote = match direction {
                        RelationDirection::Forward => r.target_table_id,
                        RelationDirection::Reverse => r.source_table_id,
                    };
                    out.tables.insert(remote);
                    collect_filter_deps(rels, remote, filter, out, depth + 1);
                }
            }
            Predicate::HasIssue { column: None, .. }
            | Predicate::FullTextMatch { columns: None, .. } => {}
        },
    }
}

fn rollup_filter_deps(
    rels: &[RelationDef],
    rc: &RollupConfig,
    remote_table_id: TableId,
) -> RollupFilterDeps {
    let mut deps = RollupFilterDeps {
        tables: HashSet::new(),
        relations: HashSet::new(),
        columns: HashSet::new(),
    };
    if let Some(ref f) = rc.filter {
        collect_filter_deps(rels, remote_table_id, f, &mut deps, 0);
    }
    deps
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

pub(super) fn ensure_no_active_rollup_depends_on_relation(
    conn: &Connection,
    relation_id: RelationId,
) -> Result<(), StorageError> {
    let rels = catalog::load_all_relations(conn)?;
    for col in active_rollup_columns(conn)? {
        if let Some(rc) = &col.type_config.rollup {
            if rc.relation_id == relation_id {
                return Err(StorageError::InvalidState {
                    code: "relation_referenced_by_rollup",
                });
            }
            if let Some(rel) = rels.iter().find(|r| r.id == rc.relation_id) {
                let remote = match rc.direction {
                    RelationDirection::Forward => rel.target_table_id,
                    RelationDirection::Reverse => rel.source_table_id,
                };
                if rollup_filter_deps(&rels, rc, remote)
                    .relations
                    .contains(&relation_id)
                {
                    return Err(StorageError::InvalidState {
                        code: "relation_referenced_by_rollup",
                    });
                }
            }
        }
    }
    Ok(())
}

pub(super) fn ensure_no_active_rollup_depends_on_table(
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
            if remote == table_id
                || rollup_filter_deps(&rels, rc, remote)
                    .tables
                    .contains(&table_id)
            {
                return Err(StorageError::InvalidState {
                    code: "table_referenced_by_rollup",
                });
            }
        }
    }
    Ok(())
}

pub(super) fn ensure_no_active_rollup_depends_on_column(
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
            && let Some(rel) = rels.iter().find(|r| r.id == rc.relation_id)
        {
            let remote = match rc.direction {
                RelationDirection::Forward => rel.target_table_id,
                RelationDirection::Reverse => rel.source_table_id,
            };
            if (remote == table_id && rc.target_column_id == Some(column_id))
                || rollup_filter_deps(&rels, rc, remote)
                    .columns
                    .contains(&(table_id, column_id))
            {
                return Err(StorageError::InvalidState {
                    code: "column_referenced_by_rollup",
                });
            }
        }
    }
    Ok(())
}

pub(super) fn ensure_rollups_compatible_with_type_change(
    conn: &Connection,
    table_id: TableId,
    column_id: ColumnId,
    new_type: FieldType,
) -> Result<(), StorageError> {
    let rels = catalog::load_all_relations(conn)?;
    for col in active_rollup_columns(conn)? {
        if let Some(rc) = &col.type_config.rollup
            && let Some(rel) = rels.iter().find(|r| r.id == rc.relation_id)
        {
            let remote = match rc.direction {
                RelationDirection::Forward => rel.target_table_id,
                RelationDirection::Reverse => rel.source_table_id,
            };
            if rollup_filter_deps(&rels, rc, remote)
                .columns
                .contains(&(table_id, column_id))
            {
                return Err(StorageError::InvalidState {
                    code: "column_referenced_by_rollup",
                });
            }
            if remote == table_id && rc.target_column_id == Some(column_id) {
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
