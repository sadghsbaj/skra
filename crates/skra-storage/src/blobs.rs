//! Tiered content-addressed BLAKE3 blob store (`< 64 KiB` inline in `_skra_blobs`,
//! `>= 64 KiB` crash-safe external files under `blobs/<2-hex>/<blake3>`) with atomic,
//! durable, symlink-safe mark-and-sweep GC.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use skra_model::{BlobHash, FieldType};

use crate::bundle::{BundlePaths, atomic_write};
use crate::catalog::{self, now_ms};
use crate::ddl::quote_ident;
use crate::error::StorageError;

/// Threshold separating inline SQLite blobs (`< 64 KiB`) from external sharded files (`>= 64 KiB`).
pub const INLINE_BLOB_THRESHOLD_BYTES: usize = 64 * 1024;

/// Storage tier chosen for a content-addressed blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobTier {
    /// Stored directly inside `_skra_blobs.inline_data`.
    Inline,
    /// Stored immutably at `blobs/<2-hex>/<blake3-hex>`.
    External,
}

/// Metadata describing a persisted blob in `_skra_blobs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobMeta {
    /// 32-byte BLAKE3 content hash.
    pub hash: BlobHash,
    /// MIME type string (e.g., `"application/pdf"`, `"image/webp"`).
    pub mime_type: String,
    /// Optional original filename hint.
    pub original_name: Option<String>,
    /// Payload size in bytes.
    pub size_bytes: u64,
    /// Inline vs. external storage tier.
    pub tier: BlobTier,
    /// Creation / last-upload timestamp (UTC ms).
    pub created_at: i64,
}

/// Summary returned by [`gc_blobs`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcReport {
    /// Number of unreferenced blob rows removed from `_skra_blobs`.
    pub removed_catalog_entries: u64,
    /// Number of external blob files removed from `blobs/` (plus stale `tmp/` files).
    pub removed_external_files: u64,
    /// Total bytes reclaimed across removed blobs.
    pub reclaimed_bytes: u64,
}

/// Returns the filesystem path for an external blob hash (`blobs/<ab>/<hash>`).
pub(crate) fn external_blob_path(paths: &BundlePaths, hash: BlobHash) -> PathBuf {
    paths.blobs.join(hash.shard_prefix()).join(hash.to_hex())
}

/// RAII guard restoring `PRAGMA synchronous = NORMAL` after durable `FULL` operations.
struct SyncFullGuard<'a> {
    conn: &'a mut Connection,
    restore_normal: bool,
}

impl<'a> SyncFullGuard<'a> {
    fn enter(conn: &'a mut Connection) -> Result<Self, StorageError> {
        let prev: i64 = conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
        let guard = Self {
            conn,
            restore_normal: prev == 1,
        };
        guard.conn.pragma_update(None, "synchronous", "FULL")?;
        Ok(guard)
    }

    fn conn_mut(&mut self) -> &mut Connection {
        self.conn
    }
}

impl Drop for SyncFullGuard<'_> {
    fn drop(&mut self) {
        if self.restore_normal {
            let _ = self.conn.pragma_update(None, "synchronous", "NORMAL");
        }
    }
}

/// Checks whether an existing external blob file on disk is intact and matches `expected_hash`.
fn external_file_is_intact(path: &PathBuf, expected_hash: BlobHash, expected_len: usize) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() || meta.len() != u64::try_from(expected_len).unwrap_or(u64::MAX)
    {
        return false;
    }
    fs::read(path)
        .is_ok_and(|bytes| BlobHash::from_bytes(*blake3::hash(&bytes).as_bytes()) == expected_hash)
}

/// Stores a content-addressed blob with automatic deduplication, corruption self-healing,
/// GC grace-period refresh on re-upload, and crash-safe write ordering.
///
/// External blobs (`>= 64 KiB`) are staged in `tmp/`, `fsync`ed, and atomically renamed into
/// `blobs/<2-hex>/<hash>` *before* committing the catalog row to SQLite.
pub(crate) fn put_blob(
    conn: &mut Connection,
    paths: &BundlePaths,
    mime_type: &str,
    original_name: Option<&str>,
    data: &[u8],
    thumbnail: Option<&[u8]>,
) -> Result<BlobMeta, StorageError> {
    let raw_hash = blake3::hash(data);
    let hash = BlobHash::from_bytes(*raw_hash.as_bytes());
    let size_i64 = i64::try_from(data.len()).unwrap_or(i64::MAX);
    let tier = if data.len() < INLINE_BLOB_THRESHOLD_BYTES {
        BlobTier::Inline
    } else {
        BlobTier::External
    };

    if tier == BlobTier::External {
        let dest = external_blob_path(paths, hash);
        if !external_file_is_intact(&dest, hash, data.len()) {
            atomic_write(&paths.tmp, &dest, data)?;
        }
    }

    let ts = now_ms();
    let tier_str = match tier {
        BlobTier::Inline => "inline",
        BlobTier::External => "external",
    };
    let inline_param: Option<&[u8]> = match tier {
        BlobTier::Inline => Some(data),
        BlobTier::External => None,
    };

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    // Re-verify external file exists while holding the SQLite write lock to prevent
    // concurrent cross-process GC unlinks from leaving a dangling catalog row.
    if tier == BlobTier::External {
        let dest = external_blob_path(paths, hash);
        if !dest.exists() {
            atomic_write(&paths.tmp, &dest, data)?;
        }
    }

    // Refresh `created_at` on dedup hit so re-uploading an unreferenced blob resets its GC grace.
    tx.execute(
        "INSERT INTO _skra_blobs(
            blake3_hash, mime_type, original_name, size_bytes,
            storage_tier, inline_data, thumbnail_blob, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(blake3_hash) DO UPDATE SET created_at = excluded.created_at",
        params![
            hash.as_bytes().as_slice(),
            mime_type,
            original_name,
            size_i64,
            tier_str,
            inline_param,
            thumbnail,
            ts,
        ],
    )?;
    tx.commit()?;

    get_blob_meta(conn, hash)?.ok_or(StorageError::BlobNotFound(hash))
}

/// Fetches metadata for a blob without loading external file bytes.
pub(crate) fn get_blob_meta(
    conn: &Connection,
    hash: BlobHash,
) -> Result<Option<BlobMeta>, StorageError> {
    let row: Option<(String, Option<String>, i64, String, i64)> = conn
        .query_row(
            "SELECT mime_type, original_name, size_bytes, storage_tier, created_at
             FROM _skra_blobs WHERE blake3_hash = ?1",
            params![hash.as_bytes().as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;

    match row {
        None => Ok(None),
        Some((mime_type, original_name, size_i64, tier_str, created_at)) => {
            let tier = match tier_str.as_str() {
                "inline" => BlobTier::Inline,
                "external" => BlobTier::External,
                other => {
                    return Err(StorageError::CorruptedCatalog(format!(
                        "unknown storage_tier `{other}`"
                    )));
                }
            };
            Ok(Some(BlobMeta {
                hash,
                mime_type,
                original_name,
                size_bytes: u64::try_from(size_i64).unwrap_or(0),
                tier,
                created_at,
            }))
        }
    }
}

type BlobPayloadRow = (String, Option<String>, i64, String, Option<Vec<u8>>, i64);

/// Reads a blob's full payload and verifies both its recorded size and BLAKE3 integrity checksum.
pub(crate) fn get_blob(
    conn: &Connection,
    paths: &BundlePaths,
    hash: BlobHash,
) -> Result<(BlobMeta, Vec<u8>), StorageError> {
    let row: Option<BlobPayloadRow> = conn
        .query_row(
            "SELECT mime_type, original_name, size_bytes, storage_tier, inline_data, created_at
             FROM _skra_blobs WHERE blake3_hash = ?1",
            params![hash.as_bytes().as_slice()],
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

    let Some((mime_type, original_name, size_i64, tier_str, inline_data, created_at)) = row else {
        return Err(StorageError::BlobNotFound(hash));
    };

    let (tier, bytes) = match tier_str.as_str() {
        "inline" => {
            let data = inline_data.ok_or_else(|| {
                StorageError::CorruptedCatalog(format!("inline blob {hash} missing data"))
            })?;
            (BlobTier::Inline, data)
        }
        "external" => {
            let path = external_blob_path(paths, hash);
            let data = fs::read(&path).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    StorageError::BlobNotFound(hash)
                } else {
                    StorageError::io(&path, e)
                }
            })?;
            (BlobTier::External, data)
        }
        other => {
            return Err(StorageError::CorruptedCatalog(format!(
                "unknown storage_tier `{other}`"
            )));
        }
    };

    let actual_size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
    if actual_size != size_i64 {
        return Err(StorageError::CorruptedCatalog(format!(
            "blob {hash} size mismatch: catalog={size_i64}, actual={actual_size}"
        )));
    }

    let actual = BlobHash::from_bytes(*blake3::hash(&bytes).as_bytes());
    if actual != hash {
        return Err(StorageError::BlobCorrupted {
            expected: hash,
            actual,
        });
    }

    let meta = BlobMeta {
        hash,
        mime_type,
        original_name,
        size_bytes: u64::try_from(size_i64).unwrap_or(0),
        tier,
        created_at,
    };
    Ok((meta, bytes))
}

/// Atomic, durable, symlink-safe mark-and-sweep garbage collection reclaiming unreferenced
/// blobs older than `grace_period_ms`.
///
/// The entire reference scan, candidate selection, and catalog deletion runs inside a single
/// `BEGIN IMMEDIATE` transaction committed under `PRAGMA synchronous = FULL` so catalog
/// deletions are durable on disk before any external file is unlinked.
#[allow(clippy::too_many_lines)]
pub(crate) fn gc_blobs(
    conn: &mut Connection,
    paths: &BundlePaths,
    grace_period_ms: i64,
) -> Result<GcReport, StorageError> {
    let grace_clamped = grace_period_ms.max(0);
    let cutoff = now_ms().saturating_sub(grace_clamped);
    let grace_dur = Duration::from_millis(u64::try_from(grace_clamped).unwrap_or(0));
    let mut report = GcReport::default();

    // 1. Atomic mark + durable catalog sweep inside a single IMMEDIATE transaction (synchronous=FULL).
    let (candidates, catalog_hashes) = {
        let mut sync_guard = SyncFullGuard::enter(conn)?;
        let tx = sync_guard
            .conn_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let referenced = collect_referenced_blob_hashes(&tx)?;

        let mut candidates: Vec<(BlobHash, BlobTier, u64)> = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT blake3_hash, storage_tier, size_bytes, created_at FROM _skra_blobs",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let hash_bytes: Vec<u8> = r.get(0)?;
                let hash = BlobHash::from_slice(&hash_bytes)?;
                let tier_s: String = r.get(1)?;
                let size_i64: i64 = r.get(2)?;
                let created_at: i64 = r.get(3)?;
                if created_at <= cutoff && !referenced.contains(&hash) {
                    let tier = if tier_s == "inline" {
                        BlobTier::Inline
                    } else {
                        BlobTier::External
                    };
                    candidates.push((hash, tier, u64::try_from(size_i64).unwrap_or(0)));
                }
            }
        }

        let has_sync_blobs: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_sync_blobs')",
            [],
            |r| r.get(0),
        )?;
        for (hash, _, size) in &candidates {
            tx.execute(
                "DELETE FROM _skra_blobs WHERE blake3_hash = ?1",
                params![hash.as_bytes().as_slice()],
            )?;
            if has_sync_blobs {
                let _ = tx.execute(
                    "UPDATE _skra_sync_blobs SET local_present = 0 WHERE blake3_hash = ?1",
                    params![hash.as_bytes().as_slice()],
                )?;
            }
            report.removed_catalog_entries = report.removed_catalog_entries.saturating_add(1);
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(*size);
        }

        let remaining_catalog = collect_all_catalog_blob_hashes(&tx)?;
        tx.commit()?;
        (candidates, remaining_catalog)
    };

    // 2. Remove external files corresponding to durably deleted catalog rows (never follow symlinks).
    for (hash, tier, _) in &candidates {
        if *tier == BlobTier::External {
            let path = external_blob_path(paths, *hash);
            if let Ok(meta) = fs::symlink_metadata(&path)
                && meta.file_type().is_file()
            {
                fs::remove_file(&path).map_err(|e| StorageError::io(&path, e))?;
                report.removed_external_files = report.removed_external_files.saturating_add(1);
            }
        }
    }

    // 3. Sweep orphan external files older than `grace_dur` without following symlinks.
    let now = SystemTime::now();
    if paths.blobs.exists() {
        for shard in fs::read_dir(&paths.blobs).map_err(|e| StorageError::io(&paths.blobs, e))? {
            let shard = shard.map_err(|e| StorageError::io(&paths.blobs, e))?;
            let shard_path = shard.path();
            let Ok(shard_meta) = fs::symlink_metadata(&shard_path) else {
                continue;
            };
            if !shard_meta.file_type().is_dir() {
                continue;
            }
            for entry in fs::read_dir(&shard_path).map_err(|e| StorageError::io(&shard_path, e))? {
                let entry = entry.map_err(|e| StorageError::io(&shard_path, e))?;
                let file_path = entry.path();
                let Ok(file_meta) = fs::symlink_metadata(&file_path) else {
                    continue;
                };
                if !file_meta.file_type().is_file() {
                    continue;
                }
                let keep = file_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|s| s.parse::<BlobHash>().ok())
                    .is_some_and(|h| catalog_hashes.contains(&h));
                let is_old_enough = grace_dur.is_zero()
                    || file_meta
                        .modified()
                        .ok()
                        .and_then(|m| now.duration_since(m).ok())
                        .is_some_and(|age| age >= grace_dur);
                if !keep && is_old_enough {
                    let meta_len = file_meta.len();
                    fs::remove_file(&file_path).map_err(|e| StorageError::io(&file_path, e))?;
                    report.removed_external_files = report.removed_external_files.saturating_add(1);
                    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(meta_len);
                }
            }
        }
    }

    // 4. Sweep stale temporary staging files in `tmp/` older than `grace_dur` (symlink-safe).
    if paths.tmp.exists() {
        for entry in fs::read_dir(&paths.tmp).map_err(|e| StorageError::io(&paths.tmp, e))? {
            let entry = entry.map_err(|e| StorageError::io(&paths.tmp, e))?;
            let file_path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&file_path) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }
            let is_stale = grace_dur.is_zero()
                || meta
                    .modified()
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .is_some_and(|age| age >= grace_dur);
            if is_stale {
                let len = meta.len();
                fs::remove_file(&file_path).map_err(|e| StorageError::io(&file_path, e))?;
                report.removed_external_files = report.removed_external_files.saturating_add(1);
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(len);
            }
        }
    }

    Ok(report)
}

fn collect_all_catalog_blob_hashes(conn: &Connection) -> Result<HashSet<BlobHash>, StorageError> {
    let mut stmt = conn.prepare("SELECT blake3_hash FROM _skra_blobs")?;
    let mut rows = stmt.query([])?;
    let mut out = HashSet::new();
    while let Some(r) = rows.next()? {
        let bytes: Vec<u8> = r.get(0)?;
        out.insert(BlobHash::from_slice(&bytes)?);
    }
    Ok(out)
}

fn collect_referenced_blob_hashes(conn: &Connection) -> Result<HashSet<BlobHash>, StorageError> {
    let mut referenced = HashSet::new();
    let tables = catalog::load_all_tables(conn)?;
    let cols = catalog::load_all_columns(conn)?;

    // 1. All Attachment columns across active & archived tables (including soft-deleted rows).
    for col in cols
        .iter()
        .filter(|c| c.field_type == FieldType::Attachment)
    {
        let Some(tbl) = tables.iter().find(|t| t.id == col.table_id) else {
            continue;
        };
        let tbl_q = quote_ident(&tbl.physical_name);
        let col_q = quote_ident(&col.physical_name);
        let mut stmt = conn.prepare(&format!(
            "SELECT {col_q} FROM {tbl_q} WHERE {col_q} IS NOT NULL"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let json_str: String = r.get(0)?;
            if let Ok(hexes) = serde_json::from_str::<Vec<String>>(&json_str) {
                for h in hexes {
                    if let Ok(bh) = h.parse::<BlobHash>() {
                        referenced.insert(bh);
                    }
                }
            }
        }
    }

    // 2. Column default values (`_skra_columns.default_value_json`).
    let mut def_stmt = conn.prepare(
        "SELECT default_value_json FROM _skra_columns WHERE default_value_json IS NOT NULL",
    )?;
    let mut def_rows = def_stmt.query([])?;
    while let Some(r) = def_rows.next()? {
        let raw: String = r.get(0)?;
        scan_text_for_hex_hashes(&raw, &mut referenced);
    }

    // 3. Undo/Redo log entries (`_skra_undo_log`, including escaped JSON strings!).
    let mut undo_stmt =
        conn.prepare("SELECT forward_ops_json, inverse_ops_json FROM _skra_undo_log")?;
    let mut undo_rows = undo_stmt.query([])?;
    while let Some(r) = undo_rows.next()? {
        let fwd: String = r.get(0)?;
        let inv: String = r.get(1)?;
        scan_text_for_hex_hashes(&fwd, &mut referenced);
        scan_text_for_hex_hashes(&inv, &mut referenced);
    }

    // 4. Quarantine & soft warnings (`_skra_cell_issues`).
    let mut issue_stmt = conn.prepare("SELECT raw_value_json FROM _skra_cell_issues")?;
    let mut issue_rows = issue_stmt.query([])?;
    while let Some(r) = issue_rows.next()? {
        let raw: String = r.get(0)?;
        scan_text_for_hex_hashes(&raw, &mut referenced);
    }

    // 5. Unsynced operation log payloads (`_skra_oplog`).
    let mut op_stmt =
        conn.prepare("SELECT payload_json FROM _skra_oplog WHERE synced_batch IS NULL")?;
    let mut op_rows = op_stmt.query([])?;
    while let Some(r) = op_rows.next()? {
        let payload: String = r.get(0)?;
        scan_text_for_hex_hashes(&payload, &mut referenced);
    }

    // 6. Superseded conflict values (`_skra_conflicts`).
    let mut conf_stmt = conn.prepare("SELECT loser_value_json FROM _skra_conflicts")?;
    let mut conf_rows = conf_stmt.query([])?;
    while let Some(r) = conf_rows.next()? {
        let loser: String = r.get(0)?;
        scan_text_for_hex_hashes(&loser, &mut referenced);
    }

    // 7. Deferred out-of-order sync ops (`_skra_sync_pending`, Engine v4+).
    let has_pending: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_sync_pending')",
        [],
        |r| r.get(0),
    )?;
    if has_pending {
        let mut pend_stmt = conn.prepare("SELECT op_json FROM _skra_sync_pending")?;
        let mut pend_rows = pend_stmt.query([])?;
        while let Some(r) = pend_rows.next()? {
            let raw: String = r.get(0)?;
            scan_text_for_hex_hashes(&raw, &mut referenced);
        }
    }

    Ok(referenced)
}

/// Conservatively extracts any maximal 64-ASCII-hex-character run regardless of JSON
/// escaping depth (`"..."`, `\"...\"`, etc.) so Undo, quarantine, defaults, unsynced OpLog
/// entries, and conflicts never lose a referenced blob during GC.
fn scan_text_for_hex_hashes(text: &str, out: &mut HashSet<BlobHash>) {
    for run in text.as_bytes().split(|b| !b.is_ascii_hexdigit()) {
        if run.len() == 64
            && let Ok(s) = core::str::from_utf8(run)
            && let Ok(h) = s.parse::<BlobHash>()
        {
            out.insert(h);
        }
    }
}
