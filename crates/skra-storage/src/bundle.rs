//! On-disk database bundle management, crash-atomic file writes, SQLite PRAGMA bootstrap,
//! engine format migrations, Online Backup API, and active cloud-sync folder detection.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::backup::Backup;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};
use skra_model::{DatabaseId, NodeId, SchemaVersion};
use uuid::Uuid;

use crate::catalog::{self, now_ms};
use crate::error::StorageError;
use crate::fts;

/// SQLite `PRAGMA application_id` identifying Skra databases (ASCII `"SKRA"`).
pub const SKRA_APPLICATION_ID: i32 = 0x534B_5241;

/// Current on-disk Skra catalog / engine format version stored in `PRAGMA user_version`.
pub const CATALOG_SCHEMA_VERSION: SchemaVersion = SchemaVersion(6);

/// Safety-first SQLite runtime policy for opening a Skra database bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoragePolicy {
    /// Enforce `PRAGMA journal_mode = WAL`.
    pub wal_mode: bool,
    /// Enforce `PRAGMA foreign_keys = ON`.
    pub enforce_foreign_keys: bool,
    /// Run `PRAGMA quick_check(1)` on open.
    pub verify_on_open: bool,
}

impl Default for StoragePolicy {
    fn default() -> Self {
        Self {
            wal_mode: true,
            enforce_foreign_keys: true,
            verify_on_open: true,
        }
    }
}

/// Configuration for creating a new Skra database bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateConfig {
    /// Human-readable database name stored in `_skra_meta` and `manifest.json`.
    pub name: String,
    /// Default locale tag (`"en"` or `"de"`).
    pub default_locale: String,
    /// Optional explicit database ID (used when joining an existing paired database).
    pub db_id: Option<DatabaseId>,
    /// Optional explicit replica `NodeId` (generated when omitted).
    pub local_node_id: Option<NodeId>,
    /// Runtime safety policy.
    pub policy: StoragePolicy,
}

impl CreateConfig {
    /// Creates a [`CreateConfig`] with default English locale and full safety policy.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            default_locale: "en".to_owned(),
            db_id: None,
            local_node_id: None,
            policy: StoragePolicy::default(),
        }
    }
}

/// Lightweight manifest persisted alongside `data.sqlite` for fast database listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleManifest {
    /// Engine format version.
    pub format_version: u32,
    /// Stable database identifier.
    pub db_id: DatabaseId,
    /// User-facing database name.
    pub name: String,
    /// Creation timestamp (UTC ms).
    pub created_at_ms: i64,
    /// Default locale tag (`"en"`, `"de"`, ...).
    pub default_locale: String,
}

/// Non-fatal warnings surfaced when opening or inspecting a database bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum OpenWarning {
    /// Live database bundle appears to sit inside a third-party cloud/file-sync folder
    /// (which risks SQLite WAL corruption; use Skra's own sync backend instead).
    LiveDatabaseInCloudSyncFolder {
        /// Detected provider or tool name (e.g., `"Syncthing"`, `"Dropbox"`, `"iCloud"`).
        detected_provider: String,
    },
    /// `manifest.json` was missing or corrupted and was regenerated (or differed on read-only inspect).
    ManifestRegenerated,
}

/// Filesystem paths belonging to a Skra database bundle directory.
#[derive(Clone, Debug)]
pub(crate) struct BundlePaths {
    pub(crate) root: PathBuf,
    pub(crate) sqlite: PathBuf,
    pub(crate) manifest: PathBuf,
    pub(crate) blobs: PathBuf,
    pub(crate) backups: PathBuf,
    pub(crate) tmp: PathBuf,
}

impl BundlePaths {
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            sqlite: root.join("data.sqlite"),
            manifest: root.join("manifest.json"),
            blobs: root.join("blobs"),
            backups: root.join("backups"),
            tmp: root.join("tmp"),
            root,
        }
    }

    pub(crate) fn ensure_dirs(&self) -> Result<(), StorageError> {
        verify_real_dir_no_symlinks(&self.root, &["blobs"])?;
        verify_real_dir_no_symlinks(&self.root, &["backups"])?;
        verify_real_dir_no_symlinks(&self.root, &["tmp"])?;
        for dir in [&self.root, &self.blobs, &self.backups, &self.tmp] {
            fs::create_dir_all(dir).map_err(|e| StorageError::io(dir, e))?;
        }
        Ok(())
    }

    pub(crate) fn cleanup_tmp(&self) -> Result<(), StorageError> {
        self.cleanup_tmp_older_than(Duration::from_secs(60))
    }

    pub(crate) fn cleanup_tmp_older_than(&self, max_age: Duration) -> Result<(), StorageError> {
        verify_real_dir_no_symlinks(&self.root, &["tmp"])?;
        if !self.tmp.exists() {
            return Ok(());
        }
        let now = SystemTime::now();
        for entry in fs::read_dir(&self.tmp).map_err(|e| StorageError::io(&self.tmp, e))? {
            let entry = entry.map_err(|e| StorageError::io(&self.tmp, e))?;
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_file() {
                let is_old_enough = max_age.is_zero()
                    || meta
                        .modified()
                        .ok()
                        .and_then(|m| now.duration_since(m).ok())
                        .is_some_and(|age| age >= max_age);
                if is_old_enough
                    && let Err(err) = fs::remove_file(&path)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(StorageError::io(&path, err));
                }
            }
        }
        Ok(())
    }
}

/// Verifies that every existing path component in `rel` under `root` is a real directory
/// and NOT a symlink (preventing symlink-following attacks on `tmp/`, `blobs/`, `blobs/<ab>`).
pub(crate) fn verify_real_dir_no_symlinks(root: &Path, rel: &[&str]) -> Result<(), StorageError> {
    let mut cur = root.to_path_buf();
    for comp in rel {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(StorageError::InvalidState {
                        code: "symlink_not_allowed",
                    });
                }
                if !meta.file_type().is_dir() {
                    return Err(StorageError::InvalidState {
                        code: "expected_directory",
                    });
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(StorageError::io(&cur, err)),
        }
    }
    Ok(())
}

fn verify_single_dir_not_symlink(dir: &Path) -> Result<(), StorageError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(StorageError::InvalidState {
                    code: "symlink_not_allowed",
                });
            }
            if !meta.file_type().is_dir() {
                return Err(StorageError::InvalidState {
                    code: "expected_directory",
                });
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(StorageError::io(dir, err)),
    }
}

/// Atomically writes `bytes` to `target` via staging inside `tmp_dir` + `sync_all` + `rename`,
/// syncing both parent and grandparent directories (e.g., `blobs/<ab>` and `blobs/`).
pub(crate) fn atomic_write(
    tmp_dir: &Path,
    target: &Path,
    bytes: &[u8],
) -> Result<(), StorageError> {
    verify_single_dir_not_symlink(tmp_dir)?;
    if let Ok(meta) = fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        return Err(StorageError::InvalidState {
            code: "symlink_not_allowed",
        });
    }
    let parent_created = if let Some(parent) = target.parent() {
        if let Some(root) = tmp_dir.parent()
            && let Ok(rel_path) = parent.strip_prefix(root)
        {
            let rel_comps: Vec<String> = rel_path
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect();
            let rel_refs: Vec<&str> = rel_comps.iter().map(String::as_str).collect();
            verify_real_dir_no_symlinks(root, &rel_refs)?;
        } else {
            verify_single_dir_not_symlink(parent)?;
        }
        let existed = fs::symlink_metadata(parent).is_ok();
        fs::create_dir_all(parent).map_err(|e| StorageError::io(parent, e))?;
        !existed
    } else {
        false
    };
    fs::create_dir_all(tmp_dir).map_err(|e| StorageError::io(tmp_dir, e))?;

    let staged = tmp_dir.join(format!("{}.tmp", Uuid::now_v7()));
    let write_res = (|| -> Result<(), StorageError> {
        let mut file = crate::exchange::create_new_staged_file(&staged)?;
        file.write_all(bytes)
            .map_err(|e| StorageError::io(&staged, e))?;
        file.sync_all().map_err(|e| StorageError::io(&staged, e))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    if let Err(err) = fs::rename(&staged, target) {
        let _ = fs::remove_file(&staged);
        return Err(StorageError::io(target, err));
    }

    if let Some(parent) = target.parent() {
        sync_dir(parent);
        if parent_created && let Some(grandparent) = parent.parent() {
            sync_dir(grandparent);
        }
    }
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "best-effort directory fsync after crash-atomic rename"
)]
fn sync_dir(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}

fn fsync_regular_file(path: &Path) -> Result<(), StorageError> {
    let f = crate::exchange::open_regular_file_nofollow(path)?;
    f.sync_all().map_err(|e| StorageError::io(path, e))
}

const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Writes `manifest.json` atomically into the bundle root.
pub(crate) fn write_manifest(
    paths: &BundlePaths,
    manifest: &BundleManifest,
) -> Result<(), StorageError> {
    let json = serde_json::to_vec_pretty(manifest)?;
    atomic_write(&paths.tmp, &paths.manifest, &json)
}

/// Reads `manifest.json` if present and valid (symlink-safe, FIFO-safe, bounded to 1 MiB).
///
/// # Errors
/// Returns [`StorageError::Io`], [`StorageError::NotFound`], [`StorageError::InvalidState`],
/// or [`StorageError::Json`] if `manifest.json` is missing, not a regular file, exceeds 1 MiB,
/// or cannot be deserialized.
pub fn read_manifest(bundle_dir: &Path) -> Result<BundleManifest, StorageError> {
    let path = bundle_dir.join("manifest.json");
    let file = crate::exchange::open_regular_file_nofollow(&path)?;
    let mut raw = Vec::new();
    file.take(MAX_MANIFEST_BYTES.saturating_add(1))
        .read_to_end(&mut raw)
        .map_err(|e| StorageError::io(&path, e))?;
    if u64::try_from(raw.len()).unwrap_or(u64::MAX) > MAX_MANIFEST_BYTES {
        return Err(StorageError::InvalidState {
            code: "manifest_too_large",
        });
    }
    Ok(serde_json::from_slice(&raw)?)
}

/// Resolves `path` to an absolute canonical path by incrementally resolving symlinks on every
/// existing prefix component BEFORE applying `..` segments, failing closed on non-`NotFound` errors.
pub(crate) fn resolve_canonical_path_checked(path: &Path) -> Result<PathBuf, StorageError> {
    if path.as_os_str().is_empty() {
        return Err(StorageError::InvalidState { code: "empty_path" });
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| StorageError::io(path, e))?
            .join(path)
    };

    let mut resolved = PathBuf::new();
    let mut diverged = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => resolved.push(p.as_os_str()),
            Component::RootDir => resolved.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(seg) => {
                resolved.push(seg);
                if !diverged {
                    match fs::canonicalize(&resolved) {
                        Ok(canon) => resolved = canon,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            diverged = true;
                        }
                        Err(e) => return Err(StorageError::io(path, e)),
                    }
                }
            }
            Component::ParentDir => {
                if diverged {
                    resolved.pop();
                    match fs::canonicalize(&resolved) {
                        Ok(canon) => {
                            resolved = canon;
                            diverged = false;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(StorageError::io(path, e)),
                    }
                } else {
                    resolved.push("..");
                    resolved =
                        fs::canonicalize(&resolved).map_err(|e| StorageError::io(path, e))?;
                }
            }
        }
    }
    Ok(resolved)
}

/// Heuristic detector warning when a live Skra bundle is placed inside a third-party
/// file-sync folder (Syncthing, Dropbox, iCloud, OneDrive, Google Drive, Nextcloud).
#[must_use]
pub fn detect_cloud_sync_folder(path: &Path) -> Option<String> {
    let resolved = resolve_canonical_path_checked(path).unwrap_or_else(|_| path.to_path_buf());

    // Check ancestor directories for marker files like Syncthing's `.stfolder`.
    for ancestor in resolved.ancestors() {
        if ancestor.join(".stfolder").exists() {
            return Some("Syncthing".to_owned());
        }
        if ancestor.join(".dropbox").exists() || ancestor.join(".dropbox.attr").exists() {
            return Some("Dropbox".to_owned());
        }
    }

    // Check path component names case-insensitively (including macOS File Provider prefixes).
    for component in resolved.components() {
        let seg = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        if seg.contains("icloud") || seg == "mobile documents" {
            return Some("iCloud".to_owned());
        }
        if seg == "dropbox" || seg.starts_with("dropbox-") || seg.starts_with("dropbox ") {
            return Some("Dropbox".to_owned());
        }
        if seg.contains("onedrive") {
            return Some("OneDrive".to_owned());
        }
        if seg.contains("google drive") || seg.starts_with("googledrive") {
            return Some("Google Drive".to_owned());
        }
        if seg == "nextcloud" || seg.starts_with("nextcloud-") || seg.starts_with("nextcloud ") {
            return Some("Nextcloud".to_owned());
        }
    }

    None
}

/// Applies mandatory Skra PRAGMAs on a writable SQLite connection.
pub(crate) fn configure_writer_connection(
    conn: &Connection,
    policy: StoragePolicy,
) -> Result<(), StorageError> {
    conn.busy_timeout(Duration::from_millis(5_000))?;
    if policy.wal_mode {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
    } else {
        // In non-WAL (DELETE) journal mode, FULL synchronous is required for power-loss safety.
        conn.pragma_update(None, "synchronous", "FULL")?;
    }
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    if policy.enforce_foreign_keys {
        conn.pragma_update(None, "foreign_keys", "ON")?;
    }
    Ok(())
}

/// Opens a strict read-only SQLite connection against a live `data.sqlite` WITHOUT any
/// `immutable=1` fallback so concurrent WAL updates and busy errors are never bypassed.
pub(crate) fn open_readonly_connection_strict(
    sqlite_path: &Path,
) -> Result<Connection, StorageError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(sqlite_path, flags)?;
    conn.busy_timeout(Duration::from_millis(5_000))?;
    conn.pragma_update(None, "query_only", "ON")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(conn)
}

/// Opens a read-only SQLite connection for offline/CLI inspection, falling back to `immutable=1`
/// ONLY on read-only filesystem/permission errors (never `BUSY`/`LOCKED`/`READONLY_RECOVERY`)
/// and ONLY when neither a non-empty `-wal` nor any `-journal` sidecar is present.
pub(crate) fn open_readonly_for_inspection(sqlite_path: &Path) -> Result<Connection, StorageError> {
    let try_normal = || -> rusqlite::Result<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(sqlite_path, flags)?;
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.pragma_update(None, "query_only", "ON")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        // Probe schema read so WAL `-shm` permission errors on read-only media surface here.
        let _: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))?;
        Ok(conn)
    };

    match try_normal() {
        Ok(conn) => Ok(conn),
        Err(orig_err) => {
            if !allows_immutable_fallback(&orig_err) || has_active_journal_sidecars(sqlite_path) {
                return Err(StorageError::Sqlite(orig_err));
            }
            let uri = format!(
                "file:{}?mode=ro&immutable=1",
                percent_encode_sqlite_uri_path(&sqlite_path.to_string_lossy())
            );
            let uri_flags = OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let conn = Connection::open_with_flags(&uri, uri_flags)
                .map_err(|_| StorageError::Sqlite(orig_err))?;
            conn.pragma_update(None, "query_only", "ON")?;
            conn.pragma_update(None, "foreign_keys", "ON")?;
            conn.pragma_update(None, "temp_store", "MEMORY")?;
            Ok(conn)
        }
    }
}

fn allows_immutable_fallback(err: &rusqlite::Error) -> bool {
    let rusqlite::Error::SqliteFailure(inner, _) = err else {
        return false;
    };
    let ext = inner.extended_code.get();
    if ext == rusqlite::ffi::SQLITE_READONLY_RECOVERY {
        return false;
    }
    matches!(
        inner.code,
        ErrorCode::ReadOnly | ErrorCode::CannotOpen | ErrorCode::PermissionDenied
    )
}

fn has_active_journal_sidecars(sqlite_path: &Path) -> bool {
    // Check `-wal`: only safe if strictly NotFound or an empty regular file.
    let mut wal_os = sqlite_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_path = PathBuf::from(wal_os);
    let wal_present = match fs::symlink_metadata(&wal_path) {
        Ok(m) => !(m.file_type().is_file() && m.len() == 0),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    };
    if wal_present {
        return true;
    }

    // Check `-journal`: ANY existing file (or non-NotFound error) conservatively blocks immutable=1.
    let mut journal_os = sqlite_path.as_os_str().to_os_string();
    journal_os.push("-journal");
    let journal_path = PathBuf::from(journal_os);
    match fs::symlink_metadata(&journal_path) {
        Ok(_) => true,
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

fn percent_encode_sqlite_uri_path(raw: &str) -> String {
    use core::fmt::Write as _;

    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'?' | b'#' | b'%' | 0x00..=0x1F | 0x7F..=0xFF => {
                let _ = write!(out, "%{b:02X}");
            }
            _ => out.push(char::from(b)),
        }
    }
    out
}

/// Executes `PRAGMA quick_check(1)` or full `PRAGMA integrity_check`.
pub(crate) fn run_integrity_check(conn: &Connection, full: bool) -> Result<(), StorageError> {
    let sql = if full {
        "PRAGMA integrity_check"
    } else {
        "PRAGMA quick_check(1)"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;

    if rows.len() == 1 && rows[0].eq_ignore_ascii_case("ok") {
        return Ok(());
    }
    Err(StorageError::IntegrityCheckFailed {
        details: rows.join("; "),
    })
}

fn verify_backup_target_safe(
    live_sqlite_path: &Path,
    dest_clean: &Path,
) -> Result<(PathBuf, PathBuf), StorageError> {
    let resolved_live = resolve_canonical_path_checked(live_sqlite_path)?;
    let resolved_dest = resolve_canonical_path_checked(dest_clean)?;
    if let Some(live_root) = resolved_live.parent() {
        if resolved_dest == live_root {
            return Err(StorageError::InvalidState {
                code: "backup_target_is_live_database",
            });
        }
        if let Ok(rel) = resolved_dest.strip_prefix(live_root) {
            let mut comps = rel.components();
            if let Some(Component::Normal(first)) = comps.next() {
                let lower = first.to_string_lossy().to_ascii_lowercase();
                let is_leaf = comps.next().is_none();
                if lower == "blobs"
                    || (is_leaf
                        && matches!(
                            lower.as_str(),
                            "data.sqlite"
                                | "data.sqlite-wal"
                                | "data.sqlite-shm"
                                | "data.sqlite-journal"
                                | "manifest.json"
                        ))
                {
                    return Err(StorageError::InvalidState {
                        code: "backup_target_is_live_database",
                    });
                }
            }
        }
    }

    let parent_dir = dest_clean
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let collapsed_parent = crate::exchange::ensure_no_symlink_ancestors_collapsed(parent_dir)?;
    let collapsed_dest =
        crate::exchange::ensure_dest_not_symlink_or_non_file(dest_clean, &collapsed_parent)?;
    Ok((collapsed_parent, collapsed_dest))
}

/// Creates a consistent, crash-safe point-in-time backup using the SQLite Online Backup API.
///
/// Stages the backup inside `dest_path`'s own parent directory (preventing cross-filesystem
/// `EXDEV` rename errors), guards against overwriting any protected live bundle path, flushes via
/// `sync_all`, re-verifies target safety right before rename, and atomically renames into place.
pub(crate) fn create_online_backup(
    src: &Connection,
    live_sqlite_path: &Path,
    dest_path: &Path,
) -> Result<(), StorageError> {
    let dest_clean = crate::exchange::strip_trailing_separators(dest_path);
    let (parent_dir, target_dest) = verify_backup_target_safe(live_sqlite_path, &dest_clean)?;
    fs::create_dir_all(&parent_dir).map_err(|e| StorageError::io(&parent_dir, e))?;

    let staged = parent_dir.join(format!(".skra-backup-{}.tmp", Uuid::now_v7()));
    let backup_res = (|| -> Result<(), StorageError> {
        let mut dst = Connection::open(&staged)?;
        {
            let backup = Backup::new(src, &mut dst)?;
            backup.run_to_completion(256, Duration::from_millis(5), None)?;
        }
        drop(dst);
        fsync_regular_file(&staged)?;
        Ok(())
    })();

    if let Err(err) = backup_res {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    if let Err(err) = verify_backup_target_safe(live_sqlite_path, &target_dest) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    if let Err(err) = fs::rename(&staged, &target_dest) {
        let _ = fs::remove_file(&staged);
        return Err(StorageError::io(&target_dest, err));
    }

    sync_dir(&parent_dir);
    Ok(())
}

/// Initializes a brand-new `data.sqlite` crash-atomically: builds the complete v1 catalog
/// inside `tmp/bootstrap-<uuid>.sqlite`, syncs it to disk, and atomically renames it into
/// `data.sqlite` so a mid-init kill can never leave a half-initialized `application_id = 0` file.
pub(crate) fn bootstrap_new_database(
    paths: &BundlePaths,
    config: &CreateConfig,
) -> Result<(Connection, BundleManifest), StorageError> {
    if paths.sqlite.exists() {
        return Err(StorageError::AlreadyExists(paths.root.clone()));
    }
    paths.ensure_dirs()?;

    let staged_sqlite = paths
        .tmp
        .join(format!("bootstrap-{}.sqlite", Uuid::now_v7()));
    let db_id = config.db_id.unwrap_or_else(DatabaseId::new_v7);
    let created_at = now_ms();
    let node_id = if let Some(n) = &config.local_node_id {
        n.clone()
    } else {
        let fallback = format!("node-{}", Uuid::now_v7().simple());
        NodeId::new(fallback)
            .ok_or_else(|| StorageError::CorruptedCatalog("failed to generate node id".into()))?
    };

    let stage_res = (|| -> Result<(), StorageError> {
        let mut conn = Connection::open(&staged_sqlite)?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.pragma_update(None, "application_id", SKRA_APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", CATALOG_SCHEMA_VERSION.0)?;
            catalog::create_catalog_v1(&tx)?;
            fts::create_fts_v2(&tx)?;
            catalog::create_scripts_v3(&tx)?;
            crate::sync_bridge::schema_v4::create_sync_v4(&tx)?;
            crate::schema_v5::create_v5_tables(&tx)?;
            crate::schema_v6::create_v6_tables(&tx)?;
            catalog::ensure_hot_indexes(&tx)?;
            catalog::write_initial_meta(
                &tx,
                db_id,
                &config.name,
                &config.default_locale,
                &node_id,
                created_at,
            )?;
            tx.commit()?;
        }
        drop(conn);
        fsync_regular_file(&staged_sqlite)?;
        Ok(())
    })();

    if let Err(err) = stage_res {
        let _ = fs::remove_file(&staged_sqlite);
        return Err(err);
    }

    if let Err(err) = fs::rename(&staged_sqlite, &paths.sqlite) {
        let _ = fs::remove_file(&staged_sqlite);
        return Err(StorageError::io(&paths.sqlite, err));
    }
    sync_dir(&paths.root);

    let conn = Connection::open(&paths.sqlite)?;
    configure_writer_connection(&conn, config.policy)?;

    let manifest = BundleManifest {
        format_version: CATALOG_SCHEMA_VERSION.0,
        db_id,
        name: config.name.clone(),
        created_at_ms: created_at,
        default_locale: config.default_locale.clone(),
    };
    write_manifest(paths, &manifest)?;

    Ok((conn, manifest))
}

/// Validates SQLite header (`application_id`) and `user_version` strictly read-only.
pub(crate) fn validate_header_readonly(
    sqlite_path: &Path,
) -> Result<(Connection, u32), StorageError> {
    if !sqlite_path.exists() {
        return Err(StorageError::NotFound(
            sqlite_path.parent().unwrap_or(sqlite_path).to_path_buf(),
        ));
    }
    let ro = open_readonly_for_inspection(sqlite_path)?;
    let app_id: i32 = ro.pragma_query_value(None, "application_id", |r| r.get(0))?;
    if app_id != SKRA_APPLICATION_ID {
        return Err(StorageError::NotASkraDatabase {
            actual: u32::from_ne_bytes(app_id.to_ne_bytes()),
        });
    }
    let ver_i32: i32 = ro.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if ver_i32 <= 0 {
        return Err(StorageError::CorruptedCatalog(format!(
            "invalid user_version {ver_i32} on Skra database"
        )));
    }
    let ver = u32::try_from(ver_i32).unwrap_or(0);
    if ver > CATALOG_SCHEMA_VERSION.0 {
        return Err(StorageError::UnsupportedNewerFormat {
            found: ver,
            supported: CATALOG_SCHEMA_VERSION.0,
        });
    }
    Ok((ro, ver))
}

/// Validates headers read-only first, runs engine migrations if needed, and opens an existing DB.
pub(crate) fn open_existing_database(
    paths: &BundlePaths,
    policy: StoragePolicy,
) -> Result<(Connection, BundleManifest, Vec<OpenWarning>), StorageError> {
    // Validate header and format version strictly READ-ONLY before mutating any file/directory.
    let user_version = {
        let (ro, ver) = validate_header_readonly(&paths.sqlite)?;
        drop(ro);
        ver
    };

    verify_real_dir_no_symlinks(&paths.root, &["tmp"])?;
    verify_real_dir_no_symlinks(&paths.root, &["blobs"])?;
    verify_real_dir_no_symlinks(&paths.root, &["backups"])?;

    paths.ensure_dirs()?;
    paths.cleanup_tmp()?;

    let mut warnings = Vec::new();
    if let Some(provider) = detect_cloud_sync_folder(&paths.root) {
        warnings.push(OpenWarning::LiveDatabaseInCloudSyncFolder {
            detected_provider: provider,
        });
    }

    let mut conn = Connection::open(&paths.sqlite)?;
    configure_writer_connection(&conn, policy)?;

    let upgraded_from = if user_version < CATALOG_SCHEMA_VERSION.0 {
        run_engine_migrations(&mut conn, paths, user_version)?;
        Some(user_version)
    } else {
        None
    };

    if policy.verify_on_open {
        run_integrity_check(&conn, false)?;
    }

    catalog::ensure_hot_indexes(&conn)?;
    crate::sync_bridge::schema_v4::ensure_sync_v4_extensions(&conn)?;
    crate::schema_v5::ensure_v5_tables(&conn)?;
    crate::schema_v6::ensure_v6_tables(&conn)?;

    let authoritative_manifest = catalog::read_manifest_from_meta(&conn, CATALOG_SCHEMA_VERSION.0)?;
    let disk_manifest = read_manifest(&paths.root).ok();
    if disk_manifest.as_ref() != Some(&authoritative_manifest) {
        let was_expected_pre_upgrade = upgraded_from.is_some_and(|old_v| {
            catalog::read_manifest_from_meta(&conn, old_v).ok().as_ref() == disk_manifest.as_ref()
        });
        write_manifest(paths, &authoritative_manifest)?;
        if !was_expected_pre_upgrade {
            warnings.push(OpenWarning::ManifestRegenerated);
        }
    }

    Ok((conn, authoritative_manifest, warnings))
}

struct MigrationSyncGuard<'a> {
    conn: &'a mut Connection,
    restore_normal: bool,
}

impl<'a> MigrationSyncGuard<'a> {
    fn enter(conn: &'a mut Connection) -> Result<Self, StorageError> {
        let prev_sync: i64 = conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        Ok(Self {
            conn,
            restore_normal: prev_sync == 1,
        })
    }

    fn conn_mut(&mut self) -> &mut Connection {
        self.conn
    }
}

impl Drop for MigrationSyncGuard<'_> {
    fn drop(&mut self) {
        let mode = if self.restore_normal {
            "NORMAL"
        } else {
            "FULL"
        };
        let _ = self.conn.pragma_update(None, "synchronous", mode);
    }
}

/// Runs forward engine catalog migrations with mandatory pre-migration Online Backup,
/// `PRAGMA synchronous = FULL` durability, idempotent `user_version` re-check inside
/// `BEGIN IMMEDIATE`, and before/after `PRAGMA integrity_check`.
#[allow(clippy::too_many_lines)]
fn run_engine_migrations(
    conn: &mut Connection,
    paths: &BundlePaths,
    from_version: u32,
) -> Result<(), StorageError> {
    if from_version == 0 {
        return Err(StorageError::CorruptedCatalog(
            "unexpected user_version 0 on Skra database".to_owned(),
        ));
    }

    // Re-check current version before taking a backup in case another handle already upgraded.
    let pre_ver: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if u32::try_from(pre_ver).unwrap_or(0) >= CATALOG_SCHEMA_VERSION.0 {
        return Ok(());
    }

    run_integrity_check(conn, true)?;
    let backup_path = paths.backups.join(format!(
        "pre-engine-v{from_version}-{}-{}.sqlite",
        now_ms(),
        Uuid::now_v7()
    ));
    create_online_backup(conn, &paths.sqlite, &backup_path)?;

    {
        let mut sync_guard = MigrationSyncGuard::enter(conn)?;
        let tx = sync_guard
            .conn_mut()
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // Authoritative re-check under the write lock prevents concurrent double-migration.
        let locked_ver_i32: i32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let locked_ver = u32::try_from(locked_ver_i32).unwrap_or(0);
        if locked_ver >= CATALOG_SCHEMA_VERSION.0 {
            tx.rollback()?;
            let _ = fs::remove_file(&backup_path);
            return Ok(());
        }

        if locked_ver < 2 {
            let ts = now_ms();
            fts::create_fts_v2(&tx)?;
            fts::rebuild_all_fts(&tx)?;
            tx.pragma_update(None, "user_version", 2u32)?;
            let mid = skra_model::MigrationId::new_v7();
            tx.execute(
                "INSERT INTO _skra_migrations(
                    migration_id, kind, schema_version, op_json, impact_json, backup_path, applied_at
                 ) VALUES (?1, 'engine', ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    mid.as_bytes().as_slice(),
                    2i64,
                    "{\"engine_migration\":\"v1_to_v2_fts5\"}",
                    "{}",
                    backup_path.to_string_lossy().into_owned(),
                    ts,
                ],
            )?;
        }
        if locked_ver < 3 {
            let ts = now_ms();
            catalog::create_scripts_v3(&tx)?;
            catalog::upgrade_cell_issues_v3(&tx)?;
            tx.pragma_update(None, "user_version", 3u32)?;
            let mid = skra_model::MigrationId::new_v7();
            tx.execute(
                "INSERT INTO _skra_migrations(
                    migration_id, kind, schema_version, op_json, impact_json, backup_path, applied_at
                 ) VALUES (?1, 'engine', ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    mid.as_bytes().as_slice(),
                    3i64,
                    "{\"engine_migration\":\"v2_to_v3_scripts_and_formulas\"}",
                    "{}",
                    backup_path.to_string_lossy().into_owned(),
                    ts,
                ],
            )?;
        }
        if locked_ver < 4 {
            let ts = now_ms();
            crate::sync_bridge::schema_v4::create_sync_v4(&tx)?;
            crate::sync_bridge::schema_v4::backfill_sync_v4(&tx)?;
            tx.pragma_update(None, "user_version", 4u32)?;
            let mid = skra_model::MigrationId::new_v7();
            tx.execute(
                "INSERT INTO _skra_migrations(
                    migration_id, kind, schema_version, op_json, impact_json, backup_path, applied_at
                 ) VALUES (?1, 'engine', ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    mid.as_bytes().as_slice(),
                    4i64,
                    "{\"engine_migration\":\"v3_to_v4_sync_crdt\"}",
                    "{}",
                    backup_path.to_string_lossy().into_owned(),
                    ts,
                ],
            )?;
        }
        if locked_ver < 5 {
            let ts = now_ms();
            crate::schema_v5::migrate_v4_to_v5(&tx)?;
            tx.pragma_update(None, "user_version", 5u32)?;
            let mid = skra_model::MigrationId::new_v7();
            tx.execute(
                "INSERT INTO _skra_migrations(
                    migration_id, kind, schema_version, op_json, impact_json, backup_path, applied_at
                 ) VALUES (?1, 'engine', ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    mid.as_bytes().as_slice(),
                    5i64,
                    "{\"engine_migration\":\"v4_to_v5_views_dashboards_import_profiles\"}",
                    "{}",
                    backup_path.to_string_lossy().into_owned(),
                    ts,
                ],
            )?;
        }
        if locked_ver < 6 {
            let ts = now_ms();
            crate::schema_v6::migrate_v5_to_v6(&tx)?;
            tx.pragma_update(None, "user_version", 6u32)?;
            let mid = skra_model::MigrationId::new_v7();
            tx.execute(
                "INSERT INTO _skra_migrations(
                    migration_id, kind, schema_version, op_json, impact_json, backup_path, applied_at
                 ) VALUES (?1, 'engine', ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    mid.as_bytes().as_slice(),
                    6i64,
                    "{\"engine_migration\":\"v5_to_v6_action_bus_idempotency_audit_change_feed\"}",
                    "{}",
                    backup_path.to_string_lossy().into_owned(),
                    ts,
                ],
            )?;
        }
        tx.commit()?;
    }

    run_integrity_check(conn, true)?;
    Ok(())
}
