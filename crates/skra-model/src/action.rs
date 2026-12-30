//! Platform-agnostic M4b contract types for caller identity, audit trails, undo history,
//! unified change feeds, migration records, optimistic concurrency preconditions, and dry-run reports.

use serde::{Deserialize, Serialize};

use crate::command::{CommandOutcome, SchemaImpactReport, SyncOpKind};
use crate::ids::{ColumnId, HlcTimestamp, MigrationId, RecordId, SchemaVersion, TableId, TxId};

/// Trusted caller classification attached by the transport/dispatcher (never caller-forged).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerKind {
    /// Interactive human action inside Desktop GPUI or Android Compose UI.
    ManualUi,
    /// Local `skra` CLI invocation.
    Cli,
    /// AI assistant via MCP `stdio` or BYOK tool calls.
    McpAi,
    /// External HTTP / REST API client (opt-in `127.0.0.1` server).
    HttpApi,
    /// Android Share Sheet or opt-in Tasker/MacroDroid automation.
    AndroidIntent,
    /// Persisted Stage-2 trigger or action script.
    Script,
}

impl CallerKind {
    /// Returns the canonical persisted SQLite tag for this caller kind.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::ManualUi => "manual_ui",
            Self::Cli => "cli",
            Self::McpAi => "mcp_ai",
            Self::HttpApi => "http_api",
            Self::AndroidIntent => "android_intent",
            Self::Script => "script",
        }
    }

    /// Parses a persisted SQLite tag into a [`CallerKind`].
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "manual_ui" => Some(Self::ManualUi),
            "cli" => Some(Self::Cli),
            "mcp_ai" => Some(Self::McpAi),
            "http_api" => Some(Self::HttpApi),
            "android_intent" => Some(Self::AndroidIntent),
            "script" => Some(Self::Script),
            _ => None,
        }
    }
}

/// Outcome recorded in the device-local `_skra_audit_log`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    /// Action committed successfully.
    Ok,
    /// Action was rejected by scope, risk tier, or trust policy.
    Denied,
    /// Action failed validation or ran as `dry_run: true` and rolled back cleanly.
    RolledBack,
    /// Action requires out-of-band human confirmation (Tier 2 `plan_hash`).
    ApprovalRequired,
    /// Caller tripped the rolling blast-radius circuit breaker.
    CircuitTripped,
}

impl AuditOutcome {
    /// Returns the canonical persisted SQLite tag for this audit outcome.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Denied => "denied",
            Self::RolledBack => "rolled_back",
            Self::ApprovalRequired => "approval_required",
            Self::CircuitTripped => "circuit_tripped",
        }
    }

    /// Parses a persisted SQLite tag into an [`AuditOutcome`].
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "ok" => Some(Self::Ok),
            "denied" => Some(Self::Denied),
            "rolled_back" => Some(Self::RolledBack),
            "approval_required" => Some(Self::ApprovalRequired),
            "circuit_tripped" => Some(Self::CircuitTripped),
            _ => None,
        }
    }
}

/// Single persisted audit trail entry stored in device-local `_skra_audit_log`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// Monotonic local sequence number (`audit_seq`).
    pub audit_seq: i64,
    /// Unique event identifier (UUIDv7 hex).
    pub event_id: String,
    /// UTC timestamp in milliseconds.
    pub occurred_at: i64,
    /// Caller classification.
    pub caller_kind: CallerKind,
    /// Sanitized caller identifier (never raw secrets or host paths).
    pub caller_id: String,
    /// Canonical action identifier (e.g., `"record.insert"`).
    pub action_kind: String,
    /// Optional primary target table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_table: Option<TableId>,
    /// Total affected rows (including cascades).
    pub affected_rows: u64,
    /// Optional undo transaction ID for 1-click revert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tx_id: Option<TxId>,
    /// Execution outcome.
    pub outcome: AuditOutcome,
    /// Bounded UTF-8 JSON summary (<= 4 KiB, zero secrets).
    pub summary_json: String,
}

/// Summary metadata for a single `_skra_undo_log` transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoEntrySummary {
    /// Monotonic sequence number in `_skra_undo_log`.
    pub tx_seq: i64,
    /// Transaction identifier.
    pub tx_id: TxId,
    /// Machine-readable i18n label code (e.g., `"record.update"`, `"schema.add_column"`).
    pub label_code: String,
    /// Caller kind that created this transaction.
    pub caller_kind: CallerKind,
    /// Sanitized caller ID that created this transaction.
    pub caller_id: String,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Whether this transaction is currently undone (on the redo stack).
    pub undone: bool,
}

/// High-level Undo/Redo stack status for UI toolbars, CLI, and automation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoStatus {
    /// Whether at least one undoable transaction exists.
    pub can_undo: bool,
    /// Whether at least one redoable transaction exists.
    pub can_redo: bool,
    /// Number of active undoable transactions.
    pub undo_depth: u64,
    /// Number of undone transactions on the redo stack.
    pub redo_depth: u64,
    /// Most recent undoable entry, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_undo: Option<UndoEntrySummary>,
    /// Next redoable entry, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_redo: Option<UndoEntrySummary>,
}

/// Single event emitted by the unified monotonic `_skra_change_feed`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeEvent {
    /// Strictly monotonic local change sequence (`revision` cursor).
    pub change_seq: u64,
    /// HLC timestamp associated with this mutation.
    pub hlc: HlcTimestamp,
    /// Logical schema version after the mutation.
    pub schema_version: SchemaVersion,
    /// Underlying mutation classification.
    pub op_kind: SyncOpKind,
    /// Optional affected logical table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_table: Option<TableId>,
    /// Optional affected record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_record: Option<RecordId>,
    /// Optional affected column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_column: Option<ColumnId>,
    /// Local wall-clock UTC timestamp (ms) when recorded.
    pub occurred_at: i64,
}

/// Persisted row from `_skra_migrations`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationRecord {
    /// Stable migration UUIDv7.
    pub migration_id: MigrationId,
    /// `"engine"` or `"schema"`.
    pub kind: String,
    /// Engine format version or logical schema version.
    pub schema_version: u32,
    /// Serialized operation descriptor JSON.
    pub op_json: String,
    /// Serialized impact summary JSON.
    pub impact_json: String,
    /// Timestamp (UTC ms) when applied.
    pub applied_at: i64,
}

/// Optional optimistic concurrency preconditions attached to mutating requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preconditions {
    /// Fail with `SKRA_SCHEMA_VERSION_CONFLICT` unless `_skra_meta.schema_version` matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_schema_version: Option<SchemaVersion>,
    /// Fail with `SKRA_OPTIMISTIC_LOCK_CONFLICT` unless target record `_updated_at` matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_updated_at: Option<i64>,
    /// Fail with `SKRA_CONFLICT` unless current monotonic change revision matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// Structured result of running any mutation or batch inside a rolled-back `SAVEPOINT`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DryRunReport {
    /// Primary outcome that would have been produced on commit.
    pub outcome: CommandOutcome,
    /// Estimated total rows directly affected.
    pub affected_rows: u64,
    /// Additional rows affected via relation cascades (`Delete` / `SetNull`).
    pub cascade_rows: u64,
    /// Soft validation warnings that would have been recorded.
    pub soft_warnings: u64,
    /// Optional detailed schema impact report when simulating a `SchemaOp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_impact: Option<SchemaImpactReport>,
}
