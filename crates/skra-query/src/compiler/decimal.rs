//! Exact cross-scale `Decimal` comparison thresholds and Rollup comparison compilation.

use rusqlite::types::Value as SqlValue;
use skra_model::{CmpOp, Decimal, FieldType, FilterValue, MAX_DECIMAL_SCALE, RollupAgg};

use super::CompileState;
use super::cmp_op_sql;
use super::rollup::ValidatedRollup;
use crate::error::QueryError;
use crate::sqlite_ext::encode_order_preserving_i128;

pub(super) fn compile_rollup_cmp(
    st: &mut CompileState<'_>,
    expr: &str,
    vr: &ValidatedRollup<'_>,
    op: CmpOp,
    value: &FilterValue,
) -> Result<String, QueryError> {
    match vr.config.agg {
        RollupAgg::Count | RollupAgg::CountNonEmpty => {
            let FilterValue::Integer(n) = value else {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "Count rollup comparison requires Integer".to_owned(),
                });
            };
            let p = st.bind(SqlValue::Integer(*n))?;
            Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
        }
        RollupAgg::Sum | RollupAgg::Avg => {
            let tc = vr.target_col.ok_or_else(|| QueryError::InvalidRollup {
                detail: "missing target col".to_owned(),
            })?;
            match (tc.field_type, value) {
                (FieldType::Float, FilterValue::Float(f)) if f.is_finite() => {
                    let p = st.bind(SqlValue::Real(*f))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (
                    FieldType::Integer | FieldType::Duration,
                    FilterValue::Integer(n) | FilterValue::Duration(n),
                ) => {
                    let p =
                        st.bind(SqlValue::Blob(encode_order_preserving_i128(i128::from(*n))))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Decimal, FilterValue::Decimal(d)) => {
                    compile_decimal_i128_blob_cmp(st, expr, tc.type_config.decimal_scale, op, *d)
                }
                (FieldType::Decimal, FilterValue::Integer(n)) => {
                    let d = Decimal::new(i128::from(*n), 0)?;
                    compile_decimal_i128_blob_cmp(st, expr, tc.type_config.decimal_scale, op, d)
                }
                _ => Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "value {value:?} incompatible with rollup target {}",
                        tc.field_type.as_tag()
                    ),
                }),
            }
        }
        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
            let tc = vr.target_col.ok_or_else(|| QueryError::InvalidRollup {
                detail: "missing target col".to_owned(),
            })?;
            match (tc.field_type, value) {
                (FieldType::Integer, FilterValue::Integer(n))
                | (FieldType::DateTime, FilterValue::DateTime(n) | FilterValue::Integer(n))
                | (FieldType::Duration, FilterValue::Duration(n) | FilterValue::Integer(n)) => {
                    let p = st.bind(SqlValue::Integer(*n))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Decimal, FilterValue::Decimal(d)) => {
                    compile_decimal_i64_cmp(st, expr, tc.type_config.decimal_scale, op, *d)
                }
                (FieldType::Float, FilterValue::Float(f)) if f.is_finite() => {
                    let p = st.bind(SqlValue::Real(*f))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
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
                        "value {value:?} incompatible with rollup {}",
                        tc.field_type.as_tag()
                    ),
                }),
            }
        }
        RollupAgg::LookupList => Err(QueryError::IncompatiblePredicate {
            detail: "ordered Compare not supported on LookupList rollup".to_owned(),
        }),
    }
}

/// Exact mathematical boundary conversion for `x * 10^(-col_scale) <op> target` where `x: i64`.
pub(super) fn compile_decimal_i64_cmp(
    st: &mut CompileState<'_>,
    expr: &str,
    col_scale: u8,
    op: CmpOp,
    target: Decimal,
) -> Result<String, QueryError> {
    let (eff_op, bound_i128) = match exact_decimal_threshold(col_scale, op, target) {
        DecimalThreshold::AlwaysFalse => return Ok("0".to_owned()),
        DecimalThreshold::AlwaysTrueIfNotNull => return Ok(format!("{expr} IS NOT NULL")),
        DecimalThreshold::Compare(o, b) => (o, b),
    };

    if bound_i128 > i128::from(i64::MAX) {
        return Ok(match eff_op {
            CmpOp::Lt | CmpOp::Lte | CmpOp::Ne => format!("{expr} IS NOT NULL"),
            CmpOp::Eq | CmpOp::Gt | CmpOp::Gte => "0".to_owned(),
        });
    }
    if bound_i128 < i128::from(i64::MIN) {
        return Ok(match eff_op {
            CmpOp::Gt | CmpOp::Gte | CmpOp::Ne => format!("{expr} IS NOT NULL"),
            CmpOp::Eq | CmpOp::Lt | CmpOp::Lte => "0".to_owned(),
        });
    }
    let bound_i64 = i64::try_from(bound_i128).unwrap_or(i64::MAX);
    let p = st.bind(SqlValue::Integer(bound_i64))?;
    Ok(format!("{expr} {} {p}", cmp_op_sql(eff_op)))
}

/// Exact mathematical boundary conversion for 16-byte order-preserving `i128` `BLOB` rollups.
fn compile_decimal_i128_blob_cmp(
    st: &mut CompileState<'_>,
    expr: &str,
    col_scale: u8,
    op: CmpOp,
    target: Decimal,
) -> Result<String, QueryError> {
    match exact_decimal_threshold(col_scale, op, target) {
        DecimalThreshold::AlwaysFalse => Ok("0".to_owned()),
        DecimalThreshold::AlwaysTrueIfNotNull => Ok(format!("{expr} IS NOT NULL")),
        DecimalThreshold::Compare(eff_op, bound) => {
            let p = st.bind(SqlValue::Blob(encode_order_preserving_i128(bound)))?;
            Ok(format!("{expr} {} {p}", cmp_op_sql(eff_op)))
        }
    }
}

pub(super) enum DecimalThreshold {
    AlwaysFalse,
    AlwaysTrueIfNotNull,
    Compare(CmpOp, i128),
}

pub(super) fn exact_decimal_threshold(
    col_scale: u8,
    op: CmpOp,
    target: Decimal,
) -> DecimalThreshold {
    let cs = col_scale.min(MAX_DECIMAL_SCALE);
    let ts = target.scale().min(MAX_DECIMAL_SCALE);
    if ts <= cs {
        let factor = 10_i128.pow(u32::from(cs - ts));
        match target.mantissa().checked_mul(factor) {
            Some(exact) => DecimalThreshold::Compare(op, exact),
            None => {
                if target.mantissa() > 0 {
                    match op {
                        CmpOp::Lt | CmpOp::Lte | CmpOp::Ne => DecimalThreshold::AlwaysTrueIfNotNull,
                        CmpOp::Eq | CmpOp::Gt | CmpOp::Gte => DecimalThreshold::AlwaysFalse,
                    }
                } else {
                    match op {
                        CmpOp::Gt | CmpOp::Gte | CmpOp::Ne => DecimalThreshold::AlwaysTrueIfNotNull,
                        CmpOp::Eq | CmpOp::Lt | CmpOp::Lte => DecimalThreshold::AlwaysFalse,
                    }
                }
            }
        }
    } else {
        let factor = 10_i128.pow(u32::from(ts - cs));
        let q = target.mantissa().div_euclid(factor);
        let r = target.mantissa().rem_euclid(factor);
        if r == 0 {
            DecimalThreshold::Compare(op, q)
        } else {
            // Strictly between `q` and `q + 1`:
            match op {
                CmpOp::Eq => DecimalThreshold::AlwaysFalse,
                CmpOp::Ne => DecimalThreshold::AlwaysTrueIfNotNull,
                CmpOp::Lt | CmpOp::Lte => DecimalThreshold::Compare(CmpOp::Lte, q),
                CmpOp::Gt | CmpOp::Gte => match q.checked_add(1) {
                    Some(next) => DecimalThreshold::Compare(CmpOp::Gte, next),
                    None => DecimalThreshold::AlwaysFalse,
                },
            }
        }
    }
}
