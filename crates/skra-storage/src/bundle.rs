//! On-disk database bundle management, atomic file writes, SQLite PRAGMA bootstrap,
//! engine format migrations, Online Backup API, and active cloud-sync folder detection.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use skra_model::{DatabaseId, NodeId, SchemaVersion};
use uuid::Uuid;

use crate::catalog::{self, now_ms};
use crate::error::StorageError;

/// SQLite `PRAGMA application_id` identifying Skra databases (ASCII `"SKRA"`).
pub const SKRA_APPLICATION_ID: i32 = 0x534B_5241;

/// Current on-disk Skra catalog / engine format version stored in `PRAGMA user_version`.
pub const CATALOG_SCHEMA_VERSION: SchemaVersion = SchemaVersion(1);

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

/// Non-fatal warnings surfaced when opening a database bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum OpenWarning {
    /// Live database bundle appears to sit inside a third-party cloud/file-sync folder
    /// (which risks SQLite WAL corruption; use Skra's own sync backend instead).
    LiveDatabaseInCloudSyncFolder {
        /// Detected provider or tool name (e.g., `"Syncthing"`, `"Dropbox"`, `"iCloud"`).
        detected_provider: String,
    },
    /// `manifest.json` was missing or corrupted and was regenerated from `data.sqlite`.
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
        for dir in [&self.root, &self.blobs, &self.backups, &self.tmp] {
            fs::create_dir_all(dir).map_err(|e| StorageError::io(dir, e))?;
        }
        Ok(())
    }

    pub(crate) fn cleanup_tmp(&self) -> Result<(), StorageError> {
        if !self.tmp.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(&self.tmp).map_err(|e| StorageError::io(&self.tmp, e))? {
            let entry = entry.map_err(|e| StorageError::io(&self.tmp, e))?;
            let path = entry.path();
            if path.is_file() {
                fs::remove_file(&path).map_err(|e| StorageError::io(&path, e))?;
            }
        }
        Ok(())
    }
}

/// Atomically writes `bytes` to `target` via staging inside `tmp_dir` + `sync_all` + `rename`.
pub(crate) fn atomic_write(
    tmp_dir: &Path,
    target: &Path,
    bytes: &[u8],
) -> Result<(), StorageError> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| StorageError::io(parent, e))?;
    }
    fs::create_dir_all(tmp_dir).map_err(|e| StorageError::io(tmp_dir, e))?;

    let staged = tmp_dir.join(format!("{}.tmp", Uuid::now_v7()));
    {
        let mut file = File::create(&staged).map_err(|e| StorageError::io(&staged, e))?;
        file.write_all(bytes)
            .map_err(|e| StorageError::io(&staged, e))?;
        file.sync_all().map_err(|e| StorageError::io(&staged, e))?;
    }
    fs::rename(&staged, target).map_err(|e| StorageError::io(target, e))?;
    if let Some(parent) = target.parent()
        && let Ok(dir) = File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Writes `manifest.json` atomically into the bundle root.
pub(crate) fn write_manifest(
    paths: &BundlePaths,
    manifest: &BundleManifest,
) -> Result<(), StorageError> {
    let json = serde_json::to_vec_pretty(manifest)?;
    atomic_write(&paths.tmp, &paths.manifest, &json)
}

/// Reads `manifest.json` if present and valid.
///
/// # Errors
/// Returns [`StorageError::Io`] or [`StorageError::Json`] if `manifest.json` cannot be read
/// or deserialized.
pub fn read_manifest(bundle_dir: &Path) -> Result<BundleManifest, StorageError> {
    let path = bundle_dir.join("manifest.json");
    let raw = fs::read(&path).map_err(|e| StorageError::io(&path, e))?;
    Ok(serde_json::from_slice(&raw)?)
}

/// Heuristic detector warning when a live Skra bundle is placed inside a third-party
/// file-sync folder (Syncthing, Dropbox, iCloud, OneDrive, Google Drive, Nextcloud).
#[must_use]
pub fn detect_cloud_sync_folder(path: &Path) -> Option<String> {
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };

    // Check ancestor directories for marker files like Syncthing's `.stfolder`.
    for ancestor in resolved.ancestors() {
        if ancestor.join(".stfolder").exists() {
            return Some("Syncthing".to_owned());
        }
        if ancestor.join(".dropbox").exists() || ancestor.join(".dropbox.attr").exists() {
            return Some("Dropbox".to_owned());
        }
    }

    // Check path component names case-insensitively.
    for component in resolved.components() {
        let seg = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        if seg.contains("icloud") || seg == "mobile documents" {
            return Some("iCloud".to_owned());
        }
        if seg == "dropbox" {
            return Some("Dropbox".to_owned());
        }
        if seg.contains("onedrive") {
            return Some("OneDrive".to_owned());
        }
        if seg.contains("google drive") || seg == "googledrive" {
            return Some("Google Drive".to_owned());
        }
        if seg == "nextcloud" {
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
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    if policy.enforce_foreign_keys {
        conn.pragma_update(None, "foreign_keys", "ON")?;
    }
    Ok(())
}

/// Opens a read-only SQLite connection against `data.sqlite`.
pub(crate) fn open_readonly_connection(sqlite_path: &Path) -> Result<Connection, StorageError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(sqlite_path, flags)?;
    conn.busy_timeout(Duration::from_millis(5_000))?;
    conn.pragma_update(None, "query_only", "ON")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    Ok(conn)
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

/// Creates a consistent, crash-safe point-in-time backup using the SQLite Online Backup API.
///
/// Stages the backup inside `tmp_dir`, flushes it via `sync_all`, and atomically renames it
/// to `dest_path` so an interrupted backup never leaves a corrupted `.sqlite` file behind.
pub(crate) fn create_online_backup(
    src: &Connection,
    tmp_dir: &Path,
    dest_path: &Path,
) -> Result<(), StorageError> {
    if let Some(parent) = dest_path.parent() {
        fs::create_dir_all(parent).map_err(|e| StorageError::io(parent, e))?;
    }
    fs::create_dir_all(tmp_dir).map_err(|e| StorageError::io(tmp_dir, e))?;

    let staged = tmp_dir.join(format!("backup-{}.tmp", Uuid::now_v7()));
    let backup_res = (|| -> Result<(), StorageError> {
        let mut dst = Connection::open(&staged)?;
        {
            let backup = Backup::new(src, &mut dst)?;
            backup.run_to_completion(256, Duration::from_millis(5), None)?;
        }
        drop(dst);
        let f = File::open(&staged).map_err(|e| StorageError::io(&staged, e))?;
        f.sync_all().map_err(|e| StorageError::io(&staged, e))?;
        Ok(())
    })();

    if let Err(err) = backup_res {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    fs::rename(&staged, dest_path).map_err(|e| StorageError::io(dest_path, e))?;
    if let Some(parent) = dest_path.parent()
        && let Ok(dir) = File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Initializes a brand-new `data.sqlite` file with Skra headers, catalog v1, and metadata.
pub(crate) fn bootstrap_new_database(
    paths: &BundlePaths,
    config: &CreateConfig,
) -> Result<(Connection, BundleManifest), StorageError> {
    if paths.sqlite.exists() {
        return Err(StorageError::AlreadyExists(paths.root.clone()));
    }
    paths.ensure_dirs()?;

    let init_res = (|| -> Result<(Connection, BundleManifest), StorageError> {
        let mut conn = Connection::open(&paths.sqlite)?;
        configure_writer_connection(&conn, config.policy)?;
        conn.pragma_update(None, "synchronous", "FULL")?;

        let db_id = DatabaseId::new_v7();
        let created_at = now_ms();
        let node_id = if let Some(n) = &config.local_node_id {
            n.clone()
        } else {
            let fallback = format!("node-{}", Uuid::now_v7().simple());
            NodeId::new(fallback).ok_or_else(|| {
                StorageError::CorruptedCatalog("failed to generate node id".into())
            })?
        };

        {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.pragma_update(None, "application_id", SKRA_APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", CATALOG_SCHEMA_VERSION.0)?;
            catalog::create_catalog_v1(&tx)?;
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

        conn.pragma_update(None, "synchronous", "NORMAL")?;

        let manifest = BundleManifest {
            format_version: CATALOG_SCHEMA_VERSION.0,
            db_id,
            name: config.name.clone(),
            created_at_ms: created_at,
            default_locale: config.default_locale.clone(),
        };
        write_manifest(paths, &manifest)?;

        Ok((conn, manifest))
    })();

    if init_res.is_err() {
        let _ = fs::remove_file(&paths.sqlite);
        let _ = fs::remove_file(paths.root.join("data.sqlite-wal"));
        let _ = fs::remove_file(paths.root.join("data.sqlite-shm"));
    }
    init_res
}

/// Validates headers read-only first, runs engine migrations if needed, and opens an existing DB.
pub(crate) fn open_existing_database(
    paths: &BundlePaths,
    policy: StoragePolicy,
) -> Result<(Connection, BundleManifest, Vec<OpenWarning>), StorageError> {
    if !paths.sqlite.exists() {
        return Err(StorageError::NotFound(paths.root.clone()));
    }

    // Validate header and format version strictly READ-ONLY before mutating any file/directory.
    let user_version: u32 = {
        let ro = open_readonly_connection(&paths.sqlite)?;
        let app_id: i32 = ro.pragma_query_value(None, "application_id", |r| r.get(0))?;
        if app_id != SKRA_APPLICATION_ID {
            return Err(StorageError::NotASkraDatabase {
                actual: u32::from_ne_bytes(app_id.to_ne_bytes()),
            });
        }
        let ver: u32 = ro.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if ver > CATALOG_SCHEMA_VERSION.0 {
            return Err(StorageError::UnsupportedNewerFormat {
                found: ver,
                supported: CATALOG_SCHEMA_VERSION.0,
            });
        }
        ver
    };

    paths.ensure_dirs()?;
    paths.cleanup_tmp()?;

    let mut warnings = Vec::new();
    if let Some(provider) = detect_cloud_sync_folder(&paths.root) {
        warnings.push(OpenWarning::LiveDatabaseInCloudSyncFolder {
            detected_provider: provider,
        });
    }

    let conn = Connection::open(&paths.sqlite)?;
    configure_writer_connection(&conn, policy)?;

    if user_version < CATALOG_SCHEMA_VERSION.0 {
        run_engine_migrations(&conn, paths, user_version)?;
    }

    if policy.verify_on_open {
        run_integrity_check(&conn, false)?;
    }

    let authoritative_manifest = catalog::read_manifest_from_meta(&conn, CATALOG_SCHEMA_VERSION.0)?;
    let disk_manifest = read_manifest(&paths.root).ok();
    if disk_manifest.as_ref() != Some(&authoritative_manifest) {
        write_manifest(paths, &authoritative_manifest)?;
        warnings.push(OpenWarning::ManifestRegenerated);
    }

    Ok((conn, authoritative_manifest, warnings))
}

/// Runs forward engine catalog migrations with mandatory pre-migration Online Backup
/// and before/after `PRAGMA integrity_check`.
fn run_engine_migrations(
    conn: &Connection,
    paths: &BundlePaths,
    from_version: u32,
) -> Result<(), StorageError> {
    run_integrity_check(conn, true)?;
    let backup_path = paths.backups.join(format!(
        "pre-engine-v{from_version}-{}-{}.sqlite",
        now_ms(),
        Uuid::now_v7()
    ));
    create_online_backup(conn, &paths.tmp, &backup_path)?;

    // Currently engine format v1 is the initial format; future v1 -> v2 steps plug in here.
    if from_version == 0 {
        return Err(StorageError::CorruptedCatalog(
            "unexpected user_version 0 on Skra database".to_owned(),
        ));
    }

    run_integrity_check(conn, true)?;
    Ok(())
}
