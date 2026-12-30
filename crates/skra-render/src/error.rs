//! Typed errors returned by `skra-render` layout, formatting, Find Mode, chart,
//! and dashboard evaluation operations.

use skra_model::{ColumnId, DashboardId, ModelError, TableId, ViewId};
use skra_query::QueryError;
use thiserror::Error;

/// Error type for all `skra-render` operations.
#[derive(Debug, Error)]
pub enum RenderError {
    /// Underlying query compilation or execution failure.
    #[error("query error: {0}")]
    Query(#[from] QueryError),
    /// Underlying domain model validation error.
    #[error("model error: {0}")]
    Model(#[from] ModelError),
    /// Referenced logical table does not exist or is archived.
    #[error("table not found: {0}")]
    TableNotFound(TableId),
    /// Referenced column does not exist or is archived on the table.
    #[error("column {column_id} not found on table {table_id}")]
    ColumnNotFound {
        /// Owning table identifier.
        table_id: TableId,
        /// Missing column identifier.
        column_id: ColumnId,
    },
    /// Referenced saved view does not exist.
    #[error("view not found: {0}")]
    ViewNotFound(ViewId),
    /// Referenced saved dashboard does not exist.
    #[error("dashboard not found: {0}")]
    DashboardNotFound(DashboardId),
    /// Referenced dashboard widget ID does not exist in the dashboard layout.
    #[error("widget not found: {0}")]
    WidgetNotFound(String),
    /// Invalid grid dimensions, canvas dimensions, or layout geometry.
    #[error("invalid layout geometry: {detail}")]
    InvalidGeometry {
        /// Human-readable technical detail.
        detail: String,
    },
    /// Invalid or incomplete chart specification.
    #[error("invalid chart configuration: {detail}")]
    InvalidChartConfig {
        /// Human-readable technical detail.
        detail: String,
    },
    /// Failed to parse a FileMaker-style Find Mode field criterion.
    #[error("invalid find criterion `{raw}` on column {column_id}: {detail}")]
    FindFormParseError {
        /// Target column identifier.
        column_id: ColumnId,
        /// Raw user input criterion.
        raw: String,
        /// Parse diagnostic detail.
        detail: String,
    },
}
