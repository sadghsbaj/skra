//! Integration tests for Engine Format v5 sync convergence, concurrent LWW upsert-vs-delete
//! tombstones, and checkpoint export/rebootstrap preservation of Views, Dashboards, and `ImportProfiles`.

use skra_model::{
    ApiName, ColumnConstraints, ColumnId, ColumnSpec, Command, DashboardConfig, DashboardDef,
    DashboardId, DashboardWidget, DatabaseId, DateFormatHint, DisplayName, FieldType,
    FkLookupPolicy, ImportColumnMapping, ImportErrorPolicy, ImportFormat, ImportProfileConfig,
    ImportProfileDef, ImportProfileId, ImportUpsertMode, NodeId, SchemaOp, TableId, TypeConfig,
    ViewConfig, ViewDef, ViewId, ViewKind, WidgetGridRect, WidgetKind,
};
use skra_storage::{CreateConfig, Database, StoragePolicy};
use skra_sync::{LocalFolderBackend, SyncApproval, SyncEngine, SyncKey, SyncPolicy};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn make_peer(
    root: &std::path::Path,
    db_id: DatabaseId,
    node_name: &str,
) -> Result<Database, Box<dyn std::error::Error>> {
    let mut cfg = CreateConfig::new("V5SyncTest");
    cfg.db_id = Some(db_id);
    cfg.local_node_id = NodeId::new(node_name);
    cfg.policy = StoragePolicy::default();
    Ok(Database::create(root, &cfg)?)
}

fn test_key() -> SyncKey {
    SyncKey::from_bytes([0x42; 32])
}

#[test]
#[allow(clippy::too_many_lines)]
fn v5_two_peer_sync_concurrent_lww_upsert_vs_delete_and_checkpoint_rebootstrap() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let remote = LocalFolderBackend::open(tmp.path().join("remote"))?;
    let key = test_key();

    let peer_a = make_peer(&tmp.path().join("peer_a"), db_id, "peer-a")?;
    let peer_b = make_peer(&tmp.path().join("peer_b"), db_id, "peer-b")?;

    // Peer A creates table + view + dashboard + import profile and pushes.
    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("tasks")?,
        display_name: DisplayName::new("Tasks")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(cid),
            api_name: ApiName::new("title")?,
            display_name: DisplayName::new("Title")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;

    let vid_keep = ViewId::new_v7();
    let vid_race = ViewId::new_v7();
    let view_keep = ViewDef {
        id: vid_keep,
        table_id: tid,
        api_name: None,
        name: DisplayName::new("All Tasks")?,
        kind: ViewKind::Grid,
        config: ViewConfig {
            visible_columns: vec![cid],
            ..ViewConfig::default()
        },
        sort_order: 1,
        created_at: 10_000,
        updated_at: 10_000,
    };
    let view_race = ViewDef {
        id: vid_race,
        table_id: tid,
        api_name: None,
        name: DisplayName::new("Race View")?,
        kind: ViewKind::List,
        config: ViewConfig::default(),
        sort_order: 2,
        created_at: 10_000,
        updated_at: 10_000,
    };
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(view_keep.clone()),
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(view_race.clone()),
    })))?;

    let did = DashboardId::new_v7();
    let dash = DashboardDef {
        id: did,
        api_name: None,
        name: DisplayName::new("Tasks Home")?,
        description: "Synced dashboard".to_owned(),
        config: DashboardConfig {
            widgets: vec![DashboardWidget {
                id: "w-tasks".to_owned(),
                title: "Tasks".to_owned(),
                rect: WidgetGridRect {
                    x: 0,
                    y: 0,
                    w: 12,
                    h: 6,
                },
                kind: WidgetKind::View {
                    view_id: vid_keep,
                    table_id: tid,
                    page_size: 50,
                },
            }],
            links: Vec::new(),
            global_filters: Vec::new(),
        },
        sort_order: 1,
        created_at: 10_000,
        updated_at: 10_000,
    };
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(dash.clone()),
    })))?;

    let pid = ImportProfileId::new_v7();
    let profile = ImportProfileDef {
        id: pid,
        table_id: tid,
        api_name: None,
        name: DisplayName::new("Tasks CSV")?,
        config: ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: vec![ImportColumnMapping {
                source_header: "Title".to_owned(),
                target_column_id: cid,
                date_format: None,
                fk_lookup_column_id: None,
            }],
        },
        created_at: 10_000,
        updated_at: 10_000,
    };
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
        profile: Box::new(profile.clone()),
    })))?;

    let eng_a = SyncEngine::new(&peer_a, key.clone(), &remote, SyncPolicy::default());
    let eng_b = SyncEngine::new(&peer_b, key.clone(), &remote, SyncPolicy::default());

    eng_a.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    assert_eq!(peer_b.list_views(Some(tid))?.len(), 2);
    assert_eq!(peer_b.list_dashboards()?.len(), 1);
    assert_eq!(peer_b.list_import_profiles(Some(tid))?.len(), 1);
    assert!(peer_b.verify()?.ok);

    // Concurrent LWW Upsert vs Delete on `vid_race`:
    // Peer A updates `vid_race` first, then Peer B deletes `vid_race` with a strictly newer HLC
    // (sleeping 2ms or relying on wall-clock/node tie-break; Peer B's `peer-b` > `peer-a` even on same ms).
    let mut updated_race = view_race;
    updated_race.name = DisplayName::new("Race View Edited")?;
    updated_race.updated_at = 20_000;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(updated_race),
    })))?;
    std::thread::sleep(std::time::Duration::from_millis(2));
    peer_b.execute(Command::Schema(Box::new(SchemaOp::DeleteView {
        view_id: vid_race,
    })))?;

    // Exchange in both directions: Peer B's newer Delete MUST win on both peers (no resurrection!).
    eng_a.push(SyncApproval::default())?;
    eng_b.push(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    let views_a = peer_a.list_views(Some(tid))?;
    let views_b = peer_b.list_views(Some(tid))?;
    assert_eq!(views_a.len(), 1);
    assert_eq!(views_a[0].id, vid_keep);
    assert_eq!(views_a, views_b);
    assert_eq!(peer_a.list_dashboards()?, peer_b.list_dashboards()?);
    assert_eq!(
        peer_a.list_import_profiles(Some(tid))?,
        peer_b.list_import_profiles(Some(tid))?
    );
    assert!(peer_a.verify()?.ok);
    assert!(peer_b.verify()?.ok);

    // Create a compacted checkpoint from Peer A and test BOTH:
    // 1. Fresh empty Peer C bootstrap from checkpoint
    // 2. Non-empty Peer B rebootstrap from checkpoint (preserving v5 entities + tombstones!)
    let _ckpt_id = eng_a.create_checkpoint()?;

    let peer_c = make_peer(&tmp.path().join("peer_c"), db_id, "peer-c")?;
    let eng_c = SyncEngine::new(&peer_c, key.clone(), &remote, SyncPolicy::default());
    eng_c.restore_latest_checkpoint(SyncApproval::default())?;

    assert_eq!(peer_c.list_views(Some(tid))?, views_a);
    assert_eq!(peer_c.list_dashboards()?, peer_a.list_dashboards()?);
    assert_eq!(
        peer_c.list_import_profiles(Some(tid))?,
        peer_a.list_import_profiles(Some(tid))?
    );
    assert!(peer_c.verify()?.ok);

    // Non-empty Peer B rebootstrap from checkpoint (with a local uncheckpointed dashboard edit)
    let did_local = DashboardId::new_v7();
    let local_dash = DashboardDef {
        id: did_local,
        api_name: None,
        name: DisplayName::new("Peer B Local Board")?,
        description: "Created offline before rebootstrap".to_owned(),
        config: DashboardConfig::default(),
        sort_order: 2,
        created_at: 30_000,
        updated_at: 30_000,
    };
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(local_dash),
    })))?;
    eng_b.restore_latest_checkpoint(SyncApproval::default())?;

    assert_eq!(peer_b.list_views(Some(tid))?, views_a);
    assert_eq!(peer_b.list_dashboards()?.len(), 2);
    assert_eq!(
        peer_b.list_import_profiles(Some(tid))?,
        peer_a.list_import_profiles(Some(tid))?
    );
    assert!(peer_b.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn v5_out_of_order_deferral_delete_resurrection_lww_and_purged_table_discard() -> TestResult {
    use skra_model::{HlcTimestamp, OpId, SyncOp, SyncOpKind};

    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let db = make_peer(&tmp.path().join("peer_ooo"), db_id, "peer-ooo")?;
    let remote_node = NodeId::new("peer-remote").ok_or("invalid node id")?;

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    let vid = ViewId::new_v7();
    let did = DashboardId::new_v7();

    let view = ViewDef {
        id: vid,
        table_id: tid,
        api_name: None,
        name: DisplayName::new("OOO View")?,
        kind: ViewKind::Grid,
        config: ViewConfig::default(),
        sort_order: 0,
        created_at: 100,
        updated_at: 100,
    };
    let dash = DashboardDef {
        id: did,
        api_name: None,
        name: DisplayName::new("OOO Dashboard")?,
        description: String::new(),
        config: DashboardConfig {
            widgets: vec![DashboardWidget {
                id: "w-v".to_owned(),
                title: "View".to_owned(),
                rect: WidgetGridRect {
                    x: 0,
                    y: 0,
                    w: 12,
                    h: 4,
                },
                kind: WidgetKind::View {
                    view_id: vid,
                    table_id: tid,
                    page_size: 20,
                },
            }],
            links: Vec::new(),
            global_filters: Vec::new(),
        },
        sort_order: 0,
        created_at: 100,
        updated_at: 100,
    };

    // 1. Arrive out-of-order: Dashboard and View arrive BEFORE CreateTable -> deferred cleanly.
    let op_dash = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 5_000,
            counter: 2,
            node_id: remote_node.clone(),
        },
        kind: SyncOpKind::SchemaOp,
        target_table: None,
        target_record: None,
        target_column: None,
        payload_json: serde_json::to_string(&SchemaOp::UpsertDashboard {
            dashboard: Box::new(dash),
        })?,
    };
    let op_view = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 5_000,
            counter: 1,
            node_id: remote_node.clone(),
        },
        kind: SyncOpKind::SchemaOp,
        target_table: Some(tid),
        target_record: None,
        target_column: None,
        payload_json: serde_json::to_string(&SchemaOp::UpsertView {
            view: Box::new(view.clone()),
        })?,
    };
    let res1 = db.apply_remote_ops(&[op_dash, op_view])?;
    assert_eq!(res1.deferred_ops, 2);
    assert_eq!(db.list_views(None)?.len(), 0);
    assert_eq!(db.list_dashboards()?.len(), 0);

    // 2. Now CreateTable arrives -> unblocks View and Dashboard in the same retry pass!
    let op_table = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 5_000,
            counter: 0,
            node_id: remote_node.clone(),
        },
        kind: SyncOpKind::SchemaOp,
        target_table: Some(tid),
        target_record: None,
        target_column: None,
        payload_json: serde_json::to_string(&SchemaOp::CreateTable {
            table_id: Some(tid),
            api_name: ApiName::new("ooo_items")?,
            display_name: DisplayName::new("OOO Items")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(cid),
                api_name: ApiName::new("name")?,
                display_name: DisplayName::new("Name")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })?,
    };
    let res2 = db.apply_remote_ops(&[op_table])?;
    assert_eq!(res2.deferred_ops, 0);
    assert_eq!(db.list_views(Some(tid))?.len(), 1);
    assert_eq!(db.list_dashboards()?.len(), 1);

    // 3. Out-of-order DeleteView arrives for a view ID that doesn't exist yet, then stale UpsertView
    //    is superseded, while a strictly newer UpsertView supersedes the delete!
    let vid2 = ViewId::new_v7();
    let op_del = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 6_000,
            counter: 0,
            node_id: remote_node.clone(),
        },
        kind: SyncOpKind::SchemaOp,
        target_table: Some(tid),
        target_record: None,
        target_column: None,
        payload_json: serde_json::to_string(&SchemaOp::DeleteView { view_id: vid2 })?,
    };
    let op_stale_upsert = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 5_500,
            counter: 0,
            node_id: remote_node.clone(),
        },
        kind: SyncOpKind::SchemaOp,
        target_table: Some(tid),
        target_record: None,
        target_column: None,
        payload_json: serde_json::to_string(&SchemaOp::UpsertView {
            view: Box::new(ViewDef {
                id: vid2,
                api_name: None,
                name: DisplayName::new("Stale")?,
                ..view.clone()
            }),
        })?,
    };
    let _ = db.apply_remote_ops(&[op_del])?;
    let _ = db.apply_remote_ops(&[op_stale_upsert])?;
    assert_eq!(db.list_views(Some(tid))?.len(), 1);

    let op_newer_upsert = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 7_000,
            counter: 0,
            node_id: remote_node.clone(),
        },
        kind: SyncOpKind::SchemaOp,
        target_table: Some(tid),
        target_record: None,
        target_column: None,
        payload_json: serde_json::to_string(&SchemaOp::UpsertView {
            view: Box::new(ViewDef {
                id: vid2,
                api_name: None,
                name: DisplayName::new("Resurrected Newer")?,
                ..view.clone()
            }),
        })?,
    };
    let _ = db.apply_remote_ops(&[op_newer_upsert])?;
    assert_eq!(db.list_views(Some(tid))?.len(), 2);

    // 4. Purging the table discards subsequent remote UpsertView targeting that purged table.
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: tid,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: tid,
        confirm_irreversible: true,
    })))?;
    let op_after_purge = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 8_000,
            counter: 0,
            node_id: remote_node,
        },
        kind: SyncOpKind::SchemaOp,
        target_table: Some(tid),
        target_record: None,
        target_column: None,
        payload_json: serde_json::to_string(&SchemaOp::UpsertView {
            view: Box::new(ViewDef {
                id: ViewId::new_v7(),
                api_name: None,
                name: DisplayName::new("After Purge")?,
                ..view
            }),
        })?,
    };
    let res_purge = db.apply_remote_ops(&[op_after_purge])?;
    assert_eq!(res_purge.deferred_ops, 0);
    assert_eq!(db.list_views(None)?.len(), 0);
    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_f003_deleted_v5_entities_emit_checkpoint_tombstones_no_zombie_resurrection()
-> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let remote = LocalFolderBackend::open(tmp.path().join("remote"))?;
    let key = test_key();

    let peer_a = make_peer(&tmp.path().join("peer_a"), db_id, "peer-a")?;
    let peer_b = make_peer(&tmp.path().join("peer_b"), db_id, "peer-b")?;

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("items")?,
        display_name: DisplayName::new("Items")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(cid),
            api_name: ApiName::new("title")?,
            display_name: DisplayName::new("Title")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;

    let vid = ViewId::new_v7();
    let did = DashboardId::new_v7();
    let pid = ImportProfileId::new_v7();

    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: vid,
            table_id: tid,
            api_name: None,
            name: DisplayName::new("Deleted View")?,
            kind: ViewKind::Grid,
            config: ViewConfig::default(),
            sort_order: 0,
            created_at: 1000,
            updated_at: 1000,
        }),
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: did,
            api_name: None,
            name: DisplayName::new("Deleted Dash")?,
            description: String::new(),
            config: DashboardConfig::default(),
            sort_order: 0,
            created_at: 1000,
            updated_at: 1000,
        }),
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
        profile: Box::new(ImportProfileDef {
            id: pid,
            table_id: tid,
            api_name: None,
            name: DisplayName::new("Deleted Profile")?,
            config: ImportProfileConfig {
                format: ImportFormat::Csv,
                delimiter: Some(','),
                has_header: true,
                sheet_name: None,
                date_format: DateFormatHint::IsoYmd,
                upsert_mode: ImportUpsertMode::InsertOnly,
                upsert_key_columns: Vec::new(),
                fk_policy: FkLookupPolicy::QuarantineMissing,
                error_policy: ImportErrorPolicy::QuarantineCell,
                mappings: vec![ImportColumnMapping {
                    source_header: "title".to_owned(),
                    target_column_id: cid,
                    date_format: None,
                    fk_lookup_column_id: None,
                }],
            },
            created_at: 1000,
            updated_at: 1000,
        }),
    })))?;

    let eng_a = SyncEngine::new(&peer_a, key.clone(), &remote, SyncPolicy::default());
    let eng_b = SyncEngine::new(&peer_b, key.clone(), &remote, SyncPolicy::default());
    eng_a.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    // Peer B modifies them while offline (older HLC than Peer A's subsequent deletes).
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: vid,
            table_id: tid,
            api_name: None,
            name: DisplayName::new("Stale Zombie View")?,
            kind: ViewKind::List,
            config: ViewConfig::default(),
            sort_order: 0,
            created_at: 1000,
            updated_at: 1500,
        }),
    })))?;
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: did,
            api_name: None,
            name: DisplayName::new("Stale Zombie Dash")?,
            description: String::new(),
            config: DashboardConfig::default(),
            sort_order: 0,
            created_at: 1000,
            updated_at: 1500,
        }),
    })))?;
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
        profile: Box::new(ImportProfileDef {
            id: pid,
            table_id: tid,
            api_name: None,
            name: DisplayName::new("Stale Zombie Profile")?,
            config: ImportProfileConfig {
                format: ImportFormat::Csv,
                delimiter: Some(';'),
                has_header: true,
                sheet_name: None,
                date_format: DateFormatHint::IsoYmd,
                upsert_mode: ImportUpsertMode::InsertOnly,
                upsert_key_columns: Vec::new(),
                fk_policy: FkLookupPolicy::QuarantineMissing,
                error_policy: ImportErrorPolicy::QuarantineCell,
                mappings: vec![ImportColumnMapping {
                    source_header: "title".to_owned(),
                    target_column_id: cid,
                    date_format: None,
                    fk_lookup_column_id: None,
                }],
            },
            created_at: 1000,
            updated_at: 1500,
        }),
    })))?;

    std::thread::sleep(std::time::Duration::from_millis(5));
    // Peer A deletes all three and creates a checkpoint!
    peer_a.execute(Command::Schema(Box::new(SchemaOp::DeleteView {
        view_id: vid,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::DeleteDashboard {
        dashboard_id: did,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::DeleteImportProfile {
        profile_id: pid,
    })))?;
    eng_a.push(SyncApproval::default())?;
    let _ = eng_a.create_checkpoint()?;

    // Non-empty Peer B rebootstraps from checkpoint: its stale local edits MUST NOT resurrect zombies!
    eng_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert!(
        peer_b.list_views(None)?.is_empty(),
        "view zombie resurrected!"
    );
    assert!(
        peer_b.list_dashboards()?.is_empty(),
        "dashboard zombie resurrected!"
    );
    assert!(
        peer_b.list_import_profiles(None)?.is_empty(),
        "import profile zombie resurrected!"
    );

    // Fresh Peer C restores checkpoint AND then pulls Peer B's stale batch -> still zero zombies!
    eng_b.push(SyncApproval::default())?;
    let peer_c = make_peer(&tmp.path().join("peer_c"), db_id, "peer-c")?;
    let eng_c = SyncEngine::new(&peer_c, key, &remote, SyncPolicy::default());
    eng_c.restore_latest_checkpoint(SyncApproval::default())?;
    eng_c.pull(SyncApproval::default())?;
    assert_eq!(peer_c.list_views(None)?.len(), 0);
    assert_eq!(peer_c.list_dashboards()?.len(), 0);
    assert_eq!(peer_c.list_import_profiles(None)?.len(), 0);
    assert!(peer_c.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_f004_checkpoint_preserves_dashboard_with_active_view_archived_table_and_scripts()
-> TestResult {
    use skra_model::{
        AggregateClause, AggregateFunc, DashboardActionButton, ScriptId, ScriptKind, ScriptTrust,
        SemanticTone,
    };

    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let remote = LocalFolderBackend::open(tmp.path().join("remote"))?;
    let key = test_key();

    let peer_a = make_peer(&tmp.path().join("peer_a"), db_id, "peer-a")?;

    let tid_active = TableId::new_v7();
    let cid_active = ColumnId::new_v7();
    let tid_archived = TableId::new_v7();
    let cid_archived = ColumnId::new_v7();

    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid_active),
        api_name: ApiName::new("active_tbl")?,
        display_name: DisplayName::new("Active")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(cid_active),
            api_name: ApiName::new("name")?,
            display_name: DisplayName::new("Name")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid_archived),
        api_name: ApiName::new("old_tbl")?,
        display_name: DisplayName::new("Old")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(cid_archived),
            api_name: ApiName::new("name")?,
            display_name: DisplayName::new("Name")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;

    let s1 = ScriptId::new_v7();
    let s2 = ScriptId::new_v7();
    for (sid, api, disp) in [(s1, "act_one", "Act One"), (s2, "act_two", "Act Two")] {
        peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
            script_id: Some(sid),
            table_id: Some(tid_active),
            api_name: ApiName::new(api)?,
            display_name: DisplayName::new(disp)?,
            kind: ScriptKind::Action,
            trigger_event: None,
            source: "return { ok: true };".to_owned(),
            trust_state: ScriptTrust::Trusted,
            enabled: true,
        })))?;
    }

    let vid_active = ViewId::new_v7();
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: vid_active,
            table_id: tid_active,
            api_name: None,
            name: DisplayName::new("Active Grid")?,
            kind: ViewKind::Grid,
            config: ViewConfig::default(),
            sort_order: 0,
            created_at: 100,
            updated_at: 100,
        }),
    })))?;

    let did = DashboardId::new_v7();
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: did,
            api_name: None,
            name: DisplayName::new("Mixed Board")?,
            description: "Active view + archived KPI + scripts".to_owned(),
            config: DashboardConfig {
                widgets: vec![
                    DashboardWidget {
                        id: "w-view".to_owned(),
                        title: "Active View".to_owned(),
                        rect: WidgetGridRect {
                            x: 0,
                            y: 0,
                            w: 6,
                            h: 4,
                        },
                        kind: WidgetKind::View {
                            view_id: vid_active,
                            table_id: tid_active,
                            page_size: 25,
                        },
                    },
                    DashboardWidget {
                        id: "w-kpi".to_owned(),
                        title: "Old KPI".to_owned(),
                        rect: WidgetGridRect {
                            x: 6,
                            y: 0,
                            w: 3,
                            h: 2,
                        },
                        kind: WidgetKind::KpiCard {
                            table_id: tid_archived,
                            filter: None,
                            aggregate: AggregateClause {
                                alias: "cnt".to_owned(),
                                func: AggregateFunc::CountRows,
                            },
                            label: "Old".to_owned(),
                            prefix: None,
                            suffix: None,
                            tone: SemanticTone::Surface,
                        },
                    },
                    DashboardWidget {
                        id: "w-btns".to_owned(),
                        title: "Actions".to_owned(),
                        rect: WidgetGridRect {
                            x: 9,
                            y: 0,
                            w: 3,
                            h: 2,
                        },
                        kind: WidgetKind::ActionButtons {
                            buttons: vec![
                                DashboardActionButton {
                                    id: "b1".to_owned(),
                                    label: "Run 1".to_owned(),
                                    script_id: s1,
                                    tone: SemanticTone::Primary,
                                },
                                DashboardActionButton {
                                    id: "b2".to_owned(),
                                    label: "Run 2".to_owned(),
                                    script_id: s2,
                                    tone: SemanticTone::Secondary,
                                },
                            ],
                        },
                    },
                ],
                links: Vec::new(),
                global_filters: Vec::new(),
            },
            sort_order: 0,
            created_at: 100,
            updated_at: 100,
        }),
    })))?;

    // Now archive `old_tbl` and `s2`, then create a checkpoint!
    peer_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: tid_archived,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveScript {
        script_id: s2,
    })))?;

    let eng_a = SyncEngine::new(&peer_a, key.clone(), &remote, SyncPolicy::default());
    eng_a.push(SyncApproval::default())?;
    let _ = eng_a.create_checkpoint()?;

    // Fresh Peer B restores checkpoint -> dashboard, view, AND both scripts MUST survive with 0 pending!
    let peer_b = make_peer(&tmp.path().join("peer_b"), db_id, "peer-b")?;
    let eng_b = SyncEngine::new(&peer_b, key, &remote, SyncPolicy::default());
    eng_b.restore_latest_checkpoint(SyncApproval::default())?;

    assert_eq!(peer_b.pending_sync_ops_count()?, 0);
    assert_eq!(peer_b.list_dashboards()?.len(), 1);
    assert_eq!(peer_b.list_dashboards()?[0].id, did);
    assert_eq!(peer_b.list_views(Some(tid_active))?.len(), 1);
    assert_eq!(peer_b.catalog()?.scripts.len(), 2);
    assert!(peer_b.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_f005_concurrent_archive_delete_view_purge_vs_v5_upserts_converge_identically()
-> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let remote = LocalFolderBackend::open(tmp.path().join("remote"))?;
    let key = test_key();

    let peer_a = make_peer(&tmp.path().join("peer_a"), db_id, "peer-a")?;
    let peer_b = make_peer(&tmp.path().join("peer_b"), db_id, "peer-b")?;

    let tid1 = TableId::new_v7();
    let c1 = ColumnId::new_v7();
    let c2 = ColumnId::new_v7();
    let tid2 = TableId::new_v7();
    let c3 = ColumnId::new_v7();
    for (tid, api, disp, cols) in [
        (
            tid1,
            "orders",
            "Orders",
            vec![
                ColumnSpec {
                    column_id: Some(c1),
                    api_name: ApiName::new("sku")?,
                    display_name: DisplayName::new("SKU")?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c2),
                    api_name: ApiName::new("notes")?,
                    display_name: DisplayName::new("Notes")?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
            ],
        ),
        (
            tid2,
            "legacy",
            "Legacy",
            vec![ColumnSpec {
                column_id: Some(c3),
                api_name: ApiName::new("code")?,
                display_name: DisplayName::new("Code")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        ),
    ] {
        peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: Some(tid),
            api_name: ApiName::new(api)?,
            display_name: DisplayName::new(disp)?,
            description: String::new(),
            columns: cols,
        })))?;
    }

    let vid1 = ViewId::new_v7();
    peer_a.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: vid1,
            table_id: tid1,
            api_name: None,
            name: DisplayName::new("Orders Grid")?,
            kind: ViewKind::Grid,
            config: ViewConfig::default(),
            sort_order: 0,
            created_at: 100,
            updated_at: 100,
        }),
    })))?;

    let eng_a = SyncEngine::new(&peer_a, key.clone(), &remote, SyncPolicy::default());
    let eng_b = SyncEngine::new(&peer_b, key, &remote, SyncPolicy::default());
    eng_a.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    // Concurrently:
    // - Peer A deletes `vid1`, purges column `c2`, AND archives+purges `tid2`.
    // - Peer B creates a Dashboard referencing `vid1` AND `tid2`, plus an ImportProfile referencing `c2`!
    peer_a.execute(Command::Schema(Box::new(SchemaOp::DeleteView {
        view_id: vid1,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: tid1,
        column_id: c2,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::PurgeColumn {
        table_id: tid1,
        column_id: c2,
        confirm_irreversible: true,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: tid2,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: tid2,
        confirm_irreversible: true,
    })))?;

    let did = DashboardId::new_v7();
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: did,
            api_name: None,
            name: DisplayName::new("Concurrent Board")?,
            description: String::new(),
            config: DashboardConfig {
                widgets: vec![
                    DashboardWidget {
                        id: "w-v1".to_owned(),
                        title: "Orders View".to_owned(),
                        rect: WidgetGridRect {
                            x: 0,
                            y: 0,
                            w: 6,
                            h: 4,
                        },
                        kind: WidgetKind::View {
                            view_id: vid1,
                            table_id: tid1,
                            page_size: 25,
                        },
                    },
                    DashboardWidget {
                        id: "w-t2".to_owned(),
                        title: "Legacy KPI".to_owned(),
                        rect: WidgetGridRect {
                            x: 6,
                            y: 0,
                            w: 6,
                            h: 4,
                        },
                        kind: WidgetKind::KpiCard {
                            table_id: tid2,
                            filter: None,
                            aggregate: skra_model::AggregateClause {
                                alias: "cnt".to_owned(),
                                func: skra_model::AggregateFunc::CountRows,
                            },
                            label: "Legacy".to_owned(),
                            prefix: None,
                            suffix: None,
                            tone: skra_model::SemanticTone::Surface,
                        },
                    },
                ],
                links: Vec::new(),
                global_filters: Vec::new(),
            },
            sort_order: 0,
            created_at: 200,
            updated_at: 200,
        }),
    })))?;

    let pid = ImportProfileId::new_v7();
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
        profile: Box::new(ImportProfileDef {
            id: pid,
            table_id: tid1,
            api_name: None,
            name: DisplayName::new("Orders Import")?,
            config: ImportProfileConfig {
                format: ImportFormat::Csv,
                delimiter: Some(','),
                has_header: true,
                sheet_name: None,
                date_format: DateFormatHint::IsoYmd,
                upsert_mode: ImportUpsertMode::InsertOnly,
                upsert_key_columns: Vec::new(),
                fk_policy: FkLookupPolicy::QuarantineMissing,
                error_policy: ImportErrorPolicy::QuarantineCell,
                mappings: vec![
                    ImportColumnMapping {
                        source_header: "sku".to_owned(),
                        target_column_id: c1,
                        date_format: None,
                        fk_lookup_column_id: None,
                    },
                    ImportColumnMapping {
                        source_header: "notes".to_owned(),
                        target_column_id: c2,
                        date_format: None,
                        fk_lookup_column_id: None,
                    },
                ],
            },
            created_at: 200,
            updated_at: 200,
        }),
    })))?;

    // Sync bidirectionally!
    eng_a.push(SyncApproval::default())?;
    eng_b.push(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    // Both peers MUST converge identically with ZERO deferred ops!
    assert_eq!(peer_a.pending_sync_ops_count()?, 0);
    assert_eq!(peer_b.pending_sync_ops_count()?, 0);
    assert_eq!(peer_a.list_views(None)?, peer_b.list_views(None)?);
    assert_eq!(peer_a.list_views(None)?.len(), 0);
    assert_eq!(peer_a.list_dashboards()?, peer_b.list_dashboards()?);
    assert_eq!(peer_a.list_dashboards()?.len(), 1);
    assert_eq!(
        peer_a.list_import_profiles(None)?,
        peer_b.list_import_profiles(None)?
    );
    assert_eq!(peer_a.list_import_profiles(None)?.len(), 1);
    assert!(peer_a.verify()?.ok);
    assert!(peer_b.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round2_new_reg_1_concurrent_change_column_type_to_rollup_vs_import_profile_converges()
-> TestResult {
    use skra_model::{
        OnDeletePolicy, RelationDirection, RelationId, RelationKind, RollupAgg, RollupConfig,
    };

    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let remote = LocalFolderBackend::open(tmp.path().join("remote"))?;
    let key = test_key();

    let peer_a = make_peer(&tmp.path().join("peer_a"), db_id, "peer-a")?;
    let peer_b = make_peer(&tmp.path().join("peer_b"), db_id, "peer-b")?;

    let t_parent = TableId::new_v7();
    let c_p_name = ColumnId::new_v7();
    let c_p_metric = ColumnId::new_v7();
    let t_child = TableId::new_v7();
    let c_c_val = ColumnId::new_v7();
    let c_c_parent = ColumnId::new_v7();
    let rel_id = RelationId::new_v7();

    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_parent),
        api_name: ApiName::new("accounts")?,
        display_name: DisplayName::new("Accounts")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_p_name),
                api_name: ApiName::new("name")?,
                display_name: DisplayName::new("Name")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_p_metric),
                api_name: ApiName::new("metric")?,
                display_name: DisplayName::new("Metric")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_child),
        api_name: ApiName::new("invoices")?,
        display_name: DisplayName::new("Invoices")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_c_val),
            api_name: ApiName::new("amount")?,
            display_name: DisplayName::new("Amount")?,
            field_type: FieldType::Integer,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_column_id: Some(c_c_parent),
        source_table_id: t_child,
        target_table_id: t_parent,
        api_name: ApiName::new("account")?,
        display_name: DisplayName::new("Account")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("invoices")?),
        reverse_display_name: Some(DisplayName::new("Invoices")?),
    })))?;

    let eng_a = SyncEngine::new(&peer_a, key.clone(), &remote, SyncPolicy::default());
    let eng_b = SyncEngine::new(&peer_b, key, &remote, SyncPolicy::default());
    eng_a.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    // Concurrently:
    // - Peer A changes `accounts.metric` from Integer -> Rollup!
    // - Peer B saves an ImportProfile mapping & upsert-keying `accounts.metric`!
    peer_a.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: t_parent,
        column_id: c_p_metric,
        new_type: FieldType::Rollup,
        new_config: TypeConfig {
            rollup: Some(RollupConfig {
                relation_id: rel_id,
                direction: RelationDirection::Reverse,
                target_column_id: Some(c_c_val),
                agg: RollupAgg::Sum,
                filter: None,
            }),
            ..TypeConfig::default()
        },
    })))?;

    let pid = ImportProfileId::new_v7();
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
        profile: Box::new(ImportProfileDef {
            id: pid,
            table_id: t_parent,
            api_name: None,
            name: DisplayName::new("Accounts CSV")?,
            config: ImportProfileConfig {
                format: ImportFormat::Csv,
                delimiter: Some(','),
                has_header: true,
                sheet_name: None,
                date_format: DateFormatHint::IsoYmd,
                upsert_mode: ImportUpsertMode::Upsert,
                upsert_key_columns: vec![c_p_metric],
                fk_policy: FkLookupPolicy::QuarantineMissing,
                error_policy: ImportErrorPolicy::QuarantineCell,
                mappings: vec![
                    ImportColumnMapping {
                        source_header: "name".to_owned(),
                        target_column_id: c_p_name,
                        date_format: None,
                        fk_lookup_column_id: None,
                    },
                    ImportColumnMapping {
                        source_header: "metric".to_owned(),
                        target_column_id: c_p_metric,
                        date_format: None,
                        fk_lookup_column_id: None,
                    },
                ],
            },
            created_at: 500,
            updated_at: 500,
        }),
    })))?;

    // Sync bidirectionally in both orders — both peers MUST converge with 0 pending ops and pass verify()!
    eng_a.push(SyncApproval::default())?;
    eng_b.push(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    assert_eq!(peer_a.pending_sync_ops_count()?, 0);
    assert_eq!(peer_b.pending_sync_ops_count()?, 0);
    assert_eq!(
        peer_a.list_import_profiles(Some(t_parent))?,
        peer_b.list_import_profiles(Some(t_parent))?
    );
    assert_eq!(peer_a.list_import_profiles(Some(t_parent))?.len(), 1);
    let rep_a = peer_a.verify()?;
    let rep_b = peer_b.verify()?;
    assert!(rep_a.ok, "peer_a verify failed: {:?}", rep_a.issues);
    assert!(rep_b.ok, "peer_b verify failed: {:?}", rep_b.issues);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round3_f024_concurrent_purge_table_vs_dashboard_action_button_converges_and_restores_checkpoint()
-> TestResult {
    use skra_model::{DashboardActionButton, ScriptId, ScriptKind, ScriptTrust, SemanticTone};

    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let remote = LocalFolderBackend::open(tmp.path().join("remote"))?;
    let key = test_key();

    let peer_a = make_peer(&tmp.path().join("peer_a"), db_id, "peer-a")?;
    let peer_b = make_peer(&tmp.path().join("peer_b"), db_id, "peer-b")?;

    let t1 = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    let s1 = ScriptId::new_v7();

    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t1),
        api_name: ApiName::new("tasks")?,
        display_name: DisplayName::new("Tasks")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_title),
            api_name: ApiName::new("title")?,
            display_name: DisplayName::new("Title")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(s1),
        table_id: Some(t1),
        api_name: ApiName::new("complete_all")?,
        display_name: DisplayName::new("Complete All")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: "return 1;".to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;

    let eng_a = SyncEngine::new(&peer_a, key.clone(), &remote, SyncPolicy::default());
    let eng_b = SyncEngine::new(&peer_b, key.clone(), &remote, SyncPolicy::default());
    eng_a.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    // Concurrently:
    // - Peer A archives & purges T1 (cascading delete of table-scoped script S1 + recording `"script"` purge tombstone).
    // - Peer B upserts Dashboard D1 with ActionButtons referencing S1!
    peer_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t1,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: t1,
        confirm_irreversible: true,
    })))?;

    let d1 = DashboardId::new_v7();
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: d1,
            api_name: None,
            name: DisplayName::new("Tasks Ops")?,
            description: String::new(),
            config: DashboardConfig {
                widgets: vec![DashboardWidget {
                    id: "w-btn".to_owned(),
                    title: "Quick Actions".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::ActionButtons {
                        buttons: vec![DashboardActionButton {
                            id: "b1".to_owned(),
                            label: "Complete".to_owned(),
                            script_id: s1,
                            tone: SemanticTone::Primary,
                        }],
                    },
                }],
                links: Vec::new(),
                global_filters: Vec::new(),
            },
            sort_order: 0,
            created_at: 300,
            updated_at: 300,
        }),
    })))?;

    // 2-peer sync must converge cleanly with 0 pending ops and pass verify() on both peers!
    eng_a.push(SyncApproval::default())?;
    eng_b.push(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    assert_eq!(peer_a.pending_sync_ops_count()?, 0);
    assert_eq!(peer_b.pending_sync_ops_count()?, 0);
    assert_eq!(peer_a.list_dashboards()?, peer_b.list_dashboards()?);
    assert_eq!(peer_a.list_dashboards()?.len(), 1);
    let rep_a = peer_a.verify()?;
    let rep_b = peer_b.verify()?;
    assert!(rep_a.ok, "peer_a verify failed: {:?}", rep_a.issues);
    assert!(rep_b.ok, "peer_b verify failed: {:?}", rep_b.issues);

    // Compact into a checkpoint and restore onto BOTH a fresh Peer C AND non-empty Peer B —
    // MUST preserve `"script"` purged-entity tombstones so D1 restores cleanly and `verify()` passes!
    let _ckpt_id = eng_a.create_checkpoint()?;

    let peer_c = make_peer(&tmp.path().join("peer_c"), db_id, "peer-c")?;
    let eng_c = SyncEngine::new(&peer_c, key, &remote, SyncPolicy::default());
    eng_c.restore_latest_checkpoint(SyncApproval::default())?;

    assert_eq!(peer_c.pending_sync_ops_count()?, 0);
    assert_eq!(peer_c.list_dashboards()?, peer_a.list_dashboards()?);
    let rep_c = peer_c.verify()?;
    assert!(
        rep_c.ok,
        "peer_c verify failed after checkpoint restore: {:?}",
        rep_c.issues
    );

    eng_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(peer_b.pending_sync_ops_count()?, 0);
    assert_eq!(peer_b.list_dashboards()?, peer_a.list_dashboards()?);
    let rep_b2 = peer_b.verify()?;
    assert!(
        rep_b2.ok,
        "peer_b verify failed after checkpoint rebootstrap: {:?}",
        rep_b2.issues
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round4_f024_concurrent_purge_table_vs_new_script_and_dashboard_converges() -> TestResult
{
    use skra_model::{DashboardActionButton, ScriptId, ScriptKind, ScriptTrust, SemanticTone};

    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = test_key();
    let remote = LocalFolderBackend::open(tmp.path().join("remote"))?;

    let peer_a = make_peer(&tmp.path().join("peer_a"), db_id, "peer-a")?;
    let peer_b = make_peer(&tmp.path().join("peer_b"), db_id, "peer-b")?;

    let t1 = TableId::new_v7();
    let c1 = ColumnId::new_v7();
    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t1),
        api_name: ApiName::new("orders")?,
        display_name: DisplayName::new("Orders")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c1),
            api_name: ApiName::new("title")?,
            display_name: DisplayName::new("Title")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;

    let eng_a = SyncEngine::new(&peer_a, key.clone(), &remote, SyncPolicy::default());
    let eng_b = SyncEngine::new(&peer_b, key.clone(), &remote, SyncPolicy::default());
    eng_a.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    // Concurrently offline:
    // - Peer A archives & purges T1 (does NOT know about script S1 yet!).
    peer_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t1,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: t1,
        confirm_irreversible: true,
    })))?;

    // - Peer B creates table-scoped script S1 on T1 AND Dashboard D1 referencing S1.
    let s1 = ScriptId::new_v7();
    peer_b.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(s1),
        table_id: Some(t1),
        api_name: ApiName::new("order_action")?,
        display_name: DisplayName::new("Order Action")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: "return 1;".to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;
    let d1 = DashboardId::new_v7();
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: d1,
            api_name: None,
            name: DisplayName::new("Concurrent Actions")?,
            description: String::new(),
            config: DashboardConfig {
                widgets: vec![DashboardWidget {
                    id: "w_act".to_owned(),
                    title: "Actions".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::ActionButtons {
                        buttons: vec![DashboardActionButton {
                            id: "b1".to_owned(),
                            label: "Run".to_owned(),
                            script_id: s1,
                            tone: SemanticTone::Primary,
                        }],
                    },
                }],
                links: Vec::new(),
                global_filters: Vec::new(),
            },
            sort_order: 0,
            created_at: 400,
            updated_at: 400,
        }),
    })))?;

    // First verify checkpoint rebootstrap BEFORE Peer A pulls Peer B:
    // Peer A checkpoints (knowing only purged T1, NOT S1), and non-empty Peer B (with
    // uncheckpointed [CreateScript(S1, T1), UpsertDashboard(D1(S1))]) rebootstraps cleanly!
    eng_a.push(SyncApproval::default())?;
    let _ckpt_a = eng_a.create_checkpoint()?;
    eng_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(peer_b.pending_sync_ops_count()?, 0);
    assert_eq!(peer_b.list_dashboards()?.len(), 1);
    let rep_b_reboot = peer_b.verify()?;
    assert!(
        rep_b_reboot.ok,
        "peer_b verify failed after rebootstrap with offline CreateScript+Dashboard: {:?}",
        rep_b_reboot.issues
    );

    // Bidirectional sync must also converge symmetrically on Peer A!
    eng_b.push(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    assert_eq!(peer_a.pending_sync_ops_count()?, 0);
    assert_eq!(peer_b.pending_sync_ops_count()?, 0);
    assert_eq!(peer_a.list_dashboards()?, peer_b.list_dashboards()?);
    assert_eq!(peer_a.list_dashboards()?.len(), 1);
    let rep_a = peer_a.verify()?;
    let rep_b = peer_b.verify()?;
    assert!(rep_a.ok, "peer_a verify failed: {:?}", rep_a.issues);
    assert!(rep_b.ok, "peer_b verify failed: {:?}", rep_b.issues);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round5_f024_three_peer_ooo_pending_create_script_then_purge_table_converges()
-> TestResult {
    use skra_model::{DashboardActionButton, ScriptId, ScriptKind, ScriptTrust, SemanticTone};

    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = test_key();
    let remote_ab = LocalFolderBackend::open(tmp.path().join("remote_ab"))?;
    let remote_b_only = LocalFolderBackend::open(tmp.path().join("remote_b_only"))?;

    let peer_a = make_peer(&tmp.path().join("peer_a"), db_id, "peer-a")?;
    let peer_b = make_peer(&tmp.path().join("peer_b"), db_id, "peer-b")?;
    let peer_c = make_peer(&tmp.path().join("peer_c"), db_id, "peer-c")?;

    let t1 = TableId::new_v7();
    let c1 = ColumnId::new_v7();
    peer_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t1),
        api_name: ApiName::new("jobs")?,
        display_name: DisplayName::new("Jobs")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c1),
            api_name: ApiName::new("name")?,
            display_name: DisplayName::new("Name")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;

    let eng_a = SyncEngine::new(&peer_a, key.clone(), &remote_ab, SyncPolicy::default());
    let eng_b = SyncEngine::new(&peer_b, key.clone(), &remote_ab, SyncPolicy::default());
    eng_a.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    // Peer A archives & purges T1.
    peer_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t1,
    })))?;
    peer_a.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: t1,
        confirm_irreversible: true,
    })))?;
    eng_a.push(SyncApproval::default())?;

    // Offline Peer B creates table-scoped script S1 + UpdateScript(S1) + Dashboard D1(S1) on T1.
    let s1 = ScriptId::new_v7();
    peer_b.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(s1),
        table_id: Some(t1),
        api_name: ApiName::new("run_job")?,
        display_name: DisplayName::new("Run Job")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: "return 1;".to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpdateScript {
        script_id: s1,
        display_name: DisplayName::new("Run Job v2")?,
        trigger_event: None,
        source: "return 2;".to_owned(),
        enabled: true,
    })))?;
    let d1 = DashboardId::new_v7();
    peer_b.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: d1,
            api_name: None,
            name: DisplayName::new("Jobs Ops")?,
            description: String::new(),
            config: DashboardConfig {
                widgets: vec![DashboardWidget {
                    id: "w_act".to_owned(),
                    title: "Actions".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::ActionButtons {
                        buttons: vec![DashboardActionButton {
                            id: "b1".to_owned(),
                            label: "Run".to_owned(),
                            script_id: s1,
                            tone: SemanticTone::Primary,
                        }],
                    },
                }],
                links: Vec::new(),
                global_filters: Vec::new(),
            },
            sort_order: 0,
            created_at: 500,
            updated_at: 500,
        }),
    })))?;

    // Push Peer B's ops to `remote_b_only` FIRST so Peer C pulls B's batch BEFORE Peer A's
    // CreateTable/ArchiveTable/PurgeTable -> `CreateScript(S1, T1)`, `UpdateScript(S1)`, and
    // `UpsertDashboard(D1(S1))` all land in Peer C's `_skra_sync_pending`!
    let eng_b_only = SyncEngine::new(&peer_b, key.clone(), &remote_b_only, SyncPolicy::default());
    eng_b_only.push(SyncApproval::default())?;

    let eng_c_b = SyncEngine::new(&peer_c, key.clone(), &remote_b_only, SyncPolicy::default());
    eng_c_b.pull(SyncApproval::default())?;
    assert!(
        peer_c.pending_sync_ops_count()? >= 2,
        "expected Peer B's CreateScript + Dashboard to be deferred on Peer C"
    );

    // Now Peer C pulls Peer A's batch (`CreateTable`, `ArchiveTable`, `PurgeTable`):
    // `purge_pending_ops_for_entity` must mark `("script", S1)` purged and drop pending
    // `CreateScript(S1)` + `UpdateScript(S1)`, allowing `UpsertDashboard(D1(S1))` to apply cleanly!
    let eng_c_a = SyncEngine::new(&peer_c, key, &remote_ab, SyncPolicy::default());
    eng_c_a.pull(SyncApproval::default())?;

    assert_eq!(peer_c.pending_sync_ops_count()?, 0);
    assert_eq!(peer_c.list_dashboards()?.len(), 1);
    let rep_c = peer_c.verify()?;
    assert!(rep_c.ok, "peer_c verify failed: {:?}", rep_c.issues);
    Ok(())
}
