//! Tiered verification & repository automation runner for Skra.
//!
//! Usage:
//!   `cargo tier1` — Fast local gate (file-size cap, token codegen check, guardrails, fmt, clippy, unit tests)
//!   `cargo tier2` — PR/pre-push gate (tier1 + doc-tests + Kotlin UniFFI bindings + cargo-deny / cargo-audit; mandatory in CI)
//!   `cargo tier3` — Deep gate (mutation tests via cargo-mutants + fuzz target build check)
//!   `cargo xtask file-sizes` — Check production source file line limits
//!   `cargo xtask check-guardrails` — Run offline license, FFI feature-hygiene, and lint-suppression checks
//!   `cargo xtask codegen-tokens [--check]` — Generate or verify CSS/Kotlin tokens from OKLCH SSOT

#![allow(clippy::disallowed_methods)]

mod desktop;
mod guardrails;
mod lint_scan;
mod schemas;
mod tokens;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Soft target upper bound for production Rust source files (advisory notice).
const SOFT_MAX_SRC_LINES: usize = 900;
/// Enforced maximum line count for production Rust source files under `crates/*/src/**`.
const HARD_MAX_SRC_LINES: usize = 1_200;

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let task = args.next();
    let extra: Vec<String> = args.collect();

    let result = match (task.as_deref(), extra.as_slice()) {
        (None | Some("help" | "-h" | "--help"), []) => {
            print_help();
            Ok(())
        }
        (Some("tier1"), []) => run_tier1(),
        (Some("tier2"), []) => run_tier2(),
        (Some("tier3"), []) => run_tier3(),
        (Some("desktop-check"), []) => desktop::run_desktop_check(&workspace_root()),
        (Some("file-sizes"), []) => check_file_sizes(),
        (Some("check-guardrails"), []) => guardrails::run_all_guardrails(&workspace_root()),
        (Some("check-ffi-bindings"), []) => check_ffi_bindings(),
        (Some("codegen-tokens"), []) => tokens::run_codegen_tokens(&workspace_root(), false, None),
        (Some("codegen-tokens"), [flag]) if flag == "--check" => {
            tokens::run_codegen_tokens(&workspace_root(), true, None)
        }
        (Some("codegen-tokens"), [flag, dir]) if flag == "--out-dir" => {
            tokens::run_codegen_tokens(&workspace_root(), false, Some(Path::new(dir)))
        }
        (Some("codegen-schemas"), []) => schemas::run_codegen_schemas(&workspace_root(), false),
        (Some("codegen-schemas"), [flag]) if flag == "--check" => {
            schemas::run_codegen_schemas(&workspace_root(), true)
        }
        (Some("check-api-compat"), []) => schemas::run_check_api_compat(&workspace_root(), false),
        (Some("check-api-compat"), [flag]) if flag == "--update-baseline" => {
            schemas::run_check_api_compat(&workspace_root(), true)
        }
        (Some(other), []) => Err(format!(
            "unknown xtask command `{other}` (run `cargo xtask --help`)"
        )),
        (_, rest) => Err(format!(
            "unexpected trailing arguments `{}` (run `cargo xtask --help`)",
            rest.join(" ")
        )),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("xtask failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn print_help() {
    println!("Skra xtask — tiered quality & automation runner");
    println!();
    println!("Commands:");
    println!(
        "  cargo tier1                           Fast local checks: file-sizes, tokens, guardrails, rustfmt, clippy, tests"
    );
    println!(
        "  cargo tier2                           Pre-push checks: tier1 + doc-tests + ffi-bindings + deny/audit"
    );
    println!(
        "  cargo tier3                           Deep checks: mutation testing (cargo-mutants) & fuzzing"
    );
    println!(
        "  cargo xtask desktop-check             Verify apps/desktop (clippy.toml sync, file sizes, licenses, fmt, clippy, UI tests)"
    );
    println!(
        "  cargo xtask file-sizes                Enforce production source file line cap (1,200 lines)"
    );
    println!(
        "  cargo xtask check-guardrails          Run offline license, FFI feature-hygiene, and lint-suppression gates"
    );
    println!(
        "  cargo xtask check-ffi-bindings        Build skra-ffi cdylib and verify Kotlin UniFFI codegen"
    );
    println!(
        "  cargo xtask codegen-tokens [--check]  Generate or verify CSS/Kotlin tokens from OKLCH JSON"
    );
    println!(
        "  cargo xtask codegen-schemas [--check] Generate or verify Action Bus JSON Schemas & manifest"
    );
    println!(
        "  cargo xtask check-api-compat          Verify zero breaking changes vs frozen v0.1 baseline"
    );
}

fn run_tier1() -> Result<(), String> {
    let in_ci = env::var_os("CI").is_some();

    println!("==> [Tier 1] Checking production file sizes (max {HARD_MAX_SRC_LINES} lines)");
    check_file_sizes()?;

    println!("==> [Tier 1] Checking design token codegen parity");
    tokens::check_tokens_codegen(&workspace_root())?;

    println!("==> [Tier 1] Checking Action Bus protocol schema parity");
    schemas::check_schemas_codegen(&workspace_root())?;

    println!(
        "==> [Tier 1] Checking offline guardrails (licenses, FFI feature hygiene, lint suppressions)"
    );
    guardrails::run_all_guardrails(&workspace_root())?;

    println!("==> [Tier 1] Checking formatting (rustfmt)");
    run_cargo(&["fmt", "--all", "--", "--check"])?;

    println!("==> [Tier 1] Running Clippy (-D warnings)");
    if in_ci {
        run_cargo(&[
            "clippy",
            "--locked",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ])?;
    } else {
        run_cargo(&[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ])?;
    }

    println!("==> [Tier 1] Running workspace tests");
    if has_cargo_subcommand("nextest") {
        if in_ci {
            run_cargo(&["nextest", "run", "--locked", "--workspace"])?;
        } else {
            run_cargo(&["nextest", "run", "--workspace"])?;
        }
    } else {
        println!("    (cargo-nextest not installed; falling back to `cargo test`)");
        if in_ci {
            run_cargo(&[
                "test",
                "--locked",
                "--workspace",
                "--lib",
                "--bins",
                "--tests",
            ])?;
        } else {
            run_cargo(&["test", "--workspace", "--lib", "--bins", "--tests"])?;
        }
    }

    println!("==> [Tier 1] All checks passed.");
    Ok(())
}

fn run_tier2() -> Result<(), String> {
    let in_ci = env::var_os("CI").is_some();
    run_tier1()?;

    println!("==> [Tier 2] Running doc-tests");
    if in_ci {
        run_cargo(&["test", "--locked", "--workspace", "--doc"])?;
    } else {
        run_cargo(&["test", "--workspace", "--doc"])?;
    }

    println!("==> [Tier 2] Running Clippy on skra-ffi bindgen-cli feature");
    if in_ci {
        run_cargo(&[
            "clippy",
            "--locked",
            "-p",
            "skra-ffi",
            "--all-targets",
            "--features",
            "bindgen-cli",
            "--",
            "-D",
            "warnings",
        ])?;
    } else {
        run_cargo(&[
            "clippy",
            "-p",
            "skra-ffi",
            "--all-targets",
            "--features",
            "bindgen-cli",
            "--",
            "-D",
            "warnings",
        ])?;
    }

    println!("==> [Tier 2] Checking Kotlin UniFFI bindings");
    check_ffi_bindings()?;

    println!("==> [Tier 2] Checking Action Bus API backward compatibility");
    schemas::run_check_api_compat(&workspace_root(), false)?;

    if has_cargo_subcommand("deny") {
        println!("==> [Tier 2] Running cargo-deny (licenses, advisories, bans)");
        run_cargo(&["deny", "check"])?;
    } else if in_ci {
        return Err(
            "cargo-deny is required in CI (install via `cargo install --locked cargo-deny`)"
                .to_owned(),
        );
    } else {
        println!("==> [Tier 2] Skipping cargo-deny (not installed locally)");
    }

    if has_cargo_subcommand("audit") {
        println!("==> [Tier 2] Running cargo-audit");
        run_cargo(&["audit"])?;
    } else if in_ci {
        return Err(
            "cargo-audit is required in CI (install via `cargo install --locked cargo-audit`)"
                .to_owned(),
        );
    } else {
        println!("==> [Tier 2] Skipping cargo-audit (not installed locally)");
    }

    println!("==> [Tier 2] All checks passed.");
    Ok(())
}

fn run_tier3() -> Result<(), String> {
    run_tier2()?;

    if has_cargo_subcommand("mutants") {
        println!("==> [Tier 3] Running mutation tests (cargo-mutants)");
        run_cargo(&["mutants", "--workspace"])?;
    } else {
        return Err(
            "cargo-mutants is not installed (install via `cargo install cargo-mutants`)".to_owned(),
        );
    }

    let fuzz_manifest = workspace_root().join("fuzz").join("Cargo.toml");
    if fuzz_manifest.is_file() {
        if has_cargo_subcommand("fuzz") {
            println!("==> [Tier 3] Checking fuzz targets (`fuzz/Cargo.toml`)");
            run_cargo(&["check", "--manifest-path", "fuzz/Cargo.toml"])?;
        } else {
            println!(
                "==> [Tier 3] Skipping fuzz target check (cargo-fuzz not installed; run `cargo check --manifest-path fuzz/Cargo.toml` when fuzz toolchain/deps are available)"
            );
        }
    }

    println!("==> [Tier 3] All checks passed.");
    Ok(())
}

fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map_or(manifest_dir.clone(), Path::to_path_buf)
}

fn check_file_sizes() -> Result<(), String> {
    let root = workspace_root();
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
    collect_rs_files(&root.join("xtask").join("src"), &mut rs_files)?;
    rs_files.sort();

    let mut violations = Vec::new();
    for path in rs_files {
        let content = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let line_count = content.lines().count();
        let rel = path.strip_prefix(&root).unwrap_or(&path);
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
            "production source file line limit exceeded:\n{}",
            violations.join("\n")
        ));
    }
    Ok(())
}

fn check_ffi_bindings() -> Result<(), String> {
    let root = workspace_root();
    let in_ci = env::var_os("CI").is_some();
    let target_dir =
        env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let mut build_args = vec!["build"];
    if in_ci {
        build_args.push("--locked");
    }
    build_args.extend([
        "-p",
        "skra-ffi",
        "--lib",
        "--bin",
        "uniffi-bindgen",
        "--features",
        "bindgen-cli",
    ]);
    run_cargo(&build_args)?;

    let debug_dir = target_dir.join("debug");
    let lib_name = if cfg!(target_os = "macos") {
        "libskra_ffi.dylib"
    } else if cfg!(target_os = "windows") {
        "skra_ffi.dll"
    } else {
        "libskra_ffi.so"
    };
    let lib_path = debug_dir.join(lib_name);
    if !lib_path.is_file() {
        return Err(format!(
            "compiled cdylib not found at {}",
            lib_path.display()
        ));
    }
    let bin_name = if cfg!(target_os = "windows") {
        "uniffi-bindgen.exe"
    } else {
        "uniffi-bindgen"
    };
    let bindgen_bin = debug_dir.join(bin_name);
    let out_dir = target_dir.join("kotlin-bindings-check");
    if out_dir.exists() {
        fs::remove_dir_all(&out_dir)
            .map_err(|e| format!("failed cleaning {}: {e}", out_dir.display()))?;
    }

    let status = Command::new(&bindgen_bin)
        .current_dir(&root)
        .args(["generate", "--no-format", "--library"])
        .arg(&lib_path)
        .args(["--language", "kotlin", "--out-dir"])
        .arg(&out_dir)
        .status()
        .map_err(|e| format!("failed running {}: {e}", bindgen_bin.display()))?;
    if !status.success() {
        return Err(format!("uniffi-bindgen exited with {status}"));
    }

    let kt_file = out_dir.join("uniffi").join("skra_ffi").join("skra_ffi.kt");
    let content = fs::read_to_string(&kt_file)
        .map_err(|e| format!("failed reading {}: {e}", kt_file.display()))?;
    for required in [
        "package uniffi.skra_ffi",
        "class SkraSession",
        "class FfiCancelToken",
        "enum class FfiErrorCode",
        "fun `protocolVersion`(",
        "fun `evaluateInlineCalc`(",
    ] {
        if !content.contains(required) {
            return Err(format!(
                "generated Kotlin bindings missing expected declaration `{required}`"
            ));
        }
    }
    println!(
        "    verified Kotlin bindings ({} bytes) at {}",
        content.len(),
        kt_file.display()
    );
    Ok(())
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

fn cargo_bin() -> String {
    env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

fn run_cargo(args: &[&str]) -> Result<(), String> {
    let status = Command::new(cargo_bin())
        .current_dir(workspace_root())
        .args(args)
        .status()
        .map_err(|e| format!("failed to spawn cargo {args:?}: {e}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("`cargo {}` exited with {status}", args.join(" ")))
    }
}

fn has_cargo_subcommand(name: &str) -> bool {
    Command::new(cargo_bin())
        .args([name, "--version"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
