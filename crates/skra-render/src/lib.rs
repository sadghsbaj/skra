//! Platform-agnostic Render-IR, locale-aware formatting, Find Mode compiler,
//! 12-column dashboard layout/reflow mathematics, and vector chart scene engine for Skra.
//!
//! Zero UI-framework or FFI dependencies; produces identical deterministic Render-IR
//! for native Android (Compose + Canvas) and Desktop clients.

#![forbid(unsafe_code)]

pub mod calc;
pub mod charts;
mod charts_draw;
mod charts_query;
mod charts_radial;
pub mod dashboard;
mod dashboard_links;
pub mod error;
pub mod find_form;
pub mod format;
mod format_eval;
pub mod layout;
pub mod svg;

pub use calc::{
    InlineCalcError, InlineCalcResult, MAX_INLINE_CALC_DEPTH, MAX_INLINE_CALC_INPUT_BYTES,
    MAX_INLINE_CALC_TOKENS, evaluate_inline_calc,
};
pub use charts::{
    ChartColorRole, ChartData, ChartDataPoint, ChartLegendItem, ChartPrimitive, ChartScene,
    ChartSeriesData, ChartTextRole, HitRegion, NiceScale, TextAnchor, build_chart_scene,
    compute_nice_ticks, query_chart_data, query_chart_data_with_options, scene_coords_are_finite,
};
pub use dashboard::{
    DashboardInteractionState, DashboardRenderIr, RenderEngine, RenderedColumnHeader, RenderedRow,
    RenderedWidget, RenderedWidgetContent,
};
pub use error::RenderError;
pub use find_form::{
    MAX_QUERY_INPUT_BYTES, compile_find_form, compile_find_form_with_catalog,
    compile_find_form_with_context,
};
pub use format::{
    CellAlignment, ConditionalCellStyle, FormattedBadge, FormattedCell,
    evaluate_conditional_formats, evaluate_filter_in_memory, format_aggregate_value,
    format_boolean, format_cell_value, format_currency, format_date, format_datetime_utc,
    format_decimal, format_duration, format_float, format_integer, format_percent,
};
pub use layout::{
    CANONICAL_GRID_COLUMNS, GridLayoutResult, MAX_GRID_Y, PlacedWidget, normalize_and_compact,
    preview_widget_move, preview_widget_resize, rects_overlap, reflow_for_viewport,
};
pub use svg::{ChartThemePalette, render_chart_to_svg};
