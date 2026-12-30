//! Exhaustive Action Registry enforcing compile-time parity across Manual UI, AI/BYOK,
//! CLI, Local IPC, MCP `stdio`, opt-in Local HTTP, and Android automation.

use serde::{Deserialize, Serialize};
use skra_model::{Command, SchemaOp};

/// Four-tier risk classification enforced centrally by [`crate::policy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    /// Tier 0: Read-only queries, introspection, and dry-run previews.
    Read,
    /// Tier 1: Bounded reversible record/link mutations.
    Write,
    /// Tier 2: Reversible schema ops, soft-deletes, bulk batches, or untrusted script creation.
    HighImpact,
    /// Tier 3: Irreversible purges, script trust elevation, global undo, or host-path admin ops.
    Irreversible,
}

/// Capability scope required by an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Read engine capabilities, DB info, stats, and migrations.
    SystemRead,
    /// Read catalog metadata, `.d.ts`, and table JSON schemas.
    CatalogRead,
    /// Read records, aggregates, search, views, dashboards, and issues.
    RecordsRead,
    /// Insert, update, upsert, soft-delete, restore, or link records.
    RecordsWrite,
    /// Execute reversible schema evolution ops.
    SchemaWrite,
    /// Execute irreversible `PurgeTable` / `PurgeColumn` ops (Tier 3).
    SchemaPurge,
    /// Create/update/archive scripts (`SetScriptTrust` stays Tier 3).
    ScriptsWrite,
    /// Execute trusted Stage-2 action scripts.
    ScriptsExec,
    /// Upsert/delete views, dashboards, and import profiles.
    ViewsWrite,
    /// Export data or inspect blobs.
    ExchangeRead,
    /// Import data or upload blobs.
    ExchangeWrite,
    /// Inspect or run maintenance / WAL checkpoint / GC.
    Maintenance,
    /// Inspect or run sync & conflict resolution.
    SyncRun,
    /// Inspect or revert undo history.
    HistoryWrite,
}

/// Exposure policy on the MCP `stdio` server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpExposure {
    /// Exposed by default in `--read-only` MCP mode.
    ReadOnlyDefault,
    /// Exposed only when started with `--allow-writes`.
    OptInWrite,
    /// Exposed only when started with `--allow-schema` (+ Tier-2 approval gate).
    OptInSchema,
    /// Never exposed as an MCP tool (Tier 3 / interactive-only).
    Hidden,
}

/// Exposure policy on Android Intents / Tasker automation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentExposure {
    /// Eligible for opt-in scoped Android automation.
    Allowed,
    /// Requires visible foreground confirmation UI.
    ConfirmationRequired,
    /// Forbidden over Android Intents.
    Forbidden,
}

/// Idempotency policy for an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdempotencyPolicy {
    /// Read-only action; idempotency keys are cleanly ignored.
    NotApplicable,
    /// Optional idempotency key supported.
    Optional,
    /// Strongly recommended for retry-safe external scripts/workflows.
    Recommended,
}

/// API stability classification for lifecycle & compatibility tracking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stability {
    /// Pre-1.0 contract (`v0.1`).
    Alpha,
    /// Frozen `v1` zero-breaking-change contract.
    Stable,
    /// Reserved namespace for upcoming milestone (e.g., M8 Typst reports).
    Reserved,
}

/// Static metadata declared exhaustively for every [`ActionId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionMeta {
    /// Canonical dotted wire identifier (e.g., `"record.insert"`).
    pub id: &'static str,
    /// Required capability scope.
    pub scope: Scope,
    /// Risk tier enforced by [`crate::policy`].
    pub risk: RiskTier,
    /// Idempotency policy.
    pub idempotency: IdempotencyPolicy,
    /// Whether `dry_run: true` is supported.
    pub supports_dry_run: bool,
    /// Whether allowed inside atomic `batch.execute`.
    pub batchable: bool,
    /// MCP tool exposure tier.
    pub mcp: McpExposure,
    /// Android Intent exposure tier.
    pub intent: IntentExposure,
    /// Canonical CLI subcommand path, if exposed directly.
    pub cli_path: Option<&'static [&'static str]>,
    /// Canonical opt-in HTTP `(method, path)` route, if applicable.
    pub http_route: Option<(&'static str, &'static str)>,
    /// Stability stage.
    pub stability: Stability,
    /// Short English summary for `system.capabilities` and MCP tool descriptions.
    pub summary: &'static str,
}

/// Closed catalog of every Skra Action across UI, AI/BYOK, CLI, IPC, MCP, HTTP, and Android.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ActionId {
    /// Returns supported protocol versions, limits, and full action descriptors.
    #[serde(rename = "system.capabilities")]
    SystemCapabilities,
    /// Returns database manifest and format version metadata.
    #[serde(rename = "db.info")]
    DbInfo,
    /// Returns database statistics (`DatabaseStats`).
    #[serde(rename = "db.stats")]
    DbStats,
    /// Lists applied engine and schema migrations from `_skra_migrations`.
    #[serde(rename = "db.migrations")]
    DbMigrations,
    /// Returns the full logical `CatalogSnapshot` (scope-filtered).
    #[serde(rename = "schema.catalog")]
    SchemaCatalog,
    /// Generates TypeScript `.d.ts` definitions for the current catalog.
    #[serde(rename = "schema.dts")]
    SchemaDts,
    /// Generates deterministic canonical schema dump JSON.
    #[serde(rename = "schema.dump")]
    SchemaDump,
    /// Generates a runtime Draft-2020-12 JSON Schema for one table's record payload.
    #[serde(rename = "schema.json_schema")]
    SchemaJsonSchema,
    /// Simulates a `SchemaOp` via `SAVEPOINT` and returns `SchemaImpactReport`.
    #[serde(rename = "schema.preview")]
    SchemaPreview,
    /// Creates a table (`SchemaOp::CreateTable`).
    #[serde(rename = "schema.create_table")]
    SchemaCreateTable,
    /// Renames a table's display name.
    #[serde(rename = "schema.rename_table_display")]
    SchemaRenameTableDisplay,
    /// Renames a table's `api_name`.
    #[serde(rename = "schema.rename_table_api")]
    SchemaRenameTableApi,
    /// Archives a table (reversible).
    #[serde(rename = "schema.archive_table")]
    SchemaArchiveTable,
    /// Restores an archived table.
    #[serde(rename = "schema.restore_table")]
    SchemaRestoreTable,
    /// Permanently purges a table (Tier 3 — UI/TTY only).
    #[serde(rename = "schema.purge_table")]
    SchemaPurgeTable,
    /// Adds a column to a table.
    #[serde(rename = "schema.add_column")]
    SchemaAddColumn,
    /// Renames a column's display name.
    #[serde(rename = "schema.rename_column_display")]
    SchemaRenameColumnDisplay,
    /// Renames a column's `api_name`.
    #[serde(rename = "schema.rename_column_api")]
    SchemaRenameColumnApi,
    /// Updates a column's `TypeConfig`.
    #[serde(rename = "schema.update_column_config")]
    SchemaUpdateColumnConfig,
    /// Updates a column's validation constraints.
    #[serde(rename = "schema.update_column_constraints")]
    SchemaUpdateColumnConstraints,
    /// Changes a column's semantic `FieldType` via atomic rebuild.
    #[serde(rename = "schema.change_column_type")]
    SchemaChangeColumnType,
    /// Reorders columns on a table.
    #[serde(rename = "schema.reorder_columns")]
    SchemaReorderColumns,
    /// Soft-archives a column.
    #[serde(rename = "schema.archive_column")]
    SchemaArchiveColumn,
    /// Restores an archived column.
    #[serde(rename = "schema.restore_column")]
    SchemaRestoreColumn,
    /// Permanently purges a column (Tier 3 — UI/TTY only).
    #[serde(rename = "schema.purge_column")]
    SchemaPurgeColumn,
    /// Creates a typed relation.
    #[serde(rename = "schema.create_relation")]
    SchemaCreateRelation,
    /// Updates a relation's `on_delete` policy.
    #[serde(rename = "schema.update_relation_on_delete")]
    SchemaUpdateRelationOnDelete,
    /// Soft-archives a relation.
    #[serde(rename = "schema.archive_relation")]
    SchemaArchiveRelation,
    /// Fetches a single record by ID.
    #[serde(rename = "record.get")]
    RecordGet,
    /// Executes a keyset-paginated `QuerySpec`.
    #[serde(rename = "record.query")]
    RecordQuery,
    /// Executes a grouped `AggregateSpec`.
    #[serde(rename = "record.aggregate")]
    RecordAggregate,
    /// Runs BM25 FTS5 global search (scope-filtered).
    #[serde(rename = "record.search")]
    RecordSearch,
    /// Executes a Find Mode request.
    #[serde(rename = "record.find_form")]
    RecordFindForm,
    /// Inserts a new record.
    #[serde(rename = "record.insert")]
    RecordInsert,
    /// Updates cells on an existing active record.
    #[serde(rename = "record.update")]
    RecordUpdate,
    /// Upserts a record matched deterministically by unique columns.
    #[serde(rename = "record.upsert")]
    RecordUpsert,
    /// Soft-deletes an active record (cascade-aware).
    #[serde(rename = "record.soft_delete")]
    RecordSoftDelete,
    /// Restores a soft-deleted record.
    #[serde(rename = "record.restore")]
    RecordRestore,
    /// Links two records in an M:N relation.
    #[serde(rename = "relation.link")]
    RelationLink,
    /// Unlinks two records in an M:N relation.
    #[serde(rename = "relation.unlink")]
    RelationUnlink,
    /// Lists linked target record IDs for an M:N relation.
    #[serde(rename = "relation.list_links")]
    RelationListLinks,
    /// Executes an atomic batch of composable record/link commands (supports `$ref`).
    #[serde(rename = "batch.execute")]
    BatchExecute,
    /// Lists open cell issues / quarantine entries.
    #[serde(rename = "issues.list")]
    IssuesList,
    /// Lists persisted views (optionally filtered by table).
    #[serde(rename = "view.list")]
    ViewList,
    /// Fetches one persisted view by ID or `api_name`.
    #[serde(rename = "view.get")]
    ViewGet,
    /// Creates or updates a persisted view (`SchemaOp::UpsertView`).
    #[serde(rename = "view.upsert")]
    ViewUpsert,
    /// Deletes a persisted view (`SchemaOp::DeleteView`).
    #[serde(rename = "view.delete")]
    ViewDelete,
    /// Lists persisted dashboards.
    #[serde(rename = "dashboard.list")]
    DashboardList,
    /// Fetches one persisted dashboard by ID or `api_name`.
    #[serde(rename = "dashboard.get")]
    DashboardGet,
    /// Renders a persisted dashboard to platform-agnostic `DashboardRenderIr`.
    #[serde(rename = "dashboard.render")]
    DashboardRender,
    /// Creates or updates a persisted dashboard (`SchemaOp::UpsertDashboard`).
    #[serde(rename = "dashboard.upsert")]
    DashboardUpsert,
    /// Deletes a persisted dashboard (`SchemaOp::DeleteDashboard`).
    #[serde(rename = "dashboard.delete")]
    DashboardDelete,
    /// Creates a persisted script (`SchemaOp::CreateScript`).
    #[serde(rename = "script.create")]
    ScriptCreate,
    /// Updates a persisted script (`SchemaOp::UpdateScript`).
    #[serde(rename = "script.update")]
    ScriptUpdate,
    /// Updates a script's trust state (Tier 3 — UI/TTY only).
    #[serde(rename = "script.set_trust")]
    ScriptSetTrust,
    /// Soft-archives a persisted script (`SchemaOp::ArchiveScript`).
    #[serde(rename = "script.archive")]
    ScriptArchive,
    /// Executes a trusted Stage-2 action script.
    #[serde(rename = "script.run")]
    ScriptRun,
    /// Creates or updates an import profile (`SchemaOp::UpsertImportProfile`).
    #[serde(rename = "import.profile_upsert")]
    ImportProfileUpsert,
    /// Deletes an import profile (`SchemaOp::DeleteImportProfile`).
    #[serde(rename = "import.profile_delete")]
    ImportProfileDelete,
    /// Reads blob metadata by BLAKE3 hash.
    #[serde(rename = "blob.meta")]
    BlobMeta,
    /// Garbage-collects unreferenced blobs (Tier 3).
    #[serde(rename = "blob.gc")]
    BlobGc,
    /// Returns Undo/Redo stack status.
    #[serde(rename = "history.status")]
    HistoryStatus,
    /// Lists recent `_skra_undo_log` transactions.
    #[serde(rename = "history.list")]
    HistoryList,
    /// Reverts the latest global undo transaction (Tier 3 for external callers).
    #[serde(rename = "history.undo")]
    HistoryUndo,
    /// Re-applies the next global redo transaction (Tier 3 for external callers).
    #[serde(rename = "history.redo")]
    HistoryRedo,
    /// Reverts a specific transaction owned by the requesting caller.
    #[serde(rename = "history.undo_own_tx")]
    HistoryUndoOwnTx,
    /// Lists recent device-local `_skra_audit_log` entries.
    #[serde(rename = "audit.list")]
    AuditList,
    /// Runs full database integrity verification (`skra verify`).
    #[serde(rename = "maintenance.verify")]
    MaintenanceVerify,
    /// Runs `PRAGMA wal_checkpoint(TRUNCATE)`.
    #[serde(rename = "maintenance.wal_checkpoint")]
    MaintenanceWalCheckpoint,
    /// Polls monotonic change-feed events strictly after a revision cursor.
    #[serde(rename = "changes.since")]
    ChangesSince,
    /// Shared Command Palette fuzzy + frecency + FTS5 search.
    #[serde(rename = "palette.search")]
    PaletteSearch,
    /// Reserved M8 namespace: list Typst report templates.
    #[serde(rename = "report.list")]
    ReportList,
}

/// Exhaustively maps any [`SchemaOp`] variant to its canonical [`ActionId`] (no wildcard!).
#[must_use]
pub const fn schema_op_action_id(op: &SchemaOp) -> ActionId {
    match op {
        SchemaOp::CreateTable { .. } => ActionId::SchemaCreateTable,
        SchemaOp::RenameTableDisplay { .. } => ActionId::SchemaRenameTableDisplay,
        SchemaOp::RenameTableApi { .. } => ActionId::SchemaRenameTableApi,
        SchemaOp::ArchiveTable { .. } => ActionId::SchemaArchiveTable,
        SchemaOp::RestoreTable { .. } => ActionId::SchemaRestoreTable,
        SchemaOp::PurgeTable { .. } => ActionId::SchemaPurgeTable,
        SchemaOp::AddColumn { .. } => ActionId::SchemaAddColumn,
        SchemaOp::RenameColumnDisplay { .. } => ActionId::SchemaRenameColumnDisplay,
        SchemaOp::RenameColumnApi { .. } => ActionId::SchemaRenameColumnApi,
        SchemaOp::UpdateColumnConfig { .. } => ActionId::SchemaUpdateColumnConfig,
        SchemaOp::UpdateColumnConstraints { .. } => ActionId::SchemaUpdateColumnConstraints,
        SchemaOp::ChangeColumnType { .. } => ActionId::SchemaChangeColumnType,
        SchemaOp::ReorderColumns { .. } => ActionId::SchemaReorderColumns,
        SchemaOp::ArchiveColumn { .. } => ActionId::SchemaArchiveColumn,
        SchemaOp::RestoreColumn { .. } => ActionId::SchemaRestoreColumn,
        SchemaOp::PurgeColumn { .. } => ActionId::SchemaPurgeColumn,
        SchemaOp::CreateRelation { .. } => ActionId::SchemaCreateRelation,
        SchemaOp::UpdateRelationOnDelete { .. } => ActionId::SchemaUpdateRelationOnDelete,
        SchemaOp::ArchiveRelation { .. } => ActionId::SchemaArchiveRelation,
        SchemaOp::CreateScript { .. } => ActionId::ScriptCreate,
        SchemaOp::UpdateScript { .. } => ActionId::ScriptUpdate,
        SchemaOp::SetScriptTrust { .. } => ActionId::ScriptSetTrust,
        SchemaOp::ArchiveScript { .. } => ActionId::ScriptArchive,
        SchemaOp::UpsertView { .. } => ActionId::ViewUpsert,
        SchemaOp::DeleteView { .. } => ActionId::ViewDelete,
        SchemaOp::UpsertDashboard { .. } => ActionId::DashboardUpsert,
        SchemaOp::DeleteDashboard { .. } => ActionId::DashboardDelete,
        SchemaOp::UpsertImportProfile { .. } => ActionId::ImportProfileUpsert,
        SchemaOp::DeleteImportProfile { .. } => ActionId::ImportProfileDelete,
    }
}

/// Exhaustively maps any [`Command`] variant to its canonical [`ActionId`] (no wildcard!).
#[must_use]
pub const fn command_action_id(cmd: &Command) -> ActionId {
    match cmd {
        Command::Schema(op) => schema_op_action_id(op),
        Command::InsertRecord { .. } => ActionId::RecordInsert,
        Command::UpdateRecord { .. } => ActionId::RecordUpdate,
        Command::SoftDeleteRecord { .. } => ActionId::RecordSoftDelete,
        Command::RestoreRecord { .. } => ActionId::RecordRestore,
        Command::LinkRecords { .. } => ActionId::RelationLink,
        Command::UnlinkRecords { .. } => ActionId::RelationUnlink,
        Command::Undo => ActionId::HistoryUndo,
        Command::Redo => ActionId::HistoryRedo,
    }
}

impl ActionId {
    /// Complete ordered list of every action in the Skra Action Bus.
    pub const ALL: &'static [Self] = &[
        Self::SystemCapabilities,
        Self::DbInfo,
        Self::DbStats,
        Self::DbMigrations,
        Self::SchemaCatalog,
        Self::SchemaDts,
        Self::SchemaDump,
        Self::SchemaJsonSchema,
        Self::SchemaPreview,
        Self::SchemaCreateTable,
        Self::SchemaRenameTableDisplay,
        Self::SchemaRenameTableApi,
        Self::SchemaArchiveTable,
        Self::SchemaRestoreTable,
        Self::SchemaPurgeTable,
        Self::SchemaAddColumn,
        Self::SchemaRenameColumnDisplay,
        Self::SchemaRenameColumnApi,
        Self::SchemaUpdateColumnConfig,
        Self::SchemaUpdateColumnConstraints,
        Self::SchemaChangeColumnType,
        Self::SchemaReorderColumns,
        Self::SchemaArchiveColumn,
        Self::SchemaRestoreColumn,
        Self::SchemaPurgeColumn,
        Self::SchemaCreateRelation,
        Self::SchemaUpdateRelationOnDelete,
        Self::SchemaArchiveRelation,
        Self::RecordGet,
        Self::RecordQuery,
        Self::RecordAggregate,
        Self::RecordSearch,
        Self::RecordFindForm,
        Self::RecordInsert,
        Self::RecordUpdate,
        Self::RecordUpsert,
        Self::RecordSoftDelete,
        Self::RecordRestore,
        Self::RelationLink,
        Self::RelationUnlink,
        Self::RelationListLinks,
        Self::BatchExecute,
        Self::IssuesList,
        Self::ViewList,
        Self::ViewGet,
        Self::ViewUpsert,
        Self::ViewDelete,
        Self::DashboardList,
        Self::DashboardGet,
        Self::DashboardRender,
        Self::DashboardUpsert,
        Self::DashboardDelete,
        Self::ScriptCreate,
        Self::ScriptUpdate,
        Self::ScriptSetTrust,
        Self::ScriptArchive,
        Self::ScriptRun,
        Self::ImportProfileUpsert,
        Self::ImportProfileDelete,
        Self::BlobMeta,
        Self::BlobGc,
        Self::HistoryStatus,
        Self::HistoryList,
        Self::HistoryUndo,
        Self::HistoryRedo,
        Self::HistoryUndoOwnTx,
        Self::AuditList,
        Self::MaintenanceVerify,
        Self::MaintenanceWalCheckpoint,
        Self::ChangesSince,
        Self::PaletteSearch,
        Self::ReportList,
    ];

    /// Parses a dotted wire action identifier into an [`ActionId`].
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.meta().id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn action_registry_invariants_hold() {
        let mut ids = HashSet::new();
        let mut cli_paths = HashSet::new();
        let mut http_routes = HashSet::new();

        for &action in ActionId::ALL {
            let meta = action.meta();
            assert!(ids.insert(meta.id), "duplicate action id `{}`", meta.id);
            assert_eq!(ActionId::from_id(meta.id), Some(action));
            if let Some(cli) = meta.cli_path {
                assert!(cli_paths.insert(cli), "duplicate cli_path {cli:?}");
            }
            if let Some(route) = meta.http_route {
                assert!(http_routes.insert(route), "duplicate http_route {route:?}");
            }
            if matches!(meta.risk, RiskTier::HighImpact | RiskTier::Irreversible) {
                assert_ne!(
                    meta.mcp,
                    McpExposure::ReadOnlyDefault,
                    "high-risk action `{}` must never be exposed in read-only MCP default",
                    meta.id
                );
                assert_ne!(
                    meta.intent,
                    IntentExposure::Allowed,
                    "high-risk action `{}` must never be silently allowed via Android Intent",
                    meta.id
                );
            }
            if meta.risk == RiskTier::Irreversible {
                assert_eq!(
                    meta.mcp,
                    McpExposure::Hidden,
                    "Tier 3 irreversible action `{}` must be hidden from MCP",
                    meta.id
                );
                assert_eq!(
                    meta.intent,
                    IntentExposure::Forbidden,
                    "Tier 3 irreversible action `{}` must be forbidden via Android Intent",
                    meta.id
                );
            }
        }
    }
}
