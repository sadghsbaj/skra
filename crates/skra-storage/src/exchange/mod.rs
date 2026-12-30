//! Import/Export & data portability engine for Skra.
//!
//! Provides portable `.skra` ZIP archives, standalone flat `.sqlite` snapshots,
//! RFC 4180 CSV, Excel `.xlsx`, JSON/NDJSON tabular import & export, deterministic
//! schema dumps, and saved-profile upsert/FK/quarantine ingestion.

pub mod archive;
pub mod csv_io;
pub mod importer;
pub mod json_io;
pub mod preview;
pub mod schema_dump;
pub mod xlsx_io;
mod zip_guard;

pub(crate) use zip_guard::open_prechecked_zip_archive;

pub use archive::{
    ArchiveExportSummary, MAX_ARCHIVE_BLOB_BYTES, MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_MANIFEST_BYTES,
    MAX_ARCHIVE_SQLITE_BYTES, MAX_ARCHIVE_TOTAL_BYTES, export_flat_sqlite,
    export_flat_sqlite_readonly, export_skra_archive, export_skra_archive_readonly,
    import_skra_archive,
};
pub use csv_io::{
    detect_and_parse_csv_bytes, export_records_csv, export_table_csv, export_table_csv_readonly,
    export_table_csv_to_writer, export_table_csv_with_options,
};
pub use importer::{preview_tabular_import, run_tabular_import};
pub use json_io::{
    export_records_json, export_table_json, export_table_json_readonly,
    export_table_json_with_options, read_json_bytes,
};
pub use schema_dump::{export_schema_dump, export_schema_dump_json, export_schema_dump_readonly};
pub use xlsx_io::{
    export_records_xlsx, export_table_xlsx, export_table_xlsx_readonly, read_xlsx_path,
};

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;
use skra_model::{
    BlobHash, CellValue, ColumnDef, ColumnId, ColumnRef, DateFormatHint, FieldType,
    FormulaResultType, IsoDate, Locale, NullsOrder, SortClause, SortDirection, SystemColumn,
    TableDef, TableId, TabularExportOptions,
};
use uuid::Uuid;

use crate::bundle::resolve_canonical_path_checked;
use crate::catalog;
use crate::convert::decode_sql_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;

/// Maximum input file size accepted for tabular import (`64 MiB`).
pub const MAX_IMPORT_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum number of data rows accepted in a single tabular import.
pub const MAX_IMPORT_ROWS: usize = 250_000;

/// Maximum number of columns accepted in a single tabular import.
pub const MAX_IMPORT_COLS: usize = 512;

/// Maximum total cells (`rows * cols`) accepted in a single tabular import (`2,000,000`).
pub const MAX_IMPORT_TOTAL_CELLS: usize = 2_000_000;

/// Maximum cumulative parsed string bytes accepted in a single tabular import (`128 MiB`).
pub const MAX_IMPORT_TOTAL_BYTES: usize = 128 * 1024 * 1024;

/// Maximum size of a single imported cell payload (`1 MiB`).
pub const MAX_IMPORT_CELL_BYTES: usize = 1024 * 1024;

/// Maximum number of per-row diagnostics retained in an [`skra_model::ImportReport`].
pub const MAX_IMPORT_DIAGNOSTICS: usize = 1_000;

/// UTF-8 Byte Order Mark (`EF BB BF`).
pub(crate) const UTF8_BOM: &[u8; 3] = &[0xEF, 0xBB, 0xBF];

/// Parsed tabular dataset with detected encoding, delimiter, worksheet, and raw string cells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedTabularData {
    /// Detected character encoding label (`"utf-8"`, `"windows-1252"`, `"xlsx"`).
    pub detected_encoding: String,
    /// Whether a UTF-8 BOM prefix was observed.
    pub has_bom: bool,
    /// Detected or configured delimiter for CSV sources.
    pub detected_delimiter: Option<char>,
    /// Worksheet names present in an `.xlsx` workbook.
    pub available_sheets: Vec<String>,
    /// Selected worksheet name for `.xlsx` sources.
    pub selected_sheet: Option<String>,
    /// Column headers (or `"0"`, `"1"`, ... when `has_header == false`).
    pub headers: Vec<String>,
    /// Data rows normalized to `headers.len()` string cells.
    pub rows: Vec<Vec<String>>,
}

/// Windows-1252 mapping for byte range `0x80..=0x9F`.
const CP1252_80_9F: [char; 32] = [
    '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{FFFD}', '\u{017D}', '\u{FFFD}',
    '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{FFFD}', '\u{017E}', '\u{0178}',
];

/// Decodes arbitrary bytes as Windows-1252.
#[must_use]
pub(crate) fn decode_cp1252_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x80 {
            out.push(char::from(b));
        } else if b <= 0x9F {
            out.push(CP1252_80_9F[usize::from(b - 0x80)]);
        } else {
            out.push(char::from(b));
        }
    }
    out
}

/// Decodes raw bytes as UTF-8 (stripping an optional UTF-8 BOM) or falls back to Windows-1252.
///
/// Returns `(decoded_text, encoding_label, has_bom)`.
#[must_use]
pub(crate) fn decode_text_bytes(bytes: &[u8]) -> (String, String, bool) {
    let (body, has_bom) = match bytes.strip_prefix(UTF8_BOM) {
        Some(rest) => (rest, true),
        None => (bytes, false),
    };
    if let Ok(utf8) = std::str::from_utf8(body) {
        return (utf8.to_owned(), "utf-8".to_owned(), has_bom);
    }
    (decode_cp1252_bytes(body), "windows-1252".to_owned(), false)
}

/// Returns `true` if `raw` (trimmed) matches `^0[0-9]+$` (length >= 2), e.g., `"01234"` or `"007"`.
#[must_use]
pub fn has_leading_zero_number(raw: &str) -> bool {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'0' && bytes.iter().all(u8::is_ascii_digit)
}

/// Returns `true` if a column's semantic type is numeric (`Integer`, `Decimal`, `Float`, or
/// numeric `Formula`).
#[must_use]
pub(crate) fn is_numeric_column(col: &ColumnDef) -> bool {
    match col.field_type {
        FieldType::Integer | FieldType::Decimal | FieldType::Float => true,
        FieldType::Formula => col.type_config.formula.as_ref().is_some_and(|f| {
            matches!(
                f.result_type,
                FormulaResultType::Integer | FormulaResultType::Decimal | FormulaResultType::Float
            )
        }),
        _ => false,
    }
}

/// Returns `true` when `raw` is strictly a pure numeric literal (optional leading `-`, ASCII digits,
/// at most one `.` or `,` decimal separator, and no formula operators/letters/whitespace).
#[must_use]
pub(crate) fn is_pure_numeric_literal(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let body = if bytes[0] == b'-' { &bytes[1..] } else { bytes };
    if body.is_empty() {
        return false;
    }
    let mut saw_digit = false;
    let mut saw_sep = false;
    for &b in body {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if (b == b'.' || b == b',') && !saw_sep {
            saw_sep = true;
        } else {
            return false;
        }
    }
    saw_digit
}

/// Neutralizes CSV/spreadsheet formula injection by prefixing `'`.
///
/// Any string starting with `=`, `+`, `-`, `@`, `|`, `\t`, `\r`, `\n`, any ASCII control character
/// (`< 0x20`), or invisible format characters (UTF-8 BOM `\u{FEFF}`, zero-width chars) — including
/// after stripping leading whitespace/control/format characters — is prefixed with `'`, EXCEPT
/// pure numeric literals emitted for numeric columns (so e.g. `-42.50` in a `Decimal` column is
/// not mangled, while `"-42.50"` or `"=SUM(A1)"` in a `Text` column is).
#[must_use]
pub fn neutralize_csv_formula(value: &str, is_numeric_col: bool) -> String {
    if value.is_empty() {
        return String::new();
    }
    if is_numeric_col && is_pure_numeric_literal(value) {
        return value.to_owned();
    }
    let is_dangerous = |c: char| matches!(c, '=' | '+' | '-' | '@' | '|' | '\t' | '\r' | '\n');
    let is_leading_ignorable = |c: char| {
        c.is_whitespace()
            || c.is_control()
            || matches!(c, '\u{FEFF}' | '\u{200B}'..='\u{200F}' | '\u{2060}')
    };

    let first_raw = value.chars().next();
    let raw_dangerous = first_raw
        .is_some_and(|c| is_dangerous(c) || (c as u32) < 0x20 || c.is_control() || c == '\u{FEFF}');
    let first_meaningful = value
        .trim_start_matches(is_leading_ignorable)
        .chars()
        .next();
    if raw_dangerous || first_meaningful.is_some_and(is_dangerous) {
        let mut guarded = String::with_capacity(value.len() + 1);
        guarded.push('\'');
        guarded.push_str(value);
        guarded
    } else {
        value.to_owned()
    }
}

/// Parses a calendar date string using the requested [`DateFormatHint`].
#[must_use]
pub fn parse_date_with_hint(raw: &str, hint: DateFormatHint) -> Option<IsoDate> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    match hint {
        DateFormatHint::IsoYmd => s.parse::<IsoDate>().ok(),
        DateFormatHint::DmyDot => parse_delimited_date(s, '.', true),
        DateFormatHint::DmySlash => parse_delimited_date(s, '/', true),
        DateFormatHint::MdySlash => parse_delimited_date(s, '/', false),
        DateFormatHint::Auto => {
            if let Ok(d) = s.parse::<IsoDate>() {
                return Some(d);
            }
            if let Some(d) = parse_delimited_date(s, '.', true) {
                return Some(d);
            }
            if let Some((a, b, year)) = split_date_parts(s, '/') {
                if a > 12 {
                    return IsoDate::new(year, b, a).ok();
                }
                if b > 12 {
                    return IsoDate::new(year, a, b).ok();
                }
                // Fail closed on ambiguous slash dates (a <= 12 && b <= 12) instead of
                // silently defaulting to DMY while flipping b > 12 to MDY.
                return None;
            }
            None
        }
    }
}

pub(crate) fn split_date_parts(s: &str, sep: char) -> Option<(u8, u8, i32)> {
    let mut parts = s.split(sep);
    let p1 = parts.next()?;
    let p2 = parts.next()?;
    let p3 = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if !(1..=2).contains(&p1.len()) || !(1..=2).contains(&p2.len()) || p3.len() != 4 {
        return None;
    }
    if !p1.bytes().all(|b| b.is_ascii_digit())
        || !p2.bytes().all(|b| b.is_ascii_digit())
        || !p3.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let a: u8 = p1.parse().ok()?;
    let b: u8 = p2.parse().ok()?;
    let year: i32 = p3.parse().ok()?;
    Some((a, b, year))
}

fn parse_delimited_date(s: &str, sep: char, day_first: bool) -> Option<IsoDate> {
    let (a, b, year) = split_date_parts(s, sep)?;
    let (day, month) = if day_first { (a, b) } else { (b, a) };
    IsoDate::new(year, month, day).ok()
}

/// Formats a [`CellValue`] into a textual export representation (canonical or locale-aware).
#[must_use]
pub(crate) fn format_cell_for_export(
    val: &CellValue,
    _col: &ColumnDef,
    locale: Option<Locale>,
) -> String {
    match val {
        CellValue::Null => String::new(),
        CellValue::Text(s) | CellValue::SingleSelect(s) => s.clone(),
        CellValue::Integer(n) | CellValue::DateTime(n) | CellValue::Duration(n) => n.to_string(),
        CellValue::Decimal(d) => {
            let s = d.to_string();
            if locale == Some(Locale::De) {
                s.replace('.', ",")
            } else {
                s
            }
        }
        CellValue::Float(f) => {
            let s = f.to_string();
            if locale == Some(Locale::De) {
                s.replace('.', ",")
            } else {
                s
            }
        }
        CellValue::Boolean(b) => b.to_string(),
        CellValue::Date(d) => {
            if locale == Some(Locale::De) {
                format!("{:02}.{:02}.{:04}", d.day(), d.month(), d.year())
            } else {
                d.to_string()
            }
        }
        CellValue::MultiSelect(items) => items.join(";"),
        CellValue::Relation(rid) => rid.to_string(),
        CellValue::Attachments(hashes) => hashes
            .iter()
            .map(BlobHash::to_hex)
            .collect::<Vec<_>>()
            .join(";"),
        CellValue::Json(v) => v.to_string(),
    }
}

/// Fail-closed check rejecting `TabularExportOptions.filter` in direct storage exports
/// (filtered exports must be evaluated via `skra-query::QueryEngine` and passed to
/// `export_records_*`).
pub(crate) fn ensure_no_unhandled_export_filter(
    opts: &TabularExportOptions,
) -> Result<(), StorageError> {
    if opts.filter.is_some() {
        return Err(StorageError::InvalidState {
            code: "export_filter_requires_query_engine",
        });
    }
    Ok(())
}

/// Resolved SQL streaming export plan projecting only `export_cols` with SQL `ORDER BY`.
pub(crate) struct StreamingExportPlan {
    pub(crate) table: TableDef,
    pub(crate) export_cols: Vec<ColumnDef>,
    sql: String,
}

/// Resolves selected export columns for `table_id` without loading any rows.
pub(crate) fn resolve_export_columns(
    conn: &Connection,
    table_id: TableId,
    selected_cols: Option<&[ColumnId]>,
) -> Result<(TableDef, Vec<ColumnDef>, Vec<ColumnDef>), StorageError> {
    let table = catalog::load_table(conn, table_id)?;
    let all_cols: Vec<ColumnDef> = catalog::load_table_columns(conn, table_id)?
        .into_iter()
        .filter(|c| c.archived_at.is_none() && c.field_type.has_physical_column())
        .collect();

    let export_cols = if let Some(requested) = selected_cols {
        let mut chosen = Vec::with_capacity(requested.len());
        for cid in requested {
            let col =
                all_cols
                    .iter()
                    .find(|c| c.id == *cid)
                    .ok_or(StorageError::ColumnNotFound {
                        table_id,
                        column_id: *cid,
                    })?;
            chosen.push(col.clone());
        }
        chosen
    } else {
        all_cols.clone()
    };

    Ok((table, all_cols, export_cols))
}

/// Prepares a streaming SQL export query projecting ONLY `export_cols` with SQL `ORDER BY`.
pub(crate) fn prepare_streaming_export_plan(
    conn: &Connection,
    table_id: TableId,
    selected_cols: Option<&[ColumnId]>,
    sorts: &[SortClause],
    include_deleted: bool,
) -> Result<StreamingExportPlan, StorageError> {
    let (table, all_cols, export_cols) = resolve_export_columns(conn, table_id, selected_cols)?;

    let mut select_parts = Vec::with_capacity(export_cols.len().max(1));
    if export_cols.is_empty() {
        select_parts.push("_id".to_owned());
    } else {
        for c in &export_cols {
            select_parts.push(quote_ident(&c.physical_name));
        }
    }

    let tbl_q = quote_ident(&table.physical_name);
    let where_clause = if include_deleted {
        ""
    } else {
        "WHERE _deleted_at IS NULL "
    };

    let mut order_parts: Vec<String> = Vec::with_capacity(sorts.len() + 1);
    for clause in sorts {
        let dir = match clause.direction {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        };
        let nulls = match clause.nulls {
            NullsOrder::First => "NULLS FIRST",
            NullsOrder::Last => "NULLS LAST",
        };
        let expr =
            match clause.column {
                ColumnRef::System(SystemColumn::Id) => "_id".to_owned(),
                ColumnRef::System(SystemColumn::CreatedAt) => "_created_at".to_owned(),
                ColumnRef::System(SystemColumn::UpdatedAt) => "_updated_at".to_owned(),
                ColumnRef::User(cid) => {
                    let col = all_cols.iter().find(|c| c.id == cid).ok_or(
                        StorageError::ColumnNotFound {
                            table_id,
                            column_id: cid,
                        },
                    )?;
                    let col_q = quote_ident(&col.physical_name);
                    if clause.case_insensitive
                        && matches!(col.field_type, FieldType::Text | FieldType::SingleSelect)
                    {
                        format!("LOWER({col_q})")
                    } else {
                        col_q
                    }
                }
            };
        order_parts.push(format!("{expr} {dir} {nulls}"));
    }
    order_parts.push("_id ASC".to_owned());

    let sql = format!(
        "SELECT {} FROM {tbl_q} {where_clause}ORDER BY {}",
        select_parts.join(", "),
        order_parts.join(", ")
    );

    Ok(StreamingExportPlan {
        table,
        export_cols,
        sql,
    })
}

/// Streams decoded cell values row-by-row from SQLite without materializing `Vec<Record>` in RAM.
pub(crate) fn stream_export_plan<F>(
    conn: &Connection,
    plan: &StreamingExportPlan,
    mut on_row: F,
) -> Result<u64, StorageError>
where
    F: FnMut(&[CellValue]) -> Result<(), StorageError>,
{
    let mut stmt = conn.prepare(&plan.sql)?;
    let mut rows = stmt.query([])?;
    let mut decoded_row: Vec<CellValue> = Vec::with_capacity(plan.export_cols.len());
    let mut exported = 0u64;

    while let Some(row) = rows.next()? {
        decoded_row.clear();
        for (idx, col) in plan.export_cols.iter().enumerate() {
            let sql_val: SqlValue = row.get(idx)?;
            decoded_row.push(decode_sql_value(sql_val, col.field_type, &col.type_config)?);
        }
        on_row(&decoded_row)?;
        exported = exported.saturating_add(1);
    }

    Ok(exported)
}

// --- Secure, bounded, symlink-safe filesystem I/O helpers ---

#[cfg(unix)]
pub(crate) const fn o_nofollow_nonblock() -> i32 {
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "riscv32",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    ))]
    {
        0o400_000 | 0o4_000
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "arm",
            target_arch = "aarch64",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k"
        )
    ))]
    {
        0o100_000 | 0o4_000
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "mips", target_arch = "mips64")
    ))]
    {
        0x20000 | 0x0080
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(target_arch = "sparc", target_arch = "sparc64")
    ))]
    {
        0x20000 | 0x4000
    }
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        0x0100 | 0x0004
    }
    #[cfg(not(any(
        all(
            any(target_os = "linux", target_os = "android"),
            any(
                target_arch = "x86",
                target_arch = "x86_64",
                target_arch = "riscv32",
                target_arch = "riscv64",
                target_arch = "s390x",
                target_arch = "loongarch64",
                target_arch = "arm",
                target_arch = "aarch64",
                target_arch = "powerpc",
                target_arch = "powerpc64",
                target_arch = "m68k",
                target_arch = "mips",
                target_arch = "mips64",
                target_arch = "sparc",
                target_arch = "sparc64"
            )
        ),
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    {
        compile_error!("unsupported unix target for O_NOFOLLOW | O_NONBLOCK");
    }
}

/// Opens a regular file strictly without following symlinks and without blocking on FIFOs.
pub(crate) fn open_regular_file_nofollow(path: &Path) -> Result<File, StorageError> {
    let clean = strip_trailing_separators(path);
    let meta = fs::symlink_metadata(&clean).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            StorageError::NotFound(clean.clone())
        } else {
            StorageError::io(&clean, e)
        }
    })?;
    if meta.file_type().is_symlink() {
        return Err(StorageError::InvalidState {
            code: "symlink_not_allowed",
        });
    }
    if !meta.file_type().is_file() {
        return Err(StorageError::InvalidState {
            code: "expected_regular_file",
        });
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(o_nofollow_nonblock());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "opens regular input file with O_NOFOLLOW | O_NONBLOCK (or FILE_FLAG_OPEN_REPARSE_POINT) + fstat check"
    )]
    let file = opts.open(&clean).map_err(|e| {
        if is_nofollow_symlink_err(&e) {
            StorageError::InvalidState {
                code: "symlink_not_allowed",
            }
        } else if e.kind() == std::io::ErrorKind::NotFound {
            StorageError::NotFound(clean.clone())
        } else {
            StorageError::io(&clean, e)
        }
    })?;
    let fmeta = file.metadata().map_err(|e| StorageError::io(&clean, e))?;
    if !fmeta.file_type().is_file() {
        return Err(StorageError::InvalidState {
            code: "expected_regular_file",
        });
    }
    Ok(file)
}

fn is_nofollow_symlink_err(err: &std::io::Error) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        err.raw_os_error() == Some(40) // ELOOP
    }
    #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
    {
        matches!(err.raw_os_error(), Some(62 | 31)) // ELOOP | EMLINK
    }
    #[cfg(any(target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly"))]
    {
        matches!(err.raw_os_error(), Some(62 | 31 | 79)) // ELOOP | EMLINK | EFTYPE
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    {
        let _ = err;
        false
    }
}

/// Strips redundant trailing path separators (except root `/` or drive root) so
/// `symlink_metadata`, `rename`, and `remove_dir` never follow a trailing-slash symlink.
pub(crate) fn strip_trailing_separators(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        normalized.push(comp.as_os_str());
    }
    if normalized.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        normalized
    }
}

fn check_dir_component_not_symlink(path: &Path) -> Result<(), StorageError> {
    if path.as_os_str().is_empty() || path == Path::new("/") {
        return Ok(());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(StorageError::InvalidState {
                    code: "symlink_not_allowed",
                });
            }
            if !meta.file_type().is_dir() {
                return Err(StorageError::InvalidState {
                    code: "expected_directory",
                });
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(StorageError::io(path, e)),
    }
}

/// Walks path components incrementally, verifying BOTH every existing raw prefix AND every
/// component of the lexically-collapsed path so `<nonexistent>/../<symlink_dir>` can never
/// bypass symlink detection before `create_dir_all`. Returns the lexically-collapsed directory.
pub(crate) fn ensure_no_symlink_ancestors_collapsed(dir: &Path) -> Result<PathBuf, StorageError> {
    let clean = strip_trailing_separators(dir);
    let mut stack: Vec<Component<'_>> = Vec::new();
    let mut collapsed = PathBuf::new();
    let mut raw_cur = PathBuf::new();

    for comp in clean.components() {
        raw_cur.push(comp.as_os_str());
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                stack.push(comp);
                collapsed.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::Normal(_) => {
                check_dir_component_not_symlink(&raw_cur)?;
                stack.push(comp);
                collapsed.push(comp.as_os_str());
                check_dir_component_not_symlink(&collapsed)?;
            }
            Component::ParentDir => {
                if matches!(stack.last(), Some(Component::Normal(_))) {
                    stack.pop();
                    collapsed.pop();
                } else if !matches!(
                    stack.last(),
                    Some(Component::RootDir | Component::Prefix(_))
                ) {
                    stack.push(comp);
                    collapsed.push(comp.as_os_str());
                }
                check_dir_component_not_symlink(&collapsed)?;
            }
        }
    }
    if collapsed.as_os_str().is_empty() {
        Ok(PathBuf::from("."))
    } else {
        Ok(collapsed)
    }
}

/// Verifies that neither `clean_dest` nor its lexically-collapsed target is a symlink or
/// non-regular file (preventing `<nonexistent>/../<symlink_file>` bypasses), and returns the
/// lexically-collapsed destination path.
pub(crate) fn ensure_dest_not_symlink_or_non_file(
    clean_dest: &Path,
    collapsed_parent: &Path,
) -> Result<PathBuf, StorageError> {
    let check_leaf = |p: &Path| -> Result<(), StorageError> {
        match fs::symlink_metadata(p) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(StorageError::InvalidState {
                        code: "symlink_not_allowed",
                    });
                }
                if !meta.file_type().is_file() {
                    return Err(StorageError::InvalidState {
                        code: "expected_regular_file",
                    });
                }
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StorageError::io(p, e)),
        }
    };

    check_leaf(clean_dest)?;
    let Some(fname) = clean_dest.file_name() else {
        return Err(StorageError::InvalidState {
            code: "expected_regular_file",
        });
    };
    let collapsed_dest = if collapsed_parent.as_os_str().is_empty() {
        PathBuf::from(fname)
    } else {
        collapsed_parent.join(fname)
    };
    if collapsed_dest != clean_dest {
        check_leaf(&collapsed_dest)?;
    }
    Ok(collapsed_dest)
}

/// Refuses writing an export over a live Skra bundle's protected files (`data.sqlite`, sidecars,
/// `manifest.json`, or `blobs/`), resolving symlinks incrementally before `..` and comparing fixed
/// ASCII bundle paths case-insensitively.
pub(crate) fn ensure_not_live_bundle_file(
    dest: &Path,
    bundle_root: &Path,
) -> Result<(), StorageError> {
    let canon_root = resolve_canonical_path_checked(bundle_root)?;
    let canon_dest = resolve_canonical_path_checked(&strip_trailing_separators(dest))?;

    if canon_dest == canon_root {
        return Err(StorageError::InvalidState {
            code: "export_target_is_live_database",
        });
    }

    if let Ok(rel) = canon_dest.strip_prefix(&canon_root) {
        let mut comps = rel.components();
        if let Some(Component::Normal(first)) = comps.next() {
            let lower = first.to_string_lossy().to_ascii_lowercase();
            let is_leaf = comps.next().is_none();
            if lower == "blobs"
                || (is_leaf
                    && matches!(
                        lower.as_str(),
                        "data.sqlite"
                            | "data.sqlite-wal"
                            | "data.sqlite-shm"
                            | "data.sqlite-journal"
                            | "manifest.json"
                    ))
            {
                return Err(StorageError::InvalidState {
                    code: "export_target_is_live_database",
                });
            }
        }
    }
    Ok(())
}

/// Validates that `dest` is not a symlink or non-regular file and that no existing ancestor of
/// its parent directory is a symlink, returning the lexically-collapsed `(parent, dest)` pair.
pub(crate) fn verify_output_path_safe(
    dest: &Path,
    protected_bundle_root: Option<&Path>,
) -> Result<(PathBuf, PathBuf), StorageError> {
    let clean_dest = strip_trailing_separators(dest);
    if let Some(root) = protected_bundle_root {
        ensure_not_live_bundle_file(&clean_dest, root)?;
    }

    let parent = clean_dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let collapsed_parent = ensure_no_symlink_ancestors_collapsed(parent)?;
    let collapsed_dest = ensure_dest_not_symlink_or_non_file(&clean_dest, &collapsed_parent)?;
    Ok((collapsed_parent, collapsed_dest))
}

/// Creates a brand-new staged temp file exclusively (`create_new(true)` + `O_NOFOLLOW` on Unix)
/// for crash-atomic `write -> sync_all -> rename` flows.
pub(crate) fn create_new_staged_file(path: &Path) -> Result<File, StorageError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(o_nofollow_nonblock());
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "centralized exclusive temp-file creation helper with create_new(true) + O_NOFOLLOW"
    )]
    opts.open(path).map_err(|e| StorageError::io(path, e))
}

/// Writes `bytes` crash-atomically to `dest` via a sibling temp file + `sync_all` + `rename`,
/// refusing symlinks, non-regular files, and live bundle targets.
pub(crate) fn write_atomic_file_checked(
    dest: &Path,
    protected_bundle_root: Option<&Path>,
    bytes: &[u8],
) -> Result<(), StorageError> {
    let clean_dest = strip_trailing_separators(dest);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, protected_bundle_root)?;
    fs::create_dir_all(&parent).map_err(|e| StorageError::io(&parent, e))?;

    let staged = parent.join(format!(".skra-export-{}.tmp", Uuid::now_v7()));
    let write_res = (|| -> Result<(), StorageError> {
        let mut file = create_new_staged_file(&staged)?;
        file.write_all(bytes)
            .map_err(|e| StorageError::io(&staged, e))?;
        file.sync_all().map_err(|e| StorageError::io(&staged, e))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    if let Err(err) = verify_output_path_safe(&target_dest, protected_bundle_root) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    if let Err(err) = fs::rename(&staged, &target_dest) {
        let _ = fs::remove_file(&staged);
        return Err(StorageError::io(&target_dest, err));
    }
    sync_dir(&parent);
    Ok(())
}

/// Best-effort directory fsync for crash-safe atomic renames.
#[expect(
    clippy::disallowed_methods,
    reason = "best-effort directory fsync after crash-atomic rename"
)]
pub(crate) fn sync_dir(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}
