//! Integration tests for Engine Format v5:
//! - Atomic v4 -> v5 migration (including read-only inspection on pre-v5 bundles)
//! - CRUD and validation for Views, Dashboards, and `ImportProfiles`
//! - `PurgeTable` cleanup and `verify()` integrity checks on v5 tables.

#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;

use skra_model::{
    AggregateClause, AggregateFunc, ApiName, CellValue, ChartConfig, ChartKind, ColumnConstraints,
    ColumnId, ColumnRef, ColumnSpec, Command, DashboardConfig, DashboardDef, DashboardId,
    DashboardWidget, DateFormatHint, DisplayName, FieldType, FkLookupPolicy, GlobalDashboardFilter,
    ImportColumnMapping, ImportErrorPolicy, ImportFormat, ImportProfileConfig, ImportProfileDef,
    ImportProfileId, ImportUpsertMode, SchemaOp, ScriptId, ScriptKind, ScriptTrust, SemanticTone,
    TableId, TypeConfig, ViewConfig, ViewDef, ViewId, ViewKind, WidgetGridRect, WidgetKind,
    WidgetLink,
};
use skra_storage::{CATALOG_SCHEMA_VERSION, CreateConfig, Database, StorageError, StoragePolicy};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn create_sample_table(
    db: &Database,
) -> Result<(TableId, ColumnId, ColumnId), Box<dyn std::error::Error>> {
    let tid = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    let c_amount = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("deals")?,
        display_name: DisplayName::new("Deals")?,
        description: "Sales pipeline".to_owned(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_title),
                api_name: ApiName::new("title")?,
                display_name: DisplayName::new("Title")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_amount),
                api_name: ApiName::new("amount")?,
                display_name: DisplayName::new("Amount")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    Ok((tid, c_title, c_amount))
}

#[test]
fn engine_v4_to_v5_atomic_migration_preserves_data_and_upgrades_catalog() -> TestResult {
    let tmp = TempDir::new()?;
    let dir = tmp.path().join("mig_v4_v5");

    let db = Database::create(&dir, &CreateConfig::new("MigV4"))?;
    let (tid, c_title, _) = create_sample_table(&db)?;
    let mut vals = BTreeMap::new();
    vals.insert(c_title, CellValue::Text("Existing v4 row".to_owned()));
    db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: None,
        values: vals,
    })?;
    drop(db);

    // Downgrade bundle back to v4 (drop v5 tables, reset PRAGMA user_version = 4 & manifest.json).
    {
        let raw = rusqlite::Connection::open(dir.join("data.sqlite"))?;
        raw.execute_batch(
            "DROP TABLE _skra_views;
             DROP TABLE _skra_dashboards;
             DROP TABLE _skra_import_profiles;
             PRAGMA user_version = 4;",
        )?;
    }
    let manifest_path = dir.join("manifest.json");
    let mut manifest_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path)?)?;
    manifest_json["format_version"] = serde_json::json!(4);
    std::fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest_json)?)?;

    // Strictly read-only inspection & verify must work cleanly on a v4 bundle without mutating it.
    let (ro_manifest, ro_stats, ro_warnings) = Database::inspect_readonly(&dir)?;
    assert_eq!(ro_manifest.format_version, 4);
    assert_eq!(ro_stats.total_active_records, 1);
    assert_eq!(ro_warnings.len(), 0);
    assert!(Database::verify_readonly(&dir)?.ok);

    // Opening read-write atomically upgrades v4 -> v5 without ManifestRegenerated warning.
    let opened = Database::open(&dir, StoragePolicy::default())?;
    assert_eq!(
        opened.db.manifest().format_version,
        CATALOG_SCHEMA_VERSION.0
    );
    assert_eq!(
        opened.db.manifest().format_version,
        CATALOG_SCHEMA_VERSION.0
    );
    assert_eq!(opened.warnings.len(), 0);
    assert!(opened.db.verify()?.ok);
    assert_eq!(opened.db.list_active_records(tid)?.len(), 1);
    assert_eq!(opened.db.list_views(None)?.len(), 0);
    assert_eq!(opened.db.list_dashboards()?.len(), 0);
    assert_eq!(opened.db.list_import_profiles(None)?.len(), 0);

    // Verify a pre-migration backup was taken automatically.
    let backups: Vec<_> = std::fs::read_dir(dir.join("backups"))?
        .filter_map(Result::ok)
        .collect();
    assert!(!backups.is_empty());
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn v5_views_dashboards_and_import_profiles_crud_validation_and_verify() -> TestResult {
    let tmp = TempDir::new()?;
    let dir = tmp.path().join("v5_crud");
    let db = Database::create(&dir, &CreateConfig::new("V5Crud"))?;
    let (tid, c_title, c_amount) = create_sample_table(&db)?;

    // Create a script for DashboardActionButton validation.
    let script_id = ScriptId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(script_id),
        table_id: Some(tid),
        api_name: ApiName::new("recalc")?,
        display_name: DisplayName::new("Recalc")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: "return { ok: true };".to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;

    // 1. View CRUD
    let vid = ViewId::new_v7();
    let mut view = ViewDef {
        id: vid,
        table_id: tid,
        api_name: None,
        name: DisplayName::new("Pipeline Grid")?,
        kind: ViewKind::Grid,
        config: ViewConfig {
            visible_columns: vec![c_title, c_amount],
            ..ViewConfig::default()
        },
        sort_order: 1,
        created_at: 1_000,
        updated_at: 1_000,
    };
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(view.clone()),
    })))?;
    assert_eq!(db.list_views(Some(tid))?.len(), 1);
    assert_eq!(db.catalog()?.views.len(), 1);

    // Update view in place
    view.name = DisplayName::new("Pipeline Board")?;
    view.kind = ViewKind::Kanban;
    view.updated_at = 2_000;
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(view.clone()),
    })))?;
    let loaded_views = db.list_views(Some(tid))?;
    assert_eq!(loaded_views.len(), 1);
    assert_eq!(loaded_views[0].name.as_str(), "Pipeline Board");
    assert_eq!(loaded_views[0].kind, ViewKind::Kanban);
    assert_eq!(loaded_views[0].created_at, 1_000);
    assert_eq!(loaded_views[0].updated_at, 2_000);

    // Reject view targeting nonexistent table
    let bad_view = ViewDef {
        id: ViewId::new_v7(),
        table_id: TableId::new_v7(),
        api_name: None,
        name: DisplayName::new("Orphan View")?,
        kind: ViewKind::List,
        config: ViewConfig::default(),
        sort_order: 0,
        created_at: 1_000,
        updated_at: 1_000,
    };
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
            view: Box::new(bad_view),
        }))),
        Err(StorageError::TableNotFound(_))
    ));

    // 2. Dashboard CRUD + validation
    let did = DashboardId::new_v7();
    let dash = DashboardDef {
        id: did,
        api_name: None,
        name: DisplayName::new("Sales Dashboard")?,
        description: "Key sales metrics".to_owned(),
        config: DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "w-view".to_owned(),
                    title: "Deals".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 6,
                        h: 4,
                    },
                    kind: WidgetKind::View {
                        view_id: vid,
                        table_id: tid,
                        page_size: 25,
                    },
                },
                DashboardWidget {
                    id: "w-chart".to_owned(),
                    title: "Amount Chart".to_owned(),
                    rect: WidgetGridRect {
                        x: 6,
                        y: 0,
                        w: 6,
                        h: 4,
                    },
                    kind: WidgetKind::Chart {
                        config: ChartConfig {
                            kind: ChartKind::Bar,
                            table_id: tid,
                            filter: None,
                            category_column: Some(c_title),
                            value_columns: vec![c_amount],
                            aggregate: AggregateFunc::Sum(ColumnRef::User(c_amount)),
                            series_column: None,
                            x_column: None,
                            y_column: None,
                            title: None,
                            show_legend: true,
                            show_grid: true,
                            max_categories: Some(12),
                        },
                    },
                },
                DashboardWidget {
                    id: "w-kpi".to_owned(),
                    title: "Deal Count".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 4,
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
                        label: "Total".to_owned(),
                        prefix: None,
                        suffix: None,
                        tone: SemanticTone::Primary,
                    },
                },
                DashboardWidget {
                    id: "w-actions".to_owned(),
                    title: "Actions".to_owned(),
                    rect: WidgetGridRect {
                        x: 4,
                        y: 4,
                        w: 8,
                        h: 2,
                    },
                    kind: WidgetKind::ActionButtons {
                        buttons: vec![skra_model::DashboardActionButton {
                            id: "b1".to_owned(),
                            label: "Run".to_owned(),
                            script_id,
                            tone: SemanticTone::Secondary,
                        }],
                    },
                },
            ],
            links: vec![WidgetLink {
                source_widget_id: "w-chart".to_owned(),
                target_widget_id: "w-view".to_owned(),
                target_filter_column: c_title,
                source_value_column: Some(c_title),
            }],
            global_filters: vec![GlobalDashboardFilter {
                id: "gf-title".to_owned(),
                label: "Title".to_owned(),
                target_table_id: tid,
                column_id: c_title,
                default_value: None,
            }],
        },
        sort_order: 1,
        created_at: 1_000,
        updated_at: 1_500,
    };
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(dash.clone()),
    })))?;
    assert_eq!(db.list_dashboards()?.len(), 1);
    assert_eq!(db.catalog()?.dashboards.len(), 1);

    // Reject invalid widget geometry (`x + w > 12`)
    let mut bad_geom = dash.clone();
    bad_geom.id = DashboardId::new_v7();
    bad_geom.config.widgets[0].rect = WidgetGridRect {
        x: 8,
        y: 0,
        w: 6,
        h: 2,
    };
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
            dashboard: Box::new(bad_geom),
        }))),
        Err(StorageError::InvalidState {
            code: "invalid_widget_geometry"
        })
    ));

    // Reject duplicate widget IDs
    let mut dup_widget = dash.clone();
    dup_widget.id = DashboardId::new_v7();
    dup_widget.config.widgets[1].id = "w-view".to_owned();
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
            dashboard: Box::new(dup_widget),
        }))),
        Err(StorageError::InvalidState {
            code: "duplicate_widget_id"
        })
    ));

    // Reject invalid widget link target
    let mut bad_link = dash.clone();
    bad_link.id = DashboardId::new_v7();
    bad_link.config.links[0].target_widget_id = "w-does-not-exist".to_owned();
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
            dashboard: Box::new(bad_link),
        }))),
        Err(StorageError::InvalidState {
            code: "invalid_widget_link"
        })
    ));

    // 3. ImportProfile CRUD + validation
    let pid = ImportProfileId::new_v7();
    let profile = ImportProfileDef {
        id: pid,
        table_id: tid,
        api_name: None,
        name: DisplayName::new("CRM CSV Import")?,
        config: ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(';'),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::Upsert,
            upsert_key_columns: vec![c_title],
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: vec![
                ImportColumnMapping {
                    source_header: "Deal Name".to_owned(),
                    target_column_id: c_title,
                    date_format: None,
                    fk_lookup_column_id: None,
                },
                ImportColumnMapping {
                    source_header: "Value".to_owned(),
                    target_column_id: c_amount,
                    date_format: None,
                    fk_lookup_column_id: None,
                },
            ],
        },
        created_at: 1_000,
        updated_at: 1_000,
    };
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
        profile: Box::new(profile.clone()),
    })))?;
    assert_eq!(db.list_import_profiles(Some(tid))?.len(), 1);
    assert_eq!(db.catalog()?.import_profiles.len(), 1);

    // Reject import profile referencing nonexistent column
    let mut bad_prof = profile;
    bad_prof.id = ImportProfileId::new_v7();
    bad_prof.config.upsert_key_columns = vec![ColumnId::new_v7()];
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
            profile: Box::new(bad_prof),
        }))),
        Err(StorageError::ColumnNotFound { .. })
    ));

    // Verify clean database
    assert!(db.verify()?.ok);

    // Delete dashboard, view, and import profile cleanly
    db.execute(Command::Schema(Box::new(SchemaOp::DeleteDashboard {
        dashboard_id: did,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::DeleteView {
        view_id: vid,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::DeleteImportProfile {
        profile_id: pid,
    })))?;
    assert_eq!(db.list_dashboards()?.len(), 0);
    assert_eq!(db.list_views(None)?.len(), 0);
    assert_eq!(db.list_import_profiles(None)?.len(), 0);
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::DeleteView {
            view_id: vid,
        }))),
        Err(StorageError::ViewNotFound(_))
    ));
    assert!(db.verify()?.ok);

    // Verify PurgeTable cleans up dependent views and import profiles without FK violations!
    let vid2 = ViewId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: vid2,
            table_id: tid,
            api_name: None,
            name: DisplayName::new("Temp View")?,
            kind: ViewKind::List,
            config: ViewConfig::default(),
            sort_order: 0,
            created_at: 1_000,
            updated_at: 1_000,
        }),
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: tid,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: tid,
        confirm_irreversible: true,
    })))?;
    assert_eq!(db.list_views(None)?.len(), 0);
    assert!(db.verify()?.ok);

    Ok(())
}

#[test]
fn verify_detects_corrupted_v5_json_and_invalid_dashboard_geometry() -> TestResult {
    let tmp = TempDir::new()?;
    let dir = tmp.path().join("v5_corrupt");
    let db = Database::create(&dir, &CreateConfig::new("V5Corrupt"))?;
    let (tid, _, _) = create_sample_table(&db)?;
    let vid = ViewId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: vid,
            table_id: tid,
            api_name: None,
            name: DisplayName::new("Good View")?,
            kind: ViewKind::List,
            config: ViewConfig::default(),
            sort_order: 0,
            created_at: 1_000,
            updated_at: 1_000,
        }),
    })))?;
    drop(db);

    // Corrupt config_json directly in SQLite to ensure `verify_v5_tables` catches it.
    {
        let raw = rusqlite::Connection::open(dir.join("data.sqlite"))?;
        raw.execute(
            "UPDATE _skra_views SET config_json = '{not valid json' WHERE id = ?1",
            rusqlite::params![vid.as_bytes().as_slice()],
        )?;
        let bad_dash_id = DashboardId::new_v7();
        let bad_dash_cfg = serde_json::to_string(&DashboardConfig {
            widgets: vec![DashboardWidget {
                id: "w-bad".to_owned(),
                title: "Overflow".to_owned(),
                rect: WidgetGridRect {
                    x: 10,
                    y: 0,
                    w: 4,
                    h: 2,
                },
                kind: WidgetKind::MarkdownNote {
                    title: None,
                    body: "bad".to_owned(),
                },
            }],
            links: Vec::new(),
            global_filters: Vec::new(),
        })?;
        raw.execute(
            "INSERT INTO _skra_dashboards(id, name, description, config_json, sort_order, created_at, updated_at)
             VALUES (?1, 'Bad', '', ?2, 0, 1, 1)",
            rusqlite::params![bad_dash_id.as_bytes().as_slice(), bad_dash_cfg],
        )?;
    }

    let report = Database::verify_readonly(&dir)?;
    assert!(!report.ok);
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.detail.contains("malformed config_json"))
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.detail.contains("invalid grid rect"))
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round2_f024_verify_catches_fabricated_dashboard_refs_and_rejects_bad_fk_lookup_types()
-> TestResult {
    use skra_model::{
        DashboardActionButton, FormulaConfig, FormulaResultType, OnDeletePolicy, RelationDirection,
        RelationId, RelationKind, RollupAgg, RollupConfig,
    };

    let tmp = TempDir::new()?;
    let dir = tmp.path().join("f024_refs");
    let db = Database::create(&dir, &CreateConfig::new("F024Refs"))?;
    let (tid, c_title, _) = create_sample_table(&db)?;

    // Create a second table `parents` with a Formula column, a Rollup column, a 1:N Relation column,
    // and an M:N Relation column so we can test `fk_lookup_column_id` validation!
    let t_parents = TableId::new_v7();
    let c_p_name = ColumnId::new_v7();
    let c_p_formula = ColumnId::new_v7();
    let c_p_rel_1ton = ColumnId::new_v7();
    let c_p_rel_m2m = ColumnId::new_v7();
    let c_p_rollup = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_parents),
        api_name: ApiName::new("parents")?,
        display_name: DisplayName::new("Parents")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_p_name),
            api_name: ApiName::new("name")?,
            display_name: DisplayName::new("Name")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parents,
        column: Box::new(ColumnSpec {
            column_id: Some(c_p_formula),
            api_name: ApiName::new("f_name")?,
            display_name: DisplayName::new("F Name")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.name".to_owned(),
                    result_type: FormulaResultType::Text,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    let rel_self_1ton = RelationId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_self_1ton),
        source_column_id: Some(c_p_rel_1ton),
        source_table_id: t_parents,
        target_table_id: t_parents,
        api_name: ApiName::new("parent_ref")?,
        display_name: DisplayName::new("Parent Ref")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    let rel_m2m = RelationId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_m2m),
        source_column_id: Some(c_p_rel_m2m),
        source_table_id: t_parents,
        target_table_id: tid,
        api_name: ApiName::new("linked_deals")?,
        display_name: DisplayName::new("Linked Deals")?,
        kind: RelationKind::ManyToMany,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parents,
        column: Box::new(ColumnSpec {
            column_id: Some(c_p_rollup),
            api_name: ApiName::new("deal_count")?,
            display_name: DisplayName::new("Deal Count")?,
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(RollupConfig {
                    relation_id: rel_m2m,
                    direction: RelationDirection::Forward,
                    target_column_id: Some(c_title),
                    agg: RollupAgg::Count,
                    filter: None,
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // Link `deals.parent_id -> parents`
    let c_deal_parent = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(c_deal_parent),
        source_table_id: tid,
        target_table_id: t_parents,
        api_name: ApiName::new("parent_id")?,
        display_name: DisplayName::new("Parent")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    // 1. UpsertImportProfile MUST reject Formula, Rollup, RelationManyToMany, and Relation1ToN as fk_lookup_column_id!
    for bad_lookup in [c_p_formula, c_p_rollup, c_p_rel_m2m, c_p_rel_1ton] {
        let res = db.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
            profile: Box::new(ImportProfileDef {
                id: ImportProfileId::new_v7(),
                table_id: tid,
                api_name: None,
                name: DisplayName::new("Bad Lookup")?,
                config: ImportProfileConfig {
                    format: ImportFormat::Csv,
                    delimiter: Some(','),
                    has_header: true,
                    sheet_name: None,
                    date_format: DateFormatHint::IsoYmd,
                    upsert_mode: ImportUpsertMode::InsertOnly,
                    upsert_key_columns: Vec::new(),
                    fk_policy: FkLookupPolicy::QuarantineMissing,
                    error_policy: ImportErrorPolicy::QuarantineCell,
                    mappings: vec![ImportColumnMapping {
                        source_header: "parent".to_owned(),
                        target_column_id: c_deal_parent,
                        date_format: None,
                        fk_lookup_column_id: Some(bad_lookup),
                    }],
                },
                created_at: 0,
                updated_at: 0,
            }),
        })));
        assert!(
            matches!(
                res,
                Err(StorageError::InvalidState {
                    code: "unsupported_import_column_type"
                })
            ),
            "expected unsupported_import_column_type for lookup col {bad_lookup}, got {res:?}"
        );
    }

    // 2. Inject fabricated non-existent table_id, view_id, column_id, and script_id into `_skra_dashboards`
    //    and verify that `verify()` flags every single one!
    drop(db);
    let fake_table = TableId::new_v7();
    let fake_view = ViewId::new_v7();
    let fake_col = ColumnId::new_v7();
    let fake_script = ScriptId::new_v7();
    {
        let raw = rusqlite::Connection::open(dir.join("data.sqlite"))?;
        let bad_dash_id = DashboardId::new_v7();
        let bad_cfg = serde_json::to_string(&DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "w-view".to_owned(),
                    title: "Missing View".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::View {
                        view_id: fake_view,
                        table_id: tid,
                        page_size: 20,
                    },
                },
                DashboardWidget {
                    id: "w-kpi".to_owned(),
                    title: "Missing Table".to_owned(),
                    rect: WidgetGridRect {
                        x: 4,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::KpiCard {
                        table_id: fake_table,
                        filter: None,
                        aggregate: AggregateClause {
                            alias: "cnt".to_owned(),
                            func: AggregateFunc::CountRows,
                        },
                        label: "Ghost".to_owned(),
                        prefix: None,
                        suffix: None,
                        tone: SemanticTone::Surface,
                    },
                },
                DashboardWidget {
                    id: "w-filter".to_owned(),
                    title: "Missing Col".to_owned(),
                    rect: WidgetGridRect {
                        x: 8,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::FilterControl {
                        target_table_id: tid,
                        column_id: fake_col,
                        label: "Ghost Filter".to_owned(),
                        multi_select: false,
                    },
                },
                DashboardWidget {
                    id: "w-btn".to_owned(),
                    title: "Missing Script".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 2,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::ActionButtons {
                        buttons: vec![DashboardActionButton {
                            id: "b-ghost".to_owned(),
                            label: "Ghost".to_owned(),
                            script_id: fake_script,
                            tone: SemanticTone::Primary,
                        }],
                    },
                },
            ],
            links: Vec::new(),
            global_filters: vec![GlobalDashboardFilter {
                id: "gf-ghost".to_owned(),
                target_table_id: tid,
                column_id: fake_col,
                label: "Global Ghost".to_owned(),
                default_value: None,
            }],
        })?;
        raw.execute(
            "INSERT INTO _skra_dashboards(id, name, description, config_json, sort_order, created_at, updated_at)
             VALUES (?1, 'GhostRefs', '', ?2, 0, 1, 1)",
            rusqlite::params![bad_dash_id.as_bytes().as_slice(), bad_cfg],
        )?;
    }

    let report = Database::verify_readonly(&dir)?;
    assert!(!report.ok);
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.detail.contains(&fake_view.to_string())),
        "expected missing view issue, got {:?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.detail.contains(&fake_table.to_string())),
        "expected missing table issue, got {:?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.detail.contains("filter widget") && i.detail.contains(&fake_col.to_string())),
        "expected missing filter column issue, got {:?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.detail.contains("global_filter") && i.detail.contains(&fake_col.to_string())),
        "expected missing global_filter column issue, got {:?}",
        report.issues
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.detail.contains(&fake_script.to_string())),
        "expected missing script issue, got {:?}",
        report.issues
    );

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round3_f024_purge_table_marks_table_scripts_purged_and_rejects_forged_remote_formula_mapping()
-> TestResult {
    use skra_model::{
        DashboardActionButton, FormulaConfig, FormulaResultType, HlcTimestamp, NodeId, OpId,
        ScriptId, ScriptKind, ScriptTrust, SyncOp, SyncOpKind,
    };

    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("f024_db"), &CreateConfig::new("F024"))?;

    let t1 = TableId::new_v7();
    let c_name = ColumnId::new_v7();
    let c_formula = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t1),
        api_name: ApiName::new("jobs")?,
        display_name: DisplayName::new("Jobs")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_name),
            api_name: ApiName::new("name")?,
            display_name: DisplayName::new("Name")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t1,
        column: Box::new(ColumnSpec {
            column_id: Some(c_formula),
            api_name: ApiName::new("upper_name")?,
            display_name: DisplayName::new("Upper Name")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.name".to_owned(),
                    result_type: FormulaResultType::Text,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // 1. Forged remote `UpsertImportProfile` mapping a `Formula` column MUST be rejected so it
    //    cannot sneak past validation and later fail `db.verify()`!
    let forged_pid = ImportProfileId::new_v7();
    let forged_op = SchemaOp::UpsertImportProfile {
        profile: Box::new(ImportProfileDef {
            id: forged_pid,
            table_id: t1,
            api_name: None,
            name: DisplayName::new("Forged Formula Map")?,
            config: ImportProfileConfig {
                format: ImportFormat::Csv,
                delimiter: Some(','),
                has_header: true,
                sheet_name: None,
                date_format: DateFormatHint::IsoYmd,
                upsert_mode: ImportUpsertMode::InsertOnly,
                upsert_key_columns: Vec::new(),
                fk_policy: FkLookupPolicy::QuarantineMissing,
                error_policy: ImportErrorPolicy::QuarantineCell,
                mappings: vec![ImportColumnMapping {
                    source_header: "upper_name".to_owned(),
                    target_column_id: c_formula,
                    date_format: None,
                    fk_lookup_column_id: None,
                }],
            },
            created_at: 100,
            updated_at: 100,
        }),
    };
    let forged_sync = SyncOp {
        op_id: OpId::new_v7(),
        hlc: HlcTimestamp {
            physical_ms: 10_000,
            counter: 0,
            node_id: NodeId::new("forged-peer").ok_or("node_id")?,
        },
        kind: SyncOpKind::SchemaOp,
        target_table: Some(t1),
        target_record: None,
        target_column: None,
        payload_json: serde_json::to_string(&forged_op)?,
    };
    let forged_err = db.apply_remote_ops(&[forged_sync]).err();
    assert!(
        matches!(
            forged_err,
            Some(StorageError::InvalidState {
                code: "unsupported_import_column_type"
            })
        ),
        "expected unsupported_import_column_type on forged remote formula mapping, got {forged_err:?}"
    );

    // 2. Table `T1` + table-scoped action script `S1` + Dashboard `D1` with `ActionButtons { script_id: S1 }`,
    //    then `ArchiveTable(T1)` + `PurgeTable(T1)` -> `db.verify()` MUST return `ok == true`!
    let s1 = ScriptId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(s1),
        table_id: Some(t1),
        api_name: ApiName::new("run_job")?,
        display_name: DisplayName::new("Run Job")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: "return true;".to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;

    let d1 = DashboardId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: d1,
            api_name: None,
            name: DisplayName::new("Ops Dash")?,
            description: String::new(),
            config: DashboardConfig {
                widgets: vec![DashboardWidget {
                    id: "w-actions".to_owned(),
                    title: "Job Actions".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::ActionButtons {
                        buttons: vec![DashboardActionButton {
                            id: "btn-run".to_owned(),
                            label: "Run".to_owned(),
                            script_id: s1,
                            tone: SemanticTone::Primary,
                        }],
                    },
                }],
                links: Vec::new(),
                global_filters: Vec::new(),
            },
            sort_order: 0,
            created_at: 200,
            updated_at: 200,
        }),
    })))?;

    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t1,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: t1,
        confirm_irreversible: true,
    })))?;

    let report = db.verify()?;
    assert!(
        report.ok,
        "verify() must pass after purging table with dashboard-referenced script: {:?}",
        report.issues
    );
    Ok(())
}
