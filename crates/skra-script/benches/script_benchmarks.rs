//! Criterion benchmarks verifying ADR-0004 latency targets for QuickJS-ng batch evaluation,
//! incremental DAG lookup, and `.d.ts` TypeScript declaration generation.

#![allow(missing_docs)]

use criterion::{Criterion, black_box, criterion_group, criterion_main};
use skra_model::{
    ApiName, CatalogSnapshot, CellValue, ColumnConstraints, ColumnDef, ColumnId, Decimal,
    DisplayName, FieldType, FormulaConfig, FormulaDep, FormulaResultType, IsoDate, Locale,
    QueryContext, SchemaVersion, SelectOption, TableDef, TableId, TypeConfig,
};
use skra_script::{
    FormulaDag, FormulaRowInput, QuickJsRuntime, ScriptLimits, generate_typescript_defs,
};

fn bench_formula_batch_1000_rows(c: &mut Criterion) {
    let rt = QuickJsRuntime::new();
    let qctx = QueryContext::new(
        0,
        IsoDate::new(2026, 12, 29).unwrap_or_else(|_| unreachable!()),
        60,
        Locale::De,
    );
    let rows: Vec<FormulaRowInput> = (0..1_000_i64)
        .map(|i| FormulaRowInput {
            fields: vec![
                (
                    "netto".to_owned(),
                    CellValue::Decimal(
                        Decimal::new(i128::from((i + 1) * 199), 2)
                            .unwrap_or_else(|_| unreachable!()),
                    ),
                ),
                ("qty".to_owned(), CellValue::Integer((i % 10) + 1)),
            ],
            relations: Vec::new(),
        })
        .collect();

    c.bench_function("formula_batch_1000_rows_decimal", |b| {
        b.iter(|| {
            let out = rt.eval_formula_batch(
                black_box("dec(row.netto).mul(row.qty).mul('1.19').round(2)"),
                black_box(&rows),
                FormulaResultType::Decimal,
                2,
                &qctx,
                ScriptLimits::formula_default(),
                None,
            );
            let _ = black_box(out);
        });
    });
}

fn bench_dts_codegen_50_tables_500_cols(c: &mut Criterion) {
    let mut tables = Vec::with_capacity(50);
    let mut columns = Vec::with_capacity(500);
    for t_idx in 0..50 {
        let tid = TableId::new_v7();
        let Ok(t_api) = ApiName::new(format!("table_{t_idx:02}")) else {
            return;
        };
        let Ok(t_disp) = DisplayName::new(format!("Table {t_idx:02}")) else {
            return;
        };
        tables.push(TableDef {
            id: tid,
            physical_name: tid.physical_name(),
            api_name: t_api,
            display_name: t_disp,
            description: String::new(),
            sort_order: t_idx,
            created_at: 0,
            updated_at: 0,
            archived_at: None,
        });
        for c_idx in 0..10 {
            let cid = ColumnId::new_v7();
            let Ok(c_api) = ApiName::new(format!("col_{c_idx:02}")) else {
                return;
            };
            let Ok(c_disp) = DisplayName::new(format!("Col {c_idx:02}")) else {
                return;
            };
            let (ft, cfg) = if c_idx == 0 {
                (
                    FieldType::SingleSelect,
                    TypeConfig {
                        select_options: vec![
                            SelectOption {
                                id: "open".to_owned(),
                                label: "Open".to_owned(),
                                color_token: None,
                            },
                            SelectOption {
                                id: "done".to_owned(),
                                label: "Done".to_owned(),
                                color_token: None,
                            },
                        ],
                        ..TypeConfig::default()
                    },
                )
            } else if c_idx == 9 {
                (
                    FieldType::Formula,
                    TypeConfig {
                        formula: Some(FormulaConfig {
                            source: "row.col_01".to_owned(),
                            result_type: FormulaResultType::Decimal,
                            decimal_scale: 2,
                            volatile: false,
                            dependencies: Vec::new(),
                        }),
                        ..TypeConfig::default()
                    },
                )
            } else {
                (FieldType::Decimal, TypeConfig::default())
            };
            columns.push(ColumnDef {
                id: cid,
                table_id: tid,
                physical_name: cid.physical_name(),
                api_name: c_api,
                display_name: c_disp,
                field_type: ft,
                type_config: cfg,
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: c_idx,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            });
        }
    }
    let catalog = CatalogSnapshot {
        schema_version: SchemaVersion(3),
        tables,
        columns,
        relations: Vec::new(),
        scripts: Vec::new(),
        views: Vec::new(),
        dashboards: Vec::new(),
        import_profiles: Vec::new(),
    };

    c.bench_function("dts_codegen_50_tables_500_cols", |b| {
        b.iter(|| {
            let dts = generate_typescript_defs(black_box(&catalog));
            let _ = black_box(dts.len());
        });
    });
}

fn bench_dag_incremental_recalc_lookup(c: &mut Criterion) {
    let tid = TableId::new_v7();
    let c_base = ColumnId::new_v7();
    let mut columns = Vec::new();
    let Ok(base_api) = ApiName::new("base") else {
        return;
    };
    let Ok(base_disp) = DisplayName::new("Base") else {
        return;
    };
    columns.push(ColumnDef {
        id: c_base,
        table_id: tid,
        physical_name: c_base.physical_name(),
        api_name: base_api,
        display_name: base_disp,
        field_type: FieldType::Integer,
        type_config: TypeConfig::default(),
        constraints: ColumnConstraints::default(),
        default_value: None,
        sort_order: 0,
        created_at: 0,
        updated_at: 0,
        archived_at: None,
    });

    let mut prev = c_base;
    for i in 1..=5 {
        let cid = ColumnId::new_v7();
        let Ok(c_api) = ApiName::new(format!("f_{i}")) else {
            return;
        };
        let Ok(c_disp) = DisplayName::new(format!("F {i}")) else {
            return;
        };
        columns.push(ColumnDef {
            id: cid,
            table_id: tid,
            physical_name: cid.physical_name(),
            api_name: c_api,
            display_name: c_disp,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.base + 1".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: vec![FormulaDep::LocalColumn { column_id: prev }],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
            sort_order: i,
            created_at: 0,
            updated_at: 0,
            archived_at: None,
        });
        prev = cid;
    }

    let Ok(t_api) = ApiName::new("t") else {
        return;
    };
    let Ok(t_disp) = DisplayName::new("T") else {
        return;
    };
    let catalog = CatalogSnapshot {
        schema_version: SchemaVersion(3),
        tables: vec![TableDef {
            id: tid,
            physical_name: tid.physical_name(),
            api_name: t_api,
            display_name: t_disp,
            description: String::new(),
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
            archived_at: None,
        }],
        columns,
        relations: Vec::new(),
        scripts: Vec::new(),
        views: Vec::new(),
        dashboards: Vec::new(),
        import_profiles: Vec::new(),
    };
    let Ok(dag) = FormulaDag::from_catalog(&catalog) else {
        return;
    };

    c.bench_function("dag_affected_5_chained_formulas", |b| {
        b.iter(|| {
            let order = dag.affected_local_formulas_topo(black_box(tid), black_box(&[c_base]));
            let _ = black_box(order);
        });
    });
}

criterion_group!(
    benches,
    bench_formula_batch_1000_rows,
    bench_dts_codegen_50_tables_500_cols,
    bench_dag_incremental_recalc_lookup
);
criterion_main!(benches);
