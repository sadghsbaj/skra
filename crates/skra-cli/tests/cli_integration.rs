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

#[test]
fn cli_query_and_search_execute_readonly_with_filter_and_sort() -> TestResult {
    use std::collections::BTreeMap;

    use skra_model::{
        ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command as SkraCommand,
        Decimal, DisplayName, FieldType, SchemaOp, TableId, TypeConfig,
    };
    use skra_storage::{CreateConfig, Database};

    let bin = env!("CARGO_BIN_EXE_skra");
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("query_cli_db");

    let mut cfg = CreateConfig::new("QueryCLI");
    cfg.default_locale = "de".to_owned();
    let db = Database::create(&db_dir, &cfg)?;

    let tid = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    let c_amount = ColumnId::new_v7();

    db.execute(SkraCommand::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("invoices")?,
        display_name: DisplayName::new("Rechnungen")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_title),
                api_name: ApiName::new("title")?,
                display_name: DisplayName::new("Titel")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_amount),
                api_name: ApiName::new("amount")?,
                display_name: DisplayName::new("Betrag")?,
                field_type: FieldType::Decimal,
                type_config: TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;

    let mut r1 = BTreeMap::new();
    r1.insert(c_title, CellValue::Text("Müller Beratung GmbH".to_owned()));
    r1.insert(c_amount, CellValue::Decimal("1500.50".parse::<Decimal>()?));
    db.execute(SkraCommand::InsertRecord {
        table_id: tid,
        record_id: None,
        values: r1,
    })?;

    let mut r2 = BTreeMap::new();
    r2.insert(c_title, CellValue::Text("Kleinkram".to_owned()));
    r2.insert(c_amount, CellValue::Decimal("25.00".parse::<Decimal>()?));
    db.execute(SkraCommand::InsertRecord {
        table_id: tid,
        record_id: None,
        values: r2,
    })?;
    drop(db);

    // Plant a file in tmp/ to prove `skra query` and `skra search` are strictly read-only.
    let sentinel = db_dir.join("tmp").join("do_not_touch.tmp");
    std::fs::write(&sentinel, b"ro")?;

    let q_out = Command::new(bin)
        .args([
            "query",
            &db_dir.to_string_lossy(),
            "invoices",
            "--filter",
            "betrag:>1.000,00",
            "--sort",
            "amount:desc",
            "--json",
        ])
        .output()?;
    assert!(
        q_out.status.success(),
        "query failed: {}",
        String::from_utf8_lossy(&q_out.stderr)
    );
    let qjson: serde_json::Value = serde_json::from_slice(&q_out.stdout)?;
    assert_eq!(qjson["rows"].as_array().map(Vec::len), Some(1));
    assert_eq!(qjson["total_count"]["count"], 1);

    let s_out = Command::new(bin)
        .args(["search", &db_dir.to_string_lossy(), "Muller", "--json"])
        .output()?;
    assert!(
        s_out.status.success(),
        "search failed: {}",
        String::from_utf8_lossy(&s_out.stderr)
    );
    let sjson: serde_json::Value = serde_json::from_slice(&s_out.stdout)?;
    assert_eq!(sjson.as_array().map(Vec::len), Some(1));
    assert_eq!(sjson[0]["table_display_name"], "Rechnungen");

    assert!(sentinel.exists(), "CLI query/search must stay read-only");
    Ok(())
}

#[test]
fn cli_wave2_query_hint_exit_code_and_backup_readonly() -> TestResult {
    let bin = env!("CARGO_BIN_EXE_skra");
    let tmp = TempDir::new()?;
    // Non-ASCII UTF-8 bundle path.
    let db_dir = tmp.path().join("Büro_CLI");
    let backup_path = tmp.path().join("Büro_snapshot.sqlite");

    let init = Command::new(bin)
        .args(["init", &db_dir.to_string_lossy(), "--name", "Büro"])
        .output()?;
    assert!(init.status.success(), "init failed: {init:?}");

    // Plant sentinel in tmp/ to verify `skra backup` does NOT mutate bundle files.
    let sentinel = db_dir.join("tmp").join("keep_me.tmp");
    std::fs::write(&sentinel, b"active")?;

    let backup = Command::new(bin)
        .args([
            "backup",
            &db_dir.to_string_lossy(),
            &backup_path.to_string_lossy(),
        ])
        .output()?;
    assert!(
        backup.status.success(),
        "backup failed: {}",
        String::from_utf8_lossy(&backup.stderr)
    );
    assert!(backup_path.exists());
    assert!(sentinel.exists(), "skra backup must be strictly read-only");

    // Create a table, then run `skra query` with an invalid `--filter` -> MUST exit non-zero!
    {
        use skra_model::{ApiName, Command as SkraCommand, DisplayName, SchemaOp};
        use skra_storage::{Database, StoragePolicy};

        let opened = Database::open(&db_dir, StoragePolicy::default())?;
        opened
            .db
            .execute(SkraCommand::Schema(Box::new(SchemaOp::CreateTable {
                table_id: None,
                api_name: ApiName::new("notes")?,
                display_name: DisplayName::new("Notes")?,
                description: String::new(),
                columns: vec![],
            })))?;
    }

    let bad_filter = Command::new(bin)
        .args([
            "query",
            &db_dir.to_string_lossy(),
            "notes",
            "--filter",
            "unknown_col:123",
            "--json",
        ])
        .output()?;
    assert!(
        !bad_filter.status.success(),
        "skra query must exit non-zero on quick-filter parse hints"
    );

    // Re-plant sentinel after read-write `Database::open` so we verify `schema types` is read-only!
    std::fs::write(&sentinel, b"active")?;

    // `skra schema types <dir>` emits deterministic `.d.ts` strictly read-only!
    let dts_out = Command::new(bin)
        .args(["schema", "types", &db_dir.to_string_lossy()])
        .output()?;
    assert!(
        dts_out.status.success(),
        "schema types failed: {}",
        String::from_utf8_lossy(&dts_out.stderr)
    );
    let dts_str = String::from_utf8(dts_out.stdout)?;
    assert!(dts_str.contains("export interface NotesRow"));
    assert!(dts_str.contains("export interface SkraDecimal"));
    assert!(dts_str.contains("export interface SkraTableMap"));
    assert!(
        sentinel.exists(),
        "schema types must stay strictly read-only"
    );

    let out_file = tmp.path().join("skra.d.ts");
    let dts_file_cmd = Command::new(bin)
        .args([
            "schema",
            "types",
            &db_dir.to_string_lossy(),
            "--out",
            &out_file.to_string_lossy(),
        ])
        .output()?;
    assert!(dts_file_cmd.status.success());
    assert_eq!(std::fs::read_to_string(&out_file)?, dts_str);
    Ok(())
}

#[test]
fn cli_sync_keygen_status_conflicts_and_folder() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("sync_cli_db");
    let bin = env!("CARGO_BIN_EXE_skra");

    let init = Command::new(bin)
        .args(["init", &db_dir.to_string_lossy(), "--name", "SyncCliDb"])
        .output()?;
    assert!(init.status.success());

    // Put a sentinel file in tmp_trash to verify read-only sync commands do not mutate bundle.
    let sentinel = db_dir.join("tmp_trash").join("sentinel.tmp");
    std::fs::create_dir_all(db_dir.join("tmp_trash"))?;
    std::fs::write(&sentinel, b"keep-me")?;

    let keygen = Command::new(bin).args(["sync", "keygen"]).output()?;
    assert!(keygen.status.success());
    let key_b64 = String::from_utf8(keygen.stdout)?.trim().to_owned();
    let key_file = tmp.path().join("sync.key");
    std::fs::write(&key_file, &key_b64)?;

    let sync_status = Command::new(bin)
        .args(["sync", "status", &db_dir.to_string_lossy(), "--json"])
        .output()?;
    assert!(sync_status.status.success());
    let status_json: serde_json::Value = serde_json::from_slice(&sync_status.stdout)?;
    assert_eq!(status_json["open_conflicts"], 0);
    assert!(
        sentinel.exists(),
        "skra sync status must stay strictly read-only"
    );

    let sync_conflicts = Command::new(bin)
        .args(["sync", "conflicts", &db_dir.to_string_lossy(), "--json"])
        .output()?;
    assert!(sync_conflicts.status.success());
    assert!(
        sentinel.exists(),
        "skra sync conflicts must stay strictly read-only"
    );

    // Add a table via storage so there is at least 1 op to push.
    {
        let db = skra_storage::Database::open(&db_dir, skra_storage::StoragePolicy::default())?.db;
        db.execute(skra_model::Command::Schema(Box::new(
            skra_model::SchemaOp::CreateTable {
                table_id: None,
                api_name: skra_model::ApiName::new("items")?,
                display_name: skra_model::DisplayName::new("Items")?,
                description: String::new(),
                columns: vec![],
            },
        )))?;
    }

    let sync_folder = tmp.path().join("sync_store");
    let sync_run = Command::new(bin)
        .args([
            "sync",
            "folder",
            &db_dir.to_string_lossy(),
            "--sync-dir",
            &sync_folder.to_string_lossy(),
            "--key-file",
            &key_file.to_string_lossy(),
            "--json",
        ])
        .output()?;
    assert!(
        sync_run.status.success(),
        "skra sync folder failed: {}",
        String::from_utf8_lossy(&sync_run.stderr)
    );
    let sync_json: serde_json::Value = serde_json::from_slice(&sync_run.stdout)?;
    assert!(sync_json["batches_pushed"].as_u64().unwrap_or(0) >= 1);

    Ok(())
}
