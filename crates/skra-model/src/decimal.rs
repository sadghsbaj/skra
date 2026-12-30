//! Exact fixed-point decimal arithmetic (`i128` mantissa, scale `0..=6`).
//!
//! Designed for financial and currency fields where IEEE-754 floating-point drift
//! is unacceptable, while mapping cleanly onto native SQLite `INTEGER` columns for
//! fast B-Tree indexing and ordering without custom collations.

use core::cmp::Ordering;
use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Maximum storage scale supported by Skra `Decimal` columns (`10^6`).
pub const MAX_DECIMAL_SCALE: u8 = 6;

/// Default storage scale for new `Decimal` columns (`4` fractional digits, range ±922 trillion).
pub const DEFAULT_DECIMAL_SCALE: u8 = 4;

/// Errors returned during [`Decimal`] parsing, rescaling, or arithmetic.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum DecimalError {
    /// Input string could not be parsed as a valid base-10 decimal.
    #[error("invalid decimal format: {0}")]
    InvalidFormat(String),
    /// Requested scale exceeds [`MAX_DECIMAL_SCALE`].
    #[error("decimal scale {0} exceeds maximum {MAX_DECIMAL_SCALE}")]
    ScaleOutOfRange(u8),
    /// Rescaling to a smaller scale would discard non-zero fractional digits.
    #[error("rescaling would lose precision")]
    PrecisionLoss,
    /// Value overflowed the representable `i64` storage or `i128` arithmetic range.
    #[error("decimal overflow")]
    Overflow,
    /// Attempted to divide by zero.
    #[error("division by zero")]
    DivisionByZero,
}

/// Exact base-10 fixed-point number represented as `mantissa * 10^(-scale)`.
#[derive(Clone, Copy, Debug)]
pub struct Decimal {
    mantissa: i128,
    scale: u8,
}

impl Decimal {
    /// Creates a [`Decimal`] from an `i128` mantissa and scale `0..=MAX_DECIMAL_SCALE`.
    ///
    /// # Errors
    /// Returns [`DecimalError::ScaleOutOfRange`] if `scale > MAX_DECIMAL_SCALE`.
    pub const fn new(mantissa: i128, scale: u8) -> Result<Self, DecimalError> {
        if scale > MAX_DECIMAL_SCALE {
            return Err(DecimalError::ScaleOutOfRange(scale));
        }
        Ok(Self { mantissa, scale })
    }

    /// Creates a [`Decimal`] from an SQLite-stored scaled `i64`.
    ///
    /// # Errors
    /// Returns [`DecimalError::ScaleOutOfRange`] if `scale > MAX_DECIMAL_SCALE`.
    pub const fn from_scaled_i64(value: i64, scale: u8) -> Result<Self, DecimalError> {
        Self::new(value as i128, scale)
    }

    /// Returns the unscaled mantissa.
    #[must_use]
    pub const fn mantissa(&self) -> i128 {
        self.mantissa
    }

    /// Returns the fractional digit scale (`0..=MAX_DECIMAL_SCALE`).
    #[must_use]
    pub const fn scale(&self) -> u8 {
        self.scale
    }

    /// Rescales losslessly to `target_scale`.
    ///
    /// # Errors
    /// Returns [`DecimalError::ScaleOutOfRange`], [`DecimalError::Overflow`], or
    /// [`DecimalError::PrecisionLoss`] if reducing scale would drop non-zero digits.
    pub fn rescale_exact(&self, target_scale: u8) -> Result<Self, DecimalError> {
        if target_scale > MAX_DECIMAL_SCALE {
            return Err(DecimalError::ScaleOutOfRange(target_scale));
        }
        match target_scale.cmp(&self.scale) {
            Ordering::Equal => Ok(*self),
            Ordering::Greater => {
                let factor = pow10_i128(target_scale - self.scale);
                let mantissa = self
                    .mantissa
                    .checked_mul(factor)
                    .ok_or(DecimalError::Overflow)?;
                Ok(Self {
                    mantissa,
                    scale: target_scale,
                })
            }
            Ordering::Less => {
                let factor = pow10_i128(self.scale - target_scale);
                if self.mantissa % factor != 0 {
                    return Err(DecimalError::PrecisionLoss);
                }
                Ok(Self {
                    mantissa: self.mantissa / factor,
                    scale: target_scale,
                })
            }
        }
    }

    /// Converts this value into a scaled `i64` suitable for SQLite `INTEGER` storage.
    ///
    /// # Errors
    /// Returns [`DecimalError::PrecisionLoss`] if `target_scale` would drop non-zero digits,
    /// or [`DecimalError::Overflow`] if the scaled value does not fit in `i64`.
    pub fn to_scaled_i64(&self, target_scale: u8) -> Result<i64, DecimalError> {
        let rescaled = self.rescale_exact(target_scale)?;
        i64::try_from(rescaled.mantissa).map_err(|_| DecimalError::Overflow)
    }

    /// Exact checked addition.
    ///
    /// # Errors
    /// Returns [`DecimalError::Overflow`] on `i128` overflow.
    pub fn checked_add(self, rhs: Self) -> Result<Self, DecimalError> {
        let scale = self.scale.max(rhs.scale);
        let a = self.rescale_exact(scale)?;
        let b = rhs.rescale_exact(scale)?;
        let mantissa = a
            .mantissa
            .checked_add(b.mantissa)
            .ok_or(DecimalError::Overflow)?;
        Ok(Self { mantissa, scale })
    }

    /// Exact checked subtraction.
    ///
    /// # Errors
    /// Returns [`DecimalError::Overflow`] on `i128` overflow.
    pub fn checked_sub(self, rhs: Self) -> Result<Self, DecimalError> {
        let scale = self.scale.max(rhs.scale);
        let a = self.rescale_exact(scale)?;
        let b = rhs.rescale_exact(scale)?;
        let mantissa = a
            .mantissa
            .checked_sub(b.mantissa)
            .ok_or(DecimalError::Overflow)?;
        Ok(Self { mantissa, scale })
    }

    /// Exact checked negation.
    ///
    /// # Errors
    /// Returns [`DecimalError::Overflow`] if the mantissa is `i128::MIN`.
    pub fn checked_neg(self) -> Result<Self, DecimalError> {
        let mantissa = self.mantissa.checked_neg().ok_or(DecimalError::Overflow)?;
        Ok(Self {
            mantissa,
            scale: self.scale,
        })
    }

    /// Exact checked absolute value.
    ///
    /// # Errors
    /// Returns [`DecimalError::Overflow`] if the mantissa is `i128::MIN`.
    pub fn checked_abs(self) -> Result<Self, DecimalError> {
        let mantissa = self.mantissa.checked_abs().ok_or(DecimalError::Overflow)?;
        Ok(Self {
            mantissa,
            scale: self.scale,
        })
    }

    /// Rounds this value to `target_scale` using exact half-to-even (banker's rounding).
    ///
    /// # Errors
    /// Returns [`DecimalError::ScaleOutOfRange`] if `target_scale > MAX_DECIMAL_SCALE`, or
    /// [`DecimalError::Overflow`] if scaling up overflows `i128`.
    pub fn round_half_to_even(self, target_scale: u8) -> Result<Self, DecimalError> {
        if target_scale > MAX_DECIMAL_SCALE {
            return Err(DecimalError::ScaleOutOfRange(target_scale));
        }
        match target_scale.cmp(&self.scale) {
            Ordering::Equal => Ok(self),
            Ordering::Greater => {
                let factor = pow10_i128(target_scale - self.scale);
                let mantissa = self
                    .mantissa
                    .checked_mul(factor)
                    .ok_or(DecimalError::Overflow)?;
                Ok(Self {
                    mantissa,
                    scale: target_scale,
                })
            }
            Ordering::Less => {
                let divisor = pow10_u128(self.scale - target_scale);
                let mantissa = div_u128_half_to_even_to_i128(
                    self.mantissa.unsigned_abs(),
                    divisor,
                    self.mantissa < 0,
                )?;
                Ok(Self {
                    mantissa,
                    scale: target_scale,
                })
            }
        }
    }

    /// Exact checked multiplication.
    ///
    /// If `self.scale() + rhs.scale() > MAX_DECIMAL_SCALE`, the exact product is rounded
    /// using half-to-even (banker's rounding) to [`MAX_DECIMAL_SCALE`].
    ///
    /// # Errors
    /// Returns [`DecimalError::Overflow`] if the resulting mantissa overflows `i128`.
    pub fn checked_mul(self, rhs: Self) -> Result<Self, DecimalError> {
        let raw_scale = self.scale + rhs.scale;
        if self.mantissa == 0 || rhs.mantissa == 0 {
            return Ok(Self {
                mantissa: 0,
                scale: raw_scale.min(MAX_DECIMAL_SCALE),
            });
        }
        if raw_scale <= MAX_DECIMAL_SCALE {
            let mantissa = self
                .mantissa
                .checked_mul(rhs.mantissa)
                .ok_or(DecimalError::Overflow)?;
            return Ok(Self {
                mantissa,
                scale: raw_scale,
            });
        }
        let negative = (self.mantissa < 0) ^ (rhs.mantissa < 0);
        let divisor = pow10_u128(raw_scale - MAX_DECIMAL_SCALE);
        let abs_a = self.mantissa.unsigned_abs();
        let abs_b = rhs.mantissa.unsigned_abs();
        let mantissa = if let Some(abs_prod) = abs_a.checked_mul(abs_b) {
            div_u128_half_to_even_to_i128(abs_prod, divisor, negative)?
        } else {
            let (hi, lo) = wide_mul_u128(abs_a, abs_b);
            div_u256_small_half_to_even_to_i128(hi, lo, divisor, negative)?
        };
        Ok(Self {
            mantissa,
            scale: MAX_DECIMAL_SCALE,
        })
    }

    /// Exact checked division rounded using half-to-even (banker's rounding) to `target_scale`.
    ///
    /// # Errors
    /// Returns [`DecimalError::ScaleOutOfRange`] if `target_scale > MAX_DECIMAL_SCALE`,
    /// [`DecimalError::DivisionByZero`] if `rhs.mantissa() == 0`, or
    /// [`DecimalError::Overflow`] if the rounded quotient does not fit in `i128`.
    pub fn checked_div(self, rhs: Self, target_scale: u8) -> Result<Self, DecimalError> {
        if target_scale > MAX_DECIMAL_SCALE {
            return Err(DecimalError::ScaleOutOfRange(target_scale));
        }
        if rhs.mantissa == 0 {
            return Err(DecimalError::DivisionByZero);
        }
        if self.mantissa == 0 {
            return Ok(Self {
                mantissa: 0,
                scale: target_scale,
            });
        }

        let negative = (self.mantissa < 0) ^ (rhs.mantissa < 0);
        let abs_a = self.mantissa.unsigned_abs();
        let abs_b = rhs.mantissa.unsigned_abs();
        let shift = i16::from(rhs.scale) + i16::from(target_scale) - i16::from(self.scale);

        let mantissa = if shift >= 0 {
            let shift_u8 = u8::try_from(shift).map_err(|_| DecimalError::Overflow)?;
            let factor = pow10_u128(shift_u8);
            if let Some(scaled_a) = abs_a.checked_mul(factor) {
                div_u128_half_to_even_to_i128(scaled_a, abs_b, negative)?
            } else {
                let mut q = abs_a / abs_b;
                let mut r = abs_a % abs_b;
                for _ in 0..shift_u8 {
                    let (digit, next_r) = mul10_divmod_u128(r, abs_b);
                    q = q
                        .checked_mul(10)
                        .and_then(|v| v.checked_add(digit))
                        .ok_or(DecimalError::Overflow)?;
                    r = next_r;
                }
                round_quotient_to_i128(q, r, abs_b, negative)?
            }
        } else {
            let neg_shift_u8 = u8::try_from(-shift).map_err(|_| DecimalError::Overflow)?;
            let factor = pow10_u128(neg_shift_u8);
            if let Some(scaled_b) = abs_b.checked_mul(factor) {
                div_u128_half_to_even_to_i128(abs_a, scaled_b, negative)?
            } else {
                // `abs_a <= 2^127` and `abs_b * 10^k >= 2^128` (strictly greater because `5^k`
                // cannot divide `2^128`), so `abs_a / (abs_b * 10^k) < 0.5`, which rounds to `0`.
                0
            }
        };

        Ok(Self {
            mantissa,
            scale: target_scale,
        })
    }
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Decimal {}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.scale.cmp(&other.scale) {
            Ordering::Equal => self.mantissa.cmp(&other.mantissa),
            Ordering::Less => {
                let factor = pow10_i128(other.scale - self.scale);
                match self.mantissa.checked_mul(factor) {
                    Some(scaled) => scaled.cmp(&other.mantissa),
                    None => {
                        if self.mantissa > 0 {
                            Ordering::Greater
                        } else {
                            Ordering::Less
                        }
                    }
                }
            }
            Ordering::Greater => {
                let factor = pow10_i128(self.scale - other.scale);
                match other.mantissa.checked_mul(factor) {
                    Some(scaled) => self.mantissa.cmp(&scaled),
                    None => {
                        if other.mantissa > 0 {
                            Ordering::Less
                        } else {
                            Ordering::Greater
                        }
                    }
                }
            }
        }
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.scale == 0 {
            return write!(f, "{}", self.mantissa);
        }
        let divisor = pow10_u128(self.scale);
        let negative = self.mantissa < 0;
        let abs = self.mantissa.unsigned_abs();
        let int_part = abs / divisor;
        let frac_part = abs % divisor;
        let width = usize::from(self.scale);
        if negative {
            write!(f, "-{int_part}.{frac_part:0width$}")
        } else {
            write!(f, "{int_part}.{frac_part:0width$}")
        }
    }
}

impl FromStr for Decimal {
    type Err = DecimalError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(DecimalError::InvalidFormat(raw.to_owned()));
        }

        let (negative, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else if let Some(r) = s.strip_prefix('+') {
            (false, r)
        } else {
            (false, s)
        };

        if rest.is_empty() {
            return Err(DecimalError::InvalidFormat(raw.to_owned()));
        }

        let mut parts = rest.split('.');
        let int_str = parts
            .next()
            .ok_or_else(|| DecimalError::InvalidFormat(raw.to_owned()))?;
        let frac_str = parts.next();
        if parts.next().is_some() {
            return Err(DecimalError::InvalidFormat(raw.to_owned()));
        }

        if int_str.is_empty() && frac_str.is_none_or(str::is_empty) {
            return Err(DecimalError::InvalidFormat(raw.to_owned()));
        }
        if !int_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(DecimalError::InvalidFormat(raw.to_owned()));
        }

        let frac_trimmed = match frac_str {
            None => "",
            Some(f) => {
                if !f.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(DecimalError::InvalidFormat(raw.to_owned()));
                }
                // Strip trailing zeros beyond MAX_DECIMAL_SCALE so "1.5000000" still parses losslessly.
                if f.len() > usize::from(MAX_DECIMAL_SCALE) {
                    let trimmed = f.trim_end_matches('0');
                    if trimmed.len() > usize::from(MAX_DECIMAL_SCALE) {
                        return Err(DecimalError::PrecisionLoss);
                    }
                    trimmed
                } else {
                    f
                }
            }
        };

        let scale = u8::try_from(frac_trimmed.len())
            .map_err(|_| DecimalError::ScaleOutOfRange(MAX_DECIMAL_SCALE))?;

        let mut mantissa: i128 = 0;
        for b in int_str.bytes().chain(frac_trimmed.bytes()) {
            let digit = i128::from(b - b'0');
            mantissa = if negative {
                mantissa
                    .checked_mul(10)
                    .and_then(|v| v.checked_sub(digit))
                    .ok_or(DecimalError::Overflow)?
            } else {
                mantissa
                    .checked_mul(10)
                    .and_then(|v| v.checked_add(digit))
                    .ok_or(DecimalError::Overflow)?
            };
        }

        Ok(Self { mantissa, scale })
    }
}

impl Serialize for Decimal {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Decimal {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::from_str(&s).map_err(serde::de::Error::custom)
    }
}

const fn pow10_i128(exp: u8) -> i128 {
    10_i128.pow(exp as u32)
}

const fn pow10_u128(exp: u8) -> u128 {
    10_u128.pow(exp as u32)
}

fn div_u128_half_to_even_to_i128(
    abs_num: u128,
    abs_den: u128,
    negative: bool,
) -> Result<i128, DecimalError> {
    let q = abs_num / abs_den;
    let r = abs_num % abs_den;
    round_quotient_to_i128(q, r, abs_den, negative)
}

fn round_quotient_to_i128(
    q: u128,
    r: u128,
    abs_den: u128,
    negative: bool,
) -> Result<i128, DecimalError> {
    let rounded_abs = if r == 0 {
        q
    } else {
        // Equivalent to comparing `2 * r` against `abs_den`, without overflow for any `u128`.
        let round_away = match r.cmp(&(abs_den - r)) {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal => !q.is_multiple_of(2),
        };
        if round_away {
            q.checked_add(1).ok_or(DecimalError::Overflow)?
        } else {
            q
        }
    };

    if !negative {
        i128::try_from(rounded_abs).map_err(|_| DecimalError::Overflow)
    } else if rounded_abs == 0 {
        Ok(0)
    } else if rounded_abs == i128::MIN.unsigned_abs() {
        Ok(i128::MIN)
    } else {
        i128::try_from(rounded_abs)
            .ok()
            .and_then(i128::checked_neg)
            .ok_or(DecimalError::Overflow)
    }
}

const fn wide_mul_u128(a: u128, b: u128) -> (u128, u128) {
    let mask = 0xFFFF_FFFF_FFFF_FFFF_u128;
    let a_lo = a & mask;
    let a_hi = a >> 64;
    let b_lo = b & mask;
    let b_hi = b >> 64;

    let ll = a_lo * b_lo;
    let lh = a_lo * b_hi;
    let hl = a_hi * b_lo;
    let hh = a_hi * b_hi;

    let mid = (ll >> 64) + (lh & mask) + (hl & mask);
    let lo = (ll & mask) | ((mid & mask) << 64);
    let hi = hh + (lh >> 64) + (hl >> 64) + (mid >> 64);
    (hi, lo)
}

fn div_u256_small_half_to_even_to_i128(
    hi: u128,
    lo: u128,
    divisor: u128,
    negative: bool,
) -> Result<i128, DecimalError> {
    if hi >= divisor {
        return Err(DecimalError::Overflow);
    }
    let mask = 0xFFFF_FFFF_FFFF_FFFF_u128;
    let t1 = (hi << 64) | (lo >> 64);
    let q_hi = t1 / divisor;
    let r1 = t1 % divisor;
    let t2 = (r1 << 64) | (lo & mask);
    let q_lo = t2 / divisor;
    let r = t2 % divisor;
    let q = (q_hi << 64) | q_lo;
    round_quotient_to_i128(q, r, divisor, negative)
}

const fn add_mod_u128(a: u128, b: u128, modulus: u128) -> (u128, u128) {
    let gap = modulus - b;
    if a >= gap { (1, a - gap) } else { (0, a + b) }
}

const fn mul10_divmod_u128(r: u128, modulus: u128) -> (u128, u128) {
    let (c2, r2) = add_mod_u128(r, r, modulus);
    let (c4, r4) = add_mod_u128(r2, r2, modulus);
    let (c8, r8) = add_mod_u128(r4, r4, modulus);
    let (c10, r10) = add_mod_u128(r8, r2, modulus);
    let digit = 5 * c2 + 2 * c4 + c8 + c10;
    (digit, r10)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn exact_finance_math_has_no_float_drift() -> Result<(), DecimalError> {
        let a: Decimal = "0.10".parse()?;
        let b: Decimal = "0.20".parse()?;
        let c: Decimal = "0.30".parse()?;
        assert_eq!(a.checked_add(b)?, c);
        assert_eq!(a.checked_add(b)?.to_string(), "0.30");
        Ok(())
    }

    #[test]
    fn parse_and_format_negative_values_below_one() -> Result<(), DecimalError> {
        let d: Decimal = "-0.05".parse()?;
        assert_eq!(d.mantissa(), -5);
        assert_eq!(d.scale(), 2);
        assert_eq!(d.to_string(), "-0.05");
        assert_eq!(d.to_scaled_i64(4)?, -500);
        Ok(())
    }

    #[test]
    fn rescale_detects_precision_loss() -> Result<(), DecimalError> {
        let d: Decimal = "12.3450".parse()?;
        assert_eq!(d.rescale_exact(3)?.to_string(), "12.345");
        assert_eq!(d.rescale_exact(2), Err(DecimalError::PrecisionLoss));
        Ok(())
    }

    #[test]
    fn parse_rejects_malformed_inputs() {
        for bad in [
            "",
            " ",
            ".",
            "-",
            "+",
            "1.2.3",
            "NaN",
            "1e5",
            "12.1234567",
            "50€",
        ] {
            assert!(
                bad.parse::<Decimal>().is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn cross_scale_ord_and_eq_near_i128_extrema_do_not_overflow() -> Result<(), DecimalError> {
        let huge_s0 = Decimal::new(i128::MAX, 0)?;
        let huge_s6 = Decimal::new(i128::MAX, MAX_DECIMAL_SCALE)?;
        assert!(huge_s0 > huge_s6);
        assert!(huge_s6 < huge_s0);
        assert_ne!(huge_s0, huge_s6);

        let tiny_s0 = Decimal::new(i128::MIN, 0)?;
        let tiny_s6 = Decimal::new(i128::MIN, MAX_DECIMAL_SCALE)?;
        assert!(tiny_s0 < tiny_s6);
        assert!(tiny_s6 > tiny_s0);
        assert_ne!(tiny_s0, tiny_s6);

        // Exact i128::MIN parse & display roundtrip.
        let min_str = i128::MIN.to_string();
        let parsed_min: Decimal = min_str.parse()?;
        assert_eq!(parsed_min, tiny_s0);
        assert_eq!(parsed_min.to_string(), min_str);
        Ok(())
    }

    #[test]
    fn round_half_to_even_handles_positive_and_negative_ties() -> Result<(), DecimalError> {
        // Positive ties round to even.
        assert_eq!(
            "2.5".parse::<Decimal>()?.round_half_to_even(0)?.to_string(),
            "2"
        );
        assert_eq!(
            "3.5".parse::<Decimal>()?.round_half_to_even(0)?.to_string(),
            "4"
        );
        assert_eq!(
            "0.005"
                .parse::<Decimal>()?
                .round_half_to_even(2)?
                .to_string(),
            "0.00"
        );
        assert_eq!(
            "0.015"
                .parse::<Decimal>()?
                .round_half_to_even(2)?
                .to_string(),
            "0.02"
        );
        assert_eq!(
            "1.235"
                .parse::<Decimal>()?
                .round_half_to_even(2)?
                .to_string(),
            "1.24"
        );
        assert_eq!(
            "1.245"
                .parse::<Decimal>()?
                .round_half_to_even(2)?
                .to_string(),
            "1.24"
        );
        assert_eq!(
            "1.2451"
                .parse::<Decimal>()?
                .round_half_to_even(2)?
                .to_string(),
            "1.25"
        );

        // Negative ties also round to even.
        assert_eq!(
            "-2.5"
                .parse::<Decimal>()?
                .round_half_to_even(0)?
                .to_string(),
            "-2"
        );
        assert_eq!(
            "-3.5"
                .parse::<Decimal>()?
                .round_half_to_even(0)?
                .to_string(),
            "-4"
        );
        assert_eq!(
            "-0.005"
                .parse::<Decimal>()?
                .round_half_to_even(2)?
                .to_string(),
            "0.00"
        );
        assert_eq!(
            "-0.015"
                .parse::<Decimal>()?
                .round_half_to_even(2)?
                .to_string(),
            "-0.02"
        );
        assert_eq!(
            "-1.245"
                .parse::<Decimal>()?
                .round_half_to_even(2)?
                .to_string(),
            "-1.24"
        );
        assert_eq!(
            "-1.235"
                .parse::<Decimal>()?
                .round_half_to_even(2)?
                .to_string(),
            "-1.24"
        );

        // Scaling up appends exact zeros; out-of-range scale fails closed.
        assert_eq!(
            "1.2".parse::<Decimal>()?.round_half_to_even(4)?.to_string(),
            "1.2000"
        );
        assert_eq!(
            "1.2"
                .parse::<Decimal>()?
                .round_half_to_even(MAX_DECIMAL_SCALE + 1),
            Err(DecimalError::ScaleOutOfRange(MAX_DECIMAL_SCALE + 1))
        );
        assert_eq!(
            Decimal::new(i128::MAX, 0)?.round_half_to_even(1),
            Err(DecimalError::Overflow)
        );
        Ok(())
    }

    #[test]
    fn checked_neg_and_checked_abs_handle_extrema() -> Result<(), DecimalError> {
        let neg: Decimal = "-42.50".parse()?;
        assert_eq!(neg.checked_neg()?.to_string(), "42.50");
        assert_eq!(neg.checked_abs()?.to_string(), "42.50");
        let pos: Decimal = "42.50".parse()?;
        assert_eq!(pos.checked_neg()?.to_string(), "-42.50");
        assert_eq!(pos.checked_abs()?.to_string(), "42.50");
        let zero: Decimal = "0.00".parse()?;
        assert_eq!(zero.checked_neg()?.to_string(), "0.00");
        assert_eq!(zero.checked_abs()?.to_string(), "0.00");

        let min = Decimal::new(i128::MIN, 2)?;
        assert_eq!(min.checked_neg(), Err(DecimalError::Overflow));
        assert_eq!(min.checked_abs(), Err(DecimalError::Overflow));
        Ok(())
    }

    #[test]
    fn checked_mul_handles_exact_and_scale_overflow_rounding() -> Result<(), DecimalError> {
        let a: Decimal = "120".parse()?;
        let b: Decimal = "1.19".parse()?;
        assert_eq!(a.checked_mul(b)?.to_string(), "142.80");

        // Scale 4 * scale 4 -> scale 8 -> rounded half-to-even to MAX_DECIMAL_SCALE (6).
        // 0.0005 * 0.0005 = 0.00000025 -> rounds to 0.000000 (tie? 0.25 < 0.5 -> 0).
        let small: Decimal = "0.0005".parse()?;
        assert_eq!(small.checked_mul(small)?.to_string(), "0.000000");

        // 0.0005 * 0.0010 = 0.00000050 -> exact half to even (0 is even) -> 0.000000.
        let half_even: Decimal = "0.0005".parse()?;
        let one_thou: Decimal = "0.0010".parse()?;
        assert_eq!(half_even.checked_mul(one_thou)?.to_string(), "0.000000");

        // 0.0015 * 0.0010 = 0.00000150 -> exact half to even (1 is odd -> 2) -> 0.000002.
        let half_odd: Decimal = "0.0015".parse()?;
        assert_eq!(half_odd.checked_mul(one_thou)?.to_string(), "0.000002");
        assert_eq!(
            half_odd.checked_neg()?.checked_mul(one_thou)?.to_string(),
            "-0.000002"
        );

        // Wide product near i128::MAX * 1.000000 succeeds without spurious intermediate overflow.
        let huge = Decimal::new(i128::MAX, MAX_DECIMAL_SCALE)?;
        let one_s6: Decimal = "1.000000".parse()?;
        assert_eq!(huge.checked_mul(one_s6)?, huge);

        let two_s6: Decimal = "2.000000".parse()?;
        assert_eq!(huge.checked_mul(two_s6), Err(DecimalError::Overflow));

        // Zero keeps clamped scale.
        let z: Decimal = "0.000000".parse()?;
        assert_eq!(z.checked_mul(one_s6)?.to_string(), "0.000000");
        Ok(())
    }

    #[test]
    fn checked_div_handles_rounding_zero_and_i128_extrema() -> Result<(), DecimalError> {
        let hundred: Decimal = "100".parse()?;
        let three: Decimal = "3".parse()?;
        assert_eq!(hundred.checked_div(three, 2)?.to_string(), "33.33");
        assert_eq!(hundred.checked_div(three, 6)?.to_string(), "33.333333");

        let two_hundred: Decimal = "200".parse()?;
        assert_eq!(two_hundred.checked_div(three, 2)?.to_string(), "66.67");
        assert_eq!(
            two_hundred
                .checked_neg()?
                .checked_div(three, 2)?
                .to_string(),
            "-66.67"
        );

        // Exact half-to-even ties in division: 5/2 = 2.5 -> 2, 7/2 = 3.5 -> 4.
        let five: Decimal = "5".parse()?;
        let seven: Decimal = "7".parse()?;
        let two: Decimal = "2".parse()?;
        let neg_two: Decimal = "-2".parse()?;
        assert_eq!(five.checked_div(two, 0)?.to_string(), "2");
        assert_eq!(seven.checked_div(two, 0)?.to_string(), "4");
        assert_eq!(five.checked_div(neg_two, 0)?.to_string(), "-2");
        assert_eq!(seven.checked_div(neg_two, 0)?.to_string(), "-4");

        // Division by zero & out-of-range scale.
        let zero: Decimal = "0".parse()?;
        assert_eq!(
            hundred.checked_div(zero, 2),
            Err(DecimalError::DivisionByZero)
        );
        assert_eq!(
            hundred.checked_div(three, MAX_DECIMAL_SCALE + 1),
            Err(DecimalError::ScaleOutOfRange(MAX_DECIMAL_SCALE + 1))
        );

        // i128::MIN / negative denominator edge cases.
        let min_s0 = Decimal::new(i128::MIN, 0)?;
        let min_s6 = Decimal::new(i128::MIN, MAX_DECIMAL_SCALE)?;
        let one: Decimal = "1".parse()?;
        let neg_one: Decimal = "-1".parse()?;
        assert_eq!(min_s0.checked_div(one, 0)?, min_s0);
        assert_eq!(min_s0.checked_div(neg_one, 0), Err(DecimalError::Overflow));
        assert_eq!(min_s0.checked_div(min_s0, 2)?.to_string(), "1.00");
        assert_eq!(min_s6.checked_div(min_s0, 0)?.to_string(), "0");
        assert_eq!(
            Decimal::new(i128::MAX, 0)?
                .checked_div(min_s0, 0)?
                .to_string(),
            "-1"
        );
        Ok(())
    }

    proptest! {
        #[test]
        fn scaled_i64_roundtrip_preserves_value(val in i64::MIN / 2..i64::MAX / 2, scale in 0u8..=MAX_DECIMAL_SCALE) {
            let dec = Decimal::from_scaled_i64(val, scale).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let formatted = dec.to_string();
            let parsed: Decimal = formatted.parse().map_err(|e: DecimalError| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(dec, parsed);
            prop_assert_eq!(parsed.to_scaled_i64(scale).map_err(|e| TestCaseError::fail(e.to_string()))?, val);
        }
    }
}
