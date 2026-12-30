//! Deterministic, panic-free Quick-Filter, Smart-Date, and FileMaker Find Mode parser
//! supporting both English and German locales with live syntax-highlighting spans.

mod criteria;
mod dates;
mod lexer;

use serde::{Deserialize, Serialize};
use skra_model::{CatalogSnapshot, ColumnDef, FilterExpr, FindFormRequest, QueryContext, TableId};

use crate::compiler::MAX_FILTER_DEPTH;
use crate::error::QueryError;
use criteria::parse_field_criterion;
pub use dates::parse_smart_date;
use lexer::{LexTokenKind, QuickParser, lex_tokens};

/// Maximum accepted raw input byte length for quick-filter parsing.
pub const MAX_QUERY_INPUT_BYTES: usize = 4_096;

/// Token category for live UI syntax highlighting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanKind {
    /// Column name (`status`, `betrag`, `"Fällig"`).
    FieldName,
    /// Comparison or range operator (`:`, `>`, `>=`, `..`).
    Operator,
    /// Typed value token.
    Value,
    /// Quoted string or phrase.
    QuotedString,
    /// Logical operator (`AND`, `OR`, `ODER`, `NOT`).
    BooleanOp,
    /// Negation prefix (`-`).
    Negation,
    /// Meta predicate (`has:quarantine`, `hat:problem`).
    MetaPredicate,
    /// Unbound free-text term routed to FTS5.
    FreeText,
    /// Unrecognized field or malformed value.
    Invalid,
}

/// UTF-8 byte span highlighting a parsed token in the original query string.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightSpan {
    /// Inclusive UTF-8 byte start offset.
    pub start: usize,
    /// Exclusive UTF-8 byte end offset.
    pub end: usize,
    /// Highlighting category.
    pub kind: SpanKind,
}

/// Resolved preview chip surfaced to the UI (ADR-0005: e.g. `diese woche` -> `2026-12-28..2027-01-03`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedChip {
    /// Inclusive UTF-8 byte start offset in the input.
    pub start: usize,
    /// Exclusive UTF-8 byte end offset in the input.
    pub end: usize,
    /// Short field/kind label.
    pub label: String,
    /// Canonical resolved representation for UI display.
    pub canonical_value: String,
}

/// Non-fatal parser diagnostic surfaced to the UI (never panics on malformed user input).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ParseHint {
    /// Field prefix did not match any active column's `api_name` or `display_name`.
    UnknownField {
        /// Byte start.
        start: usize,
        /// Byte end.
        end: usize,
        /// Unrecognized field identifier.
        name: String,
    },
    /// Value could not be parsed for the column's declared [`FieldType`].
    InvalidValueForType {
        /// Byte start.
        start: usize,
        /// Byte end.
        end: usize,
        /// Target field type tag.
        expected: String,
        /// Raw value text.
        raw: String,
    },
    /// Select option label matched multiple distinct option IDs.
    AmbiguousSelectOption {
        /// Byte start.
        start: usize,
        /// Byte end.
        end: usize,
        /// Raw label text.
        raw: String,
    },
    /// Opening `"` had no closing `"`.
    UnclosedQuote {
        /// Byte start of opening quote.
        start: usize,
    },
    /// Input exceeded [`MAX_QUERY_INPUT_BYTES`] and was truncated safely at a UTF-8 boundary.
    InputTruncated {
        /// Maximum retained bytes.
        max_bytes: usize,
    },
    /// Parenthesis or `NOT` nesting exceeded [`MAX_FILTER_DEPTH`].
    NestingTooDeep {
        /// Byte start.
        start: usize,
        /// Byte end.
        end: usize,
    },
    /// Unexpected token (e.g., unmatched closing parenthesis).
    UnexpectedToken {
        /// Byte start.
        start: usize,
        /// Byte end.
        end: usize,
        /// Offending token text.
        token: String,
    },
}

/// Complete result of [`parse_quick_filter`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ParsedQuery {
    /// Compiled boolean filter AST (`None` when input has no active predicates).
    pub filter: Option<FilterExpr>,
    /// Syntax-highlighting spans (guaranteed valid UTF-8 boundaries).
    pub spans: Vec<HighlightSpan>,
    /// Resolved smart-date / select preview chips.
    pub resolved_chips: Vec<ResolvedChip>,
    /// Non-fatal diagnostics / hints for inline UI feedback.
    pub hints: Vec<ParseHint>,
}

/// Parses a human-typed quick-filter query against `table_id` using locale-aware rules (`en`/`de`).
#[must_use]
pub fn parse_quick_filter(
    catalog: &CatalogSnapshot,
    table_id: TableId,
    raw_input: &str,
    ctx: &QueryContext,
) -> ParsedQuery {
    let mut out = ParsedQuery::default();

    let input = if raw_input.len() > MAX_QUERY_INPUT_BYTES {
        let mut end = MAX_QUERY_INPUT_BYTES;
        while end > 0 && !raw_input.is_char_boundary(end) {
            end -= 1;
        }
        out.hints.push(ParseHint::InputTruncated {
            max_bytes: MAX_QUERY_INPUT_BYTES,
        });
        &raw_input[..end]
    } else {
        raw_input
    };

    let cols: Vec<&ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| c.table_id == table_id && c.archived_at.is_none())
        .collect();

    let tokens = lex_tokens(input, &mut out.hints);
    if tokens.is_empty() {
        return out;
    }

    let mut parser = QuickParser {
        input,
        tokens: &tokens,
        pos: 0,
        depth: 0,
        cols: &cols,
        ctx,
        out: &mut out,
    };

    let mut top_parts = Vec::new();
    while parser.pos < parser.tokens.len() {
        if let Some(tok) = parser.peek().cloned()
            && matches!(tok.kind, LexTokenKind::RParen)
        {
            parser.out.spans.push(HighlightSpan {
                start: tok.start,
                end: tok.end,
                kind: SpanKind::Invalid,
            });
            parser.out.hints.push(ParseHint::UnexpectedToken {
                start: tok.start,
                end: tok.end,
                token: ")".to_owned(),
            });
            parser.pos += 1;
            continue;
        }
        let before = parser.pos;
        if let Some(part) = parser.parse_or_expr() {
            top_parts.push(part);
        }
        // Guarantee forward progress even on stray boolean keywords.
        if parser.pos == before {
            if let Some(tok) = parser.peek().cloned() {
                parser.out.spans.push(HighlightSpan {
                    start: tok.start,
                    end: tok.end,
                    kind: SpanKind::Invalid,
                });
            }
            parser.pos += 1;
        }
    }

    out.filter = match top_parts.len() {
        0 => None,
        1 => Some(top_parts.remove(0)),
        _ => Some(FilterExpr::And(top_parts)),
    };
    if out
        .filter
        .as_ref()
        .is_some_and(|expr| filter_expr_depth(expr) > MAX_FILTER_DEPTH)
    {
        out.hints.push(ParseHint::NestingTooDeep {
            start: 0,
            end: input.len(),
        });
        out.filter = None;
    }
    out
}

fn filter_expr_depth(expr: &FilterExpr) -> usize {
    match expr {
        FilterExpr::And(items) | FilterExpr::Or(items) => {
            1 + items.iter().map(filter_expr_depth).max().unwrap_or(0)
        }
        FilterExpr::Not(inner) => 1 + filter_expr_depth(inner),
        FilterExpr::Predicate(_) => 0,
    }
}

/// Compiles a FileMaker-style Find Mode form ([`FindFormRequest`]) into a [`FilterExpr`].
///
/// Positive rows combine with `OR`; `omit` rows exclude matching records (`AND NOT`).
///
/// # Errors
/// Returns [`QueryError::TableNotFound`] or [`QueryError::ColumnNotFound`] if the form
/// references an unknown/archived table or column.
pub fn compile_find_form(
    catalog: &CatalogSnapshot,
    req: &FindFormRequest,
    ctx: &QueryContext,
) -> Result<(Option<FilterExpr>, Vec<ParseHint>), QueryError> {
    if !catalog
        .tables
        .iter()
        .any(|t| t.id == req.table_id && t.archived_at.is_none())
    {
        return Err(QueryError::TableNotFound(req.table_id));
    }

    let cols: Vec<&ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| c.table_id == req.table_id && c.archived_at.is_none())
        .collect();

    let mut hints = Vec::new();
    let mut positive_rows: Vec<FilterExpr> = Vec::new();
    let mut omit_rows: Vec<FilterExpr> = Vec::new();

    for row in &req.rows {
        let mut and_terms = Vec::new();
        for (&cid, raw_expr) in &row.criteria {
            let trimmed = raw_expr.trim();
            if trimmed.is_empty() {
                continue;
            }
            let col =
                cols.iter()
                    .copied()
                    .find(|c| c.id == cid)
                    .ok_or(QueryError::ColumnNotFound {
                        table_id: req.table_id,
                        column_id: cid,
                    })?;
            let mut dummy_chips = Vec::new();
            if let Some(expr) = parse_field_criterion(
                col,
                trimmed,
                0,
                trimmed.len(),
                ctx,
                &mut dummy_chips,
                &mut hints,
            ) {
                and_terms.push(expr);
            }
        }
        if and_terms.is_empty() {
            continue;
        }
        let row_expr = if and_terms.len() == 1 {
            and_terms.remove(0)
        } else {
            FilterExpr::And(and_terms)
        };
        if row.omit {
            omit_rows.push(FilterExpr::Not(Box::new(row_expr)));
        } else {
            positive_rows.push(row_expr);
        }
    }

    if !hints.is_empty() {
        // Never return a partially-dropped omit/positive filter when criteria failed to parse.
        return Ok((None, hints));
    }

    let mut final_parts = Vec::new();
    if !positive_rows.is_empty() {
        if positive_rows.len() == 1 {
            final_parts.push(positive_rows.remove(0));
        } else {
            final_parts.push(FilterExpr::Or(positive_rows));
        }
    }
    final_parts.extend(omit_rows);

    let filter = match final_parts.len() {
        0 => None,
        1 => Some(final_parts.remove(0)),
        _ => Some(FilterExpr::And(final_parts)),
    };
    Ok((filter, hints))
}

#[cfg(test)]
mod tests {
    use skra_model::{
        ApiName, ColumnConstraints, ColumnId, DisplayName, SchemaVersion, SelectOption, TableDef,
        TypeConfig,
    };

    use super::*;
    use skra_model::{FieldType, Locale};

    struct TestFixture {
        catalog: CatalogSnapshot,
        table_id: TableId,
    }

    fn test_catalog() -> Result<TestFixture, Box<dyn std::error::Error>> {
        let tid = TableId::new_v7();
        let c_status = ColumnId::new_v7();
        let c_amount = ColumnId::new_v7();
        let c_due = ColumnId::new_v7();
        let catalog = CatalogSnapshot {
            schema_version: SchemaVersion(1),
            tables: vec![TableDef {
                id: tid,
                physical_name: tid.physical_name(),
                api_name: ApiName::new("invoices")?,
                display_name: DisplayName::new("Rechnungen")?,
                description: String::new(),
                sort_order: 0,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            }],
            columns: vec![
                ColumnDef {
                    id: c_status,
                    table_id: tid,
                    physical_name: c_status.physical_name(),
                    api_name: ApiName::new("status")?,
                    display_name: DisplayName::new("Status")?,
                    field_type: FieldType::SingleSelect,
                    type_config: TypeConfig {
                        select_options: vec![
                            SelectOption {
                                id: "opt_open".to_owned(),
                                label: "Offen".to_owned(),
                                color_token: None,
                            },
                            SelectOption {
                                id: "opt_paid".to_owned(),
                                label: "Bezahlt".to_owned(),
                                color_token: None,
                            },
                        ],
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                    sort_order: 0,
                    created_at: 0,
                    updated_at: 0,
                    archived_at: None,
                },
                ColumnDef {
                    id: c_amount,
                    table_id: tid,
                    physical_name: c_amount.physical_name(),
                    api_name: ApiName::new("amount")?,
                    display_name: DisplayName::new("Betrag")?,
                    field_type: FieldType::Decimal,
                    type_config: TypeConfig {
                        decimal_scale: 2,
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                    sort_order: 1,
                    created_at: 0,
                    updated_at: 0,
                    archived_at: None,
                },
                ColumnDef {
                    id: c_due,
                    table_id: tid,
                    physical_name: c_due.physical_name(),
                    api_name: ApiName::new("due_date")?,
                    display_name: DisplayName::new("Fällig")?,
                    field_type: FieldType::Date,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                    sort_order: 2,
                    created_at: 0,
                    updated_at: 0,
                    archived_at: None,
                },
            ],
            relations: vec![],
            scripts: vec![],
            views: vec![],
            dashboards: vec![],
            import_profiles: vec![],
        };
        Ok(TestFixture {
            catalog,
            table_id: tid,
        })
    }

    #[test]
    fn parses_german_quick_filter_with_smart_date_decimal_and_free_text()
    -> Result<(), Box<dyn std::error::Error>> {
        let fix = test_catalog()?;
        let ctx = QueryContext::new(0, "2026-12-29".parse()?, 60, Locale::De);
        let parsed = parse_quick_filter(
            &fix.catalog,
            fix.table_id,
            "status:offen betrag:>1.200,50 fällig:diese woche -hat:quarantäne \"Acme GmbH\"",
            &ctx,
        );
        assert!(
            parsed.hints.is_empty(),
            "unexpected hints: {:?}",
            parsed.hints
        );
        assert!(parsed.filter.is_some());
        assert!(
            parsed
                .resolved_chips
                .iter()
                .any(|c| c.canonical_value == "2026-12-28..2027-01-03")
        );
        for s in &parsed.spans {
            assert!(s.start <= s.end);
        }
        Ok(())
    }
}
