//! Integration tests exercising `skra` CLI commands (`init`, `inspect`, `verify`, `backup`).

#![allow(clippy::disallowed_methods)]

use std::process::Command;

use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[cfg(unix)]
struct RestoreDirMode<'a>(&'a std::path::Path);

#[cfg(unix)]
impl Drop for RestoreDirMode<'_> {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
    }
}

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

    // Put a sentinel file in `tmp/` (which read-write Database::open sweeps) and verify
    // read-only sync commands neither sweep `tmp/` nor create WAL sidecar files even on a
    // read-only bundle directory.
    let sentinel = db_dir.join("tmp").join("sentinel.tmp");
    std::fs::write(&sentinel, b"keep-me")?;
    assert!(
        !db_dir.join("data.sqlite-wal").exists(),
        "data.sqlite-wal should be absent before read-only sync commands"
    );

    let keygen = Command::new(bin).args(["sync", "keygen"]).output()?;
    assert!(keygen.status.success());
    let key_b64 = String::from_utf8(keygen.stdout)?.trim().to_owned();
    let key_file = tmp.path().join("sync.key");
    std::fs::write(&key_file, &key_b64)?;

    {
        #[cfg(unix)]
        let _ro_guard = {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&db_dir, std::fs::Permissions::from_mode(0o555))?;
            RestoreDirMode(&db_dir)
        };

        let sync_status = Command::new(bin)
            .args(["sync", "status", &db_dir.to_string_lossy(), "--json"])
            .output()?;
        assert!(
            sync_status.status.success(),
            "sync status failed: {}",
            String::from_utf8_lossy(&sync_status.stderr)
        );
        let status_json: serde_json::Value = serde_json::from_slice(&sync_status.stdout)?;
        assert_eq!(status_json["open_conflicts"], 0);
        assert!(
            sentinel.exists(),
            "skra sync status must stay strictly read-only"
        );
        assert!(
            !db_dir.join("data.sqlite-wal").exists(),
            "skra sync status must not create data.sqlite-wal"
        );

        let sync_conflicts = Command::new(bin)
            .args(["sync", "conflicts", &db_dir.to_string_lossy(), "--json"])
            .output()?;
        assert!(
            sync_conflicts.status.success(),
            "sync conflicts failed: {}",
            String::from_utf8_lossy(&sync_conflicts.stderr)
        );
        assert!(
            sentinel.exists(),
            "skra sync conflicts must stay strictly read-only"
        );
        assert!(
            !db_dir.join("data.sqlite-wal").exists(),
            "skra sync conflicts must not create data.sqlite-wal"
        );
    }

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

#[test]
fn cli_sync_keygen_out_enforces_exclusive_create_and_unix_mode_0600() -> TestResult {
    let tmp = TempDir::new()?;
    let bin = env!("CARGO_BIN_EXE_skra");
    let key_file = tmp.path().join("generated.key");

    let first = Command::new(bin)
        .args(["sync", "keygen", "--out", &key_file.to_string_lossy()])
        .output()?;
    assert!(
        first.status.success(),
        "sync keygen --out failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let original_bytes = std::fs::read(&key_file)?;
    let (parsed_key, insecure) = skra_sync::SyncKey::read_from_file(&key_file)?;
    assert_eq!(parsed_key.to_base64().len(), 43);
    assert!(!insecure);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&key_file)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "generated key file must have mode 0600");
        assert!(
            String::from_utf8_lossy(&first.stdout).contains("(mode 0600)"),
            "Unix keygen output should report mode 0600"
        );
    }

    // Re-running with the same --out path must fail via O_EXCL and preserve original key.
    let second = Command::new(bin)
        .args(["sync", "keygen", "--out", &key_file.to_string_lossy()])
        .output()?;
    assert!(
        !second.status.success(),
        "sync keygen --out must fail if target file already exists"
    );
    assert_eq!(
        std::fs::read(&key_file)?,
        original_bytes,
        "existing key file must not be overwritten"
    );

    Ok(())
}

#[test]
fn cli_sync_folder_rejects_overlapping_sync_dir_and_key_inside_sync_dir() -> TestResult {
    let tmp = TempDir::new()?;
    let bin = env!("CARGO_BIN_EXE_skra");
    let db_dir = tmp.path().join("live_db");
    let key_file = tmp.path().join("outside.key");

    let init = Command::new(bin)
        .args(["init", &db_dir.to_string_lossy(), "--name", "OverlapGuard"])
        .output()?;
    assert!(init.status.success());

    let keygen = Command::new(bin)
        .args(["sync", "keygen", "--out", &key_file.to_string_lossy()])
        .output()?;
    assert!(keygen.status.success());

    // 1. Non-existent --sync-dir nested inside live DB must be rejected WITHOUT creating dirs!
    let nested_sync_dir = db_dir.join("nested_sync").join("store");
    let nested_res = Command::new(bin)
        .args([
            "sync",
            "folder",
            &db_dir.to_string_lossy(),
            "--sync-dir",
            &nested_sync_dir.to_string_lossy(),
            "--key-file",
            &key_file.to_string_lossy(),
        ])
        .output()?;
    assert!(
        !nested_res.status.success(),
        "nested --sync-dir inside live DB must be rejected"
    );
    assert!(
        !db_dir.join("nested_sync").exists(),
        "rejected --sync-dir must not create directories inside live DB"
    );

    // 2. --sync-dir equal to live DB or an ancestor of live DB must also be rejected.
    let parent_res = Command::new(bin)
        .args([
            "sync",
            "folder",
            &db_dir.to_string_lossy(),
            "--sync-dir",
            &tmp.path().to_string_lossy(),
            "--key-file",
            &key_file.to_string_lossy(),
        ])
        .output()?;
    assert!(
        !parent_res.status.success(),
        "ancestor --sync-dir containing live DB must be rejected"
    );

    // 3. --key-file stored inside --sync-dir must be rejected.
    let separate_sync = tmp.path().join("sync_store");
    std::fs::create_dir_all(&separate_sync)?;
    let key_inside_sync = separate_sync.join("leaked.key");
    let keygen_inside = Command::new(bin)
        .args([
            "sync",
            "keygen",
            "--out",
            &key_inside_sync.to_string_lossy(),
        ])
        .output()?;
    assert!(keygen_inside.status.success());

    let leaked_key_res = Command::new(bin)
        .args([
            "sync",
            "folder",
            &db_dir.to_string_lossy(),
            "--sync-dir",
            &separate_sync.to_string_lossy(),
            "--key-file",
            &key_inside_sync.to_string_lossy(),
        ])
        .output()?;
    assert!(
        !leaked_key_res.status.success(),
        "--key-file inside --sync-dir must be rejected"
    );

    Ok(())
}

#[test]
fn cli_schema_types_out_rejects_bundle_files_and_symlinks() -> TestResult {
    let tmp = TempDir::new()?;
    let bin = env!("CARGO_BIN_EXE_skra");
    let db_dir = tmp.path().join("schema_guard_db");

    let init = Command::new(bin)
        .args(["init", &db_dir.to_string_lossy(), "--name", "SchemaGuard"])
        .output()?;
    assert!(init.status.success());

    let orig_manifest = std::fs::read(db_dir.join("manifest.json"))?;
    let orig_sqlite = std::fs::read(db_dir.join("data.sqlite"))?;

    for protected in [
        "data.sqlite",
        "data.sqlite-wal",
        "data.sqlite-shm",
        "manifest.json",
    ] {
        let target = db_dir.join(protected);
        let res = Command::new(bin)
            .args([
                "schema",
                "types",
                &db_dir.to_string_lossy(),
                "--out",
                &target.to_string_lossy(),
            ])
            .output()?;
        assert!(
            !res.status.success(),
            "schema types --out must refuse protected file `{protected}`"
        );
    }
    assert_eq!(std::fs::read(db_dir.join("manifest.json"))?, orig_manifest);
    assert_eq!(std::fs::read(db_dir.join("data.sqlite"))?, orig_sqlite);

    #[cfg(unix)]
    {
        let victim = tmp.path().join("victim.txt");
        std::fs::write(&victim, b"untouched")?;
        let link = tmp.path().join("out_link.d.ts");
        std::os::unix::fs::symlink(&victim, &link)?;

        let link_res = Command::new(bin)
            .args([
                "schema",
                "types",
                &db_dir.to_string_lossy(),
                "--out",
                &link.to_string_lossy(),
            ])
            .output()?;
        assert!(
            !link_res.status.success(),
            "schema types --out must refuse symlink destinations"
        );
        assert_eq!(std::fs::read(&victim)?, b"untouched");
    }

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn cli_export_import_dry_run_upsert_archive_and_dump_schema() -> TestResult {
    use std::collections::BTreeMap;

    use skra_model::{
        ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command as SkraCommand,
        Decimal, DisplayName, FieldType, SchemaOp, TableId, TypeConfig,
    };
    use skra_storage::{CreateConfig, Database};

    let bin = env!("CARGO_BIN_EXE_skra");
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("exchange_cli_db");

    let db = Database::create(&db_dir, &CreateConfig::new("ExchangeCLI"))?;
    let tid = TableId::new_v7();
    let c_sku = ColumnId::new_v7();
    let c_name = ColumnId::new_v7();
    let c_price = ColumnId::new_v7();
    db.execute(SkraCommand::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("items")?,
        display_name: DisplayName::new("Items")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_sku),
                api_name: ApiName::new("sku")?,
                display_name: DisplayName::new("SKU")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_name),
                api_name: ApiName::new("name")?,
                display_name: DisplayName::new("Name")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_price),
                api_name: ApiName::new("price")?,
                display_name: DisplayName::new("Price")?,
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

    let mut row = BTreeMap::new();
    row.insert(c_sku, CellValue::Text("00123".to_owned()));
    row.insert(c_name, CellValue::Text("=FormulaText".to_owned()));
    row.insert(c_price, CellValue::Decimal("14.50".parse::<Decimal>()?));
    db.execute(SkraCommand::InsertRecord {
        table_id: tid,
        record_id: None,
        values: row,
    })?;
    drop(db);

    // 1. `skra export` -> csv (default formula guard), xlsx, json, ndjson, sqlite, skra
    let csv_out = tmp.path().join("items.csv");
    let csv_res = Command::new(bin)
        .args([
            "export",
            &db_dir.to_string_lossy(),
            "--format",
            "csv",
            "--table",
            "items",
            "--delimiter",
            ";",
            "--out",
            &csv_out.to_string_lossy(),
        ])
        .output()?;
    assert!(
        csv_res.status.success(),
        "csv export failed: {}",
        String::from_utf8_lossy(&csv_res.stderr)
    );
    let csv_text = std::fs::read_to_string(&csv_out)?;
    assert!(csv_text.contains("00123;'=FormulaText;14.50"));

    // `--no-formula-guard` disables prefixing.
    let csv_raw_out = tmp.path().join("items_raw.csv");
    let csv_raw_res = Command::new(bin)
        .args([
            "export",
            &db_dir.to_string_lossy(),
            "--format",
            "csv",
            "--table",
            "items",
            "--no-formula-guard",
            "--out",
            &csv_raw_out.to_string_lossy(),
        ])
        .output()?;
    assert!(csv_raw_res.status.success());
    assert!(std::fs::read_to_string(&csv_raw_out)?.contains("00123,=FormulaText,14.50"));

    for (fmt, fname) in [
        ("xlsx", "items.xlsx"),
        ("json", "items.json"),
        ("ndjson", "items.ndjson"),
    ] {
        let out = tmp.path().join(fname);
        let res = Command::new(bin)
            .args([
                "export",
                &db_dir.to_string_lossy(),
                "--format",
                fmt,
                "--table",
                "items",
                "--out",
                &out.to_string_lossy(),
            ])
            .output()?;
        assert!(
            res.status.success(),
            "export {fmt} failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        assert!(out.exists());
    }

    let flat_out = tmp.path().join("flat.sqlite");
    let flat_res = Command::new(bin)
        .args([
            "export",
            &db_dir.to_string_lossy(),
            "--format",
            "sqlite",
            "--out",
            &flat_out.to_string_lossy(),
        ])
        .output()?;
    assert!(flat_res.status.success());
    assert!(flat_out.exists());

    let skra_out = tmp.path().join("bundle.skra");
    let skra_res = Command::new(bin)
        .args([
            "export",
            &db_dir.to_string_lossy(),
            "--format",
            "skra",
            "--out",
            &skra_out.to_string_lossy(),
        ])
        .output()?;
    assert!(skra_res.status.success());
    assert!(skra_out.exists());

    // Refuse overwriting live bundle data.sqlite!
    let evil_export = Command::new(bin)
        .args([
            "export",
            &db_dir.to_string_lossy(),
            "--format",
            "sqlite",
            "--out",
            &db_dir.join("data.sqlite").to_string_lossy(),
        ])
        .output()?;
    assert!(!evil_export.status.success());

    // 2. `skra import --dry-run`
    let import_csv = tmp.path().join("incoming.csv");
    std::fs::write(
        &import_csv,
        "sku;name;price\n00123;Updated Widget;19.99\n00456;New Widget;5.00\n",
    )?;
    let dry_res = Command::new(bin)
        .args([
            "import",
            &db_dir.to_string_lossy(),
            "--format",
            "csv",
            "--in",
            &import_csv.to_string_lossy(),
            "--dry-run",
        ])
        .output()?;
    assert!(
        dry_res.status.success(),
        "dry-run failed: {}",
        String::from_utf8_lossy(&dry_res.stderr)
    );
    let preview: serde_json::Value = serde_json::from_slice(&dry_res.stdout)?;
    assert_eq!(preview["detected_delimiter"], ";");
    assert_eq!(preview["columns"][0]["has_leading_zeros"], true);
    assert_eq!(preview["columns"][0]["inferred_type"], "text");

    // 3. `skra import` with `--upsert-key sku`
    let imp_res = Command::new(bin)
        .args([
            "import",
            &db_dir.to_string_lossy(),
            "--format",
            "csv",
            "--in",
            &import_csv.to_string_lossy(),
            "--table",
            "items",
            "--upsert-key",
            "sku",
            "--json",
        ])
        .output()?;
    assert!(
        imp_res.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&imp_res.stderr)
    );
    let rep: serde_json::Value = serde_json::from_slice(&imp_res.stdout)?;
    assert_eq!(rep["updated_rows"], 1);
    assert_eq!(rep["inserted_rows"], 1);

    // 4. `skra import --format skra` into a fresh directory
    let restored_dir = tmp.path().join("restored_cli_db");
    let imp_skra = Command::new(bin)
        .args([
            "import",
            &restored_dir.to_string_lossy(),
            "--format",
            "skra",
            "--in",
            &skra_out.to_string_lossy(),
        ])
        .output()?;
    assert!(
        imp_skra.status.success(),
        "skra import failed: {}",
        String::from_utf8_lossy(&imp_skra.stderr)
    );
    let verify_restored = Command::new(bin)
        .args(["verify", &restored_dir.to_string_lossy(), "--json"])
        .output()?;
    assert!(verify_restored.status.success());

    // 5. `skra dump-schema` (stdout and --out, deterministic)
    let dump_stdout = Command::new(bin)
        .args(["dump-schema", &db_dir.to_string_lossy()])
        .output()?;
    assert!(dump_stdout.status.success());
    let dump_file = tmp.path().join("schema_dump.json");
    let dump_out_res = Command::new(bin)
        .args([
            "dump-schema",
            &db_dir.to_string_lossy(),
            "--out",
            &dump_file.to_string_lossy(),
        ])
        .output()?;
    assert!(dump_out_res.status.success());
    assert_eq!(std::fs::read(&dump_file)?, dump_stdout.stdout);
    let dump_json: serde_json::Value = serde_json::from_slice(&dump_stdout.stdout)?;
    assert_eq!(dump_json["tables"][0]["api_name"], "items");

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_f031_cli_negative_exit_codes_and_readonly_export() -> TestResult {
    use std::collections::BTreeMap;

    use skra_model::{
        ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command as SkraCommand,
        DisplayName, FieldType, SchemaOp, TableId, TypeConfig,
    };
    use skra_storage::{CreateConfig, Database};

    let bin = env!("CARGO_BIN_EXE_skra");
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("ro_export_db");

    let db = Database::create(&db_dir, &CreateConfig::new("ReadOnlyExport"))?;
    let tid = TableId::new_v7();
    let c_name = ColumnId::new_v7();
    db.execute(SkraCommand::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("notes")?,
        display_name: DisplayName::new("Notes")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_name),
            api_name: ApiName::new("title")?,
            display_name: DisplayName::new("Title")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;
    db.execute(SkraCommand::InsertRecord {
        table_id: tid,
        record_id: None,
        values: BTreeMap::from([(c_name, CellValue::Text("hello".to_owned()))]),
    })?;
    drop(db);

    // 1. Negative exit codes for invalid `export`, `import`, and `dump-schema` invocations.
    let bad_export_missing_table = Command::new(bin)
        .args([
            "export",
            &db_dir.to_string_lossy(),
            "--format",
            "csv",
            "--out",
            &tmp.path().join("bad.csv").to_string_lossy(),
        ])
        .output()?;
    assert!(!bad_export_missing_table.status.success());

    let bad_export_fmt = Command::new(bin)
        .args([
            "export",
            &db_dir.to_string_lossy(),
            "--format",
            "bogus",
            "--out",
            &tmp.path().join("bad.out").to_string_lossy(),
        ])
        .output()?;
    assert!(!bad_export_fmt.status.success());

    let bad_import_missing_file = Command::new(bin)
        .args([
            "import",
            &db_dir.to_string_lossy(),
            "--format",
            "csv",
            "--table",
            "notes",
            "--in",
            &tmp.path().join("does_not_exist.csv").to_string_lossy(),
        ])
        .output()?;
    assert!(!bad_import_missing_file.status.success());

    let bad_dump_missing_db = Command::new(bin)
        .args([
            "dump-schema",
            &tmp.path().join("nonexistent_db").to_string_lossy(),
        ])
        .output()?;
    assert!(!bad_dump_missing_db.status.success());

    // 2. Strictly read-only `skra export` works even when the bundle directory & files are 0555/0444!
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        // Ensure clean checkpointed state without active WAL sidecar before chmod read-only.
        let clean_sqlite = tmp.path().join("clean_ro.sqlite");
        let ro_bundle = tmp.path().join("ro_bundle");
        std::fs::create_dir_all(ro_bundle.join("blobs"))?;
        std::fs::copy(
            db_dir.join("manifest.json"),
            ro_bundle.join("manifest.json"),
        )?;
        let flat_prep = Command::new(bin)
            .args([
                "export",
                &db_dir.to_string_lossy(),
                "--format",
                "sqlite",
                "--out",
                &clean_sqlite.to_string_lossy(),
            ])
            .output()?;
        assert!(flat_prep.status.success());
        std::fs::copy(&clean_sqlite, ro_bundle.join("data.sqlite"))?;

        std::fs::set_permissions(
            ro_bundle.join("data.sqlite"),
            std::fs::Permissions::from_mode(0o444),
        )?;
        std::fs::set_permissions(
            ro_bundle.join("manifest.json"),
            std::fs::Permissions::from_mode(0o444),
        )?;
        std::fs::set_permissions(
            ro_bundle.join("blobs"),
            std::fs::Permissions::from_mode(0o555),
        )?;
        std::fs::set_permissions(&ro_bundle, std::fs::Permissions::from_mode(0o555))?;

        let out_dir = tmp.path().join("ro_exports");
        std::fs::create_dir_all(&out_dir)?;

        for (fmt, extra, fname) in [
            ("csv", vec!["--table", "notes"], "out.csv"),
            ("xlsx", vec!["--table", "notes"], "out.xlsx"),
            ("json", vec!["--table", "notes"], "out.json"),
            ("ndjson", vec!["--table", "notes"], "out.ndjson"),
            ("sqlite", vec![], "out.sqlite"),
            ("skra", vec![], "out.skra"),
        ] {
            let out_file = out_dir.join(fname);
            let mut cmd = Command::new(bin);
            cmd.args([
                "export",
                &ro_bundle.to_string_lossy(),
                "--format",
                fmt,
                "--out",
                &out_file.to_string_lossy(),
            ]);
            cmd.args(&extra);
            let res = cmd.output()?;
            assert!(
                res.status.success(),
                "read-only `skra export --format {fmt}` failed: {}",
                String::from_utf8_lossy(&res.stderr)
            );
            assert!(out_file.exists());
        }

        // Restore permissions so TempDir cleans up cleanly.
        let _ = std::fs::set_permissions(&ro_bundle, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::set_permissions(
            ro_bundle.join("blobs"),
            std::fs::Permissions::from_mode(0o755),
        );
        let _ = std::fs::set_permissions(
            ro_bundle.join("data.sqlite"),
            std::fs::Permissions::from_mode(0o644),
        );
        let _ = std::fs::set_permissions(
            ro_bundle.join("manifest.json"),
            std::fs::Permissions::from_mode(0o644),
        );
    }

    Ok(())
}

#[cfg(unix)]
#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round2_f009_cli_rejects_dotdot_nonexistent_symlink_ancestor_bypass() -> TestResult {
    use std::os::unix::fs::symlink;

    let bin = env!("CARGO_BIN_EXE_skra");
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("cli_sym_db");
    let init = Command::new(bin)
        .args(["init", &db_dir.to_string_lossy(), "--name", "SymBypass"])
        .output()?;
    assert!(init.status.success());

    let outside = tmp.path().join("outside_dir");
    std::fs::create_dir_all(&outside)?;
    let sym_dir = tmp.path().join("sym_dir");
    symlink(&outside, &sym_dir)?;

    let bypass_base = tmp.path().join("nonexistent").join("..").join("sym_dir");

    // 1. `skra dump-schema --out <tmp>/nonexistent/../sym_dir/schema.json` must be rejected!
    let dump_out = bypass_base.join("schema.json");
    let dump_res = Command::new(bin)
        .args([
            "dump-schema",
            &db_dir.to_string_lossy(),
            "--out",
            &dump_out.to_string_lossy(),
        ])
        .output()?;
    assert!(
        !dump_res.status.success(),
        "expected dump-schema to reject nonexistent/../sym_dir bypass"
    );
    assert!(!outside.join("schema.json").exists());
    assert!(!tmp.path().join("nonexistent").exists());

    // 2. `skra schema types --out <tmp>/nonexistent/../sym_dir/types.d.ts` must be rejected!
    let types_out = bypass_base.join("types.d.ts");
    let types_res = Command::new(bin)
        .args([
            "schema",
            "types",
            &db_dir.to_string_lossy(),
            "--out",
            &types_out.to_string_lossy(),
        ])
        .output()?;
    assert!(
        !types_res.status.success(),
        "expected schema types to reject nonexistent/../sym_dir bypass"
    );
    assert!(!outside.join("types.d.ts").exists());
    assert!(!tmp.path().join("nonexistent").exists());

    // 3. `skra export --format sqlite --out <tmp>/nonexistent/../sym_dir/out.sqlite` must be rejected!
    let exp_out = bypass_base.join("out.sqlite");
    let exp_res = Command::new(bin)
        .args([
            "export",
            &db_dir.to_string_lossy(),
            "--format",
            "sqlite",
            "--out",
            &exp_out.to_string_lossy(),
        ])
        .output()?;
    assert!(
        !exp_res.status.success(),
        "expected export to reject nonexistent/../sym_dir bypass"
    );
    assert!(!outside.join("out.sqlite").exists());
    assert!(!tmp.path().join("nonexistent").exists());

    // 4. `skra backup <db> <tmp>/nonexistent/../sym_dir/bak.sqlite` must be rejected!
    let bak_out = bypass_base.join("bak.sqlite");
    let bak_res = Command::new(bin)
        .args([
            "backup",
            &db_dir.to_string_lossy(),
            &bak_out.to_string_lossy(),
        ])
        .output()?;
    assert!(
        !bak_res.status.success(),
        "expected backup to reject nonexistent/../sym_dir bypass"
    );
    assert!(!outside.join("bak.sqlite").exists());
    assert!(!tmp.path().join("nonexistent").exists());

    // 5. `skra dump-schema --out <tmp>/nonexistent/../sym_file` rejects with symlink error AND
    //    does NOT create `<tmp>/nonexistent` or overwrite the target file!
    let target_file = tmp.path().join("target_schema.json");
    std::fs::write(&target_file, b"original-schema")?;
    let sym_file = tmp.path().join("sym_file");
    symlink(&target_file, &sym_file)?;
    let sym_file_out = tmp.path().join("nonexistent").join("..").join("sym_file");
    let sym_file_res = Command::new(bin)
        .args([
            "dump-schema",
            &db_dir.to_string_lossy(),
            "--out",
            &sym_file_out.to_string_lossy(),
        ])
        .output()?;
    assert!(
        !sym_file_res.status.success(),
        "expected dump-schema to reject nonexistent/../sym_file"
    );
    assert!(
        !tmp.path().join("nonexistent").exists(),
        "dump-schema must not create stray nonexistent dir"
    );
    assert_eq!(std::fs::read(&target_file)?, b"original-schema");

    // 6. Valid `<tmp>/nonexistent/../collapsed_dump.json` succeeds WITHOUT creating `nonexistent`!
    let collapsed_out = tmp
        .path()
        .join("nonexistent")
        .join("..")
        .join("collapsed_dump.json");
    let ok_res = Command::new(bin)
        .args([
            "dump-schema",
            &db_dir.to_string_lossy(),
            "--out",
            &collapsed_out.to_string_lossy(),
        ])
        .output()?;
    assert!(
        ok_res.status.success(),
        "expected dump-schema to succeed on collapsed valid path: {}",
        String::from_utf8_lossy(&ok_res.stderr)
    );
    assert!(!tmp.path().join("nonexistent").exists());
    assert!(tmp.path().join("collapsed_dump.json").exists());

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn cli_action_bus_capabilities_exec_watch_audit_history_palette_and_exit_codes() -> TestResult {
    use std::io::Write as _;
    use std::process::Stdio;

    let bin = env!("CARGO_BIN_EXE_skra");
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("action_cli_db");

    let init = Command::new(bin)
        .args(["init", &db_dir.to_string_lossy(), "--name", "ActionCLI"])
        .output()?;
    assert!(init.status.success());

    // 1. `skra capabilities --json` succeeds with exit 0 and >= 70 actions.
    let cap = Command::new(bin)
        .args(["capabilities", "--json"])
        .output()?;
    assert!(cap.status.success());
    let cap_json: serde_json::Value = serde_json::from_slice(&cap.stdout)?;
    assert_eq!(cap_json["protocol_version"], "v0.1");
    assert!(cap_json["action_count"].as_u64().unwrap_or(0) >= 70);

    // 2. Non-TTY piped `skra exec --stdin` for Tier-2 schema.create_table returns exit 6
    //    (`SKRA_APPROVAL_REQUIRED`) with a cryptographic `plan_hash`, then succeeds once approved!
    let create_req = serde_json::json!({
        "api_version": "v0.1",
        "action": "schema.create_table",
        "idempotency_key": "cli-create-tasks",
        "payload": {
            "op": "create_table",
            "api_name": "tasks",
            "display_name": "Tasks",
            "columns": [
                { "api_name": "title", "display_name": "Title", "field_type": "text" }
            ]
        }
    });
    let mut unapproved = Command::new(bin)
        .args(["exec", &db_dir.to_string_lossy(), "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = unapproved.stdin.take() {
        stdin.write_all(create_req.to_string().as_bytes())?;
    }
    let gate_out = unapproved.wait_with_output()?;
    assert_eq!(gate_out.status.code(), Some(6));
    let gate_json: serde_json::Value = serde_json::from_slice(&gate_out.stdout)?;
    assert_eq!(gate_json["error"]["code"], "SKRA_APPROVAL_REQUIRED");
    let plan_hash = gate_json["error"]["params"]["plan_hash"]
        .as_str()
        .ok_or("missing plan_hash")?
        .to_owned();

    let mut child = Command::new(bin)
        .args([
            "exec",
            &db_dir.to_string_lossy(),
            "--stdin",
            "--approve-plan",
            &plan_hash,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(create_req.to_string().as_bytes())?;
    }
    let exec_out = child.wait_with_output()?;
    assert!(
        exec_out.status.success(),
        "exec create_table failed: stdout={} stderr={}",
        String::from_utf8_lossy(&exec_out.stdout),
        String::from_utf8_lossy(&exec_out.stderr)
    );
    let exec_json: serde_json::Value = serde_json::from_slice(&exec_out.stdout)?;
    assert_eq!(exec_json["ok"], true);
    assert_eq!(exec_json["meta"]["idempotency"]["status"], "executed");

    // 3. Replaying same idempotency key with DIFFERENT payload returns POSIX exit code 5 (Conflict)!
    let conflict_out = Command::new(bin)
        .args([
            "exec",
            &db_dir.to_string_lossy(),
            "--action",
            "record.insert",
            "--idempotency-key",
            "cli-create-tasks",
            "--payload",
            r#"{"table":"tasks","values":{"title":{"type":"text","value":"Mismatch"}}}"#,
        ])
        .output()?;
    assert_eq!(conflict_out.status.code(), Some(5));
    let conflict_json: serde_json::Value = serde_json::from_slice(&conflict_out.stdout)?;
    assert_eq!(conflict_json["error"]["code"], "SKRA_IDEMPOTENCY_CONFLICT");

    // 4. Unknown field in RequestEnvelope returns POSIX exit code 2 (Usage)!
    let mut bad_child = Command::new(bin)
        .args(["exec", &db_dir.to_string_lossy(), "--stdin", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = bad_child.stdin.take() {
        stdin.write_all(br#"{"api_version":"v0.1","action":"db.info","extra_bogus":1}"#)?;
    }
    let bad_out = bad_child.wait_with_output()?;
    assert_eq!(bad_out.status.code(), Some(2));
    let bad_json: serde_json::Value = serde_json::from_slice(&bad_out.stdout)?;
    assert_eq!(bad_json["error"]["code"], "SKRA_UNKNOWN_FIELD");

    // 5. Missing table returns POSIX exit code 4 (NotFound)!
    let nf_out = Command::new(bin)
        .args([
            "exec",
            &db_dir.to_string_lossy(),
            "--action",
            "record.insert",
            "--payload",
            r#"{"table":"does_not_exist","values":{}}"#,
        ])
        .output()?;
    assert_eq!(nf_out.status.code(), Some(4));

    // 6. Insert a record via `--action`, then verify `watch`, `audit`, `history`, and `palette`!
    let ins_out = Command::new(bin)
        .args([
            "exec",
            &db_dir.to_string_lossy(),
            "--action",
            "record.insert",
            "--payload",
            r#"{"table":"tasks","values":{"title":{"type":"text","value":"Ship M4b"}}}"#,
        ])
        .output()?;
    assert!(ins_out.status.success());

    let watch = Command::new(bin)
        .args([
            "watch",
            &db_dir.to_string_lossy(),
            "--since",
            "0",
            "--once",
            "--json",
        ])
        .output()?;
    assert!(watch.status.success());
    let watch_json: serde_json::Value = serde_json::from_slice(&watch.stdout)?;
    assert!(watch_json["data"]["next_seq"].as_u64().unwrap_or(0) >= 2);

    let audit = Command::new(bin)
        .args([
            "audit",
            &db_dir.to_string_lossy(),
            "--limit",
            "10",
            "--json",
        ])
        .output()?;
    assert!(audit.status.success());
    let audit_json: serde_json::Value = serde_json::from_slice(&audit.stdout)?;
    assert!(
        audit_json["data"]["entries"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );

    let hist = Command::new(bin)
        .args(["history", &db_dir.to_string_lossy(), "status", "--json"])
        .output()?;
    assert!(hist.status.success());
    let hist_json: serde_json::Value = serde_json::from_slice(&hist.stdout)?;
    assert_eq!(hist_json["data"]["can_undo"], true);

    let pal = Command::new(bin)
        .args(["palette", &db_dir.to_string_lossy(), "t:tas", "--json"])
        .output()?;
    assert!(pal.status.success());
    let pal_json: serde_json::Value = serde_json::from_slice(&pal.stdout)?;
    assert_eq!(pal_json["data"]["items"][0]["subtitle"], "tasks");

    Ok(())
}
