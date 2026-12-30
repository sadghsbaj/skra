//! Portable `.skra` ZIP archive export/import (with zip-slip, symlink, decompression-bomb,
//! and BLAKE3 integrity guards) plus self-contained flat `.sqlite` snapshot export.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use skra_model::BlobHash;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::blobs::open_external_blob_readonly;
use crate::bundle::{
    BundleManifest, BundlePaths, StoragePolicy, create_online_backup, open_readonly_for_inspection,
    validate_header_readonly,
};
use crate::catalog;
use crate::error::StorageError;
use crate::exchange::{
    ensure_no_symlink_ancestors_collapsed, open_prechecked_zip_archive, open_regular_file_nofollow,
    strip_trailing_separators, sync_dir, verify_output_path_safe,
};
use crate::{Database, verify};

/// Hard cap on total ZIP entries accepted during `.skra` archive import.
pub const MAX_ARCHIVE_ENTRIES: usize = 50_000;

/// Hard cap on `manifest.json` uncompressed size (`1 MiB`).
pub const MAX_ARCHIVE_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Hard cap on `data.sqlite` uncompressed size (`128 MiB`).
pub const MAX_ARCHIVE_SQLITE_BYTES: u64 = 128 * 1024 * 1024;

/// Hard cap on a single external blob entry uncompressed size (`64 MiB`).
pub const MAX_ARCHIVE_BLOB_BYTES: u64 = 64 * 1024 * 1024;

/// Hard cap on total uncompressed bytes extracted from a `.skra` archive (`512 MiB`).
pub const MAX_ARCHIVE_TOTAL_BYTES: u64 = 512 * 1024 * 1024;

const STREAM_BUF_BYTES: usize = 64 * 1024;

/// Summary returned by [`export_skra_archive`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveExportSummary {
    /// Final `.skra` ZIP archive size in bytes.
    pub archive_bytes: u64,
    /// Uncompressed size of `data.sqlite` packaged into the archive.
    pub sqlite_bytes: u64,
    /// Number of external blobs packaged under `blobs/<ab>/<hash>`.
    pub external_blobs_exported: usize,
    /// Total uncompressed bytes across packaged external blobs.
    pub external_blobs_bytes: u64,
}

/// RAII guard removing a temporary file on drop unless disarmed.
struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
            remove_sqlite_sidecars(&self.path);
        }
    }
}

/// RAII guard removing a staging directory tree on drop unless disarmed.
struct StagingDirGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn remove_sqlite_sidecars(sqlite_path: &Path) {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut os = sqlite_path.as_os_str().to_os_string();
        os.push(suffix);
        let _ = fs::remove_file(Path::new(&os));
    }
}

/// Exports a self-contained single-file SQLite snapshot with `PRAGMA journal_mode = DELETE`
/// and zero `-wal`/`-shm` sidecars using the SQLite Online Backup API.
///
/// # Errors
/// Returns [`StorageError`] if `dest_sqlite` points to a symlink or live bundle file,
/// or if backup/checkpoint/rename fails.
pub fn export_flat_sqlite(db: &Database, dest_sqlite: &Path) -> Result<(), StorageError> {
    db.with_reader(|reader| export_flat_sqlite_on_conn(reader, db.bundle_paths(), dest_sqlite))
}

/// Exports a self-contained single-file SQLite snapshot strictly read-only from `bundle_dir`
/// without mutating the source bundle directory, WAL, or `tmp/`.
///
/// # Errors
/// Returns [`StorageError`] if the bundle is invalid, `dest_sqlite` is unsafe, or backup fails.
pub fn export_flat_sqlite_readonly(
    bundle_dir: &Path,
    dest_sqlite: &Path,
) -> Result<(), StorageError> {
    let paths = BundlePaths::new(bundle_dir);
    let (conn, _ver) = validate_header_readonly(&paths.sqlite)?;
    export_flat_sqlite_on_conn(&conn, &paths, dest_sqlite)
}

fn export_flat_sqlite_on_conn(
    reader: &Connection,
    paths: &BundlePaths,
    dest_sqlite: &Path,
) -> Result<(), StorageError> {
    let clean_dest = strip_trailing_separators(dest_sqlite);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, Some(&paths.root))?;
    fs::create_dir_all(&parent).map_err(|e| StorageError::io(&parent, e))?;

    let staged = parent.join(format!(".skra-flat-{}.sqlite.tmp", Uuid::now_v7()));
    let mut guard = TempFileGuard::new(staged.clone());

    create_online_backup(reader, &paths.sqlite, &staged)?;
    finalize_standalone_sqlite(&staged)?;

    verify_output_path_safe(&target_dest, Some(&paths.root))?;
    fs::rename(&staged, &target_dest).map_err(|e| StorageError::io(&target_dest, e))?;
    guard.disarm();
    remove_sqlite_sidecars(&staged);
    sync_dir(&parent);
    Ok(())
}

/// Switches a backed-up SQLite file to rollback `DELETE` journal mode, checkpoints any WAL,
/// deletes sidecar files, and fsyncs the standalone database file.
fn finalize_standalone_sqlite(sqlite_path: &Path) -> Result<(), StorageError> {
    {
        let conn = Connection::open(sqlite_path)?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        let _: (i64, i64, i64) = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        conn.pragma_update(None, "journal_mode", "DELETE")?;
    }
    remove_sqlite_sidecars(sqlite_path);
    let f = File::open(sqlite_path).map_err(|e| StorageError::io(sqlite_path, e))?;
    f.sync_all().map_err(|e| StorageError::io(sqlite_path, e))?;
    Ok(())
}

/// Exports a complete portable `.skra` ZIP archive (`manifest.json`, standalone `data.sqlite`,
/// and all verified external blobs under `blobs/<2hex>/<64hex>`).
///
/// Uses a read-only Online Backup snapshot so the database writer lock is never held during
/// ZIP compression.
///
/// # Errors
/// Returns [`StorageError`] if `dest_zip` is unsafe, online backup fails, any external blob
/// is missing or corrupted, or archive writing fails.
pub fn export_skra_archive(
    db: &Database,
    dest_zip: &Path,
) -> Result<ArchiveExportSummary, StorageError> {
    db.with_reader(|reader| export_skra_archive_on_conn(reader, db.bundle_paths(), dest_zip))
}

/// Exports a portable `.skra` ZIP archive strictly read-only from `bundle_dir` without mutating
/// the source bundle directory, WAL, or `tmp/` (staging temp files next to `dest_zip`).
///
/// # Errors
/// Returns [`StorageError`] if the bundle is invalid, `dest_zip` is unsafe, or archiving fails.
pub fn export_skra_archive_readonly(
    bundle_dir: &Path,
    dest_zip: &Path,
) -> Result<ArchiveExportSummary, StorageError> {
    let paths = BundlePaths::new(bundle_dir);
    let (conn, _ver) = validate_header_readonly(&paths.sqlite)?;
    export_skra_archive_on_conn(&conn, &paths, dest_zip)
}

fn export_skra_archive_on_conn(
    reader: &Connection,
    paths: &BundlePaths,
    dest_zip: &Path,
) -> Result<ArchiveExportSummary, StorageError> {
    let clean_dest = strip_trailing_separators(dest_zip);
    let (parent, target_dest) = verify_output_path_safe(&clean_dest, Some(&paths.root))?;
    fs::create_dir_all(&parent).map_err(|e| StorageError::io(&parent, e))?;

    let staged_sqlite = parent.join(format!(".skra-archive-src-{}.sqlite.tmp", Uuid::now_v7()));
    let _sqlite_guard = TempFileGuard::new(staged_sqlite.clone());

    // Step 1: Point-in-time online backup using a reader connection (no writer lock held!).
    create_online_backup(reader, &paths.sqlite, &staged_sqlite)?;
    finalize_standalone_sqlite(&staged_sqlite)?;

    // Step 2: Inspect the exact backed-up snapshot for authoritative manifest + external blobs.
    let (manifest, external_blobs) = read_snapshot_manifest_and_external_blobs(&staged_sqlite)?;
    let sqlite_bytes = fs::metadata(&staged_sqlite)
        .map_err(|e| StorageError::io(&staged_sqlite, e))?
        .len();

    // Step 3: Stream manifest, data.sqlite, and BLAKE3-verified external blobs into a temp ZIP.
    let staged_zip = parent.join(format!(".skra-archive-{}.tmp", Uuid::now_v7()));
    let mut zip_guard = TempFileGuard::new(staged_zip.clone());

    let (external_blobs_exported, external_blobs_bytes) = write_archive_zip(
        &staged_zip,
        &manifest,
        &staged_sqlite,
        paths,
        &external_blobs,
    )?;

    let archive_bytes = fs::metadata(&staged_zip)
        .map_err(|e| StorageError::io(&staged_zip, e))?
        .len();

    verify_output_path_safe(&target_dest, Some(&paths.root))?;
    fs::rename(&staged_zip, &target_dest).map_err(|e| StorageError::io(&target_dest, e))?;
    zip_guard.disarm();
    sync_dir(&parent);

    Ok(ArchiveExportSummary {
        archive_bytes,
        sqlite_bytes,
        external_blobs_exported,
        external_blobs_bytes,
    })
}

fn read_snapshot_manifest_and_external_blobs(
    sqlite_path: &Path,
) -> Result<(BundleManifest, Vec<(BlobHash, u64)>), StorageError> {
    let ro = open_readonly_for_inspection(sqlite_path)?;
    let raw_version: i32 = ro.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let format_version = u32::try_from(raw_version).unwrap_or(0);
    let manifest = catalog::read_manifest_from_meta(&ro, format_version)?;

    let mut stmt = ro.prepare(
        "SELECT blake3_hash, size_bytes
         FROM _skra_blobs
         WHERE storage_tier = 'external'
         ORDER BY blake3_hash ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut blobs = Vec::new();
    while let Some(r) = rows.next()? {
        let hash_bytes: Vec<u8> = r.get(0)?;
        let size_i64: i64 = r.get(1)?;
        let hash = BlobHash::from_slice(&hash_bytes)?;
        let size = u64::try_from(size_i64).unwrap_or(0);
        blobs.push((hash, size));
    }
    Ok((manifest, blobs))
}

fn write_archive_zip(
    staged_zip: &Path,
    manifest: &BundleManifest,
    staged_sqlite: &Path,
    paths: &BundlePaths,
    external_blobs: &[(BlobHash, u64)],
) -> Result<(usize, u64), StorageError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    let zip_file = opts
        .open(staged_zip)
        .map_err(|e| StorageError::io(staged_zip, e))?;

    let mut writer = ZipWriter::new(zip_file);
    let file_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o644);

    // 1. manifest.json
    let manifest_bytes = serde_json::to_vec_pretty(manifest)?;
    writer
        .start_file("manifest.json", file_opts)
        .map_err(|e| zip_io_err(staged_zip, &e))?;
    writer
        .write_all(&manifest_bytes)
        .map_err(|e| StorageError::io(staged_zip, e))?;

    // 2. data.sqlite
    writer
        .start_file("data.sqlite", file_opts)
        .map_err(|e| zip_io_err(staged_zip, &e))?;
    let mut sqlite_file =
        File::open(staged_sqlite).map_err(|e| StorageError::io(staged_sqlite, e))?;
    let mut buf = vec![0u8; STREAM_BUF_BYTES];
    loop {
        let n = sqlite_file
            .read(&mut buf)
            .map_err(|e| StorageError::io(staged_sqlite, e))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| StorageError::io(staged_zip, e))?;
    }

    // 3. External blobs with streaming BLAKE3 verification.
    let mut exported_count = 0usize;
    let mut exported_bytes = 0u64;
    for &(hash, expected_size) in external_blobs {
        let entry_name = format!("blobs/{}/{}", hash.shard_prefix(), hash.to_hex());
        let mut blob_file = open_external_blob_readonly(paths, hash)?;
        writer
            .start_file(&entry_name, file_opts)
            .map_err(|e| zip_io_err(staged_zip, &e))?;

        let mut hasher = blake3::Hasher::new();
        let mut read_total = 0u64;
        loop {
            let n = blob_file
                .read(&mut buf)
                .map_err(|e| StorageError::io(staged_zip, e))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            writer
                .write_all(&buf[..n])
                .map_err(|e| StorageError::io(staged_zip, e))?;
            read_total = read_total.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        }

        if read_total != expected_size {
            return Err(StorageError::CorruptedCatalog(format!(
                "blob {hash} size mismatch during archive export: catalog={expected_size}, actual={read_total}"
            )));
        }
        let actual = BlobHash::from_bytes(*hasher.finalize().as_bytes());
        if actual != hash {
            return Err(StorageError::BlobCorrupted {
                expected: hash,
                actual,
            });
        }
        exported_count += 1;
        exported_bytes = exported_bytes.saturating_add(read_total);
    }

    let inner_file = writer.finish().map_err(|e| zip_io_err(staged_zip, &e))?;
    inner_file
        .sync_all()
        .map_err(|e| StorageError::io(staged_zip, e))?;
    Ok((exported_count, exported_bytes))
}

/// Imports a `.skra` portable archive into a fresh (or empty) destination directory `dest_dir`.
///
/// Enforces strict zip-slip, symlink, Windows-reserved-name, entry-count, per-entry and total
/// streaming decompression limits, BLAKE3 checksum verification on every external blob, and
/// full `verify_database()` validation in an isolated staging directory before committing.
///
/// # Errors
/// Returns [`StorageError`] if the archive violates any security guard, fails integrity checks,
/// or if `dest_dir` already exists and is non-empty.
#[allow(clippy::too_many_lines)]
pub fn import_skra_archive(archive_path: &Path, dest_dir: &Path) -> Result<Database, StorageError> {
    let dest_clean = strip_trailing_separators(dest_dir);
    let collapsed_dest = ensure_no_symlink_ancestors_collapsed(&dest_clean)?;
    let dest_exists_empty = validate_import_destination(&collapsed_dest)?;
    let archive_file = open_regular_file_nofollow(archive_path)?;
    let archive_len = archive_file
        .metadata()
        .map_err(|e| StorageError::io(archive_path, e))?
        .len();
    if archive_len > MAX_ARCHIVE_TOTAL_BYTES {
        return Err(StorageError::InvalidState {
            code: "archive_decompression_limit",
        });
    }
    let mut archive =
        open_prechecked_zip_archive(archive_file, MAX_ARCHIVE_ENTRIES, archive_path, |e| {
            zip_io_err(archive_path, e)
        })?;

    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(StorageError::InvalidState {
            code: "archive_entry_limit",
        });
    }

    let parent = collapsed_dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| StorageError::io(parent, e))?;

    let staging_dir = parent.join(format!(".skra-import-staging-{}", Uuid::now_v7()));
    fs::create_dir_all(&staging_dir).map_err(|e| StorageError::io(&staging_dir, e))?;
    let mut staging_guard = StagingDirGuard::new(staging_dir.clone());

    let mut total_uncompressed = 0u64;
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut extracted_blobs: HashSet<BlobHash> = HashSet::new();
    let mut has_manifest = false;
    let mut has_sqlite = false;
    let mut buf = vec![0u8; STREAM_BUF_BYTES];

    for idx in 0..archive.len() {
        let entry = archive
            .by_index(idx)
            .map_err(|e| zip_io_err(archive_path, &e))?;

        // Reject Unix symlinks and special device/FIFO/socket mode bits.
        if entry.is_symlink() {
            return Err(StorageError::InvalidState {
                code: "archive_symlink_not_allowed",
            });
        }
        if let Some(mode) = entry.unix_mode() {
            let file_type_bits = mode & 0o170_000;
            if file_type_bits == 0o120_000 {
                return Err(StorageError::InvalidState {
                    code: "archive_symlink_not_allowed",
                });
            }
            if file_type_bits != 0 && file_type_bits != 0o100_000 && file_type_bits != 0o040_000 {
                return Err(StorageError::InvalidState {
                    code: "archive_special_file_not_allowed",
                });
            }
        }

        let raw_name = entry.name().to_owned();
        let entry_kind = classify_and_validate_entry_name(&raw_name, entry.is_dir())?;

        match entry_kind {
            ValidatedEntry::AllowedDir => {}
            ValidatedEntry::Manifest => {
                if !seen_files.insert(raw_name) {
                    return Err(StorageError::InvalidState {
                        code: "archive_duplicate_entry",
                    });
                }
                has_manifest = true;
                let dest = staging_dir.join("manifest.json");
                let written = extract_entry_bounded(
                    entry,
                    &dest,
                    MAX_ARCHIVE_MANIFEST_BYTES,
                    &mut total_uncompressed,
                    None,
                    &mut buf,
                )?;
                if written == 0 {
                    return Err(StorageError::InvalidState {
                        code: "archive_empty_manifest",
                    });
                }
            }
            ValidatedEntry::Sqlite => {
                if !seen_files.insert(raw_name) {
                    return Err(StorageError::InvalidState {
                        code: "archive_duplicate_entry",
                    });
                }
                has_sqlite = true;
                let dest = staging_dir.join("data.sqlite");
                let written = extract_entry_bounded(
                    entry,
                    &dest,
                    MAX_ARCHIVE_SQLITE_BYTES,
                    &mut total_uncompressed,
                    None,
                    &mut buf,
                )?;
                if written == 0 {
                    return Err(StorageError::InvalidState {
                        code: "archive_empty_sqlite",
                    });
                }
            }
            ValidatedEntry::ExternalBlob { shard, hash } => {
                if !seen_files.insert(raw_name) {
                    return Err(StorageError::InvalidState {
                        code: "archive_duplicate_entry",
                    });
                }
                let shard_dir = staging_dir.join("blobs").join(shard);
                fs::create_dir_all(&shard_dir).map_err(|e| StorageError::io(&shard_dir, e))?;
                let dest = shard_dir.join(hash.to_hex());
                extract_entry_bounded(
                    entry,
                    &dest,
                    MAX_ARCHIVE_BLOB_BYTES,
                    &mut total_uncompressed,
                    Some(hash),
                    &mut buf,
                )?;
                extracted_blobs.insert(hash);
            }
        }
    }

    if !has_manifest || !has_sqlite {
        return Err(StorageError::InvalidState {
            code: "archive_missing_required_entries",
        });
    }

    // Ensure standard bundle directories exist before running full read-only verification.
    let staging_paths = BundlePaths::new(&staging_dir);
    staging_paths.ensure_dirs()?;

    // Verify manifest JSON, SQLite header, manifest parity, exact external blob set,
    // full integrity, FK, catalog parity, trigger/table allowlist, and all blobs.
    let disk_manifest = crate::bundle::read_manifest(&staging_dir)?;
    let (ro_conn, ver) = validate_header_readonly(&staging_paths.sqlite)?;
    let meta_manifest = catalog::read_manifest_from_meta(&ro_conn, ver)?;
    if disk_manifest != meta_manifest {
        return Err(StorageError::IntegrityCheckFailed {
            details: "manifest.json does not match authoritative _skra_meta".to_owned(),
        });
    }

    // Reject any extra/orphan blob files not recorded as external blobs in `_skra_blobs`.
    let mut expected_external: HashSet<BlobHash> = HashSet::new();
    {
        let mut stmt = ro_conn
            .prepare("SELECT blake3_hash FROM _skra_blobs WHERE storage_tier = 'external'")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let hb: Vec<u8> = r.get(0)?;
            expected_external.insert(BlobHash::from_slice(&hb)?);
        }
    }
    if extracted_blobs != expected_external {
        return Err(StorageError::InvalidState {
            code: "archive_unexpected_entry",
        });
    }

    let report = verify::verify_database(&ro_conn, &staging_paths)?;
    drop(ro_conn);
    if !report.ok {
        let details = report
            .issues
            .iter()
            .map(|i| format!("[{}] {}", i.category, i.detail))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(StorageError::IntegrityCheckFailed { details });
    }

    // Security: downgrade all persisted scripts in imported archives to `untrusted` so
    // untrusted archives can never auto-execute triggers/actions on open.
    downgrade_imported_scripts_untrusted(&staging_paths.sqlite)?;

    // Re-verify collapsed destination right before rename, then atomically move staging into place.
    let _ = ensure_no_symlink_ancestors_collapsed(&collapsed_dest)?;
    if dest_exists_empty {
        if fs::rename(&staging_dir, &collapsed_dest).is_err() {
            fs::remove_dir(&collapsed_dest).map_err(|e| {
                if e.kind() == std::io::ErrorKind::DirectoryNotEmpty {
                    StorageError::AlreadyExists(collapsed_dest.clone())
                } else {
                    StorageError::io(&collapsed_dest, e)
                }
            })?;
            fs::rename(&staging_dir, &collapsed_dest)
                .map_err(|e| StorageError::io(&collapsed_dest, e))?;
        }
    } else {
        fs::rename(&staging_dir, &collapsed_dest)
            .map_err(|e| StorageError::io(&collapsed_dest, e))?;
    }
    staging_guard.disarm();
    sync_dir(parent);

    let outcome = Database::open(&collapsed_dest, StoragePolicy::default())?;
    Ok(outcome.db)
}

fn downgrade_imported_scripts_untrusted(sqlite_path: &Path) -> Result<(), StorageError> {
    let mut conn = Connection::open(sqlite_path)?;
    let has_scripts: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_scripts')",
        [],
        |r| r.get(0),
    )?;
    if has_scripts {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("UPDATE _skra_scripts SET trust_state = 'untrusted'", [])?;
        tx.commit()?;
    }
    drop(conn);
    remove_sqlite_sidecars(sqlite_path);
    Ok(())
}

enum ValidatedEntry {
    AllowedDir,
    Manifest,
    Sqlite,
    ExternalBlob { shard: String, hash: BlobHash },
}

fn validate_import_destination(dest_dir: &Path) -> Result<bool, StorageError> {
    match fs::symlink_metadata(dest_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(StorageError::InvalidState {
                    code: "symlink_not_allowed",
                });
            }
            if !meta.file_type().is_dir() {
                return Err(StorageError::AlreadyExists(dest_dir.to_path_buf()));
            }
            let mut entries = fs::read_dir(dest_dir).map_err(|e| StorageError::io(dest_dir, e))?;
            if entries.next().is_some() {
                return Err(StorageError::AlreadyExists(dest_dir.to_path_buf()));
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(StorageError::io(dest_dir, e)),
    }
}

fn classify_and_validate_entry_name(
    raw_name: &str,
    is_dir: bool,
) -> Result<ValidatedEntry, StorageError> {
    if raw_name.is_empty()
        || raw_name.starts_with('/')
        || raw_name.contains('\\')
        || raw_name.contains('\0')
        || raw_name.contains(':')
    {
        return Err(StorageError::InvalidState {
            code: "archive_path_traversal",
        });
    }

    let trimmed = if is_dir {
        raw_name.strip_suffix('/').unwrap_or(raw_name)
    } else {
        raw_name
    };
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains("//") {
        return Err(StorageError::InvalidState {
            code: "archive_path_traversal",
        });
    }

    let segments: Vec<&str> = trimmed.split('/').collect();
    for seg in &segments {
        if seg.is_empty() || *seg == "." || *seg == ".." || is_windows_reserved_name(seg) {
            return Err(StorageError::InvalidState {
                code: "archive_path_traversal",
            });
        }
    }

    if is_dir {
        return match segments.as_slice() {
            ["blobs"] => Ok(ValidatedEntry::AllowedDir),
            ["blobs", shard] if is_lower_hex(shard, 2) => Ok(ValidatedEntry::AllowedDir),
            _ => Err(StorageError::InvalidState {
                code: "archive_unexpected_entry",
            }),
        };
    }

    match segments.as_slice() {
        ["manifest.json"] => Ok(ValidatedEntry::Manifest),
        ["data.sqlite"] => Ok(ValidatedEntry::Sqlite),
        ["blobs", shard, hash_hex]
            if is_lower_hex(shard, 2)
                && is_lower_hex(hash_hex, 64)
                && hash_hex.starts_with(shard) =>
        {
            let hash = hash_hex
                .parse::<BlobHash>()
                .map_err(|_| StorageError::InvalidState {
                    code: "archive_unexpected_entry",
                })?;
            Ok(ValidatedEntry::ExternalBlob {
                shard: (*shard).to_owned(),
                hash,
            })
        }
        _ => Err(StorageError::InvalidState {
            code: "archive_unexpected_entry",
        }),
    }
}

fn is_lower_hex(s: &str, expected_len: usize) -> bool {
    s.len() == expected_len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_windows_reserved_name(segment: &str) -> bool {
    let base = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches([' ', '.'])
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

fn extract_entry_bounded<R: Read>(
    entry: R,
    dest: &Path,
    entry_cap: u64,
    total_uncompressed: &mut u64,
    expected_blob_hash: Option<BlobHash>,
    buf: &mut [u8],
) -> Result<u64, StorageError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    let mut out = opts.open(dest).map_err(|e| StorageError::io(dest, e))?;

    let mut limited = entry.take(entry_cap.saturating_add(1));
    let mut hasher = expected_blob_hash.map(|_| blake3::Hasher::new());
    let mut entry_bytes = 0u64;

    loop {
        let n = limited.read(buf).map_err(|e| StorageError::io(dest, e))?;
        if n == 0 {
            break;
        }
        let n_u64 = u64::try_from(n).unwrap_or(u64::MAX);
        entry_bytes = entry_bytes.saturating_add(n_u64);
        *total_uncompressed = total_uncompressed.saturating_add(n_u64);
        if entry_bytes > entry_cap || *total_uncompressed > MAX_ARCHIVE_TOTAL_BYTES {
            return Err(StorageError::InvalidState {
                code: "archive_decompression_limit",
            });
        }
        if let Some(h) = hasher.as_mut() {
            h.update(&buf[..n]);
        }
        out.write_all(&buf[..n])
            .map_err(|e| StorageError::io(dest, e))?;
    }

    out.sync_all().map_err(|e| StorageError::io(dest, e))?;

    if let (Some(expected), Some(h)) = (expected_blob_hash, hasher) {
        let actual = BlobHash::from_bytes(*h.finalize().as_bytes());
        if actual != expected {
            return Err(StorageError::BlobCorrupted { expected, actual });
        }
    }

    Ok(entry_bytes)
}

fn zip_io_err(path: &Path, err: &zip::result::ZipError) -> StorageError {
    StorageError::io(
        path,
        std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()),
    )
}
