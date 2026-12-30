//! System catalog (`_skra_*`) DDL v1, metadata helpers, catalog loading, and HLC clocking.

use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use skra_model::{
    ApiName, CatalogSnapshot, CellIssue, CellValue, ColumnConstraints, ColumnDef, ColumnId,
    DatabaseId, DisplayName, FieldType, HlcTimestamp, IssueId, IssueKind, IssueSeverity, NodeId,
    OnDeletePolicy, OpId, RecordId, RelationDef, RelationId, RelationKind, SchemaVersion,
    ScriptDef, ScriptId, ScriptKind, ScriptTrust, SyncOp, TableDef, TableId, TriggerEvent,
    TypeConfig,
};

use crate::bundle::BundleManifest;
use crate::error::StorageError;

/// Returns current UTC time in milliseconds since UNIX epoch.
#[must_use]
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Returns current UTC time in unsigned milliseconds for HLC ticking.
#[must_use]
pub(crate) fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Creates all `_skra_*` system catalog tables for engine format v1.
#[allow(clippy::too_many_lines)]
pub(crate) fn create_catalog_v1(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        r"
        CREATE TABLE _skra_meta (
            key   TEXT PRIMARY KEY NOT NULL,
            value TEXT NOT NULL
        ) STRICT;

        CREATE TABLE _skra_tables (
            table_id      BLOB PRIMARY KEY NOT NULL CHECK(length(table_id) = 16),
            physical_name TEXT NOT NULL UNIQUE,
            api_name      TEXT NOT NULL,
            display_name  TEXT NOT NULL,
            description   TEXT NOT NULL DEFAULT '',
            sort_order    INTEGER NOT NULL,
            created_at    INTEGER NOT NULL,
            updated_at    INTEGER NOT NULL,
            archived_at   INTEGER NULL
        ) STRICT;

        CREATE UNIQUE INDEX idx_skra_tables_active_api
            ON _skra_tables(lower(api_name)) WHERE archived_at IS NULL;
        CREATE UNIQUE INDEX idx_skra_tables_active_display
            ON _skra_tables(lower(display_name)) WHERE archived_at IS NULL;

        CREATE TABLE _skra_columns (
            column_id          BLOB PRIMARY KEY NOT NULL CHECK(length(column_id) = 16),
            table_id           BLOB NOT NULL REFERENCES _skra_tables(table_id),
            physical_name      TEXT NOT NULL,
            api_name           TEXT NOT NULL,
            display_name       TEXT NOT NULL,
            field_type         TEXT NOT NULL,
            type_config_json   TEXT NOT NULL DEFAULT '{}',
            constraints_json   TEXT NOT NULL DEFAULT '{}',
            default_value_json TEXT NULL,
            sort_order         INTEGER NOT NULL,
            created_at         INTEGER NOT NULL,
            updated_at         INTEGER NOT NULL,
            archived_at        INTEGER NULL,
            UNIQUE(table_id, physical_name)
        ) STRICT;

        CREATE UNIQUE INDEX idx_skra_columns_active_api
            ON _skra_columns(table_id, lower(api_name)) WHERE archived_at IS NULL;
        CREATE UNIQUE INDEX idx_skra_columns_active_display
            ON _skra_columns(table_id, lower(display_name)) WHERE archived_at IS NULL;

        CREATE TABLE _skra_relations (
            relation_id          BLOB PRIMARY KEY NOT NULL CHECK(length(relation_id) = 16),
            source_table_id      BLOB NOT NULL REFERENCES _skra_tables(table_id),
            source_column_id     BLOB NOT NULL REFERENCES _skra_columns(column_id),
            target_table_id      BLOB NOT NULL REFERENCES _skra_tables(table_id),
            kind                 TEXT NOT NULL CHECK(kind IN ('reference_1_to_n', 'composition_1_to_n', 'many_to_many')),
            join_table_name      TEXT NULL UNIQUE,
            on_delete            TEXT NOT NULL CHECK(on_delete IN ('restrict', 'set_null', 'cascade')),
            reverse_api_name     TEXT NULL,
            reverse_display_name TEXT NULL,
            created_at           INTEGER NOT NULL,
            archived_at          INTEGER NULL
        ) STRICT;

        CREATE TABLE _skra_blobs (
            blake3_hash    BLOB PRIMARY KEY NOT NULL CHECK(length(blake3_hash) = 32),
            mime_type      TEXT NOT NULL,
            original_name  TEXT NULL,
            size_bytes     INTEGER NOT NULL CHECK(size_bytes >= 0),
            storage_tier   TEXT NOT NULL CHECK(storage_tier IN ('inline', 'external')),
            inline_data    BLOB NULL,
            thumbnail_blob BLOB NULL,
            created_at     INTEGER NOT NULL,
            CHECK(
                (storage_tier = 'inline'   AND inline_data IS NOT NULL) OR
                (storage_tier = 'external' AND inline_data IS NULL)
            )
        ) STRICT;

        CREATE TABLE _skra_cell_issues (
            issue_id       BLOB PRIMARY KEY NOT NULL CHECK(length(issue_id) = 16),
            table_id       BLOB NOT NULL REFERENCES _skra_tables(table_id),
            record_id      BLOB NOT NULL CHECK(length(record_id) = 16),
            column_id      BLOB NOT NULL REFERENCES _skra_columns(column_id),
            raw_value_json TEXT NOT NULL,
            issue_kind     TEXT NOT NULL CHECK(issue_kind IN (
                'type_conversion', 'required', 'unique', 'range', 'regex', 'allowed_values', 'formula_error'
            )),
            severity       TEXT NOT NULL CHECK(severity IN ('quarantine', 'warning')),
            details_json   TEXT NOT NULL DEFAULT '{}',
            created_at     INTEGER NOT NULL,
            UNIQUE(table_id, record_id, column_id, issue_kind)
        ) STRICT;

        CREATE INDEX idx_skra_cell_issues_lookup
            ON _skra_cell_issues(table_id, record_id);

        CREATE TABLE _skra_migrations (
            migration_seq  INTEGER PRIMARY KEY AUTOINCREMENT,
            migration_id   BLOB NOT NULL UNIQUE CHECK(length(migration_id) = 16),
            kind           TEXT NOT NULL CHECK(kind IN ('engine', 'user_schema')),
            schema_version INTEGER NOT NULL,
            op_json        TEXT NOT NULL,
            impact_json    TEXT NOT NULL,
            backup_path    TEXT NULL,
            applied_at     INTEGER NOT NULL
        ) STRICT;

        CREATE TABLE _skra_undo_log (
            tx_seq           INTEGER PRIMARY KEY AUTOINCREMENT,
            tx_id            BLOB NOT NULL UNIQUE CHECK(length(tx_id) = 16),
            label_code       TEXT NOT NULL,
            forward_ops_json TEXT NOT NULL,
            inverse_ops_json TEXT NOT NULL,
            created_at       INTEGER NOT NULL,
            undone           INTEGER NOT NULL DEFAULT 0 CHECK(undone IN (0, 1))
        ) STRICT;

        CREATE TABLE _skra_oplog (
            op_seq        INTEGER PRIMARY KEY AUTOINCREMENT,
            op_id         BLOB NOT NULL UNIQUE CHECK(length(op_id) = 16),
            hlc_phys_ms   INTEGER NOT NULL,
            hlc_counter   INTEGER NOT NULL,
            hlc_node_id   TEXT NOT NULL,
            op_kind       TEXT NOT NULL,
            target_table  BLOB NULL,
            target_record BLOB NULL,
            target_column BLOB NULL,
            payload_json  TEXT NOT NULL,
            synced_batch  INTEGER NULL
        ) STRICT;

        CREATE INDEX idx_skra_oplog_hlc
            ON _skra_oplog(hlc_phys_ms, hlc_counter, hlc_node_id);

        CREATE TABLE _skra_conflicts (
            conflict_id      BLOB PRIMARY KEY NOT NULL CHECK(length(conflict_id) = 16),
            table_id         BLOB NOT NULL,
            record_id        BLOB NOT NULL,
            column_id        BLOB NULL,
            conflict_kind    TEXT NOT NULL CHECK(conflict_kind IN ('cell_lww', 'update_vs_delete', 'schema')),
            winner_op_id     BLOB NOT NULL,
            loser_op_id      BLOB NOT NULL,
            loser_value_json TEXT NOT NULL,
            loser_hlc_json   TEXT NOT NULL,
            resolved_at      INTEGER NULL,
            created_at       INTEGER NOT NULL
        ) STRICT;
        ",
    )?;
    Ok(())
}

/// Ensures hot partial and composite SQLite indexes exist on system catalog tables
/// (called both during initial database creation and on opening existing databases).
pub(crate) fn ensure_hot_indexes(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        r"
        CREATE INDEX IF NOT EXISTS idx_skra_undo_log_undone
            ON _skra_undo_log(tx_seq) WHERE undone = 1;
        CREATE INDEX IF NOT EXISTS idx_skra_oplog_unsynced
            ON _skra_oplog(op_seq) WHERE synced_batch IS NULL;
        CREATE INDEX IF NOT EXISTS idx_skra_oplog_synced_batch
            ON _skra_oplog(synced_batch) WHERE synced_batch IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_skra_conflicts_open
            ON _skra_conflicts(created_at DESC) WHERE resolved_at IS NULL;
        CREATE INDEX IF NOT EXISTS idx_skra_conflicts_dedup
            ON _skra_conflicts(table_id, record_id, conflict_kind, winner_op_id, loser_op_id);
        ",
    )?;
    let has_scripts: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_scripts')",
        [],
        |r| r.get(0),
    )?;
    if has_scripts {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_skra_scripts_triggers
                 ON _skra_scripts(table_id, trigger_event)
                 WHERE kind = 'trigger' AND enabled = 1 AND archived_at IS NULL;",
        )?;
    }
    Ok(())
}

/// Populates required `_skra_meta` entries on initial database creation.
pub(crate) fn write_initial_meta(
    conn: &Connection,
    db_id: DatabaseId,
    name: &str,
    default_locale: &str,
    node_id: &NodeId,
    created_at_ms: i64,
) -> Result<(), StorageError> {
    let entries = [
        ("db_id", db_id.to_string()),
        ("name", name.to_owned()),
        ("default_locale", default_locale.to_owned()),
        ("created_at_ms", created_at_ms.to_string()),
        ("schema_version", "1".to_owned()),
        ("local_node_id", node_id.as_str().to_owned()),
        ("last_hlc_phys_ms", "0".to_owned()),
        ("last_hlc_counter", "0".to_owned()),
    ];
    for (k, v) in entries {
        set_meta(conn, k, &v)?;
    }
    Ok(())
}

pub(crate) fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<(), StorageError> {
    conn.execute(
        "INSERT INTO _skra_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

pub(crate) fn get_meta(conn: &Connection, key: &str) -> Result<String, StorageError> {
    conn.query_row(
        "SELECT value FROM _skra_meta WHERE key = ?1",
        params![key],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| StorageError::CorruptedCatalog(format!("missing _skra_meta key `{key}`")))
}

/// Reads the authoritative [`BundleManifest`] from `_skra_meta`.
pub(crate) fn read_manifest_from_meta(
    conn: &Connection,
    format_version: u32,
) -> Result<BundleManifest, StorageError> {
    let db_id: DatabaseId = get_meta(conn, "db_id")?.parse()?;
    let name = get_meta(conn, "name")?;
    let default_locale = get_meta(conn, "default_locale")?;
    let created_at_ms: i64 = get_meta(conn, "created_at_ms")?.parse().map_err(|_| {
        StorageError::CorruptedCatalog("invalid created_at_ms in _skra_meta".to_owned())
    })?;
    Ok(BundleManifest {
        format_version,
        db_id,
        name,
        created_at_ms,
        default_locale,
    })
}

/// Reads the current logical [`SchemaVersion`] from `_skra_meta`.
pub(crate) fn read_schema_version(conn: &Connection) -> Result<SchemaVersion, StorageError> {
    let raw = get_meta(conn, "schema_version")?;
    let ver: u32 = raw
        .parse()
        .map_err(|_| StorageError::CorruptedCatalog(format!("invalid schema_version `{raw}`")))?;
    Ok(SchemaVersion(ver))
}

/// Increments and persists `_skra_meta.schema_version`, returning the new version.
pub(crate) fn bump_schema_version(conn: &Connection) -> Result<SchemaVersion, StorageError> {
    let current = read_schema_version(conn)?;
    let next = SchemaVersion(current.0.saturating_add(1));
    set_meta(conn, "schema_version", &next.0.to_string())?;
    Ok(next)
}

/// Advances and persists the local Hybrid Logical Clock inside the current transaction.
pub(crate) fn next_hlc(conn: &Connection) -> Result<HlcTimestamp, StorageError> {
    let node_raw = get_meta(conn, "local_node_id")?;
    let node_id = NodeId::new(node_raw)
        .ok_or_else(|| StorageError::CorruptedCatalog("invalid local_node_id".to_owned()))?;
    let phys: u64 = get_meta(conn, "last_hlc_phys_ms")?
        .parse()
        .map_err(|_| StorageError::CorruptedCatalog("invalid last_hlc_phys_ms".to_owned()))?;
    let counter: u32 = get_meta(conn, "last_hlc_counter")?
        .parse()
        .map_err(|_| StorageError::CorruptedCatalog("invalid last_hlc_counter".to_owned()))?;

    let prev = HlcTimestamp {
        physical_ms: phys,
        counter,
        node_id,
    };
    let next = prev.tick(now_ms_u64())?;
    set_meta(conn, "last_hlc_phys_ms", &next.physical_ms.to_string())?;
    set_meta(conn, "last_hlc_counter", &next.counter.to_string())?;
    Ok(next)
}

/// Returns the existing v4 HLC watermark for the entity targeted by `op`, if any.
fn existing_watermark_hlc(
    conn: &Connection,
    op: &SyncOp,
) -> Result<Option<HlcTimestamp>, StorageError> {
    use crate::sync_bridge::schema_v4::{
        has_sync_v4_tables, load_cell_hlc, load_link_hlc, load_record_hlc, load_schema_hlc,
        schema_op_lww_key,
    };
    use skra_model::{SchemaOp, SyncOpKind};

    if !has_sync_v4_tables(conn)? {
        return Ok(None);
    }
    match op.kind {
        SyncOpKind::CellSet => {
            if let (Some(tid), Some(rid), Some(cid)) =
                (op.target_table, op.target_record, op.target_column)
            {
                return Ok(load_cell_hlc(conn, tid, rid, cid)?.map(|(h, _)| h));
            }
        }
        SyncOpKind::RecordInsert | SyncOpKind::RecordRestore | SyncOpKind::RecordTombstone => {
            if let (Some(tid), Some(rid)) = (op.target_table, op.target_record) {
                return Ok(load_record_hlc(conn, tid, rid)?.map(|(_, h, _)| h));
            }
        }
        SyncOpKind::RelationLink | SyncOpKind::RelationUnlink => {
            if let Some(src_id) = op.target_record
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&op.payload_json)
                && let Some(rel_s) = v.get("relation_id").and_then(serde_json::Value::as_str)
                && let Some(dst_s) = v.get("target_id").and_then(serde_json::Value::as_str)
                && let (Ok(rel_id), Ok(dst_id)) =
                    (rel_s.parse::<RelationId>(), dst_s.parse::<RecordId>())
            {
                return Ok(load_link_hlc(conn, rel_id, src_id, dst_id)?.map(|(_, _, h, _)| h));
            }
        }
        SyncOpKind::SchemaOp => {
            if let Ok(schema_op) = serde_json::from_str::<SchemaOp>(&op.payload_json) {
                if let SchemaOp::ChangeColumnType { column_id, .. } = schema_op {
                    let mut max_hlc: Option<HlcTimestamp> = None;
                    for attr in ["field_type", "type_config", "constraints"] {
                        if let Some((h, _)) =
                            load_schema_hlc(conn, "column", column_id.as_bytes(), attr)?
                            && max_hlc.as_ref().is_none_or(|cur| h > *cur)
                        {
                            max_hlc = Some(h);
                        }
                    }
                    return Ok(max_hlc);
                }
                if let Some((ekind, eid, attr)) = schema_op_lww_key(conn, &schema_op) {
                    return Ok(load_schema_hlc(conn, ekind, &eid, attr)?.map(|(h, _)| h));
                }
            }
        }
    }
    Ok(None)
}

/// Appends an atomic operation-log entry into `_skra_oplog`.
///
/// If the target entity's v4 HLC watermark already carries a higher timestamp (e.g. from an
/// explicitly approved clock-skewed peer), stamps *this op only* strictly above that watermark
/// without advancing `_skra_meta.last_hlc_phys_ms`.
pub(crate) fn append_oplog(conn: &Connection, op: &SyncOp) -> Result<(), StorageError> {
    let mut effective_op;
    let op_ref = if let Some(existing) = existing_watermark_hlc(conn, op)?
        && op.hlc <= existing
    {
        let (phys_ms, counter) = match existing.counter.checked_add(1) {
            Some(c) => (existing.physical_ms, c),
            None => (existing.physical_ms.saturating_add(1), 0),
        };
        effective_op = op.clone();
        effective_op.hlc = HlcTimestamp {
            physical_ms: phys_ms,
            counter,
            node_id: op.hlc.node_id.clone(),
        };
        &effective_op
    } else {
        op
    };

    let phys = i64::try_from(op_ref.hlc.physical_ms).unwrap_or(i64::MAX);
    let counter = i64::from(op_ref.hlc.counter);
    conn.execute(
        "INSERT INTO _skra_oplog(
            op_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_kind,
            target_table, target_record, target_column, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            op_ref.op_id.as_bytes().as_slice(),
            phys,
            counter,
            op_ref.hlc.node_id.as_str(),
            op_ref.kind.as_tag(),
            op_ref.target_table.map(|id| id.as_bytes().to_vec()),
            op_ref.target_record.map(|id| id.as_bytes().to_vec()),
            op_ref.target_column.map(|id| id.as_bytes().to_vec()),
            op_ref.payload_json,
        ],
    )?;
    crate::sync_bridge::schema_v4::record_local_watermark_from_op(conn, op_ref)?;
    crate::schema_v6::append_change_event(conn, op_ref)?;
    Ok(())
}

/// Helper building and inserting a [`SyncOp`] using the next local HLC tick.
pub(crate) fn record_sync_op(
    conn: &Connection,
    kind: skra_model::SyncOpKind,
    target_table: Option<TableId>,
    target_record: Option<RecordId>,
    target_column: Option<ColumnId>,
    payload: &serde_json::Value,
) -> Result<(), StorageError> {
    let hlc = next_hlc(conn)?;
    let op = SyncOp {
        op_id: OpId::new_v7(),
        hlc,
        kind,
        target_table,
        target_record,
        target_column,
        payload_json: serde_json::to_string(payload)?,
    };
    append_oplog(conn, &op)
}

/// Loads a full [`CatalogSnapshot`] from `_skra_tables`, `_skra_columns`, `_skra_relations`,
/// and (when present on engine v3+) `_skra_scripts`.
pub(crate) fn load_catalog(conn: &Connection) -> Result<CatalogSnapshot, StorageError> {
    let schema_version = read_schema_version(conn)?;
    let tables = load_all_tables(conn)?;
    let columns = load_all_columns(conn)?;
    let relations = load_all_relations(conn)?;
    let scripts = load_all_scripts(conn)?;
    let views = crate::schema_v5::load_all_views(conn)?;
    let dashboards = crate::schema_v5::load_all_dashboards(conn)?;
    let import_profiles = crate::schema_v5::load_all_import_profiles(conn)?;
    Ok(CatalogSnapshot {
        schema_version,
        tables,
        columns,
        relations,
        scripts,
        views,
        dashboards,
        import_profiles,
    })
}

/// Creates `_skra_scripts` system table (engine format v3).
pub(crate) fn create_scripts_v3(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        r"
        CREATE TABLE IF NOT EXISTS _skra_scripts (
            script_id     BLOB PRIMARY KEY NOT NULL CHECK(length(script_id) = 16),
            table_id      BLOB NULL REFERENCES _skra_tables(table_id),
            api_name      TEXT NOT NULL,
            display_name  TEXT NOT NULL,
            kind          TEXT NOT NULL CHECK(kind IN ('action', 'trigger')),
            trigger_event TEXT NULL CHECK(trigger_event IS NULL OR trigger_event IN (
                'after_insert', 'after_update', 'after_soft_delete'
            )),
            source        TEXT NOT NULL,
            trust_state   TEXT NOT NULL CHECK(trust_state IN ('trusted', 'untrusted')),
            enabled       INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0, 1)),
            created_at    INTEGER NOT NULL,
            updated_at    INTEGER NOT NULL,
            archived_at   INTEGER NULL
        ) STRICT;

        CREATE UNIQUE INDEX IF NOT EXISTS idx_skra_scripts_active_api
            ON _skra_scripts(COALESCE(table_id, X'00000000000000000000000000000000'), lower(api_name))
            WHERE archived_at IS NULL;
        ",
    )?;
    Ok(())
}

/// Upgrades `_skra_cell_issues` CHECK constraint to include `'formula_error'` on v1/v2 -> v3.
pub(crate) fn upgrade_cell_issues_v3(conn: &Connection) -> Result<(), StorageError> {
    let sql_opt: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = '_skra_cell_issues'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if sql_opt
        .as_deref()
        .is_some_and(|s| s.contains("formula_error"))
    {
        return Ok(());
    }
    conn.execute_batch(
        r"
        CREATE TABLE _skra_cell_issues_v3 (
            issue_id       BLOB PRIMARY KEY NOT NULL CHECK(length(issue_id) = 16),
            table_id       BLOB NOT NULL REFERENCES _skra_tables(table_id),
            record_id      BLOB NOT NULL CHECK(length(record_id) = 16),
            column_id      BLOB NOT NULL REFERENCES _skra_columns(column_id),
            raw_value_json TEXT NOT NULL,
            issue_kind     TEXT NOT NULL CHECK(issue_kind IN (
                'type_conversion', 'required', 'unique', 'range', 'regex', 'allowed_values', 'formula_error'
            )),
            severity       TEXT NOT NULL CHECK(severity IN ('quarantine', 'warning')),
            details_json   TEXT NOT NULL DEFAULT '{}',
            created_at     INTEGER NOT NULL,
            UNIQUE(table_id, record_id, column_id, issue_kind)
        ) STRICT;

        INSERT INTO _skra_cell_issues_v3(
            issue_id, table_id, record_id, column_id, raw_value_json,
            issue_kind, severity, details_json, created_at
        )
        SELECT issue_id, table_id, record_id, column_id, raw_value_json,
               issue_kind, severity, details_json, created_at
        FROM _skra_cell_issues;

        DROP TABLE _skra_cell_issues;
        ALTER TABLE _skra_cell_issues_v3 RENAME TO _skra_cell_issues;

        CREATE INDEX idx_skra_cell_issues_lookup
            ON _skra_cell_issues(table_id, record_id);
        ",
    )?;
    Ok(())
}

pub(crate) fn load_all_scripts(conn: &Connection) -> Result<Vec<ScriptDef>, StorageError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_scripts')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT script_id, table_id, api_name, display_name, kind, trigger_event,
                source, trust_state, enabled, created_at, updated_at, archived_at
         FROM _skra_scripts
         ORDER BY created_at ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_script_row(r)?);
    }
    Ok(out)
}

pub(crate) fn load_active_trusted_triggers(
    conn: &Connection,
    table_id: TableId,
    event: TriggerEvent,
) -> Result<Vec<ScriptDef>, StorageError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_scripts')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT script_id, table_id, api_name, display_name, kind, trigger_event,
                source, trust_state, enabled, created_at, updated_at, archived_at
         FROM _skra_scripts
         WHERE table_id = ?1
           AND trigger_event = ?2
           AND kind = 'trigger'
           AND trust_state = 'trusted'
           AND enabled = 1
           AND archived_at IS NULL
         ORDER BY created_at ASC",
    )?;
    let mut rows = stmt.query(params![table_id.as_bytes().as_slice(), event.as_tag()])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_script_row(r)?);
    }
    Ok(out)
}

pub(crate) fn load_script(
    conn: &Connection,
    script_id: ScriptId,
) -> Result<ScriptDef, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT script_id, table_id, api_name, display_name, kind, trigger_event,
                source, trust_state, enabled, created_at, updated_at, archived_at
         FROM _skra_scripts
         WHERE script_id = ?1",
    )?;
    let mut rows = stmt.query(params![script_id.as_bytes().as_slice()])?;
    let Some(r) = rows.next()? else {
        return Err(StorageError::ScriptNotFound(script_id));
    };
    decode_script_row(r)
}

fn decode_script_row(r: &rusqlite::Row<'_>) -> Result<ScriptDef, StorageError> {
    let id_b: Vec<u8> = r.get(0)?;
    let tbl_b: Option<Vec<u8>> = r.get(1)?;
    let api_s: String = r.get(2)?;
    let disp_s: String = r.get(3)?;
    let kind_s: String = r.get(4)?;
    let trig_s: Option<String> = r.get(5)?;
    let source: String = r.get(6)?;
    let trust_s: String = r.get(7)?;
    let enabled_i: i64 = r.get(8)?;
    let created_at: i64 = r.get(9)?;
    let updated_at: i64 = r.get(10)?;
    let archived_at: Option<i64> = r.get(11)?;

    let table_id = match tbl_b {
        Some(b) => Some(TableId::from_slice(&b)?),
        None => None,
    };
    let kind = ScriptKind::from_tag(&kind_s)
        .ok_or_else(|| StorageError::CorruptedCatalog(format!("unknown script kind `{kind_s}`")))?;
    let trigger_event = match trig_s {
        Some(t) => Some(TriggerEvent::from_tag(&t).ok_or_else(|| {
            StorageError::CorruptedCatalog(format!("unknown trigger_event `{t}`"))
        })?),
        None => None,
    };
    let trust_state = ScriptTrust::from_tag(&trust_s).ok_or_else(|| {
        StorageError::CorruptedCatalog(format!("unknown trust_state `{trust_s}`"))
    })?;

    Ok(ScriptDef {
        id: ScriptId::from_slice(&id_b)?,
        table_id,
        api_name: ApiName::new(api_s)?,
        display_name: DisplayName::new(disp_s)?,
        kind,
        trigger_event,
        source,
        trust_state,
        enabled: enabled_i != 0,
        created_at,
        updated_at,
        archived_at,
    })
}

pub(crate) fn load_all_tables(conn: &Connection) -> Result<Vec<TableDef>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT table_id, physical_name, api_name, display_name, description,
                sort_order, created_at, updated_at, archived_at
         FROM _skra_tables
         ORDER BY sort_order ASC, created_at ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let id_bytes: Vec<u8> = r.get(0)?;
        let api_raw: String = r.get(2)?;
        let disp_raw: String = r.get(3)?;
        out.push(TableDef {
            id: TableId::from_slice(&id_bytes)?,
            physical_name: r.get(1)?,
            api_name: ApiName::new(api_raw)?,
            display_name: DisplayName::new(disp_raw)?,
            description: r.get(4)?,
            sort_order: r.get(5)?,
            created_at: r.get(6)?,
            updated_at: r.get(7)?,
            archived_at: r.get(8)?,
        });
    }
    Ok(out)
}

pub(crate) fn load_table(conn: &Connection, table_id: TableId) -> Result<TableDef, StorageError> {
    conn.query_row(
        "SELECT table_id, physical_name, api_name, display_name, description,
                sort_order, created_at, updated_at, archived_at
         FROM _skra_tables WHERE table_id = ?1",
        params![table_id.as_bytes().as_slice()],
        |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, Option<i64>>(8)?,
            ))
        },
    )
    .optional()?
    .ok_or(StorageError::TableNotFound(table_id))
    .and_then(|t| {
        Ok(TableDef {
            id: TableId::from_slice(&t.0)?,
            physical_name: t.1,
            api_name: ApiName::new(t.2)?,
            display_name: DisplayName::new(t.3)?,
            description: t.4,
            sort_order: t.5,
            created_at: t.6,
            updated_at: t.7,
            archived_at: t.8,
        })
    })
}

pub(crate) fn load_all_columns(conn: &Connection) -> Result<Vec<ColumnDef>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT column_id, table_id, physical_name, api_name, display_name, field_type,
                type_config_json, constraints_json, default_value_json,
                sort_order, created_at, updated_at, archived_at
         FROM _skra_columns
         ORDER BY sort_order ASC, created_at ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_column_row(r)?);
    }
    Ok(out)
}

pub(crate) fn load_table_columns(
    conn: &Connection,
    table_id: TableId,
) -> Result<Vec<ColumnDef>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT column_id, table_id, physical_name, api_name, display_name, field_type,
                type_config_json, constraints_json, default_value_json,
                sort_order, created_at, updated_at, archived_at
         FROM _skra_columns
         WHERE table_id = ?1
         ORDER BY sort_order ASC, created_at ASC",
    )?;
    let mut rows = stmt.query(params![table_id.as_bytes().as_slice()])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_column_row(r)?);
    }
    Ok(out)
}

fn decode_column_row(r: &rusqlite::Row<'_>) -> Result<ColumnDef, StorageError> {
    let col_bytes: Vec<u8> = r.get(0)?;
    let tbl_bytes: Vec<u8> = r.get(1)?;
    let api_raw: String = r.get(3)?;
    let disp_raw: String = r.get(4)?;
    let ftype_tag: String = r.get(5)?;
    let cfg_json: String = r.get(6)?;
    let con_json: String = r.get(7)?;
    let def_json: Option<String> = r.get(8)?;

    let field_type = FieldType::from_tag(&ftype_tag).ok_or_else(|| {
        StorageError::CorruptedCatalog(format!("unknown field_type `{ftype_tag}`"))
    })?;
    let type_config: TypeConfig = serde_json::from_str(&cfg_json)?;
    let constraints: ColumnConstraints = serde_json::from_str(&con_json)?;
    let default_value: Option<CellValue> = match def_json {
        Some(s) => Some(serde_json::from_str(&s)?),
        None => None,
    };

    Ok(ColumnDef {
        id: ColumnId::from_slice(&col_bytes)?,
        table_id: TableId::from_slice(&tbl_bytes)?,
        physical_name: r.get(2)?,
        api_name: ApiName::new(api_raw)?,
        display_name: DisplayName::new(disp_raw)?,
        field_type,
        type_config,
        constraints,
        default_value,
        sort_order: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
        archived_at: r.get(12)?,
    })
}

pub(crate) fn load_all_relations(conn: &Connection) -> Result<Vec<RelationDef>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT relation_id, source_table_id, source_column_id, target_table_id,
                kind, join_table_name, on_delete, reverse_api_name, reverse_display_name,
                created_at, archived_at
         FROM _skra_relations
         ORDER BY created_at ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_relation_row(r)?);
    }
    Ok(out)
}

pub(crate) fn load_relation(
    conn: &Connection,
    relation_id: RelationId,
) -> Result<RelationDef, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT relation_id, source_table_id, source_column_id, target_table_id,
                kind, join_table_name, on_delete, reverse_api_name, reverse_display_name,
                created_at, archived_at
         FROM _skra_relations WHERE relation_id = ?1",
    )?;
    let mut rows = stmt.query(params![relation_id.as_bytes().as_slice()])?;
    match rows.next()? {
        Some(r) => decode_relation_row(r),
        None => Err(StorageError::RelationNotFound(relation_id)),
    }
}

fn decode_relation_row(r: &rusqlite::Row<'_>) -> Result<RelationDef, StorageError> {
    let rid: Vec<u8> = r.get(0)?;
    let src_t: Vec<u8> = r.get(1)?;
    let src_c: Vec<u8> = r.get(2)?;
    let dst_t: Vec<u8> = r.get(3)?;
    let kind_tag: String = r.get(4)?;
    let on_del_tag: String = r.get(6)?;
    let rev_api: Option<String> = r.get(7)?;
    let rev_disp: Option<String> = r.get(8)?;

    let kind = RelationKind::from_tag(&kind_tag).ok_or_else(|| {
        StorageError::CorruptedCatalog(format!("unknown relation kind `{kind_tag}`"))
    })?;
    let on_delete = OnDeletePolicy::from_tag(&on_del_tag).ok_or_else(|| {
        StorageError::CorruptedCatalog(format!("unknown on_delete `{on_del_tag}`"))
    })?;

    Ok(RelationDef {
        id: RelationId::from_slice(&rid)?,
        source_table_id: TableId::from_slice(&src_t)?,
        source_column_id: ColumnId::from_slice(&src_c)?,
        target_table_id: TableId::from_slice(&dst_t)?,
        kind,
        join_table_name: r.get(5)?,
        on_delete,
        reverse_api_name: rev_api.map(ApiName::new).transpose()?,
        reverse_display_name: rev_disp.map(DisplayName::new).transpose()?,
        created_at: r.get(9)?,
        archived_at: r.get(10)?,
    })
}

/// Inserts or updates a persisted cell issue (soft warning or type-conversion quarantine).
#[allow(clippy::too_many_arguments)]
pub(crate) fn upsert_cell_issue(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
    raw_value_json: &str,
    issue_kind: IssueKind,
    severity: IssueSeverity,
    details_json: &str,
) -> Result<(), StorageError> {
    let issue_id = IssueId::new_v7();
    let ts = now_ms();
    conn.execute(
        "INSERT INTO _skra_cell_issues(
            issue_id, table_id, record_id, column_id, raw_value_json,
            issue_kind, severity, details_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(table_id, record_id, column_id, issue_kind) DO UPDATE SET
            raw_value_json = excluded.raw_value_json,
            severity = excluded.severity,
            details_json = excluded.details_json,
            created_at = excluded.created_at",
        params![
            issue_id.as_bytes().as_slice(),
            table_id.as_bytes().as_slice(),
            record_id.as_bytes().as_slice(),
            column_id.as_bytes().as_slice(),
            raw_value_json,
            issue_kind.as_tag(),
            severity.as_tag(),
            details_json,
            ts,
        ],
    )?;
    Ok(())
}

/// Clears all issues for a specific cell (e.g. after a user updates/fixes the cell).
pub(crate) fn clear_cell_issues(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
) -> Result<(), StorageError> {
    conn.execute(
        "DELETE FROM _skra_cell_issues
         WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3",
        params![
            table_id.as_bytes().as_slice(),
            record_id.as_bytes().as_slice(),
            column_id.as_bytes().as_slice(),
        ],
    )?;
    Ok(())
}

/// Lists persisted cell issues for active (non-deleted) records (optionally scoped to a table).
///
/// Quarantined values on soft-deleted records stay safely persisted in `_skra_cell_issues`
/// until `RestoreRecord` or `PurgeTable`, and are filtered out via a SQL `JOIN` per active table.
pub(crate) fn list_cell_issues(
    conn: &Connection,
    table_id: Option<TableId>,
) -> Result<Vec<CellIssue>, StorageError> {
    let tables = load_all_tables(conn)?;
    let active_tables: std::collections::HashMap<TableId, String> = tables
        .into_iter()
        .filter(|t| t.archived_at.is_none())
        .map(|t| (t.id, t.physical_name))
        .collect();

    let decode = |r: &rusqlite::Row<'_>| -> Result<CellIssue, StorageError> {
        let id_b: Vec<u8> = r.get(0)?;
        let tbl_b: Vec<u8> = r.get(1)?;
        let rec_b: Vec<u8> = r.get(2)?;
        let col_b: Vec<u8> = r.get(3)?;
        let kind_s: String = r.get(5)?;
        let sev_s: String = r.get(6)?;
        Ok(CellIssue {
            id: IssueId::from_slice(&id_b)?,
            table_id: TableId::from_slice(&tbl_b)?,
            record_id: RecordId::from_slice(&rec_b)?,
            column_id: ColumnId::from_slice(&col_b)?,
            raw_value_json: r.get(4)?,
            issue_kind: IssueKind::from_tag(&kind_s).ok_or_else(|| {
                StorageError::CorruptedCatalog(format!("unknown issue_kind `{kind_s}`"))
            })?,
            severity: IssueSeverity::from_tag(&sev_s).ok_or_else(|| {
                StorageError::CorruptedCatalog(format!("unknown severity `{sev_s}`"))
            })?,
            details_json: r.get(7)?,
            created_at: r.get(8)?,
        })
    };

    let target_tables: Vec<(TableId, String)> = if let Some(tid) = table_id {
        active_tables
            .get(&tid)
            .map(|phys| vec![(tid, phys.clone())])
            .unwrap_or_default()
    } else {
        let mut stmt = conn.prepare("SELECT DISTINCT table_id FROM _skra_cell_issues")?;
        let mut rows = stmt.query([])?;
        let mut out_tbls = Vec::new();
        while let Some(r) = rows.next()? {
            let b: Vec<u8> = r.get(0)?;
            let tid = TableId::from_slice(&b)?;
            if let Some(phys) = active_tables.get(&tid) {
                out_tbls.push((tid, phys.clone()));
            }
        }
        out_tbls
    };

    let mut out = Vec::new();
    for (tid, phys) in target_tables {
        let tbl_q = crate::ddl::quote_ident(&phys);
        let mut stmt = conn.prepare(&format!(
            "SELECT i.issue_id, i.table_id, i.record_id, i.column_id, i.raw_value_json,
                    i.issue_kind, i.severity, i.details_json, i.created_at
             FROM _skra_cell_issues AS i
             JOIN {tbl_q} AS r ON r._id = i.record_id AND r._deleted_at IS NULL
             WHERE i.table_id = ?1
             ORDER BY i.created_at ASC"
        ))?;
        let mut rows = stmt.query(params![tid.as_bytes().as_slice()])?;
        while let Some(r) = rows.next()? {
            out.push(decode(r)?);
        }
    }

    if table_id.is_none() && out.len() > 1 {
        out.sort_by_key(|i| (i.created_at, i.id));
    }

    Ok(out)
}

/// Counts persisted cell issues on active (non-deleted) records across all active tables
/// without loading or deserializing issue payloads.
pub(crate) fn count_open_cell_issues(conn: &Connection) -> Result<u64, StorageError> {
    let tables = load_all_tables(conn)?;
    let active_tables: std::collections::HashMap<TableId, String> = tables
        .into_iter()
        .filter(|t| t.archived_at.is_none())
        .map(|t| (t.id, t.physical_name))
        .collect();

    let mut stmt = conn.prepare("SELECT DISTINCT table_id FROM _skra_cell_issues")?;
    let mut rows = stmt.query([])?;
    let mut issue_tables = Vec::new();
    while let Some(r) = rows.next()? {
        let b: Vec<u8> = r.get(0)?;
        let tid = TableId::from_slice(&b)?;
        if let Some(phys) = active_tables.get(&tid) {
            issue_tables.push((tid, phys.clone()));
        }
    }
    drop(rows);
    drop(stmt);

    let mut total = 0u64;
    for (tid, phys) in issue_tables {
        let tbl_q = crate::ddl::quote_ident(&phys);
        let cnt: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(*)
                 FROM _skra_cell_issues AS i
                 JOIN {tbl_q} AS r ON r._id = i.record_id AND r._deleted_at IS NULL
                 WHERE i.table_id = ?1"
            ),
            params![tid.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        total = total.saturating_add(u64::try_from(cnt).unwrap_or(0));
    }
    Ok(total)
}
