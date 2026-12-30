//! Comprehensive Red-Team regression suite for `skra-script` covering sandbox hardening,
//! wrapper-injection defense, deep primordial freezing, analyzer soundness, BigInt/Decimal
//! edge cases, `WeakMap` branding, action runner fatal-error isolation, DAG invariants, and `.d.ts`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use skra_model::{
    ApiName, CatalogSnapshot, CellValue, ColumnConstraints, ColumnDef, ColumnId, Decimal,
    DisplayName, FieldType, FormulaDep, FormulaResultType, IsoDate, Locale, OnDeletePolicy,
    QueryContext, RecordId, RelationDef, RelationId, RelationKind, SchemaVersion, ScriptDef,
    ScriptId, ScriptKind, ScriptTrust, TableDef, TableId, TypeConfig,
};
use skra_script::{
    FormulaDag, FormulaError, FormulaRowInput, QuickJsRuntime, ScriptCancelToken, ScriptDbHost,
    ScriptError, ScriptExecutionBudget, ScriptLimits, ScriptRuntime, analyze_formula,
    generate_typescript_defs, run_action_script, run_action_script_with_budget,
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
        views: vec![],
        dashboards: vec![],
        import_profiles: vec![],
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
        views: vec![],
        dashboards: vec![],
        import_profiles: vec![],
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
        views: vec![],
        dashboards: vec![],
        import_profiles: vec![],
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

#[test]
fn redteam_blocks_regex_desync_breakout_and_default_param_bypasses()
-> Result<(), Box<dyn std::error::Error>> {
    let rt = QuickJsRuntime::new();
    let ctx = test_ctx()?;
    let tid = TableId::new_v7();
    let catalog = CatalogSnapshot {
        schema_version: SchemaVersion(1),
        tables: vec![make_table(tid, "orders")?],
        columns: vec![make_col(
            tid,
            ColumnId::new_v7(),
            "netto",
            FieldType::Decimal,
            TypeConfig::default(),
        )?],
        relations: vec![],
        scripts: vec![],
        views: vec![],
        dashboards: vec![],
        import_profiles: vec![],
    };

    // F-011: `if (1) /"/` parses as regex without quote desync; breakouts fail with zero exec!
    assert_eq!(
        rt.eval_formula(
            "(() => { if (1) /\"/; return 1; })()",
            &FormulaRowInput::default(),
            FormulaResultType::Integer,
            0,
            &ctx,
            ScriptLimits::formula_default(),
            None,
        )?,
        CellValue::Integer(1)
    );
    for payload in [
        "(() => { if (1) /\"/; return 1; })()); while(true){} (\"",
        "(() => { if (1) /\"/; })()); let leak = 0; return () => ++leak; (\"",
        "(() => { if (0) 1; else /\"/; })()); while(true){} (\"",
        "(() => { do /\"/; while (0); })()); while(true){} (\"",
        "(() => { if (1) {} /\"/; })()); while(true){} (\"",
    ] {
        assert!(rt.validate_formula_syntax(payload).is_err(), "{payload}");
        assert!(
            analyze_formula(&catalog, tid, payload, FormulaResultType::Text, 0).is_err(),
            "{payload}"
        );
    }
    for div_bypass in [
        "(() => { let r; ({ a: 1 } / (r = Object.keys(row).length, 1) / 1); return r; })()",
        "(() => { let r; const f = function() {} / (r = Object.keys(row).length, 1) / 1; return r; })()",
    ] {
        assert!(matches!(
            analyze_formula(&catalog, tid, div_bypass, FormulaResultType::Integer, 0),
            Err(FormulaError::DynamicAccessNotAllowed { .. })
        ));
    }

    // F-012: Default parameter & destructuring initializers must be scanned soundly!
    for vol_expr in [
        "((x = today()) => x)()",
        "(function(x = Math.random()) { return x; })()",
        "(() => { const { netto = today() } = row; return netto; })()",
        "(() => { const { netto = Math.random() } = row; return netto; })()",
    ] {
        let an = analyze_formula(&catalog, tid, vol_expr, FormulaResultType::Text, 0)?;
        assert!(an.config.volatile, "expected volatile for `{vol_expr}`");
    }
    for dyn_expr in [
        "((x = row[k]) => x)()",
        "(function(x = row[k]) { return x; })()",
        "(() => { const { netto = row[k] } = row; return netto; })()",
    ] {
        assert!(matches!(
            analyze_formula(&catalog, tid, dyn_expr, FormulaResultType::Text, 0),
            Err(FormulaError::DynamicAccessNotAllowed { .. })
        ));
    }
    Ok(())
}

#[test]
fn redteam_round2_asi_regex_class_lookback_and_numeric_destructuring()
-> Result<(), Box<dyn std::error::Error>> {
    let tid = TableId::new_v7();
    let catalog = CatalogSnapshot {
        schema_version: SchemaVersion(1),
        tables: vec![make_table(tid, "orders")?],
        columns: vec![make_col(
            tid,
            ColumnId::new_v7(),
            "netto",
            FieldType::Decimal,
            TypeConfig::default(),
        )?],
        relations: vec![],
        scripts: vec![],
        views: vec![],
        dashboards: vec![],
        import_profiles: vec![],
    };

    // F-011: ASI keywords (`debugger`, `break`, `continue`) and newline-separated function
    // declarations prevent `/regex/` desync; `class` declarations/expressions are rejected!
    for desync_vol in [
        "(() => { debugger\n/\"/; const v = today(); //\"\nreturn v; })()",
        "(() => { while (0) { break\n/\"/; const v = today(); //\"\nreturn v; } })()",
        "(() => { while (0) { continue\n/\"/; const v = today(); //\"\nreturn v; } })()",
        "(() => { let x = 1\nfunction f() {} /\"/; const v = today(); //\"\nreturn v; })()",
    ] {
        let an = analyze_formula(&catalog, tid, desync_vol, FormulaResultType::Text, 0)?;
        assert!(an.config.volatile, "expected volatile for `{desync_vol}`");
    }
    for desync_dyn in [
        "(() => { debugger\n/\"/; const v = Object.keys(row).length; //\"\nreturn v; })()",
        "(() => { let x = 1\nfunction f() {} /\"/; const v = Object.keys(row).length; //\"\nreturn v; })()",
    ] {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, desync_dyn, FormulaResultType::Integer, 0),
                Err(FormulaError::DynamicAccessNotAllowed { .. })
            ),
            "expected DynamicAccessNotAllowed for `{desync_dyn}`"
        );
    }
    for class_rejected in [
        "(() => { let x = 1\nclass A {} /\"/; const v = today(); //\"\nreturn v; })()",
        "(() => { class A extends (0 ? Object : Object ? Object : Object) {} /\"/; const v = today(); //\"\nreturn v; })()",
        "(() => { let r; const C = class A extends (0 ? Object : Object ? Object : Object) {} / (r = Object.keys(row).length, 1) / 1; return r; })()",
    ] {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, class_rejected, FormulaResultType::Text, 0),
                Err(FormulaError::SyntaxError(_))
            ),
            "expected SyntaxError rejecting class in `{class_rejected}`"
        );
    }

    // F-012: Numeric property keys in `const { 0: x = ... } = row` are never dropped!
    for dyn_expr in [
        "(() => { const { 0: x = Object.keys(row).join(\",\") } = row; return x; })()",
        "(() => { const { 0: x = arguments.length } = row; return x; })()",
    ] {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, dyn_expr, FormulaResultType::Text, 0),
                Err(FormulaError::DynamicAccessNotAllowed { .. })
            ),
            "expected DynamicAccessNotAllowed for `{dyn_expr}`"
        );
    }
    for numeric_key_vol in [
        "(() => { const { 0: x = today() } = row; return x; })()",
        "(() => { const { 0: x = Math.random() } = row; return x; })()",
    ] {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, numeric_key_vol, FormulaResultType::Text, 0),
                Err(FormulaError::UnknownReference { .. })
            ),
            "expected UnknownReference for `{numeric_key_vol}`"
        );
    }
    let nested_num = analyze_formula(
        &catalog,
        tid,
        "(() => { const { netto: { 0: x = today() } = {} } = row; return x; })()",
        FormulaResultType::Text,
        0,
    )?;
    assert!(nested_num.config.volatile);
    Ok(())
}

#[test]
fn redteam_freezes_iterator_protos_and_caps_batch_deadline()
-> Result<(), Box<dyn std::error::Error>> {
    let rt = QuickJsRuntime::new();
    let ctx = test_ctx()?;
    let limits = ScriptLimits::formula_default();

    // F-031a: Hidden iterator & generator prototypes cannot leak state across batch rows.
    let iter_src = r#"(() => {
        const protos = [];
        try { protos.push(Object.getPrototypeOf("".matchAll(/a/g))); } catch (_) {}
        try { protos.push(Object.getPrototypeOf([].values().map(x => x))); } catch (_) {}
        try { protos.push(Object.getPrototypeOf(Iterator.from({ next() { return { done: true }; } }))); } catch (_) {}
        try { protos.push(Object.getPrototypeOf((function*(){}).prototype)); } catch (_) {}
        for (const p of protos) { try { p.leaked = row.s; } catch (_) {} }
        return protos.length > 0 && protos.every(p => p.leaked === undefined) ? "clean" : "leaked";
    })()"#;
    let rows = [
        FormulaRowInput {
            fields: vec![("s".to_owned(), CellValue::Text("r0".to_owned()))],
            relations: vec![],
        },
        FormulaRowInput {
            fields: vec![("s".to_owned(), CellValue::Text("r1".to_owned()))],
            relations: vec![],
        },
    ];
    let iter_out = rt.eval_formula_batch(
        iter_src,
        &rows,
        FormulaResultType::Text,
        0,
        &ctx,
        limits,
        None,
    )?;
    assert_eq!(iter_out[0], Ok(CellValue::Text("clean".to_owned())));
    assert_eq!(iter_out[1], Ok(CellValue::Text("clean".to_owned())));
    // Synchronous formulas also reject `async function*` up front before QuickJS execution.
    assert!(
        rt.eval_formula_batch(
            "(async function*(){})()",
            &rows,
            FormulaResultType::Text,
            0,
            &ctx,
            limits,
            None,
        )
        .is_err()
    );

    // F-031b: `eval_formula_batch_with_deadline` enforces cumulative batch deadline.
    let spin_rows = vec![FormulaRowInput::default(); 6];
    let dl_out = rt.eval_formula_batch_with_deadline(
        "(() => { let s = 0; for (let i = 0; i < 2000000; i++) s += i; return s; })()",
        &spin_rows,
        FormulaResultType::Integer,
        0,
        &ctx,
        ScriptLimits {
            timeout_ms: 500,
            ..limits
        },
        None,
        Some(Instant::now() + Duration::from_millis(30)),
    )?;
    assert_eq!(dl_out.len(), spin_rows.len());
    assert!(
        dl_out
            .iter()
            .any(|r| matches!(r, Err(ScriptError::Timeout { .. })))
    );
    let expired = rt.eval_formula_batch_with_deadline(
        "1 + 1",
        &spin_rows[..2],
        FormulaResultType::Integer,
        0,
        &ctx,
        limits,
        None,
        Instant::now().checked_sub(Duration::from_millis(1)),
    )?;
    assert!(
        expired
            .iter()
            .all(|r| matches!(r, Err(ScriptError::Timeout { .. })))
    );
    Ok(())
}

#[test]
fn redteam_self_ref_table_multiple_rel_formulas_no_false_cycle()
-> Result<(), Box<dyn std::error::Error>> {
    // F-027: Self-referencing table with 2 `rel.children` formulas must NOT report CycleDetected!
    let (t_node, c_parent, rel_tree) =
        (TableId::new_v7(), ColumnId::new_v7(), RelationId::new_v7());
    let mut catalog = CatalogSnapshot {
        schema_version: SchemaVersion(1),
        tables: vec![make_table(t_node, "nodes")?],
        columns: vec![make_col(
            t_node,
            c_parent,
            "parent",
            FieldType::Relation1ToN,
            TypeConfig {
                target_table_id: Some(t_node),
                relation_id: Some(rel_tree),
                ..TypeConfig::default()
            },
        )?],
        relations: vec![RelationDef {
            id: rel_tree,
            source_table_id: t_node,
            source_column_id: c_parent,
            target_table_id: t_node,
            kind: RelationKind::Reference1ToN,
            join_table_name: None,
            on_delete: OnDeletePolicy::SetNull,
            reverse_api_name: Some(ApiName::new("children")?),
            reverse_display_name: Some(DisplayName::new("Children")?),
            created_at: 0,
            archived_at: None,
        }],
        scripts: vec![],
        views: vec![],
        dashboards: vec![],
        import_profiles: vec![],
    };
    let f1 = analyze_formula(
        &catalog,
        t_node,
        "rel.children.length",
        FormulaResultType::Integer,
        0,
    )?;
    let f2 = analyze_formula(
        &catalog,
        t_node,
        "rel.children.length > 0",
        FormulaResultType::Boolean,
        0,
    )?;
    catalog.columns.push(make_col(
        t_node,
        ColumnId::new_v7(),
        "c1",
        FieldType::Formula,
        TypeConfig {
            formula: Some(f1.config),
            ..TypeConfig::default()
        },
    )?);
    catalog.columns.push(make_col(
        t_node,
        ColumnId::new_v7(),
        "c2",
        FieldType::Formula,
        TypeConfig {
            formula: Some(f2.config),
            ..TypeConfig::default()
        },
    )?);
    assert_eq!(
        FormulaDag::from_catalog(&catalog)?
            .all_materialized_formulas_topo(t_node)
            .len(),
        2
    );
    Ok(())
}

struct LeafHost;
impl ScriptDbHost for LeafHost {
    fn get_record(
        &mut self,
        _t: &str,
        _id: RecordId,
    ) -> Result<Option<serde_json::Value>, ScriptError> {
        Ok(None)
    }
    fn insert_record(
        &mut self,
        _t: &str,
        _v: serde_json::Map<String, serde_json::Value>,
    ) -> Result<RecordId, ScriptError> {
        Ok(RecordId::new_v7())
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

struct NestedHost {
    budget: ScriptExecutionBudget,
    child: ScriptDef,
    qctx: QueryContext,
}
impl ScriptDbHost for NestedHost {
    fn get_record(
        &mut self,
        _t: &str,
        _id: RecordId,
    ) -> Result<Option<serde_json::Value>, ScriptError> {
        Ok(None)
    }
    fn insert_record(
        &mut self,
        _t: &str,
        _v: serde_json::Map<String, serde_json::Value>,
    ) -> Result<RecordId, ScriptError> {
        self.budget.try_enter_trigger()?;
        let _ = run_action_script_with_budget(
            &self.child,
            &serde_json::Value::Null,
            &self.qctx,
            ScriptLimits::action_default(),
            &self.budget,
            &mut LeafHost,
        )?;
        Ok(RecordId::new_v7())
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

#[test]
fn redteam_execution_budget_caps_cumulative_ops_triggers_and_cancel()
-> Result<(), Box<dyn std::error::Error>> {
    let ctx = test_ctx()?;
    let make_script = |name: &str, src: &str| -> Result<ScriptDef, Box<dyn std::error::Error>> {
        Ok(ScriptDef {
            id: ScriptId::new_v7(),
            table_id: None,
            api_name: ApiName::new(name)?,
            display_name: DisplayName::new(name)?,
            kind: ScriptKind::Action,
            trigger_event: None,
            source: src.to_owned(),
            trust_state: ScriptTrust::Trusted,
            enabled: true,
            created_at: 0,
            updated_at: 0,
            archived_at: None,
        })
    };
    let parent = make_script(
        "parent_act",
        "for (let i = 0; i < 4; i++) db.insert('items', { i });",
    )?;
    let child = make_script(
        "child_trig",
        "db.insert('audit', { ok: 1 }); db.insert('audit', { ok: 2 });",
    )?;
    let act_lim = ScriptLimits::action_default();

    let op_budget = ScriptExecutionBudget::new(act_lim, 5, 10, None);
    let mut op_host = NestedHost {
        budget: op_budget.clone(),
        child: child.clone(),
        qctx: ctx,
    };
    assert!(matches!(
        run_action_script_with_budget(
            &parent,
            &serde_json::Value::Null,
            &ctx,
            act_lim,
            &op_budget,
            &mut op_host
        ),
        Err(ScriptError::OperationLimitExceeded { max_ops: 5 })
    ));

    let trig_budget = ScriptExecutionBudget::new(act_lim, 50, 2, None);
    let mut trig_host = NestedHost {
        budget: trig_budget.clone(),
        child,
        qctx: ctx,
    };
    assert!(matches!(
        run_action_script_with_budget(
            &parent,
            &serde_json::Value::Null,
            &ctx,
            act_lim,
            &trig_budget,
            &mut trig_host
        ),
        Err(ScriptError::TriggerReentrancyExceeded { max_depth: 2 })
    ));

    let token = ScriptCancelToken::new();
    token.cancel();
    let cancel_budget = ScriptExecutionBudget::new(act_lim, 50, 10, Some(token));
    assert!(matches!(
        run_action_script_with_budget(
            &parent,
            &serde_json::Value::Null,
            &ctx,
            act_lim,
            &cancel_budget,
            &mut LeafHost
        ),
        Err(ScriptError::Cancelled)
    ));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn redteam_round3_f011_labeled_break_ternary_colon_and_nested_extends_heritage()
-> Result<(), Box<dyn std::error::Error>> {
    let tid = TableId::new_v7();
    let catalog = CatalogSnapshot {
        schema_version: SchemaVersion(1),
        tables: vec![make_table(tid, "orders")?],
        columns: vec![make_col(
            tid,
            ColumnId::new_v7(),
            "netto",
            FieldType::Decimal,
            TypeConfig::default(),
        )?],
        relations: vec![],
        scripts: vec![],
        views: vec![],
        dashboards: vec![],
        import_profiles: vec![],
    };

    // 1. Labeled `break lbl\n/"/` & `continue lbl\n/"/`
    for labeled_vol in [
        "(() => { lbl: { break lbl\n/\"/; const v = today(); //\"\nreturn v; } return 0; })()",
        "(() => { lbl: while (0) { continue lbl\n/\"/; const v = today(); //\"\nreturn v; } return 0; })()",
    ] {
        let an = analyze_formula(&catalog, tid, labeled_vol, FormulaResultType::Text, 0)?;
        assert!(an.config.volatile, "expected volatile for `{labeled_vol}`");
    }

    // 2. Dynamic access hiding behind labeled break/continue or ternary `:`
    for dyn_payload in [
        "(() => { lbl: { break lbl\n/\"/; const v = Object.keys(row).length; //\"\nreturn v; } return 0; })()",
        "(() => { let r; 0 ? 0 : function() {} / (r = Object.keys(row).length, 1) / 1; return r; })()",
        "(() => { let r; 0 ? 1 ? 2 : 3 : function() {} / (r = Object.keys(row).length, 1) / 1; return r; })()",
    ] {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, dyn_payload, FormulaResultType::Integer, 0),
                Err(FormulaError::DynamicAccessNotAllowed { .. })
            ),
            "expected DynamicAccessNotAllowed for `{dyn_payload}`"
        );
    }

    // 3. Switch `case` / `default:` and labels still recognize statement blocks properly.
    let switch_vol = "(() => { switch (0) { case 0 ? 1 : 0: function f() {} /\"/; const v = today(); //\"\nreturn v; } return 0; })()";
    assert!(
        analyze_formula(&catalog, tid, switch_vol, FormulaResultType::Text, 0)?
            .config
            .volatile
    );

    // 4. Contextual `of` & `await` outside `for (...)` / `async` and valid `for..of` loops!
    let valid_of = analyze_formula(
        &catalog,
        tid,
        "(() => { const of = 10; return of / 2; })()",
        FormulaResultType::Integer,
        0,
    )?;
    assert!(!valid_of.config.volatile);
    let valid_await = analyze_formula(
        &catalog,
        tid,
        "(() => { const await = 10; return await / 2; })()",
        FormulaResultType::Integer,
        0,
    )?;
    assert!(!valid_await.config.volatile);

    for loop4_vol in [
        "(() => { const of = 1; let t; of / (t = today(), 1) / 1; return t; })()",
        "(() => { const await = 1; let t; await / (t = today(), 1) / 1; return t; })()",
        "(() => { const of = 1; of\nfunction f() {} /\"/; const v = today(); //\"\nreturn v; })()",
        "(() => { const await = 1; await\nfunction f() {} /\"/; const v = today(); //\"\nreturn v; })()",
        "(() => { for (const x of /\"/) { const v = today(); //\"\nreturn v; } return 0; })()",
        "(() => { for (let of of /\"/) { const v = today(); //\"\nreturn v; } return 0; })()",
        "(() => { for (const [a = 1] of /\"/) { const v = today(); //\"\nreturn v; } return 0; })()",
        "(() => { for (const await of /\"/) { const v = today(); //\"\nreturn v; } return 0; })()",
        "(() => { for (const async of /\"/) { const v = today(); //\"\nreturn v; } return 0; })()",
    ] {
        let an = analyze_formula(&catalog, tid, loop4_vol, FormulaResultType::Text, 0)?;
        assert!(an.config.volatile, "expected volatile for `{loop4_vol}`");
    }

    for loop4_dyn in [
        "(() => { const of = 1; let r; of / (r = Object.keys(row).length, 1) / 1; return r; })()",
        "(() => { const await = 1; let r; await / (r = Object.keys(row).length, 1) / 1; return r; })()",
        "(() => { const of = 1; let r; for (; of / (r = Object.keys(row).length, 1) / 1; ) break; return r; })()",
        "(() => { let await; if (0) for (await of /\"/) {} return Object.keys(row).length; //\")\n})()",
        "(() => { if (0) for (const await of /\"/) {} return Object.keys(row).length; //\")\n})()",
        "(() => { if (0) for (const async of /\"/) {} return Object.keys(row).length; //\")\n})()",
    ] {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, loop4_dyn, FormulaResultType::Integer, 0),
                Err(FormulaError::DynamicAccessNotAllowed { .. })
            ),
            "expected DynamicAccessNotAllowed for `{loop4_dyn}`"
        );
    }

    // 5. Valid C-style `for` with `of`, `{ class: 1 }.class`, and `async` variable expressions succeed!
    for valid_sync in [
        "(() => { const of = 10; let s = 0; for (let i = 0; i < of / 2; i++) s += i; return s; })()",
        "(() => { const async = 10; return async / 2; })()",
        "(() => { const async = 2; const m = () => 3; return { a: async * m() }.a; })()",
        "(() => { const async = [() => 42]; return { a: async[0]() }.a; })()",
        "(() => { const async = [() => 42]; return { f: () => async[0]() }.f(); })()",
        "(() => { const async = [() => \"k\"]; return { [async[0]()]: 1 }.k; })()",
        "({ class: 42 }).class",
        "({ get class() { return 42; } }).class",
        "({ *class() { yield 42; } }).class().next().value",
    ] {
        let an = analyze_formula(&catalog, tid, valid_sync, FormulaResultType::Integer, 0)?;
        assert!(
            !an.config.volatile,
            "unexpected volatile for `{valid_sync}`"
        );
    }

    // 6. All `async` functions/arrows/methods AND all `class` declarations/expressions are rejected!
    for rejected in [
        "(async () => { await /\"/; const v = today(); //\"\nreturn v; })",
        "(async () => `${1}${await /\"/}${Object.keys(row).length}\"}`)",
        "(async x => await /\"/)",
        "(async function f() { await /\"/; })",
        "(() => { const o = { async m() { await /\"/; } }; return 0; })()",
        "(() => { const o = { async \"m\"() { await /\"/; } }; return 0; })()",
        "(() => { const o = { async .5() { await /\"/; } }; return 0; })()",
        "(() => { const o = { async 1e+5() { await /\"/; } }; return 0; })()",
        "(() => { const o = { async 1e-5() { await /\"/; } }; return 0; })()",
        "(() => { for await (const x of []) {} })()",
        "(() => { class A {} return 0; })()",
        "(() => { const C = class {}; return 0; })()",
        "(() => { class A { static { if (1) /\"/; } } return 0; })()",
        "(() => { class A { class\nextends() { if (1) /\"/; return Object.keys(row).length; //\"\n} } return new A().extends(); })()",
        "(() => { class A { x = {}\nnew\nasync m() { await /\"/; const v = Object.keys(row).length; //\"\nreturn v; } } return 1; })()",
        "(() => { for (class of { static async m() { await /\"/; } }; false; ) {} return 0; })()",
        "(() => { let r; for (; class {} / (r = Object.keys(row).length, 1) / 1; ) break; return r; })()",
        "({ a: 1 * class { static async m() { await /\"/; const v = Object.keys(row).length; //\"\n} } })",
        "(() => { let r; ({ a: 1 * class { static { if (1) /\"/; r = Object.keys(row).length; //\"\n} } }); return r; })()",
        "({ a: 2 ** class {} })",
        "hoisted(({ a: 1 * class { static async m() { await /\"/; } } }))); function hoisted() { return Object.keys(row).length; } (0 // \"} } }))",
    ] {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, rejected, FormulaResultType::Text, 0),
                Err(FormulaError::SyntaxError(_))
            ),
            "expected SyntaxError rejecting `{rejected}`"
        );
    }

    // 7. Annex B HTML comments (`<!--`, line-start `-->`), `for (; expr; )` division,
    //    parenthesized `for ((x) of /"/)`, and object method named `class`!
    for loop5_dyn in [
        "1 <!-- \"\n+ Object.keys(row).length //\"",
        "1\n--> \"\n+ Object.keys(row).length //\"",
        "(() => { let r; for (; function() {} / (r = Object.keys(row).length, 1) / 1; ) break; return r; })()",
        "(() => { let r; for (; { a: 1 } / (r = Object.keys(row).length, 1) / 1; ) break; return r; })()",
        "(() => { let x; if (0) for ((x) of /\"/) {} return Object.keys(row).length; //\")\n})()",
        "({ class() { if (1) /\"/; return Object.keys(row).length; //\"\n} }).class()",
    ] {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, loop5_dyn, FormulaResultType::Integer, 0),
                Err(FormulaError::DynamicAccessNotAllowed { .. })
            ),
            "expected DynamicAccessNotAllowed for `{loop5_dyn}`"
        );
    }
    assert!(
        analyze_formula(
            &catalog,
            tid,
            "({ class() { if (1) /\"/; return today(); //\"\n} }).class()",
            FormulaResultType::Text,
            0
        )?
        .config
        .volatile
    );

    // 8. Round-6..9: U+FEFF BOM whitespace, U+200C ZWNJ identifiers, BigInt `0n.e+...`, wrapper breakouts!
    for loop6_dyn in [
        "1\n\u{FEFF}--> \"\n+ Object.keys(row).length //\"",
        "(() => { const a\u{200C} = 1; let r; a\u{200C} / (r = Object.keys(row).length, 1) / 1; return r; })()",
        "(() => { const k = \"netto\"; return (0n.e+row[k]).slice(9); })()",
        "0n.e+arguments[0].netto",
    ] {
        assert!(
            matches!(
                analyze_formula(&catalog, tid, loop6_dyn, FormulaResultType::Text, 0),
                Err(FormulaError::DynamicAccessNotAllowed { .. })
            ),
            "expected DynamicAccessNotAllowed for `{loop6_dyn}`"
        );
    }
    assert!(
        analyze_formula(&catalog, tid, "0n.e+today()", FormulaResultType::Text, 0)?
            .config
            .volatile
    );
    for breakout_err in [
        "hoisted() <!-- \"\n); function hoisted() { return Object.keys(row).length; } ({ a: \"//\" }",
        "1\u{FEFF} / 1); while(true){} (1 / 1",
        "(0n.e+async function(){ await /\"/; })); while(true){} (0 //\"})",
        "hoisted() + ({ class() { if (1) /\"/; } })); function hoisted() { return Object.keys(row).length; } (\"} })\" // \"",
        "hoisted() || (() => { if (0) for (const async of /\"/) {} })()); function hoisted() { return Object.keys(row).length; } (\") })()\" // \"",
    ] {
        assert!(
            analyze_formula(&catalog, tid, breakout_err, FormulaResultType::Text, 0).is_err(),
            "expected Err rejecting `{breakout_err}`"
        );
    }
    Ok(())
}
