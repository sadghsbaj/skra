//! Typed cell values, decoded records, and validated calendar dates (`IsoDate`) with
//! deterministic Gregorian calendar arithmetic.

use core::fmt;
use core::str::FromStr;
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::decimal::Decimal;
use crate::error::ModelError;
use crate::ids::{BlobHash, ColumnId, RecordId, TableId};

/// Day of week for locale-aware calendar calculations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weekday {
    /// Monday.
    Mon,
    /// Tuesday.
    Tue,
    /// Wednesday.
    Wed,
    /// Thursday.
    Thu,
    /// Friday.
    Fri,
    /// Saturday.
    Sat,
    /// Sunday.
    Sun,
}

impl Weekday {
    /// Returns ISO day index (`0 = Mon .. 6 = Sun`).
    #[must_use]
    pub const fn num_days_from_monday(self) -> i32 {
        match self {
            Self::Mon => 0,
            Self::Tue => 1,
            Self::Wed => 2,
            Self::Thu => 3,
            Self::Fri => 4,
            Self::Sat => 5,
            Self::Sun => 6,
        }
    }

    const fn from_days_from_monday(idx: i32) -> Self {
        match idx.rem_euclid(7) {
            0 => Self::Mon,
            1 => Self::Tue,
            2 => Self::Wed,
            3 => Self::Thu,
            4 => Self::Fri,
            5 => Self::Sat,
            _ => Self::Sun,
        }
    }
}

/// Validated timezone-independent calendar date (`YYYY-MM-DD`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IsoDate {
    year: i32,
    month: u8,
    day: u8,
}

impl IsoDate {
    /// Canonical Unix epoch calendar date (`1970-01-01`).
    pub const UNIX_EPOCH: Self = Self {
        year: 1970,
        month: 1,
        day: 1,
    };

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

    /// Converts this Gregorian date into signed days since `1970-01-01` (Howard Hinnant algorithm).
    #[must_use]
    pub const fn to_days_since_epoch(self) -> i32 {
        let y = self.year - if self.month <= 2 { 1 } else { 0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let m = self.month as i32;
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + (self.day as i32) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    /// Converts signed days since `1970-01-01` back into a validated [`IsoDate`].
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidIsoDate`] if the resulting year falls outside `1..=9999`.
    pub fn from_days_since_epoch(days: i32) -> Result<Self, ModelError> {
        let z = i64::from(days) + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = mp + if mp < 10 { 3 } else { -9 };
        let year = y + i64::from(m <= 2);
        let year_i32 =
            i32::try_from(year).map_err(|_| ModelError::InvalidIsoDate(days.to_string()))?;
        let month_u8 = u8::try_from(m).map_err(|_| ModelError::InvalidIsoDate(days.to_string()))?;
        let day_u8 = u8::try_from(d).map_err(|_| ModelError::InvalidIsoDate(days.to_string()))?;
        Self::new(year_i32, month_u8, day_u8)
    }

    /// Adds a signed number of days to this date.
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidIsoDate`] if the result overflows `1..=9999`.
    pub fn add_days(self, delta: i32) -> Result<Self, ModelError> {
        let target = self
            .to_days_since_epoch()
            .checked_add(delta)
            .ok_or_else(|| ModelError::InvalidIsoDate(self.to_string()))?;
        Self::from_days_since_epoch(target)
    }

    /// Adds a signed number of calendar months, clamping the day to the target month's last day
    /// (e.g., `2026-01-31` + 1 month = `2026-02-28`).
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidIsoDate`] if the resulting year falls outside `1..=9999`.
    pub fn add_months(self, delta_months: i32) -> Result<Self, ModelError> {
        let total = i64::from(self.year) * 12 + i64::from(self.month - 1) + i64::from(delta_months);
        let new_year = i32::try_from(total.div_euclid(12))
            .map_err(|_| ModelError::InvalidIsoDate(self.to_string()))?;
        let new_month = u8::try_from(total.rem_euclid(12) + 1)
            .map_err(|_| ModelError::InvalidIsoDate(self.to_string()))?;
        let max_day = days_in_month(new_year, new_month);
        let clamped_day = self.day.min(max_day);
        Self::new(new_year, new_month, clamped_day)
    }

    /// Returns the weekday of this calendar date (`1970-01-01` was Thursday).
    #[must_use]
    pub const fn weekday(self) -> Weekday {
        // 1970-01-01 is Thursday (index 3 from Monday).
        Weekday::from_days_from_monday(self.to_days_since_epoch() + 3)
    }

    /// Returns the start date of the week containing `self` according to `week_start`.
    ///
    /// # Errors
    /// Returns [`ModelError::InvalidIsoDate`] if subtracting days would underflow year 1.
    pub fn start_of_week(self, week_start: Weekday) -> Result<Self, ModelError> {
        let diff = (self.weekday().num_days_from_monday() - week_start.num_days_from_monday())
            .rem_euclid(7);
        self.add_days(-diff)
    }

    /// Returns the first day of `self`'s calendar month.
    #[must_use]
    pub const fn start_of_month(self) -> Self {
        Self {
            year: self.year,
            month: self.month,
            day: 1,
        }
    }

    /// Returns the last day of `self`'s calendar month.
    #[must_use]
    pub const fn end_of_month(self) -> Self {
        Self {
            year: self.year,
            month: self.month,
            day: days_in_month(self.year, self.month),
        }
    }

    /// Returns January 1 of `self`'s calendar year.
    #[must_use]
    pub const fn start_of_year(self) -> Self {
        Self {
            year: self.year,
            month: 1,
            day: 1,
        }
    }

    /// Returns December 31 of `self`'s calendar year.
    #[must_use]
    pub const fn end_of_year(self) -> Self {
        Self {
            year: self.year,
            month: 12,
            day: 31,
        }
    }

    /// Converts the start of this local calendar day (`00:00:00.000` at `utc_offset_minutes`)
    /// into a UTC millisecond timestamp.
    #[must_use]
    pub const fn to_utc_day_start_ms(self, utc_offset_minutes: i16) -> i64 {
        const MS_PER_DAY: i64 = 86_400_000;
        const MS_PER_MIN: i64 = 60_000;
        (self.to_days_since_epoch() as i64) * MS_PER_DAY - (utc_offset_minutes as i64) * MS_PER_MIN
    }

    /// Converts the exclusive end of this local calendar day (next day `00:00:00.000`)
    /// into a UTC millisecond timestamp.
    #[must_use]
    pub const fn to_utc_day_end_exclusive_ms(self, utc_offset_minutes: i16) -> i64 {
        const MS_PER_DAY: i64 = 86_400_000;
        self.to_utc_day_start_ms(utc_offset_minutes) + MS_PER_DAY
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

/// Decoded user record read from a table (shared across storage, query, and FFI layers).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Stable 128-bit UUIDv7 primary key.
    pub id: RecordId,
    /// Owning logical table.
    pub table_id: TableId,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Last modification timestamp (UTC ms).
    pub updated_at: i64,
    /// Soft-delete timestamp (`None` when active).
    pub deleted_at: Option<i64>,
    /// Active column values keyed by [`ColumnId`].
    pub values: BTreeMap<ColumnId, CellValue>,
}

pub(crate) mod finite_f64 {
    use serde::{Deserialize, Deserializer, Serializer, de, ser};

    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub(crate) fn serialize<S: Serializer>(val: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        if !val.is_finite() {
            return Err(ser::Error::custom("non-finite float is not permitted"));
        }
        serializer.serialize_f64(*val)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        let val = f64::deserialize(deserializer)?;
        if !val.is_finite() {
            return Err(de::Error::custom("non-finite float is not permitted"));
        }
        Ok(val)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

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
    fn iso_date_calendar_math_handles_weekdays_month_clamping_and_leap_years()
    -> Result<(), ModelError> {
        let epoch: IsoDate = "1970-01-01".parse()?;
        assert_eq!(epoch.to_days_since_epoch(), 0);
        assert_eq!(epoch.weekday(), Weekday::Thu);

        // 2026-12-29 is a Tuesday.
        let tue: IsoDate = "2026-12-29".parse()?;
        assert_eq!(tue.weekday(), Weekday::Tue);
        assert_eq!(tue.start_of_week(Weekday::Mon)?.to_string(), "2026-12-28");
        assert_eq!(tue.start_of_week(Weekday::Sun)?.to_string(), "2026-12-27");
        assert_eq!(tue.add_days(3)?.to_string(), "2027-01-01");

        // Month clamping across non-leap and leap February.
        let jan31_2026: IsoDate = "2026-01-31".parse()?;
        assert_eq!(jan31_2026.add_months(1)?.to_string(), "2026-02-28");
        let jan31_2024: IsoDate = "2024-01-31".parse()?;
        assert_eq!(jan31_2024.add_months(1)?.to_string(), "2024-02-29");
        assert_eq!(jan31_2024.add_months(-1)?.to_string(), "2023-12-31");
        Ok(())
    }

    #[test]
    fn finite_float_rejects_nan_and_infinity() {
        assert!(CellValue::finite_float(f64::NAN).is_err());
        assert!(CellValue::finite_float(f64::INFINITY).is_err());
        assert!(CellValue::finite_float(f64::NEG_INFINITY).is_err());
        assert!(CellValue::finite_float(42.5).is_ok());
        assert!(serde_json::to_string(&CellValue::Float(f64::NAN)).is_err());
    }

    proptest! {
        #[test]
        fn iso_date_days_roundtrip(days in -719_000i32..2_900_000i32) {
            let d = IsoDate::from_days_since_epoch(days)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert_eq!(d.to_days_since_epoch(), days);
            let next = d.add_days(1).map_err(|e| TestCaseError::fail(e.to_string()))?;
            prop_assert!(next > d);
            prop_assert_eq!(next.to_days_since_epoch(), days + 1);
        }
    }
}
