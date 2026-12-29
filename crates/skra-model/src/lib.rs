//! Core domain types, identifiers, Hybrid Logical Clocks (HLC), exact decimals,
//! schema definitions, commands, Query IR, and structured i18n-ready validation errors for Skra.
//!
//! This crate is the innermost ring of the Skra workspace: it has zero UI, FFI,
//! or database-driver dependencies.

pub mod command;
pub mod decimal;
pub mod error;
pub mod ids;
pub mod names;
pub mod query;
pub mod schema;
pub mod value;

pub use command::{
    CellIssue, ColumnSpec, Command, CommandOutcome, ConflictKind, IssueKind, IssueSeverity,
    PreviewIssue, SchemaImpactReport, SchemaOp, SyncConflict, SyncOp, SyncOpKind, SyncShieldAlert,
    SyncStatusSummary,
};
pub use decimal::{Decimal, DecimalError, MAX_DECIMAL_SCALE};
pub use error::{ModelError, ValidationCode, ValidationIssue};
pub use ids::{
    BlobHash, ColumnId, ConflictId, DatabaseId, HlcError, HlcTimestamp, IssueId, MigrationId,
    NodeId, OpId, RecordId, RelationId, SchemaVersion, ScriptId, TableId, TxId,
};
pub use names::{ApiName, DisplayName};
pub use query::{
    AggregateClause, AggregateFunc, AggregateSortClause, AggregateSortTarget, AggregateSpec,
    AggregateValue, CmpOp, ColumnRef, CountMode, DateBucket, FilterExpr, FilterValue,
    FindFormRequest, FindFormRow, GroupByClause, Locale, MAX_PAGE_SIZE, NullsOrder, OpaqueCursor,
    PageDirection, PaginationSpec, Predicate, QueryContext, QuerySpec, RelationDirection,
    RelativeDateSpec, RollupAgg, RollupConfig, SortClause, SortDirection, SystemColumn,
};
pub use schema::{
    CatalogSnapshot, ColumnConstraints, ColumnDef, Enforcement, FieldType, FormulaConfig,
    FormulaDep, FormulaResultType, OnDeletePolicy, RelationDef, RelationKind, ScriptDef,
    ScriptKind, ScriptTrust, SelectOption, TableDef, TextSubtype, TriggerEvent, TypeConfig,
};
pub use value::{CellValue, IsoDate, Record, Weekday};
