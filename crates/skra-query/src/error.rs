//! Typed errors produced by `skra-query` compilation, cursor validation, and execution.

use skra_model::{ColumnId, DecimalError, ModelError, RelationId, TableId};
use skra_storage::StorageError;
use thiserror::Error;

/// Structured errors returned by `skra-query`.
#[derive(Debug, Error)]
pub enum QueryError {
    /// Underlying storage error.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// Underlying SQLite execution error.
    #[error("SQLite query error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Domain model error.
    #[error(transparent)]
    Model(#[from] ModelError),
    /// Decimal arithmetic or scale conversion error.
    #[error(transparent)]
    Decimal(#[from] DecimalError),
    /// JSON codec error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Referenced table does not exist or is archived.
    #[error("table not found or archived: {0}")]
    TableNotFound(TableId),
    /// Referenced column does not exist or is archived on `table_id`.
    #[error("column {column_id} not found on table {table_id}")]
    ColumnNotFound {
        /// Owning table ID.
        table_id: TableId,
        /// Missing column ID.
        column_id: ColumnId,
    },
    /// Referenced relation does not exist or is archived.
    #[error("relation not found or archived: {0}")]
    RelationNotFound(RelationId),
    /// Keyset cursor was malformed, tampered with, or mismatched the current schema/sort.
    #[error("invalid pagination cursor: {reason}")]
    InvalidCursor {
        /// Machine-readable reason code.
        reason: &'static str,
    },
    /// Filter predicate or sort clause is incompatible with the referenced column type.
    #[error("incompatible query predicate: {detail}")]
    IncompatiblePredicate {
        /// Diagnostic description.
        detail: String,
    },
    /// Rollup configuration is invalid or unsupported.
    #[error("invalid rollup configuration: {detail}")]
    InvalidRollup {
        /// Diagnostic description.
        detail: String,
    },
    /// Supplied JSONPath failed strict syntax validation.
    #[error("invalid JSONPath `{path}`")]
    InvalidJsonPath {
        /// Rejected path string.
        path: String,
    },
    /// Query exceeded a hard AST, parameter, or result bound.
    #[error("query limit exceeded (`{limit}` max is {max})")]
    LimitExceeded {
        /// Limit category.
        limit: &'static str,
        /// Maximum allowed value.
        max: usize,
    },
    /// Query was cancelled cooperatively via [`crate::QueryCancelToken`].
    #[error("query cancelled")]
    Cancelled,
    /// Query exceeded its configured wall-clock timeout.
    #[error("query timed out after {timeout_ms}ms")]
    Timeout {
        /// Configured timeout in milliseconds.
        timeout_ms: u64,
    },
    /// Unexpected SQLite result column decoding error.
    #[error("corrupted query result: {0}")]
    CorruptedResult(String),
}
