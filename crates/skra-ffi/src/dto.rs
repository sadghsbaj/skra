//! Coarse-grained UniFFI DTO records and enums shared across the native FFI boundary.

use skra_model::{ExportFormat, ImportFormat, Locale, ViewportClass};
use skra_render::{ChartThemePalette, InlineCalcResult};
use skra_storage::ConflictResolution;
use skra_sync::BlobSyncMode;

/// Formatting and parsing locale crossing the FFI boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiLocale {
    /// English (`1,234.56`, `Dec 30, 2026`).
    En,
    /// German (`1.234,56`, `30.12.2026`).
    De,
}

impl FfiLocale {
    /// Converts this FFI locale into the core domain [`Locale`].
    #[must_use]
    pub const fn into_model(self) -> Locale {
        match self {
            Self::En => Locale::En,
            Self::De => Locale::De,
        }
    }

    /// Returns the canonical BCP-47 short tag (`"en"` or `"de"`).
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::De => "de",
        }
    }
}

/// Timezone- and locale-aware evaluation context crossing the UniFFI boundary.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiQueryContext {
    /// Active formatting and parsing locale (`En` or `De`).
    pub locale: FfiLocale,
    /// Current local calendar date in `YYYY-MM-DD` format.
    pub today_iso: String,
    /// User timezone offset from UTC in minutes (`-840..=840`, e.g., `60` for CET).
    pub utc_offset_minutes: i32,
    /// Optional explicit UTC epoch timestamp in milliseconds (`None` uses the current system clock).
    pub now_utc_ms: Option<i64>,
}

/// Responsive Material 3 window size class used for 12-column dashboard reflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiViewportClass {
    /// Desktop / landscape tablet (12 canonical grid columns).
    Expanded,
    /// Foldables / portrait tablet (6 grid columns).
    Medium,
    /// Smartphone landscape / split-pane (2 grid columns).
    Compact,
    /// Narrow smartphone single-column stack (1 grid column).
    CompactSingle,
}

impl FfiViewportClass {
    /// Converts this FFI viewport class into [`ViewportClass`].
    #[must_use]
    pub const fn into_model(self) -> ViewportClass {
        match self {
            Self::Expanded => ViewportClass::Expanded,
            Self::Medium => ViewportClass::Medium,
            Self::Compact => ViewportClass::Compact,
            Self::CompactSingle => ViewportClass::CompactSingle,
        }
    }
}

/// Material 3 Expressive theme selection for deterministic SVG chart rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiChartTheme {
    /// Light surface theme matching `SkraColors.Light`.
    Light,
    /// Dark surface theme matching `SkraColors.Dark`.
    Dark,
}

impl FfiChartTheme {
    /// Resolves this theme enum into a concrete [`ChartThemePalette`].
    #[must_use]
    pub fn into_palette(self) -> ChartThemePalette {
        match self {
            Self::Light => ChartThemePalette::light(),
            Self::Dark => ChartThemePalette::dark(),
        }
    }
}

/// Attachment blob download policy during multi-device sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiSyncBlobMode {
    /// Download all remote attachment blobs eagerly during sync.
    Eager,
    /// Record remote blob metadata only; fetch bytes on demand to save mobile storage.
    Lazy,
}

impl FfiSyncBlobMode {
    /// Converts this FFI mode into [`BlobSyncMode`].
    #[must_use]
    pub const fn into_sync(self) -> BlobSyncMode {
        match self {
            Self::Eager => BlobSyncMode::Eager,
            Self::Lazy => BlobSyncMode::Lazy,
        }
    }
}

/// Supported table and bundle export formats exposed over FFI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiExportFormat {
    /// RFC 4180 CSV with optional BOM and formula-injection guard.
    Csv,
    /// Typed Microsoft Excel `.xlsx` workbook.
    Xlsx,
    /// Pretty JSON array of records.
    Json,
    /// Newline-delimited JSON objects.
    Ndjson,
    /// Self-contained single-file SQLite snapshot.
    FlatSqlite,
    /// Portable `.skra` ZIP archive containing manifest, SQLite snapshot, and verified blobs.
    SkraArchive,
    /// Deterministic canonical JSON schema/application dump.
    SchemaDump,
}

impl FfiExportFormat {
    /// Converts this FFI export format into [`ExportFormat`].
    #[must_use]
    pub const fn into_model(self) -> ExportFormat {
        match self {
            Self::Csv => ExportFormat::Csv,
            Self::Xlsx => ExportFormat::Xlsx,
            Self::Json => ExportFormat::Json,
            Self::Ndjson => ExportFormat::Ndjson,
            Self::FlatSqlite => ExportFormat::FlatSqlite,
            Self::SkraArchive => ExportFormat::SkraArchive,
            Self::SchemaDump => ExportFormat::SchemaDump,
        }
    }
}

/// Supported tabular data import formats exposed over FFI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiImportFormat {
    /// RFC 4180 delimiter-separated text (CSV / TSV / semicolon).
    Csv,
    /// Microsoft Excel `.xlsx` workbook.
    Xlsx,
    /// JSON array of record objects.
    Json,
    /// Newline-delimited JSON objects.
    Ndjson,
}

impl FfiImportFormat {
    /// Converts this FFI import format into [`ImportFormat`].
    #[must_use]
    pub const fn into_model(self) -> ImportFormat {
        match self {
            Self::Csv => ImportFormat::Csv,
            Self::Xlsx => ImportFormat::Xlsx,
            Self::Json => ImportFormat::Json,
            Self::Ndjson => ImportFormat::Ndjson,
        }
    }
}

/// Resolution choice for an open entry in `_skra_conflicts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiConflictResolution {
    /// Keep the winning HLC value and mark the conflict resolved.
    KeepWinner,
    /// Restore the preserved superseded value as a new local mutation.
    RestoreLoser,
}

impl FfiConflictResolution {
    /// Converts this FFI resolution enum into [`ConflictResolution`].
    #[must_use]
    pub const fn into_storage(self) -> ConflictResolution {
        match self {
            Self::KeepWinner => ConflictResolution::KeepWinner,
            Self::RestoreLoser => ConflictResolution::RestoreLoser,
        }
    }
}

/// Result envelope returned by batched command execution.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiCommandBatchResult {
    /// JSON-serialized `Vec<CommandOutcome>` in execution order.
    pub outcomes_json: String,
    /// Logical schema version observed after executing the command batch.
    pub schema_version: u32,
}

/// High-level summary returned after completing a local-folder sync pass.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiSyncSummary {
    /// Number of local OpLog entries uploaded to the sync store.
    pub pushed_ops: u64,
    /// Number of remote OpLog entries applied locally.
    pub pulled_ops: u64,
    /// Number of conflicts preserved in `_skra_conflicts`.
    pub conflicts_recorded: u64,
    /// Whether an automatic pre-merge SQLite Online Backup snapshot (Shield #1) was created.
    pub snapshot_created: bool,
    /// JSON-serialized [`skra_model::SyncStatusSummary`] after sync completion.
    pub status_json: String,
}

/// Device-pairing payload envelope for QR code / copy-paste onboarding.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiPairingInfo {
    /// Target database identifier (UUID string).
    pub db_id: String,
    /// Unpadded URL-safe Base64 encoding of the 256-bit master sync key.
    pub sync_key_hex_or_b64: String,
    /// Checksummed `skra-pair-v1:...` pairing payload string.
    pub encoded_payload: String,
}

/// Classification status returned by [`crate::evaluate_inline_calc`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiInlineCalcStatus {
    /// Input was empty or whitespace-only.
    Empty,
    /// Input was a plain numeric literal (no arithmetic preview pill needed).
    PlainNumber,
    /// Input was an arithmetic expression evaluated to a rounded decimal value.
    Evaluated,
    /// Input failed validation or arithmetic evaluation (see `error_code`).
    Error,
}

/// Result envelope returned by [`crate::evaluate_inline_calc`].
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiInlineCalcResult {
    /// High-level evaluation outcome.
    pub status: FfiInlineCalcStatus,
    /// Canonical base-10 decimal string (e.g. `"142.80"`) when `status` is
    /// [`FfiInlineCalcStatus::PlainNumber`] or [`FfiInlineCalcStatus::Evaluated`].
    pub canonical_value: Option<String>,
    /// Locale-formatted preview string (e.g. `"142,80"` in `De`) when `status` is
    /// [`FfiInlineCalcStatus::Evaluated`].
    pub formatted_preview: Option<String>,
    /// Stable `snake_case` error code (e.g. `"division_by_zero"`) when `status` is
    /// [`FfiInlineCalcStatus::Error`].
    pub error_code: Option<String>,
}

impl FfiInlineCalcResult {
    /// Converts a core [`InlineCalcResult`] into a UniFFI-safe [`FfiInlineCalcResult`].
    #[must_use]
    pub fn from_render(result: InlineCalcResult) -> Self {
        match result {
            InlineCalcResult::Empty => Self {
                status: FfiInlineCalcStatus::Empty,
                canonical_value: None,
                formatted_preview: None,
                error_code: None,
            },
            InlineCalcResult::PlainNumber(value) => Self {
                status: FfiInlineCalcStatus::PlainNumber,
                canonical_value: Some(value.to_string()),
                formatted_preview: None,
                error_code: None,
            },
            InlineCalcResult::Evaluated { value, formatted } => Self {
                status: FfiInlineCalcStatus::Evaluated,
                canonical_value: Some(value.to_string()),
                formatted_preview: Some(formatted),
                error_code: None,
            },
            InlineCalcResult::Error(err) => Self {
                status: FfiInlineCalcStatus::Error,
                canonical_value: None,
                formatted_preview: None,
                error_code: Some(err.as_code().to_owned()),
            },
        }
    }
}
