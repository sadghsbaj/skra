//! Lossless `CellValue <-> QuickJS` conversion and exact Rust-backed `Decimal` / `IsoDate`
//! sandbox helpers (100% safe Rust, `#![forbid(unsafe_code)]`).

use std::sync::atomic::{AtomicU8, Ordering};

use rquickjs::{Array, Ctx, Exception, Function, Object, Persistent, Type, Value};
use skra_model::{CellValue, Decimal, FormulaResultType, IsoDate, MAX_DECIMAL_SCALE, QueryContext};

use crate::error::{MAX_JS_JSON_BYTES, ScriptError, ScriptLimits};
use crate::sandbox::map_qjs_error;

/// Private Rust-held handles to captured intrinsic JS functions installed by
/// [`SANDBOX_BOOTSTRAP_JS`] before `eval`/`Function` are removed and `globalThis` is frozen.
///
/// Field order does not matter internally, but this entire struct MUST be declared BEFORE
/// `Context` and `Runtime` on [`crate::sandbox::HardenedSlot`] so all `Persistent` handles
/// drop before `JS_FreeContext` / `JS_FreeRuntime`.
pub(crate) struct SandboxIntrinsics {
    pub(crate) compile_formula: Persistent<Function<'static>>,
    pub(crate) compile_action: Persistent<Function<'static>>,
    pub(crate) compile_raw_expr: Persistent<Function<'static>>,
    pub(crate) freeze: Persistent<Function<'static>>,
    pub(crate) make_dec_canonical: Persistent<Function<'static>>,
    pub(crate) unwrap_dec: Persistent<Function<'static>>,
    pub(crate) bigint_to_string: Persistent<Function<'static>>,
    pub(crate) date_get_time: Persistent<Function<'static>>,
    pub(crate) json_stringify: Persistent<Function<'static>>,
    pub(crate) json_parse: Persistent<Function<'static>>,
}

impl SandboxIntrinsics {
    pub(crate) fn from_handle_obj<'js>(
        ctx: &Ctx<'js>,
        handle: &Object<'js>,
    ) -> Result<Self, ScriptError> {
        let save = |name: &str| -> Result<Persistent<Function<'static>>, ScriptError> {
            let f: Function<'_> = handle
                .get(name)
                .map_err(|e| ScriptError::Evaluation(format!("missing intrinsic `{name}`: {e}")))?;
            Ok(Persistent::save(ctx, f))
        };
        Ok(Self {
            compile_formula: save("compileFormula")?,
            compile_action: save("compileAction")?,
            compile_raw_expr: save("compileRawExpr")?,
            freeze: save("freeze")?,
            make_dec_canonical: save("makeDecCanonical")?,
            unwrap_dec: save("unwrapDec")?,
            bigint_to_string: save("bigIntToString")?,
            date_get_time: save("dateGetTime")?,
            json_stringify: save("jsonStringify")?,
            json_parse: save("jsonParse")?,
        })
    }

    pub(crate) fn freeze_value<'js>(
        &self,
        ctx: &Ctx<'js>,
        val: Value<'js>,
    ) -> rquickjs::Result<Value<'js>> {
        let f = self.freeze.clone().restore(ctx)?;
        f.call((val,))
    }

    pub(crate) fn make_dec_canonical_value<'js>(
        &self,
        ctx: &Ctx<'js>,
        canonical: &str,
    ) -> rquickjs::Result<Value<'js>> {
        let f = self.make_dec_canonical.clone().restore(ctx)?;
        f.call((canonical,))
    }

    pub(crate) fn try_unwrap_dec<'js>(
        &self,
        ctx: &Ctx<'js>,
        val: &Value<'js>,
    ) -> rquickjs::Result<Option<String>> {
        if val.type_of() != Type::Object {
            return Ok(None);
        }
        let f = self.unwrap_dec.clone().restore(ctx)?;
        let out: Value<'js> = f.call((val.clone(),))?;
        if out.is_null() || out.is_undefined() {
            return Ok(None);
        }
        let Some(s) = out.as_string() else {
            return Ok(None);
        };
        Ok(Some(s.to_string()?))
    }

    pub(crate) fn bigint_to_string<'js>(
        &self,
        ctx: &Ctx<'js>,
        val: &Value<'js>,
    ) -> rquickjs::Result<String> {
        let f = self.bigint_to_string.clone().restore(ctx)?;
        f.call((val.clone(),))
    }

    pub(crate) fn date_get_time<'js>(
        &self,
        ctx: &Ctx<'js>,
        val: &Value<'js>,
    ) -> rquickjs::Result<Option<f64>> {
        let f = self.date_get_time.clone().restore(ctx)?;
        let out: Value<'js> = f.call((val.clone(),))?;
        if out.is_null() || out.is_undefined() {
            Ok(None)
        } else if let Some(n) = out.as_int() {
            Ok(Some(f64::from(n)))
        } else if let Some(n) = out.as_float() {
            Ok(Some(n))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn json_stringify<'js>(
        &self,
        ctx: &Ctx<'js>,
        val: Value<'js>,
    ) -> rquickjs::Result<Option<String>> {
        let f = self.json_stringify.clone().restore(ctx)?;
        let out: Value<'js> = f.call((val,))?;
        if out.is_null() || out.is_undefined() {
            Ok(None)
        } else if let Some(s) = out.as_string() {
            Ok(Some(s.to_string()?))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn json_parse<'js>(
        &self,
        ctx: &Ctx<'js>,
        raw: &str,
    ) -> rquickjs::Result<Value<'js>> {
        let f = self.json_parse.clone().restore(ctx)?;
        f.call((raw,))
    }
}

/// Bootstrap JS installed once per sandbox context (before disabling dynamic eval and
/// deep-freezing `globalThis` + all reachable primordials).
///
/// Captures all native bridges and JS intrinsics inside a private closure, stores `SkraDecimal`
/// payloads in an unforgeable private `WeakMap`, installs frozen read-only helpers (`dec`,
/// `today`, `now`, `dateAdd`, `dateAddMonths`, `dateDiffDays`, `coalesce`, `clamp`, `round`),
/// disables `eval`/`Function`/`AsyncFunction`/`GeneratorFunction`, optionally recursively
/// deep-freezes `globalThis` and every reachable intrinsic, and returns a private handle object
/// consumed exclusively by Rust.
pub(crate) const SANDBOX_BOOTSTRAP_JS: &str = include_str!("bootstrap.js");

/// Parses a decimal string, expanding finite scientific notation (`1e-7`, `1.25e+4`, `-3.5E2`)
/// into exact fixed-point decimal syntax before delegating to `Decimal::from_str`.
pub(crate) fn parse_decimal_flexible(raw: &str) -> Result<Decimal, String> {
    let trimmed = raw.trim();
    if let Ok(d) = trimmed.parse::<Decimal>() {
        return Ok(d);
    }
    let Some(exp_pos) = trimmed.find(['e', 'E']) else {
        return trimmed.parse::<Decimal>().map_err(|e| e.to_string());
    };
    let mantissa_part = &trimmed[..exp_pos];
    let exp_part = &trimmed[exp_pos + 1..];
    let exp: i32 = exp_part
        .parse()
        .map_err(|_| format!("invalid exponent in decimal `{trimmed}`"))?;
    if !(-40..=40).contains(&exp) {
        return Err(format!("decimal exponent out of range in `{trimmed}`"));
    }

    let (neg, unsigned) = match mantissa_part.as_bytes().first() {
        Some(b'-') => (true, &mantissa_part[1..]),
        Some(b'+') => (false, &mantissa_part[1..]),
        _ => (false, mantissa_part),
    };
    let (int_digits, frac_digits) = match unsigned.split_once('.') {
        Some((i, f)) => (i, f),
        None => (unsigned, ""),
    };
    if (int_digits.is_empty() && frac_digits.is_empty())
        || !int_digits.bytes().all(|b| b.is_ascii_digit())
        || !frac_digits.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!("invalid decimal `{trimmed}`"));
    }

    let all_digits = format!("{int_digits}{frac_digits}");
    let int_len = i32::try_from(int_digits.len()).unwrap_or(0);
    let new_point = int_len + exp;

    let mut expanded = String::new();
    if neg {
        expanded.push('-');
    }
    if new_point <= 0 {
        expanded.push_str("0.");
        let zeros = usize::try_from(-new_point).unwrap_or(0);
        for _ in 0..zeros {
            expanded.push('0');
        }
        expanded.push_str(&all_digits);
    } else {
        let point_u = usize::try_from(new_point).unwrap_or(0);
        if point_u >= all_digits.len() {
            expanded.push_str(&all_digits);
            for _ in 0..(point_u - all_digits.len()) {
                expanded.push('0');
            }
        } else {
            expanded.push_str(&all_digits[..point_u]);
            expanded.push('.');
            expanded.push_str(&all_digits[point_u..]);
        }
    }

    // Trim trailing fractional zeros if precision exceeds MAX_DECIMAL_SCALE so e.g. `1e-6` works.
    if let Some((i_part, f_part)) = expanded.split_once('.') {
        let f_trimmed = f_part.trim_end_matches('0');
        if f_trimmed.is_empty() {
            expanded = i_part.to_owned();
        } else if f_trimmed.len() <= usize::from(MAX_DECIMAL_SCALE) {
            expanded = format!("{i_part}.{f_trimmed}");
        } else {
            // Round scientific input with > 6 fractional digits via half-to-even!
            let prefix = &f_trimmed[..usize::from(MAX_DECIMAL_SCALE)];
            let next_digit = f_trimmed.as_bytes()[usize::from(MAX_DECIMAL_SCALE)];
            let rest_nonzero = f_trimmed.as_bytes()[usize::from(MAX_DECIMAL_SCALE) + 1..]
                .iter()
                .any(|&b| b != b'0');
            let base: Decimal = format!("{i_part}.{prefix}")
                .parse()
                .map_err(|e: skra_model::DecimalError| e.to_string())?;
            let round_up = match next_digit.cmp(&b'5') {
                core::cmp::Ordering::Greater => true,
                core::cmp::Ordering::Less => false,
                core::cmp::Ordering::Equal => rest_nonzero || (base.mantissa() % 2 != 0),
            };
            if round_up {
                let step = if neg { -1_i128 } else { 1_i128 };
                let bumped = base
                    .mantissa()
                    .checked_add(step)
                    .ok_or_else(|| "decimal overflow".to_owned())?;
                return Decimal::new(bumped, MAX_DECIMAL_SCALE).map_err(|e| e.to_string());
            }
            return Ok(base);
        }
    }

    expanded.parse::<Decimal>().map_err(|e| e.to_string())
}

/// Exact Rust-backed decimal operation bridge called exclusively from the bootstrap closure.
pub(crate) fn rust_dec_bridge(
    ctx: &Ctx<'_>,
    op: &str,
    a_raw: &str,
    b_raw: &str,
    scale_i32: i32,
) -> rquickjs::Result<String> {
    let parse_d = |s: &str| -> rquickjs::Result<Decimal> {
        parse_decimal_flexible(s)
            .map_err(|e| Exception::throw_range(ctx, &format!("invalid decimal `{s}`: {e}")))
    };
    let a = parse_d(a_raw)?;
    match op {
        "parse" => Ok(a.to_string()),
        "abs" => Ok(Decimal::new(
            a.mantissa()
                .checked_abs()
                .ok_or_else(|| Exception::throw_range(ctx, "decimal overflow on abs"))?,
            a.scale(),
        )
        .map_err(|e| Exception::throw_range(ctx, &e.to_string()))?
        .to_string()),
        "neg" => Ok(Decimal::new(
            a.mantissa()
                .checked_neg()
                .ok_or_else(|| Exception::throw_range(ctx, "decimal overflow on neg"))?,
            a.scale(),
        )
        .map_err(|e| Exception::throw_range(ctx, &e.to_string()))?
        .to_string()),
        "is_zero" => Ok(if a.mantissa() == 0 { "1" } else { "0" }.to_owned()),
        "round" => {
            let sc = u8::try_from(scale_i32)
                .ok()
                .filter(|&s| s <= MAX_DECIMAL_SCALE)
                .ok_or_else(|| Exception::throw_range(ctx, "decimal scale out of range 0..=6"))?;
            Ok(round_decimal_half_to_even(a, sc)
                .map_err(|e| Exception::throw_range(ctx, &e))?
                .to_string())
        }
        "add" => {
            let b = parse_d(b_raw)?;
            let res = a
                .checked_add(b)
                .map_err(|e| Exception::throw_range(ctx, &e.to_string()))?;
            Ok(res.to_string())
        }
        "sub" => {
            let b = parse_d(b_raw)?;
            let res = a
                .checked_sub(b)
                .map_err(|e| Exception::throw_range(ctx, &e.to_string()))?;
            Ok(res.to_string())
        }
        "mul" => {
            let b = parse_d(b_raw)?;
            let res = mul_decimal_exact(a, b).map_err(|e| Exception::throw_range(ctx, &e))?;
            Ok(res.to_string())
        }
        "div" => {
            let b = parse_d(b_raw)?;
            let sc = u8::try_from(scale_i32)
                .ok()
                .filter(|&s| s <= MAX_DECIMAL_SCALE)
                .ok_or_else(|| Exception::throw_range(ctx, "decimal scale out of range 0..=6"))?;
            let res =
                div_decimal_half_to_even(a, b, sc).map_err(|e| Exception::throw_range(ctx, &e))?;
            Ok(res.to_string())
        }
        "cmp" => {
            let b = parse_d(b_raw)?;
            let tag = match a.cmp(&b) {
                core::cmp::Ordering::Less => "-1",
                core::cmp::Ordering::Equal => "0",
                core::cmp::Ordering::Greater => "1",
            };
            Ok(tag.to_owned())
        }
        other => Err(Exception::throw_type(
            ctx,
            &format!("unknown decimal op `{other}`"),
        )),
    }
}

/// Exact Rust-backed `IsoDate` calendar bridge called exclusively from the bootstrap closure.
pub(crate) fn rust_date_bridge(
    ctx: &Ctx<'_>,
    op: &str,
    a_raw: &str,
    b_raw: &str,
    delta: i32,
) -> rquickjs::Result<String> {
    let a = a_raw
        .parse::<IsoDate>()
        .map_err(|e| Exception::throw_range(ctx, &format!("invalid ISO date `{a_raw}`: {e}")))?;
    match op {
        "add_days" => {
            let d = a
                .add_days(delta)
                .map_err(|e| Exception::throw_range(ctx, &e.to_string()))?;
            Ok(d.to_string())
        }
        "add_months" => {
            let d = a
                .add_months(delta)
                .map_err(|e| Exception::throw_range(ctx, &e.to_string()))?;
            Ok(d.to_string())
        }
        "diff_days" => {
            let b = b_raw.parse::<IsoDate>().map_err(|e| {
                Exception::throw_range(ctx, &format!("invalid ISO date `{b_raw}`: {e}"))
            })?;
            Ok((a.to_days_since_epoch() - b.to_days_since_epoch()).to_string())
        }
        other => Err(Exception::throw_type(
            ctx,
            &format!("unknown date op `{other}`"),
        )),
    }
}

/// Exact `Decimal` rounding using half-to-even (banker's rounding) to `target_scale`.
pub(crate) fn round_decimal_half_to_even(
    val: Decimal,
    target_scale: u8,
) -> Result<Decimal, String> {
    if target_scale > MAX_DECIMAL_SCALE {
        return Err(format!("scale {target_scale} exceeds {MAX_DECIMAL_SCALE}"));
    }
    if val.scale() <= target_scale {
        let diff = u32::from(target_scale - val.scale());
        let factor = 10_i128.pow(diff);
        let mantissa = val
            .mantissa()
            .checked_mul(factor)
            .ok_or_else(|| "decimal overflow".to_owned())?;
        return Decimal::new(mantissa, target_scale).map_err(|e| e.to_string());
    }
    let diff = u32::from(val.scale() - target_scale);
    let divisor = 10_i128.pow(diff);
    let rounded = div_i128_half_to_even(val.mantissa(), divisor);
    Decimal::new(rounded, target_scale).map_err(|e| e.to_string())
}

fn mul_decimal_exact(a: Decimal, b: Decimal) -> Result<Decimal, String> {
    let raw_scale = a.scale().saturating_add(b.scale());
    let prod = a
        .mantissa()
        .checked_mul(b.mantissa())
        .ok_or_else(|| "decimal multiplication overflow".to_owned())?;
    if raw_scale <= MAX_DECIMAL_SCALE {
        Decimal::new(prod, raw_scale).map_err(|e| e.to_string())
    } else {
        let trim = u32::from(raw_scale - MAX_DECIMAL_SCALE);
        let divisor = 10_i128.pow(trim);
        let rounded = div_i128_half_to_even(prod, divisor);
        Decimal::new(rounded, MAX_DECIMAL_SCALE).map_err(|e| e.to_string())
    }
}

fn div_decimal_half_to_even(a: Decimal, b: Decimal, target_scale: u8) -> Result<Decimal, String> {
    if b.mantissa() == 0 {
        return Err("division by zero".to_owned());
    }
    let shift = i32::from(b.scale()) + i32::from(target_scale) - i32::from(a.scale());
    let (num, den) = if shift >= 0 {
        let factor = 10_i128
            .checked_pow(u32::try_from(shift).unwrap_or(0))
            .ok_or_else(|| "decimal division overflow".to_owned())?;
        let n = a
            .mantissa()
            .checked_mul(factor)
            .ok_or_else(|| "decimal division overflow".to_owned())?;
        (n, b.mantissa())
    } else {
        let factor = 10_i128
            .checked_pow(u32::try_from(-shift).unwrap_or(0))
            .ok_or_else(|| "decimal division overflow".to_owned())?;
        let d = b
            .mantissa()
            .checked_mul(factor)
            .ok_or_else(|| "decimal division overflow".to_owned())?;
        (a.mantissa(), d)
    };
    let (norm_num, norm_den) = if den < 0 {
        (
            num.checked_neg()
                .ok_or_else(|| "decimal division overflow".to_owned())?,
            den.checked_neg()
                .ok_or_else(|| "decimal division overflow".to_owned())?,
        )
    } else {
        (num, den)
    };
    let q = div_i128_half_to_even(norm_num, norm_den);
    Decimal::new(q, target_scale).map_err(|e| e.to_string())
}

fn div_i128_half_to_even(num: i128, den: i128) -> i128 {
    let q = num / den;
    let r = num % den;
    if r == 0 {
        return q;
    }
    let abs_r = r.unsigned_abs();
    let abs_d = den.unsigned_abs();
    let doubled = abs_r.saturating_mul(2);
    let step: i128 = if num >= 0 { 1 } else { -1 };
    match doubled.cmp(&abs_d) {
        core::cmp::Ordering::Greater => q + step,
        core::cmp::Ordering::Less => q,
        core::cmp::Ordering::Equal => {
            if q % 2 != 0 {
                q + step
            } else {
                q
            }
        }
    }
}

/// Converts a Skra [`CellValue`] into a QuickJS [`Value`] inside `ctx` using captured intrinsics.
pub(crate) fn cell_to_js<'js>(
    ctx: &Ctx<'js>,
    intrinsics: &SandboxIntrinsics,
    val: &CellValue,
) -> rquickjs::Result<Value<'js>> {
    match val {
        CellValue::Null => Ok(Value::new_null(ctx.clone())),
        CellValue::Text(s) | CellValue::SingleSelect(s) => {
            Ok(rquickjs::String::from_str(ctx.clone(), s)?.into_value())
        }
        CellValue::Date(d) => {
            let s = d.to_string();
            Ok(rquickjs::String::from_str(ctx.clone(), &s)?.into_value())
        }
        CellValue::Integer(n) | CellValue::DateTime(n) | CellValue::Duration(n) => {
            const MAX_SAFE_INT: i64 = (1_i64 << 53) - 1;
            if let Ok(i) = i32::try_from(*n) {
                Ok(Value::new_int(ctx.clone(), i))
            } else if (-MAX_SAFE_INT..=MAX_SAFE_INT).contains(n) {
                #[allow(clippy::cast_precision_loss)]
                let f = *n as f64;
                Ok(Value::new_float(ctx.clone(), f))
            } else {
                Ok(rquickjs::BigInt::from_i64(ctx.clone(), *n)?.into_value())
            }
        }
        CellValue::Decimal(d) => intrinsics.make_dec_canonical_value(ctx, &d.to_string()),
        CellValue::Float(f) => Ok(Value::new_float(ctx.clone(), *f)),
        CellValue::Boolean(b) => Ok(Value::new_bool(ctx.clone(), *b)),
        CellValue::MultiSelect(items) => {
            let arr = Array::new(ctx.clone())?;
            for (idx, item) in items.iter().enumerate() {
                arr.set(idx, item.as_str())?;
            }
            intrinsics.freeze_value(ctx, arr.into_value())
        }
        CellValue::Relation(rid) => {
            let s = rid.to_string();
            Ok(rquickjs::String::from_str(ctx.clone(), &s)?.into_value())
        }
        CellValue::Attachments(hashes) => {
            let arr = Array::new(ctx.clone())?;
            for (idx, h) in hashes.iter().enumerate() {
                arr.set(idx, h.to_hex())?;
            }
            intrinsics.freeze_value(ctx, arr.into_value())
        }
        CellValue::Json(v) => {
            let s = serde_json::to_string(v)
                .map_err(|e| Exception::throw_type(ctx, &format!("json encode failed: {e}")))?;
            let parsed = intrinsics.json_parse(ctx, &s)?;
            intrinsics.freeze_value(ctx, parsed)
        }
    }
}

/// Converts a QuickJS return [`Value`] into a typed [`CellValue`] matching `result_type`.
#[allow(clippy::too_many_lines)]
pub(crate) fn js_to_typed_cell<'js>(
    ctx: &Ctx<'js>,
    intrinsics: &SandboxIntrinsics,
    val: Value<'js>,
    result_type: FormulaResultType,
    decimal_scale: u8,
    limits: ScriptLimits,
    interrupt_reason: &AtomicU8,
) -> Result<CellValue, ScriptError> {
    if val.is_null() || val.is_undefined() {
        return Ok(CellValue::Null);
    }

    match result_type {
        FormulaResultType::Text => {
            if let Some(dec_s) = intrinsics.try_unwrap_dec(ctx, &val).map_err(|e| {
                map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
            })? {
                return Ok(CellValue::Text(dec_s));
            }
            if let Some(s) = val.as_string() {
                return Ok(CellValue::Text(
                    s.to_string()
                        .map_err(|e| ScriptError::ResultTypeMismatch(e.to_string()))?,
                ));
            }
            if let Some(b) = val.as_bool() {
                return Ok(CellValue::Text(b.to_string()));
            }
            if let Some(i) = val.as_int() {
                return Ok(CellValue::Text(i.to_string()));
            }
            if let Some(f) = val.as_float() {
                if !f.is_finite() {
                    return Err(ScriptError::ResultTypeMismatch(
                        "non-finite number cannot convert to Text".to_owned(),
                    ));
                }
                let formatted = if f == 0.0 {
                    "0".to_owned()
                } else {
                    f.to_string()
                };
                return Ok(CellValue::Text(formatted));
            }
            if val.as_big_int().is_some() {
                let s = intrinsics.bigint_to_string(ctx, &val).map_err(|e| {
                    map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
                })?;
                return Ok(CellValue::Text(s));
            }
            Err(ScriptError::ResultTypeMismatch(format!(
                "expected string for Text formula, got {:?}",
                val.type_of()
            )))
        }
        FormulaResultType::Integer | FormulaResultType::Duration | FormulaResultType::DateTime => {
            let n = extract_i64_from_js(
                ctx,
                intrinsics,
                &val,
                result_type == FormulaResultType::DateTime,
                limits,
                interrupt_reason,
            )?;
            Ok(match result_type {
                FormulaResultType::Integer => CellValue::Integer(n),
                FormulaResultType::Duration => CellValue::Duration(n),
                FormulaResultType::DateTime => CellValue::DateTime(n),
                _ => CellValue::Null,
            })
        }
        FormulaResultType::Decimal => {
            let raw = if let Some(s) = intrinsics.try_unwrap_dec(ctx, &val).map_err(|e| {
                map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
            })? {
                s
            } else if let Some(s) = val.as_string() {
                s.to_string()
                    .map_err(|e| ScriptError::ResultTypeMismatch(e.to_string()))?
            } else if let Some(i) = val.as_int() {
                i.to_string()
            } else if let Some(f) = val.as_float() {
                if !f.is_finite() {
                    return Err(ScriptError::ResultTypeMismatch(
                        "non-finite float cannot convert to Decimal".to_owned(),
                    ));
                }
                format!("{f:.*}", usize::from(decimal_scale))
            } else if val.as_big_int().is_some() {
                intrinsics.bigint_to_string(ctx, &val).map_err(|e| {
                    map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
                })?
            } else {
                return Err(ScriptError::ResultTypeMismatch(format!(
                    "expected Decimal/number/string for Decimal formula, got {:?}",
                    val.type_of()
                )));
            };
            let parsed: Decimal = parse_decimal_flexible(&raw)
                .map_err(|e| ScriptError::ResultTypeMismatch(format!("invalid decimal: {e}")))?;
            let rounded = round_decimal_half_to_even(parsed, decimal_scale)
                .map_err(ScriptError::ResultTypeMismatch)?;
            // Verify fits scaled i64 storage encoding.
            let _ = rounded
                .to_scaled_i64(decimal_scale)
                .map_err(|e| ScriptError::ResultTypeMismatch(e.to_string()))?;
            Ok(CellValue::Decimal(rounded))
        }
        FormulaResultType::Float => {
            let f = if let Some(s) = intrinsics.try_unwrap_dec(ctx, &val).map_err(|e| {
                map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
            })? {
                s.parse::<f64>()
                    .map_err(|e| ScriptError::ResultTypeMismatch(e.to_string()))?
            } else if let Some(i) = val.as_int() {
                f64::from(i)
            } else if let Some(f) = val.as_float() {
                f
            } else {
                return Err(ScriptError::ResultTypeMismatch(format!(
                    "expected finite number for Float formula, got {:?}",
                    val.type_of()
                )));
            };
            CellValue::finite_float(f).map_err(|e| ScriptError::ResultTypeMismatch(e.to_string()))
        }
        FormulaResultType::Boolean => {
            if let Some(b) = val.as_bool() {
                Ok(CellValue::Boolean(b))
            } else {
                Err(ScriptError::ResultTypeMismatch(format!(
                    "expected boolean for Boolean formula, got {:?}",
                    val.type_of()
                )))
            }
        }
        FormulaResultType::Date => {
            let Some(s) = val.as_string() else {
                return Err(ScriptError::ResultTypeMismatch(format!(
                    "expected ISO date string for Date formula, got {:?}",
                    val.type_of()
                )));
            };
            let raw = s
                .to_string()
                .map_err(|e| ScriptError::ResultTypeMismatch(e.to_string()))?;
            let d: IsoDate = raw
                .trim()
                .parse()
                .map_err(|e| ScriptError::ResultTypeMismatch(format!("invalid ISO date: {e}")))?;
            Ok(CellValue::Date(d))
        }
        FormulaResultType::Json => {
            let Some(json_str) = intrinsics.json_stringify(ctx, val).map_err(|e| {
                map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
            })?
            else {
                return Ok(CellValue::Null);
            };
            if json_str.len() > MAX_JS_JSON_BYTES {
                return Err(ScriptError::ResultTypeMismatch(format!(
                    "JSON output exceeds {MAX_JS_JSON_BYTES} bytes"
                )));
            }
            let parsed: serde_json::Value = serde_json::from_str(&json_str)
                .map_err(|e| ScriptError::ResultTypeMismatch(e.to_string()))?;
            Ok(CellValue::Json(parsed))
        }
    }
}

/// Builds the read-only `ctx` JS object passed to formula/action executions.
pub(crate) fn build_query_ctx_js<'js>(
    ctx: &Ctx<'js>,
    qctx: &QueryContext,
) -> rquickjs::Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("localToday", qctx.local_today.to_string())?;
    #[allow(clippy::cast_precision_loss)]
    obj.set("nowMs", qctx.now_utc_ms as f64)?;
    obj.set("utcOffsetMinutes", i32::from(qctx.utc_offset_minutes))?;
    obj.set("locale", format!("{:?}", qctx.locale).to_lowercase())?;
    Ok(obj)
}

fn extract_i64_from_js<'js>(
    ctx: &Ctx<'js>,
    intrinsics: &SandboxIntrinsics,
    val: &Value<'js>,
    allow_date_obj: bool,
    limits: ScriptLimits,
    interrupt_reason: &AtomicU8,
) -> Result<i64, ScriptError> {
    // Strict upper bound `< 2^63` prevents `2 ** 63` (9223372036854775808.0) from saturating
    // silently to `i64::MAX`.
    const MIN_I64_F64: f64 = -9_223_372_036_854_775_808.0;
    const TWO_POW_63_F64: f64 = 9_223_372_036_854_775_808.0;

    if let Some(i) = val.as_int() {
        return Ok(i64::from(i));
    }
    if val.as_big_int().is_some() {
        let s = intrinsics.bigint_to_string(ctx, val).map_err(|e| {
            map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
        })?;
        return s.parse::<i64>().map_err(|_| {
            ScriptError::ResultTypeMismatch(format!("BigInt `{s}` out of i64 range"))
        });
    }
    if let Some(f) = val.as_float() {
        if !f.is_finite() || f.fract() != 0.0 {
            return Err(ScriptError::ResultTypeMismatch(format!(
                "expected exact integer, got {f}"
            )));
        }
        if !(MIN_I64_F64..TWO_POW_63_F64).contains(&f) {
            return Err(ScriptError::ResultTypeMismatch(format!(
                "number {f} out of i64 range"
            )));
        }
        #[allow(clippy::cast_possible_truncation)]
        return Ok(f as i64);
    }
    if let Some(dec_s) = intrinsics
        .try_unwrap_dec(ctx, val)
        .map_err(|e| map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire)))?
    {
        let d: Decimal = dec_s
            .parse()
            .map_err(|e| ScriptError::ResultTypeMismatch(format!("invalid decimal: {e}")))?;
        let scaled0 = d
            .rescale_exact(0)
            .map_err(|e| ScriptError::ResultTypeMismatch(format!("non-integer decimal: {e}")))?;
        return i64::try_from(scaled0.mantissa())
            .map_err(|_| ScriptError::ResultTypeMismatch("decimal out of i64 range".to_owned()));
    }
    if allow_date_obj
        && val.type_of() == Type::Object
        && let Some(ms) = intrinsics
            .date_get_time(ctx, val)
            .map_err(|e| map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire)))?
    {
        if !ms.is_finite() || ms.fract() != 0.0 {
            return Err(ScriptError::ResultTypeMismatch(
                "Date returned non-finite timestamp".to_owned(),
            ));
        }
        if !(MIN_I64_F64..TWO_POW_63_F64).contains(&ms) {
            return Err(ScriptError::ResultTypeMismatch(format!(
                "Date timestamp {ms} out of i64 range"
            )));
        }
        #[allow(clippy::cast_possible_truncation)]
        return Ok(ms as i64);
    }
    Err(ScriptError::ResultTypeMismatch(format!(
        "expected integer value, got {:?}",
        val.type_of()
    )))
}
