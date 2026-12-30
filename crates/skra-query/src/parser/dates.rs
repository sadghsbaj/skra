//! Deterministic EN/DE smart-date, relative phrase, offset, and calendar range parsing.

use skra_model::{
    CmpOp, ColumnRef, FieldType, FilterExpr, FilterValue, IsoDate, Predicate, QueryContext,
    RelativeDateSpec, Weekday,
};

use super::criteria::parse_cmp_prefix;
use super::lexer::unquote;
use super::{ParseHint, ResolvedChip};
use crate::compiler::resolve_date_range;

fn split_date_range(trimmed: &str) -> Option<(&str, &str)> {
    // Handle German `DD.MM...DD.MM.` where the left short date ends with `.` before `..`.
    if let Some(idx) = trimmed.find("...") {
        return Some((&trimmed[..=idx], &trimmed[idx + 3..]));
    }
    trimmed.split_once("..")
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn parse_date_criterion(
    col_ref: ColumnRef,
    field_type: FieldType,
    trimmed: &str,
    val_start: usize,
    val_end: usize,
    ctx: &QueryContext,
    chips: &mut Vec<ResolvedChip>,
    hints: &mut Vec<ParseHint>,
) -> Option<FilterExpr> {
    let trimmed = unquote(trimmed).trim();

    // Date range `start..end` (e.g., `heute..+7d`, `2026-01-01..2026-12-31`, `01.03...31.03.`).
    if let Some((lo_s, hi_s)) = split_date_range(trimmed) {
        let lo = if lo_s.trim().is_empty() {
            None
        } else {
            Some(parse_single_date_expr(unquote(lo_s.trim()), ctx).map(|(s, _)| s))
        };
        let hi = if hi_s.trim().is_empty() {
            None
        } else {
            Some(parse_single_date_expr(unquote(hi_s.trim()), ctx).map(|(_, e)| e))
        };
        match (lo, hi) {
            (Some(Some(s)), Some(Some(e))) if s <= e => {
                chips.push(ResolvedChip {
                    start: val_start,
                    end: val_end,
                    label: "date".to_owned(),
                    canonical_value: format!("{s}..{e}"),
                });
                return Some(FilterExpr::Predicate(Predicate::RelativeDate {
                    column: col_ref,
                    range: RelativeDateSpec::DateRange { start: s, end: e },
                }));
            }
            (Some(Some(s)), None) => {
                return Some(date_cmp_expr(col_ref, field_type, CmpOp::Gte, s, ctx));
            }
            (None, Some(Some(e))) => {
                return Some(date_cmp_expr(col_ref, field_type, CmpOp::Lte, e, ctx));
            }
            _ => {
                hints.push(ParseHint::InvalidValueForType {
                    start: val_start,
                    end: val_end,
                    expected: field_type.as_tag().to_owned(),
                    raw: trimmed.to_owned(),
                });
                return None;
            }
        }
    }

    // Comparison operator (`<heute`, `>=2026-01-01`, `>="diese woche"`, `!=this week`).
    if let Some((op, rest)) = parse_cmp_prefix(trimmed) {
        let inner = unquote(rest.trim()).trim();
        if let Some((start, end)) = parse_single_date_expr(inner, ctx) {
            if start != end && matches!(op, CmpOp::Eq | CmpOp::Ne) {
                chips.push(ResolvedChip {
                    start: val_start,
                    end: val_end,
                    label: "date".to_owned(),
                    canonical_value: format!("{start}..{end}"),
                });
                let range_pred = FilterExpr::Predicate(Predicate::RelativeDate {
                    column: col_ref,
                    range: RelativeDateSpec::DateRange { start, end },
                });
                return Some(if op == CmpOp::Ne {
                    FilterExpr::Not(Box::new(range_pred))
                } else {
                    range_pred
                });
            }
            let boundary = match op {
                CmpOp::Gt | CmpOp::Lte => end,
                _ => start,
            };
            chips.push(ResolvedChip {
                start: val_start,
                end: val_end,
                label: "date".to_owned(),
                canonical_value: format!("{op:?} {boundary}"),
            });
            return Some(date_cmp_expr(col_ref, field_type, op, boundary, ctx));
        }
        hints.push(ParseHint::InvalidValueForType {
            start: val_start,
            end: val_end,
            expected: field_type.as_tag().to_owned(),
            raw: trimmed.to_owned(),
        });
        return None;
    }

    // Direct date or relative phrase (`heute`, `diese woche`, `next 7 days`, `29.12.2026`).
    if let Some(spec) = parse_relative_date_phrase(&trimmed.to_lowercase(), ctx) {
        let Ok((s, e)) = resolve_date_range(spec, ctx) else {
            hints.push(ParseHint::InvalidValueForType {
                start: val_start,
                end: val_end,
                expected: field_type.as_tag().to_owned(),
                raw: trimmed.to_owned(),
            });
            return None;
        };
        chips.push(ResolvedChip {
            start: val_start,
            end: val_end,
            label: "date".to_owned(),
            canonical_value: if s == e {
                s.to_string()
            } else {
                format!("{s}..{e}")
            },
        });
        return Some(FilterExpr::Predicate(Predicate::RelativeDate {
            column: col_ref,
            range: spec,
        }));
    }

    if let Some((s, e)) = parse_single_date_expr(trimmed, ctx) {
        chips.push(ResolvedChip {
            start: val_start,
            end: val_end,
            label: "date".to_owned(),
            canonical_value: if s == e {
                s.to_string()
            } else {
                format!("{s}..{e}")
            },
        });
        return Some(FilterExpr::Predicate(Predicate::RelativeDate {
            column: col_ref,
            range: RelativeDateSpec::DateRange { start: s, end: e },
        }));
    }

    hints.push(ParseHint::InvalidValueForType {
        start: val_start,
        end: val_end,
        expected: field_type.as_tag().to_owned(),
        raw: trimmed.to_owned(),
    });
    None
}

fn date_cmp_expr(
    col_ref: ColumnRef,
    field_type: FieldType,
    op: CmpOp,
    date: IsoDate,
    ctx: &QueryContext,
) -> FilterExpr {
    if field_type == FieldType::Date {
        FilterExpr::Predicate(Predicate::Compare {
            column: col_ref,
            op,
            value: FilterValue::Date(date),
        })
    } else {
        // DateTime / system timestamps: map day boundary cleanly into UTC ms.
        let (eff_op, ms) = match op {
            CmpOp::Lt => (CmpOp::Lt, date.to_utc_day_start_ms(ctx.utc_offset_minutes)),
            CmpOp::Lte => (
                CmpOp::Lt,
                date.to_utc_day_end_exclusive_ms(ctx.utc_offset_minutes),
            ),
            CmpOp::Gt => (
                CmpOp::Gte,
                date.to_utc_day_end_exclusive_ms(ctx.utc_offset_minutes),
            ),
            CmpOp::Gte => (CmpOp::Gte, date.to_utc_day_start_ms(ctx.utc_offset_minutes)),
            CmpOp::Eq => {
                return FilterExpr::Predicate(Predicate::RelativeDate {
                    column: col_ref,
                    range: RelativeDateSpec::ExactDate { date },
                });
            }
            CmpOp::Ne => {
                return FilterExpr::Not(Box::new(FilterExpr::Predicate(Predicate::RelativeDate {
                    column: col_ref,
                    range: RelativeDateSpec::ExactDate { date },
                })));
            }
        };
        FilterExpr::Predicate(Predicate::Compare {
            column: col_ref,
            op: eff_op,
            value: FilterValue::DateTime(ms),
        })
    }
}

/// Parses a standalone EN/DE smart-date expression or range (e.g. `"heute"`, `"diese woche"`,
/// `"next 7 days"`, `"heute..+7d"`, `"30.12.2026"`, `"2026-12-30"`) into an inclusive
/// `(start, end)` calendar date span.
#[must_use]
pub fn parse_smart_date(raw: &str, ctx: &QueryContext) -> Option<(IsoDate, IsoDate)> {
    let trimmed = unquote(raw.trim()).trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((lo_s, hi_s)) = split_date_range(trimmed) {
        let lo = parse_single_date_expr(unquote(lo_s.trim()).trim(), ctx)?;
        let hi = parse_single_date_expr(unquote(hi_s.trim()).trim(), ctx)?;
        if lo.0 <= hi.1 {
            return Some((lo.0, hi.1));
        }
        return None;
    }
    parse_single_date_expr(trimmed, ctx)
}

fn parse_single_date_expr(raw: &str, ctx: &QueryContext) -> Option<(IsoDate, IsoDate)> {
    let lower = raw.trim().to_lowercase();
    if let Some(spec) = parse_relative_date_phrase(&lower, ctx) {
        return resolve_date_range(spec, ctx).ok();
    }
    // Offset syntax: `today+7d`, `heute+7t`, `heute-2w`, `+7d`, `-1m`.
    if let Some(d) = parse_offset_date(&lower, ctx.local_today) {
        return Some((d, d));
    }
    // Explicit calendar date: ISO `YYYY-MM-DD`, DE `DD.MM.YYYY` / `DD.MM.`, EN `MM/DD/YYYY` / `MM/DD`.
    if let Ok(d) = raw.trim().parse::<IsoDate>() {
        return Some((d, d));
    }
    if let Some(d) = parse_locale_calendar_date(raw.trim(), ctx) {
        return Some((d, d));
    }
    None
}

/// Parses known EN/DE relative date phrases (`today`, `heute`, `diese woche`, `next 7 days`,
/// `in 3 wochen`, `nächster montag`, `next friday`, etc.).
pub(super) fn parse_relative_date_phrase(
    lower: &str,
    ctx: &QueryContext,
) -> Option<RelativeDateSpec> {
    match lower {
        "today" | "heute" => return Some(RelativeDateSpec::Today),
        "yesterday" | "gestern" => return Some(RelativeDateSpec::Yesterday),
        "tomorrow" | "morgen" => return Some(RelativeDateSpec::Tomorrow),
        "this week" | "diese woche" => return Some(RelativeDateSpec::ThisWeek),
        "next week" | "nächste woche" | "naechste woche" => {
            return Some(RelativeDateSpec::NextWeek);
        }
        "last week" | "letzte woche" => return Some(RelativeDateSpec::LastWeek),
        "this month" | "dieser monat" | "diesen monat" => {
            return Some(RelativeDateSpec::ThisMonth);
        }
        "next month" | "nächster monat" | "naechster monat" | "nächsten monat" => {
            return Some(RelativeDateSpec::NextMonth);
        }
        "last month" | "letzter monat" | "letzten monat" => {
            return Some(RelativeDateSpec::LastMonth);
        }
        "this year" | "dieses jahr" => return Some(RelativeDateSpec::ThisYear),
        "next year" | "nächstes jahr" | "naechstes jahr" => {
            return Some(RelativeDateSpec::NextYear);
        }
        "last year" | "letztes jahr" => return Some(RelativeDateSpec::LastYear),
        _ => {}
    }

    let parts: Vec<&str> = lower.split_whitespace().collect();
    if parts.len() == 3 {
        let count: u32 = parts[1].parse().ok()?;
        let is_next = matches!(parts[0], "next" | "nächste" | "naechste" | "nächsten");
        let is_last = matches!(parts[0], "last" | "letzte" | "letzten");
        let is_in = parts[0] == "in";

        if (is_next || is_last) && matches!(parts[2], "day" | "days" | "tag" | "tage" | "tagen") {
            return Some(if is_next {
                RelativeDateSpec::NextDays { days: count }
            } else {
                RelativeDateSpec::LastDays { days: count }
            });
        }
        if is_in {
            let n = i32::try_from(count).ok()?;
            let date = match parts[2] {
                "day" | "days" | "tag" | "tage" | "tagen" => ctx.local_today.add_days(n).ok()?,
                "week" | "weeks" | "woche" | "wochen" => {
                    ctx.local_today.add_days(n.checked_mul(7)?).ok()?
                }
                "month" | "months" | "monat" | "monate" | "monaten" => {
                    ctx.local_today.add_months(n).ok()?
                }
                _ => return None,
            };
            return Some(RelativeDateSpec::ExactDate { date });
        }
    }

    // `next monday` / `nächster montag` / `next fri`.
    if parts.len() == 2 && matches!(parts[0], "next" | "nächster" | "naechster" | "nächsten") {
        let target_wd = parse_weekday(parts[1])?;
        let cur = ctx.local_today.weekday().num_days_from_monday();
        let tgt = target_wd.num_days_from_monday();
        let mut delta = (tgt - cur).rem_euclid(7);
        if delta == 0 {
            delta = 7;
        }
        let date = ctx.local_today.add_days(delta).ok()?;
        return Some(RelativeDateSpec::ExactDate { date });
    }

    None
}

fn parse_weekday(word: &str) -> Option<Weekday> {
    match word {
        "mon" | "monday" | "mo" | "montag" => Some(Weekday::Mon),
        "tue" | "tuesday" | "di" | "dienstag" => Some(Weekday::Tue),
        "wed" | "wednesday" | "mi" | "mittwoch" => Some(Weekday::Wed),
        "thu" | "thursday" | "do" | "donnerstag" => Some(Weekday::Thu),
        "fri" | "friday" | "fr" | "freitag" => Some(Weekday::Fri),
        "sat" | "saturday" | "sa" | "samstag" => Some(Weekday::Sat),
        "sun" | "sunday" | "so" | "sonntag" => Some(Weekday::Sun),
        _ => None,
    }
}

fn parse_offset_date(lower: &str, today: IsoDate) -> Option<IsoDate> {
    let rest = lower
        .strip_prefix("today")
        .or_else(|| lower.strip_prefix("heute"))
        .unwrap_or(lower);
    let (sign, body) = if let Some(r) = rest.strip_prefix('+') {
        (1i32, r)
    } else {
        let r = rest.strip_prefix('-')?;
        (-1i32, r)
    };
    if body.len() < 2 {
        return None;
    }
    let unit = body.chars().last()?;
    let num_str = &body[..body.len() - unit.len_utf8()];
    let count: i32 = num_str.parse().ok()?;
    let delta = sign.checked_mul(count)?;
    match unit {
        'd' | 't' => today.add_days(delta).ok(),
        'w' => today.add_days(delta.checked_mul(7)?).ok(),
        'm' => today.add_months(delta).ok(),
        'y' | 'j' => today.add_months(delta.checked_mul(12)?).ok(),
        _ => None,
    }
}

fn parse_locale_calendar_date(s: &str, ctx: &QueryContext) -> Option<IsoDate> {
    // German `DD.MM.YYYY` or `DD.MM.`
    if s.contains('.') {
        let trimmed = s.trim_end_matches('.');
        let parts: Vec<&str> = trimmed.split('.').collect();
        match parts.as_slice() {
            [d, m, y] => {
                if y.len() != 4 {
                    return None;
                }
                let day: u8 = d.parse().ok()?;
                let month: u8 = m.parse().ok()?;
                let year: i32 = y.parse().ok()?;
                return IsoDate::new(year, month, day).ok();
            }
            [d, m] => {
                let day: u8 = d.parse().ok()?;
                let month: u8 = m.parse().ok()?;
                return IsoDate::new(ctx.local_today.year(), month, day).ok();
            }
            _ => return None,
        }
    }
    // English `MM/DD/YYYY` or `MM/DD`
    if s.contains('/') {
        let parts: Vec<&str> = s.split('/').collect();
        match parts.as_slice() {
            [m, d, y] => {
                if y.len() != 4 {
                    return None;
                }
                let month: u8 = m.parse().ok()?;
                let day: u8 = d.parse().ok()?;
                let year: i32 = y.parse().ok()?;
                return IsoDate::new(year, month, day).ok();
            }
            [m, d] => {
                let month: u8 = m.parse().ok()?;
                let day: u8 = d.parse().ok()?;
                return IsoDate::new(ctx.local_today.year(), month, day).ok();
            }
            _ => return None,
        }
    }
    None
}
