//! Verification gate for the isolated native GPUI desktop workspace (`apps/desktop/`).
//!
//! Enforces the same quality, license, file-size, and lint-suppression standards on
//! `apps/desktop` that `cargo tier1` / `tier2` enforce on the root Rust core workspace.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::{
    HARD_MAX_SRC_LINES, SOFT_MAX_SRC_LINES, cargo_bin, collect_rs_files, guardrails,
    has_cargo_subcommand, lint_scan,
};

/// Runs the full verification suite for `apps/desktop/`:
/// 1. `clippy.toml` parity with repository root
/// 2. Production file-size cap (1,200 lines)
/// 3. Lint-suppression hygiene (`lint_scan`)
/// 4. Offline SPDX license check against root `deny.toml`
/// 5. `rustfmt --check`
/// 6. `clippy --all-targets -D warnings` (plus `headless-preview` feature)
/// 7. `cargo test` (unit tests + cross-platform `TestWindowExt` semantic UI tests)
/// 8. `cargo-deny` & `cargo-audit` (when installed or in CI)
pub(crate) fn run_desktop_check(root: &Path) -> Result<(), String> {
    let desktop_dir = root.join("apps").join("desktop");
    if !desktop_dir.join("Cargo.toml").is_file() {
        return Err(format!(
            "desktop workspace not found at {}",
            desktop_dir.display()
        ));
    }

    let in_ci = env::var_os("CI").is_some();
    let offline = env::var_os("CARGO_NET_OFFLINE").is_some();

    println!("==> [Desktop] Verifying apps/desktop/clippy.toml parity with root clippy.toml");
    check_clippy_toml_sync(root, &desktop_dir)?;

    println!("==> [Desktop] Checking production file sizes (max {HARD_MAX_SRC_LINES} lines)");
    check_desktop_file_sizes(root, &desktop_dir)?;

    println!("==> [Desktop] Checking lint-suppression hygiene");
    lint_scan::check_lint_suppression_in_dir(root, &desktop_dir.join("src"), "desktop")?;

    println!("==> [Desktop] Checking desktop UI cursor hygiene (no cursor_pointer on controls)");
    check_desktop_cursor_hygiene(root, &desktop_dir)?;

    println!("==> [Desktop] Checking squircle shadow/overflow hygiene");
    check_desktop_squircle_overflow_hygiene(root, &desktop_dir)?;

    println!("==> [Desktop] Checking UI component docs against apps/desktop/src/ui/ (anti-drift)");
    check_desktop_component_docs(root, &desktop_dir)?;

    println!("==> [Desktop] Checking offline SPDX licenses against root deny.toml");
    guardrails::check_offline_licenses_for_dir(root, &desktop_dir, "desktop")?;

    println!("==> [Desktop] Checking formatting (rustfmt)");
    run_cargo_in_dir(&desktop_dir, &["fmt", "--all", "--", "--check"])?;

    println!("==> [Desktop] Checking production binaries without dev/test-support features");
    let mut prod_check_args = vec!["check", "--lib", "--bins"];
    if in_ci {
        prod_check_args.push("--locked");
    }
    if offline {
        prod_check_args.push("--offline");
    }
    run_cargo_in_dir(&desktop_dir, &prod_check_args)?;

    println!("==> [Desktop] Running Clippy (-D warnings)");
    let mut clippy_args = vec!["clippy", "--all-targets"];
    if in_ci {
        clippy_args.push("--locked");
    }
    if offline {
        clippy_args.push("--offline");
    }
    clippy_args.extend(["--", "-D", "warnings"]);
    run_cargo_in_dir(&desktop_dir, &clippy_args)?;

    println!("==> [Desktop] Running Clippy on headless-preview binary (-D warnings)");
    let mut preview_clippy = vec![
        "clippy",
        "--features",
        "headless-preview",
        "--bin",
        "skra-desktop-preview",
    ];
    if in_ci {
        preview_clippy.push("--locked");
    }
    if offline {
        preview_clippy.push("--offline");
    }
    preview_clippy.extend(["--", "-D", "warnings"]);
    run_cargo_in_dir(&desktop_dir, &preview_clippy)?;

    println!("==> [Desktop] Running unit & TestWindowExt UI tests");
    let mut test_args = vec!["test", "--lib", "--tests"];
    if in_ci {
        test_args.push("--locked");
    }
    if offline {
        test_args.push("--offline");
    }
    run_cargo_in_dir(&desktop_dir, &test_args)?;

    run_desktop_supply_chain_checks(root, &desktop_dir, in_ci, offline)?;

    println!("==> [Desktop] All checks passed.");
    Ok(())
}

fn run_desktop_supply_chain_checks(
    root: &Path,
    desktop_dir: &Path,
    in_ci: bool,
    offline: bool,
) -> Result<(), String> {
    if env::var_os("SKRA_SKIP_SUPPLY_CHAIN").is_some() {
        println!("==> [Desktop] Skipping cargo-deny/cargo-audit (SKRA_SKIP_SUPPLY_CHAIN set)");
        return Ok(());
    }

    if has_cargo_subcommand("deny") {
        println!("==> [Desktop] Running cargo-deny against root deny.toml");
        let deny_cfg = root.join("deny.toml");
        let deny_cfg_str = deny_cfg.to_string_lossy().into_owned();
        let mut deny_args = vec!["deny", "--config", &deny_cfg_str, "check"];
        if offline {
            deny_args.push("--offline");
        }
        run_cargo_in_dir(desktop_dir, &deny_args)?;
    } else if in_ci {
        return Err(
            "cargo-deny is required in CI (install via `cargo install --locked cargo-deny`)"
                .to_owned(),
        );
    } else {
        println!("==> [Desktop] Skipping cargo-deny (not installed locally)");
    }

    if has_cargo_subcommand("audit") {
        if offline {
            println!("==> [Desktop] Skipping cargo-audit (CARGO_NET_OFFLINE is set)");
        } else {
            println!("==> [Desktop] Running cargo-audit");
            run_cargo_in_dir(desktop_dir, &["audit"])?;
        }
    } else if in_ci {
        return Err(
            "cargo-audit is required in CI (install via `cargo install --locked cargo-audit`)"
                .to_owned(),
        );
    } else {
        println!("==> [Desktop] Skipping cargo-audit (not installed locally)");
    }

    Ok(())
}

fn check_clippy_toml_sync(root: &Path, desktop_dir: &Path) -> Result<(), String> {
    let root_cfg = fs::read_to_string(root.join("clippy.toml"))
        .map_err(|e| format!("failed reading root clippy.toml: {e}"))?;
    let desktop_cfg = fs::read_to_string(desktop_dir.join("clippy.toml"))
        .map_err(|e| format!("failed reading apps/desktop/clippy.toml: {e}"))?;
    if root_cfg != desktop_cfg {
        return Err(
            "apps/desktop/clippy.toml has drifted from root clippy.toml — synchronize them"
                .to_owned(),
        );
    }
    Ok(())
}

fn check_desktop_file_sizes(root: &Path, desktop_dir: &Path) -> Result<(), String> {
    let mut rs_files = Vec::new();
    collect_rs_files(&desktop_dir.join("src"), &mut rs_files)?;
    rs_files.sort();

    let mut violations = Vec::new();
    for path in rs_files {
        let content = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let line_count = content.lines().count();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if line_count > HARD_MAX_SRC_LINES {
            violations.push(format!(
                "  {} ({line_count} lines > {HARD_MAX_SRC_LINES} max)",
                rel.display()
            ));
        } else if line_count > SOFT_MAX_SRC_LINES {
            println!(
                "    note: {} has {line_count} lines (approaching {HARD_MAX_SRC_LINES}-line cap)",
                rel.display()
            );
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "desktop production source file line limit exceeded:\n{}",
            violations.join("\n")
        ));
    }
    Ok(())
}

fn check_desktop_cursor_hygiene(root: &Path, desktop_dir: &Path) -> Result<(), String> {
    let mut rs_files = Vec::new();
    collect_rs_files(&desktop_dir.join("src"), &mut rs_files)?;
    rs_files.sort();

    let mut violations = Vec::new();
    for path in &rs_files {
        let content = fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let rel = path.strip_prefix(root).unwrap_or(path);
        for (line_no, snippet) in scan_forbidden_cursor_pointer(&content) {
            violations.push(format!(
                "  {}:{line_no}: forbidden `.cursor_pointer()` on desktop UI ({snippet})",
                rel.display()
            ));
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "desktop cursor guardrail failed (use native default arrow cursor; add `// skra-allow-external-link-cursor` only on external web links):\n{}",
            violations.join("\n")
        ));
    }
    println!(
        "    verified native arrow cursor hygiene across {} desktop production source files",
        rs_files.len()
    );
    Ok(())
}

/// Scans Rust source lines for `.cursor_pointer(` calls outside line comments unless the line
/// explicitly carries `// skra-allow-external-link-cursor` (external web links only).
fn scan_forbidden_cursor_pointer(src: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (idx, line) in src.lines().enumerate() {
        if line.contains("skra-allow-external-link-cursor") {
            continue;
        }
        let code_part = match line.find("//") {
            Some(pos) => &line[..pos],
            None => line,
        };
        if code_part.contains(".cursor_pointer(") {
            out.push((idx + 1, line.trim().to_owned()));
        }
    }
    out
}

fn check_desktop_squircle_overflow_hygiene(root: &Path, desktop_dir: &Path) -> Result<(), String> {
    let mut rs_files = Vec::new();
    collect_rs_files(&desktop_dir.join("src"), &mut rs_files)?;
    rs_files.sort();

    let mut violations = Vec::new();
    for path in &rs_files {
        let content = fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let rel = path.strip_prefix(root).unwrap_or(path);
        for (line_no, snippet) in scan_squircle_overflow_chains(&content) {
            violations.push(format!(
                "  {}:{line_no}: forbidden `.overflow_*()` directly on a squircle container ({snippet})",
                rel.display()
            ));
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "desktop squircle overflow guardrail failed (put `.overflow_*()` on an inner child div so drop shadows & squircle backgrounds are never clipped or scrolled):\n{}",
            violations.join("\n")
        ));
    }
    println!(
        "    verified squircle shadow/overflow hygiene across {} desktop production source files",
        rs_files.len()
    );
    Ok(())
}

/// Detects `.overflow_hidden(` / `.overflow_*_scroll(` chained directly on a squircle container
/// builder (`squircle_box(`, `level1_card(`, `level1_surface_with_fill(`, `workspace_frame(`)
/// before `.child(` or `;`.
fn scan_squircle_overflow_chains(src: &str) -> Vec<(usize, String)> {
    const STARTERS: [&str; 4] = [
        "squircle_box(",
        "level1_card(",
        "level1_surface_with_fill(",
        "workspace_frame(",
    ];
    const FORBIDDEN: [&str; 6] = [
        ".overflow_hidden(",
        ".overflow_x_hidden(",
        ".overflow_y_hidden(",
        ".overflow_scroll(",
        ".overflow_x_scroll(",
        ".overflow_y_scroll(",
    ];

    let mut out = Vec::new();
    let mut in_chain = false;
    for (idx, line) in src.lines().enumerate() {
        let code = match line.find("//") {
            Some(pos) => &line[..pos],
            None => line,
        };
        if STARTERS.iter().any(|s| code.contains(s)) {
            in_chain = true;
        }
        if in_chain {
            let child_pos = code.find(".child(");
            let check_slice = match child_pos {
                Some(p) => &code[..p],
                None => code,
            };
            if FORBIDDEN.iter().any(|f| check_slice.contains(f)) {
                out.push((idx + 1, line.trim().to_owned()));
            }
            if child_pos.is_some() || code.contains(';') {
                in_chain = false;
            }
        }
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
struct ComponentMeta {
    module: String,
    source: String,
    symbols: Vec<String>,
}

fn check_desktop_component_docs(root: &Path, desktop_dir: &Path) -> Result<(), String> {
    let agents_path = desktop_dir.join("AGENTS.md");
    let agents_md = fs::read_to_string(&agents_path)
        .map_err(|e| format!("missing {}: {e}", agents_path.display()))?;
    if !agents_md.contains("11-ui-components.md") {
        return Err(
            "apps/desktop/AGENTS.md must reference specs/architecture/11-ui-components.md"
                .to_owned(),
        );
    }

    let doc_path = root
        .join("specs")
        .join("architecture")
        .join("11-ui-components.md");
    let doc = fs::read_to_string(&doc_path)
        .map_err(|e| format!("missing {}: {e}", doc_path.display()))?;

    let (metas, pending) = parse_component_doc_markers(&doc)?;
    let discovered = discover_ui_modules(&desktop_dir.join("src").join("ui"))?;
    validate_component_doc_sync(root, &metas, &pending, &discovered)?;

    println!(
        "    verified {} documented + {} pending desktop UI component modules against src/ui/",
        metas.len(),
        pending.len()
    );
    Ok(())
}

fn discover_ui_modules(ui_dir: &Path) -> Result<BTreeSet<String>, String> {
    let mut modules = BTreeSet::new();
    let entries =
        fs::read_dir(ui_dir).map_err(|e| format!("failed to read {}: {e}", ui_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read dir entry: {e}"))?;
        let path = entry.path();
        if path.is_file()
            && path.extension().and_then(|ext| ext.to_str()) == Some("rs")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            && stem != "mod"
        {
            modules.insert(stem.to_owned());
        } else if path.is_dir()
            && path.join("mod.rs").is_file()
            && let Some(name) = path.file_name().and_then(|s| s.to_str())
        {
            modules.insert(name.to_owned());
        }
    }
    Ok(modules)
}

fn parse_component_doc_markers(
    doc: &str,
) -> Result<(Vec<ComponentMeta>, BTreeSet<String>), String> {
    let mut metas = Vec::new();
    let mut pending = BTreeSet::new();

    for (idx, line) in doc.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("<!-- ui-modules-pending:")
            .and_then(|s| s.strip_suffix("-->"))
        {
            for item in rest.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                pending.insert(item.to_owned());
            }
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("<!-- component-meta:")
            .and_then(|s| s.strip_suffix("-->"))
        {
            let mut module = None;
            let mut source = None;
            let mut symbols = Vec::new();
            for token in rest.split_whitespace() {
                if let Some(v) = token.strip_prefix("module=") {
                    module = Some(v.to_owned());
                } else if let Some(v) = token.strip_prefix("source=") {
                    source = Some(v.to_owned());
                } else if let Some(v) = token.strip_prefix("symbols=") {
                    symbols = v
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect();
                } else {
                    return Err(format!(
                        "11-ui-components.md:{}: unknown component-meta field `{token}`",
                        idx + 1
                    ));
                }
            }
            let Some(module) = module else {
                return Err(format!(
                    "11-ui-components.md:{}: component-meta missing `module=`",
                    idx + 1
                ));
            };
            let Some(source) = source else {
                return Err(format!(
                    "11-ui-components.md:{}: component-meta for `{module}` missing `source=`",
                    idx + 1
                ));
            };
            if symbols.is_empty() {
                return Err(format!(
                    "11-ui-components.md:{}: component-meta for `{module}` must list at least one public symbol",
                    idx + 1
                ));
            }
            metas.push(ComponentMeta {
                module,
                source,
                symbols,
            });
        }
    }

    Ok((metas, pending))
}

fn validate_component_doc_sync(
    root: &Path,
    metas: &[ComponentMeta],
    pending: &BTreeSet<String>,
    discovered: &BTreeSet<String>,
) -> Result<(), String> {
    let mut violations = Vec::new();
    let mut documented = BTreeSet::new();

    for meta in metas {
        if !documented.insert(meta.module.clone()) {
            violations.push(format!(
                "  duplicate component-meta entry for module `{}`",
                meta.module
            ));
            continue;
        }
        if pending.contains(&meta.module) {
            violations.push(format!(
                "  module `{}` is listed in both component-meta and ui-modules-pending",
                meta.module
            ));
        }
        let source_path = root.join(&meta.source);
        if !source_path.is_file() {
            violations.push(format!(
                "  module `{}` references missing source `{}`",
                meta.module, meta.source
            ));
            continue;
        }
        let bundle = read_module_source_bundle(&source_path)?;
        for sym in &meta.symbols {
            if !has_public_symbol(&bundle, sym) {
                violations.push(format!(
                    "  module `{}` (`{}`) is missing documented public symbol `{sym}`",
                    meta.module, meta.source
                ));
            }
        }
    }

    for module in discovered {
        if !documented.contains(module) && !pending.contains(module) {
            violations.push(format!(
                "  undocumented UI module `apps/desktop/src/ui/{module}` (add component-meta or ui-modules-pending in specs/architecture/11-ui-components.md)"
            ));
        }
    }
    for module in documented.union(pending) {
        if !discovered.contains(module) {
            violations.push(format!(
                "  stale UI module `{module}` in 11-ui-components.md no longer exists under apps/desktop/src/ui/"
            ));
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "desktop UI component docs drifted from apps/desktop/src/ui/:\n{}",
            violations.join("\n")
        ));
    }
    Ok(())
}

fn read_module_source_bundle(source_path: &Path) -> Result<String, String> {
    if source_path.file_name().and_then(|s| s.to_str()) == Some("mod.rs")
        && let Some(dir) = source_path.parent()
    {
        let mut files = Vec::new();
        collect_rs_files(dir, &mut files)?;
        files.sort();
        let mut combined = String::new();
        for f in files {
            let text = fs::read_to_string(&f)
                .map_err(|e| format!("failed reading {}: {e}", f.display()))?;
            combined.push_str(&text);
            combined.push('\n');
        }
        return Ok(combined);
    }
    fs::read_to_string(source_path)
        .map_err(|e| format!("failed reading {}: {e}", source_path.display()))
}

fn has_public_symbol(src: &str, sym: &str) -> bool {
    let decl_prefixes = [
        format!("pub fn {sym}"),
        format!("pub const fn {sym}"),
        format!("pub struct {sym}"),
        format!("pub enum {sym}"),
        format!("pub type {sym}"),
        format!("pub const {sym}"),
        format!("pub {sym}:"),
    ];
    for line in src.lines() {
        let code = match line.find("//") {
            Some(pos) => &line[..pos],
            None => line,
        }
        .trim();
        if decl_prefixes
            .iter()
            .any(|p| starts_with_ident_decl(code, p))
        {
            return true;
        }
        if code.starts_with("pub use ") && contains_whole_ident(code, sym) {
            return true;
        }
    }
    false
}

fn starts_with_ident_decl(code: &str, prefix: &str) -> bool {
    let Some(rest) = code.strip_prefix(prefix) else {
        return false;
    };
    if prefix.ends_with(':') {
        return true;
    }
    rest.chars()
        .next()
        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
}

fn contains_whole_ident(haystack: &str, ident: &str) -> bool {
    let mut start = 0;
    while let Some(offset) = haystack[start..].find(ident) {
        let abs = start + offset;
        let before_ok = haystack[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        let after = abs + ident.len();
        let after_ok = haystack[after..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if before_ok && after_ok {
            return true;
        }
        start = after;
    }
    false
}

fn run_cargo_in_dir(dir: &Path, args: &[&str]) -> Result<(), String> {
    let status = Command::new(cargo_bin())
        .current_dir(dir)
        .args(args)
        .status()
        .map_err(|e| format!("failed to spawn cargo {args:?} in {}: {e}", dir.display()))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`cargo {}` in {} exited with {status}",
            args.join(" "),
            dir.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{
        has_public_symbol, parse_component_doc_markers, scan_forbidden_cursor_pointer,
        scan_squircle_overflow_chains,
    };

    #[test]
    fn cursor_guardrail_flags_controls_and_ignores_comments_and_external_links() {
        let src = r#"
// Never call .cursor_pointer() on buttons.
let bad = div().cursor_pointer().child("Click");
let link = div().cursor_pointer().child("Docs"); // skra-allow-external-link-cursor
"#;
        let hits = scan_forbidden_cursor_pointer(src);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, 3);
    }

    #[test]
    fn squircle_overflow_guardrail_flags_outer_clip_and_allows_inner_child() {
        let src = r"
let bad = squircle_box(style)
    .w_full()
    .overflow_hidden()
    .child(div());
let good = self.level1_card(20.0)
    .w_full()
    .child(div().overflow_hidden());
";
        let hits = scan_squircle_overflow_chains(src);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, 4);
    }

    #[test]
    fn component_doc_parser_and_symbol_matcher_detect_drift() {
        let doc = r"
<!-- ui-modules-pending: checkbox, slider -->
<!-- component-meta: module=button source=apps/desktop/src/ui/button/mod.rs symbols=skra_button,ButtonProps,full_width -->
";
        let parsed = parse_component_doc_markers(doc);
        assert!(parsed.is_ok(), "valid markers failed: {parsed:?}");
        let Ok((metas, pending)) = parsed else {
            return;
        };
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].module, "button");
        assert_eq!(
            pending,
            BTreeSet::from(["checkbox".to_owned(), "slider".to_owned()])
        );

        let src = r"
pub struct ButtonProps {
    pub full_width: bool,
}
pub fn skra_button() {}
fn private_helper() {}
";
        assert!(has_public_symbol(src, "ButtonProps"));
        assert!(has_public_symbol(src, "full_width"));
        assert!(has_public_symbol(src, "skra_button"));
        assert!(!has_public_symbol(src, "private_helper"));
        assert!(!has_public_symbol(src, "ButtonProp"));
    }
}
