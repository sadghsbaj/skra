//! Pure-Rust deterministic Draft-2020-12 JSON Schema and `actions.manifest.json` generator.
//!
//! Used by:
//! - `cargo xtask codegen-schemas [--check]` (`tier1` parity gate)
//! - `cargo xtask check-api-compat` (`tier2` zero-breaking-change gate)
//! - `system.capabilities` and `schema.json_schema(table)` runtime actions.

use serde_json::{Map, Value, json};
use skra_model::{CatalogSnapshot, ColumnDef, Enforcement, FieldType, TableId, TextSubtype};

use crate::envelope::{PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};
use crate::error::{ApiError, ApiErrorCode};
use crate::registry::ActionId;

const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

/// Generates the deterministic Draft-2020-12 JSON Schema for the Skra Action Bus wire envelopes.
#[must_use]
pub fn generate_envelope_schema() -> Value {
    json!({
        "$schema": DRAFT_2020_12,
        "$id": "https://skra.dev/schemas/protocol/envelope.schema.json",
        "title": "Skra Action Bus Protocol Envelope",
        "description": "Canonical adjacent-tagged request and response envelopes shared across CLI, Local IPC, MCP stdio, opt-in HTTP, and Android automation.",
        "oneOf": [
            { "$ref": "#/$defs/RequestEnvelope" },
            { "$ref": "#/$defs/ResponseEnvelope" }
        ],
        "$defs": {
            "CallerContext": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "client": { "type": "string", "maxLength": 128 },
                    "client_version": { "type": ["string", "null"], "maxLength": 64 },
                    "principal": { "type": ["string", "null"], "maxLength": 128 },
                    "reason": { "type": ["string", "null"], "maxLength": 512 },
                    "locale": { "type": ["string", "null"], "enum": ["en", "de", null] },
                    "utc_offset_minutes": { "type": ["integer", "null"], "minimum": -840, "maximum": 840 },
                    "local_today": { "type": ["string", "null"], "pattern": "^[0-9]{4}-[0-9]{2}-[0-9]{2}$" },
                    "now_utc_ms": { "type": ["integer", "null"] }
                }
            },
            "Preconditions": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "expected_schema_version": { "type": ["integer", "null"], "minimum": 0 },
                    "expected_updated_at": { "type": ["integer", "null"] },
                    "expected_revision": { "type": ["integer", "null"], "minimum": 0 }
                }
            },
            "RequestEnvelope": {
                "type": "object",
                "additionalProperties": false,
                "required": ["api_version", "action"],
                "properties": {
                    "api_version": { "type": "string", "enum": SUPPORTED_PROTOCOL_VERSIONS },
                    "request_id": { "type": ["string", "null"], "minLength": 1, "maxLength": 128 },
                    "action": { "type": "string", "minLength": 3, "maxLength": 128 },
                    "idempotency_key": { "type": ["string", "null"], "minLength": 1, "maxLength": 128 },
                    "dry_run": { "type": "boolean", "default": false },
                    "approval_plan_hash": { "type": ["string", "null"], "pattern": "^[0-9a-f]{64}$" },
                    "caller_context": { "$ref": "#/$defs/CallerContext" },
                    "preconditions": { "$ref": "#/$defs/Preconditions" },
                    "payload": {}
                }
            },
            "IdempotencyMeta": {
                "type": "object",
                "additionalProperties": false,
                "required": ["key", "status"],
                "properties": {
                    "key": { "type": "string" },
                    "status": { "type": "string", "enum": ["executed", "replayed", "not_applicable"] }
                }
            },
            "ApiWarning": {
                "type": "object",
                "additionalProperties": false,
                "required": ["code", "message"],
                "properties": {
                    "code": { "type": "string" },
                    "message": { "type": "string" },
                    "params": { "type": "object", "additionalProperties": { "type": "string" } }
                }
            },
            "ResponseMeta": {
                "type": "object",
                "additionalProperties": false,
                "required": ["db_id", "schema_version", "revision", "dry_run", "duration_ms"],
                "properties": {
                    "db_id": { "type": "string" },
                    "schema_version": { "type": "integer", "minimum": 0 },
                    "revision": { "type": "integer", "minimum": 0 },
                    "hlc": { "type": ["object", "null"] },
                    "dry_run": { "type": "boolean" },
                    "idempotency": { "anyOf": [{ "$ref": "#/$defs/IdempotencyMeta" }, { "type": "null" }] },
                    "duration_ms": { "type": "integer", "minimum": 0 }
                }
            },
            "ResponseEnvelope": {
                "type": "object",
                "additionalProperties": false,
                "required": ["api_version", "request_id", "ok"],
                "properties": {
                    "api_version": { "type": "string" },
                    "request_id": { "type": "string" },
                    "ok": { "type": "boolean" },
                    "data": {},
                    "error": { "type": ["object", "null"] },
                    "warnings": { "type": "array", "items": { "$ref": "#/$defs/ApiWarning" } },
                    "meta": { "anyOf": [{ "$ref": "#/$defs/ResponseMeta" }, { "type": "null" }] }
                }
            }
        }
    })
}

/// Generates the deterministic Draft-2020-12 JSON Schema for [`ApiError`] and the full permanent
/// `SKRA_*` error catalog (`x-skra-error-catalog`).
#[must_use]
pub fn generate_errors_schema() -> Value {
    let code_enum: Vec<Value> = ApiErrorCode::ALL
        .iter()
        .map(|c| Value::String(c.as_str().to_owned()))
        .collect();
    let catalog: Vec<Value> = ApiErrorCode::ALL
        .iter()
        .map(|c| {
            json!({
                "code": c.as_str(),
                "category": c.category().as_str(),
                "http_status": c.http_status(),
                "exit_code": c.exit_code(),
                "retryable": c.retryable(),
            })
        })
        .collect();

    json!({
        "$schema": DRAFT_2020_12,
        "$id": "https://skra.dev/schemas/protocol/errors.schema.json",
        "title": "Skra Action Bus Error Catalog",
        "description": "Permanent machine-readable SKRA_* error codes with deterministic HTTP status codes and POSIX CLI exit codes (0..7).",
        "$ref": "#/$defs/ApiError",
        "x-skra-error-catalog": catalog,
        "$defs": {
            "ApiErrorCode": {
                "type": "string",
                "enum": code_enum
            },
            "ErrorCategory": {
                "type": "string",
                "enum": ["usage", "validation", "not_found", "conflict", "permission", "transient", "internal"]
            },
            "FieldErrorDetail": {
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "rule"],
                "properties": {
                    "path": { "type": "string" },
                    "rule": { "type": "string" },
                    "table_id": { "type": ["string", "null"] },
                    "record_id": { "type": ["string", "null"] },
                    "column_id": { "type": ["string", "null"] },
                    "params": { "type": "object", "additionalProperties": { "type": "string" } }
                }
            },
            "ApiError": {
                "type": "object",
                "additionalProperties": false,
                "required": ["code", "category", "http_status", "exit_code", "retryable", "message"],
                "properties": {
                    "code": { "$ref": "#/$defs/ApiErrorCode" },
                    "category": { "$ref": "#/$defs/ErrorCategory" },
                    "http_status": { "type": "integer", "minimum": 400, "maximum": 599 },
                    "exit_code": { "type": "integer", "minimum": 1, "maximum": 7 },
                    "retryable": { "type": "boolean" },
                    "retry_after_ms": { "type": ["integer", "null"], "minimum": 0 },
                    "message": { "type": "string" },
                    "params": { "type": "object", "additionalProperties": { "type": "string" } },
                    "details": { "type": "array", "items": { "$ref": "#/$defs/FieldErrorDetail" } }
                }
            }
        }
    })
}

/// Generates the deterministic `actions.manifest.json` contract covering every [`ActionId`] and
/// every [`ApiErrorCode`].
#[must_use]
pub fn generate_actions_manifest() -> Value {
    let actions: Vec<Value> = ActionId::ALL
        .iter()
        .map(|a| {
            let meta = a.meta();
            json!({
                "id": meta.id,
                "scope": meta.scope,
                "risk": meta.risk,
                "idempotency": meta.idempotency,
                "supports_dry_run": meta.supports_dry_run,
                "batchable": meta.batchable,
                "mcp": meta.mcp,
                "intent": meta.intent,
                "cli_path": meta.cli_path,
                "http_route": meta.http_route.map(|(m, p)| json!({ "method": m, "path": p })),
                "stability": meta.stability,
                "summary": meta.summary,
            })
        })
        .collect();

    let errors: Vec<Value> = ApiErrorCode::ALL
        .iter()
        .map(|c| {
            json!({
                "code": c.as_str(),
                "category": c.category().as_str(),
                "http_status": c.http_status(),
                "exit_code": c.exit_code(),
                "retryable": c.retryable(),
            })
        })
        .collect();

    json!({
        "protocol_version": PROTOCOL_VERSION,
        "supported_protocol_versions": SUPPORTED_PROTOCOL_VERSIONS,
        "engine_format_version": skra_storage::CATALOG_SCHEMA_VERSION.0,
        "action_count": actions.len(),
        "error_count": errors.len(),
        "actions": actions,
        "errors": errors,
    })
}

/// Generates a runtime Draft-2020-12 JSON Schema for one table's record values payload
/// (`schema.json_schema`), honoring active columns, select options, and hard constraints.
///
/// # Errors
/// Returns `SKRA_TABLE_NOT_FOUND` if `table_id` is absent from `catalog`.
pub fn generate_table_json_schema(
    catalog: &CatalogSnapshot,
    table_id: TableId,
) -> Result<Value, ApiError> {
    let table = catalog
        .tables
        .iter()
        .find(|t| t.id == table_id)
        .ok_or_else(|| {
            ApiError::new(
                ApiErrorCode::TableNotFound,
                format!("table not found: {table_id}"),
            )
            .with_param("table_id", table_id.to_string())
        })?;

    let mut cols: Vec<&ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| c.table_id == table_id && c.archived_at.is_none())
        .collect();
    cols.sort_by_key(|c| (c.sort_order, c.api_name.as_str()));

    let mut props = Map::new();
    let mut required = Vec::new();

    for col in cols {
        let is_computed = matches!(
            col.field_type,
            FieldType::Formula | FieldType::Rollup | FieldType::RelationManyToMany
        );
        if col.constraints.required == Some(Enforcement::Hard) && !is_computed {
            required.push(Value::String(col.api_name.as_str().to_owned()));
        }
        props.insert(col.api_name.as_str().to_owned(), column_schema(col));
    }

    Ok(json!({
        "$schema": DRAFT_2020_12,
        "title": table.display_name.as_str(),
        "description": table.description,
        "x-skra-table-id": table.id.to_string(),
        "x-skra-api-name": table.api_name.as_str(),
        "x-skra-schema-version": catalog.schema_version.0,
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": props,
    }))
}

#[allow(clippy::too_many_lines)]
fn column_schema(col: &ColumnDef) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "title".to_owned(),
        Value::String(col.display_name.as_str().to_owned()),
    );
    obj.insert(
        "x-skra-column-id".to_owned(),
        Value::String(col.id.to_string()),
    );
    obj.insert(
        "x-skra-field-type".to_owned(),
        Value::String(col.field_type.as_tag().to_owned()),
    );

    let nullable = col.constraints.required != Some(Enforcement::Hard);
    let typed = |ty: &str| -> Value {
        if nullable {
            json!([ty, "null"])
        } else {
            Value::String(ty.to_owned())
        }
    };

    match col.field_type {
        FieldType::Text => {
            obj.insert("type".to_owned(), typed("string"));
            if let Some(max_len) = col.constraints.max_length {
                obj.insert("maxLength".to_owned(), json!(max_len.max_chars));
            }
            if let Some(ref rx) = col.constraints.regex {
                obj.insert("pattern".to_owned(), Value::String(rx.pattern.clone()));
            }
            match col.type_config.text_subtype {
                TextSubtype::Email => {
                    obj.insert("format".to_owned(), Value::String("email".to_owned()));
                }
                TextSubtype::Url => {
                    obj.insert("format".to_owned(), Value::String("uri".to_owned()));
                }
                _ => {}
            }
        }
        FieldType::Integer | FieldType::DateTime | FieldType::Duration => {
            obj.insert("type".to_owned(), typed("integer"));
            if let Some(ref min) = col.constraints.min_value
                && let Ok(n) = min.value.parse::<i64>()
            {
                obj.insert("minimum".to_owned(), json!(n));
            }
            if let Some(ref max) = col.constraints.max_value
                && let Ok(n) = max.value.parse::<i64>()
            {
                obj.insert("maximum".to_owned(), json!(n));
            }
        }
        FieldType::Decimal => {
            obj.insert("type".to_owned(), typed("string"));
            obj.insert(
                "pattern".to_owned(),
                Value::String("^-?[0-9]+(\\.[0-9]+)?$".to_owned()),
            );
            obj.insert(
                "x-skra-decimal-scale".to_owned(),
                json!(col.type_config.decimal_scale),
            );
        }
        FieldType::Float => {
            obj.insert("type".to_owned(), typed("number"));
            if let Some(ref min) = col.constraints.min_value
                && let Ok(n) = min.value.parse::<f64>()
                && n.is_finite()
            {
                obj.insert("minimum".to_owned(), json!(n));
            }
            if let Some(ref max) = col.constraints.max_value
                && let Ok(n) = max.value.parse::<f64>()
                && n.is_finite()
            {
                obj.insert("maximum".to_owned(), json!(n));
            }
        }
        FieldType::Boolean => {
            obj.insert("type".to_owned(), typed("boolean"));
        }
        FieldType::Date => {
            obj.insert("type".to_owned(), typed("string"));
            obj.insert("format".to_owned(), Value::String("date".to_owned()));
        }
        FieldType::SingleSelect => {
            obj.insert("type".to_owned(), typed("string"));
            let mut opts: Vec<Value> = col
                .type_config
                .select_options
                .iter()
                .map(|o| Value::String(o.id.clone()))
                .collect();
            if nullable {
                opts.push(Value::Null);
            }
            obj.insert("enum".to_owned(), Value::Array(opts));
        }
        FieldType::MultiSelect => {
            obj.insert("type".to_owned(), typed("array"));
            let opts: Vec<Value> = col
                .type_config
                .select_options
                .iter()
                .map(|o| Value::String(o.id.clone()))
                .collect();
            obj.insert(
                "items".to_owned(),
                json!({ "type": "string", "enum": opts }),
            );
        }
        FieldType::Relation1ToN => {
            obj.insert("type".to_owned(), typed("string"));
            obj.insert("format".to_owned(), Value::String("uuid".to_owned()));
        }
        FieldType::RelationManyToMany | FieldType::Formula | FieldType::Rollup => {
            obj.insert("readOnly".to_owned(), Value::Bool(true));
        }
        FieldType::Attachment => {
            obj.insert("type".to_owned(), typed("array"));
            obj.insert(
                "items".to_owned(),
                json!({ "type": "string", "pattern": "^[0-9a-f]{64}$" }),
            );
        }
        FieldType::Json => {}
    }

    Value::Object(obj)
}
