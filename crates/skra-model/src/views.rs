//! Saved views, form layouts, conditional formatting, dashboards, 12-column responsive
//! widget grids, `select_by` widget linking, and vector chart specifications.
//!
//! All types are pure `Serialize`/`Deserialize` structures persisted in Engine Format v5
//! (`_skra_views`, `_skra_dashboards`) and consumed by `skra-render` and platform clients.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::{ColumnId, DashboardId, RelationId, ScriptId, TableId, ViewId};
use crate::names::{ApiName, DisplayName};
use crate::query::{
    AggregateClause, AggregateFunc, FilterExpr, FilterValue, GroupByClause, SortClause,
};

/// Layout presentation mode of a persisted table view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewKind {
    /// Virtualized compact list rows.
    List,
    /// Spreadsheet-like multi-column data grid.
    Grid,
    /// Structured record detail/entry form with sections, tabs, and subtables.
    Form,
    /// Board columns grouped by a `SingleSelect` or relation column.
    Kanban,
    /// Calendar layout plotted by start/end date columns.
    Calendar,
    /// Horizontal Gantt / timeline layout plotted by start/end date columns.
    Timeline,
    /// Card gallery layout with optional attachment cover image.
    Gallery,
    /// Grouped aggregate summary table.
    Summary,
}

impl ViewKind {
    /// Returns the canonical `snake_case` tag persisted in `_skra_views.view_kind`.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Grid => "grid",
            Self::Form => "form",
            Self::Kanban => "kanban",
            Self::Calendar => "calendar",
            Self::Timeline => "timeline",
            Self::Gallery => "gallery",
            Self::Summary => "summary",
        }
    }

    /// Parses a [`ViewKind`] from its persisted `snake_case` tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "list" => Some(Self::List),
            "grid" => Some(Self::Grid),
            "form" => Some(Self::Form),
            "kanban" => Some(Self::Kanban),
            "calendar" => Some(Self::Calendar),
            "timeline" => Some(Self::Timeline),
            "gallery" => Some(Self::Gallery),
            "summary" => Some(Self::Summary),
            _ => None,
        }
    }
}

/// Platform-agnostic Material 3 semantic color role used by conditional formatting, KPI cards,
/// and action buttons (never raw hardcoded hex values).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticTone {
    /// Neutral default surface tone.
    #[default]
    Surface,
    /// Material 3 primary accent tone.
    Primary,
    /// Material 3 secondary accent tone.
    Secondary,
    /// Material 3 tertiary accent tone.
    Tertiary,
    /// Positive / completed semantic status tone.
    Success,
    /// Caution / attention semantic status tone.
    Warning,
    /// Critical / destructive semantic status tone.
    Error,
}

/// Declarative rule highlighting a row or target cell when `filter` matches a record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConditionalFormatRule {
    /// Stable rule identifier within the view configuration.
    pub id: String,
    /// Predicate evaluated against the record to determine whether this rule applies.
    pub filter: FilterExpr,
    /// Optional target column (`None` applies to the entire row/card).
    #[serde(default)]
    pub target_column: Option<ColumnId>,
    /// Semantic M3 highlight tone applied when the rule matches.
    #[serde(default)]
    pub tone: SemanticTone,
    /// Whether matching text should be rendered in bold emphasis.
    #[serde(default)]
    pub bold: bool,
}

/// Content variant of an item placed inside a [`FormSection`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "item_type", rename_all = "snake_case")]
pub enum FormItemKind {
    /// Standard editable or read-only column field.
    Field {
        /// Target column on the view's table.
        column_id: ColumnId,
        /// Optional custom display label overriding the column's display name.
        #[serde(default)]
        label_override: Option<String>,
        /// Forces the field read-only in this form view.
        #[serde(default)]
        read_only: bool,
        /// Optional dynamic filter restricting candidate records in a relation dropdown.
        #[serde(default)]
        dropdown_filter: Option<FilterExpr>,
    },
    /// Embedded child/composition subtable (e.g., Invoice -> `InvoiceItems`).
    Subtable {
        /// Relation linking the current parent record to the embedded child table.
        relation_id: RelationId,
        /// Optional saved view used to render the embedded subtable.
        #[serde(default)]
        view_id: Option<ViewId>,
        /// Explicit subset/order of child columns to display.
        #[serde(default)]
        visible_columns: Vec<ColumnId>,
        /// Whether users may create new child rows inline inside the parent form.
        #[serde(default)]
        allow_inline_create: bool,
    },
    /// Action button executing a persisted Stage-2 script against the current record.
    ActionButton {
        /// Button label.
        label: String,
        /// Target script identifier in `_skra_scripts`.
        script_id: ScriptId,
        /// Semantic M3 tone for the button.
        #[serde(default)]
        tone: SemanticTone,
    },
    /// Static helper text or Markdown note inside the form.
    Note {
        /// Markdown content body.
        body: String,
    },
}

const fn default_full_span() -> u8 {
    12
}

const fn default_section_columns() -> u8 {
    1
}

/// Positioned item inside a [`FormSection`], supporting responsive spans and conditional visibility.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormFieldItem {
    /// Stable item identifier within the form layout.
    pub id: String,
    /// Responsive 12-column span within the parent section (`1..=12`, defaults to `12`).
    #[serde(default = "default_full_span")]
    pub col_span: u8,
    /// Optional predicate controlling whether this item is visible for the active record.
    #[serde(default)]
    pub visible_when: Option<FilterExpr>,
    /// Typed item payload (field, subtable, action button, or note).
    pub kind: FormItemKind,
}

/// Logical grouping of form items with optional tab assignment and responsive column count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormSection {
    /// Stable section identifier within the form layout.
    pub id: String,
    /// Section heading text.
    pub title: String,
    /// Optional tab name assigning this section to a tab in [`FormLayout::tabs`].
    #[serde(default)]
    pub tab_name: Option<String>,
    /// Maximum side-by-side columns on wide viewports (`1..=4`, defaults to `1`).
    #[serde(default = "default_section_columns")]
    pub columns: u8,
    /// Whether the section can be collapsed by the user.
    #[serde(default)]
    pub collapsible: bool,
    /// Optional predicate controlling whether the entire section is visible.
    #[serde(default)]
    pub visible_when: Option<FilterExpr>,
    /// Ordered list of items rendered inside this section.
    #[serde(default)]
    pub items: Vec<FormFieldItem>,
}

/// Structured form layout supporting tabbed navigation, responsive multi-column sections,
/// conditional visibility, embedded subtables, dynamic filtered dropdowns, and action buttons.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FormLayout {
    /// Ordered tab labels (empty indicates a single-page vertical form).
    #[serde(default)]
    pub tabs: Vec<String>,
    /// Ordered sections comprising the form.
    #[serde(default)]
    pub sections: Vec<FormSection>,
}

/// Serializable configuration payload stored in `_skra_views.config_json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ViewConfig {
    /// Optional saved filter AST applied to the view.
    #[serde(default)]
    pub filter: Option<FilterExpr>,
    /// Saved sort clauses applied to the view.
    #[serde(default)]
    pub sorts: Vec<SortClause>,
    /// Saved grouping clauses (used by grouped list/grid and summary views).
    #[serde(default)]
    pub group_by: Vec<GroupByClause>,
    /// Ordered list of visible columns (empty means default active table column order).
    #[serde(default)]
    pub visible_columns: Vec<ColumnId>,
    /// Columns pinned to the leading edge in grid views.
    #[serde(default)]
    pub pinned_columns: Vec<ColumnId>,
    /// Explicit display widths (in logical px/dp) keyed by column ID.
    #[serde(default)]
    pub column_widths: BTreeMap<ColumnId, u16>,
    /// Conditional formatting rules evaluated in order.
    #[serde(default)]
    pub conditional_formats: Vec<ConditionalFormatRule>,
    /// Structured form layout (used when `kind == ViewKind::Form`).
    #[serde(default)]
    pub form_layout: Option<FormLayout>,
    /// Grouping column for [`ViewKind::Kanban`] boards (`SingleSelect` or relation).
    #[serde(default)]
    pub kanban_group_column: Option<ColumnId>,
    /// Optional numeric column summarized in Kanban column headers.
    #[serde(default)]
    pub kanban_summary_column: Option<ColumnId>,
    /// Start date/datetime column for [`ViewKind::Calendar`] and [`ViewKind::Timeline`].
    #[serde(default)]
    pub calendar_start_column: Option<ColumnId>,
    /// Optional end date/datetime column for multi-day Calendar/Timeline spans.
    #[serde(default)]
    pub calendar_end_column: Option<ColumnId>,
    /// Attachment column used as card cover image in [`ViewKind::Gallery`].
    #[serde(default)]
    pub gallery_cover_column: Option<ColumnId>,
    /// Aggregate metrics displayed in [`ViewKind::Summary`] or table footers.
    #[serde(default)]
    pub summary_aggregates: Vec<AggregateClause>,
}

/// Persisted table view definition stored in `_skra_views`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewDef {
    /// Stable UUIDv7 view identifier.
    pub id: ViewId,
    /// Owning logical table identifier.
    pub table_id: TableId,
    /// Optional stable automation / CLI identifier unique per table (Engine v6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_name: Option<ApiName>,
    /// User-facing view label.
    pub name: DisplayName,
    /// Presentation kind (`list`, `grid`, `form`, `kanban`, `calendar`, `timeline`, `gallery`, `summary`).
    pub kind: ViewKind,
    /// View-specific query, column, formatting, and layout configuration.
    #[serde(default)]
    pub config: ViewConfig,
    /// Display ordering weight within the table's view switcher.
    #[serde(default)]
    pub sort_order: i64,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Last modification timestamp (UTC ms).
    pub updated_at: i64,
}

/// Responsive Material 3 viewport size class used for dashboard grid reflow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewportClass {
    /// Desktop / large tablet (`>= 840dp`, canonical 12-column grid).
    #[default]
    Expanded,
    /// Medium tablet / split-screen (`600..840dp`, 6-column grid).
    Medium,
    /// Compact phone (`< 600dp`, 2-column grid for KPI/small cards).
    Compact,
    /// Narrow single-column phone fallback (1-column stack).
    CompactSingle,
}

impl ViewportClass {
    /// Returns the number of grid columns available in this viewport class.
    #[must_use]
    pub const fn columns(self) -> u8 {
        match self {
            Self::Expanded => 12,
            Self::Medium => 6,
            Self::Compact => 2,
            Self::CompactSingle => 1,
        }
    }
}

/// Canonical 12-column dashboard grid rectangle (`x in 0..12`, `w >= 1`, `x + w <= 12`, `h >= 1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WidgetGridRect {
    /// 0-indexed column offset (`0..12`).
    pub x: u8,
    /// 0-indexed vertical grid row offset.
    pub y: u32,
    /// Width in grid columns (`1..=12`, with `x + w <= 12`).
    pub w: u8,
    /// Height in grid row units (`>= 1`).
    pub h: u16,
}

/// Supported pure-Rust vector chart kinds rendered by `skra-render`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartKind {
    /// Vertical bar chart.
    Bar,
    /// Horizontal bar chart.
    HorizontalBar,
    /// Stacked vertical bar chart across multiple series.
    StackedBar,
    /// Line chart across ordered categories or time buckets.
    Line,
    /// Filled area chart.
    Area,
    /// Ring/donut proportional chart.
    Donut,
    /// Full pie proportional chart.
    Pie,
    /// Two-variable X/Y scatter plot.
    Scatter,
    /// Minimal compact trend sparkline.
    Sparkline,
}

const fn default_true() -> bool {
    true
}

const fn default_widget_page_size() -> u16 {
    25
}

/// Declarative chart specification compiled to a `ChartScene` in `skra-render`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChartConfig {
    /// Visual chart type.
    pub kind: ChartKind,
    /// Source logical table.
    pub table_id: TableId,
    /// Optional pre-aggregation filter AST.
    #[serde(default)]
    pub filter: Option<FilterExpr>,
    /// Optional grouping/category axis column.
    #[serde(default)]
    pub category_column: Option<ColumnId>,
    /// Value columns plotted by the chart.
    #[serde(default)]
    pub value_columns: Vec<ColumnId>,
    /// Aggregation function applied per category/series bucket.
    pub aggregate: AggregateFunc,
    /// Optional series split column (for grouped/stacked/multi-line charts).
    #[serde(default)]
    pub series_column: Option<ColumnId>,
    /// Optional X-axis numeric column (for [`ChartKind::Scatter`]).
    #[serde(default)]
    pub x_column: Option<ColumnId>,
    /// Optional Y-axis numeric column (for [`ChartKind::Scatter`]).
    #[serde(default)]
    pub y_column: Option<ColumnId>,
    /// Optional explicit chart title.
    #[serde(default)]
    pub title: Option<String>,
    /// Whether to display the series legend.
    #[serde(default = "default_true")]
    pub show_legend: bool,
    /// Whether to display background axis gridlines.
    #[serde(default = "default_true")]
    pub show_grid: bool,
    /// Optional cap on plotted categories (top-N + "Other" bucket).
    #[serde(default)]
    pub max_categories: Option<u16>,
}

/// Action button placed inside a [`WidgetKind::ActionButtons`] dashboard widget.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardActionButton {
    /// Stable button identifier within the widget.
    pub id: String,
    /// User-facing button text.
    pub label: String,
    /// Target script identifier in `_skra_scripts`.
    pub script_id: ScriptId,
    /// Semantic M3 button tone.
    #[serde(default)]
    pub tone: SemanticTone,
}

/// Typed payload of a [`DashboardWidget`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "widget_type", rename_all = "snake_case")]
pub enum WidgetKind {
    /// Embedded saved table view window.
    View {
        /// Referenced saved view ID.
        view_id: ViewId,
        /// Owning table ID of the referenced view.
        table_id: TableId,
        /// Maximum records rendered per viewport page inside the widget.
        #[serde(default = "default_widget_page_size")]
        page_size: u16,
    },
    /// Single-value KPI metric tile.
    KpiCard {
        /// Source logical table.
        table_id: TableId,
        /// Optional pre-aggregation filter AST.
        #[serde(default)]
        filter: Option<FilterExpr>,
        /// Aggregate calculation producing the KPI value.
        aggregate: AggregateClause,
        /// Metric subtitle/label.
        label: String,
        /// Optional prefix (e.g., currency symbol).
        #[serde(default)]
        prefix: Option<String>,
        /// Optional suffix (e.g., `"%"`, `"h"`).
        #[serde(default)]
        suffix: Option<String>,
        /// Semantic M3 card highlight tone.
        #[serde(default)]
        tone: SemanticTone,
    },
    /// Pure-Rust vector chart widget.
    Chart {
        /// Chart configuration.
        config: ChartConfig,
    },
    /// Interactive dashboard filter control bound to a table column.
    FilterControl {
        /// Target logical table filtered by this control.
        target_table_id: TableId,
        /// Target column on `target_table_id`.
        column_id: ColumnId,
        /// Control label.
        label: String,
        /// Whether multiple filter values may be selected simultaneously.
        #[serde(default)]
        multi_select: bool,
    },
    /// Static Markdown note or documentation card.
    MarkdownNote {
        /// Optional note heading.
        #[serde(default)]
        title: Option<String>,
        /// Markdown body text.
        body: String,
    },
    /// Strip of script-backed action buttons.
    ActionButtons {
        /// Ordered action buttons.
        buttons: Vec<DashboardActionButton>,
    },
}

/// Interactive cross-widget selection link (`select_by`, inspired by Grist).
///
/// Selecting one or more records in `source_widget_id` dynamically filters `target_widget_id`
/// on `target_filter_column`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WidgetLink {
    /// Widget whose current selection drives the filter.
    pub source_widget_id: String,
    /// Downstream widget receiving the injected filter predicate.
    pub target_widget_id: String,
    /// Column on the target widget's table matched against the source selection.
    pub target_filter_column: ColumnId,
    /// Optional column on the source widget providing the link value (`None` uses selected `_id`).
    #[serde(default)]
    pub source_value_column: Option<ColumnId>,
}

/// Dashboard-wide filter bar control shared across matching widgets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlobalDashboardFilter {
    /// Stable filter identifier within the dashboard.
    pub id: String,
    /// User-facing filter label.
    pub label: String,
    /// Target table to which this filter applies.
    pub target_table_id: TableId,
    /// Target column on `target_table_id`.
    pub column_id: ColumnId,
    /// Optional initial filter value applied when opening the dashboard.
    #[serde(default)]
    pub default_value: Option<FilterValue>,
}

/// Single positioned widget inside a [`DashboardConfig`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DashboardWidget {
    /// Stable widget identifier unique within the dashboard.
    pub id: String,
    /// User-facing widget card title.
    pub title: String,
    /// Canonical 12-column grid placement rectangle.
    pub rect: WidgetGridRect,
    /// Typed widget payload.
    pub kind: WidgetKind,
}

/// Serializable configuration payload stored in `_skra_dashboards.config_json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DashboardConfig {
    /// Positioned widgets on the 12-column canvas.
    #[serde(default)]
    pub widgets: Vec<DashboardWidget>,
    /// Declarative `select_by` widget links.
    #[serde(default)]
    pub links: Vec<WidgetLink>,
    /// Dashboard-wide filter definitions.
    #[serde(default)]
    pub global_filters: Vec<GlobalDashboardFilter>,
}

/// Persisted dashboard definition stored in `_skra_dashboards`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashboardDef {
    /// Stable UUIDv7 dashboard identifier.
    pub id: DashboardId,
    /// Optional stable automation / CLI identifier unique per database (Engine v6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_name: Option<ApiName>,
    /// User-facing dashboard label.
    pub name: DisplayName,
    /// Optional dashboard description.
    #[serde(default)]
    pub description: String,
    /// Widgets, `select_by` links, and global filter definitions.
    #[serde(default)]
    pub config: DashboardConfig,
    /// Display ordering weight in the navigation sidebar.
    #[serde(default)]
    pub sort_order: i64,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Last modification timestamp (UTC ms).
    pub updated_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{CmpOp, ColumnRef, FilterValue, Predicate, SortDirection};

    #[test]
    fn view_kind_tag_roundtrip() {
        let all = [
            ViewKind::List,
            ViewKind::Grid,
            ViewKind::Form,
            ViewKind::Kanban,
            ViewKind::Calendar,
            ViewKind::Timeline,
            ViewKind::Gallery,
            ViewKind::Summary,
        ];
        for kind in all {
            assert_eq!(ViewKind::from_tag(kind.as_tag()), Some(kind));
        }
        assert_eq!(ViewKind::from_tag("unknown"), None);
    }

    #[test]
    fn viewport_class_columns() {
        assert_eq!(ViewportClass::Expanded.columns(), 12);
        assert_eq!(ViewportClass::Medium.columns(), 6);
        assert_eq!(ViewportClass::Compact.columns(), 2);
        assert_eq!(ViewportClass::CompactSingle.columns(), 1);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn view_def_serde_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let tid = TableId::new_v7();
        let cid = ColumnId::new_v7();
        let rel_id = RelationId::new_v7();
        let script_id = ScriptId::new_v7();
        let mut widths = BTreeMap::new();
        widths.insert(cid, 220);

        let view = ViewDef {
            id: ViewId::new_v7(),
            table_id: tid,
            api_name: Some(ApiName::new("invoice_form")?),
            name: DisplayName::new("Invoice Form")?,
            kind: ViewKind::Form,
            config: ViewConfig {
                filter: Some(FilterExpr::Predicate(Predicate::Compare {
                    column: ColumnRef::User(cid),
                    op: CmpOp::Gt,
                    value: FilterValue::Integer(0),
                })),
                sorts: vec![SortClause {
                    column: ColumnRef::User(cid),
                    direction: SortDirection::Desc,
                    nulls: crate::query::NullsOrder::Last,
                    case_insensitive: false,
                }],
                group_by: Vec::new(),
                visible_columns: vec![cid],
                pinned_columns: vec![cid],
                column_widths: widths,
                conditional_formats: vec![ConditionalFormatRule {
                    id: "cf-1".to_owned(),
                    filter: FilterExpr::Predicate(Predicate::Compare {
                        column: ColumnRef::User(cid),
                        op: CmpOp::Gte,
                        value: FilterValue::Integer(1000),
                    }),
                    target_column: Some(cid),
                    tone: SemanticTone::Success,
                    bold: true,
                }],
                form_layout: Some(FormLayout {
                    tabs: vec!["Details".to_owned(), "Items".to_owned()],
                    sections: vec![FormSection {
                        id: "sec-1".to_owned(),
                        title: "General".to_owned(),
                        tab_name: Some("Details".to_owned()),
                        columns: 2,
                        collapsible: true,
                        visible_when: None,
                        items: vec![
                            FormFieldItem {
                                id: "item-field".to_owned(),
                                col_span: 6,
                                visible_when: None,
                                kind: FormItemKind::Field {
                                    column_id: cid,
                                    label_override: Some("Amount".to_owned()),
                                    read_only: false,
                                    dropdown_filter: None,
                                },
                            },
                            FormFieldItem {
                                id: "item-sub".to_owned(),
                                col_span: 12,
                                visible_when: None,
                                kind: FormItemKind::Subtable {
                                    relation_id: rel_id,
                                    view_id: None,
                                    visible_columns: vec![cid],
                                    allow_inline_create: true,
                                },
                            },
                            FormFieldItem {
                                id: "item-btn".to_owned(),
                                col_span: 4,
                                visible_when: None,
                                kind: FormItemKind::ActionButton {
                                    label: "Approve".to_owned(),
                                    script_id,
                                    tone: SemanticTone::Primary,
                                },
                            },
                        ],
                    }],
                }),
                kanban_group_column: None,
                kanban_summary_column: None,
                calendar_start_column: None,
                calendar_end_column: None,
                gallery_cover_column: None,
                summary_aggregates: vec![AggregateClause {
                    alias: "total_rows".to_owned(),
                    func: AggregateFunc::CountRows,
                }],
            },
            sort_order: 10,
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_000_500,
        };

        let json = serde_json::to_string(&view)?;
        let decoded: ViewDef = serde_json::from_str(&json)?;
        assert_eq!(view, decoded);
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn dashboard_def_serde_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let tid = TableId::new_v7();
        let cid = ColumnId::new_v7();
        let vid = ViewId::new_v7();
        let sid = ScriptId::new_v7();

        let dash = DashboardDef {
            id: DashboardId::new_v7(),
            api_name: Some(ApiName::new("executive_overview")?),
            name: DisplayName::new("Executive Overview")?,
            description: "Revenue and pipeline".to_owned(),
            config: DashboardConfig {
                widgets: vec![
                    DashboardWidget {
                        id: "w-kpi".to_owned(),
                        title: "Total Deals".to_owned(),
                        rect: WidgetGridRect {
                            x: 0,
                            y: 0,
                            w: 4,
                            h: 2,
                        },
                        kind: WidgetKind::KpiCard {
                            table_id: tid,
                            filter: None,
                            aggregate: AggregateClause {
                                alias: "cnt".to_owned(),
                                func: AggregateFunc::CountRows,
                            },
                            label: "Active Deals".to_owned(),
                            prefix: None,
                            suffix: Some(" deals".to_owned()),
                            tone: SemanticTone::Primary,
                        },
                    },
                    DashboardWidget {
                        id: "w-chart".to_owned(),
                        title: "Revenue by Stage".to_owned(),
                        rect: WidgetGridRect {
                            x: 4,
                            y: 0,
                            w: 8,
                            h: 4,
                        },
                        kind: WidgetKind::Chart {
                            config: ChartConfig {
                                kind: ChartKind::Bar,
                                table_id: tid,
                                filter: None,
                                category_column: Some(cid),
                                value_columns: vec![cid],
                                aggregate: AggregateFunc::Sum(ColumnRef::User(cid)),
                                series_column: None,
                                x_column: None,
                                y_column: None,
                                title: Some("By Stage".to_owned()),
                                show_legend: true,
                                show_grid: true,
                                max_categories: Some(10),
                            },
                        },
                    },
                    DashboardWidget {
                        id: "w-view".to_owned(),
                        title: "Deals List".to_owned(),
                        rect: WidgetGridRect {
                            x: 0,
                            y: 4,
                            w: 12,
                            h: 6,
                        },
                        kind: WidgetKind::View {
                            view_id: vid,
                            table_id: tid,
                            page_size: 50,
                        },
                    },
                    DashboardWidget {
                        id: "w-actions".to_owned(),
                        title: "Quick Actions".to_owned(),
                        rect: WidgetGridRect {
                            x: 0,
                            y: 10,
                            w: 6,
                            h: 2,
                        },
                        kind: WidgetKind::ActionButtons {
                            buttons: vec![DashboardActionButton {
                                id: "btn-1".to_owned(),
                                label: "Sync Totals".to_owned(),
                                script_id: sid,
                                tone: SemanticTone::Secondary,
                            }],
                        },
                    },
                ],
                links: vec![WidgetLink {
                    source_widget_id: "w-chart".to_owned(),
                    target_widget_id: "w-view".to_owned(),
                    target_filter_column: cid,
                    source_value_column: Some(cid),
                }],
                global_filters: vec![GlobalDashboardFilter {
                    id: "gf-1".to_owned(),
                    label: "Status".to_owned(),
                    target_table_id: tid,
                    column_id: cid,
                    default_value: Some(FilterValue::Text("open".to_owned())),
                }],
            },
            sort_order: 1,
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_001_000,
        };

        let json = serde_json::to_string(&dash)?;
        let decoded: DashboardDef = serde_json::from_str(&json)?;
        assert_eq!(dash, decoded);
        Ok(())
    }
}
