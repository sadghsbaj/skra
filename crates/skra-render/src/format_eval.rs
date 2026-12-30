//! In-memory [`FilterExpr`] and [`ConditionalFormatRule`] evaluator for rendered records.

use core::cmp::Ordering;
use std::collections::BTreeSet;

use skra_model::{
    CellValue, CmpOp, ColumnDef, ColumnId, ColumnRef, ConditionalFormatRule, Decimal, FieldType,
    FilterExpr, FilterValue, Predicate, QueryContext, Record, RelationDirection, SemanticTone,
    SystemColumn,
};
use skra_query::fts_query::extract_plain_search_terms;
use skra_query::resolve_date_range;
use skra_query::sqlite_ext::fold_diacritics_lower;

use crate::format::ConditionalCellStyle;

/// Evaluates [`ConditionalFormatRule`]s against an in-memory [`Record`].
///
/// When `target_column` is `None`, only row-level rules (`rule.target_column.is_none()`)
/// are applied. When `target_column` is `Some(col_id)`, both row-level rules and rules
/// targeting `col_id` are evaluated in declaration order (later matching rules override tone,
/// and `bold` is combined monotonically).
#[must_use]
pub fn evaluate_conditional_formats(
    record: &Record,
    columns: &[ColumnDef],
    rules: &[ConditionalFormatRule],
    target_column: Option<ColumnId>,
    ctx: &QueryContext,
) -> ConditionalCellStyle {
    let mut style = ConditionalCellStyle::default();
    for rule in rules {
        let applies = match (target_column, rule.target_column) {
            (None | Some(_), None) => true,
            (Some(cid), Some(rcid)) => cid == rcid,
            (None, Some(_)) => false,
        };
        if applies && evaluate_filter_in_memory(&rule.filter, record, columns, ctx) {
            if rule.tone != SemanticTone::Surface {
                style.tone = rule.tone;
            }
            style.bold |= rule.bold;
        }
    }
    style
}

/// Evaluates a [`FilterExpr`] directly against an in-memory [`Record`].
#[must_use]
pub fn evaluate_filter_in_memory(
    expr: &FilterExpr,
    record: &Record,
    columns: &[ColumnDef],
    ctx: &QueryContext,
) -> bool {
    match expr {
        FilterExpr::And(items) => items
            .iter()
            .all(|e| evaluate_filter_in_memory(e, record, columns, ctx)),
        FilterExpr::Or(items) => items
            .iter()
            .any(|e| evaluate_filter_in_memory(e, record, columns, ctx)),
        FilterExpr::Not(inner) => !evaluate_filter_in_memory(inner, record, columns, ctx),
        FilterExpr::Predicate(pred) => evaluate_predicate_in_memory(pred, record, columns, ctx),
    }
}

#[allow(clippy::too_many_lines)]
fn evaluate_predicate_in_memory(
    pred: &Predicate,
    record: &Record,
    columns: &[ColumnDef],
    ctx: &QueryContext,
) -> bool {
    match pred {
        Predicate::IsNull { column } => get_record_value(record, *column).is_null(),
        Predicate::IsNotNull { column } => !get_record_value(record, *column).is_null(),
        Predicate::IsEmpty { column } => is_cell_empty(&get_record_value(record, *column)),
        Predicate::IsNotEmpty { column } => !is_cell_empty(&get_record_value(record, *column)),
        Predicate::TextEq {
            column,
            value,
            case_sensitive,
        } => match get_record_value(record, ColumnRef::User(*column)) {
            CellValue::Text(s) => text_eq(&s, value, *case_sensitive),
            _ => false,
        },
        Predicate::TextContains {
            column,
            value,
            case_sensitive,
        } => match get_record_value(record, ColumnRef::User(*column)) {
            CellValue::Text(s) => {
                if *case_sensitive {
                    s.contains(value.as_str())
                } else {
                    s.to_lowercase().contains(&value.to_lowercase())
                }
            }
            _ => false,
        },
        Predicate::TextStartsWith {
            column,
            value,
            case_sensitive,
        } => match get_record_value(record, ColumnRef::User(*column)) {
            CellValue::Text(s) => {
                if *case_sensitive {
                    s.starts_with(value.as_str())
                } else {
                    s.to_lowercase().starts_with(&value.to_lowercase())
                }
            }
            _ => false,
        },
        Predicate::TextEndsWith {
            column,
            value,
            case_sensitive,
        } => match get_record_value(record, ColumnRef::User(*column)) {
            CellValue::Text(s) => {
                if *case_sensitive {
                    s.ends_with(value.as_str())
                } else {
                    s.to_lowercase().ends_with(&value.to_lowercase())
                }
            }
            _ => false,
        },
        Predicate::TextIn {
            column,
            values,
            case_sensitive,
        } => match get_record_value(record, ColumnRef::User(*column)) {
            CellValue::Text(s) => values.iter().any(|v| text_eq(&s, v, *case_sensitive)),
            _ => false,
        },
        Predicate::Compare { column, op, value } => {
            let cell = get_record_value(record, *column);
            compare_cell_to_filter_value(&cell, value).is_some_and(|ord| matches_cmp_op(ord, *op))
        }
        Predicate::Between {
            column,
            low,
            high,
            inclusive_low,
            inclusive_high,
        } => {
            let cell = get_record_value(record, *column);
            let lo_ok = compare_cell_to_filter_value(&cell, low).is_some_and(|ord| {
                if *inclusive_low {
                    ord != Ordering::Less
                } else {
                    ord == Ordering::Greater
                }
            });
            let hi_ok = compare_cell_to_filter_value(&cell, high).is_some_and(|ord| {
                if *inclusive_high {
                    ord != Ordering::Greater
                } else {
                    ord == Ordering::Less
                }
            });
            lo_ok && hi_ok
        }
        Predicate::InValues { column, values } => {
            let cell = get_record_value(record, *column);
            values
                .iter()
                .any(|v| compare_cell_to_filter_value(&cell, v) == Some(Ordering::Equal))
        }
        Predicate::RelativeDate { column, range } => {
            let Ok((start, end)) = resolve_date_range(*range, ctx) else {
                return false;
            };
            match get_record_value(record, *column) {
                CellValue::Date(d) => d >= start && d <= end,
                CellValue::DateTime(ms) => {
                    let lo = start.to_utc_day_start_ms(ctx.utc_offset_minutes);
                    let hi = end.to_utc_day_end_exclusive_ms(ctx.utc_offset_minutes);
                    ms >= lo && ms < hi
                }
                _ => false,
            }
        }
        Predicate::BoolIs { column, value } => {
            matches!(
                get_record_value(record, ColumnRef::User(*column)),
                CellValue::Boolean(b) if b == *value
            )
        }
        Predicate::SelectEq { column, option_id } => {
            matches!(
                get_record_value(record, ColumnRef::User(*column)),
                CellValue::SingleSelect(ref id) if id == option_id
            )
        }
        Predicate::SelectIn { column, option_ids } => {
            matches!(
                get_record_value(record, ColumnRef::User(*column)),
                CellValue::SingleSelect(ref id) if option_ids.iter().any(|o| o == id)
            )
        }
        Predicate::MultiSelectHasAny { column, option_ids } => {
            matches!(
                get_record_value(record, ColumnRef::User(*column)),
                CellValue::MultiSelect(ref ids)
                    if option_ids.iter().any(|o| ids.iter().any(|i| i == o))
            )
        }
        Predicate::MultiSelectHasAll { column, option_ids } => {
            if option_ids.is_empty() {
                return true;
            }
            matches!(
                get_record_value(record, ColumnRef::User(*column)),
                CellValue::MultiSelect(ref ids)
                    if option_ids.iter().all(|o| ids.iter().any(|i| i == o))
            )
        }
        Predicate::MultiSelectExact { column, option_ids } => {
            matches!(
                get_record_value(record, ColumnRef::User(*column)),
                CellValue::MultiSelect(ref ids) if {
                    let cell_set: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
                    let target_set: BTreeSet<&str> =
                        option_ids.iter().map(String::as_str).collect();
                    cell_set == target_set
                }
            )
        }
        Predicate::HasAttachments { column } => {
            matches!(
                get_record_value(record, ColumnRef::User(*column)),
                CellValue::Attachments(ref list) if !list.is_empty()
            )
        }
        Predicate::AttachmentCount { column, op, count } => {
            let actual = match get_record_value(record, ColumnRef::User(*column)) {
                CellValue::Attachments(ref list) => list.len(),
                _ => 0,
            };
            matches_cmp_op(actual.cmp(&(*count as usize)), *op)
        }
        Predicate::AttachmentContainsBlob { column, hash } => {
            matches!(
                get_record_value(record, ColumnRef::User(*column)),
                CellValue::Attachments(ref list) if list.contains(hash)
            )
        }
        Predicate::FullTextMatch {
            query,
            columns: scope,
        } => {
            let terms = extract_plain_search_terms(query);
            if terms.is_empty() {
                return true;
            }
            let scoped_ids: Option<&[ColumnId]> =
                scope.as_deref().filter(|slice| !slice.is_empty());
            terms.iter().all(|term| {
                let folded_term = fold_diacritics_lower(term);
                columns.iter().any(|col| {
                    if let Some(allowed) = scoped_ids
                        && !allowed.contains(&col.id)
                    {
                        return false;
                    }
                    cell_matches_folded_term(record.values.get(&col.id), col, &folded_term)
                })
            })
        }
        Predicate::RelationEq {
            relation_id,
            direction,
            target_id,
        } => {
            if *direction != RelationDirection::Forward {
                return false;
            }
            columns.iter().any(|col| {
                col.field_type == FieldType::Relation1ToN
                    && col.type_config.relation_id == Some(*relation_id)
                    && matches!(
                        record.values.get(&col.id),
                        Some(CellValue::Relation(rid)) if rid == target_id
                    )
            })
        }
        Predicate::RelationIn {
            relation_id,
            direction,
            target_ids,
        } => {
            if *direction != RelationDirection::Forward || target_ids.is_empty() {
                return false;
            }
            columns.iter().any(|col| {
                col.field_type == FieldType::Relation1ToN
                    && col.type_config.relation_id == Some(*relation_id)
                    && matches!(
                        record.values.get(&col.id),
                        Some(CellValue::Relation(rid)) if target_ids.contains(rid)
                    )
            })
        }
        Predicate::JsonPathExists { column, path } => matches!(
            record.values.get(column),
            Some(CellValue::Json(v)) if eval_json_path(v, path).is_some()
        ),
        Predicate::JsonPathEq {
            column,
            path,
            value,
        } => matches!(
            record.values.get(column),
            Some(CellValue::Json(v)) if eval_json_path(v, path).is_some_and(|found| found == value)
        ),
        // Reverse / M:N Relation / RelationMatches / Issue predicates require database context.
        Predicate::RelationHasAll { .. }
        | Predicate::RelationMatches { .. }
        | Predicate::HasIssue { .. } => false,
    }
}

fn cell_matches_folded_term(cell: Option<&CellValue>, col: &ColumnDef, folded_term: &str) -> bool {
    match cell {
        Some(CellValue::Text(s)) => fold_diacritics_lower(s).contains(folded_term),
        Some(CellValue::SingleSelect(id)) => {
            let label = col
                .type_config
                .select_options
                .iter()
                .find(|o| o.id == *id)
                .map_or(id.as_str(), |o| o.label.as_str());
            fold_diacritics_lower(label).contains(folded_term)
        }
        Some(CellValue::MultiSelect(ids)) => ids.iter().any(|id| {
            let label = col
                .type_config
                .select_options
                .iter()
                .find(|o| o.id == *id)
                .map_or(id.as_str(), |o| o.label.as_str());
            fold_diacritics_lower(label).contains(folded_term)
        }),
        Some(CellValue::Integer(n)) => n.to_string().contains(folded_term),
        Some(CellValue::Decimal(d)) => d.to_string().contains(folded_term),
        Some(CellValue::Float(f)) if f.is_finite() => format!("{f}").contains(folded_term),
        Some(CellValue::Date(d)) => d.to_string().contains(folded_term),
        Some(CellValue::DateTime(ms) | CellValue::Duration(ms)) => {
            ms.to_string().contains(folded_term)
        }
        Some(CellValue::Json(v)) => fold_diacritics_lower(&v.to_string()).contains(folded_term),
        _ => false,
    }
}

/// Evaluates a simple SQLite-style JSONPath (`$`, `$.a.b`, `$.arr[0]`, `$."key"`) in memory.
fn eval_json_path<'a>(root: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let rest = path.strip_prefix('$')?;
    let mut cur = root;
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
                if i >= bytes.len() {
                    return None;
                }
                let key = if bytes[i] == b'"' {
                    i += 1;
                    let mut unescaped = String::new();
                    let mut closed = false;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' && i + 1 < bytes.len() {
                            let ch = rest[i + 1..].chars().next()?;
                            unescaped.push(ch);
                            i += 1 + ch.len_utf8();
                        } else if bytes[i] == b'"' {
                            i += 1;
                            closed = true;
                            break;
                        } else {
                            let ch = rest[i..].chars().next()?;
                            unescaped.push(ch);
                            i += ch.len_utf8();
                        }
                    }
                    if !closed {
                        return None;
                    }
                    unescaped
                } else {
                    let start = i;
                    while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                        i += 1;
                    }
                    if i == start {
                        return None;
                    }
                    rest[start..i].to_owned()
                };
                cur = cur.as_object()?.get(&key)?;
            }
            b'[' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                if i >= bytes.len() || i == start {
                    return None;
                }
                let idx: usize = rest[start..i].parse().ok()?;
                i += 1; // consume ']'
                cur = cur.as_array()?.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(cur)
}

fn get_record_value(record: &Record, col: ColumnRef) -> CellValue {
    match col {
        ColumnRef::User(cid) => record.values.get(&cid).cloned().unwrap_or(CellValue::Null),
        ColumnRef::System(SystemColumn::Id) => CellValue::Text(record.id.to_string()),
        ColumnRef::System(SystemColumn::CreatedAt) => CellValue::DateTime(record.created_at),
        ColumnRef::System(SystemColumn::UpdatedAt) => CellValue::DateTime(record.updated_at),
    }
}

fn is_cell_empty(cell: &CellValue) -> bool {
    match cell {
        CellValue::Null => true,
        CellValue::Text(s) => s.is_empty(),
        CellValue::MultiSelect(v) => v.is_empty(),
        CellValue::Attachments(v) => v.is_empty(),
        _ => false,
    }
}

fn text_eq(a: &str, b: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        a == b
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

fn matches_cmp_op(ord: Ordering, op: CmpOp) -> bool {
    match op {
        CmpOp::Eq => ord == Ordering::Equal,
        CmpOp::Ne => ord != Ordering::Equal,
        CmpOp::Lt => ord == Ordering::Less,
        CmpOp::Lte => ord != Ordering::Greater,
        CmpOp::Gt => ord == Ordering::Greater,
        CmpOp::Gte => ord != Ordering::Less,
    }
}

fn compare_cell_to_filter_value(cell: &CellValue, fv: &FilterValue) -> Option<Ordering> {
    match (cell, fv) {
        (CellValue::Integer(a), FilterValue::Integer(b))
        | (CellValue::Duration(a), FilterValue::Duration(b) | FilterValue::Integer(b))
        | (CellValue::DateTime(a), FilterValue::DateTime(b) | FilterValue::Integer(b)) => {
            Some(a.cmp(b))
        }
        (CellValue::Decimal(a), FilterValue::Decimal(b)) => Some(a.cmp(b)),
        (CellValue::Decimal(a), FilterValue::Integer(b)) => Decimal::new(i128::from(*b), 0)
            .ok()
            .map(|b_dec| a.cmp(&b_dec)),
        (CellValue::Integer(a), FilterValue::Decimal(b)) => Decimal::new(i128::from(*a), 0)
            .ok()
            .map(|a_dec| a_dec.cmp(b)),
        (CellValue::Float(a), FilterValue::Float(b)) => a.partial_cmp(b),
        (CellValue::Float(a), FilterValue::Integer(b)) => cmp_f64_i64(*a, *b),
        (CellValue::Date(a), FilterValue::Date(b)) => Some(a.cmp(b)),
        (CellValue::Text(a), FilterValue::Text(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

/// Exact comparison between an IEEE-754 `f64` and a signed `i64` (lossless above `2^53`).
fn cmp_f64_i64(a: f64, b: i64) -> Option<Ordering> {
    // `-2^63` and `2^63` are exact IEEE-754 binary64 values.
    const MIN_I64_F64: f64 = -9_223_372_036_854_775_808.0;
    const MAX_I64_PLUS_ONE_F64: f64 = 9_223_372_036_854_775_808.0;
    if a.is_nan() {
        return None;
    }
    if a < MIN_I64_F64 {
        return Some(Ordering::Less);
    }
    if a >= MAX_I64_PLUS_ONE_F64 {
        return Some(Ordering::Greater);
    }
    let trunc = a.trunc();
    #[allow(clippy::cast_possible_truncation)]
    let ai = trunc as i64;
    match ai.cmp(&b) {
        Ordering::Equal => a.partial_cmp(&trunc),
        other => Some(other),
    }
}
