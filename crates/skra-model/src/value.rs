//! Typed cell values and validated calendar dates (`IsoDate`).

use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::decimal::Decimal;
use crate::error::ModelError;
use crate::ids::{BlobHash, RecordId};

/// Validated timezone-independent calendar date (`YYYY-MM-DD`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IsoDate {
    year: i32,
    month: u8,
    day: u8,
}

impl IsoDate {
    /// Constructs a validated calendar [`IsoDate`].
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidIsoDate`] if the calendar date is out of range
    /// (including leap-year rules for February 29).
    pub fn new(year: i32, month: u8, day: u8) -> Result<Self, ModelError> {
        if !(1..=9999).contains(&year) || !(1..=12).contains(&month) {
            return Err(ModelError::InvalidIsoDate(format!(
                "{year:04}-{month:02}-{day:02}"
            )));
        }
        let max_day = days_in_month(year, month);
        if day < 1 || day > max_day {
            return Err(ModelError::InvalidIsoDate(format!(
                "{year:04}-{month:02}-{day:02}"
            )));
        }
        Ok(Self { year, month, day })
    }

    /// Returns the calendar year (`1..=9999`).
    #[must_use]
    pub const fn year(self) -> i32 {
        self.year
    }

    /// Returns the calendar month (`1..=12`).
    #[must_use]
    pub const fn month(self) -> u8 {
        self.month
    }

    /// Returns the day of month (`1..=31`).
    #[must_use]
    pub const fn day(self) -> u8 {
        self.day
    }
}

impl fmt::Debug for IsoDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "IsoDate({:04}-{:02}-{:02})",
            self.year, self.month, self.day
        )
    }
}

impl fmt::Display for IsoDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl FromStr for IsoDate {
    type Err = ModelError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let s = raw.trim();
        let bytes = s.as_bytes();
        if bytes.len() != 10
            || bytes[4] != b'-'
            || bytes[7] != b'-'
            || !bytes[0..4].iter().all(u8::is_ascii_digit)
            || !bytes[5..7].iter().all(u8::is_ascii_digit)
            || !bytes[8..10].iter().all(u8::is_ascii_digit)
        {
            return Err(ModelError::InvalidIsoDate(raw.to_owned()));
        }
        let year: i32 = s[0..4]
            .parse()
            .map_err(|_| ModelError::InvalidIsoDate(raw.to_owned()))?;
        let month: u8 = s[5..7]
            .parse()
            .map_err(|_| ModelError::InvalidIsoDate(raw.to_owned()))?;
        let day: u8 = s[8..10]
            .parse()
            .map_err(|_| ModelError::InvalidIsoDate(raw.to_owned()))?;
        Self::new(year, month, day)
    }
}

impl Serialize for IsoDate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for IsoDate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::from_str(&s).map_err(serde::de::Error::custom)
    }
}

const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Typed runtime representation of a single database cell value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum CellValue {
    /// SQL `NULL` / empty cell.
    Null,
    /// UTF-8 text value.
    Text(String),
    /// 64-bit signed integer.
    Integer(i64),
    /// Exact fixed-point decimal.
    Decimal(Decimal),
    /// Finite IEEE-754 double.
    Float(#[serde(with = "finite_f64")] f64),
    /// Boolean value.
    Boolean(bool),
    /// Validated ISO-8601 calendar date.
    Date(IsoDate),
    /// UTC timestamp in milliseconds since UNIX epoch.
    DateTime(i64),
    /// Signed duration in milliseconds.
    Duration(i64),
    /// Selected option ID.
    SingleSelect(String),
    /// Selected option IDs (canonicalized when persisted).
    MultiSelect(Vec<String>),
    /// Foreign-key reference to a target record.
    Relation(RecordId),
    /// List of content-addressed attachment hashes.
    Attachments(Vec<BlobHash>),
    /// Validated JSON value.
    Json(serde_json::Value),
}

impl CellValue {
    /// Constructs a [`CellValue::Float`] only if `value` is finite.
    ///
    /// # Errors
    /// Returns [`ModelError::NonFiniteFloat`] if `value` is NaN or infinite.
    pub fn finite_float(value: f64) -> Result<Self, ModelError> {
        if !value.is_finite() {
            return Err(ModelError::NonFiniteFloat);
        }
        Ok(Self::Float(value))
    }

    /// Returns `true` if this value is [`CellValue::Null`].
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

mod finite_f64 {
    use serde::{Deserialize, Deserializer, Serializer, de, ser};

    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub(super) fn serialize<S: Serializer>(val: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        if !val.is_finite() {
            return Err(ser::Error::custom("non-finite float is not permitted"));
        }
        serializer.serialize_f64(*val)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        let val = f64::deserialize(deserializer)?;
        if !val.is_finite() {
            return Err(de::Error::custom("non-finite float is not permitted"));
        }
        Ok(val)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_date_validates_leap_years() -> Result<(), ModelError> {
        assert_eq!("2024-02-29".parse::<IsoDate>()?.to_string(), "2024-02-29");
        assert_eq!("2000-02-29".parse::<IsoDate>()?.to_string(), "2000-02-29");
        assert!("2025-02-29".parse::<IsoDate>().is_err());
        assert!("1900-02-29".parse::<IsoDate>().is_err());
        assert!("2026-13-01".parse::<IsoDate>().is_err());
        assert!("2026-04-31".parse::<IsoDate>().is_err());
        assert!("+202-+1-+5".parse::<IsoDate>().is_err());
        assert!("-202-01-01".parse::<IsoDate>().is_err());
        Ok(())
    }

    #[test]
    fn finite_float_rejects_nan_and_infinity() {
        assert!(CellValue::finite_float(f64::NAN).is_err());
        assert!(CellValue::finite_float(f64::INFINITY).is_err());
        assert!(CellValue::finite_float(f64::NEG_INFINITY).is_err());
        assert!(CellValue::finite_float(42.5).is_ok());
    }
}
