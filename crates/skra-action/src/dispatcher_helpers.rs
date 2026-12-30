//! Stateless payload parsing, request/idempotency validation, timing, and audit sanitization
//! helpers shared by [`crate::dispatcher`] and [`crate::mutations`].

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::{ApiError, ApiErrorCode};

pub(crate) fn parse_payload<T: DeserializeOwned>(value: &Value) -> Result<T, ApiError> {
    serde_json::from_value(value.clone()).map_err(|e| map_serde_err(&e))
}

pub(crate) fn parse_empty_or_payload<T: DeserializeOwned + Default>(
    value: &Value,
) -> Result<T, ApiError> {
    if value.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(value.clone()).map_err(|e| map_serde_err(&e))
}

fn map_serde_err(err: &serde_json::Error) -> ApiError {
    let msg = err.to_string();
    if msg.contains("unknown field") {
        ApiError::new(ApiErrorCode::UnknownField, msg)
    } else {
        ApiError::new(ApiErrorCode::InvalidInput, msg)
    }
}

pub(crate) fn to_json_value<T: serde::Serialize>(val: &T) -> Result<Value, ApiError> {
    serde_json::to_value(val)
        .map_err(|e| ApiError::new(ApiErrorCode::Internal, format!("serialization failed: {e}")))
}

pub(crate) fn resolve_request_id(raw: Option<&str>) -> Result<String, ApiError> {
    let Some(s) = raw else {
        return Ok(Uuid::now_v7().to_string());
    };
    if s.is_empty() || s.len() > 128 || !s.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
        return Err(ApiError::new(
            ApiErrorCode::Usage,
            "request_id must be 1..=128 printable ASCII characters",
        ));
    }
    Ok(s.to_owned())
}

pub(crate) fn validate_optional_idempotency_key(
    raw: Option<&str>,
) -> Result<Option<&str>, ApiError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    if s.is_empty() || s.len() > 128 || !s.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ApiError::new(
            ApiErrorCode::InvalidInput,
            "idempotency_key must be 1..=128 printable ASCII non-whitespace characters",
        ));
    }
    Ok(Some(s))
}

pub(crate) fn wall_clock_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(crate) fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn sanitize_audit_text(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(512)
        .collect();
    skra_storage::schema_v6::truncate_utf8_bytes(&cleaned, 512)
}

pub(crate) fn audit_error_summary(err: &ApiError) -> String {
    json!({
        "code": err.code.as_str(),
        "message": sanitize_audit_text(&err.message),
    })
    .to_string()
}
