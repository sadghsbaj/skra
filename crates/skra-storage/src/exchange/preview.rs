//! Tabular source loading, bounded dry-run column type inference (with leading-zero protection
//! and date-format ambiguity detection), and typed cell value parsing for Skra imports.

use std::collections::BTreeMap;
use std::path::Path;

use skra_model::{
    BlobHash, CellValue, ColumnDef, ColumnId, DateFormatHint, Decimal, FieldType, ImportFormat,
    ImportPreview, InferredColumnPreview, IsoDate,
};

use crate::error::StorageError;
use crate::exchange::{
    DetectedTabularData, csv_io, has_leading_zero_number, json_io, parse_date_with_hint,
    split_date_parts, xlsx_io,
};

const MAX_COLUMN_SAMPLE_VALUES: usize = 5;
const INFERENCE_SCAN_FLOOR: usize = 500;

/// Inspects a tabular source file without modifying any database state and returns detected
/// encoding, delimiter, headers, inferred Skra [`FieldType`]s (with leading-zero protection
/// and date-format ambiguity flagging), sample rows, and bounded inspected row count.
///
/// Stops allocating cell vectors after `max_sample_rows.max(500)` rows so previewing large
/// files stays fast and memory-bounded.
///
/// # Errors
/// Returns [`StorageError`] if the file is missing, is a symlink, exceeds limits, or fails parsing.
pub fn preview_tabular_import(
    path: &Path,
    format: ImportFormat,
    delimiter_hint: Option<char>,
    sheet_name: Option<&str>,
    has_header: bool,
    max_sample_rows: usize,
) -> Result<ImportPreview, StorageError> {
    let inspect_cap = max_sample_rows.max(INFERENCE_SCAN_FLOOR);
    let data = load_tabular_source_bounded(
        path,
        format,
        delimiter_hint,
        sheet_name,
        has_header,
        Some(inspect_cap),
    )?;
    let total_sample_rows = u64::try_from(data.rows.len()).unwrap_or(u64::MAX);
    let inspected_rows = &data.rows[..];

    let mut columns = Vec::with_capacity(data.headers.len());
    for (col_idx, header) in data.headers.iter().enumerate() {
        columns.push(infer_column_preview(col_idx, header, inspected_rows));
    }

    let date_ambiguity_warning = columns.iter().any(|c| c.ambiguous_date_format);
    let sample_limit = max_sample_rows.min(data.rows.len());
    let sample_rows = data.rows[..sample_limit].to_vec();

    Ok(ImportPreview {
        format,
        detected_encoding: data.detected_encoding,
        has_bom: data.has_bom,
        detected_delimiter: data.detected_delimiter,
        available_sheets: data.available_sheets,
        selected_sheet: data.selected_sheet,
        total_sample_rows,
        columns,
        sample_rows,
        date_ambiguity_warning,
    })
}

pub(crate) fn load_tabular_source(
    path: &Path,
    format: ImportFormat,
    delimiter_hint: Option<char>,
    sheet_name: Option<&str>,
    has_header: bool,
) -> Result<DetectedTabularData, StorageError> {
    load_tabular_source_bounded(path, format, delimiter_hint, sheet_name, has_header, None)
}

pub(crate) fn load_tabular_source_bounded(
    path: &Path,
    format: ImportFormat,
    delimiter_hint: Option<char>,
    sheet_name: Option<&str>,
    has_header: bool,
    row_limit: Option<usize>,
) -> Result<DetectedTabularData, StorageError> {
    match format {
        ImportFormat::Csv => {
            csv_io::read_csv_path_bounded(path, delimiter_hint, has_header, row_limit)
        }
        ImportFormat::Xlsx => {
            xlsx_io::read_xlsx_path_bounded(path, sheet_name, has_header, row_limit)
        }
        ImportFormat::Json => json_io::read_json_path_bounded(path, false, row_limit),
        ImportFormat::Ndjson => json_io::read_json_path_bounded(path, true, row_limit),
    }
}

fn infer_column_preview(
    source_index: usize,
    header: &str,
    rows: &[Vec<String>],
) -> InferredColumnPreview {
    let mut non_empty: Vec<&str> = Vec::new();
    let mut sample_values: Vec<String> = Vec::new();
    let mut null_count = 0u64;

    for row in rows {
        let cell = row.get(source_index).map_or("", String::as_str);
        let trimmed = cell.trim();
        if trimmed.is_empty() {
            null_count += 1;
        } else {
            non_empty.push(trimmed);
            if sample_values.len() < MAX_COLUMN_SAMPLE_VALUES {
                sample_values.push(cell.to_owned());
            }
        }
    }

    if non_empty.is_empty() {
        return InferredColumnPreview {
            source_index,
            header: header.to_owned(),
            inferred_type: FieldType::Text,
            has_leading_zeros: false,
            ambiguous_date_format: false,
            suggested_date_format: None,
            sample_values,
            null_count,
        };
    }

    // Leading-zero protection: any token matching ^0[0-9]+$ forces FieldType::Text!
    if non_empty.iter().any(|v| has_leading_zero_number(v)) {
        return InferredColumnPreview {
            source_index,
            header: header.to_owned(),
            inferred_type: FieldType::Text,
            has_leading_zeros: true,
            ambiguous_date_format: false,
            suggested_date_format: None,
            sample_values,
            null_count,
        };
    }

    // Date detection & DD/MM/YYYY vs MM/DD/YYYY ambiguity detection.
    if let Some((suggested, ambiguous)) = infer_date_column(&non_empty) {
        return InferredColumnPreview {
            source_index,
            header: header.to_owned(),
            inferred_type: FieldType::Date,
            has_leading_zeros: false,
            ambiguous_date_format: ambiguous,
            suggested_date_format: Some(suggested),
            sample_values,
            null_count,
        };
    }

    let inferred_type = if non_empty.iter().all(|v| is_explicit_bool_literal(v)) {
        FieldType::Boolean
    } else if non_empty.iter().all(|v| v.parse::<i64>().is_ok()) {
        FieldType::Integer
    } else if non_empty
        .iter()
        .all(|v| parse_decimal_flexible(v).is_some())
    {
        FieldType::Decimal
    } else if non_empty
        .iter()
        .all(|v| v.parse::<f64>().is_ok_and(f64::is_finite))
    {
        FieldType::Float
    } else {
        FieldType::Text
    };

    InferredColumnPreview {
        source_index,
        header: header.to_owned(),
        inferred_type,
        has_leading_zeros: false,
        ambiguous_date_format: false,
        suggested_date_format: None,
        sample_values,
        null_count,
    }
}

/// Inspects a column of date tokens and determines an unambiguous [`DateFormatHint`] or flags
/// `DD/MM/YYYY` vs. `MM/DD/YYYY` ambiguity `(DateFormatHint::Auto, true)`.
pub(crate) fn infer_date_column(values: &[&str]) -> Option<(DateFormatHint, bool)> {
    if values.is_empty() {
        return None;
    }
    if values.iter().all(|v| v.parse::<IsoDate>().is_ok()) {
        return Some((DateFormatHint::IsoYmd, false));
    }
    if values
        .iter()
        .all(|v| parse_date_with_hint(v, DateFormatHint::DmyDot).is_some())
    {
        return Some((DateFormatHint::DmyDot, false));
    }
    if values.iter().all(|v| split_date_parts(v, '/').is_some()) {
        let all_dmy = values
            .iter()
            .all(|v| parse_date_with_hint(v, DateFormatHint::DmySlash).is_some());
        let all_mdy = values
            .iter()
            .all(|v| parse_date_with_hint(v, DateFormatHint::MdySlash).is_some());
        return match (all_dmy, all_mdy) {
            (true, true) => Some((DateFormatHint::Auto, true)),
            (true, false) => Some((DateFormatHint::DmySlash, false)),
            (false, true) => Some((DateFormatHint::MdySlash, false)),
            (false, false) => None,
        };
    }
    None
}

fn is_explicit_bool_literal(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "true" | "false" | "yes" | "no" | "ja" | "nein"
    )
}

/// Parses a raw imported string cell into a typed [`CellValue`] for `col`, canonicalizing
/// `MultiSelect` (sorted + deduplicated) and normalizing `Float(-0.0)` to `0.0`.
#[allow(clippy::too_many_lines)]
pub(crate) fn parse_cell_value(
    raw: &str,
    col: &ColumnDef,
    date_format: DateFormatHint,
) -> Result<CellValue, String> {
    if raw.is_empty() || (col.field_type != FieldType::Text && raw.trim().is_empty()) {
        return Ok(CellValue::Null);
    }
    let trimmed = raw.trim();

    match col.field_type {
        FieldType::Text => Ok(CellValue::Text(raw.to_owned())),
        FieldType::Integer => trimmed
            .parse::<i64>()
            .map(CellValue::Integer)
            .map_err(|_| format!("invalid integer `{trimmed}`")),
        FieldType::Decimal => {
            let dec = parse_decimal_flexible(trimmed)
                .ok_or_else(|| format!("invalid decimal `{trimmed}`"))?;
            let scaled = dec
                .to_scaled_i64(col.type_config.decimal_scale)
                .map_err(|e| format!("decimal `{trimmed}` out of scale/range: {e}"))?;
            Decimal::from_scaled_i64(scaled, col.type_config.decimal_scale)
                .map(CellValue::Decimal)
                .map_err(|e| e.to_string())
        }
        FieldType::Float => {
            let normalized = if trimmed.contains(',') && !trimmed.contains('.') {
                trimmed.replace(',', ".")
            } else {
                trimmed.to_owned()
            };
            match normalized.parse::<f64>() {
                Ok(f) if f.is_finite() => {
                    let canon = if f == 0.0 { 0.0 } else { f };
                    Ok(CellValue::Float(canon))
                }
                _ => Err(format!("invalid float `{trimmed}`")),
            }
        }
        FieldType::Boolean => match trimmed.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "ja" => Ok(CellValue::Boolean(true)),
            "false" | "0" | "no" | "nein" => Ok(CellValue::Boolean(false)),
            _ => Err(format!("invalid boolean `{trimmed}`")),
        },
        FieldType::Date => parse_date_with_hint(trimmed, date_format)
            .map(CellValue::Date)
            .ok_or_else(|| format!("invalid date `{trimmed}` for format `{date_format:?}`")),
        FieldType::DateTime => trimmed
            .parse::<i64>()
            .map(CellValue::DateTime)
            .map_err(|_| format!("invalid datetime timestamp `{trimmed}`")),
        FieldType::Duration => trimmed
            .parse::<i64>()
            .map(CellValue::Duration)
            .map_err(|_| format!("invalid duration ms `{trimmed}`")),
        FieldType::SingleSelect => resolve_select_option(trimmed, col)
            .map(CellValue::SingleSelect)
            .ok_or_else(|| format!("unknown select option `{trimmed}`")),
        FieldType::MultiSelect => {
            let tokens: Vec<String> = if trimmed.starts_with('[') {
                serde_json::from_str::<Vec<String>>(trimmed)
                    .map_err(|_| format!("invalid multi-select JSON `{trimmed}`"))?
            } else {
                trimmed
                    .split([';', ','])
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect()
            };
            let mut ids = Vec::with_capacity(tokens.len());
            for tok in &tokens {
                let id = resolve_select_option(tok, col)
                    .ok_or_else(|| format!("unknown multi-select option `{tok}`"))?;
                ids.push(id);
            }
            ids.sort();
            ids.dedup();
            Ok(CellValue::MultiSelect(ids))
        }
        FieldType::Attachment => {
            let tokens: Vec<String> = if trimmed.starts_with('[') {
                serde_json::from_str::<Vec<String>>(trimmed)
                    .map_err(|_| format!("invalid attachment list `{trimmed}`"))?
            } else {
                trimmed
                    .split([';', ','])
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect()
            };
            let mut hashes = Vec::with_capacity(tokens.len());
            for tok in &tokens {
                let h = tok
                    .parse::<BlobHash>()
                    .map_err(|_| format!("invalid BLAKE3 blob hash `{tok}`"))?;
                hashes.push(h);
            }
            Ok(CellValue::Attachments(hashes))
        }
        FieldType::Json => serde_json::from_str::<serde_json::Value>(trimmed)
            .map(CellValue::Json)
            .map_err(|e| format!("invalid JSON `{trimmed}`: {e}")),
        FieldType::Relation1ToN
        | FieldType::RelationManyToMany
        | FieldType::Formula
        | FieldType::Rollup => Err(format!(
            "cannot directly parse value for field type `{}`",
            col.field_type.as_tag()
        )),
    }
}

fn resolve_select_option(raw: &str, col: &ColumnDef) -> Option<String> {
    if let Some(opt) = col.type_config.select_options.iter().find(|o| o.id == raw) {
        return Some(opt.id.clone());
    }
    let lower = raw.to_lowercase();
    let mut matches = col
        .type_config
        .select_options
        .iter()
        .filter(|o| o.label.to_lowercase() == lower);
    let first = matches.next()?;
    if matches.next().is_none() {
        Some(first.id.clone())
    } else {
        None
    }
}

/// Validates strict 3-digit thousands grouping (e.g. `1,234` or `12,345,678`), rejecting
/// malformed groupings like `1.2.3` or `0,123`.
fn is_strict_thousands_grouped(int_part: &str, sep: char) -> bool {
    let mut groups = int_part.split(sep);
    let Some(first) = groups.next() else {
        return false;
    };
    if !(1..=3).contains(&first.len())
        || !first.bytes().all(|b| b.is_ascii_digit())
        || first.starts_with('0')
    {
        return false;
    }
    let mut count = 1usize;
    for grp in groups {
        if grp.len() != 3 || !grp.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        count += 1;
    }
    count >= 2
}

/// Parses canonical dot decimals (`1234.56`), US thousands+dot decimals (`1,234.56`),
/// EU thousands+comma decimals (`1.234,56`), and unambiguous single-comma decimals
/// (`12,50`, `0,125`). Rejects ambiguous `"1,234"` (1..=3 leading non-zero digits + 3 trailing
/// digits) and malformed groupings (`"1.2.3,45"`) so they are quarantined instead of silently
/// corrupted by 1,000x.
pub(crate) fn parse_decimal_flexible(raw: &str) -> Option<Decimal> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (sign, body) = if let Some(rest) = trimmed.strip_prefix('-') {
        ("-", rest)
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        ("", rest)
    } else {
        ("", trimmed)
    };
    if body.is_empty()
        || !body
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b',')
    {
        return None;
    }

    let dot_count = body.bytes().filter(|&b| b == b'.').count();
    let comma_count = body.bytes().filter(|&b| b == b',').count();

    match (dot_count, comma_count) {
        (0 | 1, 0) => format!("{sign}{body}").parse::<Decimal>().ok(),
        (_, 0) => {
            // Multiple dots: valid only as strict 3-digit thousands grouping (e.g. `1.234.567`).
            if is_strict_thousands_grouped(body, '.') {
                let clean = body.replace('.', "");
                format!("{sign}{clean}").parse::<Decimal>().ok()
            } else {
                None
            }
        }
        (0, 1) => {
            let (int_part, frac_part) = body.split_once(',')?;
            if int_part.is_empty() || frac_part.is_empty() {
                return None;
            }
            // Reject ambiguous `1,234` (1-3 non-zero leading digits + exact 3 digits after comma).
            if frac_part.len() == 3
                && (1..=3).contains(&int_part.len())
                && int_part != "0"
                && !int_part.starts_with('0')
            {
                return None;
            }
            format!("{sign}{int_part}.{frac_part}")
                .parse::<Decimal>()
                .ok()
        }
        (0, _) => {
            // Multiple commas: valid only as strict 3-digit thousands grouping (`1,234,567`).
            if is_strict_thousands_grouped(body, ',') {
                let clean = body.replace(',', "");
                format!("{sign}{clean}").parse::<Decimal>().ok()
            } else {
                None
            }
        }
        (_, _) => {
            let last_dot = body.rfind('.')?;
            let last_comma = body.rfind(',')?;
            if last_dot > last_comma {
                // US style: `1,234.56`
                if dot_count != 1 {
                    return None;
                }
                let (int_part, frac_part) = body.split_once('.')?;
                if frac_part.is_empty()
                    || !frac_part.bytes().all(|b| b.is_ascii_digit())
                    || !is_strict_thousands_grouped(int_part, ',')
                {
                    return None;
                }
                let clean_int = int_part.replace(',', "");
                format!("{sign}{clean_int}.{frac_part}")
                    .parse::<Decimal>()
                    .ok()
            } else {
                // European style: `1.234,56`
                if comma_count != 1 {
                    return None;
                }
                let (int_part, frac_part) = body.split_once(',')?;
                if frac_part.is_empty()
                    || !frac_part.bytes().all(|b| b.is_ascii_digit())
                    || !is_strict_thousands_grouped(int_part, '.')
                {
                    return None;
                }
                let clean_int = int_part.replace('.', "");
                format!("{sign}{clean_int}.{frac_part}")
                    .parse::<Decimal>()
                    .ok()
            }
        }
    }
}

pub(crate) fn canonical_key_component(val: &CellValue) -> Option<String> {
    if val.is_null() {
        return None;
    }
    let canonical = match val {
        CellValue::MultiSelect(ids) => {
            let mut sorted = ids.clone();
            sorted.sort();
            sorted.dedup();
            CellValue::MultiSelect(sorted)
        }
        CellValue::Float(f) if *f == 0.0 => CellValue::Float(0.0),
        other => other.clone(),
    };
    serde_json::to_string(&canonical).ok()
}

pub(crate) fn canonical_lookup_key(val: &CellValue) -> Option<String> {
    if val.is_null() {
        return None;
    }
    match val {
        CellValue::Text(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::to_string(&CellValue::Text(trimmed.to_owned())).ok()
            }
        }
        other => canonical_key_component(other),
    }
}

pub(crate) fn compute_upsert_key(
    values: &BTreeMap<ColumnId, CellValue>,
    key_cols: &[ColumnId],
) -> Option<Vec<String>> {
    if key_cols.is_empty() {
        return None;
    }
    let mut key = Vec::with_capacity(key_cols.len());
    for cid in key_cols {
        let val = values.get(cid)?;
        key.push(canonical_key_component(val)?);
    }
    Some(key)
}
