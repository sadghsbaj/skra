//! Engine Format v5 integrity verification (`_skra_views`, `_skra_dashboards`,
//! `_skra_import_profiles`), split out of `schema_v5.rs` to keep module size focused.

use std::collections::HashSet;

use rusqlite::Connection;
use skra_model::{
    ColumnDef, DashboardConfig, DashboardId, DisplayName, FieldType, ImportProfileConfig,
    ImportProfileId, TableId, ViewConfig, ViewId, ViewKind, WidgetKind,
};

use super::{V5_REQUIRED_TABLES, ValidationCache, load_view};
use crate::catalog;
use crate::error::StorageError;
use crate::verify::{VerificationReport, VerifyIssue};

/// Verifies Engine Format v5 tables exist, deserialize cleanly, satisfy FK integrity,
/// and contain valid dashboard widget geometry, global filters, and import profile references.
#[allow(clippy::too_many_lines)]
pub(crate) fn verify_v5_tables(
    conn: &Connection,
    user_version: i32,
    sqlite_tables: &HashSet<String>,
    known_tables: &HashSet<TableId>,
    report: &mut VerificationReport,
) -> Result<(), StorageError> {
    if user_version < 5 {
        return Ok(());
    }

    for req in V5_REQUIRED_TABLES {
        if !sqlite_tables.contains(*req) {
            report.issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!("engine v5+ database missing required system table `{req}`"),
            });
        }
    }

    if sqlite_tables.contains("_skra_views") {
        let mut stmt =
            conn.prepare("SELECT id, table_id, name, view_kind, config_json FROM _skra_views")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id_b: Vec<u8> = r.get(0)?;
            let tbl_b: Vec<u8> = r.get(1)?;
            let name_s: String = r.get(2)?;
            let kind_s: String = r.get(3)?;
            let cfg_json: String = r.get(4)?;

            let vid = match ViewId::from_slice(&id_b) {
                Ok(v) => v,
                Err(e) => {
                    report.issues.push(VerifyIssue {
                        category: "catalog_parity".to_owned(),
                        detail: format!("_skra_views invalid id: {e}"),
                    });
                    continue;
                }
            };
            match TableId::from_slice(&tbl_b) {
                Ok(tid) if !known_tables.contains(&tid) => {
                    report.issues.push(VerifyIssue {
                        category: "foreign_key".to_owned(),
                        detail: format!("view {vid} references missing table {tid}"),
                    });
                }
                Err(e) => {
                    report.issues.push(VerifyIssue {
                        category: "catalog_parity".to_owned(),
                        detail: format!("view {vid} invalid table_id: {e}"),
                    });
                }
                Ok(_) => {}
            }
            if DisplayName::new(name_s).is_err() {
                report.issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!("view {vid} has invalid display name"),
                });
            }
            if ViewKind::from_tag(&kind_s).is_none() {
                report.issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!("view {vid} has unknown view_kind `{kind_s}`"),
                });
            }
            if let Err(e) = serde_json::from_str::<ViewConfig>(&cfg_json) {
                report.issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!("view {vid} has malformed config_json: {e}"),
                });
            }
        }
    }

    if sqlite_tables.contains("_skra_dashboards") {
        let mut dash_cache = ValidationCache::new(conn)?;
        let mut stmt = conn.prepare("SELECT id, name, config_json FROM _skra_dashboards")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id_b: Vec<u8> = r.get(0)?;
            let name_s: String = r.get(1)?;
            let cfg_json: String = r.get(2)?;

            let did = match DashboardId::from_slice(&id_b) {
                Ok(d) => d,
                Err(e) => {
                    report.issues.push(VerifyIssue {
                        category: "catalog_parity".to_owned(),
                        detail: format!("_skra_dashboards invalid id: {e}"),
                    });
                    continue;
                }
            };
            if DisplayName::new(name_s).is_err() {
                report.issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!("dashboard {did} has invalid display name"),
                });
            }
            match serde_json::from_str::<DashboardConfig>(&cfg_json) {
                Ok(cfg) => verify_dashboard_geometry_and_refs(
                    conn,
                    &mut dash_cache,
                    did,
                    &cfg,
                    known_tables,
                    &mut report.issues,
                )?,
                Err(e) => {
                    report.issues.push(VerifyIssue {
                        category: "catalog_parity".to_owned(),
                        detail: format!("dashboard {did} has malformed config_json: {e}"),
                    });
                }
            }
        }
    }

    if sqlite_tables.contains("_skra_import_profiles") {
        let mut col_cache = ValidationCache::new(conn)?;
        let mut stmt =
            conn.prepare("SELECT id, table_id, name, config_json FROM _skra_import_profiles")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id_b: Vec<u8> = r.get(0)?;
            let tbl_b: Vec<u8> = r.get(1)?;
            let name_s: String = r.get(2)?;
            let cfg_json: String = r.get(3)?;

            let pid = match ImportProfileId::from_slice(&id_b) {
                Ok(p) => p,
                Err(e) => {
                    report.issues.push(VerifyIssue {
                        category: "catalog_parity".to_owned(),
                        detail: format!("_skra_import_profiles invalid id: {e}"),
                    });
                    continue;
                }
            };
            let tid_opt = match TableId::from_slice(&tbl_b) {
                Ok(tid) if !known_tables.contains(&tid) => {
                    report.issues.push(VerifyIssue {
                        category: "foreign_key".to_owned(),
                        detail: format!("import profile {pid} references missing table {tid}"),
                    });
                    None
                }
                Err(e) => {
                    report.issues.push(VerifyIssue {
                        category: "catalog_parity".to_owned(),
                        detail: format!("import profile {pid} invalid table_id: {e}"),
                    });
                    None
                }
                Ok(tid) => Some(tid),
            };
            if DisplayName::new(name_s).is_err() {
                report.issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!("import profile {pid} has invalid display name"),
                });
            }
            match serde_json::from_str::<ImportProfileConfig>(&cfg_json) {
                Ok(cfg) => {
                    if let Some(tid) = tid_opt {
                        verify_import_profile_refs(
                            conn,
                            &mut col_cache,
                            pid,
                            tid,
                            &cfg,
                            known_tables,
                            &mut report.issues,
                        )?;
                    }
                }
                Err(e) => {
                    report.issues.push(VerifyIssue {
                        category: "catalog_parity".to_owned(),
                        detail: format!("import profile {pid} has malformed config_json: {e}"),
                    });
                }
            }
        }
    }

    report.ok = report.issues.is_empty();
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn verify_import_profile_refs(
    conn: &Connection,
    cache: &mut ValidationCache,
    pid: ImportProfileId,
    table_id: TableId,
    cfg: &ImportProfileConfig,
    known_tables: &HashSet<TableId>,
    issues: &mut Vec<VerifyIssue>,
) -> Result<(), StorageError> {
    let table_cols: Vec<ColumnDef> = cache.get_columns(conn, table_id)?.to_vec();
    for mapping in &cfg.mappings {
        match table_cols.iter().find(|c| c.id == mapping.target_column_id) {
            Some(col) => {
                // Tolerate `Rollup` columns resulting from concurrent `ChangeColumnType(-> Rollup)`
                // during CRDT sync convergence, while flagging non-physical Formula / M:N types.
                if matches!(
                    col.field_type,
                    FieldType::Formula | FieldType::RelationManyToMany
                ) {
                    issues.push(VerifyIssue {
                        category: "catalog_parity".to_owned(),
                        detail: format!(
                            "import profile {pid} maps unsupported column {} ({:?})",
                            col.id, col.field_type
                        ),
                    });
                }
                if let Some(lookup_cid) = mapping.fk_lookup_column_id {
                    if col.field_type != FieldType::Relation1ToN {
                        issues.push(VerifyIssue {
                            category: "catalog_parity".to_owned(),
                            detail: format!(
                                "import profile {pid} sets fk_lookup_column_id on non-1:N column {}",
                                col.id
                            ),
                        });
                    } else if let Some(target_tid) = col.type_config.target_table_id
                        && known_tables.contains(&target_tid)
                    {
                        let target_cols = cache.get_columns(conn, target_tid)?;
                        match target_cols.iter().find(|c| c.id == lookup_cid) {
                            Some(lookup_col) => {
                                if matches!(
                                    lookup_col.field_type,
                                    FieldType::Formula
                                        | FieldType::RelationManyToMany
                                        | FieldType::Relation1ToN
                                ) {
                                    issues.push(VerifyIssue {
                                        category: "catalog_parity".to_owned(),
                                        detail: format!(
                                            "import profile {pid} fk_lookup_column_id {lookup_cid} has unsupported type {:?}",
                                            lookup_col.field_type
                                        ),
                                    });
                                }
                            }
                            None => {
                                if !cache.is_purged(conn, "column", lookup_cid.as_bytes())? {
                                    issues.push(VerifyIssue {
                                        category: "foreign_key".to_owned(),
                                        detail: format!(
                                            "import profile {pid} fk_lookup_column_id {lookup_cid} missing on table {target_tid}"
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            None => {
                if !cache.is_purged(conn, "column", mapping.target_column_id.as_bytes())? {
                    issues.push(VerifyIssue {
                        category: "foreign_key".to_owned(),
                        detail: format!(
                            "import profile {pid} references missing column {} on table {table_id}",
                            mapping.target_column_id
                        ),
                    });
                }
            }
        }
    }
    for &key_col in &cfg.upsert_key_columns {
        match table_cols.iter().find(|c| c.id == key_col) {
            Some(col)
                if matches!(
                    col.field_type,
                    FieldType::Formula | FieldType::RelationManyToMany
                ) =>
            {
                issues.push(VerifyIssue {
                    category: "catalog_parity".to_owned(),
                    detail: format!(
                        "import profile {pid} upsert_key_columns includes unsupported column {key_col} ({:?})",
                        col.field_type
                    ),
                });
            }
            Some(_) => {}
            None => {
                if !cache.is_purged(conn, "column", key_col.as_bytes())? {
                    issues.push(VerifyIssue {
                        category: "foreign_key".to_owned(),
                        detail: format!(
                            "import profile {pid} upsert_key_columns references missing column {key_col} on table {table_id}"
                        ),
                    });
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn verify_dashboard_geometry_and_refs(
    conn: &Connection,
    cache: &mut ValidationCache,
    did: DashboardId,
    cfg: &DashboardConfig,
    known_tables: &HashSet<TableId>,
    issues: &mut Vec<VerifyIssue>,
) -> Result<(), StorageError> {
    let mut widget_ids = HashSet::with_capacity(cfg.widgets.len());
    for w in &cfg.widgets {
        if w.id.trim().is_empty() || !widget_ids.insert(w.id.as_str()) {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "dashboard {did} has empty or duplicate widget id `{}`",
                    w.id
                ),
            });
        }
        let r = w.rect;
        if r.x >= 12 || r.w == 0 || u16::from(r.x) + u16::from(r.w) > 12 || r.h == 0 {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "dashboard {did} widget `{}` has invalid grid rect ({}, {}, {}, {})",
                    w.id, r.x, r.y, r.w, r.h
                ),
            });
        }

        match &w.kind {
            WidgetKind::View {
                view_id,
                table_id,
                page_size,
            } => {
                if *page_size == 0 {
                    issues.push(VerifyIssue {
                        category: "catalog_parity".to_owned(),
                        detail: format!(
                            "dashboard {did} view widget `{}` has invalid page_size 0",
                            w.id
                        ),
                    });
                }
                if known_tables.contains(table_id) {
                    match load_view(conn, *view_id) {
                        Ok(view) => {
                            if view.table_id != *table_id {
                                issues.push(VerifyIssue {
                                    category: "catalog_parity".to_owned(),
                                    detail: format!(
                                        "dashboard {did} widget `{}` view {view_id} belongs to table {}, not {table_id}",
                                        w.id, view.table_id
                                    ),
                                });
                            }
                        }
                        Err(StorageError::ViewNotFound(_)) => {
                            if !cache.has_v5_tombstone(conn, "view", view_id.as_bytes())? {
                                issues.push(VerifyIssue {
                                    category: "foreign_key".to_owned(),
                                    detail: format!(
                                        "dashboard {did} widget `{}` references missing view {view_id}",
                                        w.id
                                    ),
                                });
                            }
                        }
                        Err(e) => return Err(e),
                    }
                } else if !cache.is_purged(conn, "table", table_id.as_bytes())? {
                    issues.push(VerifyIssue {
                        category: "foreign_key".to_owned(),
                        detail: format!(
                            "dashboard {did} widget `{}` references missing table {table_id}",
                            w.id
                        ),
                    });
                }
            }
            WidgetKind::KpiCard { table_id, .. } => {
                if !known_tables.contains(table_id)
                    && !cache.is_purged(conn, "table", table_id.as_bytes())?
                {
                    issues.push(VerifyIssue {
                        category: "foreign_key".to_owned(),
                        detail: format!(
                            "dashboard {did} widget `{}` references missing table {table_id}",
                            w.id
                        ),
                    });
                }
            }
            WidgetKind::Chart { config: chart_cfg } => {
                if !known_tables.contains(&chart_cfg.table_id)
                    && !cache.is_purged(conn, "table", chart_cfg.table_id.as_bytes())?
                {
                    issues.push(VerifyIssue {
                        category: "foreign_key".to_owned(),
                        detail: format!(
                            "dashboard {did} chart widget `{}` references missing table {}",
                            w.id, chart_cfg.table_id
                        ),
                    });
                }
            }
            WidgetKind::FilterControl {
                target_table_id,
                column_id,
                ..
            } => {
                if known_tables.contains(target_table_id) {
                    let cols = cache.get_columns(conn, *target_table_id)?;
                    if !cols.iter().any(|c| c.id == *column_id)
                        && !cache.is_purged(conn, "column", column_id.as_bytes())?
                    {
                        issues.push(VerifyIssue {
                            category: "foreign_key".to_owned(),
                            detail: format!(
                                "dashboard {did} filter widget `{}` references missing column {column_id} on table {target_table_id}",
                                w.id
                            ),
                        });
                    }
                } else if !cache.is_purged(conn, "table", target_table_id.as_bytes())? {
                    issues.push(VerifyIssue {
                        category: "foreign_key".to_owned(),
                        detail: format!(
                            "dashboard {did} filter widget `{}` references missing table {target_table_id}",
                            w.id
                        ),
                    });
                }
            }
            WidgetKind::ActionButtons { buttons } => {
                for btn in buttons {
                    match catalog::load_script(conn, btn.script_id) {
                        Ok(_) => {}
                        Err(StorageError::ScriptNotFound(_)) => {
                            if !cache.is_purged(conn, "script", btn.script_id.as_bytes())? {
                                issues.push(VerifyIssue {
                                    category: "foreign_key".to_owned(),
                                    detail: format!(
                                        "dashboard {did} action button `{}` references missing script {}",
                                        btn.id, btn.script_id
                                    ),
                                });
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            WidgetKind::MarkdownNote { .. } => {}
        }
    }
    for link in &cfg.links {
        if link.source_widget_id == link.target_widget_id
            || !widget_ids.contains(link.source_widget_id.as_str())
            || !widget_ids.contains(link.target_widget_id.as_str())
        {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "dashboard {did} has invalid widget link `{}` -> `{}`",
                    link.source_widget_id, link.target_widget_id
                ),
            });
        }
    }
    let mut filter_ids = HashSet::with_capacity(cfg.global_filters.len());
    for gf in &cfg.global_filters {
        if gf.id.trim().is_empty() || !filter_ids.insert(gf.id.as_str()) {
            issues.push(VerifyIssue {
                category: "catalog_parity".to_owned(),
                detail: format!(
                    "dashboard {did} has empty or duplicate global_filter id `{}`",
                    gf.id
                ),
            });
        }
        if known_tables.contains(&gf.target_table_id) {
            let cols = cache.get_columns(conn, gf.target_table_id)?;
            if !cols.iter().any(|c| c.id == gf.column_id)
                && !cache.is_purged(conn, "column", gf.column_id.as_bytes())?
            {
                issues.push(VerifyIssue {
                    category: "foreign_key".to_owned(),
                    detail: format!(
                        "dashboard {did} global_filter `{}` references missing column {} on table {}",
                        gf.id, gf.column_id, gf.target_table_id
                    ),
                });
            }
        } else if !cache.is_purged(conn, "table", gf.target_table_id.as_bytes())? {
            issues.push(VerifyIssue {
                category: "foreign_key".to_owned(),
                detail: format!(
                    "dashboard {did} global_filter `{}` references missing table {}",
                    gf.id, gf.target_table_id
                ),
            });
        }
    }
    Ok(())
}
