//! Spec-accurate UTF-8 JavaScript lexer (comments, ES `LineTerminators`, string/template/regex
//! literals, `\uXXXX`/`\u{XXXXX}` identifier escapes) and balanced single-expression validator.

#[path = "lexer_context.rs"]
mod context;

use crate::error::FormulaError;
use context::{
    classify_lbrace, classify_lparen, is_async_arrow, is_prop_or_private_prefix, prev_expects_expr,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum JsTok {
    Ident(String),
    StringLit(String),
    Dot,
    QuestionDot,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    LParen,
    RParen,
    Colon,
    Comma,
    Eq,
    Arrow,
    IncDec,
    Spread,
    Semi,
    Other(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParenKind {
    /// `if (...)`, `while (...)`, `with (...)`.
    /// Closing `)` can be followed by a statement, so `/` starts a `RegExp` literal.
    Condition,
    /// `for (...)` header: tracks its exact delimiter depth and whether a top-level `;` or `=`
    /// has been seen so `of` is recognized as the `for..of` operator ONLY when syntactically valid.
    ForHeader {
        delim_depth: usize,
        saw_semi_or_eq: bool,
    },
    /// `switch (...)`, `catch (...)`, or statement-position `function [name](...)`.
    BlockHeader,
    /// Expression-position `function [name](...)` (body is a block; closing `}` is an expression).
    ExprFnHeader,
    /// Grouping, call, or method parens `(...)`.
    Normal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BraceKind {
    /// Block statement, arrow body, switch/try/catch/finally, or statement function body.
    /// Closing `}` ends a statement, so `/` starts a `RegExp` literal.
    Block,
    /// Expression-position function body. Inside `{}` is statement context,
    /// but closing `}` ends an expression, so `/` is division.
    ExprBlock,
    /// Object literal or destructuring pattern. Closing `}` ends an expression, so `/` is division.
    Object,
    /// Template literal interpolation `${ ... }`.
    Template,
}

impl BraceKind {
    const fn is_stmt_block(self) -> bool {
        matches!(self, Self::Block | Self::ExprBlock)
    }

    const fn closes_stmt(self) -> bool {
        matches!(self, Self::Block)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delim {
    Brace,
    Paren,
    Bracket,
}

struct LexerState {
    delim_stack: Vec<Delim>,
    paren_stack: Vec<ParenKind>,
    brace_stack: Vec<BraceKind>,
    bracket_depth: usize,
    last_rparen_kind: Option<ParenKind>,
    last_rbrace_kind: Option<BraceKind>,
    preceded_by_newline: Vec<bool>,
    colon_starts_stmt: Vec<bool>,
    rbrace_kind_at: Vec<Option<BraceKind>>,
    ternary_depth: Vec<usize>,
    pending_newline: bool,
}

impl Default for LexerState {
    fn default() -> Self {
        Self {
            delim_stack: Vec::new(),
            paren_stack: Vec::new(),
            brace_stack: Vec::new(),
            bracket_depth: 0,
            last_rparen_kind: None,
            last_rbrace_kind: None,
            preceded_by_newline: Vec::new(),
            colon_starts_stmt: Vec::new(),
            rbrace_kind_at: Vec::new(),
            ternary_depth: vec![0],
            pending_newline: false,
        }
    }
}

impl LexerState {
    fn delim_depth(&self) -> usize {
        self.paren_stack.len() + self.bracket_depth + self.brace_stack.len()
    }

    pub(super) fn directly_in_stmt_block(&self) -> bool {
        self.delim_stack.last() == Some(&Delim::Brace)
            && self.brace_stack.last().is_some_and(|b| b.is_stmt_block())
    }

    pub(super) fn directly_in_object(&self) -> bool {
        self.delim_stack.last() == Some(&Delim::Brace)
            && self.brace_stack.last() == Some(&BraceKind::Object)
    }

    fn mark_for_header_semi_or_eq(&mut self) {
        let cur_depth = self.delim_depth();
        if let Some(ParenKind::ForHeader {
            delim_depth,
            saw_semi_or_eq,
        }) = self.paren_stack.last_mut()
            && *delim_depth == cur_depth
        {
            *saw_semi_or_eq = true;
        }
    }

    fn push_token_meta(
        &mut self,
        tokens: &mut Vec<JsTok>,
        tok: JsTok,
        colon_is_stmt: bool,
        rbrace_kind: Option<BraceKind>,
    ) {
        self.preceded_by_newline
            .push(std::mem::take(&mut self.pending_newline));
        self.colon_starts_stmt.push(colon_is_stmt);
        self.rbrace_kind_at.push(rbrace_kind);
        tokens.push(tok);
    }

    fn push_token(&mut self, tokens: &mut Vec<JsTok>, tok: JsTok) {
        self.push_token_meta(tokens, tok, false, None);
    }

    fn push_simple(&mut self, tokens: &mut Vec<JsTok>, tok: JsTok) {
        self.last_rparen_kind = None;
        self.last_rbrace_kind = None;
        self.push_token_meta(tokens, tok, false, None);
    }

    fn enter_delimiter(&mut self, delim: Delim) {
        self.delim_stack.push(delim);
        self.ternary_depth.push(0);
    }

    fn leave_delimiter(&mut self) {
        self.delim_stack.pop();
        if self.ternary_depth.len() > 1 {
            self.ternary_depth.pop();
        }
    }
}

fn is_line_terminator(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Verifies that a pre-lexed token stream is a single balanced JavaScript expression with no
/// unmatched closing delimiters and no top-level `;` statement separators.
pub(crate) fn ensure_balanced_tokens(tokens: &[JsTok]) -> Result<(), FormulaError> {
    if tokens.is_empty() {
        return Err(FormulaError::EmptySource);
    }

    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;

    for tok in tokens {
        match tok {
            JsTok::LParen => paren_depth += 1,
            JsTok::RParen => {
                if paren_depth == 0 {
                    return Err(FormulaError::SyntaxError(
                        "unexpected `)` in formula expression".to_owned(),
                    ));
                }
                paren_depth -= 1;
            }
            JsTok::LBracket => bracket_depth += 1,
            JsTok::RBracket => {
                if bracket_depth == 0 {
                    return Err(FormulaError::SyntaxError(
                        "unexpected `]` in formula expression".to_owned(),
                    ));
                }
                bracket_depth -= 1;
            }
            JsTok::LBrace => brace_depth += 1,
            JsTok::RBrace => {
                if brace_depth == 0 {
                    return Err(FormulaError::SyntaxError(
                        "unexpected `}` in formula expression".to_owned(),
                    ));
                }
                brace_depth -= 1;
            }
            JsTok::Semi if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                return Err(FormulaError::SyntaxError(
                    "top-level `;` is not allowed in a formula expression".to_owned(),
                ));
            }
            _ => {}
        }
    }

    if paren_depth != 0 || bracket_depth != 0 || brace_depth != 0 {
        return Err(FormulaError::SyntaxError(
            "unclosed delimiter in formula expression".to_owned(),
        ));
    }
    Ok(())
}

/// Verifies that `source` is a single balanced JavaScript expression with no unmatched closing
/// delimiters and no top-level `;` statement separators (preventing wrapper injection).
pub(crate) fn ensure_balanced_expression(source: &str) -> Result<(), FormulaError> {
    let tokens = lex_js(source)?;
    ensure_balanced_tokens(&tokens)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn lex_js(input: &str) -> Result<Vec<JsTok>, FormulaError> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut state = LexerState::default();

    while i < chars.len() {
        let ch = chars[i];

        // Whitespace (including U+FEFF ZWNBSP / BOM, which QuickJS treats as JS whitespace)
        if ch.is_whitespace() || ch == '\u{FEFF}' {
            if is_line_terminator(ch) {
                state.pending_newline = true;
            }
            i += 1;
            continue;
        }

        // Line comment `// ...` (stops on all ES LineTerminators: \n, \r, U+2028, U+2029)
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            i += 2;
            while i < chars.len() && !is_line_terminator(chars[i]) {
                i += 1;
            }
            continue;
        }

        // Block comment `/* ... */` (multiline block comments also act as LineTerminators for ASI)
        if ch == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                if is_line_terminator(chars[i]) {
                    state.pending_newline = true;
                }
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }

        // Annex B single-line HTML comments (`<!--` anywhere, `-->` at line start), which
        // QuickJS enables in script / `new Function` mode even under `"use strict"`.
        if ch == '<'
            && chars.get(i + 1) == Some(&'!')
            && chars.get(i + 2) == Some(&'-')
            && chars.get(i + 3) == Some(&'-')
        {
            i += 4;
            while i < chars.len() && !is_line_terminator(chars[i]) {
                i += 1;
            }
            continue;
        }
        if (tokens.is_empty() || state.pending_newline)
            && ch == '-'
            && chars.get(i + 1) == Some(&'-')
            && chars.get(i + 2) == Some(&'>')
        {
            i += 3;
            while i < chars.len() && !is_line_terminator(chars[i]) {
                i += 1;
            }
            continue;
        }

        // Regex literal `/pattern/flags` vs division operator `/`
        if ch == '/' && prev_expects_expr(&tokens, &state) {
            i += 1;
            let mut in_class = false;
            let mut closed = false;
            while i < chars.len() {
                let c = chars[i];
                if is_line_terminator(c) {
                    break;
                }
                if c == '\\' {
                    i += 2;
                    continue;
                }
                if c == '[' {
                    in_class = true;
                } else if c == ']' {
                    in_class = false;
                } else if c == '/' && !in_class {
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(FormulaError::SyntaxError(
                    "unterminated regular expression literal".to_owned(),
                ));
            }
            state.push_simple(&mut tokens, JsTok::StringLit(String::new()));
            continue;
        }

        // Single- or double-quoted string literal
        if ch == '\'' || ch == '"' {
            let quote = ch;
            i += 1;
            let mut buf = String::new();
            while i < chars.len() {
                let c = chars[i];
                if c == '\\' {
                    i += 1;
                    if let Some(&esc) = chars.get(i) {
                        match esc {
                            'n' => {
                                buf.push('\n');
                                i += 1;
                            }
                            'r' => {
                                buf.push('\r');
                                i += 1;
                            }
                            't' => {
                                buf.push('\t');
                                i += 1;
                            }
                            'u' => {
                                i -= 1; // point back at '\\'
                                let decoded = decode_unicode_escape(&chars, &mut i)?;
                                buf.push(decoded);
                            }
                            '\\' | '\'' | '"' => {
                                buf.push(esc);
                                i += 1;
                            }
                            other => {
                                buf.push(other);
                                i += 1;
                            }
                        }
                    }
                    continue;
                }
                if c == quote {
                    i += 1;
                    break;
                }
                buf.push(c);
                i += 1;
            }
            state.push_simple(&mut tokens, JsTok::StringLit(buf));
            continue;
        }

        // Template literal `` `...${expr}...` ``
        if ch == '`' {
            i += 1;
            scan_template_chunk(&chars, &mut i, &mut tokens, &mut state);
            continue;
        }

        // Closing brace `}`: check if returning from `${ ... }` back into a template literal!
        if ch == '}' {
            if state.brace_stack.last() == Some(&BraceKind::Template) {
                state.brace_stack.pop();
                let kind = state.paren_stack.pop();
                state.leave_delimiter();
                state.last_rparen_kind = kind;
                state.last_rbrace_kind = None;
                state.push_token(&mut tokens, JsTok::RParen);
                i += 1;
                scan_template_chunk(&chars, &mut i, &mut tokens, &mut state);
                continue;
            }
            let kind = state.brace_stack.pop();
            state.leave_delimiter();
            state.last_rbrace_kind = kind;
            state.last_rparen_kind = None;
            state.push_token_meta(&mut tokens, JsTok::RBrace, false, kind);
            i += 1;
            continue;
        }

        if ch == '{' {
            let kind = classify_lbrace(&tokens, &state);
            state.brace_stack.push(kind);
            state.enter_delimiter(Delim::Brace);
            state.push_simple(&mut tokens, JsTok::LBrace);
            i += 1;
            continue;
        }

        if ch == '(' {
            let kind = classify_lparen(&tokens, &state)?;
            state.paren_stack.push(kind);
            state.enter_delimiter(Delim::Paren);
            state.push_simple(&mut tokens, JsTok::LParen);
            i += 1;
            continue;
        }

        if ch == ')' {
            let kind = state.paren_stack.pop();
            state.leave_delimiter();
            state.last_rparen_kind = kind;
            state.last_rbrace_kind = None;
            state.push_token(&mut tokens, JsTok::RParen);
            i += 1;
            continue;
        }

        // Three-dot spread `...`
        if ch == '.' && chars.get(i + 1) == Some(&'.') && chars.get(i + 2) == Some(&'.') {
            state.push_simple(&mut tokens, JsTok::Spread);
            i += 3;
            continue;
        }

        // Optional chaining `?.` (unless followed by digit like `a?.5:1`)
        if ch == '?'
            && chars.get(i + 1) == Some(&'.')
            && !chars.get(i + 2).is_some_and(char::is_ascii_digit)
        {
            state.push_simple(&mut tokens, JsTok::QuestionDot);
            i += 2;
            continue;
        }

        // Identifiers / keywords (decoding ES2015 `\uXXXX` and `\u{XXXXX}` identifier escapes!)
        if is_ident_start(ch) || (ch == '\\' && chars.get(i + 1) == Some(&'u')) {
            let mut ident = String::new();
            let first = if ch == '\\' {
                decode_unicode_escape(&chars, &mut i)?
            } else {
                i += 1;
                ch
            };
            if !is_ident_start(first) {
                return Err(FormulaError::SyntaxError(format!(
                    "invalid identifier start `{first}`"
                )));
            }
            ident.push(first);
            while i < chars.len() {
                let c = chars[i];
                if c == '\\' && chars.get(i + 1) == Some(&'u') {
                    let dec = decode_unicode_escape(&chars, &mut i)?;
                    if !is_ident_continue(dec) {
                        return Err(FormulaError::SyntaxError(format!(
                            "invalid identifier character `{dec}`"
                        )));
                    }
                    ident.push(dec);
                } else if is_ident_continue(c) {
                    ident.push(c);
                    i += 1;
                } else {
                    break;
                }
            }
            if ident == "class" {
                let is_prop_access = matches!(
                    tokens.last(),
                    Some(JsTok::Dot | JsTok::QuestionDot | JsTok::Other('#'))
                );
                let is_obj_prop_key = state.directly_in_object()
                    && (matches!(tokens.last(), Some(JsTok::LBrace | JsTok::Comma))
                        || (tokens.last() == Some(&JsTok::Other('*'))
                            && tokens.len() >= 2
                            && matches!(
                                tokens.get(tokens.len() - 2),
                                Some(JsTok::LBrace | JsTok::Comma)
                            )));
                let is_obj_accessor = state.directly_in_object()
                    && matches!(tokens.last(), Some(JsTok::Ident(kw)) if matches!(kw.as_str(), "get" | "set"))
                    && tokens.len() >= 2
                    && matches!(
                        tokens.get(tokens.len() - 2),
                        Some(JsTok::LBrace | JsTok::Comma)
                    );
                if !is_prop_access && !is_obj_prop_key && !is_obj_accessor {
                    return Err(FormulaError::SyntaxError(
                        "class declarations and expressions are not supported in formulas"
                            .to_owned(),
                    ));
                }
            }
            if ident == "function"
                && !state.pending_newline
                && !tokens.is_empty()
                && matches!(tokens.last(), Some(JsTok::Ident(prev)) if prev == "async")
                && !is_prop_or_private_prefix(&tokens, tokens.len() - 1)
            {
                return Err(FormulaError::SyntaxError(
                    "async functions are not supported in synchronous formulas".to_owned(),
                ));
            }
            state.push_simple(&mut tokens, JsTok::Ident(ident));
            continue;
        }

        // Reject stray backslashes outside strings/comments/regexes/unicode-escapes.
        if ch == '\\' {
            return Err(FormulaError::SyntaxError(
                "unexpected `\\` in formula expression".to_owned(),
            ));
        }

        // Numbers (strict ES NumericLiteral grammar: hex/bin/oct, decimal/fraction, optional
        // decimal exponent `[eE][+-]?[0-9_]+`, stopping immediately on BigInt `n` suffix so
        // `0n.e+today()` never swallows `.e+today`!)
        if ch.is_ascii_digit() || (ch == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            scan_numeric_literal(&chars, &mut i);
            state.push_simple(&mut tokens, JsTok::Other('0'));
            continue;
        }

        // Increment / decrement (`++`, `--`) — must NOT trigger regex mode on trailing `/`
        if (ch == '+' && chars.get(i + 1) == Some(&'+'))
            || (ch == '-' && chars.get(i + 1) == Some(&'-'))
        {
            state.push_simple(&mut tokens, JsTok::IncDec);
            i += 2;
            continue;
        }

        // Multi-char operators (`==`, `===`, `!=`, `<=`, `>=`, `=>`)
        if ch == '=' && chars.get(i + 1) == Some(&'=') {
            i += if chars.get(i + 2) == Some(&'=') { 3 } else { 2 };
            state.push_simple(&mut tokens, JsTok::Other('~'));
            continue;
        }
        if ch == '=' && chars.get(i + 1) == Some(&'>') {
            i += 2;
            if is_async_arrow(&tokens, &state) {
                return Err(FormulaError::SyntaxError(
                    "async functions are not supported in synchronous formulas".to_owned(),
                ));
            }
            state.push_simple(&mut tokens, JsTok::Arrow);
            continue;
        }
        if matches!(ch, '!' | '<' | '>') && chars.get(i + 1) == Some(&'=') {
            i += if chars.get(i + 2) == Some(&'=') { 3 } else { 2 };
            state.push_simple(&mut tokens, JsTok::Other('~'));
            continue;
        }

        // Nullish coalescing `??` / `??=` (must NOT be miscounted as ternary `?`!)
        if ch == '?' && chars.get(i + 1) == Some(&'?') {
            i += if chars.get(i + 2) == Some(&'=') { 3 } else { 2 };
            state.push_simple(&mut tokens, JsTok::Other('~'));
            continue;
        }

        if ch == '?' {
            if let Some(depth) = state.ternary_depth.last_mut() {
                *depth = depth.saturating_add(1);
            }
            state.push_simple(&mut tokens, JsTok::Other('?'));
            i += 1;
            continue;
        }

        if ch == ':' {
            let is_ternary = state.ternary_depth.last().copied().unwrap_or(0) > 0;
            if is_ternary {
                if let Some(depth) = state.ternary_depth.last_mut() {
                    *depth = depth.saturating_sub(1);
                }
            }
            let in_block = state.directly_in_stmt_block();
            state.last_rparen_kind = None;
            state.last_rbrace_kind = None;
            state.push_token_meta(&mut tokens, JsTok::Colon, !is_ternary && in_block, None);
            i += 1;
            continue;
        }

        let tok = match ch {
            '.' => JsTok::Dot,
            '[' => {
                state.bracket_depth += 1;
                state.enter_delimiter(Delim::Bracket);
                JsTok::LBracket
            }
            ']' => {
                state.bracket_depth = state.bracket_depth.saturating_sub(1);
                state.leave_delimiter();
                JsTok::RBracket
            }
            ',' => JsTok::Comma,
            '=' => {
                state.mark_for_header_semi_or_eq();
                JsTok::Eq
            }
            ';' => {
                if let Some(depth) = state.ternary_depth.last_mut() {
                    *depth = 0;
                }
                state.mark_for_header_semi_or_eq();
                JsTok::Semi
            }
            other => {
                if !other.is_ascii() || other.is_control() {
                    return Err(FormulaError::SyntaxError(format!(
                        "unexpected character U+{:04X} in formula expression",
                        u32::from(other)
                    )));
                }
                JsTok::Other(other)
            }
        };
        state.push_simple(&mut tokens, tok);
        i += 1;
    }

    Ok(tokens)
}

fn decode_unicode_escape(chars: &[char], i: &mut usize) -> Result<char, FormulaError> {
    if chars.get(*i) != Some(&'\\') || chars.get(*i + 1) != Some(&'u') {
        return Err(FormulaError::SyntaxError(
            "invalid unicode escape sequence".to_owned(),
        ));
    }
    *i += 2;
    let code_u32 = if chars.get(*i) == Some(&'{') {
        *i += 1;
        let start = *i;
        while *i < chars.len() && chars[*i] != '}' {
            *i += 1;
        }
        if *i >= chars.len() || *i == start {
            return Err(FormulaError::SyntaxError(
                "unterminated unicode codepoint escape".to_owned(),
            ));
        }
        let hex: String = chars[start..*i].iter().collect();
        *i += 1; // skip '}'
        u32::from_str_radix(&hex, 16)
            .map_err(|_| FormulaError::SyntaxError(format!("invalid hex escape `{hex}`")))?
    } else {
        if *i + 4 > chars.len() {
            return Err(FormulaError::SyntaxError(
                "truncated \\uXXXX unicode escape".to_owned(),
            ));
        }
        let hex: String = chars[*i..*i + 4].iter().collect();
        *i += 4;
        u32::from_str_radix(&hex, 16)
            .map_err(|_| FormulaError::SyntaxError(format!("invalid hex escape `{hex}`")))?
    };
    char::from_u32(code_u32).ok_or_else(|| {
        FormulaError::SyntaxError(format!("invalid unicode scalar value U+{code_u32:04X}"))
    })
}

fn scan_template_chunk(
    chars: &[char],
    i: &mut usize,
    tokens: &mut Vec<JsTok>,
    state: &mut LexerState,
) {
    while *i < chars.len() {
        let c = chars[*i];
        if c == '\\' {
            *i = (*i + 2).min(chars.len());
            continue;
        }
        if c == '`' {
            *i += 1;
            state.push_simple(tokens, JsTok::StringLit(String::new()));
            return;
        }
        if c == '$' && chars.get(*i + 1) == Some(&'{') {
            *i += 2;
            state.brace_stack.push(BraceKind::Template);
            state.paren_stack.push(ParenKind::Normal);
            state.enter_delimiter(Delim::Paren);
            state.push_simple(tokens, JsTok::LParen);
            return;
        }
        *i += 1;
    }
}

fn scan_numeric_literal(chars: &[char], i: &mut usize) {
    let ch = chars[*i];
    if ch == '0'
        && let Some(&next) = chars.get(*i + 1)
    {
        if matches!(next, 'x' | 'X') {
            *i += 2;
            while *i < chars.len() && (chars[*i].is_ascii_hexdigit() || chars[*i] == '_') {
                *i += 1;
            }
            if chars.get(*i) == Some(&'n') {
                *i += 1;
            }
            return;
        }
        if matches!(next, 'b' | 'B') {
            *i += 2;
            while *i < chars.len() && matches!(chars[*i], '0' | '1' | '_') {
                *i += 1;
            }
            if chars.get(*i) == Some(&'n') {
                *i += 1;
            }
            return;
        }
        if matches!(next, 'o' | 'O') {
            *i += 2;
            while *i < chars.len() && (matches!(chars[*i], '0'..='7' | '_')) {
                *i += 1;
            }
            if chars.get(*i) == Some(&'n') {
                *i += 1;
            }
            return;
        }
    }

    if ch == '.' {
        *i += 1;
        while *i < chars.len() && (chars[*i].is_ascii_digit() || chars[*i] == '_') {
            *i += 1;
        }
    } else {
        while *i < chars.len() && (chars[*i].is_ascii_digit() || chars[*i] == '_') {
            *i += 1;
        }
        if chars.get(*i) == Some(&'n') {
            *i += 1;
            return;
        }
        if chars.get(*i) == Some(&'.') {
            *i += 1;
            while *i < chars.len() && (chars[*i].is_ascii_digit() || chars[*i] == '_') {
                *i += 1;
            }
        }
    }

    if matches!(chars.get(*i), Some('e' | 'E')) {
        let mut exp_i = *i + 1;
        if matches!(chars.get(exp_i), Some('+' | '-')) {
            exp_i += 1;
        }
        if chars.get(exp_i).is_some_and(char::is_ascii_digit) {
            *i = exp_i;
            while *i < chars.len() && (chars[*i].is_ascii_digit() || chars[*i] == '_') {
                *i += 1;
            }
        }
    }
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch == '$' || ch == '\u{200C}' || ch == '\u{200D}' || ch.is_alphanumeric()
}
