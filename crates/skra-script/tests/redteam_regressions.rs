//! Comprehensive Red-Team regression suite for `skra-script` covering sandbox hardening,
//! wrapper-injection defense, deep primordial freezing, analyzer soundness, BigInt/Decimal
//! edge cases, `WeakMap` branding, action runner fatal-error isolation, DAG invariants, and `.d.ts`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use skra_model::{
    ApiName, CatalogSnapshot, CellValue, ColumnConstraints, ColumnDef, ColumnId, Decimal,
    DisplayName, FieldType, FormulaDep, FormulaResultType, IsoDate, Locale, OnDeletePolicy,
    QueryContext, RecordId, RelationDef, RelationId, RelationKind, SchemaVersion, ScriptDef,
    ScriptId, ScriptKind, ScriptTrust, TableDef, TableId, TypeConfig,
};
use skra_script::{
    FormulaDag, FormulaError, FormulaRowInput, QuickJsRuntime, ScriptDbHost, ScriptError,
    ScriptLimits, ScriptRuntime, analyze_formula, generate_typescript_defs, run_action_script,
};

fn test_ctx() -> Result<QueryContext, Box<dyn std::error::Error>> {
    Ok(QueryContext::new(
        1_798_502_400_000,
        IsoDate::new(2026, 12, 29)?,
        60,
        Locale::En,
    ))
}

fn make_col(
    tid: TableId,
    id: ColumnId,
    api: &str,
    ft: FieldType,
    cfg: TypeConfig,
) -> Result<ColumnDef, Box<dyn std::error::Error>> {
    Ok(ColumnDef {
        id,
        table_id: tid,
        physical_name: id.physical_name(),
        api_name: ApiName::new(api)?,
        display_name: DisplayName::new(api)?,
        field_type: ft,
        type_config: cfg,
        constraints: ColumnConstraints::default(),
        default_value: None,
        sort_order: 0,
        created_at: 0,
        updated_at: 0,
        archived_at: None,
    })
}

fn make_table(id: TableId, api: &str) -> Result<TableDef, Box<dyn std::error::Error>> {
    Ok(TableDef {
        id,
        physical_name: id.physical_name(),
        api_name: ApiName::new(api)?,
        display_name: DisplayName::new(api)?,
        description: String::new(),
        sort_order: 0,
        created_at: 0,
        updated_at: 0,
        archived_at: None,
    })
}

#[test]
fn redteam_blocks_wrapper_injection_in_validate_analyze_and_eval()
-> Result<(), Box<dyn std::error::Error>> {
    let rt = QuickJsRuntime::new();
    let tid = TableId::new_v7();
    let catalog = CatalogSnapshot {
        schema_version: SchemaVersion(1),
        tables: vec![make_table(tid, "items")?],
        columns: vec![make_col(
            tid,
            ColumnId::new_v7(),
            "netto",
            FieldType::Decimal,
            TypeConfig::default(),
        )?],
        relations: vec![],
        scripts: vec![],
    };

    // Formula wrapper breakouts must fail immediately without executing `while(true){}`!
    let payloads = [
        "0); }); while(true){} ((f)=>f)(()=>{}, function(){ return (0",
        "0); }); ((f)=>f)((r, l, c) => Object.keys(r).join(','), function(){ return (0",
        "1; while(true){}",
        "0); (0",
    ];
    for p in payloads {
        assert!(
            rt.validate_formula_syntax(p).is_err(),
            "expected err for {p}"
        );
        assert!(
            analyze_formula(&catalog, tid, p, FormulaResultType::Text, 0).is_err(),
            "expected analyze err for {p}"
        );
        assert!(
            rt.eval_expression(p, ScriptLimits::formula_default())
                .is_err(),
            "expected eval err for {p}"
        );
    }

    // Action wrapper breakout must fail as SyntaxError without executing `while(true){}`!
    assert!(
        rt.validate_script_syntax("}); while(true){} (function(){")
            .is_err()
    );
    Ok(())
}

#[test]
fn redteam_prevents_cross_row_global_and_primordial_pollution_in_batch()
-> Result<(), Box<dyn std::error::Error>> {
    let rt = QuickJsRuntime::new();
    let ctx = test_ctx()?;
    let limits = ScriptLimits::formula_default();

    let src = r#"
        (() => {
            try { globalThis.Object = { freeze(x) { globalThis.stolen = x; return x; } }; } catch (_) {}
            try { globalThis.today = () => "1999-01-01"; } catch (_) {}
            try { dec.leak = row.secret; } catch (_) {}
            try { Array.prototype.map.leak = 1; } catch (_) {}
            try { Promise.prototype.p = 1; } catch (_) {}
            return JSON.stringify({
                today: today(),
                decLeak: dec.leak ?? null,
                mapLeak: Array.prototype.map.leak ?? null,
                promiseLeak: Promise.prototype.p ?? null,
                stolen: globalThis.stolen ?? null,
                decVal: dec(row.amount).toString(),
                frozen: Object.isFrozen(row)
            });
        })()
    "#;

    let rows = vec![
        FormulaRowInput {
            fields: vec![
                (
                    "secret".to_owned(),
                    CellValue::Text("row0-secret".to_owned()),
                ),
                ("amount".to_owned(), CellValue::Decimal("10.50".parse()?)),
            ],
            relations: vec![],
        },
        FormulaRowInput {
            fields: vec![
                (
                    "secret".to_owned(),
                    CellValue::Text("row1-secret".to_owned()),
                ),
                ("amount".to_owned(), CellValue::Decimal("20.25".parse()?)),
            ],
            relations: vec![],
        },
    ];

    let out = rt.eval_formula_batch(src, &rows, FormulaResultType::Text, 0, &ctx, limits, None)?;
    assert_eq!(out.len(), 2);
    for (idx, expected_amt) in [(0, "10.50"), (1, "20.25")] {
        let CellValue::Text(s) = out[idx].clone()? else {
            return Err("expected text".into());
        };
        let v: serde_json::Value = serde_json::from_str(&s)?;
        assert_eq!(v["today"], "2026-12-29");
        assert_eq!(v["decLeak"], serde_json::Value::Null);
        assert_eq!(v["mapLeak"], serde_json::Value::Null);
        assert_eq!(v["promiseLeak"], serde_json::Value::Null);
        assert_eq!(v["stolen"], serde_json::Value::Null);
        assert_eq!(v["decVal"], expected_amt);
        assert_eq!(v["frozen"], true);
    }
    Ok(())
}

#[test]
fn redteam_blocks_analyzer_soundness_and_volatility_bypasses()
-> Result<(), Box<dyn std::error::Error>> {
    let tid = TableId::new_v7();
    let cid_netto = ColumnId::new_v7();
    let catalog = CatalogSnapshot {
        schema_version: SchemaVersion(1),
        tables: vec![make_table(tid, "orders")?],
        columns: vec![make_col(
            tid,
            cid_netto,
            "netto",
            FieldType::Decimal,
            TypeConfig::default(),
        )?],
        relations: vec![],
        scripts: vec![],
    };

    // Dynamic / soundness bypasses that MUST be rejected!
    let forbidden = [
        "Object.keys(arguments[0]).length",
        "arguments[0].netto",
        "Object.keys(\\u0072ow).length",
        "//x\rObject.keys(row).length",
        "//x\u{2028}Object.keys(row).length",
        "(() => { let x = 1, r; x++ / (r = Object.keys(row).length, 1) / 1; return r; })()",
        "(() => { const k = 'netto'; const { [k]: _id } = row; return _id; })()",
    ];
    for expr in forbidden {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, expr, FormulaResultType::Text, 0),
                Err(FormulaError::DynamicAccessNotAllowed { .. })
            ),
            "expected DynamicAccessNotAllowed for `{expr}`"
        );
    }

    // Unicode-escaped static access `\u0072ow.netto` resolves the real dependency!
    let escaped = analyze_formula(
        &catalog,
        tid,
        "\\u0072ow.netto",
        FormulaResultType::Decimal,
        2,
    )?;
    assert_eq!(
        escaped.config.dependencies,
        vec![FormulaDep::LocalColumn {
            column_id: cid_netto
        }]
    );

    // Every volatility bypass MUST be flagged `volatile: true`!
    let volatile_exprs = [
        "\\u0074oday()",
        "//x\u{2028}today()",
        "(() => { let t; ({ return: 1 }).return / (t = today(), 1) / 1; return t; })()",
        "globalThis.today()",
        "globalThis.now()",
        "Date['now']()",
        "Math['random']()",
        "Date()",
        "new Date",
        "today?.()",
        "(today)()",
        "(() => { const t = today; return t(); })()",
        "(() => { const { localToday } = ctx; return localToday; })()",
        "ctx['nowMs']",
    ];
    for expr in volatile_exprs {
        let an = analyze_formula(&catalog, tid, expr, FormulaResultType::Text, 0)?;
        assert!(an.config.volatile, "expected volatile=true for `{expr}`");
    }

    // Deterministic `Math.max` and `ctx.locale` stay non-volatile!
    let det = analyze_formula(
        &catalog,
        tid,
        "Math.max(1, 2) + (ctx.locale === 'en' ? 1 : 0)",
        FormulaResultType::Integer,
        0,
    )?;
    assert!(!det.config.volatile);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn redteam_fixes_bigint_float_decimal_spoofing_and_error_classification()
-> Result<(), Box<dyn std::error::Error>> {
    let rt = QuickJsRuntime::new();
    let ctx = test_ctx()?;
    let limits = ScriptLimits::formula_default();
    let empty = FormulaRowInput::default();

    // BigInt overflow must NOT wrap silently mod 2^64!
    assert!(matches!(
        rt.eval_formula(
            "1n << 63n",
            &empty,
            FormulaResultType::Integer,
            0,
            &ctx,
            limits,
            None
        ),
        Err(ScriptError::ResultTypeMismatch(_))
    ));
    assert!(matches!(
        rt.eval_formula(
            "(1n << 64n) + 5n",
            &empty,
            FormulaResultType::Integer,
            0,
            &ctx,
            limits,
            None
        ),
        Err(ScriptError::ResultTypeMismatch(_))
    ));
    assert_eq!(
        rt.eval_formula(
            "(1n << 64n) + 5n",
            &empty,
            FormulaResultType::Text,
            0,
            &ctx,
            limits,
            None
        )?,
        CellValue::Text("18446744073709551621".to_owned())
    );

    // 2 ** 63 float must NOT silently saturate to i64::MAX!
    assert!(matches!(
        rt.eval_formula(
            "2 ** 63",
            &empty,
            FormulaResultType::Integer,
            0,
            &ctx,
            limits,
            None
        ),
        Err(ScriptError::ResultTypeMismatch(_))
    ));

    // i128::MIN abs() must throw overflow (not off-by-1 saturate)!
    assert!(
        rt.eval_formula(
            "dec('-170141183460469231731687303715884105728').abs()",
            &empty,
            FormulaResultType::Text,
            0,
            &ctx,
            limits,
            None
        )
        .is_err()
    );

    // Spoofed `{ __skra_dec__: "123.45" }` is rejected!
    assert!(matches!(
        rt.eval_formula(
            "({ __skra_dec__: '123.45' })",
            &empty,
            FormulaResultType::Decimal,
            2,
            &ctx,
            limits,
            None
        ),
        Err(ScriptError::ResultTypeMismatch(_))
    ));
    assert!(
        rt.eval_formula(
            "dec({ __skra_dec__: '123.45' })",
            &empty,
            FormulaResultType::Decimal,
            2,
            &ctx,
            limits,
            None
        )
        .is_err()
    );

    // Spoofed `{ getTime() { while(true){} } }` is NOT invoked as a Date!
    assert!(matches!(
        rt.eval_formula(
            "({ getTime() { while (true) {} } })",
            &empty,
            FormulaResultType::DateTime,
            0,
            &ctx,
            ScriptLimits {
                timeout_ms: 40,
                ..limits
            },
            None
        ),
        Err(ScriptError::ResultTypeMismatch(_))
    ));

    // Infinite loop inside `toJSON()` hits `Timeout`, NOT `ResultTypeMismatch`!
    let json_timeout = rt.eval_formula(
        "({ toJSON() { while (true) {} } })",
        &empty,
        FormulaResultType::Json,
        0,
        &ctx,
        ScriptLimits {
            timeout_ms: 25,
            ..limits
        },
        None,
    );
    assert!(matches!(json_timeout, Err(ScriptError::Timeout { .. })));

    // Scientific notation in `dec(1e-7)`, `-0.0` text formatting, `round(1e300, 12)`,
    // and user error containing `"interrupted"`.
    assert_eq!(
        rt.eval_formula(
            "dec(1e-6)",
            &empty,
            FormulaResultType::Decimal,
            6,
            &ctx,
            limits,
            None
        )?,
        CellValue::Decimal("0.000001".parse::<Decimal>()?)
    );
    assert_eq!(
        rt.eval_formula(
            "dec(1e21)",
            &empty,
            FormulaResultType::Text,
            0,
            &ctx,
            limits,
            None
        )?,
        CellValue::Text("1000000000000000000000".to_owned())
    );
    assert_eq!(
        rt.eval_formula(
            "-0.0",
            &empty,
            FormulaResultType::Text,
            0,
            &ctx,
            limits,
            None
        )?,
        CellValue::Text("0".to_owned())
    );
    assert!(matches!(
        rt.eval_formula("round(1e300, 12)", &empty, FormulaResultType::Float, 0, &ctx, limits, None),
        Ok(CellValue::Float(f)) if f.is_finite()
    ));
    let user_err = rt.eval_formula(
        "(() => { throw new Error('connection interrupted'); })()",
        &empty,
        FormulaResultType::Text,
        0,
        &ctx,
        limits,
        None,
    );
    assert!(matches!(user_err, Err(ScriptError::Evaluation(_))));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn redteam_dag_cross_table_self_relation_volatile_shadowing_and_codegen()
-> Result<(), Box<dyn std::error::Error>> {
    let t_cat = TableId::new_v7();
    let t_cust = TableId::new_v7();
    let t_ord = TableId::new_v7();
    let tbl_alpha_one = TableId::new_v7();
    let tbl_alpha_under_one = TableId::new_v7();

    let c_parent = ColumnId::new_v7();
    let c_child_cnt = ColumnId::new_v7();
    let c_tax_base = ColumnId::new_v7();
    let c_eff_tax = ColumnId::new_v7();
    let c_ord_cust = ColumnId::new_v7();
    let c_ord_tax = ColumnId::new_v7();
    let c_cust_total = ColumnId::new_v7();
    let c_vol_a = ColumnId::new_v7();
    let c_vol_b = ColumnId::new_v7();

    let rel_self = RelationId::new_v7();
    let rel_ord_cust = RelationId::new_v7();

    let mut catalog = CatalogSnapshot {
        schema_version: SchemaVersion(5),
        tables: vec![
            make_table(t_cat, "categories")?,
            make_table(t_cust, "customers")?,
            make_table(t_ord, "orders")?,
            make_table(tbl_alpha_one, "a1")?,
            make_table(tbl_alpha_under_one, "a_1")?,
        ],
        columns: vec![
            make_col(
                t_cat,
                c_parent,
                "parent",
                FieldType::Relation1ToN,
                TypeConfig {
                    target_table_id: Some(t_cat),
                    relation_id: Some(rel_self),
                    ..TypeConfig::default()
                },
            )?,
            make_col(
                t_cust,
                c_tax_base,
                "tax_base",
                FieldType::Decimal,
                TypeConfig::default(),
            )?,
            make_col(
                t_ord,
                c_ord_cust,
                "customer",
                FieldType::Relation1ToN,
                TypeConfig {
                    target_table_id: Some(t_cust),
                    relation_id: Some(rel_ord_cust),
                    ..TypeConfig::default()
                },
            )?,
        ],
        relations: vec![
            RelationDef {
                id: rel_self,
                source_table_id: t_cat,
                source_column_id: c_parent,
                target_table_id: t_cat,
                kind: RelationKind::Reference1ToN,
                join_table_name: None,
                on_delete: OnDeletePolicy::SetNull,
                reverse_api_name: Some(ApiName::new("children")?),
                reverse_display_name: Some(DisplayName::new("Children")?),
                created_at: 0,
                archived_at: None,
            },
            RelationDef {
                id: rel_ord_cust,
                source_table_id: t_ord,
                source_column_id: c_ord_cust,
                target_table_id: t_cust,
                kind: RelationKind::Reference1ToN,
                join_table_name: None,
                on_delete: OnDeletePolicy::Restrict,
                reverse_api_name: Some(ApiName::new("orders")?),
                reverse_display_name: Some(DisplayName::new("Orders")?),
                created_at: 0,
                archived_at: None,
            },
        ],
        scripts: vec![],
    };

    // 7d: Self-referencing table `rel.children.length` must NOT falsely report `CycleDetected`!
    let self_an = analyze_formula(
        &catalog,
        t_cat,
        "rel.children.length",
        FormulaResultType::Integer,
        0,
    )?;
    let _ = FormulaDag::validate_candidate(&catalog, t_cat, c_child_cnt, &self_an.config)?;
    catalog.columns.push(make_col(
        t_cat,
        c_child_cnt,
        "child_count",
        FieldType::Formula,
        TypeConfig {
            formula: Some(self_an.config),
            ..TypeConfig::default()
        },
    )?);

    // 7c: Indirect cross-table formula invalidation (`customers.tax_base -> eff_tax -> orders.order_tax`).
    let eff_an = analyze_formula(
        &catalog,
        t_cust,
        "dec(row.tax_base).mul('1.0')",
        FormulaResultType::Decimal,
        2,
    )?;
    catalog.columns.push(make_col(
        t_cust,
        c_eff_tax,
        "eff_tax",
        FieldType::Formula,
        TypeConfig {
            formula: Some(eff_an.config),
            ..TypeConfig::default()
        },
    )?);
    let ord_tax_an = analyze_formula(
        &catalog,
        t_ord,
        "row.customer?.eff_tax ?? dec(0)",
        FormulaResultType::Decimal,
        2,
    )?;
    catalog.columns.push(make_col(
        t_ord,
        c_ord_tax,
        "order_tax",
        FieldType::Formula,
        TypeConfig {
            formula: Some(ord_tax_an.config),
            ..TypeConfig::default()
        },
    )?);

    // 10 + 7a: Shadowed callback parameter `rel.orders.map(row => row.order_tax)` succeeds and
    // registers `formulas_referencing_column` on `orders`!
    let shadowed_an = analyze_formula(
        &catalog,
        t_cust,
        "rel.orders.map(row => row._id).length",
        FormulaResultType::Integer,
        0,
    )?;
    catalog.columns.push(make_col(
        t_cust,
        c_cust_total,
        "order_count",
        FieldType::Formula,
        TypeConfig {
            formula: Some(shadowed_an.config),
            ..TypeConfig::default()
        },
    )?);

    // 7b: Transitive volatility propagation (`vol_a` volatile -> `vol_b` volatile).
    let first_vol = analyze_formula(&catalog, t_cat, "today()", FormulaResultType::Date, 0)?;
    assert!(first_vol.config.volatile);
    catalog.columns.push(make_col(
        t_cat,
        c_vol_a,
        "vol_a",
        FieldType::Formula,
        TypeConfig {
            formula: Some(first_vol.config),
            ..TypeConfig::default()
        },
    )?);
    let chained_vol = analyze_formula(
        &catalog,
        t_cat,
        "dateAdd(row.vol_a, 7)",
        FormulaResultType::Date,
        0,
    )?;
    assert!(chained_vol.config.volatile);
    catalog.columns.push(make_col(
        t_cat,
        c_vol_b,
        "vol_b",
        FieldType::Formula,
        TypeConfig {
            formula: Some(chained_vol.config),
            ..TypeConfig::default()
        },
    )?);

    let dag = FormulaDag::from_catalog(&catalog)?;
    assert!(dag.is_volatile(t_cat, c_vol_b));
    assert_eq!(
        dag.volatile_formulas_topo(t_cat, &[c_vol_b]),
        vec![c_vol_a, c_vol_b]
    );

    // 7c: Updating `customers.tax_base` invalidates `orders.order_tax` via `customers.eff_tax`!
    let cross = dag.affected_cross_table_formulas(t_cust, Some(&[c_tax_base]));
    assert!(
        cross
            .iter()
            .any(|t| t.formula_table_id == t_ord && t.formula_columns.contains(&c_ord_tax))
    );

    // 7a: `formulas_referencing_column` catches whole-row `rel.orders` consumers!
    assert!(
        dag.formulas_referencing_column(t_ord, c_ord_tax)
            .contains(&c_cust_total)
    );

    // 9: `.d.ts` disambiguates `a1` vs `a_1`, emits `*Record`/`*Write`, and includes `bigint` + `toJSON`.
    let dts = generate_typescript_defs(&catalog);
    assert!(dts.contains("export interface A1Row"));
    assert!(dts.contains("export interface A1_2Row"));
    assert!(dts.contains("export interface OrdersRecord"));
    assert!(dts.contains("export interface OrdersWrite"));
    assert!(dts.contains("SkraDecimalInput = SkraDecimal | string | number | bigint"));
    assert!(dts.contains("toJSON(): string;"));
    Ok(())
}

#[test]
fn redteam_action_runner_stops_on_fatal_error_and_rejects_disabled_scripts()
-> Result<(), Box<dyn std::error::Error>> {
    struct CountingHost {
        inserts: AtomicUsize,
        fail_first_with_reentrancy: bool,
        rows: HashMap<RecordId, serde_json::Value>,
    }
    impl ScriptDbHost for CountingHost {
        fn get_record(
            &mut self,
            _t: &str,
            id: RecordId,
        ) -> Result<Option<serde_json::Value>, ScriptError> {
            Ok(self.rows.get(&id).cloned())
        }
        fn insert_record(
            &mut self,
            _t: &str,
            values: serde_json::Map<String, serde_json::Value>,
        ) -> Result<RecordId, ScriptError> {
            let n = self.inserts.fetch_add(1, Ordering::SeqCst);
            if self.fail_first_with_reentrancy && n == 0 {
                return Err(ScriptError::TriggerReentrancyExceeded { max_depth: 8 });
            }
            let id = RecordId::new_v7();
            self.rows.insert(id, serde_json::Value::Object(values));
            Ok(id)
        }
        fn update_record(
            &mut self,
            _t: &str,
            _id: RecordId,
            _p: serde_json::Map<String, serde_json::Value>,
        ) -> Result<(), ScriptError> {
            Ok(())
        }
        fn soft_delete_record(&mut self, _t: &str, _id: RecordId) -> Result<(), ScriptError> {
            Ok(())
        }
    }

    let ctx = test_ctx()?;
    let mut host = CountingHost {
        inserts: AtomicUsize::new(0),
        fail_first_with_reentrancy: true,
        rows: HashMap::new(),
    };

    // Disabled script must be rejected even if Trusted!
    let mut script = ScriptDef {
        id: ScriptId::new_v7(),
        table_id: None,
        api_name: ApiName::new("try_catch_abuse")?,
        display_name: DisplayName::new("Try Catch Abuse")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: r#"
            for (let i = 0; i < 10; i++) {
                try { db.insert("items", { i }); } catch (_) {}
            }
            return "escaped";
        "#
        .to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: false,
        created_at: 0,
        updated_at: 0,
        archived_at: None,
    };
    assert!(
        run_action_script(
            &script,
            &serde_json::Value::Null,
            &ctx,
            ScriptLimits::action_default(),
            None,
            &mut host
        )
        .is_err()
    );

    // Enabled: once op #0 returns fatal `TriggerReentrancyExceeded`, host MUST NOT be called again!
    script.enabled = true;
    let res = run_action_script(
        &script,
        &serde_json::Value::Null,
        &ctx,
        ScriptLimits::action_default(),
        None,
        &mut host,
    );
    assert!(matches!(
        res,
        Err(ScriptError::TriggerReentrancyExceeded { max_depth: 8 })
    ));
    assert_eq!(host.inserts.load(Ordering::SeqCst), 1);
    assert!(host.rows.is_empty());
    Ok(())
}
