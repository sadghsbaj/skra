//! Rust-aware production lint-suppression scanner for `crates/*/src/**/*.rs`.
//!
//! Enforces that protected safety lints (`disallowed_methods`, `unwrap_used`, `expect_used`,
//! `panic`, `dbg_macro`, `unsafe_code`, and enclosing groups like `clippy::restriction`,
//! `clippy::style`, `clippy::all`, `warnings`) are never suppressed via `#![allow(...)]`,
//! `#![expect(...)]`, or non-test `#[allow(...)]` / `#[expect(...)]`. Only outer
//! `#[expect(clippy::disallowed_methods, reason = "...")]` is permitted on vetted
//! low-level safe-IO helpers.

use std::fs;
use std::path::{Path, PathBuf};

/// Lint paths and groups that must never be suppressed via `#![allow(...)]`, `#![expect(...)]`,
/// or non-test `#[allow(...)]` / `#[expect(...)]` inside production source files
/// (`crates/*/src/**/*.rs`). Only outer `#[expect(clippy::disallowed_methods, reason = "...")]`
/// is permitted on vetted low-level safe-IO helpers.
const PROTECTED_LINTS: &[&str] = &[
    "clippy::disallowed_methods",
    "clippy::unwrap_used",
    "clippy::expect_used",
    "clippy::panic",
    "clippy::dbg_macro",
    "clippy::restriction",
    "clippy::style",
    "clippy::default",
    "clippy::all",
    "unsafe_code",
    "warnings",
];

/// Verifies that production files under `crates/*/src/**/*.rs` do not suppress protected
/// safety lints outside `#[cfg(test)]`, and that every
/// `#[expect(clippy::disallowed_methods, ...)]` carries a non-empty `reason = "..."`.
pub(crate) fn check_lint_suppression_hygiene(root: &Path) -> Result<(), String> {
    let mut rs_files = Vec::new();
    let crates_dir = root.join("crates");
    let entries = fs::read_dir(&crates_dir)
        .map_err(|e| format!("failed to read dir {}: {e}", crates_dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("dir entry error in {}: {e}", crates_dir.display()))?;
        let src_dir = entry.path().join("src");
        if src_dir.is_dir() {
            collect_rs_files(&src_dir, &mut rs_files)?;
        }
    }
    rs_files.sort();
    check_lint_suppression_files(root, &rs_files, "workspace")
}

/// Verifies lint-suppression hygiene for all `.rs` files under a single production `src_dir`.
pub(crate) fn check_lint_suppression_in_dir(
    root: &Path,
    src_dir: &Path,
    label: &str,
) -> Result<(), String> {
    let mut rs_files = Vec::new();
    collect_rs_files(src_dir, &mut rs_files)?;
    rs_files.sort();
    check_lint_suppression_files(root, &rs_files, label)
}

fn check_lint_suppression_files(
    root: &Path,
    rs_files: &[PathBuf],
    label: &str,
) -> Result<(), String> {
    let mut violations = Vec::new();
    for path in rs_files {
        let content = fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let rel = path.strip_prefix(root).unwrap_or(path);
        for err in scan_production_lint_suppressions(&content) {
            violations.push(format!("  {}: {err}", rel.display()));
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "lint-suppression guardrail ({label}) failed ({} violation(s)):\n{}",
            violations.len(),
            violations.join("\n")
        ));
    }
    println!(
        "    verified lint-suppression hygiene across {} {label} production source files",
        rs_files.len()
    );
    Ok(())
}

/// Scans a production Rust source file for forbidden lint suppressions outside `#[cfg(test)]`.
pub(crate) fn scan_production_lint_suppressions(src: &str) -> Vec<String> {
    let bytes = src.as_bytes();
    let mut violations = Vec::new();
    let mut i = 0;
    let mut line = 1usize;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut pending_cfg_test = false;
    let mut cfg_test_item_depth: Option<usize> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }

        // Line comment `// ...`
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Nested block comment `/* ... */`
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let (next_i, added_lines) = skip_block_comment(bytes, i);
            i = next_i;
            line += added_lines;
            continue;
        }

        // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        if let Some((next_i, added_lines)) = try_skip_raw_string(bytes, i) {
            i = next_i;
            line += added_lines;
            continue;
        }

        // Normal string literal: "..."
        if b == b'"' {
            let (next_i, added_lines) = skip_quoted_string(bytes, i);
            i = next_i;
            line += added_lines;
            continue;
        }

        // Char / byte literal (skip `'x'`, `'\n'`, `'\''`, `'\x7f'`, `'\u{...}'`, avoid lifetimes `'a`)
        if b == b'\''
            && let Some((next_i, added_lines)) = try_skip_char_literal(bytes, i)
        {
            i = next_i;
            line += added_lines;
            continue;
        }

        // Attribute `#![...]` or `#[...]` (allowing whitespace and comments between `#`, `!`, `[`)
        if b == b'#'
            && let Some((inner, body, next_i, added_lines)) = try_parse_attribute(bytes, i)
        {
            let attr_line = line;
            line += added_lines;
            i = next_i;

            let in_test_scope = cfg_test_item_depth.is_some() || (!inner && pending_cfg_test);
            if !inner && is_cfg_test_attr(&body) {
                pending_cfg_test = true;
            } else if inner || !in_test_scope {
                check_attribute_body(inner, &body, attr_line, &mut violations);
            }
            continue;
        }

        update_delimiter_state(
            b,
            &mut brace_depth,
            &mut paren_depth,
            &mut bracket_depth,
            &mut pending_cfg_test,
            &mut cfg_test_item_depth,
        );

        i += 1;
    }

    violations
}

fn try_parse_attribute(bytes: &[u8], hash_idx: usize) -> Option<(bool, String, usize, usize)> {
    let (mut j, added_pre) = skip_ws_and_comments(bytes, hash_idx + 1);
    let mut added_bang = 0usize;
    let mut inner = false;
    if bytes.get(j) == Some(&b'!') {
        inner = true;
        let (after_bang, bang_lines) = skip_ws_and_comments(bytes, j + 1);
        added_bang = bang_lines;
        j = after_bang;
    }
    if bytes.get(j) != Some(&b'[') {
        return None;
    }
    let (body, next_i, added_lines) = extract_bracketed(bytes, j);
    Some((inner, body, next_i, added_pre + added_bang + added_lines))
}

fn update_delimiter_state(
    b: u8,
    brace_depth: &mut usize,
    paren_depth: &mut usize,
    bracket_depth: &mut usize,
    pending_cfg_test: &mut bool,
    cfg_test_item_depth: &mut Option<usize>,
) {
    match b {
        b'(' => *paren_depth += 1,
        b')' => {
            if *paren_depth == 0 && *pending_cfg_test && cfg_test_item_depth.is_none() {
                *pending_cfg_test = false;
            }
            *paren_depth = paren_depth.saturating_sub(1);
        }
        b'[' => *bracket_depth += 1,
        b']' => {
            if *bracket_depth == 0 && *pending_cfg_test && cfg_test_item_depth.is_none() {
                *pending_cfg_test = false;
            }
            *bracket_depth = bracket_depth.saturating_sub(1);
        }
        b'{' => {
            if *pending_cfg_test
                && cfg_test_item_depth.is_none()
                && *paren_depth == 0
                && *bracket_depth == 0
            {
                *cfg_test_item_depth = Some(*brace_depth);
                *pending_cfg_test = false;
            }
            *brace_depth += 1;
        }
        b'}' => {
            *brace_depth = brace_depth.saturating_sub(1);
            if *cfg_test_item_depth == Some(*brace_depth) {
                *cfg_test_item_depth = None;
            }
            if *pending_cfg_test && cfg_test_item_depth.is_none() {
                *pending_cfg_test = false;
            }
        }
        b';' | b','
            if *pending_cfg_test
                && cfg_test_item_depth.is_none()
                && *paren_depth == 0
                && *bracket_depth == 0 =>
        {
            *pending_cfg_test = false;
        }
        _ => {}
    }
}

fn skip_ws_and_comments(bytes: &[u8], start: usize) -> (usize, usize) {
    let mut i = start;
    let mut lines = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            lines += 1;
            i += 1;
        } else if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let (next_i, added) = skip_block_comment(bytes, i);
            i = next_i;
            lines += added;
        } else {
            break;
        }
    }
    (i, lines)
}

fn check_attribute_body(inner: bool, body: &str, line: usize, violations: &mut Vec<String>) {
    let compact = compact_code_ignoring_strings(body);
    check_compact_attribute(inner, &compact, line, violations);
}

fn check_compact_attribute(inner: bool, compact: &str, line: usize, violations: &mut Vec<String>) {
    if let Some(rest) = compact
        .strip_prefix("cfg_attr(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts = split_top_level_commas(rest);
        let Some((pred, sub_attrs)) = parts.split_first() else {
            return;
        };
        if is_strictly_test_cfg_predicate(pred) {
            return;
        }
        for sub in sub_attrs {
            if !sub.is_empty() {
                check_compact_attribute(inner, sub, line, violations);
            }
        }
        return;
    }

    if let Some(args) = compact
        .strip_prefix("allow(")
        .and_then(|s| s.strip_suffix(')'))
    {
        for lint in PROTECTED_LINTS {
            if contains_lint_token(args, lint) {
                let kind = if inner {
                    "#![allow(...)]"
                } else {
                    "#[allow(...)]"
                };
                violations.push(format!(
                    "line {line}: forbidden `{kind}` for `{lint}` in production code (use narrow `#[expect(clippy::disallowed_methods, reason = \"...\")]` only on vetted safe-IO helpers)"
                ));
            }
        }
        return;
    }

    if let Some(args) = compact
        .strip_prefix("expect(")
        .and_then(|s| s.strip_suffix(')'))
    {
        for lint in PROTECTED_LINTS {
            if !contains_lint_token(args, lint) {
                continue;
            }
            if *lint == "clippy::disallowed_methods" {
                if inner {
                    violations.push(format!(
                        "line {line}: crate-wide `#![expect(clippy::disallowed_methods)]` is forbidden in production code"
                    ));
                } else if !has_non_empty_reason(args) {
                    violations.push(format!(
                        "line {line}: `#[expect(clippy::disallowed_methods)]` must include a non-empty `reason = \"...\"`"
                    ));
                }
            } else {
                let kind = if inner {
                    "#![expect(...)]"
                } else {
                    "#[expect(...)]"
                };
                violations.push(format!(
                    "line {line}: forbidden `{kind}` for `{lint}` in production code"
                ));
            }
        }
    }
}

/// Returns true only when a `cfg`/`cfg_attr` predicate strictly requires `test`
/// (e.g. `test` or `all(..., test, ...)` — never `any(test, ...)` or `not(...)`).
fn is_strictly_test_cfg_predicate(pred: &str) -> bool {
    if pred == "test" {
        return true;
    }
    if let Some(inner) = pred.strip_prefix("all(").and_then(|s| s.strip_suffix(')')) {
        return split_top_level_commas(inner)
            .iter()
            .any(|part| is_strictly_test_cfg_predicate(part));
    }
    false
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;

    while i < bytes.len() {
        if let Some((next_i, _)) = try_skip_raw_string(bytes, i) {
            i = next_i;
            continue;
        }
        if bytes[i] == b'"' {
            let (next_i, _) = skip_quoted_string(bytes, i);
            i = next_i;
            continue;
        }
        if bytes[i] == b'\''
            && let Some((next_i, _)) = try_skip_char_literal(bytes, i)
        {
            i = next_i;
            continue;
        }
        match bytes[i] {
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b',' if paren_depth == 0 && bracket_depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&s[start..]);
    parts
}

fn is_cfg_test_attr(body: &str) -> bool {
    let compact = compact_code_ignoring_strings(body);
    compact
        .strip_prefix("cfg(")
        .and_then(|s| s.strip_suffix(')'))
        .is_some_and(is_strictly_test_cfg_predicate)
}

fn contains_lint_token(args: &str, lint: &str) -> bool {
    split_top_level_commas(args).into_iter().any(|part| {
        let trimmed = part.trim();
        trimmed == lint || trimmed.starts_with(&format!("{lint}("))
    })
}

/// Checks `reason = "..."` or `reason = r#"..."#` inside a comment-stripped, compacted `expect(...)` arg list.
fn has_non_empty_reason(compact_args: &str) -> bool {
    for part in split_top_level_commas(compact_args) {
        let Some(val) = part.strip_prefix("reason=") else {
            continue;
        };
        let bytes = val.as_bytes();
        if bytes.first() == Some(&b'"') {
            let mut j = 1usize;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b'"' {
                    return !val[1..j].trim().is_empty();
                }
                j += 1;
            }
            return false;
        }
        if bytes.first() == Some(&b'r') {
            let mut hashes = 0usize;
            let mut j = 1usize;
            while bytes.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if bytes.get(j) == Some(&b'"') {
                let start = j + 1;
                let suffix = format!("\"{}", "#".repeat(hashes));
                if let Some(content) = val[start..].strip_suffix(&suffix) {
                    return !content.trim().is_empty();
                }
            }
        }
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Removes whitespace and comments outside string/raw-string/char literals inside an attribute body.
fn compact_code_ignoring_strings(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let (next_i, _) = skip_block_comment(bytes, i);
            i = next_i;
            continue;
        }
        if let Some((next_i, _)) = try_skip_raw_string(bytes, i) {
            out.push_str(&s[i..next_i]);
            i = next_i;
            continue;
        }
        // Normalize raw identifiers (`r#allow`, `clippy::r#disallowed_methods`) so they cannot evade lint matching.
        if b == b'r'
            && (i == 0 || !is_ident_byte(bytes[i - 1]))
            && bytes.get(i + 1) == Some(&b'#')
            && bytes
                .get(i + 2)
                .is_some_and(|next| next.is_ascii_alphabetic() || *next == b'_')
        {
            i += 2;
            continue;
        }
        if b == b'"' {
            let (next_i, _) = skip_quoted_string(bytes, i);
            out.push_str(&s[i..next_i]);
            i = next_i;
            continue;
        }
        if b == b'\''
            && let Some((next_i, _)) = try_skip_char_literal(bytes, i)
        {
            out.push_str(&s[i..next_i]);
            i = next_i;
            continue;
        }
        if !b.is_ascii_whitespace() {
            if b.is_ascii() {
                out.push(b as char);
                i += 1;
            } else if let Some(ch) = s[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    out
}

fn skip_block_comment(bytes: &[u8], start: usize) -> (usize, usize) {
    let mut i = start + 2;
    let mut depth = 1usize;
    let mut lines = 0usize;
    while i < bytes.len() && depth > 0 {
        if bytes[i] == b'\n' {
            lines += 1;
            i += 1;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    (i, lines)
}

fn skip_quoted_string(bytes: &[u8], start: usize) -> (usize, usize) {
    let mut i = start + 1;
    let mut lines = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    lines += 1;
                }
                i += 2;
            }
            b'"' => return (i + 1, lines),
            b'\n' => {
                lines += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    (bytes.len(), lines)
}

fn try_skip_raw_string(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    if start > 0 && is_ident_byte(bytes[start - 1]) {
        return None;
    }
    let mut i = start;
    if matches!(bytes.get(i), Some(b'b' | b'c')) && bytes.get(i + 1) == Some(&b'r') {
        i += 2;
    } else if bytes.get(i) == Some(&b'r') {
        i += 1;
    } else {
        return None;
    }
    let mut hashes = 0usize;
    while bytes.get(i) == Some(&b'#') {
        hashes += 1;
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    let mut lines = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            lines += 1;
            i += 1;
        } else if bytes[i] == b'"' {
            let mut matched = 0usize;
            while matched < hashes && bytes.get(i + 1 + matched) == Some(&b'#') {
                matched += 1;
            }
            if matched == hashes {
                return Some((i + 1 + hashes, lines));
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    Some((bytes.len(), lines))
}

fn try_skip_char_literal(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut i = start + 1;
    if i >= bytes.len() {
        return None;
    }
    if bytes[i] == b'\\' {
        i += 2;
        while i < bytes.len() && bytes[i] != b'\'' && bytes[i] != b'\n' {
            i += 1;
        }
        if bytes.get(i) == Some(&b'\'') {
            return Some((i + 1, 0));
        }
        return None;
    }
    let rest = std::str::from_utf8(&bytes[i..]).ok()?;
    let ch = rest.chars().next()?;
    let end = i + ch.len_utf8();
    if bytes.get(end) == Some(&b'\'') {
        let added = usize::from(ch == '\n');
        Some((end + 1, added))
    } else {
        None
    }
}

fn extract_bracketed(bytes: &[u8], open_bracket: usize) -> (String, usize, usize) {
    let mut i = open_bracket + 1;
    let mut depth = 1usize;
    let mut lines = 0usize;
    let body_start = i;
    while i < bytes.len() && depth > 0 {
        let b = bytes[i];
        if b == b'\n' {
            lines += 1;
            i += 1;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let (next_i, added) = skip_block_comment(bytes, i);
            i = next_i;
            lines += added;
        } else if let Some((next_i, added)) = try_skip_raw_string(bytes, i) {
            i = next_i;
            lines += added;
        } else if b == b'"' {
            let (next_i, added) = skip_quoted_string(bytes, i);
            i = next_i;
            lines += added;
        } else if b == b'\''
            && let Some((next_i, added)) = try_skip_char_literal(bytes, i)
        {
            i = next_i;
            lines += added;
        } else if b == b'[' {
            depth += 1;
            i += 1;
        } else if b == b']' {
            depth -= 1;
            if depth == 0 {
                let body = String::from_utf8_lossy(&bytes[body_start..i]).into_owned();
                return (body, i + 1, lines);
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    let body = String::from_utf8_lossy(&bytes[body_start..]).into_owned();
    (body, bytes.len(), lines)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|e| format!("failed to read dir {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry error in {}: {e}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lint_suppression_scanner_enforces_production_rules_and_allows_cfg_test() {
        let good = r##"
// Comment mentioning #![allow(clippy::disallowed_methods)]
const DOC: &str = "#![allow(clippy::unwrap_used)]";

#[expect(clippy::disallowed_methods, reason = "opens regular file with O_NOFOLLOW | O_NONBLOCK")]
fn safe_open() {}

#[cfg(test)]
#[allow(clippy::disallowed_methods, clippy::unwrap_used)]
mod tests {
    fn t() {}
}
"##;
        assert_eq!(
            scan_production_lint_suppressions(good),
            Vec::<String>::new()
        );

        let bad_crate_allow = "#! [ allow ( clippy :: disallowed_methods ) ]\nfn f() {}\n";
        assert_eq!(scan_production_lint_suppressions(bad_crate_allow).len(), 1);

        let bad_prod_allow = "#[allow(clippy::disallowed_methods)]\nfn f() {}\n";
        assert_eq!(scan_production_lint_suppressions(bad_prod_allow).len(), 1);

        let bad_cfg_attr = "#[cfg_attr(unix, allow(clippy::disallowed_methods))]\nfn f() {}\n";
        assert_eq!(scan_production_lint_suppressions(bad_cfg_attr).len(), 1);

        let bad_no_reason = "#[expect(clippy::disallowed_methods)]\nfn f() {}\n";
        assert_eq!(scan_production_lint_suppressions(bad_no_reason).len(), 1);

        let bad_empty_reason =
            "#[expect(clippy::disallowed_methods, reason = \"   \")]\nfn f() {}\n";
        assert_eq!(scan_production_lint_suppressions(bad_empty_reason).len(), 1);

        let bad_after_test_mod = r"
#[cfg(test)]
mod tests {
    #[allow(clippy::disallowed_methods)]
    fn ok() {}
}

#[allow(clippy::disallowed_methods)]
fn leaked_into_prod() {}
";
        assert_eq!(
            scan_production_lint_suppressions(bad_after_test_mod).len(),
            1
        );
    }

    #[test]
    fn lint_suppression_scanner_blocks_adversarial_bypasses() {
        // Finding 2: #[expect(...)] on non-disallowed_methods lints & lint groups
        for case in [
            "#[expect(clippy::unwrap_used)]\nfn f() {}",
            "#![expect(clippy::unwrap_used)]\nfn f() {}",
            "#[expect(clippy::expect_used)]\nfn f() {}",
            "#[expect(clippy::panic)]\nfn f() {}",
            "#[expect(clippy::dbg_macro)]\nfn f() {}",
            "#[allow(clippy::dbg_macro)]\nfn f() {}",
            "#[allow(clippy::restriction)]\nfn f() {}",
            "#[expect(clippy::restriction)]\nfn f() {}",
            "#[allow(clippy::style)]\nfn f() {}",
            "#[expect(clippy::style)]\nfn f() {}",
            "#[expect(clippy::all)]\nfn f() {}",
            "#[expect(warnings)]\nfn f() {}",
        ] {
            assert_eq!(
                scan_production_lint_suppressions(case).len(),
                1,
                "expected violation for: {case}"
            );
        }

        // Finding 3: nested & multi-attribute cfg_attr
        for case in [
            "#[cfg_attr(all(), cfg_attr(all(), allow(clippy::disallowed_methods)))]\nfn f() {}",
            "#[cfg_attr(all(), inline, allow(clippy::disallowed_methods))]\nfn f() {}",
            "#[cfg_attr(all(), allow(clippy::disallowed_methods), inline)]\nfn f() {}",
            "#[cfg_attr(any(test, unix), allow(clippy::disallowed_methods))]\nfn f() {}",
        ] {
            assert_eq!(
                scan_production_lint_suppressions(case).len(),
                1,
                "expected cfg_attr violation for: {case}"
            );
        }
        assert_eq!(
            scan_production_lint_suppressions(
                "#[cfg_attr(all(test, unix), allow(clippy::disallowed_methods))]\nfn f() {}"
            ),
            Vec::<String>::new()
        );

        // Finding 4: #[cfg(test)] on struct field / enum variant must not leak to next item
        let struct_field_leak = r"
struct Marker {
    #[cfg(test)]
    _t: (),
}
#[allow(clippy::disallowed_methods)]
pub mod prod {
    pub fn f() {}
}
";
        assert_eq!(
            scan_production_lint_suppressions(struct_field_leak).len(),
            1
        );

        // Finding 5: whitespace and comments between `#`, `!`, and `[`
        for case in [
            "# ![allow(clippy::disallowed_methods)]\nfn f() {}",
            "# /* c */ [allow(clippy::disallowed_methods)]\nfn f() {}",
            "#! /* c */ [allow(clippy::disallowed_methods)]\nfn f() {}",
        ] {
            assert_eq!(
                scan_production_lint_suppressions(case).len(),
                1,
                "expected spaced/commented attribute violation for: {case}"
            );
        }

        // Finding 6: raw string inside preceding attribute must not blind scanner
        let raw_str_attr = r##"
#[doc = r#"\" " ] "#]
#[allow(clippy::disallowed_methods)]
fn evil() {}
"##;
        assert_eq!(scan_production_lint_suppressions(raw_str_attr).len(), 1);

        // Finding 7: comment bypass, UTF-8 non-ASCII safety, and raw-string reason support
        assert_eq!(
            scan_production_lint_suppressions(
                "#[expect(clippy::disallowed_methods /* reason = \"fake\" */)]\nfn f() {}"
            )
            .len(),
            1
        );
        assert_eq!(
            scan_production_lint_suppressions(
                "#[expect(clippy::disallowed_methods /* — UTF-8 em-dash */)]\nfn f() {}"
            )
            .len(),
            1
        );
        assert_eq!(
            scan_production_lint_suppressions(
                "#[expect(clippy::disallowed_methods, reason = r\"valid — UTF-8 reason\")]\nfn f() {}"
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn lint_suppression_scanner_handles_raw_idents_and_standalone_test_fn() {
        // Raw identifier normalization (`r#allow`, `clippy::r#disallowed_methods`)
        for case in [
            "#[allow(clippy::r#disallowed_methods)]\nfn f() {}",
            "#[allow(clippy::r#unwrap_used)]\nfn f() {}",
            "#[r#allow(clippy::disallowed_methods)]\nfn f() {}",
        ] {
            assert_eq!(
                scan_production_lint_suppressions(case).len(),
                1,
                "expected raw-ident violation for: {case}"
            );
        }

        // Standalone #[cfg(test)] fn with params still allows inner #[allow(...)] inside its body
        let standalone_test_fn = r"
#[cfg(test)]
fn helper(a: i32, b: i32) {
    #[allow(clippy::disallowed_methods)]
    let _ = (a, b);
}
";
        assert_eq!(
            scan_production_lint_suppressions(standalone_test_fn),
            Vec::<String>::new()
        );
    }
}
