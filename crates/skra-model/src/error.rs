//! Structured, i18n-ready model and validation error codes.
//!
//! Core crates never hardcode localized UI prose; clients format these typed codes
//! and structured parameters using native locale resources (`strings.xml` / TS bundles).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::decimal::DecimalError;
use crate::ids::{ColumnId, RecordId, TableId};

/// Errors produced by `skra-model` constructors and invariant checks.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ModelError {
    /// Raw byte slice had an unexpected length for an ID or hash.
    #[error("invalid identifier byte length: expected {expected}, got {actual}")]
    InvalidIdBytes {
        /// Expected length in bytes.
        expected: usize,
        /// Actual length provided.
        actual: usize,
    },
    /// String was not a valid UUID.
    #[error("invalid UUID string: {0}")]
    InvalidUuidString(String),
    /// String was not a valid 64-character hex BLAKE3 hash.
    #[error("invalid BLAKE3 hash: {0}")]
    InvalidBlobHash(String),
    /// Identifier violated `ApiName` rules.
    #[error("invalid API name: {0}")]
    InvalidApiName(String),
    /// Display name was empty, untrimmed, contained control chars, or used a reserved prefix.
    #[error("invalid display name: {0}")]
    InvalidDisplayName(String),
    /// Calendar date was not a valid `YYYY-MM-DD` date.
    #[error("invalid ISO date: {0}")]
    InvalidIsoDate(String),
    /// Floating-point number was NaN or infinite.
    #[error("non-finite float value is not permitted")]
    NonFiniteFloat,
    /// Decimal parsing or rescaling failed.
    #[error(transparent)]
    Decimal(#[from] DecimalError),
}

/// Machine-readable validation error code for i18n formatting in UI clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ValidationCode {
    /// A required field was null or empty.
    Required,
    /// A value violated a column uniqueness constraint.
    UniqueViolation {
        /// Conflicting existing record identifier, if known.
        existing_record_id: Option<RecordId>,
    },
    /// A value did not match the column's declared [`crate::FieldType`].
    TypeMismatch {
        /// Expected field type tag.
        expected: String,
    },
    /// Numeric or temporal value was below the configured minimum.
    BelowMinimum {
        /// Canonical string representation of the minimum bound.
        min: String,
    },
    /// Numeric or temporal value exceeded the configured maximum.
    AboveMaximum {
        /// Canonical string representation of the maximum bound.
        max: String,
    },
    /// Text value exceeded configured maximum character length.
    MaxLengthExceeded {
        /// Maximum allowed length.
        max_len: usize,
        /// Actual character length.
        actual_len: usize,
    },
    /// Text value did not match the configured regular expression.
    RegexMismatch {
        /// Pattern string.
        pattern: String,
    },
    /// Select option ID does not exist in the column's configured option list.
    UnknownSelectOption {
        /// Offending option ID.
        option_id: String,
    },
    /// Relation target record does not exist or is soft-deleted.
    BrokenRelationTarget {
        /// Missing target record ID.
        target_record_id: RecordId,
    },
    /// Referenced attachment blob hash does not exist in `_skra_blobs`.
    MissingBlob {
        /// Missing BLAKE3 hex hash.
        hash: String,
    },
}

/// A concrete validation violation scoped to a table, optional record, and column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    /// Table containing the violating cell.
    pub table_id: TableId,
    /// Record containing the violating cell (if already assigned).
    pub record_id: Option<RecordId>,
    /// Column containing the violating cell.
    pub column_id: ColumnId,
    /// Structured error code with typed parameters for UI localization.
    pub code: ValidationCode,
}
