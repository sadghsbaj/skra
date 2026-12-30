//! Local-first SQLite storage engine, transactional migrations, tiered content-addressed
//! blobs, undo/redo, operation logging, and integrity verification for Skra.

mod action_ops;
pub mod blobs;
pub mod bundle;
mod catalog;
mod convert;
mod ddl;
pub mod error;
pub mod exchange;
pub mod formulas;
pub mod fts;
pub mod records;
pub mod safe_io;
mod schema_ops;
mod schema_v5;
pub mod schema_v6;
mod script_host;
pub mod sync_bridge;
mod undo;
pub mod verify;
mod watcher;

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
use std::sync::{Mutex, MutexGuard};

use rusqlite::Connection;
use skra_model::{
    AuditEntry, AuditOutcome, BlobHash, CallerKind, CatalogSnapshot, CellIssue, ChangeEvent,
    ColumnId, Command, CommandOutcome, CsvExportOptions, DryRunReport, HlcTimestamp, ImportFormat,
    ImportPreview, ImportProfileConfig, ImportReport, MigrationRecord, Preconditions, RecordId,
    RelationId, SchemaDump, SchemaImpactReport, SchemaOp, TableId, TabularExportOptions, TxId,
    UndoEntrySummary, UndoStatus,
};

pub use blobs::{BlobMeta, BlobTier, GcReport, INLINE_BLOB_THRESHOLD_BYTES};
pub use bundle::{
    BundleManifest, CATALOG_SCHEMA_VERSION, CreateConfig, OpenWarning, SKRA_APPLICATION_ID,
    StoragePolicy, detect_cloud_sync_folder, read_manifest,
};
pub use error::StorageError;
pub use exchange::{ArchiveExportSummary, DetectedTabularData};
pub use skra_model::Record;
pub use sync_bridge::{
    CellIssueEntry, CheckpointRebootstrapInput, ConflictResolution, PurgedEntityEntry,
    RemoteApplyOutcome, SchemaHlcWatermark, StaleCheckpointPeer, SyncBlobEntry,
};
pub use verify::{DatabaseStats, VerificationReport, VerifyIssue};
pub use watcher::DataVersionWatcher;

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

    /// Opens an existing Skra database bundle strictly read-only without mutating any files,
    /// `manifest.json`, `tmp/`, or triggering in-place migrations.
    ///
    /// # Errors
    /// Returns [`StorageError::NotFound`], [`StorageError::NotASkraDatabase`], or
    /// [`StorageError::UnsupportedNewerFormat`].
    pub fn open_readonly(bundle_dir: impl AsRef<Path>) -> Result<Self, StorageError> {
        let paths = BundlePaths::new(bundle_dir.as_ref());
        let (conn, ver) = bundle::validate_header_readonly(&paths.sqlite)?;
        let manifest =
            read_manifest(&paths.root).or_else(|_| catalog::read_manifest_from_meta(&conn, ver))?;
        Ok(Self {
            paths,
            manifest,
            writer: Mutex::new(conn),
            readers: Mutex::new(Vec::new()),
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

    /// Opens a dedicated pinned read-only [`DataVersionWatcher`] observing `PRAGMA data_version`
    /// to detect commits made by other connections (in-process or external processes).
    ///
    /// # Errors
    /// Returns [`StorageError::Sqlite`] if opening the reader or querying `PRAGMA data_version` fails.
    pub fn open_data_version_watcher(&self) -> Result<DataVersionWatcher, StorageError> {
        let conn = self.open_reader()?;
        DataVersionWatcher::new(conn)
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

    /// Executes a sequence of composable record/link [`Command`]s atomically inside a single
    /// `BEGIN IMMEDIATE` SQLite transaction with one unified `_skra_undo_log` entry.
    ///
    /// If `commands.len() == 1`, delegates directly to [`Database::execute`]. Multi-command
    /// batches containing non-composable commands (`Schema`, `Undo`, `Redo`) are rejected up front
    /// with `command_not_batchable`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if any command is non-batchable or fails validation/execution
    /// (rolling back the entire transaction cleanly).
    pub fn execute_batch(&self, commands: &[Command]) -> Result<Vec<CommandOutcome>, StorageError> {
        if commands.is_empty() {
            return Ok(Vec::new());
        }
        if commands.len() == 1 {
            return self.execute(commands[0].clone()).map(|out| vec![out]);
        }
        if commands
            .iter()
            .any(|c| matches!(c, Command::Schema(_) | Command::Undo | Command::Redo))
        {
            return Err(StorageError::InvalidState {
                code: "command_not_batchable",
            });
        }
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        records::execute_record_batch(&mut conn, commands)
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

    /// Simulates a persisted trusted Stage-2 action script inside an atomic SQLite transaction
    /// and unconditionally rolls back all database mutations, returning the script output without
    /// persisting any writes.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the script is missing, archived, untrusted, fails validation,
    /// hits resource limits, or throws a JS error.
    pub fn dry_run_action_script(
        &self,
        script_id: skra_model::ScriptId,
        input: &serde_json::Value,
        qctx: &skra_model::QueryContext,
        cancel_token: Option<&skra_script::ScriptCancelToken>,
    ) -> Result<serde_json::Value, StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        script_host::dry_run_action_script_tx(&mut conn, script_id, input, qctx, cancel_token)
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

    /// Lists persisted table views (optionally scoped to a single `table_id`).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or decoding failure.
    pub fn list_views(
        &self,
        table_id: Option<TableId>,
    ) -> Result<Vec<skra_model::ViewDef>, StorageError> {
        self.with_reader(|reader| match table_id {
            Some(tid) => schema_v5::load_views_for_table(reader, tid),
            None => schema_v5::load_all_views(reader),
        })
    }

    /// Lists all persisted dashboards ordered by `(sort_order, created_at)`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or decoding failure.
    pub fn list_dashboards(&self) -> Result<Vec<skra_model::DashboardDef>, StorageError> {
        self.with_reader(schema_v5::load_all_dashboards)
    }

    /// Lists persisted import profiles (optionally scoped to a single `table_id`).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite or decoding failure.
    pub fn list_import_profiles(
        &self,
        table_id: Option<TableId>,
    ) -> Result<Vec<skra_model::ImportProfileDef>, StorageError> {
        self.with_reader(|reader| match table_id {
            Some(tid) => schema_v5::load_import_profiles_for_table(reader, tid),
            None => schema_v5::load_all_import_profiles(reader),
        })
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

    /// Stores a content-addressed blob by streaming from `path` in 64 KiB chunks with
    /// incremental BLAKE3 hashing (rejects symlinks and FIFOs; never buffers large files in RAM).
    ///
    /// # Errors
    /// Returns [`StorageError`] on path guard, I/O, or SQLite failure.
    pub fn put_blob_from_file(
        &self,
        path: impl AsRef<Path>,
        mime_type: &str,
        original_name: Option<&str>,
    ) -> Result<BlobMeta, StorageError> {
        let staged = blobs::stage_blob_from_file(&self.paths, path.as_ref())?;
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        blobs::commit_staged_file_blob(&mut conn, &self.paths, &staged, mime_type, original_name)
    }

    /// Exports a blob by BLAKE3 hash directly to `dest_path` in 64 KiB chunks while verifying
    /// exact size and checksum before atomic rename (rejects symlinks and live bundle targets).
    ///
    /// # Errors
    /// Returns [`StorageError::BlobNotFound`], [`StorageError::BlobCorrupted`], or I/O/path errors.
    pub fn export_blob_to_file(
        &self,
        hash: BlobHash,
        dest_path: impl AsRef<Path>,
    ) -> Result<BlobMeta, StorageError> {
        self.with_reader(|reader| {
            blobs::export_blob_to_file(reader, &self.paths, hash, dest_path.as_ref())
        })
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

    pub(crate) const fn bundle_paths(&self) -> &BundlePaths {
        &self.paths
    }

    pub(crate) fn lock_writer(&self) -> Result<MutexGuard<'_, Connection>, StorageError> {
        self.writer.lock().map_err(|_| StorageError::LockPoisoned)
    }

    /// Exports a portable `.skra` ZIP archive containing `manifest.json`, standalone
    /// `data.sqlite`, and all BLAKE3-verified external blobs.
    ///
    /// # Errors
    /// Returns [`StorageError`] if `dest_zip` is unsafe or archive creation fails.
    pub fn export_skra_archive(
        &self,
        dest_zip: impl AsRef<Path>,
    ) -> Result<ArchiveExportSummary, StorageError> {
        exchange::export_skra_archive(self, dest_zip.as_ref())
    }

    /// Imports and verifies a portable `.skra` ZIP archive into a fresh/empty `dest_dir`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on security guard failure, corruption, or non-empty destination.
    pub fn import_skra_archive(
        archive_path: impl AsRef<Path>,
        dest_dir: impl AsRef<Path>,
    ) -> Result<Self, StorageError> {
        exchange::import_skra_archive(archive_path.as_ref(), dest_dir.as_ref())
    }

    /// Exports a self-contained flat `.sqlite` snapshot (`journal_mode = DELETE`, zero sidecars).
    ///
    /// # Errors
    /// Returns [`StorageError`] if `dest_sqlite` is unsafe or backup/checkpoint fails.
    pub fn export_flat_sqlite(&self, dest_sqlite: impl AsRef<Path>) -> Result<(), StorageError> {
        exchange::export_flat_sqlite(self, dest_sqlite.as_ref())
    }

    /// Exports a table to RFC 4180 CSV with optional BOM and formula-injection protection.
    ///
    /// # Errors
    /// Returns [`StorageError`] if `table_id` is missing, `dest_path` is unsafe, or I/O fails.
    pub fn export_table_csv(
        &self,
        table_id: TableId,
        dest_path: impl AsRef<Path>,
        opts: &CsvExportOptions,
    ) -> Result<u64, StorageError> {
        exchange::export_table_csv(self, table_id, dest_path.as_ref(), opts)
    }

    /// Exports a table to a typed Excel `.xlsx` workbook with frozen header row.
    ///
    /// # Errors
    /// Returns [`StorageError`] if `table_id` is missing, `dest_path` is unsafe, or writing fails.
    pub fn export_table_xlsx(
        &self,
        table_id: TableId,
        dest_path: impl AsRef<Path>,
        opts: &TabularExportOptions,
    ) -> Result<u64, StorageError> {
        exchange::export_table_xlsx(self, table_id, dest_path.as_ref(), opts)
    }

    /// Exports a table to a JSON array (`ndjson = false`) or NDJSON (`ndjson = true`).
    ///
    /// # Errors
    /// Returns [`StorageError`] if `table_id` is missing, `dest_path` is unsafe, or I/O fails.
    pub fn export_table_json(
        &self,
        table_id: TableId,
        dest_path: impl AsRef<Path>,
        ndjson: bool,
    ) -> Result<u64, StorageError> {
        exchange::export_table_json(self, table_id, dest_path.as_ref(), ndjson)
    }

    /// Produces a strictly deterministic, timestamp-free [`SchemaDump`].
    ///
    /// # Errors
    /// Returns [`StorageError`] if catalog loading fails.
    pub fn export_schema_dump(&self) -> Result<SchemaDump, StorageError> {
        exchange::export_schema_dump(self)
    }

    /// Produces a strictly deterministic [`SchemaDump`] read-only without mutating `bundle_dir`.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the bundle is invalid or catalog loading fails.
    pub fn export_schema_dump_readonly(
        bundle_dir: impl AsRef<Path>,
    ) -> Result<SchemaDump, StorageError> {
        exchange::export_schema_dump_readonly(bundle_dir.as_ref())
    }

    /// Writes a strictly deterministic canonical JSON schema dump to `dest_path` and returns it.
    ///
    /// # Errors
    /// Returns [`StorageError`] if catalog loading or atomic file writing fails.
    pub fn export_schema_dump_json(
        &self,
        dest_path: impl AsRef<Path>,
    ) -> Result<String, StorageError> {
        exchange::export_schema_dump_json(self, dest_path.as_ref())
    }

    /// Runs a read-only dry-run preview of a CSV, XLSX, JSON, or NDJSON import file.
    ///
    /// # Errors
    /// Returns [`StorageError`] if the file is unreadable, exceeds limits, or fails parsing.
    pub fn preview_tabular_import(
        path: impl AsRef<Path>,
        format: ImportFormat,
        delimiter_hint: Option<char>,
        sheet_name: Option<&str>,
        has_header: bool,
        max_sample_rows: usize,
    ) -> Result<ImportPreview, StorageError> {
        exchange::preview_tabular_import(
            path.as_ref(),
            format,
            delimiter_hint,
            sheet_name,
            has_header,
            max_sample_rows,
        )
    }

    /// Executes a transactional tabular import using `profile` (Upsert, FK lookup, quarantine,
    /// OpLog/HLC, formulas, FTS5, and unified Undo).
    ///
    /// # Errors
    /// Returns [`StorageError`] on invalid file/profile or `AbortOnError` validation failure.
    pub fn run_tabular_import(
        &self,
        table_id: TableId,
        path: impl AsRef<Path>,
        profile: &ImportProfileConfig,
    ) -> Result<ImportReport, StorageError> {
        exchange::run_tabular_import(self, table_id, path.as_ref(), profile)
    }

    // --- Engine Format v6 & Unified Action Bus Support ---

    /// Executes a [`Command`] with optimistic concurrency [`Preconditions`] and tags
    /// `_skra_undo_log` with `(caller_kind, caller_id)`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on precondition mismatch, validation failure, or SQLite error.
    pub fn execute_with_preconditions(
        &self,
        command: Command,
        preconditions: Preconditions,
        caller_kind: CallerKind,
        caller_id: &str,
    ) -> Result<CommandOutcome, StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        action_ops::execute_with_preconditions(
            &mut conn,
            &self.paths,
            command,
            preconditions,
            caller_kind,
            caller_id,
        )
    }

    /// Simulates a [`Command`] inside a rolled-back `SAVEPOINT` without mutating the database.
    ///
    /// # Errors
    /// Returns [`StorageError`] on precondition mismatch, validation failure, or SQLite error.
    pub fn execute_dry_run(
        &self,
        command: &Command,
        preconditions: Preconditions,
    ) -> Result<DryRunReport, StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        action_ops::execute_dry_run(&mut conn, command, preconditions)
    }

    /// Executes a composable record/link batch with preconditions and tags `_skra_undo_log`
    /// with `(caller_kind, caller_id)`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on precondition mismatch, non-batchable command, or validation error.
    pub fn execute_batch_with_preconditions(
        &self,
        commands: &[Command],
        preconditions: Preconditions,
        caller_kind: CallerKind,
        caller_id: &str,
    ) -> Result<Vec<CommandOutcome>, StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        action_ops::execute_batch_with_preconditions(
            &mut conn,
            commands,
            preconditions,
            caller_kind,
            caller_id,
        )
    }

    /// Simulates a composable record/link batch inside a single rolled-back transaction.
    ///
    /// # Errors
    /// Returns [`StorageError`] on precondition mismatch, non-batchable command, or validation error.
    pub fn execute_batch_dry_run(
        &self,
        commands: &[Command],
        preconditions: Preconditions,
    ) -> Result<DryRunReport, StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        action_ops::execute_batch_dry_run(&mut conn, commands, preconditions)
    }

    /// Deterministically upserts a single record matched by `match_columns` atomically inside
    /// a single `BEGIN IMMEDIATE` transaction.
    /// Returns `(outcome, inserted)` where `inserted == true` means a new row was created.
    ///
    /// # Errors
    /// Returns [`StorageError::AmbiguousKeyMatch`] if `>= 2` active rows match, precondition errors,
    /// or validation/SQLite errors.
    pub fn upsert_record(
        &self,
        table_id: TableId,
        match_columns: &[ColumnId],
        values: &std::collections::BTreeMap<ColumnId, skra_model::CellValue>,
        caller_kind: CallerKind,
        caller_id: &str,
    ) -> Result<(CommandOutcome, bool), StorageError> {
        self.upsert_record_with_preconditions(
            table_id,
            match_columns,
            values,
            Preconditions::default(),
            caller_kind,
            caller_id,
        )
    }

    /// Atomically upserts a single record with optimistic concurrency [`Preconditions`].
    ///
    /// # Errors
    /// Returns [`StorageError`] on precondition conflict, ambiguity, validation, or SQLite error.
    pub fn upsert_record_with_preconditions(
        &self,
        table_id: TableId,
        match_columns: &[ColumnId],
        values: &std::collections::BTreeMap<ColumnId, skra_model::CellValue>,
        preconditions: Preconditions,
        caller_kind: CallerKind,
        caller_id: &str,
    ) -> Result<(CommandOutcome, bool), StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        action_ops::upsert_record(
            &mut conn,
            table_id,
            match_columns,
            values,
            preconditions,
            caller_kind,
            caller_id,
        )
    }

    /// Simulates an atomic upsert inside a rolled-back `BEGIN IMMEDIATE` transaction.
    ///
    /// # Errors
    /// Returns [`StorageError`] on precondition conflict, ambiguity, validation, or SQLite error.
    pub fn upsert_record_dry_run(
        &self,
        table_id: TableId,
        match_columns: &[ColumnId],
        values: &std::collections::BTreeMap<ColumnId, skra_model::CellValue>,
        preconditions: Preconditions,
    ) -> Result<(DryRunReport, bool), StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        action_ops::upsert_record_dry_run(&mut conn, table_id, match_columns, values, preconditions)
    }

    /// Returns metadata for a persisted blob in `_skra_blobs`, or `None` if absent.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite decode failures.
    pub fn get_blob_meta(&self, hash: BlobHash) -> Result<Option<BlobMeta>, StorageError> {
        self.with_reader(|conn| blobs::get_blob_meta(conn, hash))
    }

    /// Returns current Undo/Redo stack status.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    pub fn undo_status(&self) -> Result<UndoStatus, StorageError> {
        self.with_reader(undo::undo_status)
    }

    /// Lists up to `limit` newest entries from `_skra_undo_log`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    pub fn list_undo_entries(&self, limit: usize) -> Result<Vec<UndoEntrySummary>, StorageError> {
        self.with_reader(|conn| undo::list_undo_entries(conn, limit))
    }

    /// Reverts a specific transaction ONLY if owned by `(caller_kind, caller_id)`.
    ///
    /// # Errors
    /// Returns [`StorageError::UndoTxNotOwned`] if the transaction is missing, already undone,
    /// belongs to another caller, or contains a schema operation.
    pub fn undo_own_tx(
        &self,
        tx_id: TxId,
        caller_kind: CallerKind,
        caller_id: &str,
    ) -> Result<CommandOutcome, StorageError> {
        let mut conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        undo::undo_own_tx(&mut conn, &self.paths, tx_id, caller_kind, caller_id)
    }

    /// Looks up a non-expired idempotency cache entry in `_skra_idempotency`.
    ///
    /// # Errors
    /// Returns [`StorageError::IdempotencyConflict`] if the key exists with a different payload hash.
    pub fn lookup_idempotency(
        &self,
        scope_key: &str,
        idempotency_key: &str,
        incoming_hash: &[u8; 32],
    ) -> Result<Option<String>, StorageError> {
        self.with_reader(|conn| {
            schema_v6::lookup_idempotency(
                conn,
                scope_key,
                idempotency_key,
                incoming_hash,
                catalog::now_ms(),
            )
        })
    }

    /// Stores a committed response JSON in `_skra_idempotency`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    #[allow(clippy::too_many_arguments)]
    pub fn store_idempotency(
        &self,
        scope_key: &str,
        idempotency_key: &str,
        action_id: &str,
        request_hash: &[u8; 32],
        response_json: &str,
        ttl_ms: i64,
    ) -> Result<bool, StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        schema_v6::store_idempotency(
            &conn,
            scope_key,
            idempotency_key,
            action_id,
            request_hash,
            response_json,
            catalog::now_ms(),
            ttl_ms,
        )
    }

    /// Appends one entry to the device-local `_skra_audit_log`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    #[allow(clippy::too_many_arguments)]
    pub fn append_audit_entry(
        &self,
        caller_kind: CallerKind,
        caller_id: &str,
        action_kind: &str,
        target_table: Option<TableId>,
        affected_rows: u64,
        tx_id: Option<TxId>,
        outcome: AuditOutcome,
        summary_json: &str,
    ) -> Result<i64, StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        schema_v6::append_audit_entry(
            &conn,
            caller_kind,
            caller_id,
            action_kind,
            target_table,
            affected_rows,
            tx_id,
            outcome,
            summary_json,
        )
    }

    /// Lists up to `limit` newest entries from `_skra_audit_log`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    pub fn list_audit_log(&self, limit: usize) -> Result<Vec<AuditEntry>, StorageError> {
        self.with_reader(|conn| schema_v6::list_audit_log(conn, limit))
    }

    /// Returns the current monotonic change revision (`MAX(change_seq)`).
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    pub fn current_change_revision(&self) -> Result<u64, StorageError> {
        self.with_reader(schema_v6::current_change_revision)
    }

    /// Lists up to `limit` [`ChangeEvent`]s strictly after `after_seq`.
    /// Returns `(events, next_seq, resync_required)`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    pub fn list_changes_since(
        &self,
        after_seq: u64,
        table_filter: Option<&[TableId]>,
        include_global_events: bool,
        limit: usize,
    ) -> Result<(Vec<ChangeEvent>, u64, bool), StorageError> {
        self.with_reader(|conn| {
            schema_v6::list_changes_since(
                conn,
                after_seq,
                table_filter,
                include_global_events,
                limit,
            )
        })
    }

    /// Lists all persisted migration records from `_skra_migrations`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    pub fn list_migrations(&self) -> Result<Vec<MigrationRecord>, StorageError> {
        self.with_reader(schema_v6::list_migrations)
    }

    /// Reads the current replica [`HlcTimestamp`] watermark from `_skra_meta`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    pub fn read_hlc_watermark(&self) -> Result<HlcTimestamp, StorageError> {
        self.with_reader(action_ops::read_hlc_watermark)
    }

    /// Runs `PRAGMA wal_checkpoint(TRUNCATE)` and returns `(busy, log_frames, checkpointed_frames)`.
    ///
    /// # Errors
    /// Returns [`StorageError`] on SQLite failures.
    pub fn wal_checkpoint_truncate(&self) -> Result<(i64, i64, i64), StorageError> {
        let conn = self.writer.lock().map_err(|_| StorageError::LockPoisoned)?;
        action_ops::wal_checkpoint_truncate(&conn)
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
        assert_eq!(CATALOG_SCHEMA_VERSION, skra_model::SchemaVersion(6));
    }
}
