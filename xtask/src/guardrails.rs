//! Deterministic offline guardrails executed in `cargo tier1` / `cargo tier2`.
//!
//! Covers three regression classes that previously slipped into late audits:
//! 1. Offline SPDX license policy enforcement against `deny.toml` (`[licenses].allow`).
//! 2. `skra-ffi` default library feature hygiene (preventing host CLI/bindgen crates
//!    from leaking into Android `cdylib` builds across normal/build deps and all targets).
//! 3. Production lint-suppression hygiene (delegated to [`crate::lint_scan`]).

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// Crates that belong strictly to the host `bindgen-cli` binary and must never enter
/// the default `skra-ffi` library (`cdylib`) dependency graph.
const FORBIDDEN_FFI_LIB_CRATES: &[&str] = &[
    "uniffi_bindgen",
    "clap",
    "clap_builder",
    "clap_derive",
    "cargo_metadata",
    "goblin",
    "askama",
    "weedle2",
];

/// Runs all offline deterministic guardrails against the workspace root.
pub(crate) fn run_all_guardrails(root: &Path) -> Result<(), String> {
    check_offline_licenses(root)?;
    check_ffi_feature_hygiene(root)?;
    crate::lint_scan::check_lint_suppression_hygiene(root)?;
    Ok(())
}

/// Validates every package in `cargo metadata --all-features --format-version 1 --locked`
/// for the root workspace against the `[licenses].allow` list in `deny.toml`.
pub(crate) fn check_offline_licenses(root: &Path) -> Result<(), String> {
    check_offline_licenses_for_dir(root, root, "workspace")
}

/// Validates every package in `cargo metadata --all-features --format-version 1 --locked`
/// for `manifest_dir` against the `[licenses].allow` list in `<root>/deny.toml`.
pub(crate) fn check_offline_licenses_for_dir(
    root: &Path,
    manifest_dir: &Path,
    label: &str,
) -> Result<(), String> {
    let deny_path = root.join("deny.toml");
    let deny_src = fs::read_to_string(&deny_path)
        .map_err(|e| format!("failed to read {}: {e}", deny_path.display()))?;
    let allowed = parse_deny_toml_allowed_licenses(&deny_src)?;

    let mut meta_args = vec![
        "metadata",
        "--all-features",
        "--format-version",
        "1",
        "--locked",
    ];
    if env::var_os("CARGO_NET_OFFLINE").is_some() {
        meta_args.push("--offline");
    }
    let output = Command::new(cargo_bin())
        .current_dir(manifest_dir)
        .args(&meta_args)
        .output()
        .map_err(|e| format!("failed to run `cargo metadata` ({label}): {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "`cargo metadata --all-features --locked` exited with {}: {stderr}",
            output.status
        ));
    }

    let meta: Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("failed to parse `cargo metadata` JSON: {e}"))?;
    let packages = meta
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| "`cargo metadata` output missing `packages` array".to_owned())?;
    if packages.is_empty() {
        return Err("`cargo metadata` returned 0 packages".to_owned());
    }

    let mut violations = Vec::new();
    for pkg in packages {
        let name = pkg
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("<unknown>");
        let version = pkg
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("<unknown>");
        match pkg.get("license").and_then(Value::as_str) {
            Some(expr) if !expr.trim().is_empty() => match eval_spdx_expression(expr, &allowed) {
                Ok(true) => {}
                Ok(false) => violations.push(format!(
                    "  {name} v{version}: license `{expr}` is not permitted by deny.toml"
                )),
                Err(err) => violations.push(format!(
                    "  {name} v{version}: failed to parse SPDX expression `{expr}`: {err}"
                )),
            },
            _ => violations.push(format!(
                "  {name} v{version}: missing `license` field in Cargo.toml"
            )),
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "offline license guardrail failed ({} violation(s)):\n{}",
            violations.len(),
            violations.join("\n")
        ));
    }
    println!(
        "    verified {} {label} crate licenses offline against deny.toml (--all-features)",
        packages.len()
    );
    Ok(())
}

/// Ensures `skra-ffi` normal + build dependencies across all targets (both default features
/// and `--no-default-features`) exclude host CLI/bindgen crates so Android `cdylib` builds
/// stay lean and portable.
pub(crate) fn check_ffi_feature_hygiene(root: &Path) -> Result<(), String> {
    for (label, extra_args) in [
        ("default features", &[][..]),
        ("--no-default-features", &["--no-default-features"][..]),
    ] {
        let mut args = vec![
            "tree",
            "-p",
            "skra-ffi",
            "--edges",
            "normal,build",
            "--target",
            "all",
            "--prefix",
            "none",
            "--format",
            "{p}",
            "--locked",
        ];
        if env::var_os("CARGO_NET_OFFLINE").is_some() {
            args.push("--offline");
        }
        args.extend_from_slice(extra_args);

        let output = Command::new(cargo_bin())
            .current_dir(root)
            .args(&args)
            .output()
            .map_err(|e| format!("failed to run `cargo tree` ({label}): {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "`cargo tree` ({label}) exited with {}: {stderr}",
                output.status
            ));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        validate_ffi_tree_output(&stdout, label)?;
    }

    println!(
        "    verified skra-ffi default & --no-default-features library graph hygiene (normal+build, all targets)"
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// `deny.toml` `[licenses].allow` parser
// ---------------------------------------------------------------------------

fn parse_deny_toml_allowed_licenses(src: &str) -> Result<BTreeSet<String>, String> {
    let mut in_licenses_section = false;
    let mut collecting_array = false;
    let mut array_buf = String::new();

    for raw_line in src.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if !collecting_array && line.starts_with('[') && line.ends_with(']') {
            let section = line[1..line.len() - 1].trim();
            in_licenses_section = section == "licenses";
            continue;
        }
        if !in_licenses_section {
            continue;
        }
        if collecting_array {
            array_buf.push('\n');
            array_buf.push_str(line);
            if array_has_closing_bracket(&array_buf) {
                break;
            }
        } else if let Some((key, rhs)) = line.split_once('=')
            && key.trim() == "allow"
        {
            let rhs = rhs.trim();
            if !rhs.starts_with('[') {
                return Err("deny.toml `[licenses].allow` must be an array".to_owned());
            }
            collecting_array = true;
            array_buf.push_str(rhs);
            if array_has_closing_bracket(&array_buf) {
                break;
            }
        }
    }

    if array_buf.is_empty() {
        return Err("deny.toml missing `[licenses]` `allow = [...]` list".to_owned());
    }

    let allowed = parse_toml_string_array(&array_buf)?;
    if allowed.is_empty() {
        return Err("deny.toml `[licenses].allow` list is empty".to_owned());
    }
    Ok(allowed)
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_double = false;
    let mut in_single = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'#' => return &line[..i],
                _ => {}
            }
        }
        i += 1;
    }
    line
}

fn array_has_closing_bracket(buf: &str) -> bool {
    let bytes = buf.as_bytes();
    let mut i = 0;
    let mut in_double = false;
    let mut in_single = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b']' => return true,
                _ => {}
            }
        }
        i += 1;
    }
    false
}

fn parse_toml_string_array(src: &str) -> Result<BTreeSet<String>, String> {
    let mut chars = src.chars().peekable();
    while chars.peek().is_some_and(|c| c.is_whitespace()) {
        chars.next();
    }
    if chars.next() != Some('[') {
        return Err("expected `[` starting `[licenses].allow` array".to_owned());
    }

    let mut out = BTreeSet::new();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek().copied() {
            Some(']') => {
                chars.next();
                break;
            }
            Some('"') => {
                chars.next();
                let mut item = String::new();
                let mut closed = false;
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => {
                            let esc = chars
                                .next()
                                .ok_or_else(|| "unterminated escape in deny.toml".to_owned())?;
                            item.push(esc);
                        }
                        '"' => {
                            closed = true;
                            break;
                        }
                        other => item.push(other),
                    }
                }
                if !closed {
                    return Err("unterminated double-quoted string in deny.toml".to_owned());
                }
                out.insert(item);
            }
            Some('\'') => {
                chars.next();
                let mut item = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    item.push(c);
                }
                if !closed {
                    return Err("unterminated single-quoted string in deny.toml".to_owned());
                }
                out.insert(item);
            }
            Some(other) => {
                return Err(format!(
                    "unexpected character `{other}` in deny.toml `[licenses].allow`"
                ));
            }
            None => {
                return Err("unterminated `[licenses].allow` array in deny.toml".to_owned());
            }
        }

        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek().copied() {
            Some(',') => {
                chars.next();
            }
            Some(']') => {
                chars.next();
                break;
            }
            Some(other) => {
                return Err(format!(
                    "expected `,` or `]` in deny.toml `[licenses].allow`, found `{other}`"
                ));
            }
            None => {
                return Err("unterminated `[licenses].allow` array in deny.toml".to_owned());
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Recursive-descent SPDX expression evaluator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum SpdxToken {
    LParen,
    RParen,
    Or,
    And,
    With,
    Ident(String),
}

fn tokenize_spdx(expr: &str) -> Result<Vec<SpdxToken>, String> {
    let mut tokens = Vec::new();
    let mut chars = expr.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            '(' => {
                chars.next();
                tokens.push(SpdxToken::LParen);
            }
            ')' => {
                chars.next();
                tokens.push(SpdxToken::RParen);
            }
            '/' => {
                chars.next();
                tokens.push(SpdxToken::Or);
            }
            c if is_spdx_ident_char(c) => {
                let mut ident = String::new();
                while let Some(&ch) = chars.peek() {
                    if is_spdx_ident_char(ch) {
                        ident.push(ch);
                        chars.next();
                    } else {
                        break;
                    }
                }
                match ident.as_str() {
                    "OR" => tokens.push(SpdxToken::Or),
                    "AND" => tokens.push(SpdxToken::And),
                    "WITH" => tokens.push(SpdxToken::With),
                    _ => tokens.push(SpdxToken::Ident(ident)),
                }
            }
            other => {
                return Err(format!("unexpected character `{other}` in SPDX expression"));
            }
        }
    }
    Ok(tokens)
}

fn is_spdx_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '+' | ':')
}

struct SpdxParser<'a> {
    tokens: &'a [SpdxToken],
    pos: usize,
    allowed: &'a BTreeSet<String>,
}

impl SpdxParser<'_> {
    fn parse_or(&mut self) -> Result<bool, String> {
        let mut lhs = self.parse_and()?;
        while matches!(self.tokens.get(self.pos), Some(SpdxToken::Or)) {
            self.pos += 1;
            let rhs = self.parse_and()?;
            lhs = lhs || rhs;
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<bool, String> {
        let mut lhs = self.parse_primary()?;
        while matches!(self.tokens.get(self.pos), Some(SpdxToken::And)) {
            self.pos += 1;
            let rhs = self.parse_primary()?;
            lhs = lhs && rhs;
        }
        Ok(lhs)
    }

    fn parse_primary(&mut self) -> Result<bool, String> {
        match self.tokens.get(self.pos) {
            Some(SpdxToken::LParen) => {
                self.pos += 1;
                let inner = self.parse_or()?;
                if !matches!(self.tokens.get(self.pos), Some(SpdxToken::RParen)) {
                    return Err("missing closing `)` in SPDX expression".to_owned());
                }
                self.pos += 1;
                Ok(inner)
            }
            Some(SpdxToken::Ident(id)) => {
                self.pos += 1;
                if matches!(self.tokens.get(self.pos), Some(SpdxToken::With)) {
                    self.pos += 1;
                    match self.tokens.get(self.pos) {
                        Some(SpdxToken::Ident(exc)) => {
                            self.pos += 1;
                            let combined = format!("{id} WITH {exc}");
                            Ok(self.allowed.contains(&combined))
                        }
                        _ => Err("expected exception identifier after `WITH`".to_owned()),
                    }
                } else {
                    Ok(self.allowed.contains(id))
                }
            }
            Some(other) => Err(format!("unexpected token `{other:?}` in SPDX expression")),
            None => Err("unexpected end of SPDX expression".to_owned()),
        }
    }
}

fn eval_spdx_expression(expr: &str, allowed: &BTreeSet<String>) -> Result<bool, String> {
    let tokens = tokenize_spdx(expr)?;
    if tokens.is_empty() {
        return Err("empty SPDX expression".to_owned());
    }
    let mut parser = SpdxParser {
        tokens: &tokens,
        pos: 0,
        allowed,
    };
    let res = parser.parse_or()?;
    if parser.pos != tokens.len() {
        return Err(format!(
            "unexpected trailing token `{:?}` in SPDX expression",
            tokens[parser.pos]
        ));
    }
    Ok(res)
}

// ---------------------------------------------------------------------------
// `skra-ffi` dependency tree validator
// ---------------------------------------------------------------------------

fn validate_ffi_tree_output(stdout: &str, label: &str) -> Result<(), String> {
    let mut saw_root = false;
    let mut forbidden_hits = BTreeSet::new();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(pkg_name) = trimmed.split_whitespace().next() else {
            continue;
        };
        if pkg_name == "skra-ffi" {
            saw_root = true;
        }
        if FORBIDDEN_FFI_LIB_CRATES.contains(&pkg_name) {
            forbidden_hits.insert(trimmed.to_owned());
        }
    }

    if !saw_root {
        return Err(format!(
            "skra-ffi feature-hygiene check ({label}): `cargo tree` output did not contain `skra-ffi`"
        ));
    }
    if !forbidden_hits.is_empty() {
        let list: Vec<String> = forbidden_hits
            .into_iter()
            .map(|h| format!("  {h}"))
            .collect();
        return Err(format!(
            "skra-ffi ({label}) leaks forbidden CLI/bindgen crates into library graph:\n{}",
            list.join("\n")
        ));
    }
    Ok(())
}

fn cargo_bin() -> String {
    env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn default_allowed() -> BTreeSet<String> {
        [
            "Apache-2.0",
            "MIT",
            "BSD-2-Clause",
            "BSD-3-Clause",
            "ISC",
            "Zlib",
            "Unicode-3.0",
            "CDLA-Permissive-2.0",
            "MPL-2.0",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    }

    #[test]
    fn deny_toml_parser_reads_multiline_allow_list_with_comments() {
        let sample = r#"
[advisories]
yanked = "deny"

[licenses]
version = 2
allow = [
    "Apache-2.0", # inline comment
    "MIT",
    # full-line comment with "GPL-3.0" inside
    'BSD-3-Clause',
]

[bans]
wildcards = "deny"
"#;
        let parsed = parse_deny_toml_allowed_licenses(sample).unwrap();
        assert_eq!(parsed.len(), 3);
        assert!(parsed.contains("Apache-2.0"));
        assert!(parsed.contains("MIT"));
        assert!(parsed.contains("BSD-3-Clause"));
        assert!(!parsed.contains("GPL-3.0"));
    }

    #[test]
    fn spdx_evaluator_handles_precedence_with_and_slashes() {
        let allowed = default_allowed();
        assert!(eval_spdx_expression("Apache-2.0 OR MIT", &allowed).unwrap());
        assert!(eval_spdx_expression("MIT/Apache-2.0", &allowed).unwrap());
        assert!(eval_spdx_expression("Apache-2.0 / MIT", &allowed).unwrap());
        assert!(eval_spdx_expression("(Apache-2.0 OR MIT) AND BSD-3-Clause", &allowed).unwrap());
        assert!(eval_spdx_expression("(MIT OR Apache-2.0) AND Unicode-3.0", &allowed).unwrap());
        assert!(
            eval_spdx_expression(
                "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
                &allowed
            )
            .unwrap()
        );
        assert!(eval_spdx_expression("MPL-2.0", &allowed).unwrap());
        assert!(eval_spdx_expression("Unlicense OR MIT", &allowed).unwrap());

        // Rejections (fail closed!)
        assert!(!eval_spdx_expression("GPL-3.0-only", &allowed).unwrap());
        assert!(!eval_spdx_expression("Apache-2.0 WITH LLVM-exception", &allowed).unwrap());
        assert!(!eval_spdx_expression("(MIT OR Apache-2.0) AND GPL-3.0-only", &allowed).unwrap());
        assert!(!eval_spdx_expression("MIT AND GPL-3.0-only", &allowed).unwrap());
        assert!(eval_spdx_expression("MIT OR", &allowed).is_err());
        assert!(eval_spdx_expression("(MIT OR Apache-2.0", &allowed).is_err());
        assert!(eval_spdx_expression("", &allowed).is_err());
    }

    #[test]
    fn ffi_tree_validator_blocks_bindgen_and_clap() {
        let clean =
            "skra-ffi v0.1.0 (/repo/crates/skra-ffi)\nuniffi v0.29.5\nuniffi_core v0.29.5\n";
        assert!(validate_ffi_tree_output(clean, "default").is_ok());

        let leaked =
            "skra-ffi v0.1.0 (/repo/crates/skra-ffi)\nuniffi_bindgen v0.29.5\nclap v4.5.0\n";
        let err = validate_ffi_tree_output(leaked, "default").unwrap_err();
        assert!(err.contains("uniffi_bindgen"));
        assert!(err.contains("clap"));

        assert!(validate_ffi_tree_output("", "default").is_err());
    }
}
