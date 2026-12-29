//! Local-first SQLite storage engine, transactional migrations, tiered content-addressed
//! blobs, undo/redo, operation logging, and integrity verification for Skra.

pub mod blobs;
pub mod bundle;
mod catalog;
mod convert;
mod ddl;
pub mod error;
pub mod formulas;
pub mod fts;
pub mod records;
mod schema_ops;
mod script_host;
pub mod sync_bridge;
mod undo;
pub mod verify;

/// Low-level SQLite codec and catalog helpers shared with `skra-query`.
pub mod codec {
    pub use crate::convert::{decode_sql_value, encode_cell_value};
    pub use crate::ddl::quote_ident;
    pub use crate::formulas::build_formula_row_input;
    pub use crate::fts::{FTS_MAP_TABLE_NAME, FTS_TABLE_NAME, table_fts_token};

    use rusqlite::Connection;
    use skra_model::{CatalogSnapshot, SchemaVersion};

    use crate::error::StorageError;

    /// Reads the current logical [`SchemaVersion`] from `_skra_meta` on an existing connection.
    ///
    /// # Errors
    /// Returns [`StorageError`] if `_skra_meta.schema_version` cannot be read or parsed.
    pub fn read_schema_version(conn: &Connection) -> Result<SchemaVersion, StorageError> {
        crate::catalog::read_schema_version(conn)
    }

    /// Loads a full [`CatalogSnapshot`] from an existing SQLite connection.
    ///
    /// # Errors
    /// Returns [`StorageError`] if catalog rows cannot be read or decoded.
    pub fn load_catalog(conn: &Connection) -> Result<CatalogSnapshot, StorageError> {
        crate::catalog::load_catalog(conn)
    }

    /// Loads a single record by ID from an existing SQLite connection (used for volatile
    /// formula viewport evaluation in `skra-query`).
    ///
    /// # Errors
    /// Returns [`StorageError`] if the table/record cannot be queried or decoded.
    pub fn load_record_readonly(
        conn: &Connection,
        table_id: skra_model::TableId,
        record_id: skra_model::RecordId,
        include_deleted: bool,
    ) -> Result<Option<skra_model::Record>, StorageError> {
        crate::records::get_record(conn, table_id, record_id, include_deleted)
    }

    /// Validates a Skra bundle's SQLite header strictly read-only and returns an open
    /// read-only SQLite connection plus its `user_version` without mutating any files.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the bundle is missing, not a Skra database, newer than
    /// this engine supports, or cannot be opened read-only.
    pub fn open_readonly_validated(
        root: impl AsRef<std::path::Path>,
    ) -> Result<(Connection, u32), StorageError> {
        let paths = crate::bundle::BundlePaths::new(root.as_ref());
        crate::bundle::validate_header_readonly(&paths.sqlite)
    }
}

use std::path::Path;
use std::sync::Mutex;

use rusqlite::Connection;
use skra_model::{
    BlobHash, CatalogSnapshot, CellIssue, Command, CommandOutcome, RecordId, RelationId,
    SchemaImpactReport, SchemaOp, TableId,
};

pub use blobs::{BlobMeta, BlobTier, GcReport, INLINE_BLOB_THRESHOLD_BYTES};
pub use bundle::{
    BundleManifest, CATALOG_SCHEMA_VERSION, CreateConfig, OpenWarning, SKRA_APPLICATION_ID,
    StoragePolicy, detect_cloud_sync_folder, read_manifest,
};
pub use error::StorageError;
pub use skra_model::Record;
pub use sync_bridge::{
    CellIssueEntry, CheckpointRebootstrapInput, ConflictResolution, PurgedEntityEntry,
    RemoteApplyOutcome, SchemaHlcWatermark, StaleCheckpointPeer, SyncBlobEntry,
};
pub use verify::{DatabaseStats, VerificationReport, VerifyIssue};

use bundle::BundlePaths;

const MAX_POOLED_READERS: usize = 4;

/// Result of opening an existing database bundle, including non-fatal safety warnings.
pub struct OpenOutcome {
    /// Opened database handle.
    pub db: Database,
    /// Non-fatal warnings (e.g., cloud sync folder detection or regenerated manifest).
    pub warnings: Vec<OpenWarning>,
}

/// Thread-safe handle to an opened Skra database bundle.
///
/// Uses SQLite WAL mode with a single serialized writer connection and on-demand
/// read-only connections for concurrent reads.
pub struct Database {
    paths: BundlePaths,
    manifest: BundleManifest,
    writer: Mutex<Connection>,
    readers: Mutex<Vec<Connection>>,
}

impl Database {
    /// Creates a brand-new Skra database bundle in `bundle_dir`.
    ///
    /// # Errors
    /// Returns [`StorageError::AlreadyExists`] if `data.sqlite` already exists in `bundle_dir`,
    /// or I/O / SQLite errors if initialization fails.
    pub fn create(
        bundle_dir: impl AsRef<Path>,
        config: &CreateConfig,
    ) -> Result<Self, StorageError> {
        let paths = BundlePaths::new(bundle_dir.as_ref());
        let (conn, manifest) = bundle::bootstrap_new_database(&paths, config)?;
        Ok(Self {
            paths,
            manifest,
            writer: Mutex::new(conn),
            readers: Mutex::new(Vec::new()),
        })
    }

    /// Opens an existing Skra database bundle, enforcing header, format-version, and
    /// integrity invariants.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`], [`StorageError::NotASkraDatabase`],
    /// [`StorageError::UnsupportedNewerFormat`], or [`StorageError::IntegrityCheckFailed`].
    pub fn open(
        bundle_dir: impl AsRef<Path>,
        policy: StoragePolicy,
    ) -> Result<OpenOutcome, StorageError> {
        let paths = BundlePaths::new(bundle_dir.as_ref());
        let (conn, manifest, warnings) = bundle::open_existing_database(&paths, policy)?;
        Ok(OpenOutcome {
            db: Self {
                paths,
                manifest,
                writer: Mutex::new(conn),
                readers: Mutex::new(Vec::new()),
            },
            warnings,
        })
    }

    /// Returns the database bundle manifest.
    #[must_use]
    pub const fn manifest(&self) -> &BundleManifest {
        &self.manifest
    }

    /// Returns the root directory of this database bundle.
    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.paths.root
    }

    /// Opens an independent read-only SQLite connection (`PRAGMA query_only = ON`)
    /// suitable for concurrent reads under WAL mode.
    ///
    /// # Errors
    /// Returns [`StorageError::Sqlite`] if the read-only connection cannot be opened.
    pub fn open_reader(&self) -> Result<Connection, StorageError> {
        bundle::open_readonly_connection_strict(&self.paths.sqlite)
    }

    /// Executes `f` using a pooled read-only SQLite connection (reusing page & statement caches).
    ///
    /// # Errors
    /// Returns [`StorageError`] if opening a reader fails or `f` returns an error.
    pub fn with_reader<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let pooled = self.readers.lock().ok().and_then(|mut pool| pool.pop());
        let conn = match pooled {
            Some(c) => c,
            None => self.open_reader()?,
        };
        let result = f(&conn);
        if conn.is_autocommit()
            && let Ok(mut pool) = self.readers.lock()
            && pool.len() < MAX_POOLED_READERS
        {
            pool.push(conn);
        }
        result
    }

    /// Simulates a [`SchemaOp`] without modifying persistent database state.
    ///
    /// # Errors
    /// Returns [`StorageError`] if referenced tables/columns do not exist or SQLite fails.
    pub fn preview_schema_op(&self, op: &SchemaOp) -> Result<SchemaImpactReport, StorageError> {
        self.with_reader(|reader| schema_ops::preview_schema_op(reader, op))
    }

    /// Executes a typed mutation [`Command`] atomically inside SQLite.
    ///
    /// # Errors
    /// Returns [`StorageError`] on validation failures, referential restrictions,
    /// missing entities, or I/O/SQLite failures.
    pub fn execute(&self, command: Command) -> Result<CommandOutcome, StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        match command {
            Command::Schema(op) => {
                schema_ops::apply_schema_op(&mut conn, &self.paths, &op, true, None)
            }
            Command::InsertRecord {
                table_id,
                record_id,
                values,
            } => records::insert_record(&mut conn, table_id, record_id, &values),
            Command::UpdateRecord {
                table_id,
                record_id,
                patch,
            } => records::update_record(&mut conn, table_id, record_id, &patch),
            Command::SoftDeleteRecord {
                table_id,
                record_id,
            } => records::soft_delete_record(&mut conn, table_id, record_id),
            Command::RestoreRecord {
                table_id,
                record_id,
            } => records::restore_record(&mut conn, table_id, record_id),
            Command::LinkRecords {
                relation_id,
                source_id,
                target_id,
                sort_order,
            } => records::link_records(&mut conn, relation_id, source_id, target_id, sort_order),
            Command::UnlinkRecords {
                relation_id,
                source_id,
                target_id,
            } => records::unlink_records(&mut conn, relation_id, source_id, target_id),
            Command::Undo => undo::execute_undo(&mut conn, &self.paths),
            Command::Redo => undo::execute_redo(&mut conn, &self.paths),
        }
    }

    /// Executes a persisted trusted Stage-2 action script inside a single atomic SQLite
    /// transaction with unified Undo and automatic rollback on any error or limit violation.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the script is missing, archived, untrusted, fails validation,
    /// hits resource limits, or throws a JS error.
    pub fn run_action_script(
        &self,
        script_id: skra_model::ScriptId,
        input: &serde_json::Value,
        qctx: &skra_model::QueryContext,
        cancel_token: Option<&skra_script::ScriptCancelToken>,
    ) -> Result<serde_json::Value, StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        script_host::run_action_script_tx(&mut conn, script_id, input, qctx, cancel_token)
    }

    /// Loads the current logical catalog snapshot.
    ///
    /// # Errors
    /// Returns [`StorageError`] if catalog rows cannot be read or decoded.
    pub fn catalog(&self) -> Result<CatalogSnapshot, StorageError> {
        self.with_reader(catalog::load_catalog)
    }

    /// Reads a single record by ID (`include_deleted = false` returns only active records).
    ///
    /// # Errors
    /// Returns [`StorageError::TableNotFound`] or SQLite/decode errors.
    pub fn get_record(
        &self,
        table_id: TableId,
        record_id: RecordId,
        include_deleted: bool,
    ) -> Result<Option<Record>, StorageError> {
        self.with_reader(|reader| records::get_record(reader, table_id, record_id, include_deleted))
    }

    /// Lists all active records in `table_id` ordered by `_id ASC`.
    ///
    /// # Errors
    /// Returns [`StorageError::TableNotFound`] or SQLite/decode errors.
    pub fn list_active_records(&self, table_id: TableId) -> Result<Vec<Record>, StorageError> {
        self.with_reader(|reader| records::list_active_records(reader, table_id))
    }

    /// Lists active target record IDs linked from `source_id` via an M:N relation.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the relation does not exist or is not M:N.
    pub fn list_linked_targets(
        &self,
        relation_id: RelationId,
        source_id: RecordId,
    ) -> Result<Vec<RecordId>, StorageError> {
        self.with_reader(|reader| records::list_linked_targets(reader, relation_id, source_id))
    }

    /// Lists persisted validation warnings and type-conversion quarantine entries.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or decoding failure.
    pub fn list_cell_issues(
        &self,
        table_id: Option<TableId>,
    ) -> Result<Vec<CellIssue>, StorageError> {
        self.with_reader(|reader| catalog::list_cell_issues(reader, table_id))
    }

    /// Stores a content-addressed blob (`< 64 KiB` inline, `>= 64 KiB` crash-safe external).
    ///
    /// # Errors
    /// Returns [`StorageError`] on I/O or SQLite failure.
    pub fn put_blob(
        &self,
        mime_type: &str,
        original_name: Option<&str>,
        data: &[u8],
        thumbnail: Option<&[u8]>,
    ) -> Result<BlobMeta, StorageError> {
        let (hash, tier) = blobs::stage_blob(&self.paths, data)?;
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        blobs::commit_blob(
            &mut conn,
            &self.paths,
            hash,
            tier,
            mime_type,
            original_name,
            data,
            thumbnail,
        )
    }

    /// Reads a blob by BLAKE3 hash and verifies its integrity checksum.
    ///
    /// # Errors
    /// Returns [`StorageError::BlobNotFound`] or [`StorageError::BlobCorrupted`].
    pub fn get_blob(&self, hash: BlobHash) -> Result<(BlobMeta, Vec<u8>), StorageError> {
        self.with_reader(|reader| blobs::get_blob(reader, &self.paths, hash))
    }

    /// Runs mark-and-sweep garbage collection for unreferenced blobs older than `grace_period_ms`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or filesystem failure.
    pub fn gc_blobs(&self, grace_period_ms: i64) -> Result<GcReport, StorageError> {
        let (mut report, candidates, catalog_hashes) = {
            let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
            blobs::gc_blobs_mark_and_sweep_db(&mut conn, grace_period_ms)?
        };
        blobs::gc_blobs_sweep_fs(
            &self.paths,
            grace_period_ms,
            &mut report,
            &candidates,
            &catalog_hashes,
            |hash, path| {
                let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
                blobs::unlink_external_blob_if_unreferenced(&mut conn, hash, path)
            },
        )?;
        Ok(report)
    }

    /// Creates a consistent SQLite backup at `dest_path` using the SQLite Online Backup API.
    ///
    /// # Errors
    /// Returns [`StorageError`] on I/O, invalid target, or SQLite backup failure.
    pub fn create_backup(&self, dest_path: impl AsRef<Path>) -> Result<(), StorageError> {
        let dest = dest_path.as_ref();
        self.with_reader(|reader| bundle::create_online_backup(reader, &self.paths.sqlite, dest))
    }

    /// Creates a consistent SQLite backup strictly read-only from `bundle_dir` without mutating
    /// the source bundle or triggering in-place engine migrations.
    ///
    /// # Errors
    /// Returns [`StorageError`] on missing/invalid bundle, I/O, or SQLite backup failure.
    pub fn backup_readonly(
        bundle_dir: impl AsRef<Path>,
        dest_path: impl AsRef<Path>,
    ) -> Result<(), StorageError> {
        let paths = BundlePaths::new(bundle_dir.as_ref());
        let (conn, _ver) = bundle::validate_header_readonly(&paths.sqlite)?;
        bundle::create_online_backup(&conn, &paths.sqlite, dest_path.as_ref())
    }

    /// Runs full verification (`integrity_check`, `foreign_key_check`, catalog parity,
    /// blob checksums, manifest parity, and FTS5 `'integrity-check'`).
    ///
    /// # Errors
    /// Returns [`StorageError`] if SQLite cannot be queried.
    pub fn verify(&self) -> Result<VerificationReport, StorageError> {
        let mut report = self.with_reader(|reader| verify::verify_database(reader, &self.paths))?;
        {
            let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
            verify::check_fts5_integrity(&conn, &mut report)?;
        }
        Ok(report)
    }

    /// Runs full read-only verification on `bundle_dir` without mutating any files or directories.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`] if `data.sqlite` does not exist.
    pub fn verify_readonly(
        bundle_dir: impl AsRef<Path>,
    ) -> Result<VerificationReport, StorageError> {
        let paths = BundlePaths::new(bundle_dir.as_ref());
        verify::verify_bundle_readonly(&paths)
    }

    /// Inspects `bundle_dir` strictly read-only without mutating `tmp/` or `manifest.json`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the database cannot be opened or has an invalid header/version.
    pub fn inspect_readonly(
        bundle_dir: impl AsRef<Path>,
    ) -> Result<(BundleManifest, DatabaseStats, Vec<OpenWarning>), StorageError> {
        let paths = BundlePaths::new(bundle_dir.as_ref());
        verify::inspect_bundle_readonly(&paths)
    }

    /// Collects high-level inspection statistics for `skra inspect`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if SQLite cannot be queried.
    pub fn stats(&self) -> Result<DatabaseStats, StorageError> {
        self.with_reader(verify::collect_stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_storage_policy_enables_all_safety_invariants() {
        let policy = StoragePolicy::default();
        assert!(policy.wal_mode);
        assert!(policy.enforce_foreign_keys);
        assert!(policy.verify_on_open);
        assert_eq!(CATALOG_SCHEMA_VERSION, skra_model::SchemaVersion(4));
    }
}
