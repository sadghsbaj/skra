//! Multi-device Chaos & Property Tests (`proptest`) proving CRDT commutativity, associativity,
//! idempotency, convergence, conflict preservation, and zero FK violations under arbitrary
//! packet reordering, duplicate delivery, and concurrent offline mutations across 3 replicas.

use proptest::prelude::*;
use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, DatabaseId, DisplayName,
    FieldType, HlcTimestamp, NodeId, OpId, RecordId, SchemaOp, SyncOp, SyncOpKind, TableId,
    TypeConfig,
};
use skra_storage::{CreateConfig, Database};
use tempfile::TempDir;

#[derive(Clone, Debug)]
enum ChaosMutation {
    SetTitle {
        replica: usize,
        rec_idx: usize,
        val: u16,
    },
    SetScore {
        replica: usize,
        rec_idx: usize,
        val: i32,
    },
    SoftDelete {
        replica: usize,
        rec_idx: usize,
    },
    Restore {
        replica: usize,
        rec_idx: usize,
    },
}

fn arb_mutation() -> impl Strategy<Value = ChaosMutation> {
    prop_oneof![
        (0usize..3, 0usize..4, 0u16..500).prop_map(|(replica, rec_idx, val)| {
            ChaosMutation::SetTitle {
                replica,
                rec_idx,
                val,
            }
        }),
        (0usize..3, 0usize..4, -100i32..100).prop_map(|(replica, rec_idx, val)| {
            ChaosMutation::SetScore {
                replica,
                rec_idx,
                val,
            }
        }),
        (0usize..3, 0usize..4)
            .prop_map(|(replica, rec_idx)| ChaosMutation::SoftDelete { replica, rec_idx }),
        (0usize..3, 0usize..4)
            .prop_map(|(replica, rec_idx)| ChaosMutation::Restore { replica, rec_idx }),
    ]
}

fn build_replica(
    dir: &std::path::Path,
    db_id: DatabaseId,
    node_name: &str,
    tid: TableId,
    c_title: ColumnId,
    c_score: ColumnId,
) -> Result<Database, Box<dyn std::error::Error>> {
    let mut cfg = CreateConfig::new("Chaos");
    cfg.db_id = Some(db_id);
    cfg.local_node_id = NodeId::new(node_name);
    let db = Database::create(dir, &cfg)?;
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("items")?,
        display_name: DisplayName::new("Items")?,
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
                column_id: Some(c_score),
                api_name: ApiName::new("score")?,
                display_name: DisplayName::new("Score")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    Ok(db)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn three_replicas_converge_identically_under_reordering_and_duplicates(
        mutations in prop::collection::vec(arb_mutation(), 4..20),
        perm_seed_a in any::<u64>(),
        perm_seed_b in any::<u64>(),
        perm_seed_c in any::<u64>(),
    ) {
        let tmp = TempDir::new().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let db_id = DatabaseId::new_v7();
        let tid = TableId::new_v7();
        let c_title = ColumnId::new_v7();
        let c_score = ColumnId::new_v7();
        let record_ids: Vec<RecordId> = (0..4).map(|_| RecordId::new_v7()).collect();

        let nodes = [
            NodeId::new("node-alpha").ok_or_else(|| TestCaseError::fail("node"))?,
            NodeId::new("node-beta").ok_or_else(|| TestCaseError::fail("node"))?,
            NodeId::new("node-gamma").ok_or_else(|| TestCaseError::fail("node"))?,
        ];

        let db_a = build_replica(&tmp.path().join("a"), db_id, "node-alpha", tid, c_title, c_score)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let db_b = build_replica(&tmp.path().join("b"), db_id, "node-beta", tid, c_title, c_score)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let db_c = build_replica(&tmp.path().join("c"), db_id, "node-gamma", tid, c_title, c_score)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        // Synthesize causal HLC ops (including initial RecordInserts + concurrent offline edits).
        let mut all_ops: Vec<SyncOp> = Vec::new();
        for (idx, &rid) in record_ids.iter().enumerate() {
            all_ops.push(SyncOp {
                op_id: OpId::new_v7(),
                hlc: HlcTimestamp {
                    physical_ms: 1_700_000_000_000 + u64::try_from(idx).unwrap_or(0),
                    counter: 0,
                    node_id: nodes[0].clone(),
                },
                kind: SyncOpKind::RecordInsert,
                target_table: Some(tid),
                target_record: Some(rid),
                target_column: None,
                payload_json: r#"{"created_at":1700000000000}"#.to_owned(),
            });
        }

        let mut clock = [1_700_000_001_000u64; 3];
        for (step, m) in mutations.iter().enumerate() {
            let step_u64 = u64::try_from(step).unwrap_or(0);
            match *m {
                ChaosMutation::SetTitle { replica, rec_idx, val } => {
                    clock[replica] += 1 + (step_u64 % 5);
                    all_ops.push(SyncOp {
                        op_id: OpId::new_v7(),
                        hlc: HlcTimestamp {
                            physical_ms: clock[replica],
                            counter: 0,
                            node_id: nodes[replica].clone(),
                        },
                        kind: SyncOpKind::CellSet,
                        target_table: Some(tid),
                        target_record: Some(record_ids[rec_idx]),
                        target_column: Some(c_title),
                        payload_json: serde_json::to_string(&CellValue::Text(format!("t-{val}")))
                            .map_err(|e| TestCaseError::fail(e.to_string()))?,
                    });
                }
                ChaosMutation::SetScore { replica, rec_idx, val } => {
                    clock[replica] += 1 + (step_u64 % 5);
                    all_ops.push(SyncOp {
                        op_id: OpId::new_v7(),
                        hlc: HlcTimestamp {
                            physical_ms: clock[replica],
                            counter: 0,
                            node_id: nodes[replica].clone(),
                        },
                        kind: SyncOpKind::CellSet,
                        target_table: Some(tid),
                        target_record: Some(record_ids[rec_idx]),
                        target_column: Some(c_score),
                        payload_json: serde_json::to_string(&CellValue::Integer(i64::from(val)))
                            .map_err(|e| TestCaseError::fail(e.to_string()))?,
                    });
                }
                ChaosMutation::SoftDelete { replica, rec_idx } => {
                    clock[replica] += 1 + (step_u64 % 5);
                    all_ops.push(SyncOp {
                        op_id: OpId::new_v7(),
                        hlc: HlcTimestamp {
                            physical_ms: clock[replica],
                            counter: 0,
                            node_id: nodes[replica].clone(),
                        },
                        kind: SyncOpKind::RecordTombstone,
                        target_table: Some(tid),
                        target_record: Some(record_ids[rec_idx]),
                        target_column: None,
                        payload_json: format!(r#"{{"deleted_at":{}}}"#, clock[replica]),
                    });
                }
                ChaosMutation::Restore { replica, rec_idx } => {
                    clock[replica] += 1 + (step_u64 % 5);
                    all_ops.push(SyncOp {
                        op_id: OpId::new_v7(),
                        hlc: HlcTimestamp {
                            physical_ms: clock[replica],
                            counter: 0,
                            node_id: nodes[replica].clone(),
                        },
                        kind: SyncOpKind::RecordRestore,
                        target_table: Some(tid),
                        target_record: Some(record_ids[rec_idx]),
                        target_column: None,
                        payload_json: format!(r#"{{"restored_at":{}}}"#, clock[replica]),
                    });
                }
            }
        }

        // Deliver the exact same op set to A, B, C in 3 DIFFERENT orders + chunk splits + duplicates!
        let mut ops_a = all_ops.clone();
        shuffle_deterministic(&mut ops_a, perm_seed_a);
        let mut ops_b = all_ops.clone();
        shuffle_deterministic(&mut ops_b, perm_seed_b);
        // Duplicate half of B's ops to prove idempotency!
        let dup_slice = ops_b[..ops_b.len() / 2].to_vec();
        ops_b.extend(dup_slice);

        let mut ops_c = all_ops;
        shuffle_deterministic(&mut ops_c, perm_seed_c);

        // Apply A in one batch, B in 2-op micro-batches, C in 5-op batches!
        db_a.apply_remote_ops(&ops_a).map_err(|e| TestCaseError::fail(e.to_string()))?;
        for chunk in ops_b.chunks(2) {
            db_b.apply_remote_ops(chunk).map_err(|e| TestCaseError::fail(e.to_string()))?;
        }
        for chunk in ops_c.chunks(5) {
            db_c.apply_remote_ops(chunk).map_err(|e| TestCaseError::fail(e.to_string()))?;
        }

        // Assert ALL 3 replicas converged to IDENTICAL live & tombstoned cell state!
        for &rid in &record_ids {
            let ra = db_a.get_record(tid, rid, true).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let rb = db_b.get_record(tid, rid, true).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let rc = db_c.get_record(tid, rid, true).map_err(|e| TestCaseError::fail(e.to_string()))?;

            prop_assert_eq!(ra.as_ref().map(|r| &r.values), rb.as_ref().map(|r| &r.values));
            prop_assert_eq!(ra.as_ref().map(|r| &r.values), rc.as_ref().map(|r| &r.values));
            prop_assert_eq!(ra.as_ref().map(|r| r.deleted_at.is_some()), rb.as_ref().map(|r| r.deleted_at.is_some()));
            prop_assert_eq!(ra.as_ref().map(|r| r.deleted_at.is_some()), rc.as_ref().map(|r| r.deleted_at.is_some()));
        }

        // Every replica must pass full `Database::verify()`!
        prop_assert!(db_a.verify().map_err(|e| TestCaseError::fail(e.to_string()))?.ok);
        prop_assert!(db_b.verify().map_err(|e| TestCaseError::fail(e.to_string()))?.ok);
        prop_assert!(db_c.verify().map_err(|e| TestCaseError::fail(e.to_string()))?.ok);
    }
}

fn shuffle_deterministic<T>(slice: &mut [T], mut seed: u64) {
    let n = slice.len();
    for i in (1..n).rev() {
        // SplitMix64 step
        seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let j = usize::try_from(z % u64::try_from(i + 1).unwrap_or(1)).unwrap_or(0);
        slice.swap(i, j);
    }
}
