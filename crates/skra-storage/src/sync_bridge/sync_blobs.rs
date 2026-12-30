//! Sync bridge helpers for lazy blob manifest tracking and `_skra_schema_hlc` watermark
//! export/restore on [`Database`].

use rusqlite::{OptionalExtension, params};
use skra_model::{BlobHash, HlcTimestamp, NodeId, OpId};

use super::schema_v4::{has_sync_v4_tables, upsert_schema_hlc_monotonic};
use super::{SchemaHlcWatermark, SyncBlobEntry};
use crate::Database;
use crate::blobs::{self, BlobMeta};
use crate::catalog::now_ms;
use crate::error::StorageError;

impl Database {
    /// Lists all locally stored blobs in `_skra_blobs`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_local_blobs(&self) -> Result<Vec<BlobMeta>, StorageError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare(
                "SELECT blake3_hash, mime_type, original_name, size_bytes, storage_tier, created_at
                 FROM _skra_blobs
                 ORDER BY created_at ASC",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let hb: Vec<u8> = r.get(0)?;
                let tier_s: String = r.get(4)?;
                out.push(BlobMeta {
                    hash: BlobHash::from_slice(&hb)?,
                    mime_type: r.get(1)?,
                    original_name: r.get(2)?,
                    size_bytes: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                    tier: if tier_s == "inline" {
                        blobs::BlobTier::Inline
                    } else {
                        blobs::BlobTier::External
                    },
                    created_at: r.get(5)?,
                });
            }
            Ok(out)
        })
    }

    /// Returns `true` if `hash` is present locally (metadata-only check on `_skra_blobs` plus
    /// `symlink_metadata` file presence check for external tier, zero file reads or re-hashing).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn has_local_blob(&self, hash: BlobHash) -> Result<bool, StorageError> {
        let tier_opt: Option<String> = self.with_reader(|conn| {
            conn.query_row(
                "SELECT storage_tier FROM _skra_blobs WHERE blake3_hash = ?1",
                params![hash.as_bytes().as_slice()],
                |r| r.get(0),
            )
            .optional()
            .map_err(StorageError::from)
        })?;
        let Some(tier) = tier_opt else {
            return Ok(false);
        };
        if tier == "external" {
            let path = blobs::external_blob_path(&self.paths, hash);
            Ok(std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()))
        } else {
            Ok(true)
        }
    }

    /// Lists locally stored blobs not yet marked `remote_present = 1` in `_skra_sync_blobs`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_unpushed_local_blobs(&self) -> Result<Vec<BlobMeta>, StorageError> {
        self.with_reader(|conn| {
            let sql = if has_sync_v4_tables(conn)? {
                "SELECT b.blake3_hash, b.mime_type, b.original_name, b.size_bytes,
                        b.storage_tier, b.created_at
                 FROM _skra_blobs b
                 LEFT JOIN _skra_sync_blobs s ON s.blake3_hash = b.blake3_hash
                 WHERE COALESCE(s.remote_present, 0) = 0
                 ORDER BY b.created_at ASC"
            } else {
                "SELECT blake3_hash, mime_type, original_name, size_bytes, storage_tier, created_at
                 FROM _skra_blobs
                 ORDER BY created_at ASC"
            };
            let mut stmt = conn.prepare(sql)?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let hb: Vec<u8> = r.get(0)?;
                let tier_s: String = r.get(4)?;
                out.push(BlobMeta {
                    hash: BlobHash::from_slice(&hb)?,
                    mime_type: r.get(1)?,
                    original_name: r.get(2)?,
                    size_bytes: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                    tier: if tier_s == "inline" {
                        blobs::BlobTier::Inline
                    } else {
                        blobs::BlobTier::External
                    },
                    created_at: r.get(5)?,
                });
            }
            Ok(out)
        })
    }

    /// Lists all persisted `_skra_schema_hlc` watermarks for embedding inside checkpoints.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or decode failure.
    pub fn list_schema_hlcs(&self) -> Result<Vec<SchemaHlcWatermark>, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(Vec::new());
            }
            let mut stmt = conn.prepare(
                "SELECT entity_kind, entity_id, attr, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
                 FROM _skra_schema_hlc
                 ORDER BY entity_kind ASC, entity_id ASC, attr ASC",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let entity_kind: String = r.get(0)?;
                let id_b: Vec<u8> = r.get(1)?;
                let entity_id: [u8; 16] = id_b.try_into().map_err(|_| {
                    StorageError::CorruptedCatalog("invalid schema_hlc entity_id".to_owned())
                })?;
                let attr: String = r.get(2)?;
                let phys: i64 = r.get(3)?;
                let cnt: i64 = r.get(4)?;
                let node_s: String = r.get(5)?;
                let op_b: Vec<u8> = r.get(6)?;
                let node_id = NodeId::new(node_s).ok_or_else(|| {
                    StorageError::CorruptedCatalog("invalid schema_hlc node_id".to_owned())
                })?;
                out.push(SchemaHlcWatermark {
                    entity_kind,
                    entity_id,
                    attr,
                    hlc: HlcTimestamp {
                        physical_ms: u64::try_from(phys).unwrap_or(0),
                        counter: u32::try_from(cnt).unwrap_or(0),
                        node_id,
                    },
                    op_id: OpId::from_slice(&op_b)?,
                });
            }
            Ok(out)
        })
    }

    /// Replaces `_skra_schema_hlc` with the exact watermarks exported in a checkpoint
    /// (clearing any synthetic `ReorderColumns` / Phase-B HLC entries written during replay).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn restore_schema_hlcs(&self, entries: &[SchemaHlcWatermark]) -> Result<(), StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM _skra_schema_hlc", [])?;
        for entry in entries {
            upsert_schema_hlc_monotonic(
                &tx,
                &entry.entity_kind,
                &entry.entity_id,
                &entry.attr,
                &entry.hlc,
                entry.op_id,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Tracks a remote blob's metadata in `_skra_sync_blobs` without downloading bytes (Lazy Sync).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn record_remote_blob_manifest(
        &self,
        hash: BlobHash,
        mime_type: &str,
        original_name: Option<&str>,
        size_bytes: u64,
    ) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let local_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM _skra_blobs WHERE blake3_hash = ?1)",
            params![hash.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        let sz = i64::try_from(size_bytes).unwrap_or(i64::MAX);
        conn.execute(
            "INSERT INTO _skra_sync_blobs(
                blake3_hash, remote_present, local_present, mime_type, original_name, size_bytes, updated_at
             ) VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(blake3_hash) DO UPDATE SET
                remote_present = 1,
                local_present  = MAX(local_present, excluded.local_present),
                mime_type      = excluded.mime_type,
                original_name  = COALESCE(excluded.original_name, original_name),
                size_bytes     = excluded.size_bytes,
                updated_at     = excluded.updated_at",
            params![
                hash.as_bytes().as_slice(),
                i64::from(local_exists),
                mime_type,
                original_name,
                sz,
                now_ms(),
            ],
        )?;
        Ok(())
    }

    /// Marks a local blob as uploaded to remote storage in `_skra_sync_blobs`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite write failure.
    pub fn mark_blob_uploaded_remote(&self, meta: &BlobMeta) -> Result<(), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        let sz = i64::try_from(meta.size_bytes).unwrap_or(i64::MAX);
        conn.execute(
            "INSERT INTO _skra_sync_blobs(
                blake3_hash, remote_present, local_present, mime_type, original_name, size_bytes, updated_at
             ) VALUES (?1, 1, 1, ?2, ?3, ?4, ?5)
             ON CONFLICT(blake3_hash) DO UPDATE SET
                remote_present = 1,
                local_present  = 1,
                updated_at     = excluded.updated_at",
            params![
                meta.hash.as_bytes().as_slice(),
                meta.mime_type,
                meta.original_name,
                sz,
                now_ms(),
            ],
        )?;
        Ok(())
    }

    /// Lists all remote blobs not yet downloaded locally (`remote_present = 1 AND local_present = 0`).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite query failure.
    pub fn list_lazy_remote_blobs(&self) -> Result<Vec<SyncBlobEntry>, StorageError> {
        self.with_reader(|conn| {
            if !has_sync_v4_tables(conn)? {
                return Ok(Vec::new());
            }
            let mut stmt = conn.prepare(
                "SELECT blake3_hash, remote_present, local_present, mime_type, original_name, size_bytes
                 FROM _skra_sync_blobs
                 WHERE remote_present = 1 AND local_present = 0
                 ORDER BY updated_at ASC",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let hb: Vec<u8> = r.get(0)?;
                out.push(SyncBlobEntry {
                    hash: BlobHash::from_slice(&hb)?,
                    remote_present: r.get::<_, i64>(1)? != 0,
                    local_present: r.get::<_, i64>(2)? != 0,
                    mime_type: r.get(3)?,
                    original_name: r.get(4)?,
                    size_bytes: u64::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
                });
            }
            Ok(out)
        })
    }
}
