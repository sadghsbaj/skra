//! Bounded, panic-free inline arithmetic evaluator for numeric input fields.
//!
//! Implements the shared core inline calculator specified in
//! `specs/architecture/10-record-editing.md` §3:
//! - Pure Rust recursive-descent evaluator over exact [`Decimal`] arithmetic (zero `f64` drift,
//!   zero JavaScript runtime overhead, identical on Desktop and Android).
//! - Supports ONLY `+`, `-`, `*`, `/`, unary `+`/`-`, and parentheses `()`. No variables,
//!   cell references, or functions.
//! - Distinguishes plain numeric literals (`InlineCalcResult::PlainNumber`) from arithmetic
//!   expressions (`InlineCalcResult::Evaluated`) so UIs only show a live `= ...` preview pill
//!   when an operator, parenthesis, or leading `=` is present.
//! - Enforces explicit input length, token count, and parenthesis nesting caps and fails closed.

use serde::{Deserialize, Serialize};
use skra_model::{Decimal, DecimalError, Locale, MAX_DECIMAL_SCALE};
use thiserror::Error;

use crate::format::format_decimal;

/// Maximum accepted raw input byte length for inline arithmetic evaluation.
pub const MAX_INLINE_CALC_INPUT_BYTES: usize = 256;

/// Maximum allowed parenthesis nesting depth.
pub const MAX_INLINE_CALC_DEPTH: usize = 32;

/// Maximum allowed token count in a single inline arithmetic expression.
pub const MAX_INLINE_CALC_TOKENS: usize = 128;

/// Typed failure reason returned when inline arithmetic evaluation fails closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Error)]
#[serde(rename_all = "snake_case")]
pub enum InlineCalcError {
    /// Leading `=` had no expression following it.
    #[error("empty expression")]
    EmptyExpression,
    /// Malformed number literal, unexpected token, or unsupported character/operator.
    #[error("invalid arithmetic syntax")]
    InvalidSyntax,
    /// Missing closing `)` or stray unmatched `)`.
    #[error("unmatched parenthesis")]
    UnmatchedParenthesis,
    /// Attempted to divide by zero.
    #[error("division by zero")]
    DivisionByZero,
    /// Intermediate or final arithmetic overflowed `Decimal` bounds (or invalid `target_scale`).
    #[error("arithmetic overflow")]
    Overflow,
    /// Raw input exceeded [`MAX_INLINE_CALC_INPUT_BYTES`] or [`MAX_INLINE_CALC_TOKENS`].
    #[error("input exceeds maximum length")]
    InputTooLong,
    /// Parenthesis nesting exceeded [`MAX_INLINE_CALC_DEPTH`].
    #[error("expression nesting exceeds maximum depth")]
    NestingTooDeep,
}

impl InlineCalcError {
    /// Stable `snake_case` error code for FFI and UI localization.
    #[must_use]
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::EmptyExpression => "empty_expression",
            Self::InvalidSyntax => "invalid_syntax",
            Self::UnmatchedParenthesis => "unmatched_parenthesis",
            Self::DivisionByZero => "division_by_zero",
            Self::Overflow => "overflow",
            Self::InputTooLong => "input_too_long",
            Self::NestingTooDeep => "nesting_too_deep",
        }
    }
}

/// Classification and evaluation result for a numeric input field string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum InlineCalcResult {
    /// Input was empty or whitespace-only.
    Empty,
    /// Input was a plain locale-formatted number (no preview pill needed).
    PlainNumber(Decimal),
    /// Input was an arithmetic expression evaluated and rounded to `target_scale`.
    Evaluated {
        /// Exact rounded `Decimal` result.
        value: Decimal,
        /// Locale-formatted display string for the live `= ...` preview pill.
        formatted: String,
    },
    /// Input failed validation or arithmetic evaluation.
    Error(InlineCalcError),
}

/// Evaluates `input` as either a plain locale-formatted number or a bounded inline arithmetic
/// expression (`+`, `-`, `*`, `/`, unary `+`/`-`, `()`).
///
/// Intermediate divisions run at [`MAX_DECIMAL_SCALE`] (`6`) so chained operations avoid
/// premature rounding, and the final evaluated result is rounded half-to-even to `target_scale`
/// (`0..=MAX_DECIMAL_SCALE`) and formatted with [`format_decimal`].
#[must_use]
pub fn evaluate_inline_calc(input: &str, locale: Locale, target_scale: u8) -> InlineCalcResult {
    if input.len() > MAX_INLINE_CALC_INPUT_BYTES {
        return InlineCalcResult::Error(InlineCalcError::InputTooLong);
    }
    if target_scale > MAX_DECIMAL_SCALE {
        return InlineCalcResult::Error(InlineCalcError::Overflow);
    }

    let trimmed = input.trim();
    if trimmed.is_empty() {
        return InlineCalcResult::Empty;
    }

    let (has_leading_eq, expr_src) = match trimmed.strip_prefix('=') {
        Some(rest) => {
            let r = rest.trim();
            if r.is_empty() {
                return InlineCalcResult::Error(InlineCalcError::EmptyExpression);
            }
            (true, r)
        }
        None => (false, trimmed),
    };

    let tokens = match tokenize(expr_src, locale) {
        Ok(t) => t,
        Err(err) => return InlineCalcResult::Error(err),
    };

    if !has_leading_eq {
        match tokens.as_slice() {
            [Token::Number(n)] | [Token::Plus, Token::Number(n)] => {
                return InlineCalcResult::PlainNumber(*n);
            }
            [Token::Minus, Token::Number(n)] => {
                return match n.checked_neg() {
                    Ok(neg) => InlineCalcResult::PlainNumber(neg),
                    Err(err) => InlineCalcResult::Error(map_decimal_err(&err)),
                };
            }
            _ => {}
        }
    }

    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        depth: 0,
    };
    let raw_val = match parser.parse_complete() {
        Ok(v) => v,
        Err(err) => return InlineCalcResult::Error(err),
    };

    match raw_val.round_half_to_even(target_scale) {
        Ok(value) => {
            let formatted = format_decimal(value, locale);
            InlineCalcResult::Evaluated { value, formatted }
        }
        Err(err) => InlineCalcResult::Error(map_decimal_err(&err)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Number(Decimal),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
}

fn tokenize(src: &str, locale: Locale) -> Result<Vec<Token>, InlineCalcError> {
    let bytes = src.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if tokens.len() >= MAX_INLINE_CALC_TOKENS {
            return Err(InlineCalcError::InputTooLong);
        }
        match b {
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            b'/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b'0'..=b'9' => {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_digit() || bytes[i] == b'.' || bytes[i] == b',')
                {
                    i += 1;
                }
                let raw_num = &src[start..i];
                let dec = parse_locale_unsigned_decimal(raw_num, locale)?;
                tokens.push(Token::Number(dec));
            }
            _ => return Err(InlineCalcError::InvalidSyntax),
        }
    }

    if tokens.is_empty() {
        return Err(InlineCalcError::EmptyExpression);
    }
    Ok(tokens)
}

/// Parses an unsigned locale-formatted decimal literal strictly consistent with Skra's
/// `Locale::De` and `Locale::En` conventions.
fn parse_locale_unsigned_decimal(raw: &str, locale: Locale) -> Result<Decimal, InlineCalcError> {
    let normalized = normalize_unsigned_locale_number(raw, locale)?;
    normalized
        .parse::<Decimal>()
        .map_err(|err| map_decimal_err(&err))
}

fn normalize_unsigned_locale_number(raw: &str, locale: Locale) -> Result<String, InlineCalcError> {
    if raw.is_empty() {
        return Err(InlineCalcError::InvalidSyntax);
    }
    match locale {
        Locale::De => {
            if let Some((int_part, frac_part)) = raw.split_once(',') {
                if int_part.is_empty()
                    || frac_part.is_empty()
                    || !frac_part.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(InlineCalcError::InvalidSyntax);
                }
                let clean_int = if int_part.contains('.') {
                    if !is_strict_grouped_int(int_part, '.') {
                        return Err(InlineCalcError::InvalidSyntax);
                    }
                    int_part.replace('.', "")
                } else if int_part.bytes().all(|b| b.is_ascii_digit()) {
                    int_part.to_owned()
                } else {
                    return Err(InlineCalcError::InvalidSyntax);
                };
                Ok(format!("{clean_int}.{frac_part}"))
            } else if raw.contains('.') {
                // German thousands-grouped integer (`1.200`, `1.200.000`).
                if is_strict_grouped_int(raw, '.') {
                    Ok(raw.replace('.', ""))
                } else if let Some((int_part, frac_part)) = raw.split_once('.')
                    && !int_part.is_empty()
                    && !frac_part.is_empty()
                    && int_part.bytes().all(|b| b.is_ascii_digit())
                    && frac_part.bytes().all(|b| b.is_ascii_digit())
                {
                    // Canonical decimal input like `1.19` or `0.500` remains accepted in DE.
                    Ok(format!("{int_part}.{frac_part}"))
                } else {
                    Err(InlineCalcError::InvalidSyntax)
                }
            } else if raw.bytes().all(|b| b.is_ascii_digit()) {
                Ok(raw.to_owned())
            } else {
                Err(InlineCalcError::InvalidSyntax)
            }
        }
        Locale::En => {
            let (int_part, frac_part) = match raw.split_once('.') {
                Some((i, f)) => {
                    if i.is_empty() || f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(InlineCalcError::InvalidSyntax);
                    }
                    (i, Some(f))
                }
                None => (raw, None),
            };
            let clean_int = if int_part.contains(',') {
                if !is_strict_grouped_int(int_part, ',') {
                    return Err(InlineCalcError::InvalidSyntax);
                }
                int_part.replace(',', "")
            } else if int_part.bytes().all(|b| b.is_ascii_digit()) {
                int_part.to_owned()
            } else {
                return Err(InlineCalcError::InvalidSyntax);
            };
            match frac_part {
                Some(f) => Ok(format!("{clean_int}.{f}")),
                None => Ok(clean_int),
            }
        }
    }
}

fn is_strict_grouped_int(unsigned: &str, sep: char) -> bool {
    let mut parts = unsigned.split(sep);
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty()
        || first.len() > 3
        || first.starts_with('0')
        || !first.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    let mut group_count = 0usize;
    for part in parts {
        if part.len() != 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        group_count += 1;
    }
    group_count > 0
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<Token> {
        let tok = self.peek()?;
        self.pos += 1;
        Some(tok)
    }

    fn parse_complete(&mut self) -> Result<Decimal, InlineCalcError> {
        let val = self.parse_expr()?;
        match self.peek() {
            None => Ok(val),
            Some(Token::RParen) => Err(InlineCalcError::UnmatchedParenthesis),
            Some(_) => Err(InlineCalcError::InvalidSyntax),
        }
    }

    fn parse_expr(&mut self) -> Result<Decimal, InlineCalcError> {
        let mut lhs = self.parse_term()?;
        while let Some(op @ (Token::Plus | Token::Minus)) = self.peek() {
            self.bump();
            let rhs = self.parse_term()?;
            lhs = if op == Token::Plus {
                lhs.checked_add(rhs).map_err(|err| map_decimal_err(&err))?
            } else {
                lhs.checked_sub(rhs).map_err(|err| map_decimal_err(&err))?
            };
        }
        Ok(lhs)
    }

    fn parse_term(&mut self) -> Result<Decimal, InlineCalcError> {
        let mut lhs = self.parse_unary()?;
        while let Some(op @ (Token::Star | Token::Slash)) = self.peek() {
            self.bump();
            let rhs = self.parse_unary()?;
            lhs = if op == Token::Star {
                lhs.checked_mul(rhs).map_err(|err| map_decimal_err(&err))?
            } else {
                lhs.checked_div(rhs, MAX_DECIMAL_SCALE)
                    .map_err(|err| map_decimal_err(&err))?
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Decimal, InlineCalcError> {
        let mut negate = false;
        while let Some(tok @ (Token::Plus | Token::Minus)) = self.peek() {
            self.bump();
            if tok == Token::Minus {
                negate = !negate;
            }
        }
        let val = self.parse_primary()?;
        if negate {
            val.checked_neg().map_err(|err| map_decimal_err(&err))
        } else {
            Ok(val)
        }
    }

    fn parse_primary(&mut self) -> Result<Decimal, InlineCalcError> {
        match self.bump() {
            Some(Token::Number(n)) => Ok(n),
            Some(Token::LParen) => {
                self.depth += 1;
                if self.depth > MAX_INLINE_CALC_DEPTH {
                    return Err(InlineCalcError::NestingTooDeep);
                }
                let inner = self.parse_expr()?;
                match self.peek() {
                    Some(Token::RParen) => {
                        self.bump();
                        self.depth -= 1;
                        Ok(inner)
                    }
                    None => Err(InlineCalcError::UnmatchedParenthesis),
                    Some(_) => Err(InlineCalcError::InvalidSyntax),
                }
            }
            Some(Token::RParen) if self.depth == 0 => Err(InlineCalcError::UnmatchedParenthesis),
            _ => Err(InlineCalcError::InvalidSyntax),
        }
    }
}

const fn map_decimal_err(err: &DecimalError) -> InlineCalcError {
    match err {
        DecimalError::DivisionByZero => InlineCalcError::DivisionByZero,
        DecimalError::Overflow | DecimalError::ScaleOutOfRange(_) => InlineCalcError::Overflow,
        DecimalError::InvalidFormat(_) | DecimalError::PrecisionLoss => {
            InlineCalcError::InvalidSyntax
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn classifies_empty_plain_numbers_and_leading_equals() -> Result<(), DecimalError> {
        assert_eq!(
            evaluate_inline_calc("", Locale::De, 2),
            InlineCalcResult::Empty
        );
        assert_eq!(
            evaluate_inline_calc("   \t\n ", Locale::En, 2),
            InlineCalcResult::Empty
        );
        assert_eq!(
            evaluate_inline_calc("=", Locale::De, 2),
            InlineCalcResult::Error(InlineCalcError::EmptyExpression)
        );
        assert_eq!(
            evaluate_inline_calc("=   ", Locale::En, 2),
            InlineCalcResult::Error(InlineCalcError::EmptyExpression)
        );

        assert_eq!(
            evaluate_inline_calc("42", Locale::En, 2),
            InlineCalcResult::PlainNumber("42".parse()?)
        );
        assert_eq!(
            evaluate_inline_calc("-50", Locale::De, 2),
            InlineCalcResult::PlainNumber("-50".parse()?)
        );
        assert_eq!(
            evaluate_inline_calc("+12,50", Locale::De, 2),
            InlineCalcResult::PlainNumber("12.50".parse()?)
        );
        assert_eq!(
            evaluate_inline_calc("1.200,50", Locale::De, 2),
            InlineCalcResult::PlainNumber("1200.50".parse()?)
        );
        assert_eq!(
            evaluate_inline_calc("1,200.50", Locale::En, 2),
            InlineCalcResult::PlainNumber("1200.50".parse()?)
        );

        // Leading `=` forces calculator mode even on a single signed number.
        assert_eq!(
            evaluate_inline_calc("=-50", Locale::De, 2),
            InlineCalcResult::Evaluated {
                value: "-50.00".parse()?,
                formatted: "-50,00".to_owned(),
            }
        );
        Ok(())
    }

    #[test]
    fn evaluates_precedence_parens_unary_and_locales() -> Result<(), DecimalError> {
        assert_eq!(
            evaluate_inline_calc("=120*1,19", Locale::De, 2),
            InlineCalcResult::Evaluated {
                value: "142.80".parse()?,
                formatted: "142,80".to_owned(),
            }
        );
        assert_eq!(
            evaluate_inline_calc("120*1,19", Locale::De, 2),
            InlineCalcResult::Evaluated {
                value: "142.80".parse()?,
                formatted: "142,80".to_owned(),
            }
        );
        // Canonical dot-decimal also works in DE when not a thousands group.
        assert_eq!(
            evaluate_inline_calc("120*1.19", Locale::De, 2),
            InlineCalcResult::Evaluated {
                value: "142.80".parse()?,
                formatted: "142,80".to_owned(),
            }
        );
        assert_eq!(
            evaluate_inline_calc("1.200,50 + 19,50", Locale::De, 2),
            InlineCalcResult::Evaluated {
                value: "1220.00".parse()?,
                formatted: "1.220,00".to_owned(),
            }
        );
        assert_eq!(
            evaluate_inline_calc("1,200.50 + 19.50", Locale::En, 2),
            InlineCalcResult::Evaluated {
                value: "1220.00".parse()?,
                formatted: "1,220.00".to_owned(),
            }
        );
        assert_eq!(
            evaluate_inline_calc("-50+10", Locale::En, 0),
            InlineCalcResult::Evaluated {
                value: "-40".parse()?,
                formatted: "-40".to_owned(),
            }
        );
        assert_eq!(
            evaluate_inline_calc("(10+5)/3", Locale::En, 2),
            InlineCalcResult::Evaluated {
                value: "5.00".parse()?,
                formatted: "5.00".to_owned(),
            }
        );
        // Intermediate precision preserves `(10 / 3) * 3 = 10.00` instead of `9.99`.
        assert_eq!(
            evaluate_inline_calc("(10/3)*3", Locale::En, 2),
            InlineCalcResult::Evaluated {
                value: "10.00".parse()?,
                formatted: "10.00".to_owned(),
            }
        );
        // Precedence and left-associativity.
        assert_eq!(
            evaluate_inline_calc("2 + 3 * 4 - 10 / 2", Locale::En, 0),
            InlineCalcResult::Evaluated {
                value: "9".parse()?,
                formatted: "9".to_owned(),
            }
        );
        assert_eq!(
            evaluate_inline_calc("10 - 3 - 2", Locale::En, 0),
            InlineCalcResult::Evaluated {
                value: "5".parse()?,
                formatted: "5".to_owned(),
            }
        );
        assert_eq!(
            evaluate_inline_calc("-(2 + 3) * -4", Locale::En, 0),
            InlineCalcResult::Evaluated {
                value: "20".parse()?,
                formatted: "20".to_owned(),
            }
        );
        assert_eq!(
            evaluate_inline_calc("100 / 3", Locale::De, 2),
            InlineCalcResult::Evaluated {
                value: "33.33".parse()?,
                formatted: "33,33".to_owned(),
            }
        );
        Ok(())
    }

    #[test]
    fn fails_closed_on_syntax_parens_zero_overflow_and_limits() {
        // Division by zero (direct and computed).
        assert_eq!(
            evaluate_inline_calc("10/0", Locale::En, 2),
            InlineCalcResult::Error(InlineCalcError::DivisionByZero)
        );
        assert_eq!(
            evaluate_inline_calc("10/(5-5)", Locale::De, 2),
            InlineCalcResult::Error(InlineCalcError::DivisionByZero)
        );

        // Unmatched parentheses.
        for bad in ["(10+5", "10+5)", "((1+2)", "(1+2))", ")1+2("] {
            assert_eq!(
                evaluate_inline_calc(bad, Locale::En, 2),
                InlineCalcResult::Error(InlineCalcError::UnmatchedParenthesis),
                "expected UnmatchedParenthesis for {bad:?}"
            );
        }

        // Invalid syntax: variables, functions, malformed numbers, dangling ops, empty parens.
        for bad in [
            "()", "(1+)", "10+", "*5", "2(3)", "1 + x", "SUM(1,2)", "1e5", "1.2.3", "1,2,3",
            "1,23", "1.23,50", ".5", "1.",
        ] {
            assert_eq!(
                evaluate_inline_calc(bad, Locale::En, 2),
                InlineCalcResult::Error(InlineCalcError::InvalidSyntax),
                "expected InvalidSyntax in EN for {bad:?}"
            );
        }
        for bad in ["1.23,50", "1.2.3", "1,2,3", "1.200.5", ",5", "1,"] {
            assert_eq!(
                evaluate_inline_calc(bad, Locale::De, 2),
                InlineCalcResult::Error(InlineCalcError::InvalidSyntax),
                "expected InvalidSyntax in DE for {bad:?}"
            );
        }

        // Input length limit.
        let too_long = "1+".repeat(130) + "1";
        assert_eq!(
            evaluate_inline_calc(&too_long, Locale::En, 0),
            InlineCalcResult::Error(InlineCalcError::InputTooLong)
        );

        // Token count limit within byte limit (129 tokens = 129 bytes of `-----...1`).
        let too_many_tokens = "-".repeat(MAX_INLINE_CALC_TOKENS) + "1";
        assert!(too_many_tokens.len() <= MAX_INLINE_CALC_INPUT_BYTES);
        assert_eq!(
            evaluate_inline_calc(&too_many_tokens, Locale::En, 0),
            InlineCalcResult::Error(InlineCalcError::InputTooLong)
        );

        // Nesting depth limit.
        let ok_depth = format!(
            "{}1{}",
            "(".repeat(MAX_INLINE_CALC_DEPTH),
            ")".repeat(MAX_INLINE_CALC_DEPTH)
        );
        assert!(matches!(
            evaluate_inline_calc(&ok_depth, Locale::En, 0),
            InlineCalcResult::Evaluated { .. }
        ));
        let too_deep = format!(
            "{}1{}",
            "(".repeat(MAX_INLINE_CALC_DEPTH + 1),
            ")".repeat(MAX_INLINE_CALC_DEPTH + 1)
        );
        assert_eq!(
            evaluate_inline_calc(&too_deep, Locale::En, 0),
            InlineCalcResult::Error(InlineCalcError::NestingTooDeep)
        );

        // Overflow & invalid scale.
        let huge = "99999999999999999999999999999999999999 * 9999999999";
        assert_eq!(
            evaluate_inline_calc(huge, Locale::En, 0),
            InlineCalcResult::Error(InlineCalcError::Overflow)
        );
        assert_eq!(
            evaluate_inline_calc("1+1", Locale::En, MAX_DECIMAL_SCALE + 1),
            InlineCalcResult::Error(InlineCalcError::Overflow)
        );
    }

    proptest! {
        #[test]
        fn formatted_decimals_roundtrip_as_plain_numbers(
            mantissa in -1_000_000_000_000_i64..=1_000_000_000_000_i64,
            scale in 0u8..=MAX_DECIMAL_SCALE,
            is_de in any::<bool>(),
        ) {
            let locale = if is_de { Locale::De } else { Locale::En };
            let dec = Decimal::from_scaled_i64(mantissa, scale)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let formatted = format_decimal(dec, locale);
            let res = evaluate_inline_calc(&formatted, locale, scale);
            prop_assert_eq!(res, InlineCalcResult::PlainNumber(dec));
        }

        #[test]
        fn addition_and_subtraction_in_expressions_match_decimal_ops(
            a in -1_000_000_i64..=1_000_000_i64,
            b in -1_000_000_i64..=1_000_000_i64,
            is_de in any::<bool>(),
        ) {
            let locale = if is_de { Locale::De } else { Locale::En };
            let da = Decimal::from_scaled_i64(a, 2)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let db = Decimal::from_scaled_i64(b, 2)
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let expr = format!("{} + ({})", format_decimal(da, locale), format_decimal(db, locale));
            let expected = da.checked_add(db).map_err(|e| TestCaseError::fail(e.to_string()))?;
            let res = evaluate_inline_calc(&expr, locale, 2);
            prop_assert_eq!(
                res,
                InlineCalcResult::Evaluated {
                    value: expected,
                    formatted: format_decimal(expected, locale),
                }
            );
        }

        #[test]
        fn arbitrary_inputs_never_panic(s in ".{0,300}", scale in 0u8..=10u8, is_de in any::<bool>()) {
            let locale = if is_de { Locale::De } else { Locale::En };
            let _ = evaluate_inline_calc(&s, locale, scale);
        }
    }
}
