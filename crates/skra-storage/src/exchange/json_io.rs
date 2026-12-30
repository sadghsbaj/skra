//! Streaming JSON array and NDJSON (`.ndjson` / `.jsonl`) tabular export & bounded import.

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Cursor, Read, Write};
use std::path::Path;

use rusqlite::Connection;
use serde::de::{DeserializeSeed, Error as DeError, SeqAccess, Visitor};
use serde_json::{Map as JsonMap, Value as JsonValue};
use skra_model::{
    BlobHash, CellValue, ColumnDef, ExportFormat, Record, TableId, TabularExportOptions,
};
use uuid::Uuid;

use crate::Database;
use crate::bundle::{BundlePaths, validate_header_readonly};
use crate::error::StorageError;
use crate::exchange::{
    DetectedTabularData, MAX_IMPORT_CELL_BYTES, MAX_IMPORT_COLS, MAX_IMPORT_FILE_BYTES,
    MAX_IMPORT_ROWS, MAX_IMPORT_TOTAL_BYTES, MAX_IMPORT_TOTAL_CELLS, UTF8_BOM,
    ensure_no_unhandled_export_filter, open_regular_file_nofollow, prepare_streaming_export_plan,
    resolve_export_columns, stream_export_plan, strip_trailing_separators, sync_dir,
    verify_output_path_safe,
};

/// Exports all active records of `table_id` as a JSON array (`ndjson = false`) or
/// newline-delimited JSON objects (`ndjson = true`) keyed by column `api_name`.
///
/// Returns the number of exported records.
///
/// # Errors
/// Returns [`StorageError`] if `dest_path` is unsafe, the table does not exist, or I/O fails.
pub fn export_table_json(
    db: &Database,
    table_id: TableId,
    dest_path: &Path,
    ndjson: bool,
) -> Result<u64, StorageError> {
    let opts = TabularExportOptions {
        table_id,
        format: if ndjson {
            ExportFormat::Ndjson
        } else {
            ExportFormat::Json
        },
        columns: None,
        filter: None,
        sorts: Vec::new(),
        include_deleted: false,
        csv: skra_model::CsvExportOptions::default(),
        sheet_name: None,
    };
    export_table_json_with_options(db, &opts, dest_path)
}

/// Exports records of a table to JSON or NDJSON honoring column subsets, sort clauses,
/// and soft-deleted visibility.
///
/// Fails closed if `opts.filter.is_some()` (filtered exports must be evaluated via
/// `skra-query::QueryEngine` and passed to [`export_records_json`]).
///
/// # Errors
/// Returns [`StorageError`] if `opts.filter.is_some()`, `dest_path` is unsafe, options are
/// invalid, or I/O fails.
pub fn export_table_json_with_options(
    db: &Database,
    opts: &TabularExportOptions,
    dest_path: &Path,
) -> Result<u64, StorageError> {
    ensure_no_unhandled_export_filter(opts)?;
    db.with_reader(|conn| export_table_json_on_conn(conn, Some(db.root_dir()), opts, dest_path))
}

/// Exports records of a table to JSON/NDJSON strictly read-only from `bundle_dir` without
/// mutating the source bundle.
///
/// # Errors
/// Returns [`StorageError`] if the bundle is invalid, `opts.filter.is_some()`, or I/O fails.
pub fn export_table_json_readonly(
    bundle_dir: &Path,
    opts: &TabularExportOptions,
    dest_path: &Path,
) -> Result<u64, StorageError> {
    ensure_no_unhandled_export_filter(opts)?;
    let paths = BundlePaths::new(bundle_dir);
    let (conn, _ver) = validate_header_readonly(&paths.sqlite)?;
    export_table_json_on_conn(&conn, Some(&paths.root), opts, dest_path)
}

/// Exports pre-filtered/sorted [`Record`] slices (e.g. from `skra-query::QueryEngine`) to JSON
/// or NDJSON atomically without re-querying SQLite.
///
/// # Errors
/// Returns [`StorageError`] if `dest_path` is unsafe, table/columns are invalid, or I/O fails.
pub fn export_records_json(
    db: &Database,
    opts: &TabularExportOptions,
    records: &[Record],
    dest_path: &Path,
) -> Result<u64, StorageError> {
    let ndjson = matches!(opts.format, ExportFormat::Ndjson);
    let clean_dest = strip_trailing_separators(dest_path);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, Some(db.root_dir()))?;
    let (_table, _all_cols, cols) = db
        .with_reader(|conn| resolve_export_columns(conn, opts.table_id, opts.columns.as_deref()))?;

    fs::create_dir_all(&parent).map_err(|e| StorageError::io(&parent, e))?;
    let staged = parent.join(format!(".skra-json-{}.tmp", Uuid::now_v7()));

    let write_res = (|| -> Result<u64, StorageError> {
        let mut open_opts = OpenOptions::new();
        open_opts.write(true).create_new(true);
        let file = open_opts
            .open(&staged)
            .map_err(|e| StorageError::io(&staged, e))?;
        let mut writer = BufWriter::new(file);

        if !ndjson {
            writer
                .write_all(b"[\n")
                .map_err(|e| StorageError::io(&staged, e))?;
        }

        let mut exported = 0u64;
        let mut row_vals: Vec<CellValue> = Vec::with_capacity(cols.len());
        for rec in records {
            row_vals.clear();
            for col in &cols {
                row_vals.push(rec.values.get(&col.id).cloned().unwrap_or(CellValue::Null));
            }
            write_json_row(&mut writer, &staged, &cols, &row_vals, ndjson, exported)?;
            exported += 1;
        }

        finish_json_writer(writer, &staged, ndjson, exported)?;
        Ok(exported)
    })();

    finalize_staged_json(
        write_res,
        &staged,
        &target_dest,
        &parent,
        Some(db.root_dir()),
    )
}

fn export_table_json_on_conn(
    conn: &Connection,
    protected_bundle_root: Option<&Path>,
    opts: &TabularExportOptions,
    dest_path: &Path,
) -> Result<u64, StorageError> {
    let ndjson = matches!(opts.format, ExportFormat::Ndjson);
    let clean_dest = strip_trailing_separators(dest_path);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, protected_bundle_root)?;
    let plan = prepare_streaming_export_plan(
        conn,
        opts.table_id,
        opts.columns.as_deref(),
        &opts.sorts,
        opts.include_deleted,
    )?;

    fs::create_dir_all(&parent).map_err(|e| StorageError::io(&parent, e))?;
    let staged = parent.join(format!(".skra-json-{}.tmp", Uuid::now_v7()));

    let write_res = (|| -> Result<u64, StorageError> {
        let mut open_opts = OpenOptions::new();
        open_opts.write(true).create_new(true);
        let file = open_opts
            .open(&staged)
            .map_err(|e| StorageError::io(&staged, e))?;
        let mut writer = BufWriter::new(file);

        if !ndjson {
            writer
                .write_all(b"[\n")
                .map_err(|e| StorageError::io(&staged, e))?;
        }

        let mut row_idx = 0u64;
        let exported = stream_export_plan(conn, &plan, |cells| {
            write_json_row(
                &mut writer,
                &staged,
                &plan.export_cols,
                cells,
                ndjson,
                row_idx,
            )?;
            row_idx = row_idx.saturating_add(1);
            Ok(())
        })?;

        finish_json_writer(writer, &staged, ndjson, exported)?;
        Ok(exported)
    })();

    finalize_staged_json(
        write_res,
        &staged,
        &target_dest,
        &parent,
        protected_bundle_root,
    )
}

fn write_json_row<W: Write>(
    writer: &mut W,
    staged: &Path,
    cols: &[ColumnDef],
    cells: &[CellValue],
    ndjson: bool,
    row_idx: u64,
) -> Result<(), StorageError> {
    let mut obj = JsonMap::with_capacity(cols.len());
    for (col, val) in cols.iter().zip(cells.iter()) {
        obj.insert(col.api_name.as_str().to_owned(), cell_to_export_json(val));
    }
    let line = serde_json::to_string(&JsonValue::Object(obj))?;
    if ndjson {
        writer
            .write_all(line.as_bytes())
            .map_err(|e| StorageError::io(staged, e))?;
        writer
            .write_all(b"\n")
            .map_err(|e| StorageError::io(staged, e))?;
    } else {
        if row_idx > 0 {
            writer
                .write_all(b",\n")
                .map_err(|e| StorageError::io(staged, e))?;
        }
        writer
            .write_all(b"  ")
            .map_err(|e| StorageError::io(staged, e))?;
        writer
            .write_all(line.as_bytes())
            .map_err(|e| StorageError::io(staged, e))?;
    }
    Ok(())
}

fn finish_json_writer(
    mut writer: BufWriter<fs::File>,
    staged: &Path,
    ndjson: bool,
    exported: u64,
) -> Result<(), StorageError> {
    if !ndjson {
        if exported > 0 {
            writer
                .write_all(b"\n]\n")
                .map_err(|e| StorageError::io(staged, e))?;
        } else {
            writer
                .write_all(b"]\n")
                .map_err(|e| StorageError::io(staged, e))?;
        }
    }
    let inner = writer
        .into_inner()
        .map_err(|e| StorageError::io(staged, e.into_error()))?;
    inner.sync_all().map_err(|e| StorageError::io(staged, e))?;
    Ok(())
}

fn finalize_staged_json(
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

#[derive(Default)]
struct JsonTableBuilder {
    headers: Vec<String>,
    header_index: HashMap<String, usize>,
    rows: Vec<Vec<String>>,
    total_bytes: usize,
}

impl JsonTableBuilder {
    fn push_object(&mut self, map: JsonMap<String, JsonValue>) -> Result<(), StorageError> {
        if self.rows.len() >= MAX_IMPORT_ROWS {
            return Err(StorageError::InvalidState {
                code: "import_row_limit_exceeded",
            });
        }
        for key in map.keys() {
            if !self.header_index.contains_key(key) {
                if self.headers.len() >= MAX_IMPORT_COLS {
                    return Err(StorageError::InvalidState {
                        code: "import_column_limit_exceeded",
                    });
                }
                self.header_index.insert(key.clone(), self.headers.len());
                self.headers.push(key.clone());
            }
        }
        let width = self.headers.len();
        let next_rows = self.rows.len().saturating_add(1);
        if next_rows.saturating_mul(width) > MAX_IMPORT_TOTAL_CELLS {
            return Err(StorageError::InvalidState {
                code: "import_cell_limit_exceeded",
            });
        }
        let mut row = vec![String::new(); width];
        for (k, v) in map {
            if let Some(&col_idx) = self.header_index.get(&k) {
                let s = json_value_to_cell_string(&v)?;
                if s.len() > MAX_IMPORT_CELL_BYTES {
                    return Err(StorageError::InvalidState {
                        code: "import_cell_too_large",
                    });
                }
                self.total_bytes = self.total_bytes.saturating_add(s.len());
                if self.total_bytes > MAX_IMPORT_TOTAL_BYTES {
                    return Err(StorageError::InvalidState {
                        code: "import_memory_limit_exceeded",
                    });
                }
                row[col_idx] = s;
            }
        }
        self.rows.push(row);
        Ok(())
    }

    fn finish(mut self, has_bom: bool) -> Result<DetectedTabularData, StorageError> {
        let width = self.headers.len();
        if self.rows.len().saturating_mul(width) > MAX_IMPORT_TOTAL_CELLS {
            return Err(StorageError::InvalidState {
                code: "import_cell_limit_exceeded",
            });
        }
        for row in &mut self.rows {
            if row.len() < width {
                row.resize(width, String::new());
            }
        }
        Ok(DetectedTabularData {
            detected_encoding: "utf-8".to_owned(),
            has_bom,
            detected_delimiter: None,
            available_sheets: Vec::new(),
            selected_sheet: None,
            headers: self.headers,
            rows: self.rows,
        })
    }
}

struct JsonArrayStreamState<'a> {
    builder: &'a mut JsonTableBuilder,
    row_limit: Option<usize>,
    reached_limit: bool,
    fatal_err: Option<StorageError>,
    err_path: &'a Path,
}

impl<'de> DeserializeSeed<'de> for &mut JsonArrayStreamState<'_> {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for &mut JsonArrayStreamState<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON array of objects")
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        if self.row_limit == Some(0) {
            self.reached_limit = true;
            return Err(A::Error::custom("skra_preview_limit"));
        }
        let mut idx = 0usize;
        while let Some(item) = seq.next_element::<JsonValue>()? {
            let JsonValue::Object(map) = item else {
                self.fatal_err = Some(StorageError::io(
                    self.err_path,
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("array element {idx} is not a JSON object"),
                    ),
                ));
                return Err(A::Error::custom("non-object array element"));
            };
            if let Err(err) = self.builder.push_object(map) {
                self.fatal_err = Some(err);
                return Err(A::Error::custom("import limit exceeded"));
            }
            idx = idx.saturating_add(1);
            if let Some(lim) = self.row_limit
                && self.builder.rows.len() >= lim
            {
                self.reached_limit = true;
                return Err(A::Error::custom("skra_preview_limit"));
            }
        }
        Ok(())
    }
}

struct CountingReader<R> {
    inner: R,
    bytes_read: u64,
    max_bytes: u64,
    exceeded: bool,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes_read = self
            .bytes_read
            .saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        if self.bytes_read > self.max_bytes {
            self.exceeded = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                "import file too large",
            ));
        }
        Ok(n)
    }
}

/// Streams a JSON array (`ndjson = false`) or NDJSON (`ndjson = true`) file from disk via
/// `BufReader<File>`, stopping immediately after `row_limit` records without buffering the
/// entire file into RAM.
pub(crate) fn read_json_path_bounded(
    path: &Path,
    ndjson: bool,
    row_limit: Option<usize>,
) -> Result<DetectedTabularData, StorageError> {
    let file = open_regular_file_nofollow(path)?;
    let meta = file.metadata().map_err(|e| StorageError::io(path, e))?;
    if meta.len() > MAX_IMPORT_FILE_BYTES {
        return Err(StorageError::InvalidState {
            code: "import_file_too_large",
        });
    }
    let reader = BufReader::new(file.take(MAX_IMPORT_FILE_BYTES.saturating_add(1)));
    if ndjson {
        stream_ndjson_reader(reader, path, row_limit)
    } else {
        stream_json_array_reader(reader, path, row_limit)
    }
}

/// Parses a JSON array of objects (`ndjson = false`) or newline-delimited JSON objects
/// (`ndjson = true`) into bounded [`DetectedTabularData`].
///
/// # Errors
/// Returns [`StorageError`] if byte/row/column/cell/memory limits are exceeded, UTF-8 decoding
/// fails, or any record is not a JSON object.
pub fn read_json_bytes(bytes: &[u8], ndjson: bool) -> Result<DetectedTabularData, StorageError> {
    read_json_bytes_bounded(bytes, ndjson, None)
}

/// Bounded variant of [`read_json_bytes`] stopping object collection once `row_limit` records
/// have been parsed (used by preview).
pub(crate) fn read_json_bytes_bounded(
    bytes: &[u8],
    ndjson: bool,
    row_limit: Option<usize>,
) -> Result<DetectedTabularData, StorageError> {
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_IMPORT_FILE_BYTES {
        return Err(StorageError::InvalidState {
            code: "import_file_too_large",
        });
    }
    let cursor = Cursor::new(bytes);
    if ndjson {
        stream_ndjson_reader(cursor, Path::new("<ndjson>"), row_limit)
    } else {
        stream_json_array_reader(cursor, Path::new("<json>"), row_limit)
    }
}

fn stream_ndjson_reader<R: BufRead>(
    mut reader: R,
    err_path: &Path,
    row_limit: Option<usize>,
) -> Result<DetectedTabularData, StorageError> {
    let mut builder = JsonTableBuilder::default();
    let mut line_buf = Vec::new();
    let mut bytes_read = 0u64;
    let mut line_idx = 0usize;
    let mut has_bom = false;

    loop {
        line_buf.clear();
        let n = reader
            .read_until(b'\n', &mut line_buf)
            .map_err(|e| StorageError::io(err_path, e))?;
        if n == 0 {
            break;
        }
        bytes_read = bytes_read.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        if bytes_read > MAX_IMPORT_FILE_BYTES {
            return Err(StorageError::InvalidState {
                code: "import_file_too_large",
            });
        }
        let slice = if line_idx == 0 {
            if let Some(rest) = line_buf.strip_prefix(UTF8_BOM) {
                has_bom = true;
                rest
            } else {
                line_buf.as_slice()
            }
        } else {
            line_buf.as_slice()
        };
        line_idx = line_idx.saturating_add(1);

        let line = std::str::from_utf8(slice).map_err(|e| {
            StorageError::io(
                err_path,
                std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()),
            )
        })?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: JsonValue = serde_json::from_str(trimmed)?;
        let JsonValue::Object(map) = val else {
            return Err(StorageError::io(
                err_path,
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("line {line_idx} is not a JSON object"),
                ),
            ));
        };
        builder.push_object(map)?;
        if let Some(lim) = row_limit
            && builder.rows.len() >= lim
        {
            break;
        }
    }

    builder.finish(has_bom)
}

fn stream_json_array_reader<R: Read>(
    mut reader: R,
    err_path: &Path,
    row_limit: Option<usize>,
) -> Result<DetectedTabularData, StorageError> {
    let mut prefix = [0u8; 3];
    let mut prefix_len = 0usize;
    while prefix_len < 3 {
        let n = reader
            .read(&mut prefix[prefix_len..])
            .map_err(|e| StorageError::io(err_path, e))?;
        if n == 0 {
            break;
        }
        prefix_len += n;
    }

    let (has_bom, initial_bytes): (bool, &[u8]) = if prefix_len == 3 && prefix == *UTF8_BOM {
        (true, &[])
    } else {
        (false, &prefix[..prefix_len])
    };

    // Skip leading ASCII whitespace so empty / whitespace-only files return an empty dataset.
    let mut chained = Cursor::new(initial_bytes.to_vec()).chain(reader);
    let mut first_non_ws: Option<u8> = None;
    let mut scanned = u64::try_from(if has_bom { 3 } else { 0 }).unwrap_or(0);
    let mut one = [0u8; 1];
    loop {
        let n = chained
            .read(&mut one)
            .map_err(|e| StorageError::io(err_path, e))?;
        if n == 0 {
            break;
        }
        scanned = scanned.saturating_add(1);
        if scanned > MAX_IMPORT_FILE_BYTES {
            return Err(StorageError::InvalidState {
                code: "import_file_too_large",
            });
        }
        if !one[0].is_ascii_whitespace() {
            first_non_ws = Some(one[0]);
            break;
        }
    }

    let Some(first_byte) = first_non_ws else {
        return Ok(DetectedTabularData {
            detected_encoding: "utf-8".to_owned(),
            has_bom,
            detected_delimiter: None,
            available_sheets: Vec::new(),
            selected_sheet: None,
            headers: Vec::new(),
            rows: Vec::new(),
        });
    };

    let mut counting = CountingReader {
        inner: Cursor::new([first_byte]).chain(chained),
        bytes_read: scanned.saturating_sub(1),
        max_bytes: MAX_IMPORT_FILE_BYTES,
        exceeded: false,
    };

    let mut builder = JsonTableBuilder::default();
    let mut state = JsonArrayStreamState {
        builder: &mut builder,
        row_limit,
        reached_limit: false,
        fatal_err: None,
        err_path,
    };
    let mut de = serde_json::Deserializer::from_reader(&mut counting);
    let res = state.deserialize(&mut de);
    let end_res = if res.is_ok() && row_limit.is_none() {
        Some(de.end())
    } else {
        None
    };
    drop(de);
    let reached_limit = state.reached_limit;
    let fatal_err = state.fatal_err.take();

    if reached_limit {
        return builder.finish(has_bom);
    }
    if let Some(err) = fatal_err {
        return Err(err);
    }
    if counting.exceeded {
        return Err(StorageError::InvalidState {
            code: "import_file_too_large",
        });
    }
    if let Err(err) = res {
        if err.is_data() && err.to_string().contains("a JSON array of objects") {
            return Err(StorageError::io(
                err_path,
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "JSON import root must be an array of objects",
                ),
            ));
        }
        return Err(StorageError::Json(err));
    }
    if let Some(Err(err)) = end_res {
        return Err(StorageError::Json(err));
    }
    builder.finish(has_bom)
}

fn cell_to_export_json(val: &CellValue) -> JsonValue {
    match val {
        CellValue::Null => JsonValue::Null,
        CellValue::Text(s) | CellValue::SingleSelect(s) => JsonValue::String(s.clone()),
        CellValue::Integer(n) | CellValue::DateTime(n) | CellValue::Duration(n) => {
            JsonValue::from(*n)
        }
        CellValue::Decimal(d) => JsonValue::String(d.to_string()),
        CellValue::Float(f) => {
            serde_json::Number::from_f64(*f).map_or(JsonValue::Null, JsonValue::Number)
        }
        CellValue::Boolean(b) => JsonValue::Bool(*b),
        CellValue::Date(d) => JsonValue::String(d.to_string()),
        CellValue::MultiSelect(items) => {
            JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
        }
        CellValue::Relation(rid) => JsonValue::String(rid.to_string()),
        CellValue::Attachments(hashes) => JsonValue::Array(
            hashes
                .iter()
                .map(|h| JsonValue::String(BlobHash::to_hex(h)))
                .collect(),
        ),
        CellValue::Json(v) => v.clone(),
    }
}

fn json_value_to_cell_string(val: &JsonValue) -> Result<String, StorageError> {
    Ok(match val {
        JsonValue::Null => String::new(),
        JsonValue::String(s) => s.clone(),
        JsonValue::Bool(b) => b.to_string(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::Array(_) | JsonValue::Object(_) => serde_json::to_string(val)?,
    })
}
