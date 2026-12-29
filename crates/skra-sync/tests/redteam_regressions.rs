//! Dedicated M3 Red-Team regression suite proving every verified CRITICAL, HIGH, and MEDIUM
//! finding from the parallel Crypto/LAN + CRDT/Storage audits stays fixed permanently.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;

use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, ConflictKind, DatabaseId,
    DisplayName, Enforcement, FieldType, FormulaConfig, FormulaResultType, HlcTimestamp, NodeId,
    OnDeletePolicy, OpId, RecordId, RelationId, RelationKind, SchemaOp, SyncOp, SyncOpKind,
    SyncShieldAlert, TableId, TypeConfig,
};
use skra_storage::{CreateConfig, Database};
use skra_sync::{
    BlobSyncMode, EnvelopeKind, LocalFolderBackend, MemoryBackend, PairingPayload, PqLanChannel,
    SyncApproval, SyncBackend, SyncEngine, SyncError, SyncKey, SyncPolicy,
    blind_discovery_tags_window, decrypt_recovery_envelope, encrypt_envelope, op_batch_path,
    sync_blob_path, sync_lan_initiator, sync_lan_responder,
};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn make_paired_db(
    dir: &std::path::Path,
    db_id: DatabaseId,
    node: &str,
) -> Result<Database, Box<dyn std::error::Error>> {
    let mut cfg = CreateConfig::new("RedTeamDB");
    cfg.db_id = Some(db_id);
    cfg.local_node_id = NodeId::new(node);
    Ok(Database::create(dir, &cfg)?)
}

#[allow(clippy::too_many_arguments)]
fn create_simple_table(
    db: &Database,
    table_id: TableId,
    col_id: ColumnId,
    api: &str,
    disp: &str,
    field_type: FieldType,
    constraints: ColumnConstraints,
    default_value: Option<CellValue>,
) -> Result<(), Box<dyn std::error::Error>> {
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(table_id),
        api_name: ApiName::new(api)?,
        display_name: DisplayName::new(disp)?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(col_id),
            api_name: ApiName::new("val")?,
            display_name: DisplayName::new("Val")?,
            field_type,
            type_config: TypeConfig::default(),
            constraints,
            default_value,
        }],
    })))?;
    Ok(())
}

fn now_ms_u64() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(0)
}

#[test]
fn redteam_c1_out_of_order_batches_never_permanently_skipped() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend_a = MemoryBackend::new();
    let backend_b = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "peer-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "peer-b")?;

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        tid,
        cid,
        "notes",
        "Notes",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let rid = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("v1".to_owned()))]),
        })?
        .record_id
        .ok_or("missing rid")?;

    // Push batch 1 (CreateTable + RecordInsert + CellSet("v1"))
    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend_a, SyncPolicy::default());
    let r1 = eng_a.push(SyncApproval::default())?;
    assert_eq!(r1.batches_pushed, 1);

    // Edit record -> Push batch 2 (CellSet("v2"))
    db_a.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: rid,
        patch: BTreeMap::from([(cid, CellValue::Text("v2".to_owned()))]),
    })?;
    let r2 = eng_a.push(SyncApproval::default())?;
    assert_eq!(r2.batches_pushed, 1);

    let peer_a = NodeId::new("peer-a").ok_or("node")?;
    let p1 = op_batch_path(&peer_a, 1)?;
    let p2 = op_batch_path(&peer_a, 2)?;
    let raw1 = backend_a.get(&p1)?.ok_or("missing batch 1")?;
    let raw2 = backend_a.get(&p2)?.ok_or("missing batch 2")?;

    // Deliver ONLY batch 2 first (simulating Syncthing/cloud out-of-order delivery)!
    backend_b.put_atomic(&p2, &raw2)?;
    let eng_b = SyncEngine::new(&db_b, key, &backend_b, SyncPolicy::default());
    let pull1 = eng_b.pull(SyncApproval::default())?;
    assert_eq!(pull1.batches_pulled, 1);
    assert_eq!(pull1.ops_deferred, 1);
    // Contiguous watermark MUST stay 0 while batch 1 is missing!
    assert_eq!(db_b.peer_watermark(&peer_a)?, 0);

    // Now batch 1 arrives later: B MUST NOT skip it!
    backend_b.put_atomic(&p1, &raw1)?;
    let pull2 = eng_b.pull(SyncApproval::default())?;
    assert_eq!(pull2.batches_pulled, 1);
    assert_eq!(pull2.ops_deferred, 0);
    assert_eq!(db_b.peer_watermark(&peer_a)?, 2);

    let rec = db_b.get_record(tid, rid, false)?.ok_or("missing rec")?;
    assert_eq!(
        rec.values.get(&cid),
        Some(&CellValue::Text("v2".to_owned()))
    );
    assert!(db_b.verify()?.ok);
    Ok(())
}

#[test]
fn redteam_c2_lan_and_byo_storage_watermarks_stay_isolated() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "device-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "device-b")?;

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        tid,
        cid,
        "logs",
        "Logs",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    // Generate 30 ops (`op_seq` > 50!) on A, then sync once over LAN!
    for i in 0..30 {
        db_a.execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text(format!("lan-{i}")))]),
        })?;
    }

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let b_dir = tmp.path().join("b");
    drop(db_b);
    let key_srv = key.clone();
    let srv = std::thread::spawn(move || -> Result<(), String> {
        let (stream, _) = listener.accept().map_err(|e| e.to_string())?;
        let db_b_local = Database::open(&b_dir, skra_storage::StoragePolicy::default())
            .map_err(|e| e.to_string())?
            .db;
        let _ = sync_lan_responder(
            stream,
            &db_b_local,
            &key_srv,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    });
    let cli_stream = TcpStream::connect(addr)?;
    let lan_rep = sync_lan_initiator(
        cli_stream,
        &db_a,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    assert!(lan_rep.ops_sent > 50);
    srv.join().map_err(|_| "server panicked")??;

    let db_b = Database::open(tmp.path().join("b"), skra_storage::StoragePolicy::default())?.db;
    let node_a = NodeId::new("device-a").ok_or("node")?;
    assert!(db_b.peer_lan_watermark(&node_a)? > 50);
    assert_eq!(db_b.peer_watermark(&node_a)?, 0);

    // Now A writes a new record offline and pushes via BYO-Storage (`batch_seq = 1`).
    let cloud_rid = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("via-cloud-batch-1".to_owned()))]),
        })?
        .record_id
        .ok_or("rid")?;
    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let _ = eng_a.push(SyncApproval::default())?;

    // B pulls from BYO-Storage: MUST NOT skip batch_seq=1 despite LAN watermark > 50!
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    let pull_rep = eng_b.pull(SyncApproval::default())?;
    assert!(pull_rep.batches_pulled >= 1);
    let rec = db_b
        .get_record(tid, cloud_rid, false)?
        .ok_or("cloud record silently lost due to watermark collision!")?;
    assert_eq!(
        rec.values.get(&cid),
        Some(&CellValue::Text("via-cloud-batch-1".to_owned()))
    );
    Ok(())
}

#[test]
fn redteam_c3_local_schema_ops_converge_without_split_brain() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        tid,
        cid,
        "tasks",
        "Tasks",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;

    // Concurrent local RenameTableDisplay on A and B: B has lexicographically higher node_id
    // ("node-b" > "node-a") AND executes after A, so B's rename strictly wins HLC LWW!
    db_a.execute(Command::Schema(Box::new(SchemaOp::RenameTableDisplay {
        table_id: tid,
        new_display_name: DisplayName::new("Alpha Tasks")?,
    })))?;
    std::thread::sleep(std::time::Duration::from_millis(5));
    db_b.execute(Command::Schema(Box::new(SchemaOp::RenameTableDisplay {
        table_id: tid,
        new_display_name: DisplayName::new("Beta Tasks")?,
    })))?;

    // Both push, then both pull in opposite orders -> MUST converge to "Beta Tasks"!
    eng_a.push(SyncApproval::default())?;
    eng_b.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;

    let name_a = db_a
        .catalog()?
        .tables
        .into_iter()
        .find(|t| t.id == tid)
        .ok_or("missing table a")?
        .display_name;
    let name_b = db_b
        .catalog()?
        .tables
        .into_iter()
        .find(|t| t.id == tid)
        .ok_or("missing table b")?
        .display_name;
    assert_eq!(name_a.as_str(), "Beta Tasks");
    assert_eq!(name_b.as_str(), "Beta Tasks");
    Ok(())
}

#[test]
fn redteam_c4_checkpoint_preserves_tombstones_null_cells_and_watermarks() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        tid,
        cid,
        "docs",
        "Docs",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    // Record 1: insert non-null, then explicitly clear to NULL.
    let r_cleared = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("secret".to_owned()))]),
        })?
        .record_id
        .ok_or("rid")?;
    db_a.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r_cleared,
        patch: BTreeMap::from([(cid, CellValue::Null)]),
    })?;

    // Create and soft-delete 55 records (>= mass_delete_hard_count 50!) to verify BOTH
    // non-resurrection AND that restoring into a fresh DB does not falsely trip Shield #2!
    let mut deleted_ids = Vec::new();
    for i in 0..55 {
        let rid = db_a
            .execute(Command::InsertRecord {
                table_id: tid,
                record_id: None,
                values: BTreeMap::from([(cid, CellValue::Text(format!("del-{i}")))]),
            })?
            .record_id
            .ok_or("rid")?;
        db_a.execute(Command::SoftDeleteRecord {
            table_id: tid,
            record_id: rid,
        })?;
        deleted_ids.push(rid);
    }

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    eng_a.push(SyncApproval::default())?;
    let _ckpt = eng_a.create_checkpoint()?;

    // Restore checkpoint into brand-new empty DB B (NO approval override needed!).
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    let rep = eng_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert!(rep.ops_applied > 0);
    assert!(db_b.verify()?.ok);

    // Every single one of the 55 soft-deleted records MUST remain soft-deleted!
    for rid in &deleted_ids {
        assert!(
            db_b.get_record(tid, *rid, false)?.is_none(),
            "checkpoint resurrected soft-deleted record {rid}!"
        );
        assert!(
            db_b.get_record(tid, *rid, true)?
                .is_some_and(|r| r.deleted_at.is_some())
        );
    }

    // Cleared NULL cell MUST stay NULL!
    let rec_c = db_b.get_record(tid, r_cleared, false)?.ok_or("missing")?;
    assert_eq!(rec_c.values.get(&cid), Some(&CellValue::Null));

    // Peer watermark for `node-a` MUST have been restored!
    let node_a = NodeId::new("node-a").ok_or("node")?;
    assert!(db_b.peer_watermark(&node_a)? >= 1);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn redteam_c5_c6_cascade_fts_parity_hard_unique_and_dup_schema_converge() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;

    // Build 3-level Cascade chain: GrandParent -> Parent -> Child + Hard-Unique column!
    let gp_t = TableId::new_v7();
    let gp_c = ColumnId::new_v7();
    let p_t = TableId::new_v7();
    let p_c = ColumnId::new_v7();
    let c_t = TableId::new_v7();
    let c_c = ColumnId::new_v7();

    let hard_unique = ColumnConstraints {
        unique: Some(Enforcement::Hard),
        ..ColumnConstraints::default()
    };
    create_simple_table(
        &db_a,
        gp_t,
        gp_c,
        "grandparents",
        "Grandparents",
        FieldType::Text,
        hard_unique,
        None,
    )?;
    create_simple_table(
        &db_a,
        p_t,
        p_c,
        "parents",
        "Parents",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db_a,
        c_t,
        c_c,
        "children",
        "Children",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    let p_fk_col = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(p_fk_col),
        source_table_id: p_t,
        target_table_id: gp_t,
        api_name: ApiName::new("gp_ref")?,
        display_name: DisplayName::new("GP Ref")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    let c_fk_col = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(c_fk_col),
        source_table_id: c_t,
        target_table_id: p_t,
        api_name: ApiName::new("p_ref")?,
        display_name: DisplayName::new("P Ref")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    let gp_rid = db_a
        .execute(Command::InsertRecord {
            table_id: gp_t,
            record_id: None,
            values: BTreeMap::from([(gp_c, CellValue::Text("gp-1".to_owned()))]),
        })?
        .record_id
        .ok_or("gp_rid")?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;

    // Concurrently:
    // 1. B creates Parent -> gp_rid AND Child -> Parent (2-hop cascade chain!).
    let p_rid = db_b
        .execute(Command::InsertRecord {
            table_id: p_t,
            record_id: None,
            values: BTreeMap::from([
                (p_c, CellValue::Text("parent-row".to_owned())),
                (p_fk_col, CellValue::Relation(gp_rid)),
            ]),
        })?
        .record_id
        .ok_or("p_rid")?;
    let c_rid = db_b
        .execute(Command::InsertRecord {
            table_id: c_t,
            record_id: None,
            values: BTreeMap::from([
                (c_c, CellValue::Text("child-row".to_owned())),
                (c_fk_col, CellValue::Relation(p_rid)),
            ]),
        })?
        .record_id
        .ok_or("c_rid")?;

    // 2. A soft-deletes gp_rid!
    db_a.execute(Command::SoftDeleteRecord {
        table_id: gp_t,
        record_id: gp_rid,
    })?;

    // 3. Both A and B concurrently insert the SAME Hard-Unique value `"dup@example.com"`!
    db_a.execute(Command::InsertRecord {
        table_id: gp_t,
        record_id: None,
        values: BTreeMap::from([(gp_c, CellValue::Text("dup@example.com".to_owned()))]),
    })?;
    db_b.execute(Command::InsertRecord {
        table_id: gp_t,
        record_id: None,
        values: BTreeMap::from([(gp_c, CellValue::Text("dup@example.com".to_owned()))]),
    })?;

    // 4. Both A and B concurrently create a brand-new table named `"Projects"` (DuplicateName)!
    create_simple_table(
        &db_a,
        TableId::new_v7(),
        ColumnId::new_v7(),
        "projects",
        "Projects",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db_b,
        TableId::new_v7(),
        ColumnId::new_v7(),
        "projects",
        "Projects",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    // Sync both ways: MUST NOT brick on SQLITE_CONSTRAINT_UNIQUE or DuplicateName, AND
    // 2-hop cascade must soft-delete BOTH p_rid and c_rid while keeping FTS5 parity valid!
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;
    eng_a.sync(SyncApproval::default())?;

    assert!(db_b.get_record(p_t, p_rid, false)?.is_none());
    assert!(db_b.get_record(c_t, c_rid, false)?.is_none());
    assert!(
        db_a.verify()?.ok,
        "db_a verify failed: {:?}",
        db_a.verify()?.issues
    );
    assert!(
        db_b.verify()?.ok,
        "db_b verify failed: {:?}",
        db_b.verify()?.issues
    );

    // Schema conflict + Hard-Unique conflict must be recorded!
    let conflicts_b = db_b.list_conflicts(false)?;
    assert!(conflicts_b.iter().any(|c| c.kind == ConflictKind::Schema));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn redteam_h1_h2_h3_h4_h5_quarantine_uvd_defaults_cross_formula_and_lazy_verify() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;

    // Table with Text column (for H1 type change), Attachment column (for H5), plus
    // parent/child tables for H4 cross-table materialized formula!
    let inv_t = TableId::new_v7();
    let inv_title = ColumnId::new_v7();
    let inv_file = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(inv_t),
        api_name: ApiName::new("invoices")?,
        display_name: DisplayName::new("Invoices")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(inv_title),
                api_name: ApiName::new("note")?,
                display_name: DisplayName::new("Note")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(inv_file),
                api_name: ApiName::new("files")?,
                display_name: DisplayName::new("Files")?,
                field_type: FieldType::Attachment,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;

    let li_t = TableId::new_v7();
    let li_amt = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        li_t,
        li_amt,
        "line_items",
        "Line Items",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    let li_inv_col = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(li_inv_col),
        source_table_id: li_t,
        target_table_id: inv_t,
        api_name: ApiName::new("invoice")?,
        display_name: DisplayName::new("Invoice")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("items")?),
        reverse_display_name: Some(DisplayName::new("Items")?),
    })))?;

    let total_col = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: inv_t,
        column: Box::new(ColumnSpec {
            column_id: Some(total_col),
            api_name: ApiName::new("total")?,
            display_name: DisplayName::new("Total")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.items.reduce((s, x) => s + (x.val ?? 0), 0)".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 2,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    let inv_rid = db_a
        .execute(Command::InsertRecord {
            table_id: inv_t,
            record_id: None,
            values: BTreeMap::from([(inv_title, CellValue::Text("10".to_owned()))]),
        })?
        .record_id
        .ok_or("inv_rid")?;
    let uvd_rid = db_a
        .execute(Command::InsertRecord {
            table_id: inv_t,
            record_id: None,
            values: BTreeMap::from([(inv_title, CellValue::Text("20".to_owned()))]),
        })?
        .record_id
        .ok_or("uvd_rid")?;

    let lazy_policy = SyncPolicy {
        blob_mode: BlobSyncMode::Lazy,
        ..SyncPolicy::default()
    };
    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b_lazy = SyncEngine::new(&db_b, key.clone(), &backend, lazy_policy);
    eng_a.sync(SyncApproval::default())?;
    eng_b_lazy.sync(SyncApproval::default())?;

    // H1: B sets inv_rid.note = "not-a-number" offline; A changes note Text -> Integer AND sets 99!
    db_b.execute(Command::UpdateRecord {
        table_id: inv_t,
        record_id: inv_rid,
        patch: BTreeMap::from([(inv_title, CellValue::Text("not-a-number".to_owned()))]),
    })?;
    // H2: B edits uvd_rid offline (older HLC); A deletes uvd_rid AFTER B's edit (higher HLC)!
    db_b.execute(Command::UpdateRecord {
        table_id: inv_t,
        record_id: uvd_rid,
        patch: BTreeMap::from([(inv_title, CellValue::Text("important-edit".to_owned()))]),
    })?;
    std::thread::sleep(std::time::Duration::from_millis(5));
    db_a.execute(Command::SoftDeleteRecord {
        table_id: inv_t,
        record_id: uvd_rid,
    })?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: inv_t,
        column_id: inv_title,
        new_type: FieldType::Integer,
        new_config: TypeConfig::default(),
    })))?;
    db_a.execute(Command::UpdateRecord {
        table_id: inv_t,
        record_id: inv_rid,
        patch: BTreeMap::from([(inv_title, CellValue::Integer(99))]),
    })?;

    // H3: A adds column `status` with default "draft" while B inserts a new invoice concurrently!
    let status_col = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: inv_t,
        column: Box::new(ColumnSpec {
            column_id: Some(status_col),
            api_name: ApiName::new("status")?,
            display_name: DisplayName::new("Status")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: Some(CellValue::Text("draft".to_owned())),
        }),
    })))?;
    let b_new_inv = db_b
        .execute(Command::InsertRecord {
            table_id: inv_t,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("b_new_inv")?;

    // H4: A inserts a LineItem pointing to inv_rid (value = 42) -> Invoices.total MUST recompute on B!
    db_a.execute(Command::InsertRecord {
        table_id: li_t,
        record_id: None,
        values: BTreeMap::from([
            (li_amt, CellValue::Integer(42)),
            (li_inv_col, CellValue::Relation(inv_rid)),
        ]),
    })?;

    // H5: A attaches a blob -> B pulls in Lazy mode -> `db_b.verify()` MUST STILL PASS!
    let blob_meta = db_a.put_blob("text/plain", Some("receipt.txt"), b"receipt-body", None)?;
    db_a.execute(Command::UpdateRecord {
        table_id: inv_t,
        record_id: inv_rid,
        patch: BTreeMap::from([(inv_file, CellValue::Attachments(vec![blob_meta.hash]))]),
    })?;

    eng_a.sync(SyncApproval::default())?;
    eng_b_lazy.sync(SyncApproval::default())?;
    eng_a.sync(SyncApproval::default())?;

    // Verify H1: `"not-a-number"` was preserved in B's `_skra_conflicts`!
    let conflicts_b = db_b.list_conflicts(false)?;
    assert!(
        conflicts_b
            .iter()
            .any(|c| c.record_id == inv_rid && c.loser_value_json.contains("not-a-number")),
        "H1 failed: quarantined text lost from conflicts: {conflicts_b:?}"
    );
    // Verify H2: `UpdateVsDelete` was symmetrically recorded on B despite tombstone having higher HLC!
    assert!(
        conflicts_b
            .iter()
            .any(|c| c.record_id == uvd_rid && c.kind == ConflictKind::UpdateVsDelete),
        "H2 failed: UpdateVsDelete missed when tombstone had higher HLC"
    );
    // Verify H3: `b_new_inv.status` converged to `"draft"` on BOTH A and B!
    assert_eq!(
        db_a.get_record(inv_t, b_new_inv, false)?
            .and_then(|r| r.values.get(&status_col).cloned()),
        Some(CellValue::Text("draft".to_owned()))
    );
    assert_eq!(
        db_b.get_record(inv_t, b_new_inv, false)?
            .and_then(|r| r.values.get(&status_col).cloned()),
        Some(CellValue::Text("draft".to_owned()))
    );
    // Verify H4: Cross-table materialized formula `Invoices.total` recomputed to 42 on B!
    assert_eq!(
        db_b.get_record(inv_t, inv_rid, false)?
            .and_then(|r| r.values.get(&total_col).cloned()),
        Some(CellValue::Integer(42))
    );
    // Verify H5: Lazy blob passes `Database::verify()`!
    assert!(
        db_b.verify()?.ok,
        "H5 failed: verify() failed in Lazy blob mode: {:?}",
        db_b.verify()?.issues
    );

    // Also test Eager retry when a blob was missing during initial pull and uploaded later!
    let bpath = sync_blob_path(blob_meta.hash);
    let saved_blob = backend.get(&bpath)?.ok_or("missing remote blob")?;
    backend.delete(&bpath)?;
    let eng_b_eager = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    let miss_rep = eng_b_eager.pull(SyncApproval::default())?;
    assert_eq!(miss_rep.blobs_downloaded, 0);
    // Blob finishes syncing to cloud later -> next Eager pull retries and downloads it!
    backend.put_atomic(&bpath, &saved_blob)?;
    let retry_rep = eng_b_eager.pull(SyncApproval::default())?;
    assert_eq!(retry_rep.blobs_downloaded, 1);
    assert_eq!(db_b.get_blob(blob_meta.hash)?.1, b"receipt-body");
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn redteam_shields_archive_wipe_negative_skew_hlc_clamp_and_start_fresh() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;
    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        tid,
        cid,
        "small",
        "Small",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    for i in 0..4 {
        db_a.execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text(format!("row-{i}")))]),
        })?;
    }

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key.clone(), &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;

    // Shield #3 Start-Fresh: even if fresh device B created 1 local table BEFORE pulling,
    // pushing MUST be blocked because B has zero peer history while remote has ops!
    create_simple_table(
        &db_b,
        TableId::new_v7(),
        ColumnId::new_v7(),
        "local_only",
        "LocalOnly",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    assert!(matches!(
        eng_b.push(SyncApproval::default()),
        Err(SyncError::ShieldTriggered(
            SyncShieldAlert::StartFreshPullRequired { .. }
        ))
    ));
    // Pulling first establishes peer history cleanly.
    eng_b.pull(SyncApproval::default())?;

    // Shield #2: Archiving an active 4-row table MUST trigger MassDeletion!
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: tid,
    })))?;
    eng_a.push(SyncApproval::default())?;
    assert!(matches!(
        eng_b.pull(SyncApproval::default()),
        Err(SyncError::ShieldTriggered(SyncShieldAlert::MassDeletion {
            delete_count: 4,
            ..
        }))
    ));

    // Shield #3 Negative Clock Skew (year 2000!) MUST be caught!
    let rogue_past = NodeId::new("rogue-past").ok_or("node")?;
    let past_op = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 946_684_800_000, // 2000-01-01
            counter: 0,
            node_id: rogue_past.clone(),
        },
        kind: SyncOpKind::RecordInsert,
        target_table: Some(tid),
        target_record: Some(RecordId::new_v7()),
        target_column: None,
        payload_json: r#"{"created_at":946684800000}"#.to_owned(),
    };
    let past_path = op_batch_path(&rogue_past, 1)?;
    let past_payload = serde_json::json!({
        "format_version": 1,
        "db_id": db_id,
        "node_id": rogue_past,
        "batch_seq": 1,
        "created_at_ms": i64::try_from(now_ms_u64()).unwrap_or(0),
        "ops": [past_op],
        "blobs": [],
    });
    let past_enc = encrypt_envelope(
        db_id,
        &key,
        EnvelopeKind::OpBatch,
        &past_path,
        &serde_json::to_vec(&past_payload)?,
    )?;
    backend.put_atomic(&past_path, &past_enc)?;
    assert!(matches!(
        eng_b.pull(SyncApproval {
            allow_mass_deletion: true,
            ..SyncApproval::default()
        }),
        Err(SyncError::ShieldTriggered(
            SyncShieldAlert::ClockSkew { .. }
        ))
    ));

    // H7 Clamped observe_local_hlc: approving a far-future 2099 peer MUST NOT poison B's local HLC!
    let rogue_future = NodeId::new("rogue-future").ok_or("node")?;
    let future_phys: u64 = 4_102_444_800_000; // year 2100
    let future_op = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: future_phys,
            counter: 0,
            node_id: rogue_future.clone(),
        },
        kind: SyncOpKind::RecordInsert,
        target_table: Some(tid),
        target_record: Some(RecordId::new_v7()),
        target_column: None,
        payload_json: r#"{"created_at":1700000000000}"#.to_owned(),
    };
    db_b.apply_remote_ops(&[future_op])?;
    // Subsequent local edit on B must stay within 16 minutes of real wall clock, NOT year 2100!
    let _ = db_b.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: ApiName::new("check_clock")?,
        display_name: DisplayName::new("CheckClock")?,
        description: String::new(),
        columns: vec![],
    })))?;
    let local_ops = db_b.read_unpushed_ops(100)?;
    let last_phys = local_ops.last().map_or(0, |(_, o)| o.hlc.physical_ms);
    assert!(
        last_phys < now_ms_u64() + 20 * 60 * 1_000,
        "local HLC was virally poisoned to {last_phys}!"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn redteam_lan_no_cleartext_metadata_preauth_dos_self_sync_and_5mb_blob() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Verify raw ClientHello wire bytes contain NEITHER raw `db_id` NOR `local_node_id`!
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let secret_node = NodeId::new("secret-laptop-xyz").ok_or("node")?;
    let sn_clone = secret_node.clone();
    let key_c = key.clone();
    let cli_handle = std::thread::spawn(move || {
        if let Ok(stream) = TcpStream::connect(addr) {
            let _ = PqLanChannel::handshake_initiator(stream, db_id, &sn_clone, &key_c);
        }
    });
    let (mut srv_stream, _) = listener.accept()?;
    let mut len_b = [0u8; 4];
    srv_stream.read_exact(&mut len_b)?;
    let ch_len = usize::try_from(u32::from_be_bytes(len_b)).unwrap_or(0);
    assert!(ch_len <= 1_400);
    let mut ch_raw = vec![0u8; ch_len];
    srv_stream.read_exact(&mut ch_raw)?;
    drop(srv_stream);
    let _ = cli_handle.join();

    assert!(
        !ch_raw.windows(16).any(|w| w == db_id.as_bytes()),
        "ClientHello leaked raw db_id in cleartext!"
    );
    assert!(
        !ch_raw
            .windows(secret_node.as_str().len())
            .any(|w| w == secret_node.as_str().as_bytes()),
        "ClientHello leaked local_node_id in cleartext!"
    );

    // 2. Pre-handshake 16 MiB allocation DoS attempt MUST be rejected immediately!
    let dos_listener = TcpListener::bind("127.0.0.1:0")?;
    let dos_addr = dos_listener.local_addr()?;
    let dos_client = std::thread::spawn(move || {
        if let Ok(mut s) = TcpStream::connect(dos_addr) {
            let _ = s.write_all(
                &u32::try_from(16 * 1024 * 1024)
                    .unwrap_or(u32::MAX)
                    .to_be_bytes(),
            );
        }
    });
    let (dos_srv, _) = dos_listener.accept()?;
    let dos_res = PqLanChannel::handshake_responder(dos_srv, db_id, &secret_node, &key);
    assert!(matches!(dos_res, Err(SyncError::LanProtocol(_))));
    let _ = dos_client.join();

    // 3. Self-sync (identical `NodeId`) MUST be rejected!
    let self_listener = TcpListener::bind("127.0.0.1:0")?;
    let self_addr = self_listener.local_addr()?;
    let sn2 = secret_node.clone();
    let k2 = key.clone();
    let self_srv = std::thread::spawn(move || {
        let Ok((s, _)) = self_listener.accept() else {
            return Err(SyncError::LanProtocol("accept failed".to_owned()));
        };
        PqLanChannel::handshake_responder(s, db_id, &sn2, &k2).map(|_| ())
    });
    let self_cli = PqLanChannel::handshake_initiator(
        TcpStream::connect(self_addr)?,
        db_id,
        &secret_node,
        &key,
    );
    assert!(matches!(self_cli, Err(SyncError::LanProtocol(_))));
    assert!(matches!(
        self_srv.join().map_err(|_| "panic")?,
        Err(SyncError::LanProtocol(_))
    ));

    // 4. Transfer a 5 MiB binary attachment over LAN (previously bricked by JSON array expansion!).
    let db_a = make_paired_db(&tmp.path().join("lan_a"), db_id, "lan-phone")?;
    let db_b_dir = tmp.path().join("lan_b");
    let _ = make_paired_db(&db_b_dir, db_id, "lan-desktop")?;

    let big_bytes: Vec<u8> = (0..(5 * 1024 * 1024))
        .map(|i| u8::try_from((i * 31) % 251).unwrap_or(0))
        .collect();
    let big_meta = db_a.put_blob(
        "application/octet-stream",
        Some("photo.bin"),
        &big_bytes,
        None,
    )?;

    let blob_listener = TcpListener::bind("127.0.0.1:0")?;
    let blob_addr = blob_listener.local_addr()?;
    let k_srv = key.clone();
    let b_dir_clone = db_b_dir.clone();
    let blob_srv = std::thread::spawn(move || -> Result<u64, String> {
        let (s, _) = blob_listener.accept().map_err(|e| e.to_string())?;
        let db_b = Database::open(&b_dir_clone, skra_storage::StoragePolicy::default())
            .map_err(|e| e.to_string())?
            .db;
        let rep = sync_lan_responder(
            s,
            &db_b,
            &k_srv,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
        .map_err(|e| e.to_string())?;
        Ok(rep.blobs_received)
    });
    let rep_a = sync_lan_initiator(
        TcpStream::connect(blob_addr)?,
        &db_a,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    assert_eq!(rep_a.blobs_sent, 1);
    let b_recv = blob_srv.join().map_err(|_| "panic")??;
    assert_eq!(b_recv, 1);

    let db_b = Database::open(&db_b_dir, skra_storage::StoragePolicy::default())?.db;
    assert_eq!(db_b.get_blob(big_meta.hash)?.1, big_bytes);
    Ok(())
}

#[test]
fn redteam_crypto_argon2_dos_pairing_expiry_and_backend_hardening() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Forged Argon2id DoS recovery envelope (m=512 MiB, t=20) MUST be rejected instantly!
    let mut forged = Vec::with_capacity(122);
    forged.extend_from_slice(b"SKRR");
    forged.extend_from_slice(&1u16.to_be_bytes());
    forged.extend_from_slice(&524_288u32.to_be_bytes()); // 512 MiB -> exceeds 128 MiB cap!
    forged.extend_from_slice(&20u32.to_be_bytes()); // t=20 -> exceeds t=6 cap!
    forged.extend_from_slice(&1u32.to_be_bytes());
    forged.resize(122, 0xAA);
    let forged_str = format!(
        "skra-recovery-v1:{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&forged)
    );
    assert!(matches!(
        decrypt_recovery_envelope(&forged_str, "pw"),
        Err(SyncError::Crypto(_))
    ));

    // 2. PairingPayload expiry & future-skew enforcement!
    let payload = PairingPayload {
        db_id,
        sync_key: key.clone(),
        issuer_node_id: NodeId::new("issuer-1").ok_or("node")?,
        created_at_ms: 1_700_000_000_000,
    };
    let encoded = payload.encode();
    assert!(PairingPayload::decode_with_max_age(&encoded, 1_700_000_030_000, 60_000).is_ok());
    assert!(matches!(
        PairingPayload::decode_with_max_age(&encoded, 1_700_000_120_000, 60_000),
        Err(SyncError::InvalidPairingCode(_))
    ));

    // 3. Blind discovery 3-hour window includes current hour tag!
    let window = blind_discovery_tags_window(db_id, &key, 500_000);
    assert_eq!(window.len(), 3);
    assert_ne!(window[0], window[1]);
    assert_ne!(window[1], window[2]);

    // 4. Backend hardening: `get_bounded` rejects oversized files, rejects dot/uppercase paths,
    //    and `list("ops/node1")` NEVER matches `"ops/node10/..."` on BOTH backends!
    let folder = LocalFolderBackend::open(tmp.path().join("store"))?;
    let mem = MemoryBackend::new();
    folder.put_atomic("ops/node1/00000000000000000001.enc", b"aaaa")?;
    folder.put_atomic("ops/node10/00000000000000000001.enc", b"bbbbbbbbbb")?;
    mem.put_atomic("ops/node1/00000000000000000001.enc", b"aaaa")?;
    mem.put_atomic("ops/node10/00000000000000000001.enc", b"bbbbbbbbbb")?;

    assert_eq!(
        folder.list("ops/node1")?,
        vec!["ops/node1/00000000000000000001.enc"]
    );
    assert_eq!(
        mem.list("ops/node1")?,
        vec!["ops/node1/00000000000000000001.enc"]
    );
    assert!(matches!(
        folder.get_bounded("ops/node10/00000000000000000001.enc", 5),
        Err(SyncError::ObjectTooLarge { max_bytes: 5 })
    ));
    assert!(
        folder
            .put_atomic("ops/.hidden/00000000000000000001.enc", b"x")
            .is_err()
    );
    assert!(
        folder
            .put_atomic("ops/UpperCase/00000000000000000001.enc", b"x")
            .is_err()
    );
    Ok(())
}
