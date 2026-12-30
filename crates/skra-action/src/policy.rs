//! 4-tier security policy engine, rolling blast-radius circuit breaker, and cryptographic
//! Tier-2 `plan_hash` approval verification (fail-closed single-use grant binding).

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use serde_json::Value;
use skra_model::{CallerKind, DatabaseId, SchemaVersion, ScriptId, TableId};

use crate::envelope::{CallerIdentity, EffectiveScope};
use crate::error::{ApiError, ApiErrorCode};
use crate::registry::{ActionId, RiskTier, Scope};

pub use crate::scope_guards::{
    check_aggregate_spec_scope, check_dashboard_scope, check_filter_scope, check_find_form_scope,
    check_query_spec_scope, check_relation_values_scope, check_schema_op_escalation,
    check_schema_op_preview_scope, dashboard_readable_by_scope, filter_catalog_for_scope,
};

/// Out-of-band human approval grant bound to `(caller_kind, caller_id, plan_hash)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalGrant {
    /// BLAKE3 hex digest bound to `(db_id, schema_version, action, canonical_payload, affected_rows)`.
    pub plan_hash: String,
    /// Expiration timestamp (server UTC ms).
    pub expires_at_ms: i64,
    /// Caller classification authorized to redeem this grant.
    pub caller_kind: CallerKind,
    /// Caller principal ID authorized to redeem this grant.
    pub caller_id: String,
}

/// Configurable blast-radius budgets enforced on non-interactive external/AI callers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlastRadiusConfig {
    /// Maximum total rows (direct + cascaded) mutated in a single request by a non-interactive caller.
    pub max_rows_per_request: u64,
    /// Rolling window duration in milliseconds (default: 5 minutes = 300,000 ms).
    pub rolling_window_ms: i64,
    /// Maximum cumulative rows mutated within `rolling_window_ms` before circuit breaker trips.
    pub max_rows_per_window: u64,
    /// Whether non-interactive callers must present an explicit out-of-band registered [`ApprovalGrant`]
    /// for Tier-2 High-Impact actions.
    pub require_approval_for_tier2: bool,
}

impl Default for BlastRadiusConfig {
    fn default() -> Self {
        Self {
            max_rows_per_request: 50,
            rolling_window_ms: 300_000,
            max_rows_per_window: 200,
            require_approval_for_tier2: true,
        }
    }
}

type GrantKey = (CallerKind, String, String);

/// Thread-safe rolling blast-radius circuit breaker and fail-closed approval grant store.
#[derive(Debug, Default)]
pub struct BlastRadiusTracker {
    config: BlastRadiusConfig,
    events: Mutex<HashMap<String, VecDeque<(i64, u64)>>>,
    grants: Mutex<HashMap<GrantKey, ApprovalGrant>>,
}

impl BlastRadiusTracker {
    /// Creates a new tracker with explicit `config`.
    #[must_use]
    pub fn new(config: BlastRadiusConfig) -> Self {
        Self {
            config,
            events: Mutex::new(HashMap::new()),
            grants: Mutex::new(HashMap::new()),
        }
    }

    /// Returns the active blast-radius configuration.
    #[must_use]
    pub const fn config(&self) -> BlastRadiusConfig {
        self.config
    }

    /// Registers a single-use human approval grant bound to `(caller_kind, caller_id, plan_hash)`.
    pub fn register_grant(&self, grant: ApprovalGrant) {
        if let Ok(mut map) = self.grants.lock() {
            let key = (
                grant.caller_kind,
                grant.caller_id.clone(),
                grant.plan_hash.clone(),
            );
            map.insert(key, grant);
        }
    }

    /// Fail-closed verification and single-use consumption of a registered human [`ApprovalGrant`].
    ///
    /// Never accepts an unregistered `plan_hash` copied from an error response — callers MUST
    /// obtain an explicit out-of-band human grant registered via [`Self::register_grant`].
    ///
    /// # Errors
    /// Returns `SKRA_APPROVAL_REQUIRED` if missing, unregistered, mismatched, expired, or issued
    /// for a different `(caller_kind, caller_id)`, or `SKRA_LOCKED_RETRYABLE` if the grant store
    /// lock is poisoned.
    pub fn verify_approval(
        &self,
        identity: &CallerIdentity,
        expected_plan_hash: &str,
        provided_plan_hash: Option<&str>,
        server_now_ms: i64,
        affected_rows: u64,
        cascade_rows: u64,
    ) -> Result<(), ApiError> {
        let Some(provided) = provided_plan_hash else {
            return Err(approval_required_error(
                expected_plan_hash,
                affected_rows,
                cascade_rows,
            ));
        };
        if provided != expected_plan_hash {
            return Err(approval_required_error(
                expected_plan_hash,
                affected_rows,
                cascade_rows,
            ));
        }

        let Ok(mut map) = self.grants.lock() else {
            return Err(ApiError::new(
                ApiErrorCode::LockedRetryable,
                "approval grant store unavailable",
            ));
        };
        let key = (identity.kind, identity.id.clone(), provided.to_owned());
        let Some(grant) = map.get(&key) else {
            return Err(approval_required_error(
                expected_plan_hash,
                affected_rows,
                cascade_rows,
            ));
        };
        if grant.expires_at_ms < server_now_ms {
            map.remove(&key);
            return Err(approval_required_error(
                expected_plan_hash,
                affected_rows,
                cascade_rows,
            ));
        }
        map.remove(&key);
        Ok(())
    }

    /// Checks whether mutating `pending_rows` would exceed the per-request or rolling window budget.
    ///
    /// Always uses trusted `server_now_ms` (never caller-supplied `caller_context.now_utc_ms`).
    ///
    /// # Errors
    /// Returns `SKRA_BLAST_RADIUS_EXCEEDED` if the budget would be exceeded.
    pub fn check_budget(
        &self,
        identity: &CallerIdentity,
        pending_rows: u64,
        server_now_ms: i64,
    ) -> Result<(), ApiError> {
        if identity.interactive_human
            && matches!(identity.kind, CallerKind::ManualUi | CallerKind::Cli)
        {
            return Ok(());
        }
        if pending_rows > self.config.max_rows_per_request {
            return Err(ApiError::new(
                ApiErrorCode::BlastRadiusExceeded,
                format!(
                    "mutation touches {pending_rows} row(s), exceeding per-request limit of {}",
                    self.config.max_rows_per_request
                ),
            )
            .with_param("pending_rows", pending_rows.to_string())
            .with_param(
                "max_rows_per_request",
                self.config.max_rows_per_request.to_string(),
            ));
        }
        let caller_key = format!("{}:{}", identity.kind.as_tag(), identity.id);
        let cutoff = server_now_ms.saturating_sub(self.config.rolling_window_ms);
        let Ok(mut map) = self.events.lock() else {
            return Err(ApiError::new(
                ApiErrorCode::LockedRetryable,
                "policy tracker unavailable",
            ));
        };
        let queue = map.entry(caller_key).or_default();
        while queue.front().is_some_and(|(ts, _)| *ts < cutoff) {
            queue.pop_front();
        }
        let recent_total: u64 = queue
            .iter()
            .fold(0u64, |acc, (_, n)| acc.saturating_add(*n));
        if recent_total.saturating_add(pending_rows) > self.config.max_rows_per_window {
            return Err(ApiError::new(
                ApiErrorCode::BlastRadiusExceeded,
                format!(
                    "rolling blast-radius circuit breaker tripped: {recent_total} + {pending_rows} > {} rows in {} ms",
                    self.config.max_rows_per_window, self.config.rolling_window_ms
                ),
            )
            .with_param("recent_rows", recent_total.to_string())
            .with_param("pending_rows", pending_rows.to_string())
            .with_param(
                "max_rows_per_window",
                self.config.max_rows_per_window.to_string(),
            ));
        }
        Ok(())
    }

    /// Records a committed mutation of `rows` into the rolling blast-radius window.
    pub fn record_committed(&self, identity: &CallerIdentity, rows: u64, server_now_ms: i64) {
        if rows == 0
            || (identity.interactive_human
                && matches!(identity.kind, CallerKind::ManualUi | CallerKind::Cli))
        {
            return;
        }
        let caller_key = format!("{}:{}", identity.kind.as_tag(), identity.id);
        let cutoff = server_now_ms.saturating_sub(self.config.rolling_window_ms);
        if let Ok(mut map) = self.events.lock() {
            let queue = map.entry(caller_key).or_default();
            while queue.front().is_some_and(|(ts, _)| *ts < cutoff) {
                queue.pop_front();
            }
            queue.push_back((server_now_ms, rows));
        }
    }
}

fn approval_required_error(plan_hash: &str, affected_rows: u64, cascade_rows: u64) -> ApiError {
    ApiError::new(
        ApiErrorCode::ApprovalRequired,
        "high-impact action requires human confirmation with a registered `approval_plan_hash`",
    )
    .with_param("plan_hash", plan_hash)
    .with_param("affected_rows", affected_rows.to_string())
    .with_param("cascade_rows", cascade_rows.to_string())
}

/// Computes the deterministic cryptographic BLAKE3 `plan_hash` binding an approval to the exact
/// database, schema version, action, canonicalized payload, and dry-run impact count.
#[must_use]
pub fn compute_plan_hash(
    db_id: DatabaseId,
    schema_version: SchemaVersion,
    action: ActionId,
    payload: &Value,
    expected_affected_rows: u64,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"skra-plan-hash-v1\0");
    hasher.update(db_id.as_bytes());
    hasher.update(&schema_version.0.to_le_bytes());
    hasher.update(action.meta().id.as_bytes());
    hasher.update(b"\0");
    hasher.update(&expected_affected_rows.to_le_bytes());
    hasher.update(b"\0");
    hash_canonical_json(&mut hasher, payload);
    hasher.finalize().to_hex().to_string()
}

/// Computes a deterministic 32-byte BLAKE3 hash over a canonicalized JSON value (sorted object keys).
#[must_use]
pub fn canonical_json_hash(value: &Value) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hash_canonical_json(&mut hasher, value);
    *hasher.finalize().as_bytes()
}

fn len_le_bytes(len: usize) -> [u8; 8] {
    u64::try_from(len).unwrap_or(u64::MAX).to_le_bytes()
}

fn hash_canonical_json(hasher: &mut blake3::Hasher, value: &Value) {
    match value {
        Value::Null => {
            hasher.update(b"N");
        }
        Value::Bool(b) => {
            hasher.update(if *b { b"T" } else { b"F" });
        }
        Value::Number(n) => {
            hasher.update(b"D");
            let s = n.to_string();
            hasher.update(&len_le_bytes(s.len()));
            hasher.update(s.as_bytes());
        }
        Value::String(s) => {
            hasher.update(b"S");
            hasher.update(&len_le_bytes(s.len()));
            hasher.update(s.as_bytes());
        }
        Value::Array(items) => {
            hasher.update(b"A");
            hasher.update(&len_le_bytes(items.len()));
            for item in items {
                hash_canonical_json(hasher, item);
            }
        }
        Value::Object(map) => {
            hasher.update(b"O");
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            hasher.update(&len_le_bytes(keys.len()));
            for k in keys {
                hasher.update(&len_le_bytes(k.len()));
                hasher.update(k.as_bytes());
                if let Some(v) = map.get(k) {
                    hash_canonical_json(hasher, v);
                }
            }
        }
    }
}

/// Checks baseline caller authority, read-only mode, Tier-3 human gate, and capability scopes.
///
/// # Errors
/// Returns `SKRA_READ_ONLY_MODE` or `SKRA_PERMISSION_DENIED`.
pub fn check_action_policy(identity: &CallerIdentity, action: ActionId) -> Result<(), ApiError> {
    let meta = action.meta();

    // Tier 3 (Irreversible / trust elevation / global undo) is strictly interactive UI or local TTY.
    if meta.risk == RiskTier::Irreversible
        && !(identity.interactive_human
            && matches!(identity.kind, CallerKind::ManualUi | CallerKind::Cli))
    {
        return Err(ApiError::new(
            ApiErrorCode::PermissionDenied,
            format!(
                "action `{}` is Tier 3 (irreversible/admin) and requires interactive UI or local TTY",
                meta.id
            ),
        )
        .with_param("action", meta.id));
    }

    // Read-only callers may NEVER execute mutating actions (even with `dry_run: true`).
    let is_mutating = meta.risk != RiskTier::Read;
    if is_mutating && identity.scope.is_read_only() {
        return Err(ApiError::new(
            ApiErrorCode::ReadOnlyMode,
            format!("action `{}` denied in read-only mode", meta.id),
        )
        .with_param("action", meta.id));
    }

    // Enforce capability scope flags for Scoped callers.
    if let EffectiveScope::Scoped {
        allow_schema,
        allow_sync,
        ..
    } = &identity.scope
    {
        match meta.scope {
            Scope::SchemaWrite | Scope::ViewsWrite | Scope::ScriptsWrite if !*allow_schema => {
                return Err(ApiError::new(
                    ApiErrorCode::PermissionDenied,
                    format!("caller lacks schema/metadata write scope for `{}`", meta.id),
                ));
            }
            Scope::SchemaPurge | Scope::Maintenance if meta.risk != RiskTier::Read => {
                return Err(ApiError::new(
                    ApiErrorCode::PermissionDenied,
                    format!("scoped caller cannot invoke `{}`", meta.id),
                ));
            }
            Scope::SyncRun if !*allow_sync => {
                return Err(ApiError::new(
                    ApiErrorCode::PermissionDenied,
                    format!("caller lacks sync scope for `{}`", meta.id),
                ));
            }
            _ => {}
        }
    }

    Ok(())
}

/// Checks table-level read access for `table_id`.
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` if the caller's scope excludes `table_id`.
pub fn check_table_read(identity: &CallerIdentity, table_id: TableId) -> Result<(), ApiError> {
    if !identity.scope.can_read_table(table_id) {
        return Err(ApiError::new(
            ApiErrorCode::PermissionDenied,
            format!("caller is not authorized to read table {table_id}"),
        )
        .with_param("table_id", table_id.to_string()));
    }
    Ok(())
}

/// Checks table-level write access for `table_id`.
///
/// # Errors
/// Returns `SKRA_READ_ONLY_MODE` or `SKRA_PERMISSION_DENIED`.
pub fn check_table_write(identity: &CallerIdentity, table_id: TableId) -> Result<(), ApiError> {
    if identity.scope.is_read_only() {
        return Err(ApiError::new(
            ApiErrorCode::ReadOnlyMode,
            "write operation denied in read-only mode",
        ));
    }
    if !identity.scope.can_write_table(table_id) {
        return Err(ApiError::new(
            ApiErrorCode::PermissionDenied,
            format!("caller is not authorized to write to table {table_id}"),
        )
        .with_param("table_id", table_id.to_string()));
    }
    Ok(())
}

/// Checks script execution authorization (`EffectiveScope::Scoped::allow_scripts`).
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` or `SKRA_READ_ONLY_MODE`.
pub fn check_script_exec(identity: &CallerIdentity, script_id: ScriptId) -> Result<(), ApiError> {
    match &identity.scope {
        EffectiveScope::Full => Ok(()),
        EffectiveScope::ReadOnlyAll => Err(ApiError::new(
            ApiErrorCode::ReadOnlyMode,
            "script execution denied in read-only mode",
        )),
        EffectiveScope::Scoped { allow_scripts, .. } => {
            if allow_scripts.contains(&script_id) {
                Ok(())
            } else {
                Err(ApiError::new(
                    ApiErrorCode::PermissionDenied,
                    format!("caller is not authorized to execute script {script_id}"),
                )
                .with_param("script_id", script_id.to_string()))
            }
        }
    }
}
