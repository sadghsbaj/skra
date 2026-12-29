//! Grouped aggregation, `DateBucket` bucketing, and non-empty expression compilation.

use core::fmt::Write as _;
use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use skra_model::{
    AggregateClause, AggregateFunc, AggregateSortTarget, AggregateSpec, CatalogSnapshot, ColumnId,
    ColumnRef, DateBucket, FieldType, GroupByClause, NullsOrder, QueryContext, RollupAgg,
    SortDirection, SystemColumn, TableId, Weekday,
};

use super::filter::compile_filter_expr;
use super::keyset::{sort_key_sql_expr, system_col_sql};
use super::rollup::{
    collect_rollup_refs_in_filter, compile_rollup_preagg_cte, validate_rollup_column,
};
use super::{
    CompileState, CompiledAggregateMeta, CompiledAggregateQuery, CompiledGroupKey,
    CompiledRollupMeta, MAX_AGGREGATES, MAX_GROUP_BY_COLS, MAX_ROLLUPS_PER_QUERY, MAX_SORT_CLAUSES,
    validate_physical_ident,
};
use crate::error::QueryError;

/// Compiles an [`AggregateSpec`] into executable parameterized SQL.
///
/// # Errors
/// Returns [`QueryError`] if the table, columns, predicates, or aggregate limits are invalid.
#[allow(clippy::too_many_lines)]
pub fn compile_aggregate_query(
    catalog: &CatalogSnapshot,
    spec: &AggregateSpec,
    ctx: &QueryContext,
) -> Result<CompiledAggregateQuery, QueryError> {
    if spec.group_by.len() > MAX_GROUP_BY_COLS {
        return Err(QueryError::LimitExceeded {
            limit: "group_by_cols",
            max: MAX_GROUP_BY_COLS,
        });
    }
    if spec.aggregates.is_empty() || spec.aggregates.len() > MAX_AGGREGATES {
        return Err(QueryError::LimitExceeded {
            limit: "aggregates",
            max: MAX_AGGREGATES,
        });
    }
    if spec.sort.len() > MAX_SORT_CLAUSES {
        return Err(QueryError::LimitExceeded {
            limit: "sort_clauses",
            max: MAX_SORT_CLAUSES,
        });
    }

    let mut st = CompileState::new(catalog, ctx);
    let table = st.active_table(spec.table_id)?;
    let table_q = validate_physical_ident(&table.physical_name)?;

    // Pre-aggregate any rollups referenced in filter, group_by, or count/fill aggregates.
    let mut preagg_ids = Vec::new();
    let mut preagg_set = HashSet::new();
    if let Some(filter) = &spec.filter {
        let mut visited = 0usize;
        collect_rollup_refs_in_filter(
            &st,
            table.id,
            filter,
            &mut preagg_ids,
            &mut preagg_set,
            0,
            &mut visited,
        )?;
    }
    for gb in &spec.group_by {
        if let ColumnRef::User(cid) = gb.column
            && let Ok(col) = st.active_column(table.id, cid)
            && col.field_type == FieldType::Rollup
            && preagg_set.insert(cid)
        {
            preagg_ids.push(cid);
        }
    }
    for agg in &spec.aggregates {
        let maybe_col = match agg.func {
            AggregateFunc::CountNonEmpty(c)
            | AggregateFunc::EmptyCount(c)
            | AggregateFunc::FilledPercent(c) => Some(c),
            _ => None,
        };
        if let Some(ColumnRef::User(cid)) = maybe_col
            && let Ok(col) = st.active_column(table.id, cid)
            && col.field_type == FieldType::Rollup
            && preagg_set.insert(cid)
        {
            preagg_ids.push(cid);
        }
    }
    if preagg_ids.len() > MAX_ROLLUPS_PER_QUERY {
        return Err(QueryError::LimitExceeded {
            limit: "rollups_per_query",
            max: MAX_ROLLUPS_PER_QUERY,
        });
    }

    let mut cte_defs = Vec::new();
    let mut preagg_exprs = HashMap::new();
    let mut preagg_metas = HashMap::new();
    let mut preagg_joins = Vec::new();
    for (idx, &cid) in preagg_ids.iter().enumerate() {
        let col = st.active_column(table.id, cid)?;
        let (cte_sql, meta, expr_sql) =
            compile_rollup_preagg_cte(&mut st, table.id, col, idx, spec.include_deleted)?;
        let cte_name = format!("_rollup_{idx}");
        cte_defs.push(format!("{cte_name} AS ({cte_sql})"));
        preagg_joins.push(format!("LEFT JOIN {cte_name} ON {cte_name}._key = t._id"));
        preagg_exprs.insert(cid, expr_sql);
        preagg_metas.insert(cid, meta);
    }

    let mut select_exprs = Vec::new();
    let mut group_by_exprs = Vec::new();
    let mut group_keys = Vec::with_capacity(spec.group_by.len());

    for (idx, gb) in spec.group_by.iter().enumerate() {
        let (expr, meta) =
            compile_group_by_expr(&st, table.id, "t", gb, &preagg_exprs, &preagg_metas)?;
        select_exprs.push(format!("{expr} AS _g{idx}"));
        group_by_exprs.push(expr);
        group_keys.push(meta);
    }

    let mut aggregates = Vec::with_capacity(spec.aggregates.len());
    let mut alias_to_sql_col: HashMap<String, String> = HashMap::new();
    for (idx, agg) in spec.aggregates.iter().enumerate() {
        let (expr, meta) = compile_aggregate_clause(&st, table.id, "t", agg, &preagg_exprs)?;
        let col_alias = format!("_a{idx}");
        // For FilledPercent we project TWO columns: non_empty count and total count,
        // and sort by the exact ratio rather than raw non-empty count.
        if matches!(agg.func, AggregateFunc::FilledPercent(_)) {
            select_exprs.push(format!("{expr} AS {col_alias}"));
            select_exprs.push(format!("COUNT(*) AS _a{idx}_tot"));
            alias_to_sql_col.insert(
                agg.alias.clone(),
                format!("CASE WHEN _a{idx}_tot = 0 THEN 0.0 ELSE CAST({col_alias} AS REAL) / _a{idx}_tot END"),
            );
        } else {
            select_exprs.push(format!("{expr} AS {col_alias}"));
            alias_to_sql_col.insert(agg.alias.clone(), col_alias);
        }
        aggregates.push(meta);
    }

    let mut where_parts = Vec::new();
    if !spec.include_deleted {
        where_parts.push("t._deleted_at IS NULL".to_owned());
    }
    if let Some(filter) = &spec.filter {
        let f_sql = compile_filter_expr(&mut st, table.id, "t", filter, &preagg_exprs, 0, 0)?;
        where_parts.push(format!("({f_sql})"));
    }

    let mut sql = String::new();
    if !cte_defs.is_empty() {
        let _ = write!(sql, "WITH {} ", cte_defs.join(", "));
    }
    let _ = write!(
        sql,
        "SELECT {} FROM {table_q} AS t {}",
        select_exprs.join(", "),
        preagg_joins.join(" ")
    );
    if !where_parts.is_empty() {
        let _ = write!(sql, " WHERE {}", where_parts.join(" AND "));
    }
    if !group_by_exprs.is_empty() {
        let _ = write!(sql, " GROUP BY {}", group_by_exprs.join(", "));
    }

    if !spec.sort.is_empty() {
        let mut order_terms = Vec::with_capacity(spec.sort.len());
        for s in &spec.sort {
            let target_col = match &s.target {
                AggregateSortTarget::GroupKey(idx) => {
                    if *idx >= group_keys.len() {
                        return Err(QueryError::IncompatiblePredicate {
                            detail: format!("group sort index {idx} out of bounds"),
                        });
                    }
                    format!("_g{idx}")
                }
                AggregateSortTarget::Aggregate(alias) => alias_to_sql_col
                    .get(alias)
                    .cloned()
                    .ok_or_else(|| QueryError::IncompatiblePredicate {
                        detail: format!("unknown aggregate sort alias `{alias}`"),
                    })?,
            };
            let dir = match s.direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            let nulls = match s.nulls {
                NullsOrder::First => "NULLS FIRST",
                NullsOrder::Last => "NULLS LAST",
            };
            order_terms.push(format!("{target_col} {dir} {nulls}"));
        }
        let _ = write!(sql, " ORDER BY {}", order_terms.join(", "));
    }

    if !group_by_exprs.is_empty() {
        let raw_lim = spec.limit.unwrap_or(skra_model::MAX_PAGE_SIZE);
        let lim = raw_lim.clamp(1, skra_model::MAX_PAGE_SIZE);
        let lim_p = st.bind(SqlValue::Integer(i64::from(lim)))?;
        let _ = write!(sql, " LIMIT {lim_p}");
    }

    Ok(CompiledAggregateQuery {
        sql,
        params: st.params,
        group_keys,
        aggregates,
    })
}

fn compile_group_by_expr(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    gb: &GroupByClause,
    preagg_exprs: &HashMap<ColumnId, String>,
    preagg_metas: &HashMap<ColumnId, CompiledRollupMeta>,
) -> Result<(String, CompiledGroupKey), QueryError> {
    let base_expr = sort_key_sql_expr(st, table_id, alias, gb.column, preagg_exprs)?;
    let (field_type, rollup_meta) =
        match gb.column {
            ColumnRef::System(SystemColumn::Id) => (None, None),
            ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => {
                (Some(FieldType::DateTime), None)
            }
            ColumnRef::User(cid) => {
                let col = st.active_column(table_id, cid)?;
                if col.field_type == FieldType::Rollup {
                    let meta = preagg_metas.get(&cid).cloned().ok_or_else(|| {
                        QueryError::InvalidRollup {
                            detail: format!("rollup {cid} missing preagg metadata"),
                        }
                    })?;
                    let eff_ft = match meta.agg {
                        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
                            meta.target_field_type
                        }
                        _ => None,
                    };
                    (eff_ft, Some(meta))
                } else {
                    (Some(col.field_type), None)
                }
            }
        };

    let week_start_sun = i64::from(st.ctx.week_start == Weekday::Sun);
    let expr = match (gb.date_bucket, field_type) {
        (None, _) => base_expr,
        (Some(bucket), Some(FieldType::Date)) => {
            compile_date_str_bucket(&base_expr, bucket, week_start_sun)
        }
        (Some(bucket), Some(FieldType::DateTime)) => compile_datetime_ms_bucket(
            &base_expr,
            bucket,
            st.ctx.utc_offset_minutes,
            week_start_sun,
        ),
        (Some(_), _) => {
            return Err(QueryError::IncompatiblePredicate {
                detail: "date_bucket is only valid on Date, DateTime, or system timestamp columns"
                    .to_owned(),
            });
        }
    };

    Ok((
        expr,
        CompiledGroupKey {
            column: gb.column,
            date_bucket: gb.date_bucket,
            rollup_meta,
        },
    ))
}

fn compile_date_str_bucket(expr: &str, bucket: DateBucket, week_start_sun: i64) -> String {
    match bucket {
        DateBucket::Day => expr.to_owned(),
        DateBucket::Month => format!("substr({expr}, 1, 7)"),
        DateBucket::Year => format!("substr({expr}, 1, 4)"),
        DateBucket::Quarter => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE substr({expr}, 1, 4) || '-Q' || ((CAST(substr({expr}, 6, 2) AS INTEGER) - 1) / 3 + 1) END"
        ),
        DateBucket::Week => format!("skra_week_bucket({expr}, 0, 0, {week_start_sun})"),
    }
}

fn compile_datetime_ms_bucket(
    expr: &str,
    bucket: DateBucket,
    utc_offset_minutes: i16,
    week_start_sun: i64,
) -> String {
    let offset_min = i64::from(utc_offset_minutes);
    let offset_sec = offset_min * 60;
    // Floor-divide ms -> s so negative pre-1970 sub-second timestamps (-1..-999ms) stay in 1969-12-31.
    let unix_expr = format!(
        "(({expr} / 1000) - (CASE WHEN {expr} < 0 AND {expr} % 1000 != 0 THEN 1 ELSE 0 END) + ({offset_sec}))"
    );
    match bucket {
        DateBucket::Day => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE strftime('%Y-%m-%d', {unix_expr}, 'unixepoch') END"
        ),
        DateBucket::Month => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE strftime('%Y-%m', {unix_expr}, 'unixepoch') END"
        ),
        DateBucket::Year => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE strftime('%Y', {unix_expr}, 'unixepoch') END"
        ),
        DateBucket::Quarter => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE strftime('%Y', {unix_expr}, 'unixepoch') || '-Q' || ((CAST(strftime('%m', {unix_expr}, 'unixepoch') AS INTEGER) - 1) / 3 + 1) END"
        ),
        DateBucket::Week => {
            format!("skra_week_bucket({expr}, 1, {offset_min}, {week_start_sun})")
        }
    }
}

fn compile_aggregate_clause(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    clause: &AggregateClause,
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<(String, CompiledAggregateMeta), QueryError> {
    match &clause.func {
        AggregateFunc::CountRows => Ok((
            "COUNT(*)".to_owned(),
            CompiledAggregateMeta {
                alias: clause.alias.clone(),
                func: clause.func.clone(),
                field_type: None,
                decimal_scale: 0,
            },
        )),
        AggregateFunc::CountNonEmpty(col_ref)
        | AggregateFunc::EmptyCount(col_ref)
        | AggregateFunc::FilledPercent(col_ref) => {
            let (non_empty_pred, ft, scale) =
                non_empty_sql_expr(st, table_id, alias, *col_ref, preagg_exprs)?;
            let sql = match clause.func {
                AggregateFunc::CountNonEmpty(_) | AggregateFunc::FilledPercent(_) => {
                    format!("COALESCE(SUM(CASE WHEN {non_empty_pred} THEN 1 ELSE 0 END), 0)")
                }
                AggregateFunc::EmptyCount(_) => {
                    format!(
                        "COUNT(*) - COALESCE(SUM(CASE WHEN {non_empty_pred} THEN 1 ELSE 0 END), 0)"
                    )
                }
                _ => "0".to_owned(),
            };
            Ok((
                sql,
                CompiledAggregateMeta {
                    alias: clause.alias.clone(),
                    func: clause.func.clone(),
                    field_type: ft,
                    decimal_scale: scale,
                },
            ))
        }
        AggregateFunc::Sum(col_ref) | AggregateFunc::Avg(col_ref) => {
            let (expr, ft, scale) = resolve_physical_col_ref(st, table_id, alias, *col_ref)?;
            let is_sum = matches!(clause.func, AggregateFunc::Sum(_));
            let sql = match ft {
                FieldType::Integer | FieldType::Decimal | FieldType::Duration => {
                    if is_sum {
                        format!("skra_dec_sum({expr})")
                    } else {
                        format!("skra_dec_avg({expr})")
                    }
                }
                FieldType::Float => {
                    if is_sum {
                        format!("SUM({expr})")
                    } else {
                        format!("AVG({expr})")
                    }
                }
                _ => {
                    return Err(QueryError::IncompatiblePredicate {
                        detail: format!("SUM/AVG not supported on field type {}", ft.as_tag()),
                    });
                }
            };
            Ok((
                sql,
                CompiledAggregateMeta {
                    alias: clause.alias.clone(),
                    func: clause.func.clone(),
                    field_type: Some(ft),
                    decimal_scale: scale,
                },
            ))
        }
        AggregateFunc::Min(col_ref) | AggregateFunc::Max(col_ref) => {
            let (expr, ft, scale) = resolve_physical_col_ref(st, table_id, alias, *col_ref)?;
            if ft == FieldType::Relation1ToN {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "MIN/MAX not supported on Relation1ToN columns".to_owned(),
                });
            }
            let fn_name = if matches!(clause.func, AggregateFunc::Min(_)) {
                "MIN"
            } else {
                "MAX"
            };
            Ok((
                format!("{fn_name}({expr})"),
                CompiledAggregateMeta {
                    alias: clause.alias.clone(),
                    func: clause.func.clone(),
                    field_type: Some(ft),
                    decimal_scale: scale,
                },
            ))
        }
    }
}

pub(super) fn non_empty_sql_expr(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    col_ref: ColumnRef,
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<(String, Option<FieldType>, u8), QueryError> {
    match col_ref {
        ColumnRef::System(sys) => {
            let col = system_col_sql(alias, sys);
            Ok((format!("{col} IS NOT NULL"), None, 0))
        }
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if col.field_type == FieldType::Formula {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "Formula columns are not yet queryable in M2".to_owned(),
                });
            }
            if col.field_type == FieldType::Rollup {
                let expr = preagg_exprs
                    .get(&cid)
                    .ok_or_else(|| QueryError::InvalidRollup {
                        detail: format!("rollup {cid} cannot be evaluated without preagg CTE"),
                    })?;
                let vr = validate_rollup_column(st, table_id, col)?;
                let pred = match vr.config.agg {
                    RollupAgg::Count | RollupAgg::CountNonEmpty => format!("({expr} > 0)"),
                    RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
                        match vr.target_col.map(|c| c.field_type) {
                            Some(FieldType::Text) => {
                                format!("({expr} IS NOT NULL AND {expr} != '')")
                            }
                            Some(FieldType::MultiSelect | FieldType::Attachment) => {
                                format!("({expr} IS NOT NULL AND {expr} != '[]' AND {expr} != '')")
                            }
                            _ => format!("{expr} IS NOT NULL"),
                        }
                    }
                    _ => format!("{expr} IS NOT NULL"),
                };
                return Ok((
                    pred,
                    vr.target_col.map(|c| c.field_type),
                    vr.target_col.map_or(0, |c| c.type_config.decimal_scale),
                ));
            }
            if col.field_type == FieldType::RelationManyToMany {
                let rel_id = col.type_config.relation_id.ok_or_else(|| {
                    QueryError::IncompatiblePredicate {
                        detail: "M:N column missing relation_id".to_owned(),
                    }
                })?;
                let rel = st.active_relation(rel_id)?;
                let jname = rel
                    .join_table_name
                    .as_deref()
                    .ok_or_else(|| QueryError::CorruptedResult("missing join table".to_owned()))?;
                let jq = validate_physical_ident(jname)?;
                let pred = format!(
                    "EXISTS (SELECT 1 FROM {jq} AS _mn WHERE _mn._source_id = {alias}._id AND _mn._deleted_at IS NULL)"
                );
                return Ok((pred, Some(col.field_type), 0));
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let expr = format!("{alias}.{cq}");
            let pred = match col.field_type {
                FieldType::Text => format!("({expr} IS NOT NULL AND {expr} != '')"),
                FieldType::MultiSelect | FieldType::Attachment => {
                    format!("({expr} IS NOT NULL AND {expr} != '[]' AND {expr} != '')")
                }
                _ => format!("{expr} IS NOT NULL"),
            };
            Ok((pred, Some(col.field_type), col.type_config.decimal_scale))
        }
    }
}

fn resolve_physical_col_ref(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    col_ref: ColumnRef,
) -> Result<(String, FieldType, u8), QueryError> {
    match col_ref {
        ColumnRef::System(SystemColumn::CreatedAt) => {
            Ok((format!("{alias}._created_at"), FieldType::DateTime, 0))
        }
        ColumnRef::System(SystemColumn::UpdatedAt) => {
            Ok((format!("{alias}._updated_at"), FieldType::DateTime, 0))
        }
        ColumnRef::System(SystemColumn::Id) => Err(QueryError::IncompatiblePredicate {
            detail: "cannot aggregate on _id".to_owned(),
        }),
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if !col.field_type.has_physical_column()
                || matches!(col.field_type, FieldType::Rollup | FieldType::Formula)
            {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "cannot run direct aggregate over column type {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            Ok((
                format!("{alias}.{cq}"),
                col.field_type,
                col.type_config.decimal_scale,
            ))
        }
    }
}
