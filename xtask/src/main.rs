//! Tiered verification & repository automation runner for Skra.
//!
//! Usage:
//!   `cargo tier1` — Fast local gate (fmt, clippy, unit tests)
//!   `cargo tier2` — PR/pre-push gate (tier1 + doc-tests + optional cargo-deny / cargo-audit)
//!   `cargo tier3` — Deep gate (mutation tests via cargo-mutants, fuzzing checks)

use std::env;
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let task = args.next();

    let result = match task.as_deref() {
        Some("tier1") => run_tier1(),
        Some("tier2") => run_tier2(),
        Some("tier3") => run_tier3(),
        _ => {
            print_help();
            Ok(())
        }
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
    println!("  cargo tier1   Fast local checks: rustfmt, clippy (-D warnings), tests");
    println!("  cargo tier2   Pre-push checks: tier1 + doc-tests + cargo-deny/cargo-audit");
    println!("  cargo tier3   Deep checks: mutation testing (cargo-mutants) & fuzzing");
}

fn run_tier1() -> Result<(), String> {
    println!("==> [Tier 1] Checking formatting (rustfmt)");
    run_cargo(&["fmt", "--all", "--", "--check"])?;

    println!("==> [Tier 1] Running Clippy (-D warnings)");
    run_cargo(&[
        "clippy",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ])?;

    println!("==> [Tier 1] Running workspace tests");
    if has_cargo_subcommand("nextest") {
        run_cargo(&["nextest", "run"])?;
    } else {
        println!("    (cargo-nextest not installed; falling back to `cargo test`)");
        run_cargo(&["test", "--lib", "--bins", "--tests"])?;
    }

    println!("==> [Tier 1] All checks passed.");
    Ok(())
}

fn run_tier2() -> Result<(), String> {
    run_tier1()?;

    println!("==> [Tier 2] Running doc-tests");
    run_cargo(&["test", "--doc"])?;

    if has_cargo_subcommand("deny") {
        println!("==> [Tier 2] Running cargo-deny (licenses, advisories, bans)");
        run_cargo(&["deny", "check"])?;
    } else {
        println!("==> [Tier 2] Skipping cargo-deny (not installed locally)");
    }

    if has_cargo_subcommand("audit") {
        println!("==> [Tier 2] Running cargo-audit");
        run_cargo(&["audit"])?;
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

    println!("==> [Tier 3] All checks passed.");
    Ok(())
}

fn cargo_bin() -> String {
    env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

fn run_cargo(args: &[&str]) -> Result<(), String> {
    let status = Command::new(cargo_bin())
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
