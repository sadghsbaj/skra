//! Property tests verifying QuickJS `dec(...)` arithmetic parity with Rust `skra_model::Decimal`
//! across mixed scales `0..=6` for `.add()`, `.sub()`, `.mul()`, `.div()`, `.round()`, `.neg()`,
//! `.abs()`, and `.cmp()`.

use proptest::prelude::*;
use skra_model::{
    CellValue, Decimal, FormulaResultType, IsoDate, Locale, MAX_DECIMAL_SCALE, QueryContext,
};
use skra_script::{FormulaRowInput, QuickJsRuntime, ScriptLimits};

fn div_i128_half_to_even(num: i128, den: i128) -> i128 {
    let q = num / den;
    let r = num % den;
    if r == 0 {
        return q;
    }
    let doubled = r.unsigned_abs().saturating_mul(2);
    let step: i128 = if num >= 0 { 1 } else { -1 };
    match doubled.cmp(&den.unsigned_abs()) {
        core::cmp::Ordering::Greater => q + step,
        core::cmp::Ordering::Less => q,
        core::cmp::Ordering::Equal => {
            if q % 2 != 0 {
                q + step
            } else {
                q
            }
        }
    }
}

fn oracle_round(val: Decimal, target_scale: u8) -> Result<Decimal, TestCaseError> {
    if val.scale() <= target_scale {
        let factor = 10_i128.pow(u32::from(target_scale - val.scale()));
        Decimal::new(val.mantissa() * factor, target_scale)
            .map_err(|e| TestCaseError::fail(e.to_string()))
    } else {
        let divisor = 10_i128.pow(u32::from(val.scale() - target_scale));
        Decimal::new(div_i128_half_to_even(val.mantissa(), divisor), target_scale)
            .map_err(|e| TestCaseError::fail(e.to_string()))
    }
}

fn oracle_mul(a: Decimal, b: Decimal) -> Result<Decimal, TestCaseError> {
    let raw_scale = a.scale() + b.scale();
    let prod = a.mantissa() * b.mantissa();
    if raw_scale <= MAX_DECIMAL_SCALE {
        Decimal::new(prod, raw_scale).map_err(|e| TestCaseError::fail(e.to_string()))
    } else {
        let divisor = 10_i128.pow(u32::from(raw_scale - MAX_DECIMAL_SCALE));
        Decimal::new(div_i128_half_to_even(prod, divisor), MAX_DECIMAL_SCALE)
            .map_err(|e| TestCaseError::fail(e.to_string()))
    }
}

fn oracle_div(a: Decimal, b: Decimal, target_scale: u8) -> Result<Decimal, TestCaseError> {
    let shift = i32::from(b.scale()) + i32::from(target_scale) - i32::from(a.scale());
    let (num, den) = if shift >= 0 {
        let factor = 10_i128.pow(u32::try_from(shift).unwrap_or(0));
        (a.mantissa() * factor, b.mantissa())
    } else {
        let factor = 10_i128.pow(u32::try_from(-shift).unwrap_or(0));
        (a.mantissa(), b.mantissa() * factor)
    };
    let (norm_num, norm_den) = if den < 0 { (-num, -den) } else { (num, den) };
    Decimal::new(div_i128_half_to_even(norm_num, norm_den), target_scale)
        .map_err(|e| TestCaseError::fail(e.to_string()))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn quickjs_dec_all_ops_mixed_scales_match_rust_oracle(
        a_mantissa in -500_000_i64..=500_000_i64,
        a_scale in 0_u8..=MAX_DECIMAL_SCALE,
        b_mantissa in -500_000_i64..=500_000_i64,
        b_scale in 0_u8..=MAX_DECIMAL_SCALE,
        div_scale in 0_u8..=MAX_DECIMAL_SCALE,
        round_scale in 0_u8..=MAX_DECIMAL_SCALE,
    ) {
        let rt = QuickJsRuntime::new();
        let a = Decimal::new(i128::from(a_mantissa), a_scale)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let b = Decimal::new(i128::from(b_mantissa), b_scale)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let today = IsoDate::new(2026, 12, 29)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let qctx = QueryContext::new(0, today, 0, Locale::En);
        let b_nonzero = b.mantissa() != 0;

        let input = FormulaRowInput {
            fields: vec![
                ("a".to_owned(), CellValue::Decimal(a)),
                ("b".to_owned(), CellValue::Decimal(b)),
                ("div_scale".to_owned(), CellValue::Integer(i64::from(div_scale))),
                ("round_scale".to_owned(), CellValue::Integer(i64::from(round_scale))),
                ("b_nonzero".to_owned(), CellValue::Boolean(b_nonzero)),
            ],
            relations: Vec::new(),
        };

        let expr = r"({
            add: dec(row.a).add(row.b).toString(),
            sub: dec(row.a).sub(row.b).toString(),
            mul: dec(row.a).mul(row.b).toString(),
            div: row.b_nonzero ? dec(row.a).div(row.b, row.div_scale).toString() : null,
            round: dec(row.a).round(row.round_scale).toString(),
            neg: dec(row.a).neg().toString(),
            abs: dec(row.a).abs().toString(),
            cmp: dec(row.a).cmp(row.b),
        })";

        let js_out = rt
            .eval_formula(
                expr,
                &input,
                FormulaResultType::Json,
                0,
                &qctx,
                ScriptLimits::formula_default(),
                None,
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        let CellValue::Json(obj) = js_out else {
            return Err(TestCaseError::fail("expected JSON object from decimal suite"));
        };

        let expected_add = a
            .checked_add(b)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let expected_sub = a
            .checked_sub(b)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let expected_mul = oracle_mul(a, b)?;
        let expected_round = oracle_round(a, round_scale)?;
        let expected_neg = Decimal::new(-a.mantissa(), a.scale())
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let expected_abs = Decimal::new(a.mantissa().abs(), a.scale())
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let expected_cmp: i64 = match a.cmp(&b) {
            core::cmp::Ordering::Less => -1,
            core::cmp::Ordering::Equal => 0,
            core::cmp::Ordering::Greater => 1,
        };

        prop_assert_eq!(obj["add"].as_str().map(str::to_owned), Some(expected_add.to_string()));
        prop_assert_eq!(obj["sub"].as_str().map(str::to_owned), Some(expected_sub.to_string()));
        prop_assert_eq!(obj["mul"].as_str().map(str::to_owned), Some(expected_mul.to_string()));
        prop_assert_eq!(
            obj["round"].as_str().map(str::to_owned),
            Some(expected_round.to_string())
        );
        prop_assert_eq!(obj["neg"].as_str().map(str::to_owned), Some(expected_neg.to_string()));
        prop_assert_eq!(obj["abs"].as_str().map(str::to_owned), Some(expected_abs.to_string()));
        prop_assert_eq!(obj["cmp"].as_i64(), Some(expected_cmp));

        if b_nonzero {
            let expected_div = oracle_div(a, b, div_scale)?;
            prop_assert_eq!(
                obj["div"].as_str().map(str::to_owned),
                Some(expected_div.to_string())
            );
        } else {
            prop_assert!(obj["div"].is_null());
        }

        // Also verify direct typed Decimal return round-trip with banker's rounding.
        let typed_mul = rt
            .eval_formula(
                "dec(row.a).mul(row.b)",
                &input,
                FormulaResultType::Decimal,
                round_scale,
                &qctx,
                ScriptLimits::formula_default(),
                None,
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        let expected_typed = oracle_round(expected_mul, round_scale)?;
        prop_assert_eq!(typed_mul, CellValue::Decimal(expected_typed));
    }
}
