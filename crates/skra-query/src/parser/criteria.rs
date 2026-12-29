//! Typed field-criterion, locale-aware number, operator, and select-option parsing.

use skra_model::{
    CmpOp, ColumnDef, ColumnRef, Decimal, FieldType, FilterExpr, FilterValue, Locale, Predicate,
    QueryContext,
};

use super::dates::parse_date_criterion;
use super::lexer::unquote;
use super::{ParseHint, ResolvedChip};

/// Parses a single field criterion expression (`>500`, `10..50`, `heute`, `!`, `*`, `open`).
#[allow(clippy::too_many_lines)]
pub(super) fn parse_field_criterion(
    col: &ColumnDef,
    raw: &str,
    val_start: usize,
    val_end: usize,
    ctx: &QueryContext,
    chips: &mut Vec<ResolvedChip>,
    hints: &mut Vec<ParseHint>,
) -> Option<FilterExpr> {
    let trimmed = raw.trim();
    let lower = trimmed.to_lowercase();

    let effective_ft = if col.field_type == FieldType::Formula {
        match col.type_config.formula.as_ref() {
            Some(fcfg) if !fcfg.volatile => fcfg.result_type.to_field_type(),
            _ => {
                hints.push(ParseHint::InvalidValueForType {
                    start: val_start,
                    end: val_end,
                    expected: "materialized_formula".to_owned(),
                    raw: trimmed.to_owned(),
                });
                return None;
            }
        }
    } else {
        col.field_type
    };

    // Universal empty / non-empty shorthands (only after verifying volatile formulas are rejected).
    if matches!(lower.as_str(), "!" | "empty" | "leer" | "null") {
        return Some(FilterExpr::Predicate(Predicate::IsEmpty {
            column: ColumnRef::User(col.id),
        }));
    }
    if matches!(lower.as_str(), "*" | "any" | "not_empty" | "nicht_leer") {
        return Some(FilterExpr::Predicate(Predicate::IsNotEmpty {
            column: ColumnRef::User(col.id),
        }));
    }

    match effective_ft {
        FieldType::Text => {
            if let Some(eq) = trimmed
                .strip_prefix("==")
                .or_else(|| trimmed.strip_prefix('='))
            {
                Some(FilterExpr::Predicate(Predicate::TextEq {
                    column: col.id,
                    value: unquote(eq).to_owned(),
                    case_sensitive: false,
                }))
            } else if let Some(neq) = trimmed.strip_prefix("!=") {
                Some(FilterExpr::Not(Box::new(FilterExpr::Predicate(
                    Predicate::TextEq {
                        column: col.id,
                        value: unquote(neq).to_owned(),
                        case_sensitive: false,
                    },
                ))))
            } else if let Some(mid) = trimmed.strip_prefix('*').and_then(|s| s.strip_suffix('*'))
                && !mid.is_empty()
            {
                Some(FilterExpr::Predicate(Predicate::TextContains {
                    column: col.id,
                    value: unquote(mid).to_owned(),
                    case_sensitive: false,
                }))
            } else if let Some(prefix) = trimmed.strip_suffix('*')
                && !prefix.is_empty()
            {
                Some(FilterExpr::Predicate(Predicate::TextStartsWith {
                    column: col.id,
                    value: unquote(prefix).to_owned(),
                    case_sensitive: false,
                }))
            } else if let Some(suffix) = trimmed.strip_prefix('*')
                && !suffix.is_empty()
            {
                Some(FilterExpr::Predicate(Predicate::TextEndsWith {
                    column: col.id,
                    value: unquote(suffix).to_owned(),
                    case_sensitive: false,
                }))
            } else {
                Some(FilterExpr::Predicate(Predicate::TextContains {
                    column: col.id,
                    value: unquote(trimmed).to_owned(),
                    case_sensitive: false,
                }))
            }
        }
        FieldType::Integer | FieldType::Duration => {
            parse_numeric_criterion(col, trimmed, val_start, val_end, ctx, hints, |s, loc| {
                parse_locale_i64(s, loc).map(FilterValue::Integer)
            })
        }
        FieldType::Decimal => {
            parse_numeric_criterion(col, trimmed, val_start, val_end, ctx, hints, |s, loc| {
                parse_locale_decimal(s, loc).map(FilterValue::Decimal)
            })
        }
        FieldType::Float => {
            parse_numeric_criterion(col, trimmed, val_start, val_end, ctx, hints, |s, loc| {
                parse_locale_f64(s, loc).map(FilterValue::Float)
            })
        }
        FieldType::Boolean => {
            let (negate, inner) = strip_eq_ne_prefix(trimmed);
            let inner_l = unquote(inner).trim().to_lowercase();
            let parsed = match inner_l.as_str() {
                "true" | "1" | "yes" | "ja" | "wahr" => Some(true),
                "false" | "0" | "no" | "nein" | "falsch" => Some(false),
                _ => None,
            };
            if let Some(b) = parsed {
                let pred = FilterExpr::Predicate(Predicate::BoolIs {
                    column: col.id,
                    value: b,
                });
                Some(if negate {
                    FilterExpr::Not(Box::new(pred))
                } else {
                    pred
                })
            } else {
                hints.push(ParseHint::InvalidValueForType {
                    start: val_start,
                    end: val_end,
                    expected: "boolean".to_owned(),
                    raw: trimmed.to_owned(),
                });
                None
            }
        }
        FieldType::Date | FieldType::DateTime => parse_date_criterion(
            ColumnRef::User(col.id),
            effective_ft,
            trimmed,
            val_start,
            val_end,
            ctx,
            chips,
            hints,
        ),
        FieldType::SingleSelect | FieldType::MultiSelect => {
            let (negate, inner) = strip_eq_ne_prefix(trimmed);
            let opt_id = resolve_select_option(
                col,
                unquote(inner.trim()).trim(),
                val_start,
                val_end,
                hints,
            )?;
            chips.push(ResolvedChip {
                start: val_start,
                end: val_end,
                label: col.display_name.as_str().to_owned(),
                canonical_value: opt_id.clone(),
            });
            let pred = if col.field_type == FieldType::SingleSelect {
                FilterExpr::Predicate(Predicate::SelectEq {
                    column: col.id,
                    option_id: opt_id,
                })
            } else {
                FilterExpr::Predicate(Predicate::MultiSelectHasAny {
                    column: col.id,
                    option_ids: vec![opt_id],
                })
            };
            Some(if negate {
                FilterExpr::Not(Box::new(pred))
            } else {
                pred
            })
        }
        FieldType::Attachment => {
            if let Some((op, num_raw)) = parse_cmp_prefix(trimmed)
                && let Ok(cnt) = unquote(num_raw.trim()).parse::<u32>()
            {
                return Some(FilterExpr::Predicate(Predicate::AttachmentCount {
                    column: col.id,
                    op,
                    count: cnt,
                }));
            }
            if let Ok(hash) = unquote(trimmed).parse::<skra_model::BlobHash>() {
                return Some(FilterExpr::Predicate(Predicate::AttachmentContainsBlob {
                    column: col.id,
                    hash,
                }));
            }
            hints.push(ParseHint::InvalidValueForType {
                start: val_start,
                end: val_end,
                expected: "attachment".to_owned(),
                raw: trimmed.to_owned(),
            });
            None
        }
        _ => {
            hints.push(ParseHint::InvalidValueForType {
                start: val_start,
                end: val_end,
                expected: col.field_type.as_tag().to_owned(),
                raw: trimmed.to_owned(),
            });
            None
        }
    }
}

fn parse_numeric_criterion<F>(
    col: &ColumnDef,
    trimmed: &str,
    val_start: usize,
    val_end: usize,
    ctx: &QueryContext,
    hints: &mut Vec<ParseHint>,
    parse_val: F,
) -> Option<FilterExpr>
where
    F: Fn(&str, Locale) -> Option<FilterValue>,
{
    // Range `lo..hi` (e.g. `10..50`, `10,50..20,00`).
    if let Some((lo_s, hi_s)) = trimmed.split_once("..") {
        let lo = if lo_s.trim().is_empty() {
            None
        } else {
            Some(parse_val(lo_s.trim(), ctx.locale))
        };
        let hi = if hi_s.trim().is_empty() {
            None
        } else {
            Some(parse_val(hi_s.trim(), ctx.locale))
        };
        match (lo, hi) {
            (Some(Some(l)), Some(Some(h))) => {
                if filter_value_gt(&l, &h) {
                    hints.push(ParseHint::InvalidValueForType {
                        start: val_start,
                        end: val_end,
                        expected: col.field_type.as_tag().to_owned(),
                        raw: trimmed.to_owned(),
                    });
                    return None;
                }
                return Some(FilterExpr::Predicate(Predicate::Between {
                    column: ColumnRef::User(col.id),
                    low: l,
                    high: h,
                    inclusive_low: true,
                    inclusive_high: true,
                }));
            }
            (Some(Some(l)), None) => {
                return Some(FilterExpr::Predicate(Predicate::Compare {
                    column: ColumnRef::User(col.id),
                    op: CmpOp::Gte,
                    value: l,
                }));
            }
            (None, Some(Some(h))) => {
                return Some(FilterExpr::Predicate(Predicate::Compare {
                    column: ColumnRef::User(col.id),
                    op: CmpOp::Lte,
                    value: h,
                }));
            }
            _ => {
                hints.push(ParseHint::InvalidValueForType {
                    start: val_start,
                    end: val_end,
                    expected: col.field_type.as_tag().to_owned(),
                    raw: trimmed.to_owned(),
                });
                return None;
            }
        }
    }

    let (op, num_str) = parse_cmp_prefix(trimmed).unwrap_or((CmpOp::Eq, trimmed));
    if let Some(val) = parse_val(unquote(num_str.trim()).trim(), ctx.locale) {
        Some(FilterExpr::Predicate(Predicate::Compare {
            column: ColumnRef::User(col.id),
            op,
            value: val,
        }))
    } else {
        hints.push(ParseHint::InvalidValueForType {
            start: val_start,
            end: val_end,
            expected: col.field_type.as_tag().to_owned(),
            raw: trimmed.to_owned(),
        });
        None
    }
}

pub(super) fn strip_eq_ne_prefix(s: &str) -> (bool, &str) {
    if let Some(rest) = s.strip_prefix("!=") {
        (true, rest)
    } else if let Some(rest) = s.strip_prefix("==").or_else(|| s.strip_prefix('=')) {
        (false, rest)
    } else {
        (false, s)
    }
}

pub(super) const fn cmp_prefix_str(op: CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "=",
        CmpOp::Ne => "!=",
        CmpOp::Lt => "<",
        CmpOp::Lte => "<=",
        CmpOp::Gt => ">",
        CmpOp::Gte => ">=",
    }
}

pub(super) fn parse_cmp_prefix(s: &str) -> Option<(CmpOp, &str)> {
    for (prefix, op) in [
        (">=", CmpOp::Gte),
        ("<=", CmpOp::Lte),
        ("!=", CmpOp::Ne),
        ("==", CmpOp::Eq),
        (">", CmpOp::Gt),
        ("<", CmpOp::Lt),
        ("=", CmpOp::Eq),
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return Some((op, rest));
        }
    }
    None
}

fn filter_value_gt(a: &FilterValue, b: &FilterValue) -> bool {
    match (a, b) {
        (FilterValue::Integer(x), FilterValue::Integer(y))
        | (FilterValue::Duration(x), FilterValue::Duration(y))
        | (FilterValue::DateTime(x), FilterValue::DateTime(y)) => x > y,
        (FilterValue::Decimal(x), FilterValue::Decimal(y)) => x > y,
        (FilterValue::Float(x), FilterValue::Float(y)) => x > y,
        (FilterValue::Date(x), FilterValue::Date(y)) => x > y,
        _ => false,
    }
}

fn is_strict_grouped_int(unsigned: &str, sep: char) -> bool {
    let mut parts = unsigned.split(sep);
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty()
        || first.len() > 3
        || first.starts_with('0')
        || !first.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    let mut group_count = 0usize;
    for part in parts {
        if part.len() != 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        group_count += 1;
    }
    group_count > 0
}

fn parse_locale_i64(s: &str, locale: Locale) -> Option<i64> {
    let sep = match locale {
        Locale::De => '.',
        Locale::En => ',',
    };
    let (sign, rest) = match s.as_bytes().first() {
        Some(b'-') => ("-", &s[1..]),
        Some(b'+') => ("", &s[1..]),
        _ => ("", s),
    };
    if rest.contains(sep) {
        if !is_strict_grouped_int(rest, sep) {
            return None;
        }
        let stripped: String = rest.chars().filter(|&c| c != sep).collect();
        return format!("{sign}{stripped}").parse::<i64>().ok();
    }
    s.parse::<i64>().ok()
}

fn parse_locale_decimal(s: &str, locale: Locale) -> Option<Decimal> {
    let normalized = normalize_locale_number(s, locale)?;
    normalized.parse::<Decimal>().ok()
}

fn parse_locale_f64(s: &str, locale: Locale) -> Option<f64> {
    let normalized = normalize_locale_number(s, locale)?;
    normalized.parse::<f64>().ok().filter(|f| f.is_finite())
}

fn normalize_locale_number(s: &str, locale: Locale) -> Option<String> {
    let (sign, rest) = match s.as_bytes().first() {
        Some(b'-') => ("-", &s[1..]),
        Some(b'+') => ("", &s[1..]),
        _ => ("", s),
    };
    if rest.is_empty() {
        return None;
    }
    match locale {
        Locale::De => {
            if let Some((int_part, frac_part)) = rest.split_once(',') {
                if int_part.is_empty()
                    || frac_part.is_empty()
                    || !frac_part.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                let clean_int = if int_part.contains('.') {
                    if !is_strict_grouped_int(int_part, '.') {
                        return None;
                    }
                    int_part.replace('.', "")
                } else if int_part.bytes().all(|b| b.is_ascii_digit()) {
                    int_part.to_owned()
                } else {
                    return None;
                };
                Some(format!("{sign}{clean_int}.{frac_part}"))
            } else if rest.contains('.') {
                // German thousands-grouped integer (`1.200`, `1.200.000`) -> strip `.`!
                if is_strict_grouped_int(rest, '.') {
                    Some(format!("{sign}{}", rest.replace('.', "")))
                } else if let Some((int_part, frac_part)) = rest.split_once('.')
                    && !int_part.is_empty()
                    && !frac_part.is_empty()
                    && int_part.bytes().all(|b| b.is_ascii_digit())
                    && frac_part.bytes().all(|b| b.is_ascii_digit())
                {
                    // Canonical decimal input like `12.50` or `0.500` remains accepted in DE.
                    Some(format!("{sign}{int_part}.{frac_part}"))
                } else {
                    None
                }
            } else if rest.bytes().all(|b| b.is_ascii_digit()) {
                Some(format!("{sign}{rest}"))
            } else {
                None
            }
        }
        Locale::En => {
            let (int_part, frac_part) = match rest.split_once('.') {
                Some((i, f)) => {
                    if i.is_empty() || f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    (i, Some(f))
                }
                None => (rest, None),
            };
            let clean_int = if int_part.contains(',') {
                if !is_strict_grouped_int(int_part, ',') {
                    return None;
                }
                int_part.replace(',', "")
            } else if int_part.bytes().all(|b| b.is_ascii_digit()) {
                int_part.to_owned()
            } else {
                return None;
            };
            match frac_part {
                Some(f) => Some(format!("{sign}{clean_int}.{f}")),
                None => Some(format!("{sign}{clean_int}")),
            }
        }
    }
}

fn resolve_select_option(
    col: &ColumnDef,
    raw: &str,
    val_start: usize,
    val_end: usize,
    hints: &mut Vec<ParseHint>,
) -> Option<String> {
    // 1. Exact option ID match.
    if let Some(opt) = col.type_config.select_options.iter().find(|o| o.id == raw) {
        return Some(opt.id.clone());
    }
    // 2. Unambiguous Unicode case-insensitive label match.
    let raw_lower = raw.to_lowercase();
    let matches: Vec<&str> = col
        .type_config
        .select_options
        .iter()
        .filter(|o| o.label.to_lowercase() == raw_lower)
        .map(|o| o.id.as_str())
        .collect();
    match matches.len() {
        1 => Some(matches[0].to_owned()),
        0 => {
            hints.push(ParseHint::InvalidValueForType {
                start: val_start,
                end: val_end,
                expected: col.field_type.as_tag().to_owned(),
                raw: raw.to_owned(),
            });
            None
        }
        _ => {
            hints.push(ParseHint::AmbiguousSelectOption {
                start: val_start,
                end: val_end,
                raw: raw.to_owned(),
            });
            None
        }
    }
}
