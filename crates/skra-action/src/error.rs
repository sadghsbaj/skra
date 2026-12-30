//! Permanent machine-readable error taxonomy, HTTP status codes, and POSIX CLI exit codes
//! shared across CLI, Local IPC, MCP, opt-in HTTP, and Android automation.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use skra_model::{ColumnId, ModelError, RecordId, TableId};
use skra_query::QueryError;
use skra_render::RenderError;
use skra_storage::StorageError;

/// High-level error classification mapped directly to deterministic POSIX CLI exit codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    /// CLI flag misuse, malformed JSON, unknown fields, or unsupported protocol (`exit 2`).
    Usage,
    /// Domain/constraint validation, formula error, or ambiguous reference (`exit 3`).
    Validation,
    /// Target database, table, column, record, view, dashboard, or blob missing (`exit 4`).
    NotFound,
    /// Optimistic lock, schema version, idempotency, duplicate, or delete restriction (`exit 5`).
    Conflict,
    /// Authentication, scope violation, read-only mode, untrusted script, or approval gate (`exit 6`).
    Permission,
    /// SQLite busy/locked, timeout, cancellation, or rate/circuit limit (`exit 7`).
    Transient,
    /// I/O, corruption, unsupported format, or internal failure (`exit 1`).
    Internal,
}

impl ErrorCategory {
    /// Canonical `snake_case` category tag.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::Validation => "validation",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::Permission => "permission",
            Self::Transient => "transient",
            Self::Internal => "internal",
        }
    }

    /// Deterministic POSIX CLI exit code (`1..=7`; `0` is reserved for success).
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Internal => 1,
            Self::Usage => 2,
            Self::Validation => 3,
            Self::NotFound => 4,
            Self::Conflict => 5,
            Self::Permission => 6,
            Self::Transient => 7,
        }
    }
}

/// Permanent, backward-compatible machine-readable error code (`SKRA_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ApiErrorCode {
    /// Invalid CLI usage or malformed envelope structure.
    #[serde(rename = "SKRA_USAGE")]
    Usage,
    /// Malformed JSON payload.
    #[serde(rename = "SKRA_INVALID_JSON")]
    InvalidJson,
    /// Request contained an unrecognized input property (fail-closed Invariant #3).
    #[serde(rename = "SKRA_UNKNOWN_FIELD")]
    UnknownField,
    /// Unsupported wire `api_version`.
    #[serde(rename = "SKRA_UNSUPPORTED_PROTOCOL")]
    UnsupportedProtocol,
    /// Unknown `action` identifier.
    #[serde(rename = "SKRA_UNKNOWN_ACTION")]
    UnknownAction,
    /// Invalid pagination cursor.
    #[serde(rename = "SKRA_INVALID_CURSOR")]
    InvalidCursor,
    /// Request exceeded payload, batch, or page size budget.
    #[serde(rename = "SKRA_LIMIT_EXCEEDED")]
    LimitExceeded,
    /// Hard column constraint validation failed.
    #[serde(rename = "SKRA_VALIDATION")]
    Validation,
    /// Invalid semantic input parameter.
    #[serde(rename = "SKRA_INVALID_INPUT")]
    InvalidInput,
    /// Ambiguous entity reference or duplicate UUID + `api_name` column key.
    #[serde(rename = "SKRA_AMBIGUOUS_REFERENCE")]
    AmbiguousReference,
    /// Formula syntax, dependency, or runtime evaluation error.
    #[serde(rename = "SKRA_FORMULA_ERROR")]
    FormulaError,
    /// Cyclic formula dependency detected.
    #[serde(rename = "SKRA_FORMULA_CYCLE")]
    FormulaCycle,
    /// Irreversible operation requires explicit confirmation.
    #[serde(rename = "SKRA_CONFIRMATION_REQUIRED")]
    ConfirmationRequired,
    /// Command is not allowed inside an atomic record batch.
    #[serde(rename = "SKRA_NOT_BATCHABLE")]
    NotBatchable,
    /// Undo or redo history stack is empty.
    #[serde(rename = "SKRA_EMPTY_HISTORY")]
    EmptyHistory,
    /// Generic entity or database not found.
    #[serde(rename = "SKRA_NOT_FOUND")]
    NotFound,
    /// Logical table not found.
    #[serde(rename = "SKRA_TABLE_NOT_FOUND")]
    TableNotFound,
    /// Logical column not found.
    #[serde(rename = "SKRA_COLUMN_NOT_FOUND")]
    ColumnNotFound,
    /// Record not found or incompatible active/deleted state.
    #[serde(rename = "SKRA_RECORD_NOT_FOUND")]
    RecordNotFound,
    /// Relation not found.
    #[serde(rename = "SKRA_RELATION_NOT_FOUND")]
    RelationNotFound,
    /// View not found.
    #[serde(rename = "SKRA_VIEW_NOT_FOUND")]
    ViewNotFound,
    /// Dashboard not found.
    #[serde(rename = "SKRA_DASHBOARD_NOT_FOUND")]
    DashboardNotFound,
    /// Script not found.
    #[serde(rename = "SKRA_SCRIPT_NOT_FOUND")]
    ScriptNotFound,
    /// Import profile not found.
    #[serde(rename = "SKRA_IMPORT_PROFILE_NOT_FOUND")]
    ImportProfileNotFound,
    /// Blob not found.
    #[serde(rename = "SKRA_BLOB_NOT_FOUND")]
    BlobNotFound,
    /// Generic concurrency or state conflict.
    #[serde(rename = "SKRA_CONFLICT")]
    Conflict,
    /// Record `_updated_at` precondition did not match (`If-Match` / OCC).
    #[serde(rename = "SKRA_OPTIMISTIC_LOCK_CONFLICT")]
    OptimisticLockConflict,
    /// Logical `_skra_meta.schema_version` precondition did not match.
    #[serde(rename = "SKRA_SCHEMA_VERSION_CONFLICT")]
    SchemaVersionConflict,
    /// Idempotency key was reused with a different request payload.
    #[serde(rename = "SKRA_IDEMPOTENCY_CONFLICT")]
    IdempotencyConflict,
    /// Duplicate active API or display name.
    #[serde(rename = "SKRA_DUPLICATE_NAME")]
    DuplicateName,
    /// Referential or uniqueness constraint conflict.
    #[serde(rename = "SKRA_CONSTRAINT_VIOLATION")]
    ConstraintViolation,
    /// Soft-delete blocked by incoming `OnDeletePolicy::Restrict`.
    #[serde(rename = "SKRA_DELETE_RESTRICTED")]
    DeleteRestricted,
    /// Missing or invalid authentication credential.
    #[serde(rename = "SKRA_UNAUTHENTICATED")]
    Unauthenticated,
    /// Caller lacks required scope or attempted a forbidden tier operation.
    #[serde(rename = "SKRA_PERMISSION_DENIED")]
    PermissionDenied,
    /// Transport is in read-only mode (e.g., default MCP `--read-only`).
    #[serde(rename = "SKRA_READ_ONLY_MODE")]
    ReadOnlyMode,
    /// Persisted script is not trusted for execution.
    #[serde(rename = "SKRA_UNTRUSTED_SCRIPT")]
    UntrustedScript,
    /// Tier-2 action requires human `plan_hash` approval.
    #[serde(rename = "SKRA_APPROVAL_REQUIRED")]
    ApprovalRequired,
    /// Caller tripped the rolling blast-radius circuit breaker.
    #[serde(rename = "SKRA_BLAST_RADIUS_EXCEEDED")]
    BlastRadiusExceeded,
    /// SQLite busy/locked (safe to retry with backoff).
    #[serde(rename = "SKRA_LOCKED_RETRYABLE")]
    LockedRetryable,
    /// Query was cancelled cooperatively.
    #[serde(rename = "SKRA_QUERY_CANCELLED")]
    QueryCancelled,
    /// Query exceeded execution timeout.
    #[serde(rename = "SKRA_QUERY_TIMEOUT")]
    QueryTimeout,
    /// Script exceeded timeout.
    #[serde(rename = "SKRA_SCRIPT_TIMEOUT")]
    ScriptTimeout,
    /// Script exceeded memory budget.
    #[serde(rename = "SKRA_SCRIPT_MEMORY_LIMIT")]
    ScriptMemoryLimit,
    /// Request throttled by rate limiter.
    #[serde(rename = "SKRA_RATE_LIMITED")]
    RateLimited,
    /// Internal server/engine error.
    #[serde(rename = "SKRA_INTERNAL")]
    Internal,
    /// Host I/O error (path-sanitized).
    #[serde(rename = "SKRA_IO_ERROR")]
    IoError,
    /// Corrupted database or blob checksum mismatch.
    #[serde(rename = "SKRA_CORRUPTED_DATABASE")]
    CorruptedDatabase,
    /// Database engine format is newer than this binary supports.
    #[serde(rename = "SKRA_UNSUPPORTED_FORMAT")]
    UnsupportedFormat,
    /// Database verification reported integrity issues.
    #[serde(rename = "SKRA_VERIFICATION_FAILED")]
    VerificationFailed,
}

impl ApiErrorCode {
    /// Complete ordered list of all permanent error codes for schema/compat generation.
    pub const ALL: &'static [Self] = &[
        Self::Usage,
        Self::InvalidJson,
        Self::UnknownField,
        Self::UnsupportedProtocol,
        Self::UnknownAction,
        Self::InvalidCursor,
        Self::LimitExceeded,
        Self::Validation,
        Self::InvalidInput,
        Self::AmbiguousReference,
        Self::FormulaError,
        Self::FormulaCycle,
        Self::ConfirmationRequired,
        Self::NotBatchable,
        Self::EmptyHistory,
        Self::NotFound,
        Self::TableNotFound,
        Self::ColumnNotFound,
        Self::RecordNotFound,
        Self::RelationNotFound,
        Self::ViewNotFound,
        Self::DashboardNotFound,
        Self::ScriptNotFound,
        Self::ImportProfileNotFound,
        Self::BlobNotFound,
        Self::Conflict,
        Self::OptimisticLockConflict,
        Self::SchemaVersionConflict,
        Self::IdempotencyConflict,
        Self::DuplicateName,
        Self::ConstraintViolation,
        Self::DeleteRestricted,
        Self::Unauthenticated,
        Self::PermissionDenied,
        Self::ReadOnlyMode,
        Self::UntrustedScript,
        Self::ApprovalRequired,
        Self::BlastRadiusExceeded,
        Self::LockedRetryable,
        Self::QueryCancelled,
        Self::QueryTimeout,
        Self::ScriptTimeout,
        Self::ScriptMemoryLimit,
        Self::RateLimited,
        Self::Internal,
        Self::IoError,
        Self::CorruptedDatabase,
        Self::UnsupportedFormat,
        Self::VerificationFailed,
    ];

    /// Permanent `SCREAMING_SNAKE_CASE` wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "SKRA_USAGE",
            Self::InvalidJson => "SKRA_INVALID_JSON",
            Self::UnknownField => "SKRA_UNKNOWN_FIELD",
            Self::UnsupportedProtocol => "SKRA_UNSUPPORTED_PROTOCOL",
            Self::UnknownAction => "SKRA_UNKNOWN_ACTION",
            Self::InvalidCursor => "SKRA_INVALID_CURSOR",
            Self::LimitExceeded => "SKRA_LIMIT_EXCEEDED",
            Self::Validation => "SKRA_VALIDATION",
            Self::InvalidInput => "SKRA_INVALID_INPUT",
            Self::AmbiguousReference => "SKRA_AMBIGUOUS_REFERENCE",
            Self::FormulaError => "SKRA_FORMULA_ERROR",
            Self::FormulaCycle => "SKRA_FORMULA_CYCLE",
            Self::ConfirmationRequired => "SKRA_CONFIRMATION_REQUIRED",
            Self::NotBatchable => "SKRA_NOT_BATCHABLE",
            Self::EmptyHistory => "SKRA_EMPTY_HISTORY",
            Self::NotFound => "SKRA_NOT_FOUND",
            Self::TableNotFound => "SKRA_TABLE_NOT_FOUND",
            Self::ColumnNotFound => "SKRA_COLUMN_NOT_FOUND",
            Self::RecordNotFound => "SKRA_RECORD_NOT_FOUND",
            Self::RelationNotFound => "SKRA_RELATION_NOT_FOUND",
            Self::ViewNotFound => "SKRA_VIEW_NOT_FOUND",
            Self::DashboardNotFound => "SKRA_DASHBOARD_NOT_FOUND",
            Self::ScriptNotFound => "SKRA_SCRIPT_NOT_FOUND",
            Self::ImportProfileNotFound => "SKRA_IMPORT_PROFILE_NOT_FOUND",
            Self::BlobNotFound => "SKRA_BLOB_NOT_FOUND",
            Self::Conflict => "SKRA_CONFLICT",
            Self::OptimisticLockConflict => "SKRA_OPTIMISTIC_LOCK_CONFLICT",
            Self::SchemaVersionConflict => "SKRA_SCHEMA_VERSION_CONFLICT",
            Self::IdempotencyConflict => "SKRA_IDEMPOTENCY_CONFLICT",
            Self::DuplicateName => "SKRA_DUPLICATE_NAME",
            Self::ConstraintViolation => "SKRA_CONSTRAINT_VIOLATION",
            Self::DeleteRestricted => "SKRA_DELETE_RESTRICTED",
            Self::Unauthenticated => "SKRA_UNAUTHENTICATED",
            Self::PermissionDenied => "SKRA_PERMISSION_DENIED",
            Self::ReadOnlyMode => "SKRA_READ_ONLY_MODE",
            Self::UntrustedScript => "SKRA_UNTRUSTED_SCRIPT",
            Self::ApprovalRequired => "SKRA_APPROVAL_REQUIRED",
            Self::BlastRadiusExceeded => "SKRA_BLAST_RADIUS_EXCEEDED",
            Self::LockedRetryable => "SKRA_LOCKED_RETRYABLE",
            Self::QueryCancelled => "SKRA_QUERY_CANCELLED",
            Self::QueryTimeout => "SKRA_QUERY_TIMEOUT",
            Self::ScriptTimeout => "SKRA_SCRIPT_TIMEOUT",
            Self::ScriptMemoryLimit => "SKRA_SCRIPT_MEMORY_LIMIT",
            Self::RateLimited => "SKRA_RATE_LIMITED",
            Self::Internal => "SKRA_INTERNAL",
            Self::IoError => "SKRA_IO_ERROR",
            Self::CorruptedDatabase => "SKRA_CORRUPTED_DATABASE",
            Self::UnsupportedFormat => "SKRA_UNSUPPORTED_FORMAT",
            Self::VerificationFailed => "SKRA_VERIFICATION_FAILED",
        }
    }

    /// Error category governing POSIX CLI exit codes.
    #[must_use]
    pub const fn category(self) -> ErrorCategory {
        match self {
            Self::Usage
            | Self::InvalidJson
            | Self::UnknownField
            | Self::UnsupportedProtocol
            | Self::UnknownAction
            | Self::InvalidCursor
            | Self::LimitExceeded => ErrorCategory::Usage,
            Self::Validation
            | Self::InvalidInput
            | Self::AmbiguousReference
            | Self::FormulaError
            | Self::FormulaCycle
            | Self::ConfirmationRequired
            | Self::NotBatchable
            | Self::EmptyHistory => ErrorCategory::Validation,
            Self::NotFound
            | Self::TableNotFound
            | Self::ColumnNotFound
            | Self::RecordNotFound
            | Self::RelationNotFound
            | Self::ViewNotFound
            | Self::DashboardNotFound
            | Self::ScriptNotFound
            | Self::ImportProfileNotFound
            | Self::BlobNotFound => ErrorCategory::NotFound,
            Self::Conflict
            | Self::OptimisticLockConflict
            | Self::SchemaVersionConflict
            | Self::IdempotencyConflict
            | Self::DuplicateName
            | Self::ConstraintViolation
            | Self::DeleteRestricted => ErrorCategory::Conflict,
            Self::Unauthenticated
            | Self::PermissionDenied
            | Self::ReadOnlyMode
            | Self::UntrustedScript
            | Self::ApprovalRequired
            | Self::BlastRadiusExceeded => ErrorCategory::Permission,
            Self::LockedRetryable
            | Self::QueryCancelled
            | Self::QueryTimeout
            | Self::ScriptTimeout
            | Self::ScriptMemoryLimit
            | Self::RateLimited => ErrorCategory::Transient,
            Self::Internal
            | Self::IoError
            | Self::CorruptedDatabase
            | Self::UnsupportedFormat
            | Self::VerificationFailed => ErrorCategory::Internal,
        }
    }

    /// Canonical HTTP status code.
    #[must_use]
    pub const fn http_status(self) -> u16 {
        match self {
            Self::Usage
            | Self::InvalidJson
            | Self::UnknownField
            | Self::UnsupportedProtocol
            | Self::UnknownAction
            | Self::InvalidCursor
            | Self::LimitExceeded => 400,
            Self::Unauthenticated => 401,
            Self::PermissionDenied
            | Self::ReadOnlyMode
            | Self::UntrustedScript
            | Self::ApprovalRequired
            | Self::BlastRadiusExceeded => 403,
            Self::NotFound
            | Self::TableNotFound
            | Self::ColumnNotFound
            | Self::RecordNotFound
            | Self::RelationNotFound
            | Self::ViewNotFound
            | Self::DashboardNotFound
            | Self::ScriptNotFound
            | Self::ImportProfileNotFound
            | Self::BlobNotFound => 404,
            Self::QueryTimeout | Self::ScriptTimeout => 408,
            Self::Conflict
            | Self::OptimisticLockConflict
            | Self::SchemaVersionConflict
            | Self::IdempotencyConflict
            | Self::DuplicateName
            | Self::ConstraintViolation
            | Self::DeleteRestricted => 409,
            Self::Validation
            | Self::InvalidInput
            | Self::AmbiguousReference
            | Self::FormulaError
            | Self::FormulaCycle
            | Self::ConfirmationRequired
            | Self::NotBatchable
            | Self::EmptyHistory => 422,
            Self::RateLimited => 429,
            Self::LockedRetryable | Self::QueryCancelled => 503,
            Self::ScriptMemoryLimit
            | Self::Internal
            | Self::IoError
            | Self::CorruptedDatabase
            | Self::UnsupportedFormat
            | Self::VerificationFailed => 500,
        }
    }

    /// Deterministic POSIX CLI exit code (`1..=7`).
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        self.category().exit_code()
    }

    /// Whether retrying the request (possibly after re-reading state) may succeed.
    #[must_use]
    pub const fn retryable(self) -> bool {
        matches!(
            self,
            Self::OptimisticLockConflict
                | Self::SchemaVersionConflict
                | Self::LockedRetryable
                | Self::QueryCancelled
                | Self::QueryTimeout
                | Self::ScriptTimeout
                | Self::RateLimited
        )
    }
}

/// Structured field-level diagnostic item inside [`ApiError::details`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldErrorDetail {
    /// Logical JSON path or column identifier (e.g., `"payload.values.amount"`).
    pub path: String,
    /// Machine-readable validation rule tag.
    pub rule: String,
    /// Optional owning table ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_id: Option<TableId>,
    /// Optional target record ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_id: Option<RecordId>,
    /// Optional target column ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_id: Option<ColumnId>,
    /// Optional structured interpolation parameters.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

/// Canonical structured error returned inside [`crate::ResponseEnvelope`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    /// Permanent machine-readable code (`SKRA_*`).
    pub code: ApiErrorCode,
    /// High-level category.
    pub category: ErrorCategory,
    /// Canonical HTTP status code.
    pub http_status: u16,
    /// Deterministic POSIX CLI exit code.
    pub exit_code: u8,
    /// Whether callers may safely retry this request.
    pub retryable: bool,
    /// Optional suggested retry backoff in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    /// Concise, host-path-sanitized diagnostic summary.
    pub message: String,
    /// Structured i18n interpolation parameters.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
    /// Optional field-level validation details.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<FieldErrorDetail>,
}

impl ApiError {
    /// Creates a structured [`ApiError`] with canonical category, HTTP status, exit code, and retryability.
    #[must_use]
    pub fn new(code: ApiErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            category: code.category(),
            http_status: code.http_status(),
            exit_code: code.exit_code(),
            retryable: code.retryable(),
            retry_after_ms: None,
            message: message.into(),
            params: BTreeMap::new(),
            details: Vec::new(),
        }
    }

    /// Attaches a structured key/value parameter (for i18n or machine consumers).
    #[must_use]
    pub fn with_param(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.params.insert(key.into(), value.into());
        self
    }

    /// Attaches field-level validation details.
    #[must_use]
    pub fn with_details(mut self, details: Vec<FieldErrorDetail>) -> Self {
        self.details = details;
        self
    }

    /// Attaches a suggested retry delay in milliseconds.
    #[must_use]
    pub const fn with_retry_after_ms(mut self, ms: u64) -> Self {
        self.retry_after_ms = Some(ms);
        self
    }
}

/// Sanitizes host filesystem paths down to a safe filename so errors never leak host directories.
#[must_use]
pub fn sanitize_path(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "<path>".to_owned(), |n| n.to_string_lossy().into_owned())
}

impl From<ModelError> for ApiError {
    fn from(err: ModelError) -> Self {
        Self::new(ApiErrorCode::InvalidInput, err.to_string())
    }
}

impl From<StorageError> for ApiError {
    #[allow(clippy::too_many_lines)]
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::Io { path, source } => Self::new(
                ApiErrorCode::IoError,
                format!("I/O error on `{}`: {}", sanitize_path(&path), source.kind()),
            )
            .with_param("file", sanitize_path(&path)),
            StorageError::Sqlite(e) => {
                let msg = e.to_string();
                if msg.contains("database is locked") || msg.contains("database table is locked") {
                    Self::new(ApiErrorCode::LockedRetryable, "database is temporarily locked")
                        .with_retry_after_ms(100)
                } else {
                    Self::new(ApiErrorCode::Internal, "storage engine error")
                }
            }
            StorageError::Json(e) => {
                let s = e.to_string();
                if s.contains("unknown field") {
                    Self::new(ApiErrorCode::UnknownField, s)
                } else {
                    Self::new(ApiErrorCode::InvalidJson, s)
                }
            }
            StorageError::Model(m) => Self::from(m),
            StorageError::Decimal(d) => Self::new(ApiErrorCode::InvalidInput, d.to_string()),
            StorageError::Formula(f) => {
                let s = f.to_string();
                if s.to_ascii_lowercase().contains("cycle") {
                    Self::new(ApiErrorCode::FormulaCycle, s)
                } else {
                    Self::new(ApiErrorCode::FormulaError, s)
                }
            }
            StorageError::Script(s) => {
                let msg = s.to_string();
                if matches!(s, skra_script::ScriptError::Cancelled) {
                    Self::new(ApiErrorCode::QueryCancelled, msg)
                } else if msg.contains("untrusted") {
                    Self::new(ApiErrorCode::UntrustedScript, msg)
                } else if msg.contains("timed out") || msg.contains("timeout") {
                    Self::new(ApiErrorCode::ScriptTimeout, msg)
                } else if msg.contains("memory") {
                    Self::new(ApiErrorCode::ScriptMemoryLimit, msg)
                } else {
                    Self::new(ApiErrorCode::FormulaError, msg)
                }
            }
            StorageError::Hlc(h) => Self::new(ApiErrorCode::Internal, h.to_string()),
            StorageError::InvalidRegex { pattern, message } => {
                Self::new(ApiErrorCode::InvalidInput, format!("invalid regex: {message}"))
                    .with_param("pattern", pattern)
            }
            StorageError::AlreadyExists(p) => {
                Self::new(ApiErrorCode::Conflict, "database already exists")
                    .with_param("file", sanitize_path(&p))
            }
            StorageError::NotFound(p) => Self::new(ApiErrorCode::NotFound, "database not found")
                .with_param("file", sanitize_path(&p)),
            StorageError::NotASkraDatabase { actual } => Self::new(
                ApiErrorCode::CorruptedDatabase,
                format!("not a Skra database (application_id = 0x{actual:08x})"),
            ),
            StorageError::UnsupportedNewerFormat { found, supported } => Self::new(
                ApiErrorCode::UnsupportedFormat,
                format!("database format v{found} is newer than supported v{supported}"),
            )
            .with_param("found", found.to_string())
            .with_param("supported", supported.to_string()),
            StorageError::IntegrityCheckFailed { details } => {
                Self::new(ApiErrorCode::CorruptedDatabase, details)
            }
            StorageError::ForeignKeyCheckFailed { violations } => Self::new(
                ApiErrorCode::ConstraintViolation,
                format!("foreign key check failed with {violations} violation(s)"),
            )
            .with_param("violations", violations.to_string()),
            StorageError::TableNotFound(id) => {
                Self::new(ApiErrorCode::TableNotFound, format!("table not found: {id}"))
                    .with_param("table_id", id.to_string())
            }
            StorageError::ColumnNotFound {
                table_id,
                column_id,
            } => Self::new(
                ApiErrorCode::ColumnNotFound,
                format!("column {column_id} not found on table {table_id}"),
            )
            .with_param("table_id", table_id.to_string())
            .with_param("column_id", column_id.to_string()),
            StorageError::RelationNotFound(id) => Self::new(
                ApiErrorCode::RelationNotFound,
                format!("relation not found: {id}"),
            )
            .with_param("relation_id", id.to_string()),
            StorageError::ScriptNotFound(id) => Self::new(
                ApiErrorCode::ScriptNotFound,
                format!("script not found: {id}"),
            )
            .with_param("script_id", id.to_string()),
            StorageError::ViewNotFound(id) => {
                Self::new(ApiErrorCode::ViewNotFound, format!("view not found: {id}"))
                    .with_param("view_id", id.to_string())
            }
            StorageError::DashboardNotFound(id) => Self::new(
                ApiErrorCode::DashboardNotFound,
                format!("dashboard not found: {id}"),
            )
            .with_param("dashboard_id", id.to_string()),
            StorageError::ImportProfileNotFound(id) => Self::new(
                ApiErrorCode::ImportProfileNotFound,
                format!("import profile not found: {id}"),
            )
            .with_param("import_profile_id", id.to_string()),
            StorageError::RecordNotFound {
                table_id,
                record_id,
            } => Self::new(
                ApiErrorCode::RecordNotFound,
                format!("record {record_id} not found in table {table_id}"),
            )
            .with_param("table_id", table_id.to_string())
            .with_param("record_id", record_id.to_string()),
            StorageError::DuplicateName { name } => {
                Self::new(ApiErrorCode::DuplicateName, format!("duplicate name `{name}`"))
                    .with_param("name", name)
            }
            StorageError::InvalidState { code } => {
                let err_code = match code {
                    "command_not_batchable" => ApiErrorCode::NotBatchable,
                    "revision_conflict" => ApiErrorCode::Conflict,
                    _ => ApiErrorCode::InvalidInput,
                };
                Self::new(err_code, format!("invalid state: {code}")).with_param("state", code)
            }
            StorageError::ConfirmationRequired => Self::new(
                ApiErrorCode::ConfirmationRequired,
                "irreversible operation requires explicit confirmation",
            ),
            StorageError::ValidationFailed(issues) => {
                let details = issues
                    .iter()
                    .map(|i| FieldErrorDetail {
                        path: format!("column:{}", i.column_id),
                        rule: format!("{:?}", i.code),
                        table_id: Some(i.table_id),
                        record_id: i.record_id,
                        column_id: Some(i.column_id),
                        params: BTreeMap::new(),
                    })
                    .collect();
                Self::new(
                    ApiErrorCode::Validation,
                    format!("validation failed with {} issue(s)", issues.len()),
                )
                .with_details(details)
            }
            StorageError::DeleteRestricted {
                relation_id,
                referencing_count,
            } => Self::new(
                ApiErrorCode::DeleteRestricted,
                format!(
                    "delete restricted by relation {relation_id} ({referencing_count} active reference(s))"
                ),
            )
            .with_param("relation_id", relation_id.to_string())
            .with_param("referencing_count", referencing_count.to_string()),
            StorageError::BlobNotFound(hash) => {
                Self::new(ApiErrorCode::BlobNotFound, format!("blob not found: {hash}"))
                    .with_param("hash", hash.to_hex())
            }
            StorageError::BlobCorrupted { expected, actual } => Self::new(
                ApiErrorCode::CorruptedDatabase,
                format!("blob checksum mismatch for {expected}: computed {actual}"),
            ),
            StorageError::EmptyHistory { direction } => {
                Self::new(ApiErrorCode::EmptyHistory, format!("nothing to {direction}"))
                    .with_param("direction", direction)
            }
            StorageError::OptimisticLockConflict {
                table_id,
                record_id,
                expected_updated_at,
                actual_updated_at,
            } => Self::new(
                ApiErrorCode::OptimisticLockConflict,
                format!(
                    "optimistic lock conflict on record {record_id}: expected {expected_updated_at}, found {actual_updated_at}"
                ),
            )
            .with_param("table_id", table_id.to_string())
            .with_param("record_id", record_id.to_string())
            .with_param("expected_updated_at", expected_updated_at.to_string())
            .with_param("actual_updated_at", actual_updated_at.to_string()),
            StorageError::SchemaVersionConflict { expected, actual } => Self::new(
                ApiErrorCode::SchemaVersionConflict,
                format!("schema version conflict: expected v{expected}, found v{actual}"),
            )
            .with_param("expected_schema_version", expected.to_string())
            .with_param("actual_schema_version", actual.to_string()),
            StorageError::IdempotencyConflict { key } => Self::new(
                ApiErrorCode::IdempotencyConflict,
                format!("idempotency key `{key}` was already used with a different payload"),
            )
            .with_param("idempotency_key", key),
            StorageError::AmbiguousKeyMatch { table_id, matches } => Self::new(
                ApiErrorCode::AmbiguousReference,
                format!("upsert match key matched {matches} active rows in table {table_id}"),
            )
            .with_param("table_id", table_id.to_string())
            .with_param("matches", matches.to_string()),
            StorageError::UndoTxNotOwned => Self::new(
                ApiErrorCode::PermissionDenied,
                "transaction cannot be reverted by this caller",
            ),
            StorageError::CorruptedCatalog(msg) => {
                Self::new(ApiErrorCode::CorruptedDatabase, msg)
            }
            StorageError::LockPoisoned => {
                Self::new(ApiErrorCode::LockedRetryable, "writer lock unavailable")
                    .with_retry_after_ms(100)
            }
        }
    }
}

impl From<QueryError> for ApiError {
    fn from(err: QueryError) -> Self {
        match err {
            QueryError::Storage(s) => Self::from(s),
            QueryError::Model(m) => Self::from(m),
            QueryError::Cancelled => Self::new(ApiErrorCode::QueryCancelled, "query cancelled"),
            QueryError::Timeout { timeout_ms } => Self::new(
                ApiErrorCode::QueryTimeout,
                format!("query timed out after {timeout_ms} ms"),
            )
            .with_param("timeout_ms", timeout_ms.to_string()),
            QueryError::InvalidCursor { reason } => Self::new(ApiErrorCode::InvalidCursor, reason),
            QueryError::LimitExceeded { limit, max } => Self::new(
                ApiErrorCode::LimitExceeded,
                format!("query limit exceeded (`{limit}` max is {max})"),
            )
            .with_param("limit", limit)
            .with_param("max", max.to_string()),
            other => Self::new(ApiErrorCode::InvalidInput, other.to_string()),
        }
    }
}

impl From<RenderError> for ApiError {
    fn from(err: RenderError) -> Self {
        match err {
            RenderError::Query(q) => Self::from(q),
            RenderError::Model(m) => Self::from(m),
            RenderError::TableNotFound(id) => Self::new(
                ApiErrorCode::TableNotFound,
                format!("table not found: {id}"),
            ),
            RenderError::ColumnNotFound {
                table_id,
                column_id,
            } => Self::new(
                ApiErrorCode::ColumnNotFound,
                format!("column {column_id} not found on table {table_id}"),
            ),
            RenderError::ViewNotFound(id) => {
                Self::new(ApiErrorCode::ViewNotFound, format!("view not found: {id}"))
            }
            RenderError::DashboardNotFound(id) => Self::new(
                ApiErrorCode::DashboardNotFound,
                format!("dashboard not found: {id}"),
            ),
            other => Self::new(ApiErrorCode::InvalidInput, other.to_string()),
        }
    }
}
