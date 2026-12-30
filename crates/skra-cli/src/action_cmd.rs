//! Unified Action Bus CLI commands (`capabilities`, `exec`, `watch`, `audit`, `history`, `palette`)
//! emitting canonical `ResponseEnvelope` JSON and deterministic POSIX exit codes (`0..7`).
//!
//! Read-only commands open databases strictly via [`Database::open_readonly`] so read-only bundles
//! and older format versions are never mutated in-place.

use std::io::{IsTerminal, Read};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use skra_action::{
    ActionDispatcher, ActionId, ApiError, ApiErrorCode, ApprovalGrant, CallerContext,
    CallerIdentity, PROTOCOL_VERSION, RequestEnvelope, ResponseEnvelope, RiskTier,
    generate_actions_manifest,
};
use skra_model::{Preconditions, SchemaVersion};
use skra_storage::{Database, StoragePolicy};

/// Bounded maximum JSON payload size accepted over `--stdin` (4 MiB — Invariant #1).
const MAX_STDIN_BYTES: u64 = 4 * 1024 * 1024;
/// Default polling interval for streaming `skra watch` (without `--once`).
const WATCH_POLL_INTERVAL_MS: u64 = 500;

fn wants_json_flag(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "--json" {
            return true;
        }
    }
    false
}

/// `skra capabilities [--json]`
pub(crate) fn cmd_capabilities(args: &[String]) -> Result<ExitCode, String> {
    let as_json = wants_json_flag(args);
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("Usage: skra capabilities [--json]");
                return Ok(ExitCode::SUCCESS);
            }
            "--json" => {}
            flag => {
                return Ok(emit_usage_error(
                    as_json,
                    format!("unknown argument for `capabilities`: {flag}"),
                ));
            }
        }
    }
    let manifest = generate_actions_manifest();
    if as_json {
        let out = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
        println!("{out}");
    } else {
        let proto = manifest["protocol_version"]
            .as_str()
            .unwrap_or(PROTOCOL_VERSION);
        let actions = manifest["action_count"].as_u64().unwrap_or(0);
        let errors = manifest["error_count"].as_u64().unwrap_or(0);
        println!("Skra Action Bus {proto}: {actions} actions, {errors} permanent error codes");
        if let Some(arr) = manifest["actions"].as_array() {
            for item in arr {
                let id = item["id"].as_str().unwrap_or("");
                let risk = item["risk"].as_str().unwrap_or("");
                let summary = item["summary"].as_str().unwrap_or("");
                println!("  {id:<34} [{risk:<12}] {summary}");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `skra exec <dir> (--stdin | --action <id> [--payload <json>]) [--dry-run] [--idempotency-key <k>] [--approve-plan <hash>] [--schema-version <n>] [--updated-at <ms>] [--json]`
#[allow(clippy::too_many_lines)]
pub(crate) fn cmd_exec(args: &[String]) -> Result<ExitCode, String> {
    const USAGE: &str = "skra exec <dir> (--stdin | --action <id> [--payload <json>]) [--dry-run] [--idempotency-key <k>] [--approve-plan <hash>] [--schema-version <n>] [--updated-at <ms>] [--json]";

    // `skra exec` is machine-first and defaults to JSON envelopes on all paths.
    let as_json = true;
    let mut dir: Option<String> = None;
    let mut from_stdin = false;
    let mut action_id: Option<String> = None;
    let mut payload_raw: Option<String> = None;
    let mut dry_run = false;
    let mut idempotency_key: Option<String> = None;
    let mut approve_plan: Option<String> = None;
    let mut expected_schema_version: Option<u32> = None;
    let mut expected_updated_at: Option<i64> = None;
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
                "--stdin" => {
                    from_stdin = true;
                    i += 1;
                    continue;
                }
                "--dry-run" => {
                    dry_run = true;
                    i += 1;
                    continue;
                }
                "--json" => {
                    i += 1;
                    continue;
                }
                "--action" => {
                    let Some(v) = args.get(i + 1) else {
                        return Ok(emit_usage_error(
                            as_json,
                            "--action requires a value".to_owned(),
                        ));
                    };
                    action_id = Some(v.clone());
                    i += 2;
                    continue;
                }
                "--payload" => {
                    let Some(v) = args.get(i + 1) else {
                        return Ok(emit_usage_error(
                            as_json,
                            "--payload requires a value".to_owned(),
                        ));
                    };
                    payload_raw = Some(v.clone());
                    i += 2;
                    continue;
                }
                "--idempotency-key" => {
                    let Some(v) = args.get(i + 1) else {
                        return Ok(emit_usage_error(
                            as_json,
                            "--idempotency-key requires a value".to_owned(),
                        ));
                    };
                    idempotency_key = Some(v.clone());
                    i += 2;
                    continue;
                }
                "--approve-plan" => {
                    let Some(v) = args.get(i + 1) else {
                        return Ok(emit_usage_error(
                            as_json,
                            "--approve-plan requires a value".to_owned(),
                        ));
                    };
                    approve_plan = Some(v.clone());
                    i += 2;
                    continue;
                }
                "--schema-version" => {
                    let Some(v) = args.get(i + 1) else {
                        return Ok(emit_usage_error(
                            as_json,
                            "--schema-version requires a value".to_owned(),
                        ));
                    };
                    let Ok(parsed) = v.parse::<u32>() else {
                        return Ok(emit_usage_error(
                            as_json,
                            format!("invalid --schema-version: {v}"),
                        ));
                    };
                    expected_schema_version = Some(parsed);
                    i += 2;
                    continue;
                }
                "--updated-at" => {
                    let Some(v) = args.get(i + 1) else {
                        return Ok(emit_usage_error(
                            as_json,
                            "--updated-at requires a value".to_owned(),
                        ));
                    };
                    let Ok(parsed) = v.parse::<i64>() else {
                        return Ok(emit_usage_error(
                            as_json,
                            format!("invalid --updated-at: {v}"),
                        ));
                    };
                    expected_updated_at = Some(parsed);
                    i += 2;
                    continue;
                }
                flag if flag.starts_with('-') => {
                    return Ok(emit_usage_error(as_json, format!("unknown flag: {flag}")));
                }
                _ => {}
            }
        }
        if dir.is_some() {
            return Ok(emit_usage_error(
                as_json,
                format!("unexpected extra argument: {arg}"),
            ));
        }
        dir = Some(arg.to_owned());
        i += 1;
    }

    let Some(dir) = dir else {
        return Ok(emit_usage_error(as_json, format!("usage: {USAGE}")));
    };

    if from_stdin && (action_id.is_some() || payload_raw.is_some()) {
        return Ok(emit_usage_error(
            as_json,
            "--stdin cannot be combined with --action or --payload".to_owned(),
        ));
    }

    let request: RequestEnvelope = if from_stdin {
        let mut buf = Vec::new();
        let stdin = std::io::stdin();
        let mut limited = stdin.lock().take(MAX_STDIN_BYTES + 1);
        limited
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed reading stdin: {e}"))?;
        if u64::try_from(buf.len()).unwrap_or(u64::MAX) > MAX_STDIN_BYTES {
            let err = ApiError::new(
                ApiErrorCode::LimitExceeded,
                format!("stdin payload exceeds {MAX_STDIN_BYTES} bytes"),
            );
            return Ok(emit_api_error(as_json, err));
        }
        let mut req: RequestEnvelope = match serde_json::from_slice(&buf) {
            Ok(r) => r,
            Err(e) => {
                let msg = e.to_string();
                let code = if msg.contains("unknown field") {
                    ApiErrorCode::UnknownField
                } else {
                    ApiErrorCode::InvalidJson
                };
                return Ok(emit_api_error(as_json, ApiError::new(code, msg)));
            }
        };
        if dry_run {
            req.dry_run = true;
        }
        if let Some(k) = idempotency_key {
            req.idempotency_key = Some(k);
        }
        if let Some(hash) = approve_plan.clone() {
            req.approval_plan_hash = Some(hash);
        }
        if let Some(sv) = expected_schema_version {
            req.preconditions.expected_schema_version = Some(SchemaVersion(sv));
        }
        if let Some(ts) = expected_updated_at {
            req.preconditions.expected_updated_at = Some(ts);
        }
        req
    } else {
        let Some(action) = action_id else {
            return Ok(emit_usage_error(
                as_json,
                format!("specify `--stdin` or `--action <id>`; usage: {USAGE}"),
            ));
        };
        let payload: Value = match payload_raw {
            Some(raw) => match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    return Ok(emit_api_error(
                        as_json,
                        ApiError::new(ApiErrorCode::InvalidJson, e.to_string()),
                    ));
                }
            },
            None => Value::Object(serde_json::Map::new()),
        };
        RequestEnvelope {
            api_version: PROTOCOL_VERSION.to_owned(),
            request_id: None,
            action,
            idempotency_key,
            dry_run,
            approval_plan_hash: approve_plan.clone(),
            caller_context: CallerContext {
                client: "cli".to_owned(),
                client_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
                ..CallerContext::default()
            },
            preconditions: Preconditions {
                expected_schema_version: expected_schema_version.map(SchemaVersion),
                expected_updated_at,
                expected_revision: None,
            },
            payload,
        }
    };

    let is_read_only_action =
        ActionId::from_id(&request.action).is_some_and(|a| a.meta().risk == RiskTier::Read);

    let db = if is_read_only_action {
        match Database::open_readonly(&dir) {
            Ok(db) => db,
            Err(e) => return Ok(emit_api_error(as_json, ApiError::from(e))),
        }
    } else {
        match Database::open(&dir, StoragePolicy::default()) {
            Ok(o) => o.db,
            Err(e) => return Ok(emit_api_error(as_json, ApiError::from(e))),
        }
    };

    let identity = CallerIdentity::cli(std::io::stdin().is_terminal());
    let dispatcher = ActionDispatcher::new(&db);

    // Explicit `--approve-plan <hash>` flag on the CLI registers a single-use grant for this process.
    if let Some(hash) = approve_plan {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        dispatcher.register_approval_grant(ApprovalGrant {
            plan_hash: hash,
            expires_at_ms: now_ms.saturating_add(60_000),
            caller_kind: identity.kind,
            caller_id: identity.id.clone(),
        });
    }

    let resp = dispatcher.dispatch(&identity, request);
    Ok(emit_envelope(as_json, &resp))
}

/// `skra watch <dir> [--since <rev>] [--table <ref>] [--limit <n>] [--once] [--json]`
#[allow(clippy::too_many_lines)]
pub(crate) fn cmd_watch(args: &[String]) -> Result<ExitCode, String> {
    const USAGE: &str =
        "skra watch <dir> [--since <rev>] [--table <ref>] [--limit <n>] [--once] [--json]";

    let as_json = wants_json_flag(args);
    let mut dir: Option<String> = None;
    let mut since: u64 = 0;
    let mut tables: Vec<String> = Vec::new();
    let mut limit: usize = 200;
    let mut once = false;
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
                "--once" => {
                    once = true;
                    i += 1;
                    continue;
                }
                "--json" => {
                    i += 1;
                    continue;
                }
                "--since" => {
                    let Some(v) = args.get(i + 1) else {
                        return Ok(emit_usage_error(
                            as_json,
                            "--since requires a value".to_owned(),
                        ));
                    };
                    let Ok(parsed) = v.parse::<u64>() else {
                        return Ok(emit_usage_error(as_json, format!("invalid --since: {v}")));
                    };
                    since = parsed;
                    i += 2;
                    continue;
                }
                "--table" => {
                    let Some(v) = args.get(i + 1) else {
                        return Ok(emit_usage_error(
                            as_json,
                            "--table requires a value".to_owned(),
                        ));
                    };
                    tables.push(v.clone());
                    i += 2;
                    continue;
                }
                "--limit" => {
                    let Some(v) = args.get(i + 1) else {
                        return Ok(emit_usage_error(
                            as_json,
                            "--limit requires a value".to_owned(),
                        ));
                    };
                    let Ok(parsed) = v.parse::<usize>() else {
                        return Ok(emit_usage_error(as_json, format!("invalid --limit: {v}")));
                    };
                    limit = parsed;
                    i += 2;
                    continue;
                }
                flag if flag.starts_with('-') => {
                    return Ok(emit_usage_error(as_json, format!("unknown flag: {flag}")));
                }
                _ => {}
            }
        }
        if dir.is_some() {
            return Ok(emit_usage_error(
                as_json,
                format!("unexpected argument: {arg}"),
            ));
        }
        dir = Some(arg.to_owned());
        i += 1;
    }
    let Some(dir) = dir else {
        return Ok(emit_usage_error(as_json, format!("usage: {USAGE}")));
    };

    if once {
        let payload = watch_payload(since, &tables, limit);
        return Ok(dispatch_simple_cli(
            &dir,
            "changes.since",
            payload,
            as_json,
            true,
        ));
    }

    let db = match Database::open_readonly(&dir) {
        Ok(db) => db,
        Err(e) => return Ok(emit_api_error(as_json, ApiError::from(e))),
    };
    let identity = CallerIdentity::cli(std::io::stdin().is_terminal());
    let dispatcher = ActionDispatcher::new(&db);
    let mut cursor = since;
    loop {
        let req = cli_request("changes.since", watch_payload(cursor, &tables, limit));
        let resp = dispatcher.dispatch(&identity, req);
        if !resp.ok {
            return Ok(emit_envelope(as_json, &resp));
        }
        if let Some(ref data) = resp.data {
            let resync = data["resync_required"].as_bool().unwrap_or(false);
            if let Some(events) = data["events"].as_array()
                && (!events.is_empty() || resync)
            {
                let _ = emit_envelope(as_json, &resp);
            }
            if resync {
                return Ok(ExitCode::from(ApiErrorCode::Conflict.exit_code()));
            }
            cursor = data["next_seq"].as_u64().unwrap_or(cursor);
        }
        thread::sleep(Duration::from_millis(WATCH_POLL_INTERVAL_MS));
    }
}

fn watch_payload(since: u64, tables: &[String], limit: usize) -> Value {
    if tables.is_empty() {
        json!({ "after_seq": since, "limit": limit })
    } else {
        json!({ "after_seq": since, "tables": tables, "limit": limit })
    }
}

/// `skra audit <dir> [--limit <n>] [--json]`
pub(crate) fn cmd_audit(args: &[String]) -> ExitCode {
    const USAGE: &str = "skra audit <dir> [--limit <n>] [--json]";
    let as_json = wants_json_flag(args);
    let (dir, limit) = match parse_dir_limit_json(args, USAGE, as_json) {
        ParsedDirLimit::Help => return ExitCode::SUCCESS,
        ParsedDirLimit::Error(code) => return code,
        ParsedDirLimit::Ok(dir, limit) => (dir, limit),
    };
    dispatch_simple_cli(&dir, "audit.list", json!({ "limit": limit }), as_json, true)
}

/// `skra history <dir> [status|list|undo|redo] [--limit <n>] [--json]`
pub(crate) fn cmd_history(args: &[String]) -> ExitCode {
    const USAGE: &str = "skra history <dir> [status|list|undo|redo] [--limit <n>] [--json]";
    let as_json = wants_json_flag(args);
    let mut positional: Vec<String> = Vec::new();
    let mut limit: usize = 50;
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
                    return ExitCode::SUCCESS;
                }
                "--json" => {
                    i += 1;
                    continue;
                }
                "--limit" => {
                    let Some(v) = args.get(i + 1) else {
                        return emit_usage_error(as_json, "--limit requires a value".to_owned());
                    };
                    let Ok(parsed) = v.parse::<usize>() else {
                        return emit_usage_error(as_json, format!("invalid --limit: {v}"));
                    };
                    limit = parsed;
                    i += 2;
                    continue;
                }
                flag if flag.starts_with('-') => {
                    return emit_usage_error(as_json, format!("unknown flag: {flag}"));
                }
                _ => {}
            }
        }
        positional.push(arg.to_owned());
        i += 1;
    }
    if positional.is_empty() || positional.len() > 2 {
        return emit_usage_error(as_json, format!("usage: {USAGE}"));
    }
    let dir = &positional[0];
    let sub = positional.get(1).map_or("status", String::as_str);
    let (action, payload, read_only) = match sub {
        "status" => ("history.status", json!({}), true),
        "list" => ("history.list", json!({ "limit": limit }), true),
        "undo" => ("history.undo", json!({}), false),
        "redo" => ("history.redo", json!({}), false),
        other => {
            return emit_usage_error(
                as_json,
                format!("unknown history subcommand `{other}` (expected status|list|undo|redo)"),
            );
        }
    };
    dispatch_simple_cli(dir, action, payload, as_json, read_only)
}

/// `skra palette <dir> <query> [--limit <n>] [--no-records] [--json]`
pub(crate) fn cmd_palette(args: &[String]) -> ExitCode {
    const USAGE: &str = "skra palette <dir> <query> [--limit <n>] [--no-records] [--json]";
    let as_json = wants_json_flag(args);
    let mut positional: Vec<String> = Vec::new();
    let mut limit: usize = 20;
    let mut include_records = true;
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
                    return ExitCode::SUCCESS;
                }
                "--json" => {
                    i += 1;
                    continue;
                }
                "--no-records" => {
                    include_records = false;
                    i += 1;
                    continue;
                }
                "--limit" => {
                    let Some(v) = args.get(i + 1) else {
                        return emit_usage_error(as_json, "--limit requires a value".to_owned());
                    };
                    let Ok(parsed) = v.parse::<usize>() else {
                        return emit_usage_error(as_json, format!("invalid --limit: {v}"));
                    };
                    limit = parsed;
                    i += 2;
                    continue;
                }
                flag if flag.starts_with('-') => {
                    return emit_usage_error(as_json, format!("unknown flag: {flag}"));
                }
                _ => {}
            }
        }
        positional.push(arg.to_owned());
        i += 1;
    }
    if positional.len() != 2 {
        return emit_usage_error(as_json, format!("usage: {USAGE}"));
    }
    let payload = json!({
        "query": positional[1],
        "limit": limit,
        "include_records": include_records,
    });
    dispatch_simple_cli(&positional[0], "palette.search", payload, as_json, true)
}

enum ParsedDirLimit {
    Help,
    Error(ExitCode),
    Ok(String, usize),
}

fn parse_dir_limit_json(args: &[String], usage: &str, as_json: bool) -> ParsedDirLimit {
    let mut dir: Option<String> = None;
    let mut limit: usize = 50;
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
                    println!("Usage: {usage}");
                    return ParsedDirLimit::Help;
                }
                "--json" => {
                    i += 1;
                    continue;
                }
                "--limit" => {
                    let Some(v) = args.get(i + 1) else {
                        return ParsedDirLimit::Error(emit_usage_error(
                            as_json,
                            "--limit requires a value".to_owned(),
                        ));
                    };
                    let Ok(parsed) = v.parse::<usize>() else {
                        return ParsedDirLimit::Error(emit_usage_error(
                            as_json,
                            format!("invalid --limit: {v}"),
                        ));
                    };
                    limit = parsed;
                    i += 2;
                    continue;
                }
                flag if flag.starts_with('-') => {
                    return ParsedDirLimit::Error(emit_usage_error(
                        as_json,
                        format!("unknown flag: {flag}"),
                    ));
                }
                _ => {}
            }
        }
        if dir.is_some() {
            return ParsedDirLimit::Error(emit_usage_error(
                as_json,
                format!("unexpected extra argument: {arg}"),
            ));
        }
        dir = Some(arg.to_owned());
        i += 1;
    }
    match dir {
        Some(d) => ParsedDirLimit::Ok(d, limit),
        None => ParsedDirLimit::Error(emit_usage_error(as_json, format!("usage: {usage}"))),
    }
}

fn cli_request(action: &str, payload: Value) -> RequestEnvelope {
    RequestEnvelope {
        api_version: PROTOCOL_VERSION.to_owned(),
        request_id: None,
        action: action.to_owned(),
        idempotency_key: None,
        dry_run: false,
        approval_plan_hash: None,
        caller_context: CallerContext {
            client: "cli".to_owned(),
            client_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            ..CallerContext::default()
        },
        preconditions: Preconditions::default(),
        payload,
    }
}

fn dispatch_simple_cli(
    dir: &str,
    action: &str,
    payload: Value,
    as_json: bool,
    read_only: bool,
) -> ExitCode {
    let db = if read_only {
        match Database::open_readonly(dir) {
            Ok(db) => db,
            Err(e) => return emit_api_error(as_json, ApiError::from(e)),
        }
    } else {
        match Database::open(dir, StoragePolicy::default()) {
            Ok(o) => o.db,
            Err(e) => return emit_api_error(as_json, ApiError::from(e)),
        }
    };
    let identity = CallerIdentity::cli(std::io::stdin().is_terminal());
    let resp = ActionDispatcher::new(&db).dispatch(&identity, cli_request(action, payload));
    emit_envelope(as_json, &resp)
}

fn emit_envelope(as_json: bool, resp: &ResponseEnvelope) -> ExitCode {
    if as_json {
        if let Ok(text) = serde_json::to_string_pretty(resp) {
            println!("{text}");
        }
    } else if resp.ok {
        if let Some(ref data) = resp.data
            && let Ok(text) = serde_json::to_string_pretty(data)
        {
            println!("{text}");
        }
    } else if let Some(ref err) = resp.error {
        eprintln!("error [{}]: {}", err.code.as_str(), err.message);
    }

    if resp.ok {
        ExitCode::SUCCESS
    } else {
        let code = resp.error.as_ref().map_or(1, |e| e.exit_code);
        ExitCode::from(code)
    }
}

fn emit_api_error(as_json: bool, err: ApiError) -> ExitCode {
    let code = err.exit_code;
    if as_json {
        let env = ResponseEnvelope {
            api_version: PROTOCOL_VERSION.to_owned(),
            request_id: "cli-error".to_owned(),
            ok: false,
            data: None,
            error: Some(err),
            warnings: Vec::new(),
            meta: None,
        };
        if let Ok(text) = serde_json::to_string_pretty(&env) {
            println!("{text}");
        }
    } else {
        eprintln!("error [{}]: {}", err.code.as_str(), err.message);
    }
    ExitCode::from(code)
}

fn emit_usage_error(as_json: bool, message: String) -> ExitCode {
    emit_api_error(as_json, ApiError::new(ApiErrorCode::Usage, message))
}
