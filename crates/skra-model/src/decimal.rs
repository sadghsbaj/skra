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
