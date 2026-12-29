//! Two-mode Rollup compilation (Mode A late-materialized subqueries & Mode B pre-agg CTEs).

use std::collections::{HashMap, HashSet};

use skra_model::{
    ColumnDef, ColumnId, ColumnRef, FieldType, FilterExpr, Predicate, RelationDef,
    RelationDirection, RelationKind, RollupAgg, RollupConfig, TableDef, TableId,
};

use super::filter::compile_filter_expr;
use super::{
    CompileState, CompiledRollupMeta, MAX_FILTER_DEPTH, MAX_FILTER_NODES, MAX_ROLLUP_LOOKUP_LIST,
    validate_physical_ident,
};
use crate::error::QueryError;

// --- Rollup Compilation (Mode A & Mode B) ---

pub(super) fn collect_rollup_refs_in_filter(
    st: &CompileState<'_>,
    table_id: TableId,
    filter: &FilterExpr,
    order: &mut Vec<ColumnId>,
    seen: &mut HashSet<ColumnId>,
    depth: usize,
    visited: &mut usize,
) -> Result<(), QueryError> {
    if depth > MAX_FILTER_DEPTH {
        return Err(QueryError::LimitExceeded {
            limit: "filter_depth",
            max: MAX_FILTER_DEPTH,
        });
    }
    *visited += 1;
    if *visited > MAX_FILTER_NODES {
        return Err(QueryError::LimitExceeded {
            limit: "filter_nodes",
            max: MAX_FILTER_NODES,
        });
    }
    match filter {
        FilterExpr::And(items) | FilterExpr::Or(items) => {
            for item in items {
                collect_rollup_refs_in_filter(st, table_id, item, order, seen, depth + 1, visited)?;
            }
        }
        FilterExpr::Not(inner) => {
            collect_rollup_refs_in_filter(st, table_id, inner, order, seen, depth + 1, visited)?;
        }
        FilterExpr::Predicate(pred) => {
            let col_ref = match pred {
                Predicate::IsNull { column }
                | Predicate::IsNotNull { column }
                | Predicate::IsEmpty { column }
                | Predicate::IsNotEmpty { column }
                | Predicate::Compare { column, .. }
                | Predicate::Between { column, .. }
                | Predicate::InValues { column, .. }
                | Predicate::RelativeDate { column, .. } => Some(*column),
                _ => None,
            };
            if let Some(ColumnRef::User(cid)) = col_ref
                && let Ok(col) = st.active_column(table_id, cid)
                && col.field_type == FieldType::Rollup
                && seen.insert(cid)
            {
                order.push(cid);
            }
        }
    }
    Ok(())
}

pub(super) struct ValidatedRollup<'a> {
    pub(super) config: &'a RollupConfig,
    pub(super) rel: &'a RelationDef,
    pub(super) remote_table: &'a TableDef,
    pub(super) target_col: Option<&'a ColumnDef>,
}

pub(super) fn validate_rollup_column<'a>(
    st: &CompileState<'a>,
    table_id: TableId,
    col: &'a ColumnDef,
) -> Result<ValidatedRollup<'a>, QueryError> {
    let config = col
        .type_config
        .rollup
        .as_ref()
        .ok_or_else(|| QueryError::InvalidRollup {
            detail: format!("rollup column {} missing RollupConfig", col.id),
        })?;
    let rel = st.active_relation(config.relation_id)?;

    let remote_table_id = match config.direction {
        RelationDirection::Forward => {
            if rel.source_table_id != table_id {
                return Err(QueryError::InvalidRollup {
                    detail: "Forward rollup relation source_table_id mismatch".to_owned(),
                });
            }
            rel.target_table_id
        }
        RelationDirection::Reverse => {
            if rel.target_table_id != table_id {
                return Err(QueryError::InvalidRollup {
                    detail: "Reverse rollup relation target_table_id mismatch".to_owned(),
                });
            }
            rel.source_table_id
        }
    };
    let remote_table = st.active_table(remote_table_id)?;

    let target_col = if config.agg == RollupAgg::Count {
        None
    } else {
        let tcid = config
            .target_column_id
            .ok_or_else(|| QueryError::InvalidRollup {
                detail: "rollup aggregation requires target_column_id".to_owned(),
            })?;
        let tc = st.active_column(remote_table.id, tcid)?;
        if !tc.field_type.has_physical_column()
            || matches!(tc.field_type, FieldType::Rollup | FieldType::Formula)
        {
            return Err(QueryError::InvalidRollup {
                detail: format!("rollup target column cannot be {}", tc.field_type.as_tag()),
            });
        }
        if matches!(config.agg, RollupAgg::Sum | RollupAgg::Avg)
            && !matches!(
                tc.field_type,
                FieldType::Integer | FieldType::Decimal | FieldType::Float | FieldType::Duration
            )
        {
            return Err(QueryError::InvalidRollup {
                detail: format!("SUM/AVG rollup unsupported on {}", tc.field_type.as_tag()),
            });
        }
        if matches!(config.agg, RollupAgg::Min | RollupAgg::Max)
            && tc.field_type == FieldType::Relation1ToN
        {
            return Err(QueryError::InvalidRollup {
                detail: "MIN/MAX rollup unsupported on Relation1ToN".to_owned(),
            });
        }
        Some(tc)
    };

    Ok(ValidatedRollup {
        config,
        rel,
        remote_table,
        target_col,
    })
}

fn rollup_agg_sql_expr(
    agg: RollupAgg,
    remote_alias: &str,
    target_col: Option<&ColumnDef>,
) -> Result<String, QueryError> {
    if agg == RollupAgg::Count {
        return Ok("COUNT(*)".to_owned());
    }
    let tc = target_col.ok_or_else(|| QueryError::InvalidRollup {
        detail: "missing target column for rollup".to_owned(),
    })?;
    let tcq = validate_physical_ident(&tc.physical_name)?;
    let col_expr = format!("{remote_alias}.{tcq}");

    Ok(match agg {
        RollupAgg::Count => "COUNT(*)".to_owned(),
        RollupAgg::CountNonEmpty => match tc.field_type {
            FieldType::Text => {
                format!(
                    "COALESCE(SUM(CASE WHEN {col_expr} IS NOT NULL AND {col_expr} != '' THEN 1 ELSE 0 END), 0)"
                )
            }
            FieldType::MultiSelect | FieldType::Attachment => {
                format!(
                    "COALESCE(SUM(CASE WHEN {col_expr} IS NOT NULL AND {col_expr} != '[]' AND {col_expr} != '' THEN 1 ELSE 0 END), 0)"
                )
            }
            _ => format!("COUNT({col_expr})"),
        },
        RollupAgg::Sum => match tc.field_type {
            FieldType::Float => format!("SUM({col_expr})"),
            _ => format!("skra_dec_sum({col_expr})"),
        },
        RollupAgg::Avg => match tc.field_type {
            FieldType::Float => format!("AVG({col_expr})"),
            _ => format!("skra_dec_avg({col_expr})"),
        },
        RollupAgg::Min => format!("MIN({col_expr})"),
        RollupAgg::Max => format!("MAX({col_expr})"),
        RollupAgg::LookupSingle => col_expr,
        RollupAgg::LookupList => format!("json_group_array({col_expr})"),
    })
}

/// Mode B: Pre-aggregated CTE grouped by owning table `_id`.
#[allow(clippy::too_many_lines)]
pub(super) fn compile_rollup_preagg_cte(
    st: &mut CompileState<'_>,
    table_id: TableId,
    col: &ColumnDef,
    cte_idx: usize,
    include_deleted: bool,
) -> Result<(String, CompiledRollupMeta, String), QueryError> {
    let vr = validate_rollup_column(st, table_id, col)?;
    let remote_q = validate_physical_ident(&vr.remote_table.physical_name)?;
    let ra = st.next_alias("_rr");
    let empty_preagg = HashMap::new();

    let mut sub_where = vec![format!("{ra}._deleted_at IS NULL")];
    if let Some(sub_filter) = &vr.config.filter {
        let f_sql =
            compile_filter_expr(st, vr.remote_table.id, &ra, sub_filter, &empty_preagg, 0, 1)?;
        sub_where.push(format!("({f_sql})"));
    }

    let agg_expr = rollup_agg_sql_expr(vr.config.agg, &ra, vr.target_col)?;
    let cte_sql = match (vr.rel.kind, vr.config.direction) {
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Reverse,
        ) => {
            let fk_col = st.active_column(vr.rel.source_table_id, vr.rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            sub_where.push(format!("{ra}.{fk_q} IS NOT NULL"));
            if matches!(
                vr.config.agg,
                RollupAgg::LookupSingle | RollupAgg::LookupList
            ) {
                return Err(QueryError::InvalidRollup {
                    detail: "LookupSingle/LookupList rollups cannot be filtered or sorted directly"
                        .to_owned(),
                });
            }
            format!(
                "SELECT {ra}.{fk_q} AS _key, {agg_expr} AS _val FROM {remote_q} AS {ra} WHERE {} GROUP BY {ra}.{fk_q}",
                sub_where.join(" AND ")
            )
        }
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Forward,
        ) => {
            let own_table = st.active_table(table_id)?;
            let own_q = validate_physical_ident(&own_table.physical_name)?;
            let fk_col = st.active_column(vr.rel.source_table_id, vr.rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            let oa = st.next_alias("_ro");
            if matches!(vr.config.agg, RollupAgg::LookupList) {
                return Err(QueryError::InvalidRollup {
                    detail: "LookupList rollup cannot be filtered or sorted directly".to_owned(),
                });
            }
            if !include_deleted {
                sub_where.insert(0, format!("{oa}._deleted_at IS NULL"));
            }
            if vr.config.agg == RollupAgg::LookupSingle {
                format!(
                    "SELECT {oa}._id AS _key, {agg_expr} AS _val FROM {own_q} AS {oa} JOIN {remote_q} AS {ra} ON {ra}._id = {oa}.{fk_q} WHERE {}",
                    sub_where.join(" AND ")
                )
            } else {
                format!(
                    "SELECT {oa}._id AS _key, {agg_expr} AS _val FROM {own_q} AS {oa} JOIN {remote_q} AS {ra} ON {ra}._id = {oa}.{fk_q} WHERE {} GROUP BY {oa}._id",
                    sub_where.join(" AND ")
                )
            }
        }
        (RelationKind::ManyToMany, dir) => {
            if matches!(
                vr.config.agg,
                RollupAgg::LookupSingle | RollupAgg::LookupList
            ) {
                return Err(QueryError::InvalidRollup {
                    detail: "LookupSingle/LookupList rollups cannot be filtered or sorted directly"
                        .to_owned(),
                });
            }
            let jname = vr
                .rel
                .join_table_name
                .as_deref()
                .ok_or_else(|| QueryError::CorruptedResult("missing join table".to_owned()))?;
            let jq = validate_physical_ident(jname)?;
            let ja = st.next_alias("_rj");
            let (own_col, remote_col) = match dir {
                RelationDirection::Forward => ("_source_id", "_target_id"),
                RelationDirection::Reverse => ("_target_id", "_source_id"),
            };
            sub_where.push(format!("{ja}._deleted_at IS NULL"));
            format!(
                "SELECT {ja}.{own_col} AS _key, {agg_expr} AS _val FROM {jq} AS {ja} JOIN {remote_q} AS {ra} ON {ra}._id = {ja}.{remote_col} WHERE {} GROUP BY {ja}.{own_col}",
                sub_where.join(" AND ")
            )
        }
    };

    let meta = CompiledRollupMeta {
        column_id: col.id,
        agg: vr.config.agg,
        target_field_type: vr.target_col.map(|c| c.field_type),
        target_decimal_scale: vr.target_col.map_or(0, |c| c.type_config.decimal_scale),
        target_type_config: vr.target_col.map(|c| Box::new(c.type_config.clone())),
    };

    let cte_name = format!("_rollup_{cte_idx}");
    let outer_expr = if matches!(vr.config.agg, RollupAgg::Count | RollupAgg::CountNonEmpty) {
        format!("COALESCE({cte_name}._val, 0)")
    } else {
        format!("{cte_name}._val")
    };

    Ok((cte_sql, meta, outer_expr))
}

/// Mode A: Late-materialized correlated subquery evaluated only for rows in `_page`.
#[allow(clippy::too_many_lines)]
pub(super) fn compile_rollup_correlated_subquery(
    st: &mut CompileState<'_>,
    table_id: TableId,
    col: &ColumnDef,
) -> Result<(String, CompiledRollupMeta), QueryError> {
    let vr = validate_rollup_column(st, table_id, col)?;
    let remote_q = validate_physical_ident(&vr.remote_table.physical_name)?;
    let ra = st.next_alias("_lr");
    let empty_preagg = HashMap::new();

    let mut sub_where = vec![format!("{ra}._deleted_at IS NULL")];
    if let Some(sub_filter) = &vr.config.filter {
        let f_sql =
            compile_filter_expr(st, vr.remote_table.id, &ra, sub_filter, &empty_preagg, 0, 1)?;
        sub_where.push(format!("({f_sql})"));
    }

    let (from_clause, order_clause) = match (vr.rel.kind, vr.config.direction) {
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Reverse,
        ) => {
            let fk_col = st.active_column(vr.rel.source_table_id, vr.rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            sub_where.push(format!("{ra}.{fk_q} = _page._id"));
            (format!("{remote_q} AS {ra}"), format!("{ra}._id ASC"))
        }
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Forward,
        ) => {
            let own_table = st.active_table(table_id)?;
            let own_q = validate_physical_ident(&own_table.physical_name)?;
            let fk_col = st.active_column(vr.rel.source_table_id, vr.rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            let oa = st.next_alias("_lo");
            sub_where.push(format!("{oa}._id = _page._id"));
            (
                format!("{own_q} AS {oa} JOIN {remote_q} AS {ra} ON {ra}._id = {oa}.{fk_q}"),
                format!("{ra}._id ASC"),
            )
        }
        (RelationKind::ManyToMany, dir) => {
            let jname = vr
                .rel
                .join_table_name
                .as_deref()
                .ok_or_else(|| QueryError::CorruptedResult("missing join table".to_owned()))?;
            let jq = validate_physical_ident(jname)?;
            let ja = st.next_alias("_lj");
            let (own_col, remote_col) = match dir {
                RelationDirection::Forward => ("_source_id", "_target_id"),
                RelationDirection::Reverse => ("_target_id", "_source_id"),
            };
            sub_where.push(format!("{ja}.{own_col} = _page._id"));
            sub_where.push(format!("{ja}._deleted_at IS NULL"));
            (
                format!("{jq} AS {ja} JOIN {remote_q} AS {ra} ON {ra}._id = {ja}.{remote_col}"),
                format!("{ja}._sort_order ASC, {ra}._id ASC"),
            )
        }
    };

    let sql = match vr.config.agg {
        RollupAgg::LookupSingle => {
            let tc = vr.target_col.ok_or_else(|| QueryError::InvalidRollup {
                detail: "LookupSingle requires target_column_id".to_owned(),
            })?;
            let tcq = validate_physical_ident(&tc.physical_name)?;
            format!(
                "SELECT {ra}.{tcq} FROM {from_clause} WHERE {} ORDER BY {order_clause} LIMIT 1",
                sub_where.join(" AND ")
            )
        }
        RollupAgg::LookupList => {
            let tc = vr.target_col.ok_or_else(|| QueryError::InvalidRollup {
                detail: "LookupList requires target_column_id".to_owned(),
            })?;
            let tcq = validate_physical_ident(&tc.physical_name)?;
            // `json_group_array` rejects raw SQLite BLOBs, so hex-encode Relation1ToN UUID bytes.
            let proj = if tc.field_type == FieldType::Relation1ToN {
                format!("CASE WHEN {ra}.{tcq} IS NOT NULL THEN lower(hex({ra}.{tcq})) END")
            } else {
                format!("{ra}.{tcq}")
            };
            format!(
                "SELECT COALESCE(json_group_array(_v), '[]') FROM (SELECT {proj} AS _v FROM {from_clause} WHERE {} ORDER BY {order_clause} LIMIT {MAX_ROLLUP_LOOKUP_LIST})",
                sub_where.join(" AND ")
            )
        }
        other => {
            let agg_expr = rollup_agg_sql_expr(other, &ra, vr.target_col)?;
            let raw = format!(
                "SELECT {agg_expr} FROM {from_clause} WHERE {}",
                sub_where.join(" AND ")
            );
            if matches!(other, RollupAgg::Count | RollupAgg::CountNonEmpty) {
                format!("COALESCE(({raw}), 0)")
            } else {
                raw
            }
        }
    };

    let meta = CompiledRollupMeta {
        column_id: col.id,
        agg: vr.config.agg,
        target_field_type: vr.target_col.map(|c| c.field_type),
        target_decimal_scale: vr.target_col.map_or(0, |c| c.type_config.decimal_scale),
        target_type_config: vr.target_col.map(|c| Box::new(c.type_config.clone())),
    };

    Ok((sql, meta))
}
