//! Excel `.xlsx` export (streaming SQL projection + direct staged-file save with frozen header
//! row and formula-safe string cells) and bounded lazy `.xlsx` import reading (with ZIP bomb
//! pre-validation and sparse-grid OOM protection via `worksheet_cells_reader`).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use calamine::{DataRef, Reader, Xlsx};
use rusqlite::Connection;
use rust_xlsxwriter::{Format, Workbook, Worksheet};
use skra_model::{CellValue, ColumnDef, IsoDate, Record, TableId, TabularExportOptions};
use uuid::Uuid;

use crate::Database;
use crate::bundle::{BundlePaths, validate_header_readonly};
use crate::error::StorageError;
use crate::exchange::{
    DetectedTabularData, MAX_IMPORT_CELL_BYTES, MAX_IMPORT_COLS, MAX_IMPORT_FILE_BYTES,
    MAX_IMPORT_ROWS, MAX_IMPORT_TOTAL_BYTES, MAX_IMPORT_TOTAL_CELLS,
    ensure_no_unhandled_export_filter, format_cell_for_export, open_prechecked_zip_archive,
    open_regular_file_nofollow, prepare_streaming_export_plan, resolve_export_columns,
    stream_export_plan, strip_trailing_separators, sync_dir, verify_output_path_safe,
};

const EXCEL_MAX_EXACT_INT: u64 = 1u64 << 53;
const MAX_XLSX_ZIP_ENTRIES: usize = 4_096;
const MAX_XLSX_ENTRY_UNCOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_XLSX_TOTAL_UNCOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;
const MAX_XLSX_UNIQUE_STRINGS: u64 = 1_000_000;
const XLSX_STREAM_BUF_BYTES: usize = 64 * 1024;

/// Exports records of `table_id` as a typed Excel `.xlsx` workbook to `dest_path` atomically.
///
/// Fails closed if `opts.filter.is_some()` (filtered exports must be evaluated via
/// `skra-query::QueryEngine` and passed to [`export_records_xlsx`]).
///
/// # Errors
/// Returns [`StorageError`] if `opts.filter.is_some()`, `dest_path` is unsafe, the table/columns
/// do not exist, or workbook serialization/writing fails.
pub fn export_table_xlsx(
    db: &Database,
    table_id: TableId,
    dest_path: &Path,
    opts: &TabularExportOptions,
) -> Result<u64, StorageError> {
    ensure_no_unhandled_export_filter(opts)?;
    db.with_reader(|conn| {
        export_table_xlsx_on_conn(conn, Some(db.root_dir()), table_id, dest_path, opts)
    })
}

/// Exports records of `table_id` to `.xlsx` strictly read-only from `bundle_dir` without mutating
/// the source bundle.
///
/// # Errors
/// Returns [`StorageError`] if the bundle is invalid, `opts.filter.is_some()`, `dest_path` is
/// unsafe, or workbook writing fails.
pub fn export_table_xlsx_readonly(
    bundle_dir: &Path,
    table_id: TableId,
    dest_path: &Path,
    opts: &TabularExportOptions,
) -> Result<u64, StorageError> {
    ensure_no_unhandled_export_filter(opts)?;
    let paths = BundlePaths::new(bundle_dir);
    let (conn, _ver) = validate_header_readonly(&paths.sqlite)?;
    export_table_xlsx_on_conn(&conn, Some(&paths.root), table_id, dest_path, opts)
}

/// Exports pre-filtered/sorted [`Record`] slices (e.g. from `skra-query::QueryEngine`) to `.xlsx`
/// atomically without re-querying SQLite.
///
/// # Errors
/// Returns [`StorageError`] if `dest_path` is unsafe, table/columns are invalid, or writing fails.
pub fn export_records_xlsx(
    db: &Database,
    opts: &TabularExportOptions,
    records: &[Record],
    dest_path: &Path,
) -> Result<u64, StorageError> {
    let clean_dest = strip_trailing_separators(dest_path);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, Some(db.root_dir()))?;
    let (table, _all_cols, cols) = db
        .with_reader(|conn| resolve_export_columns(conn, opts.table_id, opts.columns.as_deref()))?;

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    init_worksheet(
        sheet,
        opts.sheet_name
            .as_deref()
            .unwrap_or(table.display_name.as_str()),
        &cols,
        &target_dest,
    )?;

    let mut exported = 0u64;
    let mut row_vals: Vec<CellValue> = Vec::with_capacity(cols.len());
    for (row_idx, rec) in records.iter().enumerate() {
        let row_u32 = u32::try_from(row_idx + 1).map_err(|_| StorageError::InvalidState {
            code: "export_row_limit_exceeded",
        })?;
        row_vals.clear();
        for col in &cols {
            row_vals.push(rec.values.get(&col.id).cloned().unwrap_or(CellValue::Null));
        }
        write_xlsx_row(sheet, row_u32, &cols, &row_vals, &target_dest)?;
        exported += 1;
    }

    save_workbook_atomic(&mut workbook, &parent, &target_dest, Some(db.root_dir()))?;
    Ok(exported)
}

fn export_table_xlsx_on_conn(
    conn: &Connection,
    protected_bundle_root: Option<&Path>,
    table_id: TableId,
    dest_path: &Path,
    opts: &TabularExportOptions,
) -> Result<u64, StorageError> {
    let clean_dest = strip_trailing_separators(dest_path);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, protected_bundle_root)?;
    let plan = prepare_streaming_export_plan(
        conn,
        table_id,
        opts.columns.as_deref(),
        &opts.sorts,
        opts.include_deleted,
    )?;

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    init_worksheet(
        sheet,
        opts.sheet_name
            .as_deref()
            .unwrap_or(plan.table.display_name.as_str()),
        &plan.export_cols,
        &target_dest,
    )?;

    let mut next_row_u32: u32 = 1;
    let exported = stream_export_plan(conn, &plan, |cells| {
        write_xlsx_row(sheet, next_row_u32, &plan.export_cols, cells, &target_dest)?;
        next_row_u32 = next_row_u32
            .checked_add(1)
            .ok_or(StorageError::InvalidState {
                code: "export_row_limit_exceeded",
            })?;
        Ok(())
    })?;

    save_workbook_atomic(&mut workbook, &parent, &target_dest, protected_bundle_root)?;
    Ok(exported)
}

fn init_worksheet(
    sheet: &mut Worksheet,
    raw_title: &str,
    cols: &[ColumnDef],
    dest_path: &Path,
) -> Result<(), StorageError> {
    let sheet_title = sanitize_sheet_name(raw_title);
    sheet
        .set_name(&sheet_title)
        .map_err(|e| xlsx_write_err(dest_path, &e))?;
    sheet
        .set_freeze_panes(1, 0)
        .map_err(|e| xlsx_write_err(dest_path, &e))?;

    let header_fmt = Format::new().set_bold();
    for (col_idx, col) in cols.iter().enumerate() {
        let col_u16 = u16::try_from(col_idx).map_err(|_| StorageError::InvalidState {
            code: "export_column_limit_exceeded",
        })?;
        sheet
            .write_string_with_format(0, col_u16, col.api_name.as_str(), &header_fmt)
            .map_err(|e| xlsx_write_err(dest_path, &e))?;
    }
    Ok(())
}

fn write_xlsx_row(
    sheet: &mut Worksheet,
    row_u32: u32,
    cols: &[ColumnDef],
    cells: &[CellValue],
    dest_path: &Path,
) -> Result<(), StorageError> {
    for (col_idx, (col, val)) in cols.iter().zip(cells.iter()).enumerate() {
        let col_u16 = u16::try_from(col_idx).map_err(|_| StorageError::InvalidState {
            code: "export_column_limit_exceeded",
        })?;
        match val {
            CellValue::Null => {}
            CellValue::Integer(n) => {
                if n.unsigned_abs() <= EXCEL_MAX_EXACT_INT {
                    #[allow(clippy::cast_precision_loss)]
                    let num = *n as f64;
                    sheet
                        .write_number(row_u32, col_u16, num)
                        .map_err(|e| xlsx_write_err(dest_path, &e))?;
                } else {
                    sheet
                        .write_string(row_u32, col_u16, n.to_string())
                        .map_err(|e| xlsx_write_err(dest_path, &e))?;
                }
            }
            CellValue::Decimal(d) => {
                let s = d.to_string();
                if let Ok(num) = s.parse::<f64>()
                    && num.is_finite()
                    && num.to_string().parse::<skra_model::Decimal>().ok() == Some(*d)
                {
                    sheet
                        .write_number(row_u32, col_u16, num)
                        .map_err(|e| xlsx_write_err(dest_path, &e))?;
                } else {
                    sheet
                        .write_string(row_u32, col_u16, s)
                        .map_err(|e| xlsx_write_err(dest_path, &e))?;
                }
            }
            CellValue::Float(f) if f.is_finite() => {
                sheet
                    .write_number(row_u32, col_u16, *f)
                    .map_err(|e| xlsx_write_err(dest_path, &e))?;
            }
            CellValue::Boolean(b) => {
                sheet
                    .write_boolean(row_u32, col_u16, *b)
                    .map_err(|e| xlsx_write_err(dest_path, &e))?;
            }
            _ => {
                // Explicitly write as string (never formula!) so `=CMD(...)` stays inert text.
                let text = format_cell_for_export(val, col, None);
                sheet
                    .write_string(row_u32, col_u16, text)
                    .map_err(|e| xlsx_write_err(dest_path, &e))?;
            }
        }
    }
    Ok(())
}

fn save_workbook_atomic(
    workbook: &mut Workbook,
    parent: &Path,
    clean_dest: &Path,
    protected_bundle_root: Option<&Path>,
) -> Result<(), StorageError> {
    fs::create_dir_all(parent).map_err(|e| StorageError::io(parent, e))?;
    let staged = parent.join(format!(".skra-xlsx-{}.tmp", Uuid::now_v7()));
    if let Err(err) = workbook.save(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(xlsx_write_err(clean_dest, &err));
    }
    if let Ok(f) = open_regular_file_nofollow(&staged) {
        let _ = f.sync_all();
    }
    if let Err(err) = verify_output_path_safe(clean_dest, protected_bundle_root) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }
    if let Err(err) = fs::rename(&staged, clean_dest) {
        let _ = fs::remove_file(&staged);
        return Err(StorageError::io(clean_dest, err));
    }
    sync_dir(parent);
    Ok(())
}

/// Reads an `.xlsx` worksheet safely with symlink, ZIP-bomb, sparse-grid OOM, row, column,
/// total-cell, and total-byte bounds, preserving textual cells (including leading zeros) verbatim.
///
/// # Errors
/// Returns [`StorageError`] if `path` is a symlink or exceeds ZIP/size/row/column/cell limits,
/// the requested worksheet does not exist, or `.xlsx` decoding fails.
pub fn read_xlsx_path(
    path: &Path,
    sheet_name: Option<&str>,
    has_header: bool,
) -> Result<DetectedTabularData, StorageError> {
    read_xlsx_path_bounded(path, sheet_name, has_header, None)
}

/// Bounded variant of [`read_xlsx_path`] allowing preview callers to stop collecting data rows
/// once `row_limit` rows have been read.
#[allow(clippy::too_many_lines)]
pub(crate) fn read_xlsx_path_bounded(
    path: &Path,
    sheet_name: Option<&str>,
    has_header: bool,
    row_limit: Option<usize>,
) -> Result<DetectedTabularData, StorageError> {
    let file = open_regular_file_nofollow(path)?;
    let file_len = file
        .metadata()
        .map_err(|e| StorageError::io(path, e))?
        .len();
    if file_len > MAX_IMPORT_FILE_BYTES {
        return Err(StorageError::InvalidState {
            code: "import_file_too_large",
        });
    }

    // Step 1: Validate ZIP EOCD/entry count (with anti-backtracking reader mask) and stream-verify
    // uncompressed bytes BEFORE calamine ever touches the archive!
    let file = verify_xlsx_zip_bounds(path, file)?;

    // Step 2: Open workbook lazily via BufReader and iterate cells via `worksheet_cells_reader`
    // so a 2-cell sparse sheet (e.g. A1 + XFD1048576) can NEVER allocate a dense multi-GiB Range!
    let mut workbook: Xlsx<BufReader<File>> =
        Xlsx::new(BufReader::new(file)).map_err(|e| xlsx_read_err(path, &e.to_string()))?;

    let available_sheets = workbook.sheet_names();
    if available_sheets.is_empty() {
        return Err(xlsx_read_err(path, "workbook contains no worksheets"));
    }

    let selected_sheet = match sheet_name {
        Some(requested) => {
            if available_sheets.iter().any(|s| s == requested) {
                requested.to_owned()
            } else {
                return Err(xlsx_read_err(
                    path,
                    &format!("worksheet `{requested}` not found"),
                ));
            }
        }
        None => available_sheets[0].clone(),
    };

    let max_total_rows = if has_header {
        MAX_IMPORT_ROWS.saturating_add(1)
    } else {
        MAX_IMPORT_ROWS
    };
    let collect_row_cap = row_limit.map(|lim| {
        if has_header {
            lim.saturating_add(1)
        } else {
            lim
        }
    });

    let mut cells_reader = workbook
        .worksheet_cells_reader(&selected_sheet)
        .map_err(|e| xlsx_read_err(path, &e.to_string()))?;

    let mut sparse_rows: BTreeMap<usize, BTreeMap<usize, String>> = BTreeMap::new();
    let mut min_col: Option<usize> = None;
    let mut max_col: usize = 0;
    let mut total_bytes: usize = 0;

    while let Some(cell) = cells_reader
        .next_cell()
        .map_err(|e| xlsx_read_err(path, &e.to_string()))?
    {
        let (r_u32, c_u32) = cell.get_position();
        let row_idx = usize::try_from(r_u32).unwrap_or(usize::MAX);
        let col_idx = usize::try_from(c_u32).unwrap_or(usize::MAX);

        if col_idx >= MAX_IMPORT_COLS {
            return Err(StorageError::InvalidState {
                code: "import_column_limit_exceeded",
            });
        }
        if row_idx >= max_total_rows {
            return Err(StorageError::InvalidState {
                code: "import_row_limit_exceeded",
            });
        }
        if let Some(cap) = collect_row_cap
            && sparse_rows.len() >= cap
            && !sparse_rows.contains_key(&row_idx)
        {
            break;
        }

        let text = calamine_data_ref_to_string(cell.get_value());
        if text.is_empty() {
            continue;
        }
        if text.len() > MAX_IMPORT_CELL_BYTES {
            return Err(StorageError::InvalidState {
                code: "import_cell_too_large",
            });
        }
        total_bytes = total_bytes.saturating_add(text.len());
        if total_bytes > MAX_IMPORT_TOTAL_BYTES {
            return Err(StorageError::InvalidState {
                code: "import_memory_limit_exceeded",
            });
        }

        min_col = Some(min_col.map_or(col_idx, |m| m.min(col_idx)));
        max_col = max_col.max(col_idx);

        let width_est = max_col
            .saturating_sub(min_col.unwrap_or(0))
            .saturating_add(1);
        if width_est > MAX_IMPORT_COLS {
            return Err(StorageError::InvalidState {
                code: "import_column_limit_exceeded",
            });
        }
        let next_row_count = if sparse_rows.contains_key(&row_idx) {
            sparse_rows.len()
        } else {
            sparse_rows.len().saturating_add(1)
        };
        if next_row_count.saturating_mul(width_est) > MAX_IMPORT_TOTAL_CELLS {
            return Err(StorageError::InvalidState {
                code: "import_cell_limit_exceeded",
            });
        }

        sparse_rows
            .entry(row_idx)
            .or_default()
            .insert(col_idx, text);
    }

    let width = match min_col {
        Some(min_c) => max_col.saturating_sub(min_c).saturating_add(1),
        None => 0,
    };
    let base_col = min_col.unwrap_or(0);

    if sparse_rows.len().saturating_mul(width) > MAX_IMPORT_TOTAL_CELLS {
        return Err(StorageError::InvalidState {
            code: "import_cell_limit_exceeded",
        });
    }

    let mut raw_rows: Vec<Vec<String>> = Vec::with_capacity(sparse_rows.len());
    for (_r_idx, col_map) in sparse_rows {
        let mut cells = vec![String::new(); width];
        for (c_idx, val) in col_map {
            let rel = c_idx.saturating_sub(base_col);
            if let Some(slot) = cells.get_mut(rel) {
                *slot = val;
            }
        }
        if !raw_rows.is_empty() && cells.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        raw_rows.push(cells);
    }

    let (headers, mut rows) = if raw_rows.is_empty() {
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
        let hdrs: Vec<String> = (0..width).map(|i| i.to_string()).collect();
        (hdrs, raw_rows)
    };

    let col_count = headers.len();
    if rows.len().saturating_mul(col_count) > MAX_IMPORT_TOTAL_CELLS {
        return Err(StorageError::InvalidState {
            code: "import_cell_limit_exceeded",
        });
    }
    for row in &mut rows {
        if row.len() < col_count {
            row.resize(col_count, String::new());
        }
    }

    Ok(DetectedTabularData {
        detected_encoding: "xlsx".to_owned(),
        has_bom: false,
        detected_delimiter: None,
        available_sheets,
        selected_sheet: Some(selected_sheet),
        headers,
        rows,
    })
}

fn verify_xlsx_zip_bounds(path: &Path, file: File) -> Result<File, StorageError> {
    let mut archive = open_prechecked_zip_archive(file, MAX_XLSX_ZIP_ENTRIES, path, |e| {
        xlsx_read_err(path, &e.to_string())
    })?;
    if archive.is_empty() {
        return Err(StorageError::InvalidState {
            code: "archive_invalid_eocd",
        });
    }
    if archive.len() > MAX_XLSX_ZIP_ENTRIES {
        return Err(StorageError::InvalidState {
            code: "archive_entry_limit",
        });
    }

    let mut total_uncompressed = 0u64;
    let mut buf = vec![0u8; XLSX_STREAM_BUF_BYTES];
    for idx in 0..archive.len() {
        let entry = archive
            .by_index(idx)
            .map_err(|e| xlsx_read_err(path, &e.to_string()))?;
        let mut limited = entry.take(MAX_XLSX_ENTRY_UNCOMPRESSED_BYTES.saturating_add(1));
        let mut entry_bytes = 0u64;
        let mut unique_count_scanner = UniqueCountScanner::new();
        loop {
            let n = limited
                .read(&mut buf)
                .map_err(|e| StorageError::io(path, e))?;
            if n == 0 {
                break;
            }
            unique_count_scanner.scan(&buf[..n])?;
            let n_u64 = u64::try_from(n).unwrap_or(u64::MAX);
            entry_bytes = entry_bytes.saturating_add(n_u64);
            total_uncompressed = total_uncompressed.saturating_add(n_u64);
            if entry_bytes > MAX_XLSX_ENTRY_UNCOMPRESSED_BYTES
                || total_uncompressed > MAX_XLSX_TOTAL_UNCOMPRESSED_BYTES
            {
                return Err(StorageError::InvalidState {
                    code: "archive_decompression_limit",
                });
            }
        }
    }

    let mut inner = archive.into_inner().into_inner();
    inner
        .seek(SeekFrom::Start(0))
        .map_err(|e| StorageError::io(path, e))?;
    Ok(inner)
}

/// Streaming O(1)-memory XML attribute scanner that rejects any `uniqueCount="..."` value
/// exceeding [`MAX_XLSX_UNIQUE_STRINGS`] across arbitrary chunk boundaries and whitespace,
/// neutralizing `calamine`'s `self.strings.reserve(n)` pre-allocation `DoS` / panic.
struct UniqueCountScanner {
    state: UniqueCountState,
}

enum UniqueCountState {
    MatchName(usize),
    AfterName,
    AfterEq,
    InValue {
        quote: u8,
        acc: u64,
        saw_digit: bool,
        overflow: bool,
    },
}

impl UniqueCountScanner {
    const TARGET: &'static [u8] = b"uniqueCount";
    // KMP prefix-function failure table for `b"uniqueCount"`:
    //   u(0) n(0) i(0) q(0) u(1) e(0) C(0) o(0) u(1) n(2) t(0)
    const KMP_FAIL: [usize; 11] = [0, 0, 0, 0, 1, 0, 0, 0, 1, 2, 0];

    const fn new() -> Self {
        Self {
            state: UniqueCountState::MatchName(0),
        }
    }

    fn kmp_step(mut matched: usize, b: u8) -> usize {
        while matched > 0 && b != Self::TARGET[matched] {
            matched = Self::KMP_FAIL[matched - 1];
        }
        if b == Self::TARGET[matched] {
            matched + 1
        } else {
            0
        }
    }

    fn scan(&mut self, bytes: &[u8]) -> Result<(), StorageError> {
        for &b in bytes {
            match self.state {
                UniqueCountState::MatchName(matched) => {
                    let next = Self::kmp_step(matched, b);
                    self.state = if next == Self::TARGET.len() {
                        UniqueCountState::AfterName
                    } else {
                        UniqueCountState::MatchName(next)
                    };
                }
                UniqueCountState::AfterName => {
                    if b.is_ascii_whitespace() {
                        // stay in AfterName
                    } else if b == b'=' {
                        self.state = UniqueCountState::AfterEq;
                    } else {
                        self.state = UniqueCountState::MatchName(Self::kmp_step(0, b));
                    }
                }
                UniqueCountState::AfterEq => {
                    if b.is_ascii_whitespace() {
                        // stay in AfterEq
                    } else if b == b'"' || b == b'\'' {
                        self.state = UniqueCountState::InValue {
                            quote: b,
                            acc: 0,
                            saw_digit: false,
                            overflow: false,
                        };
                    } else {
                        self.state = UniqueCountState::MatchName(Self::kmp_step(0, b));
                    }
                }
                UniqueCountState::InValue {
                    quote,
                    ref mut acc,
                    ref mut saw_digit,
                    ref mut overflow,
                } => {
                    if b == quote {
                        let too_large = *overflow || (*saw_digit && *acc > MAX_XLSX_UNIQUE_STRINGS);
                        self.state = UniqueCountState::MatchName(0);
                        if too_large {
                            return Err(StorageError::InvalidState {
                                code: "archive_decompression_limit",
                            });
                        }
                    } else if b.is_ascii_digit() {
                        *saw_digit = true;
                        let digit = u64::from(b - b'0');
                        if let Some(v) = acc.checked_mul(10).and_then(|v| v.checked_add(digit)) {
                            *acc = v;
                            if v > MAX_XLSX_UNIQUE_STRINGS {
                                return Err(StorageError::InvalidState {
                                    code: "archive_decompression_limit",
                                });
                            }
                        } else {
                            *overflow = true;
                            return Err(StorageError::InvalidState {
                                code: "archive_decompression_limit",
                            });
                        }
                    } else if (b.is_ascii_whitespace() || b == b'+') && !*saw_digit {
                        // tolerate leading whitespace or `+` sign before digits
                    } else {
                        // Non-digit attribute value (or XML entity): fail closed on `&` entity
                        // smuggling, otherwise re-dispatch `b` through KMP so `a="uniqueCount="
                        // uniqueCount="..."` cannot swallow the leading `u` of the real attribute!
                        if b == b'&' {
                            return Err(StorageError::InvalidState {
                                code: "archive_decompression_limit",
                            });
                        }
                        self.state = UniqueCountState::MatchName(Self::kmp_step(0, b));
                    }
                }
            }
        }
        Ok(())
    }
}

fn calamine_data_ref_to_string(cell: &DataRef<'_>) -> String {
    match cell {
        DataRef::Empty => String::new(),
        DataRef::String(s) | DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => s.clone(),
        DataRef::SharedString(s) => (*s).to_owned(),
        DataRef::Int(n) => n.to_string(),
        DataRef::Float(f) => {
            if f.is_finite() && f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
                #[allow(clippy::cast_possible_truncation)]
                let n = *f as i64;
                n.to_string()
            } else {
                f.to_string()
            }
        }
        DataRef::Bool(b) => b.to_string(),
        DataRef::DateTime(dt) => excel_serial_to_iso(dt.as_f64()),
        DataRef::Error(err) => format!("{err:?}"),
    }
}

/// Converts an Excel 1900-system serial date number to `YYYY-MM-DD` (adjusting for Lotus 1-2-3's
/// fictitious 1900-02-29 leap day when `serial >= 60`).
fn excel_serial_to_iso(serial: f64) -> String {
    if !serial.is_finite() || serial < 1.0 {
        return serial.to_string();
    }
    #[allow(clippy::cast_possible_truncation)]
    let whole_days = serial.floor() as i64;
    let unix_days = if whole_days >= 60 {
        whole_days - 25_569
    } else {
        whole_days - 25_568
    };
    if let Ok(days_i32) = i32::try_from(unix_days)
        && let Ok(date) = IsoDate::from_days_since_epoch(days_i32)
    {
        return date.to_string();
    }
    serial.to_string()
}

fn sanitize_sheet_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | ':' | '*' | '?' | '/' | '\\'))
        .take(31)
        .collect();
    let trimmed = cleaned.trim().trim_matches('\'');
    if trimmed.is_empty() {
        "Sheet1".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn xlsx_write_err(path: &Path, err: &rust_xlsxwriter::XlsxError) -> StorageError {
    StorageError::io(
        path,
        std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()),
    )
}

fn xlsx_read_err(path: &Path, msg: &str) -> StorageError {
    StorageError::io(
        path,
        std::io::Error::new(std::io::ErrorKind::InvalidData, msg.to_owned()),
    )
}
