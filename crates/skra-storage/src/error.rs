//! Typed storage errors with i18n-friendly codes and parameters.

use std::path::PathBuf;

use skra_model::{
    BlobHash, ColumnId, DashboardId, DecimalError, HlcError, ImportProfileId, ModelError, RecordId,
    RelationId, ScriptId, TableId, ValidationIssue, ViewId,
};
use thiserror::Error;

/// Structured errors returned by `skra-storage`.
#[derive(Debug, Error)]
pub enum StorageError {
    /// Underlying filesystem I/O failure.
    #[error("I/O error at {path}: {source}")]
    Io {
        /// Affected filesystem path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// Underlying SQLite failure.
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// JSON serialization or deserialization failure.
    #[error("JSON codec error: {0}")]
    Json(#[from] serde_json::Error),
    /// Domain model invariant violation.
    #[error(transparent)]
    Model(#[from] ModelError),
    /// Exact decimal error.
    #[error(transparent)]
    Decimal(#[from] DecimalError),
    /// Formula static analysis or DAG error.
    #[error(transparent)]
    Formula(#[from] skra_script::FormulaError),
    /// Sandboxed JS runtime or action script error.
    #[error(transparent)]
    Script(#[from] skra_script::ScriptError),
    /// Hybrid Logical Clock overflow.
    #[error(transparent)]
    Hlc(#[from] HlcError),
    /// Invalid regex pattern configured in column constraints.
    #[error("invalid constraint regex `{pattern}`: {message}")]
    InvalidRegex {
        /// Configured regex pattern.
        pattern: String,
        /// Underlying regex parser error.
        message: String,
    },
    /// Target path already contains a Skra database when `create` was requested.
    #[error("database already exists at {0}")]
    AlreadyExists(PathBuf),
    /// Target path does not contain a Skra database when `open` was requested.
    #[error("database not found at {0}")]
    NotFound(PathBuf),
    /// SQLite file exists but does not carry the Skra `application_id` magic header.
    #[error("file is not a Skra database (application_id = 0x{actual:08x})")]
    NotASkraDatabase {
        /// Observed SQLite `application_id`.
        actual: u32,
    },
    /// Database was created by a newer Skra engine format than this binary supports.
    #[error("database engine format v{found} is newer than supported v{supported}")]
    UnsupportedNewerFormat {
        /// Format version stored in `PRAGMA user_version`.
        found: u32,
        /// Highest format version supported by this build.
        supported: u32,
    },
    /// SQLite integrity or quick check reported database corruption.
    #[error("SQLite integrity check failed: {details}")]
    IntegrityCheckFailed {
        /// Diagnostic lines returned by SQLite.
        details: String,
    },
    /// `PRAGMA foreign_key_check` detected referential violations before commit.
    #[error("foreign key check failed with {violations} violation(s)")]
    ForeignKeyCheckFailed {
        /// Number of violating rows detected.
        violations: usize,
    },
    /// Requested logical table does not exist.
    #[error("table not found: {0}")]
    TableNotFound(TableId),
    /// Requested logical column does not exist on the target table.
    #[error("column {column_id} not found on table {table_id}")]
    ColumnNotFound {
        /// Owning table ID.
        table_id: TableId,
        /// Missing column ID.
        column_id: ColumnId,
    },
    /// Requested relation does not exist.
    #[error("relation not found: {0}")]
    RelationNotFound(RelationId),
    /// Requested persisted script does not exist.
    #[error("script not found: {0}")]
    ScriptNotFound(ScriptId),
    /// Requested persisted view does not exist.
    #[error("view not found: {0}")]
    ViewNotFound(ViewId),
    /// Requested persisted dashboard does not exist.
    #[error("dashboard not found: {0}")]
    DashboardNotFound(DashboardId),
    /// Requested persisted import profile does not exist.
    #[error("import profile not found: {0}")]
    ImportProfileNotFound(ImportProfileId),
    /// Requested record does not exist or has an incompatible active/deleted state.
    #[error("record {record_id} not found in table {table_id}")]
    RecordNotFound {
        /// Owning table ID.
        table_id: TableId,
        /// Missing record ID.
        record_id: RecordId,
    },
    /// Duplicate active API or display name within scope.
    #[error("duplicate name `{name}`")]
    DuplicateName {
        /// Conflicting name.
        name: String,
    },
    /// Operation requires an archived target or cannot run on an archived target.
    #[error("invalid archive state: {code}")]
    InvalidState {
        /// Machine-readable state error code.
        code: &'static str,
    },
    /// Irreversible purge was attempted without explicit confirmation.
    #[error("irreversible purge requires explicit confirmation")]
    ConfirmationRequired,
    /// Hard column constraint validation failed.
    #[error("validation failed with {} issue(s)", .0.len())]
    ValidationFailed(Vec<ValidationIssue>),
    /// Soft-delete was blocked by an incoming `OnDeletePolicy::Restrict` relation.
    #[error(
        "delete restricted by relation {relation_id} ({referencing_count} active reference(s))"
    )]
    DeleteRestricted {
        /// Blocking relation ID.
        relation_id: RelationId,
        /// Number of active child records referencing the target.
        referencing_count: u64,
    },
    /// Blob hash not found in `_skra_blobs` or missing on disk.
    #[error("blob not found: {0}")]
    BlobNotFound(BlobHash),
    /// External blob file failed BLAKE3 checksum verification on read.
    #[error("blob checksum mismatch for {expected}: computed {actual}")]
    BlobCorrupted {
        /// Expected hash.
        expected: BlobHash,
        /// Computed hash from disk bytes.
        actual: BlobHash,
    },
    /// Undo or redo stack is empty.
    #[error("nothing to {direction}")]
    EmptyHistory {
        /// `"undo"` or `"redo"`.
        direction: &'static str,
    },
    /// Optimistic lock failed because the record was modified concurrently.
    #[error(
        "optimistic lock conflict on record {record_id}: expected updated_at {expected_updated_at}, found {actual_updated_at}"
    )]
    OptimisticLockConflict {
        /// Owning table ID.
        table_id: TableId,
        /// Target record ID.
        record_id: RecordId,
        /// Caller's expected `_updated_at`.
        expected_updated_at: i64,
        /// Current persisted `_updated_at`.
        actual_updated_at: i64,
    },
    /// Logical schema version precondition failed.
    #[error("schema version conflict: expected v{expected}, found v{actual}")]
    SchemaVersionConflict {
        /// Caller's expected schema version.
        expected: u32,
        /// Current persisted schema version.
        actual: u32,
    },
    /// Idempotency key was reused with a different request payload.
    #[error("idempotency conflict: key `{key}` was already used with a different payload")]
    IdempotencyConflict {
        /// Conflicting idempotency key.
        key: String,
    },
    /// Upsert match key matched multiple active rows (fail closed).
    #[error("ambiguous upsert key matched {matches} active records in table {table_id}")]
    AmbiguousKeyMatch {
        /// Target table ID.
        table_id: TableId,
        /// Number of matching rows (`>= 2`).
        matches: usize,
    },
    /// Requested transaction ID was not found or belongs to a different caller in `_skra_undo_log`.
    #[error("undo transaction not eligible for caller-scoped revert")]
    UndoTxNotOwned,
    /// Corrupted internal catalog entry.
    #[error("corrupted catalog metadata: {0}")]
    CorruptedCatalog(String),
    /// Writer lock was poisoned by an external panic.
    #[error("internal writer lock poisoned")]
    LockPoisoned,
}

impl StorageError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
