//! Result-row decoding, cell-issue loading, and error-mapping helpers for [`crate::executor`].

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, ErrorCode};
use skra_model::{
    AggregateFunc, AggregateValue, BlobHash, CatalogSnapshot, CellIssue, CellValue, ColumnId,
    ColumnRef, Decimal, FieldType, FilterExpr, IssueId, IssueKind, IssueSeverity, Predicate,
    RecordId, RollupAgg, SystemColumn, TableId, TypeConfig,
};
use skra_storage::StorageError;
use skra_storage::codec::decode_sql_value;

use crate::compiler::{CompiledAggregateMeta, CompiledGroupKey, CompiledRollupMeta, SortKeyKind};
use crate::error::QueryError;
use crate::executor::QueryOptions;
use crate::sqlite_ext::{decode_order_preserving_i128, div_round_half_to_even};

pub(crate) fn filter_uses_fts(expr: &FilterExpr) -> bool {
    match expr {
        FilterExpr::And(items) | FilterExpr::Or(items) => items.iter().any(filter_uses_fts),
        FilterExpr::Not(inner) => filter_uses_fts(inner),
        FilterExpr::Predicate(Predicate::FullTextMatch { .. }) => true,
        FilterExpr::Predicate(Predicate::RelationMatches { filter, .. }) => filter_uses_fts(filter),
        FilterExpr::Predicate(_) => false,
    }
}

pub(crate) fn map_interrupt_error(err: QueryError, opts: &QueryOptions) -> QueryError {
    let is_interrupted = matches!(
        &err,
        QueryError::Sqlite(rusqlite::Error::SqliteFailure(inner, _))
            | QueryError::Storage(StorageError::Sqlite(rusqlite::Error::SqliteFailure(
                inner,
                _
            )))
            if inner.code == ErrorCode::OperationInterrupted
    );
    if is_interrupted {
        if let Some(ref token) = opts.cancel_token
            && token.is_cancelled()
        {
            return QueryError::Cancelled;
        }
        return QueryError::Timeout {
            timeout_ms: opts.timeout_ms,
        };
    }
    err
}

pub(crate) fn compute_filled_percent(
    non_empty: i64,
    total: i64,
) -> Result<AggregateValue, QueryError> {
    if total <= 0 {
        return Ok(AggregateValue::Decimal(Decimal::new(0, 2)?));
    }
    // Scale percentage to 2 decimal places (`0.00..=100.00`): non_empty * 10_000 / total (half-to-even).
    let numerator = i128::from(non_empty.max(0)).saturating_mul(10_000);
    let rounded = div_round_half_to_even(numerator, i128::from(total));
    Ok(AggregateValue::Decimal(Decimal::new(rounded, 2)?))
}

pub(crate) fn decode_rollup_sql_value(
    sql_val: SqlValue,
    meta: &CompiledRollupMeta,
) -> Result<AggregateValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(AggregateValue::Null);
    }
    match meta.agg {
        RollupAgg::Count | RollupAgg::CountNonEmpty => match sql_val {
            SqlValue::Integer(n) => Ok(AggregateValue::Count(u64::try_from(n).unwrap_or(0))),
            other => Err(QueryError::CorruptedResult(format!(
                "expected INTEGER count rollup, got {other:?}"
            ))),
        },
        RollupAgg::Sum | RollupAgg::Avg => match (meta.target_field_type, sql_val) {
            (Some(FieldType::Float), SqlValue::Real(f)) => {
                if !f.is_finite() {
                    return Err(QueryError::CorruptedResult(
                        "non-finite float rollup".to_owned(),
                    ));
                }
                Ok(AggregateValue::Float(f))
            }
            (Some(FieldType::Float), SqlValue::Integer(n)) => {
                #[allow(clippy::cast_precision_loss)]
                let f = n as f64;
                Ok(AggregateValue::Float(f))
            }
            (Some(FieldType::Decimal), SqlValue::Blob(b)) => {
                let mantissa = decode_order_preserving_i128(&b)?;
                Ok(AggregateValue::Decimal(Decimal::new(
                    mantissa,
                    meta.target_decimal_scale,
                )?))
            }
            (Some(FieldType::Integer | FieldType::Duration), SqlValue::Blob(b)) => {
                let val = decode_order_preserving_i128(&b)?;
                Ok(AggregateValue::Integer(val))
            }
            (_, other) => Err(QueryError::CorruptedResult(format!(
                "unexpected rollup sum/avg SQL value {other:?}"
            ))),
        },
        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
            decode_scalar_to_aggregate(sql_val, meta.target_field_type, meta.target_decimal_scale)
        }
        RollupAgg::LookupList => {
            let SqlValue::Text(json_s) = sql_val else {
                return Err(QueryError::CorruptedResult(
                    "LookupList expected JSON text".to_owned(),
                ));
            };
            let arr: Vec<serde_json::Value> = serde_json::from_str(&json_s)?;
            let mut list = Vec::with_capacity(arr.len());
            for item in arr {
                list.push(json_elem_to_cell(
                    item,
                    meta.target_field_type,
                    meta.target_decimal_scale,
                )?);
            }
            Ok(AggregateValue::List(list))
        }
    }
}

pub(crate) fn decode_aggregate_sql_value(
    sql_val: SqlValue,
    meta: &CompiledAggregateMeta,
) -> Result<AggregateValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(AggregateValue::Null);
    }
    match &meta.func {
        AggregateFunc::CountRows
        | AggregateFunc::CountNonEmpty(_)
        | AggregateFunc::EmptyCount(_) => match sql_val {
            SqlValue::Integer(n) => Ok(AggregateValue::Count(u64::try_from(n).unwrap_or(0))),
            other => Err(QueryError::CorruptedResult(format!(
                "expected INTEGER count, got {other:?}"
            ))),
        },
        AggregateFunc::Sum(_) | AggregateFunc::Avg(_) => match (meta.field_type, sql_val) {
            (Some(FieldType::Float), SqlValue::Real(f)) => {
                if !f.is_finite() {
                    return Err(QueryError::CorruptedResult(
                        "non-finite float aggregate".to_owned(),
                    ));
                }
                Ok(AggregateValue::Float(f))
            }
            (Some(FieldType::Float), SqlValue::Integer(n)) => {
                #[allow(clippy::cast_precision_loss)]
                let f = n as f64;
                Ok(AggregateValue::Float(f))
            }
            (Some(FieldType::Decimal), SqlValue::Blob(b)) => {
                let m = decode_order_preserving_i128(&b)?;
                Ok(AggregateValue::Decimal(Decimal::new(
                    m,
                    meta.decimal_scale,
                )?))
            }
            (Some(FieldType::Integer | FieldType::Duration), SqlValue::Blob(b)) => {
                let v = decode_order_preserving_i128(&b)?;
                Ok(AggregateValue::Integer(v))
            }
            (_, other) => Err(QueryError::CorruptedResult(format!(
                "unexpected aggregate sum/avg value {other:?}"
            ))),
        },
        AggregateFunc::Min(_) | AggregateFunc::Max(_) => {
            decode_scalar_to_aggregate(sql_val, meta.field_type, meta.decimal_scale)
        }
        AggregateFunc::FilledPercent(_) => Err(QueryError::CorruptedResult(
            "FilledPercent handled separately".to_owned(),
        )),
    }
}

fn decode_scalar_to_aggregate(
    sql_val: SqlValue,
    field_type: Option<FieldType>,
    decimal_scale: u8,
) -> Result<AggregateValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(AggregateValue::Null);
    }
    match (field_type, sql_val) {
        (Some(FieldType::Decimal), SqlValue::Integer(scaled)) => Ok(AggregateValue::Decimal(
            Decimal::from_scaled_i64(scaled, decimal_scale)?,
        )),
        (Some(FieldType::Integer), SqlValue::Integer(n)) => {
            Ok(AggregateValue::Integer(i128::from(n)))
        }
        (Some(FieldType::DateTime), SqlValue::Integer(ms)) => Ok(AggregateValue::DateTime(ms)),
        (Some(FieldType::Duration), SqlValue::Integer(ms)) => Ok(AggregateValue::Duration(ms)),
        (Some(FieldType::Float), SqlValue::Real(f)) => {
            if !f.is_finite() {
                return Err(QueryError::CorruptedResult("non-finite float".to_owned()));
            }
            Ok(AggregateValue::Float(f))
        }
        (Some(FieldType::Date), SqlValue::Text(s)) => Ok(AggregateValue::Date(s.parse()?)),
        (Some(FieldType::Relation1ToN), SqlValue::Blob(b)) => {
            Ok(AggregateValue::Text(RecordId::from_slice(&b)?.to_string()))
        }
        (_, SqlValue::Text(s)) => Ok(AggregateValue::Text(s)),
        (_, SqlValue::Integer(n)) => Ok(AggregateValue::Integer(i128::from(n))),
        (_, SqlValue::Real(f)) if f.is_finite() => Ok(AggregateValue::Float(f)),
        (_, other) => Err(QueryError::CorruptedResult(format!(
            "cannot decode aggregate scalar {other:?}"
        ))),
    }
}

pub(crate) fn decode_sort_key_value(
    sql_val: SqlValue,
    kind: &SortKeyKind,
) -> Result<CellValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(CellValue::Null);
    }
    match kind {
        SortKeyKind::System(SystemColumn::Id) => match sql_val {
            SqlValue::Blob(b) => Ok(CellValue::Relation(RecordId::from_slice(&b)?)),
            other => Err(QueryError::CorruptedResult(format!(
                "non-blob _id sort key: {other:?}"
            ))),
        },
        SortKeyKind::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => match sql_val {
            SqlValue::Integer(ms) => Ok(CellValue::DateTime(ms)),
            other => Err(QueryError::CorruptedResult(format!(
                "non-integer timestamp sort key: {other:?}"
            ))),
        },
        SortKeyKind::Physical(col) => {
            Ok(decode_sql_value(sql_val, col.field_type, &col.type_config)?)
        }
        SortKeyKind::Rollup(meta) => decode_rollup_to_cell(sql_val, meta),
    }
}

fn decode_rollup_to_cell(
    sql_val: SqlValue,
    meta: &CompiledRollupMeta,
) -> Result<CellValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(CellValue::Null);
    }
    if matches!(
        meta.agg,
        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle
    ) && let Some(ft) = meta.target_field_type
    {
        let default_cfg = TypeConfig {
            decimal_scale: meta.target_decimal_scale,
            ..TypeConfig::default()
        };
        let cfg = meta.target_type_config.as_deref().unwrap_or(&default_cfg);
        return Ok(decode_sql_value(sql_val, ft, cfg)?);
    }
    let agg = decode_rollup_sql_value(sql_val, meta)?;
    Ok(match agg {
        AggregateValue::Null | AggregateValue::List(_) => CellValue::Null,
        AggregateValue::Count(c) => CellValue::Integer(i64::try_from(c).unwrap_or(i64::MAX)),
        AggregateValue::Integer(v) => match i64::try_from(v) {
            Ok(n) => CellValue::Integer(n),
            Err(_) => CellValue::Decimal(Decimal::new(v, 0)?),
        },
        AggregateValue::Decimal(d) => CellValue::Decimal(d),
        AggregateValue::Float(f) => CellValue::finite_float(f)?,
        AggregateValue::Date(d) => CellValue::Date(d),
        AggregateValue::DateTime(ms) => CellValue::DateTime(ms),
        AggregateValue::Duration(ms) => CellValue::Duration(ms),
        AggregateValue::Text(s) => CellValue::Text(s),
    })
}

pub(crate) fn decode_group_key_value(
    catalog: &CatalogSnapshot,
    table_id: TableId,
    sql_val: SqlValue,
    gk: &CompiledGroupKey,
) -> Result<CellValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(CellValue::Null);
    }
    if gk.date_bucket.is_some() {
        return match sql_val {
            SqlValue::Text(s) => Ok(CellValue::Text(s)),
            other => Err(QueryError::CorruptedResult(format!(
                "expected TEXT date bucket, got {other:?}"
            ))),
        };
    }
    if let Some(ref rmeta) = gk.rollup_meta {
        return decode_rollup_to_cell(sql_val, rmeta);
    }
    match gk.column {
        ColumnRef::System(SystemColumn::Id) => match sql_val {
            SqlValue::Blob(b) => Ok(CellValue::Relation(RecordId::from_slice(&b)?)),
            other => Err(QueryError::CorruptedResult(format!(
                "expected BLOB _id group key, got {other:?}"
            ))),
        },
        ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => match sql_val {
            SqlValue::Integer(ms) => Ok(CellValue::DateTime(ms)),
            other => Err(QueryError::CorruptedResult(format!(
                "expected INTEGER timestamp group key, got {other:?}"
            ))),
        },
        ColumnRef::User(cid) => {
            let col = catalog
                .columns
                .iter()
                .find(|c| c.table_id == table_id && c.id == cid)
                .ok_or(QueryError::ColumnNotFound {
                    table_id,
                    column_id: cid,
                })?;
            Ok(decode_sql_value(sql_val, col.field_type, &col.type_config)?)
        }
    }
}

fn json_elem_to_cell(
    val: serde_json::Value,
    field_type: Option<FieldType>,
    decimal_scale: u8,
) -> Result<CellValue, QueryError> {
    if val.is_null() {
        return Ok(CellValue::Null);
    }
    match (field_type, val) {
        (Some(FieldType::Text), serde_json::Value::String(s)) => Ok(CellValue::Text(s)),
        (Some(FieldType::SingleSelect), serde_json::Value::String(s)) => {
            Ok(CellValue::SingleSelect(s))
        }
        (Some(FieldType::MultiSelect), serde_json::Value::String(s)) => {
            let ids: Vec<String> = serde_json::from_str(&s)?;
            Ok(CellValue::MultiSelect(ids))
        }
        (Some(FieldType::Attachment), serde_json::Value::String(s)) => {
            let hexes: Vec<String> = serde_json::from_str(&s)?;
            let mut hashes = Vec::with_capacity(hexes.len());
            for h in hexes {
                hashes.push(h.parse::<BlobHash>()?);
            }
            Ok(CellValue::Attachments(hashes))
        }
        (Some(FieldType::Json), serde_json::Value::String(s)) => {
            let parsed: serde_json::Value = serde_json::from_str(&s)?;
            Ok(CellValue::Json(parsed))
        }
        (Some(FieldType::Relation1ToN), serde_json::Value::String(hex)) => {
            let rid = decode_hex_record_id(&hex)?;
            Ok(CellValue::Relation(rid))
        }
        (Some(FieldType::Date), serde_json::Value::String(s)) => Ok(CellValue::Date(s.parse()?)),
        (Some(FieldType::Integer), serde_json::Value::Number(n)) => n
            .as_i64()
            .map(CellValue::Integer)
            .ok_or_else(|| QueryError::CorruptedResult("invalid integer in lookup list".into())),
        (Some(FieldType::Decimal), serde_json::Value::Number(n)) => {
            let scaled = n.as_i64().ok_or_else(|| {
                QueryError::CorruptedResult("invalid decimal in lookup list".into())
            })?;
            Ok(CellValue::Decimal(Decimal::from_scaled_i64(
                scaled,
                decimal_scale,
            )?))
        }
        (Some(FieldType::Float), serde_json::Value::Number(n)) => {
            let f = n.as_f64().ok_or_else(|| {
                QueryError::CorruptedResult("invalid float in lookup list".into())
            })?;
            Ok(CellValue::finite_float(f)?)
        }
        (Some(FieldType::Boolean), serde_json::Value::Number(n)) => {
            Ok(CellValue::Boolean(n.as_i64().unwrap_or(0) != 0))
        }
        (Some(FieldType::DateTime), serde_json::Value::Number(n)) => n
            .as_i64()
            .map(CellValue::DateTime)
            .ok_or_else(|| QueryError::CorruptedResult("invalid datetime in lookup list".into())),
        (Some(FieldType::Duration), serde_json::Value::Number(n)) => n
            .as_i64()
            .map(CellValue::Duration)
            .ok_or_else(|| QueryError::CorruptedResult("invalid duration in lookup list".into())),
        (_, other) => Ok(CellValue::Json(other)),
    }
}

pub(crate) fn load_issues_for_records(
    conn: &Connection,
    table_id: TableId,
    record_ids: &[RecordId],
) -> Result<HashMap<RecordId, Vec<CellIssue>>, QueryError> {
    if record_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders: Vec<String> = (2..=(record_ids.len() + 1))
        .map(|i| format!("?{i}"))
        .collect();
    let sql = format!(
        "SELECT issue_id, table_id, record_id, column_id, raw_value_json,
                issue_kind, severity, details_json, created_at
         FROM _skra_cell_issues
         WHERE table_id = ?1 AND record_id IN ({})
         ORDER BY created_at ASC",
        placeholders.join(", ")
    );
    let mut sql_params: Vec<SqlValue> = Vec::with_capacity(record_ids.len() + 1);
    sql_params.push(SqlValue::Blob(table_id.as_bytes().to_vec()));
    for rid in record_ids {
        sql_params.push(SqlValue::Blob(rid.as_bytes().to_vec()));
    }

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(sql_params.iter()))?;
    let mut map: HashMap<RecordId, Vec<CellIssue>> = HashMap::new();
    while let Some(r) = rows.next()? {
        let id_b: Vec<u8> = r.get(0)?;
        let tbl_b: Vec<u8> = r.get(1)?;
        let rec_b: Vec<u8> = r.get(2)?;
        let col_b: Vec<u8> = r.get(3)?;
        let kind_s: String = r.get(5)?;
        let sev_s: String = r.get(6)?;
        let rid = RecordId::from_slice(&rec_b)?;
        let issue = CellIssue {
            id: IssueId::from_slice(&id_b)?,
            table_id: TableId::from_slice(&tbl_b)?,
            record_id: rid,
            column_id: ColumnId::from_slice(&col_b)?,
            raw_value_json: r.get(4)?,
            issue_kind: IssueKind::from_tag(&kind_s).ok_or_else(|| {
                QueryError::CorruptedResult(format!("unknown issue_kind `{kind_s}`"))
            })?,
            severity: IssueSeverity::from_tag(&sev_s).ok_or_else(|| {
                QueryError::CorruptedResult(format!("unknown severity `{sev_s}`"))
            })?,
            details_json: r.get(7)?,
            created_at: r.get(8)?,
        };
        map.entry(rid).or_default().push(issue);
    }
    Ok(map)
}

fn decode_hex_record_id(hex: &str) -> Result<RecordId, QueryError> {
    if hex.len() != 32 || !hex.is_ascii() {
        return Err(QueryError::CorruptedResult(format!(
            "expected 32-char hex RecordId, got `{hex}`"
        )));
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; 16];
    for (idx, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0]).ok_or_else(|| {
            QueryError::CorruptedResult(format!("invalid hex byte in RecordId `{hex}`"))
        })?;
        let lo = hex_nibble(chunk[1]).ok_or_else(|| {
            QueryError::CorruptedResult(format!("invalid hex byte in RecordId `{hex}`"))
        })?;
        out[idx] = (hi << 4) | lo;
    }
    Ok(RecordId::from_bytes(out))
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
