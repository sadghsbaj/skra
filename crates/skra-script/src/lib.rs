//! Sandboxed QuickJS-ng scripting runtime, exact `Decimal` JS bridge, static formula
//! dependency analyzer, formula DAG, transactional action runner, and `.d.ts` codegen for Skra.

pub mod action;
pub mod analyzer;
mod bridge;
pub mod codegen;
pub mod dag;
pub mod error;
mod lexer;
pub mod sandbox;

pub use action::{
    DEFAULT_MAX_TRIGGERS_PER_TX, ScriptDbHost, ScriptExecutionBudget, run_action_script,
    run_action_script_with_budget,
};
pub use analyzer::{AnalyzedFormula, analyze_formula};
pub use codegen::generate_typescript_defs;
pub use dag::{CrossTableFormulaTarget, FormulaDag};
pub use error::{
    FormulaError, MAX_FORMULA_REL_ROWS, MAX_JS_JSON_BYTES, MAX_SCRIPT_OPS_PER_RUN,
    MAX_SCRIPT_SOURCE_BYTES, MAX_TRIGGER_DEPTH, ScriptCancelToken, ScriptError, ScriptLimits,
};
pub use sandbox::{FormulaField, FormulaRelationInput, FormulaRowInput, QuickJsRuntime};

/// Engine-agnostic contract implemented by embedded JS runtimes.
pub trait ScriptRuntime {
    /// Evaluates a pure expression string under the given [`ScriptLimits`].
    ///
    /// # Errors
    /// Returns a [`ScriptError`] if execution fails or violates sandbox limits.
    fn eval_expression(&self, source: &str, limits: ScriptLimits) -> Result<String, ScriptError>;
}

#[cfg(test)]
mod tests {
    use skra_model::{CellValue, Decimal, FormulaResultType, IsoDate, Locale, QueryContext};

    use super::*;

    fn test_ctx() -> Result<QueryContext, Box<dyn std::error::Error>> {
        Ok(QueryContext::new(
            1_798_502_400_000,
            IsoDate::new(2026, 12, 29)?,
            60,
            Locale::De,
        ))
    }

    #[test]
    fn default_script_limits_are_bounded() {
        let limits = ScriptLimits::default();
        assert!(limits.max_memory_bytes > 0);
        assert!(limits.timeout_ms > 0);
        assert!(limits.max_stack_bytes > 0);
    }

    #[test]
    fn sandbox_blocks_eval_function_oom_infinite_loop_and_prototype_pollution()
    -> Result<(), Box<dyn std::error::Error>> {
        let rt = QuickJsRuntime::new();
        let limits = ScriptLimits::formula_default();
        let ctx = test_ctx()?;

        // 1. Dynamic code eval & Function constructor escapes blocked.
        assert!(rt.eval_expression("eval('1 + 1')", limits).is_err());
        assert!(
            rt.eval_expression("Function('return 1')()", limits)
                .is_err()
        );
        assert!(
            rt.eval_expression("(() => {}).constructor('return 42')()", limits)
                .is_err()
        );
        assert!(
            rt.eval_expression("(async () => {}).constructor('return 42')()", limits)
                .is_err()
        );
        assert!(
            rt.eval_expression("(function*() {}).constructor('return 42')()", limits)
                .is_err()
        );

        // 2. Infinite loop hits Timeout deterministically.
        let timeout_res = rt.eval_expression(
            "(() => { while (true) {} })()",
            ScriptLimits {
                timeout_ms: 25,
                ..limits
            },
        );
        assert!(matches!(timeout_res, Err(ScriptError::Timeout { .. })));

        // 3. Memory exhaustion hits MemoryLimitExceeded deterministically.
        let oom_res = rt.eval_expression("'x'.repeat(32 * 1024 * 1024)", limits);
        assert!(
            matches!(oom_res, Err(ScriptError::MemoryLimitExceeded { .. })),
            "expected MemoryLimitExceeded, got {oom_res:?}"
        );

        // 4. Stack overflow caught without crashing Rust stack.
        let stack_res = rt.eval_expression(
            "(() => { function f() { return f(); } return f(); })()",
            limits,
        );
        assert!(stack_res.is_err());

        // 5. Prototype pollution cannot bleed across batch formula rows.
        let src = "(function(){ try { Object.prototype.polluted = 1; } catch(_) {} return ({}).polluted === undefined ? 'clean' : 'dirty'; })()";
        let batch = rt.eval_formula_batch(
            src,
            &[FormulaRowInput::default(), FormulaRowInput::default()],
            FormulaResultType::Text,
            0,
            &ctx,
            limits,
            None,
        )?;
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0], Ok(CellValue::Text("clean".to_owned())));
        assert_eq!(batch[1], Ok(CellValue::Text("clean".to_owned())));

        // 6. Cooperative cancellation aborts immediately.
        let token = ScriptCancelToken::new();
        token.cancel();
        assert!(matches!(
            rt.eval_expression_with_cancel("1 + 1", limits, Some(&token)),
            Err(ScriptError::Cancelled)
        ));

        Ok(())
    }

    #[test]
    fn exact_decimal_and_date_helpers_have_zero_float_drift()
    -> Result<(), Box<dyn std::error::Error>> {
        let rt = QuickJsRuntime::new();
        let ctx = test_ctx()?;
        let limits = ScriptLimits::formula_default();

        // 0.1 + 0.2 == 0.30 exactly!
        let input = FormulaRowInput {
            fields: vec![
                (
                    "netto".to_owned(),
                    CellValue::Decimal("19.99".parse::<Decimal>()?),
                ),
                ("qty".to_owned(), CellValue::Integer(3)),
                ("due".to_owned(), CellValue::Date("2026-12-29".parse()?)),
            ],
            relations: Vec::new(),
        };
        let gross = rt.eval_formula(
            "dec(row.netto).mul(row.qty).mul('1.19').round(2)",
            &input,
            FormulaResultType::Decimal,
            2,
            &ctx,
            limits,
            None,
        )?;
        // 19.99 * 3 = 59.97; 59.97 * 1.19 = 71.3643 -> rounded to 2 dp = 71.36!
        assert_eq!(gross, CellValue::Decimal("71.36".parse()?));

        let next_week = rt.eval_formula(
            "dateAdd(row.due, 7)",
            &input,
            FormulaResultType::Date,
            0,
            &ctx,
            limits,
            None,
        )?;
        assert_eq!(next_week, CellValue::Date("2027-01-05".parse()?));

        let days_diff = rt.eval_formula(
            "dateDiffDays('2027-01-05', today())",
            &FormulaRowInput::default(),
            FormulaResultType::Integer,
            0,
            &ctx,
            limits,
            None,
        )?;
        assert_eq!(days_diff, CellValue::Integer(7));

        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn analyzer_and_dag_extract_deps_reject_dynamic_access_and_detect_cycles()
    -> Result<(), Box<dyn std::error::Error>> {
        use skra_model::{
            ApiName, CatalogSnapshot, ColumnConstraints, ColumnDef, ColumnId, DisplayName,
            FieldType, FormulaDep, SchemaVersion, TableDef, TableId, TypeConfig,
        };

        let tid = TableId::new_v7();
        let c_netto = ColumnId::new_v7();
        let c_qty = ColumnId::new_v7();
        let c_sub = ColumnId::new_v7();
        let c_gross = ColumnId::new_v7();
        let c_age = ColumnId::new_v7();

        let make_col = |id: ColumnId,
                        api: &str,
                        ft: FieldType,
                        cfg: TypeConfig|
         -> Result<ColumnDef, Box<dyn std::error::Error>> {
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
        };

        let mut catalog = CatalogSnapshot {
            schema_version: SchemaVersion(1),
            tables: vec![TableDef {
                id: tid,
                physical_name: tid.physical_name(),
                api_name: ApiName::new("orders")?,
                display_name: DisplayName::new("Orders")?,
                description: String::new(),
                sort_order: 0,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            }],
            columns: vec![
                make_col(c_netto, "netto", FieldType::Decimal, TypeConfig::default())?,
                make_col(c_qty, "qty", FieldType::Integer, TypeConfig::default())?,
            ],
            relations: vec![],
            scripts: vec![],
            views: vec![],
            dashboards: vec![],
            import_profiles: vec![],
        };

        // 1. Analyzer handles comments, template strings, destructuring, and skips string literals!
        let sub_an = analyze_formula(
            &catalog,
            tid,
            "/* row.fake */ (() => { const { netto } = row; return dec(netto).mul(row[\"qty\"]); })()",
            FormulaResultType::Decimal,
            2,
        )?;
        assert!(!sub_an.config.volatile);
        assert_eq!(
            sub_an.config.dependencies,
            vec![
                FormulaDep::LocalColumn { column_id: c_netto },
                FormulaDep::LocalColumn { column_id: c_qty },
            ]
        );

        // 2. Rejects dynamic `row[k]`, bare `Object.keys(row)`, and rest spread `{ ...rest } = row`!
        assert!(matches!(
            analyze_formula(&catalog, tid, "row[1 + 1]", FormulaResultType::Text, 0),
            Err(FormulaError::DynamicAccessNotAllowed { ident: "row", .. })
        ));
        assert!(matches!(
            analyze_formula(
                &catalog,
                tid,
                "Object.keys(row).length",
                FormulaResultType::Integer,
                0
            ),
            Err(FormulaError::DynamicAccessNotAllowed { ident: "row", .. })
        ));
        assert!(matches!(
            analyze_formula(
                &catalog,
                tid,
                "(() => { const { netto, ...rest } = row; return netto; })()",
                FormulaResultType::Decimal,
                2
            ),
            Err(FormulaError::DynamicAccessNotAllowed { ident: "row", .. })
        ));

        // 3. Detects volatile functions (`today()`, `Math.random()`, `new Date()`).
        let vol = analyze_formula(&catalog, tid, "today()", FormulaResultType::Date, 0)?;
        assert!(vol.config.volatile);

        // Add `c_sub` (depends on netto, qty) and `c_gross` (depends on c_sub) + `c_age` (volatile).
        catalog.columns.push(make_col(
            c_sub,
            "subtotal",
            FieldType::Formula,
            TypeConfig {
                formula: Some(sub_an.config),
                ..TypeConfig::default()
            },
        )?);
        let gross_an = analyze_formula(
            &catalog,
            tid,
            "dec(row.subtotal).mul('1.19').round(2)",
            FormulaResultType::Decimal,
            2,
        )?;
        catalog.columns.push(make_col(
            c_gross,
            "gross",
            FieldType::Formula,
            TypeConfig {
                formula: Some(gross_an.config),
                ..TypeConfig::default()
            },
        )?);
        catalog.columns.push(make_col(
            c_age,
            "today_ref",
            FieldType::Formula,
            TypeConfig {
                formula: Some(vol.config),
                ..TypeConfig::default()
            },
        )?);

        // 4. DAG topological ordering excludes volatile formulas and orders `c_sub` before `c_gross`!
        let dag = FormulaDag::from_catalog(&catalog)?;
        assert_eq!(
            dag.all_materialized_formulas_topo(tid),
            vec![c_sub, c_gross]
        );
        assert_eq!(
            dag.affected_local_formulas_topo(tid, &[c_netto]),
            vec![c_sub, c_gross]
        );
        assert_eq!(
            dag.affected_local_formulas_topo(tid, &[c_sub]),
            vec![c_gross]
        );

        // 5. Attempting to make `c_sub` depend on `c_gross` triggers `CycleDetected`!
        let cyclic = analyze_formula(
            &catalog,
            tid,
            "dec(row.gross).add(1)",
            FormulaResultType::Decimal,
            2,
        )?;
        assert!(matches!(
            FormulaDag::validate_candidate(&catalog, tid, c_sub, &cyclic.config),
            Err(FormulaError::CycleDetected { .. })
        ));

        // 6. Deterministic `.d.ts` codegen emits interfaces, SkraDecimal, and SkraTableMap.
        let dts1 = generate_typescript_defs(&catalog);
        let dts2 = generate_typescript_defs(&catalog);
        assert_eq!(dts1, dts2);
        assert!(dts1.contains("export interface OrdersRow"));
        assert!(dts1.contains("readonly subtotal: SkraDecimal | null;"));
        assert!(dts1.contains("export interface SkraTableMap"));

        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn action_runner_enforces_trust_and_bridges_host_ops() -> Result<(), Box<dyn std::error::Error>>
    {
        use skra_model::{
            ApiName, DisplayName, RecordId, ScriptDef, ScriptId, ScriptKind, ScriptTrust,
        };
        use std::collections::HashMap;

        struct MockHost {
            rows: HashMap<RecordId, serde_json::Value>,
        }
        impl ScriptDbHost for MockHost {
            fn get_record(
                &mut self,
                _table_api: &str,
                record_id: RecordId,
            ) -> Result<Option<serde_json::Value>, ScriptError> {
                Ok(self.rows.get(&record_id).cloned())
            }
            fn insert_record(
                &mut self,
                _table_api: &str,
                values: serde_json::Map<String, serde_json::Value>,
            ) -> Result<RecordId, ScriptError> {
                let id = RecordId::new_v7();
                self.rows.insert(id, serde_json::Value::Object(values));
                Ok(id)
            }
            fn update_record(
                &mut self,
                _table_api: &str,
                record_id: RecordId,
                patch: serde_json::Map<String, serde_json::Value>,
            ) -> Result<(), ScriptError> {
                if let Some(serde_json::Value::Object(map)) = self.rows.get_mut(&record_id) {
                    map.extend(patch);
                }
                Ok(())
            }
            fn soft_delete_record(
                &mut self,
                _table_api: &str,
                record_id: RecordId,
            ) -> Result<(), ScriptError> {
                self.rows.remove(&record_id);
                Ok(())
            }
        }

        let ctx = test_ctx()?;
        let mut host = MockHost {
            rows: HashMap::new(),
        };

        // Untrusted script is blocked immediately!
        let mut script = ScriptDef {
            id: ScriptId::new_v7(),
            table_id: None,
            api_name: ApiName::new("create_invoice")?,
            display_name: DisplayName::new("Create Invoice")?,
            kind: ScriptKind::Action,
            trigger_event: None,
            source: r#"
                const id = db.insert("invoices", { title: input.name, total: dec("10.00").mul(2).toString() });
                db.update("invoices", id, { status: "open" });
                const rec = db.get("invoices", id);
                return { id, total: rec.total, status: rec.status };
            "#
            .to_owned(),
            trust_state: ScriptTrust::Untrusted,
            enabled: true,
            created_at: 0,
            updated_at: 0,
            archived_at: None,
        };
        let blocked = run_action_script(
            &script,
            &serde_json::json!({ "name": "INV-1" }),
            &ctx,
            ScriptLimits::action_default(),
            None,
            &mut host,
        );
        assert!(matches!(blocked, Err(ScriptError::UntrustedScript)));
        assert!(host.rows.is_empty());

        // Trusted script executes cleanly and bridges back return JSON.
        script.trust_state = ScriptTrust::Trusted;
        let out = run_action_script(
            &script,
            &serde_json::json!({ "name": "INV-1" }),
            &ctx,
            ScriptLimits::action_default(),
            None,
            &mut host,
        )?;
        assert_eq!(out["total"], "20.00");
        assert_eq!(out["status"], "open");
        assert_eq!(host.rows.len(), 1);

        // Operation limit enforced (> MAX_SCRIPT_OPS_PER_RUN).
        script.source = format!(
            "for (let i = 0; i < {}; i++) {{ db.insert('invoices', {{ n: i }}); }}",
            MAX_SCRIPT_OPS_PER_RUN + 5
        );
        let lim_err = run_action_script(
            &script,
            &serde_json::Value::Null,
            &ctx,
            ScriptLimits::action_default(),
            None,
            &mut host,
        );
        assert!(matches!(
            lim_err,
            Err(ScriptError::OperationLimitExceeded { .. })
        ));

        Ok(())
    }
}
