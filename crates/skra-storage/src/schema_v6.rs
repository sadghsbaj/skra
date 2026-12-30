//! Engine Format v6 schema extensions (`api_name` on v5 objects, device-local
//! `_skra_idempotency`, `_skra_audit_log`, `_skra_change_feed`, and caller-tagged
//! `_skra_undo_log`), atomic v5 -> v6 migration, verification, and bounded operational helpers.

use std::collections::HashSet;
use std::fmt::Write as _;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params};
use skra_model::{
    AuditEntry, AuditOutcome, CallerKind, ChangeEvent, ColumnId, HlcTimestamp, MigrationId,
    MigrationRecord, NodeId, RecordId, SchemaVersion, SyncOp, SyncOpKind, TableId, TxId,
};
use uuid::Uuid;

use crate::catalog::{self, now_ms};
use crate::error::StorageError;
use crate::verify::{VerificationReport, VerifyIssue};

/// Required system tables introduced in Engine Format v6 (all device-local, non-synced).
pub(crate) const V6_REQUIRED_TABLES: &[&str] =
    &["_skra_idempotency", "_skra_audit_log", "_skra_change_feed"];

/// Hard cap on retained `_skra_idempotency` rows per database.
pub const MAX_IDEMPOTENCY_ROWS: i64 = 10_000;
/// Maximum response JSON size stored in `_skra_idempotency` (256 KiB).
pub const MAX_CACHED_RESPONSE_BYTES: usize = 256 * 1024;
/// Default idempotency entry TTL (24 hours in ms).
pub const DEFAULT_IDEMPOTENCY_TTL_MS: i64 = 86_400_000;
/// Hard cap on retained `_skra_audit_log` rows per database.
pub const MAX_AUDIT_LOG_ROWS: i64 = 50_000;
/// Maximum UTF-8 byte length of `_skra_audit_log.summary_json` (4 KiB).
pub const MAX_AUDIT_SUMMARY_BYTES: usize = 4_096;
/// Hard cap on retained `_skra_change_feed` rows per database.
pub const MAX_CHANGE_FEED_ROWS: i64 = 200_000;

/// Creates all Engine Format v6 tables, columns, and indexes idempotently.
pub(crate) fn create_v6_tables(conn: &Connection) -> Result<(), StorageError> {
    add_column_if_missing(conn, "_skra_views", "api_name", "TEXT")?;
    add_column_if_missing(conn, "_skra_dashboards", "api_name", "TEXT")?;
    add_column_if_missing(conn, "_skra_import_profiles", "api_name", "TEXT")?;
    add_column_if_missing(
        conn,
        "_skra_undo_log",
        "caller_kind",
        "TEXT NOT NULL DEFAULT 'manual_ui'",
    )?;
    add_column_if_missing(
        conn,
        "_skra_undo_log",
        "caller_id",
        "TEXT NOT NULL DEFAULT 'local'",
    )?;

    conn.execute_batch(
        r"
        CREATE UNIQUE INDEX IF NOT EXISTS idx_skra_views_table_api_name
            ON _skra_views(table_id, lower(api_name))
            WHERE api_name IS NOT NULL;

        CREATE UNIQUE INDEX IF NOT EXISTS idx_skra_dashboards_api_name
            ON _skra_dashboards(lower(api_name))
            WHERE api_name IS NOT NULL;

        CREATE UNIQUE INDEX IF NOT EXISTS idx_skra_import_profiles_table_api_name
            ON _skra_import_profiles(table_id, lower(api_name))
            WHERE api_name IS NOT NULL;

        CREATE TABLE IF NOT EXISTS _skra_idempotency (
            scope_key       TEXT NOT NULL,
            idempotency_key TEXT NOT NULL,
            action_id       TEXT NOT NULL,
            request_hash    BLOB NOT NULL CHECK(length(request_hash) = 32),
            response_json   TEXT NOT NULL,
            created_at      INTEGER NOT NULL,
            expires_at      INTEGER NOT NULL,
            PRIMARY KEY (scope_key, idempotency_key)
        ) STRICT;

        CREATE INDEX IF NOT EXISTS idx_skra_idempotency_expires
            ON _skra_idempotency(expires_at);

        CREATE TABLE IF NOT EXISTS _skra_audit_log (
            audit_seq     INTEGER PRIMARY KEY AUTOINCREMENT,
            event_id      BLOB NOT NULL UNIQUE CHECK(length(event_id) = 16),
            occurred_at   INTEGER NOT NULL,
            caller_kind   TEXT NOT NULL CHECK(caller_kind IN (
                'manual_ui', 'cli', 'mcp_ai', 'http_api', 'android_intent', 'script'
            )),
            caller_id     TEXT NOT NULL,
            action_kind   TEXT NOT NULL,
            target_table  BLOB NULL CHECK(target_table IS NULL OR length(target_table) = 16),
            affected_rows INTEGER NOT NULL CHECK(affected_rows >= 0),
            tx_id         BLOB NULL CHECK(tx_id IS NULL OR length(tx_id) = 16),
            outcome       TEXT NOT NULL CHECK(outcome IN (
                'ok', 'denied', 'rolled_back', 'approval_required', 'circuit_tripped'
            )),
            summary_json  TEXT NOT NULL
        ) STRICT;

        CREATE INDEX IF NOT EXISTS idx_skra_audit_occurred
            ON _skra_audit_log(occurred_at DESC, audit_seq DESC);

        CREATE TABLE IF NOT EXISTS _skra_change_feed (
            change_seq     INTEGER PRIMARY KEY AUTOINCREMENT,
            hlc_phys_ms    INTEGER NOT NULL,
            hlc_counter    INTEGER NOT NULL,
            hlc_node_id    TEXT NOT NULL,
            schema_version INTEGER NOT NULL,
            op_kind        TEXT NOT NULL,
            target_table   BLOB NULL CHECK(target_table IS NULL OR length(target_table) = 16),
            target_record  BLOB NULL CHECK(target_record IS NULL OR length(target_record) = 16),
            target_column  BLOB NULL CHECK(target_column IS NULL OR length(target_column) = 16),
            occurred_at    INTEGER NOT NULL
        ) STRICT;

        CREATE INDEX IF NOT EXISTS idx_skra_change_feed_table
            ON _skra_change_feed(target_table, change_seq);
        ",
    )?;
    Ok(())
}

/// Idempotent transactional migration from Engine Format v5 to v6.
pub(crate) fn migrate_v5_to_v6(conn: &Connection) -> Result<(), StorageError> {
    create_v6_tables(conn)
}

/// Ensures v6 tables and columns exist on opened v6+ databases.
pub(crate) fn ensure_v6_tables(conn: &Connection) -> Result<(), StorageError> {
    let user_version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if user_version >= 6 {
        create_v6_tables(conn)?;
    }
    Ok(())
}

/// Returns `true` when table `table_name` exists in `sqlite_master`.
pub(crate) fn table_exists(conn: &Connection, table_name: &str) -> Result<bool, StorageError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![table_name],
        |r| r.get(0),
    )?;
    Ok(exists)
}

/// Returns `true` when column `col_name` exists on `table_name`.
pub(crate) fn column_exists(
    conn: &Connection,
    table_name: &str,
    col_name: &str,
) -> Result<bool, StorageError> {
    if !table_exists(conn, table_name)? {
        return Ok(false);
    }
    let sql = format!("PRAGMA table_info(\"{table_name}\")");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name == col_name {
            return Ok(true);
        }
    }
    Ok(false)
}

fn add_column_if_missing(
    conn: &Connection,
    table_name: &str,
    col_name: &str,
    col_ddl: &str,
) -> Result<(), StorageError> {
    if table_exists(conn, table_name)? && !column_exists(conn, table_name, col_name)? {
        let sql = format!("ALTER TABLE \"{table_name}\" ADD COLUMN \"{col_name}\" {col_ddl}");
        conn.execute(&sql, [])?;
    }
    Ok(())
}

/// Verifies Engine Format v6 schema invariants during `skra verify`.
pub(crate) fn verify_v6_tables(
    conn: &Connection,
    user_version: i32,
    sqlite_tables: &HashSet<String>,
    report: &mut VerificationReport,
) -> Result<(), StorageError> {
    if user_version < 6 {
        return Ok(());
    }
    for req in V6_REQUIRED_TABLES {
        if !sqlite_tables.contains(*req) {
            report.issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!("engine v6+ database missing required system table `{req}`"),
            });
        }
    }
    for (tbl, col) in [
        ("_skra_views", "api_name"),
        ("_skra_dashboards", "api_name"),
        ("_skra_import_profiles", "api_name"),
        ("_skra_undo_log", "caller_kind"),
        ("_skra_undo_log", "caller_id"),
    ] {
        if !column_exists(conn, tbl, col)? {
            report.issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!("engine v6+ table `{tbl}` missing required column `{col}`"),
            });
        }
    }
    if !report.issues.is_empty() {
        report.ok = false;
    }
    Ok(())
}

/// Truncates `input` safely on a UTF-8 character boundary to at most `max_bytes`.
#[must_use]
pub fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    let mut end: usize = 0;
    for ch in input.chars() {
        let next = end.saturating_add(ch.len_utf8());
        if next > max_bytes {
            break;
        }
        end = next;
    }
    input[..end].to_owned()
}

/// Looks up an active (non-expired) idempotency record inside the current transaction.
///
/// - Returns `Ok(Some(response_json))` if an active entry exists with matching `request_hash`.
/// - Returns `Err(StorageError::IdempotencyConflict)` if an active entry exists with a DIFFERENT hash.
/// - Returns `Ok(None)` if missing or expired.
pub(crate) fn lookup_idempotency(
    conn: &Connection,
    scope_key: &str,
    idempotency_key: &str,
    incoming_hash: &[u8; 32],
    now: i64,
) -> Result<Option<String>, StorageError> {
    if !table_exists(conn, "_skra_idempotency")? {
        return Ok(None);
    }
    let row: Option<(Vec<u8>, String, i64)> = conn
        .query_row(
            "SELECT request_hash, response_json, expires_at
             FROM _skra_idempotency
             WHERE scope_key = ?1 AND idempotency_key = ?2",
            params![scope_key, idempotency_key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((stored_hash, response_json, expires_at)) = row else {
        return Ok(None);
    };
    if expires_at <= now {
        return Ok(None);
    }
    if stored_hash.as_slice() != incoming_hash.as_slice() {
        return Err(StorageError::IdempotencyConflict {
            key: idempotency_key.to_owned(),
        });
    }
    Ok(Some(response_json))
}

/// Persists a committed idempotency response inside the current transaction and enforces
/// bounded retention (`MAX_IDEMPOTENCY_ROWS` and `MAX_CACHED_RESPONSE_BYTES`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn store_idempotency(
    conn: &Connection,
    scope_key: &str,
    idempotency_key: &str,
    action_id: &str,
    request_hash: &[u8; 32],
    response_json: &str,
    now: i64,
    ttl_ms: i64,
) -> Result<bool, StorageError> {
    if !table_exists(conn, "_skra_idempotency")? {
        return Ok(false);
    }
    if response_json.len() > MAX_CACHED_RESPONSE_BYTES {
        return Ok(false);
    }
    let bounded_ttl = ttl_ms.clamp(3_600_000, 7 * 86_400_000);
    let expires_at = now.saturating_add(bounded_ttl);

    // Opportunistic bounded pruning of expired rows.
    conn.execute(
        "DELETE FROM _skra_idempotency
         WHERE rowid IN (
             SELECT rowid FROM _skra_idempotency WHERE expires_at <= ?1 LIMIT 256
         )",
        params![now],
    )?;

    conn.execute(
        "INSERT OR REPLACE INTO _skra_idempotency(
            scope_key, idempotency_key, action_id, request_hash, response_json, created_at, expires_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            scope_key,
            idempotency_key,
            action_id,
            request_hash.as_slice(),
            response_json,
            now,
            expires_at,
        ],
    )?;

    let count: i64 = conn.query_row("SELECT COUNT(*) FROM _skra_idempotency", [], |r| r.get(0))?;
    if count > MAX_IDEMPOTENCY_ROWS {
        let excess = count.saturating_sub(MAX_IDEMPOTENCY_ROWS);
        conn.execute(
            "DELETE FROM _skra_idempotency
             WHERE rowid IN (
                 SELECT rowid FROM _skra_idempotency ORDER BY created_at ASC LIMIT ?1
             )",
            params![excess],
        )?;
    }
    Ok(true)
}

/// Appends one entry to `_skra_audit_log` inside the current connection/transaction with
/// bounded UTF-8 summary truncation and retention pruning (`MAX_AUDIT_LOG_ROWS`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_audit_entry(
    conn: &Connection,
    caller_kind: CallerKind,
    caller_id: &str,
    action_kind: &str,
    target_table: Option<TableId>,
    affected_rows: u64,
    tx_id: Option<TxId>,
    outcome: AuditOutcome,
    summary_json: &str,
) -> Result<i64, StorageError> {
    if !table_exists(conn, "_skra_audit_log")? {
        return Ok(0);
    }
    let event_uuid = Uuid::now_v7();
    let ts = now_ms();
    let safe_caller_id = truncate_utf8_bytes(caller_id, 128);
    let safe_action = truncate_utf8_bytes(action_kind, 128);
    let safe_summary = truncate_utf8_bytes(summary_json, MAX_AUDIT_SUMMARY_BYTES);
    let affected_i64 = i64::try_from(affected_rows).unwrap_or(i64::MAX);

    conn.execute(
        "INSERT INTO _skra_audit_log(
            event_id, occurred_at, caller_kind, caller_id, action_kind,
            target_table, affected_rows, tx_id, outcome, summary_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            event_uuid.as_bytes().as_slice(),
            ts,
            caller_kind.as_tag(),
            safe_caller_id,
            safe_action,
            target_table.map(|id| id.as_bytes().to_vec()),
            affected_i64,
            tx_id.map(|id| id.as_bytes().to_vec()),
            outcome.as_tag(),
            safe_summary,
        ],
    )?;
    let seq = conn.last_insert_rowid();

    let count: i64 = conn.query_row("SELECT COUNT(*) FROM _skra_audit_log", [], |r| r.get(0))?;
    if count > MAX_AUDIT_LOG_ROWS {
        let excess = count.saturating_sub(MAX_AUDIT_LOG_ROWS);
        conn.execute(
            "DELETE FROM _skra_audit_log
             WHERE audit_seq IN (
                 SELECT audit_seq FROM _skra_audit_log ORDER BY audit_seq ASC LIMIT ?1
             )",
            params![excess],
        )?;
    }
    Ok(seq)
}

/// Lists up to `limit` newest entries from `_skra_audit_log` (`audit_seq DESC`).
pub(crate) fn list_audit_log(
    conn: &Connection,
    limit: usize,
) -> Result<Vec<AuditEntry>, StorageError> {
    if !table_exists(conn, "_skra_audit_log")? {
        return Ok(Vec::new());
    }
    let lim = i64::try_from(limit.clamp(1, 500)).unwrap_or(500);
    let mut stmt = conn.prepare(
        "SELECT audit_seq, event_id, occurred_at, caller_kind, caller_id, action_kind,
                target_table, affected_rows, tx_id, outcome, summary_json
         FROM _skra_audit_log
         ORDER BY audit_seq DESC
         LIMIT ?1",
    )?;
    let mut rows = stmt.query(params![lim])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let audit_seq: i64 = r.get(0)?;
        let event_b: Vec<u8> = r.get(1)?;
        let event_id = Uuid::from_slice(&event_b)
            .map_err(|_| StorageError::CorruptedCatalog("invalid audit event_id".to_owned()))?
            .to_string();
        let occurred_at: i64 = r.get(2)?;
        let ck_s: String = r.get(3)?;
        let caller_kind = CallerKind::from_tag(&ck_s).ok_or_else(|| {
            StorageError::CorruptedCatalog(format!("unknown audit caller_kind `{ck_s}`"))
        })?;
        let caller_id: String = r.get(4)?;
        let action_kind: String = r.get(5)?;
        let tbl_b: Option<Vec<u8>> = r.get(6)?;
        let target_table = tbl_b.as_deref().map(TableId::from_slice).transpose()?;
        let affected_i64: i64 = r.get(7)?;
        let tx_b: Option<Vec<u8>> = r.get(8)?;
        let tx_id = tx_b.as_deref().map(TxId::from_slice).transpose()?;
        let out_s: String = r.get(9)?;
        let outcome = AuditOutcome::from_tag(&out_s).ok_or_else(|| {
            StorageError::CorruptedCatalog(format!("unknown audit outcome `{out_s}`"))
        })?;
        let summary_json: String = r.get(10)?;
        out.push(AuditEntry {
            audit_seq,
            event_id,
            occurred_at,
            caller_kind,
            caller_id,
            action_kind,
            target_table,
            affected_rows: u64::try_from(affected_i64).unwrap_or(0),
            tx_id,
            outcome,
            summary_json,
        });
    }
    Ok(out)
}

/// Appends one entry to `_skra_change_feed` inside an active write transaction.
pub(crate) fn append_change_event(conn: &Connection, op: &SyncOp) -> Result<(), StorageError> {
    if !table_exists(conn, "_skra_change_feed")? {
        return Ok(());
    }
    let schema_ver = catalog::read_schema_version(conn).unwrap_or(SchemaVersion(0));
    let phys_i64 = i64::try_from(op.hlc.physical_ms).unwrap_or(i64::MAX);
    let cnt_i64 = i64::from(op.hlc.counter);
    let ts = now_ms();
    conn.execute(
        "INSERT INTO _skra_change_feed(
            hlc_phys_ms, hlc_counter, hlc_node_id, schema_version, op_kind,
            target_table, target_record, target_column, occurred_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            phys_i64,
            cnt_i64,
            op.hlc.node_id.as_str(),
            i64::from(schema_ver.0),
            op.kind.as_tag(),
            op.target_table.map(|id| id.as_bytes().to_vec()),
            op.target_record.map(|id| id.as_bytes().to_vec()),
            op.target_column.map(|id| id.as_bytes().to_vec()),
            ts,
        ],
    )?;

    let count: i64 = conn.query_row("SELECT COUNT(*) FROM _skra_change_feed", [], |r| r.get(0))?;
    if count > MAX_CHANGE_FEED_ROWS {
        let excess = count.saturating_sub(MAX_CHANGE_FEED_ROWS);
        conn.execute(
            "DELETE FROM _skra_change_feed
             WHERE change_seq IN (
                 SELECT change_seq FROM _skra_change_feed ORDER BY change_seq ASC LIMIT ?1
             )",
            params![excess],
        )?;
    }
    Ok(())
}

/// Returns the current monotonic change revision (`MAX(change_seq)` or fallback `MAX(op_seq)`).
pub(crate) fn current_change_revision(conn: &Connection) -> Result<u64, StorageError> {
    if table_exists(conn, "_skra_change_feed")? {
        let rev: i64 = conn.query_row(
            "SELECT COALESCE(MAX(change_seq), 0) FROM _skra_change_feed",
            [],
            |r| r.get(0),
        )?;
        return Ok(u64::try_from(rev).unwrap_or(0));
    }
    let rev: i64 = conn.query_row(
        "SELECT COALESCE(MAX(op_seq), 0) FROM _skra_oplog",
        [],
        |r| r.get(0),
    )?;
    Ok(u64::try_from(rev).unwrap_or(0))
}

/// Lists up to `limit` [`ChangeEvent`]s strictly after `after_seq`.
///
/// Pushes `table_filter` directly into the SQL `WHERE` clause (so watchers never stall behind
/// unrelated table mutations) and returns `(events, next_seq, resync_required)` where
/// `resync_required == true` means `after_seq` fell outside the retained sequence window
/// (either compacted below `MIN(change_seq)` or ahead of `MAX(change_seq)` after restore/rebootstrap).
pub(crate) fn list_changes_since(
    conn: &Connection,
    after_seq: u64,
    table_filter: Option<&[TableId]>,
    include_global_events: bool,
    limit: usize,
) -> Result<(Vec<ChangeEvent>, u64, bool), StorageError> {
    if !table_exists(conn, "_skra_change_feed")? {
        return Ok((Vec::new(), after_seq, false));
    }
    let (min_seq, max_seq): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT MIN(change_seq), MAX(change_seq) FROM _skra_change_feed",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let max_u = max_seq.and_then(|v| u64::try_from(v).ok()).unwrap_or(0);
    if after_seq > max_u {
        return Ok((Vec::new(), max_u, true));
    }
    if let Some(min_s) = min_seq {
        let min_u = u64::try_from(min_s).unwrap_or(0);
        if after_seq > 0 && after_seq.saturating_add(1) < min_u {
            return Ok((Vec::new(), max_u, true));
        }
    }

    let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
    let lim = i64::try_from(limit.clamp(1, 500)).unwrap_or(500);
    let mut sql_params: Vec<SqlValue> = vec![SqlValue::Integer(after_i64)];
    let mut where_clause = String::from("change_seq > ?1");

    if let Some(filter) = table_filter {
        if filter.is_empty() {
            if !include_global_events {
                return Ok((Vec::new(), max_u, false));
            }
            where_clause.push_str(" AND target_table IS NULL");
        } else {
            let mut placeholders = Vec::with_capacity(filter.len());
            for tid in filter {
                sql_params.push(SqlValue::Blob(tid.as_bytes().to_vec()));
                placeholders.push(format!("?{}", sql_params.len()));
            }
            let in_expr = format!("target_table IN ({})", placeholders.join(", "));
            if include_global_events {
                let _ = write!(where_clause, " AND ({in_expr} OR target_table IS NULL)");
            } else {
                let _ = write!(where_clause, " AND {in_expr}");
            }
        }
    } else if !include_global_events {
        where_clause.push_str(" AND target_table IS NOT NULL");
    }

    sql_params.push(SqlValue::Integer(lim));
    let lim_idx = sql_params.len();
    let sql = format!(
        "SELECT change_seq, hlc_phys_ms, hlc_counter, hlc_node_id, schema_version,
                op_kind, target_table, target_record, target_column, occurred_at
         FROM _skra_change_feed
         WHERE {where_clause}
         ORDER BY change_seq ASC
         LIMIT ?{lim_idx}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(sql_params.iter()))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let seq_i64: i64 = r.get(0)?;
        let phys_i64: i64 = r.get(1)?;
        let cnt_i64: i64 = r.get(2)?;
        let node_s: String = r.get(3)?;
        let sv_i64: i64 = r.get(4)?;
        let kind_s: String = r.get(5)?;
        let tbl_b: Option<Vec<u8>> = r.get(6)?;
        let rec_b: Option<Vec<u8>> = r.get(7)?;
        let col_b: Option<Vec<u8>> = r.get(8)?;
        let occurred_at: i64 = r.get(9)?;

        let target_table = tbl_b.as_deref().map(TableId::from_slice).transpose()?;
        let target_record = rec_b.as_deref().map(RecordId::from_slice).transpose()?;
        let target_column = col_b.as_deref().map(ColumnId::from_slice).transpose()?;
        let node_id = NodeId::new(node_s).ok_or_else(|| {
            StorageError::CorruptedCatalog("invalid hlc_node_id in _skra_change_feed".to_owned())
        })?;
        let op_kind = SyncOpKind::from_tag(&kind_s).ok_or_else(|| {
            StorageError::CorruptedCatalog(format!("unknown op_kind `{kind_s}` in change_feed"))
        })?;
        out.push(ChangeEvent {
            change_seq: u64::try_from(seq_i64).unwrap_or(0),
            hlc: HlcTimestamp {
                physical_ms: u64::try_from(phys_i64).unwrap_or(0),
                counter: u32::try_from(cnt_i64).unwrap_or(0),
                node_id,
            },
            schema_version: SchemaVersion(u32::try_from(sv_i64).unwrap_or(0)),
            op_kind,
            target_table,
            target_record,
            target_column,
            occurred_at,
        });
    }
    let next_seq = if let Some(last) = out.last() {
        last.change_seq
    } else {
        // No matching events up to current head: advance cursor safely to `max_u` so watchers never stall.
        max_u
    };
    Ok((out, next_seq, false))
}

/// Snapshot row for preserving active `_skra_idempotency` entries across checkpoint rebootstrap.
pub(crate) struct SavedIdempotencyRow {
    scope_key: String,
    idempotency_key: String,
    action_id: String,
    request_hash: Vec<u8>,
    response_json: String,
    created_at: i64,
    expires_at: i64,
}

/// Snapshot row for preserving device-local `_skra_audit_log` across checkpoint rebootstrap.
pub(crate) struct SavedAuditRow {
    event_id: Vec<u8>,
    occurred_at: i64,
    caller_kind: String,
    caller_id: String,
    action_kind: String,
    target_table: Option<Vec<u8>>,
    affected_rows: i64,
    tx_id: Option<Vec<u8>>,
    outcome: String,
    summary_json: String,
}

pub(crate) fn snapshot_active_idempotency(
    conn: &Connection,
) -> Result<Vec<SavedIdempotencyRow>, StorageError> {
    if !table_exists(conn, "_skra_idempotency")? {
        return Ok(Vec::new());
    }
    let now = now_ms();
    let mut stmt = conn.prepare(
        "SELECT scope_key, idempotency_key, action_id, request_hash, response_json, created_at, expires_at
         FROM _skra_idempotency
         WHERE expires_at > ?1",
    )?;
    let mut rows = stmt.query(params![now])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(SavedIdempotencyRow {
            scope_key: r.get(0)?,
            idempotency_key: r.get(1)?,
            action_id: r.get(2)?,
            request_hash: r.get(3)?,
            response_json: r.get(4)?,
            created_at: r.get(5)?,
            expires_at: r.get(6)?,
        });
    }
    Ok(out)
}

pub(crate) fn restore_idempotency_snapshot(
    conn: &Connection,
    rows: &[SavedIdempotencyRow],
) -> Result<(), StorageError> {
    if !table_exists(conn, "_skra_idempotency")? {
        return Ok(());
    }
    for row in rows {
        conn.execute(
            "INSERT OR IGNORE INTO _skra_idempotency(
                scope_key, idempotency_key, action_id, request_hash, response_json, created_at, expires_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                row.scope_key,
                row.idempotency_key,
                row.action_id,
                row.request_hash,
                row.response_json,
                row.created_at,
                row.expires_at,
            ],
        )?;
    }
    Ok(())
}

pub(crate) fn snapshot_audit_log(conn: &Connection) -> Result<Vec<SavedAuditRow>, StorageError> {
    if !table_exists(conn, "_skra_audit_log")? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT event_id, occurred_at, caller_kind, caller_id, action_kind,
                target_table, affected_rows, tx_id, outcome, summary_json
         FROM _skra_audit_log
         ORDER BY audit_seq ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(SavedAuditRow {
            event_id: r.get(0)?,
            occurred_at: r.get(1)?,
            caller_kind: r.get(2)?,
            caller_id: r.get(3)?,
            action_kind: r.get(4)?,
            target_table: r.get(5)?,
            affected_rows: r.get(6)?,
            tx_id: r.get(7)?,
            outcome: r.get(8)?,
            summary_json: r.get(9)?,
        });
    }
    Ok(out)
}

pub(crate) fn restore_audit_snapshot(
    conn: &Connection,
    rows: &[SavedAuditRow],
) -> Result<(), StorageError> {
    if !table_exists(conn, "_skra_audit_log")? {
        return Ok(());
    }
    for row in rows {
        conn.execute(
            "INSERT OR IGNORE INTO _skra_audit_log(
                event_id, occurred_at, caller_kind, caller_id, action_kind,
                target_table, affected_rows, tx_id, outcome, summary_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                row.event_id,
                row.occurred_at,
                row.caller_kind,
                row.caller_id,
                row.action_kind,
                row.target_table,
                row.affected_rows,
                row.tx_id,
                row.outcome,
                row.summary_json,
            ],
        )?;
    }
    Ok(())
}

/// Ensures `_skra_change_feed.change_seq` advances strictly past `old_max_change_seq` after a
/// checkpoint rebootstrap so watchers never experience sequence regression and stale cursors
/// receive `resync_required: true`.
pub(crate) fn advance_change_feed_after_rebootstrap(
    conn: &Connection,
    old_max_change_seq: u64,
    local_node: &NodeId,
) -> Result<(), StorageError> {
    if !table_exists(conn, "_skra_change_feed")? {
        return Ok(());
    }
    conn.execute("DELETE FROM _skra_change_feed", [])?;
    let barrier_seq = i64::try_from(old_max_change_seq.saturating_add(2)).unwrap_or(i64::MAX);
    let sv = catalog::read_schema_version(conn).unwrap_or(SchemaVersion(0));
    let phys_i64 = i64::try_from(
        catalog::get_meta(conn, "last_hlc_phys_ms")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0),
    )
    .unwrap_or(i64::MAX);
    let cnt_i64 = i64::from(
        catalog::get_meta(conn, "last_hlc_counter")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0),
    );
    conn.execute(
        "INSERT INTO _skra_change_feed(
            change_seq, hlc_phys_ms, hlc_counter, hlc_node_id, schema_version,
            op_kind, target_table, target_record, target_column, occurred_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL, ?7)",
        params![
            barrier_seq,
            phys_i64,
            cnt_i64,
            local_node.as_str(),
            i64::from(sv.0),
            SyncOpKind::SchemaOp.as_tag(),
            now_ms(),
        ],
    )?;
    Ok(())
}

/// Lists all persisted migration records from `_skra_migrations` ordered chronologically.
pub(crate) fn list_migrations(conn: &Connection) -> Result<Vec<MigrationRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT migration_id, kind, schema_version, op_json, impact_json, applied_at
         FROM _skra_migrations
         ORDER BY applied_at ASC, rowid ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let id_b: Vec<u8> = r.get(0)?;
        let kind: String = r.get(1)?;
        let sv_i64: i64 = r.get(2)?;
        let op_json: String = r.get(3)?;
        let impact_json: String = r.get(4)?;
        let applied_at: i64 = r.get(5)?;
        out.push(MigrationRecord {
            migration_id: MigrationId::from_slice(&id_b)?,
            kind,
            schema_version: u32::try_from(sv_i64).unwrap_or(0),
            op_json,
            impact_json,
            applied_at,
        });
    }
    Ok(out)
}
