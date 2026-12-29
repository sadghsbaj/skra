//! Sort-key validation, Horner keyset pagination predicates, and cursor cell encoding.

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use skra_model::{
    CellValue, ColumnId, ColumnRef, FieldType, NullsOrder, RollupAgg, SortClause, SortDirection,
    SystemColumn, TableId,
};
use skra_storage::codec::encode_cell_value;

use super::rollup::{ValidatedRollup, validate_rollup_column};
use super::{CompileState, effective_sql_field_type, validate_physical_ident};
use crate::error::QueryError;
use crate::sqlite_ext::{SKRA_NOCASE_COLLATION, encode_order_preserving_i128};

// --- Sort & Keyset Pagination Compilation ---

pub(super) fn validate_sort_column(
    st: &CompileState<'_>,
    table_id: TableId,
    clause: &SortClause,
) -> Result<(), QueryError> {
    match clause.column {
        ColumnRef::System(_) => {
            if clause.case_insensitive {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "case_insensitive sort only supported on Text columns".to_owned(),
                });
            }
            Ok(())
        }
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if !col.field_type.has_physical_column() {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!("cannot sort on column type {}", col.field_type.as_tag()),
                });
            }
            if col.field_type == FieldType::Rollup {
                if clause.case_insensitive {
                    return Err(QueryError::IncompatiblePredicate {
                        detail: "case_insensitive sort only supported on Text columns".to_owned(),
                    });
                }
                let vr = validate_rollup_column(st, table_id, col)?;
                if matches!(vr.config.agg, RollupAgg::LookupList) {
                    return Err(QueryError::IncompatiblePredicate {
                        detail: "cannot sort on LookupList rollup".to_owned(),
                    });
                }
                return Ok(());
            }
            let (eff_ft, _) = effective_sql_field_type(col)?;
            if clause.case_insensitive && eff_ft != FieldType::Text {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "case_insensitive sort only supported on Text columns".to_owned(),
                });
            }
            Ok(())
        }
    }
}

pub(super) fn sort_key_sql_expr(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    col_ref: ColumnRef,
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<String, QueryError> {
    match col_ref {
        ColumnRef::System(sys) => Ok(system_col_sql(alias, sys)),
        ColumnRef::User(cid) => {
            if let Some(rollup_expr) = preagg_exprs.get(&cid) {
                return Ok(rollup_expr.clone());
            }
            let col = st.active_column(table_id, cid)?;
            if col.field_type == FieldType::Rollup {
                return Err(QueryError::InvalidRollup {
                    detail: format!("rollup {cid} cannot be evaluated in this context"),
                });
            }
            if !col.field_type.has_physical_column() {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "column type {} cannot be referenced directly as a scalar column",
                        col.field_type.as_tag()
                    ),
                });
            }
            if col.field_type == FieldType::Formula {
                let _ = effective_sql_field_type(col)?;
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            Ok(format!("{alias}.{cq}"))
        }
    }
}

pub(super) fn system_col_sql(alias: &str, sys: SystemColumn) -> String {
    match sys {
        SystemColumn::Id => format!("{alias}._id"),
        SystemColumn::CreatedAt => format!("{alias}._created_at"),
        SystemColumn::UpdatedAt => format!("{alias}._updated_at"),
    }
}

/// Compiles exact keyset cursor predicate in Horner form (with B-Tree tuple fast-path when safe).
#[allow(clippy::too_many_lines)]
pub(super) fn compile_keyset_predicate(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    exec_sort: &[SortClause],
    cursor_vals: &[CellValue],
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<String, QueryError> {
    if exec_sort.is_empty() || exec_sort.len() != cursor_vals.len() {
        return Err(QueryError::InvalidCursor {
            reason: "sort_key_count_mismatch",
        });
    }

    // Encode every cursor value to its exact SQLite representation.
    let mut exprs: Vec<String> = Vec::with_capacity(exec_sort.len());
    let mut encoded_vals: Vec<SqlValue> = Vec::with_capacity(exec_sort.len());
    for (clause, val) in exec_sort.iter().zip(cursor_vals.iter()) {
        exprs.push(sort_key_sql_expr(
            st,
            table_id,
            alias,
            clause.column,
            preagg_exprs,
        )?);
        encoded_vals.push(encode_cursor_cell(st, table_id, clause.column, val)?);
    }

    // B-Tree index seek fast-path: safe iff all cursor values are non-null, directions are
    // uniform, no custom collations are needed, and no nullable key uses `NULLS LAST`
    // (because SQL row-value comparisons evaluate to UNKNOWN on NULL and would drop
    // trailing NULL rows that sort AFTER non-null keys under `NULLS LAST`).
    let all_non_null = encoded_vals.iter().all(|v| !matches!(v, SqlValue::Null));
    let first_dir = exec_sort[0].direction;
    let uniform_dir = exec_sort.iter().all(|s| s.direction == first_dir);
    let no_custom_coll = exec_sort.iter().all(|s| !s.case_insensitive);
    let tuple_null_safe = exec_sort
        .iter()
        .all(|s| s.column == ColumnRef::System(SystemColumn::Id) || s.nulls == NullsOrder::First);

    if all_non_null && uniform_dir && no_custom_coll && tuple_null_safe {
        let op = match first_dir {
            SortDirection::Asc => ">",
            SortDirection::Desc => "<",
        };
        if exec_sort.len() == 1 {
            let p = st.bind(encoded_vals.remove(0))?;
            return Ok(format!("{} {op} {p}", exprs[0]));
        }
        let mut ph = Vec::with_capacity(encoded_vals.len());
        for v in encoded_vals {
            ph.push(st.bind(v)?);
        }
        return Ok(format!("({}) {op} ({})", exprs.join(", "), ph.join(", ")));
    }

    // General nested Horner form handling arbitrary mixed directions, NULLS FIRST/LAST,
    // NULL cursor values, and COLLATE SKRA_NOCASE.
    let mut acc: Option<String> = None;
    for i in (0..exec_sort.len()).rev() {
        let clause = &exec_sort[i];
        let expr = &exprs[i];
        let val = &encoded_vals[i];
        let coll = if clause.case_insensitive {
            format!(" COLLATE {SKRA_NOCASE_COLLATION}")
        } else {
            String::new()
        };
        let strict_op = match clause.direction {
            SortDirection::Asc => ">",
            SortDirection::Desc => "<",
        };

        let (eq_cond, gt_cond): (Option<String>, Option<String>) = if matches!(val, SqlValue::Null)
        {
            let eq = acc.as_ref().map(|_| format!("{expr} IS NULL"));
            let gt = match clause.nulls {
                NullsOrder::First => Some(format!("{expr} IS NOT NULL")),
                NullsOrder::Last => None, // Nothing sorts strictly after NULL under NULLS LAST.
            };
            (eq, gt)
        } else {
            let p = st.bind(val.clone())?;
            let eq = acc.as_ref().map(|_| format!("{expr}{coll} = {p}"));
            let gt = match clause.nulls {
                NullsOrder::First => format!("{expr}{coll} {strict_op} {p}"),
                NullsOrder::Last => {
                    format!("({expr}{coll} {strict_op} {p} OR {expr} IS NULL)")
                }
            };
            (eq, Some(gt))
        };

        acc = match (gt_cond, eq_cond, acc) {
            (Some(gt), _, None) => Some(gt),
            (None, _, None) => Some("0".to_owned()),
            (None, Some(eq), Some(rest)) => Some(format!("({eq} AND ({rest}))")),
            (Some(gt), Some(eq), Some(rest)) => Some(format!("(({gt}) OR ({eq} AND ({rest})))")),
            (gt, None, Some(_)) => gt,
        };
    }

    Ok(acc.unwrap_or_else(|| "1".to_owned()))
}

fn encode_cursor_cell(
    st: &CompileState<'_>,
    table_id: TableId,
    col_ref: ColumnRef,
    val: &CellValue,
) -> Result<SqlValue, QueryError> {
    if col_ref == ColumnRef::System(SystemColumn::Id) {
        return match val {
            CellValue::Relation(rid) => Ok(SqlValue::Blob(rid.as_bytes().to_vec())),
            _ => Err(QueryError::InvalidCursor {
                reason: "invalid_id_cursor_value",
            }),
        };
    }
    if val.is_null() {
        return Ok(SqlValue::Null);
    }
    match col_ref {
        ColumnRef::System(SystemColumn::Id) => Err(QueryError::InvalidCursor {
            reason: "invalid_id_cursor_value",
        }),
        ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => match val {
            CellValue::DateTime(ms) | CellValue::Integer(ms) => Ok(SqlValue::Integer(*ms)),
            _ => Err(QueryError::InvalidCursor {
                reason: "invalid_timestamp_cursor_value",
            }),
        },
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if col.field_type == FieldType::Rollup {
                let vr = validate_rollup_column(st, table_id, col)?;
                return encode_rollup_cursor_cell(&vr, val);
            }
            encode_cell_value(val, col.field_type, &col.type_config).map_err(|_| {
                QueryError::InvalidCursor {
                    reason: "cursor_value_type_mismatch",
                }
            })
        }
    }
}

fn encode_rollup_cursor_cell(
    vr: &ValidatedRollup<'_>,
    val: &CellValue,
) -> Result<SqlValue, QueryError> {
    match vr.config.agg {
        RollupAgg::Count | RollupAgg::CountNonEmpty => match val {
            CellValue::Integer(n) => Ok(SqlValue::Integer(*n)),
            _ => Err(QueryError::InvalidCursor {
                reason: "invalid_rollup_count_cursor",
            }),
        },
        RollupAgg::Sum | RollupAgg::Avg => {
            let target_ft = vr.target_field_type.ok_or(QueryError::InvalidCursor {
                reason: "missing_rollup_target",
            })?;
            match (target_ft, val) {
                (FieldType::Float, CellValue::Float(f)) if f.is_finite() => Ok(SqlValue::Real(*f)),
                (
                    FieldType::Integer | FieldType::Duration,
                    CellValue::Integer(n) | CellValue::Duration(n),
                ) => Ok(SqlValue::Blob(encode_order_preserving_i128(i128::from(*n)))),
                (FieldType::Integer | FieldType::Duration, CellValue::Decimal(d))
                    if d.scale() == 0 =>
                {
                    Ok(SqlValue::Blob(encode_order_preserving_i128(d.mantissa())))
                }
                (FieldType::Decimal, CellValue::Decimal(d)) => {
                    let rescaled = d.rescale_exact(vr.target_decimal_scale).map_err(|_| {
                        QueryError::InvalidCursor {
                            reason: "invalid_rollup_decimal_cursor",
                        }
                    })?;
                    Ok(SqlValue::Blob(encode_order_preserving_i128(
                        rescaled.mantissa(),
                    )))
                }
                _ => Err(QueryError::InvalidCursor {
                    reason: "invalid_rollup_sum_cursor",
                }),
            }
        }
        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
            let tc = vr.target_col.ok_or(QueryError::InvalidCursor {
                reason: "missing_rollup_target",
            })?;
            let target_ft = vr.target_field_type.ok_or(QueryError::InvalidCursor {
                reason: "missing_rollup_target",
            })?;
            let mut cfg = tc.type_config.clone();
            cfg.decimal_scale = vr.target_decimal_scale;
            encode_cell_value(val, target_ft, &cfg).map_err(|_| QueryError::InvalidCursor {
                reason: "invalid_rollup_scalar_cursor",
            })
        }
        RollupAgg::LookupList => Err(QueryError::InvalidCursor {
            reason: "unsupported_list_cursor",
        }),
    }
}
