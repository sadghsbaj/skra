//! Deterministic protocol JSON Schema & Action Manifest generator (`codegen-schemas`)
//! and frozen baseline API compatibility verifier (`check-api-compat`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;
use skra_action::{generate_actions_manifest, generate_envelope_schema, generate_errors_schema};

const ENVELOPE_SCHEMA_REL: &str = "schemas/protocol/envelope.schema.json";
const ERRORS_SCHEMA_REL: &str = "schemas/protocol/errors.schema.json";
const ACTIONS_MANIFEST_REL: &str = "schemas/protocol/actions.manifest.json";
const COMPAT_BASELINE_REL: &str = "schemas/compat/v0.1.baseline.json";

/// Generates or verifies (`check_only = true`) all generated protocol schemas under `schemas/protocol/`.
pub(crate) fn run_codegen_schemas(root: &Path, check_only: bool) -> Result<(), String> {
    let targets: [(&str, Value); 3] = [
        (ENVELOPE_SCHEMA_REL, generate_envelope_schema()),
        (ERRORS_SCHEMA_REL, generate_errors_schema()),
        (ACTIONS_MANIFEST_REL, generate_actions_manifest()),
    ];

    let mut drift = Vec::new();
    for (rel, value) in targets {
        let path = root.join(rel);
        let mut expected = serde_json::to_string_pretty(&value)
            .map_err(|e| format!("failed to serialize {rel}: {e}"))?;
        expected.push('\n');

        if check_only {
            let actual = fs::read_to_string(&path).map_err(|e| {
                format!(
                    "missing generated protocol file `{rel}` ({e}); run `cargo xtask codegen-schemas`"
                )
            })?;
            if actual != expected {
                drift.push(rel.to_owned());
            }
        } else {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed creating directory {}: {e}", parent.display()))?;
            }
            fs::write(&path, expected.as_bytes())
                .map_err(|e| format!("failed writing {rel}: {e}"))?;
            println!("    wrote {rel}");
        }
    }

    if !drift.is_empty() {
        return Err(format!(
            "protocol schema drift detected in {} — run `cargo xtask codegen-schemas` to regenerate",
            drift.join(", ")
        ));
    }
    Ok(())
}

/// Fast Tier-1 parity check ensuring generated protocol schemas match `skra-action` byte-for-byte.
pub(crate) fn check_schemas_codegen(root: &Path) -> Result<(), String> {
    run_codegen_schemas(root, true)
}

/// Verifies backward compatibility of `skra-action` against `schemas/compat/v0.1.baseline.json`
/// (or writes/refreshes the baseline when `update_baseline == true`).
pub(crate) fn run_check_api_compat(root: &Path, update_baseline: bool) -> Result<(), String> {
    let baseline_path = root.join(COMPAT_BASELINE_REL);
    let current = generate_actions_manifest();

    if update_baseline {
        if let Some(parent) = baseline_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
        }
        let mut text = serde_json::to_string_pretty(&current)
            .map_err(|e| format!("failed to serialize compat baseline: {e}"))?;
        text.push('\n');
        fs::write(&baseline_path, text.as_bytes())
            .map_err(|e| format!("failed writing {COMPAT_BASELINE_REL}: {e}"))?;
        println!("    updated {COMPAT_BASELINE_REL}");
        return Ok(());
    }

    let raw = fs::read_to_string(&baseline_path).map_err(|e| {
        format!(
            "missing API compatibility baseline `{COMPAT_BASELINE_REL}` ({e}); run `cargo xtask check-api-compat --update-baseline`"
        )
    })?;
    let baseline: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid JSON in {COMPAT_BASELINE_REL}: {e}"))?;

    let mut violations = Vec::new();

    // 1. Every previously published Action ID must remain present.
    let base_actions = index_by_key(&baseline, "actions", "id")?;
    let curr_actions = index_by_key(&current, "actions", "id")?;
    for id in base_actions.keys() {
        if !curr_actions.contains_key(id) {
            violations.push(format!("breaking: removed action `{id}`"));
        }
    }

    // 2. Every previously published permanent SKRA_* error code must keep its code, category,
    //    HTTP status code, and deterministic POSIX CLI exit code.
    let base_errors = index_by_key(&baseline, "errors", "code")?;
    let curr_errors = index_by_key(&current, "errors", "code")?;
    for (code, base_entry) in &base_errors {
        let Some(curr_entry) = curr_errors.get(code) else {
            violations.push(format!("breaking: removed permanent error code `{code}`"));
            continue;
        };
        for field in ["category", "http_status", "exit_code"] {
            if base_entry.get(field) != curr_entry.get(field) {
                violations.push(format!(
                    "breaking: error `{code}` changed `{field}` from {:?} to {:?}",
                    base_entry.get(field),
                    curr_entry.get(field)
                ));
            }
        }
    }

    // 3. Sanity invariants on current manifest.
    for (code, entry) in &curr_errors {
        let exit = entry.get("exit_code").and_then(Value::as_u64).unwrap_or(0);
        if !(1..=7).contains(&exit) {
            violations.push(format!(
                "invalid exit_code {exit} on error `{code}` (must be 1..=7)"
            ));
        }
    }

    if !violations.is_empty() {
        return Err(format!(
            "API compatibility check failed against {COMPAT_BASELINE_REL}:\n  {}",
            violations.join("\n  ")
        ));
    }
    println!(
        "    API compatibility verified: {} actions, {} error codes (0 breaking changes vs {COMPAT_BASELINE_REL})",
        curr_actions.len(),
        curr_errors.len()
    );
    Ok(())
}

fn index_by_key<'a>(
    doc: &'a Value,
    array_field: &str,
    key_field: &str,
) -> Result<BTreeMap<String, &'a Value>, String> {
    let arr = doc
        .get(array_field)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("manifest missing array field `{array_field}`"))?;
    let mut map = BTreeMap::new();
    for item in arr {
        let key = item
            .get(key_field)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("manifest entry in `{array_field}` missing `{key_field}`"))?;
        if map.insert(key.to_owned(), item).is_some() {
            return Err(format!(
                "duplicate key `{key}` in manifest array `{array_field}`"
            ));
        }
    }
    Ok(map)
}
