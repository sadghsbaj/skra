//! Boolean `FilterExpr` and typed `Predicate` SQL compilation.

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use skra_model::{
    CmpOp, ColumnDef, ColumnId, ColumnRef, Decimal, FieldType, FilterExpr, FilterValue, Predicate,
    RollupAgg, SystemColumn, TableId,
};

use super::aggregate::non_empty_sql_expr;
use super::decimal::{
    compile_decimal_i64_cmp, compile_rollup_cmp, compile_rollup_in_values, compile_scalar_in_values,
};
use super::keyset::sort_key_sql_expr;
use super::relation::{compile_relation_has_all, compile_relation_in, compile_relation_matches};
use super::rollup::validate_rollup_column;
use super::{
    CompileState, MAX_FILTER_DEPTH, MAX_IN_LIST_LEN, MAX_RELATION_DEPTH, cmp_op_sql,
    effective_sql_field_type, resolve_date_range, validate_json_path, validate_physical_ident,
};
use crate::error::QueryError;
use crate::fts_query::{encode_fts_match, extract_plain_search_terms};
use crate::sqlite_ext::{SKRA_NOCASE_COLLATION, fold_diacritics_lower};

// --- Filter AST Compilation ---

#[allow(clippy::too_many_lines)]
pub(super) fn compile_filter_expr(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    expr: &FilterExpr,
    preagg_exprs: &HashMap<ColumnId, String>,
    depth: usize,
    rel_depth: usize,
) -> Result<String, QueryError> {
    if depth > MAX_FILTER_DEPTH {
        return Err(QueryError::LimitExceeded {
            limit: "filter_depth",
            max: MAX_FILTER_DEPTH,
        });
    }
    st.count_node()?;

    match expr {
        FilterExpr::And(items) => {
            if items.is_empty() {
                return Ok("1".to_owned());
            }
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let s = compile_filter_expr(
                    st,
                    table_id,
                    alias,
                    item,
                    preagg_exprs,
                    depth + 1,
                    rel_depth,
                )?;
                parts.push(format!("({s})"));
            }
            Ok(parts.join(" AND "))
        }
        FilterExpr::Or(items) => {
            if items.is_empty() {
                return Ok("0".to_owned());
            }
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let s = compile_filter_expr(
                    st,
                    table_id,
                    alias,
                    item,
                    preagg_exprs,
                    depth + 1,
                    rel_depth,
                )?;
                parts.push(format!("({s})"));
            }
            Ok(parts.join(" OR "))
        }
        FilterExpr::Not(inner) => {
            // 2-valued NOT: NULL inner evaluates to FALSE -> NOT(FALSE) = TRUE!
            let s = compile_filter_expr(
                st,
                table_id,
                alias,
                inner,
                preagg_exprs,
                depth + 1,
                rel_depth,
            )?;
            Ok(format!("NOT COALESCE(({s}), 0)"))
        }
        FilterExpr::Predicate(pred) => {
            compile_predicate(st, table_id, alias, pred, preagg_exprs, depth, rel_depth)
        }
    }
}

#[allow(clippy::too_many_lines)]
fn compile_predicate(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    pred: &Predicate,
    preagg_exprs: &HashMap<ColumnId, String>,
    depth: usize,
    rel_depth: usize,
) -> Result<String, QueryError> {
    match pred {
        Predicate::IsNull { column } => {
            let expr = sort_key_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
            Ok(format!("{expr} IS NULL"))
        }
        Predicate::IsNotNull { column } => {
            let expr = sort_key_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
            Ok(format!("{expr} IS NOT NULL"))
        }
        Predicate::IsEmpty { column } => {
            let (non_empty, _, _) = non_empty_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
            Ok(format!("NOT ({non_empty})"))
        }
        Predicate::IsNotEmpty { column } => {
            let (non_empty, _, _) = non_empty_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
            Ok(non_empty)
        }

        // --- Text predicates ---
        Predicate::TextEq {
            column,
            value,
            case_sensitive,
        } => {
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let p = st.bind(SqlValue::Text(value.clone()))?;
            if *case_sensitive {
                Ok(format!("{expr} = {p}"))
            } else {
                Ok(format!("{expr} COLLATE {SKRA_NOCASE_COLLATION} = {p}"))
            }
        }
        Predicate::TextContains {
            column,
            value,
            case_sensitive,
        } => {
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let p = st.bind(SqlValue::Text(value.clone()))?;
            let cs = i64::from(*case_sensitive);
            Ok(format!("skra_contains({expr}, {p}, {cs}) = 1"))
        }
        Predicate::TextStartsWith {
            column,
            value,
            case_sensitive,
        } => {
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let p = st.bind(SqlValue::Text(value.clone()))?;
            let cs = i64::from(*case_sensitive);
            Ok(format!("skra_starts_with({expr}, {p}, {cs}) = 1"))
        }
        Predicate::TextEndsWith {
            column,
            value,
            case_sensitive,
        } => {
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let p = st.bind(SqlValue::Text(value.clone()))?;
            let cs = i64::from(*case_sensitive);
            Ok(format!("skra_ends_with({expr}, {p}, {cs}) = 1"))
        }
        Predicate::TextIn {
            column,
            values,
            case_sensitive,
        } => {
            if values.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            if values.is_empty() {
                return Ok("0".to_owned());
            }
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let mut placeholders = Vec::with_capacity(values.len());
            for v in values {
                placeholders.push(st.bind(SqlValue::Text(v.clone()))?);
            }
            if *case_sensitive {
                Ok(format!("{expr} IN ({})", placeholders.join(", ")))
            } else {
                Ok(format!(
                    "{expr} COLLATE {SKRA_NOCASE_COLLATION} IN ({})",
                    placeholders.join(", ")
                ))
            }
        }

        // --- Ordered / Numeric / Temporal predicates ---
        Predicate::Compare { column, op, value } => {
            compile_ordered_cmp(st, table_id, alias, *column, *op, value, preagg_exprs)
        }
        Predicate::Between {
            column,
            low,
            high,
            inclusive_low,
            inclusive_high,
        } => {
            let low_op = if *inclusive_low {
                CmpOp::Gte
            } else {
                CmpOp::Gt
            };
            let high_op = if *inclusive_high {
                CmpOp::Lte
            } else {
                CmpOp::Lt
            };
            let lo_sql =
                compile_ordered_cmp(st, table_id, alias, *column, low_op, low, preagg_exprs)?;
            let hi_sql =
                compile_ordered_cmp(st, table_id, alias, *column, high_op, high, preagg_exprs)?;
            Ok(format!("({lo_sql}) AND ({hi_sql})"))
        }
        Predicate::InValues { column, values } => {
            compile_in_values(st, table_id, alias, *column, values, preagg_exprs)
        }
        Predicate::RelativeDate { column, range } => {
            let (start_date, end_date) = resolve_date_range(*range, st.ctx)?;
            match column {
                ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => {
                    let expr = sort_key_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
                    let start_ms = start_date.to_utc_day_start_ms(st.ctx.utc_offset_minutes);
                    let end_excl = end_date.to_utc_day_end_exclusive_ms(st.ctx.utc_offset_minutes);
                    let p1 = st.bind(SqlValue::Integer(start_ms))?;
                    let p2 = st.bind(SqlValue::Integer(end_excl))?;
                    Ok(format!("({expr} >= {p1} AND {expr} < {p2})"))
                }
                ColumnRef::User(cid) => {
                    let col = st.active_column(table_id, *cid)?;
                    let (expr, eff_ft) = if col.field_type == FieldType::Rollup {
                        let expr = preagg_exprs.get(cid).cloned().ok_or_else(|| {
                            QueryError::InvalidRollup {
                                detail: format!("rollup {cid} missing preagg CTE"),
                            }
                        })?;
                        let vr = validate_rollup_column(st, table_id, col)?;
                        let target_ft = match vr.config.agg {
                            RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
                                vr.target_field_type
                            }
                            _ => None,
                        };
                        let Some(ft) = target_ft
                            .filter(|ft| matches!(ft, FieldType::Date | FieldType::DateTime))
                        else {
                            return Err(QueryError::IncompatiblePredicate {
                                detail: "RelativeDate on Rollup requires Min/Max/LookupSingle over Date or DateTime"
                                    .to_owned(),
                            });
                        };
                        (expr, ft)
                    } else {
                        let (eff_ft, _) = effective_sql_field_type(col)?;
                        let cq = validate_physical_ident(&col.physical_name)?;
                        (format!("{alias}.{cq}"), eff_ft)
                    };
                    match eff_ft {
                        FieldType::Date => {
                            let p1 = st.bind(SqlValue::Text(start_date.to_string()))?;
                            let p2 = st.bind(SqlValue::Text(end_date.to_string()))?;
                            Ok(format!("({expr} >= {p1} AND {expr} <= {p2})"))
                        }
                        FieldType::DateTime => {
                            let start_ms =
                                start_date.to_utc_day_start_ms(st.ctx.utc_offset_minutes);
                            let end_excl =
                                end_date.to_utc_day_end_exclusive_ms(st.ctx.utc_offset_minutes);
                            let p1 = st.bind(SqlValue::Integer(start_ms))?;
                            let p2 = st.bind(SqlValue::Integer(end_excl))?;
                            Ok(format!("({expr} >= {p1} AND {expr} < {p2})"))
                        }
                        other => Err(QueryError::IncompatiblePredicate {
                            detail: format!(
                                "RelativeDate not supported on field type {}",
                                other.as_tag()
                            ),
                        }),
                    }
                }
                ColumnRef::System(SystemColumn::Id) => Err(QueryError::IncompatiblePredicate {
                    detail: "RelativeDate not supported on _id".to_owned(),
                }),
            }
        }

        // --- Boolean ---
        Predicate::BoolIs { column, value } => {
            let col = st.active_column(table_id, *column)?;
            let (eff_ft, _) = effective_sql_field_type(col)?;
            if eff_ft != FieldType::Boolean {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!("BoolIs requires Boolean column, got {}", eff_ft.as_tag()),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Integer(i64::from(*value)))?;
            Ok(format!("{alias}.{cq} = {p}"))
        }

        // --- Select / MultiSelect ---
        Predicate::SelectEq { column, option_id } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::SingleSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "SelectEq requires SingleSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Text(option_id.clone()))?;
            Ok(format!("{alias}.{cq} = {p}"))
        }
        Predicate::SelectIn { column, option_ids } => {
            if option_ids.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            if option_ids.is_empty() {
                return Ok("0".to_owned());
            }
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::SingleSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "SelectIn requires SingleSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let mut ph = Vec::with_capacity(option_ids.len());
            for id in option_ids {
                ph.push(st.bind(SqlValue::Text(id.clone()))?);
            }
            Ok(format!("{alias}.{cq} IN ({})", ph.join(", ")))
        }
        Predicate::MultiSelectHasAny { column, option_ids } => {
            if option_ids.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            if option_ids.is_empty() {
                return Ok("0".to_owned());
            }
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::MultiSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "MultiSelectHasAny requires MultiSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let mut ph = Vec::with_capacity(option_ids.len());
            for id in option_ids {
                ph.push(st.bind(SqlValue::Text(id.clone()))?);
            }
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND EXISTS (SELECT 1 FROM json_each({alias}.{cq}) WHERE value IN ({})))",
                ph.join(", ")
            ))
        }
        Predicate::MultiSelectHasAll { column, option_ids } => {
            if option_ids.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            let mut unique: Vec<String> = option_ids.clone();
            unique.sort();
            unique.dedup();
            if unique.is_empty() {
                return Ok("1".to_owned());
            }
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::MultiSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "MultiSelectHasAll requires MultiSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let mut ph = Vec::with_capacity(unique.len());
            for id in &unique {
                ph.push(st.bind(SqlValue::Text(id.clone()))?);
            }
            let need = st.bind(SqlValue::Integer(
                i64::try_from(unique.len()).unwrap_or(i64::MAX),
            ))?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND (SELECT COUNT(DISTINCT value) FROM json_each({alias}.{cq}) WHERE value IN ({})) = {need})",
                ph.join(", ")
            ))
        }
        Predicate::MultiSelectExact { column, option_ids } => {
            if option_ids.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::MultiSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "MultiSelectExact requires MultiSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let mut canonical = option_ids.clone();
            canonical.sort();
            canonical.dedup();
            let json = serde_json::to_string(&canonical)?;
            let p = st.bind(SqlValue::Text(json))?;
            Ok(format!("{alias}.{cq} = {p}"))
        }

        // --- Relations (1:N & M:N, Forward & Reverse) ---
        Predicate::RelationEq {
            relation_id,
            direction,
            target_id,
        } => compile_relation_in(st, table_id, alias, *relation_id, *direction, &[*target_id]),
        Predicate::RelationIn {
            relation_id,
            direction,
            target_ids,
        } => compile_relation_in(st, table_id, alias, *relation_id, *direction, target_ids),
        Predicate::RelationHasAll {
            relation_id,
            direction,
            target_ids,
        } => compile_relation_has_all(st, table_id, alias, *relation_id, *direction, target_ids),
        Predicate::RelationMatches {
            relation_id,
            direction,
            filter,
        } => {
            if rel_depth >= MAX_RELATION_DEPTH {
                return Err(QueryError::LimitExceeded {
                    limit: "relation_depth",
                    max: MAX_RELATION_DEPTH,
                });
            }
            compile_relation_matches(
                st,
                table_id,
                alias,
                *relation_id,
                *direction,
                filter,
                depth,
                rel_depth + 1,
            )
        }

        // --- Attachments ---
        Predicate::HasAttachments { column } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::Attachment {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "HasAttachments requires Attachment column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND json_array_length({alias}.{cq}) > 0)"
            ))
        }
        Predicate::AttachmentCount { column, op, count } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::Attachment {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "AttachmentCount requires Attachment column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Integer(i64::from(*count)))?;
            let op_s = cmp_op_sql(*op);
            Ok(format!(
                "COALESCE(json_array_length({alias}.{cq}), 0) {op_s} {p}"
            ))
        }
        Predicate::AttachmentContainsBlob { column, hash } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::Attachment {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "AttachmentContainsBlob requires Attachment column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Text(hash.to_hex()))?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND EXISTS (SELECT 1 FROM json_each({alias}.{cq}) WHERE value = {p}))"
            ))
        }

        // --- JSON ---
        Predicate::JsonPathExists { column, path } => {
            validate_json_path(path)?;
            let col = st.active_column(table_id, *column)?;
            let (eff_ft, _) = effective_sql_field_type(col)?;
            if eff_ft != FieldType::Json {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "JsonPathExists requires Json column, got {}",
                        eff_ft.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Text(path.clone()))?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {p}) IS NOT NULL)"
            ))
        }
        Predicate::JsonPathEq {
            column,
            path,
            value,
        } => {
            validate_json_path(path)?;
            let col = st.active_column(table_id, *column)?;
            let (eff_ft, _) = effective_sql_field_type(col)?;
            if eff_ft != FieldType::Json {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!("JsonPathEq requires Json column, got {}", eff_ft.as_tag()),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let pp = st.bind(SqlValue::Text(path.clone()))?;
            let (target_type, sql_val) = match value {
                serde_json::Value::Null => {
                    return Ok(format!(
                        "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {pp}) = 'null')"
                    ));
                }
                serde_json::Value::Bool(b) => (
                    if *b { "true" } else { "false" },
                    SqlValue::Integer(i64::from(*b)),
                ),
                serde_json::Value::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        ("integer", SqlValue::Integer(i))
                    } else if let Some(f) = n.as_f64().filter(|x| x.is_finite()) {
                        ("real", SqlValue::Real(f))
                    } else {
                        return Err(QueryError::IncompatiblePredicate {
                            detail: "JSON number out of finite i64/f64 range".to_owned(),
                        });
                    }
                }
                serde_json::Value::String(s) => ("text", SqlValue::Text(s.clone())),
                serde_json::Value::Array(_) => {
                    let canon = serde_json::to_string(value)?;
                    let vp = st.bind(SqlValue::Text(canon))?;
                    return Ok(format!(
                        "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {pp}) = 'array' AND json_extract({alias}.{cq}, {pp}) = json({vp}))"
                    ));
                }
                serde_json::Value::Object(_) => {
                    let canon = serde_json::to_string(value)?;
                    let vp = st.bind(SqlValue::Text(canon))?;
                    return Ok(format!(
                        "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {pp}) = 'object' AND json_extract({alias}.{cq}, {pp}) = json({vp}))"
                    ));
                }
            };
            let vp = st.bind(sql_val)?;
            let tp = st.bind(SqlValue::Text(target_type.to_owned()))?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {pp}) = {tp} AND json_extract({alias}.{cq}, {pp}) = {vp})"
            ))
        }

        // --- Quarantine & Soft Warnings (`_skra_cell_issues`) ---
        Predicate::HasIssue {
            column,
            severity,
            issue_kind,
        } => {
            let tid_p = st.bind(SqlValue::Blob(table_id.as_bytes().to_vec()))?;
            let mut conds = vec![
                format!("_ci.table_id = {tid_p}"),
                format!("_ci.record_id = {alias}._id"),
            ];
            if let Some(cid) = column {
                let _ = st.active_column(table_id, *cid)?;
                let cp = st.bind(SqlValue::Blob(cid.as_bytes().to_vec()))?;
                conds.push(format!("_ci.column_id = {cp}"));
            }
            if let Some(sev) = severity {
                let sp = st.bind(SqlValue::Text(sev.as_tag().to_owned()))?;
                conds.push(format!("_ci.severity = {sp}"));
            }
            if let Some(ik) = issue_kind {
                let kp = st.bind(SqlValue::Text(ik.as_tag().to_owned()))?;
                conds.push(format!("_ci.issue_kind = {kp}"));
            }
            Ok(format!(
                "EXISTS (SELECT 1 FROM _skra_cell_issues AS _ci WHERE {})",
                conds.join(" AND ")
            ))
        }

        // --- Full-Text Search (FTS5) ---
        Predicate::FullTextMatch { query, columns } => {
            let Some(match_expr) = encode_fts_match(query, Some(table_id)) else {
                return Ok("1".to_owned());
            };
            let mp = st.bind(SqlValue::Text(match_expr))?;
            let tid_p = st.bind(SqlValue::Blob(table_id.as_bytes().to_vec()))?;
            let fts_sub = format!(
                "{alias}._id IN (SELECT _fm.record_id FROM _skra_fts JOIN _skra_fts_map AS _fm ON _fm.fts_rowid = _skra_fts.rowid WHERE _fm.table_id = {tid_p} AND _skra_fts MATCH {mp})"
            );

            // When column-scoped, use FTS5 as fast O(log N) prefilter + verify each term in `columns`.
            if let Some(col_ids) = columns
                && !col_ids.is_empty()
            {
                let terms = extract_plain_search_terms(query);
                let mut scoped_cols: Vec<&ColumnDef> = Vec::with_capacity(col_ids.len());
                for cid in col_ids {
                    let col = st.active_column(table_id, *cid)?;
                    let (eff_ft, _) = effective_sql_field_type(col)?;
                    if matches!(
                        eff_ft,
                        FieldType::Float
                            | FieldType::Boolean
                            | FieldType::DateTime
                            | FieldType::Duration
                            | FieldType::Relation1ToN
                            | FieldType::RelationManyToMany
                            | FieldType::Attachment
                            | FieldType::Rollup
                            | FieldType::Formula
                    ) {
                        return Err(QueryError::IncompatiblePredicate {
                            detail: format!(
                                "column-scoped FullTextMatch not supported on {}",
                                eff_ft.as_tag()
                            ),
                        });
                    }
                    scoped_cols.push(col);
                }
                let mut term_checks = vec![fts_sub];
                for term in terms {
                    let folded_term = fold_diacritics_lower(&term);
                    let mut per_col: Vec<String> = Vec::new();
                    for col in &scoped_cols {
                        let cq = validate_physical_ident(&col.physical_name)?;
                        let (eff_ft, eff_scale) = effective_sql_field_type(col)?;
                        match eff_ft {
                            FieldType::SingleSelect => {
                                let matching_ids: Vec<&str> = col
                                    .type_config
                                    .select_options
                                    .iter()
                                    .filter(|o| {
                                        fold_diacritics_lower(&o.label).contains(&folded_term)
                                    })
                                    .map(|o| o.id.as_str())
                                    .collect();
                                if !matching_ids.is_empty() {
                                    let mut ph = Vec::with_capacity(matching_ids.len());
                                    for id in matching_ids {
                                        ph.push(st.bind(SqlValue::Text(id.to_owned()))?);
                                    }
                                    per_col.push(format!("{alias}.{cq} IN ({})", ph.join(", ")));
                                }
                            }
                            FieldType::MultiSelect => {
                                let matching_ids: Vec<&str> = col
                                    .type_config
                                    .select_options
                                    .iter()
                                    .filter(|o| {
                                        fold_diacritics_lower(&o.label).contains(&folded_term)
                                    })
                                    .map(|o| o.id.as_str())
                                    .collect();
                                if !matching_ids.is_empty() {
                                    let mut ph = Vec::with_capacity(matching_ids.len());
                                    for id in matching_ids {
                                        ph.push(st.bind(SqlValue::Text(id.to_owned()))?);
                                    }
                                    per_col.push(format!(
                                        "({alias}.{cq} IS NOT NULL AND EXISTS (SELECT 1 FROM json_each({alias}.{cq}) WHERE value IN ({})))",
                                        ph.join(", ")
                                    ));
                                }
                            }
                            FieldType::Decimal => {
                                let tp = st.bind(SqlValue::Text(folded_term.clone()))?;
                                let sc = i64::from(eff_scale);
                                per_col.push(format!(
                                    "skra_contains_folded(skra_dec_fmt({alias}.{cq}, {sc}), {tp}) = 1"
                                ));
                            }
                            _ => {
                                let tp = st.bind(SqlValue::Text(folded_term.clone()))?;
                                per_col.push(format!(
                                    "skra_contains_folded(CAST({alias}.{cq} AS TEXT), {tp}) = 1"
                                ));
                            }
                        }
                    }
                    if per_col.is_empty() {
                        return Ok("0".to_owned());
                    }
                    term_checks.push(format!("({})", per_col.join(" OR ")));
                }
                return Ok(term_checks.join(" AND "));
            }

            Ok(fts_sub)
        }
    }
}

fn compile_in_values(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    column: ColumnRef,
    values: &[FilterValue],
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<String, QueryError> {
    if values.len() > MAX_IN_LIST_LEN {
        return Err(QueryError::LimitExceeded {
            limit: "in_list_len",
            max: MAX_IN_LIST_LEN,
        });
    }
    if values.is_empty() {
        return Ok("0".to_owned());
    }

    match column {
        ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => {
            let expr = sort_key_sql_expr(st, table_id, alias, column, preagg_exprs)?;
            let mut ph = Vec::with_capacity(values.len());
            for v in values {
                let (FilterValue::DateTime(ms) | FilterValue::Integer(ms)) = v else {
                    return Err(QueryError::IncompatiblePredicate {
                        detail: "system timestamp comparison requires DateTime or Integer"
                            .to_owned(),
                    });
                };
                ph.push(st.bind(SqlValue::Integer(*ms))?);
            }
            Ok(format!("{expr} IN ({})", ph.join(", ")))
        }
        ColumnRef::System(SystemColumn::Id) => Err(QueryError::IncompatiblePredicate {
            detail: "ordered Compare not supported on _id".to_owned(),
        }),
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if col.field_type == FieldType::Rollup {
                let expr =
                    preagg_exprs
                        .get(&cid)
                        .cloned()
                        .ok_or_else(|| QueryError::InvalidRollup {
                            detail: format!("rollup {cid} missing preagg CTE"),
                        })?;
                let vr = validate_rollup_column(st, table_id, col)?;
                return compile_rollup_in_values(st, &expr, &vr, values);
            }

            let (eff_ft, eff_scale) = effective_sql_field_type(col)?;
            let cq = validate_physical_ident(&col.physical_name)?;
            let expr = format!("{alias}.{cq}");
            compile_scalar_in_values(st, &expr, eff_ft, eff_scale, values)
        }
    }
}

fn text_col_expr(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    column: ColumnId,
) -> Result<String, QueryError> {
    let col = st.active_column(table_id, column)?;
    let (eff_ft, _) = effective_sql_field_type(col)?;
    if eff_ft != FieldType::Text {
        return Err(QueryError::IncompatiblePredicate {
            detail: format!(
                "text predicate requires Text column, got {}",
                eff_ft.as_tag()
            ),
        });
    }
    let cq = validate_physical_ident(&col.physical_name)?;
    Ok(format!("{alias}.{cq}"))
}

#[allow(clippy::too_many_lines)]
fn compile_ordered_cmp(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    column: ColumnRef,
    op: CmpOp,
    value: &FilterValue,
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<String, QueryError> {
    match column {
        ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => {
            let expr = sort_key_sql_expr(st, table_id, alias, column, preagg_exprs)?;
            let (FilterValue::DateTime(ms) | FilterValue::Integer(ms)) = value else {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "system timestamp comparison requires DateTime or Integer".to_owned(),
                });
            };
            let p = st.bind(SqlValue::Integer(*ms))?;
            Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
        }
        ColumnRef::System(SystemColumn::Id) => Err(QueryError::IncompatiblePredicate {
            detail: "ordered Compare not supported on _id".to_owned(),
        }),
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if col.field_type == FieldType::Rollup {
                let expr =
                    preagg_exprs
                        .get(&cid)
                        .cloned()
                        .ok_or_else(|| QueryError::InvalidRollup {
                            detail: format!("rollup {cid} missing preagg CTE"),
                        })?;
                let vr = validate_rollup_column(st, table_id, col)?;
                return compile_rollup_cmp(st, &expr, &vr, op, value);
            }

            let (eff_ft, eff_scale) = effective_sql_field_type(col)?;
            let cq = validate_physical_ident(&col.physical_name)?;
            let expr = format!("{alias}.{cq}");
            match (eff_ft, value) {
                (FieldType::Integer, FilterValue::Integer(n))
                | (FieldType::DateTime, FilterValue::DateTime(n) | FilterValue::Integer(n))
                | (FieldType::Duration, FilterValue::Duration(n) | FilterValue::Integer(n)) => {
                    let p = st.bind(SqlValue::Integer(*n))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Float, FilterValue::Float(f)) if f.is_finite() => {
                    let p = st.bind(SqlValue::Real(*f))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Float, FilterValue::Integer(n)) => {
                    // Bind as exact SQLite INTEGER so comparisons above 2^53 stay exact.
                    let p = st.bind(SqlValue::Integer(*n))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Decimal, FilterValue::Decimal(d)) => {
                    compile_decimal_i64_cmp(st, &expr, eff_scale, op, *d)
                }
                (FieldType::Decimal, FilterValue::Integer(n)) => {
                    let d = Decimal::new(i128::from(*n), 0)?;
                    compile_decimal_i64_cmp(st, &expr, eff_scale, op, d)
                }
                (FieldType::Date, FilterValue::Date(d)) => {
                    let p = st.bind(SqlValue::Text(d.to_string()))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Text, FilterValue::Text(s)) => {
                    let p = st.bind(SqlValue::Text(s.clone()))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                _ => Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "value {value:?} incompatible with column type {}",
                        eff_ft.as_tag()
                    ),
                }),
            }
        }
    }
}
