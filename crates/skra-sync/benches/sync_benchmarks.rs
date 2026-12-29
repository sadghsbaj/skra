//! Criterion benchmarks for `skra-sync`: E2EE envelope throughput, CRDT batch merging,
//! and Hybrid Post-Quantum (`X25519 + ML-KEM-768`) LAN handshake latency.
#![allow(missing_docs)]

use std::collections::BTreeMap;
use std::net::{TcpListener, TcpStream};

use criterion::{Criterion, black_box, criterion_group, criterion_main};
use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, DatabaseId, DisplayName,
    FieldType, HlcTimestamp, NodeId, OpId, SchemaOp, SyncOp, SyncOpKind, TableId, TypeConfig,
};
use skra_storage::{CreateConfig, Database};
use skra_sync::{EnvelopeKind, PqLanChannel, SyncKey, decrypt_envelope, encrypt_envelope};
use tempfile::TempDir;

fn bench_e2ee_envelope_roundtrip_100kb(c: &mut Criterion) {
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let payload = vec![0xA5u8; 100 * 1024];
    let path = "ops/node-bench/00000000000000000001.enc";

    c.bench_function("e2ee_xchacha20_envelope_100kb_roundtrip", |b| {
        b.iter(|| {
            if let Ok(enc) = encrypt_envelope(
                db_id,
                &key,
                EnvelopeKind::OpBatch,
                path,
                black_box(&payload),
            ) && let Ok(dec) = decrypt_envelope(db_id, &key, EnvelopeKind::OpBatch, path, &enc)
            {
                let _ = black_box(dec.len());
            }
        });
    });
}

fn bench_pq_lan_handshake(c: &mut Criterion) {
    let db_id = DatabaseId::new_v7();
    let key = SyncKey::generate();
    let Some(node_a) = NodeId::new("desktop-bench") else {
        return;
    };
    let Some(node_b) = NodeId::new("android-bench") else {
        return;
    };

    c.bench_function("lan_hybrid_x25519_mlkem768_handshake", |b| {
        b.iter(|| {
            let Ok(listener) = TcpListener::bind("127.0.0.1:0") else {
                return;
            };
            let Ok(addr) = listener.local_addr() else {
                return;
            };
            let key_srv = key.clone();
            let node_srv = node_b.clone();
            let srv = std::thread::spawn(move || {
                if let Ok((stream, _)) = listener.accept() {
                    let _ = PqLanChannel::handshake_responder(stream, db_id, &node_srv, &key_srv);
                }
            });
            if let Ok(stream) = TcpStream::connect(addr) {
                let _ = PqLanChannel::handshake_initiator(stream, db_id, &node_a, &key);
            }
            let _ = srv.join();
        });
    });
}

fn bench_crdt_merge_200_remote_ops(c: &mut Criterion) {
    let Ok(tmp) = TempDir::new() else {
        return;
    };
    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    let Some(peer) = NodeId::new("peer-bench") else {
        return;
    };

    let Ok(api_t) = ApiName::new("bench_items") else {
        return;
    };
    let Ok(disp_t) = DisplayName::new("Bench Items") else {
        return;
    };
    let Ok(api_c) = ApiName::new("title") else {
        return;
    };
    let Ok(disp_c) = DisplayName::new("Title") else {
        return;
    };

    let Ok(db) = Database::create(tmp.path().join("bench_db"), &CreateConfig::new("Bench")) else {
        return;
    };
    let create_res = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: api_t,
        display_name: disp_t,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(cid),
            api_name: api_c,
            display_name: disp_c,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })));
    assert!(create_res.is_ok(), "create table failed: {create_res:?}");

    let mut base_rids = Vec::with_capacity(200);
    for i in 0..200 {
        let mut vals = BTreeMap::new();
        vals.insert(cid, CellValue::Text(format!("init-{i}")));
        let insert_res = db.execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: vals,
        });
        assert!(insert_res.is_ok(), "insert record failed: {insert_res:?}");
        if let Ok(out) = insert_res
            && let Some(rid) = out.record_id
        {
            base_rids.push(rid);
        }
    }
    assert_eq!(base_rids.len(), 200);

    let mut iter_tick: u64 = 2_000_000_000_000;
    c.bench_function("crdt_apply_200_remote_cell_ops", |b| {
        b.iter(|| {
            iter_tick += 1;
            let ops: Vec<SyncOp> = base_rids
                .iter()
                .enumerate()
                .map(|(idx, &rid)| {
                    let payload_res = serde_json::to_string(&CellValue::Text(format!(
                        "remote-{iter_tick}-{idx}"
                    )));
                    assert!(
                        payload_res.is_ok(),
                        "serialize CellValue failed: {payload_res:?}"
                    );
                    SyncOp {
                        op_id: OpId::new_v7(),
                        hlc: HlcTimestamp {
                            physical_ms: iter_tick,
                            counter: u32::try_from(idx).unwrap_or(0),
                            node_id: peer.clone(),
                        },
                        kind: SyncOpKind::CellSet,
                        target_table: Some(tid),
                        target_record: Some(rid),
                        target_column: Some(cid),
                        payload_json: payload_res.unwrap_or_default(),
                    }
                })
                .collect();
            let apply_res = db.apply_remote_ops(black_box(&ops));
            assert!(
                apply_res.is_ok(),
                "apply_remote_ops failed in benchmark: {apply_res:?}"
            );
            if let Ok(out) = apply_res {
                assert_eq!(out.applied_ops, 200);
                let _ = black_box(out.applied_ops);
            }
        });
    });
}

criterion_group!(
    benches,
    bench_e2ee_envelope_roundtrip_100kb,
    bench_pq_lan_handshake,
    bench_crdt_merge_200_remote_ops
);
criterion_main!(benches);
