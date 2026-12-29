//! Command-line interface for Skra (strict read-only diagnostics, queries, integrity checks, and backups).

mod sync_cmd;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use skra_model::{
    CatalogSnapshot, CellValue, ColumnRef, CountMode, FilterExpr, IsoDate, Locale, NullsOrder,
    PaginationSpec, QueryContext, QuerySpec, SortClause, SortDirection, SystemColumn, TableDef,
};
use skra_query::{MAX_PAGE_SIZE, QueryEngine, QueryOptions, parse_quick_filter};
use skra_script::{ScriptLimits, generate_typescript_defs};
use skra_storage::{
    CATALOG_SCHEMA_VERSION, CreateConfig, Database, INLINE_BLOB_THRESHOLD_BYTES, StoragePolicy,
    read_manifest,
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
        Some("query") => cmd_query(&args[1..]),
        Some("search") => cmd_search(&args[1..]),
        Some("schema") => cmd_schema(&args[1..]),
        Some("sync") => sync_cmd::cmd_sync(&args[1..]),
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
    Database::backup_readonly(&positional[0], &positional[1]).map_err(|e| e.to_string())?;
    println!("Backup written to {}", positional[1]);
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_lines)]
fn cmd_query(args: &[String]) -> Result<ExitCode, String> {
    const USAGE: &str = "skra query <dir> <table> [--filter <expr>] [--sort <col>:<asc|desc>] [--limit <n>] [--locale <en|de>] [--today <YYYY-MM-DD>] [--json]";

    let mut positional: Vec<String> = Vec::new();
    let mut filter_texts: Vec<String> = Vec::new();
    let mut sort_specs: Vec<String> = Vec::new();
    let mut limit: u16 = 50;
    let mut locale_override: Option<Locale> = None;
    let mut today_override: Option<IsoDate> = None;
    let mut as_json = false;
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
                    println!("Usage: {USAGE}");
                    return Ok(ExitCode::SUCCESS);
                }
                "--json" => {
                    as_json = true;
                    i += 1;
                    continue;
                }
                "--filter" => {
                    let val = args.get(i + 1).ok_or("--filter requires a value")?;
                    filter_texts.push(val.clone());
                    i += 2;
                    continue;
                }
                "--sort" => {
                    let val = args.get(i + 1).ok_or("--sort requires a value")?;
                    sort_specs.push(val.clone());
                    i += 2;
                    continue;
                }
                "--limit" => {
                    let val = args.get(i + 1).ok_or("--limit requires a value")?;
                    limit = val.parse::<u16>().map_err(|_| {
                        format!("invalid --limit `{val}` (expected 1..={MAX_PAGE_SIZE})")
                    })?;
                    if limit == 0 || limit > MAX_PAGE_SIZE {
                        return Err(format!("--limit must be between 1 and {MAX_PAGE_SIZE}"));
                    }
                    i += 2;
                    continue;
                }
                "--locale" => {
                    let val = args.get(i + 1).ok_or("--locale requires a value")?;
                    locale_override = Some(parse_locale(val)?);
                    i += 2;
                    continue;
                }
                "--today" => {
                    let val = args.get(i + 1).ok_or("--today requires YYYY-MM-DD")?;
                    today_override = Some(
                        val.parse::<IsoDate>()
                            .map_err(|e| format!("invalid --today `{val}`: {e}"))?,
                    );
                    i += 2;
                    continue;
                }
                flag if flag.starts_with('-') => return Err(format!("unknown flag: {flag}")),
                _ => {}
            }
        }
        positional.push(arg.to_owned());
        i += 1;
    }

    if positional.len() != 2 {
        return Err(format!("usage: {USAGE}"));
    }

    let dir = &positional[0];
    let table_selector = &positional[1];
    let engine = QueryEngine::open_readonly(dir).map_err(|e| e.to_string())?;
    let catalog = engine.catalog_snapshot().map_err(|e| e.to_string())?;
    let table = resolve_table(&catalog, table_selector)?;

    let locale = match locale_override {
        Some(l) => l,
        None => read_manifest(Path::new(dir))
            .ok()
            .and_then(|m| parse_locale(&m.default_locale).ok())
            .unwrap_or(Locale::En),
    };
    let (now_ms, today) = current_utc_now_and_date(today_override)?;
    let ctx = QueryContext::new(now_ms, today, 0, locale);

    let mut filter_parts = Vec::new();
    let mut hints = Vec::new();
    for raw in &filter_texts {
        let parsed = parse_quick_filter(&catalog, table.id, raw, &ctx);
        if let Some(f) = parsed.filter {
            filter_parts.push(f);
        }
        hints.extend(parsed.hints);
    }
    if !hints.is_empty() {
        return Err(format!("invalid --filter expression: {hints:?}"));
    }
    let filter = match filter_parts.len() {
        0 => None,
        1 => Some(filter_parts.remove(0)),
        _ => Some(FilterExpr::And(filter_parts)),
    };

    let mut sort_clauses = Vec::with_capacity(sort_specs.len());
    for raw_sort in &sort_specs {
        sort_clauses.push(parse_sort_clause(&catalog, table, raw_sort)?);
    }

    let spec = QuerySpec {
        table_id: table.id,
        columns: None,
        filter,
        sort: sort_clauses,
        pagination: PaginationSpec {
            limit,
            ..PaginationSpec::default()
        },
        include_deleted: false,
        include_cell_issues: true,
        count_mode: CountMode::Exact,
    };

    let page = engine
        .query_page(&spec, &ctx, &QueryOptions::default())
        .map_err(|e| e.to_string())?;

    if as_json {
        let payload = serde_json::json!({
            "table": table.api_name.as_str(),
            "table_id": table.id,
            "total_count": page.total_count,
            "has_next": page.has_next,
            "hints": hints,
            "rows": page.rows,
        });
        let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
        println!("{text}");
    } else {
        for hint in &hints {
            eprintln!("hint: {hint:?}");
        }
        let cols: Vec<_> = catalog
            .columns
            .iter()
            .filter(|c| c.table_id == table.id && c.archived_at.is_none())
            .collect();
        let total_str = page
            .total_count
            .map_or_else(|| "?".to_owned(), |c| c.count.to_string());
        println!(
            "Table `{}` ({}) — {} row(s) shown (total: {total_str})",
            table.display_name.as_str(),
            table.api_name.as_str(),
            page.rows.len()
        );
        for row in &page.rows {
            let mut parts = vec![format!("id={}", row.record.id)];
            for col in &cols {
                if let Some(val) = row.record.values.get(&col.id) {
                    parts.push(format!("{}={}", col.api_name.as_str(), format_cell(val)));
                } else if let Some(agg) = row.rollups.get(&col.id) {
                    parts.push(format!("{}={agg:?}", col.api_name.as_str()));
                }
            }
            println!("  {}", parts.join(" | "));
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn cmd_search(args: &[String]) -> Result<ExitCode, String> {
    const USAGE: &str = "skra search <dir> <query> [--limit <n>] [--json]";

    let mut positional: Vec<String> = Vec::new();
    let mut limit: u16 = 25;
    let mut as_json = false;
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
                    println!("Usage: {USAGE}");
                    return Ok(ExitCode::SUCCESS);
                }
                "--json" => {
                    as_json = true;
                    i += 1;
                    continue;
                }
                "--limit" => {
                    let val = args.get(i + 1).ok_or("--limit requires a value")?;
                    limit = val.parse::<u16>().map_err(|_| {
                        format!("invalid --limit `{val}` (expected 1..={MAX_PAGE_SIZE})")
                    })?;
                    if limit == 0 || limit > MAX_PAGE_SIZE {
                        return Err(format!("--limit must be between 1 and {MAX_PAGE_SIZE}"));
                    }
                    i += 2;
                    continue;
                }
                flag if flag.starts_with('-') => return Err(format!("unknown flag: {flag}")),
                _ => {}
            }
        }
        positional.push(arg.to_owned());
        i += 1;
    }

    if positional.len() != 2 {
        return Err(format!("usage: {USAGE}"));
    }

    let engine = QueryEngine::open_readonly(&positional[0]).map_err(|e| e.to_string())?;
    let hits = engine
        .search_global(&positional[1], limit, &QueryOptions::default())
        .map_err(|e| e.to_string())?;

    if as_json {
        let text = serde_json::to_string_pretty(&hits).map_err(|e| e.to_string())?;
        println!("{text}");
    } else if hits.is_empty() {
        println!("No results.");
    } else {
        for hit in &hits {
            println!(
                "[{}] {} (rank={:.3}): {}",
                hit.table_display_name, hit.record_id, hit.rank, hit.snippet
            );
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn parse_locale(raw: &str) -> Result<Locale, String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "de" || lower.starts_with("de-") || lower.starts_with("de_") {
        Ok(Locale::De)
    } else if lower == "en" || lower.starts_with("en-") || lower.starts_with("en_") {
        Ok(Locale::En)
    } else {
        Err(format!(
            "unsupported locale `{raw}` (expected `en` or `de`)"
        ))
    }
}

fn current_utc_now_and_date(today_override: Option<IsoDate>) -> Result<(i64, IsoDate), String> {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let today = if let Some(d) = today_override {
        d
    } else {
        let days = i32::try_from(now_ms.div_euclid(86_400_000)).unwrap_or(0);
        IsoDate::from_days_since_epoch(days).map_err(|e| e.to_string())?
    };
    Ok((now_ms, today))
}

fn resolve_table<'a>(catalog: &'a CatalogSnapshot, selector: &str) -> Result<&'a TableDef, String> {
    let lower = selector.to_lowercase();
    catalog
        .tables
        .iter()
        .filter(|t| t.archived_at.is_none())
        .find(|t| {
            t.api_name.as_str().to_lowercase() == lower
                || t.display_name.as_str().to_lowercase() == lower
                || t.id.to_string() == selector
        })
        .ok_or_else(|| format!("table not found: `{selector}`"))
}

fn resolve_sort_column(
    catalog: &CatalogSnapshot,
    table: &TableDef,
    col_part: &str,
) -> Option<ColumnRef> {
    let lower = col_part.to_lowercase();
    match lower.as_str() {
        "id" | "_id" => Some(ColumnRef::System(SystemColumn::Id)),
        "created_at" | "_created_at" => Some(ColumnRef::System(SystemColumn::CreatedAt)),
        "updated_at" | "_updated_at" => Some(ColumnRef::System(SystemColumn::UpdatedAt)),
        _ => catalog
            .columns
            .iter()
            .filter(|c| c.table_id == table.id && c.archived_at.is_none())
            .find(|c| {
                c.api_name.as_str().to_lowercase() == lower
                    || c.display_name.as_str().to_lowercase() == lower
                    || c.id.to_string() == col_part
            })
            .map(|c| ColumnRef::User(c.id)),
    }
}

fn parse_sort_clause(
    catalog: &CatalogSnapshot,
    table: &TableDef,
    raw: &str,
) -> Result<SortClause, String> {
    // Allow column display names containing `:` when passed verbatim without `:asc`/`:desc`.
    if let Some(column) = resolve_sort_column(catalog, table, raw) {
        return Ok(SortClause {
            column,
            direction: SortDirection::Asc,
            nulls: NullsOrder::Last,
            case_insensitive: false,
        });
    }

    let (col_part, dir_part) = match raw.rsplit_once(':') {
        Some((c, d)) => (c, Some(d)),
        None => (raw, None),
    };
    let direction = match dir_part.map(str::to_ascii_lowercase).as_deref() {
        None | Some("asc") => SortDirection::Asc,
        Some("desc") => SortDirection::Desc,
        Some(other) => {
            return Err(format!(
                "invalid sort direction `{other}` in `{raw}` (expected `asc` or `desc`)"
            ));
        }
    };

    let column = resolve_sort_column(catalog, table, col_part).ok_or_else(|| {
        format!(
            "column `{col_part}` not found on table `{}`",
            table.api_name.as_str()
        )
    })?;

    Ok(SortClause {
        column,
        direction,
        nulls: NullsOrder::Last,
        case_insensitive: false,
    })
}

fn format_cell(val: &CellValue) -> String {
    match val {
        CellValue::Null => "NULL".to_owned(),
        CellValue::Text(s) | CellValue::SingleSelect(s) => s.clone(),
        CellValue::Integer(n) => n.to_string(),
        CellValue::Decimal(d) => d.to_string(),
        CellValue::Float(f) => f.to_string(),
        CellValue::Boolean(b) => b.to_string(),
        CellValue::Date(d) => d.to_string(),
        CellValue::DateTime(ms) => ms.to_string(),
        CellValue::Duration(ms) => format!("{ms}ms"),
        CellValue::MultiSelect(items) => format!("[{}]", items.join(",")),
        CellValue::Relation(rid) => rid.to_string(),
        CellValue::Attachments(hashes) => format!("{} blob(s)", hashes.len()),
        CellValue::Json(v) => v.to_string(),
    }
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

fn cmd_schema(args: &[String]) -> Result<ExitCode, String> {
    match args.first().map(String::as_str) {
        Some("types") => cmd_schema_types(&args[1..]),
        None | Some("-h" | "--help" | "help") => {
            println!("Usage: skra schema types <dir> [--out <file>]");
            Ok(ExitCode::SUCCESS)
        }
        Some(other) => Err(format!("unknown schema subcommand: `{other}`")),
    }
}

fn cmd_schema_types(args: &[String]) -> Result<ExitCode, String> {
    let mut dir: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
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
                    println!("Usage: skra schema types <dir> [--out <file>]");
                    return Ok(ExitCode::SUCCESS);
                }
                "--out" => {
                    if out_path.is_some() {
                        return Err("duplicate flag: --out".to_owned());
                    }
                    let val = args.get(i + 1).ok_or("--out requires a file path")?;
                    out_path = Some(PathBuf::from(val));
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
        dir = Some(arg.to_owned());
        i += 1;
    }

    let dir_str = dir.ok_or("usage: skra schema types <dir> [--out <file>]")?;
    let engine = QueryEngine::open_readonly(&dir_str).map_err(|e| e.to_string())?;
    let catalog = engine.catalog_snapshot().map_err(|e| e.to_string())?;
    let dts = generate_typescript_defs(&catalog);

    if let Some(path) = out_path {
        validate_schema_types_out_path(Path::new(&dir_str), &path)?;
        write_file_atomic_no_symlink(&path, dts.as_bytes())?;
    } else {
        print!("{dts}");
    }
    Ok(ExitCode::SUCCESS)
}

fn validate_schema_types_out_path(bundle_dir: &Path, out_path: &Path) -> Result<(), String> {
    const PROTECTED_FILES: [&str; 4] = [
        "data.sqlite",
        "data.sqlite-wal",
        "data.sqlite-shm",
        "manifest.json",
    ];
    let canon_dir = sync_cmd::resolve_canonical_path(bundle_dir)?;
    let canon_out = sync_cmd::resolve_canonical_path(out_path)?;
    for protected in PROTECTED_FILES {
        if canon_out == canon_dir.join(protected) {
            return Err(format!(
                "refusing to overwrite protected database bundle file {}",
                out_path.display()
            ));
        }
    }
    Ok(())
}

fn write_file_atomic_no_symlink(path: &Path, contents: &[u8]) -> Result<(), String> {
    use std::io::Write as _;

    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing to write through symlink {}",
                    path.display()
                ));
            }
            if !meta.is_file() {
                return Err(format!(
                    "refusing to overwrite non-regular file {}",
                    path.display()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!("failed inspecting {}: {e}", path.display()));
        }
    }

    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let nonce = skra_model::RecordId::new_v7();
    let tmp_path = parent.join(format!(".skra-schema-types-{nonce}.tmp"));

    let write_res = (|| -> Result<(), String> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("failed creating temp file {}: {e}", tmp_path.display()))?;
        file.write_all(contents)
            .map_err(|e| format!("failed writing temp file {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed syncing temp file {}: {e}", tmp_path.display()))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }

    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!(
                "destination {} became a symlink or non-regular file",
                path.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(format!("failed inspecting {}: {e}", path.display()));
        }
    }

    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("failed to write {}: {e}", path.display()));
    }
    if let Ok(dir_f) = std::fs::File::open(parent) {
        let _ = dir_f.sync_all();
    }
    Ok(())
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
    println!("  skra query <dir> <table> [options]              Run a read-only table query");
    println!(
        "  skra search <dir> <query> [--limit N] [--json]  Run a read-only global FTS5 search"
    );
    println!(
        "  skra schema types <dir> [--out <file>]          Emit deterministic TypeScript .d.ts"
    );
    println!("  skra sync <keygen|status|conflicts|folder>      Manage multi-device E2EE sync");
    println!("  skra --version                                  Print version");
}
