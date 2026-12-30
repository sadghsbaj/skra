//! Typed, i18n-ready FFI error contract for `skra-ffi`.
//!
//! Core errors are mapped into a stable [`FfiErrorCode`] enum plus structured key-value
//! [`FfiErrorParam`] entries so native Android (`strings.xml`) and Desktop clients can render
//! localized messages without relying on hardcoded English prose.

use skra_model::{ModelError, SyncShieldAlert};
use skra_query::QueryError;
use skra_render::RenderError;
use skra_script::{FormulaError, ScriptError};
use skra_storage::StorageError;
use skra_sync::SyncError;

/// Stable machine-readable error code exposed across UniFFI for client localization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiErrorCode {
    /// Caller supplied an invalid argument, identifier, path, or state transition.
    InvalidInput,
    /// Caller supplied malformed JSON or a payload failing schema deserialization.
    InvalidJson,
    /// Requested entity or file does not exist.
    NotFound,
    /// Referenced logical table does not exist or is archived.
    TableNotFound,
    /// Referenced logical column does not exist or is archived.
    ColumnNotFound,
    /// Referenced record does not exist or has an incompatible active/deleted state.
    RecordNotFound,
    /// Referenced saved view does not exist.
    ViewNotFound,
    /// Referenced saved dashboard does not exist.
    DashboardNotFound,
    /// Referenced saved import profile does not exist.
    ImportProfileNotFound,
    /// Duplicate active API/display name or target already exists.
    DuplicateName,
    /// Hard column constraint validation failed (`validation_issues_json` param carries details).
    ValidationFailed,
    /// Referential integrity, unique, or foreign-key constraint blocked the mutation.
    ConstraintViolation,
    /// Circular dependency detected in the formula DAG.
    FormulaCycle,
    /// Formula syntax, static analysis, or evaluation error.
    FormulaError,
    /// Sandboxed JavaScript execution exceeded its wall-clock timeout budget.
    ScriptTimeout,
    /// Sandboxed JavaScript execution exceeded its heap memory budget.
    ScriptMemoryLimit,
    /// Query or script was cooperatively cancelled (or hit its query timeout).
    QueryCancelled,
    /// End-to-end encryption, key file, envelope, or pairing code verification failed.
    SyncCryptoError,
    /// Sync Shield #2 paused sync due to an incoming mass deletion.
    SyncShieldMassDeletion,
    /// Sync Shield paused sync due to excessive peer HLC clock skew.
    SyncShieldClockSkew,
    /// Sync Shield #3 blocked an un-synced empty replica from pushing before pulling.
    SyncShieldStartFresh,
    /// Remote checkpoint lags behind already-synced peer watermarks.
    SyncStaleCheckpoint,
    /// Conflict lookup or resolution failed (missing, already resolved, or non-restorable).
    SyncConflictError,
    /// `.skra` archive or file path violated a security guard (zip-slip, symlink, bomb limit).
    ArchiveSecurityError,
    /// Filesystem or transport I/O error.
    IoError,
    /// Database file is corrupted, not a Skra bundle, or uses an unsupported newer format.
    CorruptedDatabase,
    /// SQLite database is busy/locked or an internal mutex was poisoned.
    DatabaseLocked,
    /// Unexpected internal engine failure.
    InternalError,
}

/// Structured key-value parameter attached to an [`FfiError`] for i18n template interpolation.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiErrorParam {
    /// Stable parameter key (e.g., `"table_id"`, `"delete_count"`, `"drift_ms"`).
    pub key: String,
    /// Canonical stringified parameter value.
    pub value: String,
}

impl FfiErrorParam {
    /// Constructs a new key-value parameter pair.
    #[must_use]
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
        }
    }
}

/// Typed FFI error returned across the UniFFI boundary.
///
/// Clients must localize using `code` + `params` and reserve `debug_detail` strictly for logs.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Error)]
pub enum FfiError {
    /// Structured error carrying a stable i18n code, typed parameters, and technical debug detail.
    Coded {
        /// Stable machine-readable error code for client localization.
        code: FfiErrorCode,
        /// Structured key-value parameters for i18n string formatting.
        params: Vec<FfiErrorParam>,
        /// Technical diagnostic detail for developer logs only (never UI prose).
        debug_detail: String,
    },
}

impl std::fmt::Display for FfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Coded {
                code, debug_detail, ..
            } => write!(f, "{code:?}: {debug_detail}"),
        }
    }
}

impl std::error::Error for FfiError {}

impl FfiError {
    /// Constructs a coded [`FfiError`] with structured parameters and technical debug detail.
    #[must_use]
    pub fn coded(
        code: FfiErrorCode,
        params: Vec<FfiErrorParam>,
        debug_detail: impl Into<String>,
    ) -> Self {
        Self::Coded {
            code,
            params,
            debug_detail: debug_detail.into(),
        }
    }

    /// Constructs an [`FfiErrorCode::InvalidInput`] error.
    #[must_use]
    pub fn invalid_input(
        field: impl Into<String>,
        reason: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self::coded(
            FfiErrorCode::InvalidInput,
            vec![
                FfiErrorParam::new("field", field),
                FfiErrorParam::new("reason", reason),
            ],
            detail,
        )
    }

    /// Constructs an [`FfiErrorCode::InvalidJson`] error with source `line` and `column` params.
    #[must_use]
    pub fn invalid_json(context: impl Into<String>, err: &serde_json::Error) -> Self {
        Self::coded(
            FfiErrorCode::InvalidJson,
            vec![
                FfiErrorParam::new("context", context),
                FfiErrorParam::new("line", err.line().to_string()),
                FfiErrorParam::new("column", err.column().to_string()),
            ],
            err.to_string(),
        )
    }

    /// Constructs an [`FfiErrorCode::ArchiveSecurityError`] error.
    #[must_use]
    pub fn archive_security(reason: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::coded(
            FfiErrorCode::ArchiveSecurityError,
            vec![FfiErrorParam::new("reason", reason)],
            detail,
        )
    }

    /// Constructs an [`FfiErrorCode::IoError`] (or [`FfiErrorCode::ArchiveSecurityError`] for
    /// `ELOOP`), exposing only a sanitized basename in `params["path"]` and keeping full paths in
    /// `debug_detail`.
    #[must_use]
    pub fn io(path: &std::path::Path, err: &std::io::Error) -> Self {
        let full_detail = format!("{}: {err}", path.display());
        if is_eloop(err) {
            return Self::archive_security("symlink_not_allowed", full_detail);
        }
        let mut params = Vec::with_capacity(2);
        if let Some(name) = sanitize_path_param(path) {
            params.push(FfiErrorParam::new("path", name));
        }
        params.push(FfiErrorParam::new("io_kind", format!("{:?}", err.kind())));
        Self::coded(FfiErrorCode::IoError, params, full_detail)
    }

    /// Returns the error's stable [`FfiErrorCode`].
    #[must_use]
    pub const fn code(&self) -> FfiErrorCode {
        match self {
            Self::Coded { code, .. } => *code,
        }
    }

    /// Returns the structured parameters slice.
    #[must_use]
    pub fn params(&self) -> &[FfiErrorParam] {
        match self {
            Self::Coded { params, .. } => params,
        }
    }

    /// Looks up a parameter value by key.
    #[must_use]
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params()
            .iter()
            .find(|p| p.key == key)
            .map(|p| p.value.as_str())
    }

    /// Returns the technical diagnostic detail string.
    #[must_use]
    pub fn debug_detail(&self) -> &str {
        match self {
            Self::Coded { debug_detail, .. } => debug_detail,
        }
    }
}

/// Returns `true` when `err` represents OS `ELOOP` (symlink loop / `O_NOFOLLOW` rejection).
pub(crate) fn is_eloop(err: &std::io::Error) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        #[cfg(any(target_arch = "mips", target_arch = "mips64"))]
        const ELOOP: i32 = 90;
        #[cfg(any(target_arch = "sparc", target_arch = "sparc64"))]
        const ELOOP: i32 = 62;
        #[cfg(not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "sparc",
            target_arch = "sparc64"
        )))]
        const ELOOP: i32 = 40;
        err.raw_os_error() == Some(ELOOP)
    }
    #[cfg(any(target_vendor = "apple", target_os = "openbsd"))]
    {
        err.raw_os_error() == Some(62)
    }
    #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
    {
        matches!(err.raw_os_error(), Some(62 | 31))
    }
    #[cfg(target_os = "netbsd")]
    {
        matches!(err.raw_os_error(), Some(62 | 79))
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    {
        let _ = err;
        false
    }
}

/// Returns a UI-safe basename for `params["path"]`, omitting internal staging filenames
/// (`.skra-*`, `.rebootstrap-*`, `blob-*.tmp`, `<uuid>.tmp`, `bootstrap-*.sqlite`) and
/// internal bundle/sync paths (`data.sqlite*`, `manifest.json`, `blobs/<2hex>/<64hex>[.enc]`).
/// Full paths remain strictly in `debug_detail`.
pub(crate) fn sanitize_path_param(path: &std::path::Path) -> Option<String> {
    let raw = path.to_string_lossy();
    let stripped = raw.trim_end_matches(['/', '\\']);
    let mut parts = stripped.rsplit(['/', '\\']).filter(|s| !s.is_empty());
    let leaf = parts.next()?.trim();
    if leaf.is_empty()
        || leaf == "."
        || leaf == ".."
        || (leaf.len() == 2 && leaf.ends_with(':') && leaf.as_bytes()[0].is_ascii_alphabetic())
    {
        return None;
    }
    let lower = leaf.to_ascii_lowercase();
    let lower_path = std::path::Path::new(&lower);
    let is_tmp_ext = lower_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"));
    let is_sqlite_ext = lower_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sqlite"));
    let is_uuid_tmp = lower.strip_suffix(".tmp").is_some_and(is_hyphenated_uuid);
    if lower.starts_with(".skra-")
        || lower.starts_with(".rebootstrap-")
        || matches!(
            lower.as_str(),
            "data.sqlite"
                | "data.sqlite-wal"
                | "data.sqlite-shm"
                | "data.sqlite-journal"
                | "manifest.json"
        )
        || (is_tmp_ext && (lower.starts_with("blob-") || is_uuid_tmp))
        || (is_sqlite_ext && lower.starts_with("bootstrap-"))
    {
        return None;
    }
    // Omit internal content-addressed blob shard paths (`.../blobs/<2-hex>/<64-hex>[.enc]`).
    let blob_stem = lower.strip_suffix(".enc").unwrap_or(lower.as_str());
    if blob_stem.len() == 64
        && blob_stem.bytes().all(|b| b.is_ascii_hexdigit())
        && let Some(shard_name) = parts.next()
        && shard_name.len() == 2
        && shard_name.bytes().all(|b| b.is_ascii_hexdigit())
        && parts
            .next()
            .is_some_and(|n| n.eq_ignore_ascii_case("blobs"))
    {
        return None;
    }
    Some(leaf.to_owned())
}

fn is_hyphenated_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, &b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

fn map_sqlite_error(err: &rusqlite::Error, detail: String) -> FfiError {
    match err {
        rusqlite::Error::SqliteFailure(ffi, _) => match ffi.code {
            rusqlite::ErrorCode::DiskFull => FfiError::coded(
                FfiErrorCode::IoError,
                vec![FfiErrorParam::new("reason", "disk_full")],
                detail,
            ),
            rusqlite::ErrorCode::OperationInterrupted => {
                FfiError::coded(FfiErrorCode::QueryCancelled, Vec::new(), detail)
            }
            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked => {
                FfiError::coded(FfiErrorCode::DatabaseLocked, Vec::new(), detail)
            }
            rusqlite::ErrorCode::ConstraintViolation => {
                FfiError::coded(FfiErrorCode::ConstraintViolation, Vec::new(), detail)
            }
            rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase => {
                FfiError::coded(FfiErrorCode::CorruptedDatabase, Vec::new(), detail)
            }
            _ => FfiError::coded(FfiErrorCode::InternalError, Vec::new(), detail),
        },
        _ => FfiError::coded(FfiErrorCode::InternalError, Vec::new(), detail),
    }
}

impl From<serde_json::Error> for FfiError {
    fn from(err: serde_json::Error) -> Self {
        Self::coded(
            FfiErrorCode::InvalidJson,
            vec![
                FfiErrorParam::new("line", err.line().to_string()),
                FfiErrorParam::new("column", err.column().to_string()),
            ],
            err.to_string(),
        )
    }
}

impl From<ModelError> for FfiError {
    fn from(err: ModelError) -> Self {
        let params = match &err {
            ModelError::InvalidIdBytes { expected, actual } => vec![
                FfiErrorParam::new("expected", expected.to_string()),
                FfiErrorParam::new("actual", actual.to_string()),
            ],
            ModelError::InvalidUuidString(s) => vec![FfiErrorParam::new("uuid", s.clone())],
            ModelError::InvalidBlobHash(s) => vec![FfiErrorParam::new("blob_hash", s.clone())],
            ModelError::InvalidApiName(s) => vec![FfiErrorParam::new("api_name", s.clone())],
            ModelError::InvalidDisplayName(s) => {
                vec![FfiErrorParam::new("display_name", s.clone())]
            }
            ModelError::InvalidIsoDate(s) => vec![FfiErrorParam::new("date", s.clone())],
            ModelError::NonFiniteFloat => {
                vec![FfiErrorParam::new("reason", "non_finite_float")]
            }
            ModelError::Decimal(_) => vec![FfiErrorParam::new("reason", "decimal_error")],
        };
        Self::coded(FfiErrorCode::InvalidInput, params, err.to_string())
    }
}

impl From<FormulaError> for FfiError {
    fn from(err: FormulaError) -> Self {
        let detail = err.to_string();
        match err {
            FormulaError::CycleDetected { cycle } => {
                let cycle_json = serde_json::to_string(&cycle).unwrap_or_else(|_| "[]".to_owned());
                Self::coded(
                    FfiErrorCode::FormulaCycle,
                    vec![FfiErrorParam::new("cycle_column_ids_json", cycle_json)],
                    detail,
                )
            }
            FormulaError::DynamicAccessNotAllowed { ident, .. } => Self::coded(
                FfiErrorCode::FormulaError,
                vec![
                    FfiErrorParam::new("reason", "dynamic_access_not_allowed"),
                    FfiErrorParam::new("ident", ident),
                ],
                detail,
            ),
            FormulaError::UnknownReference { name, .. } => Self::coded(
                FfiErrorCode::FormulaError,
                vec![
                    FfiErrorParam::new("reason", "unknown_reference"),
                    FfiErrorParam::new("name", name),
                ],
                detail,
            ),
            FormulaError::UnsupportedReference { name, .. } => Self::coded(
                FfiErrorCode::FormulaError,
                vec![
                    FfiErrorParam::new("reason", "unsupported_reference"),
                    FfiErrorParam::new("name", name),
                ],
                detail,
            ),
            FormulaError::InvalidRelation { relation_id } => Self::coded(
                FfiErrorCode::FormulaError,
                vec![
                    FfiErrorParam::new("reason", "invalid_relation"),
                    FfiErrorParam::new("relation_id", relation_id.to_string()),
                ],
                detail,
            ),
            FormulaError::SourceTooLarge { max_bytes } => Self::coded(
                FfiErrorCode::FormulaError,
                vec![
                    FfiErrorParam::new("reason", "source_too_large"),
                    FfiErrorParam::new("max_bytes", max_bytes.to_string()),
                ],
                detail,
            ),
            FormulaError::EmptySource => Self::coded(
                FfiErrorCode::FormulaError,
                vec![FfiErrorParam::new("reason", "empty_source")],
                detail,
            ),
            FormulaError::SyntaxError(_) => Self::coded(
                FfiErrorCode::FormulaError,
                vec![FfiErrorParam::new("reason", "syntax_error")],
                detail,
            ),
            FormulaError::Decimal(_) => Self::coded(
                FfiErrorCode::FormulaError,
                vec![FfiErrorParam::new("reason", "decimal_error")],
                detail,
            ),
            FormulaError::Model(_) => Self::coded(
                FfiErrorCode::FormulaError,
                vec![FfiErrorParam::new("reason", "model_error")],
                detail,
            ),
        }
    }
}

impl From<ScriptError> for FfiError {
    fn from(err: ScriptError) -> Self {
        let detail = err.to_string();
        match err {
            ScriptError::Timeout { timeout_ms } => Self::coded(
                FfiErrorCode::ScriptTimeout,
                vec![FfiErrorParam::new("timeout_ms", timeout_ms.to_string())],
                detail,
            ),
            ScriptError::MemoryLimitExceeded { max_bytes } => Self::coded(
                FfiErrorCode::ScriptMemoryLimit,
                vec![FfiErrorParam::new("max_bytes", max_bytes.to_string())],
                detail,
            ),
            ScriptError::Cancelled => Self::coded(FfiErrorCode::QueryCancelled, Vec::new(), detail),
            ScriptError::UntrustedScript => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![FfiErrorParam::new("reason", "untrusted_script")],
                detail,
            ),
            ScriptError::SourceTooLarge { max_bytes } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![
                    FfiErrorParam::new("reason", "source_too_large"),
                    FfiErrorParam::new("max_bytes", max_bytes.to_string()),
                ],
                detail,
            ),
            ScriptError::OperationLimitExceeded { max_ops } => Self::coded(
                FfiErrorCode::FormulaError,
                vec![
                    FfiErrorParam::new("reason", "operation_limit_exceeded"),
                    FfiErrorParam::new("max_ops", max_ops.to_string()),
                ],
                detail,
            ),
            ScriptError::TriggerReentrancyExceeded { max_depth } => Self::coded(
                FfiErrorCode::FormulaError,
                vec![
                    FfiErrorParam::new("reason", "trigger_reentrancy_exceeded"),
                    FfiErrorParam::new("max_depth", max_depth.to_string()),
                ],
                detail,
            ),
            ScriptError::Evaluation(_)
            | ScriptError::ResultTypeMismatch(_)
            | ScriptError::HostError(_) => {
                Self::coded(FfiErrorCode::FormulaError, Vec::new(), detail)
            }
        }
    }
}

#[allow(clippy::too_many_lines)]
impl From<StorageError> for FfiError {
    fn from(err: StorageError) -> Self {
        let detail = err.to_string();
        match err {
            StorageError::Io { path, source } => Self::io(&path, &source),
            StorageError::Sqlite(e) => map_sqlite_error(&e, detail),
            StorageError::Json(e) => Self::from(e),
            StorageError::Model(m) => Self::from(m),
            StorageError::Decimal(_) => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![FfiErrorParam::new("reason", "decimal_error")],
                detail,
            ),
            StorageError::Formula(f) => Self::from(f),
            StorageError::Script(s) => Self::from(s),
            StorageError::Hlc(_) => Self::coded(FfiErrorCode::InternalError, Vec::new(), detail),
            StorageError::InvalidRegex { pattern, .. } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![
                    FfiErrorParam::new("reason", "invalid_regex"),
                    FfiErrorParam::new("pattern", pattern),
                ],
                detail,
            ),
            StorageError::AlreadyExists(path) => {
                let params = sanitize_path_param(&path)
                    .map(|name| vec![FfiErrorParam::new("path", name)])
                    .unwrap_or_default();
                Self::coded(FfiErrorCode::DuplicateName, params, detail)
            }
            StorageError::NotFound(path) => {
                let params = sanitize_path_param(&path)
                    .map(|name| vec![FfiErrorParam::new("path", name)])
                    .unwrap_or_default();
                Self::coded(FfiErrorCode::NotFound, params, detail)
            }
            StorageError::NotASkraDatabase { actual } => Self::coded(
                FfiErrorCode::CorruptedDatabase,
                vec![
                    FfiErrorParam::new("reason", "not_a_skra_database"),
                    FfiErrorParam::new("actual_application_id", format!("0x{actual:08x}")),
                ],
                detail,
            ),
            StorageError::UnsupportedNewerFormat { found, supported } => Self::coded(
                FfiErrorCode::CorruptedDatabase,
                vec![
                    FfiErrorParam::new("reason", "unsupported_newer_format"),
                    FfiErrorParam::new("found_version", found.to_string()),
                    FfiErrorParam::new("supported_version", supported.to_string()),
                ],
                detail,
            ),
            StorageError::IntegrityCheckFailed { .. } | StorageError::CorruptedCatalog(_) => {
                Self::coded(FfiErrorCode::CorruptedDatabase, Vec::new(), detail)
            }
            StorageError::ForeignKeyCheckFailed { violations } => Self::coded(
                FfiErrorCode::ConstraintViolation,
                vec![FfiErrorParam::new("violations", violations.to_string())],
                detail,
            ),
            StorageError::TableNotFound(table_id) => Self::coded(
                FfiErrorCode::TableNotFound,
                vec![FfiErrorParam::new("table_id", table_id.to_string())],
                detail,
            ),
            StorageError::ColumnNotFound {
                table_id,
                column_id,
            } => Self::coded(
                FfiErrorCode::ColumnNotFound,
                vec![
                    FfiErrorParam::new("table_id", table_id.to_string()),
                    FfiErrorParam::new("column_id", column_id.to_string()),
                ],
                detail,
            ),
            StorageError::RelationNotFound(relation_id) => Self::coded(
                FfiErrorCode::NotFound,
                vec![
                    FfiErrorParam::new("entity", "relation"),
                    FfiErrorParam::new("relation_id", relation_id.to_string()),
                ],
                detail,
            ),
            StorageError::ScriptNotFound(script_id) => Self::coded(
                FfiErrorCode::NotFound,
                vec![
                    FfiErrorParam::new("entity", "script"),
                    FfiErrorParam::new("script_id", script_id.to_string()),
                ],
                detail,
            ),
            StorageError::ViewNotFound(view_id) => Self::coded(
                FfiErrorCode::ViewNotFound,
                vec![FfiErrorParam::new("view_id", view_id.to_string())],
                detail,
            ),
            StorageError::DashboardNotFound(dashboard_id) => Self::coded(
                FfiErrorCode::DashboardNotFound,
                vec![FfiErrorParam::new("dashboard_id", dashboard_id.to_string())],
                detail,
            ),
            StorageError::ImportProfileNotFound(profile_id) => Self::coded(
                FfiErrorCode::ImportProfileNotFound,
                vec![FfiErrorParam::new(
                    "import_profile_id",
                    profile_id.to_string(),
                )],
                detail,
            ),
            StorageError::RecordNotFound {
                table_id,
                record_id,
            } => Self::coded(
                FfiErrorCode::RecordNotFound,
                vec![
                    FfiErrorParam::new("table_id", table_id.to_string()),
                    FfiErrorParam::new("record_id", record_id.to_string()),
                ],
                detail,
            ),
            StorageError::DuplicateName { name } => Self::coded(
                FfiErrorCode::DuplicateName,
                vec![FfiErrorParam::new("name", name)],
                detail,
            ),
            StorageError::InvalidState { code } => {
                let mapped = if code.starts_with("archive_")
                    || code == "symlink_not_allowed"
                    || code == "expected_regular_file"
                    || code == "export_target_is_live_database"
                    || code == "backup_target_is_live_database"
                {
                    FfiErrorCode::ArchiveSecurityError
                } else if code.starts_with("conflict_") || code == "schema_conflict_not_restorable"
                {
                    FfiErrorCode::SyncConflictError
                } else {
                    FfiErrorCode::InvalidInput
                };
                Self::coded(mapped, vec![FfiErrorParam::new("reason", code)], detail)
            }
            StorageError::ConfirmationRequired => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![FfiErrorParam::new("reason", "confirmation_required")],
                detail,
            ),
            StorageError::ValidationFailed(issues) => {
                let issues_json =
                    serde_json::to_string(&issues).unwrap_or_else(|_| "[]".to_owned());
                Self::coded(
                    FfiErrorCode::ValidationFailed,
                    vec![
                        FfiErrorParam::new("count", issues.len().to_string()),
                        FfiErrorParam::new("validation_issues_json", issues_json),
                    ],
                    detail,
                )
            }
            StorageError::DeleteRestricted {
                relation_id,
                referencing_count,
            } => Self::coded(
                FfiErrorCode::ConstraintViolation,
                vec![
                    FfiErrorParam::new("reason", "delete_restricted"),
                    FfiErrorParam::new("relation_id", relation_id.to_string()),
                    FfiErrorParam::new("referencing_count", referencing_count.to_string()),
                ],
                detail,
            ),
            StorageError::BlobNotFound(hash) => Self::coded(
                FfiErrorCode::NotFound,
                vec![
                    FfiErrorParam::new("entity", "blob"),
                    FfiErrorParam::new("blob_hash", hash.to_hex()),
                ],
                detail,
            ),
            StorageError::BlobCorrupted { expected, actual } => Self::coded(
                FfiErrorCode::CorruptedDatabase,
                vec![
                    FfiErrorParam::new("reason", "blob_corrupted"),
                    FfiErrorParam::new("expected", expected.to_hex()),
                    FfiErrorParam::new("actual", actual.to_hex()),
                ],
                detail,
            ),
            StorageError::EmptyHistory { direction } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![
                    FfiErrorParam::new("reason", "empty_history"),
                    FfiErrorParam::new("direction", direction),
                ],
                detail,
            ),
            StorageError::OptimisticLockConflict {
                table_id,
                record_id,
                expected_updated_at,
                actual_updated_at,
            } => Self::coded(
                FfiErrorCode::SyncConflictError,
                vec![
                    FfiErrorParam::new("reason", "optimistic_lock_conflict"),
                    FfiErrorParam::new("table_id", table_id.to_string()),
                    FfiErrorParam::new("record_id", record_id.to_string()),
                    FfiErrorParam::new("expected_updated_at", expected_updated_at.to_string()),
                    FfiErrorParam::new("actual_updated_at", actual_updated_at.to_string()),
                ],
                detail,
            ),
            StorageError::SchemaVersionConflict { expected, actual } => Self::coded(
                FfiErrorCode::SyncConflictError,
                vec![
                    FfiErrorParam::new("reason", "schema_version_conflict"),
                    FfiErrorParam::new("expected", expected.to_string()),
                    FfiErrorParam::new("actual", actual.to_string()),
                ],
                detail,
            ),
            StorageError::IdempotencyConflict { key } => Self::coded(
                FfiErrorCode::SyncConflictError,
                vec![
                    FfiErrorParam::new("reason", "idempotency_conflict"),
                    FfiErrorParam::new("key", key),
                ],
                detail,
            ),
            StorageError::AmbiguousKeyMatch { table_id, matches } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![
                    FfiErrorParam::new("reason", "ambiguous_key_match"),
                    FfiErrorParam::new("table_id", table_id.to_string()),
                    FfiErrorParam::new("matches", matches.to_string()),
                ],
                detail,
            ),
            StorageError::UndoTxNotOwned => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![FfiErrorParam::new("reason", "undo_tx_not_owned")],
                detail,
            ),
            StorageError::LockPoisoned => {
                Self::coded(FfiErrorCode::DatabaseLocked, Vec::new(), detail)
            }
        }
    }
}

impl From<QueryError> for FfiError {
    fn from(err: QueryError) -> Self {
        let detail = err.to_string();
        match err {
            QueryError::Storage(s) => Self::from(s),
            QueryError::Sqlite(e) => map_sqlite_error(&e, detail),
            QueryError::Model(m) => Self::from(m),
            QueryError::Decimal(_) => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![FfiErrorParam::new("reason", "decimal_error")],
                detail,
            ),
            QueryError::Json(j) => Self::from(j),
            QueryError::TableNotFound(table_id) => Self::coded(
                FfiErrorCode::TableNotFound,
                vec![FfiErrorParam::new("table_id", table_id.to_string())],
                detail,
            ),
            QueryError::ColumnNotFound {
                table_id,
                column_id,
            } => Self::coded(
                FfiErrorCode::ColumnNotFound,
                vec![
                    FfiErrorParam::new("table_id", table_id.to_string()),
                    FfiErrorParam::new("column_id", column_id.to_string()),
                ],
                detail,
            ),
            QueryError::RelationNotFound(relation_id) => Self::coded(
                FfiErrorCode::NotFound,
                vec![
                    FfiErrorParam::new("entity", "relation"),
                    FfiErrorParam::new("relation_id", relation_id.to_string()),
                ],
                detail,
            ),
            QueryError::InvalidCursor { reason } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![
                    FfiErrorParam::new("reason", "invalid_cursor"),
                    FfiErrorParam::new("cursor_reason", reason),
                ],
                detail,
            ),
            QueryError::IncompatiblePredicate { .. } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![FfiErrorParam::new("reason", "incompatible_predicate")],
                detail,
            ),
            QueryError::InvalidRollup { .. } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![FfiErrorParam::new("reason", "invalid_rollup")],
                detail,
            ),
            QueryError::InvalidJsonPath { path } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![
                    FfiErrorParam::new("reason", "invalid_json_path"),
                    FfiErrorParam::new("path", path),
                ],
                detail,
            ),
            QueryError::LimitExceeded { limit, max } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![
                    FfiErrorParam::new("reason", "query_limit_exceeded"),
                    FfiErrorParam::new("limit", limit),
                    FfiErrorParam::new("max", max.to_string()),
                ],
                detail,
            ),
            QueryError::Cancelled => Self::coded(FfiErrorCode::QueryCancelled, Vec::new(), detail),
            QueryError::Timeout { timeout_ms } => Self::coded(
                FfiErrorCode::QueryCancelled,
                vec![
                    FfiErrorParam::new("reason", "timeout"),
                    FfiErrorParam::new("timeout_ms", timeout_ms.to_string()),
                ],
                detail,
            ),
            QueryError::CorruptedResult(_) => {
                Self::coded(FfiErrorCode::CorruptedDatabase, Vec::new(), detail)
            }
        }
    }
}

impl From<RenderError> for FfiError {
    fn from(err: RenderError) -> Self {
        let detail = err.to_string();
        match err {
            RenderError::Query(q) => Self::from(q),
            RenderError::Model(m) => Self::from(m),
            RenderError::TableNotFound(table_id) => Self::coded(
                FfiErrorCode::TableNotFound,
                vec![FfiErrorParam::new("table_id", table_id.to_string())],
                detail,
            ),
            RenderError::ColumnNotFound {
                table_id,
                column_id,
            } => Self::coded(
                FfiErrorCode::ColumnNotFound,
                vec![
                    FfiErrorParam::new("table_id", table_id.to_string()),
                    FfiErrorParam::new("column_id", column_id.to_string()),
                ],
                detail,
            ),
            RenderError::ViewNotFound(view_id) => Self::coded(
                FfiErrorCode::ViewNotFound,
                vec![FfiErrorParam::new("view_id", view_id.to_string())],
                detail,
            ),
            RenderError::DashboardNotFound(dashboard_id) => Self::coded(
                FfiErrorCode::DashboardNotFound,
                vec![FfiErrorParam::new("dashboard_id", dashboard_id.to_string())],
                detail,
            ),
            RenderError::WidgetNotFound(widget_id) => Self::coded(
                FfiErrorCode::NotFound,
                vec![
                    FfiErrorParam::new("entity", "widget"),
                    FfiErrorParam::new("widget_id", widget_id),
                ],
                detail,
            ),
            RenderError::InvalidGeometry { .. } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![FfiErrorParam::new("reason", "invalid_geometry")],
                detail,
            ),
            RenderError::InvalidChartConfig { .. } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![FfiErrorParam::new("reason", "invalid_chart_config")],
                detail,
            ),
            RenderError::FindFormParseError { column_id, raw, .. } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![
                    FfiErrorParam::new("reason", "find_form_parse_error"),
                    FfiErrorParam::new("column_id", column_id.to_string()),
                    FfiErrorParam::new("raw", raw),
                ],
                detail,
            ),
        }
    }
}

fn map_sync_shield_alert(alert: SyncShieldAlert, detail: String) -> FfiError {
    match alert {
        SyncShieldAlert::MassDeletion {
            table_id,
            delete_count,
            active_count,
        } => FfiError::coded(
            FfiErrorCode::SyncShieldMassDeletion,
            vec![
                FfiErrorParam::new("table_id", table_id.to_string()),
                FfiErrorParam::new("delete_count", delete_count.to_string()),
                FfiErrorParam::new("active_count", active_count.to_string()),
            ],
            detail,
        ),
        SyncShieldAlert::ClockSkew {
            peer_node_id,
            drift_ms,
            max_drift_ms,
        } => FfiError::coded(
            FfiErrorCode::SyncShieldClockSkew,
            vec![
                FfiErrorParam::new("peer_node_id", peer_node_id.as_str().to_owned()),
                FfiErrorParam::new("drift_ms", drift_ms.to_string()),
                FfiErrorParam::new("max_drift_ms", max_drift_ms.to_string()),
            ],
            detail,
        ),
        SyncShieldAlert::StartFreshPullRequired { remote_batch_count } => FfiError::coded(
            FfiErrorCode::SyncShieldStartFresh,
            vec![FfiErrorParam::new(
                "remote_batch_count",
                remote_batch_count.to_string(),
            )],
            detail,
        ),
    }
}

impl From<SyncError> for FfiError {
    fn from(err: SyncError) -> Self {
        let detail = err.to_string();
        match err {
            SyncError::Storage(s) => Self::from(s),
            SyncError::Model(m) => Self::from(m),
            SyncError::Json(j) => Self::from(j),
            SyncError::Io(e) => {
                if is_eloop(&e) {
                    return Self::archive_security("symlink_not_allowed", detail);
                }
                Self::coded(
                    FfiErrorCode::IoError,
                    vec![FfiErrorParam::new("io_kind", format!("{:?}", e.kind()))],
                    detail,
                )
            }
            SyncError::Crypto(_) => Self::coded(
                FfiErrorCode::SyncCryptoError,
                vec![FfiErrorParam::new("reason", "crypto")],
                detail,
            ),
            SyncError::EnvelopeInvalid(_) => Self::coded(
                FfiErrorCode::SyncCryptoError,
                vec![FfiErrorParam::new("reason", "envelope_invalid")],
                detail,
            ),
            SyncError::BlobHashMismatch => Self::coded(
                FfiErrorCode::SyncCryptoError,
                vec![FfiErrorParam::new("reason", "blob_hash_mismatch")],
                detail,
            ),
            SyncError::InvalidPairingCode(_) => Self::coded(
                FfiErrorCode::SyncCryptoError,
                vec![FfiErrorParam::new("reason", "invalid_pairing_code")],
                detail,
            ),
            SyncError::DatabaseIdMismatch { expected, found } => Self::coded(
                FfiErrorCode::SyncCryptoError,
                vec![
                    FfiErrorParam::new("reason", "database_id_mismatch"),
                    FfiErrorParam::new("expected", expected.to_string()),
                    FfiErrorParam::new("found", found.to_string()),
                ],
                detail,
            ),
            SyncError::ShieldTriggered(alert) => map_sync_shield_alert(alert, detail),
            SyncError::StaleCheckpoint {
                peer_node_id,
                local_watermark,
                checkpoint_watermark,
            } => Self::coded(
                FfiErrorCode::SyncStaleCheckpoint,
                vec![
                    FfiErrorParam::new("peer_node_id", peer_node_id),
                    FfiErrorParam::new("local_watermark", local_watermark.to_string()),
                    FfiErrorParam::new("checkpoint_watermark", checkpoint_watermark.to_string()),
                ],
                detail,
            ),
            SyncError::PathInvalid {
                path,
                detail: reason,
            } => {
                let (code, reason_tag) = match reason.as_str() {
                    "sync backend root directory cannot be a symlink"
                    | "symlinks are forbidden inside sync backend directory"
                    | "destination path became a symlink" => {
                        (FfiErrorCode::ArchiveSecurityError, "symlink_not_allowed")
                    }
                    "sync object is not a regular file" | "refusing to delete non-regular file" => {
                        (FfiErrorCode::ArchiveSecurityError, "expected_regular_file")
                    }
                    _ => (FfiErrorCode::InvalidInput, "sync_path_invalid"),
                };
                let mut params = Vec::with_capacity(2);
                params.push(FfiErrorParam::new("reason", reason_tag));
                if let Some(name) = sanitize_path_param(std::path::Path::new(&path)) {
                    params.push(FfiErrorParam::new("path", name));
                }
                Self::coded(code, params, detail)
            }
            SyncError::ObjectTooLarge { max_bytes } => Self::coded(
                FfiErrorCode::InvalidInput,
                vec![
                    FfiErrorParam::new("reason", "sync_object_too_large"),
                    FfiErrorParam::new("max_bytes", max_bytes.to_string()),
                ],
                detail,
            ),
            SyncError::Backend(_) | SyncError::LanProtocol(_) => {
                Self::coded(FfiErrorCode::IoError, Vec::new(), detail)
            }
        }
    }
}
