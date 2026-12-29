//! Command-line interface for Skra (strict read-only diagnostics, integrity checks, and backups).

use std::path::PathBuf;
use std::process::ExitCode;

use skra_query::MAX_PAGE_SIZE;
use skra_script::ScriptLimits;
use skra_storage::{
    CATALOG_SCHEMA_VERSION, CreateConfig, Database, INLINE_BLOB_THRESHOLD_BYTES, StoragePolicy,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result<ExitCode, String> {
    match args.first().map(String::as_str) {
        None | Some("help" | "-h" | "--help") => {
            print_usage();
            Ok(ExitCode::SUCCESS)
        }
        Some("info") => {
            if args.len() > 1 {
                return Err(format!("unexpected argument for `info`: {}", args[1]));
            }
            print_info();
            Ok(ExitCode::SUCCESS)
        }
        Some("init") => cmd_init(&args[1..]),
        Some("inspect") => cmd_inspect(&args[1..]),
        Some("verify") => cmd_verify(&args[1..]),
        Some("backup") => cmd_backup(&args[1..]),
        Some("--version" | "-V") => {
            println!("skra {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::SUCCESS)
        }
        Some(other) => Err(format!("unknown command: `{other}` (run `skra --help`)")),
    }
}

fn cmd_init(args: &[String]) -> Result<ExitCode, String> {
    let mut dir: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut locale = "en".to_owned();
    let mut end_of_opts = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if !end_of_opts {
            match arg {
                "--" => {
                    end_of_opts = true;
                    i += 1;
                    continue;
                }
                "-h" | "--help" => {
                    println!("Usage: skra init <dir> [--name <name>] [--locale <en|de>]");
                    return Ok(ExitCode::SUCCESS);
                }
                "--name" => {
                    let val = args.get(i + 1).ok_or("--name requires a value")?;
                    if val.is_empty() {
                        return Err("--name cannot be empty".to_owned());
                    }
                    name = Some(val.clone());
                    i += 2;
                    continue;
                }
                "--locale" => {
                    let val = args.get(i + 1).ok_or("--locale requires a value")?;
                    if val.is_empty() {
                        return Err("--locale cannot be empty".to_owned());
                    }
                    locale.clone_from(val);
                    i += 2;
                    continue;
                }
                flag if flag.starts_with('-') => return Err(format!("unknown flag: {flag}")),
                _ => {}
            }
        }
        if dir.is_some() {
            return Err(format!("unexpected extra argument: {arg}"));
        }
        dir = Some(PathBuf::from(arg));
        i += 1;
    }

    let dir = dir.ok_or("usage: skra init <dir> [--name <name>] [--locale <en|de>]")?;
    let effective_name = name.unwrap_or_else(|| {
        dir.file_name()
            .map_or_else(|| "Skra".to_owned(), |n| n.to_string_lossy().into_owned())
    });

    let mut cfg = CreateConfig::new(effective_name);
    cfg.default_locale = locale;
    let db = Database::create(&dir, &cfg).map_err(|e| e.to_string())?;
    println!(
        "Initialized Skra database `{}` ({}) at {}",
        db.manifest().name,
        db.manifest().db_id,
        dir.display()
    );
    Ok(ExitCode::SUCCESS)
}

fn parse_dir_and_json_flag(args: &[String], usage: &str) -> Result<Option<(String, bool)>, String> {
    let mut dir: Option<String> = None;
    let mut as_json = false;
    let mut end_of_opts = false;
    for arg in args {
        if !end_of_opts {
            match arg.as_str() {
                "--" => {
                    end_of_opts = true;
                    continue;
                }
                "-h" | "--help" => {
                    println!("Usage: {usage}");
                    return Ok(None);
                }
                "--json" => {
                    as_json = true;
                    continue;
                }
                flag if flag.starts_with('-') => return Err(format!("unknown flag: {flag}")),
                _ => {}
            }
        }
        if dir.is_some() {
            return Err(format!("unexpected extra argument: {arg}"));
        }
        dir = Some(arg.clone());
    }
    let dir = dir.ok_or_else(|| format!("usage: {usage}"))?;
    Ok(Some((dir, as_json)))
}

fn cmd_inspect(args: &[String]) -> Result<ExitCode, String> {
    let Some((dir_str, as_json)) = parse_dir_and_json_flag(args, "skra inspect <dir> [--json]")?
    else {
        return Ok(ExitCode::SUCCESS);
    };
    let (manifest, stats, warnings) =
        Database::inspect_readonly(&dir_str).map_err(|e| e.to_string())?;

    if as_json {
        let payload = serde_json::json!({
            "manifest": manifest,
            "stats": stats,
            "warnings": warnings,
        });
        let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
        println!("{text}");
    } else {
        println!("Database : {} ({})", manifest.name, manifest.db_id);
        println!(
            "Format   : engine v{}, schema v{}",
            manifest.format_version, stats.schema_version.0
        );
        println!(
            "Tables   : {} active, {} archived",
            stats.active_tables, stats.archived_tables
        );
        println!("Columns  : {} active", stats.active_columns);
        println!("Relations: {} active", stats.active_relations);
        println!("Records  : {} active", stats.total_active_records);
        println!("Blobs    : {}", stats.total_blobs);
        println!("Issues   : {} open", stats.open_cell_issues);
        println!("OpLog    : {} entries", stats.oplog_entries);
        for w in &warnings {
            eprintln!("warning: {w:?}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_verify(args: &[String]) -> Result<ExitCode, String> {
    let Some((dir_str, as_json)) = parse_dir_and_json_flag(args, "skra verify <dir> [--json]")?
    else {
        return Ok(ExitCode::SUCCESS);
    };
    let report = Database::verify_readonly(&dir_str).map_err(|e| e.to_string())?;

    if as_json {
        let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{text}");
    } else if report.ok {
        println!(
            "OK: verified {} table(s), {} view(s), {} blob(s)",
            report.tables_checked, report.views_checked, report.blobs_checked
        );
    } else {
        eprintln!("FAILED: {} issue(s) found:", report.issues.len());
        for issue in &report.issues {
            eprintln!("  [{}] {}", issue.category, issue.detail);
        }
    }

    if report.ok {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

fn cmd_backup(args: &[String]) -> Result<ExitCode, String> {
    let mut positional: Vec<String> = Vec::new();
    let mut end_of_opts = false;
    for arg in args {
        if !end_of_opts {
            match arg.as_str() {
                "--" => {
                    end_of_opts = true;
                    continue;
                }
                "-h" | "--help" => {
                    println!("Usage: skra backup <dir> <target.sqlite>");
                    return Ok(ExitCode::SUCCESS);
                }
                flag if flag.starts_with('-') => return Err(format!("unknown flag: {flag}")),
                _ => {}
            }
        }
        positional.push(arg.clone());
    }
    if positional.len() != 2 {
        return Err("usage: skra backup <dir> <target.sqlite>".to_owned());
    }
    let opened =
        Database::open(&positional[0], StoragePolicy::default()).map_err(|e| e.to_string())?;
    opened
        .db
        .create_backup(&positional[1])
        .map_err(|e| e.to_string())?;
    println!("Backup written to {}", positional[1]);
    Ok(ExitCode::SUCCESS)
}

fn print_info() {
    let policy = StoragePolicy::default();
    let limits = ScriptLimits::default();
    println!("Skra v{}", env!("CARGO_PKG_VERSION"));
    println!("  catalog_schema_version : {}", CATALOG_SCHEMA_VERSION.0);
    println!("  wal_mode               : {}", policy.wal_mode);
    println!("  enforce_foreign_keys   : {}", policy.enforce_foreign_keys);
    println!("  inline_blob_threshold  : {INLINE_BLOB_THRESHOLD_BYTES} bytes");
    println!("  max_page_size          : {MAX_PAGE_SIZE}");
    println!("  script_timeout_ms      : {}", limits.timeout_ms);
}

fn print_usage() {
    println!(
        "Skra v{} — local-first relational database engine",
        env!("CARGO_PKG_VERSION")
    );
    println!();
    println!("Usage:");
    println!("  skra info                                       Print engine configuration");
    println!("  skra init <dir> [--name <name>] [--locale <l>]  Create a new database bundle");
    println!("  skra inspect <dir> [--json]                     Show catalog and record stats");
    println!("  skra verify <dir> [--json]                      Verify SQLite, views, and blobs");
    println!("  skra backup <dir> <target.sqlite>               Create consistent SQLite backup");
    println!("  skra --version                                  Print version");
}
