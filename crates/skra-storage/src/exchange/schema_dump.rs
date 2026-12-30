//! Deterministic, canonical schema & application JSON dump (free of volatile timestamps
//! and nondeterministic ordering) for Git diffs and AI/CLI workflows.

use std::path::Path;

use skra_model::{CatalogSnapshot, SchemaDump};

use crate::Database;
use crate::bundle::{BundlePaths, CATALOG_SCHEMA_VERSION, validate_header_readonly};
use crate::catalog;
use crate::error::StorageError;
use crate::exchange::write_atomic_file_checked;

/// Produces a strictly deterministic [`SchemaDump`] from an opened [`Database`].
///
/// Every collection is canonically sorted by `(api_name, id)` or `(name, id)` and all
/// ephemeral wall-clock timestamps (`created_at`, `updated_at`, `archived_at`) are
/// normalized to zero so identical schemas produce byte-identical JSON dumps.
///
/// # Errors
/// Returns [`StorageError`] if catalog loading fails.
pub fn export_schema_dump(db: &Database) -> Result<SchemaDump, StorageError> {
    let snapshot = db.catalog()?;
    Ok(canonicalize_catalog_snapshot(
        snapshot,
        CATALOG_SCHEMA_VERSION.0,
    ))
}

/// Produces a strictly deterministic [`SchemaDump`] from `bundle_dir` strictly read-only
/// without mutating any files inside the bundle.
///
/// # Errors
/// Returns [`StorageError`] if the bundle is missing, invalid, or catalog loading fails.
pub fn export_schema_dump_readonly(bundle_dir: &Path) -> Result<SchemaDump, StorageError> {
    let paths = BundlePaths::new(bundle_dir);
    let (ro_conn, user_version) = validate_header_readonly(&paths.sqlite)?;
    let snapshot = catalog::load_catalog(&ro_conn)?;
    Ok(canonicalize_catalog_snapshot(snapshot, user_version))
}

/// Serializes the deterministic [`SchemaDump`] as canonical pretty JSON, writes it atomically
/// to `dest_path`, and returns the exact JSON text.
///
/// # Errors
/// Returns [`StorageError`] if catalog loading, JSON serialization, or atomic writing fails.
pub fn export_schema_dump_json(db: &Database, dest_path: &Path) -> Result<String, StorageError> {
    let dump = export_schema_dump(db)?;
    let mut json = serde_json::to_string_pretty(&dump)?;
    json.push('\n');
    write_atomic_file_checked(dest_path, Some(db.root_dir()), json.as_bytes())?;
    Ok(json)
}

fn canonicalize_catalog_snapshot(snapshot: CatalogSnapshot, format_version: u32) -> SchemaDump {
    let mut tables = snapshot.tables;
    for t in &mut tables {
        t.created_at = 0;
        t.updated_at = 0;
        t.archived_at = t.archived_at.map(|_| 0);
    }
    tables.sort_by(|a, b| {
        a.api_name
            .as_str()
            .cmp(b.api_name.as_str())
            .then(a.id.cmp(&b.id))
    });

    let mut columns = snapshot.columns;
    for c in &mut columns {
        c.created_at = 0;
        c.updated_at = 0;
        c.archived_at = c.archived_at.map(|_| 0);
    }
    columns.sort_by(|a, b| {
        a.table_id
            .cmp(&b.table_id)
            .then(a.sort_order.cmp(&b.sort_order))
            .then(a.api_name.as_str().cmp(b.api_name.as_str()))
            .then(a.id.cmp(&b.id))
    });

    let mut relations = snapshot.relations;
    for r in &mut relations {
        r.created_at = 0;
        r.archived_at = r.archived_at.map(|_| 0);
    }
    relations.sort_by(|a, b| {
        a.source_table_id
            .cmp(&b.source_table_id)
            .then(a.id.cmp(&b.id))
    });

    let mut scripts = snapshot.scripts;
    for s in &mut scripts {
        s.created_at = 0;
        s.updated_at = 0;
        s.archived_at = s.archived_at.map(|_| 0);
    }
    scripts.sort_by(|a, b| {
        a.table_id
            .cmp(&b.table_id)
            .then(a.api_name.as_str().cmp(b.api_name.as_str()))
            .then(a.id.cmp(&b.id))
    });

    let mut views = snapshot.views;
    for v in &mut views {
        v.created_at = 0;
        v.updated_at = 0;
    }
    views.sort_by(|a, b| {
        a.table_id
            .cmp(&b.table_id)
            .then(a.sort_order.cmp(&b.sort_order))
            .then(a.name.as_str().cmp(b.name.as_str()))
            .then(a.id.cmp(&b.id))
    });

    let mut dashboards = snapshot.dashboards;
    for d in &mut dashboards {
        d.created_at = 0;
        d.updated_at = 0;
    }
    dashboards.sort_by(|a, b| {
        a.sort_order
            .cmp(&b.sort_order)
            .then(a.name.as_str().cmp(b.name.as_str()))
            .then(a.id.cmp(&b.id))
    });

    let mut import_profiles = snapshot.import_profiles;
    for p in &mut import_profiles {
        p.created_at = 0;
        p.updated_at = 0;
    }
    import_profiles.sort_by(|a, b| {
        a.table_id
            .cmp(&b.table_id)
            .then(a.name.as_str().cmp(b.name.as_str()))
            .then(a.id.cmp(&b.id))
    });

    SchemaDump {
        format_version,
        tables,
        columns,
        relations,
        scripts,
        views,
        dashboards,
        import_profiles,
    }
}
