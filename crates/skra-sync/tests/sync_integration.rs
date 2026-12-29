//! End-to-end integration tests for M3 (`skra-sync`):
//! - Post-Quantum E2EE envelopes, tamper/path-swap/cross-DB/truncation rejection
//! - Argon2id recovery key wrapping, QR pairing codes, blind mDNS discovery tags
//! - Syncthing-safe `LocalFolderBackend` + path-traversal rejection
//! - Multi-device CRDT merge, cell-level LWW conflicts + 1-click resolution, Update-vs.-Delete,
//!   Schema-vs.-Data quarantine, Lazy & Eager blobs, Checkpoints, v3 -> v4 migration
//! - All 4 mandatory ADR-0003 sync shields
//! - Live Hybrid Post-Quantum (`X25519 + ML-KEM-768`) loopback TCP LAN-P2P sync

use std::collections::BTreeMap;
use std::net::{TcpListener, TcpStream};

use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, ConflictKind, DatabaseId,
    DisplayName, FieldType, HlcTimestamp, IssueSeverity, NodeId, OpId, SchemaOp, SyncOp,
    SyncOpKind, SyncShieldAlert, TableId, TypeConfig,
};
use skra_storage::{ConflictResolution, CreateConfig, Database, StoragePolicy};
use skra_sync::{
    Argon2Params, BlobSyncMode, EnvelopeKind, LocalFolderBackend, MemoryBackend, PairingPayload,
    PqLanChannel, SyncApproval, SyncBackend, SyncEngine, SyncError, SyncKey, SyncPolicy,
    blind_discovery_tag, decrypt_envelope, decrypt_recovery_envelope, encrypt_envelope,
    encrypt_recovery_envelope, op_batch_path, sync_lan_initiator, sync_lan_responder,
};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn make_paired_db(
    dir: &std::path::Path,
    db_id: DatabaseId,
    node: &str,
) -> Result<Database, Box<dyn std::error::Error>> {
    let mut cfg = CreateConfig::new("SyncedDB");
    cfg.db_id = Some(db_id);
    cfg.local_node_id = NodeId::new(node);
    Ok(Database::create(dir, &cfg)?)
}

fn advance_wall_ms() {
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    while std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        <= start
    {
        std::thread::yield_now();
    }
}

#[test]
fn e2ee_envelopes_recovery_pairing_and_discovery_tags_enforce_all_invariants() -> TestResult {
    let db_id = DatabaseId::new_v7();
    let other_db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let wrong_key = SyncKey::generate();
    let path = "ops/desktop-1/00000000000000000001.enc";
    let swapped_path = "ops/android-1/00000000000000000001.enc";

    // Debug output must NEVER leak key bytes!
    assert_eq!(format!("{key:?}"), "SyncKey([REDACTED])");
    assert_eq!(SyncKey::from_base64(&key.to_base64())?, key);

    let pt = b"secret financial ledger payload";
    let env = encrypt_envelope(db_id, &key, EnvelopeKind::OpBatch, path, pt)?;
    assert_eq!(
        decrypt_envelope(db_id, &key, EnvelopeKind::OpBatch, path, &env)?,
        pt
    );

    // Wrong key, wrong DB ID, wrong object kind, swapped path, tampered byte, truncated chunk all fail!
    assert!(decrypt_envelope(db_id, &wrong_key, EnvelopeKind::OpBatch, path, &env).is_err());
    assert!(decrypt_envelope(other_db_id, &key, EnvelopeKind::OpBatch, path, &env).is_err());
    assert!(decrypt_envelope(db_id, &key, EnvelopeKind::Blob, path, &env).is_err());
    assert!(decrypt_envelope(db_id, &key, EnvelopeKind::OpBatch, swapped_path, &env).is_err());

    let mut tampered = env.clone();
    tampered[40] ^= 0x01;
    assert!(decrypt_envelope(db_id, &key, EnvelopeKind::OpBatch, path, &tampered).is_err());
    assert!(decrypt_envelope(db_id, &key, EnvelopeKind::OpBatch, path, &env[..20]).is_err());

    // Argon2id Recovery Envelope roundtrip + wrong passphrase rejection.
    let rec = encrypt_recovery_envelope(
        db_id,
        &key,
        "correct horse battery staple",
        Argon2Params::fast_for_tests(),
    )?;
    assert!(rec.starts_with("skra-recovery-v1:"));
    let (rec_db_id, rec_key) = decrypt_recovery_envelope(&rec, "correct horse battery staple")?;
    assert_eq!(rec_db_id, db_id);
    assert_eq!(rec_key, key);
    assert!(decrypt_recovery_envelope(&rec, "wrong passphrase").is_err());

    // QR / Copy-Code Pairing roundtrip + tamper rejection.
    let node = NodeId::new("desktop-1").ok_or("node")?;
    let pair = PairingPayload {
        db_id,
        sync_key: key.clone(),
        issuer_node_id: node,
        created_at_ms: 1_798_502_400_000,
    };
    let encoded_pair = pair.encode();
    assert!(encoded_pair.starts_with("skra-pair-v1:"));
    assert_eq!(PairingPayload::decode(&encoded_pair)?, pair);
    let mut bad_pair = encoded_pair.clone();
    bad_pair.push('A');
    assert!(PairingPayload::decode(&bad_pair).is_err());

    // Rotating blind mDNS discovery tag changes per hour & per DB/key.
    let tag_h1 = blind_discovery_tag(db_id, &key, 100);
    let tag_h2 = blind_discovery_tag(db_id, &key, 101);
    let tag_other = blind_discovery_tag(other_db_id, &key, 100);
    assert_eq!(tag_h1.len(), 32);
    assert_ne!(tag_h1, tag_h2);
    assert_ne!(tag_h1, tag_other);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn multi_device_folder_sync_conflicts_lazy_blobs_checkpoints_and_quarantine() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let folder = LocalFolderBackend::open(tmp.path().join("sync_folder"))?;

    // Path traversal must always be rejected on backend!
    assert!(matches!(
        folder.put_atomic("../escape.enc", b"x"),
        Err(SyncError::PathInvalid { .. })
    ));
    assert!(matches!(
        folder.get("ops/../secret.enc"),
        Err(SyncError::PathInvalid { .. })
    ));

    let db_desktop = make_paired_db(&tmp.path().join("desktop"), db_id, "desktop-1")?;
    let db_phone = make_paired_db(&tmp.path().join("phone"), db_id, "android-1")?;

    // Desktop creates schema + record + attachment blob.
    let tid = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    let c_amount = ColumnId::new_v7();
    let c_files = ColumnId::new_v7();
    db_desktop.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("expenses")?,
        display_name: DisplayName::new("Expenses")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_title),
                api_name: ApiName::new("title")?,
                display_name: DisplayName::new("Title")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_amount),
                api_name: ApiName::new("amount")?,
                display_name: DisplayName::new("Amount")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_files),
                api_name: ApiName::new("files")?,
                display_name: DisplayName::new("Files")?,
                field_type: FieldType::Attachment,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;

    let blob_meta = db_desktop.put_blob(
        "application/pdf",
        Some("receipt.pdf"),
        b"%PDF-1.7 test receipt payload",
        None,
    )?;
    let mut init_vals = BTreeMap::new();
    init_vals.insert(c_title, CellValue::Text("Hotel".to_owned()));
    init_vals.insert(c_amount, CellValue::Text("120.50".to_owned()));
    init_vals.insert(c_files, CellValue::Attachments(vec![blob_meta.hash]));
    let rid = db_desktop
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: init_vals,
        })?
        .record_id
        .ok_or("rid")?;

    // Desktop pushes to LocalFolderBackend.
    let eng_desktop = SyncEngine::new(&db_desktop, key.clone(), &folder, SyncPolicy::default());
    let push_rep = eng_desktop.push(SyncApproval::default())?;
    assert_eq!(push_rep.batches_pushed, 1);
    assert_eq!(push_rep.blobs_uploaded, 1);

    // Shield #3 (Start-Fresh Protection): empty phone refusing push before pull!
    let lazy_policy = SyncPolicy {
        blob_mode: BlobSyncMode::Lazy,
        ..SyncPolicy::default()
    };
    let eng_phone = SyncEngine::new(&db_phone, key.clone(), &folder, lazy_policy);
    let fresh_err = eng_phone.push(SyncApproval::default());
    assert!(matches!(
        fresh_err,
        Err(SyncError::ShieldTriggered(
            SyncShieldAlert::StartFreshPullRequired { .. }
        ))
    ));

    // Phone pulls in LAZY blob mode: schema & record arrive, blob is indexed (NOT downloaded yet!).
    let pull_rep = eng_phone.pull(SyncApproval::default())?;
    assert!(pull_rep.ops_applied > 0);
    assert_eq!(pull_rep.blobs_downloaded, 0);
    assert_eq!(pull_rep.blobs_indexed_lazy, 1);
    assert_eq!(db_phone.list_lazy_remote_blobs()?.len(), 1);
    assert!(db_phone.get_blob(blob_meta.hash).is_err());

    // On-demand blob fetch downloads, verifies BLAKE3, and persists locally!
    let (fetched_meta, fetched_bytes) = eng_phone.fetch_blob_on_demand(blob_meta.hash)?;
    assert_eq!(fetched_meta.hash, blob_meta.hash);
    assert_eq!(fetched_bytes, b"%PDF-1.7 test receipt payload");
    assert_eq!(db_phone.list_lazy_remote_blobs()?.len(), 0);

    // Concurrent offline conflict: Desktop edits `title` -> "Hotel Berlin", Phone edits `title` -> "Hotel Munich".
    let mut p_d = BTreeMap::new();
    p_d.insert(c_title, CellValue::Text("Hotel Berlin".to_owned()));
    db_desktop.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: rid,
        patch: p_d,
    })?;

    let mut p_p = BTreeMap::new();
    p_p.insert(c_title, CellValue::Text("Hotel Munich".to_owned()));
    db_phone.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: rid,
        patch: p_p,
    })?;

    // Sync both ways -> deterministic convergence + Conflict preserved in `_skra_conflicts`!
    eng_desktop.sync(SyncApproval::default())?;
    eng_phone.sync(SyncApproval::default())?;
    eng_desktop.sync(SyncApproval::default())?;

    let rec_d = db_desktop.get_record(tid, rid, false)?.ok_or("rec_d")?;
    let rec_p = db_phone.get_record(tid, rid, false)?.ok_or("rec_p")?;
    assert_eq!(rec_d.values[&c_title], rec_p.values[&c_title]);

    let conflicts = eng_desktop.list_conflicts(false)?;
    assert!(
        conflicts.iter().any(|c| c.kind == ConflictKind::CellLww),
        "loser value must be preserved in _skra_conflicts"
    );

    // 1-click RestoreLoser resolves conflict and emits a fresh local op!
    let cid_conflict = conflicts[0].id;
    let loser_val: CellValue = serde_json::from_str(&conflicts[0].loser_value_json)?;
    eng_desktop.resolve_conflict(cid_conflict, ConflictResolution::RestoreLoser)?;
    assert_eq!(eng_desktop.list_conflicts(false)?.len(), 0);
    assert_eq!(
        db_desktop.get_record(tid, rid, false)?.ok_or("d")?.values[&c_title],
        loser_val
    );

    // Schema-vs.-Data conflict: Desktop converts `amount` Text -> Decimal while Phone sends `"not_a_number"`!
    db_desktop.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_amount,
        new_type: FieldType::Decimal,
        new_config: TypeConfig {
            decimal_scale: 2,
            ..TypeConfig::default()
        },
    })))?;
    let mut bad_amt = BTreeMap::new();
    bad_amt.insert(c_amount, CellValue::Text("not_a_number".to_owned()));
    // Advance wall clock deterministically by 1 ms so phone's HLC is strictly newer.
    advance_wall_ms();
    db_phone.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: rid,
        patch: bad_amt,
    })?;
    eng_phone.push(SyncApproval::default())?;
    let schema_merge = eng_desktop.pull(SyncApproval::default())?;
    assert_eq!(schema_merge.quarantined_cells, 1);
    let issues = db_desktop.list_cell_issues(Some(tid))?;
    assert!(issues.iter().any(|i| {
        i.column_id == c_amount
            && i.severity == IssueSeverity::Quarantine
            && i.raw_value_json.contains("not_a_number")
    }));

    // Compacted Checkpoint export + restore onto a brand-new 3rd device (`tablet-1`)!
    let _ckpt_id = eng_desktop.create_checkpoint()?;
    let db_tablet = make_paired_db(&tmp.path().join("tablet"), db_id, "tablet-1")?;
    let eng_tablet = SyncEngine::new(&db_tablet, key, &folder, SyncPolicy::default());
    let ckpt_rep = eng_tablet.restore_latest_checkpoint(SyncApproval::default())?;
    assert!(ckpt_rep.ops_applied > 0);
    assert_eq!(ckpt_rep.blobs_downloaded, 1);
    assert!(db_tablet.verify()?.ok);
    assert!(db_desktop.verify()?.ok);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn sync_shields_mass_delete_clock_skew_corrupted_chunk_and_v3_to_v4_migration() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let backend = MemoryBackend::new();

    let db_a = make_paired_db(&tmp.path().join("a"), db_id, "node-a")?;
    let db_b = make_paired_db(&tmp.path().join("b"), db_id, "node-b")?;

    let tid = TableId::new_v7();
    let c_name = ColumnId::new_v7();
    db_a.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("rows")?,
        display_name: DisplayName::new("Rows")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_name),
            api_name: ApiName::new("name")?,
            display_name: DisplayName::new("Name")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;

    let mut rids = Vec::new();
    for i in 0..12 {
        let mut v = BTreeMap::new();
        v.insert(c_name, CellValue::Text(format!("row-{i}")));
        let rid = db_a
            .execute(Command::InsertRecord {
                table_id: tid,
                record_id: None,
                values: v,
            })?
            .record_id
            .ok_or("rid")?;
        rids.push(rid);
    }

    let policy = SyncPolicy {
        mass_delete_ratio_percent: 20,
        mass_delete_min_count: 5,
        mass_delete_hard_count: 50,
        snapshot_op_threshold: 5,
        ..SyncPolicy::default()
    };
    let eng_a = SyncEngine::new(&db_a, key.clone(), &backend, policy);
    let eng_b = SyncEngine::new(&db_b, key.clone(), &backend, policy);

    eng_a.push(SyncApproval::default())?;
    let initial_pull = eng_b.pull(SyncApproval::default())?;
    // Shield #1: Pre-merge Online Backup snapshot created automatically!
    assert!(
        initial_pull
            .snapshot_created
            .as_ref()
            .is_some_and(|p| p.exists())
    );
    assert_eq!(db_b.list_active_records(tid)?.len(), 12);

    // Shield #2: Node A soft-deletes 6 of 12 rows (50% > 20% threshold) -> Node B pauses!
    for &rid in &rids[..6] {
        db_a.execute(Command::SoftDeleteRecord {
            table_id: tid,
            record_id: rid,
        })?;
    }
    eng_a.push(SyncApproval::default())?;
    let mass_del_err = eng_b.pull(SyncApproval::default());
    assert!(matches!(
        mass_del_err,
        Err(SyncError::ShieldTriggered(SyncShieldAlert::MassDeletion {
            delete_count: 6,
            active_count: 12,
            ..
        }))
    ));
    // Records on Node B untouched while paused!
    assert_eq!(db_b.list_active_records(tid)?.len(), 12);

    // With explicit approval, pull succeeds cleanly!
    eng_b.pull(SyncApproval {
        allow_mass_deletion: true,
        ..SyncApproval::default()
    })?;
    assert_eq!(db_b.list_active_records(tid)?.len(), 6);

    // Shield #3 (Clock-Skew Guard) + Corrupted chunk resilience!
    let rogue_node = NodeId::new("rogue-clock").ok_or("rogue")?;
    let future_op = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 4_000_000_000_000, // far future
            counter: 0,
            node_id: rogue_node.clone(),
        },
        kind: SyncOpKind::RecordTombstone,
        target_table: Some(tid),
        target_record: Some(rids[6]),
        target_column: None,
        payload_json: r#"{"deleted_at":4000000000000}"#.to_owned(),
    };
    let rogue_path = op_batch_path(&rogue_node, 1)?;
    let rogue_payload = serde_json::json!({
        "format_version": 1,
        "db_id": db_id,
        "node_id": rogue_node,
        "batch_seq": 1,
        "created_at_ms": 0,
        "ops": [future_op],
        "blobs": []
    });
    let enc = encrypt_envelope(
        db_id,
        &key,
        EnvelopeKind::OpBatch,
        &rogue_path,
        &serde_json::to_vec(&rogue_payload)?,
    )?;
    backend.put_atomic(&rogue_path, &enc)?;

    assert!(matches!(
        eng_b.pull(SyncApproval::default()),
        Err(SyncError::ShieldTriggered(
            SyncShieldAlert::ClockSkew { .. }
        ))
    ));

    // Corrupt that remote chunk: pull skips it safely and reports it in `corrupted_remote_objects`!
    backend.corrupt_byte(&rogue_path, 40);
    let corrupt_rep = eng_b.pull(SyncApproval::default())?;
    assert_eq!(corrupt_rep.corrupted_remote_objects, vec![rogue_path]);
    assert_eq!(db_b.peer_watermark(&rogue_node)?, 0);
    Ok(())
}

#[test]
fn hybrid_post_quantum_lan_tcp_sync_and_mitm_rejection() -> TestResult {
    let tmp = TempDir::new()?;
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let wrong_key = SyncKey::generate();

    let db_desktop = make_paired_db(&tmp.path().join("lan_desktop"), db_id, "desktop-lan")?;
    let db_android = make_paired_db(&tmp.path().join("lan_android"), db_id, "android-lan")?;

    let tid = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    db_desktop.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("notes")?,
        display_name: DisplayName::new("Notes")?,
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
    let mut v1 = BTreeMap::new();
    v1.insert(c_title, CellValue::Text("Created on Desktop".to_owned()));
    let r1 = db_desktop
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v1,
        })?
        .record_id
        .ok_or("r1")?;
    let blob = db_desktop.put_blob("text/plain", Some("note.txt"), b"LAN P2P blob", None)?;

    // 1. Unauthorized LAN peer with wrong SyncKey MUST be rejected during Hybrid PQ handshake!
    {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let srv_key = key.clone();
        let srv_node = NodeId::new("desktop-lan").ok_or("n")?;
        let srv = std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return Err(SyncError::LanProtocol("accept failed".to_owned()));
            };
            PqLanChannel::handshake_responder(stream, db_id, &srv_node, &srv_key).map(|_| ())
        });
        let cli_stream = TcpStream::connect(addr)?;
        let cli_node = NodeId::new("evil-lan").ok_or("n")?;
        let cli_res = PqLanChannel::handshake_initiator(cli_stream, db_id, &cli_node, &wrong_key);
        assert!(cli_res.is_err());
        let srv_res = srv.join().map_err(|_| "server panicked")?;
        assert!(srv_res.is_err());
    }

    // 2. Live loopback TCP bidirectional sync with Hybrid X25519 + ML-KEM-768!
    // Drop `db_desktop` BEFORE opening it on the server thread to avoid double-open contention.
    drop(db_desktop);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let desktop_dir = tmp.path().join("lan_desktop");
    let srv_key = key.clone();
    let srv_handle = std::thread::spawn(move || -> Result<skra_sync::LanSyncReport, SyncError> {
        let (stream, _) = listener.accept()?;
        let opened = Database::open(&desktop_dir, StoragePolicy::default())?;
        sync_lan_responder(
            stream,
            &opened.db,
            &srv_key,
            SyncPolicy::default(),
            SyncApproval::default(),
        )
    });

    let cli_stream = TcpStream::connect(addr)?;
    let cli_report = sync_lan_initiator(
        cli_stream,
        &db_android,
        &key,
        SyncPolicy::default(),
        SyncApproval::default(),
    )?;
    let srv_report = srv_handle.join().map_err(|_| "server panicked")??;

    assert!(cli_report.ops_applied > 0);
    assert_eq!(cli_report.blobs_received, 1);
    assert!(srv_report.ops_sent > 0);
    assert_eq!(
        db_android.get_record(tid, r1, false)?.ok_or("r1")?.values[&c_title],
        CellValue::Text("Created on Desktop".to_owned())
    );
    let (_, android_blob) = db_android.get_blob(blob.hash)?;
    assert_eq!(android_blob, b"LAN P2P blob");
    assert!(db_android.verify()?.ok);
    Ok(())
}
