//! Locale-aware deterministic cell/aggregate formatting (zero `f64` precision loss for
//! `Decimal`!) and in-memory conditional formatting evaluation.

use serde::{Deserialize, Serialize};
use skra_model::{
    AggregateValue, CellValue, Decimal, FieldType, IsoDate, Locale, MAX_DECIMAL_SCALE,
    SemanticTone, TypeConfig,
};

pub use crate::format_eval::{evaluate_conditional_formats, evaluate_filter_in_memory};

/// Horizontal alignment hint for table cells and cards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellAlignment {
    /// Leading alignment (text, dates, badges).
    #[default]
    Start,
    /// Center alignment (booleans, icons).
    Center,
    /// Trailing alignment (numbers, exact decimals, currency, durations).
    End,
}

/// Resolved badge chip for `SingleSelect` / `MultiSelect` option values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedBadge {
    /// Stable select option identifier.
    pub id: String,
    /// Resolved user-facing option label.
    pub label: String,
    /// Optional semantic M3 color token name from [`skra_model::SelectOption::color_token`].
    #[serde(default)]
    pub color_token: Option<String>,
}

/// Platform-agnostic formatted representation of a single cell value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedCell {
    /// Display-ready text string formatted for the requested [`Locale`].
    pub text: String,
    /// Recommended horizontal alignment.
    pub alignment: CellAlignment,
    /// Resolved option badges (populated for `SingleSelect` / `MultiSelect`).
    #[serde(default)]
    pub badges: Vec<FormattedBadge>,
    /// `true` when the underlying cell value is [`CellValue::Null`].
    pub is_null: bool,
}

/// Resolved conditional formatting style for a row or cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ConditionalCellStyle {
    /// Material 3 semantic highlight tone.
    pub tone: SemanticTone,
    /// Whether text should be rendered bold.
    pub bold: bool,
}

/// Formats a typed [`CellValue`] deterministically for `locale` using `field_type` and `config`.
///
/// Exact [`Decimal`] values are formatted directly from their `i128` mantissa and scale
/// with zero IEEE-754 floating-point conversion.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn format_cell_value(
    value: &CellValue,
    field_type: FieldType,
    config: &TypeConfig,
    locale: Locale,
) -> FormattedCell {
    let default_alignment = alignment_for_field_type(field_type);
    match value {
        CellValue::Null => FormattedCell {
            text: String::new(),
            alignment: default_alignment,
            badges: Vec::new(),
            is_null: true,
        },
        CellValue::Text(s) => FormattedCell {
            text: s.clone(),
            alignment: CellAlignment::Start,
            badges: Vec::new(),
            is_null: false,
        },
        CellValue::Integer(n) => FormattedCell {
            text: format_integer(*n, locale),
            alignment: CellAlignment::End,
            badges: Vec::new(),
            is_null: false,
        },
        CellValue::Decimal(dec) => {
            let text = match config.currency_code.as_deref() {
                Some("%") => format_percent(*dec, locale),
                Some(code) if !code.trim().is_empty() => format_currency(*dec, code, locale),
                _ => format_decimal(*dec, locale),
            };
            FormattedCell {
                text,
                alignment: CellAlignment::End,
                badges: Vec::new(),
                is_null: false,
            }
        }
        CellValue::Float(f) => FormattedCell {
            text: format_float(*f, locale),
            alignment: CellAlignment::End,
            badges: Vec::new(),
            is_null: false,
        },
        CellValue::Boolean(b) => FormattedCell {
            text: format_boolean(*b, locale).to_owned(),
            alignment: CellAlignment::Center,
            badges: Vec::new(),
            is_null: false,
        },
        CellValue::Date(d) => FormattedCell {
            text: format_date(*d, locale),
            alignment: CellAlignment::Start,
            badges: Vec::new(),
            is_null: false,
        },
        CellValue::DateTime(ms) => FormattedCell {
            text: format_datetime_utc(*ms, locale),
            alignment: CellAlignment::Start,
            badges: Vec::new(),
            is_null: false,
        },
        CellValue::Duration(ms) => FormattedCell {
            text: format_duration(*ms),
            alignment: CellAlignment::End,
            badges: Vec::new(),
            is_null: false,
        },
        CellValue::SingleSelect(opt_id) => {
            let badge = resolve_select_badge(opt_id, config);
            let text = badge.label.clone();
            FormattedCell {
                text,
                alignment: CellAlignment::Start,
                badges: vec![badge],
                is_null: false,
            }
        }
        CellValue::MultiSelect(opt_ids) => {
            let badges: Vec<FormattedBadge> = opt_ids
                .iter()
                .map(|id| resolve_select_badge(id, config))
                .collect();
            let text = badges
                .iter()
                .map(|b| b.label.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            FormattedCell {
                text,
                alignment: CellAlignment::Start,
                badges,
                is_null: false,
            }
        }
        CellValue::Relation(rid) => FormattedCell {
            text: rid.to_string(),
            alignment: CellAlignment::Start,
            badges: Vec::new(),
            is_null: false,
        },
        CellValue::Attachments(hashes) => FormattedCell {
            text: format_attachment_count(hashes.len(), locale),
            alignment: CellAlignment::Start,
            badges: Vec::new(),
            is_null: false,
        },
        CellValue::Json(v) => FormattedCell {
            text: v.to_string(),
            alignment: CellAlignment::Start,
            badges: Vec::new(),
            is_null: false,
        },
    }
}

/// Formats an [`AggregateValue`] for KPI tiles, summary footers, and chart tooltips.
#[must_use]
pub fn format_aggregate_value(
    value: &AggregateValue,
    config: Option<&TypeConfig>,
    locale: Locale,
) -> String {
    match value {
        AggregateValue::Null => "—".to_owned(),
        AggregateValue::Count(n) => format_u128_grouped(u128::from(*n), locale),
        AggregateValue::Integer(n) => format_i128_grouped(*n, locale),
        AggregateValue::Decimal(dec) => match config.and_then(|c| c.currency_code.as_deref()) {
            Some("%") => format_percent(*dec, locale),
            Some(code) if !code.trim().is_empty() => format_currency(*dec, code, locale),
            _ => format_decimal(*dec, locale),
        },
        AggregateValue::Float(f) => format_float(*f, locale),
        AggregateValue::Date(d) => format_date(*d, locale),
        AggregateValue::DateTime(ms) => format_datetime_utc(*ms, locale),
        AggregateValue::Duration(ms) => format_duration(*ms),
        AggregateValue::Text(s) => s.clone(),
        AggregateValue::List(items) => {
            let empty_cfg = TypeConfig::default();
            items
                .iter()
                .map(|c| format_cell_value(c, FieldType::Text, &empty_cfg, locale).text)
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

/// Formats an exact [`Decimal`] directly from its integer mantissa and scale with locale grouping.
#[must_use]
pub fn format_decimal(dec: Decimal, locale: Locale) -> String {
    format_decimal_unsigned_parts(dec.mantissa(), dec.scale(), locale)
}

/// Formats an exact [`Decimal`] as a currency amount using `currency_code` (e.g., `"USD"`, `"EUR"`).
#[must_use]
pub fn format_currency(dec: Decimal, currency_code: &str, locale: Locale) -> String {
    let display_dec = if dec.scale() < 2 {
        dec.rescale_exact(2).unwrap_or(dec)
    } else {
        dec
    };
    let negative = display_dec.mantissa() < 0;
    let abs_dec = Decimal::new(
        display_dec
            .mantissa()
            .unsigned_abs()
            .try_into()
            .unwrap_or(i128::MAX),
        display_dec.scale(),
    )
    .unwrap_or(display_dec);
    let num = if negative && display_dec.mantissa() == i128::MIN {
        format_decimal_abs_u128(
            display_dec.mantissa().unsigned_abs(),
            display_dec.scale(),
            locale,
        )
    } else {
        format_decimal(abs_dec, locale)
    };
    let sign = if negative { "-" } else { "" };
    let code = currency_code.trim();
    match (locale, code) {
        (Locale::En, "USD") => format!("{sign}${num}"),
        (Locale::En, "EUR") => format!("{sign}€{num}"),
        (Locale::En, "GBP") => format!("{sign}£{num}"),
        (Locale::En, other) => format!("{sign}{other} {num}"),
        (Locale::De, "EUR") => format!("{sign}{num} €"),
        (Locale::De, "USD") => format!("{sign}{num} $"),
        (Locale::De, "GBP") => format!("{sign}{num} £"),
        (Locale::De, other) => format!("{sign}{num} {other}"),
    }
}

/// Formats an exact [`Decimal`] as a percentage (`12.5%` in `En`, `12,5 %` in `De`).
#[must_use]
pub fn format_percent(dec: Decimal, locale: Locale) -> String {
    let num = format_decimal(dec, locale);
    match locale {
        Locale::En => format!("{num}%"),
        Locale::De => format!("{num} %"),
    }
}

/// Formats a 64-bit signed integer with locale thousands grouping (`1,234` vs `1.234`).
#[must_use]
pub fn format_integer(value: i64, locale: Locale) -> String {
    format_i128_grouped(i128::from(value), locale)
}

/// Formats a finite `f64` cleanly with locale grouping and decimal separator.
#[must_use]
pub fn format_float(value: f64, locale: Locale) -> String {
    if !value.is_finite() {
        return String::new();
    }
    let normalized = if value == 0.0 { 0.0 } else { value };
    let raw = format!("{normalized:.6}");
    let trimmed = if raw.contains('.') {
        raw.trim_end_matches('0').trim_end_matches('.')
    } else {
        raw.as_str()
    };
    let (sign, rest) = trimmed
        .strip_prefix('-')
        .map_or(("", trimmed), |r| ("-", r));
    let sign = if rest == "0" { "" } else { sign };
    let dec_sep = decimal_separator(locale);
    if let Some((int_part, frac_part)) = rest.split_once('.') {
        let grouped = group_digits(int_part, thousands_separator(locale));
        format!("{sign}{grouped}{dec_sep}{frac_part}")
    } else {
        let grouped = group_digits(rest, thousands_separator(locale));
        format!("{sign}{grouped}")
    }
}

/// Formats a calendar [`IsoDate`] (`Dec 30, 2026` in `En`, `30.12.2026` in `De`).
#[must_use]
pub fn format_date(date: IsoDate, locale: Locale) -> String {
    match locale {
        Locale::En => {
            let month = match date.month() {
                1 => "Jan",
                2 => "Feb",
                3 => "Mar",
                4 => "Apr",
                5 => "May",
                6 => "Jun",
                7 => "Jul",
                8 => "Aug",
                9 => "Sep",
                10 => "Oct",
                11 => "Nov",
                12 => "Dec",
                _ => "???",
            };
            format!("{month} {}, {:04}", date.day(), date.year())
        }
        Locale::De => format!("{:02}.{:02}.{:04}", date.day(), date.month(), date.year()),
    }
}

/// Formats a UTC millisecond timestamp cleanly (`Dec 30, 2026 14:05 UTC` / `30.12.2026 14:05 UTC`).
#[must_use]
pub fn format_datetime_utc(utc_ms: i64, locale: Locale) -> String {
    const MS_PER_DAY: i64 = 86_400_000;
    const MS_PER_HOUR: i64 = 3_600_000;
    const MS_PER_MIN: i64 = 60_000;

    let days = utc_ms.div_euclid(MS_PER_DAY);
    let rem_ms = utc_ms.rem_euclid(MS_PER_DAY);
    let hours = rem_ms / MS_PER_HOUR;
    let minutes = (rem_ms % MS_PER_HOUR) / MS_PER_MIN;

    let date_str = i32::try_from(days)
        .ok()
        .and_then(|d| IsoDate::from_days_since_epoch(d).ok())
        .map_or_else(|| utc_ms.to_string(), |d| format_date(d, locale));
    format!("{date_str} {hours:02}:{minutes:02} UTC")
}

/// Formats a signed millisecond duration into a compact human-readable string (e.g. `1h 30m 05s`).
#[must_use]
pub fn format_duration(duration_ms: i64) -> String {
    let negative = duration_ms < 0;
    let abs = duration_ms.unsigned_abs();
    let sign = if negative { "-" } else { "" };

    if abs < 1_000 {
        return format!("{sign}{abs}ms");
    }
    let total_secs = abs / 1_000;
    let hours = total_secs / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    let seconds = total_secs % 60;

    if hours > 0 {
        if seconds > 0 {
            format!("{sign}{hours}h {minutes:02}m {seconds:02}s")
        } else if minutes > 0 {
            format!("{sign}{hours}h {minutes:02}m")
        } else {
            format!("{sign}{hours}h")
        }
    } else if minutes > 0 {
        if seconds > 0 {
            format!("{sign}{minutes}m {seconds:02}s")
        } else {
            format!("{sign}{minutes}m")
        }
    } else {
        format!("{sign}{seconds}s")
    }
}

/// Formats a boolean value (`Yes`/`No` in `En`, `Ja`/`Nein` in `De`).
#[must_use]
pub const fn format_boolean(value: bool, locale: Locale) -> &'static str {
    match (locale, value) {
        (Locale::En, true) => "Yes",
        (Locale::En, false) => "No",
        (Locale::De, true) => "Ja",
        (Locale::De, false) => "Nein",
    }
}

const fn alignment_for_field_type(ft: FieldType) -> CellAlignment {
    match ft {
        FieldType::Integer | FieldType::Decimal | FieldType::Float | FieldType::Duration => {
            CellAlignment::End
        }
        FieldType::Boolean => CellAlignment::Center,
        _ => CellAlignment::Start,
    }
}

fn resolve_select_badge(opt_id: &str, config: &TypeConfig) -> FormattedBadge {
    if let Some(opt) = config.select_options.iter().find(|o| o.id == opt_id) {
        FormattedBadge {
            id: opt.id.clone(),
            label: opt.label.clone(),
            color_token: opt.color_token.clone(),
        }
    } else {
        FormattedBadge {
            id: opt_id.to_owned(),
            label: opt_id.to_owned(),
            color_token: None,
        }
    }
}

fn format_attachment_count(count: usize, locale: Locale) -> String {
    match (locale, count) {
        (Locale::En, 1) => "1 file".to_owned(),
        (Locale::En, n) => format!("{n} files"),
        (Locale::De, 1) => "1 Datei".to_owned(),
        (Locale::De, n) => format!("{n} Dateien"),
    }
}

const fn thousands_separator(locale: Locale) -> char {
    match locale {
        Locale::En => ',',
        Locale::De => '.',
    }
}

const fn decimal_separator(locale: Locale) -> char {
    match locale {
        Locale::En => '.',
        Locale::De => ',',
    }
}

fn group_digits(digits: &str, sep: char) -> String {
    let len = digits.len();
    if len <= 3 {
        return digits.to_owned();
    }
    let mut out = String::with_capacity(len + len / 3);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(ch);
    }
    out
}

fn format_u128_grouped(val: u128, locale: Locale) -> String {
    group_digits(&val.to_string(), thousands_separator(locale))
}

fn format_i128_grouped(val: i128, locale: Locale) -> String {
    let neg = val < 0;
    let grouped = format_u128_grouped(val.unsigned_abs(), locale);
    if neg { format!("-{grouped}") } else { grouped }
}

fn format_decimal_unsigned_parts(mantissa: i128, scale: u8, locale: Locale) -> String {
    let neg = mantissa < 0;
    let abs_str = format_decimal_abs_u128(mantissa.unsigned_abs(), scale, locale);
    if neg { format!("-{abs_str}") } else { abs_str }
}

fn format_decimal_abs_u128(abs: u128, scale: u8, locale: Locale) -> String {
    let clamped_scale = scale.min(MAX_DECIMAL_SCALE);
    if clamped_scale == 0 {
        return format_u128_grouped(abs, locale);
    }
    let divisor = 10_u128.pow(u32::from(clamped_scale));
    let int_part = abs / divisor;
    let frac_part = abs % divisor;
    let grouped_int = format_u128_grouped(int_part, locale);
    let width = usize::from(clamped_scale);
    let sep = decimal_separator(locale);
    format!("{grouped_int}{sep}{frac_part:0width$}")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use skra_model::{
        ApiName, CmpOp, ColumnConstraints, ColumnDef, ColumnId, ColumnRef, ConditionalFormatRule,
        DisplayName, FilterExpr, FilterValue, Predicate, QueryContext, Record, RecordId,
        SelectOption, TableId,
    };

    use super::*;

    #[test]
    fn formats_exact_decimals_currency_percent_and_integers_in_en_and_de()
    -> Result<(), Box<dyn std::error::Error>> {
        let dec: Decimal = "1234567.89".parse()?;
        assert_eq!(format_decimal(dec, Locale::En), "1,234,567.89");
        assert_eq!(format_decimal(dec, Locale::De), "1.234.567,89");

        // Exact precision with 6 fractional digits (no f64 rounding drift).
        let precise: Decimal = "9007199254740993.123456".parse()?;
        assert_eq!(
            format_decimal(precise, Locale::En),
            "9,007,199,254,740,993.123456"
        );
        assert_eq!(
            format_decimal(precise, Locale::De),
            "9.007.199.254.740.993,123456"
        );

        let cur: Decimal = "1234.56".parse()?;
        assert_eq!(format_currency(cur, "USD", Locale::En), "$1,234.56");
        assert_eq!(format_currency(cur, "EUR", Locale::De), "1.234,56 €");
        assert_eq!(format_currency(cur, "CHF", Locale::De), "1.234,56 CHF");

        let neg_cur: Decimal = "-42.50".parse()?;
        assert_eq!(format_currency(neg_cur, "USD", Locale::En), "-$42.50");
        assert_eq!(format_currency(neg_cur, "EUR", Locale::De), "-42,50 €");

        let pct: Decimal = "12.5".parse()?;
        assert_eq!(format_percent(pct, Locale::En), "12.5%");
        assert_eq!(format_percent(pct, Locale::De), "12,5 %");

        assert_eq!(format_integer(1_234_567, Locale::En), "1,234,567");
        assert_eq!(format_integer(-1_234_567, Locale::De), "-1.234.567");
        assert_eq!(
            format_integer(i64::MIN, Locale::En),
            "-9,223,372,036,854,775,808"
        );
        // F-028: tiny negative values rounding to zero must normalize `-0` -> `0`.
        assert_eq!(format_float(-0.0, Locale::En), "0");
        assert_eq!(format_float(-1e-9, Locale::En), "0");
        assert_eq!(format_float(-1e-9, Locale::De), "0");
        Ok(())
    }

    #[test]
    fn formats_dates_booleans_selects_durations_and_nulls() -> Result<(), Box<dyn std::error::Error>>
    {
        let d: IsoDate = "2026-12-30".parse()?;
        assert_eq!(format_date(d, Locale::En), "Dec 30, 2026");
        assert_eq!(format_date(d, Locale::De), "30.12.2026");

        // 2026-12-30 14:05:00 UTC
        let ms = d.to_utc_day_start_ms(0) + 14 * 3_600_000 + 5 * 60_000;
        assert_eq!(
            format_datetime_utc(ms, Locale::En),
            "Dec 30, 2026 14:05 UTC"
        );
        assert_eq!(format_datetime_utc(ms, Locale::De), "30.12.2026 14:05 UTC");

        assert_eq!(format_duration(5_405_000), "1h 30m 05s");
        assert_eq!(format_duration(-250), "-250ms");

        assert_eq!(format_boolean(true, Locale::En), "Yes");
        assert_eq!(format_boolean(false, Locale::En), "No");
        assert_eq!(format_boolean(true, Locale::De), "Ja");
        assert_eq!(format_boolean(false, Locale::De), "Nein");

        let cfg = TypeConfig {
            select_options: vec![
                SelectOption {
                    id: "opt_open".to_owned(),
                    label: "Open".to_owned(),
                    color_token: Some("warning".to_owned()),
                },
                SelectOption {
                    id: "opt_paid".to_owned(),
                    label: "Paid".to_owned(),
                    color_token: Some("success".to_owned()),
                },
            ],
            ..TypeConfig::default()
        };
        let cell = format_cell_value(
            &CellValue::SingleSelect("opt_paid".to_owned()),
            FieldType::SingleSelect,
            &cfg,
            Locale::En,
        );
        assert_eq!(cell.text, "Paid");
        assert_eq!(cell.badges.len(), 1);
        assert_eq!(cell.badges[0].color_token.as_deref(), Some("success"));

        let null_cell = format_cell_value(&CellValue::Null, FieldType::Decimal, &cfg, Locale::En);
        assert!(null_cell.is_null);
        assert_eq!(null_cell.alignment, CellAlignment::End);
        Ok(())
    }

    #[test]
    fn evaluates_conditional_formatting_rules_in_memory() -> Result<(), Box<dyn std::error::Error>>
    {
        let tid = TableId::new_v7();
        let cid_amount = ColumnId::new_v7();
        let cid_status = ColumnId::new_v7();
        let cols = vec![
            ColumnDef {
                id: cid_amount,
                table_id: tid,
                physical_name: cid_amount.physical_name(),
                api_name: ApiName::new("amount")?,
                display_name: DisplayName::new("Amount")?,
                field_type: FieldType::Decimal,
                type_config: TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 0,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
            ColumnDef {
                id: cid_status,
                table_id: tid,
                physical_name: cid_status.physical_name(),
                api_name: ApiName::new("status")?,
                display_name: DisplayName::new("Status")?,
                field_type: FieldType::SingleSelect,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 1,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
        ];

        let mut values = BTreeMap::new();
        values.insert(cid_amount, CellValue::Decimal("1500.00".parse()?));
        values.insert(cid_status, CellValue::SingleSelect("overdue".to_owned()));
        let rec = Record {
            id: RecordId::new_v7(),
            table_id: tid,
            created_at: 0,
            updated_at: 0,
            deleted_at: None,
            values,
        };

        let rules = vec![
            ConditionalFormatRule {
                id: "row-overdue".to_owned(),
                filter: FilterExpr::Predicate(Predicate::SelectEq {
                    column: cid_status,
                    option_id: "overdue".to_owned(),
                }),
                target_column: None,
                tone: SemanticTone::Error,
                bold: false,
            },
            ConditionalFormatRule {
                id: "high-amount".to_owned(),
                filter: FilterExpr::Predicate(Predicate::Compare {
                    column: ColumnRef::User(cid_amount),
                    op: CmpOp::Gte,
                    value: FilterValue::Decimal("1000.00".parse()?),
                }),
                target_column: Some(cid_amount),
                tone: SemanticTone::Warning,
                bold: true,
            },
        ];

        let ctx = QueryContext::new(0, "2026-12-30".parse()?, 0, Locale::En);
        let row_style = evaluate_conditional_formats(&rec, &cols, &rules, None, &ctx);
        assert_eq!(row_style.tone, SemanticTone::Error);
        assert!(!row_style.bold);

        let amount_style =
            evaluate_conditional_formats(&rec, &cols, &rules, Some(cid_amount), &ctx);
        assert_eq!(amount_style.tone, SemanticTone::Warning);
        assert!(amount_style.bold);
        Ok(())
    }
}
