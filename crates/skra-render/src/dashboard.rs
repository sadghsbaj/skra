//! Coarse-grained Dashboard Render-IR evaluator (`RenderEngine`), resolving responsive
//! 12-column grid layout, global filters, cycle-safe topological `select_by` widget links,
//! KPI tiles, locale-formatted View viewports with conditional formatting, and Vector Charts
//! in a single deterministic pass.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use skra_model::{
    AggregateSpec, AggregateValue, CatalogSnapshot, CellValue, ColumnDef, ColumnId, ColumnRef,
    ConditionalFormatRule, CountMode, DashboardActionButton, DashboardDef, DashboardId,
    DashboardWidget, FieldType, FilterExpr, FilterValue, Locale, PageDirection, PaginationSpec,
    Predicate, QueryContext, QuerySpec, Record, RecordId, SemanticTone, TableId, ViewId, ViewKind,
    ViewportClass, WidgetGridRect, WidgetKind, WidgetLink,
};
use skra_query::{QueryCancelToken, QueryEngine, QueryError, QueryOptions};

use crate::charts::{ChartScene, build_chart_scene};
use crate::charts_query::query_chart_data_with_catalog;
use crate::dashboard_links::{
    build_widget_injected_filter, resolve_filter_control_values, resolve_link_dag,
};
use crate::error::RenderError;
use crate::format::{
    ConditionalCellStyle, FormattedBadge, FormattedCell, evaluate_conditional_formats,
    format_aggregate_value, format_cell_value,
};
use crate::layout::{GridLayoutResult, reflow_for_viewport};

/// Client interaction state injected into [`RenderEngine::render_dashboard`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DashboardInteractionState {
    /// Selected record IDs keyed by source `widget_id` (for `select_by` widget linking).
    #[serde(default)]
    pub selected_records: BTreeMap<String, Vec<RecordId>>,
    /// Selected chart category filter values keyed by source `widget_id`.
    #[serde(default)]
    pub selected_categories: BTreeMap<String, Vec<FilterValue>>,
    /// Active single values for [`skra_model::GlobalDashboardFilter`]s or `FilterControl`
    /// widgets keyed by `filter.id` / `widget.id`.
    #[serde(default)]
    pub global_filter_values: BTreeMap<String, FilterValue>,
    /// Active multi-select filter values keyed by `FilterControl` `widget.id` or `filter.id`.
    #[serde(default)]
    pub multi_filter_values: BTreeMap<String, Vec<FilterValue>>,
}

/// Column header metadata included in [`RenderedWidgetContent::ViewViewport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedColumnHeader {
    /// Logical column identifier.
    pub column_id: ColumnId,
    /// Stable script/API identifier.
    pub api_name: String,
    /// User-facing display label.
    pub display_name: String,
    /// Semantic field type.
    pub field_type: FieldType,
    /// Optional configured width in logical dp/px.
    #[serde(default)]
    pub width: Option<u16>,
    /// Whether this column is pinned to the leading edge.
    pub pinned: bool,
}

/// Single formatted & conditionally styled row inside [`RenderedWidgetContent::ViewViewport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedRow {
    /// Primary record identifier.
    pub record_id: RecordId,
    /// Locale-formatted cell values keyed by [`ColumnId`].
    pub cells: BTreeMap<ColumnId, FormattedCell>,
    /// Per-cell conditional formatting styles keyed by [`ColumnId`].
    pub cell_styles: BTreeMap<ColumnId, ConditionalCellStyle>,
    /// Row-level conditional formatting style.
    pub row_style: ConditionalCellStyle,
}

/// Typed rendered payload of a single dashboard widget.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "content_type", rename_all = "snake_case")]
pub enum RenderedWidgetContent {
    /// Paginated, locale-formatted, conditionally styled table view viewport.
    ViewViewport {
        /// Referenced view ID.
        view_id: ViewId,
        /// Presentation kind (`list`, `grid`, `kanban`, etc.).
        view_kind: ViewKind,
        /// Owning table ID.
        table_id: TableId,
        /// Ordered projected column headers.
        columns: Vec<RenderedColumnHeader>,
        /// Formatted viewport rows.
        rows: Vec<RenderedRow>,
        /// Whether more rows follow this page.
        has_next: bool,
        /// Whether rows precede this page.
        has_prev: bool,
        /// Optional exact/capped row count.
        #[serde(default)]
        total_count: Option<u64>,
    },
    /// Evaluated single-value KPI card.
    Kpi {
        /// Metric label.
        label: String,
        /// Raw aggregate value.
        raw_value: AggregateValue,
        /// Locale-formatted value including configured prefix/suffix.
        formatted_value: String,
        /// Semantic Material 3 tone.
        tone: SemanticTone,
    },
    /// Pure-Rust vector chart scene.
    Chart(ChartScene),
    /// Interactive dashboard filter control metadata.
    FilterControl {
        /// Target logical table.
        target_table_id: TableId,
        /// Target column.
        column_id: ColumnId,
        /// Control display label.
        label: String,
        /// Multi-select capability flag.
        multi_select: bool,
        /// Currently active single filter value, if any.
        #[serde(default)]
        active_value: Option<FilterValue>,
        /// Currently active filter values (at most one element when `multi_select == false`).
        #[serde(default)]
        active_values: Vec<FilterValue>,
        /// Available select options (populated for `SingleSelect`/`MultiSelect` columns).
        #[serde(default)]
        options: Vec<FormattedBadge>,
    },
    /// Static Markdown note card.
    MarkdownNote {
        /// Optional note title.
        #[serde(default)]
        title: Option<String>,
        /// Markdown body text.
        body: String,
    },
    /// Strip of script-backed action buttons.
    ActionButtons {
        /// Configured action buttons.
        buttons: Vec<DashboardActionButton>,
    },
    /// Non-fatal per-widget error banner so one misconfigured widget never breaks the dashboard.
    ErrorBanner {
        /// Machine-readable error code for client localization.
        code: String,
        /// Technical diagnostic detail.
        message: String,
    },
}

/// Positioned, evaluated dashboard widget inside [`DashboardRenderIr`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RenderedWidget {
    /// Stable widget identifier.
    pub widget_id: String,
    /// Widget card title.
    pub title: String,
    /// Resolved viewport grid rectangle.
    pub rect: WidgetGridRect,
    /// Typed rendered payload.
    pub content: RenderedWidgetContent,
}

/// Coarse-grained Dashboard Render-IR returned in a single cross-boundary call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DashboardRenderIr {
    /// Persisted dashboard identifier.
    pub dashboard_id: DashboardId,
    /// Dashboard title.
    pub name: String,
    /// Active viewport class used for reflow.
    pub viewport: ViewportClass,
    /// Active formatting locale.
    pub locale: Locale,
    /// Resolved non-overlapping grid placements.
    pub layout: GridLayoutResult,
    /// Rendered widgets ordered by resolved grid placement.
    pub widgets: Vec<RenderedWidget>,
    /// Non-fatal warnings (e.g., detected `select_by` cycles or broken widget links).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// High-level Render-IR engine backed by a [`QueryEngine`].
pub struct RenderEngine<'a> {
    query_engine: &'a QueryEngine<'a>,
}

impl<'a> RenderEngine<'a> {
    /// Creates a new [`RenderEngine`] wrapping `query_engine`.
    #[must_use]
    pub const fn new(query_engine: &'a QueryEngine<'a>) -> Self {
        Self { query_engine }
    }

    /// Evaluates a complete [`DashboardDef`] into a deterministic [`DashboardRenderIr`] using
    /// default [`QueryOptions`].
    ///
    /// - Reflows the 12-column grid for `viewport`.
    /// - Applies active [`skra_model::GlobalDashboardFilter`]s and `FilterControl` widgets.
    /// - Propagates `select_by` [`WidgetLink`]s in cycle-safe topological order (recording a
    ///   warning and ignoring cyclic edges rather than looping).
    ///
    /// # Errors
    /// Returns [`RenderError`] on fatal catalog or SQLite query failures.
    pub fn render_dashboard(
        &self,
        dashboard: &DashboardDef,
        state: &DashboardInteractionState,
        viewport: ViewportClass,
        ctx: &QueryContext,
    ) -> Result<DashboardRenderIr, RenderError> {
        self.render_dashboard_with_options(
            dashboard,
            state,
            viewport,
            ctx,
            &QueryOptions::default(),
        )
    }

    /// Evaluates a complete [`DashboardDef`] into a deterministic [`DashboardRenderIr`] while
    /// threading shared cooperative cancellation and an aggregate wall-clock `timeout_ms`
    /// budget from `options` across every widget query.
    ///
    /// # Errors
    /// Returns [`RenderError::Query`] (`Cancelled` / `Timeout`) if cancelled or the aggregate
    /// timeout expires, or [`RenderError`] on fatal catalog failures.
    #[allow(clippy::too_many_lines)]
    pub fn render_dashboard_with_options(
        &self,
        dashboard: &DashboardDef,
        state: &DashboardInteractionState,
        viewport: ViewportClass,
        ctx: &QueryContext,
        options: &QueryOptions,
    ) -> Result<DashboardRenderIr, RenderError> {
        let render_start = Instant::now();
        let _ = remaining_query_options(options, render_start)?;

        let catalog = self.query_engine.catalog_snapshot()?;
        let mut warnings = Vec::new();

        // Deduplicate widget IDs deterministically (first occurrence wins) so placements,
        // rendered widgets, and DAG resolution stay strictly aligned.
        let mut seen_ids: BTreeSet<&str> = BTreeSet::new();
        let mut unique_widgets: Vec<DashboardWidget> =
            Vec::with_capacity(dashboard.config.widgets.len());
        for w in &dashboard.config.widgets {
            if seen_ids.insert(w.id.as_str()) {
                unique_widgets.push(w.clone());
            } else {
                warnings.push(format!("duplicate widget id `{}` ignored", w.id));
            }
        }

        let layout = reflow_for_viewport(&unique_widgets, viewport);

        let placement_map: BTreeMap<&str, WidgetGridRect> = layout
            .placements
            .iter()
            .map(|p| (p.widget_id.as_str(), p.rect))
            .collect();
        let widget_map: BTreeMap<&str, &DashboardWidget> =
            unique_widgets.iter().map(|w| (w.id.as_str(), w)).collect();

        let (topo_order, active_links) =
            resolve_link_dag(&unique_widgets, &dashboard.config.links, &mut warnings);

        // Cache fetched records from evaluated View widgets so downstream `source_value_column`
        // links can extract cell values without redundant roundtrips.
        let mut rendered_records: BTreeMap<String, Vec<Record>> = BTreeMap::new();
        let mut rendered_by_id: BTreeMap<String, RenderedWidget> = BTreeMap::new();

        for wid in topo_order {
            let widget_opts = remaining_query_options(options, render_start)?;

            let Some(&widget) = widget_map.get(wid.as_str()) else {
                continue;
            };
            let rect = placement_map
                .get(wid.as_str())
                .copied()
                .unwrap_or(widget.rect);

            let injected_filter = build_widget_injected_filter(
                &catalog,
                dashboard,
                &unique_widgets,
                widget,
                &active_links,
                state,
                &rendered_records,
                &mut warnings,
            );

            let content = self.render_single_widget(
                &catalog,
                widget,
                rect,
                injected_filter.as_ref(),
                &active_links,
                state,
                ctx,
                &widget_opts,
                &mut rendered_records,
            )?;

            rendered_by_id.insert(
                widget.id.clone(),
                RenderedWidget {
                    widget_id: widget.id.clone(),
                    title: widget.title.clone(),
                    rect,
                    content,
                },
            );
        }

        // Order output widgets to match resolved layout placements deterministically.
        let mut widgets = Vec::with_capacity(layout.placements.len());
        for p in &layout.placements {
            if let Some(rw) = rendered_by_id.remove(&p.widget_id) {
                widgets.push(rw);
            }
        }

        Ok(DashboardRenderIr {
            dashboard_id: dashboard.id,
            name: dashboard.name.as_str().to_owned(),
            viewport,
            locale: ctx.locale,
            layout,
            widgets,
            warnings,
        })
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn render_single_widget(
        &self,
        catalog: &CatalogSnapshot,
        widget: &DashboardWidget,
        rect: WidgetGridRect,
        injected_filter: Option<&FilterExpr>,
        active_links: &[WidgetLink],
        state: &DashboardInteractionState,
        ctx: &QueryContext,
        opts: &QueryOptions,
        rendered_records: &mut BTreeMap<String, Vec<Record>>,
    ) -> Result<RenderedWidgetContent, RenderError> {
        match &widget.kind {
            WidgetKind::View {
                view_id,
                table_id,
                page_size,
            } => self.render_view_widget(
                catalog,
                &widget.id,
                *view_id,
                *table_id,
                *page_size,
                injected_filter,
                active_links,
                ctx,
                opts,
                rendered_records,
            ),
            WidgetKind::KpiCard {
                table_id,
                filter,
                aggregate,
                label,
                prefix,
                suffix,
                tone,
            } => self.render_kpi_widget(
                catalog,
                *table_id,
                filter.as_ref(),
                injected_filter,
                aggregate,
                label,
                prefix.as_deref(),
                suffix.as_deref(),
                *tone,
                ctx,
                opts,
            ),
            WidgetKind::Chart { config } => {
                let width = (f64::from(rect.w) * 110.0).clamp(240.0, 1_200.0);
                let height = (f64::from(rect.h) * 84.0).clamp(160.0, 720.0);
                match query_chart_data_with_catalog(
                    self.query_engine,
                    catalog,
                    config,
                    injected_filter,
                    ctx,
                    opts,
                )
                .and_then(|data| build_chart_scene(config, &data, width, height, ctx.locale))
                {
                    Ok(scene) => Ok(RenderedWidgetContent::Chart(scene)),
                    Err(RenderError::Query(
                        err @ (QueryError::Cancelled | QueryError::Timeout { .. }),
                    )) => Err(RenderError::Query(err)),
                    Err(err) => Ok(RenderedWidgetContent::ErrorBanner {
                        code: "chart_render_error".to_owned(),
                        message: err.to_string(),
                    }),
                }
            }
            WidgetKind::FilterControl {
                target_table_id,
                column_id,
                label,
                multi_select,
            } => {
                let options = catalog
                    .columns
                    .iter()
                    .find(|c| {
                        c.table_id == *target_table_id
                            && c.id == *column_id
                            && c.archived_at.is_none()
                    })
                    .map(|col| {
                        col.type_config
                            .select_options
                            .iter()
                            .map(|o| FormattedBadge {
                                id: o.id.clone(),
                                label: o.label.clone(),
                                color_token: o.color_token.clone(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let active_values = resolve_filter_control_values(&widget.id, *multi_select, state);
                let active_value = active_values.first().cloned();
                Ok(RenderedWidgetContent::FilterControl {
                    target_table_id: *target_table_id,
                    column_id: *column_id,
                    label: label.clone(),
                    multi_select: *multi_select,
                    active_value,
                    active_values,
                    options,
                })
            }
            WidgetKind::MarkdownNote { title, body } => Ok(RenderedWidgetContent::MarkdownNote {
                title: title.clone(),
                body: body.clone(),
            }),
            WidgetKind::ActionButtons { buttons } => Ok(RenderedWidgetContent::ActionButtons {
                buttons: buttons.clone(),
            }),
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn render_view_widget(
        &self,
        catalog: &CatalogSnapshot,
        widget_id: &str,
        view_id: ViewId,
        table_id: TableId,
        page_size: u16,
        injected_filter: Option<&FilterExpr>,
        active_links: &[WidgetLink],
        ctx: &QueryContext,
        opts: &QueryOptions,
        rendered_records: &mut BTreeMap<String, Vec<Record>>,
    ) -> Result<RenderedWidgetContent, RenderError> {
        let Some(view) = catalog.views.iter().find(|v| v.id == view_id) else {
            return Ok(RenderedWidgetContent::ErrorBanner {
                code: "view_not_found".to_owned(),
                message: format!("saved view {view_id} not found"),
            });
        };

        let active_cols: Vec<ColumnDef> = catalog
            .columns
            .iter()
            .filter(|c| c.table_id == table_id && c.archived_at.is_none())
            .cloned()
            .collect();

        let projected_cols: Vec<&ColumnDef> = if view.config.visible_columns.is_empty() {
            let mut sorted: Vec<&ColumnDef> = active_cols.iter().collect();
            sorted.sort_by_key(|c| (c.sort_order, c.api_name.as_str()));
            sorted
        } else {
            view.config
                .visible_columns
                .iter()
                .filter_map(|cid| active_cols.iter().find(|c| c.id == *cid))
                .collect()
        };

        // Project only required columns when `visible_columns` is non-empty (plus any columns
        // needed by conditional format rules and outbound `select_by` `source_value_column`s).
        let query_columns = compute_required_view_columns(
            &active_cols,
            &view.config.visible_columns,
            &view.config.conditional_formats,
            widget_id,
            active_links,
        );

        let merged_filter = combine_filters(view.config.filter.as_ref(), injected_filter);
        let spec = QuerySpec {
            table_id,
            columns: query_columns,
            filter: merged_filter,
            sort: view.config.sorts.clone(),
            pagination: PaginationSpec {
                cursor: None,
                direction: PageDirection::Forward,
                limit: page_size.clamp(1, skra_model::MAX_PAGE_SIZE),
            },
            count_mode: CountMode::Exact,
            include_deleted: false,
            include_cell_issues: false,
        };

        let page = match self.query_engine.query_page(&spec, ctx, opts) {
            Ok(p) => p,
            Err(err @ (QueryError::Cancelled | QueryError::Timeout { .. })) => {
                return Err(RenderError::Query(err));
            }
            Err(err) => {
                return Ok(RenderedWidgetContent::ErrorBanner {
                    code: "view_query_error".to_owned(),
                    message: err.to_string(),
                });
            }
        };

        let headers: Vec<RenderedColumnHeader> = projected_cols
            .iter()
            .map(|c| RenderedColumnHeader {
                column_id: c.id,
                api_name: c.api_name.as_str().to_owned(),
                display_name: c.display_name.as_str().to_owned(),
                field_type: c.field_type,
                width: view.config.column_widths.get(&c.id).copied(),
                pinned: view.config.pinned_columns.contains(&c.id),
            })
            .collect();

        let mut rows = Vec::with_capacity(page.rows.len());
        let mut cached_recs = Vec::with_capacity(page.rows.len());
        for qrow in page.rows {
            let row_style = evaluate_conditional_formats(
                &qrow.record,
                &active_cols,
                &view.config.conditional_formats,
                None,
                ctx,
            );
            let mut cells = BTreeMap::new();
            let mut cell_styles = BTreeMap::new();
            for col in &projected_cols {
                let raw_cell = qrow.record.values.get(&col.id).unwrap_or(&CellValue::Null);
                let formatted =
                    format_cell_value(raw_cell, col.field_type, &col.type_config, ctx.locale);
                cells.insert(col.id, formatted);
                let style = evaluate_conditional_formats(
                    &qrow.record,
                    &active_cols,
                    &view.config.conditional_formats,
                    Some(col.id),
                    ctx,
                );
                if style != ConditionalCellStyle::default() {
                    cell_styles.insert(col.id, style);
                }
            }
            rows.push(RenderedRow {
                record_id: qrow.record.id,
                cells,
                cell_styles,
                row_style,
            });
            cached_recs.push(qrow.record);
        }

        rendered_records.insert(widget_id.to_owned(), cached_recs);

        Ok(RenderedWidgetContent::ViewViewport {
            view_id,
            view_kind: view.kind,
            table_id,
            columns: headers,
            rows,
            has_next: page.has_next,
            has_prev: page.has_prev,
            total_count: page.total_count.map(|c| c.count),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_kpi_widget(
        &self,
        catalog: &CatalogSnapshot,
        table_id: TableId,
        own_filter: Option<&FilterExpr>,
        injected_filter: Option<&FilterExpr>,
        aggregate: &skra_model::AggregateClause,
        label: &str,
        prefix: Option<&str>,
        suffix: Option<&str>,
        tone: SemanticTone,
        ctx: &QueryContext,
        opts: &QueryOptions,
    ) -> Result<RenderedWidgetContent, RenderError> {
        let spec = AggregateSpec {
            table_id,
            filter: combine_filters(own_filter, injected_filter),
            group_by: Vec::new(),
            aggregates: vec![aggregate.clone()],
            sort: Vec::new(),
            limit: None,
            include_deleted: false,
        };

        let result = match self.query_engine.query_aggregate(&spec, ctx, opts) {
            Ok(r) => r,
            Err(err @ (QueryError::Cancelled | QueryError::Timeout { .. })) => {
                return Err(RenderError::Query(err));
            }
            Err(err) => {
                return Ok(RenderedWidgetContent::ErrorBanner {
                    code: "kpi_query_error".to_owned(),
                    message: err.to_string(),
                });
            }
        };

        let raw_value = result
            .groups
            .first()
            .and_then(|g| g.values.get(&aggregate.alias))
            .cloned()
            .unwrap_or(AggregateValue::Null);

        let col_cfg = aggregate_target_column(&aggregate.func).and_then(|cid| {
            catalog
                .columns
                .iter()
                .find(|c| c.table_id == table_id && c.id == cid && c.archived_at.is_none())
                .map(|c| &c.type_config)
        });

        let core_fmt = format_aggregate_value(&raw_value, col_cfg, ctx.locale);
        let formatted_value = format!("{}{core_fmt}{}", prefix.unwrap_or(""), suffix.unwrap_or(""));

        Ok(RenderedWidgetContent::Kpi {
            label: label.to_owned(),
            raw_value,
            formatted_value,
            tone,
        })
    }
}

fn remaining_query_options(
    options: &QueryOptions,
    start: Instant,
) -> Result<QueryOptions, RenderError> {
    if options
        .cancel_token
        .as_ref()
        .is_some_and(QueryCancelToken::is_cancelled)
    {
        return Err(RenderError::Query(QueryError::Cancelled));
    }
    if options.timeout_ms == 0 {
        return Ok(options.clone());
    }
    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let remaining = options.timeout_ms.saturating_sub(elapsed_ms);
    if remaining == 0 {
        return Err(RenderError::Query(QueryError::Timeout {
            timeout_ms: options.timeout_ms,
        }));
    }
    Ok(QueryOptions {
        timeout_ms: remaining,
        cancel_token: options.cancel_token.clone(),
    })
}

fn compute_required_view_columns(
    active_cols: &[ColumnDef],
    visible_columns: &[ColumnId],
    conditional_formats: &[ConditionalFormatRule],
    widget_id: &str,
    active_links: &[WidgetLink],
) -> Option<Vec<ColumnId>> {
    if visible_columns.is_empty() {
        return None;
    }

    let active_set: BTreeSet<ColumnId> = active_cols.iter().map(|c| c.id).collect();
    let mut required: Vec<ColumnId> = Vec::new();
    let mut seen: BTreeSet<ColumnId> = BTreeSet::new();

    let mut push_active = |cid: ColumnId| {
        if active_set.contains(&cid) && seen.insert(cid) {
            required.push(cid);
        }
    };

    for &cid in visible_columns {
        push_active(cid);
    }

    for rule in conditional_formats {
        if let Some(tcid) = rule.target_column {
            push_active(tcid);
        }
        let mut needs_all = false;
        let mut cf_cols = Vec::new();
        collect_filter_columns(&rule.filter, active_cols, &mut cf_cols, &mut needs_all);
        if needs_all {
            return None;
        }
        for cid in cf_cols {
            push_active(cid);
        }
    }

    for link in active_links {
        if link.source_widget_id == widget_id
            && let Some(src_col) = link.source_value_column
        {
            push_active(src_col);
        }
    }

    if required.is_empty() {
        None
    } else {
        Some(required)
    }
}

fn collect_filter_columns(
    expr: &FilterExpr,
    active_cols: &[ColumnDef],
    out: &mut Vec<ColumnId>,
    needs_all: &mut bool,
) {
    match expr {
        FilterExpr::And(items) | FilterExpr::Or(items) => {
            for item in items {
                collect_filter_columns(item, active_cols, out, needs_all);
            }
        }
        FilterExpr::Not(inner) => collect_filter_columns(inner, active_cols, out, needs_all),
        FilterExpr::Predicate(pred) => match pred {
            Predicate::IsNull { column }
            | Predicate::IsNotNull { column }
            | Predicate::IsEmpty { column }
            | Predicate::IsNotEmpty { column }
            | Predicate::Compare { column, .. }
            | Predicate::Between { column, .. }
            | Predicate::InValues { column, .. }
            | Predicate::RelativeDate { column, .. } => {
                if let ColumnRef::User(cid) = *column {
                    out.push(cid);
                }
            }
            Predicate::TextEq { column, .. }
            | Predicate::TextContains { column, .. }
            | Predicate::TextStartsWith { column, .. }
            | Predicate::TextEndsWith { column, .. }
            | Predicate::TextIn { column, .. }
            | Predicate::BoolIs { column, .. }
            | Predicate::SelectEq { column, .. }
            | Predicate::SelectIn { column, .. }
            | Predicate::MultiSelectHasAny { column, .. }
            | Predicate::MultiSelectHasAll { column, .. }
            | Predicate::MultiSelectExact { column, .. }
            | Predicate::HasAttachments { column }
            | Predicate::AttachmentCount { column, .. }
            | Predicate::AttachmentContainsBlob { column, .. }
            | Predicate::JsonPathExists { column, .. }
            | Predicate::JsonPathEq { column, .. } => out.push(*column),
            Predicate::RelationEq { relation_id, .. }
            | Predicate::RelationIn { relation_id, .. } => {
                for col in active_cols {
                    if col.type_config.relation_id == Some(*relation_id) {
                        out.push(col.id);
                    }
                }
            }
            Predicate::FullTextMatch { columns, .. } => match columns {
                Some(cols) if !cols.is_empty() => out.extend(cols.iter().copied()),
                _ => *needs_all = true,
            },
            Predicate::RelationHasAll { .. }
            | Predicate::RelationMatches { .. }
            | Predicate::HasIssue { .. } => {}
        },
    }
}

const fn aggregate_target_column(func: &skra_model::AggregateFunc) -> Option<ColumnId> {
    match func {
        skra_model::AggregateFunc::CountRows => None,
        skra_model::AggregateFunc::CountNonEmpty(c)
        | skra_model::AggregateFunc::EmptyCount(c)
        | skra_model::AggregateFunc::FilledPercent(c)
        | skra_model::AggregateFunc::Sum(c)
        | skra_model::AggregateFunc::Avg(c)
        | skra_model::AggregateFunc::Min(c)
        | skra_model::AggregateFunc::Max(c) => match c {
            ColumnRef::User(cid) => Some(*cid),
            ColumnRef::System(_) => None,
        },
    }
}

fn combine_filters(a: Option<&FilterExpr>, b: Option<&FilterExpr>) -> Option<FilterExpr> {
    match (a, b) {
        (None, None) => None,
        (Some(f), None) | (None, Some(f)) => Some(f.clone()),
        (Some(f1), Some(f2)) => Some(FilterExpr::And(vec![f1.clone(), f2.clone()])),
    }
}
