//! `skra sync` CLI subcommands (`keygen`, `status`, `conflicts`, `folder`).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use skra_storage::{Database, StoragePolicy};
use skra_sync::{BlobSyncMode, LocalFolderBackend, SyncApproval, SyncEngine, SyncKey, SyncPolicy};

pub(crate) fn cmd_sync(args: &[String]) -> Result<ExitCode, String> {
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => {
            println!(
                "Usage:\n  skra sync keygen [--out <path>]\n  skra sync status <dir> [--json]\n  skra sync conflicts <dir> [--all] [--json]\n  skra sync folder <dir> --sync-dir <path> --key-file <path> [--lazy-blobs] [--allow-mass-delete] [--allow-clock-skew] [--allow-start-fresh] [--json]"
            );
            Ok(ExitCode::SUCCESS)
        }
        Some("keygen") => cmd_sync_keygen(&args[1..]),
        Some("status") => cmd_sync_status(&args[1..]),
        Some("conflicts") => cmd_sync_conflicts(&args[1..]),
        Some("folder") => cmd_sync_folder(&args[1..]),
        Some(other) => Err(format!("unknown `sync` subcommand: `{other}`")),
    }
}

fn cmd_sync_keygen(args: &[String]) -> Result<ExitCode, String> {
    let mut out_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("Usage: skra sync keygen [--out <path>]");
                return Ok(ExitCode::SUCCESS);
            }
            "--out" => {
                if out_path.is_some() {
                    return Err("duplicate flag: --out".to_owned());
                }
                let v = args.get(i + 1).ok_or("--out requires a file path")?;
                out_path = Some(PathBuf::from(v));
                i += 2;
            }
            other => return Err(format!("unexpected argument for `sync keygen`: {other}")),
        }
    }
    let key = SyncKey::generate();
    if let Some(path) = out_path {
        key.write_to_new_file(&path)
            .map_err(|e| format!("failed writing key file {}: {e}", path.display()))?;
        #[cfg(unix)]
        println!("Wrote 256-bit sync key to {} (mode 0600).", path.display());
        #[cfg(not(unix))]
        {
            println!("Wrote 256-bit sync key to {}.", path.display());
            eprintln!(
                "warning: restrict OS file permissions on {} so only your user account can read it",
                path.display()
            );
        }
    } else {
        let encoded = key.to_base64();
        println!("{}", *encoded);
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_sync_status(args: &[String]) -> Result<ExitCode, String> {
    let mut dir: Option<PathBuf> = None;
    let mut as_json = false;
    let mut end_of_opts = false;
    for arg in args {
        if !end_of_opts {
            match arg.as_str() {
                "-h" | "--help" => {
                    println!("Usage: skra sync status <dir> [--json]");
                    return Ok(ExitCode::SUCCESS);
                }
                "--" => {
                    end_of_opts = true;
                    continue;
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
        dir = Some(PathBuf::from(arg));
    }
    let dir = dir.ok_or("usage: skra sync status <dir> [--json]")?;
    let summary = Database::sync_status_readonly(&dir).map_err(|e| e.to_string())?;
    if as_json {
        let text = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
        println!("{text}");
    } else {
        println!("Node: {}", summary.local_node_id.as_str());
        println!("Pending local ops: {}", summary.pending_local_ops);
        println!("Deferred remote ops: {}", summary.pending_remote_ops);
        println!("Open conflicts: {}", summary.open_conflicts);
        println!("Known peers: {}", summary.known_peers);
        println!("Lazy remote blobs: {}", summary.lazy_remote_blobs);
        if summary.cloud_folder_warning {
            println!("WARNING: live database appears to be inside a cloud-synced folder");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_sync_conflicts(args: &[String]) -> Result<ExitCode, String> {
    let mut dir: Option<PathBuf> = None;
    let mut include_resolved = false;
    let mut as_json = false;
    let mut end_of_opts = false;
    for arg in args {
        if !end_of_opts {
            match arg.as_str() {
                "-h" | "--help" => {
                    println!("Usage: skra sync conflicts <dir> [--all] [--json]");
                    return Ok(ExitCode::SUCCESS);
                }
                "--" => {
                    end_of_opts = true;
                    continue;
                }
                "--all" => {
                    include_resolved = true;
                    continue;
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
        dir = Some(PathBuf::from(arg));
    }
    let dir = dir.ok_or("usage: skra sync conflicts <dir> [--all] [--json]")?;
    let conflicts =
        Database::list_conflicts_readonly(&dir, include_resolved).map_err(|e| e.to_string())?;
    if as_json {
        let text = serde_json::to_string_pretty(&conflicts).map_err(|e| e.to_string())?;
        println!("{text}");
    } else if conflicts.is_empty() {
        println!("No conflicts.");
    } else {
        for c in &conflicts {
            println!(
                "{} | {:?} | table={} record={} loser={}",
                c.id, c.kind, c.table_id, c.record_id, c.loser_value_json
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[allow(clippy::too_many_lines)]
fn cmd_sync_folder(args: &[String]) -> Result<ExitCode, String> {
    const USAGE: &str = "skra sync folder <dir> --sync-dir <path> --key-file <path> [--lazy-blobs] [--allow-mass-delete] [--allow-clock-skew] [--allow-start-fresh] [--json]";

    let mut dir: Option<PathBuf> = None;
    let mut sync_dir: Option<PathBuf> = None;
    let mut key_file: Option<PathBuf> = None;
    let mut lazy_blobs = false;
    let mut allow_mass_delete = false;
    let mut allow_clock_skew = false;
    let mut allow_start_fresh = false;
    let mut as_json = false;
    let mut end_of_opts = false;

    let mut i = 0;
    while i < args.len() {
        if !end_of_opts {
            match args[i].as_str() {
                "-h" | "--help" => {
                    println!("Usage: {USAGE}");
                    return Ok(ExitCode::SUCCESS);
                }
                "--" => {
                    end_of_opts = true;
                    i += 1;
                    continue;
                }
                "--sync-dir" => {
                    if sync_dir.is_some() {
                        return Err("duplicate flag: --sync-dir".to_owned());
                    }
                    let v = args.get(i + 1).ok_or("--sync-dir requires a path")?;
                    sync_dir = Some(PathBuf::from(v));
                    i += 2;
                    continue;
                }
                "--key-file" => {
                    if key_file.is_some() {
                        return Err("duplicate flag: --key-file".to_owned());
                    }
                    let v = args.get(i + 1).ok_or("--key-file requires a path")?;
                    key_file = Some(PathBuf::from(v));
                    i += 2;
                    continue;
                }
                "--lazy-blobs" => {
                    lazy_blobs = true;
                    i += 1;
                    continue;
                }
                "--allow-mass-delete" => {
                    allow_mass_delete = true;
                    i += 1;
                    continue;
                }
                "--allow-clock-skew" => {
                    allow_clock_skew = true;
                    i += 1;
                    continue;
                }
                "--allow-start-fresh" => {
                    allow_start_fresh = true;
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
            return Err(format!("unexpected extra argument: {}", args[i]));
        }
        dir = Some(PathBuf::from(&args[i]));
        i += 1;
    }

    let dir = dir.ok_or(USAGE)?;
    let sync_dir = sync_dir.ok_or(USAGE)?;
    let key_file = key_file.ok_or(USAGE)?;

    validate_sync_folder_paths(&dir, &sync_dir, &key_file)?;

    let (key, insecure_perms) = SyncKey::read_from_file(&key_file)
        .map_err(|e| format!("failed reading key file {}: {e}", key_file.display()))?;
    if insecure_perms {
        eprintln!(
            "warning: key file {} has overly broad permissions (recommend chmod 600)",
            key_file.display()
        );
    }

    let opened = Database::open(&dir, StoragePolicy::default()).map_err(|e| e.to_string())?;
    for w in &opened.warnings {
        eprintln!("warning: {w:?}");
    }

    let backend = LocalFolderBackend::open(&sync_dir).map_err(|e| e.to_string())?;

    let policy = SyncPolicy {
        blob_mode: if lazy_blobs {
            BlobSyncMode::Lazy
        } else {
            BlobSyncMode::Eager
        },
        ..SyncPolicy::default()
    };
    let approval = SyncApproval {
        allow_mass_deletion: allow_mass_delete,
        allow_clock_skew,
        allow_start_fresh_push: allow_start_fresh,
    };

    let engine = SyncEngine::new(&opened.db, key, &backend, policy);
    let report = engine.sync(approval).map_err(|e| e.to_string())?;

    if as_json {
        let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
        println!("{text}");
    } else {
        println!(
            "Sync complete: pushed {} op(s) ({} batch), pulled {} op(s) ({} batch), conflicts={}",
            report.ops_pushed,
            report.batches_pushed,
            report.ops_applied,
            report.batches_pulled,
            report.conflicts_recorded
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn validate_sync_folder_paths(dir: &Path, sync_dir: &Path, key_file: &Path) -> Result<(), String> {
    let canon_dir = resolve_canonical_path(dir)?;
    let canon_sync = resolve_canonical_path(sync_dir)?;
    if canon_dir.starts_with(&canon_sync) || canon_sync.starts_with(&canon_dir) {
        return Err(
            "--sync-dir must not overlap the live database directory (keep sync store separate)"
                .to_owned(),
        );
    }

    let canon_key = resolve_canonical_path(key_file)?;
    if canon_key.starts_with(&canon_sync) {
        return Err(
            "--key-file must not be stored inside --sync-dir (never store plaintext keys inside the sync store)"
                .to_owned(),
        );
    }
    if let Some(key_parent) = key_file.parent().filter(|p| !p.as_os_str().is_empty()) {
        let canon_key_parent = resolve_canonical_path(key_parent)?;
        if canon_key_parent.starts_with(&canon_sync) {
            return Err(
                "--key-file must not be stored inside --sync-dir (never store plaintext keys inside the sync store)"
                    .to_owned(),
            );
        }
    }
    Ok(())
}

/// Resolves `path` to a canonical absolute path by canonicalizing the nearest existing
/// ancestor (resolving symlinks and `..`) and joining any remaining non-existent tail.
///
/// Fails closed (`Err`) on empty paths or any I/O error other than `NotFound`.
pub(crate) fn resolve_canonical_path(path: &Path) -> Result<PathBuf, String> {
    use std::path::Component;

    if path.as_os_str().is_empty() {
        return Err("path cannot be empty".to_owned());
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed resolving current working directory: {e}"))?
            .join(path)
    };

    let mut resolved = PathBuf::new();
    let mut diverged = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => resolved.push(p.as_os_str()),
            Component::RootDir => resolved.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::Normal(seg) => {
                resolved.push(seg);
                if !diverged {
                    match std::fs::canonicalize(&resolved) {
                        Ok(canon) => resolved = canon,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            diverged = true;
                        }
                        Err(e) => {
                            return Err(format!(
                                "failed canonicalizing path {}: {e}",
                                path.display()
                            ));
                        }
                    }
                }
            }
            Component::ParentDir => {
                if diverged {
                    resolved.pop();
                    match std::fs::canonicalize(&resolved) {
                        Ok(canon) => {
                            resolved = canon;
                            diverged = false;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => {
                            return Err(format!(
                                "failed canonicalizing path {}: {e}",
                                path.display()
                            ));
                        }
                    }
                } else {
                    resolved.push("..");
                    resolved = std::fs::canonicalize(&resolved).map_err(|e| {
                        format!("failed canonicalizing path {}: {e}", path.display())
                    })?;
                }
            }
        }
    }
    Ok(resolved)
}
