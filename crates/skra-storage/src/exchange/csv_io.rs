//! Streaming RFC 4180 CSV export (with BOM, configurable delimiter, SQL projection streaming,
//! and formula-injection neutralization) and bounded CSV import parsing (with UTF-8/Windows-1252,
//! delimiter detection, and cell/memory caps).

use std::fs::{self, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use rusqlite::Connection;
use skra_model::{CellValue, ColumnDef, CsvExportOptions, Record, TableId, TabularExportOptions};
use uuid::Uuid;

use crate::Database;
use crate::bundle::{BundlePaths, validate_header_readonly};
use crate::error::StorageError;
use crate::exchange::{
    DetectedTabularData, MAX_IMPORT_CELL_BYTES, MAX_IMPORT_COLS, MAX_IMPORT_FILE_BYTES,
    MAX_IMPORT_ROWS, MAX_IMPORT_TOTAL_BYTES, MAX_IMPORT_TOTAL_CELLS, UTF8_BOM, decode_cp1252_bytes,
    decode_text_bytes, ensure_no_unhandled_export_filter, format_cell_for_export,
    is_numeric_column, neutralize_csv_formula, open_regular_file_nofollow,
    prepare_streaming_export_plan, resolve_export_columns, stream_export_plan,
    strip_trailing_separators, sync_dir, verify_output_path_safe,
};

const CANDIDATE_DELIMITERS: [char; 4] = [',', ';', '\t', '|'];
const DELIMITER_SAMPLE_ROWS: usize = 50;
const CSV_PROBE_BYTES: usize = 64 * 1024;

/// Exports all active records of `table_id` as RFC 4180 CSV to `dest_path` atomically.
///
/// Returns the number of exported data rows.
///
/// # Errors
/// Returns [`StorageError`] if the delimiter is invalid, `dest_path` is unsafe, the table
/// does not exist, or writing fails.
pub fn export_table_csv(
    db: &Database,
    table_id: TableId,
    dest_path: &Path,
    opts: &CsvExportOptions,
) -> Result<u64, StorageError> {
    let tab_opts = TabularExportOptions {
        table_id,
        format: skra_model::ExportFormat::Csv,
        columns: None,
        filter: None,
        sorts: Vec::new(),
        include_deleted: false,
        csv: opts.clone(),
        sheet_name: None,
    };
    export_table_csv_with_options(db, &tab_opts, dest_path)
}

/// Exports records of a table to `dest_path` honoring column subsets, sort clauses,
/// soft-deleted visibility, and [`CsvExportOptions`].
///
/// Fails closed if `opts.filter.is_some()` (filtered exports must be evaluated via
/// `skra-query::QueryEngine` and passed to [`export_records_csv`]).
///
/// # Errors
/// Returns [`StorageError`] if `opts.filter.is_some()`, options or paths are invalid, or I/O fails.
pub fn export_table_csv_with_options(
    db: &Database,
    opts: &TabularExportOptions,
    dest_path: &Path,
) -> Result<u64, StorageError> {
    ensure_no_unhandled_export_filter(opts)?;
    db.with_reader(|conn| export_table_csv_on_conn(conn, Some(db.root_dir()), opts, dest_path))
}

/// Exports records of a table to CSV strictly read-only from `bundle_dir` without mutating the
/// source bundle.
///
/// # Errors
/// Returns [`StorageError`] if the bundle is invalid, `opts.filter.is_some()`, or writing fails.
pub fn export_table_csv_readonly(
    bundle_dir: &Path,
    opts: &TabularExportOptions,
    dest_path: &Path,
) -> Result<u64, StorageError> {
    ensure_no_unhandled_export_filter(opts)?;
    let paths = BundlePaths::new(bundle_dir);
    let (conn, _ver) = validate_header_readonly(&paths.sqlite)?;
    export_table_csv_on_conn(&conn, Some(&paths.root), opts, dest_path)
}

/// Exports pre-filtered/sorted [`Record`] slices (e.g. from `skra-query::QueryEngine`) to CSV
/// atomically without re-querying SQLite.
///
/// # Errors
/// Returns [`StorageError`] if options or paths are invalid or I/O fails.
pub fn export_records_csv(
    db: &Database,
    opts: &TabularExportOptions,
    records: &[Record],
    dest_path: &Path,
) -> Result<u64, StorageError> {
    let delim_u8 = csv_delimiter_byte(opts.csv.delimiter)?;
    let clean_dest = strip_trailing_separators(dest_path);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, Some(db.root_dir()))?;
    let (_table, _all_cols, cols) = db
        .with_reader(|conn| resolve_export_columns(conn, opts.table_id, opts.columns.as_deref()))?;

    fs::create_dir_all(&parent).map_err(|e| StorageError::io(&parent, e))?;
    let staged = parent.join(format!(".skra-csv-{}.tmp", Uuid::now_v7()));

    let write_res = (|| -> Result<u64, StorageError> {
        let mut open_opts = OpenOptions::new();
        open_opts.write(true).create_new(true);
        let file = open_opts
            .open(&staged)
            .map_err(|e| StorageError::io(&staged, e))?;
        let mut writer = std::io::BufWriter::new(file);
        if opts.csv.include_bom {
            writer
                .write_all(UTF8_BOM)
                .map_err(|e| StorageError::io(&staged, e))?;
        }
        let mut csv_writer = csv::WriterBuilder::new()
            .delimiter(delim_u8)
            .from_writer(&mut writer);
        if opts.csv.include_header {
            let headers: Vec<&str> = cols.iter().map(|c| c.api_name.as_str()).collect();
            csv_writer
                .write_record(headers)
                .map_err(|e| csv_io_err(&staged, &e))?;
        }

        let mut exported = 0u64;
        let mut row_buf: Vec<String> = Vec::with_capacity(cols.len());
        for rec in records {
            row_buf.clear();
            for col in &cols {
                let val = rec.values.get(&col.id).unwrap_or(&CellValue::Null);
                push_formatted_csv_cell(&mut row_buf, val, col, &opts.csv);
            }
            csv_writer
                .write_record(&row_buf)
                .map_err(|e| csv_io_err(&staged, &e))?;
            exported += 1;
        }
        csv_writer
            .flush()
            .map_err(|e| StorageError::io(&staged, e))?;
        drop(csv_writer);
        let inner = writer
            .into_inner()
            .map_err(|e| StorageError::io(&staged, e.into_error()))?;
        inner.sync_all().map_err(|e| StorageError::io(&staged, e))?;
        Ok(exported)
    })();

    finalize_staged_csv(
        write_res,
        &staged,
        &target_dest,
        &parent,
        Some(db.root_dir()),
    )
}

fn export_table_csv_on_conn(
    conn: &Connection,
    protected_bundle_root: Option<&Path>,
    opts: &TabularExportOptions,
    dest_path: &Path,
) -> Result<u64, StorageError> {
    let clean_dest = strip_trailing_separators(dest_path);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, protected_bundle_root)?;
    fs::create_dir_all(&parent).map_err(|e| StorageError::io(&parent, e))?;

    let staged = parent.join(format!(".skra-csv-{}.tmp", Uuid::now_v7()));
    let write_res = (|| -> Result<u64, StorageError> {
        let mut open_opts = OpenOptions::new();
        open_opts.write(true).create_new(true);
        let file = open_opts
            .open(&staged)
            .map_err(|e| StorageError::io(&staged, e))?;
        let mut writer = std::io::BufWriter::new(file);
        let count = write_table_csv_on_conn(conn, opts, &mut writer, &staged)?;
        let inner = writer
            .into_inner()
            .map_err(|e| StorageError::io(&staged, e.into_error()))?;
        inner.sync_all().map_err(|e| StorageError::io(&staged, e))?;
        Ok(count)
    })();

    finalize_staged_csv(
        write_res,
        &staged,
        &target_dest,
        &parent,
        protected_bundle_root,
    )
}

fn finalize_staged_csv(
    write_res: Result<u64, StorageError>,
    staged: &Path,
    clean_dest: &Path,
    parent: &Path,
    protected_bundle_root: Option<&Path>,
) -> Result<u64, StorageError> {
    let count = match write_res {
        Ok(c) => c,
        Err(err) => {
            let _ = fs::remove_file(staged);
            return Err(err);
        }
    };

    if let Err(err) = verify_output_path_safe(clean_dest, protected_bundle_root) {
        let _ = fs::remove_file(staged);
        return Err(err);
    }

    if let Err(err) = fs::rename(staged, clean_dest) {
        let _ = fs::remove_file(staged);
        return Err(StorageError::io(clean_dest, err));
    }
    sync_dir(parent);
    Ok(count)
}

/// Streams RFC 4180 CSV for `table_id` into any [`Write`] sink (useful for in-memory tests).
///
/// # Errors
/// Returns [`StorageError`] if the delimiter is non-ASCII, the table does not exist, or writing fails.
pub fn export_table_csv_to_writer<W: Write>(
    db: &Database,
    table_id: TableId,
    mut writer: W,
    opts: &CsvExportOptions,
) -> Result<u64, StorageError> {
    let tab_opts = TabularExportOptions {
        table_id,
        format: skra_model::ExportFormat::Csv,
        columns: None,
        filter: None,
        sorts: Vec::new(),
        include_deleted: false,
        csv: opts.clone(),
        sheet_name: None,
    };
    db.with_reader(|conn| {
        write_table_csv_on_conn(conn, &tab_opts, &mut writer, Path::new("<writer>"))
    })
}

fn write_table_csv_on_conn<W: Write>(
    conn: &Connection,
    opts: &TabularExportOptions,
    writer: &mut W,
    err_path: &Path,
) -> Result<u64, StorageError> {
    let delim_u8 = csv_delimiter_byte(opts.csv.delimiter)?;
    let plan = prepare_streaming_export_plan(
        conn,
        opts.table_id,
        opts.columns.as_deref(),
        &opts.sorts,
        opts.include_deleted,
    )?;

    if opts.csv.include_bom {
        writer
            .write_all(UTF8_BOM)
            .map_err(|e| StorageError::io(err_path, e))?;
    }

    let mut csv_writer = csv::WriterBuilder::new()
        .delimiter(delim_u8)
        .from_writer(writer);

    if opts.csv.include_header {
        let headers: Vec<&str> = plan
            .export_cols
            .iter()
            .map(|c| c.api_name.as_str())
            .collect();
        csv_writer
            .write_record(headers)
            .map_err(|e| csv_io_err(err_path, &e))?;
    }

    let mut row_buf: Vec<String> = Vec::with_capacity(plan.export_cols.len());
    let exported = stream_export_plan(conn, &plan, |cells| {
        row_buf.clear();
        for (col, val) in plan.export_cols.iter().zip(cells.iter()) {
            push_formatted_csv_cell(&mut row_buf, val, col, &opts.csv);
        }
        csv_writer
            .write_record(&row_buf)
            .map_err(|e| csv_io_err(err_path, &e))?;
        Ok(())
    })?;

    csv_writer
        .flush()
        .map_err(|e| StorageError::io(err_path, e))?;
    Ok(exported)
}

fn push_formatted_csv_cell(
    row_buf: &mut Vec<String>,
    val: &CellValue,
    col: &ColumnDef,
    csv_opts: &CsvExportOptions,
) {
    let raw = format_cell_for_export(val, col, csv_opts.locale);
    let cell = if csv_opts.protect_formulas {
        neutralize_csv_formula(&raw, is_numeric_column(col))
    } else {
        raw
    };
    row_buf.push(cell);
}

/// Detects character encoding (UTF-8 BOM / UTF-8 / Windows-1252) and field delimiter, then
/// parses RFC 4180 CSV bytes into bounded [`DetectedTabularData`].
///
/// # Errors
/// Returns [`StorageError`] if byte/row/column/cell/memory limits are exceeded, the delimiter hint
/// is non-ASCII, or CSV parsing fails.
pub fn detect_and_parse_csv_bytes(
    bytes: &[u8],
    delimiter_hint: Option<char>,
    has_header: bool,
) -> Result<DetectedTabularData, StorageError> {
    detect_and_parse_csv_bytes_bounded(bytes, delimiter_hint, has_header, None)
}

/// Streams a CSV file from disk via `BufReader<File>`, probing at most 64 KiB for BOM,
/// encoding, and delimiter, and stopping immediately once `row_limit` data rows are read.
#[allow(clippy::too_many_lines)]
pub(crate) fn read_csv_path_bounded(
    path: &Path,
    delimiter_hint: Option<char>,
    has_header: bool,
    row_limit: Option<usize>,
) -> Result<DetectedTabularData, StorageError> {
    let mut file = open_regular_file_nofollow(path)?;
    let meta = file.metadata().map_err(|e| StorageError::io(path, e))?;
    if meta.len() > MAX_IMPORT_FILE_BYTES {
        return Err(StorageError::InvalidState {
            code: "import_file_too_large",
        });
    }

    let mut probe = Vec::new();
    Read::by_ref(&mut file)
        .take(u64::try_from(CSV_PROBE_BYTES).unwrap_or(65_536))
        .read_to_end(&mut probe)
        .map_err(|e| StorageError::io(path, e))?;

    let (probe_body, mut has_bom) = match probe.strip_prefix(UTF8_BOM) {
        Some(rest) => (rest, true),
        None => (probe.as_slice(), false),
    };
    let (probe_text, mut saw_cp1252) = match std::str::from_utf8(probe_body) {
        Ok(s) => (s.to_owned(), false),
        Err(e) if probe.len() == CSV_PROBE_BYTES && e.error_len().is_none() => {
            // Trailing incomplete multi-byte UTF-8 sequence split across the 64 KiB probe boundary.
            let valid = std::str::from_utf8(&probe_body[..e.valid_up_to()]).unwrap_or("");
            (valid.to_owned(), false)
        }
        Err(_) => (decode_cp1252_bytes(probe_body), true),
    };

    let delimiter = match delimiter_hint {
        Some(c) => {
            let _ = csv_delimiter_byte(c)?;
            c
        }
        None => detect_csv_delimiter(&probe_text),
    };
    let delim_u8 = csv_delimiter_byte(delimiter)?;

    let bom_offset: u64 = if has_bom { 3 } else { 0 };
    let max_body = MAX_IMPORT_FILE_BYTES
        .saturating_sub(bom_offset)
        .saturating_add(1);

    let mut restarted_cp1252 = false;
    let (raw_rows, max_cols) = loop {
        file.seek(SeekFrom::Start(bom_offset))
            .map_err(|e| StorageError::io(path, e))?;
        let limited = BufReader::new(Read::by_ref(&mut file).take(max_body));

        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(delim_u8)
            .from_reader(limited);

        let mut raw_rows: Vec<Vec<String>> = Vec::new();
        let mut max_cols = 0usize;
        let mut total_bytes = 0usize;
        let mut saw_non_ascii_utf8 = false;
        let mut need_restart = false;
        let mut byte_rec = csv::ByteRecord::new();

        while reader
            .read_byte_record(&mut byte_rec)
            .map_err(|e| csv_io_err(path, &e))?
        {
            if bom_offset.saturating_add(reader.position().byte()) > MAX_IMPORT_FILE_BYTES {
                return Err(StorageError::InvalidState {
                    code: "import_file_too_large",
                });
            }
            if byte_rec.len() > MAX_IMPORT_COLS {
                return Err(StorageError::InvalidState {
                    code: "import_column_limit_exceeded",
                });
            }
            let mut cells = Vec::with_capacity(byte_rec.len());
            for field in &byte_rec {
                let decoded = if saw_cp1252 {
                    decode_cp1252_bytes(field)
                } else if let Ok(u) = std::str::from_utf8(field) {
                    if !field.is_ascii() {
                        saw_non_ascii_utf8 = true;
                    }
                    u.to_owned()
                } else {
                    saw_cp1252 = true;
                    if saw_non_ascii_utf8 && !restarted_cp1252 {
                        restarted_cp1252 = true;
                        need_restart = true;
                        break;
                    }
                    decode_cp1252_bytes(field)
                };
                if decoded.len() > MAX_IMPORT_CELL_BYTES {
                    return Err(StorageError::InvalidState {
                        code: "import_cell_too_large",
                    });
                }
                total_bytes = total_bytes.saturating_add(decoded.len());
                if total_bytes > MAX_IMPORT_TOTAL_BYTES {
                    return Err(StorageError::InvalidState {
                        code: "import_memory_limit_exceeded",
                    });
                }
                cells.push(decoded);
            }
            if need_restart {
                break;
            }
            if !raw_rows.is_empty() && cells.iter().all(|c| c.trim().is_empty()) {
                continue;
            }
            max_cols = max_cols.max(cells.len());
            let next_rows = raw_rows.len().saturating_add(1);
            if next_rows.saturating_mul(max_cols) > MAX_IMPORT_TOTAL_CELLS {
                return Err(StorageError::InvalidState {
                    code: "import_cell_limit_exceeded",
                });
            }
            raw_rows.push(cells);

            let data_rows = if has_header {
                raw_rows.len().saturating_sub(1)
            } else {
                raw_rows.len()
            };
            if data_rows > MAX_IMPORT_ROWS {
                return Err(StorageError::InvalidState {
                    code: "import_row_limit_exceeded",
                });
            }
            if let Some(lim) = row_limit
                && data_rows >= lim
            {
                break;
            }
        }

        if need_restart {
            continue;
        }

        if bom_offset.saturating_add(reader.position().byte()) > MAX_IMPORT_FILE_BYTES {
            return Err(StorageError::InvalidState {
                code: "import_file_too_large",
            });
        }
        break (raw_rows, max_cols);
    };

    let detected_encoding = if saw_cp1252 {
        has_bom = false;
        "windows-1252".to_owned()
    } else {
        "utf-8".to_owned()
    };

    finalize_csv_rows(
        raw_rows,
        max_cols,
        has_header,
        detected_encoding,
        has_bom,
        delimiter,
    )
}

/// Bounded variant of [`detect_and_parse_csv_bytes`] stopping cell allocation once `row_limit`
/// data rows have been parsed (used by preview).
pub(crate) fn detect_and_parse_csv_bytes_bounded(
    bytes: &[u8],
    delimiter_hint: Option<char>,
    has_header: bool,
    row_limit: Option<usize>,
) -> Result<DetectedTabularData, StorageError> {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_IMPORT_FILE_BYTES {
        return Err(StorageError::InvalidState {
            code: "import_file_too_large",
        });
    }

    let (text, detected_encoding, has_bom) = decode_text_bytes(bytes);
    let delimiter = match delimiter_hint {
        Some(c) => {
            let _ = csv_delimiter_byte(c)?;
            c
        }
        None => detect_csv_delimiter(&text),
    };
    let delim_u8 = csv_delimiter_byte(delimiter)?;

    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delim_u8)
        .from_reader(text.as_bytes());

    let mut raw_rows: Vec<Vec<String>> = Vec::new();
    let mut max_cols = 0usize;
    let mut total_bytes = 0usize;

    for result in reader.records() {
        let record = result.map_err(|e| csv_io_err(Path::new("<csv>"), &e))?;
        if record.len() > MAX_IMPORT_COLS {
            return Err(StorageError::InvalidState {
                code: "import_column_limit_exceeded",
            });
        }
        let mut cells = Vec::with_capacity(record.len());
        for field in &record {
            if field.len() > MAX_IMPORT_CELL_BYTES {
                return Err(StorageError::InvalidState {
                    code: "import_cell_too_large",
                });
            }
            total_bytes = total_bytes.saturating_add(field.len());
            if total_bytes > MAX_IMPORT_TOTAL_BYTES {
                return Err(StorageError::InvalidState {
                    code: "import_memory_limit_exceeded",
                });
            }
            cells.push(field.to_owned());
        }
        // Skip trailing completely blank lines outside the header row.
        if !raw_rows.is_empty() && cells.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        max_cols = max_cols.max(cells.len());
        let next_rows = raw_rows.len().saturating_add(1);
        if next_rows.saturating_mul(max_cols) > MAX_IMPORT_TOTAL_CELLS {
            return Err(StorageError::InvalidState {
                code: "import_cell_limit_exceeded",
            });
        }
        raw_rows.push(cells);

        let data_rows = if has_header {
            raw_rows.len().saturating_sub(1)
        } else {
            raw_rows.len()
        };
        if data_rows > MAX_IMPORT_ROWS {
            return Err(StorageError::InvalidState {
                code: "import_row_limit_exceeded",
            });
        }
        if let Some(lim) = row_limit
            && data_rows >= lim
        {
            break;
        }
    }

    finalize_csv_rows(
        raw_rows,
        max_cols,
        has_header,
        detected_encoding,
        has_bom,
        delimiter,
    )
}

fn finalize_csv_rows(
    mut raw_rows: Vec<Vec<String>>,
    max_cols: usize,
    has_header: bool,
    detected_encoding: String,
    has_bom: bool,
    delimiter: char,
) -> Result<DetectedTabularData, StorageError> {
    let (mut headers, mut rows) = if raw_rows.is_empty() {
        (Vec::new(), Vec::new())
    } else if has_header {
        let first = raw_rows.remove(0);
        let hdrs: Vec<String> = first
            .into_iter()
            .enumerate()
            .map(|(i, h)| {
                let trimmed = h.trim().to_owned();
                if trimmed.is_empty() {
                    format!("col_{}", i + 1)
                } else {
                    trimmed
                }
            })
            .collect();
        (hdrs, raw_rows)
    } else {
        let hdrs: Vec<String> = (0..max_cols).map(|i| i.to_string()).collect();
        (hdrs, raw_rows)
    };

    while headers.len() < max_cols {
        headers.push(if has_header {
            format!("col_{}", headers.len() + 1)
        } else {
            headers.len().to_string()
        });
    }
    let width = headers.len();
    if rows.len().saturating_mul(width) > MAX_IMPORT_TOTAL_CELLS {
        return Err(StorageError::InvalidState {
            code: "import_cell_limit_exceeded",
        });
    }
    for row in &mut rows {
        if row.len() < width {
            row.resize(width, String::new());
        }
    }

    Ok(DetectedTabularData {
        detected_encoding,
        has_bom,
        detected_delimiter: Some(delimiter),
        available_sheets: Vec::new(),
        selected_sheet: None,
        headers,
        rows,
    })
}

fn detect_csv_delimiter(text: &str) -> char {
    let mut best_delim = ',';
    let mut best_score: i64 = -1;

    for cand in CANDIDATE_DELIMITERS {
        let delim_u8 = cand as u8;
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(delim_u8)
            .from_reader(text.as_bytes());

        let mut col_counts: Vec<usize> = Vec::new();
        for rec in reader.records().take(DELIMITER_SAMPLE_ROWS) {
            let Ok(r) = rec else {
                col_counts.clear();
                break;
            };
            if r.iter().all(|f| f.trim().is_empty()) {
                continue;
            }
            col_counts.push(r.len());
        }
        if col_counts.is_empty() {
            continue;
        }

        let first = col_counts[0];
        if first < 2 {
            continue;
        }
        let matching_rows = col_counts.iter().filter(|&&c| c == first).count();
        let all_consistent = matching_rows == col_counts.len();

        let consistency_bonus: i64 = if all_consistent { 10_000 } else { 0 };
        let match_score = i64::try_from(matching_rows).unwrap_or(0) * 100;
        let width_score = i64::try_from(first.min(64)).unwrap_or(0);
        let score = consistency_bonus + match_score + width_score;

        if score > best_score {
            best_score = score;
            best_delim = cand;
        }
    }

    best_delim
}

fn csv_delimiter_byte(ch: char) -> Result<u8, StorageError> {
    if !ch.is_ascii() || ch == '\r' || ch == '\n' || ch == '"' {
        return Err(StorageError::InvalidState {
            code: "invalid_csv_delimiter",
        });
    }
    Ok(ch as u8)
}

fn csv_io_err(path: &Path, err: &csv::Error) -> StorageError {
    StorageError::io(
        path,
        std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()),
    )
}
