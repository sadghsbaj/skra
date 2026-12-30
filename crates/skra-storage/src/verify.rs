//! Full database integrity verification (`skra verify`) and bundle inspection statistics
//! with WAL read-transaction snapshot isolation and zero-mutation read-only diagnostics.

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use skra_model::{
    BlobHash, DatabaseId, Enforcement, FieldType, NodeId, RelationKind, SchemaVersion,
};

use crate::blobs::stream_verify_external_blob;
use crate::bundle::{
    BundleManifest, BundlePaths, OpenWarning, detect_cloud_sync_folder, read_manifest,
    run_integrity_check, validate_header_readonly,
};
use crate::catalog;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::schema_ops::count_fk_violations;

/// Single diagnostic issue discovered by [`verify_database`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyIssue {
    /// Machine-readable check category (`"sqlite_integrity"`, `"foreign_key"`, `"catalog_parity"`, `"blob"`, `"manifest"`).
    pub category: String,
    /// Technical diagnostic message.
    pub detail: String,
}

/// Complete verification result returned by `Database::verify` and `Database::verify_readonly`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    /// `true` iff every check succeeded with zero issues.
    pub ok: bool,
    /// Number of physical user tables verified.
    pub tables_checked: usize,
    /// Number of readable SQLite views verified.
    pub views_checked: usize,
    /// Number of blobs verified with BLAKE3 checksums.
    pub blobs_checked: usize,
    /// Detailed list of any detected issues.
    pub issues: Vec<VerifyIssue>,
}

/// High-level inspection statistics for `skra inspect`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseStats {
    /// Current logical schema version.
    pub schema_version: SchemaVersion,
    /// Count of active user tables.
    pub active_tables: usize,
    /// Count of archived user tables.
    pub archived_tables: usize,
    /// Count of active columns across active tables.
    pub active_columns: usize,
    /// Count of active relations.
    pub active_relations: usize,
    /// Total active records across all active user tables.
    pub total_active_records: u64,
    /// Count of persisted blobs in `_skra_blobs`.
    pub total_blobs: u64,
    /// Count of open cell issues on active records (quarantine + soft warnings).
    pub open_cell_issues: u64,
    /// Count of operation-log entries in `_skra_oplog`.
    pub oplog_entries: u64,
}

/// RAII read-transaction guard providing consistent point-in-time WAL snapshot isolation.
struct ReadSnapshotGuard<'a> {
    conn: &'a Connection,
}

impl<'a> ReadSnapshotGuard<'a> {
    fn enter(conn: &'a Connection) -> Result<Self, StorageError> {
        conn.execute_batch("BEGIN DEFERRED;")?;
        Ok(Self { conn })
    }
}

impl Drop for ReadSnapshotGuard<'_> {
    fn drop(&mut self) {
        let _ = self.conn.execute_batch("ROLLBACK;");
    }
}

/// Strict read-only bundle verification that NEVER mutates `tmp/`, `manifest.json`, or SQLite
/// and reports SQLite / header / manifest corruption inside [`VerificationReport`].
pub(crate) fn verify_bundle_readonly(
    paths: &BundlePaths,
) -> Result<VerificationReport, StorageError> {
    if !paths.sqlite.exists() {
        return Err(StorageError::NotFound(paths.root.clone()));
    }

    let (conn, _user_version) = match validate_header_readonly(&paths.sqlite) {
        Ok(pair) => pair,
        Err(err) => {
            return Ok(VerificationReport {
                ok: false,
                tables_checked: 0,
                views_checked: 0,
                blobs_checked: 0,
                issues: vec![VerifyIssue {
                    category: "sqlite_integrity".to_owned(),
                    detail: err.to_string(),
                }],
            });
        }
    };

    let mut report = match verify_database(&conn, paths) {
        Ok(r) => r,
        Err(err) => VerificationReport {
            ok: false,
            tables_checked: 0,
            views_checked: 0,
            blobs_checked: 0,
            issues: vec![VerifyIssue {
                category: "sqlite_integrity".to_owned(),
                detail: err.to_string(),
            }],
        },
    };

    report.ok = report.issues.is_empty();
    Ok(report)
}

/// Runs SQLite FTS5's built-in `'integrity-check'` command on a writable connection (when
/// engine format >= v2 and `_skra_fts` exists), appending any error to `report`.
pub(crate) fn check_fts5_integrity(
    conn: &Connection,
    report: &mut VerificationReport,
) -> Result<(), StorageError> {
    let user_version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if user_version < 2 {
        return Ok(());
    }
    let has_fts: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_fts')",
        [],
        |r| r.get(0),
    )?;
    if !has_fts {
        return Ok(());
    }
    if let Err(err) = conn.execute(
        "INSERT INTO _skra_fts(_skra_fts) VALUES('integrity-check')",
        [],
    ) {
        report.issues.push(VerifyIssue {
            category: "sqlite_integrity".to_owned(),
            detail: format!("FTS5 integrity-check failed: {err}"),
        });
        report.ok = false;
    }
    Ok(())
}

/// Strict read-only bundle inspection for `skra inspect` (zero writes to bundle).
pub(crate) fn inspect_bundle_readonly(
    paths: &BundlePaths,
) -> Result<(BundleManifest, DatabaseStats, Vec<OpenWarning>), StorageError> {
    let (conn, user_version) = validate_header_readonly(&paths.sqlite)?;
    let _snap = ReadSnapshotGuard::enter(&conn)?;

    let mut warnings = Vec::new();
    if let Some(provider) = detect_cloud_sync_folder(&paths.root) {
        warnings.push(OpenWarning::LiveDatabaseInCloudSyncFolder {
            detected_provider: provider,
        });
    }

    let authoritative_manifest = catalog::read_manifest_from_meta(&conn, user_version)?;
    let disk_manifest = read_manifest(&paths.root).ok();
    if disk_manifest.as_ref() != Some(&authoritative_manifest) {
        warnings.push(OpenWarning::ManifestRegenerated);
    }

    let stats = collect_stats_in_snapshot(&conn)?;
    Ok((authoritative_manifest, stats, warnings))
}

/// Runs comprehensive verification across SQLite, `_skra_meta`, catalog parity, physical
/// columns/indexes/FKs, join tables, view compilation, attachment blob references, and BLAKE3
/// checksums inside a single consistent WAL read snapshot.
#[allow(clippy::too_many_lines)]
pub(crate) fn verify_database(
    conn: &Connection,
    paths: &BundlePaths,
) -> Result<VerificationReport, StorageError> {
    let _snap = ReadSnapshotGuard::enter(conn)?;
    let mut issues = Vec::new();

    // 1. SQLite full integrity check.
    if let Err(err) = run_integrity_check(conn, true) {
        issues.push(VerifyIssue {
            category: "sqlite_integrity".to_owned(),
            detail: err.to_string(),
        });
    }

    // 2. Foreign-key check.
    let fk_violations = count_fk_violations(conn)?;
    if fk_violations > 0 {
        issues.push(VerifyIssue {
            category: "foreign_key".to_owned(),
            detail: format!("{fk_violations} foreign key violation(s) detected"),
        });
    }

    // 3. Validate required `_skra_meta` invariants and `manifest.json` parity.
    verify_meta_table(conn, &mut issues);
    let user_version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let user_version_u32 = u32::try_from(user_version).unwrap_or(0);
    match catalog::read_manifest_from_meta(conn, user_version_u32) {
        Ok(expected_manifest) => match read_manifest(&paths.root) {
            Ok(disk_manifest) if disk_manifest == expected_manifest => {}
            Ok(_) => {
                issues.push(VerifyIssue {
                    category: "manifest".to_owned(),
                    detail: "manifest.json differs from authoritative _skra_meta".to_owned(),
                });
            }
            Err(err) => {
                issues.push(VerifyIssue {
                    category: "manifest".to_owned(),
                    detail: format!("manifest.json unreadable or corrupt: {err}"),
                });
            }
        },
        Err(err) => {
            issues.push(VerifyIssue {
                category: "manifest".to_owned(),
                detail: format!("failed reading authoritative manifest from _skra_meta: {err}"),
            });
        }
    }

    // 4. Catalog vs. sqlite_master parity (forward & reverse, columns, FKs, unique indexes, views,
    //    strict table allowlist, and zero SQLite triggers).
    let sqlite_tables = load_sqlite_objects(conn, "table")?;
    let sqlite_views = load_sqlite_objects(conn, "view")?;
    let sqlite_triggers = load_sqlite_objects(conn, "trigger")?;
    for trig in &sqlite_triggers {
        issues.push(VerifyIssue {
            category: "schema".to_owned(),
            detail: format!("unexpected SQLite trigger `{trig}` is forbidden"),
        });
    }
    verify_required_engine_tables(user_version, &sqlite_tables, &mut issues);

    let tables = catalog::load_all_tables(conn)?;
    let all_columns = catalog::load_all_columns(conn)?;
    let relations = catalog::load_all_relations(conn)?;

    let table_by_id: HashMap<_, _> = tables.iter().map(|t| (t.id, t)).collect();
    let mut expected_user_tables: HashSet<String> = HashSet::new();
    let mut expected_views: HashSet<String> = HashSet::new();

    for tbl in &tables {
        expected_user_tables.insert(tbl.physical_name.clone());
        if sqlite_tables.contains(&tbl.physical_name) {
            verify_physical_table_structure(
                conn,
                tbl,
                &all_columns,
                &relations,
                &table_by_id,
                &mut issues,
            )?;
        } else {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "catalog table {} missing physical SQLite table {}",
                    tbl.id, tbl.physical_name
                ),
            });
        }

        if tbl.archived_at.is_none() {
            expected_views.insert(tbl.display_name.as_str().to_owned());
            if !sqlite_views.contains(tbl.display_name.as_str()) {
                issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!(
                        "active table {} missing readable SQLite view `{}`",
                        tbl.id,
                        tbl.display_name.as_str()
                    ),
                });
            }
        }
    }

    for rel in relations
        .iter()
        .filter(|r| r.kind == RelationKind::ManyToMany)
    {
        if let Some(jname) = &rel.join_table_name {
            expected_user_tables.insert(jname.clone());
            if sqlite_tables.contains(jname) {
                verify_join_table_structure(conn, rel, jname, &table_by_id, &mut issues)?;
            } else {
                issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!(
                        "M:N relation {} missing physical join table {jname}",
                        rel.id
                    ),
                });
            }
        } else {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!("M:N relation {} has NULL join_table_name", rel.id),
            });
        }
    }

    // Reverse parity & strict allowlist: reject orphaned physical user/join tables AND any
    // rogue/unknown SQLite table not in the Skra engine allowlist or catalog.
    for phys in &sqlite_tables {
        if expected_user_tables.contains(phys) || is_allowed_engine_table(phys) {
            continue;
        }
        if phys.starts_with("t_") || phys.starts_with("r_") {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!("orphaned physical SQLite table `{phys}` not present in catalog"),
            });
        } else {
            issues.push(VerifyIssue {
                category: "schema".to_owned(),
                detail: format!(
                    "unexpected SQLite table `{phys}` not permitted by Skra schema allowlist"
                ),
            });
        }
    }
    for view_name in &sqlite_views {
        if expected_views.contains(view_name) {
            let vq = quote_ident(view_name);
            if let Err(err) = conn.prepare(&format!("EXPLAIN SELECT * FROM {vq} LIMIT 0")) {
                issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!("view `{view_name}` failed to compile: {err}"),
                });
            }
        } else {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "unexpected SQLite view `{view_name}` not matching any active table"
                ),
            });
        }
    }

    // 5. Verify FTS5 index parity (for engine format v2+ bundles).
    if user_version >= 2 {
        verify_fts_parity(conn, &sqlite_tables, &tables, &mut issues)?;
    }

    // 6. Verify every blob's size and BLAKE3 checksum (inline & symlink-safe streaming external).
    let mut blobs_checked = 0usize;
    let mut known_blob_hashes: HashSet<BlobHash> = HashSet::new();
    // In Lazy sync mode (Engine v4+), remote-present blobs tracked in `_skra_sync_blobs`
    // are valid attachment references even before on-demand local download.
    if user_version >= 4 {
        let has_sync_blobs: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_sync_blobs')",
            [],
            |r| r.get(0),
        )?;
        if has_sync_blobs {
            let mut sb_stmt =
                conn.prepare("SELECT blake3_hash FROM _skra_sync_blobs WHERE remote_present = 1")?;
            let mut sb_rows = sb_stmt.query([])?;
            while let Some(r) = sb_rows.next()? {
                let hb: Vec<u8> = r.get(0)?;
                known_blob_hashes.insert(BlobHash::from_slice(&hb)?);
            }
        }
    }
    let mut blob_stmt =
        conn.prepare("SELECT blake3_hash, storage_tier, size_bytes, inline_data FROM _skra_blobs")?;
    let mut blob_rows = blob_stmt.query([])?;
    while let Some(r) = blob_rows.next()? {
        blobs_checked = blobs_checked.saturating_add(1);
        let hash_bytes: Vec<u8> = r.get(0)?;
        let expected = BlobHash::from_slice(&hash_bytes)?;
        known_blob_hashes.insert(expected);
        let tier: String = r.get(1)?;
        let recorded_size: i64 = r.get(2)?;
        let inline_data: Option<Vec<u8>> = r.get(3)?;

        match tier.as_str() {
            "inline" => match inline_data {
                Some(bytes) => {
                    let actual_size = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
                    if actual_size != recorded_size {
                        issues.push(VerifyIssue {
                            category: "blob".to_owned(),
                            detail: format!(
                                "size mismatch for {expected}: catalog={recorded_size}, actual={actual_size}"
                            ),
                        });
                    }
                    let actual = BlobHash::from_bytes(*blake3::hash(&bytes).as_bytes());
                    if actual != expected {
                        issues.push(VerifyIssue {
                            category: "blob".to_owned(),
                            detail: format!("BLAKE3 mismatch for {expected}: computed {actual}"),
                        });
                    }
                }
                None => issues.push(VerifyIssue {
                    category: "blob".to_owned(),
                    detail: format!("blob {expected}: missing inline_data"),
                }),
            },
            "external" => match u64::try_from(recorded_size) {
                Ok(expected_u64) => {
                    if let Err(err) = stream_verify_external_blob(paths, expected, expected_u64) {
                        issues.push(VerifyIssue {
                            category: "blob".to_owned(),
                            detail: format!("blob {expected}: {err}"),
                        });
                    }
                }
                Err(_) => issues.push(VerifyIssue {
                    category: "blob".to_owned(),
                    detail: format!("blob {expected}: negative catalog size {recorded_size}"),
                }),
            },
            other => issues.push(VerifyIssue {
                category: "blob".to_owned(),
                detail: format!("blob {expected}: unknown storage_tier `{other}`"),
            }),
        }
    }

    // 6. Verify ALL attachment cells (active & soft-deleted) only reference known blobs.
    for col in all_columns
        .iter()
        .filter(|c| c.field_type == FieldType::Attachment)
    {
        let Some(tbl) = table_by_id.get(&col.table_id) else {
            continue;
        };
        if !sqlite_tables.contains(&tbl.physical_name) {
            continue;
        }
        let tbl_q = quote_ident(&tbl.physical_name);
        let col_q = quote_ident(&col.physical_name);
        let mut stmt = conn.prepare(&format!(
            "SELECT {col_q} FROM {tbl_q} WHERE {col_q} IS NOT NULL"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let json_str: String = r.get(0)?;
            match serde_json::from_str::<Vec<String>>(&json_str) {
                Ok(hexes) => {
                    for h in hexes {
                        match h.parse::<BlobHash>() {
                            Ok(bh) => {
                                if !known_blob_hashes.contains(&bh) {
                                    issues.push(VerifyIssue {
                                        category: "blob".to_owned(),
                                        detail: format!(
                                            "dangling attachment reference {bh} in {}.{}",
                                            tbl.physical_name, col.physical_name
                                        ),
                                    });
                                }
                            }
                            Err(_) => {
                                issues.push(VerifyIssue {
                                    category: "blob".to_owned(),
                                    detail: format!(
                                        "malformed attachment hash `{h}` in {}.{}",
                                        tbl.physical_name, col.physical_name
                                    ),
                                });
                            }
                        }
                    }
                }
                Err(e) => {
                    issues.push(VerifyIssue {
                        category: "blob".to_owned(),
                        detail: format!(
                            "malformed attachment JSON in {}.{}: {e}",
                            tbl.physical_name, col.physical_name
                        ),
                    });
                }
            }
        }
    }

    // 6. Verify formula DAG acyclicity across active tables.
    if let Ok(cat_snap) = catalog::load_catalog(conn)
        && let Err(err) = skra_script::FormulaDag::from_catalog(&cat_snap)
    {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: format!("formula DAG integrity failure: {err}"),
        });
    }

    let mut report = VerificationReport {
        ok: issues.is_empty(),
        tables_checked: tables.len(),
        views_checked: sqlite_views.len(),
        blobs_checked,
        issues,
    };
    let known_table_ids: HashSet<_> = tables.iter().map(|t| t.id).collect();
    crate::schema_v5::verify_v5_tables(
        conn,
        user_version,
        &sqlite_tables,
        &known_table_ids,
        &mut report,
    )?;
    crate::schema_v6::verify_v6_tables(conn, user_version, &sqlite_tables, &mut report)?;

    Ok(report)
}

fn verify_meta_table(conn: &Connection, issues: &mut Vec<VerifyIssue>) {
    if let Err(err) = catalog::get_meta(conn, "db_id").and_then(|s| Ok(s.parse::<DatabaseId>()?)) {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: format!("invalid _skra_meta.db_id: {err}"),
        });
    }
    if let Err(err) = catalog::read_schema_version(conn) {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: format!("invalid _skra_meta.schema_version: {err}"),
        });
    }
    match catalog::get_meta(conn, "local_node_id") {
        Ok(raw) => {
            if NodeId::new(raw).is_none() {
                issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: "invalid _skra_meta.local_node_id".to_owned(),
                });
            }
        }
        Err(err) => issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: format!("missing _skra_meta.local_node_id: {err}"),
        }),
    }
    if catalog::get_meta(conn, "last_hlc_phys_ms")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .is_none()
    {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: "invalid or missing _skra_meta.last_hlc_phys_ms".to_owned(),
        });
    }
    if catalog::get_meta(conn, "last_hlc_counter")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .is_none()
    {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: "invalid or missing _skra_meta.last_hlc_counter".to_owned(),
        });
    }
}

fn is_allowed_engine_table(name: &str) -> bool {
    if name.starts_with("sqlite_") {
        return true;
    }
    matches!(
        name,
        "_skra_meta"
            | "_skra_tables"
            | "_skra_columns"
            | "_skra_relations"
            | "_skra_migrations"
            | "_skra_blobs"
            | "_skra_cell_issues"
            | "_skra_undo_log"
            | "_skra_oplog"
            | "_skra_conflicts"
            | "_skra_fts"
            | "_skra_fts_data"
            | "_skra_fts_idx"
            | "_skra_fts_content"
            | "_skra_fts_docsize"
            | "_skra_fts_config"
            | "_skra_fts_map"
            | "_skra_scripts"
            | "_skra_cell_hlc"
            | "_skra_record_hlc"
            | "_skra_link_hlc"
            | "_skra_schema_hlc"
            | "_skra_sync_applied"
            | "_skra_sync_peers"
            | "_skra_sync_applied_batches"
            | "_skra_sync_blobs"
            | "_skra_sync_pending"
            | "_skra_sync_purged_entities"
            | "_skra_views"
            | "_skra_dashboards"
            | "_skra_import_profiles"
            | "_skra_idempotency"
            | "_skra_audit_log"
            | "_skra_change_feed"
    )
}

fn verify_required_engine_tables(
    user_version: i32,
    sqlite_tables: &HashSet<String>,
    issues: &mut Vec<VerifyIssue>,
) {
    if user_version >= 3 && !sqlite_tables.contains("_skra_scripts") {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: "engine v3+ database missing required system table `_skra_scripts`".to_owned(),
        });
    }
    if user_version >= 4 {
        const V4_TABLES: &[&str] = &[
            "_skra_cell_hlc",
            "_skra_record_hlc",
            "_skra_link_hlc",
            "_skra_schema_hlc",
            "_skra_sync_applied",
            "_skra_sync_peers",
            "_skra_sync_applied_batches",
            "_skra_sync_blobs",
            "_skra_sync_pending",
        ];
        for req in V4_TABLES {
            if !sqlite_tables.contains(*req) {
                issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!("engine v4+ database missing required system table `{req}`"),
                });
            }
        }
    }
}

fn verify_fts_parity(
    conn: &Connection,
    sqlite_tables: &HashSet<String>,
    tables: &[skra_model::TableDef],
    issues: &mut Vec<VerifyIssue>,
) -> Result<(), StorageError> {
    if !sqlite_tables.contains(crate::fts::FTS_MAP_TABLE_NAME)
        || !sqlite_tables.contains(crate::fts::FTS_TABLE_NAME)
    {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: "missing FTS5 tables `_skra_fts_map` or `_skra_fts`".to_owned(),
        });
        return Ok(());
    }

    // 1. Check that `_skra_fts_map` has no entries belonging to archived or unknown tables.
    let stale_table_rows: i64 = conn.query_row(
        "SELECT COUNT(*) FROM _skra_fts_map AS m
         WHERE NOT EXISTS (
             SELECT 1 FROM _skra_tables AS t
             WHERE t.table_id = m.table_id AND t.archived_at IS NULL
         )",
        [],
        |r| r.get(0),
    )?;
    if stale_table_rows > 0 {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: format!(
                "FTS5 map contains {stale_table_rows} stale row(s) for archived or unknown tables"
            ),
        });
    }

    // 2. Per-table bidirectional parity between active records and `_skra_fts_map` + `table_tok`.
    let mut expected_active: i64 = 0;
    for tbl in tables.iter().filter(|t| t.archived_at.is_none()) {
        if !sqlite_tables.contains(&tbl.physical_name) {
            continue;
        }
        let q = quote_ident(&tbl.physical_name);
        let cnt: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM {q} WHERE _deleted_at IS NULL"),
            [],
            |r| r.get(0),
        )?;
        expected_active = expected_active.saturating_add(cnt);

        let missing_in_fts: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM {q} AS p
                 WHERE p._deleted_at IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM _skra_fts_map AS m
                       WHERE m.table_id = ?1 AND m.record_id = p._id
                   )"
            ),
            rusqlite::params![tbl.id.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        let extra_in_fts: i64 = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM _skra_fts_map AS m
                 WHERE m.table_id = ?1
                   AND NOT EXISTS (
                       SELECT 1 FROM {q} AS p
                       WHERE p._id = m.record_id AND p._deleted_at IS NULL
                   )"
            ),
            rusqlite::params![tbl.id.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        let expected_tok = crate::fts::table_fts_token(tbl.id);
        let bad_tok_rows: i64 = conn.query_row(
            "SELECT COUNT(*) FROM _skra_fts_map AS m
             LEFT JOIN _skra_fts AS f ON f.rowid = m.fts_rowid
             WHERE m.table_id = ?1 AND (f.rowid IS NULL OR f.table_tok IS NOT ?2)",
            rusqlite::params![tbl.id.as_bytes().as_slice(), expected_tok],
            |r| r.get(0),
        )?;
        if missing_in_fts > 0 || extra_in_fts > 0 || bad_tok_rows > 0 {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "FTS5 desync on table {}: missing={missing_in_fts}, extra={extra_in_fts}, mismatched_fts_rowid_or_tok={bad_tok_rows}",
                    tbl.id
                ),
            });
        }
    }

    // 3. Global 1:1 count parity between `_skra_fts_map` and `_skra_fts` (detects orphan FTS rows).
    let map_count: i64 = conn.query_row("SELECT COUNT(*) FROM _skra_fts_map", [], |r| r.get(0))?;
    let fts_count: i64 = conn.query_row("SELECT COUNT(*) FROM _skra_fts", [], |r| r.get(0))?;
    if map_count != expected_active || fts_count != expected_active {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: format!(
                "FTS5 parity mismatch: active_records={expected_active}, fts_map={map_count}, fts={fts_count}"
            ),
        });
    }
    Ok(())
}

fn verify_join_table_structure(
    conn: &Connection,
    rel: &skra_model::RelationDef,
    join_table_name: &str,
    table_by_id: &HashMap<skra_model::TableId, &skra_model::TableDef>,
    issues: &mut Vec<VerifyIssue>,
) -> Result<(), StorageError> {
    let jq = quote_ident(join_table_name);
    let mut cols: HashSet<String> = HashSet::new();
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({jq})"))?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        cols.insert(r.get::<_, String>(1)?);
    }
    for req in [
        "_source_id",
        "_target_id",
        "_sort_order",
        "_created_at",
        "_deleted_at",
    ] {
        if !cols.contains(req) {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!("join table `{join_table_name}` missing column `{req}`"),
            });
        }
    }

    let expected_idx = format!("idx_{join_table_name}_target");
    let mut has_rev_idx = false;
    let mut idx_stmt = conn.prepare(&format!("PRAGMA index_list({jq})"))?;
    let mut idx_rows = idx_stmt.query([])?;
    while let Some(r) = idx_rows.next()? {
        if r.get::<_, String>(1)? == expected_idx {
            has_rev_idx = true;
        }
    }
    if !has_rev_idx {
        issues.push(VerifyIssue {
            category: "catalog_parity".to_owned(),
            detail: format!("join table `{join_table_name}` missing index `{expected_idx}`"),
        });
    }

    let mut fks: HashSet<(String, String)> = HashSet::new();
    let mut fk_stmt = conn.prepare(&format!("PRAGMA foreign_key_list({jq})"))?;
    let mut fk_rows = fk_stmt.query([])?;
    while let Some(r) = fk_rows.next()? {
        let target_table: String = r.get(2)?;
        let from_col: String = r.get(3)?;
        fks.insert((from_col, target_table));
    }

    if let (Some(src_tbl), Some(dst_tbl)) = (
        table_by_id.get(&rel.source_table_id),
        table_by_id.get(&rel.target_table_id),
    ) {
        if !fks.contains(&("_source_id".to_owned(), src_tbl.physical_name.clone())) {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "join table `{join_table_name}` missing FK `_source_id` -> `{}`",
                    src_tbl.physical_name
                ),
            });
        }
        if !fks.contains(&("_target_id".to_owned(), dst_tbl.physical_name.clone())) {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "join table `{join_table_name}` missing FK `_target_id` -> `{}`",
                    dst_tbl.physical_name
                ),
            });
        }
        if rel.archived_at.is_none()
            && src_tbl.archived_at.is_none()
            && dst_tbl.archived_at.is_none()
        {
            let sq = quote_ident(&src_tbl.physical_name);
            let dq = quote_ident(&dst_tbl.physical_name);
            let stale_links: i64 = conn.query_row(
                &format!(
                    "SELECT COUNT(*) FROM {jq} AS j
                     LEFT JOIN {sq} AS s ON s._id = j._source_id
                     LEFT JOIN {dq} AS d ON d._id = j._target_id
                     WHERE j._deleted_at IS NULL
                       AND (s._id IS NULL OR s._deleted_at IS NOT NULL
                            OR d._id IS NULL OR d._deleted_at IS NOT NULL)"
                ),
                [],
                |r| r.get(0),
            )?;
            if stale_links > 0 {
                issues.push(VerifyIssue {
                    category: "foreign_key".to_owned(),
                    detail: format!(
                        "{stale_links} active M:N link(s) in `{join_table_name}` reference soft-deleted or missing record(s)"
                    ),
                });
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn verify_physical_table_structure(
    conn: &Connection,
    tbl: &skra_model::TableDef,
    all_columns: &[skra_model::ColumnDef],
    relations: &[skra_model::RelationDef],
    table_by_id: &HashMap<skra_model::TableId, &skra_model::TableDef>,
    issues: &mut Vec<VerifyIssue>,
) -> Result<(), StorageError> {
    let tbl_q = quote_ident(&tbl.physical_name);

    // Physical column parity via PRAGMA table_info.
    let mut physical_cols: HashSet<String> = HashSet::new();
    let mut info_stmt = conn.prepare(&format!("PRAGMA table_info({tbl_q})"))?;
    let mut info_rows = info_stmt.query([])?;
    while let Some(r) = info_rows.next()? {
        physical_cols.insert(r.get::<_, String>(1)?);
    }

    let mut expected_cols: HashSet<String> = [
        "_id".to_owned(),
        "_created_at".to_owned(),
        "_updated_at".to_owned(),
        "_deleted_at".to_owned(),
    ]
    .into_iter()
    .collect();

    let table_cols: Vec<_> = all_columns
        .iter()
        .filter(|c| c.table_id == tbl.id && c.field_type.has_physical_column())
        .collect();
    for col in &table_cols {
        expected_cols.insert(col.physical_name.clone());
    }

    for exp in &expected_cols {
        if !physical_cols.contains(exp) {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "physical table {} missing expected column `{exp}`",
                    tbl.physical_name
                ),
            });
        }
    }
    for actual in &physical_cols {
        if !expected_cols.contains(actual) {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "physical table {} has unexpected extra column `{actual}`",
                    tbl.physical_name
                ),
            });
        }
    }

    // Foreign-key parity via PRAGMA foreign_key_list + soft-delete target liveness check.
    let mut fks: HashSet<(String, String)> = HashSet::new();
    let mut fk_stmt = conn.prepare(&format!("PRAGMA foreign_key_list({tbl_q})"))?;
    let mut fk_rows = fk_stmt.query([])?;
    while let Some(r) = fk_rows.next()? {
        let target_table: String = r.get(2)?;
        let from_col: String = r.get(3)?;
        fks.insert((from_col, target_table));
    }

    for rel in relations
        .iter()
        .filter(|r| r.source_table_id == tbl.id && r.kind != RelationKind::ManyToMany)
    {
        let Some(col) = table_cols.iter().find(|c| c.id == rel.source_column_id) else {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "relation {} references missing source column {}",
                    rel.id, rel.source_column_id
                ),
            });
            continue;
        };
        let Some(target_tbl) = table_by_id.get(&rel.target_table_id) else {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "relation {} references missing target table {}",
                    rel.id, rel.target_table_id
                ),
            });
            continue;
        };
        if !fks.contains(&(col.physical_name.clone(), target_tbl.physical_name.clone())) {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "physical table {} missing FK constraint on `{}` -> `{}`",
                    tbl.physical_name, col.physical_name, target_tbl.physical_name
                ),
            });
        }

        // For active tables & active relations, verify no active child points to a soft-deleted parent.
        if tbl.archived_at.is_none()
            && rel.archived_at.is_none()
            && target_tbl.archived_at.is_none()
        {
            let col_q = quote_ident(&col.physical_name);
            let dst_q = quote_ident(&target_tbl.physical_name);
            let dangling: i64 = conn.query_row(
                &format!(
                    "SELECT COUNT(*) FROM {tbl_q} AS s
                     JOIN {dst_q} AS d ON s.{col_q} = d._id
                     WHERE s._deleted_at IS NULL AND d._deleted_at IS NOT NULL"
                ),
                [],
                |r| r.get(0),
            )?;
            if dangling > 0 {
                issues.push(VerifyIssue {
                    category: "foreign_key".to_owned(),
                    detail: format!(
                        "{dangling} active row(s) in {}.{} reference soft-deleted target(s) in {}",
                        tbl.physical_name, col.physical_name, target_tbl.physical_name
                    ),
                });
            }
        }
    }

    // Hard-Unique index parity via PRAGMA index_list.
    let mut unique_indexes: HashSet<String> = HashSet::new();
    let mut idx_stmt = conn.prepare(&format!("PRAGMA index_list({tbl_q})"))?;
    let mut idx_rows = idx_stmt.query([])?;
    while let Some(r) = idx_rows.next()? {
        let name: String = r.get(1)?;
        let is_unique: i64 = r.get(2)?;
        if is_unique != 0 {
            unique_indexes.insert(name);
        }
    }

    for col in &table_cols {
        if col.archived_at.is_none() && col.constraints.unique == Some(Enforcement::Hard) {
            let expected_idx = format!("idx_{}_{}_uniq", tbl.physical_name, col.physical_name);
            if !unique_indexes.contains(&expected_idx) {
                issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!(
                        "physical table {} missing hard-unique index `{expected_idx}`",
                        tbl.physical_name
                    ),
                });
            }
        }
    }

    Ok(())
}

/// Computes high-level inspection statistics inside a single WAL read snapshot.
pub(crate) fn collect_stats(conn: &Connection) -> Result<DatabaseStats, StorageError> {
    let _snap = ReadSnapshotGuard::enter(conn)?;
    collect_stats_in_snapshot(conn)
}

fn collect_stats_in_snapshot(conn: &Connection) -> Result<DatabaseStats, StorageError> {
    let snapshot = catalog::load_catalog(conn)?;
    let active_tables: Vec<_> = snapshot
        .tables
        .iter()
        .filter(|t| t.archived_at.is_none())
        .collect();
    let archived_tables = snapshot.tables.len().saturating_sub(active_tables.len());
    let active_table_ids: HashSet<_> = active_tables.iter().map(|t| t.id).collect();
    let active_columns = snapshot
        .columns
        .iter()
        .filter(|c| c.archived_at.is_none() && active_table_ids.contains(&c.table_id))
        .count();
    let active_relations = snapshot
        .relations
        .iter()
        .filter(|r| r.archived_at.is_none())
        .count();

    let mut total_active_records = 0u64;
    for tbl in &active_tables {
        let q = quote_ident(&tbl.physical_name);
        let cnt: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM {q} WHERE _deleted_at IS NULL"),
            [],
            |r| r.get(0),
        )?;
        total_active_records = total_active_records.saturating_add(u64::try_from(cnt).unwrap_or(0));
    }

    let total_blobs: i64 = conn.query_row("SELECT COUNT(*) FROM _skra_blobs", [], |r| r.get(0))?;
    let open_cell_issues = catalog::count_open_cell_issues(conn)?;
    let oplog_entries: i64 =
        conn.query_row("SELECT COUNT(*) FROM _skra_oplog", [], |r| r.get(0))?;

    Ok(DatabaseStats {
        schema_version: snapshot.schema_version,
        active_tables: active_tables.len(),
        archived_tables,
        active_columns,
        active_relations,
        total_active_records,
        total_blobs: u64::try_from(total_blobs).unwrap_or(0),
        open_cell_issues,
        oplog_entries: u64::try_from(oplog_entries).unwrap_or(0),
    })
}

fn load_sqlite_objects(conn: &Connection, obj_type: &str) -> Result<HashSet<String>, StorageError> {
    let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = ?1")?;
    let mut rows = stmt.query([obj_type])?;
    let mut set = HashSet::new();
    while let Some(r) = rows.next()? {
        set.insert(r.get::<_, String>(0)?);
    }
    Ok(set)
}
