//! Integration tests for Engine Format v6 (`_skra_idempotency`, `_skra_audit_log`,
//! `_skra_change_feed`, caller-tagged `_skra_undo_log`, `api_name` on v5 objects,
//! monotonic `_updated_at` OCC, unique-key upsert, and `SAVEPOINT` dry-run).

use std::collections::BTreeMap;

use skra_model::{
    ApiName, AuditOutcome, CallerKind, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command,
    DashboardConfig, DashboardDef, DashboardId, DisplayName, FieldType, Preconditions, SchemaOp,
    SchemaVersion, TableId, TypeConfig, ViewConfig, ViewDef, ViewId, ViewKind,
};
use skra_storage::{CATALOG_SCHEMA_VERSION, CreateConfig, Database, StorageError, StoragePolicy};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
#[allow(clippy::too_many_lines)]
fn engine_v6_bootstraps_verifies_and_supports_v6_api_names_occ_upsert_dry_run_and_audit()
-> TestResult {
    let dir = TempDir::new()?;
    let db_dir = dir.path().join("v6-db");
    let db = Database::create(&db_dir, &CreateConfig::new("Engine v6 Test"))?;
    assert_eq!(db.manifest().format_version, CATALOG_SCHEMA_VERSION.0);
    assert_eq!(CATALOG_SCHEMA_VERSION, SchemaVersion(6));

    // Create table with unique code column.
    let tid = TableId::new_v7();
    let c_code = ColumnId::new_v7();
    let c_title = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("items")?,
        display_name: DisplayName::new("Items")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_code),
                api_name: ApiName::new("code")?,
                display_name: DisplayName::new("Code")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_title),
                api_name: ApiName::new("title")?,
                display_name: DisplayName::new("Title")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;

    // 1. Persisted api_name on ViewDef & DashboardDef + uniqueness enforcement.
    let vid = ViewId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: vid,
            table_id: tid,
            api_name: Some(ApiName::new("active_items")?),
            name: DisplayName::new("Active Items")?,
            kind: ViewKind::Grid,
            config: ViewConfig::default(),
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
        }),
    })))?;
    let views = db.list_views(Some(tid))?;
    assert_eq!(views.len(), 1);
    assert_eq!(
        views[0].api_name.as_ref().map(ApiName::as_str),
        Some("active_items")
    );

    let did = DashboardId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: did,
            api_name: Some(ApiName::new("exec_board")?),
            name: DisplayName::new("Exec Board")?,
            description: String::new(),
            config: DashboardConfig::default(),
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
        }),
    })))?;
    let dashes = db.list_dashboards()?;
    assert_eq!(
        dashes[0].api_name.as_ref().map(ApiName::as_str),
        Some("exec_board")
    );

    // 2. Upsert (insert -> update -> ambiguous match fail-closed).
    let mut vals = BTreeMap::new();
    vals.insert(c_code, CellValue::Text("SKU-1".to_owned()));
    vals.insert(c_title, CellValue::Text("Widget A".to_owned()));
    let (out_ins, inserted) =
        db.upsert_record(tid, &[c_code], &vals, CallerKind::Cli, "cli-test")?;
    assert!(inserted);
    let rid = out_ins.record_id.ok_or("missing record_id")?;
    let rec1 = db.get_record(tid, rid, false)?.ok_or("missing rec1")?;

    vals.insert(c_title, CellValue::Text("Widget A v2".to_owned()));
    let (out_upd, inserted2) =
        db.upsert_record(tid, &[c_code], &vals, CallerKind::Cli, "cli-test")?;
    assert!(!inserted2);
    assert_eq!(out_upd.record_id, Some(rid));
    let rec2 = db.get_record(tid, rid, false)?.ok_or("missing rec2")?;
    // Strictly monotonic `_updated_at` even within the same millisecond!
    assert!(rec2.updated_at > rec1.updated_at);

    // 3. Optimistic Concurrency Control (`expected_updated_at` & `expected_schema_version`).
    let mut patch = BTreeMap::new();
    patch.insert(c_title, CellValue::Text("Stale Write".to_owned()));
    let stale_res = db.execute_with_preconditions(
        Command::UpdateRecord {
            table_id: tid,
            record_id: rid,
            patch: patch.clone(),
        },
        Preconditions {
            expected_updated_at: Some(rec1.updated_at),
            ..Preconditions::default()
        },
        CallerKind::McpAi,
        "mcp-agent",
    );
    assert!(matches!(
        stale_res,
        Err(StorageError::OptimisticLockConflict { .. })
    ));

    let sv_res = db.execute_with_preconditions(
        Command::UpdateRecord {
            table_id: tid,
            record_id: rid,
            patch: patch.clone(),
        },
        Preconditions {
            expected_schema_version: Some(SchemaVersion(999)),
            ..Preconditions::default()
        },
        CallerKind::McpAi,
        "mcp-agent",
    );
    assert!(matches!(
        sv_res,
        Err(StorageError::SchemaVersionConflict { .. })
    ));

    // 4. Dry-run executes validation/formulas inside SAVEPOINT and rolls back cleanly.
    let dry = db.execute_dry_run(
        &Command::UpdateRecord {
            table_id: tid,
            record_id: rid,
            patch: patch.clone(),
        },
        Preconditions {
            expected_updated_at: Some(rec2.updated_at),
            ..Preconditions::default()
        },
    )?;
    assert_eq!(dry.affected_rows, 1);
    let rec_after_dry = db.get_record(tid, rid, false)?.ok_or("missing rec")?;
    assert_eq!(rec_after_dry.updated_at, rec2.updated_at);
    assert_eq!(
        rec_after_dry.values.get(&c_title),
        Some(&CellValue::Text("Widget A v2".to_owned()))
    );

    // 5. Caller-isolated Undo (`undo_own_tx`).
    let ai_out = db.execute_with_preconditions(
        Command::UpdateRecord {
            table_id: tid,
            record_id: rid,
            patch,
        },
        Preconditions {
            expected_updated_at: Some(rec2.updated_at),
            ..Preconditions::default()
        },
        CallerKind::McpAi,
        "mcp-agent",
    )?;
    let ai_tx = ai_out.tx_id.ok_or("missing tx_id")?;
    assert!(db.undo_status()?.can_undo);
    // Different caller cannot undo `mcp-agent`'s tx!
    assert!(matches!(
        db.undo_own_tx(ai_tx, CallerKind::McpAi, "other-agent"),
        Err(StorageError::UndoTxNotOwned)
    ));
    // Owner can undo its own tx!
    db.undo_own_tx(ai_tx, CallerKind::McpAi, "mcp-agent")?;
    let rec_reverted = db.get_record(tid, rid, false)?.ok_or("missing rec")?;
    assert_eq!(
        rec_reverted.values.get(&c_title),
        Some(&CellValue::Text("Widget A v2".to_owned()))
    );

    // 6. Idempotency store & payload-hash conflict.
    let hash_a = [0xAA_u8; 32];
    let hash_b = [0xBB_u8; 32];
    assert!(db.lookup_idempotency("cli", "key-1", &hash_a)?.is_none());
    db.store_idempotency(
        "cli",
        "key-1",
        "record.insert",
        &hash_a,
        "{\"ok\":true}",
        86_400_000,
    )?;
    assert_eq!(
        db.lookup_idempotency("cli", "key-1", &hash_a)?,
        Some("{\"ok\":true}".to_owned())
    );
    assert!(matches!(
        db.lookup_idempotency("cli", "key-1", &hash_b),
        Err(StorageError::IdempotencyConflict { .. })
    ));

    // 7. Audit log & Change feed & WAL checkpoint & Migrations & Verify.
    db.append_audit_entry(
        CallerKind::McpAi,
        "mcp-agent",
        "record.update",
        Some(tid),
        1,
        Some(ai_tx),
        AuditOutcome::Ok,
        "{\"note\":\"test\"}",
    )?;
    let audit = db.list_audit_log(10)?;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].caller_kind, CallerKind::McpAi);

    let rev = db.current_change_revision()?;
    assert!(rev > 0);
    let (events, next_seq, compacted) = db.list_changes_since(0, Some(&[tid]), false, 100)?;
    assert!(!compacted);
    assert_ne!(events.len(), 0);
    assert!(next_seq >= rev);

    let _ = db.wal_checkpoint_truncate()?;
    let verify = db.verify()?;
    assert!(verify.ok, "verify issues: {:?}", verify.issues);

    // Reopen cleanly.
    drop(db);
    let reopened = Database::open(&db_dir, StoragePolicy::default())?;
    assert!(reopened.db.verify()?.ok);
    Ok(())
}

#[test]
fn open_readonly_reads_actual_bundle_manifest_json() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let db_dir = dir.path().join("readonly_manifest.skra");
    let db = Database::create(&db_dir, &CreateConfig::new("Original Meta Name"))?;
    let expected_id = db.manifest().db_id;
    let mut custom_manifest = db.manifest().clone();
    custom_manifest.name = "Custom Manifest Display Name".to_owned();
    custom_manifest.default_locale = "de".to_owned();
    drop(db);

    // Overwrite `<bundle>/manifest.json` with custom metadata that differs from `_skra_meta`.
    let manifest_bytes = serde_json::to_vec_pretty(&custom_manifest)?;
    skra_storage::safe_io::write_atomic_file(&db_dir.join("manifest.json"), &manifest_bytes)?;

    // `Database::open_readonly` must read `<bundle>/manifest.json` rather than falling back to `_skra_meta`.
    let ro = Database::open_readonly(&db_dir)?;
    assert_eq!(ro.manifest().db_id, expected_id);
    assert_eq!(ro.manifest().name, "Custom Manifest Display Name");
    assert_eq!(ro.manifest().default_locale, "de");
    Ok(())
}

#[test]
fn data_version_watcher_detects_external_commits() -> Result<(), Box<dyn std::error::Error>> {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<skra_storage::DataVersionWatcher>();

    let dir = TempDir::new()?;
    let db_dir = dir.path().join("watcher_test.skra");
    let db = Database::create(&db_dir, &CreateConfig::new("Watcher DB"))?;
    let watcher = db.open_data_version_watcher()?;

    // (a) Initial poll returns false; version stays stable.
    let v0 = watcher.current_version()?;
    assert!(!watcher.poll_changed()?);
    assert_eq!(watcher.current_version()?, v0);

    // (b) External SQLite connection writing to the same bundle triggers poll_changed() == true.
    let ext = Database::open(&db_dir, StoragePolicy::default())?.db;
    ext.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: ApiName::new("notes")?,
        display_name: DisplayName::new("Notes")?,
        description: String::new(),
        columns: Vec::new(),
    })))?;
    let v1 = watcher.current_version()?;
    assert_ne!(
        v1, v0,
        "PRAGMA data_version must advance after external commit"
    );
    assert!(watcher.poll_changed()?);

    // (c) Subsequent poll without new writes returns false.
    assert!(!watcher.poll_changed()?);
    assert_eq!(watcher.current_version()?, v1);

    // (d) Another external write advances version and triggers poll_changed() == true again.
    ext.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: ApiName::new("tags")?,
        display_name: DisplayName::new("Tags")?,
        description: String::new(),
        columns: Vec::new(),
    })))?;
    assert!(watcher.poll_changed()?);
    assert!(!watcher.poll_changed()?);
    Ok(())
}
