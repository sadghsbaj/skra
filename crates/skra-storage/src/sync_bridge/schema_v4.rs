//! Engine format v4 sync/CRDT catalog schema (`_skra_cell_hlc`, `_skra_record_hlc`,
//! `_skra_link_hlc`, `_skra_schema_hlc`, `_skra_sync_applied`, `_skra_sync_peers`,
//! `_skra_sync_blobs`, `_skra_sync_pending`), backfill migration, and local HLC watermark hooks.

use rusqlite::{Connection, OptionalExtension, params};
use skra_model::{
    ColumnId, HlcTimestamp, NodeId, OpId, RecordId, RelationId, SchemaOp, SyncOp, SyncOpKind,
    TableId,
};

use crate::catalog::{self, now_ms};
use crate::error::StorageError;

/// Creates all Engine v4 CRDT & sync state tables (`STRICT`).
pub(crate) fn create_sync_v4(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        r"
        CREATE TABLE IF NOT EXISTS _skra_cell_hlc (
            table_id    BLOB NOT NULL CHECK(length(table_id) = 16),
            record_id   BLOB NOT NULL CHECK(length(record_id) = 16),
            column_id   BLOB NOT NULL CHECK(length(column_id) = 16),
            hlc_phys_ms INTEGER NOT NULL,
            hlc_counter INTEGER NOT NULL,
            hlc_node_id TEXT NOT NULL,
            op_id       BLOB NOT NULL CHECK(length(op_id) = 16),
            PRIMARY KEY (table_id, record_id, column_id)
        ) STRICT;

        CREATE TABLE IF NOT EXISTS _skra_record_hlc (
            table_id    BLOB NOT NULL CHECK(length(table_id) = 16),
            record_id   BLOB NOT NULL CHECK(length(record_id) = 16),
            state       TEXT NOT NULL CHECK(state IN ('active', 'deleted')),
            hlc_phys_ms INTEGER NOT NULL,
            hlc_counter INTEGER NOT NULL,
            hlc_node_id TEXT NOT NULL,
            op_id       BLOB NOT NULL CHECK(length(op_id) = 16),
            PRIMARY KEY (table_id, record_id)
        ) STRICT;

        CREATE TABLE IF NOT EXISTS _skra_link_hlc (
            relation_id BLOB NOT NULL CHECK(length(relation_id) = 16),
            source_id   BLOB NOT NULL CHECK(length(source_id) = 16),
            target_id   BLOB NOT NULL CHECK(length(target_id) = 16),
            is_linked   INTEGER NOT NULL CHECK(is_linked IN (0, 1)),
            sort_order  INTEGER NOT NULL DEFAULT 0,
            hlc_phys_ms INTEGER NOT NULL,
            hlc_counter INTEGER NOT NULL,
            hlc_node_id TEXT NOT NULL,
            op_id       BLOB NOT NULL CHECK(length(op_id) = 16),
            PRIMARY KEY (relation_id, source_id, target_id)
        ) STRICT;

        CREATE TABLE IF NOT EXISTS _skra_schema_hlc (
            entity_kind TEXT NOT NULL,
            entity_id   BLOB NOT NULL CHECK(length(entity_id) = 16),
            attr        TEXT NOT NULL,
            hlc_phys_ms INTEGER NOT NULL,
            hlc_counter INTEGER NOT NULL,
            hlc_node_id TEXT NOT NULL,
            op_id       BLOB NOT NULL CHECK(length(op_id) = 16),
            PRIMARY KEY (entity_kind, entity_id, attr)
        ) STRICT;

        CREATE TABLE IF NOT EXISTS _skra_sync_applied (
            op_id      BLOB PRIMARY KEY NOT NULL CHECK(length(op_id) = 16),
            applied_at INTEGER NOT NULL
        ) STRICT;

        CREATE TABLE IF NOT EXISTS _skra_sync_peers (
            node_id               TEXT PRIMARY KEY NOT NULL,
            last_batch_seq        INTEGER NOT NULL DEFAULT 0,
            last_batch_max_op_seq INTEGER NOT NULL DEFAULT 0,
            last_lan_op_seq       INTEGER NOT NULL DEFAULT 0,
            last_sent_lan_op_seq  INTEGER NOT NULL DEFAULT 0,
            last_hlc_phys_ms      INTEGER NOT NULL DEFAULT 0,
            last_hlc_counter      INTEGER NOT NULL DEFAULT 0,
            updated_at            INTEGER NOT NULL
        ) STRICT;

        CREATE TABLE IF NOT EXISTS _skra_sync_applied_batches (
            node_id    TEXT NOT NULL,
            batch_seq  INTEGER NOT NULL,
            applied_at INTEGER NOT NULL,
            min_op_seq INTEGER NOT NULL DEFAULT 0,
            max_op_seq INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (node_id, batch_seq)
        ) STRICT;

        CREATE TABLE IF NOT EXISTS _skra_sync_blobs (
            blake3_hash    BLOB PRIMARY KEY NOT NULL CHECK(length(blake3_hash) = 32),
            remote_present INTEGER NOT NULL DEFAULT 0 CHECK(remote_present IN (0, 1)),
            local_present  INTEGER NOT NULL DEFAULT 0 CHECK(local_present IN (0, 1)),
            mime_type      TEXT NOT NULL DEFAULT 'application/octet-stream',
            original_name  TEXT NULL,
            size_bytes     INTEGER NOT NULL DEFAULT 0 CHECK(size_bytes >= 0),
            updated_at     INTEGER NOT NULL
        ) STRICT;

        CREATE TABLE IF NOT EXISTS _skra_sync_pending (
            op_id      BLOB PRIMARY KEY NOT NULL CHECK(length(op_id) = 16),
            op_json    TEXT NOT NULL,
            reason     TEXT NOT NULL,
            created_at INTEGER NOT NULL
        ) STRICT;
        ",
    )?;
    ensure_sync_v4_extensions(conn)?;
    Ok(())
}

/// Ensures v4 sync extensions (lazy blob partial index and purged-entity tombstones) exist
/// on an already-migrated Engine v4+ database.
pub(crate) fn ensure_sync_v4_extensions(conn: &Connection) -> Result<(), StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(());
    }
    conn.execute_batch(
        r"
        CREATE INDEX IF NOT EXISTS idx_skra_sync_blobs_lazy
            ON _skra_sync_blobs(blake3_hash)
            WHERE remote_present = 1 AND local_present = 0;

        CREATE TABLE IF NOT EXISTS _skra_sync_purged_entities (
            entity_kind TEXT NOT NULL,
            entity_id   BLOB NOT NULL CHECK(length(entity_id) = 16),
            purged_at   INTEGER NOT NULL,
            PRIMARY KEY (entity_kind, entity_id)
        ) STRICT;
        ",
    )?;
    let mut stmt = conn.prepare("PRAGMA table_info(_skra_sync_peers)")?;
    let mut rows = stmt.query([])?;
    let mut has_sent_lan_col = false;
    let mut has_batch_max_op_col = false;
    while let Some(r) = rows.next()? {
        let name: String = r.get(1)?;
        if name == "last_sent_lan_op_seq" {
            has_sent_lan_col = true;
        } else if name == "last_batch_max_op_seq" {
            has_batch_max_op_col = true;
        }
    }
    drop(rows);
    drop(stmt);
    if !has_sent_lan_col {
        conn.execute(
            "ALTER TABLE _skra_sync_peers ADD COLUMN last_sent_lan_op_seq INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !has_batch_max_op_col {
        conn.execute(
            "ALTER TABLE _skra_sync_peers ADD COLUMN last_batch_max_op_seq INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    let mut stmt_ab = conn.prepare("PRAGMA table_info(_skra_sync_applied_batches)")?;
    let mut rows_ab = stmt_ab.query([])?;
    let mut has_min_op_col = false;
    let mut has_max_op_col = false;
    while let Some(r) = rows_ab.next()? {
        let name: String = r.get(1)?;
        if name == "min_op_seq" {
            has_min_op_col = true;
        } else if name == "max_op_seq" {
            has_max_op_col = true;
        }
    }
    drop(rows_ab);
    drop(stmt_ab);
    if !has_min_op_col {
        conn.execute(
            "ALTER TABLE _skra_sync_applied_batches ADD COLUMN min_op_seq INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !has_max_op_col {
        conn.execute(
            "ALTER TABLE _skra_sync_applied_batches ADD COLUMN max_op_seq INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

/// Backfills v4 HLC watermark & applied-op tables from existing `_skra_oplog` and `_skra_blobs`
/// rows when migrating a v1/v2/v3 bundle up to v4, paging in 1,000-op keyset chunks.
pub(crate) fn backfill_sync_v4(conn: &Connection) -> Result<(), StorageError> {
    const CHUNK_SIZE: usize = 1_000;
    let ts = now_ms();
    let mut last_seq = 0i64;

    loop {
        let mut stmt = conn.prepare(
            "SELECT op_seq, op_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_kind,
                    target_table, target_record, target_column, payload_json
             FROM _skra_oplog
             WHERE op_seq > ?1
             ORDER BY op_seq ASC
             LIMIT 1000",
        )?;
        let mut rows = stmt.query(params![last_seq])?;
        let mut ops = Vec::with_capacity(CHUNK_SIZE);
        let mut fetched = 0usize;
        while let Some(r) = rows.next()? {
            fetched += 1;
            last_seq = r.get(0)?;
            let op_id_b: Vec<u8> = r.get(1)?;
            let phys: i64 = r.get(2)?;
            let counter: i64 = r.get(3)?;
            let node_s: String = r.get(4)?;
            let kind_s: String = r.get(5)?;
            let tbl_b: Option<Vec<u8>> = r.get(6)?;
            let rec_b: Option<Vec<u8>> = r.get(7)?;
            let col_b: Option<Vec<u8>> = r.get(8)?;
            let payload_json: String = r.get(9)?;

            let Some(kind) = SyncOpKind::from_tag(&kind_s) else {
                continue;
            };
            let Some(node_id) = NodeId::new(node_s) else {
                continue;
            };
            ops.push(SyncOp {
                op_id: OpId::from_slice(&op_id_b)?,
                hlc: HlcTimestamp {
                    physical_ms: u64::try_from(phys).unwrap_or(0),
                    counter: u32::try_from(counter).unwrap_or(0),
                    node_id,
                },
                kind,
                target_table: tbl_b.as_deref().map(TableId::from_slice).transpose()?,
                target_record: rec_b.as_deref().map(RecordId::from_slice).transpose()?,
                target_column: col_b.as_deref().map(ColumnId::from_slice).transpose()?,
                payload_json,
            });
        }
        drop(rows);
        drop(stmt);

        if fetched == 0 {
            break;
        }

        for op in &ops {
            record_local_watermark_from_op_assuming_v4(conn, op)?;
        }

        if fetched < CHUNK_SIZE {
            break;
        }
    }

    // Seed `_skra_sync_blobs` from existing `_skra_blobs`.
    conn.execute(
        "INSERT OR IGNORE INTO _skra_sync_blobs(
            blake3_hash, remote_present, local_present, mime_type, original_name, size_bytes, updated_at
         )
         SELECT blake3_hash, 0, 1, mime_type, original_name, size_bytes, ?1
         FROM _skra_blobs",
        params![ts],
    )?;

    Ok(())
}

/// Returns `true` if `_skra_sync_applied` exists on `conn` (Engine v4+).
pub(crate) fn has_sync_v4_tables(conn: &Connection) -> Result<bool, StorageError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_sync_applied')",
        [],
        |r| r.get(0),
    )?;
    Ok(exists)
}

/// Updates v4 CRDT watermarks (`_skra_cell_hlc`, `_skra_record_hlc`, `_skra_link_hlc`,
/// `_skra_schema_hlc`, `_skra_sync_applied`, `_skra_sync_purged_entities`) for a locally
/// committed [`SyncOp`], strictly guarding every watermark with `hlc_op_wins`.
pub(crate) fn record_local_watermark_from_op(
    conn: &Connection,
    op: &SyncOp,
) -> Result<(), StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(());
    }
    record_local_watermark_from_op_assuming_v4(conn, op)
}

#[allow(clippy::too_many_lines)]
fn record_local_watermark_from_op_assuming_v4(
    conn: &Connection,
    op: &SyncOp,
) -> Result<(), StorageError> {
    let ts = now_ms();
    mark_op_applied(conn, op.op_id, ts)?;

    match op.kind {
        SyncOpKind::CellSet => {
            if let (Some(tid), Some(rid), Some(cid)) =
                (op.target_table, op.target_record, op.target_column)
            {
                let should_write = match load_cell_hlc(conn, tid, rid, cid)? {
                    None => true,
                    Some((prev_hlc, prev_op)) => hlc_op_wins(&op.hlc, op.op_id, &prev_hlc, prev_op),
                };
                if should_write {
                    upsert_cell_hlc(conn, tid, rid, cid, &op.hlc, op.op_id)?;
                }
            }
        }
        SyncOpKind::RecordInsert | SyncOpKind::RecordRestore => {
            if let (Some(tid), Some(rid)) = (op.target_table, op.target_record) {
                let should_write = match load_record_hlc(conn, tid, rid)? {
                    None => true,
                    Some((_, prev_hlc, prev_op)) => {
                        hlc_op_wins(&op.hlc, op.op_id, &prev_hlc, prev_op)
                    }
                };
                if should_write {
                    upsert_record_hlc(conn, tid, rid, "active", &op.hlc, op.op_id)?;
                }
            }
        }
        SyncOpKind::RecordTombstone => {
            if let (Some(tid), Some(rid)) = (op.target_table, op.target_record) {
                let should_write = match load_record_hlc(conn, tid, rid)? {
                    None => true,
                    Some((_, prev_hlc, prev_op)) => {
                        hlc_op_wins(&op.hlc, op.op_id, &prev_hlc, prev_op)
                    }
                };
                if should_write {
                    upsert_record_hlc(conn, tid, rid, "deleted", &op.hlc, op.op_id)?;
                }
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
                let should_write = match load_link_hlc(conn, rel_id, src_id, dst_id)? {
                    None => true,
                    Some((_, _, prev_hlc, prev_op)) => {
                        hlc_op_wins(&op.hlc, op.op_id, &prev_hlc, prev_op)
                    }
                };
                if should_write {
                    let is_linked = op.kind == SyncOpKind::RelationLink;
                    let sort_order = v
                        .get("sort_order")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0);
                    upsert_link_hlc(
                        conn, rel_id, src_id, dst_id, is_linked, sort_order, &op.hlc, op.op_id,
                    )?;
                }
            }
        }
        SyncOpKind::SchemaOp => {
            if let Ok(schema_op) = serde_json::from_str::<SchemaOp>(&op.payload_json) {
                match &schema_op {
                    SchemaOp::ChangeColumnType { column_id, .. } => {
                        for attr in ["field_type", "type_config", "constraints"] {
                            upsert_schema_hlc_monotonic(
                                conn,
                                "column",
                                column_id.as_bytes(),
                                attr,
                                &op.hlc,
                                op.op_id,
                            )?;
                        }
                    }
                    SchemaOp::PurgeTable { table_id, .. } => {
                        mark_entity_purged(conn, "table", table_id.as_bytes(), ts)?;
                        purge_pending_ops_for_entity(conn, Some(*table_id), None, ts)?;
                    }
                    SchemaOp::PurgeColumn { column_id, .. } => {
                        mark_entity_purged(conn, "column", column_id.as_bytes(), ts)?;
                        purge_pending_ops_for_entity(conn, None, Some(*column_id), ts)?;
                    }
                    SchemaOp::DeleteView { .. }
                    | SchemaOp::DeleteDashboard { .. }
                    | SchemaOp::DeleteImportProfile { .. } => {
                        if let Some((ekind, eid, attr)) = super::v5_sync::v5_lww_key(&schema_op) {
                            upsert_schema_hlc_monotonic(
                                conn, ekind, &eid, attr, &op.hlc, op.op_id,
                            )?;
                            super::v5_sync::prune_superseded_pending_v5_ops(
                                conn, ekind, &eid, &op.hlc, op.op_id, ts,
                            )?;
                        }
                    }
                    _ => {
                        if let Some((ekind, eid, attr)) = schema_op_lww_key(conn, &schema_op) {
                            upsert_schema_hlc_monotonic(
                                conn, ekind, &eid, attr, &op.hlc, op.op_id,
                            )?;
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

/// Monotonically updates `_skra_schema_hlc` only when `(hlc, op_id)` beats any existing entry.
pub(crate) fn upsert_schema_hlc_monotonic(
    conn: &Connection,
    entity_kind: &str,
    entity_id: &[u8; 16],
    attr: &str,
    hlc: &HlcTimestamp,
    op_id: OpId,
) -> Result<(), StorageError> {
    let should_write = match load_schema_hlc(conn, entity_kind, entity_id, attr)? {
        None => true,
        Some((prev_hlc, prev_op)) => hlc_op_wins(hlc, op_id, &prev_hlc, prev_op),
    };
    if should_write {
        upsert_schema_hlc(conn, entity_kind, entity_id, attr, hlc, op_id)?;
    }
    Ok(())
}

/// Records an irreversibly purged table, column, or script ID in `_skra_sync_purged_entities`.
pub(crate) fn mark_entity_purged(
    conn: &Connection,
    entity_kind: &str,
    entity_id: &[u8; 16],
    ts: i64,
) -> Result<(), StorageError> {
    conn.execute(
        "INSERT OR IGNORE INTO _skra_sync_purged_entities(entity_kind, entity_id, purged_at)
         VALUES (?1, ?2, ?3)",
        params![entity_kind, entity_id.as_slice(), ts],
    )?;
    Ok(())
}

/// Returns `true` if `(entity_kind, entity_id)` was previously irreversibly purged.
pub(crate) fn is_entity_purged(
    conn: &Connection,
    entity_kind: &str,
    entity_id: &[u8; 16],
) -> Result<bool, StorageError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM _skra_sync_purged_entities
            WHERE entity_kind = ?1 AND entity_id = ?2
         )",
        params![entity_kind, entity_id.as_slice()],
        |r| r.get(0),
    )?;
    Ok(exists)
}

/// Drops any deferred `_skra_sync_pending` rows targeting a newly purged table or column and
/// marks their `op_id`s applied so replays never re-queue them indefinitely.
pub(crate) fn purge_pending_ops_for_entity(
    conn: &Connection,
    purged_table: Option<TableId>,
    purged_column: Option<ColumnId>,
    ts: i64,
) -> Result<(), StorageError> {
    let mut stmt = conn.prepare("SELECT op_id, op_json FROM _skra_sync_pending")?;
    let mut rows = stmt.query([])?;
    let mut to_remove = Vec::new();
    let mut newly_purged_scripts = Vec::new();
    while let Some(r) = rows.next()? {
        let op_id_b: Vec<u8> = r.get(0)?;
        let op_json: String = r.get(1)?;
        let Ok(op_id) = OpId::from_slice(&op_id_b) else {
            continue;
        };
        let Ok(op) = serde_json::from_str::<SyncOp>(&op_json) else {
            continue;
        };
        let parsed_schema_op = (op.kind == SyncOpKind::SchemaOp)
            .then(|| serde_json::from_str::<SchemaOp>(&op.payload_json).ok())
            .flatten();
        let matches = purged_table.is_some_and(|tid| op.target_table == Some(tid))
            || purged_column.is_some_and(|cid| op.target_column == Some(cid))
            || parsed_schema_op
                .as_ref()
                .is_some_and(|sop| schema_op_matches_entity(sop, purged_table, purged_column));
        if matches {
            if let Some(SchemaOp::CreateScript {
                script_id: Some(sid),
                table_id: Some(_),
                ..
            }) = parsed_schema_op
            {
                newly_purged_scripts.push(sid);
            }
            to_remove.push(op_id);
        }
    }
    drop(rows);
    drop(stmt);

    for sid in &newly_purged_scripts {
        mark_entity_purged(conn, "script", sid.as_bytes(), ts)?;
    }
    for op_id in to_remove {
        conn.execute(
            "DELETE FROM _skra_sync_pending WHERE op_id = ?1",
            params![op_id.as_bytes().as_slice()],
        )?;
        mark_op_applied(conn, op_id, ts)?;
    }

    // Also drop any pending script-level ops (`UpdateScript`/`SetScriptTrust`/`ArchiveScript`)
    // that targeted one of the newly purged table-scoped scripts.
    if !newly_purged_scripts.is_empty() {
        let mut stmt2 = conn.prepare("SELECT op_id, op_json FROM _skra_sync_pending")?;
        let mut rows2 = stmt2.query([])?;
        let mut script_ops_to_remove = Vec::new();
        while let Some(r) = rows2.next()? {
            let op_id_b: Vec<u8> = r.get(0)?;
            let op_json: String = r.get(1)?;
            let Ok(op_id) = OpId::from_slice(&op_id_b) else {
                continue;
            };
            let Ok(op) = serde_json::from_str::<SyncOp>(&op_json) else {
                continue;
            };
            if op.kind == SyncOpKind::SchemaOp
                && let Ok(sop) = serde_json::from_str::<SchemaOp>(&op.payload_json)
            {
                let targets_purged_script = match sop {
                    SchemaOp::UpdateScript { script_id, .. }
                    | SchemaOp::SetScriptTrust { script_id, .. }
                    | SchemaOp::ArchiveScript { script_id, .. } => {
                        newly_purged_scripts.contains(&script_id)
                    }
                    _ => false,
                };
                if targets_purged_script {
                    script_ops_to_remove.push(op_id);
                }
            }
        }
        drop(rows2);
        drop(stmt2);
        for op_id in script_ops_to_remove {
            conn.execute(
                "DELETE FROM _skra_sync_pending WHERE op_id = ?1",
                params![op_id.as_bytes().as_slice()],
            )?;
            mark_op_applied(conn, op_id, ts)?;
        }
    }
    Ok(())
}

/// Returns `true` if `schema_op` directly targets `purged_table` or `purged_column`.
pub(crate) fn schema_op_matches_entity(
    schema_op: &SchemaOp,
    purged_table: Option<TableId>,
    purged_column: Option<ColumnId>,
) -> bool {
    let match_t = |tid: TableId| purged_table == Some(tid);
    let match_c = |cid: ColumnId| purged_column == Some(cid);
    match schema_op {
        SchemaOp::CreateTable { table_id, .. } | SchemaOp::CreateScript { table_id, .. } => {
            table_id.is_some_and(match_t)
        }
        SchemaOp::RenameTableDisplay { table_id, .. }
        | SchemaOp::RenameTableApi { table_id, .. }
        | SchemaOp::ArchiveTable { table_id }
        | SchemaOp::RestoreTable { table_id }
        | SchemaOp::PurgeTable { table_id, .. }
        | SchemaOp::ReorderColumns { table_id, .. } => match_t(*table_id),
        SchemaOp::AddColumn { table_id, column } => {
            match_t(*table_id) || column.column_id.is_some_and(match_c)
        }
        SchemaOp::RenameColumnDisplay {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::RenameColumnApi {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::UpdateColumnConfig {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::UpdateColumnConstraints {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::ChangeColumnType {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::ArchiveColumn {
            table_id,
            column_id,
        }
        | SchemaOp::RestoreColumn {
            table_id,
            column_id,
        }
        | SchemaOp::PurgeColumn {
            table_id,
            column_id,
            ..
        } => match_t(*table_id) || match_c(*column_id),
        SchemaOp::CreateRelation {
            source_column_id,
            source_table_id,
            target_table_id,
            ..
        } => {
            match_t(*source_table_id)
                || match_t(*target_table_id)
                || source_column_id.is_some_and(match_c)
        }
        SchemaOp::UpdateRelationOnDelete { .. }
        | SchemaOp::ArchiveRelation { .. }
        | SchemaOp::UpdateScript { .. }
        | SchemaOp::SetScriptTrust { .. }
        | SchemaOp::ArchiveScript { .. } => false,
        SchemaOp::UpsertView { .. }
        | SchemaOp::DeleteView { .. }
        | SchemaOp::UpsertDashboard { .. }
        | SchemaOp::DeleteDashboard { .. }
        | SchemaOp::UpsertImportProfile { .. }
        | SchemaOp::DeleteImportProfile { .. } => {
            super::v5_sync::v5_op_matches_entity(schema_op, purged_table, purged_column)
        }
    }
}

/// Returns `true` if any table, column, or script directly referenced by `schema_op` is recorded
/// in `_skra_sync_purged_entities`.
#[allow(clippy::too_many_lines)]
pub(crate) fn schema_op_targets_purged_entity(
    conn: &Connection,
    schema_op: &SchemaOp,
) -> Result<bool, StorageError> {
    match schema_op {
        SchemaOp::CreateTable { table_id, .. } => match table_id {
            Some(tid) => is_entity_purged(conn, "table", tid.as_bytes()),
            None => Ok(false),
        },
        SchemaOp::CreateScript {
            script_id,
            table_id,
            ..
        } => {
            if let Some(tid) = table_id
                && is_entity_purged(conn, "table", tid.as_bytes())?
            {
                return Ok(true);
            }
            if let Some(sid) = script_id {
                return is_entity_purged(conn, "script", sid.as_bytes());
            }
            Ok(false)
        }
        SchemaOp::RenameTableDisplay { table_id, .. }
        | SchemaOp::RenameTableApi { table_id, .. }
        | SchemaOp::ArchiveTable { table_id }
        | SchemaOp::RestoreTable { table_id }
        | SchemaOp::PurgeTable { table_id, .. }
        | SchemaOp::ReorderColumns { table_id, .. } => {
            is_entity_purged(conn, "table", table_id.as_bytes())
        }
        SchemaOp::AddColumn { table_id, column } => {
            if is_entity_purged(conn, "table", table_id.as_bytes())? {
                return Ok(true);
            }
            if let Some(cid) = column.column_id {
                return is_entity_purged(conn, "column", cid.as_bytes());
            }
            Ok(false)
        }
        SchemaOp::RenameColumnDisplay {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::RenameColumnApi {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::UpdateColumnConfig {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::UpdateColumnConstraints {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::ChangeColumnType {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::ArchiveColumn {
            table_id,
            column_id,
        }
        | SchemaOp::RestoreColumn {
            table_id,
            column_id,
        }
        | SchemaOp::PurgeColumn {
            table_id,
            column_id,
            ..
        } => Ok(is_entity_purged(conn, "table", table_id.as_bytes())?
            || is_entity_purged(conn, "column", column_id.as_bytes())?),
        SchemaOp::CreateRelation {
            source_column_id,
            source_table_id,
            target_table_id,
            ..
        } => {
            if is_entity_purged(conn, "table", source_table_id.as_bytes())?
                || is_entity_purged(conn, "table", target_table_id.as_bytes())?
            {
                return Ok(true);
            }
            if let Some(cid) = source_column_id {
                return is_entity_purged(conn, "column", cid.as_bytes());
            }
            Ok(false)
        }
        SchemaOp::UpdateScript { script_id, .. }
        | SchemaOp::SetScriptTrust { script_id, .. }
        | SchemaOp::ArchiveScript { script_id } => {
            is_entity_purged(conn, "script", script_id.as_bytes())
        }
        SchemaOp::UpdateRelationOnDelete { .. } | SchemaOp::ArchiveRelation { .. } => Ok(false),
        SchemaOp::UpsertView { .. }
        | SchemaOp::DeleteView { .. }
        | SchemaOp::UpsertDashboard { .. }
        | SchemaOp::DeleteDashboard { .. }
        | SchemaOp::UpsertImportProfile { .. }
        | SchemaOp::DeleteImportProfile { .. } => {
            super::v5_sync::v5_op_targets_purged_entity(conn, schema_op)
        }
    }
}

/// Computes the canonical LWW attribute key `(entity_kind, entity_id, attr)` for mutable
/// [`SchemaOp`]s. Unifies `ArchiveRelation` with `ArchiveColumn`/`RestoreColumn` on 1:N
/// relation-backing columns so concurrent column/relation archive edits converge cleanly.
pub(crate) fn schema_op_lww_key(
    conn: &Connection,
    op: &SchemaOp,
) -> Option<(&'static str, [u8; 16], &'static str)> {
    match op {
        SchemaOp::RenameTableDisplay { table_id, .. } => {
            Some(("table", *table_id.as_bytes(), "display_name"))
        }
        SchemaOp::RenameTableApi { table_id, .. } => {
            Some(("table", *table_id.as_bytes(), "api_name"))
        }
        SchemaOp::ArchiveTable { table_id } | SchemaOp::RestoreTable { table_id } => {
            Some(("table", *table_id.as_bytes(), "archived_at"))
        }
        SchemaOp::RenameColumnDisplay { column_id, .. } => {
            Some(("column", *column_id.as_bytes(), "display_name"))
        }
        SchemaOp::RenameColumnApi { column_id, .. } => {
            Some(("column", *column_id.as_bytes(), "api_name"))
        }
        SchemaOp::UpdateColumnConfig { column_id, .. } => {
            Some(("column", *column_id.as_bytes(), "type_config"))
        }
        SchemaOp::UpdateColumnConstraints { column_id, .. } => {
            Some(("column", *column_id.as_bytes(), "constraints"))
        }
        SchemaOp::ChangeColumnType { column_id, .. } => {
            Some(("column", *column_id.as_bytes(), "field_type"))
        }
        SchemaOp::ReorderColumns { table_id, .. } => {
            Some(("table", *table_id.as_bytes(), "column_order"))
        }
        SchemaOp::ArchiveColumn { column_id, .. } | SchemaOp::RestoreColumn { column_id, .. } => {
            Some(("column", *column_id.as_bytes(), "archived_at"))
        }
        SchemaOp::UpdateRelationOnDelete { relation_id, .. } => {
            Some(("relation", *relation_id.as_bytes(), "on_delete"))
        }
        SchemaOp::ArchiveRelation { relation_id } => {
            if let Ok(rel) = catalog::load_relation(conn, *relation_id) {
                return Some(("column", *rel.source_column_id.as_bytes(), "archived_at"));
            }
            Some(("relation", *relation_id.as_bytes(), "archived_at"))
        }
        SchemaOp::UpdateScript { script_id, .. } => Some(("script", *script_id.as_bytes(), "body")),
        SchemaOp::SetScriptTrust { script_id, .. } => {
            Some(("script", *script_id.as_bytes(), "trust"))
        }
        SchemaOp::ArchiveScript { script_id } => {
            Some(("script", *script_id.as_bytes(), "archived_at"))
        }
        SchemaOp::CreateTable { .. }
        | SchemaOp::PurgeTable { .. }
        | SchemaOp::AddColumn { .. }
        | SchemaOp::PurgeColumn { .. }
        | SchemaOp::CreateRelation { .. }
        | SchemaOp::CreateScript { .. } => None,
        SchemaOp::UpsertView { .. }
        | SchemaOp::DeleteView { .. }
        | SchemaOp::UpsertDashboard { .. }
        | SchemaOp::DeleteDashboard { .. }
        | SchemaOp::UpsertImportProfile { .. }
        | SchemaOp::DeleteImportProfile { .. } => super::v5_sync::v5_lww_key(op),
    }
}

pub(crate) fn is_op_applied(conn: &Connection, op_id: OpId) -> Result<bool, StorageError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM _skra_sync_applied WHERE op_id = ?1)",
        params![op_id.as_bytes().as_slice()],
        |r| r.get(0),
    )?;
    Ok(exists)
}

pub(crate) fn mark_op_applied(conn: &Connection, op_id: OpId, ts: i64) -> Result<(), StorageError> {
    conn.execute(
        "INSERT OR IGNORE INTO _skra_sync_applied(op_id, applied_at) VALUES (?1, ?2)",
        params![op_id.as_bytes().as_slice(), ts],
    )?;
    Ok(())
}

pub(crate) fn load_cell_hlc(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
) -> Result<Option<(HlcTimestamp, OpId)>, StorageError> {
    let row: Option<(i64, i64, String, Vec<u8>)> = conn
        .query_row(
            "SELECT hlc_phys_ms, hlc_counter, hlc_node_id, op_id
             FROM _skra_cell_hlc
             WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3",
            params![
                table_id.as_bytes().as_slice(),
                record_id.as_bytes().as_slice(),
                column_id.as_bytes().as_slice(),
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    decode_hlc_op_opt(row)
}

pub(crate) fn upsert_cell_hlc(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
    hlc: &HlcTimestamp,
    op_id: OpId,
) -> Result<(), StorageError> {
    let phys = i64::try_from(hlc.physical_ms).unwrap_or(i64::MAX);
    let cnt = i64::from(hlc.counter);
    conn.execute(
        "INSERT INTO _skra_cell_hlc(
            table_id, record_id, column_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(table_id, record_id, column_id) DO UPDATE SET
            hlc_phys_ms = excluded.hlc_phys_ms,
            hlc_counter = excluded.hlc_counter,
            hlc_node_id = excluded.hlc_node_id,
            op_id       = excluded.op_id",
        params![
            table_id.as_bytes().as_slice(),
            record_id.as_bytes().as_slice(),
            column_id.as_bytes().as_slice(),
            phys,
            cnt,
            hlc.node_id.as_str(),
            op_id.as_bytes().as_slice(),
        ],
    )?;
    Ok(())
}

pub(crate) fn load_record_hlc(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
) -> Result<Option<(String, HlcTimestamp, OpId)>, StorageError> {
    let row: Option<(String, i64, i64, String, Vec<u8>)> = conn
        .query_row(
            "SELECT state, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
             FROM _skra_record_hlc
             WHERE table_id = ?1 AND record_id = ?2",
            params![
                table_id.as_bytes().as_slice(),
                record_id.as_bytes().as_slice(),
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    match row {
        Some((state, phys, cnt, node_s, op_b)) => {
            let node_id = NodeId::new(node_s)
                .ok_or_else(|| StorageError::CorruptedCatalog("invalid hlc_node_id".to_owned()))?;
            Ok(Some((
                state,
                HlcTimestamp {
                    physical_ms: u64::try_from(phys).unwrap_or(0),
                    counter: u32::try_from(cnt).unwrap_or(0),
                    node_id,
                },
                OpId::from_slice(&op_b)?,
            )))
        }
        None => Ok(None),
    }
}

pub(crate) fn upsert_record_hlc(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
    state: &str,
    hlc: &HlcTimestamp,
    op_id: OpId,
) -> Result<(), StorageError> {
    let phys = i64::try_from(hlc.physical_ms).unwrap_or(i64::MAX);
    let cnt = i64::from(hlc.counter);
    conn.execute(
        "INSERT INTO _skra_record_hlc(
            table_id, record_id, state, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(table_id, record_id) DO UPDATE SET
            state       = excluded.state,
            hlc_phys_ms = excluded.hlc_phys_ms,
            hlc_counter = excluded.hlc_counter,
            hlc_node_id = excluded.hlc_node_id,
            op_id       = excluded.op_id",
        params![
            table_id.as_bytes().as_slice(),
            record_id.as_bytes().as_slice(),
            state,
            phys,
            cnt,
            hlc.node_id.as_str(),
            op_id.as_bytes().as_slice(),
        ],
    )?;
    Ok(())
}

pub(crate) fn load_link_hlc(
    conn: &Connection,
    relation_id: RelationId,
    source_id: RecordId,
    target_id: RecordId,
) -> Result<Option<(bool, i64, HlcTimestamp, OpId)>, StorageError> {
    let row: Option<(i64, i64, i64, i64, String, Vec<u8>)> = conn
        .query_row(
            "SELECT is_linked, sort_order, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
             FROM _skra_link_hlc
             WHERE relation_id = ?1 AND source_id = ?2 AND target_id = ?3",
            params![
                relation_id.as_bytes().as_slice(),
                source_id.as_bytes().as_slice(),
                target_id.as_bytes().as_slice(),
            ],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    match row {
        Some((linked, sort_order, phys, cnt, node_s, op_b)) => {
            let node_id = NodeId::new(node_s)
                .ok_or_else(|| StorageError::CorruptedCatalog("invalid hlc_node_id".to_owned()))?;
            Ok(Some((
                linked != 0,
                sort_order,
                HlcTimestamp {
                    physical_ms: u64::try_from(phys).unwrap_or(0),
                    counter: u32::try_from(cnt).unwrap_or(0),
                    node_id,
                },
                OpId::from_slice(&op_b)?,
            )))
        }
        None => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn upsert_link_hlc(
    conn: &Connection,
    relation_id: RelationId,
    source_id: RecordId,
    target_id: RecordId,
    is_linked: bool,
    sort_order: i64,
    hlc: &HlcTimestamp,
    op_id: OpId,
) -> Result<(), StorageError> {
    let phys = i64::try_from(hlc.physical_ms).unwrap_or(i64::MAX);
    let cnt = i64::from(hlc.counter);
    conn.execute(
        "INSERT INTO _skra_link_hlc(
            relation_id, source_id, target_id, is_linked, sort_order,
            hlc_phys_ms, hlc_counter, hlc_node_id, op_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(relation_id, source_id, target_id) DO UPDATE SET
            is_linked   = excluded.is_linked,
            sort_order  = excluded.sort_order,
            hlc_phys_ms = excluded.hlc_phys_ms,
            hlc_counter = excluded.hlc_counter,
            hlc_node_id = excluded.hlc_node_id,
            op_id       = excluded.op_id",
        params![
            relation_id.as_bytes().as_slice(),
            source_id.as_bytes().as_slice(),
            target_id.as_bytes().as_slice(),
            i64::from(is_linked),
            sort_order,
            phys,
            cnt,
            hlc.node_id.as_str(),
            op_id.as_bytes().as_slice(),
        ],
    )?;
    Ok(())
}

pub(crate) fn load_schema_hlc(
    conn: &Connection,
    entity_kind: &str,
    entity_id: &[u8; 16],
    attr: &str,
) -> Result<Option<(HlcTimestamp, OpId)>, StorageError> {
    let row: Option<(i64, i64, String, Vec<u8>)> = conn
        .query_row(
            "SELECT hlc_phys_ms, hlc_counter, hlc_node_id, op_id
             FROM _skra_schema_hlc
             WHERE entity_kind = ?1 AND entity_id = ?2 AND attr = ?3",
            params![entity_kind, entity_id.as_slice(), attr],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    decode_hlc_op_opt(row)
}

pub(crate) fn upsert_schema_hlc(
    conn: &Connection,
    entity_kind: &str,
    entity_id: &[u8; 16],
    attr: &str,
    hlc: &HlcTimestamp,
    op_id: OpId,
) -> Result<(), StorageError> {
    let phys = i64::try_from(hlc.physical_ms).unwrap_or(i64::MAX);
    let cnt = i64::from(hlc.counter);
    conn.execute(
        "INSERT INTO _skra_schema_hlc(
            entity_kind, entity_id, attr, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(entity_kind, entity_id, attr) DO UPDATE SET
            hlc_phys_ms = excluded.hlc_phys_ms,
            hlc_counter = excluded.hlc_counter,
            hlc_node_id = excluded.hlc_node_id,
            op_id       = excluded.op_id",
        params![
            entity_kind,
            entity_id.as_slice(),
            attr,
            phys,
            cnt,
            hlc.node_id.as_str(),
            op_id.as_bytes().as_slice(),
        ],
    )?;
    Ok(())
}

/// Checks whether `(incoming_hlc, incoming_op_id)` strictly wins over `(existing_hlc, existing_op_id)`.
#[must_use]
pub(crate) fn hlc_op_wins(
    incoming_hlc: &HlcTimestamp,
    incoming_op_id: OpId,
    existing_hlc: &HlcTimestamp,
    existing_op_id: OpId,
) -> bool {
    (incoming_hlc, incoming_op_id) > (existing_hlc, existing_op_id)
}

fn decode_hlc_op_opt(
    row: Option<(i64, i64, String, Vec<u8>)>,
) -> Result<Option<(HlcTimestamp, OpId)>, StorageError> {
    match row {
        Some((phys, cnt, node_s, op_b)) => {
            let node_id = NodeId::new(node_s)
                .ok_or_else(|| StorageError::CorruptedCatalog("invalid hlc_node_id".to_owned()))?;
            Ok(Some((
                HlcTimestamp {
                    physical_ms: u64::try_from(phys).unwrap_or(0),
                    counter: u32::try_from(cnt).unwrap_or(0),
                    node_id,
                },
                OpId::from_slice(&op_b)?,
            )))
        }
        None => Ok(None),
    }
}
