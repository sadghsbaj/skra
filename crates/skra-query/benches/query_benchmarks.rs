#![allow(
    missing_docs,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use skra_model::{
    AggregateClause, AggregateFunc, AggregateSpec, ApiName, CellValue, ColumnConstraints, ColumnId,
    ColumnRef, ColumnSpec, Command, CountMode, Decimal, DisplayName, FieldType, GroupByClause,
    IsoDate, Locale, NullsOrder, OnDeletePolicy, PageDirection, PaginationSpec, QueryContext,
    QuerySpec, RecordId, RelationDirection, RelationId, RelationKind, RollupAgg, RollupConfig,
    SchemaOp, SelectOption, SortClause, SortDirection, TableId, TypeConfig,
};
use skra_query::{QueryEngine, QueryOptions, parse_quick_filter};
use skra_storage::{CreateConfig, Database};
use tempfile::TempDir;

struct BenchFixture {
    _tmp: TempDir,
    db: Database,
    t_customers: TableId,
    t_invoices: TableId,
    c_inv_status: ColumnId,
    c_inv_amount: ColumnId,
    c_inv_due: ColumnId,
    ctx: QueryContext,
}

fn build_fixture(num_customers: usize, invoices_per_customer: usize) -> BenchFixture {
    let tmp = TempDir::new().expect("tempdir");
    let db =
        Database::create(tmp.path().join("bench_db"), &CreateConfig::new("Bench")).expect("db");

    let t_customers = TableId::new_v7();
    let t_invoices = TableId::new_v7();
    let c_cname = ColumnId::new_v7();
    let c_inv_title = ColumnId::new_v7();
    let c_inv_amount = ColumnId::new_v7();
    let c_inv_due = ColumnId::new_v7();
    let c_inv_status = ColumnId::new_v7();

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_customers),
        api_name: ApiName::new("customers").expect("api"),
        display_name: DisplayName::new("Kunden").expect("disp"),
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_cname),
            api_name: ApiName::new("name").expect("api"),
            display_name: DisplayName::new("Name").expect("disp"),
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))
    .expect("create customers");

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_invoices),
        api_name: ApiName::new("invoices").expect("api"),
        display_name: DisplayName::new("Rechnungen").expect("disp"),
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_inv_title),
                api_name: ApiName::new("title").expect("api"),
                display_name: DisplayName::new("Titel").expect("disp"),
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_inv_amount),
                api_name: ApiName::new("amount").expect("api"),
                display_name: DisplayName::new("Betrag").expect("disp"),
                field_type: FieldType::Decimal,
                type_config: TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_inv_due),
                api_name: ApiName::new("due_date").expect("api"),
                display_name: DisplayName::new("Fällig").expect("disp"),
                field_type: FieldType::Date,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_inv_status),
                api_name: ApiName::new("status").expect("api"),
                display_name: DisplayName::new("Status").expect("disp"),
                field_type: FieldType::SingleSelect,
                type_config: TypeConfig {
                    select_options: vec![
                        SelectOption {
                            id: "open".to_owned(),
                            label: "Offen".to_owned(),
                            color_token: None,
                        },
                        SelectOption {
                            id: "paid".to_owned(),
                            label: "Bezahlt".to_owned(),
                            color_token: None,
                        },
                    ],
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))
    .expect("create invoices");

    let rel_id = RelationId::new_v7();
    let c_fk = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_table_id: t_invoices,
        source_column_id: Some(c_fk),
        api_name: ApiName::new("customer").expect("api"),
        display_name: DisplayName::new("Kunde").expect("disp"),
        target_table_id: t_customers,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: None,
        reverse_display_name: None,
    })))
    .expect("create relation");

    let c_total = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_customers,
        column: Box::new(ColumnSpec {
            column_id: Some(c_total),
            api_name: ApiName::new("total_revenue").expect("api"),
            display_name: DisplayName::new("Umsatz").expect("disp"),
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(RollupConfig {
                    relation_id: rel_id,
                    direction: RelationDirection::Reverse,
                    target_column_id: Some(c_inv_amount),
                    agg: RollupAgg::Sum,
                    filter: None,
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))
    .expect("add rollup");

    let mut batch_cmds = Vec::with_capacity(num_customers * (invoices_per_customer + 1));
    let mut cust_ids = Vec::with_capacity(num_customers);
    for i in 0..num_customers {
        let cid = RecordId::new_v7();
        cust_ids.push(cid);
        let mut v = BTreeMap::new();
        v.insert(c_cname, CellValue::Text(format!("Kunde Müller {i}")));
        batch_cmds.push(Command::InsertRecord {
            table_id: t_customers,
            record_id: Some(cid),
            values: v,
        });
    }
    for (ci, &cid) in cust_ids.iter().enumerate() {
        for j in 0..invoices_per_customer {
            let idx = ci * invoices_per_customer + j;
            let mut v = BTreeMap::new();
            v.insert(c_fk, CellValue::Relation(cid));
            v.insert(
                c_inv_title,
                CellValue::Text(format!("Rechnung Acme Beratung #{idx}")),
            );
            v.insert(
                c_inv_amount,
                CellValue::Decimal(
                    Decimal::new(i128::try_from((idx % 5_000) * 100 + 50).unwrap_or(100), 2)
                        .expect("dec"),
                ),
            );
            let day = 20_000i32 + i32::try_from(idx % 365).unwrap_or(0);
            v.insert(
                c_inv_due,
                CellValue::Date(IsoDate::from_days_since_epoch(day).expect("date")),
            );
            v.insert(
                c_inv_status,
                CellValue::SingleSelect(if idx.is_multiple_of(2) {
                    "open".to_owned()
                } else {
                    "paid".to_owned()
                }),
            );
            batch_cmds.push(Command::InsertRecord {
                table_id: t_invoices,
                record_id: None,
                values: v,
            });
        }
    }
    for cmd in batch_cmds {
        db.execute(cmd).expect("seed");
    }

    let ctx = QueryContext::new(
        1_798_545_600_000,
        IsoDate::new(2026, 12, 29).expect("date"),
        60,
        Locale::De,
    );

    BenchFixture {
        _tmp: tmp,
        db,
        t_customers,
        t_invoices,
        c_inv_status,
        c_inv_amount,
        c_inv_due,
        ctx,
    }
}

fn query_engine_benchmarks(c: &mut Criterion) {
    // 100 customers x 20 invoices = 2,000 invoice rows seeded cleanly through `Database::execute`.
    let fix = build_fixture(100, 20);
    let engine = QueryEngine::new(&fix.db);
    let catalog = engine.catalog_snapshot().expect("catalog");
    let opts = QueryOptions::default();

    // Seed a deep keyset cursor from the middle of the table.
    let first_page = engine
        .query_page(
            &QuerySpec {
                table_id: fix.t_invoices,
                sort: vec![SortClause {
                    column: ColumnRef::User(fix.c_inv_due),
                    direction: SortDirection::Desc,
                    nulls: NullsOrder::Last,
                    case_insensitive: false,
                }],
                pagination: PaginationSpec {
                    limit: 100,
                    ..PaginationSpec::default()
                },
                count_mode: CountMode::None,
                ..QuerySpec::new(fix.t_invoices)
            },
            &fix.ctx,
            &opts,
        )
        .expect("seed page");
    let cursor = first_page.next_cursor;

    c.bench_function("keyset_page_100_on_10k_rows", |b| {
        b.iter(|| {
            let spec = QuerySpec {
                table_id: fix.t_invoices,
                sort: vec![SortClause {
                    column: ColumnRef::User(fix.c_inv_due),
                    direction: SortDirection::Desc,
                    nulls: NullsOrder::Last,
                    case_insensitive: false,
                }],
                pagination: PaginationSpec {
                    limit: 100,
                    cursor: cursor.clone(),
                    direction: PageDirection::Forward,
                },
                count_mode: CountMode::None,
                ..QuerySpec::new(fix.t_invoices)
            };
            black_box(engine.query_page(&spec, &fix.ctx, &opts).expect("page"));
        });
    });

    c.bench_function("fts5_global_search_10k_rows", |b| {
        b.iter(|| {
            black_box(
                engine
                    .search_global("Acme Beratung 42", 25, &opts)
                    .expect("fts"),
            );
        });
    });

    c.bench_function("rollup_mode_a_viewport_50_customers", |b| {
        b.iter(|| {
            let spec = QuerySpec {
                table_id: fix.t_customers,
                pagination: PaginationSpec {
                    limit: 50,
                    ..PaginationSpec::default()
                },
                count_mode: CountMode::None,
                ..QuerySpec::new(fix.t_customers)
            };
            black_box(engine.query_page(&spec, &fix.ctx, &opts).expect("rollup"));
        });
    });

    c.bench_function("aggregate_group_by_decimal_sum_10k_rows", |b| {
        b.iter(|| {
            let spec = AggregateSpec {
                table_id: fix.t_invoices,
                filter: None,
                group_by: vec![GroupByClause {
                    column: ColumnRef::User(fix.c_inv_status),
                    date_bucket: None,
                }],
                aggregates: vec![
                    AggregateClause {
                        alias: "cnt".to_owned(),
                        func: AggregateFunc::CountRows,
                    },
                    AggregateClause {
                        alias: "sum".to_owned(),
                        func: AggregateFunc::Sum(ColumnRef::User(fix.c_inv_amount)),
                    },
                ],
                sort: vec![],
                include_deleted: false,
                limit: None,
            };
            black_box(engine.query_aggregate(&spec, &fix.ctx, &opts).expect("agg"));
        });
    });

    c.bench_function("parse_quick_filter_de_complex", |b| {
        b.iter(|| {
            black_box(parse_quick_filter(
                &catalog,
                fix.t_invoices,
                "status:offen betrag:>1.200,50 fällig:diese woche -hat:quarantäne \"Acme GmbH\"",
                &fix.ctx,
            ));
        });
    });
}

criterion_group!(benches, query_engine_benchmarks);
criterion_main!(benches);
