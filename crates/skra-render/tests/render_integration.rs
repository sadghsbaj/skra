//! End-to-end integration tests for `skra-render`: Dashboard Render-IR, `select_by`
//! widget linking, global filters, cycle-safe link resolution, SQLite pushdown vector charts,
//! and JSON Schema contract parity against `schemas/`.

#![allow(clippy::disallowed_methods)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::Value;
use skra_model::{
    AggregateClause, AggregateFunc, AggregateValue, ApiName, CellValue, ChartConfig, ChartKind,
    ColumnConstraints, ColumnId, ColumnRef, ColumnSpec, Command, ConditionalFormatRule,
    DashboardActionButton, DashboardConfig, DashboardDef, DashboardId, DashboardWidget,
    DateFormatHint, Decimal, DisplayName, FieldType, FilterExpr, FilterValue, FkLookupPolicy,
    GlobalDashboardFilter, ImportColumnMapping, ImportErrorPolicy, ImportFormat,
    ImportProfileConfig, ImportProfileDef, ImportProfileId, ImportUpsertMode, Locale,
    OnDeletePolicy, Predicate, QueryContext, RecordId, RelationKind, SchemaOp, ScriptId,
    SelectOption, SemanticTone, TableId, TypeConfig, ViewConfig, ViewDef, ViewId, ViewKind,
    ViewportClass, WidgetGridRect, WidgetKind, WidgetLink,
};
use skra_query::QueryEngine;
use skra_render::{
    ChartThemePalette, DashboardInteractionState, RenderEngine, RenderedWidgetContent,
    render_chart_to_svg, scene_coords_are_finite,
};
use skra_storage::{CreateConfig, Database};
use tempfile::TempDir;

struct CrmFixture {
    _dir: TempDir,
    db: Database,
    customers_table: TableId,
    invoices_table: TableId,
    c_inv_customer: ColumnId,
    c_inv_amount: ColumnId,
    c_inv_status: ColumnId,
    customers_view: ViewId,
    invoices_view: ViewId,
    alice_id: RecordId,
    bob_id: RecordId,
}

#[allow(clippy::too_many_lines)]
fn build_crm_fixture() -> Result<CrmFixture, Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let db = Database::create(dir.path(), &CreateConfig::new("CRM Test"))?;

    let c_cust_name = ColumnId::new_v7();
    let cust_out = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: ApiName::new("customers")?,
        display_name: DisplayName::new("Customers")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_cust_name),
            api_name: ApiName::new("name")?,
            display_name: DisplayName::new("Name")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;
    let customers_table = cust_out.table_id.ok_or("missing customers table_id")?;

    let c_inv_amount = ColumnId::new_v7();
    let c_inv_status = ColumnId::new_v7();
    let inv_out = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: ApiName::new("invoices")?,
        display_name: DisplayName::new("Invoices")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_inv_amount),
                api_name: ApiName::new("amount")?,
                display_name: DisplayName::new("Amount")?,
                field_type: FieldType::Decimal,
                type_config: TypeConfig {
                    decimal_scale: 2,
                    currency_code: Some("EUR".to_owned()),
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_inv_status),
                api_name: ApiName::new("status")?,
                display_name: DisplayName::new("Status")?,
                field_type: FieldType::SingleSelect,
                type_config: TypeConfig {
                    select_options: vec![
                        SelectOption {
                            id: "paid".to_owned(),
                            label: "Paid".to_owned(),
                            color_token: Some("success".to_owned()),
                        },
                        SelectOption {
                            id: "overdue".to_owned(),
                            label: "Overdue".to_owned(),
                            color_token: Some("error".to_owned()),
                        },
                    ],
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let invoices_table = inv_out.table_id.ok_or("missing invoices table_id")?;

    let c_inv_customer = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(c_inv_customer),
        source_table_id: invoices_table,
        target_table_id: customers_table,
        api_name: ApiName::new("customer")?,
        display_name: DisplayName::new("Customer")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: Some(ApiName::new("invoices")?),
        reverse_display_name: Some(DisplayName::new("Invoices")?),
    })))?;

    // Insert 2 customers
    let mut alice_vals = BTreeMap::new();
    alice_vals.insert(c_cust_name, CellValue::Text("Alice GmbH".to_owned()));
    let alice_id = db
        .execute(Command::InsertRecord {
            table_id: customers_table,
            record_id: None,
            values: alice_vals,
        })?
        .record_id
        .ok_or("missing alice_id")?;

    let mut bob_vals = BTreeMap::new();
    bob_vals.insert(c_cust_name, CellValue::Text("Bob AG".to_owned()));
    let bob_id = db
        .execute(Command::InsertRecord {
            table_id: customers_table,
            record_id: None,
            values: bob_vals,
        })?
        .record_id
        .ok_or("missing bob_id")?;

    // Insert 3 invoices: Alice has 1,500.00 (paid) + 500.00 (overdue); Bob has 9,000.00 (paid).
    for (cust, amt, status) in [
        (alice_id, "1500.00", "paid"),
        (alice_id, "500.00", "overdue"),
        (bob_id, "9000.00", "paid"),
    ] {
        let mut vals = BTreeMap::new();
        vals.insert(c_inv_customer, CellValue::Relation(cust));
        vals.insert(c_inv_amount, CellValue::Decimal(amt.parse()?));
        vals.insert(c_inv_status, CellValue::SingleSelect(status.to_owned()));
        db.execute(Command::InsertRecord {
            table_id: invoices_table,
            record_id: None,
            values: vals,
        })?;
    }

    // Create saved views in Engine v5 catalog
    let customers_view = ViewId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: customers_view,
            table_id: customers_table,
            api_name: None,
            name: DisplayName::new("All Customers")?,
            kind: ViewKind::List,
            config: ViewConfig {
                visible_columns: vec![c_cust_name],
                ..ViewConfig::default()
            },
            sort_order: 0,
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_000_000,
        }),
    })))?;

    let invoices_view = ViewId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: invoices_view,
            table_id: invoices_table,
            api_name: None,
            name: DisplayName::new("Customer Invoices")?,
            kind: ViewKind::Grid,
            config: ViewConfig {
                visible_columns: vec![c_inv_amount, c_inv_status],
                conditional_formats: vec![ConditionalFormatRule {
                    id: "cf-overdue".to_owned(),
                    filter: FilterExpr::Predicate(Predicate::SelectEq {
                        column: c_inv_status,
                        option_id: "overdue".to_owned(),
                    }),
                    target_column: None,
                    tone: SemanticTone::Error,
                    bold: true,
                }],
                ..ViewConfig::default()
            },
            sort_order: 1,
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_000_000,
        }),
    })))?;

    Ok(CrmFixture {
        _dir: dir,
        db,
        customers_table,
        invoices_table,
        c_inv_customer,
        c_inv_amount,
        c_inv_status,
        customers_view,
        invoices_view,
        alice_id,
        bob_id,
    })
}

#[allow(clippy::too_many_lines)]
fn make_crm_dashboard(
    f: &CrmFixture,
    links: Vec<WidgetLink>,
) -> Result<DashboardDef, Box<dyn std::error::Error>> {
    Ok(DashboardDef {
        id: DashboardId::new_v7(),
        api_name: None,
        name: DisplayName::new("CRM Revenue Dashboard")?,
        description: "Customers linked to invoices, KPIs, and charts".to_owned(),
        config: DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "w-customers".to_owned(),
                    title: "Customers".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 6,
                    },
                    kind: WidgetKind::View {
                        view_id: f.customers_view,
                        table_id: f.customers_table,
                        page_size: 20,
                    },
                },
                DashboardWidget {
                    id: "w-invoices".to_owned(),
                    title: "Invoices".to_owned(),
                    rect: WidgetGridRect {
                        x: 4,
                        y: 0,
                        w: 8,
                        h: 4,
                    },
                    kind: WidgetKind::View {
                        view_id: f.invoices_view,
                        table_id: f.invoices_table,
                        page_size: 20,
                    },
                },
                DashboardWidget {
                    id: "w-kpi-rev".to_owned(),
                    title: "Total Revenue".to_owned(),
                    rect: WidgetGridRect {
                        x: 4,
                        y: 4,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::KpiCard {
                        table_id: f.invoices_table,
                        filter: None,
                        aggregate: AggregateClause {
                            alias: "rev".to_owned(),
                            func: AggregateFunc::Sum(ColumnRef::User(f.c_inv_amount)),
                        },
                        label: "Revenue".to_owned(),
                        prefix: None,
                        suffix: None,
                        tone: SemanticTone::Primary,
                    },
                },
                DashboardWidget {
                    id: "w-chart-status".to_owned(),
                    title: "Revenue by Status".to_owned(),
                    rect: WidgetGridRect {
                        x: 8,
                        y: 4,
                        w: 4,
                        h: 4,
                    },
                    kind: WidgetKind::Chart {
                        config: ChartConfig {
                            kind: ChartKind::Bar,
                            table_id: f.invoices_table,
                            filter: None,
                            category_column: Some(f.c_inv_status),
                            value_columns: vec![f.c_inv_amount],
                            aggregate: AggregateFunc::Sum(ColumnRef::User(f.c_inv_amount)),
                            series_column: None,
                            x_column: None,
                            y_column: None,
                            title: Some("By Status".to_owned()),
                            show_legend: true,
                            show_grid: true,
                            max_categories: Some(8),
                        },
                    },
                },
                DashboardWidget {
                    id: "w-note".to_owned(),
                    title: "Info".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 6,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::MarkdownNote {
                        title: Some("Tip".to_owned()),
                        body: "Select a customer to filter invoices.".to_owned(),
                    },
                },
            ],
            links,
            global_filters: vec![GlobalDashboardFilter {
                id: "gf-status".to_owned(),
                label: "Status".to_owned(),
                target_table_id: f.invoices_table,
                column_id: f.c_inv_status,
                default_value: None,
            }],
        },
        sort_order: 0,
        created_at: 1_700_000_000_000,
        updated_at: 1_700_000_000_000,
    })
}

#[test]
#[allow(clippy::too_many_lines)]
fn dashboard_select_by_linking_and_global_filter_work_end_to_end()
-> Result<(), Box<dyn std::error::Error>> {
    let f = build_crm_fixture()?;
    let links = vec![
        WidgetLink {
            source_widget_id: "w-customers".to_owned(),
            target_widget_id: "w-invoices".to_owned(),
            target_filter_column: f.c_inv_customer,
            source_value_column: None,
        },
        WidgetLink {
            source_widget_id: "w-customers".to_owned(),
            target_widget_id: "w-kpi-rev".to_owned(),
            target_filter_column: f.c_inv_customer,
            source_value_column: None,
        },
        WidgetLink {
            source_widget_id: "w-customers".to_owned(),
            target_widget_id: "w-chart-status".to_owned(),
            target_filter_column: f.c_inv_customer,
            source_value_column: None,
        },
    ];
    let dashboard = make_crm_dashboard(&f, links)?;

    let qengine = QueryEngine::new(&f.db);
    let render_engine = RenderEngine::new(&qengine);
    let ctx = QueryContext::new(0, "2026-12-30".parse()?, 60, Locale::De);

    // 1. Select Alice in w-customers: Invoices should have 2 rows, KPI = 2.000,00 €, Chart has 2 bars!
    let mut state = DashboardInteractionState::default();
    state
        .selected_records
        .insert("w-customers".to_owned(), vec![f.alice_id]);

    let ir = render_engine.render_dashboard(&dashboard, &state, ViewportClass::Expanded, &ctx)?;
    assert!(
        ir.warnings.is_empty(),
        "unexpected warnings: {:?}",
        ir.warnings
    );

    // Verify Invoices viewport filtered to Alice's 2 rows with German currency & conditional style
    let inv_widget = ir
        .widgets
        .iter()
        .find(|w| w.widget_id == "w-invoices")
        .ok_or("missing w-invoices")?;
    let RenderedWidgetContent::ViewViewport {
        rows, total_count, ..
    } = &inv_widget.content
    else {
        return Err("expected ViewViewport for w-invoices".into());
    };
    assert_eq!(rows.len(), 2);
    assert_eq!(*total_count, Some(2));
    let formatted_amounts: BTreeSet<&str> = rows
        .iter()
        .filter_map(|r| r.cells.get(&f.c_inv_amount).map(|c| c.text.as_str()))
        .collect();
    assert!(formatted_amounts.contains("1.500,00 €"));
    assert!(formatted_amounts.contains("500,00 €"));
    // One row is overdue -> Error + bold conditional format!
    assert!(
        rows.iter()
            .any(|r| r.row_style.tone == SemanticTone::Error && r.row_style.bold)
    );

    // Verify KPI filtered to Alice's total (2.000,00 €)
    let kpi_widget = ir
        .widgets
        .iter()
        .find(|w| w.widget_id == "w-kpi-rev")
        .ok_or("missing w-kpi-rev")?;
    let RenderedWidgetContent::Kpi {
        raw_value,
        formatted_value,
        ..
    } = &kpi_widget.content
    else {
        return Err("expected Kpi for w-kpi-rev".into());
    };
    assert_eq!(
        *raw_value,
        AggregateValue::Decimal(Decimal::new(200_000, 2)?)
    );
    assert_eq!(formatted_value, "2.000,00 €");

    // Verify Chart scene filtered to Alice's 2 status buckets + valid SVG
    let chart_widget = ir
        .widgets
        .iter()
        .find(|w| w.widget_id == "w-chart-status")
        .ok_or("missing w-chart-status")?;
    let RenderedWidgetContent::Chart(scene) = &chart_widget.content else {
        return Err("expected Chart for w-chart-status".into());
    };
    assert!(!scene.is_empty);
    assert_eq!(scene.hit_regions.len(), 2);
    assert!(scene_coords_are_finite(scene));
    let svg = render_chart_to_svg(scene, &ChartThemePalette::light());
    assert!(svg.starts_with("<svg "));
    assert!(svg.contains("By Status"));

    // 2. Apply Global Filter `status = paid` on top of Alice selection: KPI becomes 1.500,00 €!
    state
        .global_filter_values
        .insert("gf-status".to_owned(), FilterValue::Text("paid".to_owned()));
    let ir_filtered =
        render_engine.render_dashboard(&dashboard, &state, ViewportClass::Compact, &ctx)?;
    assert_eq!(ir_filtered.layout.columns, 2);
    let kpi2 = ir_filtered
        .widgets
        .iter()
        .find(|w| w.widget_id == "w-kpi-rev")
        .ok_or("missing w-kpi-rev")?;
    let RenderedWidgetContent::Kpi {
        formatted_value: fv2,
        ..
    } = &kpi2.content
    else {
        return Err("expected Kpi".into());
    };
    assert_eq!(fv2, "1.500,00 €");

    // 3. Switch selection to Bob without global filter: KPI becomes 9.000,00 €!
    let mut bob_state = DashboardInteractionState::default();
    bob_state
        .selected_records
        .insert("w-customers".to_owned(), vec![f.bob_id]);
    let ir_bob =
        render_engine.render_dashboard(&dashboard, &bob_state, ViewportClass::Medium, &ctx)?;
    assert_eq!(ir_bob.layout.columns, 6);
    let kpi_bob = ir_bob
        .widgets
        .iter()
        .find(|w| w.widget_id == "w-kpi-rev")
        .ok_or("missing w-kpi-rev")?;
    let RenderedWidgetContent::Kpi {
        formatted_value: fv_bob,
        ..
    } = &kpi_bob.content
    else {
        return Err("expected Kpi".into());
    };
    assert_eq!(fv_bob, "9.000,00 €");
    Ok(())
}

#[test]
fn dashboard_detects_and_breaks_select_by_cycles_safely() -> Result<(), Box<dyn std::error::Error>>
{
    let f = build_crm_fixture()?;
    let cyclic_links = vec![
        WidgetLink {
            source_widget_id: "w-customers".to_owned(),
            target_widget_id: "w-invoices".to_owned(),
            target_filter_column: f.c_inv_customer,
            source_value_column: None,
        },
        WidgetLink {
            source_widget_id: "w-invoices".to_owned(),
            target_widget_id: "w-customers".to_owned(),
            target_filter_column: f.c_inv_customer,
            source_value_column: None,
        },
    ];
    let dashboard = make_crm_dashboard(&f, cyclic_links)?;
    let qengine = QueryEngine::new(&f.db);
    let render_engine = RenderEngine::new(&qengine);
    let ctx = QueryContext::new(0, "2026-12-30".parse()?, 0, Locale::En);

    let ir = render_engine.render_dashboard(
        &dashboard,
        &DashboardInteractionState::default(),
        ViewportClass::Expanded,
        &ctx,
    )?;
    assert!(
        ir.warnings.iter().any(|w| w.contains("cycle detected")),
        "expected cycle warning, got {:?}",
        ir.warnings
    );
    assert_eq!(ir.widgets.len(), dashboard.config.widgets.len());
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn json_schema_contracts_match_serialized_model_types_and_tokens()
-> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or("missing workspace root")?;

    let load_schema_json = |rel: &str| -> Result<Value, Box<dyn std::error::Error>> {
        let content = fs::read_to_string(root.join(rel))?;
        let val: Value = serde_json::from_str(&content)?;
        assert_eq!(
            val.get("$schema").and_then(Value::as_str),
            Some("https://json-schema.org/draft/2020-12/schema"),
            "{rel} must declare Draft 2020-12 $schema"
        );
        Ok(val)
    };

    // F-030: design-tokens.json is a token data document, NOT a JSON Schema itself.
    let tokens_json: Value = serde_json::from_str(&fs::read_to_string(
        root.join("schemas/tokens/design-tokens.json"),
    )?)?;
    assert!(
        tokens_json.get("$schema").is_none(),
        "design-tokens.json must not declare a misleading JSON Schema $schema"
    );
    assert_eq!(
        tokens_json.get("colorSpace").and_then(Value::as_str),
        Some("oklch")
    );
    let light_primary = tokens_json
        .pointer("/color/light/primary")
        .and_then(Value::as_str)
        .ok_or("missing color.light.primary")?;
    assert!(light_primary.starts_with("oklch("));

    let view_schema = load_schema_json("schemas/views/view.schema.json")?;
    let dash_schema = load_schema_json("schemas/views/dashboard.schema.json")?;
    let import_schema = load_schema_json("schemas/views/import-profile.schema.json")?;
    let cmd_schema = load_schema_json("schemas/commands/command.schema.json")?;

    // Verify F-030 schema strictness constraints.
    assert_eq!(
        dash_schema
            .pointer("/$defs/WidgetGridRect/properties/y/maximum")
            .and_then(Value::as_u64),
        Some(u64::from(u32::MAX))
    );
    assert_eq!(
        cmd_schema
            .pointer("/$defs/SchemaOp/unevaluatedProperties")
            .and_then(Value::as_bool),
        Some(false)
    );

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    let rel_id = skra_model::RelationId::new_v7();
    let sid = ScriptId::new_v7();
    let rid = RecordId::new_v7();

    // Verify ViewDef recursively against view.schema.json (including nested $defs)
    let view = ViewDef {
        id: ViewId::new_v7(),
        table_id: tid,
        api_name: None,
        name: DisplayName::new("Main Grid")?,
        kind: ViewKind::Grid,
        config: ViewConfig {
            visible_columns: vec![cid],
            conditional_formats: vec![ConditionalFormatRule {
                id: "cf-1".to_owned(),
                filter: FilterExpr::Predicate(Predicate::IsNotEmpty {
                    column: ColumnRef::User(cid),
                }),
                target_column: Some(cid),
                tone: SemanticTone::Warning,
                bold: true,
            }],
            ..ViewConfig::default()
        },
        sort_order: 0,
        created_at: 1,
        updated_at: 2,
    };
    assert_matches_schema_recursive(
        &serde_json::to_value(&view)?,
        &view_schema,
        &view_schema,
        "ViewDef",
    )?;

    // Verify DashboardDef recursively against dashboard.schema.json
    let dash = DashboardDef {
        id: DashboardId::new_v7(),
        api_name: None,
        name: DisplayName::new("Overview")?,
        description: "Desc".to_owned(),
        config: DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "w-1".to_owned(),
                    title: "Actions".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 6,
                        h: 2,
                    },
                    kind: WidgetKind::ActionButtons {
                        buttons: vec![DashboardActionButton {
                            id: "b-1".to_owned(),
                            label: "Run".to_owned(),
                            script_id: sid,
                            tone: SemanticTone::Primary,
                        }],
                    },
                },
                DashboardWidget {
                    id: "w-2".to_owned(),
                    title: "Filter".to_owned(),
                    rect: WidgetGridRect {
                        x: 6,
                        y: 0,
                        w: 6,
                        h: 2,
                    },
                    kind: WidgetKind::FilterControl {
                        target_table_id: tid,
                        column_id: cid,
                        label: "Status".to_owned(),
                        multi_select: true,
                    },
                },
            ],
            links: vec![WidgetLink {
                source_widget_id: "w-1".to_owned(),
                target_widget_id: "w-2".to_owned(),
                target_filter_column: cid,
                source_value_column: Some(cid),
            }],
            global_filters: vec![GlobalDashboardFilter {
                id: "gf-1".to_owned(),
                label: "Filter".to_owned(),
                target_table_id: tid,
                column_id: cid,
                default_value: Some(FilterValue::Text("paid".to_owned())),
            }],
        },
        sort_order: 0,
        created_at: 1,
        updated_at: 2,
    };
    assert_matches_schema_recursive(
        &serde_json::to_value(&dash)?,
        &dash_schema,
        &dash_schema,
        "DashboardDef",
    )?;

    // Verify ImportProfileDef recursively against import-profile.schema.json
    let profile = ImportProfileDef {
        id: ImportProfileId::new_v7(),
        table_id: tid,
        api_name: None,
        name: DisplayName::new("CSV Import")?,
        config: ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(';'),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::DmyDot,
            upsert_mode: ImportUpsertMode::Upsert,
            upsert_key_columns: vec![cid],
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: vec![ImportColumnMapping {
                source_header: "Name".to_owned(),
                target_column_id: cid,
                date_format: None,
                fk_lookup_column_id: None,
            }],
        },
        created_at: 1,
        updated_at: 2,
    };
    assert_matches_schema_recursive(
        &serde_json::to_value(&profile)?,
        &import_schema,
        &import_schema,
        "ImportProfileDef",
    )?;

    // F-031: Verify ALL Command variants and ALL SchemaOp variants recursively against command.schema.json
    let col_spec = ColumnSpec {
        column_id: Some(cid),
        api_name: ApiName::new("title")?,
        display_name: DisplayName::new("Title")?,
        field_type: FieldType::Text,
        type_config: TypeConfig::default(),
        constraints: ColumnConstraints::default(),
        default_value: Some(CellValue::Text("default".to_owned())),
    };

    let all_commands = vec![
        Command::InsertRecord {
            table_id: tid,
            record_id: Some(rid),
            values: BTreeMap::from([(cid, CellValue::Text("hello".to_owned()))]),
        },
        Command::UpdateRecord {
            table_id: tid,
            record_id: rid,
            patch: BTreeMap::from([(cid, CellValue::Null)]),
        },
        Command::SoftDeleteRecord {
            table_id: tid,
            record_id: rid,
        },
        Command::RestoreRecord {
            table_id: tid,
            record_id: rid,
        },
        Command::LinkRecords {
            relation_id: rel_id,
            source_id: rid,
            target_id: RecordId::new_v7(),
            sort_order: 1,
        },
        Command::UnlinkRecords {
            relation_id: rel_id,
            source_id: rid,
            target_id: RecordId::new_v7(),
        },
        Command::Undo,
        Command::Redo,
        Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: Some(tid),
            api_name: ApiName::new("orders")?,
            display_name: DisplayName::new("Orders")?,
            description: String::new(),
            columns: vec![col_spec.clone()],
        })),
        Command::Schema(Box::new(SchemaOp::RenameTableDisplay {
            table_id: tid,
            new_display_name: DisplayName::new("Orders 2")?,
        })),
        Command::Schema(Box::new(SchemaOp::RenameTableApi {
            table_id: tid,
            new_api_name: ApiName::new("orders_v2")?,
        })),
        Command::Schema(Box::new(SchemaOp::ArchiveTable { table_id: tid })),
        Command::Schema(Box::new(SchemaOp::RestoreTable { table_id: tid })),
        Command::Schema(Box::new(SchemaOp::PurgeTable {
            table_id: tid,
            confirm_irreversible: true,
        })),
        Command::Schema(Box::new(SchemaOp::AddColumn {
            table_id: tid,
            column: Box::new(col_spec),
        })),
        Command::Schema(Box::new(SchemaOp::RenameColumnDisplay {
            table_id: tid,
            column_id: cid,
            new_display_name: DisplayName::new("Heading")?,
        })),
        Command::Schema(Box::new(SchemaOp::RenameColumnApi {
            table_id: tid,
            column_id: cid,
            new_api_name: ApiName::new("heading")?,
        })),
        Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
            table_id: tid,
            column_id: cid,
            new_config: TypeConfig::default(),
        })),
        Command::Schema(Box::new(SchemaOp::UpdateColumnConstraints {
            table_id: tid,
            column_id: cid,
            new_constraints: ColumnConstraints::default(),
        })),
        Command::Schema(Box::new(SchemaOp::ChangeColumnType {
            table_id: tid,
            column_id: cid,
            new_type: FieldType::Integer,
            new_config: TypeConfig::default(),
        })),
        Command::Schema(Box::new(SchemaOp::ReorderColumns {
            table_id: tid,
            ordered_column_ids: vec![cid],
        })),
        Command::Schema(Box::new(SchemaOp::ArchiveColumn {
            table_id: tid,
            column_id: cid,
        })),
        Command::Schema(Box::new(SchemaOp::RestoreColumn {
            table_id: tid,
            column_id: cid,
        })),
        Command::Schema(Box::new(SchemaOp::PurgeColumn {
            table_id: tid,
            column_id: cid,
            confirm_irreversible: true,
        })),
        Command::Schema(Box::new(SchemaOp::CreateRelation {
            relation_id: Some(rel_id),
            source_column_id: Some(cid),
            source_table_id: tid,
            target_table_id: TableId::new_v7(),
            api_name: ApiName::new("parent")?,
            display_name: DisplayName::new("Parent")?,
            kind: RelationKind::Reference1ToN,
            on_delete: OnDeletePolicy::Restrict,
            reverse_api_name: None,
            reverse_display_name: None,
        })),
        Command::Schema(Box::new(SchemaOp::UpdateRelationOnDelete {
            relation_id: rel_id,
            new_on_delete: OnDeletePolicy::SetNull,
        })),
        Command::Schema(Box::new(SchemaOp::ArchiveRelation {
            relation_id: rel_id,
        })),
        Command::Schema(Box::new(SchemaOp::CreateScript {
            script_id: Some(sid),
            table_id: Some(tid),
            api_name: ApiName::new("on_save")?,
            display_name: DisplayName::new("On Save")?,
            kind: skra_model::ScriptKind::Action,
            trigger_event: None,
            source: "return 1;".to_owned(),
            trust_state: skra_model::ScriptTrust::Trusted,
            enabled: true,
        })),
        Command::Schema(Box::new(SchemaOp::UpdateScript {
            script_id: sid,
            display_name: DisplayName::new("On Save 2")?,
            trigger_event: None,
            source: "return 2;".to_owned(),
            enabled: false,
        })),
        Command::Schema(Box::new(SchemaOp::SetScriptTrust {
            script_id: sid,
            trust_state: skra_model::ScriptTrust::Untrusted,
        })),
        Command::Schema(Box::new(SchemaOp::ArchiveScript { script_id: sid })),
        Command::Schema(Box::new(SchemaOp::UpsertView {
            view: Box::new(view),
        })),
        Command::Schema(Box::new(SchemaOp::DeleteView {
            view_id: ViewId::new_v7(),
        })),
        Command::Schema(Box::new(SchemaOp::UpsertDashboard {
            dashboard: Box::new(dash),
        })),
        Command::Schema(Box::new(SchemaOp::DeleteDashboard {
            dashboard_id: DashboardId::new_v7(),
        })),
        Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
            profile: Box::new(profile),
        })),
        Command::Schema(Box::new(SchemaOp::DeleteImportProfile {
            profile_id: ImportProfileId::new_v7(),
        })),
    ];

    let mut seen_schema_ops = BTreeSet::new();
    for (idx, cmd) in all_commands.iter().enumerate() {
        let v = serde_json::to_value(cmd)?;
        assert_matches_schema_recursive(&v, &cmd_schema, &cmd_schema, &format!("Command[{idx}]"))?;
        if v.get("command").and_then(Value::as_str) == Some("schema")
            && let Some(op) = v.get("op").and_then(Value::as_str)
        {
            seen_schema_ops.insert(op.to_owned());
        }
    }

    let expected_schema_ops: BTreeSet<String> = cmd_schema
        .pointer("/$defs/SchemaOp/properties/op/enum")
        .and_then(Value::as_array)
        .ok_or("missing SchemaOp.op enum")?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    assert_eq!(
        seen_schema_ops, expected_schema_ops,
        "every SchemaOp in command.schema.json must be exercised"
    );

    // Ensure unknown property on a SchemaOp command is rejected by our recursive validator.
    let bad_cmd = serde_json::json!({
        "command": "schema",
        "op": "delete_view",
        "view_id": ViewId::new_v7().to_string(),
        "unexpected_extra": 123
    });
    assert!(
        assert_matches_schema_recursive(&bad_cmd, &cmd_schema, &cmd_schema, "bad_cmd").is_err(),
        "extra property on SchemaOp must fail unevaluatedProperties: false"
    );

    // F-030: Verify strict recursive FilterExpr in dashboard.schema.json accepts valid filters
    // and rejects malformed args / extra properties.
    let mut valid_dash_with_filter = serde_json::to_value(&DashboardDef {
        id: DashboardId::new_v7(),
        api_name: None,
        name: DisplayName::new("Filtered Dashboard")?,
        description: String::new(),
        config: DashboardConfig {
            widgets: vec![DashboardWidget {
                id: "w-kpi".to_owned(),
                title: "KPI".to_owned(),
                rect: WidgetGridRect {
                    x: 0,
                    y: 0,
                    w: 4,
                    h: 2,
                },
                kind: WidgetKind::KpiCard {
                    table_id: tid,
                    filter: Some(FilterExpr::And(vec![FilterExpr::Not(Box::new(
                        FilterExpr::Predicate(Predicate::IsNull {
                            column: ColumnRef::User(cid),
                        }),
                    ))])),
                    aggregate: AggregateClause {
                        alias: "cnt".to_owned(),
                        func: AggregateFunc::CountRows,
                    },
                    label: "Count".to_owned(),
                    prefix: None,
                    suffix: None,
                    tone: SemanticTone::Primary,
                },
            }],
            links: Vec::new(),
            global_filters: Vec::new(),
        },
        sort_order: 0,
        created_at: 1,
        updated_at: 2,
    })?;
    assert_matches_schema_recursive(
        &valid_dash_with_filter,
        &dash_schema,
        &dash_schema,
        "valid_dash_with_filter",
    )?;

    if let Some(filter_slot) = valid_dash_with_filter.pointer_mut("/config/widgets/0/kind/filter") {
        *filter_slot = serde_json::json!({
            "op": "and",
            "args": 123,
            "bogus": true
        });
    }
    assert!(
        assert_matches_schema_recursive(
            &valid_dash_with_filter,
            &dash_schema,
            &dash_schema,
            "bad_dash_filter"
        )
        .is_err(),
        "malformed FilterExpr with non-array args and bogus property must be rejected by dashboard.schema.json"
    );
    if let Some(filter_slot) = valid_dash_with_filter.pointer_mut("/config/widgets/0/kind/filter") {
        *filter_slot = serde_json::json!({
            "op": "and",
            "args": [],
            "bogus": true
        });
    }
    assert!(
        assert_matches_schema_recursive(
            &valid_dash_with_filter,
            &dash_schema,
            &dash_schema,
            "bad_dash_filter_extra_prop"
        )
        .is_err(),
        "FilterExpr with bogus extra property must fail additionalProperties: false in dashboard.schema.json"
    );
    Ok(())
}

fn resolve_schema_ref<'a>(root: &'a Value, schema: &'a Value) -> Result<&'a Value, String> {
    if let Some(ref_str) = schema.get("$ref").and_then(Value::as_str) {
        let ptr = ref_str
            .strip_prefix('#')
            .ok_or_else(|| format!("unsupported external $ref `{ref_str}`"))?;
        root.pointer(ptr)
            .ok_or_else(|| format!("broken $ref `{ref_str}`"))
    } else {
        Ok(schema)
    }
}

#[allow(clippy::too_many_lines)]
fn assert_matches_schema_recursive(
    instance: &Value,
    schema: &Value,
    root: &Value,
    path: &str,
) -> Result<BTreeSet<String>, String> {
    let resolved = resolve_schema_ref(root, schema)?;
    let mut evaluated_keys = BTreeSet::new();

    if let Some(expected_const) = resolved.get("const")
        && instance != expected_const
    {
        return Err(format!(
            "{path}: expected const {expected_const}, got {instance}"
        ));
    }
    if let Some(enum_vals) = resolved.get("enum").and_then(Value::as_array)
        && !enum_vals.contains(instance)
    {
        return Err(format!(
            "{path}: value {instance} not in enum {enum_vals:?}"
        ));
    }

    if let Some(ty) = resolved.get("type") {
        let ok = match ty {
            Value::String(s) => value_matches_type(instance, s),
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .any(|s| value_matches_type(instance, s)),
            _ => true,
        };
        if !ok {
            return Err(format!("{path}: value {instance} does not match type {ty}"));
        }
    }

    if let Some(n) = instance.as_i64() {
        if let Some(min) = resolved.get("minimum").and_then(Value::as_i64)
            && n < min
        {
            return Err(format!("{path}: {n} < minimum {min}"));
        }
        if let Some(max) = resolved.get("maximum").and_then(Value::as_i64)
            && n > max
        {
            return Err(format!("{path}: {n} > maximum {max}"));
        }
    }

    if let Some(obj) = instance.as_object() {
        if let Some(required) = resolved.get("required").and_then(Value::as_array) {
            for req in required.iter().filter_map(Value::as_str) {
                if !obj.contains_key(req) {
                    return Err(format!("{path}: missing required key `{req}`"));
                }
            }
        }
        let props = resolved.get("properties").and_then(Value::as_object);
        if let Some(props_map) = props {
            for (k, v) in obj {
                if let Some(prop_schema) = props_map.get(k) {
                    let _ = assert_matches_schema_recursive(
                        v,
                        prop_schema,
                        root,
                        &format!("{path}.{k}"),
                    )?;
                    evaluated_keys.insert(k.clone());
                }
            }
        }
        if let Some(addl) = resolved.get("additionalProperties") {
            match addl {
                Value::Bool(false) => {
                    for k in obj.keys() {
                        if !evaluated_keys.contains(k) {
                            return Err(format!("{path}: unexpected additional property `{k}`"));
                        }
                    }
                }
                Value::Object(_) => {
                    for (k, v) in obj {
                        if !evaluated_keys.contains(k) {
                            let _ = assert_matches_schema_recursive(
                                v,
                                addl,
                                root,
                                &format!("{path}.{k}"),
                            )?;
                            evaluated_keys.insert(k.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(arr) = instance.as_array()
        && let Some(items_schema) = resolved.get("items")
    {
        for (i, item) in arr.iter().enumerate() {
            let _ =
                assert_matches_schema_recursive(item, items_schema, root, &format!("{path}[{i}]"))?;
        }
    }

    if let Some(all_of) = resolved.get("allOf").and_then(Value::as_array) {
        for (i, sub) in all_of.iter().enumerate() {
            let sub_eval = assert_matches_schema_recursive(
                instance,
                sub,
                root,
                &format!("{path}.allOf[{i}]"),
            )?;
            evaluated_keys.extend(sub_eval);
        }
    }

    if let Some(one_of) = resolved.get("oneOf").and_then(Value::as_array) {
        let mut matched: Option<BTreeSet<String>> = None;
        let mut match_count = 0usize;
        let mut errors = Vec::new();
        for (i, sub) in one_of.iter().enumerate() {
            match assert_matches_schema_recursive(
                instance,
                sub,
                root,
                &format!("{path}.oneOf[{i}]"),
            ) {
                Ok(sub_eval) => {
                    match_count += 1;
                    matched = Some(sub_eval);
                }
                Err(e) => errors.push(e),
            }
        }
        if match_count != 1 {
            return Err(format!(
                "{path}: expected exactly 1 matching oneOf branch, got {match_count} (first err: {:?})",
                errors.first()
            ));
        }
        if let Some(sub_eval) = matched {
            evaluated_keys.extend(sub_eval);
        }
    }

    if resolved.get("unevaluatedProperties") == Some(&Value::Bool(false))
        && let Some(obj) = instance.as_object()
    {
        for k in obj.keys() {
            if !evaluated_keys.contains(k) {
                return Err(format!("{path}: unevaluated property `{k}`"));
            }
        }
    }

    Ok(evaluated_keys)
}

fn value_matches_type(v: &Value, expected: &str) -> bool {
    match expected {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "integer" => v.as_i64().is_some() || v.as_u64().is_some(),
        "number" => v.is_number(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        _ => true,
    }
}
