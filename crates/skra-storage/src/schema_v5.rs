//! Engine Format v5 catalog tables (`_skra_views`, `_skra_dashboards`, `_skra_import_profiles`),
//! atomic v4 -> v5 migration, validation, CRUD execution, catalog loaders, and verification helpers.

#[path = "schema_v5_verify.rs"]
mod v5_verify;

pub(crate) use v5_verify::verify_v5_tables;

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use skra_model::{
    ApiName, ColumnDef, ColumnId, DashboardConfig, DashboardDef, DashboardId, DisplayName,
    FieldType, ImportProfileConfig, ImportProfileDef, ImportProfileId, SchemaOp, TableDef, TableId,
    ViewConfig, ViewDef, ViewId, ViewKind, WidgetKind,
};

use crate::catalog;
use crate::error::StorageError;
use crate::sync_bridge::schema_v4::{has_sync_v4_tables, is_entity_purged, load_schema_hlc};

pub(super) const V5_REQUIRED_TABLES: &[&str] =
    &["_skra_views", "_skra_dashboards", "_skra_import_profiles"];

/// Creates all Engine Format v5 catalog tables (`STRICT`) and defensive indexes.
pub(crate) fn create_v5_tables(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        r"
        CREATE TABLE IF NOT EXISTS _skra_views (
            id          BLOB PRIMARY KEY NOT NULL CHECK(length(id) = 16),
            table_id    BLOB NOT NULL REFERENCES _skra_tables(table_id) ON DELETE CASCADE,
            name        TEXT NOT NULL,
            view_kind   TEXT NOT NULL CHECK(view_kind IN (
                'list', 'grid', 'form', 'kanban', 'calendar', 'timeline', 'gallery', 'summary'
            )),
            config_json TEXT NOT NULL,
            sort_order  INTEGER NOT NULL DEFAULT 0,
            created_at  INTEGER NOT NULL,
            updated_at  INTEGER NOT NULL
        ) STRICT;

        CREATE INDEX IF NOT EXISTS idx_skra_views_table_id
            ON _skra_views(table_id, sort_order, created_at);

        CREATE TABLE IF NOT EXISTS _skra_dashboards (
            id          BLOB PRIMARY KEY NOT NULL CHECK(length(id) = 16),
            name        TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            config_json TEXT NOT NULL,
            sort_order  INTEGER NOT NULL DEFAULT 0,
            created_at  INTEGER NOT NULL,
            updated_at  INTEGER NOT NULL
        ) STRICT;

        CREATE INDEX IF NOT EXISTS idx_skra_dashboards_sort
            ON _skra_dashboards(sort_order, created_at);

        CREATE TABLE IF NOT EXISTS _skra_import_profiles (
            id          BLOB PRIMARY KEY NOT NULL CHECK(length(id) = 16),
            table_id    BLOB NOT NULL REFERENCES _skra_tables(table_id) ON DELETE CASCADE,
            name        TEXT NOT NULL,
            config_json TEXT NOT NULL,
            created_at  INTEGER NOT NULL,
            updated_at  INTEGER NOT NULL
        ) STRICT;

        CREATE INDEX IF NOT EXISTS idx_skra_import_profiles_table_id
            ON _skra_import_profiles(table_id, created_at);
        ",
    )?;
    Ok(())
}

/// Idempotent transactional migration from Engine Format v4 to v5.
pub(crate) fn migrate_v4_to_v5(conn: &Connection) -> Result<(), StorageError> {
    create_v5_tables(conn)
}

/// Ensures v5 tables and indexes exist on opened v5+ databases.
pub(crate) fn ensure_v5_tables(conn: &Connection) -> Result<(), StorageError> {
    let user_version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if user_version >= 5 {
        create_v5_tables(conn)?;
    }
    Ok(())
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, StorageError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![name],
        |r| r.get(0),
    )?;
    Ok(exists)
}

/// Explicitly removes v5 table-scoped rows during `PurgeTable` (where `PRAGMA foreign_keys = OFF`).
pub(crate) fn delete_v5_rows_for_table(
    conn: &Connection,
    table_id: TableId,
) -> Result<(), StorageError> {
    if table_exists(conn, "_skra_views")? {
        conn.execute(
            "DELETE FROM _skra_views WHERE table_id = ?1",
            params![table_id.as_bytes().as_slice()],
        )?;
    }
    if table_exists(conn, "_skra_import_profiles")? {
        conn.execute(
            "DELETE FROM _skra_import_profiles WHERE table_id = ?1",
            params![table_id.as_bytes().as_slice()],
        )?;
    }
    Ok(())
}

/// Loads all persisted table views ordered by `(table_id, sort_order, created_at)`.
pub(crate) fn load_all_views(conn: &Connection) -> Result<Vec<ViewDef>, StorageError> {
    if !table_exists(conn, "_skra_views")? {
        return Ok(Vec::new());
    }
    let has_api = crate::schema_v6::column_exists(conn, "_skra_views", "api_name")?;
    let sql = if has_api {
        "SELECT id, table_id, name, view_kind, config_json, sort_order, created_at, updated_at, api_name
         FROM _skra_views
         ORDER BY sort_order ASC, created_at ASC, id ASC"
    } else {
        "SELECT id, table_id, name, view_kind, config_json, sort_order, created_at, updated_at, NULL
         FROM _skra_views
         ORDER BY sort_order ASC, created_at ASC, id ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_view_row(r)?);
    }
    Ok(out)
}

/// Loads persisted views filtered to a single `table_id`.
pub(crate) fn load_views_for_table(
    conn: &Connection,
    table_id: TableId,
) -> Result<Vec<ViewDef>, StorageError> {
    if !table_exists(conn, "_skra_views")? {
        return Ok(Vec::new());
    }
    let has_api = crate::schema_v6::column_exists(conn, "_skra_views", "api_name")?;
    let sql = if has_api {
        "SELECT id, table_id, name, view_kind, config_json, sort_order, created_at, updated_at, api_name
         FROM _skra_views
         WHERE table_id = ?1
         ORDER BY sort_order ASC, created_at ASC, id ASC"
    } else {
        "SELECT id, table_id, name, view_kind, config_json, sort_order, created_at, updated_at, NULL
         FROM _skra_views
         WHERE table_id = ?1
         ORDER BY sort_order ASC, created_at ASC, id ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![table_id.as_bytes().as_slice()])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_view_row(r)?);
    }
    Ok(out)
}

/// Loads a single persisted view by [`ViewId`].
pub(crate) fn load_view(conn: &Connection, view_id: ViewId) -> Result<ViewDef, StorageError> {
    if !table_exists(conn, "_skra_views")? {
        return Err(StorageError::ViewNotFound(view_id));
    }
    let has_api = crate::schema_v6::column_exists(conn, "_skra_views", "api_name")?;
    let sql = if has_api {
        "SELECT id, table_id, name, view_kind, config_json, sort_order, created_at, updated_at, api_name
         FROM _skra_views
         WHERE id = ?1"
    } else {
        "SELECT id, table_id, name, view_kind, config_json, sort_order, created_at, updated_at, NULL
         FROM _skra_views
         WHERE id = ?1"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![view_id.as_bytes().as_slice()])?;
    let Some(r) = rows.next()? else {
        return Err(StorageError::ViewNotFound(view_id));
    };
    decode_view_row(r)
}

fn decode_view_row(r: &rusqlite::Row<'_>) -> Result<ViewDef, StorageError> {
    let id_b: Vec<u8> = r.get(0)?;
    let tbl_b: Vec<u8> = r.get(1)?;
    let name_s: String = r.get(2)?;
    let kind_s: String = r.get(3)?;
    let cfg_json: String = r.get(4)?;
    let sort_order: i64 = r.get(5)?;
    let created_at: i64 = r.get(6)?;
    let updated_at: i64 = r.get(7)?;
    let api_s: Option<String> = r.get(8)?;

    let kind = ViewKind::from_tag(&kind_s)
        .ok_or_else(|| StorageError::CorruptedCatalog(format!("unknown view_kind `{kind_s}`")))?;
    let config: ViewConfig = serde_json::from_str(&cfg_json)?;
    let api_name = api_s.map(ApiName::new).transpose()?;

    Ok(ViewDef {
        id: ViewId::from_slice(&id_b)?,
        table_id: TableId::from_slice(&tbl_b)?,
        api_name,
        name: DisplayName::new(name_s)?,
        kind,
        config,
        sort_order,
        created_at,
        updated_at,
    })
}

/// Loads all persisted dashboards ordered by `(sort_order, created_at)`.
pub(crate) fn load_all_dashboards(conn: &Connection) -> Result<Vec<DashboardDef>, StorageError> {
    if !table_exists(conn, "_skra_dashboards")? {
        return Ok(Vec::new());
    }
    let has_api = crate::schema_v6::column_exists(conn, "_skra_dashboards", "api_name")?;
    let sql = if has_api {
        "SELECT id, name, description, config_json, sort_order, created_at, updated_at, api_name
         FROM _skra_dashboards
         ORDER BY sort_order ASC, created_at ASC, id ASC"
    } else {
        "SELECT id, name, description, config_json, sort_order, created_at, updated_at, NULL
         FROM _skra_dashboards
         ORDER BY sort_order ASC, created_at ASC, id ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_dashboard_row(r)?);
    }
    Ok(out)
}

/// Loads a single persisted dashboard by [`DashboardId`].
pub(crate) fn load_dashboard(
    conn: &Connection,
    dashboard_id: DashboardId,
) -> Result<DashboardDef, StorageError> {
    if !table_exists(conn, "_skra_dashboards")? {
        return Err(StorageError::DashboardNotFound(dashboard_id));
    }
    let has_api = crate::schema_v6::column_exists(conn, "_skra_dashboards", "api_name")?;
    let sql = if has_api {
        "SELECT id, name, description, config_json, sort_order, created_at, updated_at, api_name
         FROM _skra_dashboards
         WHERE id = ?1"
    } else {
        "SELECT id, name, description, config_json, sort_order, created_at, updated_at, NULL
         FROM _skra_dashboards
         WHERE id = ?1"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![dashboard_id.as_bytes().as_slice()])?;
    let Some(r) = rows.next()? else {
        return Err(StorageError::DashboardNotFound(dashboard_id));
    };
    decode_dashboard_row(r)
}

fn decode_dashboard_row(r: &rusqlite::Row<'_>) -> Result<DashboardDef, StorageError> {
    let id_b: Vec<u8> = r.get(0)?;
    let name_s: String = r.get(1)?;
    let description: String = r.get(2)?;
    let cfg_json: String = r.get(3)?;
    let sort_order: i64 = r.get(4)?;
    let created_at: i64 = r.get(5)?;
    let updated_at: i64 = r.get(6)?;
    let api_s: Option<String> = r.get(7)?;

    let config: DashboardConfig = serde_json::from_str(&cfg_json)?;
    let api_name = api_s.map(ApiName::new).transpose()?;

    Ok(DashboardDef {
        id: DashboardId::from_slice(&id_b)?,
        api_name,
        name: DisplayName::new(name_s)?,
        description,
        config,
        sort_order,
        created_at,
        updated_at,
    })
}

/// Loads all persisted import profiles ordered by `created_at`.
pub(crate) fn load_all_import_profiles(
    conn: &Connection,
) -> Result<Vec<ImportProfileDef>, StorageError> {
    if !table_exists(conn, "_skra_import_profiles")? {
        return Ok(Vec::new());
    }
    let has_api = crate::schema_v6::column_exists(conn, "_skra_import_profiles", "api_name")?;
    let sql = if has_api {
        "SELECT id, table_id, name, config_json, created_at, updated_at, api_name
         FROM _skra_import_profiles
         ORDER BY created_at ASC, id ASC"
    } else {
        "SELECT id, table_id, name, config_json, created_at, updated_at, NULL
         FROM _skra_import_profiles
         ORDER BY created_at ASC, id ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_import_profile_row(r)?);
    }
    Ok(out)
}

/// Loads persisted import profiles filtered to a single `table_id`.
pub(crate) fn load_import_profiles_for_table(
    conn: &Connection,
    table_id: TableId,
) -> Result<Vec<ImportProfileDef>, StorageError> {
    if !table_exists(conn, "_skra_import_profiles")? {
        return Ok(Vec::new());
    }
    let has_api = crate::schema_v6::column_exists(conn, "_skra_import_profiles", "api_name")?;
    let sql = if has_api {
        "SELECT id, table_id, name, config_json, created_at, updated_at, api_name
         FROM _skra_import_profiles
         WHERE table_id = ?1
         ORDER BY created_at ASC, id ASC"
    } else {
        "SELECT id, table_id, name, config_json, created_at, updated_at, NULL
         FROM _skra_import_profiles
         WHERE table_id = ?1
         ORDER BY created_at ASC, id ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![table_id.as_bytes().as_slice()])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_import_profile_row(r)?);
    }
    Ok(out)
}

/// Loads a single persisted import profile by [`ImportProfileId`].
pub(crate) fn load_import_profile(
    conn: &Connection,
    profile_id: ImportProfileId,
) -> Result<ImportProfileDef, StorageError> {
    if !table_exists(conn, "_skra_import_profiles")? {
        return Err(StorageError::ImportProfileNotFound(profile_id));
    }
    let has_api = crate::schema_v6::column_exists(conn, "_skra_import_profiles", "api_name")?;
    let sql = if has_api {
        "SELECT id, table_id, name, config_json, created_at, updated_at, api_name
         FROM _skra_import_profiles
         WHERE id = ?1"
    } else {
        "SELECT id, table_id, name, config_json, created_at, updated_at, NULL
         FROM _skra_import_profiles
         WHERE id = ?1"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![profile_id.as_bytes().as_slice()])?;
    let Some(r) = rows.next()? else {
        return Err(StorageError::ImportProfileNotFound(profile_id));
    };
    decode_import_profile_row(r)
}

fn decode_import_profile_row(r: &rusqlite::Row<'_>) -> Result<ImportProfileDef, StorageError> {
    let id_b: Vec<u8> = r.get(0)?;
    let tbl_b: Vec<u8> = r.get(1)?;
    let name_s: String = r.get(2)?;
    let cfg_json: String = r.get(3)?;
    let created_at: i64 = r.get(4)?;
    let updated_at: i64 = r.get(5)?;
    let api_s: Option<String> = r.get(6)?;

    let config: ImportProfileConfig = serde_json::from_str(&cfg_json)?;
    let api_name = api_s.map(ApiName::new).transpose()?;

    Ok(ImportProfileDef {
        id: ImportProfileId::from_slice(&id_b)?,
        table_id: TableId::from_slice(&tbl_b)?,
        api_name,
        name: DisplayName::new(name_s)?,
        config,
        created_at,
        updated_at,
    })
}

pub(super) struct ValidationCache {
    has_v4: bool,
    tables: HashMap<TableId, Option<TableDef>>,
    columns: HashMap<TableId, Vec<ColumnDef>>,
}

impl ValidationCache {
    pub(super) fn new(conn: &Connection) -> Result<Self, StorageError> {
        Ok(Self {
            has_v4: has_sync_v4_tables(conn)?,
            tables: HashMap::new(),
            columns: HashMap::new(),
        })
    }

    fn get_table(
        &mut self,
        conn: &Connection,
        table_id: TableId,
    ) -> Result<Option<&TableDef>, StorageError> {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.tables.entry(table_id) {
            let loaded = match catalog::load_table(conn, table_id) {
                Ok(t) => Some(t),
                Err(StorageError::TableNotFound(_)) => None,
                Err(e) => return Err(e),
            };
            entry.insert(loaded);
        }
        Ok(self.tables.get(&table_id).and_then(Option::as_ref))
    }

    pub(super) fn get_columns(
        &mut self,
        conn: &Connection,
        table_id: TableId,
    ) -> Result<&[ColumnDef], StorageError> {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.columns.entry(table_id) {
            let cols = catalog::load_table_columns(conn, table_id)?;
            entry.insert(cols);
        }
        Ok(self.columns.get(&table_id).map_or(&[], Vec::as_slice))
    }

    pub(super) fn is_purged(
        &self,
        conn: &Connection,
        entity_kind: &str,
        entity_id: &[u8; 16],
    ) -> Result<bool, StorageError> {
        if !self.has_v4 {
            return Ok(false);
        }
        is_entity_purged(conn, entity_kind, entity_id)
    }

    pub(super) fn has_v5_tombstone(
        &self,
        conn: &Connection,
        entity_kind: &str,
        entity_id: &[u8; 16],
    ) -> Result<bool, StorageError> {
        if !self.has_v4 {
            return Ok(false);
        }
        Ok(load_schema_hlc(conn, entity_kind, entity_id, "def")?.is_some())
    }
}

fn ensure_table_ref(
    conn: &Connection,
    cache: &mut ValidationCache,
    table_id: TableId,
    is_remote: bool,
    allow_purged: bool,
) -> Result<bool, StorageError> {
    if let Some(tbl) = cache.get_table(conn, table_id)? {
        if !is_remote && tbl.archived_at.is_some() {
            return Err(StorageError::InvalidState {
                code: "table_is_archived",
            });
        }
        return Ok(true);
    }
    if is_remote && allow_purged && cache.is_purged(conn, "table", table_id.as_bytes())? {
        return Ok(false);
    }
    Err(StorageError::TableNotFound(table_id))
}

fn ensure_column_ref(
    conn: &Connection,
    cache: &mut ValidationCache,
    table_id: TableId,
    column_id: ColumnId,
    is_remote: bool,
    allow_purged: bool,
) -> Result<Option<ColumnDef>, StorageError> {
    let table_present = ensure_table_ref(conn, cache, table_id, is_remote, allow_purged)?;
    if !table_present {
        return Ok(None);
    }
    let cols = cache.get_columns(conn, table_id)?;
    if let Some(col) = cols.iter().find(|c| c.id == column_id).cloned() {
        if !is_remote && col.archived_at.is_some() {
            return Err(StorageError::InvalidState {
                code: "column_is_archived",
            });
        }
        return Ok(Some(col));
    }
    if is_remote && allow_purged && cache.is_purged(conn, "column", column_id.as_bytes())? {
        return Ok(None);
    }
    Err(StorageError::ColumnNotFound {
        table_id,
        column_id,
    })
}

pub(super) const fn is_importable_column_type(field_type: FieldType) -> bool {
    !matches!(
        field_type,
        FieldType::Formula | FieldType::Rollup | FieldType::RelationManyToMany
    )
}

const fn is_importable_for_validation(field_type: FieldType, is_remote: bool) -> bool {
    is_importable_column_type(field_type) || (is_remote && matches!(field_type, FieldType::Rollup))
}

/// Validates widget geometry, ID uniqueness, link integrity, and referenced tables/views/scripts.
#[allow(clippy::too_many_lines)]
fn validate_dashboard_config(
    conn: &Connection,
    cache: &mut ValidationCache,
    config: &DashboardConfig,
    is_remote: bool,
) -> Result<(), StorageError> {
    // Roundtrip config JSON to catch non-finite floats or invalid nested values.
    let json = serde_json::to_string(config)?;
    let _: DashboardConfig = serde_json::from_str(&json)?;

    let mut widget_ids = HashSet::with_capacity(config.widgets.len());
    for widget in &config.widgets {
        if widget.id.trim().is_empty() {
            return Err(StorageError::InvalidState {
                code: "empty_widget_id",
            });
        }
        if !widget_ids.insert(widget.id.as_str()) {
            return Err(StorageError::InvalidState {
                code: "duplicate_widget_id",
            });
        }
        let r = widget.rect;
        if r.x >= 12 || r.w == 0 || u16::from(r.x) + u16::from(r.w) > 12 || r.h == 0 {
            return Err(StorageError::InvalidState {
                code: "invalid_widget_geometry",
            });
        }

        match &widget.kind {
            WidgetKind::View {
                view_id,
                table_id,
                page_size,
            } => {
                if *page_size == 0 {
                    return Err(StorageError::InvalidState {
                        code: "invalid_widget_page_size",
                    });
                }
                let table_present = ensure_table_ref(conn, cache, *table_id, is_remote, is_remote)?;
                if table_present {
                    match load_view(conn, *view_id) {
                        Ok(view) => {
                            if view.table_id != *table_id {
                                return Err(StorageError::InvalidState {
                                    code: "widget_view_table_mismatch",
                                });
                            }
                        }
                        Err(StorageError::ViewNotFound(vid)) => {
                            if !(is_remote
                                && cache.has_v5_tombstone(conn, "view", vid.as_bytes())?)
                            {
                                return Err(StorageError::ViewNotFound(vid));
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            WidgetKind::KpiCard { table_id, .. } => {
                let _ = ensure_table_ref(conn, cache, *table_id, is_remote, is_remote)?;
            }
            WidgetKind::Chart { config: chart_cfg } => {
                let _ = ensure_table_ref(conn, cache, chart_cfg.table_id, is_remote, is_remote)?;
            }
            WidgetKind::FilterControl {
                target_table_id,
                column_id,
                ..
            } => {
                let _ = ensure_column_ref(
                    conn,
                    cache,
                    *target_table_id,
                    *column_id,
                    is_remote,
                    is_remote,
                )?;
            }
            WidgetKind::ActionButtons { buttons } => {
                for btn in buttons {
                    match catalog::load_script(conn, btn.script_id) {
                        Ok(script) => {
                            if !is_remote && script.archived_at.is_some() {
                                return Err(StorageError::InvalidState {
                                    code: "script_is_archived",
                                });
                            }
                        }
                        Err(StorageError::ScriptNotFound(sid)) => {
                            if !(is_remote && cache.is_purged(conn, "script", sid.as_bytes())?) {
                                return Err(StorageError::ScriptNotFound(sid));
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            WidgetKind::MarkdownNote { .. } => {}
        }
    }

    for link in &config.links {
        if link.source_widget_id == link.target_widget_id
            || !widget_ids.contains(link.source_widget_id.as_str())
            || !widget_ids.contains(link.target_widget_id.as_str())
        {
            return Err(StorageError::InvalidState {
                code: "invalid_widget_link",
            });
        }
    }

    let mut filter_ids = HashSet::with_capacity(config.global_filters.len());
    for gf in &config.global_filters {
        if gf.id.trim().is_empty() || !filter_ids.insert(gf.id.as_str()) {
            return Err(StorageError::InvalidState {
                code: "invalid_global_filter_id",
            });
        }
        let _ = ensure_column_ref(
            conn,
            cache,
            gf.target_table_id,
            gf.column_id,
            is_remote,
            is_remote,
        )?;
    }

    Ok(())
}

/// Validates preconditions for Engine Format v5 `SchemaOp` variants.
///
/// When `is_remote == true` (CRDT remote / checkpoint apply), existing archived parent
/// entities are permitted and already-purged/tombstoned dashboard or profile column references
/// are accepted gracefully so concurrent `Archive*`/`DeleteView`/`Purge*` + `Upsert*` converge
/// identically across peers.
#[allow(clippy::too_many_lines)]
pub(crate) fn validate_v5_schema_op(
    conn: &Connection,
    op: &SchemaOp,
    is_remote: bool,
) -> Result<(), StorageError> {
    let mut cache = ValidationCache::new(conn)?;
    match op {
        SchemaOp::UpsertView { view } => {
            let _ = ensure_table_ref(conn, &mut cache, view.table_id, is_remote, false)?;
            let _ = DisplayName::new(view.name.as_str())?;
            let json = serde_json::to_string(&view.config)?;
            let _: ViewConfig = serde_json::from_str(&json)?;
            if let Some(ref api) = view.api_name
                && crate::schema_v6::column_exists(conn, "_skra_views", "api_name")?
            {
                let clash: bool = conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM _skra_views
                        WHERE table_id = ?1 AND lower(api_name) = lower(?2) AND id != ?3
                     )",
                    params![
                        view.table_id.as_bytes().as_slice(),
                        api.as_str(),
                        view.id.as_bytes().as_slice()
                    ],
                    |r| r.get(0),
                )?;
                if clash {
                    return Err(StorageError::DuplicateName {
                        name: api.as_str().to_owned(),
                    });
                }
            }
        }
        SchemaOp::DeleteView { view_id } => {
            let _ = load_view(conn, *view_id)?;
        }
        SchemaOp::UpsertDashboard { dashboard } => {
            let _ = DisplayName::new(dashboard.name.as_str())?;
            validate_dashboard_config(conn, &mut cache, &dashboard.config, is_remote)?;
            if let Some(ref api) = dashboard.api_name
                && crate::schema_v6::column_exists(conn, "_skra_dashboards", "api_name")?
            {
                let clash: bool = conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM _skra_dashboards
                        WHERE lower(api_name) = lower(?1) AND id != ?2
                     )",
                    params![api.as_str(), dashboard.id.as_bytes().as_slice()],
                    |r| r.get(0),
                )?;
                if clash {
                    return Err(StorageError::DuplicateName {
                        name: api.as_str().to_owned(),
                    });
                }
            }
        }
        SchemaOp::DeleteDashboard { dashboard_id } => {
            let _ = load_dashboard(conn, *dashboard_id)?;
        }
        SchemaOp::UpsertImportProfile { profile } => {
            let _ = ensure_table_ref(conn, &mut cache, profile.table_id, is_remote, false)?;
            let _ = DisplayName::new(profile.name.as_str())?;
            let json = serde_json::to_string(&profile.config)?;
            let _: ImportProfileConfig = serde_json::from_str(&json)?;
            if let Some(ref api) = profile.api_name
                && crate::schema_v6::column_exists(conn, "_skra_import_profiles", "api_name")?
            {
                let clash: bool = conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM _skra_import_profiles
                        WHERE table_id = ?1 AND lower(api_name) = lower(?2) AND id != ?3
                     )",
                    params![
                        profile.table_id.as_bytes().as_slice(),
                        api.as_str(),
                        profile.id.as_bytes().as_slice()
                    ],
                    |r| r.get(0),
                )?;
                if clash {
                    return Err(StorageError::DuplicateName {
                        name: api.as_str().to_owned(),
                    });
                }
            }
            for mapping in &profile.config.mappings {
                let col_opt = ensure_column_ref(
                    conn,
                    &mut cache,
                    profile.table_id,
                    mapping.target_column_id,
                    is_remote,
                    is_remote,
                )?;
                if let Some(col) = col_opt {
                    if !is_importable_for_validation(col.field_type, is_remote) {
                        return Err(StorageError::InvalidState {
                            code: "unsupported_import_column_type",
                        });
                    }
                    if let Some(lookup_cid) = mapping.fk_lookup_column_id {
                        if col.field_type != FieldType::Relation1ToN {
                            return Err(StorageError::InvalidState {
                                code: "fk_lookup_requires_relation_1_to_n",
                            });
                        }
                        let Some(target_tid) = col.type_config.target_table_id else {
                            return Err(StorageError::InvalidState {
                                code: "invalid_relation_target",
                            });
                        };
                        let lookup_col_opt = ensure_column_ref(
                            conn, &mut cache, target_tid, lookup_cid, is_remote, is_remote,
                        )?;
                        if let Some(lookup_col) = lookup_col_opt
                            && (!is_importable_for_validation(lookup_col.field_type, is_remote)
                                || lookup_col.field_type == FieldType::Relation1ToN)
                        {
                            return Err(StorageError::InvalidState {
                                code: "unsupported_import_column_type",
                            });
                        }
                    }
                }
            }
            for &key_col in &profile.config.upsert_key_columns {
                let col_opt = ensure_column_ref(
                    conn,
                    &mut cache,
                    profile.table_id,
                    key_col,
                    is_remote,
                    is_remote,
                )?;
                if let Some(col) = col_opt
                    && !is_importable_for_validation(col.field_type, is_remote)
                {
                    return Err(StorageError::InvalidState {
                        code: "unsupported_import_column_type",
                    });
                }
            }
        }
        SchemaOp::DeleteImportProfile { profile_id } => {
            let _ = load_import_profile(conn, *profile_id)?;
        }
        _ => {}
    }
    Ok(())
}

/// Applies one Engine Format v5 `SchemaOp` inside an active write transaction.
///
/// Returns the affected `TableId` (for view / import profile ops) if applicable.
#[allow(clippy::too_many_lines)]
pub(crate) fn apply_v5_schema_op(
    tx: &Connection,
    op: &SchemaOp,
    ts: i64,
) -> Result<Option<TableId>, StorageError> {
    match op {
        SchemaOp::UpsertView { view } => {
            let cfg_json = serde_json::to_string(&view.config)?;
            let created_at = if view.created_at > 0 {
                view.created_at
            } else {
                ts
            };
            let updated_at = if view.updated_at > 0 {
                view.updated_at
            } else {
                ts
            };
            let has_api = crate::schema_v6::column_exists(tx, "_skra_views", "api_name")?;
            if has_api {
                tx.execute(
                    "INSERT INTO _skra_views(
                        id, table_id, api_name, name, view_kind, config_json, sort_order, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(id) DO UPDATE SET
                        table_id    = excluded.table_id,
                        api_name    = excluded.api_name,
                        name        = excluded.name,
                        view_kind   = excluded.view_kind,
                        config_json = excluded.config_json,
                        sort_order  = excluded.sort_order,
                        updated_at  = excluded.updated_at",
                    params![
                        view.id.as_bytes().as_slice(),
                        view.table_id.as_bytes().as_slice(),
                        view.api_name.as_ref().map(ApiName::as_str),
                        view.name.as_str(),
                        view.kind.as_tag(),
                        cfg_json,
                        view.sort_order,
                        created_at,
                        updated_at,
                    ],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO _skra_views(
                        id, table_id, name, view_kind, config_json, sort_order, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(id) DO UPDATE SET
                        table_id    = excluded.table_id,
                        name        = excluded.name,
                        view_kind   = excluded.view_kind,
                        config_json = excluded.config_json,
                        sort_order  = excluded.sort_order,
                        updated_at  = excluded.updated_at",
                    params![
                        view.id.as_bytes().as_slice(),
                        view.table_id.as_bytes().as_slice(),
                        view.name.as_str(),
                        view.kind.as_tag(),
                        cfg_json,
                        view.sort_order,
                        created_at,
                        updated_at,
                    ],
                )?;
            }
            Ok(Some(view.table_id))
        }
        SchemaOp::DeleteView { view_id } => {
            let existing_tid: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT table_id FROM _skra_views WHERE id = ?1",
                    params![view_id.as_bytes().as_slice()],
                    |r| r.get(0),
                )
                .optional()?;
            tx.execute(
                "DELETE FROM _skra_views WHERE id = ?1",
                params![view_id.as_bytes().as_slice()],
            )?;
            match existing_tid {
                Some(b) => Ok(Some(TableId::from_slice(&b)?)),
                None => Ok(None),
            }
        }
        SchemaOp::UpsertDashboard { dashboard } => {
            let cfg_json = serde_json::to_string(&dashboard.config)?;
            let created_at = if dashboard.created_at > 0 {
                dashboard.created_at
            } else {
                ts
            };
            let updated_at = if dashboard.updated_at > 0 {
                dashboard.updated_at
            } else {
                ts
            };
            let has_api = crate::schema_v6::column_exists(tx, "_skra_dashboards", "api_name")?;
            if has_api {
                tx.execute(
                    "INSERT INTO _skra_dashboards(
                        id, api_name, name, description, config_json, sort_order, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(id) DO UPDATE SET
                        api_name    = excluded.api_name,
                        name        = excluded.name,
                        description = excluded.description,
                        config_json = excluded.config_json,
                        sort_order  = excluded.sort_order,
                        updated_at  = excluded.updated_at",
                    params![
                        dashboard.id.as_bytes().as_slice(),
                        dashboard.api_name.as_ref().map(ApiName::as_str),
                        dashboard.name.as_str(),
                        dashboard.description,
                        cfg_json,
                        dashboard.sort_order,
                        created_at,
                        updated_at,
                    ],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO _skra_dashboards(
                        id, name, description, config_json, sort_order, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(id) DO UPDATE SET
                        name        = excluded.name,
                        description = excluded.description,
                        config_json = excluded.config_json,
                        sort_order  = excluded.sort_order,
                        updated_at  = excluded.updated_at",
                    params![
                        dashboard.id.as_bytes().as_slice(),
                        dashboard.name.as_str(),
                        dashboard.description,
                        cfg_json,
                        dashboard.sort_order,
                        created_at,
                        updated_at,
                    ],
                )?;
            }
            Ok(None)
        }
        SchemaOp::DeleteDashboard { dashboard_id } => {
            tx.execute(
                "DELETE FROM _skra_dashboards WHERE id = ?1",
                params![dashboard_id.as_bytes().as_slice()],
            )?;
            Ok(None)
        }
        SchemaOp::UpsertImportProfile { profile } => {
            let cfg_json = serde_json::to_string(&profile.config)?;
            let created_at = if profile.created_at > 0 {
                profile.created_at
            } else {
                ts
            };
            let updated_at = if profile.updated_at > 0 {
                profile.updated_at
            } else {
                ts
            };
            let has_api = crate::schema_v6::column_exists(tx, "_skra_import_profiles", "api_name")?;
            if has_api {
                tx.execute(
                    "INSERT INTO _skra_import_profiles(
                        id, table_id, api_name, name, config_json, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(id) DO UPDATE SET
                        table_id    = excluded.table_id,
                        api_name    = excluded.api_name,
                        name        = excluded.name,
                        config_json = excluded.config_json,
                        updated_at  = excluded.updated_at",
                    params![
                        profile.id.as_bytes().as_slice(),
                        profile.table_id.as_bytes().as_slice(),
                        profile.api_name.as_ref().map(ApiName::as_str),
                        profile.name.as_str(),
                        cfg_json,
                        created_at,
                        updated_at,
                    ],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO _skra_import_profiles(
                        id, table_id, name, config_json, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(id) DO UPDATE SET
                        table_id    = excluded.table_id,
                        name        = excluded.name,
                        config_json = excluded.config_json,
                        updated_at  = excluded.updated_at",
                    params![
                        profile.id.as_bytes().as_slice(),
                        profile.table_id.as_bytes().as_slice(),
                        profile.name.as_str(),
                        cfg_json,
                        created_at,
                        updated_at,
                    ],
                )?;
            }
            Ok(Some(profile.table_id))
        }
        SchemaOp::DeleteImportProfile { profile_id } => {
            let existing_tid: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT table_id FROM _skra_import_profiles WHERE id = ?1",
                    params![profile_id.as_bytes().as_slice()],
                    |r| r.get(0),
                )
                .optional()?;
            tx.execute(
                "DELETE FROM _skra_import_profiles WHERE id = ?1",
                params![profile_id.as_bytes().as_slice()],
            )?;
            match existing_tid {
                Some(b) => Ok(Some(TableId::from_slice(&b)?)),
                None => Ok(None),
            }
        }
        _ => Err(StorageError::CorruptedCatalog(
            "non-v5 schema op routed to apply_v5_schema_op".to_owned(),
        )),
    }
}
