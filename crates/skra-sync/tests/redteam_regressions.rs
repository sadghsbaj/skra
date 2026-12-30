//! Dedicated M3 Red-Team regression suite proving every verified CRITICAL, HIGH, and MEDIUM
//! finding from the parallel Crypto/LAN + CRDT/Storage audits stays fixed permanently.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;

use skra_model::{
    ApiName, BlobHash, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, ConflictId,
    ConflictKind, DatabaseId, DisplayName, Enforcement, FieldType, FormulaConfig,
    FormulaResultType, HlcTimestamp, IssueSeverity, NodeId, OnDeletePolicy, OpId, RecordId,
    RelationId, RelationKind, SchemaOp, SyncOp, SyncOpKind, SyncShieldAlert, TableId, TypeConfig,
};
use skra_storage::{ConflictResolution, CreateConfig, Database, StorageError};
use skra_sync::{
    BlobSyncMode, EnvelopeKind, LocalFolderBackend, MemoryBackend, PairingPayload, PqLanChannel,
    SyncApproval, SyncBackend, SyncEngine, SyncError, SyncKey, SyncPolicy,
    blind_discovery_tags_window, checkpoint_path, decrypt_recovery_envelope, encrypt_envelope,
    op_batch_path, sync_blob_path, sync_lan_initiator, sync_lan_responder,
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

fn advance_wall_ms() {
    let start = now_ms_u64();
    while now_ms_u64() <= start {
        std::thread::yield_now();
    }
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
    advance_wall_ms();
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
    advance_wall_ms();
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

#[test]
#[allow(clippy::too_many_lines)]
fn audit001_f002_clock_skew_allows_legit_offline_catches_future_past_and_live_lan() -> TestResult {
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
        "notes",
        "Notes",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key.clone(), &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;

    // 1. Legitimate 2-hour-old offline edit MUST SUCCEED without `allow_clock_skew`!
    let now = now_ms_u64();
    let two_hours_ago = now.saturating_sub(2 * 3_600 * 1_000);
    let offline_node = NodeId::new("offline-laptop").ok_or("node")?;
    let offline_rid = RecordId::new_v7();
    let offline_ops = vec![
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: two_hours_ago,
                counter: 0,
                node_id: offline_node.clone(),
            },
            kind: SyncOpKind::RecordInsert,
            target_table: Some(tid),
            target_record: Some(offline_rid),
            target_column: None,
            payload_json: format!(r#"{{"created_at":{two_hours_ago}}}"#),
        },
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: two_hours_ago,
                counter: 1,
                node_id: offline_node.clone(),
            },
            kind: SyncOpKind::CellSet,
            target_table: Some(tid),
            target_record: Some(offline_rid),
            target_column: Some(cid),
            payload_json: serde_json::to_string(&CellValue::Text("2h offline edit".to_owned()))?,
        },
    ];
    let offline_path = op_batch_path(&offline_node, 1)?;
    let offline_payload = serde_json::json!({
        "format_version": 1,
        "db_id": db_id,
        "node_id": offline_node,
        "batch_seq": 1,
        "created_at_ms": i64::try_from(two_hours_ago).unwrap_or(0),
        "ops": offline_ops,
        "blobs": [],
    });
    let offline_enc = encrypt_envelope(
        db_id,
        &key,
        EnvelopeKind::OpBatch,
        &offline_path,
        &serde_json::to_vec(&offline_payload)?,
    )?;
    backend.put_atomic(&offline_path, &offline_enc)?;
    let pull_rep = eng_b.pull(SyncApproval::default())?;
    assert_eq!(pull_rep.ops_applied, 2);
    assert_eq!(
        db_b.get_record(tid, offline_rid, false)?
            .and_then(|r| r.values.get(&cid).cloned()),
        Some(CellValue::Text("2h offline edit".to_owned()))
    );

    // 2. Legitimate 7-day-old checkpoint restore MUST SUCCEED without `allow_clock_skew`!
    let seven_days_ago = now.saturating_sub(7 * 86_400 * 1_000);
    let mut ckpt_ops = db_b.export_checkpoint_ops()?;
    for op in &mut ckpt_ops {
        if op.hlc.physical_ms > 0 {
            op.hlc.physical_ms = seven_days_ago;
        }
    }
    let ckpt_id = format!("ckpt-{seven_days_ago:016}-old");
    let ckpt_path = checkpoint_path(&ckpt_id)?;
    let ckpt_payload = serde_json::json!({
        "format_version": 1,
        "db_id": db_id,
        "checkpoint_id": ckpt_id,
        "created_at_ms": i64::try_from(seven_days_ago).unwrap_or(0),
        "creator_node_id": "node-b",
        "peer_watermarks": {},
        "ops": ckpt_ops,
        "blobs": [],
        "schema_hlcs": [],
    });
    let ckpt_enc = encrypt_envelope(
        db_id,
        &key,
        EnvelopeKind::Checkpoint,
        &ckpt_path,
        &serde_json::to_vec(&ckpt_payload)?,
    )?;
    let ckpt_backend = MemoryBackend::new();
    ckpt_backend.put_atomic(&ckpt_path, &ckpt_enc)?;
    let db_c = make_paired_db(&tmp.path().join("c"), db_id, "node-c")?;
    let eng_c = SyncEngine::new(&db_c, key.clone(), &ckpt_backend, SyncPolicy::default());
    let ckpt_rep = eng_c.restore_latest_checkpoint(SyncApproval::default())?;
    assert!(ckpt_rep.ops_applied > 0);

    // 3. Future +1h skew AND year-2000 implausible-past skew MUST be caught!
    let future_node = NodeId::new("future-peer").ok_or("node")?;
    let future_ts = now.saturating_add(3_600 * 1_000);
    let future_op = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: future_ts,
            counter: 0,
            node_id: future_node.clone(),
        },
        kind: SyncOpKind::RecordInsert,
        target_table: Some(tid),
        target_record: Some(RecordId::new_v7()),
        target_column: None,
        payload_json: format!(r#"{{"created_at":{future_ts}}}"#),
    };
    let future_path = op_batch_path(&future_node, 1)?;
    let future_payload = serde_json::json!({
        "format_version": 1,
        "db_id": db_id,
        "node_id": future_node,
        "batch_seq": 1,
        "created_at_ms": i64::try_from(future_ts).unwrap_or(0),
        "ops": [future_op],
        "blobs": [],
    });
    let future_enc = encrypt_envelope(
        db_id,
        &key,
        EnvelopeKind::OpBatch,
        &future_path,
        &serde_json::to_vec(&future_payload)?,
    )?;
    let future_backend = MemoryBackend::new();
    future_backend.put_atomic(&future_path, &future_enc)?;
    let eng_b_fut = SyncEngine::new(&db_b, key.clone(), &future_backend, SyncPolicy::default());
    assert!(matches!(
        eng_b_fut.pull(SyncApproval::default()),
        Err(SyncError::ShieldTriggered(
            SyncShieldAlert::ClockSkew { .. }
        ))
    ));

    let year2000_node = NodeId::new("cmos-reset").ok_or("node")?;
    let year2000_op = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 946_684_800_000,
            counter: 0,
            node_id: year2000_node.clone(),
        },
        kind: SyncOpKind::RecordInsert,
        target_table: Some(tid),
        target_record: Some(RecordId::new_v7()),
        target_column: None,
        payload_json: r#"{"created_at":946684800000}"#.to_owned(),
    };
    let y2k_path = op_batch_path(&year2000_node, 1)?;
    let y2k_payload = serde_json::json!({
        "format_version": 1,
        "db_id": db_id,
        "node_id": year2000_node,
        "batch_seq": 1,
        "created_at_ms": 946_684_800_000i64,
        "ops": [year2000_op],
        "blobs": [],
    });
    let y2k_enc = encrypt_envelope(
        db_id,
        &key,
        EnvelopeKind::OpBatch,
        &y2k_path,
        &serde_json::to_vec(&y2k_payload)?,
    )?;
    let y2k_backend = MemoryBackend::new();
    y2k_backend.put_atomic(&y2k_path, &y2k_enc)?;
    let eng_b_y2k = SyncEngine::new(&db_b, key.clone(), &y2k_backend, SyncPolicy::default());
    assert!(matches!(
        eng_b_y2k.pull(SyncApproval::default()),
        Err(SyncError::ShieldTriggered(
            SyncShieldAlert::ClockSkew { .. }
        ))
    ));

    // 4. Live LAN bidirectional clock-skew check catches BOTH +1h future AND -1h past!
    for skewed_now in [
        now.saturating_add(3_600 * 1_000),
        now.saturating_sub(3_600 * 1_000),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let srv_dir = tmp.path().join("lan_skew_srv");
        if !srv_dir.exists() {
            let _ = make_paired_db(&srv_dir, db_id, "lan-srv")?;
        }
        let srv_key = key.clone();
        let srv = std::thread::spawn(move || -> Result<(), SyncError> {
            let (stream, _) = listener.accept()?;
            let db_srv = Database::open(&srv_dir, skra_storage::StoragePolicy::default())?.db;
            let _ = sync_lan_responder(
                stream,
                &db_srv,
                &srv_key,
                SyncPolicy::default(),
                SyncApproval::default(),
            )?;
            Ok(())
        });

        let cli_node = NodeId::new("lan-skew-cli").ok_or("node")?;
        let mut chan =
            PqLanChannel::handshake_initiator(TcpStream::connect(addr)?, db_id, &cli_node, &key)?;
        let hello = serde_json::json!({
            "known_peer_lan_seq": 0u64,
            "local_blob_hashes": [],
            "has_local_ops": false,
            "blob_mode": "eager",
            "now_ms": skewed_now,
        });
        chan.send_encrypted(&serde_json::to_vec(&hello)?)?;
        let _ = chan.recv_encrypted();
        let srv_res = srv.join().map_err(|_| "panic")?;
        assert!(
            matches!(
                srv_res,
                Err(SyncError::ShieldTriggered(
                    SyncShieldAlert::ClockSkew { .. }
                ))
            ),
            "expected live LAN ClockSkew, got {srv_res:?}"
        );
    }

    Ok(())
}

#[test]
fn audit001_f003_checkpoint_mass_delete_triggers_shield2_and_archive_restore_is_zero() -> TestResult
{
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
        "records",
        "Records",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    let mut rids = Vec::new();
    for i in 0..10 {
        let rid = db_a
            .execute(Command::InsertRecord {
                table_id: tid,
                record_id: None,
                values: BTreeMap::from([(cid, CellValue::Text(format!("r-{i}")))]),
            })?
            .record_id
            .ok_or("rid")?;
        rids.push(rid);
    }

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;
    assert_eq!(db_b.list_active_records(tid)?.len(), 10);

    // Node A soft-deletes ALL 10 rows and publishes a checkpoint (which contains RecordInsert +
    // RecordTombstone for every row). Restoring into NON-EMPTY db_b MUST trip Shield #2!
    for &rid in &rids {
        db_a.execute(Command::SoftDeleteRecord {
            table_id: tid,
            record_id: rid,
        })?;
    }
    let _ckpt_id = eng_a.create_checkpoint()?;
    let err = eng_b.restore_latest_checkpoint(SyncApproval::default());
    assert!(
        matches!(
            err,
            Err(SyncError::ShieldTriggered(SyncShieldAlert::MassDeletion {
                delete_count: 10,
                active_count: 10,
                ..
            }))
        ),
        "checkpoint mass deletion bypassed Shield #2: {err:?}"
    );

    // ArchiveTable followed by RestoreTable in the same batch MUST produce 0 net deletions!
    let now = now_ms_u64();
    let peer = NodeId::new("node-x").ok_or("node")?;
    let archive_then_restore = vec![
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: now + 1,
                counter: 0,
                node_id: peer.clone(),
            },
            kind: SyncOpKind::SchemaOp,
            target_table: Some(tid),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&SchemaOp::ArchiveTable { table_id: tid })?,
        },
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: now + 2,
                counter: 0,
                node_id: peer,
            },
            kind: SyncOpKind::SchemaOp,
            target_table: Some(tid),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&SchemaOp::RestoreTable { table_id: tid })?,
        },
    ];
    let est = db_b.estimate_effective_deletions(&archive_then_restore)?;
    assert!(
        est.is_empty(),
        "Archive+Restore should yield 0 deletions: {est:?}"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit001_f004_symmetric_duplicate_name_converges_identically() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;

    // Explicitly choose `tid_small < tid_large` so we can assert exact canonical winner!
    let tid_small = TableId::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    let tid_large = TableId::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]);

    // Peer A creates larger UUID, Peer B creates smaller UUID with identical `"Projects"`.
    create_simple_table(
        &db_a,
        tid_large,
        ColumnId::new_v7(),
        "projects",
        "Projects",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db_b,
        tid_small,
        ColumnId::new_v7(),
        "projects",
        "Projects",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    let approve_fresh = SyncApproval {
        allow_start_fresh_push: true,
        ..SyncApproval::default()
    };
    eng_a.push(approve_fresh)?;
    eng_b.push(approve_fresh)?;
    eng_a.pull(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    let mut tables_a: Vec<_> = db_a
        .catalog()?
        .tables
        .into_iter()
        .map(|t| {
            (
                t.id,
                t.api_name.as_str().to_owned(),
                t.display_name.as_str().to_owned(),
            )
        })
        .collect();
    let mut tables_b: Vec<_> = db_b
        .catalog()?
        .tables
        .into_iter()
        .map(|t| {
            (
                t.id,
                t.api_name.as_str().to_owned(),
                t.display_name.as_str().to_owned(),
            )
        })
        .collect();
    tables_a.sort_by_key(|(id, _, _)| *id);
    tables_b.sort_by_key(|(id, _, _)| *id);

    assert_eq!(tables_a, tables_b, "DuplicateName peers diverged!");
    assert_eq!(tables_a[0].0, tid_small);
    assert_eq!(tables_a[0].1, "projects");
    assert_eq!(tables_a[0].2, "Projects");
    assert_eq!(tables_a[1].0, tid_large);
    assert_eq!(tables_a[1].1, "projects_000002");
    assert_eq!(tables_a[1].2, "Projects (000002)");

    // Also test concurrent RenameTableDisplay to the exact same name: higher HLC wins!
    db_a.execute(Command::Schema(Box::new(SchemaOp::RenameTableDisplay {
        table_id: tid_large,
        new_display_name: DisplayName::new("Shared Title")?,
    })))?;
    advance_wall_ms();
    db_b.execute(Command::Schema(Box::new(SchemaOp::RenameTableDisplay {
        table_id: tid_small,
        new_display_name: DisplayName::new("Shared Title")?,
    })))?;
    eng_a.push(SyncApproval::default())?;
    eng_b.push(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    let mut disp_a: Vec<_> = db_a
        .catalog()?
        .tables
        .into_iter()
        .map(|t| (t.id, t.display_name.as_str().to_owned()))
        .collect();
    let mut disp_b: Vec<_> = db_b
        .catalog()?
        .tables
        .into_iter()
        .map(|t| (t.id, t.display_name.as_str().to_owned()))
        .collect();
    disp_a.sort_by_key(|(id, _)| *id);
    disp_b.sort_by_key(|(id, _)| *id);
    assert_eq!(disp_a, disp_b);
    assert_eq!(disp_a[0], (tid_small, "Shared Title".to_owned()));
    assert_eq!(disp_a[1], (tid_large, "Shared Title (000002)".to_owned()));
    Ok(())
}

#[test]
fn audit001_f005_concurrent_restore_vs_cellset_hard_unique_converges_identically() -> TestResult {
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
        "users",
        "Users",
        FieldType::Text,
        ColumnConstraints {
            unique: Some(Enforcement::Hard),
            ..ColumnConstraints::default()
        },
        None,
    )?;

    // Row 1 holds "dup@x.com" at t1, then is soft-deleted!
    let r1 = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("dup@x.com".to_owned()))]),
        })?
        .record_id
        .ok_or("r1")?;
    db_a.execute(Command::SoftDeleteRecord {
        table_id: tid,
        record_id: r1,
    })?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;

    // Concurrently:
    // - Node B inserts Row 2 with "dup@x.com" (CellSet HLC is strictly newer than r1's original CellSet!)
    // - Node A restores Row 1 AFTER Row 2's CellSet (Restore HLC > Row 2's CellSet HLC,
    //   but r1's CELL HLC is OLDER than r2's CELL HLC!).
    // Both peers MUST use r1's actual cell HLC -> r2 keeps "dup@x.com" and r1 is quarantined on BOTH!
    let r2 = db_b
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("dup@x.com".to_owned()))]),
        })?
        .record_id
        .ok_or("r2")?;
    advance_wall_ms();
    db_a.execute(Command::RestoreRecord {
        table_id: tid,
        record_id: r1,
    })?;

    eng_a.push(SyncApproval::default())?;
    eng_b.push(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    let a_r1 = db_a.get_record(tid, r1, false)?.ok_or("a_r1")?.values[&cid].clone();
    let b_r1 = db_b.get_record(tid, r1, false)?.ok_or("b_r1")?.values[&cid].clone();
    let a_r2 = db_a.get_record(tid, r2, false)?.ok_or("a_r2")?.values[&cid].clone();
    let b_r2 = db_b.get_record(tid, r2, false)?.ok_or("b_r2")?.values[&cid].clone();

    assert_eq!(
        a_r1, b_r1,
        "r1 diverged across peers on Hard-Unique restore!"
    );
    assert_eq!(
        a_r2, b_r2,
        "r2 diverged across peers on Hard-Unique restore!"
    );
    assert_eq!(a_r2, CellValue::Text("dup@x.com".to_owned()));
    assert_eq!(a_r1, CellValue::Null);
    assert!(db_a.verify()?.ok);
    assert!(db_b.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit001_f006_reconcile_soft_deleted_fk_never_regresses_child_hlc() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let db = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;

    let parent_t = TableId::new_v7();
    let parent_c = ColumnId::new_v7();
    let child_t = TableId::new_v7();
    let child_c = ColumnId::new_v7();
    create_simple_table(
        &db,
        parent_t,
        parent_c,
        "parents",
        "Parents",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db,
        child_t,
        child_c,
        "children",
        "Children",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let fk_col = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(fk_col),
        source_table_id: child_t,
        target_table_id: parent_t,
        api_name: ApiName::new("parent")?,
        display_name: DisplayName::new("Parent")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    let parent_rid = db
        .execute(Command::InsertRecord {
            table_id: parent_t,
            record_id: None,
            values: BTreeMap::from([(parent_c, CellValue::Text("p1".to_owned()))]),
        })?
        .record_id
        .ok_or("parent")?;

    let now = now_ms_u64();
    let node_x = NodeId::new("node-x").ok_or("node")?;
    let node_y = NodeId::new("node-y").ok_or("node")?;
    let child_rid = RecordId::new_v7();

    // Child created at `now + 200`, Parent deleted at `now + 100` (older than child!).
    let batch1 = vec![
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: now + 200,
                counter: 0,
                node_id: node_x.clone(),
            },
            kind: SyncOpKind::RecordInsert,
            target_table: Some(child_t),
            target_record: Some(child_rid),
            target_column: None,
            payload_json: format!(r#"{{"created_at":{now}}}"#),
        },
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: now + 200,
                counter: 1,
                node_id: node_x.clone(),
            },
            kind: SyncOpKind::CellSet,
            target_table: Some(child_t),
            target_record: Some(child_rid),
            target_column: Some(fk_col),
            payload_json: serde_json::to_string(&CellValue::Relation(parent_rid))?,
        },
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: now + 100,
                counter: 0,
                node_id: node_y,
            },
            kind: SyncOpKind::RecordTombstone,
            target_table: Some(parent_t),
            target_record: Some(parent_rid),
            target_column: None,
            payload_json: format!(r#"{{"deleted_at":{}}}"#, now + 100),
        },
    ];
    db.apply_remote_ops(&batch1)?;
    // Child was cascaded to deleted, and its `_skra_record_hlc` MUST stay >= `now + 200`!
    assert!(db.get_record(child_t, child_rid, false)?.is_none());

    // Now an older RecordRestore at `now + 150` arrives: because child's HLC was NOT regressed
    // downward to `now + 100`, the older `now + 150` restore MUST NOT resurrect the child!
    let older_restore = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: now + 150,
            counter: 0,
            node_id: node_x,
        },
        kind: SyncOpKind::RecordRestore,
        target_table: Some(child_t),
        target_record: Some(child_rid),
        target_column: None,
        payload_json: format!(r#"{{"restored_at":{}}}"#, now + 150),
    };
    db.apply_remote_ops(&[older_restore])?;
    assert!(
        db.get_record(child_t, child_rid, false)?.is_none(),
        "reconcile regressed child HLC downward, allowing stale restore to resurrect it!"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit001_f007_skewed_peer_edit_overridden_locally_converges_without_poisoning_meta() -> TestResult
{
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;
    let db_c = make_paired_db(&tmp.path().join("c"), db_id, "node-c")?;

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        tid,
        cid,
        "items",
        "Items",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let rid = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("init".to_owned()))]),
        })?
        .record_id
        .ok_or("rid")?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key.clone(), &backend, SyncPolicy::default());
    let eng_c = SyncEngine::new(&db_c, key.clone(), &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;
    eng_c.sync(SyncApproval::default())?;

    // A skewed peer (+60m future!) edits `rid.val = "skewed"` and is explicitly approved on B.
    let now = now_ms_u64();
    let skewed_phys = now.saturating_add(60 * 60 * 1_000);
    let skewed_node = NodeId::new("skewed-phone").ok_or("node")?;
    let skewed_op = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: skewed_phys,
            counter: 0,
            node_id: skewed_node.clone(),
        },
        kind: SyncOpKind::CellSet,
        target_table: Some(tid),
        target_record: Some(rid),
        target_column: Some(cid),
        payload_json: serde_json::to_string(&CellValue::Text("skewed".to_owned()))?,
    };
    let skew_path = op_batch_path(&skewed_node, 1)?;
    let skew_payload = serde_json::json!({
        "format_version": 1,
        "db_id": db_id,
        "node_id": skewed_node,
        "batch_seq": 1,
        "created_at_ms": i64::try_from(skewed_phys).unwrap_or(0),
        "ops": [skewed_op],
        "blobs": [],
    });
    let skew_enc = encrypt_envelope(
        db_id,
        &key,
        EnvelopeKind::OpBatch,
        &skew_path,
        &serde_json::to_vec(&skew_payload)?,
    )?;
    backend.put_atomic(&skew_path, &skew_enc)?;

    let approve_skew = SyncApproval {
        allow_clock_skew: true,
        ..SyncApproval::default()
    };
    eng_b.pull(approve_skew)?;
    assert_eq!(
        db_b.get_record(tid, rid, false)?.ok_or("b")?.values[&cid],
        CellValue::Text("skewed".to_owned())
    );

    // Now B edits that SAME cell locally (`"fixed-by-b"`) AND edits an UNRELATED row (`"unrelated"`).
    // The edit to `rid` must get a per-op HLC floor strictly above `skewed_phys` so it wins on A and C,
    // while the unrelated op must NOT have a poisoned +60m timestamp!
    db_b.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: rid,
        patch: BTreeMap::from([(cid, CellValue::Text("fixed-by-b".to_owned()))]),
    })?;
    let unrelated_rid = db_b
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("unrelated".to_owned()))]),
        })?
        .record_id
        .ok_or("unrelated")?;

    let unpushed_b = db_b.read_unpushed_ops(100)?;
    let unrelated_phys = unpushed_b
        .iter()
        .find(|(_, o)| o.target_record == Some(unrelated_rid))
        .map_or(0, |(_, o)| o.hlc.physical_ms);
    assert!(
        unrelated_phys < now + 20 * 60 * 1_000,
        "_skra_meta local clock was poisoned to {unrelated_phys}!"
    );

    eng_b.push(approve_skew)?;
    eng_a.pull(approve_skew)?;
    eng_c.pull(approve_skew)?;

    assert_eq!(
        db_a.get_record(tid, rid, false)?.ok_or("a")?.values[&cid],
        CellValue::Text("fixed-by-b".to_owned())
    );
    assert_eq!(
        db_b.get_record(tid, rid, false)?.ok_or("b")?.values[&cid],
        CellValue::Text("fixed-by-b".to_owned())
    );
    assert_eq!(
        db_c.get_record(tid, rid, false)?.ok_or("c")?.values[&cid],
        CellValue::Text("fixed-by-b".to_owned())
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit001_f014_f015_f024_lan_poisoning_blob_dos_caps_and_lazy_to_eager() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. PqLanChannel poisons permanently on I/O or AEAD error and rejects subsequent calls!
    {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let srv_key = key.clone();
        let srv_node = NodeId::new("poison-srv").ok_or("node")?;
        let srv = std::thread::spawn(move || -> Result<(), SyncError> {
            let (stream, _) = listener.accept()?;
            let ch = PqLanChannel::handshake_responder(stream, db_id, &srv_node, &srv_key)?;
            // Drop immediately so client's recv fails with EOF -> poisons client channel!
            drop(ch);
            Ok(())
        });
        let cli_node = NodeId::new("poison-cli").ok_or("node")?;
        let mut ch =
            PqLanChannel::handshake_initiator(TcpStream::connect(addr)?, db_id, &cli_node, &key)?;
        let _ = srv.join();
        // Force EOF read error to poison channel:
        assert!(ch.recv_encrypted().is_err());
        // Subsequent send/recv MUST immediately reject with poisoned error!
        let err_send = ch.send_encrypted(b"after-poison");
        assert!(matches!(err_send, Err(SyncError::LanProtocol(_))));
        let err_recv = ch.recv_encrypted();
        assert!(matches!(err_recv, Err(SyncError::LanProtocol(_))));
    }

    // 2. Forged 64 MiB blob chunk header & 0-byte blob chunk MUST be rejected without OOM!
    for send_zero_byte in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let srv_dir = tmp.path().join(if send_zero_byte { "z0" } else { "big" });
        let _ = make_paired_db(&srv_dir, db_id, "dos-srv")?;
        let srv_key = key.clone();
        let srv = std::thread::spawn(move || -> Result<(), SyncError> {
            let (stream, _) = listener.accept()?;
            let db_srv = Database::open(&srv_dir, skra_storage::StoragePolicy::default())?.db;
            let _ = sync_lan_responder(
                stream,
                &db_srv,
                &srv_key,
                SyncPolicy::default(),
                SyncApproval::default(),
            )?;
            Ok(())
        });

        let cli_node = NodeId::new("dos-cli").ok_or("node")?;
        let mut chan =
            PqLanChannel::handshake_initiator(TcpStream::connect(addr)?, db_id, &cli_node, &key)?;
        let hello = serde_json::json!({
            "known_peer_lan_seq": 0u64,
            "local_blob_hashes": [],
            "has_local_ops": false,
            "blob_mode": "eager",
            "now_ms": now_ms_u64(),
        });
        chan.send_encrypted(&serde_json::to_vec(&hello)?)?;
        let _ = chan.recv_encrypted()?;
        // Send valid empty final op chunk:
        let mut op_frame = vec![0x01u8];
        op_frame.extend_from_slice(&serde_json::to_vec(&serde_json::json!({
            "max_seq": 0u64,
            "has_more": false,
            "ops": [],
        }))?);
        chan.send_encrypted(&op_frame)?;

        // Send forged blob chunk claiming 64 MiB total_size with either 0 bytes or 4 bytes!
        let fake_hash = BlobHash::from_bytes([0xAB; 32]);
        let forged_total = 64u64 * 1024 * 1024;
        let mut bframe = Vec::new();
        bframe.push(0x02u8);
        bframe.extend_from_slice(fake_hash.as_bytes());
        bframe.extend_from_slice(&forged_total.to_be_bytes());
        bframe.extend_from_slice(&0u64.to_be_bytes());
        bframe.extend_from_slice(&0u16.to_be_bytes());
        bframe.extend_from_slice(&0u16.to_be_bytes());
        if !send_zero_byte {
            bframe.extend_from_slice(b"tiny");
        }
        chan.send_encrypted(&bframe)?;
        if !send_zero_byte {
            // Send BLOBS_DONE immediately so responder catches incomplete 4/64MiB without OOM!
            let _ = chan.send_encrypted(&[0x03u8]);
        }
        let srv_res = srv.join().map_err(|_| "panic")?;
        assert!(
            matches!(srv_res, Err(SyncError::LanProtocol(_))),
            "expected LanProtocol error for forged blob (zero_byte={send_zero_byte}), got {srv_res:?}"
        );
    }

    // 3. F-024: Lazy Mobile -> Eager Desktop LAN sync transfers Mobile's attachment to Desktop,
    //    while Eager Desktop does NOT push blobs to Lazy Mobile!
    let mobile_dir = tmp.path().join("lan_mobile");
    let desktop_dir = tmp.path().join("lan_desktop_f024");
    let db_mobile = make_paired_db(&mobile_dir, db_id, "mobile-lazy")?;
    let db_desktop = make_paired_db(&desktop_dir, db_id, "desktop-eager")?;
    let mobile_blob = db_mobile.put_blob("image/png", Some("shot.png"), b"mobile-photo", None)?;
    let desktop_blob =
        db_desktop.put_blob("application/pdf", Some("big.pdf"), b"desktop-pdf", None)?;
    drop(db_desktop);

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let srv_key = key.clone();
    let d_dir_clone = desktop_dir.clone();
    let srv = std::thread::spawn(move || -> Result<skra_sync::LanSyncReport, SyncError> {
        let (stream, _) = listener.accept()?;
        let desktop_handle =
            Database::open(&d_dir_clone, skra_storage::StoragePolicy::default())?.db;
        sync_lan_responder(
            stream,
            &desktop_handle,
            &srv_key,
            SyncPolicy {
                blob_mode: BlobSyncMode::Eager,
                ..SyncPolicy::default()
            },
            SyncApproval::default(),
        )
    });

    let mobile_rep = sync_lan_initiator(
        TcpStream::connect(addr)?,
        &db_mobile,
        &key,
        SyncPolicy {
            blob_mode: BlobSyncMode::Lazy,
            ..SyncPolicy::default()
        },
        SyncApproval::default(),
    )?;
    let desktop_rep = srv.join().map_err(|_| "panic")??;

    assert_eq!(
        mobile_rep.blobs_sent, 1,
        "Lazy Mobile must send blob to Eager Desktop!"
    );
    assert_eq!(
        mobile_rep.blobs_received, 0,
        "Lazy Mobile must NOT receive Desktop blobs!"
    );
    assert_eq!(desktop_rep.blobs_received, 1);
    assert_eq!(desktop_rep.blobs_sent, 0);

    let db_desktop = Database::open(&desktop_dir, skra_storage::StoragePolicy::default())?.db;
    assert_eq!(db_desktop.get_blob(mobile_blob.hash)?.1, b"mobile-photo");
    assert!(db_mobile.get_blob(desktop_blob.hash).is_err());
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit001_f023_purge_table_drops_pending_and_change_type_updates_three_hlc_attrs() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let db = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    create_simple_table(
        &db,
        tid,
        cid,
        "ephemeral",
        "Ephemeral",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    // Archive & permanently purge the table locally.
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: tid,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: tid,
        confirm_irreversible: true,
    })))?;

    // Now an out-of-order remote RecordInsert & AddColumn targeting the purged table arrive:
    // they MUST be dropped cleanly instead of wedging `_skra_sync_pending`!
    let peer = NodeId::new("lagging-peer").ok_or("node")?;
    let now = now_ms_u64();
    let stray_ops = vec![
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: now,
                counter: 0,
                node_id: peer.clone(),
            },
            kind: SyncOpKind::RecordInsert,
            target_table: Some(tid),
            target_record: Some(RecordId::new_v7()),
            target_column: None,
            payload_json: format!(r#"{{"created_at":{now}}}"#),
        },
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: now,
                counter: 1,
                node_id: peer.clone(),
            },
            kind: SyncOpKind::SchemaOp,
            target_table: Some(tid),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&SchemaOp::RenameTableDisplay {
                table_id: tid,
                new_display_name: DisplayName::new("Ghost")?,
            })?,
        },
    ];
    let res = db.apply_remote_ops(&stray_ops)?;
    assert_eq!(res.deferred_ops, 0);
    assert_eq!(db.pending_sync_ops_count()?, 0);

    // ChangeColumnType updates `field_type`, `type_config`, AND `constraints` HLCs so an older
    // UpdateColumnConfig arriving out-of-order is superseded!
    let t2 = TableId::new_v7();
    let c2 = ColumnId::new_v7();
    create_simple_table(
        &db,
        t2,
        c2,
        "prices",
        "Prices",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let stale_ts = now.saturating_sub(1_000);
    advance_wall_ms();
    db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: t2,
        column_id: c2,
        new_type: FieldType::Decimal,
        new_config: TypeConfig {
            decimal_scale: 4,
            ..TypeConfig::default()
        },
    })))?;
    let stale_cfg_op = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: stale_ts,
            counter: 0,
            node_id: peer,
        },
        kind: SyncOpKind::SchemaOp,
        target_table: Some(t2),
        target_record: None,
        target_column: Some(c2),
        payload_json: serde_json::to_string(&SchemaOp::UpdateColumnConfig {
            table_id: t2,
            column_id: c2,
            new_config: TypeConfig {
                decimal_scale: 1,
                ..TypeConfig::default()
            },
        })?,
    };
    db.apply_remote_ops(&[stale_cfg_op])?;
    let col = db
        .catalog()?
        .columns
        .into_iter()
        .find(|c| c.id == c2)
        .ok_or("col")?;
    assert_eq!(col.type_config.decimal_scale, 4);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit001_f025_f036_resolve_conflict_matrix_undo_redo_and_lan_1150_ops_pagination() -> TestResult
{
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;

    let tid = TableId::new_v7();
    let c_val = ColumnId::new_v7();
    let c_req = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("docs")?,
        display_name: DisplayName::new("Docs")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_val),
                api_name: ApiName::new("val")?,
                display_name: DisplayName::new("Val")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_req),
                api_name: ApiName::new("code")?,
                display_name: DisplayName::new("Code")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints {
                    unique: Some(Enforcement::Hard),
                    ..ColumnConstraints::default()
                },
                default_value: None,
            },
        ],
    })))?;

    let r1 = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([
                (c_val, CellValue::Text("orig".to_owned())),
                (c_req, CellValue::Text("K1".to_owned())),
            ]),
        })?
        .record_id
        .ok_or("r1")?;
    let r2 = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([
                (c_val, CellValue::Text("second".to_owned())),
                (c_req, CellValue::Text("K2".to_owned())),
            ]),
        })?
        .record_id
        .ok_or("r2")?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key.clone(), &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;

    // Error states: nonexistent conflict ID!
    assert!(matches!(
        db_a.resolve_conflict(ConflictId::new_v7(), ConflictResolution::KeepWinner),
        Err(StorageError::InvalidState {
            code: "conflict_not_found"
        })
    ));

    // CellLww KeepWinner + already_resolved check!
    db_a.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r1,
        patch: BTreeMap::from([(c_val, CellValue::Text("a-edit".to_owned()))]),
    })?;
    advance_wall_ms();
    db_b.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r1,
        patch: BTreeMap::from([(c_val, CellValue::Text("b-edit".to_owned()))]),
    })?;
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;
    eng_a.sync(SyncApproval::default())?;

    let cell_conflict = db_a
        .list_conflicts(false)?
        .into_iter()
        .find(|c| c.kind == ConflictKind::CellLww && c.record_id == r1)
        .ok_or("missing CellLww conflict")?;
    db_a.resolve_conflict(cell_conflict.id, ConflictResolution::KeepWinner)?;
    assert!(matches!(
        db_a.resolve_conflict(cell_conflict.id, ConflictResolution::KeepWinner),
        Err(StorageError::InvalidState {
            code: "conflict_already_resolved"
        })
    ));

    // UpdateVsDelete + Atomic rollback on failed RestoreLoser (Hard-Unique violation on c_req)!
    // B updates r2.code = "K-CONFLICT" offline; A soft-deletes r2 (higher HLC) -> sync A -> B.
    // Then B assigns "K-CONFLICT" to active r1 (allowed since r2 is soft-deleted).
    // Now RestoreLoser on r2's UpdateVsDelete conflict MUST roll back atomically (r2 stays
    // soft-deleted, conflict stays open, AND zero new oplog entries are emitted)!
    db_b.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r2,
        patch: BTreeMap::from([(c_req, CellValue::Text("K-CONFLICT".to_owned()))]),
    })?;
    advance_wall_ms();
    db_a.execute(Command::SoftDeleteRecord {
        table_id: tid,
        record_id: r2,
    })?;
    eng_a.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    // Assign "K-CONFLICT" to active r1 so restoring r2 violates Hard-Unique!
    db_b.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r1,
        patch: BTreeMap::from([(c_req, CellValue::Text("K-CONFLICT".to_owned()))]),
    })?;

    let uvd_conflict = db_b
        .list_conflicts(false)?
        .into_iter()
        .find(|c| c.kind == ConflictKind::UpdateVsDelete && c.record_id == r2)
        .ok_or("missing UpdateVsDelete conflict")?;
    let ops_before_fail = db_b.read_unpushed_ops(1_000)?.len();
    assert!(
        db_b.resolve_conflict(uvd_conflict.id, ConflictResolution::RestoreLoser)
            .is_err()
    );
    assert_eq!(
        db_b.read_unpushed_ops(1_000)?.len(),
        ops_before_fail,
        "failed RestoreLoser must roll back without emitting partial oplog ops"
    );
    assert!(db_b.get_record(tid, r2, false)?.is_none());
    assert!(
        db_b.list_conflicts(false)?
            .iter()
            .any(|c| c.id == uvd_conflict.id)
    );
    // Free up "K-CONFLICT" on r1 -> now RestoreLoser succeeds atomically and restores r2!
    db_b.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r1,
        patch: BTreeMap::from([(c_req, CellValue::Text("K1-new".to_owned()))]),
    })?;
    db_b.resolve_conflict(uvd_conflict.id, ConflictResolution::RestoreLoser)?;
    let restored_r2 = db_b.get_record(tid, r2, false)?.ok_or("r2 restored")?;
    assert_eq!(
        restored_r2.values[&c_req],
        CellValue::Text("K-CONFLICT".to_owned())
    );

    // Schema conflict KeepWinner + RestoreLoser (`schema_conflict_not_restorable` on non-cell)!
    db_a.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_val,
        new_type: FieldType::Integer,
        new_config: TypeConfig::default(),
    })))?;
    advance_wall_ms();
    db_b.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r1,
        patch: BTreeMap::from([(c_val, CellValue::Text("bad-int".to_owned()))]),
    })?;
    eng_b.push(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;
    let schema_conflict = db_a
        .list_conflicts(false)?
        .into_iter()
        .find(|c| c.kind == ConflictKind::Schema && c.record_id == r1)
        .ok_or("missing Schema conflict")?;
    assert!(
        db_a.list_cell_issues(Some(tid))?
            .iter()
            .any(|i| i.record_id == r1 && i.severity == IssueSeverity::Quarantine)
    );
    db_a.resolve_conflict(schema_conflict.id, ConflictResolution::KeepWinner)?;
    assert!(
        !db_a
            .list_cell_issues(Some(tid))?
            .iter()
            .any(|i| i.record_id == r1 && i.severity == IssueSeverity::Quarantine)
    );

    // Command::Undo + Command::Redo + multi-device sync converges identically!
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;
    db_a.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r1,
        patch: BTreeMap::from([(c_val, CellValue::Integer(100))]),
    })?;
    db_a.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r1,
        patch: BTreeMap::from([(c_val, CellValue::Integer(200))]),
    })?;
    db_a.execute(Command::Undo)?;
    assert_eq!(
        db_a.get_record(tid, r1, false)?.ok_or("r1")?.values[&c_val],
        CellValue::Integer(100)
    );
    db_a.execute(Command::Redo)?;
    assert_eq!(
        db_a.get_record(tid, r1, false)?.ok_or("r1")?.values[&c_val],
        CellValue::Integer(200)
    );
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;
    assert_eq!(
        db_b.get_record(tid, r1, false)?.ok_or("r1")?.values[&c_val],
        CellValue::Integer(200)
    );

    // LAN >1,100-op multi-chunk pagination + LAN Shield #2 (MassDeletion) + corrupt blob chunk!
    let sender_dir = tmp.path().join("lan_big_a");
    let receiver_dir = tmp.path().join("lan_big_b");
    let sender_db = make_paired_db(&sender_dir, db_id, "lan-big-a")?;
    let _ = make_paired_db(&receiver_dir, db_id, "lan-big-b")?;
    let bulk_table = TableId::new_v7();
    let bulk_col = ColumnId::new_v7();
    create_simple_table(
        &sender_db,
        bulk_table,
        bulk_col,
        "bulk",
        "Bulk",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    // 600 inserts => 1,200+ ops (spans 2 LAN op chunks > LAN_OP_CHUNK_SIZE=1,000!).
    let mut bulk_rids = Vec::with_capacity(600);
    for i in 0..600i64 {
        let rid = sender_db
            .execute(Command::InsertRecord {
                table_id: bulk_table,
                record_id: None,
                values: BTreeMap::from([(bulk_col, CellValue::Integer(i))]),
            })?
            .record_id
            .ok_or("rid")?;
        bulk_rids.push(rid);
    }

    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let k_srv = key.clone();
    let recv_dir_1 = receiver_dir.clone();
    let srv = std::thread::spawn(move || -> Result<skra_sync::LanSyncReport, SyncError> {
        let (stream, _) = listener.accept()?;
        let recv_db = Database::open(&recv_dir_1, skra_storage::StoragePolicy::default())?.db;
        sync_lan_responder(
            stream,
            &recv_db,
            &k_srv,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
    });
    let sender_rep = sync_lan_initiator(
        TcpStream::connect(addr)?,
        &sender_db,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    let receiver_rep = srv.join().map_err(|_| "panic")??;
    assert!(sender_rep.ops_sent > 1_100);
    assert!(receiver_rep.ops_applied > 1_100);

    // Now delete 60 rows on `sender_db` -> LAN Shield #2 MUST block `receiver_db` without approval!
    for &rid in &bulk_rids[..60] {
        sender_db.execute(Command::SoftDeleteRecord {
            table_id: bulk_table,
            record_id: rid,
        })?;
    }
    let listener2 = TcpListener::bind("127.0.0.1:0")?;
    let addr2 = listener2.local_addr()?;
    let k_srv2 = key.clone();
    let recv_dir_2 = receiver_dir.clone();
    let srv2 = std::thread::spawn(move || -> Result<skra_sync::LanSyncReport, SyncError> {
        let (stream, _) = listener2.accept()?;
        let recv_db = Database::open(&recv_dir_2, skra_storage::StoragePolicy::default())?.db;
        sync_lan_responder(
            stream,
            &recv_db,
            &k_srv2,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
    });
    let _ = sync_lan_initiator(
        TcpStream::connect(addr2)?,
        &sender_db,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    );
    let srv2_res = srv2.join().map_err(|_| "panic")?;
    assert!(matches!(
        srv2_res,
        Err(SyncError::ShieldTriggered(
            SyncShieldAlert::MassDeletion { .. }
        ))
    ));

    // Corrupt LAN blob chunk (bad BLAKE3 hash) -> rejected with `BlobHashMismatch`!
    let listener3 = TcpListener::bind("127.0.0.1:0")?;
    let addr3 = listener3.local_addr()?;
    let k_srv3 = key.clone();
    let recv_dir_3 = receiver_dir;
    let srv3 = std::thread::spawn(move || -> Result<skra_sync::LanSyncReport, SyncError> {
        let (stream, _) = listener3.accept()?;
        let recv_db = Database::open(&recv_dir_3, skra_storage::StoragePolicy::default())?.db;
        sync_lan_responder(
            stream,
            &recv_db,
            &k_srv3,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
    });
    let bad_cli = NodeId::new("corrupt-blob-cli").ok_or("node")?;
    let mut ch3 =
        PqLanChannel::handshake_initiator(TcpStream::connect(addr3)?, db_id, &bad_cli, &key)?;
    ch3.send_encrypted(&serde_json::to_vec(&serde_json::json!({
        "known_peer_lan_seq": 0u64,
        "local_blob_hashes": [],
        "has_local_ops": false,
        "blob_mode": "eager",
        "now_ms": now_ms_u64(),
    }))?)?;
    let _ = ch3.recv_encrypted()?;
    let mut op_f = vec![0x01u8];
    op_f.extend_from_slice(&serde_json::to_vec(&serde_json::json!({
        "max_seq": 0u64,
        "has_more": false,
        "ops": [],
    }))?);
    ch3.send_encrypted(&op_f)?;
    let wrong_hash = BlobHash::from_bytes([0x11; 32]);
    let mut bf = vec![0x02u8];
    bf.extend_from_slice(wrong_hash.as_bytes());
    bf.extend_from_slice(&4u64.to_be_bytes());
    bf.extend_from_slice(&0u64.to_be_bytes());
    bf.extend_from_slice(&0u16.to_be_bytes());
    bf.extend_from_slice(&0u16.to_be_bytes());
    bf.extend_from_slice(b"evil");
    ch3.send_encrypted(&bf)?;
    ch3.send_encrypted(&[0x03u8])?;
    let srv3_res = srv3.join().map_err(|_| "panic")?;
    assert!(matches!(srv3_res, Err(SyncError::BlobHashMismatch)));
    Ok(())
}

#[test]
fn loop2_f009_put_blob_push_zero_ops_then_insert_attachment_delivers_manifest() -> TestResult {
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
        "files",
        "Files",
        FieldType::Attachment,
        ColumnConstraints::default(),
        None,
    )?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;

    // Store a blob locally, then run an idle push with 0 unpushed ops:
    // MUST NOT mark the blob `remote_present = 1` before an OpBatch announces its BlobManifestRef!
    let blob_meta = db_a.put_blob(
        "text/plain",
        Some("contract.txt"),
        b"signed-pdf-bytes",
        None,
    )?;
    let idle_rep = eng_a.push(SyncApproval::default())?;
    assert_eq!(idle_rep.batches_pushed, 0);

    // Now insert the record referencing the blob and push!
    let rid = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Attachments(vec![blob_meta.hash]))]),
        })?
        .record_id
        .ok_or("rid")?;
    let push_rep = eng_a.push(SyncApproval::default())?;
    assert_eq!(push_rep.batches_pushed, 1);
    assert_eq!(push_rep.blobs_uploaded, 1);

    let pull_rep = eng_b.pull(SyncApproval::default())?;
    assert_eq!(pull_rep.blobs_downloaded, 1);
    assert_eq!(db_b.get_blob(blob_meta.hash)?.1, b"signed-pdf-bytes");
    assert_eq!(
        db_b.get_record(tid, rid, false)?.ok_or("b row")?.values[&cid],
        CellValue::Attachments(vec![blob_meta.hash])
    );
    assert!(db_b.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn loop2_f004_add_column_vs_create_relation_and_create_table_vs_rename_converge() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;

    let t_tasks = TableId::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10]);
    let t_users = TableId::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x20]);
    create_simple_table(
        &db_a,
        t_tasks,
        ColumnId::new_v7(),
        "tasks",
        "Tasks",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db_a,
        t_users,
        ColumnId::new_v7(),
        "users",
        "Users",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;

    // Bug A: Concurrent AddColumn(cid_small) on A vs CreateRelation(rel_id, cid_large) on B
    // sharing identical api_name="owner" and display_name="Owner".
    let cid_small = ColumnId::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01]);
    let cid_large = ColumnId::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x02]);
    let rel_id = RelationId::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xEE]);

    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_tasks,
        column: Box::new(ColumnSpec {
            column_id: Some(cid_small),
            api_name: ApiName::new("owner")?,
            display_name: DisplayName::new("Owner")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db_b.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_column_id: Some(cid_large),
        source_table_id: t_tasks,
        target_table_id: t_users,
        api_name: ApiName::new("owner")?,
        display_name: DisplayName::new("Owner")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    // Bug B: Concurrent RenameTableDisplay(t_tasks, "Shared") on A vs
    // CreateTable(t_new > t_tasks, api="brand_new", disp="Shared") on B.
    let t_new = TableId::from_bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x30]);
    db_a.execute(Command::Schema(Box::new(SchemaOp::RenameTableDisplay {
        table_id: t_tasks,
        new_display_name: DisplayName::new("Shared")?,
    })))?;
    create_simple_table(
        &db_b,
        t_new,
        ColumnId::new_v7(),
        "brand_new",
        "Shared",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    eng_a.push(SyncApproval::default())?;
    eng_b.push(SyncApproval::default())?;
    eng_a.pull(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    let mut cols_a: Vec<_> = db_a
        .catalog()?
        .columns
        .into_iter()
        .filter(|c| c.table_id == t_tasks && (c.id == cid_small || c.id == cid_large))
        .map(|c| {
            (
                c.id,
                c.api_name.as_str().to_owned(),
                c.display_name.as_str().to_owned(),
            )
        })
        .collect();
    let mut cols_b: Vec<_> = db_b
        .catalog()?
        .columns
        .into_iter()
        .filter(|c| c.table_id == t_tasks && (c.id == cid_small || c.id == cid_large))
        .map(|c| {
            (
                c.id,
                c.api_name.as_str().to_owned(),
                c.display_name.as_str().to_owned(),
            )
        })
        .collect();
    cols_a.sort_by_key(|(id, _, _)| *id);
    cols_b.sort_by_key(|(id, _, _)| *id);
    assert_eq!(cols_a, cols_b, "AddColumn vs CreateRelation diverged!");
    assert_eq!(
        cols_a[0],
        (cid_small, "owner".to_owned(), "Owner".to_owned())
    );
    assert_eq!(
        cols_a[1],
        (
            cid_large,
            "owner_000002".to_owned(),
            "Owner (000002)".to_owned()
        )
    );

    let mut tbls_a: Vec<_> = db_a
        .catalog()?
        .tables
        .into_iter()
        .map(|t| {
            (
                t.id,
                t.api_name.as_str().to_owned(),
                t.display_name.as_str().to_owned(),
            )
        })
        .collect();
    let mut tbls_b: Vec<_> = db_b
        .catalog()?
        .tables
        .into_iter()
        .map(|t| {
            (
                t.id,
                t.api_name.as_str().to_owned(),
                t.display_name.as_str().to_owned(),
            )
        })
        .collect();
    tbls_a.sort_by_key(|(id, _, _)| *id);
    tbls_b.sort_by_key(|(id, _, _)| *id);
    assert_eq!(
        tbls_a, tbls_b,
        "CreateTable vs RenameTableDisplay diverged!"
    );
    let new_tbl = tbls_a
        .iter()
        .find(|(id, _, _)| *id == t_new)
        .ok_or("t_new")?;
    assert_eq!(
        new_tbl.1, "brand_new",
        "non-colliding api_name must NOT be suffixed"
    );
    assert_eq!(new_tbl.2, "Shared (000030)");
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn loop2_f022_checkpoint_duplicate_archived_cols_archived_rollup_and_non_empty_restore()
-> TestResult {
    use skra_model::{RelationDirection, RollupAgg, RollupConfig};

    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;
    let db_c = make_paired_db(&tmp.path().join("c"), db_id, "node-c")?;

    let t_parent = TableId::new_v7();
    let c_keep = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        t_parent,
        c_keep,
        "orders",
        "Orders",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    // Sync initial table to C BEFORE A renames it (to test non-empty checkpoint restore!).
    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key.clone(), &backend, SyncPolicy::default());
    let eng_c = SyncEngine::new(&db_c, key, &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_c.sync(SyncApproval::default())?;

    // Bug B: Two archived columns in the same table with the EXACT SAME historical name!
    for _ in 0..2 {
        let cid = ColumnId::new_v7();
        db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
            table_id: t_parent,
            column: Box::new(ColumnSpec {
                column_id: Some(cid),
                api_name: ApiName::new("legacy_note")?,
                display_name: DisplayName::new("Legacy Note")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }),
        })))?;
        db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
            table_id: t_parent,
            column_id: cid,
        })))?;
    }

    // Bug C: Archived Rollup targeting a subsequently purged column!
    let t_child = TableId::new_v7();
    let c_amt = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        t_child,
        c_amt,
        "lines",
        "Lines",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    let rel_id = RelationId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_child,
        target_table_id: t_parent,
        api_name: ApiName::new("order_ref")?,
        display_name: DisplayName::new("Order Ref")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    let c_rollup = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parent,
        column: Box::new(ColumnSpec {
            column_id: Some(c_rollup),
            api_name: ApiName::new("total_amt")?,
            display_name: DisplayName::new("Total Amt")?,
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(RollupConfig {
                    relation_id: rel_id,
                    direction: RelationDirection::Reverse,
                    target_column_id: Some(c_amt),
                    agg: RollupAgg::Sum,
                    filter: None,
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_parent,
        column_id: c_rollup,
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_child,
        column_id: c_amt,
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::PurgeColumn {
        table_id: t_child,
        column_id: c_amt,
        confirm_irreversible: true,
    })))?;

    // Bug A: Rename active table on A so checkpoint carries the rename HLC.
    advance_wall_ms();
    db_a.execute(Command::Schema(Box::new(SchemaOp::RenameTableDisplay {
        table_id: t_parent,
        new_display_name: DisplayName::new("Orders V2")?,
    })))?;

    let _ckpt_id = eng_a.create_checkpoint()?;

    // 1. Restore onto fresh DB B: duplicate archived columns & broken archived rollup succeed cleanly!
    eng_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert!(db_b.verify()?.ok);
    let b_parent = db_b
        .catalog()?
        .tables
        .into_iter()
        .find(|t| t.id == t_parent)
        .ok_or("b parent")?;
    assert_eq!(b_parent.display_name.as_str(), "Orders V2");

    // 2. Restore onto non-empty DB C: C's `t_parent` converges to "Orders V2" (never left stuck
    //    at "Orders" with a poisoned `_skra_schema_hlc`!).
    eng_c.restore_latest_checkpoint(SyncApproval::default())?;
    assert!(db_c.verify()?.ok);
    let c_parent = db_c
        .catalog()?
        .tables
        .into_iter()
        .find(|t| t.id == t_parent)
        .ok_or("c parent")?;
    assert_eq!(c_parent.display_name.as_str(), "Orders V2");
    Ok(())
}

#[test]
fn loop2_f025_restore_loser_preserves_soft_unique_warning() -> TestResult {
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
        "contacts",
        "Contacts",
        FieldType::Text,
        ColumnConstraints {
            unique: Some(Enforcement::Soft),
            ..ColumnConstraints::default()
        },
        None,
    )?;

    let _r1 = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("dup@example.com".to_owned()))]),
        })?
        .record_id
        .ok_or("r1")?;
    let r2 = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("unique@example.com".to_owned()))]),
        })?
        .record_id
        .ok_or("r2")?;

    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    eng_a.sync(SyncApproval::default())?;
    eng_b.sync(SyncApproval::default())?;

    // Offline on A: edit r2 to duplicate r1 ("dup@example.com"); offline on B (higher HLC): "b@example.com".
    db_a.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r2,
        patch: BTreeMap::from([(cid, CellValue::Text("dup@example.com".to_owned()))]),
    })?;
    advance_wall_ms();
    db_b.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r2,
        patch: BTreeMap::from([(cid, CellValue::Text("b@example.com".to_owned()))]),
    })?;

    eng_a.push(SyncApproval::default())?;
    eng_b.pull(SyncApproval::default())?;

    let conflict = db_b
        .list_conflicts(false)?
        .into_iter()
        .find(|c| c.kind == ConflictKind::CellLww && c.record_id == r2)
        .ok_or("missing CellLww conflict")?;
    db_b.resolve_conflict(conflict.id, ConflictResolution::RestoreLoser)?;

    assert_eq!(
        db_b.get_record(tid, r2, false)?.ok_or("r2")?.values[&cid],
        CellValue::Text("dup@example.com".to_owned())
    );
    let issues = db_b.list_cell_issues(Some(tid))?;
    assert!(
        issues.iter().any(|i| {
            i.record_id == r2
                && i.column_id == cid
                && i.issue_kind == skra_model::IssueKind::Unique
                && i.severity == IssueSeverity::Warning
        }),
        "RestoreLoser wiped freshly generated Soft-Unique warning: {issues:?}"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn loop2_f034_lan_synced_row_causally_deleted_produces_zero_false_conflicts() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    let dir_a = tmp.path().join("lan_a");
    let dir_b = tmp.path().join("lan_b");
    let db_a = make_paired_db(&dir_a, db_id, "lan-node-a")?;
    let _ = make_paired_db(&dir_b, db_id, "lan-node-b")?;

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
    let r1 = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("causal".to_owned()))]),
        })?
        .record_id
        .ok_or("r1")?;
    let r2 = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("will-conflict".to_owned()))]),
        })?
        .record_id
        .ok_or("r2")?;

    // Helper for one LAN sync round between `db_a` (initiator) and `dir_b` (responder).
    let run_lan_round = || -> Result<skra_sync::LanSyncReport, SyncError> {
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|e| SyncError::Backend(e.to_string()))?;
        let addr = listener
            .local_addr()
            .map_err(|e| SyncError::Backend(e.to_string()))?;
        let k_srv = key.clone();
        let b_dir = dir_b.clone();
        let srv = std::thread::spawn(move || -> Result<skra_sync::LanSyncReport, SyncError> {
            let (stream, _) = listener
                .accept()
                .map_err(|e| SyncError::Backend(e.to_string()))?;
            let db_srv = Database::open(&b_dir, skra_storage::StoragePolicy::default())?.db;
            sync_lan_responder(
                stream,
                &db_srv,
                &k_srv,
                SyncPolicy::default(),
                SyncApproval::default(),
            )
        });
        let stream = TcpStream::connect(addr).map_err(|e| SyncError::Backend(e.to_string()))?;
        let a_rep = sync_lan_initiator(
            stream,
            &db_a,
            &key,
            SyncPolicy::default(),
            SyncApproval::default(),
        )?;
        let _b_rep = srv
            .join()
            .map_err(|_| SyncError::Backend("responder thread panicked".to_owned()))??;
        Ok(a_rep)
    };

    // Round 1: LAN-sync A -> B (no BYO-Storage push, so A's ops remain `synced_batch IS NULL`!).
    let _ = run_lan_round()?;

    // Causally delete r1 on B AFTER B observed r1 via LAN!
    advance_wall_ms();
    {
        let db_b = Database::open(&dir_b, skra_storage::StoragePolicy::default())?.db;
        db_b.execute(Command::SoftDeleteRecord {
            table_id: tid,
            record_id: r1,
        })?;
    }

    // Round 2: LAN-sync B's causal delete back to A -> MUST produce ZERO false-positive conflicts!
    let r2_rep = run_lan_round()?;
    assert_eq!(
        r2_rep.conflicts_recorded, 0,
        "causal LAN delete triggered false-positive UpdateVsDelete conflict!"
    );
    assert_eq!(db_a.list_conflicts(true)?, Vec::new());
    assert!(db_a.get_record(tid, r1, false)?.is_none());

    // Now test genuine CONCURRENT edit on A + delete on B (B has NOT observed A's new edit):
    // MUST still record an `UpdateVsDelete` conflict!
    db_a.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r2,
        patch: BTreeMap::from([(cid, CellValue::Text("offline-edit-on-a".to_owned()))]),
    })?;
    advance_wall_ms();
    {
        let db_b = Database::open(&dir_b, skra_storage::StoragePolicy::default())?.db;
        db_b.execute(Command::SoftDeleteRecord {
            table_id: tid,
            record_id: r2,
        })?;
    }

    let r3_rep = run_lan_round()?;
    assert_eq!(r3_rep.conflicts_recorded, 1);
    let conflicts = db_a.list_conflicts(false)?;
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].kind, ConflictKind::UpdateVsDelete);
    assert_eq!(conflicts[0].record_id, r2);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn loop3_f022_checkpoint_rename_col_and_archived_formula_restore_cleanly() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("cp_src"), db_id, "cp-node-a")?;
    let tid = TableId::new_v7();
    let col_price = ColumnId::new_v7();
    let col_archived_x = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("items")?,
        display_name: DisplayName::new("Items")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(col_price),
                api_name: ApiName::new("old_price")?,
                display_name: DisplayName::new("Old Price")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(col_archived_x),
                api_name: ApiName::new("old_x")?,
                display_name: DisplayName::new("Old X")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;

    // 1. Rename `old_price` -> `price` (stamps `_skra_schema_hlc` for `api_name`), then add active formula referencing `row.price`!
    db_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: tid,
        column_id: col_price,
        new_api_name: ApiName::new("price")?,
    })))?;
    let col_active_formula = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(ColumnSpec {
            column_id: Some(col_active_formula),
            api_name: ApiName::new("double_price")?,
            display_name: DisplayName::new("Double Price")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.price ?? 0) * 2".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // 2. Add formula referencing `old_x`, then archive BOTH the formula and `old_x`!
    let col_archived_formula = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(ColumnSpec {
            column_id: Some(col_archived_formula),
            api_name: ApiName::new("calc_x")?,
            display_name: DisplayName::new("Calc X")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.old_x ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: tid,
        column_id: col_archived_formula,
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: tid,
        column_id: col_archived_x,
    })))?;

    let rid = db_a
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(col_price, CellValue::Integer(21))]),
        })?
        .record_id
        .ok_or("rid")?;

    // Publish checkpoint and restore onto a brand-new replica B -> ZERO deferred ops!
    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let _ = eng_a.create_checkpoint()?;

    let db_b = make_paired_db(&tmp.path().join("cp_dst"), db_id, "cp-node-b")?;
    let eng_b = SyncEngine::new(&db_b, key, &backend, SyncPolicy::default());
    let pull_rep = eng_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(
        pull_rep.ops_deferred, 0,
        "checkpoint restore left deferred ops wedged in _skra_sync_pending!"
    );
    assert_eq!(db_b.pending_sync_ops_count()?, 0);
    assert_eq!(
        db_b.get_record(tid, rid, false)?
            .ok_or("rid on b")?
            .values
            .get(&col_active_formula),
        Some(&CellValue::Integer(42))
    );
    assert!(
        db_b.verify()?.ok,
        "db_b verify failed: {:?}",
        db_b.verify()?.issues
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn loop3_f034_lan_start_fresh_not_bypassed_and_observed_seq_clamped() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Fresh local DB with unpushed local ops + zero peer history.
    let db_fresh = make_paired_db(&tmp.path().join("fresh"), db_id, "fresh-node")?;
    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    create_simple_table(
        &db_fresh,
        tid,
        cid,
        "items",
        "Items",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;

    // Peer sends `known_peer_lan_seq = 999_999` BEFORE any sync history exists on `db_fresh`:
    // MUST STILL trigger Shield #3 (`StartFreshPullRequired`) AND leave `_skra_sync_peers` empty!
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let key_srv = key.clone();
    let malicious_node = NodeId::new("peer-inflated-seq").ok_or("node")?;
    let srv = std::thread::spawn(move || -> Result<(), SyncError> {
        let (stream, _) = listener
            .accept()
            .map_err(|e| SyncError::Backend(e.to_string()))?;
        let mut chan = PqLanChannel::handshake_responder(stream, db_id, &malicious_node, &key_srv)?;
        let _cli_hello = chan.recv_encrypted()?;
        let peer_hello = serde_json::json!({
            "known_peer_lan_seq": 999_999u64,
            "local_blob_hashes": [],
            "has_local_ops": true,
            "blob_mode": "eager",
            "now_ms": now_ms_u64(),
        });
        chan.send_encrypted(&serde_json::to_vec(&peer_hello)?)?;
        Ok(())
    });

    let stream = TcpStream::connect(addr)?;
    let res = sync_lan_initiator(
        stream,
        &db_fresh,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    );
    let _ = srv.join();
    assert!(
        matches!(
            res,
            Err(SyncError::ShieldTriggered(
                SyncShieldAlert::StartFreshPullRequired { .. }
            ))
        ),
        "Shield #3 StartFreshPullRequired was bypassed when peer sent known_peer_lan_seq > 0: {res:?}"
    );
    assert!(
        !db_fresh.has_any_peer_history()?,
        "aborted StartFresh handshake must NOT pollute _skra_sync_peers!"
    );

    // 2. Direct `update_peer_observed_local_op_seq(..., u64::MAX)` MUST clamp to local MAX(op_seq)
    //    so subsequent local ops are NOT falsely treated as already observed by the peer!
    let peer_id = NodeId::new("peer-clamp-check").ok_or("node")?;
    db_fresh.update_peer_observed_local_op_seq(&peer_id, u64::MAX)?;
    let r_future = db_fresh
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("after-clamp".to_owned()))]),
        })?
        .record_id
        .ok_or("r_future")?;
    advance_wall_ms();
    let del_op = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: now_ms_u64().saturating_add(1_000),
            counter: 0,
            node_id: peer_id,
        },
        kind: SyncOpKind::RecordTombstone,
        target_table: Some(tid),
        target_record: Some(r_future),
        target_column: None,
        payload_json: r#"{"deleted_at":1700000000000}"#.to_owned(),
    };
    let apply = db_fresh.apply_remote_ops(&[del_op])?;
    assert_eq!(
        apply.conflicts_recorded, 1,
        "inflated observed_local_op_seq poisoned UpdateVsDelete causal tracking for future local ops!"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn loop4_f022_archived_table_formulas_rollups_and_stale_volatile_checkpoint() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("src"), db_id, "node-a")?;

    // Active table U (`products`) with `price: Integer` and materialized formula `f_dep` -> `f_mid`.
    let t_prod = TableId::new_v7();
    let c_price = ColumnId::new_v7();
    let c_f_dep = ColumnId::new_v7();
    let c_f_mid = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        t_prod,
        c_price,
        "products",
        "Products",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_prod,
        column: Box::new(ColumnSpec {
            column_id: Some(c_f_dep),
            api_name: ApiName::new("f_dep")?,
            display_name: DisplayName::new("F Dep")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.val ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_prod,
        column: Box::new(ColumnSpec {
            column_id: Some(c_f_mid),
            api_name: ApiName::new("f_mid")?,
            display_name: DisplayName::new("F Mid")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.f_dep ?? 0".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // Table T (`orders`) with relation to `products`, unarchived formula + rollup, plus archived rollup targeting `f_mid`.
    let t_ord = TableId::new_v7();
    let c_ord_name = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        t_ord,
        c_ord_name,
        "orders",
        "Orders",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let rel_id = RelationId::new_v7();
    let c_rel = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_column_id: Some(c_rel),
        source_table_id: t_ord,
        target_table_id: t_prod,
        api_name: ApiName::new("product")?,
        display_name: DisplayName::new("Product")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    // 1. Archived rollup `r_arch` targeting `f_mid` (which later becomes transitively volatile!).
    let c_r_arch = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_ord,
        column: Box::new(ColumnSpec {
            column_id: Some(c_r_arch),
            api_name: ApiName::new("r_arch")?,
            display_name: DisplayName::new("R Arch")?,
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(skra_model::RollupConfig {
                    relation_id: rel_id,
                    direction: skra_model::RelationDirection::Forward,
                    agg: skra_model::RollupAgg::Sum,
                    target_column_id: Some(c_f_mid),
                    filter: None,
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // 2. Unarchived formula & rollup on T (`orders`) targeting `products.val` (`c_price`).
    let c_ord_formula = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_ord,
        column: Box::new(ColumnSpec {
            column_id: Some(c_ord_formula),
            api_name: ApiName::new("prod_val")?,
            display_name: DisplayName::new("Prod Val")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.product?.val ?? 0".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let c_ord_rollup = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_ord,
        column: Box::new(ColumnSpec {
            column_id: Some(c_ord_rollup),
            api_name: ApiName::new("prod_sum")?,
            display_name: DisplayName::new("Prod Sum")?,
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(skra_model::RollupConfig {
                    relation_id: rel_id,
                    direction: skra_model::RelationDirection::Forward,
                    agg: skra_model::RollupAgg::Sum,
                    target_column_id: Some(c_price),
                    filter: None,
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // Archive `r_arch` and `f_mid`, then archive table `orders` (leaving `prod_val` and `prod_sum` unarchived!).
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_ord,
        column_id: c_r_arch,
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_prod,
        column_id: c_f_mid,
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t_ord,
    })))?;

    // Now make `f_dep` volatile (`today()`) -> makes archived `f_mid` transitively volatile!
    db_a.execute(Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
        table_id: t_prod,
        column_id: c_f_dep,
        new_config: TypeConfig {
            formula: Some(FormulaConfig {
                source: "today()".to_owned(),
                result_type: FormulaResultType::Date,
                decimal_scale: 0,
                volatile: true,
                dependencies: Vec::new(),
            }),
            ..TypeConfig::default()
        },
    })))?;

    // Also change `products.val` type from Integer -> Text AND rename `val` -> `label` (breaking archived-table `prod_val` & `prod_sum`)!
    db_a.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: t_prod,
        column_id: c_price,
        new_type: FieldType::Text,
        new_config: TypeConfig::default(),
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t_prod,
        column_id: c_price,
        new_api_name: ApiName::new("label")?,
    })))?;

    // Also test F-022 Round-4 guard: an active volatile cross-table formula referencing a
    // materialized formula (`products.f_active_mat`) blocks transitioning `f_active_mat` to volatile!
    let c_active_mat = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_prod,
        column: Box::new(ColumnSpec {
            column_id: Some(c_active_mat),
            api_name: ApiName::new("f_active_mat")?,
            display_name: DisplayName::new("F Active Mat")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "1 + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let t_live_ord = TableId::new_v7();
    let c_live_name = ColumnId::new_v7();
    create_simple_table(
        &db_a,
        t_live_ord,
        c_live_name,
        "live_orders",
        "Live Orders",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let rel_live = RelationId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_live),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_live_ord,
        target_table_id: t_prod,
        api_name: ApiName::new("product")?,
        display_name: DisplayName::new("Product")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_live_ord,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("cross_vol")?,
            display_name: DisplayName::new("Cross Vol")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "today() ? (row.product?.f_active_mat ?? 0) : 0".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: true,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let bad_vol = db_a.execute(Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
        table_id: t_prod,
        column_id: c_active_mat,
        new_config: TypeConfig {
            formula: Some(FormulaConfig {
                source: "today() ? 1 : 0".to_owned(),
                result_type: FormulaResultType::Integer,
                decimal_scale: 0,
                volatile: true,
                dependencies: Vec::new(),
            }),
            ..TypeConfig::default()
        },
    })));
    assert!(
        bad_vol.is_err(),
        "transitioning a formula referenced by an active 1-hop volatile formula to volatile must fail!"
    );

    // Also test F-022 Round-5 guards:
    // (a) `row.product ? 1 : 0` existence check blocks `ArchiveRelation(rel_live)` AND `ArchiveTable(t_prod)`!
    let c_exists = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_live_ord,
        column: Box::new(ColumnSpec {
            column_id: Some(c_exists),
            api_name: ApiName::new("has_prod")?,
            display_name: DisplayName::new("Has Prod")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.product ? 1 : 0".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    assert!(
        db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveRelation {
            relation_id: rel_live,
        })))
        .is_err(),
        "ArchiveRelation must fail when an active formula checks `row.product ? 1 : 0`"
    );
    assert!(
        db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
            table_id: t_prod,
        })))
        .is_err(),
        "ArchiveTable must fail when an active formula on another table checks `row.product ? 1 : 0`"
    );

    // (b) `Attachment` column with a non-null `default_value` blob restores cleanly from checkpoint!
    let default_blob = db_a.put_blob(
        "text/plain",
        Some("default.txt"),
        b"default-attachment",
        None,
    )?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_live_ord,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("default_doc")?,
            display_name: DisplayName::new("Default Doc")?,
            field_type: FieldType::Attachment,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: Some(CellValue::Attachments(vec![default_blob.hash])),
        }),
    })))?;

    // (c) Round-6 Counterexample A: 2-table master/detail (`inv` with `rel.items` formula, `li` -> `inv`)
    //     MUST still allow `ArchiveTable(inv)`!
    let t_inv = TableId::new_v7();
    let t_li = TableId::new_v7();
    create_simple_table(
        &db_a,
        t_inv,
        ColumnId::new_v7(),
        "inv_arch_test",
        "Inv Arch Test",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db_a,
        t_li,
        ColumnId::new_v7(),
        "li_arch_test",
        "Li Arch Test",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_li,
        target_table_id: t_inv,
        api_name: ApiName::new("inv")?,
        display_name: DisplayName::new("Inv")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("items")?),
        reverse_display_name: Some(DisplayName::new("Items")?),
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_inv,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("total")?,
            display_name: DisplayName::new("Total")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.items.reduce((s, x) => s + (x.val ?? 0), 0)".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t_inv,
    })))?;

    // (d) Round-6 Counterexample C: 3-table schema (`cust` <- `ord` <- `rep`) where `r_ba` on `ord`
    //     is archived BEFORE active `rep.f_cnt = rel.ords.length` is added restores with 0 deferred ops!
    let t_cust3 = TableId::new_v7();
    let t_ord3 = TableId::new_v7();
    let t_rep3 = TableId::new_v7();
    for (tid3, api3, disp3) in [
        (t_cust3, "cust3", "Cust3"),
        (t_ord3, "ord3", "Ord3"),
        (t_rep3, "rep3", "Rep3"),
    ] {
        create_simple_table(
            &db_a,
            tid3,
            ColumnId::new_v7(),
            api3,
            disp3,
            FieldType::Text,
            ColumnConstraints::default(),
            None,
        )?;
    }
    let r_ba = RelationId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(r_ba),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_ord3,
        target_table_id: t_cust3,
        api_name: ApiName::new("cust")?,
        display_name: DisplayName::new("Cust")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_ord3,
        target_table_id: t_rep3,
        api_name: ApiName::new("rep")?,
        display_name: DisplayName::new("Rep")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("ords")?),
        reverse_display_name: Some(DisplayName::new("Ords")?),
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveRelation {
        relation_id: r_ba,
    })))?;
    db_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_rep3,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("f_cnt")?,
            display_name: DisplayName::new("F Cnt")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.ords.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // Export checkpoint & restore onto fresh DB B -> MUST succeed with ZERO errors and ZERO deferred ops!
    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, SyncPolicy::default());
    let _ = eng_a.create_checkpoint()?;

    let db_b = make_paired_db(&tmp.path().join("dst"), db_id, "node-b")?;
    let eng_b = SyncEngine::new(&db_b, key.clone(), &backend, SyncPolicy::default());
    let rep = eng_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep.ops_deferred, 0);
    assert_eq!(db_b.pending_sync_ops_count()?, 0);
    assert!(db_b.verify()?.ok, "{:?}", db_b.verify()?.issues);

    // (e) Round-7: 3-table `ArchiveTable(cust3)` succeeds (preview + execute) AND non-empty DB
    //     checkpoint restore after `RenameColumnApi` + active whole-row `rel.*` formula converges
    //     with 0 deferred ops and identical API names!
    let preview_cust3 = db_b.preview_schema_op(&SchemaOp::ArchiveTable { table_id: t_cust3 })?;
    assert_eq!(preview_cust3.hard_constraint_violations, 0);
    assert_eq!(preview_cust3.affected_formulas, Vec::new());
    db_b.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t_cust3,
    })))?;

    let backend_ne = MemoryBackend::new();
    let db_ne_a = make_paired_db(&tmp.path().join("ne_a"), db_id, "ne-a")?;
    let db_ne_b = make_paired_db(&tmp.path().join("ne_b"), db_id, "ne-b")?;
    let t_ne_ord = TableId::new_v7();
    let c_ne_note = ColumnId::new_v7();
    let t_ne_rep = TableId::new_v7();
    create_simple_table(
        &db_ne_a,
        t_ne_ord,
        c_ne_note,
        "ne_orders",
        "NE Orders",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db_ne_a,
        t_ne_rep,
        ColumnId::new_v7(),
        "ne_reports",
        "NE Reports",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    db_ne_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_ne_ord,
        target_table_id: t_ne_rep,
        api_name: ApiName::new("rep")?,
        display_name: DisplayName::new("Rep")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("ords")?),
        reverse_display_name: Some(DisplayName::new("Ords")?),
    })))?;
    let eng_ne_a = SyncEngine::new(&db_ne_a, key.clone(), &backend_ne, SyncPolicy::default());
    let eng_ne_b = SyncEngine::new(&db_ne_b, key, &backend_ne, SyncPolicy::default());
    eng_ne_a.sync(SyncApproval::default())?;
    eng_ne_b.sync(SyncApproval::default())?;

    // Offline on A: rename `val` -> `note`, THEN add active whole-row `rel.ords.length` formula!
    db_ne_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t_ne_ord,
        column_id: c_ne_note,
        new_api_name: ApiName::new("note")?,
    })))?;
    db_ne_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_ne_rep,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("ord_cnt")?,
            display_name: DisplayName::new("Ord Cnt")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.ords.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let _ = eng_ne_a.create_checkpoint()?;
    let ne_rep = eng_ne_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(ne_rep.ops_deferred, 0);
    assert_eq!(db_ne_b.pending_sync_ops_count()?, 0);
    let b_note_api = db_ne_b
        .catalog()?
        .columns
        .into_iter()
        .find(|c| c.id == c_ne_note)
        .ok_or("missing c_ne_note on ne_b")?
        .api_name;
    assert_eq!(b_note_api.as_str(), "note");

    // (f) Round-8 Counterexample A: 3-table fresh restore (`dept` <- `emp` <- `task`) where
    //     `emp.task_cnt_plus1` (archived, depends on active whole-row `emp.task_cnt`) is archived
    //     BEFORE active whole-row `dept.emp_cnt = rel.emps.length` is added -> 0 deferred ops!
    let key_r8a = SyncKey::generate();
    let backend_r8a = MemoryBackend::new();
    let db_r8a = make_paired_db(&tmp.path().join("r8a_src"), db_id, "r8a-src")?;
    let t_dept = TableId::new_v7();
    let t_emp = TableId::new_v7();
    let t_task = TableId::new_v7();
    for (tid8, api8, disp8) in [
        (t_dept, "dept8", "Dept8"),
        (t_emp, "emp8", "Emp8"),
        (t_task, "task8", "Task8"),
    ] {
        create_simple_table(
            &db_r8a,
            tid8,
            ColumnId::new_v7(),
            api8,
            disp8,
            FieldType::Text,
            ColumnConstraints::default(),
            None,
        )?;
    }
    db_r8a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_emp,
        target_table_id: t_dept,
        api_name: ApiName::new("dept")?,
        display_name: DisplayName::new("Dept")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("emps")?),
        reverse_display_name: Some(DisplayName::new("Emps")?),
    })))?;
    db_r8a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_task,
        target_table_id: t_emp,
        api_name: ApiName::new("emp")?,
        display_name: DisplayName::new("Emp")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("tasks")?),
        reverse_display_name: Some(DisplayName::new("Tasks")?),
    })))?;
    db_r8a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_emp,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("task_cnt")?,
            display_name: DisplayName::new("Task Cnt")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.tasks.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let c_plus1 = ColumnId::new_v7();
    db_r8a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_emp,
        column: Box::new(ColumnSpec {
            column_id: Some(c_plus1),
            api_name: ApiName::new("task_cnt_plus1")?,
            display_name: DisplayName::new("Task Cnt Plus 1")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.task_cnt ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db_r8a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_emp,
        column_id: c_plus1,
    })))?;
    db_r8a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_dept,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("emp_cnt")?,
            display_name: DisplayName::new("Emp Cnt")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.emps.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let eng_r8a = SyncEngine::new(
        &db_r8a,
        key_r8a.clone(),
        &backend_r8a,
        SyncPolicy::default(),
    );
    let _ = eng_r8a.create_checkpoint()?;
    let db_r8a_dst = make_paired_db(&tmp.path().join("r8a_dst"), db_id, "r8a-dst")?;
    let eng_r8a_dst = SyncEngine::new(
        &db_r8a_dst,
        key_r8a.clone(),
        &backend_r8a,
        SyncPolicy::default(),
    );
    let r8a_rep = eng_r8a_dst.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(r8a_rep.ops_deferred, 0);
    assert_eq!(db_r8a_dst.pending_sync_ops_count()?, 0);
    assert!(
        db_r8a_dst
            .catalog()?
            .columns
            .into_iter()
            .find(|c| c.id == c_plus1)
            .ok_or("missing c_plus1")?
            .archived_at
            .is_some()
    );

    // (g) Round-8 Counterexample B: Non-empty DB restore after RenameColumnApi name reuse
    //     (`c1: a -> x`, `c2: b -> a`) + active local formula `(row.a ?? 0) + 1` binds `c2` cleanly!
    let backend_reuse = MemoryBackend::new();
    let db_r8b_a = make_paired_db(&tmp.path().join("r8b_a"), db_id, "r8b-a")?;
    let db_r8b_b = make_paired_db(&tmp.path().join("r8b_b"), db_id, "r8b-b")?;
    let t_r8b = TableId::new_v7();
    let c_r8b_1 = ColumnId::new_v7();
    let c_r8b_2 = ColumnId::new_v7();
    db_r8b_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_r8b),
        api_name: ApiName::new("reuse_items")?,
        display_name: DisplayName::new("Reuse Items")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_r8b_1),
                api_name: ApiName::new("a")?,
                display_name: DisplayName::new("A")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_r8b_2),
                api_name: ApiName::new("b")?,
                display_name: DisplayName::new("B")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let eng_r8b_a = SyncEngine::new(
        &db_r8b_a,
        key_r8a.clone(),
        &backend_reuse,
        SyncPolicy::default(),
    );
    let eng_r8b_b = SyncEngine::new(&db_r8b_b, key_r8a, &backend_reuse, SyncPolicy::default());
    eng_r8b_a.sync(SyncApproval::default())?;
    eng_r8b_b.sync(SyncApproval::default())?;

    db_r8b_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t_r8b,
        column_id: c_r8b_1,
        new_api_name: ApiName::new("x")?,
    })))?;
    db_r8b_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t_r8b,
        column_id: c_r8b_2,
        new_api_name: ApiName::new("a")?,
    })))?;
    let c_r8b_f = ColumnId::new_v7();
    db_r8b_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_r8b,
        column: Box::new(ColumnSpec {
            column_id: Some(c_r8b_f),
            api_name: ApiName::new("f")?,
            display_name: DisplayName::new("F")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.a ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let r8b_rid = db_r8b_a
        .execute(Command::InsertRecord {
            table_id: t_r8b,
            record_id: None,
            values: BTreeMap::from([
                (c_r8b_1, CellValue::Integer(100)),
                (c_r8b_2, CellValue::Integer(41)),
            ]),
        })?
        .record_id
        .ok_or("r8b_rid")?;
    let _ = eng_r8b_a.create_checkpoint()?;
    let reuse_rep = eng_r8b_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(reuse_rep.ops_deferred, 0);
    assert_eq!(reuse_rep.conflicts_recorded, 0);
    assert_eq!(db_r8b_b.pending_sync_ops_count()?, 0);
    assert_eq!(
        db_r8b_b
            .get_record(t_r8b, r8b_rid, false)?
            .ok_or("r8b_rid on b")?
            .values
            .get(&c_r8b_f),
        Some(&CellValue::Integer(42))
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn loop9_f022_bounded_archived_formula_hlc_and_display_name_reuse() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Round-9 Counterexample 1: archived `emp.f2` depends on active `emp.f1`; unrelated `emp.u`
    //    is renamed AFTER `emp.f2` is archived; active whole-row `dept.emp_cnt = rel.emps.length`
    //    is added -> fresh DB restore MUST finish with 0 deferred ops and `emp.f2` archived!
    let backend1 = MemoryBackend::new();
    let db1_src = make_paired_db(&tmp.path().join("r9_1_src"), db_id, "r9-1-src")?;
    let t_dept = TableId::new_v7();
    let t_emp = TableId::new_v7();
    let c_a = ColumnId::new_v7();
    let c_u = ColumnId::new_v7();
    create_simple_table(
        &db1_src,
        t_dept,
        ColumnId::new_v7(),
        "dept9",
        "Dept9",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    db1_src.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_emp),
        api_name: ApiName::new("emp9")?,
        display_name: DisplayName::new("Emp9")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_a),
                api_name: ApiName::new("a")?,
                display_name: DisplayName::new("A")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_u),
                api_name: ApiName::new("u")?,
                display_name: DisplayName::new("U")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    db1_src.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_emp,
        target_table_id: t_dept,
        api_name: ApiName::new("dept")?,
        display_name: DisplayName::new("Dept")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("emps")?),
        reverse_display_name: Some(DisplayName::new("Emps")?),
    })))?;
    db1_src.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_emp,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("f1")?,
            display_name: DisplayName::new("F1")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.a ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let c_f2 = ColumnId::new_v7();
    db1_src.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_emp,
        column: Box::new(ColumnSpec {
            column_id: Some(c_f2),
            api_name: ApiName::new("f2")?,
            display_name: DisplayName::new("F2")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.f1 ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db1_src.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_emp,
        column_id: c_f2,
    })))?;
    advance_wall_ms();
    db1_src.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t_emp,
        column_id: c_u,
        new_api_name: ApiName::new("u2")?,
    })))?;
    db1_src.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_dept,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("emp_cnt")?,
            display_name: DisplayName::new("Emp Cnt")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.emps.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    let eng1_src = SyncEngine::new(&db1_src, key.clone(), &backend1, SyncPolicy::default());
    let _ = eng1_src.create_checkpoint()?;
    let db1_dst = make_paired_db(&tmp.path().join("r9_1_dst"), db_id, "r9-1-dst")?;
    let eng1_dst = SyncEngine::new(&db1_dst, key.clone(), &backend1, SyncPolicy::default());
    let rep1 = eng1_dst.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep1.ops_deferred, 0);
    assert_eq!(db1_dst.pending_sync_ops_count()?, 0);
    assert!(
        db1_dst
            .catalog()?
            .columns
            .into_iter()
            .find(|c| c.id == c_f2)
            .ok_or("missing f2")?
            .archived_at
            .is_some()
    );

    // 2. Round-9 Counterexamples 2 & 3: non-empty DB restore with archived formula after
    //    RenameColumnApi reuse AND active formula reusing RenameColumnDisplay / ArchiveColumn display name!
    let backend2 = MemoryBackend::new();
    let db2_a = make_paired_db(&tmp.path().join("r9_2_a"), db_id, "r9-2-a")?;
    let db2_b = make_paired_db(&tmp.path().join("r9_2_b"), db_id, "r9-2-b")?;
    let t2 = TableId::new_v7();
    let c2_1 = ColumnId::new_v7();
    let c2_2 = ColumnId::new_v7();
    let c2_disp = ColumnId::new_v7();
    let c2_arch = ColumnId::new_v7();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t2),
        api_name: ApiName::new("t_r9")?,
        display_name: DisplayName::new("T R9")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c2_1),
                api_name: ApiName::new("a")?,
                display_name: DisplayName::new("A")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c2_2),
                api_name: ApiName::new("b")?,
                display_name: DisplayName::new("B")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c2_disp),
                api_name: ApiName::new("disp_src")?,
                display_name: DisplayName::new("Total")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c2_arch),
                api_name: ApiName::new("arch_src")?,
                display_name: DisplayName::new("Summary")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let eng2_a = SyncEngine::new(&db2_a, key.clone(), &backend2, SyncPolicy::default());
    let eng2_b = SyncEngine::new(&db2_b, key, &backend2, SyncPolicy::default());
    eng2_a.sync(SyncApproval::default())?;
    eng2_b.sync(SyncApproval::default())?;

    // Offline on A:
    db2_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t2,
        column_id: c2_1,
        new_api_name: ApiName::new("x")?,
    })))?;
    db2_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t2,
        column_id: c2_2,
        new_api_name: ApiName::new("a")?,
    })))?;
    let c2_f_arch = ColumnId::new_v7();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t2,
        column: Box::new(ColumnSpec {
            column_id: Some(c2_f_arch),
            api_name: ApiName::new("f_arch")?,
            display_name: DisplayName::new("F Arch")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.a ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db2_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t2,
        column_id: c2_f_arch,
    })))?;
    db2_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnDisplay {
        table_id: t2,
        column_id: c2_disp,
        new_display_name: DisplayName::new("Old Total")?,
    })))?;
    db2_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t2,
        column_id: c2_arch,
    })))?;
    let c2_total = ColumnId::new_v7();
    let c2_summary = ColumnId::new_v7();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t2,
        column: Box::new(ColumnSpec {
            column_id: Some(c2_total),
            api_name: ApiName::new("total")?,
            display_name: DisplayName::new("Total")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "1 + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db2_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t2,
        column: Box::new(ColumnSpec {
            column_id: Some(c2_summary),
            api_name: ApiName::new("summary")?,
            display_name: DisplayName::new("Summary")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "2 + 2".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    let _ = eng2_a.create_checkpoint()?;
    let rep2 = eng2_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep2.ops_deferred, 0);
    assert_eq!(rep2.conflicts_recorded, 0);
    assert_eq!(db2_b.pending_sync_ops_count()?, 0);
    let cols_b = db2_b.catalog()?.columns;
    assert_eq!(
        cols_b
            .iter()
            .find(|c| c.id == c2_2)
            .ok_or("c2_2")?
            .api_name
            .as_str(),
        "a"
    );
    assert_eq!(
        cols_b
            .iter()
            .find(|c| c.id == c2_total)
            .ok_or("c2_total")?
            .display_name
            .as_str(),
        "Total"
    );
    assert_eq!(
        cols_b
            .iter()
            .find(|c| c.id == c2_summary)
            .ok_or("c2_summary")?
            .display_name
            .as_str(),
        "Summary"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn loop10_f022_same_ms_bounds_archived_table_rollup_rename_then_archive_and_rebind() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Round-10 Counterexample 1: same-ms RenameColumnApi + ArchiveColumn(emp.f) + active dept.emp_cnt!
    let backend1 = MemoryBackend::new();
    let db1 = make_paired_db(&tmp.path().join("r10_1_src"), db_id, "r10-1-a")?;
    let t_dept1 = TableId::new_v7();
    let t_emp1 = TableId::new_v7();
    let c_a1 = ColumnId::new_v7();
    let c_u1 = ColumnId::new_v7();
    create_simple_table(
        &db1,
        t_dept1,
        ColumnId::new_v7(),
        "dept10",
        "Dept10",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    db1.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_emp1),
        api_name: ApiName::new("emp10")?,
        display_name: DisplayName::new("Emp10")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_a1),
                api_name: ApiName::new("a")?,
                display_name: DisplayName::new("A")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_u1),
                api_name: ApiName::new("u")?,
                display_name: DisplayName::new("U")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    db1.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_emp1,
        target_table_id: t_dept1,
        api_name: ApiName::new("dept")?,
        display_name: DisplayName::new("Dept")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("emps")?),
        reverse_display_name: Some(DisplayName::new("Emps")?),
    })))?;
    let c_f1 = ColumnId::new_v7();
    db1.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_emp1,
        column: Box::new(ColumnSpec {
            column_id: Some(c_f1),
            api_name: ApiName::new("f")?,
            display_name: DisplayName::new("F")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.a ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    // Same millisecond: rename u -> u2, then immediately archive f!
    db1.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t_emp1,
        column_id: c_u1,
        new_api_name: ApiName::new("u2")?,
    })))?;
    db1.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_emp1,
        column_id: c_f1,
    })))?;
    db1.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_dept1,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("emp_cnt")?,
            display_name: DisplayName::new("Emp Cnt")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.emps.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    let eng1 = SyncEngine::new(&db1, key.clone(), &backend1, SyncPolicy::default());
    let _ = eng1.create_checkpoint()?;
    let db1_dst = make_paired_db(&tmp.path().join("r10_1_dst"), db_id, "r10-1-z")?;
    let eng1_dst = SyncEngine::new(&db1_dst, key.clone(), &backend1, SyncPolicy::default());
    let r1 = eng1_dst.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(r1.ops_deferred, 0);
    assert_eq!(db1_dst.pending_sync_ops_count()?, 0);

    // 2. Round-10 Counterexample 2 (Variants A & B): archived Rollup (Sum + filtered Count) inside
    //    archived parent table targeting child.val archived AFTER parent.r, then child.u renamed!
    let backend2 = MemoryBackend::new();
    let db2 = make_paired_db(&tmp.path().join("r10_2_src"), db_id, "r10-2-a")?;
    let t_child = TableId::new_v7();
    let c_cval = ColumnId::new_v7();
    let c_cu = ColumnId::new_v7();
    let t_parent = TableId::new_v7();
    db2.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_child),
        api_name: ApiName::new("child10")?,
        display_name: DisplayName::new("Child10")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_cval),
                api_name: ApiName::new("val")?,
                display_name: DisplayName::new("Val")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_cu),
                api_name: ApiName::new("u")?,
                display_name: DisplayName::new("U")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    create_simple_table(
        &db2,
        t_parent,
        ColumnId::new_v7(),
        "parent10",
        "Parent10",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let rel2 = RelationId::new_v7();
    db2.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel2),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_child,
        target_table_id: t_parent,
        api_name: ApiName::new("parent")?,
        display_name: DisplayName::new("Parent")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("children")?),
        reverse_display_name: Some(DisplayName::new("Children")?),
    })))?;
    let c_rsum = ColumnId::new_v7();
    let c_rcnt = ColumnId::new_v7();
    db2.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parent,
        column: Box::new(ColumnSpec {
            column_id: Some(c_rsum),
            api_name: ApiName::new("r_sum")?,
            display_name: DisplayName::new("R Sum")?,
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(skra_model::RollupConfig {
                    relation_id: rel2,
                    direction: skra_model::RelationDirection::Reverse,
                    agg: skra_model::RollupAgg::Sum,
                    target_column_id: Some(c_cval),
                    filter: None,
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db2.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parent,
        column: Box::new(ColumnSpec {
            column_id: Some(c_rcnt),
            api_name: ApiName::new("r_cnt")?,
            display_name: DisplayName::new("R Cnt")?,
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(skra_model::RollupConfig {
                    relation_id: rel2,
                    direction: skra_model::RelationDirection::Reverse,
                    agg: skra_model::RollupAgg::Count,
                    target_column_id: None,
                    filter: Some(Box::new(skra_model::FilterExpr::Predicate(
                        skra_model::Predicate::IsNotNull {
                            column: skra_model::ColumnRef::User(c_cval),
                        },
                    ))),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    db2.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_parent,
        column_id: c_rsum,
    })))?;
    db2.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_parent,
        column_id: c_rcnt,
    })))?;
    advance_wall_ms();
    db2.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_child,
        column_id: c_cval,
    })))?;
    advance_wall_ms();
    db2.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t_child,
        column_id: c_cu,
        new_api_name: ApiName::new("u2")?,
    })))?;
    advance_wall_ms();
    db2.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t_parent,
    })))?;
    let eng2 = SyncEngine::new(&db2, key.clone(), &backend2, SyncPolicy::default());
    let _ = eng2.create_checkpoint()?;
    let db2_dst = make_paired_db(&tmp.path().join("r10_2_dst"), db_id, "r10-2-b")?;
    let eng2_dst = SyncEngine::new(&db2_dst, key.clone(), &backend2, SyncPolicy::default());
    let r2 = eng2_dst.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(r2.ops_deferred, 0);
    assert_eq!(db2_dst.pending_sync_ops_count()?, 0);

    // 3. Round-10 Counterexample 3: Rename-then-Archive on A + reuse pre-rename api/display name!
    let backend3 = MemoryBackend::new();
    let db3_a = make_paired_db(&tmp.path().join("r10_3_a"), db_id, "r10-3-a")?;
    let db3_b = make_paired_db(&tmp.path().join("r10_3_b"), db_id, "r10-3-b")?;
    let t3 = TableId::new_v7();
    let c3_1 = ColumnId::new_v7();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t3),
        api_name: ApiName::new("r10_t3")?,
        display_name: DisplayName::new("R10 T3")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c3_1),
            api_name: ApiName::new("a")?,
            display_name: DisplayName::new("Total")?,
            field_type: FieldType::Integer,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;
    let eng3_a = SyncEngine::new(&db3_a, key.clone(), &backend3, SyncPolicy::default());
    let eng3_b = SyncEngine::new(&db3_b, key.clone(), &backend3, SyncPolicy::default());
    eng3_a.sync(SyncApproval::default())?;
    eng3_b.sync(SyncApproval::default())?;
    advance_wall_ms();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t3,
        column_id: c3_1,
        new_api_name: ApiName::new("x")?,
    })))?;
    db3_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnDisplay {
        table_id: t3,
        column_id: c3_1,
        new_display_name: DisplayName::new("Old Total")?,
    })))?;
    advance_wall_ms();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t3,
        column_id: c3_1,
    })))?;
    advance_wall_ms();
    let c3_fa = ColumnId::new_v7();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t3,
        column: Box::new(ColumnSpec {
            column_id: Some(c3_fa),
            api_name: ApiName::new("a")?,
            display_name: DisplayName::new("Total")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "1 + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let _ = eng3_a.create_checkpoint()?;
    let r3 = eng3_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(r3.ops_deferred, 0);
    assert_eq!(r3.conflicts_recorded, 0);
    let fa_b = db3_b
        .catalog()?
        .columns
        .into_iter()
        .find(|c| c.id == c3_fa)
        .ok_or("missing c3_fa")?;
    assert_eq!(fa_b.api_name.as_str(), "a");
    assert_eq!(fa_b.display_name.as_str(), "Total");

    // 4. Round-10 Counterexample 4: archived formula whose original target column was archived
    //    and replaced by a new formula of the same api_name is pruned instead of silently rebinding!
    let backend4 = MemoryBackend::new();
    let db4 = make_paired_db(&tmp.path().join("r10_4_src"), db_id, "r10-4-a")?;
    let t_d4 = TableId::new_v7();
    let t_e4 = TableId::new_v7();
    let c4_a = ColumnId::new_v7();
    create_simple_table(
        &db4,
        t_d4,
        ColumnId::new_v7(),
        "dept4",
        "Dept4",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db4,
        t_e4,
        c4_a,
        "emp4",
        "Emp4",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    db4.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_e4,
        target_table_id: t_d4,
        api_name: ApiName::new("dept")?,
        display_name: DisplayName::new("Dept")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("emps")?),
        reverse_display_name: Some(DisplayName::new("Emps")?),
    })))?;
    let c4_farch = ColumnId::new_v7();
    db4.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_e4,
        column: Box::new(ColumnSpec {
            column_id: Some(c4_farch),
            api_name: ApiName::new("f_arch")?,
            display_name: DisplayName::new("F Arch")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.val ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    db4.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_e4,
        column_id: c4_farch,
    })))?;
    advance_wall_ms();
    db4.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_e4,
        column_id: c4_a,
    })))?;
    advance_wall_ms();
    db4.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_e4,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("val")?,
            display_name: DisplayName::new("Val New")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "1 + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    db4.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_d4,
        column: Box::new(ColumnSpec {
            column_id: Some(ColumnId::new_v7()),
            api_name: ApiName::new("emp_cnt")?,
            display_name: DisplayName::new("Emp Cnt")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.emps.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let eng4 = SyncEngine::new(&db4, key.clone(), &backend4, SyncPolicy::default());
    let _ = eng4.create_checkpoint()?;
    let db4_dst = make_paired_db(&tmp.path().join("r10_4_dst"), db_id, "r10-4-b")?;
    let eng4_dst = SyncEngine::new(&db4_dst, key, &backend4, SyncPolicy::default());
    let r4 = eng4_dst.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(r4.ops_deferred, 0);
    assert_eq!(db4_dst.pending_sync_ops_count()?, 0);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn loop11_f022_pareto_bounds_2peer_archived_target_archived_whole_row_and_pruned_non_empty()
-> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Round-11 Counterexample 1: Multi-branch DAG (`D -> F1` archived at T+3, `D -> G1..G4`
    //    archived at T+4, `T_main` archived at T+5, `T_remote.u` renamed at T+0) -> 0 deferred ops!
    let backend1 = MemoryBackend::new();
    let db1 = make_paired_db(&tmp.path().join("r11_1_src"), db_id, "r11-1-a")?;
    let t_rem = TableId::new_v7();
    let c_rem_a = ColumnId::new_v7();
    let c_rem_u = ColumnId::new_v7();
    db1.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_rem),
        api_name: ApiName::new("rem11")?,
        display_name: DisplayName::new("Rem11")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_rem_a),
                api_name: ApiName::new("a")?,
                display_name: DisplayName::new("A")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_rem_u),
                api_name: ApiName::new("u")?,
                display_name: DisplayName::new("U")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let t_main = TableId::new_v7();
    create_simple_table(
        &db1,
        t_main,
        ColumnId::new_v7(),
        "main11",
        "Main11",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    db1.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t_main,
        target_table_id: t_rem,
        api_name: ApiName::new("r")?,
        display_name: DisplayName::new("R")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    let add_int_f =
        |api: &str, disp: &str, src: &str| -> Result<ColumnId, Box<dyn std::error::Error>> {
            let cid = ColumnId::new_v7();
            db1.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
                table_id: t_main,
                column: Box::new(ColumnSpec {
                    column_id: Some(cid),
                    api_name: ApiName::new(api)?,
                    display_name: DisplayName::new(disp)?,
                    field_type: FieldType::Formula,
                    type_config: TypeConfig {
                        formula: Some(FormulaConfig {
                            source: src.to_owned(),
                            result_type: FormulaResultType::Integer,
                            decimal_scale: 0,
                            volatile: false,
                            dependencies: Vec::new(),
                        }),
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                }),
            })))?;
            Ok(cid)
        };
    let _c_d = add_int_f("d", "D", "(row.r?.a ?? 0) + 1")?;
    let c_f1 = add_int_f("f1", "F1", "(row.d ?? 0) + 1")?;
    let _c_g1 = add_int_f("g1", "G1", "(row.d ?? 0) + 2")?;
    let _c_g2 = add_int_f("g2", "G2", "(row.g1 ?? 0) + 1")?;
    let _c_g3 = add_int_f("g3", "G3", "(row.g2 ?? 0) + 1")?;
    let c_g4 = add_int_f("g4", "G4", "(row.g3 ?? 0) + 1")?;

    advance_wall_ms();
    db1.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t_rem,
        column_id: c_rem_u,
        new_api_name: ApiName::new("u2")?,
    })))?;
    let _ = db1.execute(Command::InsertRecord {
        table_id: t_rem,
        record_id: None,
        values: BTreeMap::from([(c_rem_a, CellValue::Integer(1))]),
    })?;
    let _ = db1.execute(Command::InsertRecord {
        table_id: t_rem,
        record_id: None,
        values: BTreeMap::from([(c_rem_a, CellValue::Integer(2))]),
    })?;
    db1.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_main,
        column_id: c_f1,
    })))?;
    db1.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_main,
        column_id: c_g4,
    })))?;
    db1.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t_main,
    })))?;
    let eng1 = SyncEngine::new(&db1, key.clone(), &backend1, SyncPolicy::default());
    let _ = eng1.create_checkpoint()?;
    let db1_dst = make_paired_db(&tmp.path().join("r11_1_dst"), db_id, "r11-1-b")?;
    let eng1_dst = SyncEngine::new(&db1_dst, key.clone(), &backend1, SyncPolicy::default());
    let rep1 = eng1_dst.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep1.ops_deferred, 0);
    assert_eq!(db1_dst.pending_sync_ops_count()?, 0);

    // 2. Round-11 Counterexample 3: archived whole-row `dept.emp_cnt` + `emp.f_emp` archived and
    //    reused as `emp.f_new` ("f", "F") on non-empty DB B -> 0 conflicts, 0 deferred ops!
    let backend3 = MemoryBackend::new();
    let db3_a = make_paired_db(&tmp.path().join("r11_3_a"), db_id, "r11-3-a")?;
    let db3_b = make_paired_db(&tmp.path().join("r11_3_b"), db_id, "r11-3-b")?;
    let t3_dept = TableId::new_v7();
    let t3_emp = TableId::new_v7();
    let c3_a = ColumnId::new_v7();
    create_simple_table(
        &db3_a,
        t3_dept,
        ColumnId::new_v7(),
        "dept11",
        "Dept11",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db3_a,
        t3_emp,
        c3_a,
        "emp11",
        "Emp11",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    db3_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t3_emp,
        target_table_id: t3_dept,
        api_name: ApiName::new("dept")?,
        display_name: DisplayName::new("Dept")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("emps")?),
        reverse_display_name: Some(DisplayName::new("Emps")?),
    })))?;
    let c3_femp = ColumnId::new_v7();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t3_emp,
        column: Box::new(ColumnSpec {
            column_id: Some(c3_femp),
            api_name: ApiName::new("f")?,
            display_name: DisplayName::new("F")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.val ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let eng3_a = SyncEngine::new(&db3_a, key.clone(), &backend3, SyncPolicy::default());
    let eng3_b = SyncEngine::new(&db3_b, key.clone(), &backend3, SyncPolicy::default());
    eng3_a.sync(SyncApproval::default())?;
    eng3_b.sync(SyncApproval::default())?;

    advance_wall_ms();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t3_emp,
        column_id: c3_femp,
    })))?;
    advance_wall_ms();
    let c3_fnew = ColumnId::new_v7();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t3_emp,
        column: Box::new(ColumnSpec {
            column_id: Some(c3_fnew),
            api_name: ApiName::new("f")?,
            display_name: DisplayName::new("F")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "1 + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    let c3_empcnt = ColumnId::new_v7();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t3_dept,
        column: Box::new(ColumnSpec {
            column_id: Some(c3_empcnt),
            api_name: ApiName::new("emp_cnt")?,
            display_name: DisplayName::new("Emp Cnt")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.emps.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t3_dept,
        column_id: c3_empcnt,
    })))?;
    let _ = eng3_a.create_checkpoint()?;
    let rep3 = eng3_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep3.ops_deferred, 0);
    assert_eq!(rep3.conflicts_recorded, 0);
    let fnew_b = db3_b
        .catalog()?
        .columns
        .into_iter()
        .find(|c| c.id == c3_fnew)
        .ok_or("missing fnew")?;
    assert_eq!(fnew_b.api_name.as_str(), "f");
    assert_eq!(fnew_b.display_name.as_str(), "F");

    // 3. Round-11 Counterexample 4: Pruned archived formula on non-empty DB B (`pruned_archive_ops`)!
    let backend4 = MemoryBackend::new();
    let db4_a = make_paired_db(&tmp.path().join("r11_4_a"), db_id, "r11-4-a")?;
    let db4_b = make_paired_db(&tmp.path().join("r11_4_b"), db_id, "r11-4-b")?;
    let t4 = TableId::new_v7();
    let c4_val = ColumnId::new_v7();
    create_simple_table(
        &db4_a,
        t4,
        c4_val,
        "emp11_4",
        "Emp11 4",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    let c4_farch = ColumnId::new_v7();
    db4_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t4,
        column: Box::new(ColumnSpec {
            column_id: Some(c4_farch),
            api_name: ApiName::new("f_arch")?,
            display_name: DisplayName::new("F Arch")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.val ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let eng4_a = SyncEngine::new(&db4_a, key.clone(), &backend4, SyncPolicy::default());
    let eng4_b = SyncEngine::new(&db4_b, key.clone(), &backend4, SyncPolicy::default());
    eng4_a.sync(SyncApproval::default())?;
    eng4_b.sync(SyncApproval::default())?;

    advance_wall_ms();
    db4_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t4,
        column_id: c4_farch,
    })))?;
    advance_wall_ms();
    db4_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t4,
        column_id: c4_val,
    })))?;
    advance_wall_ms();
    let c4_val_new = ColumnId::new_v7();
    db4_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t4,
        column: Box::new(ColumnSpec {
            column_id: Some(c4_val_new),
            api_name: ApiName::new("val")?,
            display_name: DisplayName::new("Val New")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "1 + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let _ = eng4_a.create_checkpoint()?;
    let rep4_b = eng4_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep4_b.ops_deferred, 0);
    assert_eq!(rep4_b.conflicts_recorded, 0);
    assert_eq!(db4_b.pending_sync_ops_count()?, 0);
    let db4_fresh = make_paired_db(&tmp.path().join("r11_4_fresh"), db_id, "r11-4-c")?;
    let eng4_fresh = SyncEngine::new(&db4_fresh, key.clone(), &backend4, SyncPolicy::default());
    let rep4_fresh = eng4_fresh.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep4_fresh.ops_deferred, 0);
    assert_eq!(db4_fresh.pending_sync_ops_count()?, 0);

    // 4. Round-11 Counterexample 2: 2-peer offline `ArchiveTable(dept)` + `RenameColumnApi(emp.u)`
    //    + `ArchiveColumn(emp.f)` where `emp.f` uses `row.dept?.a` -> 0 deferred ops!
    let backend2 = MemoryBackend::new();
    let db2_a = make_paired_db(&tmp.path().join("r11_2_a"), db_id, "r11-2-a")?;
    let db2_b = make_paired_db(&tmp.path().join("r11_2_b"), db_id, "r11-2-b")?;
    let t2_dept = TableId::new_v7();
    let c2_dept_a = ColumnId::new_v7();
    create_simple_table(
        &db2_a,
        t2_dept,
        c2_dept_a,
        "dept2",
        "Dept2",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    let t2_emp = TableId::new_v7();
    let c2_emp_u = ColumnId::new_v7();
    create_simple_table(
        &db2_a,
        t2_emp,
        c2_emp_u,
        "emp2",
        "Emp2",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    db2_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(ColumnId::new_v7()),
        source_table_id: t2_emp,
        target_table_id: t2_dept,
        api_name: ApiName::new("dept")?,
        display_name: DisplayName::new("Dept")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    let eng2_a = SyncEngine::new(&db2_a, key.clone(), &backend2, SyncPolicy::default());
    let eng2_b = SyncEngine::new(&db2_b, key.clone(), &backend2, SyncPolicy::default());
    eng2_a.sync(SyncApproval::default())?;
    eng2_b.sync(SyncApproval::default())?;

    // Offline divergence: Peer A adds `emp.f` at T0 while Peer B hasn't seen it; Peer B archives
    // `dept` at T1; Peer A renames `emp.u` at T2 then archives `emp.f` at T3.
    advance_wall_ms();
    let c2_emp_f = ColumnId::new_v7();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t2_emp,
        column: Box::new(ColumnSpec {
            column_id: Some(c2_emp_f),
            api_name: ApiName::new("f")?,
            display_name: DisplayName::new("F")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.dept?.val ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    db2_b.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t2_dept,
    })))?;
    advance_wall_ms();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t2_emp,
        column_id: c2_emp_u,
        new_api_name: ApiName::new("u2")?,
    })))?;
    advance_wall_ms();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t2_emp,
        column_id: c2_emp_f,
    })))?;
    eng2_b.sync(SyncApproval::default())?;
    eng2_a.sync(SyncApproval::default())?;
    let _ = eng2_a.create_checkpoint()?;

    let db2_fresh = make_paired_db(&tmp.path().join("r11_2_fresh"), db_id, "r11-2-c")?;
    let eng2_fresh = SyncEngine::new(&db2_fresh, key, &backend2, SyncPolicy::default());
    let rep2_fresh = eng2_fresh.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep2_fresh.ops_deferred, 0);
    assert_eq!(db2_fresh.pending_sync_ops_count()?, 0);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn loop12_f022_archived_table_rename_reuse_and_mn_archive_hlc() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Round-12 Counterexample 1: Rename column inside table T, add formula referencing new
    //    name, then archive T -> non-empty DB B restores cleanly with 0 deferred ops and new name.
    let backend1 = MemoryBackend::new();
    let db1_a = make_paired_db(&tmp.path().join("r12_1_a"), db_id, "r12-1-a")?;
    let db1_b = make_paired_db(&tmp.path().join("r12_1_b"), db_id, "r12-1-b")?;
    let t1 = TableId::new_v7();
    let c1 = ColumnId::new_v7();
    create_simple_table(
        &db1_a,
        t1,
        c1,
        "tbl12_1",
        "Tbl12 1",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    let eng1_a = SyncEngine::new(&db1_a, key.clone(), &backend1, SyncPolicy::default());
    let eng1_b = SyncEngine::new(&db1_b, key.clone(), &backend1, SyncPolicy::default());
    eng1_a.sync(SyncApproval::default())?;
    eng1_b.sync(SyncApproval::default())?;

    advance_wall_ms();
    db1_a.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
        table_id: t1,
        column_id: c1,
        new_api_name: ApiName::new("new_val")?,
    })))?;
    advance_wall_ms();
    let f1 = ColumnId::new_v7();
    db1_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t1,
        column: Box::new(ColumnSpec {
            column_id: Some(f1),
            api_name: ApiName::new("f")?,
            display_name: DisplayName::new("F")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "(row.new_val ?? 0) + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    db1_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t1,
    })))?;
    let _ = eng1_a.create_checkpoint()?;
    let rep1 = eng1_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep1.ops_deferred, 0);
    assert_eq!(rep1.conflicts_recorded, 0);
    assert_eq!(db1_b.pending_sync_ops_count()?, 0);
    let cat1_b = db1_b.catalog()?;
    let c1_b = cat1_b
        .columns
        .iter()
        .find(|c| c.id == c1)
        .ok_or("missing c1")?;
    assert_eq!(c1_b.api_name.as_str(), "new_val");
    assert!(cat1_b.columns.iter().any(|c| c.id == f1));

    // 2. Round-12 Counterexample 2: Archive c1 ("val"/"Val"), reuse "val"/"Val" for formula c2,
    //    then archive T -> non-empty DB B restores cleanly with 0 conflicts and exact name "val".
    let backend2 = MemoryBackend::new();
    let db2_a = make_paired_db(&tmp.path().join("r12_2_a"), db_id, "r12-2-a")?;
    let db2_b = make_paired_db(&tmp.path().join("r12_2_b"), db_id, "r12-2-b")?;
    let t2 = TableId::new_v7();
    let c2_old = ColumnId::new_v7();
    create_simple_table(
        &db2_a,
        t2,
        c2_old,
        "tbl12_2",
        "Tbl12 2",
        FieldType::Integer,
        ColumnConstraints::default(),
        None,
    )?;
    let eng2_a = SyncEngine::new(&db2_a, key.clone(), &backend2, SyncPolicy::default());
    let eng2_b = SyncEngine::new(&db2_b, key.clone(), &backend2, SyncPolicy::default());
    eng2_a.sync(SyncApproval::default())?;
    eng2_b.sync(SyncApproval::default())?;

    advance_wall_ms();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t2,
        column_id: c2_old,
    })))?;
    advance_wall_ms();
    let c2_new = ColumnId::new_v7();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t2,
        column: Box::new(ColumnSpec {
            column_id: Some(c2_new),
            api_name: ApiName::new("val")?,
            display_name: DisplayName::new("Val")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "1 + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    advance_wall_ms();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t2,
    })))?;
    let _ = eng2_a.create_checkpoint()?;
    let rep2 = eng2_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep2.ops_deferred, 0);
    assert_eq!(rep2.conflicts_recorded, 0);
    let c2_new_b = db2_b
        .catalog()?
        .columns
        .into_iter()
        .find(|c| c.id == c2_new)
        .ok_or("missing c2_new")?;
    assert_eq!(c2_new_b.api_name.as_str(), "val");
    assert_eq!(c2_new_b.display_name.as_str(), "Val");

    // 3. Round-12 Counterexample 3: M:N ArchiveColumn -> RestoreColumn -> sync -> ArchiveRelation
    //    -> checkpoint -> non-empty DB B must archive M:N relation and source column cleanly!
    let backend3 = MemoryBackend::new();
    let db3_a = make_paired_db(&tmp.path().join("r12_3_a"), db_id, "r12-3-a")?;
    let db3_b = make_paired_db(&tmp.path().join("r12_3_b"), db_id, "r12-3-b")?;
    let t3_src = TableId::new_v7();
    let t3_dst = TableId::new_v7();
    create_simple_table(
        &db3_a,
        t3_src,
        ColumnId::new_v7(),
        "src12",
        "Src12",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db3_a,
        t3_dst,
        ColumnId::new_v7(),
        "dst12",
        "Dst12",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let r3 = RelationId::new_v7();
    let c3_src = ColumnId::new_v7();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(r3),
        source_column_id: Some(c3_src),
        source_table_id: t3_src,
        target_table_id: t3_dst,
        api_name: ApiName::new("tags")?,
        display_name: DisplayName::new("Tags")?,
        kind: RelationKind::ManyToMany,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    advance_wall_ms();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t3_src,
        column_id: c3_src,
    })))?;
    advance_wall_ms();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::RestoreColumn {
        table_id: t3_src,
        column_id: c3_src,
    })))?;
    let eng3_a = SyncEngine::new(&db3_a, key.clone(), &backend3, SyncPolicy::default());
    let eng3_b = SyncEngine::new(&db3_b, key, &backend3, SyncPolicy::default());
    eng3_a.sync(SyncApproval::default())?;
    eng3_b.sync(SyncApproval::default())?;

    advance_wall_ms();
    db3_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveRelation {
        relation_id: r3,
    })))?;
    let _ = eng3_a.create_checkpoint()?;
    let rep3 = eng3_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep3.ops_deferred, 0);
    assert_eq!(rep3.conflicts_recorded, 0);
    let cat3_b = db3_b.catalog()?;
    let rel3_b = cat3_b
        .relations
        .iter()
        .find(|r| r.id == r3)
        .ok_or("missing r3")?;
    let col3_b = cat3_b
        .columns
        .iter()
        .find(|c| c.id == c3_src)
        .ok_or("missing c3_src")?;
    assert!(rel3_b.archived_at.is_some());
    assert!(col3_b.archived_at.is_some());
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn loop13_f022_all_5_counterexamples_and_local_unsynced_rebootstrap() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Counterexample 1: Soft-deleted row + active row sharing a Unique(Hard) value restore
    //    onto fresh empty DB with ZERO data loss, ZERO conflicts, ZERO quarantined cells!
    let backend1 = MemoryBackend::new();
    let db1_a = make_paired_db(&tmp.path().join("r13_1_a"), db_id, "r13-1-a")?;
    let t1 = TableId::new_v7();
    let c1_email = ColumnId::new_v7();
    create_simple_table(
        &db1_a,
        t1,
        c1_email,
        "users13",
        "Users13",
        FieldType::Text,
        ColumnConstraints {
            unique: Some(Enforcement::Hard),
            ..ColumnConstraints::default()
        },
        None,
    )?;
    let r1_del = db1_a
        .execute(Command::InsertRecord {
            table_id: t1,
            record_id: None,
            values: BTreeMap::from([(c1_email, CellValue::Text("alice@example.com".to_owned()))]),
        })?
        .record_id
        .ok_or("r1_del")?;
    db1_a.execute(Command::SoftDeleteRecord {
        table_id: t1,
        record_id: r1_del,
    })?;
    let r1_act = db1_a
        .execute(Command::InsertRecord {
            table_id: t1,
            record_id: None,
            values: BTreeMap::from([(c1_email, CellValue::Text("alice@example.com".to_owned()))]),
        })?
        .record_id
        .ok_or("r1_act")?;
    let eng1_a = SyncEngine::new(&db1_a, key.clone(), &backend1, SyncPolicy::default());
    let _ = eng1_a.create_checkpoint()?;
    let db1_c = make_paired_db(&tmp.path().join("r13_1_c"), db_id, "r13-1-c")?;
    let eng1_c = SyncEngine::new(&db1_c, key.clone(), &backend1, SyncPolicy::default());
    let rep1 = eng1_c.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep1.ops_deferred, 0);
    assert_eq!(rep1.conflicts_recorded, 0);
    assert_eq!(rep1.quarantined_cells, 0);
    let rec_del = db1_c
        .get_record(t1, r1_del, true)?
        .ok_or("missing r1_del")?;
    assert!(rec_del.deleted_at.is_some());
    assert_eq!(
        rec_del.values.get(&c1_email),
        Some(&CellValue::Text("alice@example.com".to_owned()))
    );
    let rec_act = db1_c
        .get_record(t1, r1_act, false)?
        .ok_or("missing r1_act")?;
    assert_eq!(
        rec_act.values.get(&c1_email),
        Some(&CellValue::Text("alice@example.com".to_owned()))
    );

    // 2. Counterexamples 2, 3, 4 + Unsynced Local Edit Preservation on Non-Empty DB B:
    //    - Base column AddColumn (`score`) + data
    //    - ArchiveTable(T1) + CreateTable(T2 with same name "tasks"/"Tasks")
    //    - ArchiveColumn -> sync -> RestoreColumn + Formula depending on restored column
    //    - Local unsynced edit on DB B MUST survive atomic re-bootstrap AND push cleanly back to A!
    let backend2 = MemoryBackend::new();
    let db2_a = make_paired_db(&tmp.path().join("r13_2_a"), db_id, "r13-2-a")?;
    let db2_b = make_paired_db(&tmp.path().join("r13_2_b"), db_id, "r13-2-b")?;
    let t2_tasks = TableId::new_v7();
    let c2_title = ColumnId::new_v7();
    create_simple_table(
        &db2_a,
        t2_tasks,
        c2_title,
        "tasks",
        "Tasks",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let t2_items = TableId::new_v7();
    let c2_name = ColumnId::new_v7();
    create_simple_table(
        &db2_a,
        t2_items,
        c2_name,
        "items",
        "Items",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let eng2_a = SyncEngine::new(&db2_a, key.clone(), &backend2, SyncPolicy::default());
    let eng2_b = SyncEngine::new(&db2_b, key.clone(), &backend2, SyncPolicy::default());
    eng2_a.sync(SyncApproval::default())?;
    eng2_b.sync(SyncApproval::default())?;

    // Archive c2_name and sync so DB B has c2_name archived.
    advance_wall_ms();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t2_items,
        column_id: c2_name,
    })))?;
    eng2_a.sync(SyncApproval::default())?;
    eng2_b.sync(SyncApproval::default())?;

    // Now on A: RestoreColumn(c2_name), AddColumn(base Integer `score`), AddColumn(Formula),
    // ArchiveTable(t2_tasks) + CreateTable(t2_tasks2 with reused "tasks"/"Tasks").
    advance_wall_ms();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::RestoreColumn {
        table_id: t2_items,
        column_id: c2_name,
    })))?;
    let c2_score = ColumnId::new_v7();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t2_items,
        column: Box::new(ColumnSpec {
            column_id: Some(c2_score),
            api_name: ApiName::new("score")?,
            display_name: DisplayName::new("Score")?,
            field_type: FieldType::Integer,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let c2_f = ColumnId::new_v7();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t2_items,
        column: Box::new(ColumnSpec {
            column_id: Some(c2_f),
            api_name: ApiName::new("label")?,
            display_name: DisplayName::new("Label")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "String(row.val ?? '') + ':' + String(row.score ?? 0)".to_owned(),
                    result_type: FormulaResultType::Text,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let r2_a = db2_a
        .execute(Command::InsertRecord {
            table_id: t2_items,
            record_id: None,
            values: BTreeMap::from([
                (c2_name, CellValue::Text("alpha".to_owned())),
                (c2_score, CellValue::Integer(42)),
            ]),
        })?
        .record_id
        .ok_or("r2_a")?;
    advance_wall_ms();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t2_tasks,
    })))?;
    advance_wall_ms();
    let t2_tasks2 = TableId::new_v7();
    create_simple_table(
        &db2_a,
        t2_tasks2,
        ColumnId::new_v7(),
        "tasks",
        "Tasks",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    eng2_a.push(SyncApproval::default())?;
    let _ = eng2_a.create_checkpoint()?;

    // Concurrently on DB B (offline, unpushed!): insert a local row into t2_items.
    let r2_b_local = db2_b
        .execute(Command::InsertRecord {
            table_id: t2_items,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("r2_b_local")?;

    let rep2 = eng2_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep2.ops_deferred, 0);
    assert_eq!(rep2.conflicts_recorded, 0);
    assert_eq!(db2_b.pending_sync_ops_count()?, 0);
    let cat2_b = db2_b.catalog()?;
    let tasks2_b = cat2_b
        .tables
        .iter()
        .find(|t| t.id == t2_tasks2)
        .ok_or("missing tasks2")?;
    assert_eq!(tasks2_b.api_name.as_str(), "tasks");
    assert_eq!(tasks2_b.display_name.as_str(), "Tasks");
    let c2_name_b = cat2_b
        .columns
        .iter()
        .find(|c| c.id == c2_name)
        .ok_or("missing c2_name")?;
    assert!(c2_name_b.archived_at.is_none());
    let rec2_a_on_b = db2_b
        .get_record(t2_items, r2_a, false)?
        .ok_or("missing r2_a")?;
    assert_eq!(
        rec2_a_on_b.values.get(&c2_score),
        Some(&CellValue::Integer(42))
    );
    assert_eq!(
        rec2_a_on_b.values.get(&c2_f),
        Some(&CellValue::Text("alpha:42".to_owned()))
    );
    // DB B's unpushed local row survived atomic re-bootstrap AND syncs back to DB A!
    assert!(db2_b.get_record(t2_items, r2_b_local, false)?.is_some());
    eng2_b.sync(SyncApproval::default())?;
    eng2_a.sync(SyncApproval::default())?;
    assert!(db2_a.get_record(t2_items, r2_b_local, false)?.is_some());

    // 3. Counterexample 5: 2-peer offline ArchiveRelation(r) at t1 + UpdateColumnConstraints(c_rel)
    //    at t2 > t1 -> fresh empty DB C restores cleanly with 0 deferred ops & preserved constraints!
    let backend5 = MemoryBackend::new();
    let db5_a = make_paired_db(&tmp.path().join("r13_5_a"), db_id, "r13-5-a")?;
    let db5_b = make_paired_db(&tmp.path().join("r13_5_b"), db_id, "r13-5-b")?;
    let t5_dst = TableId::new_v7();
    let t5_src = TableId::new_v7();
    create_simple_table(
        &db5_a,
        t5_dst,
        ColumnId::new_v7(),
        "dst13",
        "Dst13",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    create_simple_table(
        &db5_a,
        t5_src,
        ColumnId::new_v7(),
        "src13",
        "Src13",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let r5 = RelationId::new_v7();
    let c5_rel = ColumnId::new_v7();
    db5_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(r5),
        source_column_id: Some(c5_rel),
        source_table_id: t5_src,
        target_table_id: t5_dst,
        api_name: ApiName::new("parent")?,
        display_name: DisplayName::new("Parent")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    let eng5_a = SyncEngine::new(&db5_a, key.clone(), &backend5, SyncPolicy::default());
    let eng5_b = SyncEngine::new(&db5_b, key.clone(), &backend5, SyncPolicy::default());
    eng5_a.sync(SyncApproval::default())?;
    eng5_b.sync(SyncApproval::default())?;

    advance_wall_ms();
    db5_b.execute(Command::Schema(Box::new(SchemaOp::ArchiveRelation {
        relation_id: r5,
    })))?;
    advance_wall_ms();
    db5_a.execute(Command::Schema(Box::new(
        SchemaOp::UpdateColumnConstraints {
            table_id: t5_src,
            column_id: c5_rel,
            new_constraints: ColumnConstraints {
                required: Some(Enforcement::Soft),
                ..ColumnConstraints::default()
            },
        },
    )))?;
    eng5_b.sync(SyncApproval::default())?;
    eng5_a.sync(SyncApproval::default())?;
    let _ = eng5_a.create_checkpoint()?;

    let db5_c = make_paired_db(&tmp.path().join("r13_5_c"), db_id, "r13-5-c")?;
    let eng5_c = SyncEngine::new(&db5_c, key, &backend5, SyncPolicy::default());
    let rep5 = eng5_c.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep5.ops_deferred, 0);
    assert_eq!(db5_c.pending_sync_ops_count()?, 0);
    let c5_on_c = db5_c
        .catalog()?
        .columns
        .into_iter()
        .find(|c| c.id == c5_rel)
        .ok_or("missing c5_rel")?;
    assert!(c5_on_c.archived_at.is_some());
    assert_eq!(c5_on_c.constraints.required, Some(Enforcement::Soft));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn loop14_f022_schema_hlc_replace_stale_ckpt_carryover_lan_wm_query_cache_and_quarantine()
-> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Round-14 Counterexample 1: ReorderColumns offline on B (earlier T1) vs ArchiveColumn +
    //    checkpoint on A (later T2) with active whole-row `rel.*` formula -> A, B, and fresh C
    //    ALL converge to B's ReorderColumns order (no fabricated synthetic HLC survives!).
    let backend1 = MemoryBackend::new();
    let db1_a = make_paired_db(&tmp.path().join("r14_1_a"), db_id, "r14-1-a")?;
    let db1_b = make_paired_db(&tmp.path().join("r14_1_b"), db_id, "r14-1-b")?;
    let t1_p = TableId::new_v7();
    let c1_p1 = ColumnId::new_v7();
    let c1_p2 = ColumnId::new_v7();
    db1_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t1_p),
        api_name: ApiName::new("parent14")?,
        display_name: DisplayName::new("Parent14")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c1_p1),
                api_name: ApiName::new("p1")?,
                display_name: DisplayName::new("P1")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c1_p2),
                api_name: ApiName::new("p2")?,
                display_name: DisplayName::new("P2")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let t1_c = TableId::new_v7();
    let c1_c1 = ColumnId::new_v7();
    let c1_c2 = ColumnId::new_v7();
    db1_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t1_c),
        api_name: ApiName::new("child14")?,
        display_name: DisplayName::new("Child14")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c1_c1),
                api_name: ApiName::new("c1")?,
                display_name: DisplayName::new("C1")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c1_c2),
                api_name: ApiName::new("c2")?,
                display_name: DisplayName::new("C2")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let c1_rel = ColumnId::new_v7();
    db1_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(c1_rel),
        source_table_id: t1_c,
        target_table_id: t1_p,
        api_name: ApiName::new("parent")?,
        display_name: DisplayName::new("Parent")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("children")?),
        reverse_display_name: Some(DisplayName::new("Children")?),
    })))?;
    let c1_fwhole = ColumnId::new_v7();
    db1_a.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t1_p,
        column: Box::new(ColumnSpec {
            column_id: Some(c1_fwhole),
            api_name: ApiName::new("child_cnt")?,
            display_name: DisplayName::new("Child Cnt")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.children.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let eng1_a = SyncEngine::new(&db1_a, key.clone(), &backend1, SyncPolicy::default());
    let eng1_b = SyncEngine::new(&db1_b, key.clone(), &backend1, SyncPolicy::default());
    eng1_a.sync(SyncApproval::default())?;
    eng1_b.sync(SyncApproval::default())?;

    // Earlier offline reorder on B; later unrelated archive on A -> checkpoint!
    advance_wall_ms();
    db1_b.execute(Command::Schema(Box::new(SchemaOp::ReorderColumns {
        table_id: t1_c,
        ordered_column_ids: vec![c1_c2, c1_c1, c1_rel],
    })))?;
    advance_wall_ms();
    db1_a.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t1_p,
        column_id: c1_p2,
    })))?;
    let _ = eng1_a.create_checkpoint()?;
    let ver_before = db1_b.catalog()?.schema_version;
    let rep1_b = eng1_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep1_b.ops_deferred, 0);
    // Counterexample 3: schema_version strictly advances after non-empty re-bootstrap!
    assert!(db1_b.catalog()?.schema_version > ver_before);
    let order_b: Vec<ColumnId> = {
        let mut cols: Vec<_> = db1_b
            .catalog()?
            .columns
            .into_iter()
            .filter(|c| c.table_id == t1_c)
            .collect();
        cols.sort_by_key(|c| c.sort_order);
        cols.into_iter().map(|c| c.id).collect()
    };
    assert_eq!(order_b, vec![c1_c2, c1_c1, c1_rel]);

    // Fresh C restores checkpoint, then B pushes & A/C pull -> ALL THREE agree on column order!
    let db1_c = make_paired_db(&tmp.path().join("r14_1_c"), db_id, "r14-1-c")?;
    let eng1_c = SyncEngine::new(&db1_c, key.clone(), &backend1, SyncPolicy::default());
    eng1_c.restore_latest_checkpoint(SyncApproval::default())?;
    eng1_b.sync(SyncApproval::default())?;
    eng1_a.pull(SyncApproval::default())?;
    eng1_c.pull(SyncApproval::default())?;
    for db in [&db1_a, &db1_b, &db1_c] {
        let mut cols: Vec<_> = db
            .catalog()?
            .columns
            .into_iter()
            .filter(|c| c.table_id == t1_c)
            .collect();
        cols.sort_by_key(|c| c.sort_order);
        let ids: Vec<ColumnId> = cols.into_iter().map(|c| c.id).collect();
        assert_eq!(ids, vec![c1_c2, c1_c1, c1_rel]);
    }

    // 2. Round-14 Counterexample 2a + 4: Stale checkpoint (10 rows + quarantined cell issue)
    //    restored onto DB B which already synced batch 2 (50 more rows) + local child FK -> r11.
    let backend2 = MemoryBackend::new();
    let db2_a = make_paired_db(&tmp.path().join("r14_2_a"), db_id, "r14-2-a")?;
    let db2_b = make_paired_db(&tmp.path().join("r14_2_b"), db_id, "r14-2-b")?;
    let t2_p = TableId::new_v7();
    let c2_v = ColumnId::new_v7();
    create_simple_table(
        &db2_a,
        t2_p,
        c2_v,
        "p14",
        "P14",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let t2_ch = TableId::new_v7();
    create_simple_table(
        &db2_a,
        t2_ch,
        ColumnId::new_v7(),
        "ch14",
        "Ch14",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let c2_fk = ColumnId::new_v7();
    db2_a.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(c2_fk),
        source_table_id: t2_ch,
        target_table_id: t2_p,
        api_name: ApiName::new("p")?,
        display_name: DisplayName::new("P")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    // Create a quarantined cell issue via ChangeColumnType(Text -> Integer) on "not-an-int"!
    let r2_q = db2_a
        .execute(Command::InsertRecord {
            table_id: t2_p,
            record_id: None,
            values: BTreeMap::from([(c2_v, CellValue::Text("not-an-int".to_owned()))]),
        })?
        .record_id
        .ok_or("r2_q")?;
    for i in 1..10 {
        let _ = db2_a.execute(Command::InsertRecord {
            table_id: t2_p,
            record_id: None,
            values: BTreeMap::from([(c2_v, CellValue::Text(i.to_string()))]),
        })?;
    }
    db2_a.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: t2_p,
        column_id: c2_v,
        new_type: FieldType::Integer,
        new_config: TypeConfig::default(),
    })))?;
    assert_eq!(db2_a.list_cell_issues(Some(t2_p))?.len(), 1);

    let eng2_a = SyncEngine::new(&db2_a, key.clone(), &backend2, SyncPolicy::default());
    let eng2_b = SyncEngine::new(&db2_b, key.clone(), &backend2, SyncPolicy::default());
    eng2_a.push(SyncApproval::default())?;
    let _ckpt1 = eng2_a.create_checkpoint()?;

    // Batch 2 on A: 50 more rows (r11..r60); B syncs all 60 rows and adds unpushed FK -> r11.
    let mut r11_id = None;
    for i in 10..60 {
        let rid = db2_a
            .execute(Command::InsertRecord {
                table_id: t2_p,
                record_id: None,
                values: BTreeMap::from([(c2_v, CellValue::Integer(i))]),
            })?
            .record_id
            .ok_or("rid")?;
        if i == 10 {
            r11_id = Some(rid);
        }
    }
    let r11 = r11_id.ok_or("missing r11")?;
    eng2_a.push(SyncApproval {
        allow_start_fresh_push: true,
        ..SyncApproval::default()
    })?;
    eng2_b.sync(SyncApproval::default())?;
    assert_eq!(db2_b.list_active_records(t2_p)?.len(), 60);
    let b_child = db2_b
        .execute(Command::InsertRecord {
            table_id: t2_ch,
            record_id: None,
            values: BTreeMap::from([(c2_fk, CellValue::Relation(r11))]),
        })?
        .record_id
        .ok_or("b_child")?;

    // Restoring stale ckpt_1 (peer A wm=1) onto B (peer A wm=2) MUST fail-closed with
    // `SyncError::StaleCheckpoint`, leaving B's 60 rows, b_child FK, and watermarks untouched!
    let stale_err = eng2_b.restore_latest_checkpoint(SyncApproval::default());
    assert!(
        matches!(
            stale_err,
            Err(SyncError::StaleCheckpoint {
                ref peer_node_id,
                local_watermark: 2,
                checkpoint_watermark: 1,
            }) if peer_node_id == "r14-2-a"
        ),
        "expected StaleCheckpoint, got {stale_err:?}"
    );
    assert_eq!(db2_b.list_active_records(t2_p)?.len(), 60);
    let b_child_rec = db2_b.get_record(t2_ch, b_child, false)?.ok_or("b_child")?;
    assert_eq!(
        b_child_rec.values.get(&c2_fk),
        Some(&CellValue::Relation(r11))
    );
    assert_eq!(db2_b.list_cell_issues(Some(t2_p))?.len(), 1);
    assert_eq!(
        db2_b.list_peer_watermarks()?.get("r14-2-a").copied(),
        Some(2)
    );
    // Fresh C preserves the quarantined cell issue from ckpt_1!
    let db2_c = make_paired_db(&tmp.path().join("r14_2_c"), db_id, "r14-2-c")?;
    let eng2_c = SyncEngine::new(&db2_c, key.clone(), &backend2, SyncPolicy::default());
    let rep2_c = eng2_c.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep2_c.ops_deferred, 0);
    let issues_c = db2_c.list_cell_issues(Some(t2_p))?;
    assert_eq!(issues_c.len(), 1);
    assert_eq!(issues_c[0].record_id, r2_q);
    assert_eq!(
        issues_c[0].raw_value_json,
        "{\"type\":\"text\",\"value\":\"not-an-int\"}"
    );

    // Round-15 Counterexample 3: Peer A fixes quarantined r2_q -> 42 (clearing _skra_cell_issues)
    // and publishes newer ckpt_2 (wm=2). Non-empty B restores ckpt_2 -> r2_q == 42, 0 phantom
    // resurrected quarantine issues, AND B's local unpushed b_child FK -> r11 survives!
    advance_wall_ms();
    db2_a.execute(Command::UpdateRecord {
        table_id: t2_p,
        record_id: r2_q,
        patch: BTreeMap::from([(c2_v, CellValue::Integer(42))]),
    })?;
    assert_eq!(db2_a.list_cell_issues(Some(t2_p))?.len(), 0);
    let _ckpt2 = eng2_a.create_checkpoint()?;
    let rep2_b2 = eng2_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep2_b2.ops_deferred, 0);
    assert_eq!(db2_b.list_cell_issues(Some(t2_p))?.len(), 0);
    let r2_q_b = db2_b.get_record(t2_p, r2_q, false)?.ok_or("r2_q_b")?;
    assert_eq!(r2_q_b.values.get(&c2_v), Some(&CellValue::Integer(42)));
    let b_child_after = db2_b.get_record(t2_ch, b_child, false)?.ok_or("b_child")?;
    assert_eq!(
        b_child_after.values.get(&c2_fk),
        Some(&CellValue::Relation(r11))
    );

    // 3. Round-14 Counterexample 2b & 2c: Local PurgeTable never resurrected by checkpoint, AND
    //    LAN-synced local op overwritten by Peer A before checkpoint logs 0 false CellLww conflicts!
    let backend3 = MemoryBackend::new();
    let db3_a = make_paired_db(&tmp.path().join("r14_3_a"), db_id, "r14-3-a")?;
    let db3_b = make_paired_db(&tmp.path().join("r14_3_b"), db_id, "r14-3-b")?;
    let t3_live = TableId::new_v7();
    let c3_val = ColumnId::new_v7();
    create_simple_table(
        &db3_b,
        t3_live,
        c3_val,
        "live14",
        "Live14",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let t3_purge = TableId::new_v7();
    create_simple_table(
        &db3_b,
        t3_purge,
        ColumnId::new_v7(),
        "purge14",
        "Purge14",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let r3 = db3_b
        .execute(Command::InsertRecord {
            table_id: t3_live,
            record_id: None,
            values: BTreeMap::from([(c3_val, CellValue::Text("v1".to_owned()))]),
        })?
        .record_id
        .ok_or("r3")?;
    // Sync B -> A strictly over LAN (synced_batch remains NULL on B!).
    let lan_server = TcpListener::bind("127.0.0.1:0")?;
    let lan_addr = lan_server.local_addr()?;
    let key_srv = key.clone();
    let db3_a_path = tmp.path().join("r14_3_a");
    let srv_handle = std::thread::spawn(move || -> Result<(), String> {
        let (stream, _) = lan_server.accept().map_err(|e| e.to_string())?;
        let db_s = Database::open(&db3_a_path, skra_storage::StoragePolicy::default())
            .map_err(|e| e.to_string())?
            .db;
        let _ = sync_lan_responder(
            stream,
            &db_s,
            &key_srv,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    });
    let client_stream = TcpStream::connect(lan_addr)?;
    let _ = sync_lan_initiator(
        client_stream,
        &db3_b,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    srv_handle.join().map_err(|_| "lan thread panicked")??;

    // Peer A updates r3.val = "v2" and publishes a checkpoint (while t3_purge still exists on A).
    advance_wall_ms();
    db3_a.execute(Command::UpdateRecord {
        table_id: t3_live,
        record_id: r3,
        patch: BTreeMap::from([(c3_val, CellValue::Text("v2".to_owned()))]),
    })?;
    let eng3_a = SyncEngine::new(&db3_a, key.clone(), &backend3, SyncPolicy::default());
    let _ = eng3_a.create_checkpoint()?;

    // Concurrently on B: irreversibly archive + purge t3_purge locally!
    db3_b.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t3_purge,
    })))?;
    db3_b.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: t3_purge,
        confirm_irreversible: true,
    })))?;

    let eng3_b = SyncEngine::new(&db3_b, key.clone(), &backend3, SyncPolicy::default());
    let rep3_b = eng3_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep3_b.ops_deferred, 0);
    assert_eq!(rep3_b.conflicts_recorded, 0);
    assert_eq!(db3_b.list_conflicts(false)?.len(), 0);
    // t3_purge was NOT resurrected, and r3.val converged cleanly to "v2" with 0 false conflicts!
    assert!(!db3_b.catalog()?.tables.iter().any(|t| t.id == t3_purge));
    let r3_b = db3_b.get_record(t3_live, r3, false)?.ok_or("r3_b")?;
    assert_eq!(
        r3_b.values.get(&c3_val),
        Some(&CellValue::Text("v2".to_owned()))
    );

    // 4. Round-15 Counterexample 4: Fresh C restores Peer A's checkpoint (`lan_peer_watermarks`
    //    restored into `_skra_sync_peers.last_lan_op_seq`), then syncs with Peer B over LAN ->
    //    Peer B skips already-captured historical `"v1"` op -> ZERO spurious `CellLww` conflicts!
    let db3_c = make_paired_db(&tmp.path().join("r14_3_c"), db_id, "r14-3-c")?;
    let eng3_c = SyncEngine::new(&db3_c, key.clone(), &backend3, SyncPolicy::default());
    eng3_c.restore_latest_checkpoint(SyncApproval::default())?;
    assert!(db3_c.peer_lan_watermark(&NodeId::new("r14-3-b").ok_or("n")?)? > 0);
    let lan_srv2 = TcpListener::bind("127.0.0.1:0")?;
    let lan_addr2 = lan_srv2.local_addr()?;
    let key_srv2 = key.clone();
    let db3_b_path = tmp.path().join("r14_3_b");
    let srv_handle2 = std::thread::spawn(move || -> Result<(), String> {
        let (stream, _) = lan_srv2.accept().map_err(|e| e.to_string())?;
        let db_s = Database::open(&db3_b_path, skra_storage::StoragePolicy::default())
            .map_err(|e| e.to_string())?
            .db;
        let _ = sync_lan_responder(
            stream,
            &db_s,
            &key_srv2,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    });
    let cs2 = TcpStream::connect(lan_addr2)?;
    let lan_rep = sync_lan_initiator(
        cs2,
        &db3_c,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    srv_handle2.join().map_err(|_| "lan thread panicked")??;
    assert_eq!(lan_rep.conflicts_recorded, 0);
    assert_eq!(db3_c.list_conflicts(false)?.len(), 0);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn loop16_f022_pure_byo_3peer_no_lockout_and_ooo_applied_batches_guard() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();

    // 1. Round-16 Counterexample 1: Pure-BYO 3-peer sync (ZERO LAN ever used):
    //    - Peer A pushes batch 1 + creates ckpt_1 (peer_watermarks={A:1}, lan_wm={A:3}).
    //    - Fresh Peer B restores ckpt_1 (gets last_lan_op_seq[A]=3).
    //    - Peer C pulls A's batch 1 (and batch 2!) over BYO, adds local edits, pushes, creates ckpt_2.
    //    - Peer B restores ckpt_2 -> MUST SUCCEED (no StaleCheckpoint lockout!).
    let backend1 = MemoryBackend::new();
    let db1_a = make_paired_db(&tmp.path().join("r16_1_a"), db_id, "r16-1-a")?;
    let t1 = TableId::new_v7();
    let c1 = ColumnId::new_v7();
    create_simple_table(
        &db1_a,
        t1,
        c1,
        "notes16",
        "Notes16",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let _ = db1_a.execute(Command::InsertRecord {
        table_id: t1,
        record_id: None,
        values: BTreeMap::from([(c1, CellValue::Text("a1".to_owned()))]),
    })?;
    let eng1_a = SyncEngine::new(&db1_a, key.clone(), &backend1, SyncPolicy::default());
    eng1_a.push(SyncApproval::default())?;
    let _ckpt1 = eng1_a.create_checkpoint()?;

    // Fresh Peer B bootstraps from ckpt_1.
    let db1_b = make_paired_db(&tmp.path().join("r16_1_b"), db_id, "r16-1-b")?;
    let eng1_b = SyncEngine::new(&db1_b, key.clone(), &backend1, SyncPolicy::default());
    eng1_b.restore_latest_checkpoint(SyncApproval::default())?;

    // Peer A pushes batch 2; Peer C pulls batches 1 & 2 over pure BYO, inserts a row, creates ckpt_2.
    let _ = db1_a.execute(Command::InsertRecord {
        table_id: t1,
        record_id: None,
        values: BTreeMap::from([(c1, CellValue::Text("a2".to_owned()))]),
    })?;
    eng1_a.push(SyncApproval {
        allow_start_fresh_push: true,
        ..SyncApproval::default()
    })?;

    let db1_c = make_paired_db(&tmp.path().join("r16_1_c"), db_id, "r16-1-c")?;
    let eng1_c = SyncEngine::new(&db1_c, key.clone(), &backend1, SyncPolicy::default());
    eng1_c.pull(SyncApproval::default())?;
    let _ = db1_c.execute(Command::InsertRecord {
        table_id: t1,
        record_id: None,
        values: BTreeMap::from([(c1, CellValue::Text("c1".to_owned()))]),
    })?;
    eng1_c.push(SyncApproval::default())?;
    advance_wall_ms();
    let _ckpt2 = eng1_c.create_checkpoint()?;

    // Peer B restores ckpt_2 cleanly with ZERO StaleCheckpoint lockout and all 3 rows present!
    let rep1_b = eng1_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep1_b.ops_deferred, 0);
    assert_eq!(db1_b.list_active_records(t1)?.len(), 3);

    // 2. Round-16 Counterexample 2: Out-of-order BYO batch 2 absorbed into ckpt_1 (with batch 1
    //    still missing) -> checkpoint carries `applied_batches = {C: [2]}`, so Peer B restoring
    //    ckpt_1 records `(C, 2)` and REFUSES a newer ckpt_2 from Peer D that lacks `(C, 2)`!
    let backend_c_full = MemoryBackend::new();
    let backend_ooo = MemoryBackend::new();
    let db2_c = make_paired_db(&tmp.path().join("r16_2_c"), db_id, "r16-2-c")?;
    let t2_1 = TableId::new_v7();
    create_simple_table(
        &db2_c,
        t2_1,
        ColumnId::new_v7(),
        "t1_16",
        "T1 16",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let eng2_c = SyncEngine::new(&db2_c, key.clone(), &backend_c_full, SyncPolicy::default());
    eng2_c.push(SyncApproval::default())?;

    let t2_2 = TableId::new_v7();
    let c2_2 = ColumnId::new_v7();
    create_simple_table(
        &db2_c,
        t2_2,
        c2_2,
        "t2_16",
        "T2 16",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let _ = db2_c.execute(Command::InsertRecord {
        table_id: t2_2,
        record_id: None,
        values: BTreeMap::from([(c2_2, CellValue::Text("from-batch-2".to_owned()))]),
    })?;
    eng2_c.push(SyncApproval::default())?;

    // Deliver ONLY batch 2 of Peer C into `backend_ooo` (out-of-order Syncthing gap on batch 1!).
    let b2_path = op_batch_path(&NodeId::new("r16-2-c").ok_or("n")?, 2)?;
    let b2_bytes = backend_c_full.get(&b2_path)?.ok_or("missing b2")?;
    backend_ooo.put_atomic(&b2_path, &b2_bytes)?;

    // Peer A pulls out-of-order batch 2 and publishes ckpt_1 (containing T2 + applied_batches={C:[2]}).
    let db2_a = make_paired_db(&tmp.path().join("r16_2_a"), db_id, "r16-2-a")?;
    let eng2_a = SyncEngine::new(&db2_a, key.clone(), &backend_ooo, SyncPolicy::default());
    eng2_a.pull(SyncApproval::default())?;
    assert_eq!(db2_a.list_active_records(t2_2)?.len(), 1);
    let _ckpt_ooo = eng2_a.create_checkpoint()?;

    // Fresh Peer B restores ckpt_1 -> gets T2 AND records `(r16-2-c, 2)` in `_skra_sync_applied_batches`.
    let db2_b = make_paired_db(&tmp.path().join("r16_2_b"), db_id, "r16-2-b")?;
    let eng2_b = SyncEngine::new(&db2_b, key.clone(), &backend_ooo, SyncPolicy::default());
    eng2_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(db2_b.list_active_records(t2_2)?.len(), 1);

    // Peer D (never received batch 2 of Peer C!) publishes newer ckpt_2 without T2.
    advance_wall_ms();
    let db2_d = make_paired_db(&tmp.path().join("r16_2_d"), db_id, "r16-2-d")?;
    let eng2_d = SyncEngine::new(&db2_d, key.clone(), &backend_ooo, SyncPolicy::default());
    let _ckpt_d = eng2_d.create_checkpoint()?;

    // Peer B MUST fail-closed with `StaleCheckpoint` instead of silently wiping T2!
    let err = eng2_b.restore_latest_checkpoint(SyncApproval::default());
    assert!(
        matches!(
            err,
            Err(SyncError::StaleCheckpoint {
                ref peer_node_id,
                local_watermark: 2,
                checkpoint_watermark: 0,
            }) if peer_node_id == "r16-2-c"
        ),
        "expected StaleCheckpoint protecting OOO batch 2, got {err:?}"
    );
    assert_eq!(db2_b.list_active_records(t2_2)?.len(), 1);

    // 3. Round-17 Counterexamples 1 & 2:
    //    - Peer A updates R2 ("from-batch-2" -> "edited-by-a") and publishes ckpt_ooo2 (`applied_batches={C:[(2, max_op)]}`).
    //    - Peer C (batch-2 author!) restores ckpt_ooo2 -> ZERO spurious `CellLww` conflict!
    //    - Delayed batch 1 arrives -> both Peer A and Peer B close the gap, BOTH get identical
    //      `last_lan_op_seq[C] == max_op_seq(batch 2)` -> Peer B creates ckpt_b2 -> Peer A
    //      restores ckpt_b2 cleanly with ZERO StaleCheckpoint lockout!
    let r2_id = db2_a.list_active_records(t2_2)?[0].id;
    advance_wall_ms();
    db2_a.execute(Command::UpdateRecord {
        table_id: t2_2,
        record_id: r2_id,
        patch: BTreeMap::from([(c2_2, CellValue::Text("edited-by-a".to_owned()))]),
    })?;
    advance_wall_ms();
    let _ckpt_ooo2 = eng2_a.create_checkpoint()?;
    let eng2_c_ooo = SyncEngine::new(&db2_c, key.clone(), &backend_ooo, SyncPolicy::default());
    let rep2_c = eng2_c_ooo.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep2_c.conflicts_recorded, 0);
    assert_eq!(db2_c.list_conflicts(false)?.len(), 0);

    // Deliver delayed batch 1 into `backend_ooo`, close gap on A and B, B checkpoints, A restores!
    let b1_path = op_batch_path(&NodeId::new("r16-2-c").ok_or("n")?, 1)?;
    let b1_bytes = backend_c_full.get(&b1_path)?.ok_or("missing b1")?;
    backend_ooo.put_atomic(&b1_path, &b1_bytes)?;
    eng2_a.pull(SyncApproval::default())?;
    eng2_b.pull(SyncApproval::default())?;
    let node_c = NodeId::new("r16-2-c").ok_or("n")?;
    assert_eq!(
        db2_b.peer_lan_watermark(&node_c)?,
        db2_a.peer_lan_watermark(&node_c)?
    );
    advance_wall_ms();
    let _ckpt_b2 = eng2_b.create_checkpoint()?;
    let rep2_a = eng2_a.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep2_a.ops_deferred, 0);

    // 4. Round-17 Counterexample 3 (Hybrid LAN+BYO): Peer B pulled A's batch 1 over BYO
    //    (`max_op_seq = 3`); Peer C synced with A over LAN (`lan_peer_watermarks[A] = 3`, no BYO
    //    batch entry) and published checkpoint -> Peer B restores cleanly without false StaleCheckpoint!
    let backend3 = MemoryBackend::new();
    let db3_a = make_paired_db(&tmp.path().join("r17_3_a"), db_id, "r17-3-a")?;
    let db3_b = make_paired_db(&tmp.path().join("r17_3_b"), db_id, "r17-3-b")?;
    let db3_c = make_paired_db(&tmp.path().join("r17_3_c"), db_id, "r17-3-c")?;
    let t3 = TableId::new_v7();
    let c3 = ColumnId::new_v7();
    create_simple_table(
        &db3_a,
        t3,
        c3,
        "hyb17",
        "Hyb17",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let _ = db3_a.execute(Command::InsertRecord {
        table_id: t3,
        record_id: None,
        values: BTreeMap::from([(c3, CellValue::Text("a1".to_owned()))]),
    })?;
    let eng3_a = SyncEngine::new(&db3_a, key.clone(), &backend3, SyncPolicy::default());
    let eng3_b = SyncEngine::new(&db3_b, key.clone(), &backend3, SyncPolicy::default());
    eng3_a.push(SyncApproval::default())?;
    eng3_b.pull(SyncApproval::default())?;

    // Peer C syncs directly with Peer A over LAN only (never pulls BYO batch 1).
    let srv3 = TcpListener::bind("127.0.0.1:0")?;
    let addr3 = srv3.local_addr()?;
    let key3 = key.clone();
    let a3_path = tmp.path().join("r17_3_a");
    let h3 = std::thread::spawn(move || -> Result<(), String> {
        let (stream, _) = srv3.accept().map_err(|e| e.to_string())?;
        let db_s = Database::open(&a3_path, skra_storage::StoragePolicy::default())
            .map_err(|e| e.to_string())?
            .db;
        let _ = sync_lan_responder(
            stream,
            &db_s,
            &key3,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    });
    let cs3 = TcpStream::connect(addr3)?;
    let _ = sync_lan_initiator(
        cs3,
        &db3_c,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    h3.join().map_err(|_| "lan thread panicked")??;
    let eng3_c = SyncEngine::new(&db3_c, key.clone(), &backend3, SyncPolicy::default());
    let _ckpt_c = eng3_c.create_checkpoint()?;
    let rep3_b = eng3_b.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep3_b.ops_deferred, 0);
    assert_eq!(db3_b.list_active_records(t3)?.len(), 1);

    // 5. Round-18 Counterexamples 1 & 3:
    //    - Fresh Peer B2 bootstraps from A's ckpt_1 (peer_batch_max_op_seqs={A:3}), then Peer C
    //      syncs with A over LAN, edits row -> "edited-by-c", publishes ckpt_2 (no BYO entry for A,
    //      lan_wm={A:3}): Peer B2 restores ckpt_2 cleanly (Counterexample 1), AND when fresh B3
    //      restores ckpt_2 and pulls A's earlier BYO batch 1 (max_op_seq=3 <= peer_lan_wm=3),
    //      ZERO spurious `CellLww` conflicts are logged (Counterexample 3)!
    let backend4 = MemoryBackend::new();
    let db4_a = make_paired_db(&tmp.path().join("r18_4_a"), db_id, "r18-4-a")?;
    let db4_b2 = make_paired_db(&tmp.path().join("r18_4_b2"), db_id, "r18-4-b2")?;
    let db4_b3 = make_paired_db(&tmp.path().join("r18_4_b3"), db_id, "r18-4-b3")?;
    let db4_c = make_paired_db(&tmp.path().join("r18_4_c"), db_id, "r18-4-c")?;
    let t4 = TableId::new_v7();
    let c4 = ColumnId::new_v7();
    create_simple_table(
        &db4_a,
        t4,
        c4,
        "hyb18",
        "Hyb18",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let r4_1 = db4_a
        .execute(Command::InsertRecord {
            table_id: t4,
            record_id: None,
            values: BTreeMap::from([(c4, CellValue::Text("a1".to_owned()))]),
        })?
        .record_id
        .ok_or("r4_1")?;
    let eng4_a = SyncEngine::new(&db4_a, key.clone(), &backend4, SyncPolicy::default());
    eng4_a.push(SyncApproval::default())?;
    let _ckpt4_1 = eng4_a.create_checkpoint()?;

    // B2 bootstraps from A's ckpt_1 (gets last_batch_seq=1, last_batch_max_op_seq=3, 0 applied_batches).
    let eng4_b2 = SyncEngine::new(&db4_b2, key.clone(), &backend4, SyncPolicy::default());
    eng4_b2.restore_latest_checkpoint(SyncApproval::default())?;

    // C syncs with A over LAN, updates r4_1 -> "edited-by-c", publishes ckpt_2.
    let srv4 = TcpListener::bind("127.0.0.1:0")?;
    let addr4 = srv4.local_addr()?;
    let key4 = key.clone();
    let a4_path = tmp.path().join("r18_4_a");
    let h4 = std::thread::spawn(move || -> Result<(), String> {
        let (stream, _) = srv4.accept().map_err(|e| e.to_string())?;
        let db_s = Database::open(&a4_path, skra_storage::StoragePolicy::default())
            .map_err(|e| e.to_string())?
            .db;
        let _ = sync_lan_responder(
            stream,
            &db_s,
            &key4,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    });
    let cs4 = TcpStream::connect(addr4)?;
    let _ = sync_lan_initiator(
        cs4,
        &db4_c,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    h4.join().map_err(|_| "lan thread panicked")??;
    advance_wall_ms();
    db4_c.execute(Command::UpdateRecord {
        table_id: t4,
        record_id: r4_1,
        patch: BTreeMap::from([(c4, CellValue::Text("edited-by-c".to_owned()))]),
    })?;
    let eng4_c = SyncEngine::new(&db4_c, key.clone(), &backend4, SyncPolicy::default());
    advance_wall_ms();
    let _ckpt4_2 = eng4_c.create_checkpoint()?;

    // B2 restores ckpt_2 cleanly (no StaleCheckpoint lockout!).
    let rep4_b2 = eng4_b2.restore_latest_checkpoint(SyncApproval::default())?;
    assert_eq!(rep4_b2.ops_deferred, 0);
    let r4_on_b2 = db4_b2.get_record(t4, r4_1, false)?.ok_or("r4_on_b2")?;
    assert_eq!(
        r4_on_b2.values.get(&c4),
        Some(&CellValue::Text("edited-by-c".to_owned()))
    );

    // Fresh B3 restores ckpt_2 and pulls A's earlier BYO batch 1 -> 0 spurious CellLww conflicts!
    let eng4_b3 = SyncEngine::new(&db4_b3, key.clone(), &backend4, SyncPolicy::default());
    eng4_b3.restore_latest_checkpoint(SyncApproval::default())?;
    let pull4_b3 = eng4_b3.pull(SyncApproval::default())?;
    assert_eq!(pull4_b3.conflicts_recorded, 0);
    assert_eq!(db4_b3.list_conflicts(false)?.len(), 0);
    let r4_on_b3 = db4_b3.get_record(t4, r4_1, false)?.ok_or("r4_on_b3")?;
    assert_eq!(
        r4_on_b3.values.get(&c4),
        Some(&CellValue::Text("edited-by-c".to_owned()))
    );

    // 6. Round-19 Straddling BYO Batch: Peer A syncs ops 1..=3 via LAN (no BYO push yet), Peer C
    //    edits r5_1 -> "v2" & checkpoints, Fresh B bootstraps (`last_lan_op_seq[A] = 3`), Peer A
    //    adds r5_2 (ops 4..=5) and pushes straddling BYO batch 1 (ops 1..=5, max_op_seq=5):
    //    Peer B pulls batch 1, skips ops 1..=3, applies ops 4..=5 -> r5_2 present & 0 conflicts!
    let backend5 = MemoryBackend::new();
    let db5_a = make_paired_db(&tmp.path().join("r19_5_a"), db_id, "r19-5-a")?;
    let db5_b = make_paired_db(&tmp.path().join("r19_5_b"), db_id, "r19-5-b")?;
    let db5_c = make_paired_db(&tmp.path().join("r19_5_c"), db_id, "r19-5-c")?;
    let t5 = TableId::new_v7();
    let c5 = ColumnId::new_v7();
    create_simple_table(
        &db5_a,
        t5,
        c5,
        "straddle19",
        "Straddle19",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let r5_1 = db5_a
        .execute(Command::InsertRecord {
            table_id: t5,
            record_id: None,
            values: BTreeMap::from([(c5, CellValue::Text("v1".to_owned()))]),
        })?
        .record_id
        .ok_or("r5_1")?;
    let srv5 = TcpListener::bind("127.0.0.1:0")?;
    let addr5 = srv5.local_addr()?;
    let key5 = key.clone();
    let a5_path = tmp.path().join("r19_5_a");
    let h5 = std::thread::spawn(move || -> Result<(), String> {
        let (stream, _) = srv5.accept().map_err(|e| e.to_string())?;
        let db_s = Database::open(&a5_path, skra_storage::StoragePolicy::default())
            .map_err(|e| e.to_string())?
            .db;
        let _ = sync_lan_responder(
            stream,
            &db_s,
            &key5,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    });
    let cs5 = TcpStream::connect(addr5)?;
    let _ = sync_lan_initiator(
        cs5,
        &db5_c,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    h5.join().map_err(|_| "lan thread panicked")??;
    advance_wall_ms();
    db5_c.execute(Command::UpdateRecord {
        table_id: t5,
        record_id: r5_1,
        patch: BTreeMap::from([(c5, CellValue::Text("v2".to_owned()))]),
    })?;
    let eng5_c = SyncEngine::new(&db5_c, key.clone(), &backend5, SyncPolicy::default());
    let _ = eng5_c.create_checkpoint()?;
    let eng5_b = SyncEngine::new(&db5_b, key.clone(), &backend5, SyncPolicy::default());
    eng5_b.restore_latest_checkpoint(SyncApproval::default())?;

    // Peer A writes r5_2 and pushes straddling batch 1 (ops 1..=5).
    let r5_2 = db5_a
        .execute(Command::InsertRecord {
            table_id: t5,
            record_id: None,
            values: BTreeMap::from([(c5, CellValue::Text("new-row".to_owned()))]),
        })?
        .record_id
        .ok_or("r5_2")?;
    let eng5_a = SyncEngine::new(&db5_a, key.clone(), &backend5, SyncPolicy::default());
    eng5_a.push(SyncApproval::default())?;

    let pull5_b = eng5_b.pull(SyncApproval::default())?;
    assert_eq!(pull5_b.conflicts_recorded, 0);
    assert_eq!(db5_b.list_conflicts(false)?.len(), 0);
    assert_eq!(
        db5_b
            .get_record(t5, r5_1, false)?
            .ok_or("r5_1")?
            .values
            .get(&c5),
        Some(&CellValue::Text("v2".to_owned()))
    );
    assert_eq!(
        db5_b
            .get_record(t5, r5_2, false)?
            .ok_or("r5_2")?
            .values
            .get(&c5),
        Some(&CellValue::Text("new-row".to_owned()))
    );

    // 7. Round-20 OOO BYO Checkpoint + LAN Catch-up:
    //    Peer A pushes batch 1 (T1) and batch 2 (T2, R2="v1"); Peer B pulls ONLY batch 2
    //    (out-of-order), updates R2="v2", publishes ckpt_b (carrying `(2, min_op, max_op)`);
    //    Fresh Peer D restores ckpt_b and syncs directly with Peer A over LAN -> gets T1, keeps
    //    R2="v2", advances last_lan_op_seq[A], and logs ZERO spurious `CellLww` conflicts!
    let backend6_full = MemoryBackend::new();
    let backend6_ooo = MemoryBackend::new();
    let db6_a = make_paired_db(&tmp.path().join("r20_6_a"), db_id, "r20-6-a")?;
    let t6_1 = TableId::new_v7();
    create_simple_table(
        &db6_a,
        t6_1,
        ColumnId::new_v7(),
        "t1_20",
        "T1 20",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let eng6_a = SyncEngine::new(&db6_a, key.clone(), &backend6_full, SyncPolicy::default());
    eng6_a.push(SyncApproval::default())?;

    let t6_2 = TableId::new_v7();
    let c6_2 = ColumnId::new_v7();
    create_simple_table(
        &db6_a,
        t6_2,
        c6_2,
        "t2_20",
        "T2 20",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let r6_2 = db6_a
        .execute(Command::InsertRecord {
            table_id: t6_2,
            record_id: None,
            values: BTreeMap::from([(c6_2, CellValue::Text("v1".to_owned()))]),
        })?
        .record_id
        .ok_or("r6_2")?;
    eng6_a.push(SyncApproval::default())?;

    let b6_2_path = op_batch_path(&NodeId::new("r20-6-a").ok_or("n")?, 2)?;
    let b6_2_bytes = backend6_full.get(&b6_2_path)?.ok_or("missing b6_2")?;
    backend6_ooo.put_atomic(&b6_2_path, &b6_2_bytes)?;

    let db6_b = make_paired_db(&tmp.path().join("r20_6_b"), db_id, "r20-6-b")?;
    let eng6_b = SyncEngine::new(&db6_b, key.clone(), &backend6_ooo, SyncPolicy::default());
    eng6_b.pull(SyncApproval::default())?;
    advance_wall_ms();
    db6_b.execute(Command::UpdateRecord {
        table_id: t6_2,
        record_id: r6_2,
        patch: BTreeMap::from([(c6_2, CellValue::Text("v2".to_owned()))]),
    })?;
    let _ = eng6_b.create_checkpoint()?;

    let db6_d = make_paired_db(&tmp.path().join("r20_6_d"), db_id, "r20-6-d")?;
    let eng6_d = SyncEngine::new(&db6_d, key.clone(), &backend6_ooo, SyncPolicy::default());
    eng6_d.restore_latest_checkpoint(SyncApproval::default())?;

    let srv6 = TcpListener::bind("127.0.0.1:0")?;
    let addr6 = srv6.local_addr()?;
    let key6 = key.clone();
    let a6_path = tmp.path().join("r20_6_a");
    let h6 = std::thread::spawn(move || -> Result<(), String> {
        let (stream, _) = srv6.accept().map_err(|e| e.to_string())?;
        let db_s = Database::open(&a6_path, skra_storage::StoragePolicy::default())
            .map_err(|e| e.to_string())?
            .db;
        let _ = sync_lan_responder(
            stream,
            &db_s,
            &key6,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    });
    let cs6 = TcpStream::connect(addr6)?;
    let lan6 = sync_lan_initiator(
        cs6,
        &db6_d,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    h6.join().map_err(|_| "lan thread panicked")??;
    assert_eq!(lan6.conflicts_recorded, 0);
    assert_eq!(db6_d.list_conflicts(false)?.len(), 0);
    assert!(db6_d.catalog()?.tables.iter().any(|t| t.id == t6_1));
    assert_eq!(
        db6_d
            .get_record(t6_2, r6_2, false)?
            .ok_or("r6_2")?
            .values
            .get(&c6_2),
        Some(&CellValue::Text("v2".to_owned()))
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn loop4_f034_empty_initiator_responder_ack_round2_and_byo_causal_delete() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let dir_srv = tmp.path().join("srv");
    let dir_mob = tmp.path().join("mob");
    let db_srv = make_paired_db(&dir_srv, db_id, "lan-srv")?;
    let db_mob = make_paired_db(&dir_mob, db_id, "lan-mob")?;

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    create_simple_table(
        &db_srv,
        tid,
        cid,
        "tasks",
        "Tasks",
        FieldType::Text,
        ColumnConstraints::default(),
        None,
    )?;
    let r1 = db_srv
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("from-server".to_owned()))]),
        })?
        .record_id
        .ok_or("r1")?;
    let r2 = db_srv
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(cid, CellValue::Text("for-byo-delete".to_owned()))]),
        })?
        .record_id
        .ok_or("r2")?;

    // Round 1: Empty mobile (Initiator) connects to populated server (Responder)!
    {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let k_srv = key.clone();
        let srv_dir = dir_srv.clone();
        let srv = std::thread::spawn(move || -> Result<skra_sync::LanSyncReport, SyncError> {
            let (stream, _) = listener
                .accept()
                .map_err(|e| SyncError::Backend(e.to_string()))?;
            let db_s = Database::open(&srv_dir, skra_storage::StoragePolicy::default())?.db;
            sync_lan_responder(
                stream,
                &db_s,
                &k_srv,
                SyncPolicy::default(),
                SyncApproval::default(),
            )
        });
        let stream = TcpStream::connect(addr)?;
        let mob_rep = sync_lan_initiator(
            stream,
            &db_mob,
            &key,
            SyncPolicy::default(),
            SyncApproval::default(),
        )?;
        let srv_rep = srv
            .join()
            .map_err(|_| SyncError::Backend("responder panicked".to_owned()))??;
        assert_eq!(mob_rep.ops_applied, srv_rep.ops_sent);
    }

    // Server MUST now have peer history & `last_sent_lan_op_seq` recorded after Initiator's ACK!
    assert!(db_srv.has_any_peer_history()?);

    // Mobile causally deletes r1 (via LAN Round 2) AND r2 (via BYO-Storage pull on server)!
    advance_wall_ms();
    db_mob.execute(Command::SoftDeleteRecord {
        table_id: tid,
        record_id: r1,
    })?;

    // Round 2: Mobile -> Server over LAN with default approval -> MUST NOT trigger StartFreshPullRequired
    // AND MUST produce ZERO false UpdateVsDelete conflicts!
    {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let k_srv = key.clone();
        let srv_dir = dir_srv.clone();
        let srv = std::thread::spawn(move || -> Result<skra_sync::LanSyncReport, SyncError> {
            let (stream, _) = listener
                .accept()
                .map_err(|e| SyncError::Backend(e.to_string()))?;
            let db_s = Database::open(&srv_dir, skra_storage::StoragePolicy::default())?.db;
            sync_lan_responder(
                stream,
                &db_s,
                &k_srv,
                SyncPolicy::default(),
                SyncApproval::default(),
            )
        });
        let stream = TcpStream::connect(addr)?;
        let _mob_rep = sync_lan_initiator(
            stream,
            &db_mob,
            &key,
            SyncPolicy::default(),
            SyncApproval::default(),
        )?;
        let srv_rep = srv
            .join()
            .map_err(|_| SyncError::Backend("responder panicked".to_owned()))??;
        assert_eq!(srv_rep.conflicts_recorded, 0);
    }
    assert!(db_srv.get_record(tid, r1, false)?.is_none());

    // Now test Counterexample B: Mobile deletes r2 and pushes via BYO-Storage -> Server pulls via BYO-Storage
    // -> MUST produce ZERO false UpdateVsDelete conflicts!
    advance_wall_ms();
    db_mob.execute(Command::SoftDeleteRecord {
        table_id: tid,
        record_id: r2,
    })?;
    let eng_mob = SyncEngine::new(&db_mob, key.clone(), &backend, SyncPolicy::default());
    let eng_srv = SyncEngine::new(&db_srv, key, &backend, SyncPolicy::default());
    eng_mob.push(SyncApproval::default())?;
    let byo_rep = eng_srv.pull(SyncApproval::default())?;
    assert_eq!(
        byo_rep.conflicts_recorded, 0,
        "BYO pull after LAN responder sync produced false UpdateVsDelete!"
    );
    assert!(db_srv.get_record(tid, r2, false)?.is_none());
    Ok(())
}

#[test]
fn audit002_f011_local_folder_backend_refuses_overwrite_of_ops_batch() -> TestResult {
    let tmp = TempDir::new()?;
    let backend = LocalFolderBackend::open(tmp.path().join("sync_store"))?;
    let node = NodeId::new("device-alpha").ok_or("invalid node")?;
    let batch_path = op_batch_path(&node, 1)?;

    backend.put_atomic(&batch_path, b"first-immutable-batch")?;
    let overwrite = backend.put_atomic(&batch_path, b"clobbering-batch");
    assert!(
        overwrite.is_err(),
        "LocalFolderBackend must refuse overwriting an existing ops/ batch"
    );
    assert_eq!(
        backend.get(&batch_path)?.as_deref(),
        Some(b"first-immutable-batch".as_slice()),
        "existing ops/ batch bytes must remain intact"
    );
    Ok(())
}
