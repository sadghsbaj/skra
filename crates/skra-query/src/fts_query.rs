//! Safe SQLite FTS5 `MATCH` query encoder preventing syntax errors and `table_tok:` injection.

use skra_model::TableId;
use skra_storage::codec::table_fts_token;

/// Maximum input length accepted for a single FTS5 query string.
pub const MAX_FTS_QUERY_BYTES: usize = 2_048;

/// Extracts safe searchable terms/phrases from raw user input and encodes them into an
/// FTS5 `MATCH` expression scoped strictly to `body:(...)` (and optionally `table_tok:<hex>`).
///
/// Returns `None` if `raw` contains no searchable alphanumeric tokens.
#[must_use]
pub fn encode_fts_match(raw: &str, table_id: Option<TableId>) -> Option<String> {
    let tokens = extract_fts_terms(raw);
    if tokens.is_empty() {
        return None;
    }

    let mut exprs = Vec::with_capacity(tokens.len());
    for tok in tokens {
        match tok {
            FtsTerm::Phrase(p) => {
                let escaped = p.replace('"', "\"\"");
                exprs.push(format!("\"{escaped}\""));
            }
            FtsTerm::Prefix(t) => {
                let escaped = t.replace('"', "\"\"");
                exprs.push(format!("\"{escaped}\"*"));
            }
        }
    }

    let body_clause = format!("body:({})", exprs.join(" "));
    if let Some(tid) = table_id {
        let tok = table_fts_token(tid);
        Some(format!("table_tok:{tok} AND {body_clause}"))
    } else {
        Some(body_clause)
    }
}

/// Extracts plain search terms (used for column-scoped post-filtering when `columns: Some(...)`).
#[must_use]
pub fn extract_plain_search_terms(raw: &str) -> Vec<String> {
    extract_fts_terms(raw)
        .into_iter()
        .map(|t| match t {
            FtsTerm::Phrase(s) | FtsTerm::Prefix(s) => s,
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
enum FtsTerm {
    Phrase(String),
    Prefix(String),
}

fn extract_fts_terms(raw: &str) -> Vec<FtsTerm> {
    let bounded = if raw.len() > MAX_FTS_QUERY_BYTES {
        let mut end = MAX_FTS_QUERY_BYTES;
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        &raw[..end]
    } else {
        raw
    };

    let mut out = Vec::new();
    let mut chars = bounded.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() || ch.is_control() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut phrase = String::new();
            for c in chars.by_ref() {
                if c == '"' {
                    break;
                }
                if c.is_control() {
                    phrase.push(' ');
                } else {
                    phrase.push(c);
                }
            }
            let cleaned: String = phrase
                .split_whitespace()
                .filter(|w| w.chars().any(char::is_alphanumeric))
                .collect::<Vec<_>>()
                .join(" ");
            if !cleaned.is_empty() {
                out.push(FtsTerm::Phrase(cleaned));
            }
        } else {
            let mut word = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() || c.is_control() || c == '"' {
                    break;
                }
                chars.next();
                // Keep alphanumeric characters and Unicode combining marks (e.g. NFD umlauts);
                // split FTS5 syntax chars (: * ^ ( ) - +).
                if c.is_alphanumeric() || is_combining_mark(c) {
                    word.push(c);
                } else if !word.is_empty() {
                    out.push(FtsTerm::Prefix(core::mem::take(&mut word)));
                }
            }
            if !word.is_empty() {
                out.push(FtsTerm::Prefix(word));
            }
        }
    }

    out
}

fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036f}'
            | '\u{1ab0}'..='\u{1aff}'
            | '\u{1dc0}'..='\u{1dff}'
            | '\u{20d0}'..='\u{20ff}'
            | '\u{fe20}'..='\u{fe2f}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts_encoder_prevents_syntax_errors_and_column_injection() {
        let tid = TableId::new_v7();
        let encoded = encode_fts_match("table_tok:deadbeef OR \"ac me\" (foo*)", Some(tid));
        assert!(encoded.is_some());
        if let Some(expr) = encoded {
            assert!(expr.starts_with(&format!("table_tok:{} AND body:(", table_fts_token(tid))));
            assert!(expr.contains("\"ac me\""));
            assert!(expr.contains("\"foo\"*"));
        }

        // Pure punctuation produces None instead of invalid FTS5 syntax.
        assert_eq!(encode_fts_match("   *** ::: () --- \"\" ", None), None);
    }
}
