//! Deterministic, zero-LLM Quick-Filter, Smart-Date, and Find Mode parser (EN & DE, ADR-0005).
//!
//! Compiles human-typed search queries (e.g. `status:offen betrag:>1.200,50 fällig:"diese woche" -tag:archiv "acme"`)
//! into the exact same typed [`FilterExpr`] AST plus UTF-8 syntax-highlight spans, resolved
//! preview chips, and non-fatal diagnostics for Android & Desktop UIs.

use serde::{Deserialize, Serialize};
use skra_model::{
    CatalogSnapshot, CmpOp, ColumnDef, ColumnRef, Decimal, FieldType, FilterExpr, FilterValue,
    FindFormRequest, IsoDate, IssueSeverity, Locale, Predicate, QueryContext, RelativeDateSpec,
    SystemColumn, TableId, Weekday,
};

use crate::compiler::{MAX_FILTER_DEPTH, resolve_date_range};
use crate::error::QueryError;
use crate::fts_query::encode_fts_match;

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
    out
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

// --- Lexer ---

#[derive(Clone, Debug)]
enum LexTokenKind {
    LParen,
    RParen,
    Word(String),
    Quoted(String),
}

#[derive(Clone, Debug)]
struct LexToken {
    start: usize,
    end: usize,
    kind: LexTokenKind,
}

#[allow(clippy::too_many_lines)]
fn lex_tokens(input: &str, hints: &mut Vec<ParseHint>) -> Vec<LexToken> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Skip whitespace.
        let ch = input[i..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() {
            i += ch.len_utf8();
            continue;
        }
        if ch == '(' {
            out.push(LexToken {
                start: i,
                end: i + 1,
                kind: LexTokenKind::LParen,
            });
            i += 1;
            continue;
        }
        if ch == ')' {
            out.push(LexToken {
                start: i,
                end: i + 1,
                kind: LexTokenKind::RParen,
            });
            i += 1;
            continue;
        }
        if ch == '"' {
            let start = i;
            i += 1;
            let mut buf = String::new();
            let mut closed = false;
            while i < len {
                let c = input[i..].chars().next().unwrap_or('"');
                i += c.len_utf8();
                if c == '"' {
                    closed = true;
                    break;
                }
                buf.push(c);
            }
            if !closed {
                hints.push(ParseHint::UnclosedQuote { start });
            }
            // Check if immediately followed by `:` / comparison operator (e.g. `"Betrag (€)":>100`).
            if i < len && matches!(bytes[i], b':' | b'>' | b'<' | b'!' | b'=') {
                let mut combined = String::with_capacity(buf.len() + 16);
                combined.push('"');
                combined.push_str(&buf);
                combined.push('"');
                while i < len {
                    let c = input[i..].chars().next().unwrap_or(' ');
                    if c.is_whitespace() || c == '(' || c == ')' {
                        break;
                    }
                    if c == '"' {
                        let q_start = i;
                        i += 1;
                        combined.push('"');
                        let mut q_closed = false;
                        while i < len {
                            let qc = input[i..].chars().next().unwrap_or('"');
                            i += qc.len_utf8();
                            if qc == '"' {
                                q_closed = true;
                                combined.push('"');
                                break;
                            }
                            combined.push(qc);
                        }
                        if !q_closed {
                            hints.push(ParseHint::UnclosedQuote { start: q_start });
                        }
                    } else {
                        combined.push(c);
                        i += c.len_utf8();
                    }
                }
                out.push(LexToken {
                    start,
                    end: i,
                    kind: LexTokenKind::Word(combined),
                });
            } else {
                out.push(LexToken {
                    start,
                    end: i,
                    kind: LexTokenKind::Quoted(buf),
                });
            }
            continue;
        }

        // Standard word (preserving inline quoted value like `name:"Acme GmbH"`).
        let start = i;
        let mut buf = String::new();
        while i < len {
            let c = input[i..].chars().next().unwrap_or(' ');
            if c.is_whitespace() || c == '(' || c == ')' {
                break;
            }
            if c == '"' {
                let q_start = i;
                i += 1;
                buf.push('"');
                let mut q_closed = false;
                while i < len {
                    let qc = input[i..].chars().next().unwrap_or('"');
                    i += qc.len_utf8();
                    if qc == '"' {
                        q_closed = true;
                        buf.push('"');
                        break;
                    }
                    buf.push(qc);
                }
                if !q_closed {
                    hints.push(ParseHint::UnclosedQuote { start: q_start });
                }
            } else {
                buf.push(c);
                i += c.len_utf8();
            }
        }
        out.push(LexToken {
            start,
            end: i,
            kind: LexTokenKind::Word(buf),
        });
    }

    out
}

// --- Recursive Descent Parser ---

struct QuickParser<'a> {
    input: &'a str,
    tokens: &'a [LexToken],
    pos: usize,
    depth: usize,
    cols: &'a [&'a ColumnDef],
    ctx: &'a QueryContext,
    out: &'a mut ParsedQuery,
}

impl QuickParser<'_> {
    fn peek(&self) -> Option<&LexToken> {
        self.tokens.get(self.pos)
    }

    fn is_or_kw(&self, tok: &LexToken) -> bool {
        matches!(&tok.kind, LexTokenKind::Word(w) if w.eq_ignore_ascii_case("OR") || (self.ctx.locale == Locale::De && w.eq_ignore_ascii_case("ODER")))
    }

    fn is_and_kw(&self, tok: &LexToken) -> bool {
        matches!(&tok.kind, LexTokenKind::Word(w) if w.eq_ignore_ascii_case("AND") || (self.ctx.locale == Locale::De && w.eq_ignore_ascii_case("UND")))
    }

    fn is_not_kw(&self, tok: &LexToken) -> bool {
        matches!(&tok.kind, LexTokenKind::Word(w) if w.eq_ignore_ascii_case("NOT") || (self.ctx.locale == Locale::De && w.eq_ignore_ascii_case("NICHT")))
    }

    fn parse_or_expr(&mut self) -> Option<FilterExpr> {
        let mut branches = Vec::new();
        if let Some(first) = self.parse_and_expr() {
            branches.push(first);
        }
        while let Some(tok) = self.peek().cloned() {
            if self.is_or_kw(&tok) {
                self.out.spans.push(HighlightSpan {
                    start: tok.start,
                    end: tok.end,
                    kind: SpanKind::BooleanOp,
                });
                self.pos += 1;
                if let Some(rhs) = self.parse_and_expr() {
                    branches.push(rhs);
                }
            } else {
                break;
            }
        }
        match branches.len() {
            0 => None,
            1 => Some(branches.remove(0)),
            _ => Some(FilterExpr::Or(branches)),
        }
    }

    fn parse_and_expr(&mut self) -> Option<FilterExpr> {
        let mut terms: Vec<FilterExpr> = Vec::new();
        let mut free_text_terms: Vec<String> = Vec::new();

        while let Some(tok) = self.peek().cloned() {
            if matches!(tok.kind, LexTokenKind::RParen) || self.is_or_kw(&tok) {
                break;
            }
            if self.is_and_kw(&tok) {
                self.out.spans.push(HighlightSpan {
                    start: tok.start,
                    end: tok.end,
                    kind: SpanKind::BooleanOp,
                });
                self.pos += 1;
                continue;
            }
            match self.parse_atom() {
                AtomResult::Expr(e) => terms.push(e),
                AtomResult::FreeText(s) => free_text_terms.push(s),
                AtomResult::Skip => {}
            }
        }

        if !free_text_terms.is_empty() {
            let joined = free_text_terms.join(" ");
            if encode_fts_match(&joined, None).is_some() {
                terms.push(FilterExpr::Predicate(Predicate::FullTextMatch {
                    query: joined,
                    columns: None,
                }));
            }
        }

        match terms.len() {
            0 => None,
            1 => Some(terms.remove(0)),
            _ => Some(FilterExpr::And(terms)),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn parse_atom(&mut self) -> AtomResult {
        let Some(tok) = self.peek().cloned() else {
            return AtomResult::Skip;
        };

        // Never consume a closing paren or binary boolean operator as an atom operand.
        if matches!(tok.kind, LexTokenKind::RParen) || self.is_or_kw(&tok) || self.is_and_kw(&tok) {
            return AtomResult::Skip;
        }

        // Explicit `NOT` / `NICHT` keyword (bounded by MAX_FILTER_DEPTH).
        if self.is_not_kw(&tok) {
            if self.depth >= MAX_FILTER_DEPTH {
                self.out.spans.push(HighlightSpan {
                    start: tok.start,
                    end: tok.end,
                    kind: SpanKind::Invalid,
                });
                self.out.hints.push(ParseHint::NestingTooDeep {
                    start: tok.start,
                    end: tok.end,
                });
                self.pos += 1;
                return AtomResult::Skip;
            }
            self.out.spans.push(HighlightSpan {
                start: tok.start,
                end: tok.end,
                kind: SpanKind::BooleanOp,
            });
            self.pos += 1;
            self.depth += 1;
            let operand = self.parse_atom();
            self.depth -= 1;
            return match operand {
                AtomResult::Expr(e) => AtomResult::Expr(FilterExpr::Not(Box::new(e))),
                AtomResult::FreeText(s) => {
                    if encode_fts_match(&s, None).is_some() {
                        AtomResult::Expr(FilterExpr::Not(Box::new(FilterExpr::Predicate(
                            Predicate::FullTextMatch {
                                query: s,
                                columns: None,
                            },
                        ))))
                    } else {
                        AtomResult::Skip
                    }
                }
                AtomResult::Skip => AtomResult::Skip,
            };
        }

        // Parenthesized sub-expression (bounded by MAX_FILTER_DEPTH).
        if matches!(tok.kind, LexTokenKind::LParen) {
            if self.depth >= MAX_FILTER_DEPTH {
                self.out.spans.push(HighlightSpan {
                    start: tok.start,
                    end: tok.end,
                    kind: SpanKind::Invalid,
                });
                self.out.hints.push(ParseHint::NestingTooDeep {
                    start: tok.start,
                    end: tok.end,
                });
                self.pos += 1;
                return AtomResult::Skip;
            }
            self.pos += 1;
            self.depth += 1;
            let inner = self.parse_or_expr();
            self.depth -= 1;
            if let Some(next) = self.peek()
                && matches!(next.kind, LexTokenKind::RParen)
            {
                self.pos += 1;
            }
            return match inner {
                Some(e) => AtomResult::Expr(e),
                None => AtomResult::Skip,
            };
        }

        self.pos += 1;

        match tok.kind {
            LexTokenKind::Quoted(phrase) => {
                self.out.spans.push(HighlightSpan {
                    start: tok.start,
                    end: tok.end,
                    kind: SpanKind::QuotedString,
                });
                if phrase.trim().is_empty() {
                    AtomResult::Skip
                } else {
                    AtomResult::FreeText(format!("\"{phrase}\""))
                }
            }
            LexTokenKind::Word(raw_word) => {
                let (negated, body, body_start) = if let Some(rest) = raw_word.strip_prefix('-')
                    && !rest.is_empty()
                {
                    self.out.spans.push(HighlightSpan {
                        start: tok.start,
                        end: tok.start + 1,
                        kind: SpanKind::Negation,
                    });
                    (true, rest, tok.start + 1)
                } else {
                    (false, raw_word.as_str(), tok.start)
                };

                // Check for structured `field:value` or `field>value` syntax.
                if let Some((field_raw, op_str, val_raw)) = split_field_expression(body) {
                    let field_name = unquote(field_raw);
                    let field_end = body_start + field_raw.len();
                    let val_start = field_end + op_str.len();
                    let mut val_end = tok.end;

                    // Only look ahead for multi-word relative dates when the target field is a
                    // Date / DateTime / system timestamp column (avoid stealing tokens on Text!).
                    let is_date_field = self.is_date_target(field_name);
                    let mut effective_val = val_raw.to_owned();
                    let combined_criterion = if op_str == ":" {
                        if is_date_field {
                            let unq = unquote(val_raw);
                            let (cmp_pfx, word_head) = match parse_cmp_prefix(unq) {
                                Some((op, r)) => (cmp_prefix_str(op), unquote(r)),
                                None => ("", unq),
                            };
                            if let Some((multi_text, consumed, new_end)) =
                                self.try_consume_multiword_date(word_head)
                            {
                                self.pos += consumed;
                                val_end = new_end;
                                effective_val = format!("{cmp_pfx}{multi_text}");
                            }
                        }
                        effective_val
                    } else {
                        if is_date_field
                            && let Some((multi_text, consumed, new_end)) =
                                self.try_consume_multiword_date(unquote(val_raw))
                        {
                            self.pos += consumed;
                            val_end = new_end;
                            effective_val = multi_text;
                        }
                        format!("{op_str}{effective_val}")
                    };

                    if let Some(expr) = self.compile_structured_term(
                        field_name,
                        &combined_criterion,
                        body_start,
                        field_end,
                        val_start,
                        val_end,
                    ) {
                        return if negated {
                            AtomResult::Expr(FilterExpr::Not(Box::new(expr)))
                        } else {
                            AtomResult::Expr(expr)
                        };
                    }
                    return AtomResult::Skip;
                }

                // Standalone free-text word (possibly negated `-word` or negated phrase `-"a b"`).
                let is_quoted_phrase =
                    body.len() >= 2 && body.starts_with('"') && body.ends_with('"');
                self.out.spans.push(HighlightSpan {
                    start: body_start,
                    end: tok.end,
                    kind: if is_quoted_phrase {
                        SpanKind::QuotedString
                    } else {
                        SpanKind::FreeText
                    },
                });
                let cleaned = unquote(body);
                if cleaned.trim().is_empty() {
                    AtomResult::Skip
                } else {
                    let fts_text = if is_quoted_phrase {
                        body.to_owned()
                    } else {
                        cleaned.to_owned()
                    };
                    if encode_fts_match(&fts_text, None).is_none() {
                        AtomResult::Skip
                    } else if negated {
                        AtomResult::Expr(FilterExpr::Not(Box::new(FilterExpr::Predicate(
                            Predicate::FullTextMatch {
                                query: fts_text,
                                columns: None,
                            },
                        ))))
                    } else {
                        AtomResult::FreeText(fts_text)
                    }
                }
            }
            LexTokenKind::LParen | LexTokenKind::RParen => AtomResult::Skip,
        }
    }

    fn is_date_target(&self, field_name: &str) -> bool {
        let fl = field_name.to_lowercase();
        if matches!(
            fl.as_str(),
            "created"
                | "created_at"
                | "erstellt"
                | "updated"
                | "updated_at"
                | "geändert"
                | "geaendert"
        ) {
            return true;
        }
        self.cols
            .iter()
            .copied()
            .find(|c| c.api_name.as_str().eq_ignore_ascii_case(field_name))
            .or_else(|| {
                self.cols
                    .iter()
                    .copied()
                    .find(|c| c.display_name.as_str().to_lowercase() == fl)
            })
            .is_some_and(|c| matches!(c.field_type, FieldType::Date | FieldType::DateTime))
    }

    /// Consumes 1 or 2 trailing word tokens when they form a known multi-word relative date
    /// (`this week`, `diese woche`, `next 7 days`, `nächste 7 tage`, `in 3 weeks`, `in 2 monaten`).
    fn try_consume_multiword_date(&self, first_word: &str) -> Option<(String, usize, usize)> {
        let lower = first_word.to_lowercase();
        let next1 = self.tokens.get(self.pos);
        let next2 = self.tokens.get(self.pos + 1);

        // Try 3-word phrases first: `next 7 days`, `last 14 days`, `nächste 7 tage`, `in 3 wochen`.
        if let (Some(t1), Some(t2)) = (next1, next2)
            && let (LexTokenKind::Word(w1), LexTokenKind::Word(w2)) = (&t1.kind, &t2.kind)
        {
            let cand3 = format!("{lower} {} {}", w1.to_lowercase(), w2.to_lowercase());
            if parse_relative_date_phrase(&cand3, self.ctx).is_some() {
                let raw_slice = &self.input[t1.start..t2.end];
                let _ = raw_slice;
                return Some((format!("{first_word} {w1} {w2}"), 2, t2.end));
            }
        }

        // Try 2-word phrases: `this week`, `diese woche`, `next monday`, `nächster montag`.
        if let Some(t1) = next1
            && let LexTokenKind::Word(w1) = &t1.kind
        {
            let cand2 = format!("{lower} {}", w1.to_lowercase());
            if parse_relative_date_phrase(&cand2, self.ctx).is_some() {
                return Some((format!("{first_word} {w1}"), 1, t1.end));
            }
        }

        None
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_lines)]
    fn compile_structured_term(
        &mut self,
        field_name: &str,
        criterion: &str,
        field_start: usize,
        field_end: usize,
        val_start: usize,
        val_end: usize,
    ) -> Option<FilterExpr> {
        let fl = field_name.to_lowercase();

        // 1. Meta-predicates (`has:issue`, `hat:problem`, `has:quarantine`, `has:warning`).
        if fl == "has" || fl == "hat" {
            let vl = criterion.trim().to_lowercase();
            let pred = match vl.as_str() {
                "issue" | "issues" | "problem" | "probleme" => Some(Predicate::HasIssue {
                    column: None,
                    severity: None,
                    issue_kind: None,
                }),
                "quarantine" | "quarantäne" | "quarantaene" => Some(Predicate::HasIssue {
                    column: None,
                    severity: Some(IssueSeverity::Quarantine),
                    issue_kind: None,
                }),
                "warning" | "warnings" | "warnung" | "warnungen" => Some(Predicate::HasIssue {
                    column: None,
                    severity: Some(IssueSeverity::Warning),
                    issue_kind: None,
                }),
                _ => None,
            };
            if let Some(p) = pred {
                self.out.spans.push(HighlightSpan {
                    start: field_start,
                    end: val_end,
                    kind: SpanKind::MetaPredicate,
                });
                return Some(FilterExpr::Predicate(p));
            }
        }

        // 2. System timestamp fields (`created` / `erstellt`, `updated` / `geändert`).
        let sys_col = match fl.as_str() {
            "created" | "created_at" | "erstellt" => Some(SystemColumn::CreatedAt),
            "updated" | "updated_at" | "geändert" | "geaendert" => Some(SystemColumn::UpdatedAt),
            _ => None,
        };
        if let Some(sys) = sys_col {
            self.out.spans.push(HighlightSpan {
                start: field_start,
                end: field_end,
                kind: SpanKind::FieldName,
            });
            if let Some(expr) = parse_date_criterion(
                ColumnRef::System(sys),
                FieldType::DateTime,
                criterion,
                val_start,
                val_end,
                self.ctx,
                &mut self.out.resolved_chips,
                &mut self.out.hints,
            ) {
                self.out.spans.push(HighlightSpan {
                    start: val_start,
                    end: val_end,
                    kind: SpanKind::Value,
                });
                return Some(expr);
            }
            self.out.spans.push(HighlightSpan {
                start: val_start,
                end: val_end,
                kind: SpanKind::Invalid,
            });
            return None;
        }

        // 3. Match user column by exact `api_name`, then Unicode case-insensitive `display_name`.
        let matched_col = self
            .cols
            .iter()
            .copied()
            .find(|c| c.api_name.as_str().eq_ignore_ascii_case(field_name))
            .or_else(|| {
                self.cols
                    .iter()
                    .copied()
                    .find(|c| c.display_name.as_str().to_lowercase() == fl)
            });

        let Some(col) = matched_col else {
            self.out.spans.push(HighlightSpan {
                start: field_start,
                end: val_end,
                kind: SpanKind::Invalid,
            });
            self.out.hints.push(ParseHint::UnknownField {
                start: field_start,
                end: field_end,
                name: field_name.to_owned(),
            });
            return None;
        };

        self.out.spans.push(HighlightSpan {
            start: field_start,
            end: field_end,
            kind: SpanKind::FieldName,
        });

        let expr = parse_field_criterion(
            col,
            criterion,
            val_start,
            val_end,
            self.ctx,
            &mut self.out.resolved_chips,
            &mut self.out.hints,
        );
        self.out.spans.push(HighlightSpan {
            start: val_start,
            end: val_end,
            kind: if expr.is_some() {
                SpanKind::Value
            } else {
                SpanKind::Invalid
            },
        });
        expr
    }
}

enum AtomResult {
    Expr(FilterExpr),
    FreeText(String),
    Skip,
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(s)
}

/// Splits `field:val` or `field>=val` into `(field, op, val)` respecting quoted field names.
fn split_field_expression(s: &str) -> Option<(&str, &str, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    if bytes.first() == Some(&b'"') {
        i = 1;
        while i < bytes.len() && bytes[i] != b'"' {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        i += 1; // past closing quote
    } else {
        while i < bytes.len() && !matches!(bytes[i], b':' | b'>' | b'<' | b'!' | b'=') {
            i += 1;
        }
    }
    if i == 0 || i >= bytes.len() {
        return None;
    }
    let field = &s[..i];
    let rest = &s[i..];
    for op in [":", ">=", "<=", "!=", "==", ">", "<", "="] {
        if let Some(val) = rest.strip_prefix(op) {
            return Some((field, op, val));
        }
    }
    None
}

/// Parses a single field criterion expression (`>500`, `10..50`, `heute`, `!`, `*`, `open`).
#[allow(clippy::too_many_lines)]
fn parse_field_criterion(
    col: &ColumnDef,
    raw: &str,
    val_start: usize,
    val_end: usize,
    ctx: &QueryContext,
    chips: &mut Vec<ResolvedChip>,
    hints: &mut Vec<ParseHint>,
) -> Option<FilterExpr> {
    let trimmed = raw.trim();
    let lower = trimmed.to_lowercase();

    // Universal empty / non-empty shorthands.
    if matches!(lower.as_str(), "!" | "empty" | "leer" | "null") {
        return Some(FilterExpr::Predicate(Predicate::IsEmpty {
            column: ColumnRef::User(col.id),
        }));
    }
    if matches!(lower.as_str(), "*" | "any" | "not_empty" | "nicht_leer") {
        return Some(FilterExpr::Predicate(Predicate::IsNotEmpty {
            column: ColumnRef::User(col.id),
        }));
    }

    match col.field_type {
        FieldType::Text => {
            if let Some(eq) = trimmed
                .strip_prefix("==")
                .or_else(|| trimmed.strip_prefix('='))
            {
                Some(FilterExpr::Predicate(Predicate::TextEq {
                    column: col.id,
                    value: unquote(eq).to_owned(),
                    case_sensitive: false,
                }))
            } else if let Some(neq) = trimmed.strip_prefix("!=") {
                Some(FilterExpr::Not(Box::new(FilterExpr::Predicate(
                    Predicate::TextEq {
                        column: col.id,
                        value: unquote(neq).to_owned(),
                        case_sensitive: false,
                    },
                ))))
            } else if let Some(mid) = trimmed.strip_prefix('*').and_then(|s| s.strip_suffix('*'))
                && !mid.is_empty()
            {
                Some(FilterExpr::Predicate(Predicate::TextContains {
                    column: col.id,
                    value: unquote(mid).to_owned(),
                    case_sensitive: false,
                }))
            } else if let Some(prefix) = trimmed.strip_suffix('*')
                && !prefix.is_empty()
            {
                Some(FilterExpr::Predicate(Predicate::TextStartsWith {
                    column: col.id,
                    value: unquote(prefix).to_owned(),
                    case_sensitive: false,
                }))
            } else if let Some(suffix) = trimmed.strip_prefix('*')
                && !suffix.is_empty()
            {
                Some(FilterExpr::Predicate(Predicate::TextEndsWith {
                    column: col.id,
                    value: unquote(suffix).to_owned(),
                    case_sensitive: false,
                }))
            } else {
                Some(FilterExpr::Predicate(Predicate::TextContains {
                    column: col.id,
                    value: unquote(trimmed).to_owned(),
                    case_sensitive: false,
                }))
            }
        }
        FieldType::Integer | FieldType::Duration => {
            parse_numeric_criterion(col, trimmed, val_start, val_end, ctx, hints, |s, loc| {
                parse_locale_i64(s, loc).map(FilterValue::Integer)
            })
        }
        FieldType::Decimal => {
            parse_numeric_criterion(col, trimmed, val_start, val_end, ctx, hints, |s, loc| {
                parse_locale_decimal(s, loc).map(FilterValue::Decimal)
            })
        }
        FieldType::Float => {
            parse_numeric_criterion(col, trimmed, val_start, val_end, ctx, hints, |s, loc| {
                parse_locale_f64(s, loc).map(FilterValue::Float)
            })
        }
        FieldType::Boolean => {
            let (negate, inner) = strip_eq_ne_prefix(trimmed);
            let inner_l = unquote(inner).trim().to_lowercase();
            let parsed = match inner_l.as_str() {
                "true" | "1" | "yes" | "ja" | "wahr" => Some(true),
                "false" | "0" | "no" | "nein" | "falsch" => Some(false),
                _ => None,
            };
            if let Some(b) = parsed {
                let pred = FilterExpr::Predicate(Predicate::BoolIs {
                    column: col.id,
                    value: b,
                });
                Some(if negate {
                    FilterExpr::Not(Box::new(pred))
                } else {
                    pred
                })
            } else {
                hints.push(ParseHint::InvalidValueForType {
                    start: val_start,
                    end: val_end,
                    expected: "boolean".to_owned(),
                    raw: trimmed.to_owned(),
                });
                None
            }
        }
        FieldType::Date | FieldType::DateTime => parse_date_criterion(
            ColumnRef::User(col.id),
            col.field_type,
            trimmed,
            val_start,
            val_end,
            ctx,
            chips,
            hints,
        ),
        FieldType::SingleSelect | FieldType::MultiSelect => {
            let (negate, inner) = strip_eq_ne_prefix(trimmed);
            let opt_id = resolve_select_option(col, unquote(inner), val_start, val_end, hints)?;
            chips.push(ResolvedChip {
                start: val_start,
                end: val_end,
                label: col.display_name.as_str().to_owned(),
                canonical_value: opt_id.clone(),
            });
            let pred = if col.field_type == FieldType::SingleSelect {
                FilterExpr::Predicate(Predicate::SelectEq {
                    column: col.id,
                    option_id: opt_id,
                })
            } else {
                FilterExpr::Predicate(Predicate::MultiSelectHasAny {
                    column: col.id,
                    option_ids: vec![opt_id],
                })
            };
            Some(if negate {
                FilterExpr::Not(Box::new(pred))
            } else {
                pred
            })
        }
        FieldType::Attachment => {
            if let Some((op, num_raw)) = parse_cmp_prefix(trimmed)
                && let Ok(cnt) = unquote(num_raw.trim()).parse::<u32>()
            {
                return Some(FilterExpr::Predicate(Predicate::AttachmentCount {
                    column: col.id,
                    op,
                    count: cnt,
                }));
            }
            if let Ok(hash) = unquote(trimmed).parse::<skra_model::BlobHash>() {
                return Some(FilterExpr::Predicate(Predicate::AttachmentContainsBlob {
                    column: col.id,
                    hash,
                }));
            }
            hints.push(ParseHint::InvalidValueForType {
                start: val_start,
                end: val_end,
                expected: "attachment".to_owned(),
                raw: trimmed.to_owned(),
            });
            None
        }
        _ => {
            hints.push(ParseHint::InvalidValueForType {
                start: val_start,
                end: val_end,
                expected: col.field_type.as_tag().to_owned(),
                raw: trimmed.to_owned(),
            });
            None
        }
    }
}

fn parse_numeric_criterion<F>(
    col: &ColumnDef,
    trimmed: &str,
    val_start: usize,
    val_end: usize,
    ctx: &QueryContext,
    hints: &mut Vec<ParseHint>,
    parse_val: F,
) -> Option<FilterExpr>
where
    F: Fn(&str, Locale) -> Option<FilterValue>,
{
    // Range `lo..hi` (e.g. `10..50`, `10,50..20,00`).
    if let Some((lo_s, hi_s)) = trimmed.split_once("..") {
        let lo = if lo_s.trim().is_empty() {
            None
        } else {
            Some(parse_val(lo_s.trim(), ctx.locale))
        };
        let hi = if hi_s.trim().is_empty() {
            None
        } else {
            Some(parse_val(hi_s.trim(), ctx.locale))
        };
        match (lo, hi) {
            (Some(Some(l)), Some(Some(h))) => {
                return Some(FilterExpr::Predicate(Predicate::Between {
                    column: ColumnRef::User(col.id),
                    low: l,
                    high: h,
                    inclusive_low: true,
                    inclusive_high: true,
                }));
            }
            (Some(Some(l)), None) => {
                return Some(FilterExpr::Predicate(Predicate::Compare {
                    column: ColumnRef::User(col.id),
                    op: CmpOp::Gte,
                    value: l,
                }));
            }
            (None, Some(Some(h))) => {
                return Some(FilterExpr::Predicate(Predicate::Compare {
                    column: ColumnRef::User(col.id),
                    op: CmpOp::Lte,
                    value: h,
                }));
            }
            _ => {
                hints.push(ParseHint::InvalidValueForType {
                    start: val_start,
                    end: val_end,
                    expected: col.field_type.as_tag().to_owned(),
                    raw: trimmed.to_owned(),
                });
                return None;
            }
        }
    }

    let (op, num_str) = parse_cmp_prefix(trimmed).unwrap_or((CmpOp::Eq, trimmed));
    if let Some(val) = parse_val(unquote(num_str.trim()).trim(), ctx.locale) {
        Some(FilterExpr::Predicate(Predicate::Compare {
            column: ColumnRef::User(col.id),
            op,
            value: val,
        }))
    } else {
        hints.push(ParseHint::InvalidValueForType {
            start: val_start,
            end: val_end,
            expected: col.field_type.as_tag().to_owned(),
            raw: trimmed.to_owned(),
        });
        None
    }
}

fn split_date_range(trimmed: &str) -> Option<(&str, &str)> {
    // Handle German `DD.MM...DD.MM.` where the left short date ends with `.` before `..`.
    if let Some(idx) = trimmed.find("...") {
        return Some((&trimmed[..=idx], &trimmed[idx + 3..]));
    }
    trimmed.split_once("..")
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn parse_date_criterion(
    col_ref: ColumnRef,
    field_type: FieldType,
    trimmed: &str,
    val_start: usize,
    val_end: usize,
    ctx: &QueryContext,
    chips: &mut Vec<ResolvedChip>,
    hints: &mut Vec<ParseHint>,
) -> Option<FilterExpr> {
    let trimmed = unquote(trimmed).trim();

    // Date range `start..end` (e.g., `heute..+7d`, `2026-01-01..2026-12-31`, `01.03...31.03.`).
    if let Some((lo_s, hi_s)) = split_date_range(trimmed) {
        let lo = if lo_s.trim().is_empty() {
            None
        } else {
            Some(parse_single_date_expr(unquote(lo_s.trim()), ctx).map(|(s, _)| s))
        };
        let hi = if hi_s.trim().is_empty() {
            None
        } else {
            Some(parse_single_date_expr(unquote(hi_s.trim()), ctx).map(|(_, e)| e))
        };
        match (lo, hi) {
            (Some(Some(s)), Some(Some(e))) if s <= e => {
                chips.push(ResolvedChip {
                    start: val_start,
                    end: val_end,
                    label: "date".to_owned(),
                    canonical_value: format!("{s}..{e}"),
                });
                return Some(FilterExpr::Predicate(Predicate::RelativeDate {
                    column: col_ref,
                    range: RelativeDateSpec::DateRange { start: s, end: e },
                }));
            }
            (Some(Some(s)), None) => {
                return Some(date_cmp_expr(col_ref, field_type, CmpOp::Gte, s, ctx));
            }
            (None, Some(Some(e))) => {
                return Some(date_cmp_expr(col_ref, field_type, CmpOp::Lte, e, ctx));
            }
            _ => {
                hints.push(ParseHint::InvalidValueForType {
                    start: val_start,
                    end: val_end,
                    expected: field_type.as_tag().to_owned(),
                    raw: trimmed.to_owned(),
                });
                return None;
            }
        }
    }

    // Comparison operator (`<heute`, `>=2026-01-01`, `>="diese woche"`, `!=this week`).
    if let Some((op, rest)) = parse_cmp_prefix(trimmed) {
        let inner = unquote(rest.trim()).trim();
        if let Some((start, end)) = parse_single_date_expr(inner, ctx) {
            if start != end && matches!(op, CmpOp::Eq | CmpOp::Ne) {
                chips.push(ResolvedChip {
                    start: val_start,
                    end: val_end,
                    label: "date".to_owned(),
                    canonical_value: format!("{start}..{end}"),
                });
                let range_pred = FilterExpr::Predicate(Predicate::RelativeDate {
                    column: col_ref,
                    range: RelativeDateSpec::DateRange { start, end },
                });
                return Some(if op == CmpOp::Ne {
                    FilterExpr::Not(Box::new(range_pred))
                } else {
                    range_pred
                });
            }
            let boundary = match op {
                CmpOp::Gt | CmpOp::Lte => end,
                _ => start,
            };
            chips.push(ResolvedChip {
                start: val_start,
                end: val_end,
                label: "date".to_owned(),
                canonical_value: format!("{op:?} {boundary}"),
            });
            return Some(date_cmp_expr(col_ref, field_type, op, boundary, ctx));
        }
        hints.push(ParseHint::InvalidValueForType {
            start: val_start,
            end: val_end,
            expected: field_type.as_tag().to_owned(),
            raw: trimmed.to_owned(),
        });
        return None;
    }

    // Direct date or relative phrase (`heute`, `diese woche`, `next 7 days`, `29.12.2026`).
    if let Some(spec) = parse_relative_date_phrase(&trimmed.to_lowercase(), ctx) {
        let Ok((s, e)) = resolve_date_range(spec, ctx) else {
            hints.push(ParseHint::InvalidValueForType {
                start: val_start,
                end: val_end,
                expected: field_type.as_tag().to_owned(),
                raw: trimmed.to_owned(),
            });
            return None;
        };
        chips.push(ResolvedChip {
            start: val_start,
            end: val_end,
            label: "date".to_owned(),
            canonical_value: if s == e {
                s.to_string()
            } else {
                format!("{s}..{e}")
            },
        });
        return Some(FilterExpr::Predicate(Predicate::RelativeDate {
            column: col_ref,
            range: spec,
        }));
    }

    if let Some((s, e)) = parse_single_date_expr(trimmed, ctx) {
        chips.push(ResolvedChip {
            start: val_start,
            end: val_end,
            label: "date".to_owned(),
            canonical_value: if s == e {
                s.to_string()
            } else {
                format!("{s}..{e}")
            },
        });
        return Some(FilterExpr::Predicate(Predicate::RelativeDate {
            column: col_ref,
            range: RelativeDateSpec::DateRange { start: s, end: e },
        }));
    }

    hints.push(ParseHint::InvalidValueForType {
        start: val_start,
        end: val_end,
        expected: field_type.as_tag().to_owned(),
        raw: trimmed.to_owned(),
    });
    None
}

fn date_cmp_expr(
    col_ref: ColumnRef,
    field_type: FieldType,
    op: CmpOp,
    date: IsoDate,
    ctx: &QueryContext,
) -> FilterExpr {
    if field_type == FieldType::Date {
        FilterExpr::Predicate(Predicate::Compare {
            column: col_ref,
            op,
            value: FilterValue::Date(date),
        })
    } else {
        // DateTime / system timestamps: map day boundary cleanly into UTC ms.
        let (eff_op, ms) = match op {
            CmpOp::Lt => (CmpOp::Lt, date.to_utc_day_start_ms(ctx.utc_offset_minutes)),
            CmpOp::Lte => (
                CmpOp::Lt,
                date.to_utc_day_end_exclusive_ms(ctx.utc_offset_minutes),
            ),
            CmpOp::Gt => (
                CmpOp::Gte,
                date.to_utc_day_end_exclusive_ms(ctx.utc_offset_minutes),
            ),
            CmpOp::Gte => (CmpOp::Gte, date.to_utc_day_start_ms(ctx.utc_offset_minutes)),
            CmpOp::Eq => {
                return FilterExpr::Predicate(Predicate::RelativeDate {
                    column: col_ref,
                    range: RelativeDateSpec::ExactDate { date },
                });
            }
            CmpOp::Ne => {
                return FilterExpr::Not(Box::new(FilterExpr::Predicate(Predicate::RelativeDate {
                    column: col_ref,
                    range: RelativeDateSpec::ExactDate { date },
                })));
            }
        };
        FilterExpr::Predicate(Predicate::Compare {
            column: col_ref,
            op: eff_op,
            value: FilterValue::DateTime(ms),
        })
    }
}

fn strip_eq_ne_prefix(s: &str) -> (bool, &str) {
    if let Some(rest) = s.strip_prefix("!=") {
        (true, rest)
    } else if let Some(rest) = s.strip_prefix("==").or_else(|| s.strip_prefix('=')) {
        (false, rest)
    } else {
        (false, s)
    }
}

const fn cmp_prefix_str(op: CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "=",
        CmpOp::Ne => "!=",
        CmpOp::Lt => "<",
        CmpOp::Lte => "<=",
        CmpOp::Gt => ">",
        CmpOp::Gte => ">=",
    }
}

fn parse_cmp_prefix(s: &str) -> Option<(CmpOp, &str)> {
    for (prefix, op) in [
        (">=", CmpOp::Gte),
        ("<=", CmpOp::Lte),
        ("!=", CmpOp::Ne),
        ("==", CmpOp::Eq),
        (">", CmpOp::Gt),
        ("<", CmpOp::Lt),
        ("=", CmpOp::Eq),
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return Some((op, rest));
        }
    }
    None
}

fn parse_single_date_expr(raw: &str, ctx: &QueryContext) -> Option<(IsoDate, IsoDate)> {
    let lower = raw.trim().to_lowercase();
    if let Some(spec) = parse_relative_date_phrase(&lower, ctx) {
        return resolve_date_range(spec, ctx).ok();
    }
    // Offset syntax: `today+7d`, `heute+7t`, `heute-2w`, `+7d`, `-1m`.
    if let Some(d) = parse_offset_date(&lower, ctx.local_today) {
        return Some((d, d));
    }
    // Explicit calendar date: ISO `YYYY-MM-DD`, DE `DD.MM.YYYY` / `DD.MM.`, EN `MM/DD/YYYY` / `MM/DD`.
    if let Ok(d) = raw.trim().parse::<IsoDate>() {
        return Some((d, d));
    }
    if let Some(d) = parse_locale_calendar_date(raw.trim(), ctx) {
        return Some((d, d));
    }
    None
}

/// Parses known EN/DE relative date phrases (`today`, `heute`, `diese woche`, `next 7 days`,
/// `in 3 wochen`, `nächster montag`, `next friday`, etc.).
fn parse_relative_date_phrase(lower: &str, ctx: &QueryContext) -> Option<RelativeDateSpec> {
    match lower {
        "today" | "heute" => return Some(RelativeDateSpec::Today),
        "yesterday" | "gestern" => return Some(RelativeDateSpec::Yesterday),
        "tomorrow" | "morgen" => return Some(RelativeDateSpec::Tomorrow),
        "this week" | "diese woche" => return Some(RelativeDateSpec::ThisWeek),
        "next week" | "nächste woche" | "naechste woche" => {
            return Some(RelativeDateSpec::NextWeek);
        }
        "last week" | "letzte woche" => return Some(RelativeDateSpec::LastWeek),
        "this month" | "dieser monat" | "diesen monat" => {
            return Some(RelativeDateSpec::ThisMonth);
        }
        "next month" | "nächster monat" | "naechster monat" | "nächsten monat" => {
            return Some(RelativeDateSpec::NextMonth);
        }
        "last month" | "letzter monat" | "letzten monat" => {
            return Some(RelativeDateSpec::LastMonth);
        }
        "this year" | "dieses jahr" => return Some(RelativeDateSpec::ThisYear),
        "next year" | "nächstes jahr" | "naechstes jahr" => {
            return Some(RelativeDateSpec::NextYear);
        }
        "last year" | "letztes jahr" => return Some(RelativeDateSpec::LastYear),
        _ => {}
    }

    let parts: Vec<&str> = lower.split_whitespace().collect();
    if parts.len() == 3 {
        let count: u32 = parts[1].parse().ok()?;
        let is_next = matches!(parts[0], "next" | "nächste" | "naechste" | "nächsten");
        let is_last = matches!(parts[0], "last" | "letzte" | "letzten");
        let is_in = parts[0] == "in";

        if (is_next || is_last) && matches!(parts[2], "day" | "days" | "tag" | "tage" | "tagen") {
            return Some(if is_next {
                RelativeDateSpec::NextDays { days: count }
            } else {
                RelativeDateSpec::LastDays { days: count }
            });
        }
        if is_in {
            let n = i32::try_from(count).ok()?;
            let date = match parts[2] {
                "day" | "days" | "tag" | "tage" | "tagen" => ctx.local_today.add_days(n).ok()?,
                "week" | "weeks" | "woche" | "wochen" => {
                    ctx.local_today.add_days(n.checked_mul(7)?).ok()?
                }
                "month" | "months" | "monat" | "monate" | "monaten" => {
                    ctx.local_today.add_months(n).ok()?
                }
                _ => return None,
            };
            return Some(RelativeDateSpec::ExactDate { date });
        }
    }

    // `next monday` / `nächster montag` / `next fri`.
    if parts.len() == 2 && matches!(parts[0], "next" | "nächster" | "naechster" | "nächsten") {
        let target_wd = parse_weekday(parts[1])?;
        let cur = ctx.local_today.weekday().num_days_from_monday();
        let tgt = target_wd.num_days_from_monday();
        let mut delta = (tgt - cur).rem_euclid(7);
        if delta == 0 {
            delta = 7;
        }
        let date = ctx.local_today.add_days(delta).ok()?;
        return Some(RelativeDateSpec::ExactDate { date });
    }

    None
}

fn parse_weekday(word: &str) -> Option<Weekday> {
    match word {
        "mon" | "monday" | "mo" | "montag" => Some(Weekday::Mon),
        "tue" | "tuesday" | "di" | "dienstag" => Some(Weekday::Tue),
        "wed" | "wednesday" | "mi" | "mittwoch" => Some(Weekday::Wed),
        "thu" | "thursday" | "do" | "donnerstag" => Some(Weekday::Thu),
        "fri" | "friday" | "fr" | "freitag" => Some(Weekday::Fri),
        "sat" | "saturday" | "sa" | "samstag" => Some(Weekday::Sat),
        "sun" | "sunday" | "so" | "sonntag" => Some(Weekday::Sun),
        _ => None,
    }
}

fn parse_offset_date(lower: &str, today: IsoDate) -> Option<IsoDate> {
    let rest = lower
        .strip_prefix("today")
        .or_else(|| lower.strip_prefix("heute"))
        .unwrap_or(lower);
    let (sign, body) = if let Some(r) = rest.strip_prefix('+') {
        (1i32, r)
    } else {
        let r = rest.strip_prefix('-')?;
        (-1i32, r)
    };
    if body.len() < 2 {
        return None;
    }
    let unit = body.chars().last()?;
    let num_str = &body[..body.len() - unit.len_utf8()];
    let count: i32 = num_str.parse().ok()?;
    let delta = sign.checked_mul(count)?;
    match unit {
        'd' | 't' => today.add_days(delta).ok(),
        'w' => today.add_days(delta.checked_mul(7)?).ok(),
        'm' => today.add_months(delta).ok(),
        'y' | 'j' => today.add_months(delta.checked_mul(12)?).ok(),
        _ => None,
    }
}

fn parse_locale_calendar_date(s: &str, ctx: &QueryContext) -> Option<IsoDate> {
    // German `DD.MM.YYYY` or `DD.MM.`
    if s.contains('.') {
        let trimmed = s.trim_end_matches('.');
        let parts: Vec<&str> = trimmed.split('.').collect();
        match parts.as_slice() {
            [d, m, y] => {
                if y.len() != 4 {
                    return None;
                }
                let day: u8 = d.parse().ok()?;
                let month: u8 = m.parse().ok()?;
                let year: i32 = y.parse().ok()?;
                return IsoDate::new(year, month, day).ok();
            }
            [d, m] => {
                let day: u8 = d.parse().ok()?;
                let month: u8 = m.parse().ok()?;
                return IsoDate::new(ctx.local_today.year(), month, day).ok();
            }
            _ => return None,
        }
    }
    // English `MM/DD/YYYY` or `MM/DD`
    if s.contains('/') {
        let parts: Vec<&str> = s.split('/').collect();
        match parts.as_slice() {
            [m, d, y] => {
                if y.len() != 4 {
                    return None;
                }
                let month: u8 = m.parse().ok()?;
                let day: u8 = d.parse().ok()?;
                let year: i32 = y.parse().ok()?;
                return IsoDate::new(year, month, day).ok();
            }
            [m, d] => {
                let month: u8 = m.parse().ok()?;
                let day: u8 = d.parse().ok()?;
                return IsoDate::new(ctx.local_today.year(), month, day).ok();
            }
            _ => return None,
        }
    }
    None
}

fn is_strict_grouped_int(unsigned: &str, sep: char) -> bool {
    let mut parts = unsigned.split(sep);
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty() || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_digit()) {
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

fn parse_locale_i64(s: &str, locale: Locale) -> Option<i64> {
    let sep = match locale {
        Locale::De => '.',
        Locale::En => ',',
    };
    let (sign, rest) = match s.as_bytes().first() {
        Some(b'-') => ("-", &s[1..]),
        Some(b'+') => ("", &s[1..]),
        _ => ("", s),
    };
    if rest.contains(sep) {
        if !is_strict_grouped_int(rest, sep) {
            return None;
        }
        let stripped: String = rest.chars().filter(|&c| c != sep).collect();
        return format!("{sign}{stripped}").parse::<i64>().ok();
    }
    s.parse::<i64>().ok()
}

fn parse_locale_decimal(s: &str, locale: Locale) -> Option<Decimal> {
    let normalized = normalize_locale_number(s, locale)?;
    normalized.parse::<Decimal>().ok()
}

fn parse_locale_f64(s: &str, locale: Locale) -> Option<f64> {
    let normalized = normalize_locale_number(s, locale)?;
    normalized.parse::<f64>().ok().filter(|f| f.is_finite())
}

fn normalize_locale_number(s: &str, locale: Locale) -> Option<String> {
    let (sign, rest) = match s.as_bytes().first() {
        Some(b'-') => ("-", &s[1..]),
        Some(b'+') => ("", &s[1..]),
        _ => ("", s),
    };
    if rest.is_empty() {
        return None;
    }
    match locale {
        Locale::De => {
            if let Some((int_part, frac_part)) = rest.split_once(',') {
                if frac_part.contains(',') || frac_part.contains('.') {
                    return None;
                }
                let clean_int = if int_part.contains('.') {
                    if !is_strict_grouped_int(int_part, '.') {
                        return None;
                    }
                    int_part.replace('.', "")
                } else {
                    int_part.to_owned()
                };
                Some(format!("{sign}{clean_int}.{frac_part}"))
            } else if rest.contains('.') {
                // German thousands-grouped integer (`1.200`, `1.200.000`) -> strip `.`!
                if is_strict_grouped_int(rest, '.') {
                    Some(format!("{sign}{}", rest.replace('.', "")))
                } else if rest.matches('.').count() == 1 {
                    // Canonical decimal input like `12.50` remains accepted in DE.
                    Some(format!("{sign}{rest}"))
                } else {
                    None
                }
            } else {
                Some(format!("{sign}{rest}"))
            }
        }
        Locale::En => {
            let (int_part, frac_part) = match rest.split_once('.') {
                Some((i, f)) => {
                    if f.contains('.') || f.contains(',') {
                        return None;
                    }
                    (i, Some(f))
                }
                None => (rest, None),
            };
            let clean_int = if int_part.contains(',') {
                if !is_strict_grouped_int(int_part, ',') {
                    return None;
                }
                int_part.replace(',', "")
            } else {
                int_part.to_owned()
            };
            match frac_part {
                Some(f) => Some(format!("{sign}{clean_int}.{f}")),
                None => Some(format!("{sign}{clean_int}")),
            }
        }
    }
}

fn resolve_select_option(
    col: &ColumnDef,
    raw: &str,
    val_start: usize,
    val_end: usize,
    hints: &mut Vec<ParseHint>,
) -> Option<String> {
    // 1. Exact option ID match.
    if let Some(opt) = col.type_config.select_options.iter().find(|o| o.id == raw) {
        return Some(opt.id.clone());
    }
    // 2. Unambiguous Unicode case-insensitive label match.
    let raw_lower = raw.to_lowercase();
    let matches: Vec<&str> = col
        .type_config
        .select_options
        .iter()
        .filter(|o| o.label.to_lowercase() == raw_lower)
        .map(|o| o.id.as_str())
        .collect();
    match matches.len() {
        1 => Some(matches[0].to_owned()),
        0 => {
            hints.push(ParseHint::InvalidValueForType {
                start: val_start,
                end: val_end,
                expected: col.field_type.as_tag().to_owned(),
                raw: raw.to_owned(),
            });
            None
        }
        _ => {
            hints.push(ParseHint::AmbiguousSelectOption {
                start: val_start,
                end: val_end,
                raw: raw.to_owned(),
            });
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use skra_model::{
        ApiName, ColumnConstraints, ColumnId, DisplayName, SchemaVersion, SelectOption, TableDef,
        TypeConfig,
    };

    use super::*;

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
