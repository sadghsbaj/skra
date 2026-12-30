//! Tiered content-addressed BLAKE3 blob store (`< 64 KiB` inline in `_skra_blobs`,
//! `>= 64 KiB` crash-safe external files under `blobs/<2-hex>/<blake3>`) with atomic,
//! durable, symlink-safe mark-and-sweep GC.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use skra_model::{BlobHash, FieldType};
use uuid::Uuid;

use crate::bundle::{BundlePaths, atomic_write, verify_real_dir_no_symlinks};
use crate::catalog::{self, now_ms};
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::exchange::{open_regular_file_nofollow, sync_dir, verify_output_path_safe};

/// Threshold separating inline SQLite blobs (`< 64 KiB`) from external sharded files (`>= 64 KiB`).
pub const INLINE_BLOB_THRESHOLD_BYTES: usize = 64 * 1024;

const STREAM_HASH_BUF_BYTES: usize = 64 * 1024;

#[cfg(unix)]
const fn o_nofollow_nonblock() -> i32 {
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

/// Opens an external blob file strictly without following symlinks and without blocking on FIFOs,
/// verifying that `blobs/`, `blobs/<ab>`, and the file itself are real regular objects.
pub(crate) fn open_external_blob_readonly(
    paths: &BundlePaths,
    hash: BlobHash,
) -> Result<File, StorageError> {
    let shard = hash.shard_prefix();
    verify_real_dir_no_symlinks(&paths.root, &["blobs", &shard])?;
    let path = external_blob_path(paths, hash);

    if let Ok(meta) = fs::symlink_metadata(&path) {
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
    }

    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(o_nofollow_nonblock());
    }

    let file = opts.open(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            StorageError::BlobNotFound(hash)
        } else {
            StorageError::io(&path, e)
        }
    })?;
    let meta = file.metadata().map_err(|e| StorageError::io(&path, e))?;
    if !meta.file_type().is_file() {
        return Err(StorageError::InvalidState {
            code: "expected_regular_file",
        });
    }
    Ok(file)
}

/// Stream-verifies an external blob file's size and BLAKE3 checksum using a fixed 64 KiB buffer
/// without following symlinks or loading the whole file into memory.
pub(crate) fn stream_verify_external_blob(
    paths: &BundlePaths,
    hash: BlobHash,
    expected_size: u64,
) -> Result<(), StorageError> {
    let file = open_external_blob_readonly(paths, hash)?;
    let path = external_blob_path(paths, hash);
    let meta = file.metadata().map_err(|e| StorageError::io(&path, e))?;
    if meta.len() != expected_size {
        return Err(StorageError::CorruptedCatalog(format!(
            "blob {hash} size mismatch: catalog={expected_size}, actual={}",
            meta.len()
        )));
    }

    let mut limited = file.take(expected_size.saturating_add(1));
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; STREAM_HASH_BUF_BYTES];
    let mut total_read = 0u64;
    loop {
        let n = limited
            .read(&mut buf)
            .map_err(|e| StorageError::io(&path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_read = total_read.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
    }

    if total_read != expected_size {
        return Err(StorageError::CorruptedCatalog(format!(
            "blob {hash} size mismatch: catalog={expected_size}, actual={total_read}"
        )));
    }

    let actual = BlobHash::from_bytes(*hasher.finalize().as_bytes());
    if actual != hash {
        return Err(StorageError::BlobCorrupted {
            expected: hash,
            actual,
        });
    }
    Ok(())
}

/// Returns `true` if `hash` exists in local `_skra_blobs` or in `_skra_sync_blobs` with
/// `remote_present = 1` (Engine v4+ lazy sync).
pub(crate) fn blob_exists_local_or_remote(
    conn: &Connection,
    hash: BlobHash,
) -> Result<bool, StorageError> {
    let local: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM _skra_blobs WHERE blake3_hash = ?1)",
        params![hash.as_bytes().as_slice()],
        |r| r.get(0),
    )?;
    if local {
        return Ok(true);
    }
    let has_sync_blobs: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_sync_blobs')",
        [],
        |r| r.get(0),
    )?;
    if !has_sync_blobs {
        return Ok(false);
    }
    let remote: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM _skra_sync_blobs WHERE blake3_hash = ?1 AND remote_present = 1)",
        params![hash.as_bytes().as_slice()],
        |r| r.get(0),
    )?;
    Ok(remote)
}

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

/// Checks whether an existing external blob file on disk is intact and matches `expected_hash`
/// using symlink-safe `O_NOFOLLOW | O_NONBLOCK` + streaming 64 KiB BLAKE3 hashing.
fn external_file_is_intact(
    paths: &BundlePaths,
    expected_hash: BlobHash,
    expected_len: usize,
) -> bool {
    let Ok(expected_u64) = u64::try_from(expected_len) else {
        return false;
    };
    stream_verify_external_blob(paths, expected_hash, expected_u64).is_ok()
}

/// Phase 1 of `put_blob_from_file`: streams a regular non-symlink file in 64 KiB chunks,
/// hashing incrementally with BLAKE3 and spilling directly to `paths.tmp` -> `blobs/<ab>/<hash>`
/// once the payload reaches `INLINE_BLOB_THRESHOLD_BYTES` (never buffering large blobs in RAM).
pub(crate) struct StagedFileBlob {
    pub(crate) hash: BlobHash,
    pub(crate) tier: BlobTier,
    pub(crate) size_bytes: u64,
    pub(crate) inline_bytes: Option<Vec<u8>>,
}

pub(crate) fn stage_blob_from_file(
    paths: &BundlePaths,
    src_path: &Path,
) -> Result<StagedFileBlob, StorageError> {
    let mut src = open_regular_file_nofollow(src_path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; STREAM_HASH_BUF_BYTES];
    let mut inline_acc: Vec<u8> = Vec::new();
    let mut staged_tmp: Option<(PathBuf, File)> = None;
    let mut total_bytes: u64 = 0;

    let stream_res = (|| -> Result<(), StorageError> {
        loop {
            let n = src
                .read(&mut buf)
                .map_err(|e| StorageError::io(src_path, e))?;
            if n == 0 {
                break;
            }
            let chunk = &buf[..n];
            hasher.update(chunk);
            total_bytes = total_bytes.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));

            if let Some((ref tmp_path, ref mut f)) = staged_tmp {
                f.write_all(chunk)
                    .map_err(|e| StorageError::io(tmp_path, e))?;
            } else if inline_acc.len().saturating_add(n) < INLINE_BLOB_THRESHOLD_BYTES {
                inline_acc.extend_from_slice(chunk);
            } else {
                verify_real_dir_no_symlinks(&paths.root, &["tmp"])?;
                fs::create_dir_all(&paths.tmp).map_err(|e| StorageError::io(&paths.tmp, e))?;
                let tmp_path = paths.tmp.join(format!("blob-{}.tmp", Uuid::now_v7()));
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                let mut f = opts
                    .open(&tmp_path)
                    .map_err(|e| StorageError::io(&tmp_path, e))?;
                if !inline_acc.is_empty() {
                    f.write_all(&inline_acc)
                        .map_err(|e| StorageError::io(&tmp_path, e))?;
                    inline_acc.clear();
                    inline_acc.shrink_to_fit();
                }
                f.write_all(chunk)
                    .map_err(|e| StorageError::io(&tmp_path, e))?;
                staged_tmp = Some((tmp_path, f));
            }
        }
        Ok(())
    })();

    if let Err(err) = stream_res {
        if let Some((tmp_path, _)) = staged_tmp {
            let _ = fs::remove_file(&tmp_path);
        }
        return Err(err);
    }

    let hash = BlobHash::from_bytes(*hasher.finalize().as_bytes());
    if let Some((tmp_path, file)) = staged_tmp {
        let publish_res = (|| -> Result<(), StorageError> {
            file.sync_all()
                .map_err(|e| StorageError::io(&tmp_path, e))?;
            drop(file);
            let shard = hash.shard_prefix();
            verify_real_dir_no_symlinks(&paths.root, &["blobs", &shard])?;
            let dest = external_blob_path(paths, hash);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| StorageError::io(parent, e))?;
            }
            if stream_verify_external_blob(paths, hash, total_bytes).is_ok() {
                let _ = fs::remove_file(&tmp_path);
            } else {
                fs::rename(&tmp_path, &dest).map_err(|e| StorageError::io(&dest, e))?;
                if let Some(parent) = dest.parent() {
                    sync_dir(parent);
                }
            }
            Ok(())
        })();
        if let Err(err) = publish_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(StagedFileBlob {
            hash,
            tier: BlobTier::External,
            size_bytes: total_bytes,
            inline_bytes: None,
        })
    } else {
        Ok(StagedFileBlob {
            hash,
            tier: BlobTier::Inline,
            size_bytes: total_bytes,
            inline_bytes: Some(inline_acc),
        })
    }
}

/// Phase 2 of `put_blob_from_file`: commits a staged streaming blob into `_skra_blobs`.
pub(crate) fn commit_staged_file_blob(
    conn: &mut Connection,
    paths: &BundlePaths,
    staged: &StagedFileBlob,
    mime_type: &str,
    original_name: Option<&str>,
) -> Result<BlobMeta, StorageError> {
    let size_i64 = i64::try_from(staged.size_bytes).unwrap_or(i64::MAX);
    let ts = now_ms();
    let tier_str = match staged.tier {
        BlobTier::Inline => "inline",
        BlobTier::External => "external",
    };

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if staged.tier == BlobTier::External {
        let shard = staged.hash.shard_prefix();
        verify_real_dir_no_symlinks(&paths.root, &["blobs", &shard])?;
        let dest = external_blob_path(paths, staged.hash);
        let file_present = fs::symlink_metadata(&dest)
            .is_ok_and(|m| m.file_type().is_file() && m.len() == staged.size_bytes);
        if !file_present {
            return Err(StorageError::BlobNotFound(staged.hash));
        }
    }

    tx.execute(
        "INSERT INTO _skra_blobs(
            blake3_hash, mime_type, original_name, size_bytes,
            storage_tier, inline_data, thumbnail_blob, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7)
         ON CONFLICT(blake3_hash) DO UPDATE SET created_at = excluded.created_at",
        params![
            staged.hash.as_bytes().as_slice(),
            mime_type,
            original_name,
            size_i64,
            tier_str,
            staged.inline_bytes.as_deref(),
            ts,
        ],
    )?;
    tx.commit()?;

    get_blob_meta(conn, staged.hash)?.ok_or(StorageError::BlobNotFound(staged.hash))
}

/// Streams a blob directly to `dest_path` in 64 KiB chunks while verifying exact size and BLAKE3
/// hash before atomically renaming into place (rejects symlinks and live bundle targets).
#[allow(clippy::too_many_lines)]
pub(crate) fn export_blob_to_file(
    conn: &Connection,
    paths: &BundlePaths,
    hash: BlobHash,
    dest_path: &Path,
) -> Result<BlobMeta, StorageError> {
    let clean_dest = crate::exchange::strip_trailing_separators(dest_path);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, Some(&paths.root))?;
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
    let expected_u64 = u64::try_from(size_i64).map_err(|_| {
        StorageError::CorruptedCatalog(format!("negative size_bytes {size_i64} for blob {hash}"))
    })?;
    let tier = match tier_str.as_str() {
        "inline" => BlobTier::Inline,
        "external" => BlobTier::External,
        other => {
            return Err(StorageError::CorruptedCatalog(format!(
                "unknown storage_tier `{other}`"
            )));
        }
    };

    fs::create_dir_all(&parent).map_err(|e| StorageError::io(&parent, e))?;
    let staged = parent.join(format!(".skra-blob-export-{}.tmp", Uuid::now_v7()));

    let write_res = (|| -> Result<(), StorageError> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(o_nofollow_nonblock());
        }
        let mut out = opts
            .open(&staged)
            .map_err(|e| StorageError::io(&staged, e))?;
        let mut hasher = blake3::Hasher::new();
        let mut total_written = 0u64;

        match tier {
            BlobTier::Inline => {
                let bytes = inline_data.ok_or_else(|| {
                    StorageError::CorruptedCatalog(format!("inline blob {hash} missing data"))
                })?;
                hasher.update(&bytes);
                out.write_all(&bytes)
                    .map_err(|e| StorageError::io(&staged, e))?;
                total_written = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            }
            BlobTier::External => {
                let file = open_external_blob_readonly(paths, hash)?;
                let mut limited = file.take(expected_u64.saturating_add(1));
                let mut buf = vec![0u8; STREAM_HASH_BUF_BYTES];
                loop {
                    let n = limited
                        .read(&mut buf)
                        .map_err(|e| StorageError::io(&staged, e))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                    out.write_all(&buf[..n])
                        .map_err(|e| StorageError::io(&staged, e))?;
                    total_written =
                        total_written.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
                }
            }
        }

        if total_written != expected_u64 {
            return Err(StorageError::CorruptedCatalog(format!(
                "blob {hash} size mismatch: catalog={expected_u64}, actual={total_written}"
            )));
        }
        let actual = BlobHash::from_bytes(*hasher.finalize().as_bytes());
        if actual != hash {
            return Err(StorageError::BlobCorrupted {
                expected: hash,
                actual,
            });
        }
        out.sync_all().map_err(|e| StorageError::io(&staged, e))?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }
    if let Err(err) = verify_output_path_safe(&target_dest, Some(&paths.root)) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }
    if let Err(err) = fs::rename(&staged, &target_dest) {
        let _ = fs::remove_file(&staged);
        return Err(StorageError::io(&target_dest, err));
    }
    sync_dir(&parent);

    Ok(BlobMeta {
        hash,
        mime_type,
        original_name,
        size_bytes: expected_u64,
        tier,
        created_at,
    })
}

/// Phase 1 of `put_blob` (runs BEFORE locking the SQLite writer mutex): computes BLAKE3 hash
/// and durably stages external blobs (`>= 64 KiB`) into `blobs/<2-hex>/<hash>`.
pub(crate) fn stage_blob(
    paths: &BundlePaths,
    data: &[u8],
) -> Result<(BlobHash, BlobTier), StorageError> {
    let raw_hash = blake3::hash(data);
    let hash = BlobHash::from_bytes(*raw_hash.as_bytes());
    let tier = if data.len() < INLINE_BLOB_THRESHOLD_BYTES {
        BlobTier::Inline
    } else {
        BlobTier::External
    };

    if tier == BlobTier::External {
        let shard = hash.shard_prefix();
        verify_real_dir_no_symlinks(&paths.root, &["blobs", &shard])?;
        let dest = external_blob_path(paths, hash);
        if !external_file_is_intact(paths, hash, data.len()) {
            atomic_write(&paths.tmp, &dest, data)?;
        }
    }
    Ok((hash, tier))
}

/// Phase 2 of `put_blob` (runs under the SQLite writer lock): re-verifies external file presence
/// without following symlinks and commits the `_skra_blobs` catalog row.
#[allow(clippy::too_many_arguments)]
pub(crate) fn commit_blob(
    conn: &mut Connection,
    paths: &BundlePaths,
    hash: BlobHash,
    tier: BlobTier,
    mime_type: &str,
    original_name: Option<&str>,
    data: &[u8],
    thumbnail: Option<&[u8]>,
) -> Result<BlobMeta, StorageError> {
    let size_i64 = i64::try_from(data.len()).unwrap_or(i64::MAX);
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

    // Re-verify external file exists without following symlinks while holding the SQLite write
    // lock to prevent concurrent cross-process GC unlinks from leaving a dangling catalog row.
    if tier == BlobTier::External {
        let shard = hash.shard_prefix();
        verify_real_dir_no_symlinks(&paths.root, &["blobs", &shard])?;
        let dest = external_blob_path(paths, hash);
        let expected_u64 = u64::try_from(data.len()).unwrap_or(u64::MAX);
        let file_present = fs::symlink_metadata(&dest)
            .is_ok_and(|m| m.file_type().is_file() && m.len() == expected_u64);
        if !file_present {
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

    let expected_u64 = u64::try_from(size_i64).map_err(|_| {
        StorageError::CorruptedCatalog(format!("negative size_bytes {size_i64} for blob {hash}"))
    })?;

    let (tier, bytes) = match tier_str.as_str() {
        "inline" => {
            let data = inline_data.ok_or_else(|| {
                StorageError::CorruptedCatalog(format!("inline blob {hash} missing data"))
            })?;
            (BlobTier::Inline, data)
        }
        "external" => {
            let file = open_external_blob_readonly(paths, hash)?;
            let path = external_blob_path(paths, hash);
            let meta = file.metadata().map_err(|e| StorageError::io(&path, e))?;
            if meta.len() != expected_u64 {
                return Err(StorageError::CorruptedCatalog(format!(
                    "blob {hash} size mismatch: catalog={expected_u64}, actual={}",
                    meta.len()
                )));
            }
            let cap = usize::try_from(expected_u64).unwrap_or(0);
            let mut data = Vec::with_capacity(cap);
            file.take(expected_u64.saturating_add(1))
                .read_to_end(&mut data)
                .map_err(|e| StorageError::io(&path, e))?;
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

pub(crate) type GcDbSweepResult = (GcReport, Vec<(BlobHash, BlobTier)>, HashSet<BlobHash>);

/// Step 1 of `gc_blobs` (under the writer lock): atomic mark + durable catalog delete inside
/// a single `BEGIN IMMEDIATE` transaction under `PRAGMA synchronous = FULL`.
pub(crate) fn gc_blobs_mark_and_sweep_db(
    conn: &mut Connection,
    grace_period_ms: i64,
) -> Result<GcDbSweepResult, StorageError> {
    let grace_clamped = grace_period_ms.max(0);
    let cutoff = now_ms().saturating_sub(grace_clamped);
    let mut report = GcReport::default();

    let mut sync_guard = SyncFullGuard::enter(conn)?;
    let tx = sync_guard
        .conn_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let referenced = collect_referenced_blob_hashes(&tx)?;

    let mut candidates: Vec<(BlobHash, BlobTier, u64)> = Vec::new();
    {
        let mut stmt = tx
            .prepare("SELECT blake3_hash, storage_tier, size_bytes, created_at FROM _skra_blobs")?;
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

    let candidate_tiers = candidates.into_iter().map(|(h, t, _)| (h, t)).collect();
    Ok((report, candidate_tiers, remaining_catalog))
}

/// Checks under a brief `BEGIN IMMEDIATE` write lock that `hash` is NOT present in `_skra_blobs`
/// and unlinks `path` (if it is a regular non-symlink file) before releasing the write lock,
/// preventing cross-process `put_blob` vs. `gc_blobs` races.
pub(crate) fn unlink_external_blob_if_unreferenced(
    conn: &mut Connection,
    hash: BlobHash,
    path: &Path,
) -> Result<bool, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let not_referenced: bool = tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM _skra_blobs WHERE blake3_hash = ?1)",
        params![hash.as_bytes().as_slice()],
        |r| r.get(0),
    )?;
    let mut removed = false;
    if not_referenced
        && let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_file()
    {
        match fs::remove_file(path) {
            Ok(()) => removed = true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(StorageError::io(path, err)),
        }
    }
    tx.commit()?;
    Ok(removed)
}

/// Steps 2-4 of `gc_blobs` (runs WITHOUT holding the writer lock across directory walks):
/// removes unreferenced external files and stale `tmp/` entries without following symlinks,
/// verifying each external blob hash via `unlink_if_unreferenced` under a brief write lock.
pub(crate) fn gc_blobs_sweep_fs<F>(
    paths: &BundlePaths,
    grace_period_ms: i64,
    report: &mut GcReport,
    candidates: &[(BlobHash, BlobTier)],
    catalog_hashes: &HashSet<BlobHash>,
    mut unlink_if_unreferenced: F,
) -> Result<(), StorageError>
where
    F: FnMut(BlobHash, &Path) -> Result<bool, StorageError>,
{
    let grace_clamped = grace_period_ms.max(0);
    let grace_dur = Duration::from_millis(u64::try_from(grace_clamped).unwrap_or(0));

    // 2. Remove external files corresponding to durably deleted catalog rows (never follow symlinks).
    for (hash, tier) in candidates {
        if *tier == BlobTier::External {
            let shard = hash.shard_prefix();
            verify_real_dir_no_symlinks(&paths.root, &["blobs", &shard])?;
            let path = external_blob_path(paths, *hash);
            if let Ok(meta) = fs::symlink_metadata(&path)
                && meta.file_type().is_file()
                && unlink_if_unreferenced(*hash, &path)?
            {
                report.removed_external_files = report.removed_external_files.saturating_add(1);
            }
        }
    }

    // 3. Sweep orphan external files older than `grace_dur` without following symlinks.
    let now = SystemTime::now();
    verify_real_dir_no_symlinks(&paths.root, &["blobs"])?;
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
                let parsed_hash = file_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|s| s.parse::<BlobHash>().ok());
                let keep = parsed_hash.is_some_and(|h| catalog_hashes.contains(&h));
                let is_old_enough = grace_dur.is_zero()
                    || file_meta
                        .modified()
                        .ok()
                        .and_then(|m| now.duration_since(m).ok())
                        .is_some_and(|age| age >= grace_dur);
                if !keep && is_old_enough {
                    let meta_len = file_meta.len();
                    let removed = match parsed_hash {
                        Some(h) => unlink_if_unreferenced(h, &file_path)?,
                        None => match fs::remove_file(&file_path) {
                            Ok(()) => true,
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                            Err(e) => return Err(StorageError::io(&file_path, e)),
                        },
                    };
                    if removed {
                        report.removed_external_files =
                            report.removed_external_files.saturating_add(1);
                        report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(meta_len);
                    }
                }
            }
        }
    }

    // 4. Sweep stale temporary staging files in `tmp/` older than `grace_dur` (symlink-safe).
    verify_real_dir_no_symlinks(&paths.root, &["tmp"])?;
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
                match fs::remove_file(&file_path) {
                    Ok(()) => {
                        report.removed_external_files =
                            report.removed_external_files.saturating_add(1);
                        report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(len);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(StorageError::io(&file_path, e)),
                }
            }
        }
    }

    Ok(())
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
