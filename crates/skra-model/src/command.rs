//! Typed commands, schema operations, dry-run impact reports, cell issues, and sync ops.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::exchange::ImportProfileDef;
use crate::ids::{
    ColumnId, ConflictId, DashboardId, HlcTimestamp, ImportProfileId, IssueId, NodeId, OpId,
    RecordId, RelationId, ScriptId, TableId, TxId, ViewId,
};
use crate::names::{ApiName, DisplayName};
use crate::schema::{
    ColumnConstraints, FieldType, OnDeletePolicy, RelationKind, ScriptKind, ScriptTrust,
    TriggerEvent, TypeConfig,
};
use crate::value::CellValue;
use crate::views::{DashboardDef, ViewDef};

/// Specification for a column created alongside a table or via `AddColumn`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColumnSpec {
    /// Optional caller-assigned ID (generated as UUIDv7 when omitted).
    #[serde(default)]
    pub column_id: Option<ColumnId>,
    /// Stable script / `.d.ts` identifier.
    pub api_name: ApiName,
    /// User-facing column label.
    pub display_name: DisplayName,
    /// Semantic field type.
    pub field_type: FieldType,
    /// Field-type configuration.
    #[serde(default)]
    pub type_config: TypeConfig,
    /// Hard/soft validation constraints.
    #[serde(default)]
    pub constraints: ColumnConstraints,
    /// Optional default value.
    #[serde(default)]
    pub default_value: Option<CellValue>,
}

/// Typed schema evolution command executed atomically by `skra-storage`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum SchemaOp {
    /// Creates a new logical + physical table with optional initial columns.
    CreateTable {
        /// Optional caller-assigned table ID.
        #[serde(default)]
        table_id: Option<TableId>,
        /// Stable script / `.d.ts` identifier.
        api_name: ApiName,
        /// User-facing label.
        display_name: DisplayName,
        /// Optional description.
        #[serde(default)]
        description: String,
        /// Initial columns.
        #[serde(default)]
        columns: Vec<ColumnSpec>,
    },
    /// Updates a table's user-facing display name (does not break scripts).
    RenameTableDisplay {
        /// Target table.
        table_id: TableId,
        /// New display name.
        new_display_name: DisplayName,
    },
    /// Updates a table's `api_name` (reported in dry-run impact).
    RenameTableApi {
        /// Target table.
        table_id: TableId,
        /// New API name.
        new_api_name: ApiName,
    },
    /// Soft-archives a table (reversible via `RestoreTable` / `Undo`).
    ArchiveTable {
        /// Target table.
        table_id: TableId,
    },
    /// Restores a previously archived table.
    RestoreTable {
        /// Target table.
        table_id: TableId,
    },
    /// Permanently drops an archived table and its physical storage (irreversible).
    PurgeTable {
        /// Target table (must already be archived unless explicitly confirmed).
        table_id: TableId,
        /// Explicit confirmation guard for irreversible purge.
        confirm_irreversible: bool,
    },
    /// Adds a column to an existing table.
    AddColumn {
        /// Owning table.
        table_id: TableId,
        /// Column specification.
        column: Box<ColumnSpec>,
    },
    /// Updates a column's user-facing label.
    RenameColumnDisplay {
        /// Owning table.
        table_id: TableId,
        /// Target column.
        column_id: ColumnId,
        /// New display name.
        new_display_name: DisplayName,
    },
    /// Updates a column's `api_name`.
    RenameColumnApi {
        /// Owning table.
        table_id: TableId,
        /// Target column.
        column_id: ColumnId,
        /// New API name.
        new_api_name: ApiName,
    },
    /// Updates type-specific configuration (e.g., decimal scale, select options, currency).
    UpdateColumnConfig {
        /// Owning table.
        table_id: TableId,
        /// Target column.
        column_id: ColumnId,
        /// Replacement configuration.
        new_config: TypeConfig,
    },
    /// Updates hard/soft validation constraints on a column.
    UpdateColumnConstraints {
        /// Owning table.
        table_id: TableId,
        /// Target column.
        column_id: ColumnId,
        /// Replacement constraints.
        new_constraints: ColumnConstraints,
    },
    /// Changes a column's semantic [`FieldType`] via atomic table rebuild with quarantine.
    ChangeColumnType {
        /// Owning table.
        table_id: TableId,
        /// Target column.
        column_id: ColumnId,
        /// Target semantic type.
        new_type: FieldType,
        /// Target type configuration.
        #[serde(default)]
        new_config: TypeConfig,
    },
    /// Reorders columns on a table.
    ReorderColumns {
        /// Owning table.
        table_id: TableId,
        /// Ordered list of active column IDs.
        ordered_column_ids: Vec<ColumnId>,
    },
    /// Soft-archives a column (reversible).
    ArchiveColumn {
        /// Owning table.
        table_id: TableId,
        /// Target column.
        column_id: ColumnId,
    },
    /// Restores a soft-archived column.
    RestoreColumn {
        /// Owning table.
        table_id: TableId,
        /// Target column.
        column_id: ColumnId,
    },
    /// Permanently removes a column via atomic table rebuild (irreversible).
    PurgeColumn {
        /// Owning table.
        table_id: TableId,
        /// Target column.
        column_id: ColumnId,
        /// Explicit confirmation guard for irreversible purge.
        confirm_irreversible: bool,
    },
    /// Creates a typed relation (1:N reference, 1:N composition, or M:N join table).
    CreateRelation {
        /// Optional caller-assigned relation ID.
        #[serde(default)]
        relation_id: Option<RelationId>,
        /// Optional caller-assigned source column ID.
        #[serde(default)]
        source_column_id: Option<ColumnId>,
        /// Source table receiving the relation column.
        source_table_id: TableId,
        /// Target table referenced by the relation.
        target_table_id: TableId,
        /// API identifier for the relation column on `source_table_id`.
        api_name: ApiName,
        /// Display label for the relation column on `source_table_id`.
        display_name: DisplayName,
        /// Reference, composition, or many-to-many.
        kind: RelationKind,
        /// Referential deletion policy.
        on_delete: OnDeletePolicy,
        /// Optional reverse API identifier on `target_table_id`.
        #[serde(default)]
        reverse_api_name: Option<ApiName>,
        /// Optional reverse display label on `target_table_id`.
        #[serde(default)]
        reverse_display_name: Option<DisplayName>,
    },
    /// Updates the deletion policy of an existing relation.
    UpdateRelationOnDelete {
        /// Target relation.
        relation_id: RelationId,
        /// New deletion policy.
        new_on_delete: OnDeletePolicy,
    },
    /// Soft-archives a relation.
    ArchiveRelation {
        /// Target relation.
        relation_id: RelationId,
    },
    /// Creates a persisted Stage-2 action script or record trigger.
    CreateScript {
        /// Optional caller-assigned script ID.
        #[serde(default)]
        script_id: Option<ScriptId>,
        /// Owning table (required for triggers; optional for database-wide actions).
        #[serde(default)]
        table_id: Option<TableId>,
        /// Stable script identifier.
        api_name: ApiName,
        /// User-facing label.
        display_name: DisplayName,
        /// Action vs. Trigger.
        kind: ScriptKind,
        /// Lifecycle trigger event (required iff `kind == ScriptKind::Trigger`).
        #[serde(default)]
        trigger_event: Option<TriggerEvent>,
        /// JavaScript source body.
        source: String,
        /// Initial trust state (local creations may be `Trusted`; imports default to `Untrusted`).
        trust_state: ScriptTrust,
        /// Whether the script is initially enabled.
        enabled: bool,
    },
    /// Updates an existing script's display name, source, trigger event, or enabled state.
    UpdateScript {
        /// Target script.
        script_id: ScriptId,
        /// Updated display label.
        display_name: DisplayName,
        /// Updated lifecycle trigger event (required iff trigger).
        #[serde(default)]
        trigger_event: Option<TriggerEvent>,
        /// Updated JavaScript source body.
        source: String,
        /// Updated enabled flag.
        enabled: bool,
    },
    /// Updates a script's trust state (`Trusted` / `Untrusted`).
    SetScriptTrust {
        /// Target script.
        script_id: ScriptId,
        /// New trust state.
        trust_state: ScriptTrust,
    },
    /// Soft-archives a script (reversible).
    ArchiveScript {
        /// Target script.
        script_id: ScriptId,
    },
    /// Inserts or updates a persisted table view definition in `_skra_views` (Engine v5).
    UpsertView {
        /// Complete view definition to create or replace.
        view: Box<ViewDef>,
    },
    /// Deletes a persisted table view from `_skra_views` (Engine v5).
    DeleteView {
        /// Target view identifier.
        view_id: ViewId,
    },
    /// Inserts or updates a persisted dashboard definition in `_skra_dashboards` (Engine v5).
    UpsertDashboard {
        /// Complete dashboard definition to create or replace.
        dashboard: Box<DashboardDef>,
    },
    /// Deletes a persisted dashboard from `_skra_dashboards` (Engine v5).
    DeleteDashboard {
        /// Target dashboard identifier.
        dashboard_id: DashboardId,
    },
    /// Inserts or updates a saved import profile in `_skra_import_profiles` (Engine v5).
    UpsertImportProfile {
        /// Complete import profile definition to create or replace.
        profile: Box<ImportProfileDef>,
    },
    /// Deletes a saved import profile from `_skra_import_profiles` (Engine v5).
    DeleteImportProfile {
        /// Target import profile identifier.
        profile_id: ImportProfileId,
    },
}

/// Sample issue surfaced during a schema dry-run (`preview_schema_op`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewIssue {
    /// Affected record identifier.
    pub record_id: RecordId,
    /// Affected column identifier.
    pub column_id: ColumnId,
    /// Raw value before conversion/validation.
    pub raw_value_json: String,
    /// Issue classification.
    pub issue_kind: IssueKind,
}

/// Structured impact report produced by `SAVEPOINT` dry-run simulation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaImpactReport {
    /// Whether execution requires SQLite's 12-step table rebuild.
    pub requires_table_rebuild: bool,
    /// Whether an automatic pre-migration Online Backup will be taken.
    pub will_create_backup: bool,
    /// Total active rows inspected.
    pub total_rows: u64,
    /// Rows that convert cleanly without quarantine.
    pub convertible_rows: u64,
    /// Rows with values that will be preserved in `_skra_cell_issues` (`quarantine`).
    pub quarantine_rows: u64,
    /// Count of hard-constraint violations that would block execution.
    pub hard_constraint_violations: u64,
    /// Sample issues (capped for UI / AI inspection).
    pub sample_issues: Vec<PreviewIssue>,
    /// Relations impacted by this schema operation.
    pub affected_relations: Vec<RelationId>,
    /// Formula columns impacted by this schema operation.
    #[serde(default)]
    pub affected_formulas: Vec<ColumnId>,
    /// Persisted scripts impacted by this schema operation.
    #[serde(default)]
    pub affected_scripts: Vec<ScriptId>,
}

/// Classification of a persisted cell issue in `_skra_cell_issues`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    /// Lossy type conversion preserved in quarantine.
    TypeConversion,
    /// Soft required constraint violation.
    Required,
    /// Soft unique constraint violation.
    Unique,
    /// Soft min/max range violation.
    Range,
    /// Soft regex mismatch.
    Regex,
    /// Soft select option mismatch.
    AllowedValues,
    /// Runtime error encountered while evaluating a materialized formula column.
    FormulaError,
}

impl IssueKind {
    /// Returns the persisted catalog tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::TypeConversion => "type_conversion",
            Self::Required => "required",
            Self::Unique => "unique",
            Self::Range => "range",
            Self::Regex => "regex",
            Self::AllowedValues => "allowed_values",
            Self::FormulaError => "formula_error",
        }
    }

    /// Parses an [`IssueKind`] from its persisted catalog tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "type_conversion" => Some(Self::TypeConversion),
            "required" => Some(Self::Required),
            "unique" => Some(Self::Unique),
            "range" => Some(Self::Range),
            "regex" => Some(Self::Regex),
            "allowed_values" => Some(Self::AllowedValues),
            "formula_error" => Some(Self::FormulaError),
            _ => None,
        }
    }
}

/// Severity of a persisted cell issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueSeverity {
    /// Original value preserved after lossy type conversion; cell set to `NULL`.
    Quarantine,
    /// Soft constraint warning; cell retains its value.
    Warning,
}

impl IssueSeverity {
    /// Returns the persisted catalog tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Quarantine => "quarantine",
            Self::Warning => "warning",
        }
    }

    /// Parses an [`IssueSeverity`] from its persisted catalog tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "quarantine" => Some(Self::Quarantine),
            "warning" => Some(Self::Warning),
            _ => None,
        }
    }
}

/// Persisted validation warning or type-conversion quarantine record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellIssue {
    /// Stable issue identifier.
    pub id: IssueId,
    /// Table containing the cell.
    pub table_id: TableId,
    /// Record containing the cell.
    pub record_id: RecordId,
    /// Column containing the cell.
    pub column_id: ColumnId,
    /// Original value preserved as JSON string.
    pub raw_value_json: String,
    /// Classification of the issue.
    pub issue_kind: IssueKind,
    /// Quarantine vs. soft warning.
    pub severity: IssueSeverity,
    /// Structured JSON details for UI formatting.
    pub details_json: String,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
}

/// Unified mutation command executed through `skra-storage`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    /// Applies a schema evolution operation.
    Schema(Box<SchemaOp>),
    /// Inserts a new record into a table.
    InsertRecord {
        /// Target table.
        table_id: TableId,
        /// Optional caller-assigned record ID (generated as UUIDv7 when omitted).
        #[serde(default)]
        record_id: Option<RecordId>,
        /// Column ID -> typed value mapping.
        values: BTreeMap<ColumnId, CellValue>,
    },
    /// Updates one or more cells on an existing active record.
    UpdateRecord {
        /// Target table.
        table_id: TableId,
        /// Target record.
        record_id: RecordId,
        /// Column ID -> new typed value mapping.
        patch: BTreeMap<ColumnId, CellValue>,
    },
    /// Soft-deletes an active record, enforcing all incoming relation `on_delete` rules.
    SoftDeleteRecord {
        /// Target table.
        table_id: TableId,
        /// Target record.
        record_id: RecordId,
    },
    /// Restores a soft-deleted record.
    RestoreRecord {
        /// Target table.
        table_id: TableId,
        /// Target record.
        record_id: RecordId,
    },
    /// Creates an M:N link between `source_id` and `target_id`.
    LinkRecords {
        /// Target M:N relation.
        relation_id: RelationId,
        /// Source record ID.
        source_id: RecordId,
        /// Target record ID.
        target_id: RecordId,
        /// Optional ordering weight.
        #[serde(default)]
        sort_order: i64,
    },
    /// Soft-removes an M:N link between `source_id` and `target_id`.
    UnlinkRecords {
        /// Target M:N relation.
        relation_id: RelationId,
        /// Source record ID.
        source_id: RecordId,
        /// Target record ID.
        target_id: RecordId,
    },
    /// Reverts the most recent non-undone transaction in `_skra_undo_log`.
    Undo,
    /// Re-applies the earliest undone transaction in `_skra_undo_log`.
    Redo,
}

/// Summary returned after successfully executing a [`Command`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOutcome {
    /// Transaction identifier recorded in `_skra_undo_log` (if undoable).
    pub tx_id: Option<TxId>,
    /// Primary table ID created or targeted, if applicable.
    pub table_id: Option<TableId>,
    /// Primary column ID created or targeted, if applicable.
    pub column_id: Option<ColumnId>,
    /// Primary relation ID created or targeted, if applicable.
    pub relation_id: Option<RelationId>,
    /// Primary record ID inserted/updated/deleted/restored, if applicable.
    pub record_id: Option<RecordId>,
    /// Count of soft warnings recorded during this command.
    pub soft_warnings: u64,
    /// Optional schema impact report for schema operations.
    pub schema_impact: Option<SchemaImpactReport>,
}

/// Kind tag for entries recorded in `_skra_oplog`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncOpKind {
    /// Cell-level value update.
    CellSet,
    /// Record creation marker.
    RecordInsert,
    /// Record soft-delete tombstone.
    RecordTombstone,
    /// Record restore marker.
    RecordRestore,
    /// M:N link addition.
    RelationLink,
    /// M:N link removal.
    RelationUnlink,
    /// Schema evolution operation.
    SchemaOp,
}

impl SyncOpKind {
    /// Returns the persisted catalog tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::CellSet => "cell_set",
            Self::RecordInsert => "record_insert",
            Self::RecordTombstone => "record_tombstone",
            Self::RecordRestore => "record_restore",
            Self::RelationLink => "relation_link",
            Self::RelationUnlink => "relation_unlink",
            Self::SchemaOp => "schema_op",
        }
    }

    /// Parses a [`SyncOpKind`] from its persisted catalog tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "cell_set" => Some(Self::CellSet),
            "record_insert" => Some(Self::RecordInsert),
            "record_tombstone" => Some(Self::RecordTombstone),
            "record_restore" => Some(Self::RecordRestore),
            "relation_link" => Some(Self::RelationLink),
            "relation_unlink" => Some(Self::RelationUnlink),
            "schema_op" => Some(Self::SchemaOp),
            _ => None,
        }
    }
}

/// Atomic operation-log entry recorded alongside every local mutation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncOp {
    /// Unique operation identifier.
    pub op_id: OpId,
    /// Causal Hybrid Logical Clock timestamp.
    pub hlc: HlcTimestamp,
    /// Kind of mutation.
    pub kind: SyncOpKind,
    /// Target table, if applicable.
    pub target_table: Option<TableId>,
    /// Target record, if applicable.
    pub target_record: Option<RecordId>,
    /// Target column, if applicable.
    pub target_column: Option<ColumnId>,
    /// Canonical JSON payload describing the operation.
    pub payload_json: String,
}

/// Classification of a persisted sync conflict preserved in `_skra_conflicts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictKind {
    /// Concurrent edits to the same cell on different devices (HLC LWW).
    CellLww,
    /// Concurrent offline cell edit vs. record soft-delete.
    UpdateVsDelete,
    /// Schema-vs.-data mismatch (e.g., concurrent type change + incompatible remote edit).
    Schema,
}

impl ConflictKind {
    /// Returns the persisted catalog tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::CellLww => "cell_lww",
            Self::UpdateVsDelete => "update_vs_delete",
            Self::Schema => "schema",
        }
    }

    /// Parses a [`ConflictKind`] from its persisted catalog tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "cell_lww" => Some(Self::CellLww),
            "update_vs_delete" => Some(Self::UpdateVsDelete),
            "schema" => Some(Self::Schema),
            _ => None,
        }
    }
}

/// Persisted conflict record preserving superseded remote/local data for 1-click audit & recovery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConflict {
    /// Stable conflict identifier.
    pub id: ConflictId,
    /// Affected table.
    pub table_id: TableId,
    /// Affected record.
    pub record_id: RecordId,
    /// Affected column (`None` for record-level delete conflicts).
    pub column_id: Option<ColumnId>,
    /// Conflict classification.
    pub kind: ConflictKind,
    /// Operation that won deterministic HLC ordering.
    pub winner_op_id: OpId,
    /// Superseded operation whose data is preserved below.
    pub loser_op_id: OpId,
    /// Preserved superseded value serialized as JSON.
    pub loser_value_json: String,
    /// Preserved superseded HLC timestamp.
    pub loser_hlc: HlcTimestamp,
    /// UTC ms when resolved (`None` while open).
    pub resolved_at: Option<i64>,
    /// UTC ms when detected.
    pub created_at: i64,
}

/// User-facing safety shield alert emitted before applying potentially destructive sync state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "shield", rename_all = "snake_case")]
pub enum SyncShieldAlert {
    /// Incoming sync batch would soft-delete more records than the configured safety threshold.
    MassDeletion {
        /// Table exceeding the deletion threshold.
        table_id: TableId,
        /// Number of active records that would be deleted.
        delete_count: u64,
        /// Total active records currently in `table_id`.
        active_count: u64,
    },
    /// Remote peer HLC clock drifts dangerously far ahead of local wall clock.
    ClockSkew {
        /// Peer node reporting the drifted timestamp.
        peer_node_id: NodeId,
        /// Observed forward drift in milliseconds.
        drift_ms: u64,
        /// Maximum permitted drift in milliseconds.
        max_drift_ms: u64,
    },
    /// Empty local database attempted to push when remote storage already contains peer batches.
    StartFreshPullRequired {
        /// Number of existing remote op batches detected.
        remote_batch_count: u64,
    },
}

/// Read-only status snapshot of a database's local sync state (for UI badges & CLI diagnostics).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatusSummary {
    /// Local device replica identifier.
    pub local_node_id: NodeId,
    /// Number of local operations not yet pushed to a remote batch.
    pub pending_local_ops: u64,
    /// Number of deferred remote operations awaiting missing schema/parent dependencies.
    pub pending_remote_ops: u64,
    /// Number of open unresolved entries in `_skra_conflicts`.
    pub open_conflicts: u64,
    /// Number of known remote peers tracked in `_skra_sync_peers`.
    pub known_peers: u64,
    /// Number of remote blobs available for lazy on-demand download (not yet stored locally).
    pub lazy_remote_blobs: u64,
    /// Whether `data.sqlite` appears to live inside a third-party cloud-synced folder.
    pub cloud_folder_warning: bool,
}
