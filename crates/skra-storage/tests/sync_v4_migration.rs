//! Integration tests for engine format v3 -> v4 automatic sync-metadata migration
//! and strictly read-only sync inspection on pre-v4 bundles.

use std::collections::BTreeMap;

use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, DisplayName, FieldType,
    SchemaOp, TableId, TypeConfig,
};
use skra_storage::{CreateConfig, Database, StoragePolicy};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn engine_v3_to_v4_migration_backfills_watermarks_and_supports_readonly_inspection() -> TestResult {
    let tmp = TempDir::new()?;
    let mig_dir = tmp.path().join("mig_v3_v4");

    // Create a database with real schema + records so backfill is exercised.
    let db = Database::create(&mig_dir, &CreateConfig::new("MigV3"))?;
    let table_id = TableId::new_v7();
    let col_id = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(table_id),
        api_name: ApiName::new("notes")?,
        display_name: DisplayName::new("Notes")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(col_id),
            api_name: ApiName::new("title")?,
            display_name: DisplayName::new("Title")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;
    let mut vals = BTreeMap::new();
    vals.insert(col_id, CellValue::Text("Migrated row".to_string()));
    db.execute(Command::InsertRecord {
        table_id,
        record_id: None,
        values: vals,
    })?;
    drop(db);

    // Downgrade schema tables & PRAGMA user_version back to v3 to simulate an existing M2 bundle.
    {
        let raw = rusqlite::Connection::open(mig_dir.join("data.sqlite"))?;
        raw.execute_batch(
            "DROP TABLE _skra_views;
             DROP TABLE _skra_dashboards;
             DROP TABLE _skra_import_profiles;
             DROP TABLE _skra_cell_hlc;
             DROP TABLE _skra_record_hlc;
             DROP TABLE _skra_link_hlc;
             DROP TABLE _skra_schema_hlc;
             DROP TABLE _skra_sync_applied;
             DROP TABLE _skra_sync_peers;
             DROP TABLE _skra_sync_blobs;
             DROP TABLE _skra_sync_pending;
             PRAGMA user_version = 3;",
        )?;
    }

    // Strictly read-only inspection must succeed on v3 bundles without creating WAL/SHM files.
    let ro_status = Database::sync_status_readonly(&mig_dir)?;
    assert_eq!(ro_status.open_conflicts, 0);
    assert_eq!(ro_status.pending_local_ops, 3);
    let ro_conflicts = Database::list_conflicts_readonly(&mig_dir, false)?;
    assert_eq!(ro_conflicts.len(), 0);

    // Opening read-write migrates v3 -> v5 automatically and backfills HLC watermarks.
    let opened = Database::open(&mig_dir, StoragePolicy::default())?;
    assert_eq!(
        opened.db.manifest().format_version,
        skra_storage::CATALOG_SCHEMA_VERSION.0
    );
    assert!(opened.db.verify()?.ok);
    let status = opened.db.sync_status()?;
    assert_eq!(status.open_conflicts, 0);
    assert_eq!(status.pending_local_ops, 3);
    Ok(())
}
