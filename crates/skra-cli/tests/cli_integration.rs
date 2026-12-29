//! Integration tests exercising `skra` CLI commands (`init`, `inspect`, `verify`, `backup`).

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
