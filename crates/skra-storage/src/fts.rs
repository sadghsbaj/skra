//! Unified row-granular SQLite FTS5 full-text index (`_skra_fts` + `_skra_fts_map`),
//! synchronized transactionally on every record and schema mutation in O(log N).

use std::collections::BTreeMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params};
use skra_model::{CellValue, ColumnDef, ColumnId, FieldType, FormulaResultType, RecordId, TableId};

use crate::catalog;
use crate::convert::decode_sql_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::records;

/// Physical SQLite FTS5 virtual table name.
pub const FTS_TABLE_NAME: &str = "_skra_fts";

/// Physical SQLite rowid mapping table linking `(table_id, record_id)` to `_skra_fts.rowid`.
pub const FTS_MAP_TABLE_NAME: &str = "_skra_fts_map";

const MAX_INDEXED_JSON_BYTES: usize = 4_096;
const FTS_REBUILD_CHUNK_SIZE: i64 = 1_000;

/// Creates `_skra_fts_map` and `_skra_fts` (engine format v2).
pub(crate) fn create_fts_v2(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        r"
        CREATE TABLE IF NOT EXISTS _skra_fts_map (
            fts_rowid INTEGER PRIMARY KEY AUTOINCREMENT,
            table_id  BLOB NOT NULL CHECK(length(table_id) = 16),
            record_id BLOB NOT NULL CHECK(length(record_id) = 16),
            UNIQUE(table_id, record_id)
        ) STRICT;

        CREATE VIRTUAL TABLE IF NOT EXISTS _skra_fts USING fts5(
            table_tok,
            body,
            tokenize = 'unicode61 remove_diacritics 2',
            prefix = '2 3'
        );
        ",
    )?;
    Ok(())
}

/// Returns the 32-character lowercase hex token uniquely identifying `table_id` inside `_skra_fts`.
#[must_use]
pub fn table_fts_token(table_id: TableId) -> String {
    let phys = table_id.physical_name();
    phys.strip_prefix("t_").unwrap_or(&phys).to_owned()
}

/// Extracts all searchable text fragments for a single record (including resolved Select labels).
#[must_use]
pub(crate) fn extract_searchable_body(
    cols: &[ColumnDef],
    values: &BTreeMap<ColumnId, CellValue>,
) -> String {
    let mut parts: Vec<String> = Vec::new();

    for col in cols {
        if col.archived_at.is_some() || !col.field_type.has_physical_column() {
            continue;
        }
        let Some(val) = values.get(&col.id) else {
            continue;
        };
        match val {
            CellValue::Text(s) if !s.trim().is_empty() => parts.push(s.clone()),
            CellValue::SingleSelect(opt_id) => {
                if let Some(opt) = col
                    .type_config
                    .select_options
                    .iter()
                    .find(|o| &o.id == opt_id)
                {
                    if !opt.label.trim().is_empty() {
                        parts.push(opt.label.clone());
                    }
                } else if !opt_id.trim().is_empty() {
                    parts.push(opt_id.clone());
                }
            }
            CellValue::MultiSelect(opt_ids) => {
                for opt_id in opt_ids {
                    if let Some(opt) = col
                        .type_config
                        .select_options
                        .iter()
                        .find(|o| &o.id == opt_id)
                    {
                        if !opt.label.trim().is_empty() {
                            parts.push(opt.label.clone());
                        }
                    } else if !opt_id.trim().is_empty() {
                        parts.push(opt_id.clone());
                    }
                }
            }
            CellValue::Integer(n) => parts.push(n.to_string()),
            CellValue::Decimal(d) => parts.push(d.to_string()),
            CellValue::Date(d) => parts.push(d.to_string()),
            CellValue::Json(v) => {
                if let Ok(s) = serde_json::to_string(v)
                    && s.len() <= MAX_INDEXED_JSON_BYTES
                {
                    parts.push(s);
                }
            }
            _ => {}
        }
    }

    parts.join(" ")
}

/// Inserts or updates a single active record in `_skra_fts_map` + `_skra_fts` in O(log N).
///
/// If the table is archived or the record is soft-deleted, removes any stale FTS entry.
pub(crate) fn upsert_record_fts(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<(), StorageError> {
    let table = catalog::load_table(tx, table_id)?;
    if table.archived_at.is_some() {
        return delete_record_fts(tx, table_id, record_id);
    }
    let Some(rec) = records::get_record(tx, table_id, record_id, false)? else {
        return delete_record_fts(tx, table_id, record_id);
    };
    let cols: Vec<ColumnDef> = catalog::load_table_columns(tx, table_id)?
        .into_iter()
        .filter(|c| c.archived_at.is_none() && c.field_type.has_physical_column())
        .collect();

    let table_tok = table_fts_token(table_id);
    let body = extract_searchable_body(&cols, &rec.values);

    let existing_rowid: Option<i64> = tx
        .query_row(
            "SELECT fts_rowid FROM _skra_fts_map WHERE table_id = ?1 AND record_id = ?2",
            params![
                table_id.as_bytes().as_slice(),
                record_id.as_bytes().as_slice()
            ],
            |r| r.get(0),
        )
        .optional()?;

    if let Some(rowid) = existing_rowid {
        tx.execute("DELETE FROM _skra_fts WHERE rowid = ?1", params![rowid])?;
        tx.execute(
            "INSERT INTO _skra_fts(rowid, table_tok, body) VALUES (?1, ?2, ?3)",
            params![rowid, table_tok, body],
        )?;
    } else {
        tx.execute(
            "INSERT INTO _skra_fts_map(table_id, record_id) VALUES (?1, ?2)",
            params![
                table_id.as_bytes().as_slice(),
                record_id.as_bytes().as_slice()
            ],
        )?;
        let rowid = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO _skra_fts(rowid, table_tok, body) VALUES (?1, ?2, ?3)",
            params![rowid, table_tok, body],
        )?;
    }
    Ok(())
}

/// Removes a single record from `_skra_fts` and `_skra_fts_map` in O(log N).
pub(crate) fn delete_record_fts(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<(), StorageError> {
    let existing_rowid: Option<i64> = tx
        .query_row(
            "SELECT fts_rowid FROM _skra_fts_map WHERE table_id = ?1 AND record_id = ?2",
            params![
                table_id.as_bytes().as_slice(),
                record_id.as_bytes().as_slice()
            ],
            |r| r.get(0),
        )
        .optional()?;

    if let Some(rowid) = existing_rowid {
        tx.execute("DELETE FROM _skra_fts WHERE rowid = ?1", params![rowid])?;
        tx.execute(
            "DELETE FROM _skra_fts_map WHERE fts_rowid = ?1",
            params![rowid],
        )?;
    }
    Ok(())
}

/// Removes all FTS entries belonging to `table_id`.
pub(crate) fn delete_table_fts(tx: &Connection, table_id: TableId) -> Result<(), StorageError> {
    tx.execute(
        "DELETE FROM _skra_fts
         WHERE rowid IN (SELECT fts_rowid FROM _skra_fts_map WHERE table_id = ?1)",
        params![table_id.as_bytes().as_slice()],
    )?;
    tx.execute(
        "DELETE FROM _skra_fts_map WHERE table_id = ?1",
        params![table_id.as_bytes().as_slice()],
    )?;
    Ok(())
}

fn is_searchable_column(col: &ColumnDef) -> bool {
    if col.archived_at.is_some() || !col.field_type.has_physical_column() {
        return false;
    }
    match col.field_type {
        FieldType::Text
        | FieldType::SingleSelect
        | FieldType::MultiSelect
        | FieldType::Integer
        | FieldType::Decimal
        | FieldType::Date
        | FieldType::Json => true,
        FieldType::Formula => col.type_config.formula.as_ref().is_some_and(|f| {
            !f.volatile
                && matches!(
                    f.result_type,
                    FormulaResultType::Text
                        | FormulaResultType::Integer
                        | FormulaResultType::Decimal
                        | FormulaResultType::Date
                        | FormulaResultType::Json
                )
        }),
        _ => false,
    }
}

/// Rebuilds all FTS entries for `table_id` (deletes all if archived, else streams active records
/// in keyset-paginated chunks selecting only `_id` and searchable columns).
pub(crate) fn rebuild_table_fts(tx: &Connection, table_id: TableId) -> Result<(), StorageError> {
    delete_table_fts(tx, table_id)?;
    let table = catalog::load_table(tx, table_id)?;
    if table.archived_at.is_some() {
        return Ok(());
    }
    let searchable_cols: Vec<ColumnDef> = catalog::load_table_columns(tx, table_id)?
        .into_iter()
        .filter(is_searchable_column)
        .collect();
    let table_tok = table_fts_token(table_id);
    let tbl_q = quote_ident(&table.physical_name);

    let mut select_cols = vec!["_id".to_owned()];
    for col in &searchable_cols {
        select_cols.push(quote_ident(&col.physical_name));
    }
    let select_list = select_cols.join(", ");
    let first_sql = format!(
        "SELECT {select_list} FROM {tbl_q} WHERE _deleted_at IS NULL ORDER BY _id ASC LIMIT ?1"
    );
    let next_sql = format!(
        "SELECT {select_list} FROM {tbl_q} WHERE _deleted_at IS NULL AND _id > ?1 ORDER BY _id ASC LIMIT ?2"
    );

    let mut ins_map =
        tx.prepare("INSERT INTO _skra_fts_map(table_id, record_id) VALUES (?1, ?2)")?;
    let mut ins_fts =
        tx.prepare("INSERT INTO _skra_fts(rowid, table_tok, body) VALUES (?1, ?2, ?3)")?;
    let mut first_stmt = tx.prepare(&first_sql)?;
    let mut next_stmt = tx.prepare(&next_sql)?;

    let mut last_id: Option<Vec<u8>> = None;
    loop {
        let mut batch: Vec<(Vec<u8>, String)> = Vec::new();
        {
            let mut rows = match &last_id {
                None => first_stmt.query(params![FTS_REBUILD_CHUNK_SIZE])?,
                Some(cursor) => {
                    next_stmt.query(params![cursor.as_slice(), FTS_REBUILD_CHUNK_SIZE])?
                }
            };
            while let Some(r) = rows.next()? {
                let id_bytes: Vec<u8> = r.get(0)?;
                let mut values = BTreeMap::new();
                for (idx, col) in searchable_cols.iter().enumerate() {
                    let sql_val: SqlValue = r.get(idx + 1)?;
                    let decoded = decode_sql_value(sql_val, col.field_type, &col.type_config)?;
                    values.insert(col.id, decoded);
                }
                let body = extract_searchable_body(&searchable_cols, &values);
                batch.push((id_bytes, body));
            }
        }
        if batch.is_empty() {
            break;
        }
        let batch_len = batch.len();
        if let Some((last, _)) = batch.last() {
            last_id = Some(last.clone());
        }
        for (id_bytes, body) in &batch {
            ins_map.execute(params![table_id.as_bytes().as_slice(), id_bytes.as_slice()])?;
            let rowid = tx.last_insert_rowid();
            ins_fts.execute(params![rowid, &table_tok, body])?;
        }
        if i64::try_from(batch_len).unwrap_or(0) < FTS_REBUILD_CHUNK_SIZE {
            break;
        }
    }
    Ok(())
}

/// Rebuilds the entire FTS5 index across all active tables (used during v1 -> v2 migration).
pub(crate) fn rebuild_all_fts(tx: &Connection) -> Result<(), StorageError> {
    tx.execute("DELETE FROM _skra_fts", [])?;
    tx.execute("DELETE FROM _skra_fts_map", [])?;
    let tables = catalog::load_all_tables(tx)?;
    for tbl in tables.into_iter().filter(|t| t.archived_at.is_none()) {
        rebuild_table_fts(tx, tbl.id)?;
    }
    Ok(())
}
