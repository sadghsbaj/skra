//! Import/Export profiles, tabular preview & diagnostic reports, export options,
//! and deterministic schema/application dump contracts.

use serde::{Deserialize, Serialize};

use crate::ids::{ColumnId, ImportProfileId, TableId};
use crate::names::{ApiName, DisplayName};
use crate::query::{FilterExpr, Locale, SortClause};
use crate::schema::{ColumnDef, FieldType, RelationDef, ScriptDef, TableDef};
use crate::views::{DashboardDef, ViewDef};

/// Supported tabular and structured data import formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportFormat {
    /// RFC 4180 delimiter-separated text (CSV / TSV / semicolon-separated).
    Csv,
    /// Microsoft Excel `OpenXML` workbook (`.xlsx`).
    Xlsx,
    /// JSON array of record objects.
    Json,
    /// Newline-delimited JSON objects (`.ndjson` / `.jsonl`).
    Ndjson,
}

impl ImportFormat {
    /// Returns the canonical `snake_case` tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Xlsx => "xlsx",
            Self::Json => "json",
            Self::Ndjson => "ndjson",
        }
    }

    /// Parses an [`ImportFormat`] from its `snake_case` tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "csv" => Some(Self::Csv),
            "xlsx" => Some(Self::Xlsx),
            "json" => Some(Self::Json),
            "ndjson" => Some(Self::Ndjson),
            _ => None,
        }
    }
}

/// Supported data and bundle export formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// RFC 4180 CSV export.
    Csv,
    /// Typed Excel `.xlsx` workbook export.
    Xlsx,
    /// JSON array export.
    Json,
    /// Newline-delimited JSON export.
    Ndjson,
    /// Self-contained single-file SQLite snapshot.
    FlatSqlite,
    /// Portable `.skra` ZIP archive containing manifest, SQLite snapshot, and verified blobs.
    SkraArchive,
    /// Deterministic canonical schema/app JSON dump.
    SchemaDump,
}

impl ExportFormat {
    /// Returns the canonical `snake_case` tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Xlsx => "xlsx",
            Self::Json => "json",
            Self::Ndjson => "ndjson",
            Self::FlatSqlite => "flat_sqlite",
            Self::SkraArchive => "skra_archive",
            Self::SchemaDump => "schema_dump",
        }
    }

    /// Parses an [`ExportFormat`] from its `snake_case` tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "csv" => Some(Self::Csv),
            "xlsx" => Some(Self::Xlsx),
            "json" => Some(Self::Json),
            "ndjson" => Some(Self::Ndjson),
            "flat_sqlite" => Some(Self::FlatSqlite),
            "skra_archive" => Some(Self::SkraArchive),
            "schema_dump" => Some(Self::SchemaDump),
            _ => None,
        }
    }
}

/// Row reconciliation strategy when importing into an existing table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportUpsertMode {
    /// Always insert new records.
    #[default]
    InsertOnly,
    /// Only update existing records matching `upsert_key_columns`; skip unmatched rows.
    UpdateOnly,
    /// Update existing matching records and insert unmatched rows.
    Upsert,
}

/// Policy when an imported relation foreign-key lookup value does not match any active target record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FkLookupPolicy {
    /// Keep the imported row, set the FK cell to `NULL`, and preserve the raw input in `_skra_cell_issues`.
    #[default]
    QuarantineMissing,
    /// Skip the entire source row and record a row diagnostic.
    SkipRow,
    /// Create a minimal stub record in the target table and link to it.
    CreateRelatedStub,
}

/// Policy when a cell value cannot be parsed or fails validation during import.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportErrorPolicy {
    /// Set the cell to `NULL`, preserve the raw value in `_skra_cell_issues`, and continue.
    #[default]
    QuarantineCell,
    /// Skip the entire source row and record a row diagnostic.
    SkipRow,
    /// Abort and roll back the entire import transaction on the first error.
    AbortOnError,
}

/// Explicit or auto-detected calendar date format hint for tabular imports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateFormatHint {
    /// ISO-8601 `YYYY-MM-DD`.
    IsoYmd,
    /// European dotted `DD.MM.YYYY`.
    DmyDot,
    /// Day-first slash `DD/MM/YYYY`.
    DmySlash,
    /// US month-first slash `MM/DD/YYYY`.
    MdySlash,
    /// Attempt unambiguous detection and flag ambiguous dates in preview.
    #[default]
    Auto,
}

/// Column mapping rule binding one source header to a target Skra column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportColumnMapping {
    /// Source column header name (or zero-based index string when `has_header == false`).
    pub source_header: String,
    /// Target logical column on the profile's table.
    pub target_column_id: ColumnId,
    /// Optional per-column date format override.
    #[serde(default)]
    pub date_format: Option<DateFormatHint>,
    /// Optional target-table lookup column used to resolve 1:N relation values by human key.
    #[serde(default)]
    pub fk_lookup_column_id: Option<ColumnId>,
}

const fn default_true() -> bool {
    true
}

/// Reusable configuration payload stored in `_skra_import_profiles.config_json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportProfileConfig {
    /// Source file format.
    pub format: ImportFormat,
    /// Explicit delimiter override for CSV (`None` = auto-detect).
    #[serde(default)]
    pub delimiter: Option<char>,
    /// Whether the first row of CSV/XLSX contains column headers.
    #[serde(default = "default_true")]
    pub has_header: bool,
    /// Optional worksheet name for `.xlsx` imports (`None` = first worksheet).
    #[serde(default)]
    pub sheet_name: Option<String>,
    /// Default date format hint for date columns.
    #[serde(default)]
    pub date_format: DateFormatHint,
    /// Row reconciliation mode (`insert_only`, `update_only`, `upsert`).
    #[serde(default)]
    pub upsert_mode: ImportUpsertMode,
    /// Non-formula columns forming the match key for `UpdateOnly` / `Upsert`.
    #[serde(default)]
    pub upsert_key_columns: Vec<ColumnId>,
    /// Behavior when a relation lookup value does not match an existing target row.
    #[serde(default)]
    pub fk_policy: FkLookupPolicy,
    /// Behavior when a cell value fails type parsing or validation.
    #[serde(default)]
    pub error_policy: ImportErrorPolicy,
    /// Column mappings from source headers to target Skra columns.
    #[serde(default)]
    pub mappings: Vec<ImportColumnMapping>,
}

/// Persisted import profile stored in `_skra_import_profiles`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportProfileDef {
    /// Stable UUIDv7 import profile identifier.
    pub id: ImportProfileId,
    /// Owning logical target table identifier.
    pub table_id: TableId,
    /// Optional stable automation / CLI identifier unique per table (Engine v6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_name: Option<ApiName>,
    /// User-facing profile name.
    pub name: DisplayName,
    /// Saved format, delimiter, mapping, upsert, and error-handling settings.
    pub config: ImportProfileConfig,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Last modification timestamp (UTC ms).
    pub updated_at: i64,
}

/// Dry-run column inference summary produced by tabular import preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferredColumnPreview {
    /// 0-based source column index.
    pub source_index: usize,
    /// Detected or synthesized column header name.
    pub header: String,
    /// Suggested semantic Skra [`FieldType`].
    pub inferred_type: FieldType,
    /// `true` when leading-zero numeric strings (e.g., `"01234"`) forced `FieldType::Text`.
    #[serde(default)]
    pub has_leading_zeros: bool,
    /// `true` when date tokens could match both `DD/MM/YYYY` and `MM/DD/YYYY`.
    #[serde(default)]
    pub ambiguous_date_format: bool,
    /// Best-guess date format hint for date-like columns.
    #[serde(default)]
    pub suggested_date_format: Option<DateFormatHint>,
    /// Bounded sample raw cell strings.
    #[serde(default)]
    pub sample_values: Vec<String>,
    /// Count of empty/null values observed in the preview sample.
    #[serde(default)]
    pub null_count: u64,
}

/// Dry-run preview returned before committing a tabular import.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportPreview {
    /// Source format being previewed.
    pub format: ImportFormat,
    /// Detected character encoding label (e.g. `"utf-8"`, `"windows-1252"`).
    pub detected_encoding: String,
    /// Whether a UTF-8 BOM prefix was detected.
    #[serde(default)]
    pub has_bom: bool,
    /// Auto-detected CSV delimiter (if `format == ImportFormat::Csv`).
    #[serde(default)]
    pub detected_delimiter: Option<char>,
    /// Worksheet names present in an `.xlsx` workbook.
    #[serde(default)]
    pub available_sheets: Vec<String>,
    /// Selected worksheet name for `.xlsx` preview.
    #[serde(default)]
    pub selected_sheet: Option<String>,
    /// Total sample rows inspected.
    pub total_sample_rows: u64,
    /// Inferred column metadata.
    #[serde(default)]
    pub columns: Vec<InferredColumnPreview>,
    /// Bounded preview rows (raw string cells).
    #[serde(default)]
    pub sample_rows: Vec<Vec<String>>,
    /// `true` if any column has ambiguous date formatting requiring user confirmation.
    #[serde(default)]
    pub date_ambiguity_warning: bool,
}

/// Row/cell-level diagnostic returned inside [`ImportReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRowDiagnostic {
    /// 1-indexed data row number in the imported source.
    pub row_number: u64,
    /// Optional source header or column label.
    #[serde(default)]
    pub column_name: Option<String>,
    /// Optional target Skra column ID.
    #[serde(default)]
    pub column_id: Option<ColumnId>,
    /// Optional raw cell string preserved for troubleshooting.
    #[serde(default)]
    pub raw_value: Option<String>,
    /// Machine-readable diagnostic code for client localization.
    pub code: String,
    /// Technical diagnostic detail.
    pub detail: String,
}

/// Execution summary returned after committing a tabular import.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportReport {
    /// Total source rows processed.
    pub total_rows: u64,
    /// Number of newly inserted records.
    pub inserted_rows: u64,
    /// Number of existing records updated via upsert matching.
    pub updated_rows: u64,
    /// Number of source rows skipped due to policy or `UpdateOnly` miss.
    pub skipped_rows: u64,
    /// Number of invalid/missing-FK cells quarantined into `_skra_cell_issues`.
    pub quarantined_cells: u64,
    /// Number of stub records created in related tables (`FkLookupPolicy::CreateRelatedStub`).
    pub created_related_stubs: u64,
    /// Bounded row/cell diagnostics encountered during import.
    #[serde(default)]
    pub diagnostics: Vec<ImportRowDiagnostic>,
}

const fn default_csv_delimiter() -> char {
    ','
}

/// Configuration for RFC 4180 CSV export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsvExportOptions {
    /// Field delimiter character (default `','`).
    #[serde(default = "default_csv_delimiter")]
    pub delimiter: char,
    /// Whether to prepend a UTF-8 BOM (`0xEF 0xBB 0xBF`) for legacy Excel compatibility.
    #[serde(default)]
    pub include_bom: bool,
    /// Prefix cells starting with `=`, `+`, `-`, `@`, `\t`, `\r` (unless pure numeric) with `'`.
    #[serde(default = "default_true")]
    pub protect_formulas: bool,
    /// Optional locale formatting (`None` exports canonical ISO/dot-decimal values).
    #[serde(default)]
    pub locale: Option<Locale>,
    /// Whether to emit the header row.
    #[serde(default = "default_true")]
    pub include_header: bool,
}

impl Default for CsvExportOptions {
    fn default() -> Self {
        Self {
            delimiter: ',',
            include_bom: false,
            protect_formulas: true,
            locale: None,
            include_header: true,
        }
    }
}

/// Unified options for exporting a table's records to CSV, XLSX, JSON, or NDJSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabularExportOptions {
    /// Target logical table to export.
    pub table_id: TableId,
    /// Output format (`Csv`, `Xlsx`, `Json`, `Ndjson`).
    pub format: ExportFormat,
    /// Optional column subset and display order (`None` = all active columns).
    #[serde(default)]
    pub columns: Option<Vec<ColumnId>>,
    /// Optional filter AST restricting exported rows.
    #[serde(default)]
    pub filter: Option<FilterExpr>,
    /// Sort order applied to exported rows.
    #[serde(default)]
    pub sorts: Vec<SortClause>,
    /// Whether to include soft-deleted records.
    #[serde(default)]
    pub include_deleted: bool,
    /// CSV-specific export options.
    #[serde(default)]
    pub csv: CsvExportOptions,
    /// Optional worksheet name for `.xlsx` export.
    #[serde(default)]
    pub sheet_name: Option<String>,
}

/// Deterministic, canonical JSON schema & application dump (free of volatile timestamps/ordering).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SchemaDump {
    /// Engine format version of the dumped schema.
    pub format_version: u32,
    /// Tables sorted canonically by `(api_name, id)`.
    #[serde(default)]
    pub tables: Vec<TableDef>,
    /// Columns sorted canonically by `(table_id, sort_order, api_name, id)`.
    #[serde(default)]
    pub columns: Vec<ColumnDef>,
    /// Relations sorted canonically by `(source_table_id, id)`.
    #[serde(default)]
    pub relations: Vec<RelationDef>,
    /// Persisted scripts sorted canonically by `(table_id, api_name, id)`.
    #[serde(default)]
    pub scripts: Vec<ScriptDef>,
    /// Saved views sorted canonically by `(table_id, sort_order, name, id)`.
    #[serde(default)]
    pub views: Vec<ViewDef>,
    /// Saved dashboards sorted canonically by `(sort_order, name, id)`.
    #[serde(default)]
    pub dashboards: Vec<DashboardDef>,
    /// Saved import profiles sorted canonically by `(table_id, name, id)`.
    #[serde(default)]
    pub import_profiles: Vec<ImportProfileDef>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_and_export_format_tags_roundtrip() {
        for fmt in [
            ImportFormat::Csv,
            ImportFormat::Xlsx,
            ImportFormat::Json,
            ImportFormat::Ndjson,
        ] {
            assert_eq!(ImportFormat::from_tag(fmt.as_tag()), Some(fmt));
        }
        assert_eq!(ImportFormat::from_tag("xml"), None);

        for fmt in [
            ExportFormat::Csv,
            ExportFormat::Xlsx,
            ExportFormat::Json,
            ExportFormat::Ndjson,
            ExportFormat::FlatSqlite,
            ExportFormat::SkraArchive,
            ExportFormat::SchemaDump,
        ] {
            assert_eq!(ExportFormat::from_tag(fmt.as_tag()), Some(fmt));
        }
        assert_eq!(ExportFormat::from_tag("parquet"), None);
    }

    #[test]
    fn import_profile_def_serde_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let tid = TableId::new_v7();
        let cid_key = ColumnId::new_v7();
        let cid_fk = ColumnId::new_v7();
        let cid_lookup = ColumnId::new_v7();

        let profile = ImportProfileDef {
            id: ImportProfileId::new_v7(),
            table_id: tid,
            api_name: Some(ApiName::new("monthly_bank_statement")?),
            name: DisplayName::new("Monthly Bank Statement")?,
            config: ImportProfileConfig {
                format: ImportFormat::Csv,
                delimiter: Some(';'),
                has_header: true,
                sheet_name: None,
                date_format: DateFormatHint::DmyDot,
                upsert_mode: ImportUpsertMode::Upsert,
                upsert_key_columns: vec![cid_key],
                fk_policy: FkLookupPolicy::QuarantineMissing,
                error_policy: ImportErrorPolicy::QuarantineCell,
                mappings: vec![
                    ImportColumnMapping {
                        source_header: "Booking Date".to_owned(),
                        target_column_id: cid_key,
                        date_format: Some(DateFormatHint::DmyDot),
                        fk_lookup_column_id: None,
                    },
                    ImportColumnMapping {
                        source_header: "Customer Code".to_owned(),
                        target_column_id: cid_fk,
                        date_format: None,
                        fk_lookup_column_id: Some(cid_lookup),
                    },
                ],
            },
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_000_999,
        };

        let json = serde_json::to_string(&profile)?;
        let decoded: ImportProfileDef = serde_json::from_str(&json)?;
        assert_eq!(profile, decoded);
        Ok(())
    }

    #[test]
    fn preview_report_and_export_options_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let tid = TableId::new_v7();
        let cid = ColumnId::new_v7();

        let preview = ImportPreview {
            format: ImportFormat::Csv,
            detected_encoding: "utf-8".to_owned(),
            has_bom: true,
            detected_delimiter: Some(';'),
            available_sheets: Vec::new(),
            selected_sheet: None,
            total_sample_rows: 2,
            columns: vec![InferredColumnPreview {
                source_index: 0,
                header: "ZIP".to_owned(),
                inferred_type: FieldType::Text,
                has_leading_zeros: true,
                ambiguous_date_format: false,
                suggested_date_format: None,
                sample_values: vec!["01067".to_owned(), "04109".to_owned()],
                null_count: 0,
            }],
            sample_rows: vec![vec!["01067".to_owned()], vec!["04109".to_owned()]],
            date_ambiguity_warning: false,
        };
        assert_eq!(
            serde_json::from_str::<ImportPreview>(&serde_json::to_string(&preview)?)?,
            preview
        );

        let report = ImportReport {
            total_rows: 10,
            inserted_rows: 8,
            updated_rows: 1,
            skipped_rows: 1,
            quarantined_cells: 2,
            created_related_stubs: 0,
            diagnostics: vec![ImportRowDiagnostic {
                row_number: 5,
                column_name: Some("Amount".to_owned()),
                column_id: Some(cid),
                raw_value: Some("N/A".to_owned()),
                code: "type_conversion".to_owned(),
                detail: "could not parse decimal".to_owned(),
            }],
        };
        assert_eq!(
            serde_json::from_str::<ImportReport>(&serde_json::to_string(&report)?)?,
            report
        );

        let opts = TabularExportOptions {
            table_id: tid,
            format: ExportFormat::Csv,
            columns: Some(vec![cid]),
            filter: None,
            sorts: Vec::new(),
            include_deleted: false,
            csv: CsvExportOptions::default(),
            sheet_name: None,
        };
        assert_eq!(
            serde_json::from_str::<TabularExportOptions>(&serde_json::to_string(&opts)?)?,
            opts
        );
        Ok(())
    }
}
