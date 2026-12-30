//! Import/Export & data portability methods exposed on [`SkraSession`].

use std::path::Path;

use skra_model::{
    CountMode, CsvExportOptions, ExportFormat, ImportProfileConfig, IsoDate, Locale, MAX_PAGE_SIZE,
    OpaqueCursor, PageDirection, PaginationSpec, QueryContext, QuerySpec, Record, TableId,
    TabularExportOptions,
};
use skra_query::QueryOptions;
use skra_storage::{Database, exchange};

use crate::dto::{FfiExportFormat, FfiImportFormat};
use crate::error::FfiError;
use crate::session::{SkraSession, current_utc_ms, parse_table_id, to_json_string};

const MAX_PREVIEW_SAMPLE_ROWS: u32 = 500;
const MAX_FILTERED_EXPORT_ROWS: usize = 250_000;
const MS_PER_DAY: i64 = 86_400_000;

fn parse_single_char_delimiter(raw: Option<String>) -> Result<Option<char>, FfiError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    if val.is_empty() {
        return Ok(None);
    }
    match val.as_str() {
        "\\t" | "tab" => return Ok(Some('\t')),
        _ => {}
    }
    let mut chars = val.chars();
    let Some(ch) = chars.next() else {
        return Ok(None);
    };
    if chars.next().is_some() {
        return Err(FfiError::invalid_input(
            "delimiter",
            "expected_single_char",
            format!("delimiter must be a single character, got `{val}`"),
        ));
    }
    Ok(Some(ch))
}

fn default_tabular_export_options(table_id: TableId, format: ExportFormat) -> TabularExportOptions {
    TabularExportOptions {
        table_id,
        format,
        columns: None,
        filter: None,
        sorts: Vec::new(),
        include_deleted: false,
        csv: CsvExportOptions::default(),
        sheet_name: None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabularFormat {
    Csv,
    Xlsx,
    Json,
    Ndjson,
}

impl TabularFormat {
    const fn from_ffi(format: FfiExportFormat) -> Option<Self> {
        match format {
            FfiExportFormat::Csv => Some(Self::Csv),
            FfiExportFormat::Xlsx => Some(Self::Xlsx),
            FfiExportFormat::Json => Some(Self::Json),
            FfiExportFormat::Ndjson => Some(Self::Ndjson),
            FfiExportFormat::FlatSqlite
            | FfiExportFormat::SkraArchive
            | FfiExportFormat::SchemaDump => None,
        }
    }

    const fn into_model(self) -> ExportFormat {
        match self {
            Self::Csv => ExportFormat::Csv,
            Self::Xlsx => ExportFormat::Xlsx,
            Self::Json => ExportFormat::Json,
            Self::Ndjson => ExportFormat::Ndjson,
        }
    }
}

fn parse_tabular_export_options(
    tid: TableId,
    format: TabularFormat,
    raw_opts: Option<&str>,
) -> Result<TabularExportOptions, FfiError> {
    let target_format = format.into_model();
    let Some(raw) = raw_opts else {
        return Ok(default_tabular_export_options(tid, target_format));
    };

    if format == TabularFormat::Csv {
        let val: serde_json::Value =
            serde_json::from_str(raw).map_err(|e| FfiError::invalid_json("options_json", &e))?;
        let is_tabular_envelope = val.as_object().is_some_and(|obj| {
            obj.contains_key("table_id")
                || obj.contains_key("format")
                || obj.contains_key("filter")
                || obj.contains_key("sorts")
                || obj.contains_key("columns")
                || obj.contains_key("include_deleted")
                || obj.contains_key("csv")
                || obj.contains_key("sheet_name")
        });
        if !is_tabular_envelope {
            let csv_opts: CsvExportOptions = serde_json::from_str(raw)
                .map_err(|e| FfiError::invalid_json("options_json", &e))?;
            let mut opts = default_tabular_export_options(tid, ExportFormat::Csv);
            opts.csv = csv_opts;
            return Ok(opts);
        }
    }

    let mut opts: TabularExportOptions =
        serde_json::from_str(raw).map_err(|e| FfiError::invalid_json("options_json", &e))?;
    if opts.table_id != tid {
        return Err(FfiError::invalid_input(
            "options_json",
            "table_id_mismatch",
            format!(
                "options_json.table_id {} does not match table_id {tid}",
                opts.table_id
            ),
        ));
    }
    opts.format = target_format;
    Ok(opts)
}

fn export_query_context(locale: Option<Locale>) -> Result<QueryContext, FfiError> {
    let now_ms = current_utc_ms();
    let days = i32::try_from(now_ms.div_euclid(MS_PER_DAY)).unwrap_or(0);
    let today = IsoDate::from_days_since_epoch(days)?;
    Ok(QueryContext::new(
        now_ms,
        today,
        0,
        locale.unwrap_or(Locale::En),
    ))
}

impl SkraSession {
    fn collect_filtered_export_records(
        &self,
        opts: &TabularExportOptions,
    ) -> Result<Vec<Record>, FfiError> {
        let ctx = export_query_context(opts.csv.locale)?;
        let qopts = QueryOptions::default();
        let mut cursor: Option<OpaqueCursor> = None;
        let mut records: Vec<Record> = Vec::new();

        loop {
            let spec = QuerySpec {
                table_id: opts.table_id,
                columns: opts.columns.clone(),
                filter: opts.filter.clone(),
                sort: opts.sorts.clone(),
                pagination: PaginationSpec {
                    cursor: cursor.clone(),
                    direction: PageDirection::Forward,
                    limit: MAX_PAGE_SIZE,
                },
                count_mode: CountMode::None,
                include_deleted: opts.include_deleted,
                include_cell_issues: false,
            };
            let page = self.query.query_page(&spec, &ctx, &qopts)?;
            if records.len().saturating_add(page.rows.len()) > MAX_FILTERED_EXPORT_ROWS {
                return Err(FfiError::invalid_input(
                    "options_json",
                    "export_row_limit_exceeded",
                    format!("filtered export exceeds maximum of {MAX_FILTERED_EXPORT_ROWS} rows"),
                ));
            }
            for row in page.rows {
                records.push(row.record);
            }
            if !page.has_next {
                break;
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(records)
    }
}

#[uniffi::export]
#[allow(clippy::needless_pass_by_value)]
impl SkraSession {
    /// Runs a read-only dry-run preview of a CSV, XLSX, JSON, or NDJSON file, detecting encoding,
    /// delimiter, leading-zero text columns, and date ambiguity.
    ///
    /// # Errors
    /// Returns [`FfiError`] if the file is unreadable, exceeds safety bounds, or fails parsing.
    pub fn preview_tabular_import_json(
        &self,
        path: String,
        format: FfiImportFormat,
        delimiter: Option<String>,
        sheet_name: Option<String>,
        has_header: bool,
        max_sample_rows: u32,
    ) -> Result<String, FfiError> {
        if path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "path",
                "empty_path",
                "import file path cannot be empty",
            ));
        }
        let delim = parse_single_char_delimiter(delimiter)?;
        let capped_rows =
            usize::try_from(max_sample_rows.clamp(1, MAX_PREVIEW_SAMPLE_ROWS)).unwrap_or(50);
        let preview = Database::preview_tabular_import(
            &path,
            format.into_model(),
            delim,
            sheet_name.as_deref(),
            has_header,
            capped_rows,
        )?;
        to_json_string(&preview)
    }

    /// Runs a transactional tabular import using a serialized [`ImportProfileConfig`] JSON,
    /// supporting Upsert, FK resolution, quarantine, OpLog/HLC, and unified Undo.
    ///
    /// # Errors
    /// Returns [`FfiError`] if `table_id` or `profile_config_json` is invalid or import aborts.
    pub fn run_tabular_import_json(
        &self,
        table_id: String,
        path: String,
        profile_config_json: String,
    ) -> Result<String, FfiError> {
        if path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "path",
                "empty_path",
                "import file path cannot be empty",
            ));
        }
        let tid = parse_table_id(&table_id)?;
        let profile: ImportProfileConfig = serde_json::from_str(&profile_config_json)
            .map_err(|e| FfiError::invalid_json("profile_config_json", &e))?;
        let report = self.db.run_tabular_import(tid, &path, &profile)?;
        to_json_string(&report)
    }

    /// Exports a logical table to `dest_path` in CSV, XLSX, JSON, or NDJSON format, honoring
    /// [`TabularExportOptions`] (including `filter`, `sorts`, `columns`, `include_deleted`,
    /// `csv`, and `sheet_name`), returning the number of exported rows.
    ///
    /// # Errors
    /// Returns [`FfiError`] if `table_id` is missing, `options_json` is invalid or mismatches
    /// `table_id`, `format` is not tabular, or writing fails.
    pub fn export_table_to_path(
        &self,
        table_id: String,
        dest_path: String,
        format: FfiExportFormat,
        options_json: Option<String>,
    ) -> Result<u64, FfiError> {
        if dest_path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "dest_path",
                "empty_path",
                "dest_path cannot be empty",
            ));
        }
        let Some(tab_fmt) = TabularFormat::from_ffi(format) else {
            return Err(FfiError::invalid_input(
                "format",
                "non_tabular_export_format",
                format!(
                    "format `{}` requires a database-level export method, not export_table_to_path",
                    format.into_model().as_tag()
                ),
            ));
        };

        let tid = parse_table_id(&table_id)?;
        let non_empty_opts = options_json
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let opts = parse_tabular_export_options(tid, tab_fmt, non_empty_opts)?;
        let dest = Path::new(&dest_path);

        if opts.filter.is_some() {
            let records = self.collect_filtered_export_records(&opts)?;
            let count = match tab_fmt {
                TabularFormat::Csv => {
                    exchange::export_records_csv(&self.db, &opts, &records, dest)?
                }
                TabularFormat::Xlsx => {
                    exchange::export_records_xlsx(&self.db, &opts, &records, dest)?
                }
                TabularFormat::Json | TabularFormat::Ndjson => {
                    exchange::export_records_json(&self.db, &opts, &records, dest)?
                }
            };
            return Ok(count);
        }

        let count = match tab_fmt {
            TabularFormat::Csv => exchange::export_table_csv_with_options(&self.db, &opts, dest)?,
            TabularFormat::Xlsx => self.db.export_table_xlsx(tid, dest, &opts)?,
            TabularFormat::Json | TabularFormat::Ndjson => {
                exchange::export_table_json_with_options(&self.db, &opts, dest)?
            }
        };
        Ok(count)
    }

    /// Exports a self-contained single-file SQLite snapshot (`journal_mode = DELETE`, zero sidecars).
    ///
    /// # Errors
    /// Returns [`FfiError`] if `dest_path` is unsafe or SQLite backup fails.
    pub fn export_flat_sqlite(&self, dest_path: String) -> Result<(), FfiError> {
        if dest_path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "dest_path",
                "empty_path",
                "dest_path cannot be empty",
            ));
        }
        self.db.export_flat_sqlite(&dest_path)?;
        Ok(())
    }

    /// Exports a portable `.skra` ZIP archive containing `manifest.json`, standalone `data.sqlite`,
    /// and all BLAKE3-verified external blobs, returning [`skra_storage::ArchiveExportSummary`] JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] if `dest_zip_path` is unsafe or archive creation fails.
    pub fn export_skra_archive_json(&self, dest_zip_path: String) -> Result<String, FfiError> {
        if dest_zip_path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "dest_zip_path",
                "empty_path",
                "dest_zip_path cannot be empty",
            ));
        }
        let summary = self.db.export_skra_archive(&dest_zip_path)?;
        to_json_string(&summary)
    }

    /// Produces a strictly deterministic, timestamp-free canonical JSON schema/application dump.
    ///
    /// # Errors
    /// Returns [`FfiError`] if catalog loading or JSON serialization fails.
    pub fn export_schema_dump_json(&self) -> Result<String, FfiError> {
        let dump = self.db.export_schema_dump()?;
        serde_json::to_string_pretty(&dump).map_err(FfiError::from)
    }
}
