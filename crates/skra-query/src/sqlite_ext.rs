//! Query-time SQLite scalar functions, exact `i128` decimal aggregates, and Unicode
//! case-insensitive collation (`SKRA_NOCASE`).
//!
//! Registered strictly on read-only query connections — never persisted in table/index DDL
//! so external SQLite tools remain 100% compatible with `data.sqlite` (ADR-0002).

use core::cmp::Ordering;
use std::panic::RefUnwindSafe;

use rusqlite::Connection;
use rusqlite::functions::{Aggregate, Context, FunctionFlags};
use skra_model::{Decimal, IsoDate};

use crate::error::QueryError;

/// Query-time Unicode case-insensitive collation name.
pub const SKRA_NOCASE_COLLATION: &str = "SKRA_NOCASE";

/// Encodes a signed `i128` into a 16-byte big-endian `BLOB` whose unsigned bytewise
/// (`memcmp`) order matches exact mathematical `i128` order (including negatives).
#[must_use]
pub fn encode_order_preserving_i128(val: i128) -> Vec<u8> {
    let flipped = u128::from_be_bytes(val.to_be_bytes()) ^ (1u128 << 127);
    flipped.to_be_bytes().to_vec()
}

/// Decodes a 16-byte order-preserving `BLOB` back into a signed `i128`.
///
/// # Errors
/// Returns [`QueryError::CorruptedResult`] if `bytes.len() != 16`.
pub fn decode_order_preserving_i128(bytes: &[u8]) -> Result<i128, QueryError> {
    let arr: [u8; 16] = bytes.try_into().map_err(|_| {
        QueryError::CorruptedResult(format!(
            "expected 16-byte order-preserving i128 blob, got {} bytes",
            bytes.len()
        ))
    })?;
    let flipped = u128::from_be_bytes(arr);
    Ok(i128::from_be_bytes(
        (flipped ^ (1u128 << 127)).to_be_bytes(),
    ))
}

/// Unicode case-insensitive comparison with an allocation-free ASCII fast path
/// and allocation-free Unicode fallback.
#[must_use]
pub fn cmp_unicode_nocase(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        for (ab, bb) in a.bytes().zip(b.bytes()) {
            let ord = ab.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
        }
        return a.len().cmp(&b.len());
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

/// Exact half-to-even (banker's) division of `sum / count`.
///
/// Panic-free on all inputs: returns `0` when `count == 0`, saturates to `i128::MAX` on
/// `(i128::MIN, -1)`, and handles negative divisors symmetrically.
#[must_use]
pub fn div_round_half_to_even(sum: i128, count: i128) -> i128 {
    if count == 0 {
        return 0;
    }
    let Some(q) = sum.checked_div(count) else {
        return i128::MAX;
    };
    let r = sum.checked_rem(count).unwrap_or(0);
    if r == 0 {
        return q;
    }
    let abs_r = r.unsigned_abs();
    let abs_c = count.unsigned_abs();
    let doubled = abs_r.saturating_mul(2);
    let step: i128 = if (sum >= 0) == (count > 0) { 1 } else { -1 };
    match doubled.cmp(&abs_c) {
        Ordering::Greater => q.saturating_add(step),
        Ordering::Less => q,
        Ordering::Equal => {
            if q & 1 != 0 {
                q.saturating_add(step)
            } else {
                q
            }
        }
    }
}

fn get_optional_str<'a>(ctx: &'a Context<'_>, idx: usize) -> rusqlite::Result<Option<&'a str>> {
    match ctx.get_raw(idx) {
        rusqlite::types::ValueRef::Null => Ok(None),
        rusqlite::types::ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes)
                .map_err(|err| rusqlite::Error::UserFunctionError(Box::new(err)))?;
            Ok(Some(s))
        }
        other => Err(rusqlite::Error::InvalidParameterType(
            idx,
            other.data_type(),
        )),
    }
}

fn is_already_folded_ascii(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase())
}

/// Registers Skra's query-time collation and functions on a read-only SQLite connection.
///
/// # Errors
/// Returns [`QueryError::Sqlite`] if any function or collation registration fails.
#[allow(clippy::too_many_lines)]
pub fn register_query_extensions(conn: &Connection) -> Result<(), QueryError> {
    conn.create_collation(SKRA_NOCASE_COLLATION, cmp_unicode_nocase)?;

    let det = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;

    conn.create_scalar_function("skra_contains", 3, det, |ctx| {
        let Some(haystack) = get_optional_str(ctx, 0)? else {
            return Ok(None::<i64>);
        };
        let Some(needle) = get_optional_str(ctx, 1)? else {
            return Ok(None::<i64>);
        };
        let case_sensitive = ctx.get::<i64>(2)? != 0;
        let matched = if case_sensitive {
            haystack.contains(needle)
        } else if haystack.is_ascii() && needle.is_ascii() {
            contains_ascii_ci(haystack, needle)
        } else {
            haystack.to_lowercase().contains(&needle.to_lowercase())
        };
        Ok(Some(i64::from(matched)))
    })?;

    conn.create_scalar_function("skra_starts_with", 3, det, |ctx| {
        let Some(haystack) = get_optional_str(ctx, 0)? else {
            return Ok(None::<i64>);
        };
        let Some(prefix) = get_optional_str(ctx, 1)? else {
            return Ok(None::<i64>);
        };
        let case_sensitive = ctx.get::<i64>(2)? != 0;
        let matched = if case_sensitive {
            haystack.starts_with(prefix)
        } else if haystack.is_ascii() && prefix.is_ascii() {
            haystack.len() >= prefix.len()
                && haystack.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        } else {
            haystack.to_lowercase().starts_with(&prefix.to_lowercase())
        };
        Ok(Some(i64::from(matched)))
    })?;

    conn.create_scalar_function("skra_ends_with", 3, det, |ctx| {
        let Some(haystack) = get_optional_str(ctx, 0)? else {
            return Ok(None::<i64>);
        };
        let Some(suffix) = get_optional_str(ctx, 1)? else {
            return Ok(None::<i64>);
        };
        let case_sensitive = ctx.get::<i64>(2)? != 0;
        let matched = if case_sensitive {
            haystack.ends_with(suffix)
        } else if haystack.is_ascii() && suffix.is_ascii() {
            haystack.len() >= suffix.len()
                && haystack.as_bytes()[haystack.len() - suffix.len()..]
                    .eq_ignore_ascii_case(suffix.as_bytes())
        } else {
            haystack.to_lowercase().ends_with(&suffix.to_lowercase())
        };
        Ok(Some(i64::from(matched)))
    })?;

    conn.create_scalar_function("skra_contains_folded", 2, det, |ctx| {
        let Some(haystack) = get_optional_str(ctx, 0)? else {
            return Ok(None::<i64>);
        };
        let Some(needle) = get_optional_str(ctx, 1)? else {
            return Ok(None::<i64>);
        };
        let matched = if is_already_folded_ascii(needle) {
            if haystack.is_ascii() {
                contains_ascii_ci(haystack, needle)
            } else {
                fold_diacritics_lower(haystack).contains(needle)
            }
        } else {
            fold_diacritics_lower(haystack).contains(&fold_diacritics_lower(needle))
        };
        Ok(Some(i64::from(matched)))
    })?;

    conn.create_scalar_function("skra_dec_fmt", 2, det, |ctx| {
        let Some(scaled) = ctx.get::<Option<i64>>(0)? else {
            return Ok(None::<String>);
        };
        let scale_i64 = ctx.get::<i64>(1)?;
        let Ok(scale) = u8::try_from(scale_i64) else {
            return Ok(None::<String>);
        };
        match Decimal::from_scaled_i64(scaled, scale) {
            Ok(d) => Ok(Some(d.to_string())),
            Err(_) => Ok(None::<String>),
        }
    })?;

    conn.create_scalar_function("skra_encode_i128", 1, det, |ctx| match ctx.get_raw(0) {
        rusqlite::types::ValueRef::Null => Ok(None::<Vec<u8>>),
        rusqlite::types::ValueRef::Integer(n) => {
            Ok(Some(encode_order_preserving_i128(i128::from(n))))
        }
        other => Err(rusqlite::Error::InvalidParameterType(0, other.data_type())),
    })?;

    conn.create_scalar_function("skra_week_bucket", 4, det, |ctx| {
        let is_ms = ctx.get::<i64>(1)? != 0;
        let offset_min = ctx.get::<i64>(2)?;
        let week_start_sun = ctx.get::<i64>(3)? != 0;
        let date = if is_ms {
            let Some(ms) = ctx.get::<Option<i64>>(0)? else {
                return Ok(None::<String>);
            };
            let shifted_ms = i128::from(ms) + i128::from(offset_min) * 60_000;
            let Ok(days) = i32::try_from(shifted_ms.div_euclid(86_400_000)) else {
                return Ok(None::<String>);
            };
            let Ok(d) = IsoDate::from_days_since_epoch(days) else {
                return Ok(None::<String>);
            };
            d
        } else {
            let Some(raw) = get_optional_str(ctx, 0)? else {
                return Ok(None::<String>);
            };
            let Ok(d) = raw.parse::<IsoDate>() else {
                return Ok(None::<String>);
            };
            d
        };
        Ok(Some(format_week_bucket(date, week_start_sun)))
    })?;

    conn.create_aggregate_function("skra_dec_sum", 1, det, DecSumAggregate)?;
    conn.create_aggregate_function("skra_dec_avg", 1, det, DecAvgAggregate)?;

    Ok(())
}

/// Folds case and common Latin diacritics (plus combining marks) to align with FTS5
/// `unicode61 remove_diacritics 2`.
#[must_use]
pub fn fold_diacritics_lower(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars().flat_map(char::to_lowercase) {
        if ('\u{0300}'..='\u{036f}').contains(&ch) {
            continue;
        }
        let folded = match ch {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' => 'a',
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
            'ď' | 'đ' => 'd',
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
            'ĥ' | 'ħ' => 'h',
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' => 'i',
            'ĵ' => 'j',
            'ķ' => 'k',
            'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
            'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' => 'o',
            'ŕ' | 'ŗ' | 'ř' => 'r',
            'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
            'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' | 'ǖ' | 'ǘ' | 'ǚ'
            | 'ǜ' => 'u',
            'ŵ' => 'w',
            'ý' | 'ÿ' | 'ŷ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            other => other,
        };
        out.push(folded);
    }
    out
}

/// Formats `date` as an ISO-8601 week (`YYYY-Www`, Monday start) or Sunday-anchored week bucket.
#[must_use]
pub fn format_week_bucket(date: IsoDate, week_start_sun: bool) -> String {
    // 1970-01-01 was a Thursday:
    // - Monday-based weekday offset (Mon=0..Sun=6): `(days + 3).rem_euclid(7)`
    // - Sunday-based weekday offset (Sun=0..Sat=6): `(days + 4).rem_euclid(7)`
    let epoch_bias = if week_start_sun { 4 } else { 3 };
    let days = date.to_days_since_epoch();
    let dow = (days + epoch_bias).rem_euclid(7);
    let week_start_days = days - dow;
    // Mid-week anchor (Thursday for Monday-start ISO weeks, Wednesday for Sunday-start weeks)
    // determines which calendar year owns the week without clamping at year `0001` boundaries.
    let mid_days = week_start_days + 3;
    let anchor_year =
        IsoDate::from_days_since_epoch(mid_days).map_or_else(|_| date.year(), IsoDate::year);
    let jan4_days = IsoDate::new(anchor_year, 1, 4).map_or(mid_days, IsoDate::to_days_since_epoch);
    let jan4_dow = (jan4_days + epoch_bias).rem_euclid(7);
    let first_week_start = jan4_days - jan4_dow;
    let week_num = ((week_start_days - first_week_start) / 7) + 1;
    format!("{anchor_year:04}-W{week_num:02}")
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

#[derive(Default)]
struct DecSumState {
    sum: i128,
    has_value: bool,
    overflowed: bool,
}

impl RefUnwindSafe for DecSumState {}

struct DecSumAggregate;

impl Aggregate<DecSumState, Option<Vec<u8>>> for DecSumAggregate {
    fn init(&self, _ctx: &mut Context<'_>) -> rusqlite::Result<DecSumState> {
        Ok(DecSumState::default())
    }

    fn step(&self, ctx: &mut Context<'_>, acc: &mut DecSumState) -> rusqlite::Result<()> {
        match ctx.get_raw(0) {
            rusqlite::types::ValueRef::Null => Ok(()),
            rusqlite::types::ValueRef::Integer(n) => {
                acc.has_value = true;
                match acc.sum.checked_add(i128::from(n)) {
                    Some(v) => acc.sum = v,
                    None => acc.overflowed = true,
                }
                Ok(())
            }
            _ => Err(rusqlite::Error::UserFunctionError(
                "skra_dec_sum expects INTEGER input".into(),
            )),
        }
    }

    fn finalize(
        &self,
        _ctx: &mut Context<'_>,
        acc: Option<DecSumState>,
    ) -> rusqlite::Result<Option<Vec<u8>>> {
        let Some(state) = acc else {
            return Ok(None);
        };
        if state.overflowed {
            return Err(rusqlite::Error::UserFunctionError(
                "skra_dec_sum i128 overflow".into(),
            ));
        }
        if !state.has_value {
            return Ok(None);
        }
        Ok(Some(encode_order_preserving_i128(state.sum)))
    }
}

#[derive(Default)]
struct DecAvgState {
    sum: i128,
    count: i128,
    overflowed: bool,
}

impl RefUnwindSafe for DecAvgState {}

struct DecAvgAggregate;

impl Aggregate<DecAvgState, Option<Vec<u8>>> for DecAvgAggregate {
    fn init(&self, _ctx: &mut Context<'_>) -> rusqlite::Result<DecAvgState> {
        Ok(DecAvgState::default())
    }

    fn step(&self, ctx: &mut Context<'_>, acc: &mut DecAvgState) -> rusqlite::Result<()> {
        match ctx.get_raw(0) {
            rusqlite::types::ValueRef::Null => Ok(()),
            rusqlite::types::ValueRef::Integer(n) => {
                match acc.sum.checked_add(i128::from(n)) {
                    Some(v) => acc.sum = v,
                    None => acc.overflowed = true,
                }
                match acc.count.checked_add(1) {
                    Some(c) => acc.count = c,
                    None => acc.overflowed = true,
                }
                Ok(())
            }
            _ => Err(rusqlite::Error::UserFunctionError(
                "skra_dec_avg expects INTEGER input".into(),
            )),
        }
    }

    fn finalize(
        &self,
        _ctx: &mut Context<'_>,
        acc: Option<DecAvgState>,
    ) -> rusqlite::Result<Option<Vec<u8>>> {
        let Some(state) = acc else {
            return Ok(None);
        };
        if state.overflowed {
            return Err(rusqlite::Error::UserFunctionError(
                "skra_dec_avg i128 overflow".into(),
            ));
        }
        if state.count == 0 {
            return Ok(None);
        }
        let rounded = div_round_half_to_even(state.sum, state.count);
        Ok(Some(encode_order_preserving_i128(rounded)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_preserving_i128_blob_matches_signed_ordering() -> Result<(), QueryError> {
        let samples = [
            i128::MIN,
            i128::from(i64::MIN) * 10,
            -1_000,
            -1,
            0,
            1,
            1_000,
            i128::from(i64::MAX) * 10,
            i128::MAX,
        ];
        let encoded: Vec<Vec<u8>> = samples
            .iter()
            .map(|&v| encode_order_preserving_i128(v))
            .collect();
        for pair in encoded.windows(2) {
            assert!(pair[0] < pair[1], "bytewise order broke");
        }
        for (&orig, enc) in samples.iter().zip(&encoded) {
            assert_eq!(decode_order_preserving_i128(enc)?, orig);
        }
        Ok(())
    }

    #[test]
    fn half_to_even_rounding_handles_positive_negative_zero_and_overflow() {
        // Positive divisor ties
        assert_eq!(div_round_half_to_even(1, 2), 0);
        assert_eq!(div_round_half_to_even(3, 2), 2);
        assert_eq!(div_round_half_to_even(5, 2), 2);
        assert_eq!(div_round_half_to_even(-1, 2), 0);
        assert_eq!(div_round_half_to_even(-3, 2), -2);
        assert_eq!(div_round_half_to_even(-5, 2), -2);

        // Zero divisor never panics
        assert_eq!(div_round_half_to_even(0, 0), 0);
        assert_eq!(div_round_half_to_even(42, 0), 0);
        assert_eq!(div_round_half_to_even(i128::MIN, 0), 0);

        // Overflow boundary (i128::MIN / -1) saturates cleanly
        assert_eq!(div_round_half_to_even(i128::MIN, -1), i128::MAX);
        assert_eq!(div_round_half_to_even(i128::MIN, i128::MIN), 1);
        assert_eq!(div_round_half_to_even(i128::MAX, i128::MIN), -1);

        // Negative divisor rounding & half-to-even ties
        assert_eq!(div_round_half_to_even(1, -2), 0);
        assert_eq!(div_round_half_to_even(3, -2), -2);
        assert_eq!(div_round_half_to_even(5, -2), -2);
        assert_eq!(div_round_half_to_even(-1, -2), 0);
        assert_eq!(div_round_half_to_even(-3, -2), 2);
        assert_eq!(div_round_half_to_even(-5, -2), 2);
        assert_eq!(div_round_half_to_even(4, -3), -1);
        assert_eq!(div_round_half_to_even(5, -3), -2);
        assert_eq!(div_round_half_to_even(-4, -3), 1);
        assert_eq!(div_round_half_to_even(-5, -3), 2);
    }

    #[test]
    fn skra_dec_fmt_rejects_out_of_range_scale() -> Result<(), QueryError> {
        let conn = Connection::open_in_memory()?;
        register_query_extensions(&conn)?;

        let ok_val: Option<String> =
            conn.query_row("SELECT skra_dec_fmt(1234, 2)", [], |r| r.get(0))?;
        assert_eq!(ok_val.as_deref(), Some("12.34"));

        let neg_scale: Option<String> =
            conn.query_row("SELECT skra_dec_fmt(1234, -1)", [], |r| r.get(0))?;
        assert_eq!(neg_scale, None);

        let huge_scale: Option<String> =
            conn.query_row("SELECT skra_dec_fmt(1234, 256)", [], |r| r.get(0))?;
        assert_eq!(huge_scale, None);

        Ok(())
    }

    #[test]
    fn unicode_nocase_handles_german_umlauts() {
        assert_eq!(cmp_unicode_nocase("Äpfel", "äpfel"), Ordering::Equal);
        assert_eq!(cmp_unicode_nocase("Müller", "MÜLLER"), Ordering::Equal);
        assert_eq!(cmp_unicode_nocase("alpha", "BETA"), Ordering::Less);
        assert_eq!(cmp_unicode_nocase("Ärger", "Öl"), Ordering::Less);
    }
}
