//! Strictly typed, fail-closed (`#[serde(deny_unknown_fields)]`) action payload DTOs
//! supporting dual `api_name` / UUIDv7 addressing and atomic `$ref` batching.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use skra_model::{
    AggregateSpec, BlobHash, CellValue, ColumnId, DashboardId, FindFormRequest, QuerySpec,
    RecordId, RelationId, ScriptId, TableId, TxId, ViewId, ViewportClass,
};
use skra_render::DashboardInteractionState;

use crate::resolver::EntityRef;

/// Empty payload for parameterless actions (`system.capabilities`, `db.info`, `db.stats`, etc.).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyPayload {}

/// Payload targeting a single table by `api_name` or UUIDv7.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TableRefPayload {
    /// Target table (`api_name` or UUIDv7).
    pub table: EntityRef<TableId>,
}

/// Payload for `record.get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordGetPayload {
    /// Target table (`api_name` or UUIDv7).
    pub table: EntityRef<TableId>,
    /// Target record UUIDv7.
    pub record_id: RecordId,
    /// Include soft-deleted records (`false` by default).
    #[serde(default)]
    pub include_deleted: bool,
}

/// Payload for `record.query`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordQueryPayload {
    /// Complete query IR.
    pub spec: QuerySpec,
    /// Optional query timeout in ms (`0` = default 2,000 ms).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Payload for `record.aggregate`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAggregatePayload {
    /// Complete aggregate IR.
    pub spec: AggregateSpec,
    /// Optional query timeout in ms.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Payload for `record.search`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordSearchPayload {
    /// Full-text search phrase.
    pub query: String,
    /// Maximum hits to return (`1..=200`, default `25`).
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

const fn default_search_limit() -> usize {
    25
}

/// Payload for `record.find_form`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordFindFormPayload {
    /// Find Mode form request.
    pub request: FindFormRequest,
}

/// Payload for `record.insert`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordInsertPayload {
    /// Target table (`api_name` or UUIDv7).
    pub table: EntityRef<TableId>,
    /// Optional caller-assigned UUIDv7 primary key.
    #[serde(default)]
    pub record_id: Option<RecordId>,
    /// Cell values keyed by column `api_name` or UUIDv7.
    #[serde(default)]
    pub values: BTreeMap<String, CellValue>,
}

/// Payload for `record.update`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordUpdatePayload {
    /// Target table (`api_name` or UUIDv7).
    pub table: EntityRef<TableId>,
    /// Target active record UUIDv7.
    pub record_id: RecordId,
    /// Patched cell values keyed by column `api_name` or UUIDv7.
    pub patch: BTreeMap<String, CellValue>,
}

/// Payload for `record.upsert`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordUpsertPayload {
    /// Target table (`api_name` or UUIDv7).
    pub table: EntityRef<TableId>,
    /// Columns forming the deterministic match key (`api_name` or UUIDv7).
    pub match_columns: Vec<EntityRef<ColumnId>>,
    /// Values to insert or update (must include every column in `match_columns`).
    pub values: BTreeMap<String, CellValue>,
}

/// Payload for `record.soft_delete` and `record.restore`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordIdPayload {
    /// Target table (`api_name` or UUIDv7).
    pub table: EntityRef<TableId>,
    /// Target record UUIDv7.
    pub record_id: RecordId,
}

/// Payload for `relation.link`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationLinkPayload {
    /// Target relation (`api_name` or UUIDv7).
    pub relation: EntityRef<RelationId>,
    /// Optional disambiguating source table when addressing relation by `api_name`.
    #[serde(default)]
    pub source_table: Option<EntityRef<TableId>>,
    /// Source record UUIDv7.
    pub source_id: RecordId,
    /// Target record UUIDv7.
    pub target_id: RecordId,
    /// Optional manual ordering index.
    #[serde(default)]
    pub sort_order: i64,
}

/// Payload for `relation.unlink`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationUnlinkPayload {
    /// Target relation (`api_name` or UUIDv7).
    pub relation: EntityRef<RelationId>,
    /// Optional disambiguating source table.
    #[serde(default)]
    pub source_table: Option<EntityRef<TableId>>,
    /// Source record UUIDv7.
    pub source_id: RecordId,
    /// Target record UUIDv7.
    pub target_id: RecordId,
}

/// Payload for `relation.list_links`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationListLinksPayload {
    /// Target relation (`api_name` or UUIDv7).
    pub relation: EntityRef<RelationId>,
    /// Optional disambiguating source table.
    #[serde(default)]
    pub source_table: Option<EntityRef<TableId>>,
    /// Source record UUIDv7.
    pub source_id: RecordId,
}

/// Record ID wire value inside `batch.execute` supporting `"$ref:<step>.record_id"` forwarding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BatchRecordRef(pub String);

/// Single composable step inside `batch.execute`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum BatchStep {
    /// Insert a record (`values` may contain `{"type": "text", ...}` or `{"type": "relation", "value": "$ref:0.record_id"}` via `relation_refs`).
    #[serde(rename = "record.insert")]
    Insert {
        /// Target table (`api_name` or UUIDv7).
        table: EntityRef<TableId>,
        /// Optional caller-assigned record ID.
        #[serde(default)]
        record_id: Option<RecordId>,
        /// Typed cell values keyed by column `api_name` or UUIDv7.
        #[serde(default)]
        values: BTreeMap<String, CellValue>,
        /// Relation 1:N column values referencing a prior step (`"$ref:<idx>.record_id"`).
        #[serde(default)]
        relation_refs: BTreeMap<String, BatchRecordRef>,
    },
    /// Patch an active record.
    #[serde(rename = "record.update")]
    Update {
        /// Target table (`api_name` or UUIDv7).
        table: EntityRef<TableId>,
        /// Record UUIDv7 or `"$ref:<idx>.record_id"`.
        record_id: BatchRecordRef,
        /// Typed patched cell values.
        #[serde(default)]
        patch: BTreeMap<String, CellValue>,
        /// Relation 1:N column patches referencing a prior step.
        #[serde(default)]
        relation_refs: BTreeMap<String, BatchRecordRef>,
    },
    /// Soft-delete a record.
    #[serde(rename = "record.soft_delete")]
    SoftDelete {
        /// Target table.
        table: EntityRef<TableId>,
        /// Record UUIDv7 or `"$ref:<idx>.record_id"`.
        record_id: BatchRecordRef,
    },
    /// Restore a soft-deleted record.
    #[serde(rename = "record.restore")]
    Restore {
        /// Target table.
        table: EntityRef<TableId>,
        /// Record UUIDv7 or `"$ref:<idx>.record_id"`.
        record_id: BatchRecordRef,
    },
    /// Link two records in an M:N relation.
    #[serde(rename = "relation.link")]
    Link {
        /// Target relation (`api_name` or UUIDv7).
        relation: EntityRef<RelationId>,
        /// Optional source table.
        #[serde(default)]
        source_table: Option<EntityRef<TableId>>,
        /// Source record UUIDv7 or `"$ref:<idx>.record_id"`.
        source_id: BatchRecordRef,
        /// Target record UUIDv7 or `"$ref:<idx>.record_id"`.
        target_id: BatchRecordRef,
        /// Optional sort order.
        #[serde(default)]
        sort_order: i64,
    },
    /// Unlink two records in an M:N relation.
    #[serde(rename = "relation.unlink")]
    Unlink {
        /// Target relation (`api_name` or UUIDv7).
        relation: EntityRef<RelationId>,
        /// Optional source table.
        #[serde(default)]
        source_table: Option<EntityRef<TableId>>,
        /// Source record UUIDv7 or `"$ref:<idx>.record_id"`.
        source_id: BatchRecordRef,
        /// Target record UUIDv7 or `"$ref:<idx>.record_id"`.
        target_id: BatchRecordRef,
    },
}

/// Payload for `batch.execute`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchExecutePayload {
    /// Ordered list of composable record/link steps (max 1,000 steps).
    pub steps: Vec<BatchStep>,
}

/// Payload for `issues.list` and `view.list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionalTablePayload {
    /// Optional table filter (`api_name` or UUIDv7).
    #[serde(default)]
    pub table: Option<EntityRef<TableId>>,
}

/// Payload for `view.get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewGetPayload {
    /// Optional table scope when resolving `view` by `api_name`.
    #[serde(default)]
    pub table: Option<EntityRef<TableId>>,
    /// Target view (`api_name` or UUIDv7).
    pub view: EntityRef<ViewId>,
}

/// Payload for `dashboard.get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashboardGetPayload {
    /// Target dashboard (`api_name` or UUIDv7).
    pub dashboard: EntityRef<DashboardId>,
}

/// Payload for `dashboard.render`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashboardRenderPayload {
    /// Target dashboard (`api_name` or UUIDv7).
    pub dashboard: EntityRef<DashboardId>,
    /// Target viewport breakpoint class.
    #[serde(default)]
    pub viewport: ViewportClass,
    /// Optional dashboard interaction state (selections, global filters).
    #[serde(default)]
    pub state: DashboardInteractionState,
}

/// Payload for `script.run`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptRunPayload {
    /// Target script (`api_name` or UUIDv7).
    pub script: EntityRef<ScriptId>,
    /// JSON input argument passed to `input`.
    #[serde(default)]
    pub input: Value,
}

/// Payload for `blob.meta`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlobMetaPayload {
    /// 64-char hex BLAKE3 blob hash.
    pub hash: BlobHash,
}

/// Payload for `blob.gc`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlobGcPayload {
    /// Minimum unreferenced age in milliseconds (default: 0 for explicit GC).
    #[serde(default)]
    pub grace_period_ms: i64,
}

/// Payload for `history.list` and `audit.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitPayload {
    /// Maximum rows to return (`1..=500`, default `50`).
    #[serde(default = "default_list_limit")]
    pub limit: usize,
}

impl Default for LimitPayload {
    fn default() -> Self {
        Self {
            limit: default_list_limit(),
        }
    }
}

const fn default_list_limit() -> usize {
    50
}

/// Payload for `history.undo_own_tx`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UndoOwnTxPayload {
    /// Transaction ID previously returned in `CommandOutcome.tx_id`.
    pub tx_id: TxId,
}

/// Payload for `changes.since`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangesSincePayload {
    /// Exclusive monotonic sequence cursor (`0` to start from beginning).
    #[serde(default)]
    pub after_seq: u64,
    /// Optional table filters (`api_name` or UUIDv7).
    #[serde(default)]
    pub tables: Option<Vec<EntityRef<TableId>>>,
    /// Maximum events to return (`1..=500`, default `200`).
    #[serde(default = "default_changes_limit")]
    pub limit: usize,
}

impl Default for ChangesSincePayload {
    fn default() -> Self {
        Self {
            after_seq: 0,
            tables: None,
            limit: default_changes_limit(),
        }
    }
}

const fn default_changes_limit() -> usize {
    200
}
