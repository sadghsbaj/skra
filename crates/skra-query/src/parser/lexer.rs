//! UTF-8 safe lexer and depth-bounded recursive-descent parser for Quick-Filter queries.

use skra_model::{
    ColumnDef, ColumnRef, FieldType, FilterExpr, IssueSeverity, Locale, Predicate, QueryContext,
    SystemColumn,
};

use super::criteria::{cmp_prefix_str, parse_cmp_prefix, parse_field_criterion};
use super::dates::{parse_date_criterion, parse_relative_date_phrase};
use super::{HighlightSpan, ParseHint, ParsedQuery, SpanKind};
use crate::compiler::MAX_FILTER_DEPTH;
use crate::fts_query::encode_fts_match;

// --- Lexer ---

#[derive(Clone, Debug)]
pub(super) enum LexTokenKind {
    LParen,
    RParen,
    Word(String),
    Quoted(String),
}

#[derive(Clone, Debug)]
pub(super) struct LexToken {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) kind: LexTokenKind,
}

#[allow(clippy::too_many_lines)]
pub(super) fn lex_tokens(input: &str, hints: &mut Vec<ParseHint>) -> Vec<LexToken> {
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

pub(super) struct QuickParser<'a> {
    pub(super) input: &'a str,
    pub(super) tokens: &'a [LexToken],
    pub(super) pos: usize,
    pub(super) depth: usize,
    pub(super) cols: &'a [&'a ColumnDef],
    pub(super) ctx: &'a QueryContext,
    pub(super) out: &'a mut ParsedQuery,
}

impl QuickParser<'_> {
    pub(super) fn peek(&self) -> Option<&LexToken> {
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

    pub(super) fn parse_or_expr(&mut self) -> Option<FilterExpr> {
        let mut branches = Vec::new();
        if let Some(first) = self.parse_and_expr() {
            branches.push(first);
        }
        while let Some(tok) = self.peek().cloned() {
            if self.is_or_kw(&tok) {
                let missing_lhs = branches.is_empty();
                self.pos += 1;
                let rhs = self.parse_and_expr();
                if missing_lhs || rhs.is_none() {
                    self.out.spans.push(HighlightSpan {
                        start: tok.start,
                        end: tok.end,
                        kind: SpanKind::Invalid,
                    });
                    self.out.hints.push(ParseHint::UnexpectedToken {
                        start: tok.start,
                        end: tok.end,
                        token: self.input[tok.start..tok.end].to_owned(),
                    });
                } else {
                    self.out.spans.push(HighlightSpan {
                        start: tok.start,
                        end: tok.end,
                        kind: SpanKind::BooleanOp,
                    });
                }
                if let Some(r) = rhs {
                    branches.push(r);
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
                let missing_lhs = terms.is_empty() && free_text_terms.is_empty();
                self.pos += 1;
                let missing_rhs = self.peek().is_none_or(|next| {
                    matches!(next.kind, LexTokenKind::RParen)
                        || self.is_or_kw(next)
                        || self.is_and_kw(next)
                });
                if missing_lhs || missing_rhs {
                    self.out.spans.push(HighlightSpan {
                        start: tok.start,
                        end: tok.end,
                        kind: SpanKind::Invalid,
                    });
                    self.out.hints.push(ParseHint::UnexpectedToken {
                        start: tok.start,
                        end: tok.end,
                        token: self.input[tok.start..tok.end].to_owned(),
                    });
                } else {
                    self.out.spans.push(HighlightSpan {
                        start: tok.start,
                        end: tok.end,
                        kind: SpanKind::BooleanOp,
                    });
                }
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
                self.skip_atom_tokens();
                return AtomResult::Skip;
            }
            self.pos += 1;
            let missing_operand = self.peek().is_none_or(|next| {
                matches!(next.kind, LexTokenKind::RParen)
                    || self.is_or_kw(next)
                    || self.is_and_kw(next)
            });
            if missing_operand {
                self.out.spans.push(HighlightSpan {
                    start: tok.start,
                    end: tok.end,
                    kind: SpanKind::Invalid,
                });
                self.out.hints.push(ParseHint::UnexpectedToken {
                    start: tok.start,
                    end: tok.end,
                    token: self.input[tok.start..tok.end].to_owned(),
                });
                return AtomResult::Skip;
            }
            self.out.spans.push(HighlightSpan {
                start: tok.start,
                end: tok.end,
                kind: SpanKind::BooleanOp,
            });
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
                self.out.hints.push(ParseHint::NestingTooDeep {
                    start: tok.start,
                    end: tok.end,
                });
                self.skip_atom_tokens();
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
            } else {
                self.out.spans.push(HighlightSpan {
                    start: tok.start,
                    end: tok.end,
                    kind: SpanKind::Invalid,
                });
                self.out.hints.push(ParseHint::UnexpectedToken {
                    start: tok.start,
                    end: tok.end,
                    token: "(".to_owned(),
                });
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

    /// Skips one logical atom (chained `NOT`s, a balanced `(...)` group, or a single token)
    /// when nesting depth is exceeded so dropped `NOT` operators cannot invert their operand.
    fn skip_atom_tokens(&mut self) {
        while let Some(t) = self.peek() {
            if self.is_not_kw(t) {
                self.out.spans.push(HighlightSpan {
                    start: t.start,
                    end: t.end,
                    kind: SpanKind::Invalid,
                });
                self.pos += 1;
            } else {
                break;
            }
        }
        let Some(tok) = self.peek().cloned() else {
            return;
        };
        if matches!(tok.kind, LexTokenKind::RParen) || self.is_or_kw(&tok) || self.is_and_kw(&tok) {
            return;
        }
        if matches!(tok.kind, LexTokenKind::LParen) {
            let mut paren_depth = 0usize;
            while let Some(t) = self.peek().cloned() {
                self.out.spans.push(HighlightSpan {
                    start: t.start,
                    end: t.end,
                    kind: SpanKind::Invalid,
                });
                self.pos += 1;
                match t.kind {
                    LexTokenKind::LParen => paren_depth += 1,
                    LexTokenKind::RParen => {
                        paren_depth = paren_depth.saturating_sub(1);
                        if paren_depth == 0 {
                            break;
                        }
                    }
                    LexTokenKind::Word(_) | LexTokenKind::Quoted(_) => {}
                }
            }
        } else {
            self.out.spans.push(HighlightSpan {
                start: tok.start,
                end: tok.end,
                kind: SpanKind::Invalid,
            });
            self.pos += 1;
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
            .is_some_and(|c| {
                let eff = if c.field_type == FieldType::Formula {
                    c.type_config
                        .formula
                        .as_ref()
                        .filter(|f| !f.volatile)
                        .map(|f| f.result_type.to_field_type())
                } else {
                    Some(c.field_type)
                };
                matches!(eff, Some(FieldType::Date | FieldType::DateTime))
            })
    }

    /// Consumes 1 or 2 trailing word tokens when they form a known multi-word relative date
    /// (`this week`, `diese woche`, `next 7 days`, `nächste 7 tage`, `in 3 weeks`, `in 2 monaten`).
    fn try_consume_multiword_date(&self, first_word: &str) -> Option<(String, usize, usize)> {
        if first_word.is_empty() {
            return None;
        }
        let lower = first_word.to_lowercase();
        let next1 = self.tokens.get(self.pos);
        let next2 = self.tokens.get(self.pos + 1);

        // Try 3-word phrases first: `next 7 days`, `last 14 days`, `nächste 7 tage`, `in 3 wochen`.
        if let (Some(t1), Some(t2)) = (next1, next2)
            && let (LexTokenKind::Word(w1), LexTokenKind::Word(w2)) = (&t1.kind, &t2.kind)
        {
            let cand3 = format!("{lower} {} {}", w1.to_lowercase(), w2.to_lowercase());
            if parse_relative_date_phrase(&cand3, self.ctx).is_some() {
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

pub(super) fn unquote(s: &str) -> &str {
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
