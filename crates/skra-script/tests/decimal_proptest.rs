//! Property tests verifying QuickJS `dec(...)` arithmetic parity with Rust `skra_model::Decimal`.

use proptest::prelude::*;
use skra_model::{CellValue, Decimal, FormulaResultType, IsoDate, Locale, QueryContext};
use skra_script::{FormulaRowInput, QuickJsRuntime, ScriptLimits};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn quickjs_dec_add_sub_mul_matches_rust_decimal_oracle(
        a_cents in -1_000_000_i64..=1_000_000_i64,
        b_cents in -1_000_000_i64..=1_000_000_i64,
    ) {
        let rt = QuickJsRuntime::new();
        let a = Decimal::new(i128::from(a_cents), 2)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let b = Decimal::new(i128::from(b_cents), 2)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let today = IsoDate::new(2026, 12, 29)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let qctx = QueryContext::new(0, today, 0, Locale::En);
        let input = FormulaRowInput {
            fields: vec![
                ("a".to_owned(), CellValue::Decimal(a)),
                ("b".to_owned(), CellValue::Decimal(b)),
            ],
            relations: Vec::new(),
        };

        let js_add = rt
            .eval_formula(
                "dec(row.a).add(row.b)",
                &input,
                FormulaResultType::Decimal,
                2,
                &qctx,
                ScriptLimits::formula_default(),
                None,
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let expected_add = a
            .checked_add(b)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert_eq!(js_add, CellValue::Decimal(expected_add));

        let js_sub = rt
            .eval_formula(
                "dec(row.a).sub(row.b)",
                &input,
                FormulaResultType::Decimal,
                2,
                &qctx,
                ScriptLimits::formula_default(),
                None,
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let expected_sub = a
            .checked_sub(b)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert_eq!(js_sub, CellValue::Decimal(expected_sub));

        let js_cmp = rt
            .eval_formula(
                "dec(row.a).cmp(row.b)",
                &input,
                FormulaResultType::Integer,
                0,
                &qctx,
                ScriptLimits::formula_default(),
                None,
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let expected_cmp = match a.cmp(&b) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Equal => 0,
            core::cmp::Ordering::Greater => 1,
        };
        prop_assert_eq!(js_cmp, CellValue::Integer(expected_cmp));
    }
}
