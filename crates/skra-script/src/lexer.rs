//! Spec-accurate UTF-8 JavaScript lexer (comments, ES `LineTerminators`, string/template/regex
//! literals, `\uXXXX`/`\u{XXXXX}` identifier escapes) and balanced single-expression validator.

use crate::error::FormulaError;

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

/// Verifies that `source` is a single balanced JavaScript expression with no unmatched closing
/// delimiters and no top-level `;` statement separators (preventing wrapper injection).
pub(crate) fn ensure_balanced_expression(source: &str) -> Result<(), FormulaError> {
    let tokens = lex_js(source)?;
    if tokens.is_empty() {
        return Err(FormulaError::EmptySource);
    }

    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;

    for tok in &tokens {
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

#[allow(clippy::too_many_lines)]
pub(crate) fn lex_js(input: &str) -> Result<Vec<JsTok>, FormulaError> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut template_brace_stack: Vec<usize> = Vec::new();
    let mut brace_depth = 0usize;

    while i < chars.len() {
        let ch = chars[i];

        // Whitespace
        if ch.is_whitespace() {
            i += 1;
            continue;
        }

        // Line comment `// ...` (stops on all ES LineTerminators: \n, \r, U+2028, U+2029)
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            i += 2;
            while i < chars.len() && !matches!(chars[i], '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                i += 1;
            }
            continue;
        }

        // Block comment `/* ... */`
        if ch == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }

        // Regex literal `/pattern/flags` vs division operator `/`
        if ch == '/' && prev_expects_expr(&tokens) {
            i += 1;
            let mut in_class = false;
            while i < chars.len() {
                let c = chars[i];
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
                    break;
                }
                i += 1;
            }
            tokens.push(JsTok::StringLit(String::new()));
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
            tokens.push(JsTok::StringLit(buf));
            continue;
        }

        // Template literal `` `...${expr}...` ``
        if ch == '`' {
            i += 1;
            scan_template_chunk(
                &chars,
                &mut i,
                &mut tokens,
                &mut template_brace_stack,
                &mut brace_depth,
            );
            continue;
        }

        // Closing brace `}`: check if returning from `${ ... }` back into a template literal!
        if ch == '}' {
            if let Some(&target_depth) = template_brace_stack.last()
                && brace_depth == target_depth
            {
                template_brace_stack.pop();
                brace_depth = brace_depth.saturating_sub(1);
                tokens.push(JsTok::RParen);
                i += 1;
                scan_template_chunk(
                    &chars,
                    &mut i,
                    &mut tokens,
                    &mut template_brace_stack,
                    &mut brace_depth,
                );
                continue;
            }
            brace_depth = brace_depth.saturating_sub(1);
            tokens.push(JsTok::RBrace);
            i += 1;
            continue;
        }

        if ch == '{' {
            brace_depth += 1;
            tokens.push(JsTok::LBrace);
            i += 1;
            continue;
        }

        // Three-dot spread `...`
        if ch == '.' && chars.get(i + 1) == Some(&'.') && chars.get(i + 2) == Some(&'.') {
            tokens.push(JsTok::Spread);
            i += 3;
            continue;
        }

        // Optional chaining `?.` (unless followed by digit like `a?.5:1`)
        if ch == '?'
            && chars.get(i + 1) == Some(&'.')
            && !chars.get(i + 2).is_some_and(char::is_ascii_digit)
        {
            tokens.push(JsTok::QuestionDot);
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
            tokens.push(JsTok::Ident(ident));
            continue;
        }

        // Reject stray backslashes outside strings/comments/regexes/unicode-escapes.
        if ch == '\\' {
            return Err(FormulaError::SyntaxError(
                "unexpected `\\` in formula expression".to_owned(),
            ));
        }

        // Numbers (consume so `.` in `1.5` is never tokenized as `Dot`)
        if ch.is_ascii_digit() {
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '.')
            {
                i += 1;
            }
            tokens.push(JsTok::Other('0'));
            continue;
        }

        // Increment / decrement (`++`, `--`) — must NOT trigger regex mode on trailing `/`
        if (ch == '+' && chars.get(i + 1) == Some(&'+'))
            || (ch == '-' && chars.get(i + 1) == Some(&'-'))
        {
            tokens.push(JsTok::IncDec);
            i += 2;
            continue;
        }

        // Multi-char operators (`==`, `===`, `!=`, `<=`, `>=`, `=>`)
        if ch == '=' && chars.get(i + 1) == Some(&'=') {
            i += if chars.get(i + 2) == Some(&'=') { 3 } else { 2 };
            tokens.push(JsTok::Other('~'));
            continue;
        }
        if ch == '=' && chars.get(i + 1) == Some(&'>') {
            i += 2;
            tokens.push(JsTok::Arrow);
            continue;
        }
        if matches!(ch, '!' | '<' | '>') && chars.get(i + 1) == Some(&'=') {
            i += if chars.get(i + 2) == Some(&'=') { 3 } else { 2 };
            tokens.push(JsTok::Other('~'));
            continue;
        }

        let tok = match ch {
            '.' => JsTok::Dot,
            '[' => JsTok::LBracket,
            ']' => JsTok::RBracket,
            '(' => JsTok::LParen,
            ')' => JsTok::RParen,
            ':' => JsTok::Colon,
            ',' => JsTok::Comma,
            '=' => JsTok::Eq,
            ';' => JsTok::Semi,
            other => JsTok::Other(other),
        };
        tokens.push(tok);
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
    template_brace_stack: &mut Vec<usize>,
    brace_depth: &mut usize,
) {
    while *i < chars.len() {
        let c = chars[*i];
        if c == '\\' {
            *i = (*i + 2).min(chars.len());
            continue;
        }
        if c == '`' {
            *i += 1;
            tokens.push(JsTok::StringLit(String::new()));
            return;
        }
        if c == '$' && chars.get(*i + 1) == Some(&'{') {
            *i += 2;
            *brace_depth += 1;
            template_brace_stack.push(*brace_depth);
            tokens.push(JsTok::LParen);
            return;
        }
        *i += 1;
    }
}

fn prev_expects_expr(tokens: &[JsTok]) -> bool {
    let Some(last) = tokens.last() else {
        return true;
    };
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
        JsTok::Other(c) => *c != '0',
        JsTok::Ident(kw) => {
            if matches!(prev_before_last, Some(JsTok::Dot | JsTok::QuestionDot)) {
                return false;
            }
            matches!(
                kw.as_str(),
                "return" | "typeof" | "in" | "of" | "case" | "throw" | "delete" | "void" | "new"
            )
        }
        _ => false,
    }
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch == '$' || ch.is_alphanumeric()
}
