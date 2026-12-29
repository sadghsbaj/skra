//! Contextual JavaScript lexer classification (regex vs. division, statement vs. expression
//! blocks, strict `for..of` header disambiguation, ES2022 private `#identifiers`, and rejection
//! of unsupported `async` functions and `class` declarations/expressions in synchronous formulas).

use crate::error::FormulaError;

use super::{BraceKind, JsTok, LexerState, ParenKind};

pub(super) fn is_prop_or_private_prefix(tokens: &[JsTok], idx: usize) -> bool {
    idx > 0
        && matches!(
            tokens.get(idx - 1),
            Some(JsTok::Dot | JsTok::QuestionDot | JsTok::Other('#'))
        )
}

/// Returns `true` iff `tokens[of_idx]` (`Ident("of")`) is in the exact `for (<lhs> of <rhs>)`
/// operator position at depth 0 of a `for (...)` header (never in a C-style `for (a; b; c)`
/// header, never after a top-level `=`, and never inside nested `(...)` / `[...]` / `{...}`).
fn is_for_of_operator_at(tokens: &[JsTok], of_idx: usize, state: &LexerState) -> bool {
    let Some(ParenKind::ForHeader {
        delim_depth,
        saw_semi_or_eq: false,
    }) = state.paren_stack.last().copied()
    else {
        return false;
    };
    if state.delim_depth() != delim_depth {
        return false;
    }
    let Some(prev_idx) = of_idx.checked_sub(1) else {
        return false;
    };
    match tokens.get(prev_idx) {
        Some(JsTok::RBracket | JsTok::RBrace | JsTok::RParen) => true,
        Some(JsTok::Ident(prev)) => {
            if is_prop_or_private_prefix(tokens, prev_idx) {
                return true;
            }
            // ES2018 `[lookahead != async of]` forbids bare `for (async of ...)`,
            // whereas `for (const/let/var async of ...)` IS a valid `for..of` loop!
            if prev == "async" {
                return prev_idx > 0 && tokens.get(prev_idx - 1) != Some(&JsTok::LParen);
            }
            // Note: `await` IS a valid binding identifier in synchronous formulas (all `async`
            // functions are rejected), so `for (await of ...)` and `for (const await of ...)` match.
            !matches!(
                prev.as_str(),
                "var"
                    | "let"
                    | "const"
                    | "class"
                    | "function"
                    | "extends"
                    | "new"
                    | "typeof"
                    | "void"
                    | "delete"
                    | "in"
                    | "instanceof"
                    | "return"
                    | "throw"
                    | "case"
                    | "yield"
                    | "else"
                    | "do"
                    | "if"
                    | "while"
                    | "for"
                    | "with"
                    | "switch"
                    | "catch"
                    | "try"
                    | "finally"
                    | "debugger"
                    | "break"
                    | "continue"
                    | "default"
                    | "import"
                    | "export"
                    | "super"
                    | "this"
                    | "true"
                    | "false"
                    | "null"
                    | "enum"
                    | "implements"
                    | "interface"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
                    | "static"
            )
        }
        _ => false,
    }
}

fn can_end_statement_before_asi(tokens: &[JsTok], idx: usize, state: &LexerState) -> bool {
    match tokens.get(idx) {
        Some(
            JsTok::StringLit(_)
            | JsTok::Other('0')
            | JsTok::RBracket
            | JsTok::RParen
            | JsTok::IncDec,
        ) => true,
        Some(JsTok::Ident(kw)) => {
            if is_prop_or_private_prefix(tokens, idx) {
                return true;
            }
            if kw == "of" {
                return !is_for_of_operator_at(tokens, idx, state);
            }
            !matches!(
                kw.as_str(),
                "const"
                    | "let"
                    | "var"
                    | "typeof"
                    | "in"
                    | "case"
                    | "delete"
                    | "void"
                    | "new"
                    | "instanceof"
                    | "extends"
                    | "else"
                    | "do"
            )
        }
        _ => false,
    }
}

fn is_statement_start(tokens: &[JsTok], start_idx: usize, state: &LexerState) -> bool {
    if !state.directly_in_stmt_block() {
        return false;
    }
    let Some(prev_idx) = start_idx.checked_sub(1) else {
        return false;
    };
    let preceded_by_nl = state
        .preceded_by_newline
        .get(start_idx)
        .copied()
        .unwrap_or(false);
    match tokens.get(prev_idx) {
        Some(JsTok::LBrace | JsTok::Semi | JsTok::RBrace | JsTok::RParen) => true,
        Some(JsTok::Colon) => state
            .colon_starts_stmt
            .get(prev_idx)
            .copied()
            .unwrap_or(false),
        Some(JsTok::Ident(kw)) if !is_prop_or_private_prefix(tokens, prev_idx) => {
            matches!(kw.as_str(), "else" | "do")
                || (preceded_by_nl && can_end_statement_before_asi(tokens, prev_idx, state))
        }
        _ => preceded_by_nl && can_end_statement_before_asi(tokens, prev_idx, state),
    }
}

pub(super) fn is_async_arrow(tokens: &[JsTok], state: &LexerState) -> bool {
    let Some(last) = tokens.last() else {
        return false;
    };
    let last_idx = tokens.len() - 1;
    match last {
        JsTok::Ident(_) if !is_prop_or_private_prefix(tokens, last_idx) => {
            last_idx >= 1
                && matches!(&tokens[last_idx - 1], JsTok::Ident(kw) if kw == "async")
                && !is_prop_or_private_prefix(tokens, last_idx - 1)
                && !state
                    .preceded_by_newline
                    .get(last_idx)
                    .copied()
                    .unwrap_or(false)
        }
        JsTok::RParen => {
            let mut depth = 0usize;
            for idx in (0..=last_idx).rev() {
                match tokens[idx] {
                    JsTok::RParen => depth += 1,
                    JsTok::LParen => {
                        depth -= 1;
                        if depth == 0 {
                            return idx >= 1
                                && matches!(&tokens[idx - 1], JsTok::Ident(kw) if kw == "async")
                                && !is_prop_or_private_prefix(tokens, idx - 1)
                                && !state.preceded_by_newline.get(idx).copied().unwrap_or(false);
                        }
                    }
                    _ => {}
                }
            }
            false
        }
        _ => false,
    }
}

/// Checks if `(` immediately follows an `async [*] name(` / `async [*] [computed](` /
/// `async [*] "name"(` / `async [*] 0(` method header inside an object literal `{ ... }`.
fn is_async_object_method_header(tokens: &[JsTok], last_idx: usize, state: &LexerState) -> bool {
    if !matches!(
        &tokens[last_idx],
        JsTok::Ident(_) | JsTok::RBracket | JsTok::StringLit(_) | JsTok::Other('0')
    ) {
        return false;
    }
    let mut m_idx = last_idx;
    if tokens[m_idx] == JsTok::RBracket {
        let mut bdepth = 0usize;
        while m_idx > 0 {
            match tokens[m_idx] {
                JsTok::RBracket => bdepth += 1,
                JsTok::LBracket => {
                    bdepth -= 1;
                    if bdepth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            m_idx -= 1;
        }
    }
    if m_idx > 0 && tokens[m_idx - 1] == JsTok::Other('*') {
        m_idx -= 1;
    }
    if m_idx == 0 {
        return false;
    }
    let async_idx = m_idx - 1;
    let is_async_kw = matches!(&tokens[async_idx], JsTok::Ident(kw) if kw == "async")
        && !is_prop_or_private_prefix(tokens, async_idx)
        && !state
            .preceded_by_newline
            .get(m_idx)
            .copied()
            .unwrap_or(false);
    if !is_async_kw {
        return false;
    }
    // Inside an object literal, a method definition ALWAYS begins immediately after `{` or `,`.
    matches!(
        async_idx.checked_sub(1).and_then(|i| tokens.get(i)),
        None | Some(JsTok::LBrace | JsTok::Comma)
    )
}

pub(super) fn classify_lparen(
    tokens: &[JsTok],
    state: &LexerState,
) -> Result<ParenKind, FormulaError> {
    let len = tokens.len();
    if len == 0 {
        return Ok(ParenKind::Normal);
    }
    let last_idx = len - 1;
    let in_obj = state.directly_in_object();

    if in_obj && is_async_object_method_header(tokens, last_idx, state) {
        return Err(FormulaError::SyntaxError(
            "async functions are not supported in synchronous formulas".to_owned(),
        ));
    }

    // Inside an object literal, `{ if() {} }`, `{ for() {} }`, etc. are method definitions,
    // never control-flow statements!
    if !in_obj
        && let JsTok::Ident(kw) = &tokens[last_idx]
        && !is_prop_or_private_prefix(tokens, last_idx)
    {
        if matches!(kw.as_str(), "if" | "while" | "with") {
            return Ok(ParenKind::Condition);
        }
        if kw == "for" {
            return Ok(ParenKind::ForHeader {
                delim_depth: state.delim_depth() + 1,
                saw_semi_or_eq: false,
            });
        }
        if kw == "await"
            && last_idx >= 1
            && matches!(&tokens[last_idx - 1], JsTok::Ident(prev) if prev == "for")
            && !is_prop_or_private_prefix(tokens, last_idx - 1)
        {
            return Err(FormulaError::SyntaxError(
                "async iteration (`for await`) is not supported in synchronous formulas".to_owned(),
            ));
        }
        if matches!(kw.as_str(), "switch" | "catch") {
            return Ok(ParenKind::BlockHeader);
        }
    }

    // Check `function [*] [name] (` to distinguish declaration vs expression body.
    let mut fn_idx = last_idx;
    if matches!(&tokens[fn_idx], JsTok::Ident(name) if name != "function") {
        if fn_idx == 0 {
            return Ok(ParenKind::Normal);
        }
        fn_idx -= 1;
    }
    if tokens[fn_idx] == JsTok::Other('*') {
        if fn_idx == 0 {
            return Ok(ParenKind::Normal);
        }
        fn_idx -= 1;
    }
    if matches!(&tokens[fn_idx], JsTok::Ident(kw) if kw == "function")
        && !is_prop_or_private_prefix(tokens, fn_idx)
    {
        return Ok(if is_statement_start(tokens, fn_idx, state) {
            ParenKind::BlockHeader
        } else {
            ParenKind::ExprFnHeader
        });
    }

    Ok(ParenKind::Normal)
}

pub(super) fn classify_lbrace(tokens: &[JsTok], state: &LexerState) -> BraceKind {
    let Some(last) = tokens.last() else {
        return BraceKind::Object;
    };
    let last_idx = tokens.len() - 1;
    let in_block = state.directly_in_stmt_block();

    match last {
        JsTok::Arrow => BraceKind::Block,
        JsTok::RParen => match state.last_rparen_kind {
            Some(ParenKind::ExprFnHeader) => BraceKind::ExprBlock,
            _ => BraceKind::Block,
        },
        JsTok::Ident(kw) if !is_prop_or_private_prefix(tokens, last_idx) => match kw.as_str() {
            "else" | "do" | "try" | "catch" | "finally" => BraceKind::Block,
            "return" | "yield" | "break" | "continue" | "debugger" => {
                if in_block && state.pending_newline {
                    BraceKind::Block
                } else {
                    BraceKind::Object
                }
            }
            "of" if is_for_of_operator_at(tokens, last_idx, state) => BraceKind::Object,
            "const" | "let" | "var" | "throw" | "typeof" | "void" | "delete" | "in"
            | "instanceof" | "new" | "case" => BraceKind::Object,
            _ => {
                if in_block
                    && state.pending_newline
                    && can_end_statement_before_asi(tokens, last_idx, state)
                {
                    BraceKind::Block
                } else {
                    BraceKind::Object
                }
            }
        },
        JsTok::LBrace | JsTok::Semi if in_block => BraceKind::Block,
        JsTok::RBrace => {
            if state.last_rbrace_kind.is_some_and(BraceKind::closes_stmt)
                || (in_block && state.pending_newline)
            {
                if in_block {
                    BraceKind::Block
                } else {
                    BraceKind::Object
                }
            } else {
                BraceKind::Object
            }
        }
        JsTok::Colon if in_block => {
            if state
                .colon_starts_stmt
                .get(last_idx)
                .copied()
                .unwrap_or(false)
            {
                BraceKind::Block
            } else {
                BraceKind::Object
            }
        }
        _ if in_block
            && state.pending_newline
            && can_end_statement_before_asi(tokens, last_idx, state) =>
        {
            BraceKind::Block
        }
        _ => BraceKind::Object,
    }
}

pub(super) fn prev_expects_expr(tokens: &[JsTok], state: &LexerState) -> bool {
    let Some(last) = tokens.last() else {
        return true;
    };
    let last_idx = tokens.len() - 1;
    let prev_before_last = tokens.len().checked_sub(2).and_then(|idx| tokens.get(idx));
    match last {
        JsTok::LParen
        | JsTok::LBracket
        | JsTok::LBrace
        | JsTok::Comma
        | JsTok::Colon
        | JsTok::Eq
        | JsTok::Arrow
        | JsTok::Semi
        | JsTok::Spread => true,
        JsTok::RParen => matches!(
            state.last_rparen_kind,
            Some(ParenKind::Condition | ParenKind::ForHeader { .. })
        ),
        JsTok::RBrace => state.last_rbrace_kind.is_some_and(BraceKind::closes_stmt),
        JsTok::Other(c) => *c != '0',
        JsTok::Ident(kw) => {
            if is_prop_or_private_prefix(tokens, last_idx) {
                return false;
            }
            if state.pending_newline
                && let Some(JsTok::Ident(prev_kw)) = prev_before_last
                && matches!(prev_kw.as_str(), "break" | "continue")
                && tokens.len() >= 2
                && !is_prop_or_private_prefix(tokens, tokens.len() - 2)
                && !state.preceded_by_newline.last().copied().unwrap_or(false)
            {
                return true;
            }
            if kw == "of" {
                return is_for_of_operator_at(tokens, last_idx, state);
            }
            matches!(
                kw.as_str(),
                "return"
                    | "typeof"
                    | "in"
                    | "case"
                    | "throw"
                    | "delete"
                    | "void"
                    | "new"
                    | "instanceof"
                    | "else"
                    | "do"
                    | "yield"
                    | "debugger"
                    | "break"
                    | "continue"
            )
        }
        _ => false,
    }
}
