//! `skra export`, `skra import`, and `skra dump-schema` CLI subcommands.

use std::path::PathBuf;
use std::process::ExitCode;

use skra_model::{
    CatalogSnapshot, ColumnId, CsvExportOptions, DateFormatHint, ExportFormat, FkLookupPolicy,
    ImportErrorPolicy, ImportFormat, ImportProfileConfig, ImportUpsertMode, TableDef,
    TabularExportOptions,
};
use skra_storage::{Database, StoragePolicy, codec, exchange};

use crate::{resolve_table, validate_protected_bundle_out_path, write_file_atomic_no_symlink};

const EXPORT_USAGE: &str = "skra export <db-dir> --format <skra|sqlite|csv|xlsx|json|ndjson> --out <path> [--table <api_name>] [--delimiter <char>] [--no-formula-guard] [--bom] [--sheet <name>] [--json]";
const IMPORT_USAGE: &str = "skra import <db-dir> --format <skra|csv|xlsx|json|ndjson> --in <path> [--table <api_name>] [--upsert-key <col_api_name>] [--upsert-mode <insert|update|upsert>] [--delimiter <char>] [--sheet <name>] [--no-header] [--date-format <iso|dmy-dot|dmy-slash|mdy-slash|auto>] [--fk-policy <quarantine|skip|create-stub>] [--error-policy <quarantine|skip|abort>] [--dry-run] [--json]";
const DUMP_SCHEMA_USAGE: &str = "skra dump-schema <db-dir> [--out <path>]";

#[allow(clippy::too_many_lines)]
pub(crate) fn cmd_export(args: &[String]) -> Result<ExitCode, String> {
    let mut dir: Option<PathBuf> = None;
    let mut format_str: Option<String> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut table_selector: Option<String> = None;
    let mut delimiter: char = ',';
    let mut protect_formulas = true;
    let mut include_bom = false;
    let mut sheet_name: Option<String> = None;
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
                    println!("Usage: {EXPORT_USAGE}");
                    return Ok(ExitCode::SUCCESS);
                }
                "--format" => {
                    let val = args.get(i + 1).ok_or("--format requires a value")?;
                    format_str = Some(val.clone());
                    i += 2;
                    continue;
                }
                "--out" => {
                    let val = args.get(i + 1).ok_or("--out requires a file path")?;
                    out_path = Some(PathBuf::from(val));
                    i += 2;
                    continue;
                }
                "--table" => {
                    let val = args.get(i + 1).ok_or("--table requires a table name")?;
                    table_selector = Some(val.clone());
                    i += 2;
                    continue;
                }
                "--delimiter" => {
                    let val = args.get(i + 1).ok_or("--delimiter requires a character")?;
                    delimiter = parse_delimiter_arg(val)?;
                    i += 2;
                    continue;
                }
                "--no-formula-guard" => {
                    protect_formulas = false;
                    i += 1;
                    continue;
                }
                "--bom" => {
                    include_bom = true;
                    i += 1;
                    continue;
                }
                "--sheet" => {
                    let val = args.get(i + 1).ok_or("--sheet requires a worksheet name")?;
                    sheet_name = Some(val.clone());
                    i += 2;
                    continue;
                }
                "--json" => {
                    as_json = true;
                    i += 1;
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

    let dir = dir.ok_or_else(|| format!("usage: {EXPORT_USAGE}"))?;
    let fmt_raw = format_str.ok_or("--format is required")?;
    let out = out_path.ok_or("--out is required")?;

    validate_protected_bundle_out_path(&dir, &out)?;

    match fmt_raw.to_ascii_lowercase().as_str() {
        "skra" | "skra_archive" => {
            let summary =
                exchange::export_skra_archive_readonly(&dir, &out).map_err(|e| e.to_string())?;
            if as_json {
                let text = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                println!(
                    "Exported .skra archive to {} ({} bytes, {} external blob(s))",
                    out.display(),
                    summary.archive_bytes,
                    summary.external_blobs_exported
                );
            }
        }
        "sqlite" | "flat_sqlite" => {
            exchange::export_flat_sqlite_readonly(&dir, &out).map_err(|e| e.to_string())?;
            if as_json {
                let payload = serde_json::json!({
                    "format": "sqlite",
                    "out": out.display().to_string(),
                });
                let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                println!("Exported standalone SQLite snapshot to {}", out.display());
            }
        }
        "csv" | "xlsx" | "json" | "ndjson" => {
            let table_name = table_selector
                .as_deref()
                .ok_or("--table <api_name> is required for tabular exports")?;
            let (conn, _ver) = codec::open_readonly_validated(&dir).map_err(|e| e.to_string())?;
            let catalog = codec::load_catalog(&conn).map_err(|e| e.to_string())?;
            drop(conn);
            let table = resolve_table(&catalog, table_name)?;
            let rows = match fmt_raw.to_ascii_lowercase().as_str() {
                "csv" => {
                    let opts = TabularExportOptions {
                        table_id: table.id,
                        format: ExportFormat::Csv,
                        columns: None,
                        filter: None,
                        sorts: Vec::new(),
                        include_deleted: false,
                        csv: CsvExportOptions {
                            delimiter,
                            include_bom,
                            protect_formulas,
                            locale: None,
                            include_header: true,
                        },
                        sheet_name: None,
                    };
                    exchange::export_table_csv_readonly(&dir, &opts, &out)
                        .map_err(|e| e.to_string())?
                }
                "xlsx" => {
                    let opts = TabularExportOptions {
                        table_id: table.id,
                        format: ExportFormat::Xlsx,
                        columns: None,
                        filter: None,
                        sorts: Vec::new(),
                        include_deleted: false,
                        csv: CsvExportOptions::default(),
                        sheet_name,
                    };
                    exchange::export_table_xlsx_readonly(&dir, table.id, &out, &opts)
                        .map_err(|e| e.to_string())?
                }
                "json" => {
                    let opts = TabularExportOptions {
                        table_id: table.id,
                        format: ExportFormat::Json,
                        columns: None,
                        filter: None,
                        sorts: Vec::new(),
                        include_deleted: false,
                        csv: CsvExportOptions::default(),
                        sheet_name: None,
                    };
                    exchange::export_table_json_readonly(&dir, &opts, &out)
                        .map_err(|e| e.to_string())?
                }
                "ndjson" => {
                    let opts = TabularExportOptions {
                        table_id: table.id,
                        format: ExportFormat::Ndjson,
                        columns: None,
                        filter: None,
                        sorts: Vec::new(),
                        include_deleted: false,
                        csv: CsvExportOptions::default(),
                        sheet_name: None,
                    };
                    exchange::export_table_json_readonly(&dir, &opts, &out)
                        .map_err(|e| e.to_string())?
                }
                _ => return Err(format!("unsupported export format: `{fmt_raw}`")),
            };

            if as_json {
                let payload = serde_json::json!({
                    "format": fmt_raw.to_ascii_lowercase(),
                    "table": table.api_name.as_str(),
                    "rows_exported": rows,
                    "out": out.display().to_string(),
                });
                let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                println!(
                    "Exported {rows} row(s) from `{}` to {}",
                    table.api_name.as_str(),
                    out.display()
                );
            }
        }
        other => {
            return Err(format!(
                "unsupported --format `{other}` (expected skra|sqlite|csv|xlsx|json|ndjson)"
            ));
        }
    }

    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_lines)]
pub(crate) fn cmd_import(args: &[String]) -> Result<ExitCode, String> {
    let mut dir: Option<PathBuf> = None;
    let mut format_str: Option<String> = None;
    let mut in_path: Option<PathBuf> = None;
    let mut table_selector: Option<String> = None;
    let mut upsert_keys: Vec<String> = Vec::new();
    let mut upsert_mode_override: Option<ImportUpsertMode> = None;
    let mut delimiter: Option<char> = None;
    let mut sheet_name: Option<String> = None;
    let mut has_header = true;
    let mut date_format = DateFormatHint::Auto;
    let mut fk_policy = FkLookupPolicy::QuarantineMissing;
    let mut error_policy = ImportErrorPolicy::QuarantineCell;
    let mut dry_run = false;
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
                    println!("Usage: {IMPORT_USAGE}");
                    return Ok(ExitCode::SUCCESS);
                }
                "--format" => {
                    let val = args.get(i + 1).ok_or("--format requires a value")?;
                    format_str = Some(val.clone());
                    i += 2;
                    continue;
                }
                "--in" => {
                    let val = args.get(i + 1).ok_or("--in requires a file path")?;
                    in_path = Some(PathBuf::from(val));
                    i += 2;
                    continue;
                }
                "--table" => {
                    let val = args.get(i + 1).ok_or("--table requires a table name")?;
                    table_selector = Some(val.clone());
                    i += 2;
                    continue;
                }
                "--upsert-key" => {
                    let val = args
                        .get(i + 1)
                        .ok_or("--upsert-key requires a column name")?;
                    for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        upsert_keys.push(part.to_owned());
                    }
                    i += 2;
                    continue;
                }
                "--upsert-mode" => {
                    let val = args.get(i + 1).ok_or("--upsert-mode requires a value")?;
                    upsert_mode_override = Some(parse_upsert_mode(val)?);
                    i += 2;
                    continue;
                }
                "--delimiter" => {
                    let val = args.get(i + 1).ok_or("--delimiter requires a character")?;
                    delimiter = Some(parse_delimiter_arg(val)?);
                    i += 2;
                    continue;
                }
                "--sheet" => {
                    let val = args.get(i + 1).ok_or("--sheet requires a worksheet name")?;
                    sheet_name = Some(val.clone());
                    i += 2;
                    continue;
                }
                "--no-header" => {
                    has_header = false;
                    i += 1;
                    continue;
                }
                "--date-format" => {
                    let val = args.get(i + 1).ok_or("--date-format requires a value")?;
                    date_format = parse_date_format_arg(val)?;
                    i += 2;
                    continue;
                }
                "--fk-policy" => {
                    let val = args.get(i + 1).ok_or("--fk-policy requires a value")?;
                    fk_policy = parse_fk_policy(val)?;
                    i += 2;
                    continue;
                }
                "--error-policy" => {
                    let val = args.get(i + 1).ok_or("--error-policy requires a value")?;
                    error_policy = parse_error_policy(val)?;
                    i += 2;
                    continue;
                }
                "--dry-run" => {
                    dry_run = true;
                    i += 1;
                    continue;
                }
                "--json" => {
                    as_json = true;
                    i += 1;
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

    let dir = dir.ok_or_else(|| format!("usage: {IMPORT_USAGE}"))?;
    let fmt_raw = format_str.ok_or("--format is required")?;
    let input = in_path.ok_or("--in is required")?;

    let fmt_lower = fmt_raw.to_ascii_lowercase();
    if fmt_lower == "skra" || fmt_lower == "skra_archive" {
        if dry_run {
            return Err(
                "--dry-run is only supported for tabular formats (csv|xlsx|json|ndjson)".to_owned(),
            );
        }
        let db = Database::import_skra_archive(&input, &dir).map_err(|e| e.to_string())?;
        if as_json {
            let payload = serde_json::json!({
                "format": "skra",
                "db_id": db.manifest().db_id,
                "name": db.manifest().name,
                "dest": dir.display().to_string(),
            });
            let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
            println!("{text}");
        } else {
            println!(
                "Imported verified Skra archive `{}` ({}) into {}",
                db.manifest().name,
                db.manifest().db_id,
                dir.display()
            );
        }
        return Ok(ExitCode::SUCCESS);
    }

    let import_format = match fmt_lower.as_str() {
        "csv" => ImportFormat::Csv,
        "xlsx" => ImportFormat::Xlsx,
        "json" => ImportFormat::Json,
        "ndjson" => ImportFormat::Ndjson,
        other => {
            return Err(format!(
                "unsupported --format `{other}` (expected skra|csv|xlsx|json|ndjson)"
            ));
        }
    };

    if dry_run {
        let preview = Database::preview_tabular_import(
            &input,
            import_format,
            delimiter,
            sheet_name.as_deref(),
            has_header,
            25,
        )
        .map_err(|e| e.to_string())?;
        let text = serde_json::to_string_pretty(&preview).map_err(|e| e.to_string())?;
        println!("{text}");
        return Ok(ExitCode::SUCCESS);
    }

    let table_name = table_selector
        .as_deref()
        .ok_or("--table <api_name> is required for tabular imports")?;
    let outcome = Database::open(&dir, StoragePolicy::default()).map_err(|e| e.to_string())?;
    let db = outcome.db;
    let catalog = db.catalog().map_err(|e| e.to_string())?;
    let table = resolve_table(&catalog, table_name)?;

    let upsert_key_columns = resolve_column_ids(&catalog, table, &upsert_keys)?;
    let upsert_mode = match upsert_mode_override {
        Some(m) => m,
        None if !upsert_key_columns.is_empty() => ImportUpsertMode::Upsert,
        None => ImportUpsertMode::InsertOnly,
    };

    let profile = ImportProfileConfig {
        format: import_format,
        delimiter,
        has_header,
        sheet_name,
        date_format,
        upsert_mode,
        upsert_key_columns,
        fk_policy,
        error_policy,
        mappings: Vec::new(),
    };

    let report = db
        .run_tabular_import(table.id, &input, &profile)
        .map_err(|e| e.to_string())?;

    if as_json {
        let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{text}");
    } else {
        println!(
            "Imported into `{}`: {} inserted, {} updated, {} skipped, {} quarantined cell(s) (total {} row(s))",
            table.api_name.as_str(),
            report.inserted_rows,
            report.updated_rows,
            report.skipped_rows,
            report.quarantined_cells,
            report.total_rows
        );
    }
    Ok(ExitCode::SUCCESS)
}

pub(crate) fn cmd_dump_schema(args: &[String]) -> Result<ExitCode, String> {
    let mut dir: Option<PathBuf> = None;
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
                    println!("Usage: {DUMP_SCHEMA_USAGE}");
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
        dir = Some(PathBuf::from(arg));
        i += 1;
    }

    let dir = dir.ok_or_else(|| format!("usage: {DUMP_SCHEMA_USAGE}"))?;
    let dump = Database::export_schema_dump_readonly(&dir).map_err(|e| e.to_string())?;
    let mut json = serde_json::to_string_pretty(&dump).map_err(|e| e.to_string())?;
    json.push('\n');

    if let Some(path) = out_path {
        validate_protected_bundle_out_path(&dir, &path)?;
        write_file_atomic_no_symlink(&path, Some(&dir), json.as_bytes())?;
    } else {
        print!("{json}");
    }
    Ok(ExitCode::SUCCESS)
}

fn resolve_column_ids(
    catalog: &CatalogSnapshot,
    table: &TableDef,
    names: &[String],
) -> Result<Vec<ColumnId>, String> {
    let mut ids = Vec::with_capacity(names.len());
    for raw in names {
        let lower = raw.to_lowercase();
        let col = catalog
            .columns
            .iter()
            .filter(|c| c.table_id == table.id && c.archived_at.is_none())
            .find(|c| {
                c.api_name.as_str().to_lowercase() == lower
                    || c.display_name.as_str().to_lowercase() == lower
                    || c.id.to_string() == *raw
            })
            .ok_or_else(|| {
                format!(
                    "column `{raw}` not found on table `{}`",
                    table.api_name.as_str()
                )
            })?;
        ids.push(col.id);
    }
    Ok(ids)
}

fn parse_delimiter_arg(raw: &str) -> Result<char, String> {
    match raw {
        "\\t" | "tab" => Ok('\t'),
        s => {
            let mut chars = s.chars();
            let Some(ch) = chars.next() else {
                return Err("--delimiter cannot be empty".to_owned());
            };
            if chars.next().is_some() {
                return Err(format!(
                    "invalid --delimiter `{raw}` (expected a single ASCII character or `tab`)"
                ));
            }
            if !ch.is_ascii() {
                return Err(format!(
                    "invalid --delimiter `{raw}` (expected an ASCII character)"
                ));
            }
            Ok(ch)
        }
    }
}

fn parse_date_format_arg(raw: &str) -> Result<DateFormatHint, String> {
    match raw.to_ascii_lowercase().as_str() {
        "iso" | "iso_ymd" | "ymd" => Ok(DateFormatHint::IsoYmd),
        "dmy-dot" | "dmy_dot" => Ok(DateFormatHint::DmyDot),
        "dmy-slash" | "dmy_slash" => Ok(DateFormatHint::DmySlash),
        "mdy-slash" | "mdy_slash" => Ok(DateFormatHint::MdySlash),
        "auto" => Ok(DateFormatHint::Auto),
        other => Err(format!(
            "unsupported --date-format `{other}` (expected iso|dmy-dot|dmy-slash|mdy-slash|auto)"
        )),
    }
}

fn parse_upsert_mode(raw: &str) -> Result<ImportUpsertMode, String> {
    match raw.to_ascii_lowercase().as_str() {
        "insert" | "insert_only" => Ok(ImportUpsertMode::InsertOnly),
        "update" | "update_only" => Ok(ImportUpsertMode::UpdateOnly),
        "upsert" => Ok(ImportUpsertMode::Upsert),
        other => Err(format!(
            "unsupported --upsert-mode `{other}` (expected insert|update|upsert)"
        )),
    }
}

fn parse_fk_policy(raw: &str) -> Result<FkLookupPolicy, String> {
    match raw.to_ascii_lowercase().as_str() {
        "quarantine" | "quarantine_missing" => Ok(FkLookupPolicy::QuarantineMissing),
        "skip" | "skip_row" => Ok(FkLookupPolicy::SkipRow),
        "create-stub" | "create_related_stub" => Ok(FkLookupPolicy::CreateRelatedStub),
        other => Err(format!(
            "unsupported --fk-policy `{other}` (expected quarantine|skip|create-stub)"
        )),
    }
}

fn parse_error_policy(raw: &str) -> Result<ImportErrorPolicy, String> {
    match raw.to_ascii_lowercase().as_str() {
        "quarantine" | "quarantine_cell" => Ok(ImportErrorPolicy::QuarantineCell),
        "skip" | "skip_row" => Ok(ImportErrorPolicy::SkipRow),
        "abort" | "abort_on_error" => Ok(ImportErrorPolicy::AbortOnError),
        other => Err(format!(
            "unsupported --error-policy `{other}` (expected quarantine|skip|abort)"
        )),
    }
}
