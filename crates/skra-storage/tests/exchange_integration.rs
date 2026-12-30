//! End-to-end integration tests for Skra's Import/Export & Data Portability engine:
//! `.skra` archives (roundtrip + security guards), flat `.sqlite`, CSV, XLSX, JSON/NDJSON,
//! tabular import preview/upsert/FK/quarantine/OpLog/Undo, and deterministic schema dumps.

#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;

use rusqlite::{Connection, OpenFlags};
use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, CsvExportOptions,
    DashboardConfig, DashboardDef, DashboardId, DateFormatHint, Decimal, DisplayName, ExportFormat,
    FieldType, FkLookupPolicy, ImportColumnMapping, ImportErrorPolicy, ImportFormat,
    ImportProfileConfig, ImportProfileDef, ImportProfileId, ImportUpsertMode, IsoDate, IssueKind,
    IssueSeverity, OnDeletePolicy, RelationId, RelationKind, SchemaOp, ScriptId, ScriptKind,
    ScriptTrust, TableId, TabularExportOptions, TypeConfig, ViewConfig, ViewDef, ViewId, ViewKind,
};
use skra_storage::exchange::{
    detect_and_parse_csv_bytes, export_flat_sqlite, export_schema_dump, export_schema_dump_json,
    export_skra_archive, export_table_csv, export_table_json, export_table_xlsx,
    import_skra_archive, preview_tabular_import, read_json_bytes, read_xlsx_path,
    run_tabular_import,
};
use skra_storage::{BlobTier, CreateConfig, Database, INLINE_BLOB_THRESHOLD_BYTES, StorageError};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn col_spec(
    id: ColumnId,
    api: &str,
    disp: &str,
    field_type: FieldType,
    type_config: TypeConfig,
) -> Result<ColumnSpec, Box<dyn std::error::Error>> {
    Ok(ColumnSpec {
        column_id: Some(id),
        api_name: ApiName::new(api)?,
        display_name: DisplayName::new(disp)?,
        field_type,
        type_config,
        constraints: ColumnConstraints::default(),
        default_value: None,
    })
}

#[test]
#[allow(clippy::too_many_lines)]
fn skra_archive_roundtrip_preserves_inline_and_external_blobs_views_dashboards_and_verifies()
-> TestResult {
    let tmp = TempDir::new()?;
    let src_dir = tmp.path().join("src_db");
    let archive_path = tmp.path().join("portable.skra");
    let dest_dir = tmp.path().join("restored_db");

    let db = Database::create(&src_dir, &CreateConfig::new("ArchiveTest"))?;
    let tid = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    let c_files = ColumnId::new_v7();

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("docs")?,
        display_name: DisplayName::new("Documents")?,
        description: "Test docs".to_owned(),
        columns: vec![
            col_spec(
                c_title,
                "title",
                "Title",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_files,
                "files",
                "Files",
                FieldType::Attachment,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    // Store one inline blob (< 64 KiB) and one external blob (>= 64 KiB).
    let inline_bytes = b"hello inline attachment".to_vec();
    let inline_meta = db.put_blob("text/plain", Some("note.txt"), &inline_bytes, None)?;
    assert_eq!(inline_meta.tier, BlobTier::Inline);

    let ext_bytes: Vec<u8> = (0..(INLINE_BLOB_THRESHOLD_BYTES + 4096))
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    let ext_meta = db.put_blob(
        "application/octet-stream",
        Some("large.bin"),
        &ext_bytes,
        None,
    )?;
    assert_eq!(ext_meta.tier, BlobTier::External);

    let mut vals = BTreeMap::new();
    vals.insert(c_title, CellValue::Text("Contract A".to_owned()));
    vals.insert(
        c_files,
        CellValue::Attachments(vec![inline_meta.hash, ext_meta.hash]),
    );
    db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: None,
        values: vals,
    })?;

    // Add a view and a dashboard to confirm v5 catalog entities roundtrip intact.
    let vid = ViewId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
        view: Box::new(ViewDef {
            id: vid,
            table_id: tid,
            api_name: None,
            name: DisplayName::new("All Docs")?,
            kind: ViewKind::Grid,
            config: ViewConfig::default(),
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
        }),
    })))?;

    let did = DashboardId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: did,
            api_name: None,
            name: DisplayName::new("Overview")?,
            description: "Executive summary".to_owned(),
            config: DashboardConfig::default(),
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
        }),
    })))?;

    let summary = export_skra_archive(&db, &archive_path)?;
    assert!(summary.archive_bytes > 0);
    assert!(summary.sqlite_bytes > 0);
    assert_eq!(summary.external_blobs_exported, 1);
    assert_eq!(
        summary.external_blobs_bytes,
        u64::try_from(ext_bytes.len()).unwrap_or(0)
    );

    let restored = import_skra_archive(&archive_path, &dest_dir)?;
    let report = restored.verify()?;
    assert!(report.ok, "restored verify failed: {:?}", report.issues);

    let recs = restored.list_active_records(tid)?;
    assert_eq!(recs.len(), 1);
    assert_eq!(
        recs[0].values.get(&c_title),
        Some(&CellValue::Text("Contract A".to_owned()))
    );
    let (_, got_inline) = restored.get_blob(inline_meta.hash)?;
    assert_eq!(got_inline, inline_bytes);
    let (_, got_ext) = restored.get_blob(ext_meta.hash)?;
    assert_eq!(got_ext, ext_bytes);
    assert_eq!(restored.list_views(Some(tid))?.len(), 1);
    assert_eq!(restored.list_dashboards()?.len(), 1);

    // Refuses overwriting an existing non-empty destination directory!
    let err = import_skra_archive(&archive_path, &dest_dir);
    assert!(matches!(err, Err(StorageError::AlreadyExists(_))));

    Ok(())
}

#[test]
fn skra_archive_import_rejects_zip_slip_symlinks_decompression_bombs_and_corrupt_blobs()
-> TestResult {
    let tmp = TempDir::new()?;

    // 1. Zip-slip (`../evil.txt`)
    let zip_slip_path = tmp.path().join("zip_slip.skra");
    {
        let mut z = ZipWriter::new(File::create(&zip_slip_path)?);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        z.start_file("../evil.txt", opts)?;
        z.write_all(b"pwned")?;
        z.finish()?;
    }
    let res = import_skra_archive(&zip_slip_path, &tmp.path().join("out_slip"));
    assert!(
        matches!(
            res,
            Err(StorageError::InvalidState {
                code: "archive_path_traversal"
            })
        ),
        "expected archive_path_traversal"
    );
    assert!(!tmp.path().join("evil.txt").exists());

    // 2. Windows reserved device name (`con.txt`)
    let win_res_path = tmp.path().join("win_reserved.skra");
    {
        let mut z = ZipWriter::new(File::create(&win_res_path)?);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        z.start_file("con.txt", opts)?;
        z.write_all(b"reserved")?;
        z.finish()?;
    }
    assert!(matches!(
        import_skra_archive(&win_res_path, &tmp.path().join("out_win")),
        Err(StorageError::InvalidState {
            code: "archive_path_traversal"
        })
    ));

    // 3. Unix symlink entry (`add_symlink` sets mode `0o120777` in the ZIP central directory)
    let symlink_zip_path = tmp.path().join("symlink.skra");
    {
        let mut z = ZipWriter::new(File::create(&symlink_zip_path)?);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        z.add_symlink("manifest.json", "/etc/passwd", opts)?;
        z.finish()?;
    }
    assert!(matches!(
        import_skra_archive(&symlink_zip_path, &tmp.path().join("out_sym")),
        Err(StorageError::InvalidState {
            code: "archive_symlink_not_allowed"
        })
    ));

    // 4. Decompression bomb: manifest.json > 1 MiB (compresses tiny via deflate zeros!)
    let bomb_zip_path = tmp.path().join("bomb.skra");
    {
        let mut z = ZipWriter::new(File::create(&bomb_zip_path)?);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        z.start_file("manifest.json", opts)?;
        let zeros = vec![b' '; 2 * 1024 * 1024]; // 2 MiB > MAX_ARCHIVE_MANIFEST_BYTES (1 MiB)
        z.write_all(&zeros)?;
        z.finish()?;
    }
    assert!(matches!(
        import_skra_archive(&bomb_zip_path, &tmp.path().join("out_bomb")),
        Err(StorageError::InvalidState {
            code: "archive_decompression_limit"
        })
    ));

    // 5. Tampered external blob (BLAKE3 mismatch)
    let bad_blob_zip = tmp.path().join("bad_blob.skra");
    {
        let fake_hash = blake3::hash(b"original content");
        let hex = fake_hash.to_hex().to_string();
        let entry = format!("blobs/{}/{}", &hex[..2], hex);
        let mut z = ZipWriter::new(File::create(&bad_blob_zip)?);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        z.start_file(&entry, opts)?;
        z.write_all(b"tampered content")?;
        z.finish()?;
    }
    assert!(matches!(
        import_skra_archive(&bad_blob_zip, &tmp.path().join("out_blob")),
        Err(StorageError::BlobCorrupted { .. })
    ));

    Ok(())
}

#[test]
fn flat_sqlite_export_is_self_contained_readonly_without_wal_sidecars() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("live_db");
    let flat_path = tmp.path().join("standalone.sqlite");

    let db = Database::create(&db_dir, &CreateConfig::new("FlatExport"))?;
    let tid = TableId::new_v7();
    let c_name = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("items")?,
        display_name: DisplayName::new("Items")?,
        description: String::new(),
        columns: vec![col_spec(
            c_name,
            "name",
            "Name",
            FieldType::Text,
            TypeConfig::default(),
        )?],
    })))?;
    let mut vals = BTreeMap::new();
    vals.insert(c_name, CellValue::Text("Widget".to_owned()));
    db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: None,
        values: vals,
    })?;

    // Refuses overwriting live data.sqlite!
    assert!(matches!(
        export_flat_sqlite(&db, &db_dir.join("data.sqlite")),
        Err(StorageError::InvalidState {
            code: "export_target_is_live_database"
        })
    ));

    export_flat_sqlite(&db, &flat_path)?;
    assert!(flat_path.exists());
    assert!(!tmp.path().join("standalone.sqlite-wal").exists());
    assert!(!tmp.path().join("standalone.sqlite-shm").exists());
    assert!(!tmp.path().join("standalone.sqlite-journal").exists());

    // Open directly via plain rusqlite READ_ONLY without touching the live bundle.
    let ro = Connection::open_with_flags(&flat_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let journal_mode: String = ro.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    assert_eq!(journal_mode.to_ascii_lowercase(), "delete");
    let count: i64 = ro.query_row("SELECT COUNT(*) FROM \"Items\"", [], |r| r.get(0))?;
    assert_eq!(count, 1);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn csv_export_and_import_formula_guard_bom_cp1252_leading_zeros_and_date_disambiguation()
-> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("csv_db");
    let db = Database::create(&db_dir, &CreateConfig::new("CsvTest"))?;

    let tid = TableId::new_v7();
    let c_zip = ColumnId::new_v7();
    let c_note = ColumnId::new_v7();
    let c_amount = ColumnId::new_v7();
    let c_date = ColumnId::new_v7();

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("ledger")?,
        display_name: DisplayName::new("Ledger")?,
        description: String::new(),
        columns: vec![
            col_spec(c_zip, "zip", "ZIP", FieldType::Text, TypeConfig::default())?,
            col_spec(
                c_note,
                "note",
                "Note",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_amount,
                "amount",
                "Amount",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_date,
                "booking_date",
                "Date",
                FieldType::Date,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    let payloads = [
        (
            "01234",
            "=SUM(A1:A2)",
            "-42.50",
            IsoDate::new(2026, 12, 30)?,
        ),
        (
            "007",
            "+cmd|'/C calc'!A0",
            "100.00",
            IsoDate::new(2026, 5, 4)?,
        ),
        (
            "80331",
            "  @HYPERLINK(\"http://evil\")",
            "-0.99",
            IsoDate::new(2026, 1, 15)?,
        ),
    ];
    for (zip, note, amt, dt) in payloads {
        let mut vals = BTreeMap::new();
        vals.insert(c_zip, CellValue::Text(zip.to_owned()));
        vals.insert(c_note, CellValue::Text(note.to_owned()));
        vals.insert(c_amount, CellValue::Decimal(amt.parse::<Decimal>()?));
        vals.insert(c_date, CellValue::Date(dt));
        db.execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: vals,
        })?;
    }

    // Export CSV with BOM, `;` delimiter, and formula protection enabled (default).
    let csv_path = tmp.path().join("ledger.csv");
    let exported = export_table_csv(
        &db,
        tid,
        &csv_path,
        &CsvExportOptions {
            delimiter: ';',
            include_bom: true,
            protect_formulas: true,
            locale: None,
            include_header: true,
        },
    )?;
    assert_eq!(exported, 3);

    let raw_bytes = std::fs::read(&csv_path)?;
    assert!(
        raw_bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "expected UTF-8 BOM"
    );
    let parsed = detect_and_parse_csv_bytes(&raw_bytes, None, true)?;
    assert!(parsed.has_bom);
    assert_eq!(parsed.detected_encoding, "utf-8");
    assert_eq!(parsed.detected_delimiter, Some(';'));
    assert_eq!(parsed.rows[0][0], "01234");
    assert_eq!(parsed.rows[0][1], "'=SUM(A1:A2)");
    assert_eq!(
        parsed.rows[0][2], "-42.50",
        "negative numeric literal must NOT be mangled"
    );
    assert_eq!(parsed.rows[1][1], "'+cmd|'/C calc'!A0");
    assert_eq!(parsed.rows[2][1], "'  @HYPERLINK(\"http://evil\")");

    // Windows-1252 fallback test (`Müller;12,50 €` encoded in CP1252: ü=0xFC, €=0x80).
    let mut cp1252_bytes = b"name;price\r\nM".to_vec();
    cp1252_bytes.push(0xFC);
    cp1252_bytes.extend_from_slice(b"ller;12,50 ");
    cp1252_bytes.push(0x80);
    cp1252_bytes.extend_from_slice(b"\r\n");
    let cp_parsed = detect_and_parse_csv_bytes(&cp1252_bytes, None, true)?;
    assert_eq!(cp_parsed.detected_encoding, "windows-1252");
    assert_eq!(cp_parsed.detected_delimiter, Some(';'));
    assert_eq!(cp_parsed.rows[0][0], "Müller");
    assert_eq!(cp_parsed.rows[0][1], "12,50 €");

    // Leading-zero protection + ambiguous slash date preview.
    let ambig_csv = tmp.path().join("ambig.csv");
    std::fs::write(
        &ambig_csv,
        "zip;euro_date;slash_date\n01067;30.12.2026;04/05/2026\n04109;05.01.2027;06/07/2026\n",
    )?;
    let preview = preview_tabular_import(&ambig_csv, ImportFormat::Csv, None, None, true, 10)?;
    assert_eq!(preview.detected_delimiter, Some(';'));
    assert_eq!(preview.total_sample_rows, 2);
    assert_eq!(preview.columns[0].inferred_type, FieldType::Text);
    assert!(preview.columns[0].has_leading_zeros);
    assert_eq!(preview.columns[1].inferred_type, FieldType::Date);
    assert_eq!(
        preview.columns[1].suggested_date_format,
        Some(DateFormatHint::DmyDot)
    );
    assert!(!preview.columns[1].ambiguous_date_format);
    assert_eq!(preview.columns[2].inferred_type, FieldType::Date);
    assert!(preview.columns[2].ambiguous_date_format);
    assert!(preview.date_ambiguity_warning);

    // Import ambiguous slash date explicitly as MM/DD/YYYY -> April 5, 2026.
    let profile = ImportProfileConfig {
        format: ImportFormat::Csv,
        delimiter: None,
        has_header: true,
        sheet_name: None,
        date_format: DateFormatHint::MdySlash,
        upsert_mode: ImportUpsertMode::InsertOnly,
        upsert_key_columns: Vec::new(),
        fk_policy: FkLookupPolicy::QuarantineMissing,
        error_policy: ImportErrorPolicy::QuarantineCell,
        mappings: vec![
            ImportColumnMapping {
                source_header: "zip".to_owned(),
                target_column_id: c_zip,
                date_format: None,
                fk_lookup_column_id: None,
            },
            ImportColumnMapping {
                source_header: "slash_date".to_owned(),
                target_column_id: c_date,
                date_format: Some(DateFormatHint::MdySlash),
                fk_lookup_column_id: None,
            },
        ],
    };
    let rep = run_tabular_import(&db, tid, &ambig_csv, &profile)?;
    assert_eq!(rep.inserted_rows, 2);
    let all_recs = db.list_active_records(tid)?;
    assert!(all_recs.iter().any(|r| {
        r.values.get(&c_zip) == Some(&CellValue::Text("01067".to_owned()))
            && r.values.get(&c_date)
                == Some(&CellValue::Date(IsoDate::new(2026, 4, 5).unwrap_or(
                    IsoDate::new(2000, 1, 1).unwrap_or_else(|_| unreachable!()),
                )))
    }));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn xlsx_json_and_ndjson_roundtrip_preserve_leading_zeros_and_neutralize_formulas() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("formats_db");
    let db = Database::create(&db_dir, &CreateConfig::new("Formats"))?;

    let tid = TableId::new_v7();
    let c_code = ColumnId::new_v7();
    let c_formula_txt = ColumnId::new_v7();
    let c_qty = ColumnId::new_v7();
    let c_price = ColumnId::new_v7();
    let c_active = ColumnId::new_v7();

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("products")?,
        display_name: DisplayName::new("Products")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_code,
                "code",
                "Code",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_formula_txt,
                "label",
                "Label",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_qty,
                "qty",
                "Qty",
                FieldType::Integer,
                TypeConfig::default(),
            )?,
            col_spec(
                c_price,
                "price",
                "Price",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_active,
                "active",
                "Active",
                FieldType::Boolean,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    let mut row = BTreeMap::new();
    row.insert(c_code, CellValue::Text("00421".to_owned()));
    row.insert(c_formula_txt, CellValue::Text("=SUM(1,2)".to_owned()));
    row.insert(c_qty, CellValue::Integer(15));
    row.insert(c_price, CellValue::Decimal("19.95".parse::<Decimal>()?));
    row.insert(c_active, CellValue::Boolean(true));
    db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: None,
        values: row,
    })?;

    // 1. XLSX export -> read + preview
    let xlsx_path = tmp.path().join("products.xlsx");
    let tab_opts = TabularExportOptions {
        table_id: tid,
        format: ExportFormat::Xlsx,
        columns: None,
        filter: None,
        sorts: Vec::new(),
        include_deleted: false,
        csv: CsvExportOptions::default(),
        sheet_name: Some("Catalog".to_owned()),
    };
    assert_eq!(export_table_xlsx(&db, tid, &xlsx_path, &tab_opts)?, 1);

    let xlsx_data = read_xlsx_path(&xlsx_path, Some("Catalog"), true)?;
    assert_eq!(xlsx_data.selected_sheet.as_deref(), Some("Catalog"));
    assert_eq!(
        xlsx_data.headers,
        vec!["code", "label", "qty", "price", "active"]
    );
    assert_eq!(xlsx_data.rows[0][0], "00421");
    assert_eq!(xlsx_data.rows[0][1], "=SUM(1,2)");
    assert_eq!(xlsx_data.rows[0][2], "15");
    assert_eq!(xlsx_data.rows[0][3], "19.95");
    assert_eq!(xlsx_data.rows[0][4], "true");

    let xlsx_preview = preview_tabular_import(
        &xlsx_path,
        ImportFormat::Xlsx,
        None,
        Some("Catalog"),
        true,
        10,
    )?;
    assert_eq!(xlsx_preview.columns[0].inferred_type, FieldType::Text);
    assert!(xlsx_preview.columns[0].has_leading_zeros);

    // 2. JSON array export -> read -> re-import into second table
    let json_path = tmp.path().join("products.json");
    assert_eq!(export_table_json(&db, tid, &json_path, false)?, 1);
    let json_data = read_json_bytes(&std::fs::read(&json_path)?, false)?;
    assert_eq!(json_data.rows.len(), 1);
    assert_eq!(
        json_data.rows[0][json_data
            .headers
            .iter()
            .position(|h| h == "code")
            .unwrap_or(0)],
        "00421"
    );

    // 3. NDJSON export -> read -> re-import
    let ndjson_path = tmp.path().join("products.ndjson");
    assert_eq!(export_table_json(&db, tid, &ndjson_path, true)?, 1);
    let ndjson_data = read_json_bytes(&std::fs::read(&ndjson_path)?, true)?;
    assert_eq!(ndjson_data.rows.len(), 1);

    let nd_profile = ImportProfileConfig {
        format: ImportFormat::Ndjson,
        delimiter: None,
        has_header: true,
        sheet_name: None,
        date_format: DateFormatHint::Auto,
        upsert_mode: ImportUpsertMode::InsertOnly,
        upsert_key_columns: Vec::new(),
        fk_policy: FkLookupPolicy::QuarantineMissing,
        error_policy: ImportErrorPolicy::AbortOnError,
        mappings: Vec::new(),
    };
    let rep = run_tabular_import(&db, tid, &ndjson_path, &nd_profile)?;
    assert_eq!(rep.inserted_rows, 1);
    assert_eq!(db.list_active_records(tid)?.len(), 2);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn importer_upsert_fk_policies_cell_quarantine_oplog_and_undo() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("upsert_db");
    let db = Database::create(&db_dir, &CreateConfig::new("UpsertFk"))?;

    // Target table: customers(code)
    let t_cust = TableId::new_v7();
    let c_cust_code = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_cust),
        api_name: ApiName::new("customers")?,
        display_name: DisplayName::new("Customers")?,
        description: String::new(),
        columns: vec![col_spec(
            c_cust_code,
            "code",
            "Code",
            FieldType::Text,
            TypeConfig::default(),
        )?],
    })))?;

    let mut existing_cust = BTreeMap::new();
    existing_cust.insert(c_cust_code, CellValue::Text("ACME".to_owned()));
    let cust_out = db.execute(Command::InsertRecord {
        table_id: t_cust,
        record_id: None,
        values: existing_cust,
    })?;
    let acme_id = cust_out.record_id.ok_or("missing acme id")?;

    // Source table: orders(order_no, amount, customer)
    let t_ord = TableId::new_v7();
    let c_ord_no = ColumnId::new_v7();
    let c_ord_amt = ColumnId::new_v7();
    let c_ord_cust = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_ord),
        api_name: ApiName::new("orders")?,
        display_name: DisplayName::new("Orders")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_ord_no,
                "order_no",
                "Order No",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_ord_amt,
                "amount",
                "Amount",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
        ],
    })))?;

    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(RelationId::new_v7()),
        source_column_id: Some(c_ord_cust),
        source_table_id: t_ord,
        target_table_id: t_cust,
        api_name: ApiName::new("customer")?,
        display_name: DisplayName::new("Customer")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(ApiName::new("orders")?),
        reverse_display_name: Some(DisplayName::new("Orders")?),
    })))?;

    let oplog_before = db.stats()?.oplog_entries;

    // 1. InsertOnly with QuarantineCell + QuarantineMissing FK
    let csv1 = tmp.path().join("orders1.csv");
    std::fs::write(
        &csv1,
        "order_no,amount,customer\nORD-1,120.50,ACME\nORD-2,NOT_A_NUMBER,UNKNOWN_CO\n",
    )?;
    let base_mappings = vec![
        ImportColumnMapping {
            source_header: "order_no".to_owned(),
            target_column_id: c_ord_no,
            date_format: None,
            fk_lookup_column_id: None,
        },
        ImportColumnMapping {
            source_header: "amount".to_owned(),
            target_column_id: c_ord_amt,
            date_format: None,
            fk_lookup_column_id: None,
        },
        ImportColumnMapping {
            source_header: "customer".to_owned(),
            target_column_id: c_ord_cust,
            date_format: None,
            fk_lookup_column_id: Some(c_cust_code),
        },
    ];
    let rep1 = run_tabular_import(
        &db,
        t_ord,
        &csv1,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: base_mappings.clone(),
        },
    )?;
    assert_eq!(rep1.inserted_rows, 2);
    assert_eq!(rep1.quarantined_cells, 2);
    assert!(
        db.stats()?.oplog_entries > oplog_before,
        "import must record sync oplog entries"
    );

    // Check quarantine rows preserved verbatim in `_skra_cell_issues`.
    let issues = db.list_cell_issues(Some(t_ord))?;
    assert_eq!(issues.len(), 2);
    assert!(issues.iter().all(|i| {
        i.issue_kind == IssueKind::TypeConversion && i.severity == IssueSeverity::Quarantine
    }));
    assert!(
        issues
            .iter()
            .any(|i| i.raw_value_json == "\"NOT_A_NUMBER\"")
    );
    assert!(issues.iter().any(|i| i.raw_value_json == "\"UNKNOWN_CO\""));

    // Check ORD-1 resolved FK to ACME.
    let recs = db.list_active_records(t_ord)?;
    assert!(recs.iter().any(|r| {
        r.values.get(&c_ord_no) == Some(&CellValue::Text("ORD-1".to_owned()))
            && r.values.get(&c_ord_cust) == Some(&CellValue::Relation(acme_id))
    }));

    // 2. UpdateOnly (matches ORD-2, skips ORD-999) + CreateRelatedStub creates NEWCO!
    let csv2 = tmp.path().join("orders2.csv");
    std::fs::write(
        &csv2,
        "order_no,amount,customer\nORD-2,250.00,NEWCO\nORD-999,10.00,ACME\n",
    )?;
    let rep2 = run_tabular_import(
        &db,
        t_ord,
        &csv2,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::UpdateOnly,
            upsert_key_columns: vec![c_ord_no],
            fk_policy: FkLookupPolicy::CreateRelatedStub,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: base_mappings.clone(),
        },
    )?;
    assert_eq!(rep2.updated_rows, 1);
    assert_eq!(rep2.skipped_rows, 1);
    assert_eq!(rep2.created_related_stubs, 1);
    assert_eq!(db.list_active_records(t_cust)?.len(), 2);
    // Fixing ORD-2 cleared its quarantine cell issues!
    assert_eq!(db.list_cell_issues(Some(t_ord))?.len(), 0);

    // 3. Upsert + SkipRow on missing FK
    let csv3 = tmp.path().join("orders3.csv");
    std::fs::write(
        &csv3,
        "order_no,amount,customer\nORD-1,199.99,ACME\nORD-3,75.00,NEWCO\nORD-4,50.00,GHOST\n",
    )?;
    let rep3 = run_tabular_import(
        &db,
        t_ord,
        &csv3,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::Upsert,
            upsert_key_columns: vec![c_ord_no],
            fk_policy: FkLookupPolicy::SkipRow,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: base_mappings,
        },
    )?;
    assert_eq!(rep3.updated_rows, 1);
    assert_eq!(rep3.inserted_rows, 1);
    assert_eq!(rep3.skipped_rows, 1);
    assert_eq!(db.list_active_records(t_ord)?.len(), 3);

    // 4. Unified Undo reverts the entire third import cleanly!
    db.execute(Command::Undo)?;
    let after_undo = db.list_active_records(t_ord)?;
    assert_eq!(after_undo.len(), 2);
    assert!(after_undo.iter().any(|r| {
        r.values.get(&c_ord_no) == Some(&CellValue::Text("ORD-1".to_owned()))
            && r.values.get(&c_ord_amt)
                == Some(&CellValue::Decimal(
                    "120.50".parse().unwrap_or_else(|_| unreachable!()),
                ))
    }));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn schema_dump_is_strictly_deterministic_across_distinct_creation_timestamps() -> TestResult {
    let tmp = TempDir::new()?;
    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    let sid = ScriptId::new_v7();
    let vid = ViewId::new_v7();
    let did = DashboardId::new_v7();
    let pid = ImportProfileId::new_v7();

    let build_db = |dir: &std::path::Path| -> Result<Database, Box<dyn std::error::Error>> {
        let db = Database::create(dir, &CreateConfig::new("Determinism"))?;
        db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: Some(tid),
            api_name: ApiName::new("contacts")?,
            display_name: DisplayName::new("Contacts")?,
            description: "Directory".to_owned(),
            columns: vec![col_spec(
                cid,
                "email",
                "Email",
                FieldType::Text,
                TypeConfig::default(),
            )?],
        })))?;
        db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
            script_id: Some(sid),
            table_id: Some(tid),
            api_name: ApiName::new("normalize")?,
            display_name: DisplayName::new("Normalize")?,
            kind: ScriptKind::Action,
            trigger_event: None,
            source: "return { ok: true };".to_owned(),
            trust_state: ScriptTrust::Trusted,
            enabled: true,
        })))?;
        db.execute(Command::Schema(Box::new(SchemaOp::UpsertView {
            view: Box::new(ViewDef {
                id: vid,
                table_id: tid,
                api_name: None,
                name: DisplayName::new("Grid")?,
                kind: ViewKind::Grid,
                config: ViewConfig::default(),
                sort_order: 0,
                created_at: 0,
                updated_at: 0,
            }),
        })))?;
        db.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
            dashboard: Box::new(DashboardDef {
                id: did,
                api_name: None,
                name: DisplayName::new("Home")?,
                description: String::new(),
                config: DashboardConfig::default(),
                sort_order: 0,
                created_at: 0,
                updated_at: 0,
            }),
        })))?;
        db.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
            profile: Box::new(ImportProfileDef {
                id: pid,
                table_id: tid,
                api_name: None,
                name: DisplayName::new("CSV Contacts")?,
                config: ImportProfileConfig {
                    format: ImportFormat::Csv,
                    delimiter: Some(';'),
                    has_header: true,
                    sheet_name: None,
                    date_format: DateFormatHint::IsoYmd,
                    upsert_mode: ImportUpsertMode::Upsert,
                    upsert_key_columns: vec![cid],
                    fk_policy: FkLookupPolicy::QuarantineMissing,
                    error_policy: ImportErrorPolicy::QuarantineCell,
                    mappings: Vec::new(),
                },
                created_at: 0,
                updated_at: 0,
            }),
        })))?;
        Ok(db)
    };

    let db1 = build_db(&tmp.path().join("db1"))?;
    std::thread::sleep(std::time::Duration::from_millis(15));
    let db2 = build_db(&tmp.path().join("db2"))?;

    let dump1 = export_schema_dump(&db1)?;
    let dump2 = export_schema_dump(&db2)?;
    assert_eq!(dump1, dump2);
    assert_eq!(dump1.tables.len(), 1);
    assert_eq!(dump1.columns.len(), 1);
    assert_eq!(dump1.scripts.len(), 1);
    assert_eq!(dump1.views.len(), 1);
    assert_eq!(dump1.dashboards.len(), 1);
    assert_eq!(dump1.import_profiles.len(), 1);

    let json1 = export_schema_dump_json(&db1, &tmp.path().join("dump1.json"))?;
    let json2 = export_schema_dump_json(&db2, &tmp.path().join("dump2.json"))?;
    assert_eq!(json1, json2, "schema dump JSON must be byte-identical");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("dump1.json"))?,
        json1
    );

    Ok(())
}

#[test]
fn audit002_f006_xlsx_sparse_grid_oom_and_inner_zip_bomb_rejected() -> TestResult {
    let tmp = TempDir::new()?;

    // 1. Crafted 2-cell sparse XLSX (`A1` + `XFD1048576`) must be rejected immediately without OOM.
    let sparse_path = tmp.path().join("sparse_oom.xlsx");
    {
        let f = File::create(&sparse_path)?;
        let mut zw = ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zw.start_file("[Content_Types].xml", opts)?;
        zw.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#,
        )?;
        zw.start_file("_rels/.rels", opts)?;
        zw.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
        )?;
        zw.start_file("xl/workbook.xml", opts)?;
        zw.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
        )?;
        zw.start_file("xl/_rels/workbook.xml.rels", opts)?;
        zw.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#,
        )?;
        zw.start_file("xl/worksheets/sheet1.xml", opts)?;
        zw.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <dimension ref="A1:XFD1048576"/>
  <sheetData>
    <row r="1"><c r="A1" t="inlineStr"><is><t>ok</t></is></c></row>
    <row r="1048576"><c r="XFD1048576" t="inlineStr"><is><t>boom</t></is></c></row>
  </sheetData>
</worksheet>"#,
        )?;
        zw.finish()?;
    }
    let sparse_err = read_xlsx_path(&sparse_path, None, false);
    assert!(
        matches!(
            sparse_err,
            Err(StorageError::InvalidState {
                code: "import_column_limit_exceeded" | "import_row_limit_exceeded"
            })
        ),
        "expected sparse XLSX column/row limit error, got {sparse_err:?}"
    );

    // 2. Inner-ZIP decompression bomb (>64 MiB uncompressed entry compressed down to ~70 KiB) rejected!
    let bomb_path = tmp.path().join("zip_bomb.xlsx");
    {
        let f = File::create(&bomb_path)?;
        let mut zw = ZipWriter::new(f);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zw.start_file("xl/bomb.xml", opts)?;
        let chunk = vec![b'A'; 1024 * 1024];
        for _ in 0..66 {
            zw.write_all(&chunk)?;
        }
        zw.finish()?;
    }
    let bomb_err = read_xlsx_path(&bomb_path, None, false);
    assert!(
        matches!(
            bomb_err,
            Err(StorageError::InvalidState {
                code: "archive_decompression_limit"
            })
        ),
        "expected archive_decompression_limit, got {bomb_err:?}"
    );
    Ok(())
}

#[test]
fn audit002_f007_multiplicative_row_col_cell_cap_rejected_csv_and_json() {
    use std::fmt::Write as _;

    // 512 columns x 4000 rows = 2,048,000 > MAX_IMPORT_TOTAL_CELLS (2,000,000) in <4 MiB text!
    let header = (0..512)
        .map(|i| format!("c{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let row = vec!["1"; 512].join(",");
    let mut csv_buf = String::with_capacity(5_000_000);
    csv_buf.push_str(&header);
    csv_buf.push('\n');
    for _ in 0..4_000 {
        csv_buf.push_str(&row);
        csv_buf.push('\n');
    }
    let csv_err = detect_and_parse_csv_bytes(csv_buf.as_bytes(), Some(','), true);
    assert!(
        matches!(
            csv_err,
            Err(StorageError::InvalidState {
                code: "import_cell_limit_exceeded"
            })
        ),
        "expected import_cell_limit_exceeded for CSV, got {csv_err:?}"
    );

    // NDJSON with 512 distinct keys on first row + 4000 tiny `{}` rows -> 512 * 4001 > 2,000,000!
    let mut first_obj = String::from("{");
    for i in 0..512 {
        if i > 0 {
            first_obj.push(',');
        }
        let _ = write!(first_obj, "\"k{i}\":1");
    }
    first_obj.push_str("}\n");
    let mut ndjson = String::with_capacity(first_obj.len() + 4_000 * 3);
    ndjson.push_str(&first_obj);
    for _ in 0..4_000 {
        ndjson.push_str("{}\n");
    }
    let json_err = read_json_bytes(ndjson.as_bytes(), true);
    assert!(
        matches!(
            json_err,
            Err(StorageError::InvalidState {
                code: "import_cell_limit_exceeded"
            })
        ),
        "expected import_cell_limit_exceeded for NDJSON, got {json_err:?}"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_f008_f022_archive_script_trust_triggers_rogue_tables_and_orphan_blobs() -> TestResult {
    let tmp = TempDir::new()?;
    let src_dir = tmp.path().join("src");
    let db = Database::create(&src_dir, &CreateConfig::new("SecArchive"))?;

    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("notes")?,
        display_name: DisplayName::new("Notes")?,
        description: String::new(),
        columns: vec![col_spec(
            cid,
            "body",
            "Body",
            FieldType::Text,
            TypeConfig::default(),
        )?],
    })))?;
    let sid = ScriptId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(sid),
        table_id: Some(tid),
        api_name: ApiName::new("trusted_action")?,
        display_name: DisplayName::new("Trusted Action")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: "return { ok: true };".to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;

    // 1. Export & import `.skra` archive: imported script MUST be downgraded to `Untrusted`!
    let archive_ok = tmp.path().join("valid.skra");
    export_skra_archive(&db, &archive_ok)?;
    let imported = import_skra_archive(&archive_ok, &tmp.path().join("imported_ok"))?;
    let scripts = imported.catalog()?.scripts;
    assert_eq!(scripts.len(), 1);
    assert_eq!(
        scripts[0].trust_state,
        ScriptTrust::Untrusted,
        "imported .skra archive must downgrade scripts to Untrusted"
    );
    assert!(imported.verify()?.ok);

    // 2. Archive containing an extra/orphan blob not in `_skra_blobs` MUST be rejected!
    let archive_orphan = tmp.path().join("orphan_blob.skra");
    {
        let src_zip_f = File::open(&archive_ok)?;
        let mut src_zip = zip::ZipArchive::new(src_zip_f)?;
        let dst_zip_f = File::create(&archive_orphan)?;
        let mut dst_zip = ZipWriter::new(dst_zip_f);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for i in 0..src_zip.len() {
            let mut e = src_zip.by_index(i)?;
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut e, &mut bytes)?;
            dst_zip.start_file(e.name()?, opts)?;
            dst_zip.write_all(&bytes)?;
        }
        let orphan_data = b"orphan-unreferenced-payload";
        let orphan_hash = skra_model::BlobHash::from_bytes(*blake3::hash(orphan_data).as_bytes());
        let entry_name = format!(
            "blobs/{}/{}",
            orphan_hash.shard_prefix(),
            orphan_hash.to_hex()
        );
        dst_zip.start_file(&entry_name, opts)?;
        dst_zip.write_all(orphan_data)?;
        dst_zip.finish()?;
    }
    let orphan_res = import_skra_archive(&archive_orphan, &tmp.path().join("imported_orphan"));
    assert!(
        matches!(
            orphan_res,
            Err(StorageError::InvalidState {
                code: "archive_unexpected_entry"
            })
        ),
        "archive with orphan blob must be rejected, got {:?}",
        orphan_res.err()
    );

    // 3. SQLite trigger or rogue table in `data.sqlite` MUST fail `verify` and `import_skra_archive`!
    let bad_dir = tmp.path().join("rogue_db");
    let bad_db = Database::create(&bad_dir, &CreateConfig::new("Rogue"))?;
    drop(bad_db);
    {
        let raw = Connection::open(bad_dir.join("data.sqlite"))?;
        raw.execute_batch(
            "CREATE TABLE evil_backdoor(x TEXT);
             CREATE TRIGGER evil_trig AFTER INSERT ON _skra_meta BEGIN SELECT 1; END;",
        )?;
    }
    let rep = Database::verify_readonly(&bad_dir)?;
    assert!(!rep.ok, "verify must reject triggers and rogue tables");
    assert!(rep.issues.iter().any(|i| i.detail.contains("evil_trig")));
    assert!(
        rep.issues
            .iter()
            .any(|i| i.detail.contains("evil_backdoor"))
    );
    Ok(())
}

#[test]
fn audit002_f009_path_guards_symlink_dotdot_trailing_slash_and_ancestor_symlinks() -> TestResult {
    #[cfg(unix)]
    {
        let tmp = TempDir::new()?;
        let db_dir = tmp.path().join("live_db");
        let db = Database::create(&db_dir, &CreateConfig::new("PathGuard"))?;
        let tid = TableId::new_v7();
        let cid = ColumnId::new_v7();
        db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: Some(tid),
            api_name: ApiName::new("t")?,
            display_name: DisplayName::new("T")?,
            description: String::new(),
            columns: vec![col_spec(
                cid,
                "a",
                "A",
                FieldType::Text,
                TypeConfig::default(),
            )?],
        })))?;

        // 1. `symlink/../data.sqlite-wal` where `symlink` points into `live_db/blobs`:
        //    lexical `..` collapse BEFORE symlink resolution previously bypassed the live-bundle guard!
        let sym_to_blobs = tmp.path().join("sym_to_blobs");
        std::os::unix::fs::symlink(db_dir.join("blobs"), &sym_to_blobs)?;
        let attack_wal = sym_to_blobs.join("..").join("data.sqlite-wal");
        let err = export_table_csv(&db, tid, &attack_wal, &CsvExportOptions::default());
        assert!(
            matches!(
                err,
                Err(StorageError::InvalidState {
                    code: "export_target_is_live_database" | "symlink_not_allowed"
                })
            ),
            "symlink/../data.sqlite-wal must be rejected, got {err:?}"
        );

        // 2. Ancestor symlink rejected before `create_dir_all`.
        let real_outside = tmp.path().join("outside_real");
        std::fs::create_dir_all(&real_outside)?;
        let sym_ancestor = tmp.path().join("sym_ancestor");
        std::os::unix::fs::symlink(&real_outside, &sym_ancestor)?;
        let nested_out = sym_ancestor.join("new_sub").join("out.csv");
        let err2 = export_table_csv(&db, tid, &nested_out, &CsvExportOptions::default());
        assert!(
            matches!(
                err2,
                Err(StorageError::InvalidState {
                    code: "symlink_not_allowed"
                })
            ),
            "ancestor symlink must be rejected, got {err2:?}"
        );
        assert!(
            !real_outside.join("new_sub").exists(),
            "rejected ancestor symlink must not create subdirectories"
        );

        // 3. Trailing-slash symlink `dest_dir/` rejected by `import_skra_archive`.
        let archive_path = tmp.path().join("ok.skra");
        export_skra_archive(&db, &archive_path)?;
        let empty_target = tmp.path().join("empty_target");
        std::fs::create_dir_all(&empty_target)?;
        let sym_dest = tmp.path().join("sym_dest");
        std::os::unix::fs::symlink(&empty_target, &sym_dest)?;
        let trailing = std::path::PathBuf::from(format!("{}/", sym_dest.display()));
        let err3 = import_skra_archive(&archive_path, &trailing);
        assert!(
            matches!(
                err3,
                Err(StorageError::InvalidState {
                    code: "symlink_not_allowed"
                })
            ),
            "trailing-slash symlink dest_dir must be rejected, got {:?}",
            err3.err()
        );
    }
    Ok(())
}

#[test]
fn audit002_f010_execute_batch_atomic_rollback_and_single_undo() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("batch_db"), &CreateConfig::new("Batch"))?;

    let tid = TableId::new_v7();
    let c_req = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("tasks")?,
        display_name: DisplayName::new("Tasks")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: Some(c_req),
            api_name: ApiName::new("title")?,
            display_name: DisplayName::new("Title")?,
            field_type: FieldType::Text,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints {
                required: Some(skra_model::Enforcement::Hard),
                ..ColumnConstraints::default()
            },
            default_value: None,
        }],
    })))?;

    // 1. Mid-batch failure MUST roll back the first insert completely!
    let failing_batch = vec![
        Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(c_req, CellValue::Text("valid-1".to_owned()))]),
        },
        Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(c_req, CellValue::Null)]), // Hard required violation!
        },
    ];
    let err = db.execute_batch(&failing_batch);
    assert!(matches!(err, Err(StorageError::ValidationFailed(_))));
    assert!(
        db.list_active_records(tid)?.is_empty(),
        "failed execute_batch must roll back all prior commands in the batch"
    );

    // 2. Non-batchable multi-command batch rejected cleanly up front.
    let bad_mix = vec![
        Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(c_req, CellValue::Text("x".to_owned()))]),
        },
        Command::Undo,
    ];
    assert!(matches!(
        db.execute_batch(&bad_mix),
        Err(StorageError::InvalidState {
            code: "command_not_batchable"
        })
    ));

    // 3. Valid multi-command batch commits atomically AND undoes in a single `Command::Undo`!
    let good_batch = vec![
        Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(c_req, CellValue::Text("row-a".to_owned()))]),
        },
        Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(c_req, CellValue::Text("row-b".to_owned()))]),
        },
    ];
    let outs = db.execute_batch(&good_batch)?;
    assert_eq!(outs.len(), 2);
    assert_eq!(outs[0].tx_id, outs[1].tx_id);
    assert_eq!(db.list_active_records(tid)?.len(), 2);

    db.execute(Command::Undo)?;
    assert!(
        db.list_active_records(tid)?.is_empty(),
        "single Undo must revert the entire execute_batch transaction"
    );
    Ok(())
}

#[test]
fn audit002_f012_f023_fail_closed_export_filter_and_csv_formula_neutralization() -> TestResult {
    use skra_model::FilterExpr;
    use skra_storage::exchange::{
        export_table_csv_with_options, export_table_json_with_options, neutralize_csv_formula,
    };

    // F-023: CSV formula injection vectors
    for dangerous in [
        "|calc",
        "\u{FEFF}=1+1",
        "\n=1+1",
        "\u{200B}+1+1",
        "\x01cmd",
        "  \t@SUM(A1)",
    ] {
        let out = neutralize_csv_formula(dangerous, false);
        assert!(
            out.starts_with('\''),
            "expected leading quote for `{dangerous:?}`, got `{out:?}`"
        );
    }
    assert_eq!(neutralize_csv_formula("-42.50", true), "-42.50");
    assert_eq!(neutralize_csv_formula("-42.50", false), "'-42.50");

    // F-012: TabularExportOptions.filter MUST fail closed across CSV, XLSX, JSON!
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("filter_db"), &CreateConfig::new("Filter"))?;
    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("rows")?,
        display_name: DisplayName::new("Rows")?,
        description: String::new(),
        columns: vec![col_spec(
            cid,
            "name",
            "Name",
            FieldType::Text,
            TypeConfig::default(),
        )?],
    })))?;

    let filtered_opts = TabularExportOptions {
        table_id: tid,
        format: ExportFormat::Csv,
        columns: None,
        filter: Some(FilterExpr::And(Vec::new())),
        sorts: Vec::new(),
        include_deleted: false,
        csv: CsvExportOptions::default(),
        sheet_name: None,
    };
    assert!(matches!(
        export_table_csv_with_options(&db, &filtered_opts, &tmp.path().join("f.csv")),
        Err(StorageError::InvalidState {
            code: "export_filter_requires_query_engine"
        })
    ));
    assert!(matches!(
        export_table_xlsx(&db, tid, &tmp.path().join("f.xlsx"), &filtered_opts),
        Err(StorageError::InvalidState {
            code: "export_filter_requires_query_engine"
        })
    ));
    assert!(matches!(
        export_table_json_with_options(&db, &filtered_opts, &tmp.path().join("f.json")),
        Err(StorageError::InvalidState {
            code: "export_filter_requires_query_engine"
        })
    ));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_f013_f014_decimal_grouping_and_column_wide_us_date_detection() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("dec_date"), &CreateConfig::new("DecDate"))?;

    let tid = TableId::new_v7();
    let c_label = ColumnId::new_v7();
    let c_amt = ColumnId::new_v7();
    let c_dt = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("ledger")?,
        display_name: DisplayName::new("Ledger")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_label,
                "label",
                "Label",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_amt,
                "amount",
                "Amount",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(c_dt, "when", "When", FieldType::Date, TypeConfig::default())?,
        ],
    })))?;

    // F-013 + F-014: US `"1,234.56"` -> 1234.56, EU `"1.234,56"` -> 1234.56, ambiguous `"1,234"`
    // and malformed `"1.2.3,45"` quarantined; US dates `03/15/2026` + `03/04/2026` BOTH parse as March!
    let csv_path = tmp.path().join("ledger.csv");
    std::fs::write(
        &csv_path,
        "label,amount,when\n\
         us,\"1,234.56\",03/15/2026\n\
         eu,\"1.234,56\",03/04/2026\n\
         ambig,\"1,234\",03/20/2026\n\
         bad,\"1.2.3,45\",03/21/2026\n",
    )?;
    let rep = run_tabular_import(
        &db,
        tid,
        &csv_path,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::Auto,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: Vec::new(),
        },
    )?;
    assert_eq!(rep.inserted_rows, 4);
    assert_eq!(rep.quarantined_cells, 2);

    let recs = db.list_active_records(tid)?;
    let find_row = |lbl: &str| {
        recs.iter()
            .find(|r| r.values.get(&c_label) == Some(&CellValue::Text(lbl.to_owned())))
            .cloned()
    };
    let expected_dec = "1234.56".parse::<Decimal>()?;
    let r_us = find_row("us").ok_or("missing us")?;
    let r_eu = find_row("eu").ok_or("missing eu")?;
    let r_ambig = find_row("ambig").ok_or("missing ambig")?;
    let r_bad = find_row("bad").ok_or("missing bad")?;

    assert_eq!(
        r_us.values.get(&c_amt),
        Some(&CellValue::Decimal(expected_dec))
    );
    assert_eq!(
        r_eu.values.get(&c_amt),
        Some(&CellValue::Decimal(expected_dec))
    );
    assert_eq!(r_ambig.values.get(&c_amt), Some(&CellValue::Null));
    assert_eq!(r_bad.values.get(&c_amt), Some(&CellValue::Null));
    assert_eq!(
        r_us.values.get(&c_dt),
        Some(&CellValue::Date(IsoDate::new(2026, 3, 15)?))
    );
    assert_eq!(
        r_eu.values.get(&c_dt),
        Some(&CellValue::Date(IsoDate::new(2026, 3, 4)?)),
        "03/04/2026 in an unambiguous US MM/DD/YYYY column must parse as March 4, NOT April 3"
    );

    // Genuinely ambiguous slash dates (all <= 12) MUST return `ambiguous_date_format` under Auto!
    let ambig_csv = tmp.path().join("ambig_dates.csv");
    std::fs::write(
        &ambig_csv,
        "label,amount,when\na,10.00,03/04/2026\nb,20.00,05/06/2026\n",
    )?;
    let ambig_err = run_tabular_import(
        &db,
        tid,
        &ambig_csv,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::Auto,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: Vec::new(),
        },
    );
    assert!(
        matches!(
            ambig_err,
            Err(StorageError::InvalidState {
                code: "ambiguous_date_format"
            })
        ),
        "ambiguous date column under Auto must fail closed, got {ambig_err:?}"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_f015_f016_f024_f025_fk_caches_upsert_error_policies_streaming_blobs_and_v5_guards()
-> TestResult {
    use skra_model::{FormulaConfig, FormulaResultType, Locale, SelectOption};

    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("full_imp"), &CreateConfig::new("FullImp"))?;

    // Target table `people(emp_no: Integer, name: Text [Hard Required])`
    let t_people = TableId::new_v7();
    let c_emp_no = ColumnId::new_v7();
    let c_person_name = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_people),
        api_name: ApiName::new("people")?,
        display_name: DisplayName::new("People")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_emp_no,
                "emp_no",
                "Emp No",
                FieldType::Integer,
                TypeConfig::default(),
            )?,
            ColumnSpec {
                column_id: Some(c_person_name),
                api_name: ApiName::new("name")?,
                display_name: DisplayName::new("Name")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints {
                    required: Some(skra_model::Enforcement::Hard),
                    ..ColumnConstraints::default()
                },
                default_value: None,
            },
        ],
    })))?;
    let alice_id = db
        .execute(Command::InsertRecord {
            table_id: t_people,
            record_id: None,
            values: BTreeMap::from([
                (c_emp_no, CellValue::Integer(100)),
                (c_person_name, CellValue::Text("Alice".to_owned())),
            ]),
        })?
        .record_id
        .ok_or("alice_id")?;

    // Source table `tickets(code, tags: MultiSelect, owner -> people, reviewer -> people, parent -> tickets, f_calc: Formula)`
    let t_tickets = TableId::new_v7();
    let c_code = ColumnId::new_v7();
    let c_tags = ColumnId::new_v7();
    let c_score = ColumnId::new_v7();
    let c_owner = ColumnId::new_v7();
    let c_reviewer = ColumnId::new_v7();
    let c_parent = ColumnId::new_v7();
    let c_formula = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_tickets),
        api_name: ApiName::new("tickets")?,
        display_name: DisplayName::new("Tickets")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_code,
                "code",
                "Code",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_tags,
                "tags",
                "Tags",
                FieldType::MultiSelect,
                TypeConfig {
                    select_options: vec![
                        SelectOption {
                            id: "a".to_owned(),
                            label: "Alpha".to_owned(),
                            color_token: None,
                        },
                        SelectOption {
                            id: "b".to_owned(),
                            label: "Beta".to_owned(),
                            color_token: None,
                        },
                    ],
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_score,
                "score",
                "Score",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
        ],
    })))?;
    for (cid, api, disp, target) in [
        (c_owner, "owner", "Owner", t_people),
        (c_reviewer, "reviewer", "Reviewer", t_people),
        (c_parent, "parent", "Parent", t_tickets),
    ] {
        db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
            relation_id: Some(RelationId::new_v7()),
            source_column_id: Some(cid),
            source_table_id: t_tickets,
            target_table_id: target,
            api_name: ApiName::new(api)?,
            display_name: DisplayName::new(disp)?,
            kind: RelationKind::Reference1ToN,
            on_delete: OnDeletePolicy::SetNull,
            reverse_api_name: None,
            reverse_display_name: None,
        })))?;
    }
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_tickets,
        column: Box::new(col_spec(
            c_formula,
            "f_calc",
            "Calc",
            FieldType::Formula,
            TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.code".to_owned(),
                    result_type: FormulaResultType::Text,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;

    // F-024: UpsertImportProfile MUST reject Formula column mapping!
    let bad_prof_res = db.execute(Command::Schema(Box::new(SchemaOp::UpsertImportProfile {
        profile: Box::new(ImportProfileDef {
            id: ImportProfileId::new_v7(),
            table_id: t_tickets,
            api_name: None,
            name: DisplayName::new("Bad Formula Profile")?,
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
                    source_header: "f_calc".to_owned(),
                    target_column_id: c_formula,
                    date_format: None,
                    fk_lookup_column_id: None,
                }],
            },
            created_at: 0,
            updated_at: 0,
        }),
    })));
    assert!(matches!(
        bad_prof_res,
        Err(StorageError::InvalidState {
            code: "unsupported_import_column_type"
        })
    ));

    // F-015: Two FK columns sharing `people(emp_no)` + self-referential `parent -> tickets(code)` +
    // CreateRelatedStub respecting `QuarantineCell` when `people.name` Hard Required fails!
    let csv_fk = tmp.path().join("tickets.csv");
    std::fs::write(
        &csv_fk,
        "code,tags,score,owner,reviewer,parent\n\
         T-1,\"b;a\",10.50,100,100,\n\
         T-2,\"a;b\",20.00,999,100,T-1\n",
    )?;
    let mappings = vec![
        ImportColumnMapping {
            source_header: "code".to_owned(),
            target_column_id: c_code,
            date_format: None,
            fk_lookup_column_id: None,
        },
        ImportColumnMapping {
            source_header: "tags".to_owned(),
            target_column_id: c_tags,
            date_format: None,
            fk_lookup_column_id: None,
        },
        ImportColumnMapping {
            source_header: "score".to_owned(),
            target_column_id: c_score,
            date_format: None,
            fk_lookup_column_id: None,
        },
        ImportColumnMapping {
            source_header: "owner".to_owned(),
            target_column_id: c_owner,
            date_format: None,
            fk_lookup_column_id: Some(c_emp_no),
        },
        ImportColumnMapping {
            source_header: "reviewer".to_owned(),
            target_column_id: c_reviewer,
            date_format: None,
            fk_lookup_column_id: Some(c_emp_no),
        },
        ImportColumnMapping {
            source_header: "parent".to_owned(),
            target_column_id: c_parent,
            date_format: None,
            fk_lookup_column_id: Some(c_code),
        },
    ];
    let rep_fk = run_tabular_import(
        &db,
        t_tickets,
        &csv_fk,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::CreateRelatedStub,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: mappings.clone(),
        },
    )?;
    assert_eq!(rep_fk.inserted_rows, 2);
    // T-2's owner `999` tried to create a stub on `people`, failed Hard Required on `name`,
    // and respected `QuarantineCell` instead of aborting the whole import!
    assert_eq!(rep_fk.quarantined_cells, 1);

    let t_recs = db.list_active_records(t_tickets)?;
    let t1 = t_recs
        .iter()
        .find(|r| r.values.get(&c_code) == Some(&CellValue::Text("T-1".to_owned())))
        .ok_or("missing T-1")?;
    let t2 = t_recs
        .iter()
        .find(|r| r.values.get(&c_code) == Some(&CellValue::Text("T-2".to_owned())))
        .ok_or("missing T-2")?;
    assert_eq!(
        t1.values.get(&c_owner),
        Some(&CellValue::Relation(alice_id))
    );
    assert_eq!(
        t1.values.get(&c_reviewer),
        Some(&CellValue::Relation(alice_id))
    );
    assert_eq!(
        t2.values.get(&c_parent),
        Some(&CellValue::Relation(t1.id)),
        "self-referential FK must resolve row inserted earlier in the same import batch"
    );
    assert_eq!(t2.values.get(&c_owner), Some(&CellValue::Null));
    // Materialized formula backfilled once at commit!
    assert_eq!(
        t1.values.get(&c_formula),
        Some(&CellValue::Text("T-1".to_owned()))
    );

    // F-025: Composite upsert key `(code, tags)` with reordered MultiSelect `"a;b"` vs `"b;a"`
    // MUST match T-1 and update it, while NULL-key row is skipped!
    let csv_upsert = tmp.path().join("tickets_upsert.csv");
    std::fs::write(
        &csv_upsert,
        "code,tags,score\nT-1,\"a;b\",99.00\n,\"a\",12.00\n",
    )?;
    let upsert_mappings = mappings[..3].to_vec();
    let rep_up = run_tabular_import(
        &db,
        t_tickets,
        &csv_upsert,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::Upsert,
            upsert_key_columns: vec![c_code, c_tags],
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: upsert_mappings.clone(),
        },
    )?;
    assert_eq!(rep_up.updated_rows, 1);
    assert_eq!(rep_up.inserted_rows, 0);
    assert_eq!(rep_up.skipped_rows, 1);

    // F-025: Unmapped upsert key rejected cleanly!
    let unmapped_err = run_tabular_import(
        &db,
        t_tickets,
        &csv_upsert,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::Upsert,
            upsert_key_columns: vec![c_owner],
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::QuarantineCell,
            mappings: upsert_mappings.clone(),
        },
    );
    assert!(matches!(
        unmapped_err,
        Err(StorageError::InvalidState {
            code: "upsert_key_column_not_mapped"
        })
    ));

    // F-025: AbortOnError rolls back entire import on bad row; SkipRow skips only bad row.
    let csv_err = tmp.path().join("tickets_err.csv");
    std::fs::write(
        &csv_err,
        "code,tags,score\nT-OK,\"a\",1.00\nT-BAD,\"a\",not_dec\n",
    )?;
    let abort_res = run_tabular_import(
        &db,
        t_tickets,
        &csv_err,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::AbortOnError,
            mappings: upsert_mappings.clone(),
        },
    );
    assert!(matches!(abort_res, Err(StorageError::ValidationFailed(_))));
    assert_eq!(db.list_active_records(t_tickets)?.len(), 2);

    let skip_rep = run_tabular_import(
        &db,
        t_tickets,
        &csv_err,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::SkipRow,
            mappings: upsert_mappings,
        },
    )?;
    assert_eq!(skip_rep.inserted_rows, 1);
    assert_eq!(skip_rep.skipped_rows, 1);

    // Locale::De CSV export formats decimals with comma.
    let de_csv = tmp.path().join("de.csv");
    export_table_csv(
        &db,
        t_tickets,
        &de_csv,
        &CsvExportOptions {
            delimiter: ';',
            locale: Some(Locale::De),
            ..CsvExportOptions::default()
        },
    )?;
    let de_text = std::fs::read_to_string(&de_csv)?;
    assert!(de_text.contains("99,00"));

    // F-016: Streaming `put_blob_from_file` + `export_blob_to_file` roundtrip (external >= 64 KiB).
    let src_blob_file = tmp.path().join("large_in.bin");
    let blob_payload: Vec<u8> = (0..(INLINE_BLOB_THRESHOLD_BYTES + 12_345))
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    std::fs::write(&src_blob_file, &blob_payload)?;
    let meta = db.put_blob_from_file(
        &src_blob_file,
        "application/octet-stream",
        Some("large.bin"),
    )?;
    assert_eq!(meta.tier, BlobTier::External);
    assert_eq!(meta.size_bytes, u64::try_from(blob_payload.len())?);

    let out_blob_file = tmp.path().join("large_out.bin");
    let exported_meta = db.export_blob_to_file(meta.hash, &out_blob_file)?;
    assert_eq!(exported_meta.hash, meta.hash);
    assert_eq!(std::fs::read(&out_blob_file)?, blob_payload);
    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
fn audit002_round2_f009_backup_protected_paths_and_dotdot_symlink_bypass_rejected() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("live_bundle");
    let db = Database::create(&db_dir, &CreateConfig::new("BackupGuard"))?;
    let tid = TableId::new_v7();
    let cid = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("docs")?,
        display_name: DisplayName::new("Docs")?,
        description: String::new(),
        columns: vec![col_spec(
            cid,
            "title",
            "Title",
            FieldType::Text,
            TypeConfig::default(),
        )?],
    })))?;

    // 1. `create_backup` must refuse `manifest.json`, `blobs/...`, and bundle root itself.
    for protected in [
        db_dir.join("manifest.json"),
        db_dir.join("MANIFEST.JSON"),
        db_dir.join("blobs").join("ab").join("deadbeef"),
        db_dir.clone(),
    ] {
        let err = db.create_backup(&protected);
        assert!(
            matches!(
                err,
                Err(StorageError::InvalidState {
                    code: "backup_target_is_live_database"
                })
            ),
            "expected backup_target_is_live_database for {}, got {err:?}",
            protected.display()
        );
    }

    // 2. `<tmp>/nonexistent/../sym_dir/out` must be rejected by export AND backup before create_dir_all!
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let outside = tmp.path().join("outside_real");
        std::fs::create_dir_all(&outside)?;
        let sym_dir = tmp.path().join("sym_dir");
        symlink(&outside, &sym_dir)?;

        let bypass_csv = tmp
            .path()
            .join("nonexistent")
            .join("..")
            .join("sym_dir")
            .join("escaped.csv");
        let csv_err = export_table_csv(&db, tid, &bypass_csv, &CsvExportOptions::default());
        assert!(
            matches!(
                csv_err,
                Err(StorageError::InvalidState {
                    code: "symlink_not_allowed"
                })
            ),
            "expected symlink_not_allowed on CSV bypass path, got {csv_err:?}"
        );
        assert!(!outside.join("escaped.csv").exists());
        assert!(!tmp.path().join("nonexistent").exists());

        let bypass_backup = tmp
            .path()
            .join("nonexistent")
            .join("..")
            .join("sym_dir")
            .join("escaped.sqlite");
        let bak_err = db.create_backup(&bypass_backup);
        assert!(
            matches!(
                bak_err,
                Err(StorageError::InvalidState {
                    code: "symlink_not_allowed"
                })
            ),
            "expected symlink_not_allowed on backup bypass path, got {bak_err:?}"
        );
        assert!(!outside.join("escaped.sqlite").exists());
        assert!(!tmp.path().join("nonexistent").exists());
    }

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round2_f014_date_auto_fail_closed_and_quarantine_preserves_column_lock() -> TestResult {
    // 1. `parse_date_with_hint(..., DateFormatHint::Auto)` fails closed on ambiguous slash dates.
    assert_eq!(
        skra_storage::exchange::parse_date_with_hint("03/04/2026", DateFormatHint::Auto),
        None
    );
    assert_eq!(
        skra_storage::exchange::parse_date_with_hint("03/15/2026", DateFormatHint::Auto),
        Some(IsoDate::new(2026, 3, 15)?)
    );
    assert_eq!(
        skra_storage::exchange::parse_date_with_hint("15/03/2026", DateFormatHint::Auto),
        Some(IsoDate::new(2026, 3, 15)?)
    );

    let tmp = TempDir::new()?;
    let db = Database::create(
        tmp.path().join("date_lock_db"),
        &CreateConfig::new("DateLock"),
    )?;
    let tid = TableId::new_v7();
    let c_label = ColumnId::new_v7();
    let c_when = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("events")?,
        display_name: DisplayName::new("Events")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_label,
                "label",
                "Label",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_when,
                "when_date",
                "When",
                FieldType::Date,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    let base_profile = ImportProfileConfig {
        format: ImportFormat::Csv,
        delimiter: Some(','),
        has_header: true,
        sheet_name: None,
        date_format: DateFormatHint::Auto,
        upsert_mode: ImportUpsertMode::InsertOnly,
        upsert_key_columns: Vec::new(),
        fk_policy: FkLookupPolicy::QuarantineMissing,
        error_policy: ImportErrorPolicy::QuarantineCell,
        mappings: Vec::new(),
    };

    // 2. US dates `03/15/2026` + `03/04/2026` + invalid `02/30/2026` under QuarantineCell:
    //    Invalid token must NOT disable MDY column locking -> both March dates parse as March,
    //    and `02/30/2026` is quarantined!
    let us_csv = tmp.path().join("us_with_bad.csv");
    std::fs::write(
        &us_csv,
        "label,when_date\nfirst,03/15/2026\nsecond,03/04/2026\nbad,02/30/2026\n",
    )?;
    let rep = run_tabular_import(&db, tid, &us_csv, &base_profile)?;
    assert_eq!(rep.inserted_rows, 3);
    assert_eq!(rep.quarantined_cells, 1);

    let recs = db.list_active_records(tid)?;
    let find_date = |lbl: &str| {
        recs.iter()
            .find(|r| r.values.get(&c_label) == Some(&CellValue::Text(lbl.to_owned())))
            .and_then(|r| r.values.get(&c_when))
            .cloned()
    };
    assert_eq!(
        find_date("first"),
        Some(CellValue::Date(IsoDate::new(2026, 3, 15)?))
    );
    assert_eq!(
        find_date("second"),
        Some(CellValue::Date(IsoDate::new(2026, 3, 4)?))
    );
    assert_eq!(find_date("bad"), Some(CellValue::Null));

    // 3. Mixed ISO + ambiguous slash (`2026-03-01` + `03/04/2026`) MUST fail closed!
    let iso_ambig_csv = tmp.path().join("iso_ambig.csv");
    std::fs::write(
        &iso_ambig_csv,
        "label,when_date\na,2026-03-01\nb,03/04/2026\n",
    )?;
    let ambig_err = run_tabular_import(&db, tid, &iso_ambig_csv, &base_profile);
    assert!(
        matches!(
            ambig_err,
            Err(StorageError::InvalidState {
                code: "ambiguous_date_format"
            })
        ),
        "expected ambiguous_date_format for ISO + ambiguous slash, got {ambig_err:?}"
    );

    // 4. Mixed ISO + unambiguous US (`2026-03-01` + `03/15/2026` + `03/04/2026`) locks slash to MDY!
    let iso_us_csv = tmp.path().join("iso_us.csv");
    std::fs::write(
        &iso_us_csv,
        "label,when_date\nmix_iso,2026-03-01\nmix_us1,03/15/2026\nmix_us2,03/04/2026\n",
    )?;
    let mix_rep = run_tabular_import(&db, tid, &iso_us_csv, &base_profile)?;
    assert_eq!(mix_rep.inserted_rows, 3);
    assert_eq!(mix_rep.quarantined_cells, 0);
    let recs_after = db.list_active_records(tid)?;
    let find_date_after = |lbl: &str| {
        recs_after
            .iter()
            .find(|r| r.values.get(&c_label) == Some(&CellValue::Text(lbl.to_owned())))
            .and_then(|r| r.values.get(&c_when))
            .cloned()
    };
    assert_eq!(
        find_date_after("mix_iso"),
        Some(CellValue::Date(IsoDate::new(2026, 3, 1)?))
    );
    assert_eq!(
        find_date_after("mix_us1"),
        Some(CellValue::Date(IsoDate::new(2026, 3, 15)?))
    );
    assert_eq!(
        find_date_after("mix_us2"),
        Some(CellValue::Date(IsoDate::new(2026, 3, 4)?))
    );

    Ok(())
}

#[test]
fn audit002_round2_f016_streaming_preview_bounds_rows_csv_json_and_ndjson() -> TestResult {
    use std::fmt::Write as _;

    let tmp = TempDir::new()?;

    // CSV with 750 rows -> preview caps inspected rows at 500 and returns 10 sample rows.
    let csv_path = tmp.path().join("many.csv");
    let mut csv_text = String::from("id,name\n");
    for i in 0..750 {
        let _ = writeln!(csv_text, "{i},row_{i}");
    }
    std::fs::write(&csv_path, &csv_text)?;
    let csv_prev = preview_tabular_import(&csv_path, ImportFormat::Csv, None, None, true, 10)?;
    assert_eq!(csv_prev.total_sample_rows, 500);
    assert_eq!(csv_prev.sample_rows.len(), 10);
    assert_eq!(csv_prev.columns[0].inferred_type, FieldType::Integer);

    // JSON array with 750 objects -> streaming SeqAccess stops at 500 without parsing full file!
    let json_path = tmp.path().join("many.json");
    let mut json_text = String::from("[\n");
    for i in 0..750 {
        if i > 0 {
            json_text.push_str(",\n");
        }
        let _ = write!(json_text, "{{\"id\":{i},\"name\":\"row_{i}\"}}");
    }
    json_text.push_str("\n]\n");
    std::fs::write(&json_path, &json_text)?;
    let json_prev = preview_tabular_import(&json_path, ImportFormat::Json, None, None, true, 10)?;
    assert_eq!(json_prev.total_sample_rows, 500);
    assert_eq!(json_prev.sample_rows.len(), 10);
    assert_eq!(json_prev.columns[0].inferred_type, FieldType::Integer);

    // NDJSON with 750 lines -> streaming line reader stops at 500.
    let ndjson_path = tmp.path().join("many.ndjson");
    let mut ndjson_text = String::new();
    for i in 0..750 {
        let _ = writeln!(ndjson_text, "{{\"id\":{i},\"name\":\"row_{i}\"}}");
    }
    std::fs::write(&ndjson_path, &ndjson_text)?;
    let nd_prev = preview_tabular_import(&ndjson_path, ImportFormat::Ndjson, None, None, true, 10)?;
    assert_eq!(nd_prev.total_sample_rows, 500);
    assert_eq!(nd_prev.sample_rows.len(), 10);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round2_f022_zip64_trailing_byte_and_prepended_junk_rejected() -> TestResult {
    let tmp = TempDir::new()?;

    // Helper: craft minimal ZIP64 EOCD (56B) + ZIP64 Locator (20B) + EOCD (22B).
    let build_crafted_zip64 =
        |entries: u64, cd_off_32: u32, prepend_junk: bool, append_zero: bool| {
            let mut buf = Vec::new();
            if prepend_junk {
                buf.push(0x00);
            }
            // ZIP64 EOCD at offset 0 (which is offset 1 if prepend_junk == true, so z64_off=0 mismatches!)
            let mut z64 = [0u8; 56];
            z64[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x06]);
            z64[4..12].copy_from_slice(&44u64.to_le_bytes());
            z64[24..32].copy_from_slice(&entries.to_le_bytes());
            z64[32..40].copy_from_slice(&entries.to_le_bytes());
            buf.extend_from_slice(&z64);

            // ZIP64 EOCD locator pointing at offset 0.
            let mut loc = [0u8; 20];
            loc[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x07]);
            loc[8..16].copy_from_slice(&0u64.to_le_bytes());
            loc[16..20].copy_from_slice(&1u32.to_le_bytes());
            buf.extend_from_slice(&loc);

            // Standard EOCD
            let mut eocd = [0u8; 22];
            eocd[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
            eocd[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
            eocd[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
            eocd[16..20].copy_from_slice(&cd_off_32.to_le_bytes());
            buf.extend_from_slice(&eocd);

            if append_zero {
                buf.push(0x00);
            }
            buf
        };

    // 1. Canonical ZIP64 EOCD claiming 1,000,000 entries -> rejected with archive_entry_limit!
    let limit_path = tmp.path().join("z64_limit.skra");
    std::fs::write(&limit_path, build_crafted_zip64(1_000_000, 0, false, false))?;
    let lim_skra_err = import_skra_archive(&limit_path, &tmp.path().join("out_limit")).err();
    assert!(
        matches!(
            lim_skra_err,
            Some(StorageError::InvalidState {
                code: "archive_entry_limit"
            })
        ),
        "expected archive_entry_limit on canonical ZIP64, got {lim_skra_err:?}"
    );
    let lim_xlsx_err = read_xlsx_path(&limit_path, None, false);
    assert!(
        matches!(
            lim_xlsx_err,
            Err(StorageError::InvalidState {
                code: "archive_entry_limit"
            })
        ),
        "expected archive_entry_limit on canonical XLSX ZIP64, got {lim_xlsx_err:?}"
    );

    // 2. Crafted ZIP64 EOCD + 1 trailing 0x00 byte MUST be rejected fail-closed as invalid EOCD!
    let trailing_path = tmp.path().join("z64_trailing.skra");
    std::fs::write(
        &trailing_path,
        build_crafted_zip64(1_000_000, 0, false, true),
    )?;
    let skra_err = import_skra_archive(&trailing_path, &tmp.path().join("out_trailing")).err();
    assert!(
        matches!(
            skra_err,
            Some(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on ZIP64 + trailing byte, got {skra_err:?}"
    );
    let xlsx_err = read_xlsx_path(&trailing_path, None, false);
    assert!(
        matches!(
            xlsx_err,
            Err(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on XLSX ZIP64 + trailing byte, got {xlsx_err:?}"
    );

    // 2. 1 prepended junk byte + central_directory_offset == 0xFFFF_FFFF MUST fail closed!
    let prepended_path = tmp.path().join("z64_prepended.skra");
    std::fs::write(
        &prepended_path,
        build_crafted_zip64(1_000_000, 0xFFFF_FFFF, true, false),
    )?;
    let prep_skra_err =
        import_skra_archive(&prepended_path, &tmp.path().join("out_prepended")).err();
    assert!(
        matches!(
            prep_skra_err,
            Some(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on prepended junk ZIP64, got {prep_skra_err:?}"
    );
    let prep_xlsx_err = read_xlsx_path(&prepended_path, None, false);
    assert!(
        matches!(
            prep_xlsx_err,
            Err(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on prepended junk XLSX, got {prep_xlsx_err:?}"
    );

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round2_f031_tabular_import_export_and_upsert_all_field_types() -> TestResult {
    use skra_model::SelectOption;

    let tmp = TempDir::new()?;
    let db = Database::create(
        tmp.path().join("all_types_db"),
        &CreateConfig::new("AllTypes"),
    )?;

    let tid = TableId::new_v7();
    let c_flt = ColumnId::new_v7();
    let c_dt = ColumnId::new_v7();
    let c_dur = ColumnId::new_v7();
    let c_sel = ColumnId::new_v7();
    let c_json = ColumnId::new_v7();
    let c_att = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("metrics")?,
        display_name: DisplayName::new("Metrics")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_flt,
                "flt",
                "Float",
                FieldType::Float,
                TypeConfig::default(),
            )?,
            col_spec(
                c_dt,
                "ts",
                "Timestamp",
                FieldType::DateTime,
                TypeConfig::default(),
            )?,
            col_spec(
                c_dur,
                "dur",
                "Duration",
                FieldType::Duration,
                TypeConfig::default(),
            )?,
            col_spec(
                c_sel,
                "status",
                "Status",
                FieldType::SingleSelect,
                TypeConfig {
                    select_options: vec![
                        SelectOption {
                            id: "opt_open".to_owned(),
                            label: "Open".to_owned(),
                            color_token: None,
                        },
                        SelectOption {
                            id: "opt_done".to_owned(),
                            label: "Completed".to_owned(),
                            color_token: None,
                        },
                    ],
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_json,
                "meta",
                "Meta",
                FieldType::Json,
                TypeConfig::default(),
            )?,
            col_spec(
                c_att,
                "files",
                "Files",
                FieldType::Attachment,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    let blob1 = db.put_blob("text/plain", Some("a.txt"), b"hello-a", None)?;
    let blob2 = db.put_blob("text/plain", Some("b.txt"), b"hello-b", None)?;
    let h1 = blob1.hash.to_hex();
    let h2 = blob2.hash.to_hex();

    // 1. Initial CSV import covering Float(0.0), DateTime, Duration, SingleSelect(by ID & label), Json, Attachment.
    let csv1 = tmp.path().join("init.csv");
    std::fs::write(
        &csv1,
        format!(
            "flt,ts,dur,status,meta,files\n\
             0.0,1700000000000,3600000,opt_open,\"{{\"\"k\"\":1}}\",{h1}\n\
             2.5,1700000005000,90000,completed,\"[1,2,3]\",{h1};{h2}\n"
        ),
    )?;
    let rep1 = run_tabular_import(
        &db,
        tid,
        &csv1,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::AbortOnError,
            mappings: Vec::new(),
        },
    )?;
    assert_eq!(rep1.inserted_rows, 2);

    // 2. Upsert with Float `-0.0` MUST match existing `0.0` record and update it cleanly!
    let csv2 = tmp.path().join("upsert_neg_zero.csv");
    std::fs::write(
        &csv2,
        format!(
            "flt,ts,dur,status,meta,files\n\
             -0.0,1700000099999,7200000,OPEN,\"{{\"\"k\"\":2}}\",{h2}\n"
        ),
    )?;
    let rep2 = run_tabular_import(
        &db,
        tid,
        &csv2,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::Upsert,
            upsert_key_columns: vec![c_flt],
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::AbortOnError,
            mappings: Vec::new(),
        },
    )?;
    assert_eq!(rep2.updated_rows, 1);
    assert_eq!(rep2.inserted_rows, 0);

    let recs = db.list_active_records(tid)?;
    assert_eq!(recs.len(), 2);
    let r_zero = recs
        .iter()
        .find(|r| r.values.get(&c_flt) == Some(&CellValue::Float(0.0)))
        .ok_or("missing 0.0 record")?;
    assert_eq!(
        r_zero.values.get(&c_dt),
        Some(&CellValue::DateTime(1_700_000_099_999))
    );
    assert_eq!(
        r_zero.values.get(&c_dur),
        Some(&CellValue::Duration(7_200_000))
    );
    assert_eq!(
        r_zero.values.get(&c_sel),
        Some(&CellValue::SingleSelect("opt_open".to_owned()))
    );
    assert_eq!(
        r_zero.values.get(&c_json),
        Some(&CellValue::Json(serde_json::json!({"k": 2})))
    );
    assert_eq!(
        r_zero.values.get(&c_att),
        Some(&CellValue::Attachments(vec![blob2.hash]))
    );

    let r_two = recs
        .iter()
        .find(|r| r.values.get(&c_flt) == Some(&CellValue::Float(2.5)))
        .ok_or("missing 2.5 record")?;
    assert_eq!(
        r_two.values.get(&c_sel),
        Some(&CellValue::SingleSelect("opt_done".to_owned()))
    );
    assert_eq!(
        r_two.values.get(&c_att),
        Some(&CellValue::Attachments(vec![blob1.hash, blob2.hash]))
    );

    // 3. Export CSV & JSON and verify all 6 types roundtrip intact.
    let exp_csv = tmp.path().join("out_types.csv");
    let exp_json = tmp.path().join("out_types.json");
    assert_eq!(
        export_table_csv(&db, tid, &exp_csv, &CsvExportOptions::default())?,
        2
    );
    assert_eq!(export_table_json(&db, tid, &exp_json, false)?, 2);
    let json_text = std::fs::read_to_string(&exp_json)?;
    assert!(json_text.contains(&h1));
    assert!(json_text.contains(&h2));
    assert!(json_text.contains("\"opt_done\""));
    assert!(json_text.contains("1700000099999"));
    assert!(json_text.contains("7200000"));
    assert!(db.verify()?.ok);
    Ok(())
}

#[cfg(unix)]
#[test]
fn audit002_round3_f009_import_archive_and_exports_collapse_dotdot_without_stray_dirs() -> TestResult
{
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("src_db"), &CreateConfig::new("Sample"))?;
    let tid = TableId::new_v7();
    let c_name = ColumnId::new_v7();
    let c_qty = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("items")?,
        display_name: DisplayName::new("Items")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_name,
                "name",
                "Name",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_qty,
                "qty",
                "Qty",
                FieldType::Integer,
                TypeConfig::default(),
            )?,
        ],
    })))?;
    let archive_path = tmp.path().join("sample.skra");
    export_skra_archive(&db, &archive_path)?;

    let real_dir = tmp.path().join("real_target_dir");
    std::fs::create_dir_all(&real_dir)?;
    let sym_dir = tmp.path().join("sym_dir");
    symlink(&real_dir, &sym_dir)?;

    // 1. `import_skra_archive(..., <tmp>/nonexistent/../sym_dir)` rejects with symlink_not_allowed
    //    AND does NOT create `<tmp>/nonexistent`!
    let sym_dest = tmp.path().join("nonexistent").join("..").join("sym_dir");
    let err = import_skra_archive(&archive_path, &sym_dest).err();
    assert!(
        matches!(
            err,
            Some(StorageError::InvalidState {
                code: "symlink_not_allowed"
            })
        ),
        "expected symlink_not_allowed, got {err:?}"
    );
    assert!(
        !tmp.path().join("nonexistent").exists(),
        "import_skra_archive must not create stray nonexistent dir"
    );

    // 2. Valid `<tmp>/nonexistent/../restored_ok` succeeds WITHOUT creating `nonexistent`!
    let good_dest = tmp
        .path()
        .join("nonexistent")
        .join("..")
        .join("restored_ok");
    let restored = import_skra_archive(&archive_path, &good_dest)?;
    assert!(!tmp.path().join("nonexistent").exists());
    assert!(restored.verify()?.ok);

    // 3. Export CSV and online backup to `<tmp>/nonexistent/../out.*` do NOT create `nonexistent`!
    let csv_dest = tmp.path().join("nonexistent").join("..").join("ok.csv");
    export_table_csv(&db, tid, &csv_dest, &CsvExportOptions::default())?;
    assert!(!tmp.path().join("nonexistent").exists());
    assert!(tmp.path().join("ok.csv").exists());

    let backup_dest = tmp.path().join("nonexistent").join("..").join("ok.sqlite");
    db.create_backup(&backup_dest)?;
    assert!(!tmp.path().join("nonexistent").exists());
    assert!(tmp.path().join("ok.sqlite").exists());

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round3_f016_cp1252_csv_decodes_utf8_colliding_bytes_and_rewinds_past_64k() -> TestResult
{
    let tmp = TempDir::new()?;
    let make_items_db = |path: std::path::PathBuf| -> Result<(Database, TableId, ColumnId), Box<dyn std::error::Error>> {
        let db = Database::create(path, &CreateConfig::new("Cp1252"))?;
        let tid = TableId::new_v7();
        let c_name = ColumnId::new_v7();
        let c_qty = ColumnId::new_v7();
        db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: Some(tid),
            api_name: ApiName::new("items")?,
            display_name: DisplayName::new("Items")?,
            description: String::new(),
            columns: vec![
                col_spec(
                    c_name,
                    "name",
                    "Name",
                    FieldType::Text,
                    TypeConfig::default(),
                )?,
                col_spec(
                    c_qty,
                    "qty",
                    "Qty",
                    FieldType::Integer,
                    TypeConfig::default(),
                )?,
            ],
        })))?;
        Ok((db, tid, c_name))
    };

    let (db, tid, c_name) = make_items_db(tmp.path().join("cp1252_db"))?;

    // Case 1: CP1252 CSV where `Müller` (0xFC) is in the 64 KiB probe alongside `Fuß“` (b"Fu\xDF\x93",
    // which is valid UTF-8 U+07D3 `Fuߓ`) and `Ü€` (b"\xDC\x80", which is valid UTF-8 U+0700 `܀`).
    let mut cp1252_bytes = Vec::new();
    cp1252_bytes.extend_from_slice(b"name,qty\n");
    cp1252_bytes.extend_from_slice(b"M\xFCller,1\n");
    cp1252_bytes.extend_from_slice(b"Fu\xDF\x93,2\n");
    cp1252_bytes.extend_from_slice(b"\xDC\x80,3\n");
    let csv_path = tmp.path().join("cp1252_collide.csv");
    std::fs::write(&csv_path, &cp1252_bytes)?;

    let rep = run_tabular_import(
        &db,
        tid,
        &csv_path,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::AbortOnError,
            mappings: Vec::new(),
        },
    )?;
    assert_eq!(rep.inserted_rows, 3);

    let recs = db.list_active_records(tid)?;
    let names: Vec<String> = recs
        .iter()
        .filter_map(|r| match r.values.get(&c_name) {
            Some(CellValue::Text(s)) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert!(names.iter().any(|s| s == "Müller"), "got {names:?}");
    assert!(names.iter().any(|s| s == "Fuß\u{201C}"), "got {names:?}");
    assert!(names.iter().any(|s| s == "Ü€"), "got {names:?}");
    assert!(
        !names
            .iter()
            .any(|s| s.contains('\u{07D3}') || s.contains('\u{0700}')),
        "must not mis-decode CP1252 bytes as UTF-8: {names:?}"
    );

    // Case 2: Late CP1252 transition past 64 KiB probe — `Fu\xDF\x93` and `\xDC\x80` appear BEFORE
    // 64 KiB (so the 64 KiB probe sees valid UTF-8!), and `M\xFCller` appears AFTER 64 KiB,
    // triggering a single rewind to `bom_offset` with `saw_cp1252 = true`.
    let mut late_bytes = Vec::new();
    late_bytes.extend_from_slice(b"name,qty\n");
    late_bytes.extend_from_slice(b"Fu\xDF\x93,10\n");
    late_bytes.extend_from_slice(b"\xDC\x80,11\n");
    let pad_row = format!("{},1\n", "a".repeat(90));
    while late_bytes.len() < 70_000 {
        late_bytes.extend_from_slice(pad_row.as_bytes());
    }
    late_bytes.extend_from_slice(b"M\xFCller,99\n");
    let late_path = tmp.path().join("cp1252_late_rewind.csv");
    std::fs::write(&late_path, &late_bytes)?;

    let (db2, tid2, c_name2) = make_items_db(tmp.path().join("cp1252_db2"))?;
    let rep2 = run_tabular_import(
        &db2,
        tid2,
        &late_path,
        &ImportProfileConfig {
            format: ImportFormat::Csv,
            delimiter: Some(','),
            has_header: true,
            sheet_name: None,
            date_format: DateFormatHint::IsoYmd,
            upsert_mode: ImportUpsertMode::InsertOnly,
            upsert_key_columns: Vec::new(),
            fk_policy: FkLookupPolicy::QuarantineMissing,
            error_policy: ImportErrorPolicy::AbortOnError,
            mappings: Vec::new(),
        },
    )?;
    assert!(rep2.inserted_rows > 700);
    let recs2 = db2.list_active_records(tid2)?;
    let names2: Vec<String> = recs2
        .iter()
        .filter_map(|r| match r.values.get(&c_name2) {
            Some(CellValue::Text(s)) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert!(names2.iter().any(|s| s == "Fuß\u{201C}"));
    assert!(names2.iter().any(|s| s == "Ü€"));
    assert!(names2.iter().any(|s| s == "Müller"));
    assert!(
        !names2
            .iter()
            .any(|s| s.contains('\u{07D3}') || s.contains('\u{0700}'))
    );

    Ok(())
}

#[test]
fn audit002_round3_f022_decoy_trailing_eocd_and_prepended_zip64_decoy_rejected() -> TestResult {
    let tmp = TempDir::new()?;

    // 1. Oversized ZIP64 archive + trailing 22-byte decoy ZIP32 EOCD (pointing at bogus cd_offset)
    //    MUST be rejected fail-closed so `zip` can never backtrack to the oversized EOCD!
    let mut decoy_trailing = Vec::new();
    let mut real_z64 = [0u8; 56];
    real_z64[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x06]);
    real_z64[4..12].copy_from_slice(&44u64.to_le_bytes());
    real_z64[24..32].copy_from_slice(&1_000_000u64.to_le_bytes());
    real_z64[32..40].copy_from_slice(&1_000_000u64.to_le_bytes());
    decoy_trailing.extend_from_slice(&real_z64);

    let mut real_loc = [0u8; 20];
    real_loc[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x07]);
    real_loc[8..16].copy_from_slice(&0u64.to_le_bytes());
    real_loc[16..20].copy_from_slice(&1u32.to_le_bytes());
    decoy_trailing.extend_from_slice(&real_loc);

    let mut real_eocd = [0u8; 22];
    real_eocd[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    real_eocd[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
    real_eocd[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
    real_eocd[12..16].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    real_eocd[16..20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    decoy_trailing.extend_from_slice(&real_eocd);

    // Append 22-byte decoy ZIP32 EOCD claiming 1 entry at offset 0 (where bytes are PK\x06\x06, not PK\x01\x02).
    let mut decoy_eocd = [0u8; 22];
    decoy_eocd[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    decoy_eocd[8..10].copy_from_slice(&1u16.to_le_bytes());
    decoy_eocd[10..12].copy_from_slice(&1u16.to_le_bytes());
    decoy_eocd[12..16].copy_from_slice(&46u32.to_le_bytes());
    decoy_eocd[16..20].copy_from_slice(&0u32.to_le_bytes());
    decoy_trailing.extend_from_slice(&decoy_eocd);

    let decoy_trailing_path = tmp.path().join("decoy_trailing.skra");
    std::fs::write(&decoy_trailing_path, &decoy_trailing)?;
    let err1 = import_skra_archive(&decoy_trailing_path, &tmp.path().join("out_decoy1")).err();
    assert!(
        matches!(
            err1,
            Some(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on trailing decoy EOCD, got {err1:?}"
    );
    let err1_xlsx = read_xlsx_path(&decoy_trailing_path, None, false);
    assert!(
        matches!(
            err1_xlsx,
            Err(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on XLSX trailing decoy EOCD, got {err1_xlsx:?}"
    );

    // 2. Prepended-junk + 56-byte decoy ZIP64 EOCD at offset 0 (`total=0, record_size=44`),
    //    followed by real oversized ZIP64 EOCD at offset 56 (`total=1_000_000, record_size=44`),
    //    ZIP64 Locator at offset 112 with `z64_off=0`, and EOCD at offset 132:
    //    `record_size + 12 (56) != loc_abs - z64_off (112)` -> MUST be rejected!
    let mut prepended_decoy = Vec::new();
    let mut decoy_z64 = [0u8; 56];
    decoy_z64[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x06]);
    decoy_z64[4..12].copy_from_slice(&44u64.to_le_bytes());
    prepended_decoy.extend_from_slice(&decoy_z64);
    prepended_decoy.extend_from_slice(&real_z64);
    prepended_decoy.extend_from_slice(&real_loc);
    prepended_decoy.extend_from_slice(&real_eocd);

    let prepended_decoy_path = tmp.path().join("prepended_z64_decoy.skra");
    std::fs::write(&prepended_decoy_path, &prepended_decoy)?;
    let err2 = import_skra_archive(&prepended_decoy_path, &tmp.path().join("out_decoy2")).err();
    assert!(
        matches!(
            err2,
            Some(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on prepended decoy ZIP64 EOCD, got {err2:?}"
    );
    let err2_xlsx = read_xlsx_path(&prepended_decoy_path, None, false);
    assert!(
        matches!(
            err2_xlsx,
            Err(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on XLSX prepended decoy ZIP64 EOCD, got {err2_xlsx:?}"
    );

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit002_round4_f022_corrupt_cdfh_trailing_decoy_cannot_backtrack_to_zip64() -> TestResult {
    let tmp = TempDir::new()?;

    let mut real_z64 = [0u8; 56];
    real_z64[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x06]);
    real_z64[4..12].copy_from_slice(&44u64.to_le_bytes());
    real_z64[24..32].copy_from_slice(&1_000_000u64.to_le_bytes());
    real_z64[32..40].copy_from_slice(&1_000_000u64.to_le_bytes());

    let mut real_loc = [0u8; 20];
    real_loc[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x07]);
    real_loc[16..20].copy_from_slice(&1u32.to_le_bytes());

    let mut real_eocd = [0u8; 22];
    real_eocd[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    real_eocd[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes());
    real_eocd[10..12].copy_from_slice(&0xFFFFu16.to_le_bytes());
    real_eocd[12..16].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    real_eocd[16..20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());

    let mut payload = vec![0u8; 256];
    let z64_pos = u64::try_from(payload.len())?;
    payload.extend_from_slice(&real_z64);
    real_loc[8..16].copy_from_slice(&z64_pos.to_le_bytes());
    payload.extend_from_slice(&real_loc);
    payload.extend_from_slice(&real_eocd);

    // 46-byte corrupt CDFH starting with `PK\x01\x02` (`file_name_length = 0xFFFF`) + canonical
    // trailing decoy EOCD pointing directly at it. Must fail closed BEFORE `zip` backtracks!
    let corrupt_cd_off = u32::try_from(payload.len())?;
    let mut corrupt_cdfh = [0u8; 46];
    corrupt_cdfh[0..4].copy_from_slice(b"PK\x01\x02");
    corrupt_cdfh[28..30].copy_from_slice(&0xFFFFu16.to_le_bytes());
    payload.extend_from_slice(&corrupt_cdfh);

    let mut trailing_decoy = [0u8; 22];
    trailing_decoy[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    trailing_decoy[8..10].copy_from_slice(&1u16.to_le_bytes());
    trailing_decoy[10..12].copy_from_slice(&1u16.to_le_bytes());
    trailing_decoy[12..16].copy_from_slice(&46u32.to_le_bytes());
    trailing_decoy[16..20].copy_from_slice(&corrupt_cd_off.to_le_bytes());
    payload.extend_from_slice(&trailing_decoy);

    let path = tmp.path().join("corrupt_cd_decoy.skra");
    std::fs::write(&path, &payload)?;
    let err_skra = import_skra_archive(&path, &tmp.path().join("out_corrupt_cd")).err();
    assert!(
        matches!(
            err_skra,
            Some(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on corrupt-CDFH decoy, got {err_skra:?}"
    );
    let err_xlsx = read_xlsx_path(&path, None, false);
    assert!(
        matches!(
            err_xlsx,
            Err(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on XLSX corrupt-CDFH decoy, got {err_xlsx:?}"
    );

    // 4. Round-5 F-022 exploit A: EOCD comment smuggling (valid 0-entry outer EOCD whose 100-byte
    //    comment embeds [fake_z64 | fake_loc | fake_eocd | 0x00, 0x00]). Must fail closed!
    let mut comment_smuggle = vec![0u8; 512];
    let outer_eocd_abs = u64::try_from(comment_smuggle.len())?;
    let mut outer_eocd = [0u8; 22];
    outer_eocd[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    outer_eocd[16..20].copy_from_slice(&u32::try_from(outer_eocd_abs)?.to_le_bytes());
    outer_eocd[20..22].copy_from_slice(&100u16.to_le_bytes());
    comment_smuggle.extend_from_slice(&outer_eocd);
    let inner_z64_off = outer_eocd_abs + 22;
    comment_smuggle.extend_from_slice(&real_z64);
    let mut inner_loc = real_loc;
    inner_loc[8..16].copy_from_slice(&inner_z64_off.to_le_bytes());
    comment_smuggle.extend_from_slice(&inner_loc);
    comment_smuggle.extend_from_slice(&real_eocd);
    comment_smuggle.extend_from_slice(&[0u8, 0u8]);

    let comment_smuggle_path = tmp.path().join("comment_smuggle.skra");
    std::fs::write(&comment_smuggle_path, &comment_smuggle)?;
    let err_cs = import_skra_archive(&comment_smuggle_path, &tmp.path().join("out_cs")).err();
    assert!(
        matches!(
            err_cs,
            Some(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on EOCD comment smuggling, got {err_cs:?}"
    );
    assert!(matches!(
        read_xlsx_path(&comment_smuggle_path, None, false),
        Err(StorageError::InvalidState {
            code: "archive_invalid_eocd"
        })
    ));

    // 5. Round-5 F-022 exploit B: ZIP64 extensible data sector smuggling (`record_size = 144`,
    //    embedding [fake_z64 | fake_loc | fake_eocd] inside bytes [z64_off+56..loc_abs]).
    let mut ext_smuggle = vec![0u8; 512];
    let z64_ext_off = u64::try_from(ext_smuggle.len())?;
    let mut outer_z64 = [0u8; 56];
    outer_z64[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x06]);
    outer_z64[4..12].copy_from_slice(&144u64.to_le_bytes()); // 44 + 100 extensible bytes
    outer_z64[48..56].copy_from_slice(&z64_ext_off.to_le_bytes());
    ext_smuggle.extend_from_slice(&outer_z64);
    let smuggled_z64_off = z64_ext_off + 56;
    ext_smuggle.extend_from_slice(&real_z64);
    let mut smuggled_loc = real_loc;
    smuggled_loc[8..16].copy_from_slice(&smuggled_z64_off.to_le_bytes());
    ext_smuggle.extend_from_slice(&smuggled_loc);
    ext_smuggle.extend_from_slice(&real_eocd);
    ext_smuggle.extend_from_slice(&[0u8, 0u8]);
    let mut outer_loc = real_loc;
    outer_loc[8..16].copy_from_slice(&z64_ext_off.to_le_bytes());
    ext_smuggle.extend_from_slice(&outer_loc);
    ext_smuggle.extend_from_slice(&real_eocd);

    let ext_smuggle_path = tmp.path().join("ext_smuggle.skra");
    std::fs::write(&ext_smuggle_path, &ext_smuggle)?;
    let err_ext_sector = import_skra_archive(&ext_smuggle_path, &tmp.path().join("out_es")).err();
    assert!(
        matches!(
            err_ext_sector,
            Some(StorageError::InvalidState {
                code: "archive_invalid_eocd"
            })
        ),
        "expected archive_invalid_eocd on ZIP64 extensible data sector smuggling, got {err_ext_sector:?}"
    );
    Ok(())
}

#[test]
fn audit002_round6_f022_zip32_zip64_differential_and_nonzero_offset_rejected() -> TestResult {
    let tmp = TempDir::new()?;

    // 1. Exploit A: ZIP64 locator + 0-entry ZIP64 EOCD paired with ZIP32 EOCD having
    //    `total_entries_16 = 0` (so `zip` stays in ZIP32 mode!) and `disk_entries_16 = 0xFFFF`
    //    (which would trigger `Vec::with_capacity(65_535)` in `zip 7.3`). Must fail closed!
    let mut diff_a = vec![0u8; 65_536];
    let z64_off = 65_536u64;
    let mut z64 = [0u8; 56];
    z64[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x06]);
    z64[4..12].copy_from_slice(&44u64.to_le_bytes());
    z64[48..56].copy_from_slice(&z64_off.to_le_bytes());
    diff_a.extend_from_slice(&z64);

    let mut loc = [0u8; 20];
    loc[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x07]);
    loc[8..16].copy_from_slice(&z64_off.to_le_bytes());
    loc[16..20].copy_from_slice(&1u32.to_le_bytes());
    diff_a.extend_from_slice(&loc);

    let mut eocd = [0u8; 22];
    eocd[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    eocd[8..10].copy_from_slice(&0xFFFFu16.to_le_bytes()); // disk_entries_16 = 65535
    eocd[10..12].copy_from_slice(&0u16.to_le_bytes()); // total_entries_16 = 0 (may_be_zip64() == false!)
    diff_a.extend_from_slice(&eocd);

    let diff_a_path = tmp.path().join("zip32_zip64_diff_a.skra");
    std::fs::write(&diff_a_path, &diff_a)?;
    assert!(matches!(
        import_skra_archive(&diff_a_path, &tmp.path().join("out_diff_a")).err(),
        Some(StorageError::InvalidState {
            code: "archive_invalid_eocd"
        })
    ));
    assert!(matches!(
        read_xlsx_path(&diff_a_path, None, false),
        Err(StorageError::InvalidState {
            code: "archive_invalid_eocd"
        })
    ));

    // 2. Exploit B: ZIP64 locator + valid 1-entry ZIP64 EOCD at `cd_off = L + 81`, paired with
    //    ZIP32 EOCD having `total_entries_16 = 1` and mismatched `cd_offset_32 = L` (so `zip`
    //    stays in ZIP32 mode and would see a different `cd_off` when unmasked in `calamine`).
    let mut diff_b = vec![0u8; 512];
    let l_off = u32::try_from(diff_b.len())?;
    let mut bad_cdfh = [0u8; 50];
    bad_cdfh[0..4].copy_from_slice(b"PK\x01\x02");
    bad_cdfh[28..30].copy_from_slice(&0xFFFFu16.to_le_bytes());
    diff_b.extend_from_slice(&bad_cdfh);
    // 31-byte LFH for 0-byte stored file "a"
    let mut lfh = [0u8; 31];
    lfh[0..4].copy_from_slice(b"PK\x03\x04");
    lfh[26..28].copy_from_slice(&1u16.to_le_bytes());
    lfh[30] = b'a';
    diff_b.extend_from_slice(&lfh);
    let cd_off_b = u64::try_from(diff_b.len())?;
    let mut good_cdfh = [0u8; 47];
    good_cdfh[0..4].copy_from_slice(b"PK\x01\x02");
    good_cdfh[28..30].copy_from_slice(&1u16.to_le_bytes());
    good_cdfh[42..46].copy_from_slice(&(l_off - 31).to_le_bytes());
    good_cdfh[46] = b'a';
    diff_b.extend_from_slice(&good_cdfh);
    let z64_off_b = u64::try_from(diff_b.len())?;
    let mut z64_b = [0u8; 56];
    z64_b[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x06]);
    z64_b[4..12].copy_from_slice(&44u64.to_le_bytes());
    z64_b[24..32].copy_from_slice(&1u64.to_le_bytes());
    z64_b[32..40].copy_from_slice(&1u64.to_le_bytes());
    z64_b[40..48].copy_from_slice(&47u64.to_le_bytes());
    z64_b[48..56].copy_from_slice(&cd_off_b.to_le_bytes());
    diff_b.extend_from_slice(&z64_b);
    let mut loc_b = [0u8; 20];
    loc_b[0..4].copy_from_slice(&[0x50, 0x4B, 0x06, 0x07]);
    loc_b[8..16].copy_from_slice(&z64_off_b.to_le_bytes());
    loc_b[16..20].copy_from_slice(&1u32.to_le_bytes());
    diff_b.extend_from_slice(&loc_b);
    let mut eocd_b = [0u8; 22];
    eocd_b[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    eocd_b[8..10].copy_from_slice(&1u16.to_le_bytes());
    eocd_b[10..12].copy_from_slice(&1u16.to_le_bytes());
    eocd_b[12..16].copy_from_slice(&47u32.to_le_bytes());
    eocd_b[16..20].copy_from_slice(&l_off.to_le_bytes()); // mismatched vs cd_off_b!
    diff_b.extend_from_slice(&eocd_b);

    let diff_b_path = tmp.path().join("zip32_zip64_diff_b.xlsx");
    std::fs::write(&diff_b_path, &diff_b)?;
    assert!(matches!(
        read_xlsx_path(&diff_b_path, None, false),
        Err(StorageError::InvalidState {
            code: "archive_invalid_eocd"
        })
    ));
    Ok(())
}

#[test]
fn audit002_round7_f022_ole_polyglot_prefix_and_sst_unique_count_oom_rejected() -> TestResult {
    let tmp = TempDir::new()?;

    // 1. OLE/CFB polyglot prefix (512-byte OLE header with difat_len=u32::MAX + fat_len=u32::MAX)
    //    followed by a canonical 0-entry ZIP32 EOCD (`archive.offset() == 0`). Must fail BEFORE
    //    `calamine::cfb::Cfb::new` can allocate 16 GiB!
    let mut ole_polyglot = vec![0u8; 512];
    ole_polyglot[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    ole_polyglot[30..32].copy_from_slice(&9u16.to_le_bytes()); // Small 512-byte sectors
    ole_polyglot[32..34].copy_from_slice(&6u16.to_le_bytes());
    ole_polyglot[44..48].copy_from_slice(&u32::MAX.to_le_bytes()); // fat_len = u32::MAX
    ole_polyglot[62..66].copy_from_slice(&u32::MAX.to_le_bytes()); // difat_len = u32::MAX
    let mut eocd_zero = [0u8; 22];
    eocd_zero[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    eocd_zero[16..20].copy_from_slice(&512u32.to_le_bytes());
    ole_polyglot.extend_from_slice(&eocd_zero);

    let ole_path = tmp.path().join("ole_polyglot.xlsx");
    std::fs::write(&ole_path, &ole_polyglot)?;
    assert!(matches!(
        read_xlsx_path(&ole_path, None, false),
        Err(StorageError::InvalidState {
            code: "archive_invalid_eocd"
        })
    ));

    // Also 1-entry OLE-prefixed ZIP32 (`archive.offset() == 0`) must be rejected at offset 0.
    let mut ole_one = ole_polyglot[..512].to_vec();
    let mut lfh = [0u8; 31];
    lfh[0..4].copy_from_slice(b"PK\x03\x04");
    lfh[26..28].copy_from_slice(&1u16.to_le_bytes());
    lfh[30] = b'a';
    ole_one.extend_from_slice(&lfh);
    let cd_off = u32::try_from(ole_one.len())?;
    let mut cdfh = [0u8; 47];
    cdfh[0..4].copy_from_slice(b"PK\x01\x02");
    cdfh[28..30].copy_from_slice(&1u16.to_le_bytes());
    cdfh[42..46].copy_from_slice(&512u32.to_le_bytes());
    cdfh[46] = b'a';
    ole_one.extend_from_slice(&cdfh);
    let mut eocd_one = [0u8; 22];
    eocd_one[0..4].copy_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    eocd_one[8..10].copy_from_slice(&1u16.to_le_bytes());
    eocd_one[10..12].copy_from_slice(&1u16.to_le_bytes());
    eocd_one[12..16].copy_from_slice(&47u32.to_le_bytes());
    eocd_one[16..20].copy_from_slice(&cd_off.to_le_bytes());
    ole_one.extend_from_slice(&eocd_one);
    let ole_one_path = tmp.path().join("ole_polyglot_one.xlsx");
    std::fs::write(&ole_one_path, &ole_one)?;
    assert!(matches!(
        read_xlsx_path(&ole_one_path, None, false),
        Err(StorageError::InvalidState {
            code: "archive_invalid_eocd"
        })
    ));

    // 2. Canonical `.xlsx` containing `xl/sharedStrings.xml` AND `XL\sharedStrings.xml` with
    //    `uniqueCount="18446744073709551615"` or `uniqueCount = "1000000000"` must be rejected
    //    before `calamine` calls `self.strings.reserve(n)`!
    for (idx, (entry_name, xml)) in [
        (
            "xl/sharedStrings.xml",
            r#"<sst uniqueCount="18446744073709551615"></sst>"#,
        ),
        (
            r"XL\sharedStrings.xml",
            r#"<sst   uniqueCount = "1000000000"></sst>"#,
        ),
        (
            "xl/sharedStrings.xml",
            r#"<sst a="uniqueCount=" uniqueCount="18446744073709551615"></sst>"#,
        ),
        (
            "xl/sharedStrings.xml",
            r#"<sst a='uniqueCount=' uniqueCount="10000000000"></sst>"#,
        ),
        (
            "xl/sharedStrings.xml",
            r#"<sst a="uniqueCount="uniqueCount="18446744073709551615"/>"#,
        ),
        (
            "xl/sharedStrings.xml",
            r#"<sst uniqueCount="+18446744073709551615"/>"#,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let sst_path = tmp.path().join(format!("sst_oom_{idx}.xlsx"));
        let f = File::create(&sst_path)?;
        let mut zw = ZipWriter::new(f);
        zw.start_file(
            entry_name,
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
        )?;
        zw.write_all(xml.as_bytes())?;
        zw.finish()?;

        assert!(
            matches!(
                read_xlsx_path(&sst_path, None, false),
                Err(StorageError::InvalidState {
                    code: "archive_decompression_limit"
                })
            ),
            "expected archive_decompression_limit for `{entry_name}`"
        );
    }
    Ok(())
}
