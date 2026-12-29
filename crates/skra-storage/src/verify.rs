//! Full database integrity verification (`skra verify`) and bundle inspection statistics.

use std::collections::{HashMap, HashSet};
use std::fs;

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use skra_model::{BlobHash, Enforcement, FieldType, RelationKind, SchemaVersion};

use crate::blobs::external_blob_path;
use crate::bundle::{BundlePaths, run_integrity_check};
use crate::catalog;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::schema_ops::count_fk_violations;

/// Single diagnostic issue discovered by [`verify_database`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyIssue {
    /// Machine-readable check category (`"sqlite_integrity"`, `"foreign_key"`, `"catalog_parity"`, `"blob"`).
    pub category: String,
    /// Technical diagnostic message.
    pub detail: String,
}

/// Complete verification result returned by `Database::verify`.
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
    /// Count of open cell issues (quarantine + soft warnings).
    pub open_cell_issues: u64,
    /// Count of operation-log entries in `_skra_oplog`.
    pub oplog_entries: u64,
}

/// Runs comprehensive verification across SQLite, catalog parity, physical columns/indexes/FKs,
/// view compilation, attachment blob references, and BLAKE3 checksums.
#[allow(clippy::too_many_lines)]
pub(crate) fn verify_database(
    conn: &Connection,
    paths: &BundlePaths,
) -> Result<VerificationReport, StorageError> {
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

    // 3. Catalog vs. sqlite_master parity (forward & reverse, columns, FKs, unique indexes, views).
    let sqlite_tables = load_sqlite_objects(conn, "table")?;
    let sqlite_views = load_sqlite_objects(conn, "view")?;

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
            if !sqlite_tables.contains(jname) {
                issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!(
                        "M:N relation {} missing physical join table {jname}",
                        rel.id
                    ),
                });
            }
        }
    }

    // Reverse parity: detect orphaned physical user/join/rebuild tables or stray views.
    for phys in &sqlite_tables {
        if (phys.starts_with("t_") || phys.starts_with("r_"))
            && !expected_user_tables.contains(phys)
        {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!("orphaned physical SQLite table `{phys}` not present in catalog"),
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

    // 4. Verify every blob's size and BLAKE3 checksum (both inline and external).
    let mut blobs_checked = 0usize;
    let mut known_blob_hashes: HashSet<BlobHash> = HashSet::new();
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

        let data_result = match tier.as_str() {
            "inline" => inline_data.ok_or_else(|| "missing inline_data".to_owned()),
            "external" => {
                let path = external_blob_path(paths, expected);
                fs::read(&path).map_err(|e| format!("failed reading {}: {e}", path.display()))
            }
            other => Err(format!("unknown storage_tier `{other}`")),
        };

        match data_result {
            Ok(bytes) => {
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
            Err(msg) => {
                issues.push(VerifyIssue {
                    category: "blob".to_owned(),
                    detail: format!("blob {expected}: {msg}"),
                });
            }
        }
    }

    // 5. Verify active attachment cells only reference blobs present in `_skra_blobs`.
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
            "SELECT {col_q} FROM {tbl_q} WHERE _deleted_at IS NULL AND {col_q} IS NOT NULL"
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

    Ok(VerificationReport {
        ok: issues.is_empty(),
        tables_checked: tables.len(),
        views_checked: sqlite_views.len(),
        blobs_checked,
        issues,
    })
}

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

    // Foreign-key parity via PRAGMA foreign_key_list.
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
        if let (Some(col), Some(target_tbl)) = (
            table_cols.iter().find(|c| c.id == rel.source_column_id),
            table_by_id.get(&rel.target_table_id),
        ) && !fks.contains(&(col.physical_name.clone(), target_tbl.physical_name.clone()))
        {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "physical table {} missing FK constraint on `{}` -> `{}`",
                    tbl.physical_name, col.physical_name, target_tbl.physical_name
                ),
            });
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

/// Computes high-level inspection statistics for a database.
pub(crate) fn collect_stats(conn: &Connection) -> Result<DatabaseStats, StorageError> {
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
    let open_cell_issues: i64 =
        conn.query_row("SELECT COUNT(*) FROM _skra_cell_issues", [], |r| r.get(0))?;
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
        open_cell_issues: u64::try_from(open_cell_issues).unwrap_or(0),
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
