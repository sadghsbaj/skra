//! Regression tests for Audit 002 findings across `skra-render`:
//! `F-018` (duplicate widget IDs in dashboard), `F-021` (`FilterControl` single/multi,
//! `select_by` empty-extraction fail-closed, `format_eval` parity), `F-026` (dashboard
//! cancellation & column projection), `F-028` (`max_categories` for `Avg`/`Sum`/`Min`/`Max`
//! & `NULL` vs `""` distinct buckets), `F-029` (SCC cycle preservation `A <-> B -> C`,
//! Boolean `select_by`, incompatible `FilterValue` warning, `selected_categories`,
//! `source_value_column`, `ActionButtons`, `ErrorBanner`).

use std::collections::BTreeMap;

use serde_json::json;
use skra_model::{
    AggregateClause, AggregateFunc, ApiName, CellValue, ChartConfig, ChartKind, CmpOp,
    ColumnConstraints, ColumnDef, ColumnId, ColumnRef, ColumnSpec, Command, ConditionalFormatRule,
    DashboardActionButton, DashboardConfig, DashboardDef, DashboardId, DashboardWidget,
    DisplayName, FieldType, FilterExpr, FilterValue, Locale, Predicate, QueryContext, Record,
    RecordId, RelationDirection, RelationId, SchemaOp, ScriptId, SelectOption, SemanticTone,
    TableId, TypeConfig, ViewConfig, ViewDef, ViewId, ViewKind, ViewportClass, WidgetGridRect,
    WidgetKind, WidgetLink,
};
use skra_query::{QueryCancelToken, QueryEngine, QueryError, QueryOptions};
use skra_render::{
    DashboardInteractionState, RenderEngine, RenderError, RenderedWidgetContent,
    evaluate_conditional_formats, evaluate_filter_in_memory, query_chart_data,
};
use skra_storage::{CreateConfig, Database};
use tempfile::TempDir;

struct SalesFixture {
    _dir: TempDir,
    db: Database,
    table_id: TableId,
    c_region: ColumnId,
    c_active: ColumnId,
    c_score: ColumnId,
    view_id: ViewId,
    rec_north_active: RecordId,
    rec_south_inactive: RecordId,
    rec_null_region: RecordId,
}

#[allow(clippy::too_many_lines)]
fn build_sales_fixture() -> Result<SalesFixture, Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let db = Database::create(dir.path(), &CreateConfig::new("Audit002 Render"))?;

    let c_region = ColumnId::new_v7();
    let c_active = ColumnId::new_v7();
    let c_score = ColumnId::new_v7();
    let c_note = ColumnId::new_v7();

    let tbl = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: ApiName::new("deals")?,
        display_name: DisplayName::new("Deals")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_region),
                api_name: ApiName::new("region")?,
                display_name: DisplayName::new("Region")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_active),
                api_name: ApiName::new("active")?,
                display_name: DisplayName::new("Active")?,
                field_type: FieldType::Boolean,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_score),
                api_name: ApiName::new("score")?,
                display_name: DisplayName::new("Score")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_note),
                api_name: ApiName::new("note")?,
                display_name: DisplayName::new("Note")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let table_id = tbl.table_id.ok_or("missing table_id")?;

    let insert = |region: Option<&str>, active: bool, score: i64, note: &str| {
        let mut values = BTreeMap::new();
        values.insert(
            c_region,
            region.map_or(CellValue::Null, |s| CellValue::Text(s.to_owned())),
        );
        values.insert(c_active, CellValue::Boolean(active));
        values.insert(c_score, CellValue::Integer(score));
        values.insert(c_note, CellValue::Text(note.to_owned()));
        db.execute(Command::InsertRecord {
            table_id,
            record_id: None,
            values,
        })
    };

    let rec_north_active = insert(Some("North"), true, 100, "high")?
        .record_id
        .ok_or("missing north")?;
    let _ = insert(Some("East"), true, 80, "mid")?;
    let rec_south_inactive = insert(Some("South"), false, 40, "low")?
        .record_id
        .ok_or("missing south")?;
    let _ = insert(Some("West"), true, 20, "low")?;
    let rec_null_region = insert(None, false, 10, "missing")?
        .record_id
        .ok_or("missing null")?;
    let _ = insert(Some(""), true, 5, "empty_str")?;

    let view_id = ViewId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: view_id,
            table_id,
            api_name: None,
            name: DisplayName::new("Deals Projected")?,
            kind: ViewKind::Grid,
            config: ViewConfig {
                // Intentionally omit `c_note` and `c_active` from visible_columns to verify
                // F-026 column projection still fetches columns required by conditional formats
                // and outbound `source_value_column` links!
                visible_columns: vec![c_region, c_score],
                conditional_formats: vec![ConditionalFormatRule {
                    id: "cf-high-note".to_owned(),
                    filter: FilterExpr::Predicate(Predicate::TextEq {
                        column: c_note,
                        value: "high".to_owned(),
                        case_sensitive: false,
                    }),
                    target_column: None,
                    tone: SemanticTone::Success,
                    bold: true,
                }],
                ..ViewConfig::default()
            },
            sort_order: 0,
            created_at: 1,
            updated_at: 1,
        }),
    })))?;

    Ok(SalesFixture {
        _dir: dir,
        db,
        table_id,
        c_region,
        c_active,
        c_score,
        view_id,
        rec_north_active,
        rec_south_inactive,
        rec_null_region,
    })
}

fn count_rows_in_widget(ir: &skra_render::DashboardRenderIr, wid: &str) -> Result<usize, String> {
    let w = ir
        .widgets
        .iter()
        .find(|w| w.widget_id == wid)
        .ok_or_else(|| format!("missing widget {wid}"))?;
    match &w.content {
        RenderedWidgetContent::ViewViewport { rows, .. } => Ok(rows.len()),
        other => Err(format!("expected ViewViewport for {wid}, got {other:?}")),
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn f021_filter_control_single_and_multi_select_and_empty_extraction_fail_closed()
-> Result<(), Box<dyn std::error::Error>> {
    let f = build_sales_fixture()?;
    let qengine = QueryEngine::new(&f.db);
    let rengine = RenderEngine::new(&qengine);
    let ctx = QueryContext::new(0, "2026-12-30".parse()?, 0, Locale::En);

    let dashboard = DashboardDef {
        id: DashboardId::new_v7(),
        api_name: None,
        name: DisplayName::new("FilterControl & SelectBy")?,
        description: String::new(),
        config: DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "fc-region".to_owned(),
                    title: "Region Filter".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 1,
                    },
                    kind: WidgetKind::FilterControl {
                        target_table_id: f.table_id,
                        column_id: f.c_region,
                        label: "Region".to_owned(),
                        multi_select: true,
                    },
                },
                DashboardWidget {
                    id: "w-src".to_owned(),
                    title: "Source Deals".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 1,
                        w: 6,
                        h: 4,
                    },
                    kind: WidgetKind::View {
                        view_id: f.view_id,
                        table_id: f.table_id,
                        page_size: 20,
                    },
                },
                DashboardWidget {
                    id: "w-dst".to_owned(),
                    title: "Linked Deals".to_owned(),
                    rect: WidgetGridRect {
                        x: 6,
                        y: 1,
                        w: 6,
                        h: 4,
                    },
                    kind: WidgetKind::View {
                        view_id: f.view_id,
                        table_id: f.table_id,
                        page_size: 20,
                    },
                },
                DashboardWidget {
                    id: "w-actions".to_owned(),
                    title: "Actions".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 5,
                        w: 4,
                        h: 1,
                    },
                    kind: WidgetKind::ActionButtons {
                        buttons: vec![DashboardActionButton {
                            id: "btn-1".to_owned(),
                            label: "Approve".to_owned(),
                            script_id: ScriptId::new_v7(),
                            tone: SemanticTone::Primary,
                        }],
                    },
                },
                DashboardWidget {
                    id: "w-broken-view".to_owned(),
                    title: "Missing View".to_owned(),
                    rect: WidgetGridRect {
                        x: 4,
                        y: 5,
                        w: 4,
                        h: 1,
                    },
                    kind: WidgetKind::View {
                        view_id: ViewId::new_v7(),
                        table_id: f.table_id,
                        page_size: 10,
                    },
                },
            ],
            links: vec![WidgetLink {
                source_widget_id: "w-src".to_owned(),
                target_widget_id: "w-dst".to_owned(),
                target_filter_column: f.c_region,
                source_value_column: Some(f.c_region),
            }],
            global_filters: Vec::new(),
        },
        sort_order: 0,
        created_at: 1,
        updated_at: 1,
    };

    // 1. Single-value FilterControl via global_filter_values filters w-src to 1 row ("North")
    //    AND verifies F-026 projected conditional formatting on unprojected `c_note == "high"`.
    let mut state = DashboardInteractionState::default();
    state.global_filter_values.insert(
        "fc-region".to_owned(),
        FilterValue::Text("North".to_owned()),
    );
    let ir1 = rengine.render_dashboard(&dashboard, &state, ViewportClass::Expanded, &ctx)?;
    assert_eq!(count_rows_in_widget(&ir1, "w-src")?, 1);
    let w_src = ir1
        .widgets
        .iter()
        .find(|w| w.widget_id == "w-src")
        .ok_or("missing w-src")?;
    if let RenderedWidgetContent::ViewViewport { rows, .. } = &w_src.content {
        assert_eq!(rows[0].row_style.tone, SemanticTone::Success);
        assert!(rows[0].row_style.bold);
    }
    // Verify ActionButtons & ErrorBanner widgets rendered cleanly (F-029).
    assert!(ir1.widgets.iter().any(|w| {
        w.widget_id == "w-actions"
            && matches!(w.content, RenderedWidgetContent::ActionButtons { ref buttons } if buttons.len() == 1)
    }));
    assert!(ir1.widgets.iter().any(|w| {
        w.widget_id == "w-broken-view"
            && matches!(w.content, RenderedWidgetContent::ErrorBanner { ref code, .. } if code == "view_not_found")
    }));

    // 2. Multi-select FilterControl via multi_filter_values filters to 2 rows ("North", "East").
    let mut state_multi = DashboardInteractionState::default();
    state_multi.multi_filter_values.insert(
        "fc-region".to_owned(),
        vec![
            FilterValue::Text("North".to_owned()),
            FilterValue::Text("East".to_owned()),
        ],
    );
    let ir_multi =
        rengine.render_dashboard(&dashboard, &state_multi, ViewportClass::Expanded, &ctx)?;
    assert_eq!(count_rows_in_widget(&ir_multi, "w-src")?, 2);
    let fc_out = ir_multi
        .widgets
        .iter()
        .find(|w| w.widget_id == "fc-region")
        .ok_or("missing fc-region")?;
    assert!(matches!(
        fc_out.content,
        RenderedWidgetContent::FilterControl { ref active_values, .. } if active_values.len() == 2
    ));

    // 3. F-021 select_by empty-extraction leak: selecting a row with NULL `region` (or stale ID)
    //    must yield 0 rows in w-dst instead of leaking all 6 rows!
    let mut state_null = DashboardInteractionState::default();
    state_null
        .selected_records
        .insert("w-src".to_owned(), vec![f.rec_null_region]);
    let ir_null =
        rengine.render_dashboard(&dashboard, &state_null, ViewportClass::Expanded, &ctx)?;
    assert_eq!(count_rows_in_widget(&ir_null, "w-dst")?, 0);

    let mut state_stale = DashboardInteractionState::default();
    state_stale
        .selected_records
        .insert("w-src".to_owned(), vec![RecordId::new_v7()]);
    let ir_stale =
        rengine.render_dashboard(&dashboard, &state_stale, ViewportClass::Expanded, &ctx)?;
    assert_eq!(count_rows_in_widget(&ir_stale, "w-dst")?, 0);

    // 4. Positive `source_value_column` selection: selecting North yields 1 matching row in w-dst.
    let mut state_north = DashboardInteractionState::default();
    state_north
        .selected_records
        .insert("w-src".to_owned(), vec![f.rec_north_active]);
    let ir_north =
        rengine.render_dashboard(&dashboard, &state_north, ViewportClass::Expanded, &ctx)?;
    assert_eq!(count_rows_in_widget(&ir_north, "w-dst")?, 1);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn f029_scc_cycle_preserves_downstream_boolean_select_by_chart_categories_and_type_mismatch()
-> Result<(), Box<dyn std::error::Error>> {
    let f = build_sales_fixture()?;
    let qengine = QueryEngine::new(&f.db);
    let rengine = RenderEngine::new(&qengine);
    let ctx = QueryContext::new(0, "2026-12-30".parse()?, 0, Locale::En);

    // Graph: w-a <-> w-b -> w-c (cycle on {w-a, w-b}, valid downstream chain w-b -> w-c on Boolean!)
    // Plus w-chart -> w-from-chart via `selected_categories`, and duplicate widget ID check.
    let dashboard = DashboardDef {
        id: DashboardId::new_v7(),
        api_name: None,
        name: DisplayName::new("SCC + Boolean + Chart")?,
        description: String::new(),
        config: DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "w-a".to_owned(),
                    title: "A".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 3,
                    },
                    kind: WidgetKind::View {
                        view_id: f.view_id,
                        table_id: f.table_id,
                        page_size: 20,
                    },
                },
                DashboardWidget {
                    id: "w-b".to_owned(),
                    title: "B".to_owned(),
                    rect: WidgetGridRect {
                        x: 4,
                        y: 0,
                        w: 4,
                        h: 3,
                    },
                    kind: WidgetKind::View {
                        view_id: f.view_id,
                        table_id: f.table_id,
                        page_size: 20,
                    },
                },
                DashboardWidget {
                    id: "w-c".to_owned(),
                    title: "C".to_owned(),
                    rect: WidgetGridRect {
                        x: 8,
                        y: 0,
                        w: 4,
                        h: 3,
                    },
                    kind: WidgetKind::View {
                        view_id: f.view_id,
                        table_id: f.table_id,
                        page_size: 20,
                    },
                },
                DashboardWidget {
                    id: "w-chart".to_owned(),
                    title: "By Region".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 3,
                        w: 6,
                        h: 3,
                    },
                    kind: WidgetKind::Chart {
                        config: ChartConfig {
                            kind: ChartKind::Bar,
                            table_id: f.table_id,
                            filter: None,
                            category_column: Some(f.c_region),
                            value_columns: vec![f.c_score],
                            aggregate: AggregateFunc::Sum(ColumnRef::User(f.c_score)),
                            series_column: None,
                            x_column: None,
                            y_column: None,
                            title: Some("Scores".to_owned()),
                            show_legend: false,
                            show_grid: true,
                            max_categories: None,
                        },
                    },
                },
                DashboardWidget {
                    id: "w-from-chart".to_owned(),
                    title: "Filtered by Chart".to_owned(),
                    rect: WidgetGridRect {
                        x: 6,
                        y: 3,
                        w: 6,
                        h: 3,
                    },
                    kind: WidgetKind::View {
                        view_id: f.view_id,
                        table_id: f.table_id,
                        page_size: 20,
                    },
                },
                // Duplicate ID must be deduplicated cleanly with a warning, never causing false cycles.
                DashboardWidget {
                    id: "w-from-chart".to_owned(),
                    title: "Duplicate".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 6,
                        w: 6,
                        h: 2,
                    },
                    kind: WidgetKind::MarkdownNote {
                        title: None,
                        body: "dup".to_owned(),
                    },
                },
            ],
            links: vec![
                WidgetLink {
                    source_widget_id: "w-a".to_owned(),
                    target_widget_id: "w-b".to_owned(),
                    target_filter_column: f.c_region,
                    source_value_column: Some(f.c_region),
                },
                WidgetLink {
                    source_widget_id: "w-b".to_owned(),
                    target_widget_id: "w-a".to_owned(),
                    target_filter_column: f.c_region,
                    source_value_column: Some(f.c_region),
                },
                // Valid downstream edge exiting the cyclic SCC `{w-a, w-b}` onto Boolean column!
                WidgetLink {
                    source_widget_id: "w-b".to_owned(),
                    target_widget_id: "w-c".to_owned(),
                    target_filter_column: f.c_active,
                    source_value_column: Some(f.c_active),
                },
                // Chart category click-to-filter link
                WidgetLink {
                    source_widget_id: "w-chart".to_owned(),
                    target_widget_id: "w-from-chart".to_owned(),
                    target_filter_column: f.c_region,
                    source_value_column: None,
                },
            ],
            global_filters: Vec::new(),
        },
        sort_order: 0,
        created_at: 1,
        updated_at: 1,
    };

    // Select an inactive record in `w-b`: `w-b -> w-c` MUST still run despite `w-a <-> w-b` cycle!
    // There are 2 inactive records (`South` and `NULL` region).
    // Also click category `"East"` in `w-chart` -> `w-from-chart` gets 1 row!
    let mut state = DashboardInteractionState::default();
    state
        .selected_records
        .insert("w-b".to_owned(), vec![f.rec_south_inactive]);
    state.selected_categories.insert(
        "w-chart".to_owned(),
        vec![FilterValue::Text("East".to_owned())],
    );

    let ir = rengine.render_dashboard(&dashboard, &state, ViewportClass::Expanded, &ctx)?;
    assert_eq!(ir.layout.placements.len(), ir.widgets.len());
    assert_eq!(ir.widgets.len(), 5);
    assert!(
        ir.warnings.iter().any(|w| w.contains("cycle detected")
            && w.contains("w-a")
            && w.contains("w-b")
            && !w.contains("w-c")),
        "SCC warning should name only cyclic nodes w-a, w-b: {:?}",
        ir.warnings
    );
    assert!(
        ir.warnings
            .iter()
            .any(|w| w.contains("duplicate widget id `w-from-chart`")),
        "expected duplicate widget warning: {:?}",
        ir.warnings
    );
    assert_eq!(count_rows_in_widget(&ir, "w-c")?, 2);
    assert_eq!(count_rows_in_widget(&ir, "w-from-chart")?, 1);

    // Select both active (`true`) and inactive (`false`) in `w-b` -> `Or([BoolIs(true), BoolIs(false)])` -> all 6 rows!
    let mut state_both_bool = DashboardInteractionState::default();
    state_both_bool.selected_records.insert(
        "w-b".to_owned(),
        vec![f.rec_north_active, f.rec_south_inactive],
    );
    let ir_both =
        rengine.render_dashboard(&dashboard, &state_both_bool, ViewportClass::Expanded, &ctx)?;
    assert_eq!(count_rows_in_widget(&ir_both, "w-c")?, 6);

    // Incompatible FilterValue (Text on Integer column via global filter) emits warning instead of ErrorBanner!
    let mut dash_mismatch = dashboard.clone();
    dash_mismatch
        .config
        .global_filters
        .push(skra_model::GlobalDashboardFilter {
            id: "gf-score".to_owned(),
            label: "Score".to_owned(),
            target_table_id: f.table_id,
            column_id: f.c_score,
            default_value: None,
        });
    let mut state_bad = DashboardInteractionState::default();
    state_bad.global_filter_values.insert(
        "gf-score".to_owned(),
        FilterValue::Text("not-an-integer".to_owned()),
    );
    let ir_bad =
        rengine.render_dashboard(&dash_mismatch, &state_bad, ViewportClass::Expanded, &ctx)?;
    assert!(
        ir_bad
            .warnings
            .iter()
            .any(|w| w.contains("incompatible filter value")),
        "expected incompatible filter warning, got {:?}",
        ir_bad.warnings
    );
    assert_eq!(count_rows_in_widget(&ir_bad, "w-a")?, 6);

    // F-026: Pre-cancelled QueryCancelToken aborts render_dashboard_with_options cleanly!
    let cancel = QueryCancelToken::new();
    cancel.cancel();
    let opts = QueryOptions {
        timeout_ms: 2_000,
        cancel_token: Some(cancel),
    };
    let cancelled = rengine.render_dashboard_with_options(
        &dashboard,
        &DashboardInteractionState::default(),
        ViewportClass::Expanded,
        &ctx,
        &opts,
    );
    assert!(matches!(
        cancelled,
        Err(RenderError::Query(QueryError::Cancelled))
    ));
    Ok(())
}

#[test]
fn f028_max_categories_avg_min_max_sum_and_null_vs_empty_buckets()
-> Result<(), Box<dyn std::error::Error>> {
    let f = build_sales_fixture()?;
    let qengine = QueryEngine::new(&f.db);
    let ctx = QueryContext::new(0, "2026-12-30".parse()?, 0, Locale::En);

    // 1. Avg with max_categories=3 must sort descending and TRUNCATE without a bogus summed "Other" bucket!
    let cfg_avg = ChartConfig {
        kind: ChartKind::Bar,
        table_id: f.table_id,
        filter: None,
        category_column: Some(f.c_region),
        value_columns: vec![f.c_score],
        aggregate: AggregateFunc::Avg(ColumnRef::User(f.c_score)),
        series_column: None,
        x_column: None,
        y_column: None,
        title: None,
        show_legend: false,
        show_grid: true,
        max_categories: Some(3),
    };
    let avg_data = query_chart_data(&qengine, &cfg_avg, None, &ctx)?;
    assert_eq!(avg_data.categories.len(), 3);
    assert!(!avg_data.categories.iter().any(|c| c == "Other"));
    assert_eq!(avg_data.categories, vec!["North", "East", "South"]);

    // 2. Sum with max_categories=3 keeps top 2 (North=100, East=80) and folds tail into "Other" (40 + 20 + 10 + 5 = 75).
    let cfg_sum = ChartConfig {
        aggregate: AggregateFunc::Sum(ColumnRef::User(f.c_score)),
        ..cfg_avg.clone()
    };
    let sum_data = query_chart_data(&qengine, &cfg_sum, None, &ctx)?;
    assert_eq!(sum_data.categories, vec!["North", "East", "Other"]);
    let other_pt = sum_data.series[0].points.last().ok_or("missing Other")?;
    assert!((other_pt.value - 75.0).abs() < 1e-6);

    // 3. Min with max_categories=3 folds tail using min(20, 10, 5) = 5.
    let cfg_min = ChartConfig {
        aggregate: AggregateFunc::Min(ColumnRef::User(f.c_score)),
        ..cfg_avg.clone()
    };
    let min_data = query_chart_data(&qengine, &cfg_min, None, &ctx)?;
    let min_other = min_data.series[0].points.last().ok_or("missing Other")?;
    assert!((min_other.value - 5.0).abs() < 1e-6);

    // 4. NULL vs "" remain distinct buckets when grouped with series_column (never colliding on "(Empty)").
    let cfg_series = ChartConfig {
        kind: ChartKind::StackedBar,
        table_id: f.table_id,
        filter: None,
        category_column: Some(f.c_region),
        value_columns: vec![f.c_score],
        aggregate: AggregateFunc::Sum(ColumnRef::User(f.c_score)),
        series_column: Some(f.c_active),
        x_column: None,
        y_column: None,
        title: None,
        show_legend: true,
        show_grid: true,
        max_categories: None,
    };
    let series_data = query_chart_data(&qengine, &cfg_series, None, &ctx)?;
    // 6 distinct regions: "North", "East", "South", "West", NULL, ""
    assert_eq!(series_data.categories.len(), 6);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn f021_format_eval_parity_multiselect_float_i64_fts_diacritics_relation_and_jsonpath()
-> Result<(), Box<dyn std::error::Error>> {
    let tid = TableId::new_v7();
    let c_ms = ColumnId::new_v7();
    let c_flt = ColumnId::new_v7();
    let c_dt = ColumnId::new_v7();
    let c_txt = ColumnId::new_v7();
    let c_rel = ColumnId::new_v7();
    let c_json = ColumnId::new_v7();
    let rel_id = RelationId::new_v7();
    let target_rec = RecordId::new_v7();

    let mk_col = |id: ColumnId,
                  name: &str,
                  ft: FieldType,
                  cfg: TypeConfig|
     -> Result<ColumnDef, Box<dyn std::error::Error>> {
        Ok(ColumnDef {
            id,
            table_id: tid,
            physical_name: id.physical_name(),
            api_name: ApiName::new(name)?,
            display_name: DisplayName::new(name)?,
            field_type: ft,
            type_config: cfg,
            constraints: ColumnConstraints::default(),
            default_value: None,
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
            archived_at: None,
        })
    };

    let cols = vec![
        mk_col(
            c_ms,
            "tags",
            FieldType::MultiSelect,
            TypeConfig {
                select_options: vec![
                    SelectOption {
                        id: "a".to_owned(),
                        label: "Café".to_owned(),
                        color_token: None,
                    },
                    SelectOption {
                        id: "b".to_owned(),
                        label: "Büro".to_owned(),
                        color_token: None,
                    },
                ],
                ..TypeConfig::default()
            },
        )?,
        mk_col(c_flt, "metric", FieldType::Float, TypeConfig::default())?,
        mk_col(c_dt, "ts", FieldType::DateTime, TypeConfig::default())?,
        mk_col(c_txt, "owner", FieldType::Text, TypeConfig::default())?,
        mk_col(
            c_rel,
            "parent",
            FieldType::Relation1ToN,
            TypeConfig {
                relation_id: Some(rel_id),
                ..TypeConfig::default()
            },
        )?,
        mk_col(c_json, "meta", FieldType::Json, TypeConfig::default())?,
    ];

    let mut values = BTreeMap::new();
    values.insert(
        c_ms,
        CellValue::MultiSelect(vec!["b".to_owned(), "a".to_owned(), "a".to_owned()]),
    );
    values.insert(c_flt, CellValue::Float(9_007_199_254_740_992.0)); // 2^53
    values.insert(c_dt, CellValue::DateTime(1_700_000_000_000));
    values.insert(c_txt, CellValue::Text("Jürgen Müller".to_owned()));
    values.insert(c_rel, CellValue::Relation(target_rec));
    values.insert(
        c_json,
        CellValue::Json(json!({ "nested": { "items": [10, 20], "flag": true } })),
    );

    let rec = Record {
        id: RecordId::new_v7(),
        table_id: tid,
        created_at: 0,
        updated_at: 0,
        deleted_at: None,
        values,
    };
    let ctx = QueryContext::new(0, "2026-12-30".parse()?, 0, Locale::De);

    // 1. MultiSelectExact canonicalizes duplicate/unordered option IDs via BTreeSet
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::MultiSelectExact {
            column: c_ms,
            option_ids: vec!["a".to_owned(), "b".to_owned()],
        }),
        &rec,
        &cols,
        &ctx
    ));

    // 2. MultiSelectHasAll on empty option_ids returns true (matching skra-query)
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::MultiSelectHasAll {
            column: c_ms,
            option_ids: Vec::new(),
        }),
        &rec,
        &cols,
        &ctx
    ));

    // 3. Exact Float vs Integer comparison above 2^53: 2^53 < 2^53 + 1
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::Compare {
            column: ColumnRef::User(c_flt),
            op: CmpOp::Lt,
            value: FilterValue::Integer(9_007_199_254_740_993),
        }),
        &rec,
        &cols,
        &ctx
    ));
    assert!(!evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::Compare {
            column: ColumnRef::User(c_flt),
            op: CmpOp::Eq,
            value: FilterValue::Integer(9_007_199_254_740_993),
        }),
        &rec,
        &cols,
        &ctx
    ));

    // 4. DateTime vs Integer comparison
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::Compare {
            column: ColumnRef::User(c_dt),
            op: CmpOp::Eq,
            value: FilterValue::Integer(1_700_000_000_000),
        }),
        &rec,
        &cols,
        &ctx
    ));

    // 5. FullTextMatch: multi-token + diacritic folding + Some(vec![]) unscoped + MultiSelect + Json
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::FullTextMatch {
            query: "muller cafe".to_owned(),
            columns: Some(Vec::new()),
        }),
        &rec,
        &cols,
        &ctx
    ));
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::FullTextMatch {
            query: "buro nested".to_owned(),
            columns: None,
        }),
        &rec,
        &cols,
        &ctx
    ));

    // 6. 1:N Forward RelationEq & RelationIn directly in memory
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::RelationEq {
            relation_id: rel_id,
            direction: RelationDirection::Forward,
            target_id: target_rec,
        }),
        &rec,
        &cols,
        &ctx
    ));
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::RelationIn {
            relation_id: rel_id,
            direction: RelationDirection::Forward,
            target_ids: vec![RecordId::new_v7(), target_rec],
        }),
        &rec,
        &cols,
        &ctx
    ));

    // 7. JsonPathExists & JsonPathEq directly in memory
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::JsonPathExists {
            column: c_json,
            path: "$.nested.items[1]".to_owned(),
        }),
        &rec,
        &cols,
        &ctx
    ));
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::JsonPathEq {
            column: c_json,
            path: "$.nested.items[1]".to_owned(),
            value: json!(20),
        }),
        &rec,
        &cols,
        &ctx
    ));
    assert!(!evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::JsonPathEq {
            column: c_json,
            path: "$.nested.items[1]".to_owned(),
            value: json!(99),
        }),
        &rec,
        &cols,
        &ctx
    ));

    // 8. F-021 UTF-8 escape safety in quoted JSONPath keys (`\"\\ä\"`, `\"\\🚀\"`) — zero panic!
    let mut utf8_vals = BTreeMap::new();
    utf8_vals.insert(c_json, CellValue::Json(json!({ "ä": 1, "🚀": "launch" })));
    let utf8_rec = Record {
        id: RecordId::new_v7(),
        table_id: tid,
        created_at: 0,
        updated_at: 0,
        deleted_at: None,
        values: utf8_vals,
    };
    let umlaut_filter = FilterExpr::Predicate(Predicate::JsonPathEq {
        column: c_json,
        path: "$.\"\\ä\"".to_owned(),
        value: json!(1),
    });
    let emoji_filter = FilterExpr::Predicate(Predicate::JsonPathEq {
        column: c_json,
        path: "$.\"\\🚀\"".to_owned(),
        value: json!("launch"),
    });
    assert!(evaluate_filter_in_memory(
        &umlaut_filter,
        &utf8_rec,
        &cols,
        &ctx
    ));
    assert!(evaluate_filter_in_memory(
        &emoji_filter,
        &utf8_rec,
        &cols,
        &ctx
    ));
    assert!(evaluate_filter_in_memory(
        &FilterExpr::Predicate(Predicate::JsonPathExists {
            column: c_json,
            path: "$.\"\\🚀\"".to_owned(),
        }),
        &utf8_rec,
        &cols,
        &ctx
    ));
    let cf_rules = vec![
        ConditionalFormatRule {
            id: "cf-umlaut".to_owned(),
            filter: umlaut_filter,
            target_column: Some(c_json),
            tone: SemanticTone::Warning,
            bold: false,
        },
        ConditionalFormatRule {
            id: "cf-emoji".to_owned(),
            filter: emoji_filter,
            target_column: Some(c_json),
            tone: SemanticTone::Success,
            bold: true,
        },
    ];
    let utf8_style = evaluate_conditional_formats(&utf8_rec, &cols, &cf_rules, Some(c_json), &ctx);
    assert_eq!(utf8_style.tone, SemanticTone::Success);
    assert!(utf8_style.bold);

    // Sanity check KPI clause type compiles with our imports
    let _kpi = AggregateClause {
        alias: "cnt".to_owned(),
        func: AggregateFunc::CountRows,
    };
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn f018_f021_duplicate_filter_control_ignored_and_filter_control_state_parity()
-> Result<(), Box<dyn std::error::Error>> {
    let f = build_sales_fixture()?;
    let qengine = QueryEngine::new(&f.db);
    let rengine = RenderEngine::new(&qengine);
    let ctx = QueryContext::new(0, "2026-12-30".parse()?, 0, Locale::En);

    // 1. Duplicate widget ID: Widget 0 is MarkdownNote, Widget 1 is FilterControl.
    //    Widget 1 MUST be ignored and MUST NOT inject filters into downstream views!
    let dup_dashboard = DashboardDef {
        id: DashboardId::new_v7(),
        api_name: None,
        name: DisplayName::new("Duplicate FilterControl Guard")?,
        description: String::new(),
        config: DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "dup-id".to_owned(),
                    title: "Primary Note".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::MarkdownNote {
                        title: Some("Note".to_owned()),
                        body: "first wins".to_owned(),
                    },
                },
                DashboardWidget {
                    id: "dup-id".to_owned(),
                    title: "Shadow FilterControl".to_owned(),
                    rect: WidgetGridRect {
                        x: 4,
                        y: 0,
                        w: 4,
                        h: 1,
                    },
                    kind: WidgetKind::FilterControl {
                        target_table_id: f.table_id,
                        column_id: f.c_region,
                        label: "Region".to_owned(),
                        multi_select: false,
                    },
                },
                DashboardWidget {
                    id: "w-view".to_owned(),
                    title: "Deals".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 2,
                        w: 12,
                        h: 4,
                    },
                    kind: WidgetKind::View {
                        view_id: f.view_id,
                        table_id: f.table_id,
                        page_size: 20,
                    },
                },
            ],
            links: Vec::new(),
            global_filters: Vec::new(),
        },
        sort_order: 0,
        created_at: 1,
        updated_at: 1,
    };

    let mut dup_state = DashboardInteractionState::default();
    dup_state
        .global_filter_values
        .insert("dup-id".to_owned(), FilterValue::Text("North".to_owned()));
    let dup_ir =
        rengine.render_dashboard(&dup_dashboard, &dup_state, ViewportClass::Expanded, &ctx)?;
    assert_eq!(dup_ir.widgets.len(), 2);
    assert!(
        dup_ir
            .warnings
            .iter()
            .any(|w| w.contains("duplicate widget id `dup-id`"))
    );
    assert!(dup_ir.widgets.iter().any(|w| {
        w.widget_id == "dup-id" && matches!(w.content, RenderedWidgetContent::MarkdownNote { .. })
    }));
    // All 6 rows must remain unfiltered because the duplicate FilterControl was ignored.
    assert_eq!(count_rows_in_widget(&dup_ir, "w-view")?, 6);

    // 2. Single-select FilterControl (`multi_select == false`) with `multi_filter_values: [A, B]`
    //    must truncate rendered `active_values` to `[A]` matching the injected filter (1 row).
    let single_fc_dashboard = DashboardDef {
        id: DashboardId::new_v7(),
        api_name: None,
        name: DisplayName::new("Single Select Parity")?,
        description: String::new(),
        config: DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "fc-single".to_owned(),
                    title: "Region Single".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 1,
                    },
                    kind: WidgetKind::FilterControl {
                        target_table_id: f.table_id,
                        column_id: f.c_region,
                        label: "Region".to_owned(),
                        multi_select: false,
                    },
                },
                DashboardWidget {
                    id: "w-view".to_owned(),
                    title: "Deals".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 1,
                        w: 12,
                        h: 4,
                    },
                    kind: WidgetKind::View {
                        view_id: f.view_id,
                        table_id: f.table_id,
                        page_size: 20,
                    },
                },
            ],
            links: Vec::new(),
            global_filters: Vec::new(),
        },
        sort_order: 0,
        created_at: 1,
        updated_at: 1,
    };

    let mut multi_on_single_state = DashboardInteractionState::default();
    multi_on_single_state.multi_filter_values.insert(
        "fc-single".to_owned(),
        vec![
            FilterValue::Text("North".to_owned()),
            FilterValue::Text("East".to_owned()),
        ],
    );
    let ir_trunc = rengine.render_dashboard(
        &single_fc_dashboard,
        &multi_on_single_state,
        ViewportClass::Expanded,
        &ctx,
    )?;
    assert_eq!(count_rows_in_widget(&ir_trunc, "w-view")?, 1);
    let fc_trunc = ir_trunc
        .widgets
        .iter()
        .find(|w| w.widget_id == "fc-single")
        .ok_or("missing fc-single")?;
    assert!(matches!(
        &fc_trunc.content,
        RenderedWidgetContent::FilterControl {
            active_value: Some(FilterValue::Text(v)),
            active_values,
            ..
        } if v == "North" && active_values.as_slice() == [FilterValue::Text("North".to_owned())]
    ));

    // 3. Empty `multi_filter_values: []` with `global_filter_values: "North"` must fall back
    //    identically in BOTH rendered `active_values` AND injected filters (for both single and
    //    multi_select controls).
    let mut multi_fc_dashboard = single_fc_dashboard.clone();
    if let WidgetKind::FilterControl { multi_select, .. } =
        &mut multi_fc_dashboard.config.widgets[0].kind
    {
        *multi_select = true;
    }

    let mut empty_multi_state = DashboardInteractionState::default();
    empty_multi_state
        .multi_filter_values
        .insert("fc-single".to_owned(), Vec::new());
    empty_multi_state.global_filter_values.insert(
        "fc-single".to_owned(),
        FilterValue::Text("North".to_owned()),
    );

    for dash_variant in [&single_fc_dashboard, &multi_fc_dashboard] {
        let ir_fallback = rengine.render_dashboard(
            dash_variant,
            &empty_multi_state,
            ViewportClass::Expanded,
            &ctx,
        )?;
        assert_eq!(count_rows_in_widget(&ir_fallback, "w-view")?, 1);
        let fc_fb = ir_fallback
            .widgets
            .iter()
            .find(|w| w.widget_id == "fc-single")
            .ok_or("missing fc-single")?;
        assert!(matches!(
            &fc_fb.content,
            RenderedWidgetContent::FilterControl {
                active_value: Some(FilterValue::Text(v)),
                active_values,
                ..
            } if v == "North" && active_values.as_slice() == [FilterValue::Text("North".to_owned())]
        ));
    }

    Ok(())
}
