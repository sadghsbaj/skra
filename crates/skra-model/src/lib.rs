//! Core domain types, identifiers, Hybrid Logical Clocks (HLC), exact decimals,
//! schema definitions, commands, and structured i18n-ready validation errors for Skra.
//!
//! This crate is the innermost ring of the Skra workspace: it has zero UI, FFI,
//! or database-driver dependencies.

pub mod command;
pub mod decimal;
pub mod error;
pub mod ids;
pub mod names;
pub mod schema;
pub mod value;

pub use command::{
    CellIssue, ColumnSpec, Command, CommandOutcome, IssueKind, IssueSeverity, PreviewIssue,
    SchemaImpactReport, SchemaOp, SyncOp, SyncOpKind,
};
pub use decimal::{Decimal, DecimalError, MAX_DECIMAL_SCALE};
pub use error::{ModelError, ValidationCode, ValidationIssue};
pub use ids::{
    BlobHash, ColumnId, ConflictId, DatabaseId, HlcError, HlcTimestamp, IssueId, MigrationId,
    NodeId, OpId, RecordId, RelationId, SchemaVersion, TableId, TxId,
};
pub use names::{ApiName, DisplayName};
pub use schema::{
    CatalogSnapshot, ColumnConstraints, ColumnDef, Enforcement, FieldType, OnDeletePolicy,
    RelationDef, RelationKind, SelectOption, TableDef, TextSubtype, TypeConfig,
};
pub use value::{CellValue, IsoDate};
