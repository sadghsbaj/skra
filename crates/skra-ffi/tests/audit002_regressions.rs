//! Audit 002 Wave 2 regression tests for `skra-ffi`:
//! atomic batch rollback + cap, concurrent sync serialization, filtered tabular exports across
//! CSV/XLSX/JSON/NDJSON, dashboard layout preview matrix, concurrent & dashboard cancellation,
//! timezone-aware `FfiQueryContext` + volatile `now()`, structured `FfiError` params & path
//! sanitization, and streaming external blob FFI + security guards.

#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use serde_json::Value;
use skra_ffi::{
    FfiCancelToken, FfiError, FfiErrorCode, FfiExportFormat, FfiLocale, FfiQueryContext,
    FfiSyncBlobMode, FfiViewportClass, SkraSession, decode_pairing_payload_to_key_file,
    encode_pairing_payload_from_key_file, generate_sync_key_file,
};
use skra_model::{
    AggregateClause, AggregateFunc, ApiName, CellValue, CmpOp, ColumnConstraints, ColumnId,
    ColumnRef, ColumnSpec, Command, CountMode, CsvExportOptions, DashboardConfig, DashboardDef,
    DashboardId, DashboardWidget, Decimal, DisplayName, Enforcement, ExportFormat, FieldType,
    FilterExpr, FilterValue, FormulaConfig, FormulaResultType, IsoDate, NodeId, PaginationSpec,
    Predicate, QuerySpec, RecordId, RelativeDateSpec, SchemaOp, SelectOption, SemanticTone,
    TableId, TabularExportOptions, TypeConfig, ViewConfig, ViewDef, ViewId, ViewKind,
    WidgetGridRect, WidgetKind,
};
use skra_query::QueryError;
use skra_render::{DashboardInteractionState, GridLayoutResult};
use skra_storage::{CreateConfig, Database, StorageError};
use skra_sync::SyncError;
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn ctx_en(today_iso: &str) -> FfiQueryContext {
    FfiQueryContext {
        locale: FfiLocale::En,
        today_iso: today_iso.to_owned(),
        utc_offset_minutes: 0,
        now_utc_ms: None,
    }
}

struct TasksSchema {
    tid: TableId,
    col_title: ColumnId,
    col_amount: ColumnId,
    col_status: ColumnId,
    col_ts: ColumnId,
}

fn create_tasks_table(session: &SkraSession) -> Result<TasksSchema, Box<dyn std::error::Error>> {
    let tid = TableId::new_v7();
    let col_title = ColumnId::new_v7();
    let col_amount = ColumnId::new_v7();
    let col_status = ColumnId::new_v7();
    let col_ts = ColumnId::new_v7();

    let op = SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("tasks")?,
        display_name: DisplayName::new("Tasks")?,
        description: "Audit 002 FFI regression table".to_owned(),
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
                    ..TypeConfig::default()
                },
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
                            color_token: None,
                        },
                        SelectOption {
                            id: "done".to_owned(),
                            label: "Done".to_owned(),
                            color_token: None,
                        },
                    ],
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(col_ts),
                api_name: ApiName::new("occurred_at")?,
                display_name: DisplayName::new("Occurred At")?,
                field_type: FieldType::DateTime,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    };
    session.apply_schema_op_json(serde_json::to_string(&op)?)?;
    Ok(TasksSchema {
        tid,
        col_title,
        col_amount,
        col_status,
        col_ts,
    })
}

#[test]
fn batch_mid_failure_rolls_back_atomically_and_over_cap_rejected() -> TestResult {
    let tmp = TempDir::new()?;
    let session = SkraSession::create_database(
        tmp.path().join("db").display().to_string(),
        "BatchRollback".to_owned(),
        FfiLocale::En,
    )?;
    let TasksSchema {
        tid,
        col_title,
        col_amount,
        ..
    } = create_tasks_table(&session)?;

    // Command #1 is valid; Command #2 omits hard-required `title` -> entire batch MUST roll back!
    let cmds = vec![
        Command::InsertRecord {
            table_id: tid,
            record_id: Some(RecordId::new_v7()),
            values: BTreeMap::from([
                (col_title, CellValue::Text("MustNotPersist".to_owned())),
                (col_amount, CellValue::Decimal("10.00".parse::<Decimal>()?)),
            ]),
        },
        Command::InsertRecord {
            table_id: tid,
            record_id: Some(RecordId::new_v7()),
            values: BTreeMap::from([(col_amount, CellValue::Decimal("20.00".parse::<Decimal>()?))]),
        },
    ];
    let err = session
        .execute_commands_batch_json(serde_json::to_string(&cmds)?)
        .err()
        .ok_or("expected ValidationFailed on command #2")?;
    assert_eq!(err.code(), FfiErrorCode::ValidationFailed);

    // Verify command #1 was NOT committed.
    let spec = QuerySpec {
        table_id: tid,
        columns: None,
        filter: None,
        sort: Vec::new(),
        pagination: PaginationSpec::default(),
        count_mode: CountMode::Exact,
        include_deleted: false,
        include_cell_issues: false,
    };
    let page: Value = serde_json::from_str(&session.execute_query_json(
        serde_json::to_string(&spec)?,
        ctx_en("2026-12-30"),
        None,
    )?)?;
    assert_eq!(page["rows"].as_array().map(Vec::len), Some(0));

    // Batch exceeding 500 cap is rejected up front.
    let oversized: Vec<Command> = (0..501)
        .map(|i| Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(col_title, CellValue::Text(format!("Row {i}")))]),
        })
        .collect();
    let cap_err = session
        .execute_commands_batch_json(serde_json::to_string(&oversized)?)
        .err()
        .ok_or("expected InvalidInput for batch > 500")?;
    assert_eq!(cap_err.code(), FfiErrorCode::InvalidInput);
    assert_eq!(cap_err.param("reason"), Some("batch_too_large"));

    // Mixing non-batchable Undo with InsertRecord is rejected cleanly without partial commit.
    let mixed = vec![
        Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(col_title, CellValue::Text("NoMix".to_owned()))]),
        },
        Command::Undo,
    ];
    let mix_err = session
        .execute_commands_batch_json(serde_json::to_string(&mixed)?)
        .err()
        .ok_or("expected InvalidInput for non-batchable command")?;
    assert_eq!(mix_err.code(), FfiErrorCode::InvalidInput);
    assert_eq!(mix_err.param("reason"), Some("command_not_batchable"));

    let page2: Value = serde_json::from_str(&session.execute_query_json(
        serde_json::to_string(&spec)?,
        ctx_en("2026-12-30"),
        None,
    )?)?;
    assert_eq!(page2["rows"].as_array().map(Vec::len), Some(0));
    Ok(())
}

#[test]
fn concurrent_sync_local_folder_serializes_without_race_or_corruption() -> TestResult {
    let tmp = TempDir::new()?;
    let sync_dir = tmp.path().join("sync");
    let key_a = tmp.path().join("key-a.key");
    let key_b = tmp.path().join("key-b.key");
    let dir_a = tmp.path().join("peer-a");
    let dir_b = tmp.path().join("peer-b");

    generate_sync_key_file(key_a.display().to_string())?;
    let session_a = SkraSession::create_database(
        dir_a.display().to_string(),
        "ConcurrentSync".to_owned(),
        FfiLocale::En,
    )?;
    let db_id = skra_storage::read_manifest(&dir_a)?.db_id;
    let pairing =
        encode_pairing_payload_from_key_file(db_id.to_string(), key_a.display().to_string())?;
    let _ =
        decode_pairing_payload_to_key_file(pairing.encoded_payload, key_b.display().to_string())?;

    let mut cfg_b = CreateConfig::new("ConcurrentSync");
    cfg_b.db_id = Some(db_id);
    cfg_b.local_node_id = NodeId::new("peer-b-concurrent");
    let db_b = Database::create(&dir_b, &cfg_b)?;
    drop(db_b);
    let session_b = SkraSession::open_database(dir_b.display().to_string())?;

    let TasksSchema { tid, col_title, .. } = create_tasks_table(&session_a)?;

    // Spawn 2 threads hammering `sync_local_folder_json` concurrently while writing records.
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for worker in 0..2 {
        let sess = Arc::clone(&session_a);
        let b = Arc::clone(&barrier);
        let sdir = sync_dir.display().to_string();
        let kpath = key_a.display().to_string();
        handles.push(thread::spawn(move || -> Result<(), String> {
            b.wait();
            for round in 0..5 {
                let cmd = Command::InsertRecord {
                    table_id: tid,
                    record_id: Some(RecordId::new_v7()),
                    values: BTreeMap::from([(
                        col_title,
                        CellValue::Text(format!("w{worker}-r{round}")),
                    )]),
                };
                let cmd_json = serde_json::to_string(&cmd).map_err(|e| e.to_string())?;
                let _ = sess
                    .execute_command_json(cmd_json)
                    .map_err(|e| e.to_string())?;
                let _ = sess
                    .sync_local_folder_json(
                        sdir.clone(),
                        kpath.clone(),
                        FfiSyncBlobMode::Eager,
                        false,
                        false,
                    )
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        }));
    }

    for h in handles {
        let res = h.join().map_err(|_| "sync worker panicked")?;
        res?;
    }

    // Final sync pass on A (if any tail op) and pull on B; B must observe all 10 records cleanly.
    let _ = session_a.sync_local_folder_json(
        sync_dir.display().to_string(),
        key_a.display().to_string(),
        FfiSyncBlobMode::Eager,
        false,
        false,
    )?;
    let _ = session_b.sync_local_folder_json(
        sync_dir.display().to_string(),
        key_b.display().to_string(),
        FfiSyncBlobMode::Eager,
        false,
        false,
    )?;

    let spec = QuerySpec {
        table_id: tid,
        columns: None,
        filter: None,
        sort: Vec::new(),
        pagination: PaginationSpec::default(),
        count_mode: CountMode::Exact,
        include_deleted: false,
        include_cell_issues: false,
    };
    let page_b: Value = serde_json::from_str(&session_b.execute_query_json(
        serde_json::to_string(&spec)?,
        ctx_en("2026-12-30"),
        None,
    )?)?;
    assert_eq!(page_b["rows"].as_array().map(Vec::len), Some(10));

    let verify_b: Value = serde_json::from_str(&session_b.verify_database_json()?)?;
    assert_eq!(verify_b["ok"], Value::Bool(true));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn filtered_export_across_all_tabular_formats_and_options_validation() -> TestResult {
    let tmp = TempDir::new()?;
    let session = SkraSession::create_database(
        tmp.path().join("db").display().to_string(),
        "FilteredExport".to_owned(),
        FfiLocale::En,
    )?;
    let TasksSchema {
        tid,
        col_title,
        col_amount,
        col_status,
        ..
    } = create_tasks_table(&session)?;

    let rows = [
        ("Alpha", "50.00", "open"),
        ("Beta", "200.00", "done"),
        ("Gamma", "300.00", "open"),
    ];
    let batch: Vec<Command> = rows
        .iter()
        .map(
            |(title, amt, status)| -> Result<Command, Box<dyn std::error::Error>> {
                Ok(Command::InsertRecord {
                    table_id: tid,
                    record_id: Some(RecordId::new_v7()),
                    values: BTreeMap::from([
                        (col_title, CellValue::Text((*title).to_owned())),
                        (col_amount, CellValue::Decimal(amt.parse()?)),
                        (col_status, CellValue::SingleSelect((*status).to_owned())),
                    ]),
                })
            },
        )
        .collect::<Result<_, _>>()?;
    let _ = session.execute_commands_batch_json(serde_json::to_string(&batch)?)?;

    // Filter: status == "open" AND amount >= 100 -> matches ONLY "Gamma"!
    let filter = FilterExpr::And(vec![
        FilterExpr::Predicate(Predicate::SelectEq {
            column: col_status,
            option_id: "open".to_owned(),
        }),
        FilterExpr::Predicate(Predicate::Compare {
            column: ColumnRef::User(col_amount),
            op: CmpOp::Gte,
            value: FilterValue::Decimal("100.00".parse()?),
        }),
    ]);

    let make_opts = |format: ExportFormat| -> Result<String, serde_json::Error> {
        serde_json::to_string(&TabularExportOptions {
            table_id: tid,
            format,
            columns: Some(vec![col_title, col_amount, col_status]),
            filter: Some(filter.clone()),
            sorts: Vec::new(),
            include_deleted: false,
            csv: CsvExportOptions::default(),
            sheet_name: Some("Filtered".to_owned()),
        })
    };

    // 1. Filtered CSV
    let csv_out = tmp.path().join("filtered.csv");
    let csv_count = session.export_table_to_path(
        tid.to_string(),
        csv_out.display().to_string(),
        FfiExportFormat::Csv,
        Some(make_opts(ExportFormat::Csv)?),
    )?;
    assert_eq!(csv_count, 1);
    let csv_body = fs::read_to_string(&csv_out)?;
    assert!(csv_body.contains("Gamma"));
    assert!(!csv_body.contains("Alpha"));
    assert!(!csv_body.contains("Beta"));

    // 2. Filtered XLSX
    let xlsx_out = tmp.path().join("filtered.xlsx");
    let xlsx_count = session.export_table_to_path(
        tid.to_string(),
        xlsx_out.display().to_string(),
        FfiExportFormat::Xlsx,
        Some(make_opts(ExportFormat::Xlsx)?),
    )?;
    assert_eq!(xlsx_count, 1);
    let xlsx_parsed = skra_storage::exchange::read_xlsx_path(&xlsx_out, Some("Filtered"), true)?;
    assert_eq!(xlsx_parsed.rows.len(), 1);
    assert_eq!(xlsx_parsed.rows[0][0], "Gamma");

    // 3. Filtered JSON
    let json_out = tmp.path().join("filtered.json");
    let json_count = session.export_table_to_path(
        tid.to_string(),
        json_out.display().to_string(),
        FfiExportFormat::Json,
        Some(make_opts(ExportFormat::Json)?),
    )?;
    assert_eq!(json_count, 1);
    let json_val: Value = serde_json::from_str(&fs::read_to_string(&json_out)?)?;
    assert_eq!(json_val.as_array().map(Vec::len), Some(1));
    assert_eq!(json_val[0]["title"], Value::String("Gamma".to_owned()));

    // 4. Filtered NDJSON
    let ndjson_out = tmp.path().join("filtered.ndjson");
    let ndjson_count = session.export_table_to_path(
        tid.to_string(),
        ndjson_out.display().to_string(),
        FfiExportFormat::Ndjson,
        Some(make_opts(ExportFormat::Ndjson)?),
    )?;
    assert_eq!(ndjson_count, 1);
    let ndjson_raw = fs::read_to_string(&ndjson_out)?;
    let ndjson_lines: Vec<&str> = ndjson_raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(ndjson_lines.len(), 1);
    let line_val: Value = serde_json::from_str(ndjson_lines[0])?;
    assert_eq!(line_val["title"], Value::String("Gamma".to_owned()));

    // Backward-compatible standalone CsvExportOptions still works on CSV.
    let csv_legacy = tmp.path().join("legacy.csv");
    let legacy_opts = serde_json::to_string(&CsvExportOptions {
        delimiter: ';',
        include_bom: true,
        ..CsvExportOptions::default()
    })?;
    let legacy_count = session.export_table_to_path(
        tid.to_string(),
        csv_legacy.display().to_string(),
        FfiExportFormat::Csv,
        Some(legacy_opts),
    )?;
    assert_eq!(legacy_count, 3);
    let legacy_bytes = fs::read(&csv_legacy)?;
    assert!(legacy_bytes.starts_with(&[0xEF, 0xBB, 0xBF]));

    // Malformed options_json MUST be rejected across ALL 4 tabular formats (including JSON/NDJSON).
    for (fmt, fname) in [
        (FfiExportFormat::Csv, "bad.csv"),
        (FfiExportFormat::Xlsx, "bad.xlsx"),
        (FfiExportFormat::Json, "bad.json"),
        (FfiExportFormat::Ndjson, "bad.ndjson"),
    ] {
        let bad_err = session
            .export_table_to_path(
                tid.to_string(),
                tmp.path().join(fname).display().to_string(),
                fmt,
                Some("{malformed".to_owned()),
            )
            .err()
            .ok_or("expected InvalidJson for malformed options_json")?;
        assert_eq!(bad_err.code(), FfiErrorCode::InvalidJson);
        assert!(bad_err.param("line").is_some());
        assert!(bad_err.param("column").is_some());
    }

    // Mismatched table_id inside options_json MUST be rejected across ALL 4 tabular formats.
    let other_tid = TableId::new_v7();
    for (fmt, model_fmt, fname) in [
        (FfiExportFormat::Csv, ExportFormat::Csv, "mis.csv"),
        (FfiExportFormat::Xlsx, ExportFormat::Xlsx, "mis.xlsx"),
        (FfiExportFormat::Json, ExportFormat::Json, "mis.json"),
        (FfiExportFormat::Ndjson, ExportFormat::Ndjson, "mis.ndjson"),
    ] {
        let mismatched = serde_json::to_string(&TabularExportOptions {
            table_id: other_tid,
            format: model_fmt,
            columns: None,
            filter: None,
            sorts: Vec::new(),
            include_deleted: false,
            csv: CsvExportOptions::default(),
            sheet_name: None,
        })?;
        let mis_err = session
            .export_table_to_path(
                tid.to_string(),
                tmp.path().join(fname).display().to_string(),
                fmt,
                Some(mismatched),
            )
            .err()
            .ok_or("expected InvalidInput for mismatched table_id")?;
        assert_eq!(mis_err.code(), FfiErrorCode::InvalidInput);
        assert_eq!(mis_err.param("reason"), Some("table_id_mismatch"));
    }

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn preview_dashboard_layout_error_and_mode_matrix() -> TestResult {
    let tmp = TempDir::new()?;
    let session = SkraSession::create_database(
        tmp.path().join("db").display().to_string(),
        "LayoutMatrix".to_owned(),
        FfiLocale::En,
    )?;
    let TasksSchema {
        tid, col_amount, ..
    } = create_tasks_table(&session)?;

    let vid = ViewId::new_v7();
    session.apply_schema_op_json(serde_json::to_string(&SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: vid,
            table_id: tid,
            api_name: None,
            name: DisplayName::new("Main View")?,
            kind: ViewKind::Grid,
            config: ViewConfig::default(),
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
        }),
    })?)?;

    let did = DashboardId::new_v7();
    let dash = DashboardDef {
        id: did,
        api_name: None,
        name: DisplayName::new("Ops")?,
        description: String::new(),
        config: DashboardConfig {
            widgets: vec![
                DashboardWidget {
                    id: "w_kpi".to_owned(),
                    title: "KPI".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::KpiCard {
                        table_id: tid,
                        aggregate: AggregateClause {
                            alias: "sum".to_owned(),
                            func: AggregateFunc::Sum(ColumnRef::User(col_amount)),
                        },
                        filter: None,
                        label: "Total".to_owned(),
                        prefix: None,
                        suffix: None,
                        tone: SemanticTone::Primary,
                    },
                },
                DashboardWidget {
                    id: "w_view".to_owned(),
                    title: "List".to_owned(),
                    rect: WidgetGridRect {
                        x: 4,
                        y: 0,
                        w: 8,
                        h: 4,
                    },
                    kind: WidgetKind::View {
                        view_id: vid,
                        table_id: tid,
                        page_size: 20,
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
        dashboard: Box::new(dash),
    })?)?;

    // Unknown dashboard -> DashboardNotFound
    let unknown_dash = DashboardId::new_v7();
    let err = session
        .preview_dashboard_layout_json(
            unknown_dash.to_string(),
            "w_kpi".to_owned(),
            0,
            0,
            None,
            None,
            FfiViewportClass::Expanded,
        )
        .err()
        .ok_or("expected DashboardNotFound")?;
    assert_eq!(err.code(), FfiErrorCode::DashboardNotFound);

    // Unknown widget across all resize/move branches -> NotFound
    for (nw, nh) in [
        (None, None),
        (Some(4), None),
        (None, Some(3)),
        (Some(4), Some(3)),
    ] {
        let w_err = session
            .preview_dashboard_layout_json(
                did.to_string(),
                "no_such_widget".to_owned(),
                0,
                0,
                nw,
                nh,
                FfiViewportClass::Expanded,
            )
            .err()
            .ok_or("expected NotFound for unknown widget")?;
        assert_eq!(w_err.code(), FfiErrorCode::NotFound);
        assert_eq!(w_err.param("entity"), Some("widget"));
    }

    // Invalid dimensions: new_w = 0, new_w = 13, new_h = 0 -> InvalidInput (invalid_geometry)
    for (nw, nh) in [(Some(0), None), (Some(13), None), (None, Some(0))] {
        let dim_err = session
            .preview_dashboard_layout_json(
                did.to_string(),
                "w_kpi".to_owned(),
                0,
                0,
                nw,
                nh,
                FfiViewportClass::Expanded,
            )
            .err()
            .ok_or("expected InvalidInput for invalid geometry")?;
        assert_eq!(dim_err.code(), FfiErrorCode::InvalidInput);
        assert_eq!(dim_err.param("reason"), Some("invalid_geometry"));
    }

    // Move-only (None, None) on Expanded viewport
    let moved: GridLayoutResult = serde_json::from_str(&session.preview_dashboard_layout_json(
        did.to_string(),
        "w_kpi".to_owned(),
        8,
        5,
        None,
        None,
        FfiViewportClass::Expanded,
    )?)?;
    assert_eq!(moved.columns, 12);
    let placed_moved = moved
        .placements
        .iter()
        .find(|p| p.widget_id == "w_kpi")
        .ok_or("missing w_kpi placement")?;
    assert_eq!(placed_moved.rect.w, 4);
    assert_eq!(placed_moved.rect.h, 2);
    assert_eq!(placed_moved.rect.x, 8);

    // Single-axis width resize (Some(6), None) preserves h = 2
    let resized_w: GridLayoutResult =
        serde_json::from_str(&session.preview_dashboard_layout_json(
            did.to_string(),
            "w_kpi".to_owned(),
            0,
            0,
            Some(6),
            None,
            FfiViewportClass::Expanded,
        )?)?;
    let placed_w = resized_w
        .placements
        .iter()
        .find(|p| p.widget_id == "w_kpi")
        .ok_or("missing w_kpi placement")?;
    assert_eq!(placed_w.rect.w, 6);
    assert_eq!(placed_w.rect.h, 2);

    // Single-axis height resize (None, Some(5)) preserves w = 4
    let resized_h: GridLayoutResult =
        serde_json::from_str(&session.preview_dashboard_layout_json(
            did.to_string(),
            "w_kpi".to_owned(),
            0,
            0,
            None,
            Some(5),
            FfiViewportClass::Expanded,
        )?)?;
    let placed_h = resized_h
        .placements
        .iter()
        .find(|p| p.widget_id == "w_kpi")
        .ok_or("missing w_kpi placement")?;
    assert_eq!(placed_h.rect.w, 4);
    assert_eq!(placed_h.rect.h, 5);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn concurrent_mid_query_cancel_and_dashboard_cancellation() -> TestResult {
    let tmp = TempDir::new()?;
    let session = SkraSession::create_database(
        tmp.path().join("db").display().to_string(),
        "CancelTest".to_owned(),
        FfiLocale::En,
    )?;
    let TasksSchema {
        tid,
        col_title,
        col_amount,
        ..
    } = create_tasks_table(&session)?;

    // Seed 250 rows in one atomic batch.
    let batch: Vec<Command> = (0..250)
        .map(|i| -> Result<Command, Box<dyn std::error::Error>> {
            Ok(Command::InsertRecord {
                table_id: tid,
                record_id: Some(RecordId::new_v7()),
                values: BTreeMap::from([
                    (
                        col_title,
                        CellValue::Text(format!("Cancelable task item number {i:04}")),
                    ),
                    (
                        col_amount,
                        CellValue::Decimal(Decimal::new(i128::from(i) * 100, 2)?),
                    ),
                ]),
            })
        })
        .collect::<Result<_, _>>()?;
    let _ = session.execute_commands_batch_json(serde_json::to_string(&batch)?)?;

    // Dashboard cancellation with FfiCancelToken.
    let did = DashboardId::new_v7();
    session.apply_schema_op_json(serde_json::to_string(&SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: did,
            api_name: None,
            name: DisplayName::new("CancelDash")?,
            description: String::new(),
            config: DashboardConfig {
                widgets: vec![DashboardWidget {
                    id: "kpi".to_owned(),
                    title: "KPI".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::KpiCard {
                        table_id: tid,
                        aggregate: AggregateClause {
                            alias: "cnt".to_owned(),
                            func: AggregateFunc::CountRows,
                        },
                        filter: None,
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
            created_at: 0,
            updated_at: 0,
        }),
    })?)?;

    let dash_cancel = FfiCancelToken::new();
    dash_cancel.cancel();
    let dash_err = session
        .render_dashboard_json(
            did.to_string(),
            serde_json::to_string(&DashboardInteractionState::default())?,
            FfiViewportClass::Expanded,
            ctx_en("2026-12-30"),
            Some(dash_cancel),
        )
        .err()
        .ok_or("expected QueryCancelled on render_dashboard_json")?;
    assert_eq!(dash_err.code(), FfiErrorCode::QueryCancelled);

    // Concurrent mid-query cancellation from a second thread.
    let spec_json = serde_json::to_string(&QuerySpec {
        table_id: tid,
        columns: None,
        filter: Some(FilterExpr::Predicate(Predicate::TextContains {
            column: col_title,
            value: "item".to_owned(),
            case_sensitive: false,
        })),
        sort: Vec::new(),
        pagination: PaginationSpec::default(),
        count_mode: CountMode::Exact,
        include_deleted: false,
        include_cell_issues: false,
    })?;

    let live_token = FfiCancelToken::new();
    let cancel_trigger = Arc::clone(&live_token);
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(2));
        cancel_trigger.cancel();
    });

    let mut observed_cancel = false;
    for _ in 0..500 {
        match session.execute_query_json(
            spec_json.clone(),
            ctx_en("2026-12-30"),
            Some(Arc::clone(&live_token)),
        ) {
            Ok(_) => {}
            Err(err) => {
                assert_eq!(err.code(), FfiErrorCode::QueryCancelled);
                observed_cancel = true;
                break;
            }
        }
    }
    canceller.join().map_err(|_| "canceller panicked")?;
    assert!(observed_cancel, "expected concurrent cancellation to fire");

    // Verify pooled SQLite reader cleared its progress_handler and serves subsequent queries cleanly.
    let ok_page: Value = serde_json::from_str(&session.execute_query_json(
        spec_json,
        ctx_en("2026-12-30"),
        None,
    )?)?;
    assert_eq!(ok_page["rows"].as_array().map(Vec::len), Some(100));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn query_context_timezone_offset_and_volatile_now() -> TestResult {
    let tmp = TempDir::new()?;
    let session = SkraSession::create_database(
        tmp.path().join("db").display().to_string(),
        "TzNow".to_owned(),
        FfiLocale::De,
    )?;
    let TasksSchema {
        tid,
        col_title,
        col_ts,
        ..
    } = create_tasks_table(&session)?;

    // Add a volatile formula column returning `now()`.
    let col_now = ColumnId::new_v7();
    session.apply_schema_op_json(serde_json::to_string(&SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(ColumnSpec {
            column_id: Some(col_now),
            api_name: ApiName::new("now_ts")?,
            display_name: DisplayName::new("Now TS")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "now()".to_owned(),
                    result_type: FormulaResultType::DateTime,
                    decimal_scale: 0,
                    dependencies: Vec::new(),
                    volatile: true,
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })?)?;

    // Insert a record at 2026-12-29T23:30:00Z:
    // - In UTC (offset 0), this is 2026-12-29 (NOT today = 2026-12-30).
    // - In UTC+02:00 (offset +120), this is 2026-12-30T01:30:00+02:00 (IS today = 2026-12-30!).
    let day_start_utc_2026_12_30 = IsoDate::new(2026, 12, 30)?.to_utc_day_start_ms(0);
    let ts_23_30_prev_day_utc = day_start_utc_2026_12_30 - (30 * 60 * 1_000);
    let rec_id = RecordId::new_v7();
    session.execute_command_json(serde_json::to_string(&Command::InsertRecord {
        table_id: tid,
        record_id: Some(rec_id),
        values: BTreeMap::from([
            (col_title, CellValue::Text("Midnight event".to_owned())),
            (col_ts, CellValue::DateTime(ts_23_30_prev_day_utc)),
        ]),
    })?)?;

    // Explicit `now_utc_ms` flows into volatile `now()` formula evaluation.
    let explicit_now = 1_798_632_123_456_i64;
    let query_all = serde_json::to_string(&QuerySpec {
        table_id: tid,
        columns: None,
        filter: None,
        sort: Vec::new(),
        pagination: PaginationSpec::default(),
        count_mode: CountMode::None,
        include_deleted: false,
        include_cell_issues: false,
    })?;
    let page_explicit: Value = serde_json::from_str(&session.execute_query_json(
        query_all.clone(),
        FfiQueryContext {
            locale: FfiLocale::De,
            today_iso: "2026-12-30".to_owned(),
            utc_offset_minutes: 120,
            now_utc_ms: Some(explicit_now),
        },
        None,
    )?)?;
    assert_eq!(
        page_explicit["rows"][0]["record"]["values"][col_now.to_string()]["value"],
        Value::from(explicit_now)
    );

    // `now_utc_ms: None` computes real wall-clock epoch ms (not 00:00 UTC of today_iso!).
    let page_system_now: Value = serde_json::from_str(&session.execute_query_json(
        query_all.clone(),
        FfiQueryContext {
            locale: FfiLocale::De,
            today_iso: "2020-01-01".to_owned(),
            utc_offset_minutes: 0,
            now_utc_ms: None,
        },
        None,
    )?)?;
    let system_now_val =
        page_system_now["rows"][0]["record"]["values"][col_now.to_string()]["value"]
            .as_i64()
            .ok_or("expected i64 datetime value for now()")?;
    let jan_2020_start = IsoDate::new(2020, 1, 1)?.to_utc_day_start_ms(0);
    assert!(
        system_now_val > jan_2020_start + 86_400_000,
        "now_utc_ms: None must use live SystemTime rather than today_iso midnight"
    );

    // Non-zero `utc_offset_minutes` shifts RelativeDate::Today bounds accurately.
    let today_query = serde_json::to_string(&QuerySpec {
        table_id: tid,
        columns: None,
        filter: Some(FilterExpr::Predicate(Predicate::RelativeDate {
            column: ColumnRef::User(col_ts),
            range: RelativeDateSpec::Today,
        })),
        sort: Vec::new(),
        pagination: PaginationSpec::default(),
        count_mode: CountMode::Exact,
        include_deleted: false,
        include_cell_issues: false,
    })?;
    let page_utc: Value = serde_json::from_str(&session.execute_query_json(
        today_query.clone(),
        FfiQueryContext {
            locale: FfiLocale::De,
            today_iso: "2026-12-30".to_owned(),
            utc_offset_minutes: 0,
            now_utc_ms: Some(explicit_now),
        },
        None,
    )?)?;
    assert_eq!(page_utc["rows"].as_array().map(Vec::len), Some(0));

    let page_plus_2h: Value = serde_json::from_str(&session.execute_query_json(
        today_query,
        FfiQueryContext {
            locale: FfiLocale::De,
            today_iso: "2026-12-30".to_owned(),
            utc_offset_minutes: 120,
            now_utc_ms: Some(explicit_now),
        },
        None,
    )?)?;
    assert_eq!(page_plus_2h["rows"].as_array().map(Vec::len), Some(1));

    // Out-of-range utc_offset_minutes (-841 / 841) is rejected cleanly.
    for bad_offset in [-841, 841] {
        let err = session
            .execute_query_json(
                query_all.clone(),
                FfiQueryContext {
                    locale: FfiLocale::En,
                    today_iso: "2026-12-30".to_owned(),
                    utc_offset_minutes: bad_offset,
                    now_utc_ms: None,
                },
                None,
            )
            .err()
            .ok_or("expected InvalidInput for out-of-range utc_offset_minutes")?;
        assert_eq!(err.code(), FfiErrorCode::InvalidInput);
        assert_eq!(err.param("reason"), Some("utc_offset_out_of_range"));
    }

    Ok(())
}

#[test]
fn ffi_error_structured_params_classification_and_path_sanitization() -> TestResult {
    // 1. invalid_json includes context, line, and column params.
    let json_err = serde_json::from_str::<Value>("{\n  \"a\": }")
        .err()
        .ok_or("expected serde_json error")?;
    let ffi_json = FfiError::invalid_json("payload", &json_err);
    assert_eq!(ffi_json.code(), FfiErrorCode::InvalidJson);
    assert_eq!(ffi_json.param("context"), Some("payload"));
    assert_eq!(ffi_json.param("line"), Some("2"));
    assert!(ffi_json.param("column").is_some());

    // 2. SyncError crypto variants carry distinct `reason` params.
    let c_err = FfiError::from(SyncError::Crypto("bad tag".to_owned()));
    assert_eq!(c_err.code(), FfiErrorCode::SyncCryptoError);
    assert_eq!(c_err.param("reason"), Some("crypto"));

    let e_err = FfiError::from(SyncError::EnvelopeInvalid("truncated".to_owned()));
    assert_eq!(e_err.code(), FfiErrorCode::SyncCryptoError);
    assert_eq!(e_err.param("reason"), Some("envelope_invalid"));

    let b_err = FfiError::from(SyncError::BlobHashMismatch);
    assert_eq!(b_err.code(), FfiErrorCode::SyncCryptoError);
    assert_eq!(b_err.param("reason"), Some("blob_hash_mismatch"));

    let p_err = FfiError::from(SyncError::InvalidPairingCode("bad crc".to_owned()));
    assert_eq!(p_err.code(), FfiErrorCode::SyncCryptoError);
    assert_eq!(p_err.param("reason"), Some("invalid_pairing_code"));

    // 3. rusqlite::ErrorCode classification (DiskFull, OperationInterrupted, Busy, Constraint, Corrupt).
    let make_sqlite = |raw_code: i32| -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(raw_code), None)
    };
    let disk_full = FfiError::from(StorageError::Sqlite(make_sqlite(
        rusqlite::ffi::SQLITE_FULL,
    )));
    assert_eq!(disk_full.code(), FfiErrorCode::IoError);
    assert_eq!(disk_full.param("reason"), Some("disk_full"));

    let interrupted = FfiError::from(QueryError::Sqlite(make_sqlite(
        rusqlite::ffi::SQLITE_INTERRUPT,
    )));
    assert_eq!(interrupted.code(), FfiErrorCode::QueryCancelled);

    let busy = FfiError::from(StorageError::Sqlite(make_sqlite(
        rusqlite::ffi::SQLITE_BUSY,
    )));
    assert_eq!(busy.code(), FfiErrorCode::DatabaseLocked);

    let constraint = FfiError::from(StorageError::Sqlite(make_sqlite(
        rusqlite::ffi::SQLITE_CONSTRAINT,
    )));
    assert_eq!(constraint.code(), FfiErrorCode::ConstraintViolation);

    let corrupt = FfiError::from(StorageError::Sqlite(make_sqlite(
        rusqlite::ffi::SQLITE_NOTADB,
    )));
    assert_eq!(corrupt.code(), FfiErrorCode::CorruptedDatabase);

    // 4. StorageError::InvalidState { code: "expected_regular_file" } -> ArchiveSecurityError.
    let reg_err = FfiError::from(StorageError::InvalidState {
        code: "expected_regular_file",
    });
    assert_eq!(reg_err.code(), FfiErrorCode::ArchiveSecurityError);
    assert_eq!(reg_err.param("reason"), Some("expected_regular_file"));

    // 5. Path sanitization exposes ONLY basename, omitting temp & internal bundle filenames.
    let io_e = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
    let user_io = FfiError::io(Path::new("/tmp/private-dir/receipt.pdf"), &io_e);
    assert_eq!(user_io.code(), FfiErrorCode::IoError);
    assert_eq!(user_io.param("path"), Some("receipt.pdf"));
    assert!(
        user_io
            .debug_detail()
            .contains("/tmp/private-dir/receipt.pdf")
    );

    let temp_io = FfiError::io(
        Path::new("/tmp/private-dir/.skra-ffi-export-0194.tmp"),
        &io_e,
    );
    assert_eq!(temp_io.param("path"), None);
    assert!(temp_io.debug_detail().contains(".skra-ffi-export-0194.tmp"));

    let bundle_sqlite_io = FfiError::io(Path::new("/tmp/private-dir/bundle/data.sqlite"), &io_e);
    assert_eq!(bundle_sqlite_io.param("path"), None);

    let bundle_blob_io = FfiError::io(
        Path::new(
            "/tmp/private-dir/bundle/blobs/ab/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ),
        &io_e,
    );
    assert_eq!(bundle_blob_io.param("path"), None);

    #[cfg(target_os = "linux")]
    {
        let eloop = std::io::Error::from_raw_os_error(40);
        let eloop_ffi = FfiError::io(Path::new("/tmp/sym"), &eloop);
        assert_eq!(eloop_ffi.code(), FfiErrorCode::ArchiveSecurityError);
    }

    Ok(())
}

#[test]
fn streaming_external_blob_put_export_and_security_guards() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("bundle");
    let session = SkraSession::create_database(
        db_dir.display().to_string(),
        "StreamingBlobs".to_owned(),
        FfiLocale::En,
    )?;

    // 256 KiB payload (> 64 KiB inline threshold -> streams directly to external blob tier).
    let payload: Vec<u8> = (0..(256 * 1024))
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    let src_path = tmp.path().join("large.bin");
    fs::write(&src_path, &payload)?;

    let hash_hex = session.put_blob_from_path(
        src_path.display().to_string(),
        "application/octet-stream".to_owned(),
        Some("large.bin".to_owned()),
    )?;
    assert_eq!(hash_hex.len(), 64);

    let out_path = tmp.path().join("exported.bin");
    session.export_blob_to_path(hash_hex.clone(), out_path.display().to_string())?;
    assert_eq!(fs::read(&out_path)?, payload);

    // Reject directory on put_blob_from_path with ArchiveSecurityError.
    let dir_err = session
        .put_blob_from_path(
            tmp.path().display().to_string(),
            "application/octet-stream".to_owned(),
            None,
        )
        .err()
        .ok_or("expected ArchiveSecurityError on directory")?;
    assert_eq!(dir_err.code(), FfiErrorCode::ArchiveSecurityError);

    // Reject exporting onto live bundle files (case-insensitive check).
    let live_err = session
        .export_blob_to_path(
            hash_hex.clone(),
            db_dir.join("DATA.SQLITE").display().to_string(),
        )
        .err()
        .ok_or("expected ArchiveSecurityError on live bundle overwrite")?;
    assert_eq!(live_err.code(), FfiErrorCode::ArchiveSecurityError);

    #[cfg(unix)]
    {
        let sym_in = tmp.path().join("sym-in.bin");
        std::os::unix::fs::symlink(&src_path, &sym_in)?;
        let sym_in_err = session
            .put_blob_from_path(
                sym_in.display().to_string(),
                "application/octet-stream".to_owned(),
                None,
            )
            .err()
            .ok_or("expected ArchiveSecurityError on input symlink")?;
        assert_eq!(sym_in_err.code(), FfiErrorCode::ArchiveSecurityError);

        let sym_out = tmp.path().join("sym-out.bin");
        std::os::unix::fs::symlink(&out_path, &sym_out)?;
        let sym_out_err = session
            .export_blob_to_path(hash_hex, sym_out.display().to_string())
            .err()
            .ok_or("expected ArchiveSecurityError on output symlink")?;
        assert_eq!(sym_out_err.code(), FfiErrorCode::ArchiveSecurityError);
    }

    Ok(())
}

#[test]
fn sync_error_symlink_classification_and_path_sanitization() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("db");
    let session = SkraSession::create_database(
        db_dir.display().to_string(),
        "SyncSymlinkErr".to_owned(),
        FfiLocale::En,
    )?;
    let db_id = skra_storage::read_manifest(&db_dir)?.db_id;

    let real_key = tmp.path().join("real.key");
    generate_sync_key_file(real_key.display().to_string())?;
    let real_sync_dir = tmp.path().join("real_sync");
    fs::create_dir_all(&real_sync_dir)?;

    // Non-symlink SyncError::PathInvalid sanitizes raw directory path out of UI params["path"]
    // while keeping full raw path strictly in debug_detail.
    let invalid_path = "/tmp/private-user-dir/secret_sync_folder";
    let invalid_ffi = FfiError::from(SyncError::PathInvalid {
        path: invalid_path.to_owned(),
        detail: "sync backend root must be a real directory".to_owned(),
    });
    assert_eq!(invalid_ffi.code(), FfiErrorCode::InvalidInput);
    assert_eq!(invalid_ffi.param("reason"), Some("sync_path_invalid"));
    assert_eq!(invalid_ffi.param("path"), Some("secret_sync_folder"));
    assert!(invalid_ffi.debug_detail().contains(invalid_path));

    // Symlink SyncError::PathInvalid maps to ArchiveSecurityError with sanitized basename.
    let sym_path = "/tmp/private-user-dir/linked_sync";
    let sym_ffi = FfiError::from(SyncError::PathInvalid {
        path: sym_path.to_owned(),
        detail: "sync backend root directory cannot be a symlink".to_owned(),
    });
    assert_eq!(sym_ffi.code(), FfiErrorCode::ArchiveSecurityError);
    assert_eq!(sym_ffi.param("reason"), Some("symlink_not_allowed"));
    assert_eq!(sym_ffi.param("path"), Some("linked_sync"));
    assert!(sym_ffi.debug_detail().contains(sym_path));

    #[cfg(unix)]
    {
        // 1. Symlink key_file_path in encode_pairing_payload_from_key_file -> ArchiveSecurityError.
        let sym_key = tmp.path().join("sym.key");
        std::os::unix::fs::symlink(&real_key, &sym_key)?;
        let pair_err =
            encode_pairing_payload_from_key_file(db_id.to_string(), sym_key.display().to_string())
                .err()
                .ok_or("expected ArchiveSecurityError for symlink key_file_path")?;
        assert_eq!(pair_err.code(), FfiErrorCode::ArchiveSecurityError);
        assert_eq!(pair_err.param("reason"), Some("symlink_not_allowed"));

        // 2. Symlink key_file_path in sync_local_folder_json -> ArchiveSecurityError.
        let sync_key_err = session
            .sync_local_folder_json(
                real_sync_dir.display().to_string(),
                sym_key.display().to_string(),
                FfiSyncBlobMode::Eager,
                false,
                false,
            )
            .err()
            .ok_or("expected ArchiveSecurityError for symlink key_file_path in sync")?;
        assert_eq!(sync_key_err.code(), FfiErrorCode::ArchiveSecurityError);
        assert_eq!(sync_key_err.param("reason"), Some("symlink_not_allowed"));

        // 3. Symlink sync_dir in sync_local_folder_json -> ArchiveSecurityError without leaking
        //    full `/tmp/...` directory path in UI params["path"].
        let sym_sync = tmp.path().join("sym_sync_dir");
        std::os::unix::fs::symlink(&real_sync_dir, &sym_sync)?;
        let sync_dir_err = session
            .sync_local_folder_json(
                sym_sync.display().to_string(),
                real_key.display().to_string(),
                FfiSyncBlobMode::Eager,
                false,
                false,
            )
            .err()
            .ok_or("expected ArchiveSecurityError for symlink sync_dir")?;
        assert_eq!(sync_dir_err.code(), FfiErrorCode::ArchiveSecurityError);
        assert_eq!(sync_dir_err.param("reason"), Some("symlink_not_allowed"));
        assert_eq!(sync_dir_err.param("path"), Some("sym_sync_dir"));
        if let Some(p) = sync_dir_err.param("path") {
            assert!(
                !p.contains('/') && !p.contains('\\'),
                "params[\"path\"] must not leak directory separators: {p}"
            );
        }
        assert!(
            sync_dir_err
                .debug_detail()
                .contains(&sym_sync.display().to_string())
        );
    }

    Ok(())
}

#[test]
fn sync_error_path_invalid_backslash_and_non_symlink_classification() {
    // Backslash paths on Unix must strip directory prefixes and still suppress internal files.
    let win_internal_ffi: FfiError = SyncError::PathInvalid {
        path: r"C:\Users\alice\private\data.sqlite".to_owned(),
        detail: "path must be a clean relative forward-slash path".to_owned(),
    }
    .into();
    assert_eq!(win_internal_ffi.code(), FfiErrorCode::InvalidInput);
    assert_eq!(win_internal_ffi.param("path"), None);

    let win_user_ffi: FfiError = SyncError::PathInvalid {
        path: r"C:\Users\alice\private\export.csv".to_owned(),
        detail: "path must be a clean relative forward-slash path".to_owned(),
    }
    .into();
    assert_eq!(win_user_ffi.param("path"), Some("export.csv"));

    // Encrypted sync blob shard (`blobs/<2-hex>/<64-hex>.enc`) & non-regular file classification.
    let enc_blob_ffi: FfiError = SyncError::PathInvalid {
        path: format!("blobs/ab/{}.enc", "a".repeat(64)),
        detail: "sync object is not a regular file".to_owned(),
    }
    .into();
    assert_eq!(enc_blob_ffi.code(), FfiErrorCode::ArchiveSecurityError);
    assert_eq!(enc_blob_ffi.param("reason"), Some("expected_regular_file"));
    assert_eq!(enc_blob_ffi.param("path"), None);

    // Untrusted segment containing the word "symlink" must NOT misclassify as ArchiveSecurityError.
    let non_sym_ffi: FfiError = SyncError::PathInvalid {
        path: "ops/BadSymlink/01.enc".to_owned(),
        detail: "unsafe or non-canonical segment `BadSymlink` (must be lowercase [a-z0-9_-])"
            .to_owned(),
    }
    .into();
    assert_eq!(non_sym_ffi.code(), FfiErrorCode::InvalidInput);
    assert_eq!(non_sym_ffi.param("reason"), Some("sync_path_invalid"));

    // Repeated separators in blob shard paths and bare Windows drive tokens are suppressed.
    let double_sep_blob: FfiError = SyncError::PathInvalid {
        path: format!("/db/blobs//ab/{}.enc", "b".repeat(64)),
        detail: "sync object is not a regular file".to_owned(),
    }
    .into();
    assert_eq!(double_sep_blob.param("path"), None);
    let bare_drive: FfiError = SyncError::PathInvalid {
        path: r"C:\".to_owned(),
        detail: "path must be a clean relative forward-slash path".to_owned(),
    }
    .into();
    assert_eq!(bare_drive.param("path"), None);

    // `backup_target_is_live_database` maps to ArchiveSecurityError.
    let backup_live_err: FfiError = StorageError::InvalidState {
        code: "backup_target_is_live_database",
    }
    .into();
    assert_eq!(backup_live_err.code(), FfiErrorCode::ArchiveSecurityError);
    assert_eq!(
        backup_live_err.param("reason"),
        Some("backup_target_is_live_database")
    );
}

#[cfg(unix)]
#[test]
fn sync_ops_reject_trailing_slash_symlinks() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("db");
    let session = SkraSession::create_database(
        db_dir.display().to_string(),
        "TrailingSlashSync".to_owned(),
        FfiLocale::En,
    )?;
    let real_sync = tmp.path().join("real_sync");
    fs::create_dir_all(&real_sync)?;
    let sym_sync = tmp.path().join("sym_sync");
    std::os::unix::fs::symlink(&real_sync, &sym_sync)?;

    let real_key = tmp.path().join("real.key");
    generate_sync_key_file(real_key.display().to_string())?;
    let sym_key = tmp.path().join("sym.key");
    std::os::unix::fs::symlink(&real_key, &sym_key)?;

    let db_id = skra_model::DatabaseId::new_v7().to_string();

    // Trailing slash on symlink key_file_path must still map to ArchiveSecurityError.
    let err_pair =
        encode_pairing_payload_from_key_file(db_id.clone(), format!("{}/", sym_key.display()))
            .err()
            .ok_or("expected error for trailing-slash symlink key_file_path")?;
    assert_eq!(err_pair.code(), FfiErrorCode::ArchiveSecurityError);
    assert_eq!(err_pair.param("reason"), Some("symlink_not_allowed"));

    // Trailing slash on symlink sync_dir must still map to ArchiveSecurityError.
    let err_sync = session
        .sync_local_folder_json(
            format!("{}/", sym_sync.display()),
            real_key.display().to_string(),
            FfiSyncBlobMode::Eager,
            false,
            false,
        )
        .err()
        .ok_or("expected error for trailing-slash symlink sync_dir")?;
    assert_eq!(err_sync.code(), FfiErrorCode::ArchiveSecurityError);
    assert_eq!(err_sync.param("reason"), Some("symlink_not_allowed"));

    // Trailing slash on symlink key_file_path in sync_local_folder_json -> ArchiveSecurityError.
    let err_sync_key = session
        .sync_local_folder_json(
            real_sync.display().to_string(),
            format!("{}/", sym_key.display()),
            FfiSyncBlobMode::Eager,
            false,
            false,
        )
        .err()
        .ok_or("expected error for trailing-slash symlink key in sync")?;
    assert_eq!(err_sync_key.code(), FfiErrorCode::ArchiveSecurityError);
    assert_eq!(err_sync_key.param("reason"), Some("symlink_not_allowed"));

    // Trailing slash on existing symlink dest in generate/decode key file must fail (no overwrite).
    let pair = encode_pairing_payload_from_key_file(db_id, real_key.display().to_string())?;
    assert!(generate_sync_key_file(format!("{}/", sym_key.display())).is_err());
    assert!(
        decode_pairing_payload_to_key_file(pair.encoded_payload, format!("{}/", sym_key.display()))
            .is_err()
    );
    Ok(())
}
