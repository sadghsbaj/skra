//! Canonical adjacent-tagged wire envelopes, explicit caller context (Invariant #6),
//! capability scopes, and response metadata for the Skra Action Bus.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use skra_model::{
    CallerKind, DatabaseId, HlcTimestamp, IsoDate, Locale, Preconditions, QueryContext,
    SchemaVersion, ScriptId, TableId,
};

use crate::error::ApiError;

/// Current wire protocol version (pre-1.0 contract).
pub const PROTOCOL_VERSION: &str = "v0.1";
/// Supported wire protocol versions accepted by [`crate::ActionDispatcher`].
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[PROTOCOL_VERSION];

/// Explicit caller context carrying locale, timezone offset, and diagnostic metadata (Invariant #6).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallerContext {
    /// Client surface label (e.g., `"desktop"`, `"android"`, `"cli"`, `"mcp"`, `"http"`).
    #[serde(default)]
    pub client: String,
    /// Optional client `SemVer` string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    /// Optional human/script principal label (sanitized before audit logging).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    /// Optional audit reason note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Explicit UI/formatting locale (`"en"` or `"de"`).
    #[serde(default)]
    pub locale: Option<Locale>,
    /// Explicit UTC offset in minutes (`-840..=840`, default `0` = UTC).
    #[serde(default)]
    pub utc_offset_minutes: Option<i16>,
    /// Explicit local calendar date (`YYYY-MM-DD`).
    #[serde(default)]
    pub local_today: Option<IsoDate>,
    /// Explicit UTC timestamp in ms (defaults deterministically to wall clock UTC if omitted).
    #[serde(default)]
    pub now_utc_ms: Option<i64>,
}

impl CallerContext {
    /// Converts this explicit wire context into a core [`QueryContext`].
    #[must_use]
    pub fn to_query_context(&self, default_locale_tag: &str, fallback_now_ms: i64) -> QueryContext {
        let locale = self.locale.unwrap_or_else(|| {
            if default_locale_tag.to_ascii_lowercase().starts_with("de") {
                Locale::De
            } else {
                Locale::En
            }
        });
        let now_utc_ms = self.now_utc_ms.unwrap_or(fallback_now_ms);
        let utc_offset_minutes = self.utc_offset_minutes.unwrap_or(0).clamp(-840, 840);
        let local_today = self.local_today.unwrap_or_else(|| {
            let shifted_ms = now_utc_ms.saturating_add(i64::from(utc_offset_minutes) * 60_000);
            let days_since_epoch = i32::try_from(shifted_ms.div_euclid(86_400_000)).unwrap_or(0);
            IsoDate::from_days_since_epoch(days_since_epoch).unwrap_or(IsoDate::UNIX_EPOCH)
        });
        QueryContext::new(now_utc_ms, local_today, utc_offset_minutes, locale)
    }
}

/// Transport-enforced capability scope for a caller (never forged by untrusted payload JSON).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EffectiveScope {
    /// Full local authority (interactive `ManualUi` or local `Cli`).
    Full,
    /// Read-only access across all tables (default for MCP `--read-only`).
    ReadOnlyAll,
    /// Fine-grained table/capability scope (for HTTP tokens, MCP write mode, Android automation, scripts).
    Scoped {
        /// Tables readable by this caller (`None` = all tables).
        read_tables: Option<BTreeSet<TableId>>,
        /// Tables writable by this caller (`None` = all tables; `Some(empty)` = read-only).
        write_tables: Option<BTreeSet<TableId>>,
        /// Whether reversible Tier-2 schema operations are permitted.
        allow_schema: bool,
        /// Specific action scripts permitted to run (`empty` = none).
        allow_scripts: BTreeSet<ScriptId>,
        /// Whether sync operations are permitted.
        allow_sync: bool,
    },
}

impl EffectiveScope {
    /// Returns `true` if the caller may read `table_id`.
    #[must_use]
    pub fn can_read_table(&self, table_id: TableId) -> bool {
        match self {
            Self::Full | Self::ReadOnlyAll => true,
            Self::Scoped { read_tables, .. } => read_tables
                .as_ref()
                .is_none_or(|set| set.contains(&table_id)),
        }
    }

    /// Returns `true` if the caller may write to `table_id`.
    #[must_use]
    pub fn can_write_table(&self, table_id: TableId) -> bool {
        match self {
            Self::Full => true,
            Self::ReadOnlyAll => false,
            Self::Scoped { write_tables, .. } => write_tables
                .as_ref()
                .is_none_or(|set| set.contains(&table_id)),
        }
    }

    /// Returns `true` if the caller has any write capability at all.
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        match self {
            Self::Full => false,
            Self::ReadOnlyAll => true,
            Self::Scoped {
                write_tables,
                allow_schema,
                allow_scripts,
                allow_sync,
                ..
            } => {
                !*allow_schema
                    && !*allow_sync
                    && allow_scripts.is_empty()
                    && write_tables.as_ref().is_some_and(BTreeSet::is_empty)
            }
        }
    }
}

/// Trusted caller identity supplied by the transport layer (never deserialized from untrusted input).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallerIdentity {
    /// Caller classification (`ManualUi`, `Cli`, `McpAi`, `HttpApi`, `AndroidIntent`, `Script`).
    pub kind: CallerKind,
    /// Sanitized principal/token ID (never raw bearer secrets).
    pub id: String,
    /// Enforced capability scope.
    pub scope: EffectiveScope,
    /// Whether an interactive local TTY or human UI session is directly driving this request.
    pub interactive_human: bool,
}

impl CallerIdentity {
    /// Creates an interactive local Desktop/Android UI caller identity.
    #[must_use]
    pub fn manual_ui(id: impl Into<String>) -> Self {
        Self {
            kind: CallerKind::ManualUi,
            id: id.into(),
            scope: EffectiveScope::Full,
            interactive_human: true,
        }
    }

    /// Creates a local `skra` CLI caller identity.
    #[must_use]
    pub fn cli(interactive_tty: bool) -> Self {
        Self {
            kind: CallerKind::Cli,
            id: "local-cli".to_owned(),
            scope: EffectiveScope::Full,
            interactive_human: interactive_tty,
        }
    }

    /// Creates a default read-only MCP AI caller identity.
    #[must_use]
    pub fn mcp_read_only(client_id: impl Into<String>) -> Self {
        Self {
            kind: CallerKind::McpAi,
            id: client_id.into(),
            scope: EffectiveScope::ReadOnlyAll,
            interactive_human: false,
        }
    }
}

/// Canonical adjacent-tagged request envelope (strictly `deny_unknown_fields` — Invariant #3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestEnvelope {
    /// Wire protocol version (currently `"v0.1"`).
    pub api_version: String,
    /// Optional caller-assigned correlation ID (max 128 printable ASCII chars; auto-UUIDv7 if omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Canonical dotted action identifier (e.g., `"record.insert"`).
    pub action: String,
    /// Optional idempotency key (`1..=128` printable ASCII chars) for retry-safe mutations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Optional dry-run flag (`SAVEPOINT` simulation + rollback).
    #[serde(default)]
    pub dry_run: bool,
    /// Optional Tier-2 cryptographic approval `plan_hash` issued by human confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_plan_hash: Option<String>,
    /// Explicit caller locale/timezone context.
    #[serde(default)]
    pub caller_context: CallerContext,
    /// Optional optimistic concurrency preconditions.
    #[serde(default)]
    pub preconditions: Preconditions,
    /// Action-specific JSON payload (adjacent-tagged so `deny_unknown_fields` works everywhere).
    #[serde(default)]
    pub payload: Value,
}

/// Structured non-fatal warning included in [`ResponseEnvelope::warnings`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiWarning {
    /// Permanent warning code (e.g., `"SKRA_DEPRECATED"`).
    pub code: String,
    /// Concise diagnostic message.
    pub message: String,
    /// Structured interpolation parameters.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

/// Status of idempotency handling on a response.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdempotencyStatus {
    /// Fresh execution committed and stored.
    Executed,
    /// Replayed cached response without re-executing mutation.
    Replayed,
    /// Read-only or dry-run request; key not stored.
    NotApplicable,
}

/// Idempotency metadata attached to [`ResponseMeta`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdempotencyMeta {
    /// Echoed idempotency key.
    pub key: String,
    /// Replay/execution status.
    pub status: IdempotencyStatus,
}

/// Additive-only response metadata returned on every Action Bus response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseMeta {
    /// Database identifier.
    pub db_id: DatabaseId,
    /// Current logical schema version.
    pub schema_version: SchemaVersion,
    /// Current monotonic local change revision (`_skra_change_feed.change_seq`).
    pub revision: u64,
    /// Current replica HLC watermark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hlc: Option<HlcTimestamp>,
    /// Whether this request executed as a rolled-back dry-run.
    pub dry_run: bool,
    /// Optional idempotency status when caller provided `idempotency_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency: Option<IdempotencyMeta>,
    /// Elapsed wall-clock execution duration in milliseconds.
    pub duration_ms: u64,
}

/// Canonical additive-only response envelope returned by every Action Bus transport.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    /// Wire protocol version (`"v0.1"`).
    pub api_version: String,
    /// Correlation ID (echoed or server-generated UUIDv7).
    pub request_id: String,
    /// `true` iff the action succeeded (`error` is `None`).
    pub ok: bool,
    /// Action-specific JSON result when `ok == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    /// Structured error when `ok == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
    /// Non-fatal structured warnings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ApiWarning>,
    /// Response metadata (always populated when DB context is available).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<ResponseMeta>,
}
