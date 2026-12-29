//! Stateful property-based verification (`proptest`) exercising random command sequences
//! against `skra-storage` and asserting SQLite integrity, foreign-key integrity, and
//! catalog/physical/view 1:1 parity after every execution sequence.

use std::collections::BTreeMap;

use proptest::prelude::*;
use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, Decimal, DisplayName,
    FieldType, RecordId, SchemaOp, TypeConfig,
};
use skra_storage::{CreateConfig, Database};
use tempfile::TempDir;

#[derive(Clone, Debug)]
enum Step {
    Insert { text: String, num: i64 },
    Update { idx: usize, text: String, num: i64 },
    SoftDelete { idx: usize },
    Restore { idx: usize },
    RenameDisplay { suffix: u16 },
    Undo,
    Redo,
}

fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        (
            prop_oneof![
                Just("19.99"),
                Just("42"),
                Just("-0.50"),
                Just("ca. 10€"),
                Just("hello")
            ],
            -10_000i64..10_000i64,
        )
            .prop_map(|(t, num)| Step::Insert {
                text: t.to_owned(),
                num
            }),
        (
            0usize..8,
            prop_oneof![
                Just("100.00"),
                Just("not-a-number"),
                Just("0.25"),
                Just("world")
            ],
            -10_000i64..10_000i64,
        )
            .prop_map(|(idx, t, num)| Step::Update {
                idx,
                text: t.to_owned(),
                num
            }),
        (0usize..8).prop_map(|idx| Step::SoftDelete { idx }),
        (0usize..8).prop_map(|idx| Step::Restore { idx }),
        (1u16..500).prop_map(|suffix| Step::RenameDisplay { suffix }),
        Just(Step::Undo),
        Just(Step::Redo),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 40,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn random_command_sequences_preserve_all_storage_invariants(
        steps in prop::collection::vec(step_strategy(), 1..30),
        convert_to_decimal in any::<bool>(),
    ) {
        let tmp = TempDir::new().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let db = Database::create(tmp.path().join("propdb"), &CreateConfig::new("PropDB"))
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        let c_text = ColumnId::new_v7();
        let c_num = ColumnId::new_v7();

        let tid = db
            .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
                table_id: None,
                api_name: ApiName::new("entries").map_err(|e| TestCaseError::fail(e.to_string()))?,
                display_name: DisplayName::new("Entries").map_err(|e| TestCaseError::fail(e.to_string()))?,
                description: String::new(),
                columns: vec![
                    ColumnSpec {
                        column_id: Some(c_text),
                        api_name: ApiName::new("val").map_err(|e| TestCaseError::fail(e.to_string()))?,
                        display_name: DisplayName::new("Value").map_err(|e| TestCaseError::fail(e.to_string()))?,
                        field_type: FieldType::Text,
                        type_config: TypeConfig::default(),
                        constraints: ColumnConstraints::default(),
                        default_value: None,
                    },
                    ColumnSpec {
                        column_id: Some(c_num),
                        api_name: ApiName::new("qty").map_err(|e| TestCaseError::fail(e.to_string()))?,
                        display_name: DisplayName::new("Qty").map_err(|e| TestCaseError::fail(e.to_string()))?,
                        field_type: FieldType::Integer,
                        type_config: TypeConfig::default(),
                        constraints: ColumnConstraints::default(),
                        default_value: None,
                    },
                ],
            })))
            .map_err(|e| TestCaseError::fail(e.to_string()))?
            .table_id
            .ok_or_else(|| TestCaseError::fail("missing table_id"))?;

        let mut known_ids: Vec<RecordId> = Vec::new();
        let mut is_decimal = false;

        for (step_idx, step) in steps.into_iter().enumerate() {
            if convert_to_decimal && !is_decimal && step_idx == 10 {
                let change = SchemaOp::ChangeColumnType {
                    table_id: tid,
                    column_id: c_text,
                    new_type: FieldType::Decimal,
                    new_config: TypeConfig {
                        decimal_scale: 2,
                        ..TypeConfig::default()
                    },
                };
                let preview = db
                    .preview_schema_op(&change)
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                let outcome = db
                    .execute(Command::Schema(Box::new(change)))
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                prop_assert_eq!(outcome.soft_warnings, preview.quarantine_rows);
                is_decimal = true;
            }

            match step {
                Step::Insert { text, num } => {
                    let mut values = BTreeMap::new();
                    if is_decimal {
                        if let Ok(d) = text.parse::<Decimal>() {
                            values.insert(c_text, CellValue::Decimal(d));
                        }
                    } else {
                        values.insert(c_text, CellValue::Text(text));
                    }
                    values.insert(c_num, CellValue::Integer(num));
                    if let Ok(out) = db.execute(Command::InsertRecord {
                        table_id: tid,
                        record_id: None,
                        values,
                    }) && let Some(rid) = out.record_id
                    {
                        known_ids.push(rid);
                    }
                }
                Step::Update { idx, text, num } => {
                    if !known_ids.is_empty() {
                        let rid = known_ids[idx % known_ids.len()];
                        let mut patch = BTreeMap::new();
                        if !is_decimal {
                            patch.insert(c_text, CellValue::Text(text));
                        }
                        patch.insert(c_num, CellValue::Integer(num));
                        let _ = db.execute(Command::UpdateRecord {
                            table_id: tid,
                            record_id: rid,
                            patch,
                        });
                    }
                }
                Step::SoftDelete { idx } => {
                    if !known_ids.is_empty() {
                        let rid = known_ids[idx % known_ids.len()];
                        let _ = db.execute(Command::SoftDeleteRecord {
                            table_id: tid,
                            record_id: rid,
                        });
                    }
                }
                Step::Restore { idx } => {
                    if !known_ids.is_empty() {
                        let rid = known_ids[idx % known_ids.len()];
                        let _ = db.execute(Command::RestoreRecord {
                            table_id: tid,
                            record_id: rid,
                        });
                    }
                }
                Step::RenameDisplay { suffix } => {
                    if let Ok(new_name) = DisplayName::new(format!("Entries {suffix}")) {
                        let _ = db.execute(Command::Schema(Box::new(SchemaOp::RenameTableDisplay {
                            table_id: tid,
                            new_display_name: new_name,
                        })));
                    }
                }
                Step::Undo => {
                    let _ = db.execute(Command::Undo);
                }
                Step::Redo => {
                    let _ = db.execute(Command::Redo);
                }
            }
        }

        let report = db.verify().map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert!(report.ok, "verification failed: {:?}", report.issues);
    }
}
