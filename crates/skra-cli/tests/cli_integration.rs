//! Integration tests exercising `skra` CLI commands (`init`, `inspect`, `verify`, `backup`).

use std::process::Command;

use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn cli_init_inspect_verify_and_backup_roundtrip() -> TestResult {
    let bin = env!("CARGO_BIN_EXE_skra");
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("my_db");
    let backup_path = tmp.path().join("snapshot.sqlite");

    let init = Command::new(bin)
        .args([
            "init",
            &db_dir.to_string_lossy(),
            "--name",
            "TestDB",
            "--locale",
            "de",
        ])
        .output()?;
    assert!(init.status.success(), "init failed: {init:?}");

    let inspect = Command::new(bin)
        .args(["inspect", &db_dir.to_string_lossy(), "--json"])
        .output()?;
    assert!(inspect.status.success());
    let json: serde_json::Value = serde_json::from_slice(&inspect.stdout)?;
    assert_eq!(json["manifest"]["name"], "TestDB");
    assert_eq!(json["manifest"]["default_locale"], "de");

    let verify = Command::new(bin)
        .args(["verify", &db_dir.to_string_lossy(), "--json"])
        .output()?;
    assert!(verify.status.success());
    let vjson: serde_json::Value = serde_json::from_slice(&verify.stdout)?;
    assert_eq!(vjson["ok"], true);

    let backup = Command::new(bin)
        .args([
            "backup",
            &db_dir.to_string_lossy(),
            &backup_path.to_string_lossy(),
        ])
        .output()?;
    assert!(backup.status.success());
    assert!(backup_path.exists());

    // Flag before positional argument also works cleanly.
    let inspect_flag_first = Command::new(bin)
        .args(["inspect", "--json", &db_dir.to_string_lossy()])
        .output()?;
    assert!(inspect_flag_first.status.success());

    Ok(())
}

#[test]
fn cli_rejects_unknown_subcommands_unknown_flags_and_help_as_dir() -> TestResult {
    let bin = env!("CARGO_BIN_EXE_skra");
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("cli_neg");

    let unknown = Command::new(bin).args(["bogus"]).output()?;
    assert!(!unknown.status.success());

    // `skra init --help` prints usage and does NOT create a `--help` directory.
    let init_help = Command::new(bin)
        .current_dir(tmp.path())
        .args(["init", "--help"])
        .output()?;
    assert!(init_help.status.success());
    assert!(!tmp.path().join("--help").exists());

    let bad_flag = Command::new(bin)
        .args(["init", &db_dir.to_string_lossy(), "--unknown-flag"])
        .output()?;
    assert!(!bad_flag.status.success());
    assert!(!db_dir.exists());

    Ok(())
}

#[test]
fn cli_verify_readonly_reports_manifest_corruption_as_json_without_mutating_bundle() -> TestResult {
    let bin = env!("CARGO_BIN_EXE_skra");
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("ro_verify");

    let init = Command::new(bin)
        .args(["init", &db_dir.to_string_lossy()])
        .output()?;
    assert!(init.status.success());

    // Plant an active tmp file and corrupt manifest.json.
    let tmp_file = db_dir.join("tmp").join("in_flight.tmp");
    std::fs::write(&tmp_file, b"in-flight")?;
    std::fs::write(db_dir.join("manifest.json"), b"{corrupt")?;

    // `skra verify --json` MUST emit valid JSON with `ok == false` and MUST NOT touch tmp/ or manifest.json!
    let verify = Command::new(bin)
        .args(["verify", "--json", &db_dir.to_string_lossy()])
        .output()?;
    assert!(!verify.status.success());
    let report: serde_json::Value = serde_json::from_slice(&verify.stdout)?;
    assert_eq!(report["ok"], false);
    assert!(tmp_file.exists(), "verify must not delete files in tmp/");
    assert_eq!(
        std::fs::read(db_dir.join("manifest.json"))?,
        b"{corrupt",
        "verify must not silently overwrite manifest.json"
    );

    Ok(())
}
