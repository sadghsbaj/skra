//! End-to-end integration tests for the coarse-grained `skra-ffi` UniFFI facade,
//! covering lifecycle, `SchemaOp`, `.d.ts`, typed i18n errors, batched commands + Undo/Redo,
//! queries/search/cancellation, Render-IR/Charts, Import/Export + zip-slip security,
//! two-peer E2EE sync + conflicts, and Kotlin `uniffi-bindgen` codegen verification.

#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::fs;
#[cfg(feature = "bindgen-cli")]
use std::path::Path;
#[cfg(feature = "bindgen-cli")]
use std::process::Command as ProcessCommand;

use serde_json::Value;
use skra_ffi::{
    FfiCancelToken, FfiChartTheme, FfiConflictResolution, FfiErrorCode, FfiExportFormat,
    FfiImportFormat, FfiLocale, FfiQueryContext, FfiSyncBlobMode, FfiViewportClass, SkraSession,
    decode_pairing_payload_to_key_file, encode_pairing_payload_from_key_file,
    generate_sync_key_file, protocol_version,
};
use skra_model::{
    AggregateClause, AggregateFunc, AggregateSpec, ApiName, CatalogSnapshot, CellValue, ChartKind,
    ColumnConstraints, ColumnId, ColumnRef, ColumnSpec, Command, CountMode, DashboardConfig,
    DashboardDef, DashboardId, DashboardWidget, Decimal, DisplayName, Enforcement, FieldType,
    FindFormRequest, FindFormRow, FormulaConfig, FormulaResultType, ImportColumnMapping,
    ImportErrorPolicy, ImportFormat, ImportProfileConfig, ImportProfileDef, ImportProfileId,
    ImportUpsertMode, IsoDate, NodeId, PaginationSpec, QuerySpec, RecordId, SchemaOp, SelectOption,
    TableId, TypeConfig, ViewConfig, ViewDef, ViewId, ViewKind, WidgetGridRect, WidgetKind,
};
use skra_render::{
    ChartColorRole, ChartPrimitive, ChartScene, DashboardInteractionState, DashboardRenderIr,
    GridLayoutResult,
};
use skra_storage::{CreateConfig, Database};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn test_ctx(locale: FfiLocale, today_iso: &str) -> FfiQueryContext {
    FfiQueryContext {
        locale,
        today_iso: today_iso.to_owned(),
        utc_offset_minutes: 0,
        now_utc_ms: None,
    }
}

fn sample_tasks_schema(
    table_id: TableId,
    col_title: ColumnId,
    col_amount: ColumnId,
    col_due: ColumnId,
    col_status: ColumnId,
) -> Result<SchemaOp, Box<dyn std::error::Error>> {
    Ok(SchemaOp::CreateTable {
        table_id: Some(table_id),
        api_name: ApiName::new("tasks")?,
        display_name: DisplayName::new("Tasks")?,
        description: "FFI integration test table".to_owned(),
        columns: vec![
            ColumnSpec {
                column_id: Some(col_title),
                api_name: ApiName::new("title")?,
                display_name: DisplayName::new("Title")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints {
                    required: Some(Enforcement::Hard),
                    ..ColumnConstraints::default()
                },
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(col_amount),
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
                column_id: Some(col_due),
                api_name: ApiName::new("due_date")?,
                display_name: DisplayName::new("Due Date")?,
                field_type: FieldType::Date,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(col_status),
                api_name: ApiName::new("status")?,
                display_name: DisplayName::new("Status")?,
                field_type: FieldType::SingleSelect,
                type_config: TypeConfig {
                    select_options: vec![
                        SelectOption {
                            id: "open".to_owned(),
                            label: "Open".to_owned(),
                            color_token: Some("primary".to_owned()),
                        },
                        SelectOption {
                            id: "done".to_owned(),
                            label: "Done".to_owned(),
                            color_token: Some("tertiary".to_owned()),
                        },
                    ],
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })
}

/// Builds a minimal stored-entry PKZIP archive with a caller-specified entry name (used to test
/// zip-slip `../` rejection without extra test dependencies).
fn build_single_entry_zip(entry_name: &str, data: &[u8]) -> Vec<u8> {
    let name_bytes = entry_name.as_bytes();
    let name_len = u16::try_from(name_bytes.len()).unwrap_or(0);
    let data_len = u32::try_from(data.len()).unwrap_or(0);
    let crc = crc32_ieee(data);

    let mut buf = Vec::new();
    // Local file header (30 bytes + name + data)
    buf.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
    buf.extend_from_slice(&20_u16.to_le_bytes()); // version needed
    buf.extend_from_slice(&0_u16.to_le_bytes()); // flags
    buf.extend_from_slice(&0_u16.to_le_bytes()); // stored (method 0)
    buf.extend_from_slice(&0_u16.to_le_bytes()); // mod time
    buf.extend_from_slice(&0_u16.to_le_bytes()); // mod date
    buf.extend_from_slice(&crc.to_le_bytes());
    buf.extend_from_slice(&data_len.to_le_bytes());
    buf.extend_from_slice(&data_len.to_le_bytes());
    buf.extend_from_slice(&name_len.to_le_bytes());
    buf.extend_from_slice(&0_u16.to_le_bytes()); // extra len
    buf.extend_from_slice(name_bytes);
    buf.extend_from_slice(data);

    let cd_offset = u32::try_from(buf.len()).unwrap_or(0);
    // Central directory header (46 bytes + name)
    buf.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
    buf.extend_from_slice(&20_u16.to_le_bytes()); // version made by
    buf.extend_from_slice(&20_u16.to_le_bytes()); // version needed
    buf.extend_from_slice(&0_u16.to_le_bytes()); // flags
    buf.extend_from_slice(&0_u16.to_le_bytes()); // method
    buf.extend_from_slice(&0_u16.to_le_bytes()); // mod time
    buf.extend_from_slice(&0_u16.to_le_bytes()); // mod date
    buf.extend_from_slice(&crc.to_le_bytes());
    buf.extend_from_slice(&data_len.to_le_bytes());
    buf.extend_from_slice(&data_len.to_le_bytes());
    buf.extend_from_slice(&name_len.to_le_bytes());
    buf.extend_from_slice(&0_u16.to_le_bytes()); // extra len
    buf.extend_from_slice(&0_u16.to_le_bytes()); // comment len
    buf.extend_from_slice(&0_u16.to_le_bytes()); // disk start
    buf.extend_from_slice(&0_u16.to_le_bytes()); // internal attrs
    buf.extend_from_slice(&0_u32.to_le_bytes()); // external attrs
    buf.extend_from_slice(&0_u32.to_le_bytes()); // local header offset
    buf.extend_from_slice(name_bytes);

    let cd_size = u32::try_from(buf.len())
        .unwrap_or(0)
        .saturating_sub(cd_offset);
    // End of central directory record (22 bytes)
    buf.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    buf.extend_from_slice(&0_u16.to_le_bytes());
    buf.extend_from_slice(&0_u16.to_le_bytes());
    buf.extend_from_slice(&1_u16.to_le_bytes());
    buf.extend_from_slice(&1_u16.to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());
    buf.extend_from_slice(&0_u16.to_le_bytes());
    buf
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[test]
#[allow(clippy::too_many_lines)]
fn lifecycle_schema_dts_and_typed_errors() -> TestResult {
    assert_eq!(protocol_version(), 1);
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("bundle");
    let db_path = db_dir.display().to_string();

    // Missing bundle yields NotFound.
    let missing = SkraSession::open_database(db_path.clone());
    assert!(matches!(missing, Err(ref e) if e.code() == FfiErrorCode::NotFound));

    // Create + duplicate creation check + open + warnings + verify + backup.
    let session =
        SkraSession::create_database(db_path.clone(), "Workspace".to_owned(), FfiLocale::De)?;
    let dup = SkraSession::create_database(db_path.clone(), "Workspace".to_owned(), FfiLocale::De);
    assert!(matches!(dup, Err(ref e) if e.code() == FfiErrorCode::DuplicateName));
    drop(session);

    let session = SkraSession::open_database(db_path)?;
    let warnings: Value = serde_json::from_str(&session.open_warnings_json()?)?;
    assert!(warnings.is_array());

    let verify_val: Value = serde_json::from_str(&session.verify_database_json()?)?;
    assert_eq!(verify_val["ok"], Value::Bool(true));

    let backup_path = tmp.path().join("backup.sqlite");
    session.create_backup(backup_path.display().to_string())?;
    assert!(fs::metadata(&backup_path)?.len() > 0);

    // Schema preview + apply + catalog + `.d.ts`.
    let tid = TableId::new_v7();
    let col_title = ColumnId::new_v7();
    let col_amount = ColumnId::new_v7();
    let col_due = ColumnId::new_v7();
    let col_status = ColumnId::new_v7();
    let create_op = sample_tasks_schema(tid, col_title, col_amount, col_due, col_status)?;
    let create_json = serde_json::to_string(&create_op)?;

    let preview_val: Value =
        serde_json::from_str(&session.preview_schema_op_json(create_json.clone())?)?;
    assert!(preview_val.is_object());
    let _outcome = session.apply_schema_op_json(create_json)?;

    let catalog: CatalogSnapshot = serde_json::from_str(&session.get_catalog_snapshot_json()?)?;
    assert_eq!(catalog.tables.len(), 1);
    assert_eq!(catalog.columns.len(), 4);

    let dts = session.generate_schema_dts()?;
    assert!(dts.contains("export interface TasksRow"));
    assert!(dts.contains("export interface SkraTableMap"));

    // Typed FfiErrorCode::InvalidJson.
    let bad_json = session.execute_command_json("{not-json".to_owned());
    assert!(matches!(bad_json, Err(ref e) if e.code() == FfiErrorCode::InvalidJson));

    // Typed FfiErrorCode::TableNotFound with `table_id` param.
    let unknown_tid = TableId::new_v7();
    let bad_table_query = serde_json::to_string(&QuerySpec {
        table_id: unknown_tid,
        columns: None,
        filter: None,
        sort: Vec::new(),
        pagination: PaginationSpec::default(),
        count_mode: CountMode::None,
        include_deleted: false,
        include_cell_issues: false,
    })?;
    let err = session
        .execute_query_json(bad_table_query, test_ctx(FfiLocale::En, "2026-12-30"), None)
        .err()
        .ok_or("expected TableNotFound error")?;
    assert_eq!(err.code(), FfiErrorCode::TableNotFound);
    assert_eq!(
        err.param("table_id"),
        Some(unknown_tid.to_string().as_str())
    );

    // Typed FfiErrorCode::ValidationFailed with `validation_issues_json` param.
    let invalid_insert = serde_json::to_string(&Command::InsertRecord {
        table_id: tid,
        record_id: Some(RecordId::new_v7()),
        values: BTreeMap::from([(col_amount, CellValue::Decimal("10.00".parse::<Decimal>()?))]),
    })?;
    let val_err = session
        .execute_command_json(invalid_insert)
        .err()
        .ok_or("expected ValidationFailed error")?;
    assert_eq!(val_err.code(), FfiErrorCode::ValidationFailed);
    let issues_raw = val_err
        .param("validation_issues_json")
        .ok_or("missing validation_issues_json param")?;
    let issues: Value = serde_json::from_str(issues_raw)?;
    assert_eq!(issues.as_array().map(Vec::len), Some(1));

    // Typed FfiErrorCode::FormulaCycle when adding cyclic formula columns.
    let col_f1 = ColumnId::new_v7();
    let col_f2 = ColumnId::new_v7();
    let add_f1 = SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(ColumnSpec {
            column_id: Some(col_f1),
            api_name: ApiName::new("f1")?,
            display_name: DisplayName::new("F1")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "dec(row.amount).mul(2)".to_owned(),
                    result_type: FormulaResultType::Decimal,
                    decimal_scale: 2,
                    dependencies: Vec::new(),
                    volatile: false,
                }),
                decimal_scale: 2,
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    };
    session.apply_schema_op_json(serde_json::to_string(&add_f1)?)?;

    let add_f2 = SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(ColumnSpec {
            column_id: Some(col_f2),
            api_name: ApiName::new("f2")?,
            display_name: DisplayName::new("F2")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "dec(row.f1).add(1)".to_owned(),
                    result_type: FormulaResultType::Decimal,
                    decimal_scale: 2,
                    dependencies: Vec::new(),
                    volatile: false,
                }),
                decimal_scale: 2,
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    };
    session.apply_schema_op_json(serde_json::to_string(&add_f2)?)?;

    let cyclic_update = SchemaOp::UpdateColumnConfig {
        table_id: tid,
        column_id: col_f1,
        new_config: TypeConfig {
            formula: Some(FormulaConfig {
                source: "dec(row.f2).add(1)".to_owned(),
                result_type: FormulaResultType::Decimal,
                decimal_scale: 2,
                dependencies: Vec::new(),
                volatile: false,
            }),
            decimal_scale: 2,
            ..TypeConfig::default()
        },
    };
    let cyc_err = session
        .apply_schema_op_json(serde_json::to_string(&cyclic_update)?)
        .err()
        .ok_or("expected FormulaCycle error")?;
    assert_eq!(cyc_err.code(), FfiErrorCode::FormulaCycle);
    assert!(cyc_err.param("cycle_column_ids_json").is_some());

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn commands_queries_search_cancel_and_render_ir() -> TestResult {
    let tmp = TempDir::new()?;
    let session = SkraSession::create_database(
        tmp.path().join("db").display().to_string(),
        "Analytics".to_owned(),
        FfiLocale::De,
    )?;

    let tid = TableId::new_v7();
    let col_title = ColumnId::new_v7();
    let col_amount = ColumnId::new_v7();
    let col_due = ColumnId::new_v7();
    let col_status = ColumnId::new_v7();
    let create_op = sample_tasks_schema(tid, col_title, col_amount, col_due, col_status)?;
    session.apply_schema_op_json(serde_json::to_string(&create_op)?)?;

    // Batched commands insert 2 records + Undo/Redo.
    let rec1 = RecordId::new_v7();
    let rec2 = RecordId::new_v7();
    let batch_cmds = vec![
        Command::InsertRecord {
            table_id: tid,
            record_id: Some(rec1),
            values: BTreeMap::from([
                (col_title, CellValue::Text("Invoice Alpha".to_owned())),
                (col_amount, CellValue::Decimal("120.50".parse()?)),
                (col_due, CellValue::Date(IsoDate::new(2026, 12, 30)?)),
                (col_status, CellValue::SingleSelect("open".to_owned())),
            ]),
        },
        Command::InsertRecord {
            table_id: tid,
            record_id: Some(rec2),
            values: BTreeMap::from([
                (col_title, CellValue::Text("Invoice Beta".to_owned())),
                (col_amount, CellValue::Decimal("279.50".parse()?)),
                (col_due, CellValue::Date(IsoDate::new(2026, 12, 31)?)),
                (col_status, CellValue::SingleSelect("done".to_owned())),
            ]),
        },
    ];
    let batch_res = session.execute_commands_batch_json(serde_json::to_string(&batch_cmds)?)?;
    assert!(batch_res.schema_version >= 1);
    let outcomes: Value = serde_json::from_str(&batch_res.outcomes_json)?;
    assert_eq!(outcomes.as_array().map(Vec::len), Some(2));

    // Unified Undo reverts the entire atomic batch (both rec1 and rec2); Redo restores both.
    let _ = session.undo_json()?;
    let query_spec = QuerySpec {
        table_id: tid,
        columns: None,
        filter: None,
        sort: Vec::new(),
        pagination: PaginationSpec::default(),
        count_mode: CountMode::Exact,
        include_deleted: false,
        include_cell_issues: false,
    };
    let page_after_undo: Value = serde_json::from_str(&session.execute_query_json(
        serde_json::to_string(&query_spec)?,
        test_ctx(FfiLocale::En, "2026-12-30"),
        None,
    )?)?;
    assert_eq!(page_after_undo["rows"].as_array().map(Vec::len), Some(0));

    let _ = session.redo_json()?;
    let page_after_redo: Value = serde_json::from_str(&session.execute_query_json(
        serde_json::to_string(&query_spec)?,
        test_ctx(FfiLocale::En, "2026-12-30"),
        None,
    )?)?;
    assert_eq!(page_after_redo["rows"].as_array().map(Vec::len), Some(2));

    // Pre-cancelled FfiCancelToken aborts query, aggregate, and global search with QueryCancelled.
    let cancel = FfiCancelToken::new();
    assert!(!cancel.is_cancelled());
    cancel.cancel();
    assert!(cancel.is_cancelled());

    let cancelled_q = session.execute_query_json(
        serde_json::to_string(&query_spec)?,
        test_ctx(FfiLocale::En, "2026-12-30"),
        Some(cancel.clone()),
    );
    assert!(matches!(cancelled_q, Err(ref e) if e.code() == FfiErrorCode::QueryCancelled));

    let agg_spec = AggregateSpec {
        table_id: tid,
        filter: None,
        group_by: Vec::new(),
        aggregates: vec![
            AggregateClause {
                alias: "total".to_owned(),
                func: AggregateFunc::Sum(ColumnRef::User(col_amount)),
            },
            AggregateClause {
                alias: "cnt".to_owned(),
                func: AggregateFunc::CountRows,
            },
        ],
        sort: Vec::new(),
        limit: None,
        include_deleted: false,
    };
    let cancelled_agg = session.execute_aggregate_json(
        serde_json::to_string(&agg_spec)?,
        test_ctx(FfiLocale::En, "2026-12-30"),
        Some(cancel.clone()),
    );
    assert!(matches!(cancelled_agg, Err(ref e) if e.code() == FfiErrorCode::QueryCancelled));

    let cancelled_search = session.global_search_json("Alpha".to_owned(), 10, Some(cancel));
    assert!(matches!(cancelled_search, Err(ref e) if e.code() == FfiErrorCode::QueryCancelled));

    // Live Aggregate + Global Search + Quick Filter + Smart Date + Find Mode.
    let agg_res: Value = serde_json::from_str(&session.execute_aggregate_json(
        serde_json::to_string(&agg_spec)?,
        test_ctx(FfiLocale::De, "2026-12-30"),
        None,
    )?)?;
    assert_eq!(
        agg_res["groups"][0]["values"]["cnt"]["value"],
        Value::from(2)
    );

    let hits: Value =
        serde_json::from_str(&session.global_search_json("Alpha".to_owned(), 10, None)?)?;
    assert_eq!(hits.as_array().map(Vec::len), Some(1));

    let qf: Value = serde_json::from_str(&session.parse_quick_filter_json(
        tid.to_string(),
        "status:open amount:>100".to_owned(),
        test_ctx(FfiLocale::En, "2026-12-30"),
    )?)?;
    assert!(qf["filter"].is_object());

    let sd_range: Value = serde_json::from_str(&session.parse_smart_date_json(
        "heute..+7t".to_owned(),
        test_ctx(FfiLocale::De, "2026-12-30"),
    )?)?;
    assert_eq!(sd_range["matched"], Value::Bool(true));
    assert_eq!(
        sd_range["start_iso"],
        Value::String("2026-12-30".to_owned())
    );
    assert_eq!(sd_range["end_iso"], Value::String("2027-01-06".to_owned()));
    assert_eq!(sd_range["is_range"], Value::Bool(true));

    let sd_none: Value = serde_json::from_str(&session.parse_smart_date_json(
        "not-a-date".to_owned(),
        test_ctx(FfiLocale::En, "2026-12-30"),
    )?)?;
    assert_eq!(sd_none["matched"], Value::Bool(false));

    let find_req = FindFormRequest {
        table_id: tid,
        rows: vec![FindFormRow {
            omit: false,
            criteria: BTreeMap::from([(col_amount, ">=100".to_owned())]),
        }],
    };
    let compiled_find: Value = serde_json::from_str(&session.compile_find_form_json(
        serde_json::to_string(&find_req)?,
        test_ctx(FfiLocale::En, "2026-12-30"),
    )?)?;
    assert!(compiled_find.is_object());

    // Views, Dashboards, Import Profiles, Render-IR, Layout Preview & SVG Charts.
    let vid = ViewId::new_v7();
    let view_def = ViewDef {
        id: vid,
        table_id: tid,
        api_name: None,
        name: DisplayName::new("All Tasks")?,
        kind: ViewKind::Grid,
        config: ViewConfig::default(),
        sort_order: 0,
        created_at: 0,
        updated_at: 0,
    };
    session.apply_schema_op_json(serde_json::to_string(&SchemaOp::UpsertView {
        view: Box::new(view_def),
    })?)?;

    let did = DashboardId::new_v7();
    let dash_def = DashboardDef {
        id: did,
        api_name: None,
        name: DisplayName::new("Executive")?,
        description: "Summary".to_owned(),
        config: DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "kpi_sum".to_owned(),
                    title: "Total Revenue".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::KpiCard {
                        table_id: tid,
                        aggregate: AggregateClause {
                            alias: "revenue".to_owned(),
                            func: AggregateFunc::Sum(ColumnRef::User(col_amount)),
                        },
                        filter: None,
                        label: "Revenue".to_owned(),
                        prefix: Some("€".to_owned()),
                        suffix: None,
                        tone: skra_model::SemanticTone::Primary,
                    },
                },
                DashboardWidget {
                    id: "grid_tasks".to_owned(),
                    title: "Task List".to_owned(),
                    rect: WidgetGridRect {
                        x: 4,
                        y: 0,
                        w: 8,
                        h: 4,
                    },
                    kind: WidgetKind::View {
                        view_id: vid,
                        table_id: tid,
                        page_size: 25,
                    },
                },
            ],
            links: Vec::new(),
            global_filters: Vec::new(),
        },
        sort_order: 0,
        created_at: 0,
        updated_at: 0,
    };
    session.apply_schema_op_json(serde_json::to_string(&SchemaOp::UpsertDashboard {
        dashboard: Box::new(dash_def),
    })?)?;

    let pid = ImportProfileId::new_v7();
    let prof_def = ImportProfileDef {
        id: pid,
        table_id: tid,
        api_name: None,
        name: DisplayName::new("CSV Default")?,
        config: ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: skra_model::DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: skra_model::FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: vec![ImportColumnMapping {
                source_header: "title".to_owned(),
                target_column_id: col_title,
                date_format: None,
                fk_lookup_column_id: None,
            }],
        },
        created_at: 0,
        updated_at: 0,
    };
    session.apply_schema_op_json(serde_json::to_string(&SchemaOp::UpsertImportProfile {
        profile: Box::new(prof_def),
    })?)?;

    let views: Value = serde_json::from_str(&session.list_views_json(Some(tid.to_string()))?)?;
    assert_eq!(views.as_array().map(Vec::len), Some(1));
    let dashboards: Value = serde_json::from_str(&session.list_dashboards_json()?)?;
    assert_eq!(dashboards.as_array().map(Vec::len), Some(1));
    let profiles: Value = serde_json::from_str(&session.list_import_profiles_json(None)?)?;
    assert_eq!(profiles.as_array().map(Vec::len), Some(1));

    let ir_json = session.render_dashboard_json(
        did.to_string(),
        serde_json::to_string(&DashboardInteractionState::default())?,
        FfiViewportClass::Expanded,
        test_ctx(FfiLocale::De, "2026-12-30"),
        None,
    )?;
    let ir: DashboardRenderIr = serde_json::from_str(&ir_json)?;
    assert_eq!(ir.widgets.len(), 2);
    assert_eq!(ir.layout.columns, 12);

    let preview_layout: GridLayoutResult =
        serde_json::from_str(&session.preview_dashboard_layout_json(
            did.to_string(),
            "kpi_sum".to_owned(),
            6,
            0,
            Some(6),
            Some(3),
            FfiViewportClass::Compact,
        )?)?;
    assert_eq!(preview_layout.columns, 2);
    assert_eq!(preview_layout.placements.len(), 2);

    let scene = ChartScene {
        kind: ChartKind::Bar,
        width: 320.0,
        height: 180.0,
        title: Some("Q4 <Sales> & Margin".to_owned()),
        primitives: vec![ChartPrimitive::Rect {
            x: 10.0,
            y: 20.0,
            w: 40.0,
            h: 100.0,
            rx: 4.0,
            fill: Some(ChartColorRole::ChartSeries(0)),
            stroke: None,
        }],
        legend: Vec::new(),
        hit_regions: Vec::new(),
        is_empty: false,
    };
    let svg = session.render_chart_svg(serde_json::to_string(&scene)?, FfiChartTheme::Dark)?;
    assert!(svg.starts_with("<svg "));
    assert!(svg.contains("Q4 &lt;Sales&gt; &amp; Margin"));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn blobs_exchange_and_archive_security() -> TestResult {
    let tmp = TempDir::new()?;
    let session = SkraSession::create_database(
        tmp.path().join("db").display().to_string(),
        "Exchange".to_owned(),
        FfiLocale::En,
    )?;

    let tid = TableId::new_v7();
    let col_title = ColumnId::new_v7();
    let col_amount = ColumnId::new_v7();
    let col_due = ColumnId::new_v7();
    let col_status = ColumnId::new_v7();
    let create_op = sample_tasks_schema(tid, col_title, col_amount, col_due, col_status)?;
    session.apply_schema_op_json(serde_json::to_string(&create_op)?)?;

    // Blobs: put, export, verify, GC, symlink rejection.
    let blob_src = tmp.path().join("receipt.txt");
    fs::write(&blob_src, b"skra-blob-payload-bytes")?;
    let hash_hex = session.put_blob_from_path(
        blob_src.display().to_string(),
        "text/plain".to_owned(),
        Some("receipt.txt".to_owned()),
    )?;
    assert_eq!(hash_hex.len(), 64);

    let blob_out = tmp.path().join("exported.txt");
    session.export_blob_to_path(hash_hex, blob_out.display().to_string())?;
    assert_eq!(fs::read(&blob_out)?, b"skra-blob-payload-bytes");

    #[cfg(unix)]
    {
        let sym = tmp.path().join("sym.txt");
        std::os::unix::fs::symlink(&blob_src, &sym)?;
        let sym_err = session
            .put_blob_from_path(sym.display().to_string(), "text/plain".to_owned(), None)
            .err()
            .ok_or("expected ArchiveSecurityError on symlink")?;
        assert_eq!(sym_err.code(), FfiErrorCode::ArchiveSecurityError);
    }

    let reclaimed = session.gc_blobs()?;
    assert!(reclaimed >= u64::try_from(b"skra-blob-payload-bytes".len()).unwrap_or(0));

    // CSV preview (leading-zero protection) + transactional import + CSV/XLSX/JSON/NDJSON exports.
    let csv_in = tmp.path().join("tasks.csv");
    fs::write(
        &csv_in,
        "title,amount,due_date,zip\nOrder 1,42.50,2026-12-30,01234\nOrder 2,99.00,2026-12-31,09876\n",
    )?;
    let preview: Value = serde_json::from_str(&session.preview_tabular_import_json(
        csv_in.display().to_string(),
        FfiImportFormat::Csv,
        None,
        None,
        true,
        20,
    )?)?;
    assert_eq!(
        preview["columns"][3]["has_leading_zeros"],
        Value::Bool(true)
    );
    assert_eq!(
        preview["columns"][3]["inferred_type"],
        Value::String("text".to_owned())
    );

    let import_cfg = ImportProfileConfig {
        format: ImportFormat::Csv,
        delimiter: Some(','),
        has_header: true,
        sheet_name: None,
        date_format: skra_model::DateFormatHint::IsoYmd,
        upsert_mode: ImportUpsertMode::Upsert,
        upsert_key_columns: vec![col_title],
        fk_policy: skra_model::FkLookupPolicy::QuarantineMissing,
        error_policy: ImportErrorPolicy::QuarantineCell,
        mappings: vec![
            ImportColumnMapping {
                source_header: "title".to_owned(),
                target_column_id: col_title,
                date_format: None,
                fk_lookup_column_id: None,
            },
            ImportColumnMapping {
                source_header: "amount".to_owned(),
                target_column_id: col_amount,
                date_format: None,
                fk_lookup_column_id: None,
            },
            ImportColumnMapping {
                source_header: "due_date".to_owned(),
                target_column_id: col_due,
                date_format: None,
                fk_lookup_column_id: None,
            },
        ],
    };
    let report: Value = serde_json::from_str(&session.run_tabular_import_json(
        tid.to_string(),
        csv_in.display().to_string(),
        serde_json::to_string(&import_cfg)?,
    )?)?;
    assert_eq!(report["inserted_rows"], Value::from(2));

    let csv_out = tmp.path().join("out.csv");
    let xlsx_out = tmp.path().join("out.xlsx");
    let json_out = tmp.path().join("out.json");
    let ndjson_out = tmp.path().join("out.ndjson");
    assert_eq!(
        session.export_table_to_path(
            tid.to_string(),
            csv_out.display().to_string(),
            FfiExportFormat::Csv,
            None
        )?,
        2
    );
    assert_eq!(
        session.export_table_to_path(
            tid.to_string(),
            xlsx_out.display().to_string(),
            FfiExportFormat::Xlsx,
            None
        )?,
        2
    );
    assert_eq!(
        session.export_table_to_path(
            tid.to_string(),
            json_out.display().to_string(),
            FfiExportFormat::Json,
            None
        )?,
        2
    );
    assert_eq!(
        session.export_table_to_path(
            tid.to_string(),
            ndjson_out.display().to_string(),
            FfiExportFormat::Ndjson,
            None
        )?,
        2
    );

    let flat_out = tmp.path().join("flat.sqlite");
    session.export_flat_sqlite(flat_out.display().to_string())?;
    assert!(fs::metadata(&flat_out)?.len() > 0);

    let dump_json = session.export_schema_dump_json()?;
    assert!(dump_json.contains("\"tasks\""));

    // `.skra` archive export & import roundtrip.
    let archive_path = tmp.path().join("portable.skra");
    let summary: Value = serde_json::from_str(
        &session.export_skra_archive_json(archive_path.display().to_string())?,
    )?;
    assert!(summary["archive_bytes"].as_u64().unwrap_or(0) > 0);

    let restored_dir = tmp.path().join("restored");
    let restored = SkraSession::import_skra_archive_to_dir(
        archive_path.display().to_string(),
        restored_dir.display().to_string(),
    )?;
    let restored_cat: CatalogSnapshot =
        serde_json::from_str(&restored.get_catalog_snapshot_json()?)?;
    assert_eq!(restored_cat.tables.len(), 1);

    // Malicious zip-slip archive triggers ArchiveSecurityError.
    let evil_zip = tmp.path().join("evil.skra");
    fs::write(&evil_zip, build_single_entry_zip("../pwn.txt", b"boom"))?;
    let evil_res = SkraSession::import_skra_archive_to_dir(
        evil_zip.display().to_string(),
        tmp.path().join("evil-dest").display().to_string(),
    );
    assert!(matches!(evil_res, Err(ref e) if e.code() == FfiErrorCode::ArchiveSecurityError));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn sync_keygen_pairing_convergence_and_conflict_resolution() -> TestResult {
    let tmp = TempDir::new()?;
    let sync_dir = tmp.path().join("sync-store");
    let key_a = tmp.path().join("key-a.txt");
    let key_b = tmp.path().join("key-b.txt");

    // 1. Key generation + pairing payload encode/decode roundtrip.
    generate_sync_key_file(key_a.display().to_string())?;
    let dir_a = tmp.path().join("peer-a");
    let dir_b = tmp.path().join("peer-b");

    let session_a = SkraSession::create_database(
        dir_a.display().to_string(),
        "Shared".to_owned(),
        FfiLocale::En,
    )?;
    let db_id = skra_storage::read_manifest(&dir_a)?.db_id;

    let pairing =
        encode_pairing_payload_from_key_file(db_id.to_string(), key_a.display().to_string())?;
    assert_eq!(pairing.db_id, db_id.to_string());
    assert!(pairing.encoded_payload.starts_with("skra-pair-v1:"));

    let decoded_db_id =
        decode_pairing_payload_to_key_file(pairing.encoded_payload, key_b.display().to_string())?;
    assert_eq!(decoded_db_id, db_id.to_string());

    // Create Peer B joined to the same `db_id` with its own distinct NodeId.
    let mut cfg_b = CreateConfig::new("Shared");
    cfg_b.db_id = Some(db_id);
    cfg_b.local_node_id = NodeId::new("peer-b");
    let db_b = Database::create(&dir_b, &cfg_b)?;
    drop(db_b);
    let session_b = SkraSession::open_database(dir_b.display().to_string())?;

    // 2. Peer A creates table + record and syncs to folder; Peer B pulls and converges.
    let tid = TableId::new_v7();
    let col_title = ColumnId::new_v7();
    let col_amount = ColumnId::new_v7();
    let col_due = ColumnId::new_v7();
    let col_status = ColumnId::new_v7();
    let rec_id = RecordId::new_v7();

    session_a.apply_schema_op_json(serde_json::to_string(&sample_tasks_schema(
        tid, col_title, col_amount, col_due, col_status,
    )?)?)?;
    session_a.execute_command_json(serde_json::to_string(&Command::InsertRecord {
        table_id: tid,
        record_id: Some(rec_id),
        values: BTreeMap::from([(col_title, CellValue::Text("Initial".to_owned()))]),
    })?)?;

    let sum_a = session_a.sync_local_folder_json(
        sync_dir.display().to_string(),
        key_a.display().to_string(),
        FfiSyncBlobMode::Eager,
        false,
        false,
    )?;
    assert!(sum_a.pushed_ops >= 2);

    let sum_b = session_b.sync_local_folder_json(
        sync_dir.display().to_string(),
        key_b.display().to_string(),
        FfiSyncBlobMode::Eager,
        false,
        false,
    )?;
    assert!(sum_b.pulled_ops >= 2);

    // 3. Concurrent edits on the same cell create a preserved conflict; resolve via FFI.
    session_a.execute_command_json(serde_json::to_string(&Command::UpdateRecord {
        table_id: tid,
        record_id: rec_id,
        patch: BTreeMap::from([(col_title, CellValue::Text("Edit A".to_owned()))]),
    })?)?;
    session_b.execute_command_json(serde_json::to_string(&Command::UpdateRecord {
        table_id: tid,
        record_id: rec_id,
        patch: BTreeMap::from([(col_title, CellValue::Text("Edit B".to_owned()))]),
    })?)?;

    let _ = session_a.sync_local_folder_json(
        sync_dir.display().to_string(),
        key_a.display().to_string(),
        FfiSyncBlobMode::Eager,
        false,
        false,
    )?;
    let merge_b = session_b.sync_local_folder_json(
        sync_dir.display().to_string(),
        key_b.display().to_string(),
        FfiSyncBlobMode::Eager,
        false,
        false,
    )?;
    assert!(merge_b.conflicts_recorded >= 1);

    let open_conflicts: Value = serde_json::from_str(&session_b.list_conflicts_json(true)?)?;
    let conflict_id = open_conflicts[0]["id"]
        .as_str()
        .ok_or("expected open conflict id")?
        .to_owned();
    let updated_status: Value = serde_json::from_str(
        &session_b.resolve_conflict_json(conflict_id, FfiConflictResolution::RestoreLoser)?,
    )?;
    assert_eq!(updated_status["open_conflicts"], Value::from(0));

    let status_check: Value = serde_json::from_str(&session_b.sync_status_json()?)?;
    assert_eq!(status_check["open_conflicts"], Value::from(0));

    // Reject sync_dir overlapping live DB directory.
    let overlap_err = session_a.sync_local_folder_json(
        dir_a.display().to_string(),
        key_a.display().to_string(),
        FfiSyncBlobMode::Lazy,
        false,
        false,
    );
    assert!(matches!(overlap_err, Err(ref e) if e.code() == FfiErrorCode::InvalidInput));

    Ok(())
}

#[cfg(feature = "bindgen-cli")]
#[test]
fn uniffi_bindgen_generates_clean_kotlin_bindings_when_cdylib_present() -> TestResult {
    let bindgen_bin = Path::new(env!("CARGO_BIN_EXE_uniffi-bindgen"));
    let Some(debug_dir) = bindgen_bin.parent() else {
        return Err("missing target bin parent dir".into());
    };
    let lib_name = if cfg!(target_os = "macos") {
        "libskra_ffi.dylib"
    } else if cfg!(target_os = "windows") {
        "skra_ffi.dll"
    } else {
        "libskra_ffi.so"
    };
    let lib_path = debug_dir.join(lib_name);
    if !lib_path.is_file() {
        // Integration test builds only rlib + bin unless `cargo build -p skra-ffi --lib` ran first;
        // `cargo xtask check-ffi-bindings` and CI always build the cdylib and run full generation.
        return Ok(());
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or("cannot locate workspace root")?;
    let out_dir = TempDir::new()?;

    let output = ProcessCommand::new(bindgen_bin)
        .current_dir(workspace_root)
        .args(["generate", "--no-format", "--library"])
        .arg(&lib_path)
        .args(["--language", "kotlin", "--out-dir"])
        .arg(out_dir.path())
        .output()?;
    assert!(
        output.status.success(),
        "uniffi-bindgen failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let kt_path = out_dir
        .path()
        .join("uniffi")
        .join("skra_ffi")
        .join("skra_ffi.kt");
    let kt_src = fs::read_to_string(&kt_path)?;
    assert!(kt_src.contains("package uniffi.skra_ffi"));
    assert!(kt_src.contains("class SkraSession"));
    assert!(kt_src.contains("class FfiCancelToken"));
    assert!(kt_src.contains("enum class FfiErrorCode"));
    assert!(kt_src.contains("fun `protocolVersion`("));

    Ok(())
}
