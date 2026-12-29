//! Criterion micro-benchmarks for M1 `skra-storage` hot paths.
#![allow(missing_docs)]

use std::collections::BTreeMap;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, DisplayName, FieldType,
    SchemaOp, TypeConfig,
};
use skra_storage::{CreateConfig, Database, StoragePolicy};
use tempfile::TempDir;

fn bench_open_and_quick_check(c: &mut Criterion) {
    let Ok(tmp) = TempDir::new() else { return };
    let path = tmp.path().join("bench_open");
    if Database::create(&path, &CreateConfig::new("Bench")).is_err() {
        return;
    }

    c.bench_function("storage/open_quick_check", |b| {
        b.iter(|| {
            let _ = Database::open(&path, StoragePolicy::default());
        });
    });
}

fn bench_insert_and_update_record(c: &mut Criterion) {
    let Ok(tmp) = TempDir::new() else { return };
    let Ok(db) = Database::create(tmp.path().join("bench_rw"), &CreateConfig::new("BenchRW"))
    else {
        return;
    };

    let c_title = ColumnId::new_v7();
    let (Ok(t_api), Ok(t_disp), Ok(c_api), Ok(c_disp)) = (
        ApiName::new("items"),
        DisplayName::new("Items"),
        ApiName::new("title"),
        DisplayName::new("Title"),
    ) else {
        return;
    };

    let Ok(out) = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: t_api,
        display_name: t_disp,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_title),
            api_name: c_api,
            display_name: c_disp,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    }))) else {
        return;
    };
    let Some(tid) = out.table_id else { return };

    c.bench_function("storage/insert_single_record_with_oplog", |b| {
        b.iter_batched(
            || {
                let mut m = BTreeMap::new();
                m.insert(c_title, CellValue::Text("Invoice item".to_owned()));
                m
            },
            |values| {
                let _ = db.execute(Command::InsertRecord {
                    table_id: tid,
                    record_id: None,
                    values,
                });
            },
            BatchSize::SmallInput,
        );
    });
}

fn bench_blob_put_inline(c: &mut Criterion) {
    let Ok(tmp) = TempDir::new() else { return };
    let Ok(db) = Database::create(tmp.path().join("bench_blob"), &CreateConfig::new("Blob")) else {
        return;
    };
    let mut counter = 0u64;
    c.bench_function("storage/put_blob_4kib_inline", |b| {
        b.iter(|| {
            counter = counter.wrapping_add(1);
            let mut buf = [0u8; 4096];
            buf[..8].copy_from_slice(&counter.to_le_bytes());
            let _ = db.put_blob("application/octet-stream", None, &buf, None);
        });
    });
}

criterion_group!(
    benches,
    bench_open_and_quick_check,
    bench_insert_and_update_record,
    bench_blob_put_inline
);
criterion_main!(benches);
