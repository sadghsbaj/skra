//! Comprehensive M1 integration tests for `skra-storage`.
//!
//! Covers bundle lifecycle, header/version safety, all field types, readable SQLite views,
//! hard/soft constraints, dry-run & 12-step atomic rebuilds with quarantine, soft-delete
//! referential policies (including cyclic cascades), M:N links, Undo/Redo, and tiered blobs.

#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::fs;

use rusqlite::Connection;
use skra_model::schema::{BoundRule, MaxLengthRule, RegexRule};
use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnId, ColumnSpec, Command, Decimal, DisplayName,
    Enforcement, FieldType, IsoDate, IssueKind, IssueSeverity, OnDeletePolicy, RecordId,
    RelationId, RelationKind, SchemaOp, SelectOption, TableId, TextSubtype, TypeConfig,
    ValidationCode,
};
use skra_storage::{
    BlobTier, CreateConfig, Database, INLINE_BLOB_THRESHOLD_BYTES, OpenWarning, StorageError,
    StoragePolicy,
};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn api(s: &str) -> Result<ApiName, skra_model::ModelError> {
    ApiName::new(s)
}

fn disp(s: &str) -> Result<DisplayName, skra_model::ModelError> {
    DisplayName::new(s)
}

#[test]
fn bundle_lifecycle_headers_manifest_regeneration_and_cloud_warning() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("Dropbox").join("finanzen");

    let db = Database::create(&db_dir, &CreateConfig::new("Finanzen"))?;
    assert_eq!(db.manifest().name, "Finanzen");
    assert!(db.verify()?.ok);

    // Creating again at the same path fails with AlreadyExists.
    assert!(matches!(
        Database::create(&db_dir, &CreateConfig::new("Finanzen")),
        Err(StorageError::AlreadyExists(_))
    ));
    drop(db);

    // Plant a stale orphan temp file (> 60s old), a fresh in-flight temp file (< 60s old),
    // and corrupt manifest.json to verify safe recovery on open (F-020).
    let stale_tmp = db_dir.join("tmp").join("orphan.tmp");
    fs::write(&stale_tmp, b"stale")?;
    let stale_file = fs::OpenOptions::new().write(true).open(&stale_tmp)?;
    stale_file.set_modified(
        std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(120))
            .ok_or("time underflow")?,
    )?;
    drop(stale_file);
    let fresh_tmp = db_dir.join("tmp").join("in_flight.tmp");
    fs::write(&fresh_tmp, b"in-flight")?;
    fs::write(db_dir.join("manifest.json"), b"{corrupt")?;

    let opened = Database::open(&db_dir, StoragePolicy::default())?;
    assert!(!stale_tmp.exists());
    assert!(fresh_tmp.exists());
    assert!(
        opened
            .warnings
            .iter()
            .any(|w| matches!(w, OpenWarning::ManifestRegenerated))
    );
    assert!(opened.warnings.iter().any(|w| matches!(
        w,
        OpenWarning::LiveDatabaseInCloudSyncFolder { detected_provider } if detected_provider == "Dropbox"
    )));
    assert!(opened.db.verify()?.ok);

    // Non-Skra SQLite database is rejected.
    let foreign_dir = tmp.path().join("foreign");
    fs::create_dir_all(&foreign_dir)?;
    {
        let c = Connection::open(foreign_dir.join("data.sqlite"))?;
        c.execute_batch("CREATE TABLE unrelated(x INTEGER);")?;
    }
    assert!(matches!(
        Database::open(&foreign_dir, StoragePolicy::default()),
        Err(StorageError::NotASkraDatabase { .. })
    ));

    // Newer user_version is rejected cleanly.
    let newer_dir = tmp.path().join("newer");
    let newer = Database::create(&newer_dir, &CreateConfig::new("Future"))?;
    drop(newer);
    {
        let c = Connection::open(newer_dir.join("data.sqlite"))?;
        c.pragma_update(None, "user_version", 999u32)?;
    }
    assert!(matches!(
        Database::open(&newer_dir, StoragePolicy::default()),
        Err(StorageError::UnsupportedNewerFormat { found: 999, .. })
    ));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn full_field_type_roundtrip_and_readable_sqlite_views() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("types"), &CreateConfig::new("Types"))?;

    let blob = db.put_blob("text/plain", Some("note.txt"), b"hello attachment", None)?;
    assert_eq!(blob.tier, BlobTier::Inline);

    let c_text = ColumnId::new_v7();
    let c_int = ColumnId::new_v7();
    let c_dec = ColumnId::new_v7();
    let c_flt = ColumnId::new_v7();
    let c_bool = ColumnId::new_v7();
    let c_date = ColumnId::new_v7();
    let c_dt = ColumnId::new_v7();
    let c_dur = ColumnId::new_v7();
    let c_single = ColumnId::new_v7();
    let c_multi = ColumnId::new_v7();
    let c_att = ColumnId::new_v7();
    let c_json = ColumnId::new_v7();

    let status_opts = vec![
        SelectOption {
            id: "opt_open".to_owned(),
            label: "Open".to_owned(),
            color_token: Some("primary".to_owned()),
        },
        SelectOption {
            id: "opt_paid".to_owned(),
            label: "Paid".to_owned(),
            color_token: None,
        },
    ];

    let out = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: api("order_items")?,
        // Deliberately use a reserved SQL keyword + Unicode to verify safe quoting in VIEWs.
        display_name: disp("Order")?,
        description: "Test all types".to_owned(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_text),
                api_name: api("title")?,
                display_name: disp("Bezeichnung")?,
                field_type: FieldType::Text,
                type_config: TypeConfig {
                    text_subtype: TextSubtype::Markdown,
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_int),
                api_name: api("qty")?,
                display_name: disp("Menge")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: Some(CellValue::Integer(1)),
            },
            ColumnSpec {
                column_id: Some(c_dec),
                api_name: api("amount")?,
                display_name: disp("Betrag (€)")?,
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
                column_id: Some(c_flt),
                api_name: api("weight")?,
                display_name: disp("Gewicht")?,
                field_type: FieldType::Float,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_bool),
                api_name: api("done")?,
                display_name: disp("Erledigt")?,
                field_type: FieldType::Boolean,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_date),
                api_name: api("due_date")?,
                display_name: disp("Fällig")?,
                field_type: FieldType::Date,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_dt),
                api_name: api("logged_at")?,
                display_name: disp("Erfasst")?,
                field_type: FieldType::DateTime,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_dur),
                api_name: api("elapsed")?,
                display_name: disp("Dauer")?,
                field_type: FieldType::Duration,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_single),
                api_name: api("status")?,
                display_name: disp("Status")?,
                field_type: FieldType::SingleSelect,
                type_config: TypeConfig {
                    select_options: status_opts.clone(),
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_multi),
                api_name: api("tags")?,
                display_name: disp("Tags")?,
                field_type: FieldType::MultiSelect,
                type_config: TypeConfig {
                    select_options: status_opts,
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_att),
                api_name: api("files")?,
                display_name: disp("Anhänge")?,
                field_type: FieldType::Attachment,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_json),
                api_name: api("meta")?,
                display_name: disp("Meta")?,
                field_type: FieldType::Json,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let tid = out.table_id.ok_or("missing table_id")?;

    let mut vals = BTreeMap::new();
    vals.insert(c_text, CellValue::Text("Beratung".to_owned()));
    // Omit c_int to verify default value = 1.
    vals.insert(c_dec, CellValue::Decimal("1234.50".parse::<Decimal>()?));
    vals.insert(c_flt, CellValue::finite_float(2.75)?);
    vals.insert(c_bool, CellValue::Boolean(true));
    vals.insert(c_date, CellValue::Date("2026-12-29".parse::<IsoDate>()?));
    vals.insert(c_dt, CellValue::DateTime(1_766_960_000_000));
    vals.insert(c_dur, CellValue::Duration(90_000));
    vals.insert(c_single, CellValue::SingleSelect("opt_open".to_owned()));
    vals.insert(
        c_multi,
        CellValue::MultiSelect(vec![
            "opt_paid".to_owned(),
            "opt_open".to_owned(),
            "opt_open".to_owned(),
        ]),
    );
    vals.insert(c_att, CellValue::Attachments(vec![blob.hash]));
    vals.insert(c_json, CellValue::Json(serde_json::json!({"k": [1, 2]})));

    let ins = db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: None,
        values: vals,
    })?;
    let rid = ins.record_id.ok_or("missing record_id")?;

    let rec = db.get_record(tid, rid, false)?.ok_or("record not found")?;
    assert_eq!(rec.values.get(&c_int), Some(&CellValue::Integer(1)));
    assert_eq!(
        rec.values.get(&c_dec),
        Some(&CellValue::Decimal("1234.50".parse()?))
    );
    // MultiSelect is canonicalized (sorted & deduplicated).
    assert_eq!(
        rec.values.get(&c_multi),
        Some(&CellValue::MultiSelect(vec![
            "opt_open".to_owned(),
            "opt_paid".to_owned()
        ]))
    );

    // Query the auto-generated human-readable SQLite VIEW directly!
    let reader = db.open_reader()?;
    let (title, amount): (String, f64) = reader.query_row(
        "SELECT \"Bezeichnung\", \"Betrag (€)\" FROM \"Order\"",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(title, "Beratung");
    assert!((amount - 1234.50).abs() < 1e-6);

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn hard_and_soft_constraints_enforce_and_clear_issues() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("constraints"), &CreateConfig::new("Rules"))?;

    let c_code = ColumnId::new_v7();
    let c_score = ColumnId::new_v7();
    let c_note = ColumnId::new_v7();

    let out = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: api("items")?,
        display_name: disp("Items")?,
        description: String::new(),
        columns: vec![
            ColumnSpec {
                column_id: Some(c_code),
                api_name: api("code")?,
                display_name: disp("Code")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints {
                    required: Some(Enforcement::Hard),
                    unique: Some(Enforcement::Hard),
                    regex: Some(RegexRule {
                        pattern: "^[A-Z]{2}-[0-9]+$".to_owned(),
                        enforcement: Enforcement::Hard,
                    }),
                    ..ColumnConstraints::default()
                },
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_score),
                api_name: api("score")?,
                display_name: disp("Score")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints {
                    min_value: Some(BoundRule {
                        value: "0".to_owned(),
                        enforcement: Enforcement::Soft,
                    }),
                    max_value: Some(BoundRule {
                        value: "100".to_owned(),
                        enforcement: Enforcement::Soft,
                    }),
                    ..ColumnConstraints::default()
                },
                default_value: None,
            },
            ColumnSpec {
                column_id: Some(c_note),
                api_name: api("note")?,
                display_name: disp("Note")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints {
                    max_length: Some(MaxLengthRule {
                        max_chars: 5,
                        enforcement: Enforcement::Soft,
                    }),
                    ..ColumnConstraints::default()
                },
                default_value: None,
            },
        ],
    })))?;
    let tid = out.table_id.ok_or("missing table_id")?;

    // Hard regex + required rejection.
    let mut bad = BTreeMap::new();
    bad.insert(c_code, CellValue::Text("bad".to_owned()));
    let err = db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: None,
        values: bad,
    });
    assert!(matches!(
        err,
        Err(StorageError::ValidationFailed(ref issues))
        if issues.iter().any(|i| matches!(i.code, ValidationCode::RegexMismatch { .. }))
    ));

    // Soft constraint allows commit while persisting warnings in _skra_cell_issues.
    let mut ok_with_soft = BTreeMap::new();
    ok_with_soft.insert(c_code, CellValue::Text("AB-10".to_owned()));
    ok_with_soft.insert(c_score, CellValue::Integer(150));
    ok_with_soft.insert(c_note, CellValue::Text("too long text".to_owned()));
    let ins = db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: None,
        values: ok_with_soft,
    })?;
    let rid = ins.record_id.ok_or("missing record_id")?;
    assert_eq!(ins.soft_warnings, 2);
    assert_eq!(db.list_cell_issues(Some(tid))?.len(), 2);

    // Duplicate hard unique value is rejected.
    let mut dup = BTreeMap::new();
    dup.insert(c_code, CellValue::Text("AB-10".to_owned()));
    let dup_err = db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: None,
        values: dup,
    });
    assert!(matches!(
        dup_err,
        Err(StorageError::ValidationFailed(ref issues))
        if issues.iter().any(|i| matches!(i.code, ValidationCode::UniqueViolation { .. }))
    ));

    // Fixing the soft-violating cells clears the issues automatically.
    let mut fix = BTreeMap::new();
    fix.insert(c_score, CellValue::Integer(80));
    fix.insert(c_note, CellValue::Text("ok".to_owned()));
    let upd = db.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: rid,
        patch: fix,
    })?;
    assert_eq!(upd.soft_warnings, 0);
    assert_eq!(db.list_cell_issues(Some(tid))?, Vec::new());

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
fn dry_run_and_12_step_rebuild_preserve_quarantine_and_create_backup() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("rebuild");
    let db = Database::create(&db_dir, &CreateConfig::new("Rebuild"))?;

    let c_price = ColumnId::new_v7();
    let tid = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("products")?,
            display_name: disp("Produkte")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_price),
                api_name: api("price")?,
                display_name: disp("Preis")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("missing tid")?;

    let mut ids = Vec::new();
    for raw in ["19.99", "42", "ca. 50€"] {
        let mut v = BTreeMap::new();
        v.insert(c_price, CellValue::Text(raw.to_owned()));
        let r = db.execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v,
        })?;
        ids.push(r.record_id.ok_or("missing rid")?);
    }

    let change_op = SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_price,
        new_type: FieldType::Decimal,
        new_config: TypeConfig {
            decimal_scale: 2,
            ..TypeConfig::default()
        },
    };

    // Dry-run reports 2 convertible + 1 quarantine and leaves DB completely untouched.
    let before_ver = db.catalog()?.schema_version;
    let preview = db.preview_schema_op(&change_op)?;
    assert!(preview.requires_table_rebuild);
    assert!(preview.will_create_backup);
    assert_eq!(preview.total_rows, 3);
    assert_eq!(preview.convertible_rows, 2);
    assert_eq!(preview.quarantine_rows, 1);
    assert_eq!(preview.sample_issues.len(), 1);
    assert_eq!(db.catalog()?.schema_version, before_ver);
    assert_eq!(fs::read_dir(db_dir.join("backups"))?.count(), 0);

    // Apply 12-step atomic rebuild.
    let outcome = db.execute(Command::Schema(Box::new(change_op)))?;
    assert_eq!(outcome.soft_warnings, 1);
    assert!(fs::read_dir(db_dir.join("backups"))?.count() >= 1);

    // Verify lossless conversions and quarantine preservation.
    assert_eq!(
        db.get_record(tid, ids[0], false)?
            .and_then(|r| r.values.get(&c_price).cloned()),
        Some(CellValue::Decimal("19.99".parse()?))
    );
    assert_eq!(
        db.get_record(tid, ids[1], false)?
            .and_then(|r| r.values.get(&c_price).cloned()),
        Some(CellValue::Decimal("42.00".parse()?))
    );
    assert_eq!(
        db.get_record(tid, ids[2], false)?
            .and_then(|r| r.values.get(&c_price).cloned()),
        Some(CellValue::Null)
    );

    let issues = db.list_cell_issues(Some(tid))?;
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].record_id, ids[2]);
    assert_eq!(issues[0].issue_kind, IssueKind::TypeConversion);
    assert_eq!(issues[0].severity, IssueSeverity::Quarantine);
    assert!(issues[0].raw_value_json.contains("ca. 50€"));

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn relations_soft_delete_policies_mn_links_and_cascade_undo() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("rels"), &CreateConfig::new("Relations"))?;

    let c_cust_name = ColumnId::new_v7();
    let t_customers = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("customers")?,
            display_name: disp("Kunden")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_cust_name),
                api_name: api("name")?,
                display_name: disp("Name")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("missing customers")?;

    let t_invoices = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("invoices")?,
            display_name: disp("Rechnungen")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("missing invoices")?;

    let t_items = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("invoice_items")?,
            display_name: disp("Positionen")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("missing items")?;

    let t_tags = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("tags")?,
            display_name: disp("Tags")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("missing tags")?;

    // Invoices -> Customers (Restrict)
    let c_inv_cust = ColumnId::new_v7();
    let r_inv_cust = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
            relation_id: None,
            source_column_id: Some(c_inv_cust),
            source_table_id: t_invoices,
            target_table_id: t_customers,
            api_name: api("customer")?,
            display_name: disp("Kunde")?,
            kind: RelationKind::Reference1ToN,
            on_delete: OnDeletePolicy::Restrict,
            reverse_api_name: Some(api("invoices")?),
            reverse_display_name: Some(disp("Rechnungen")?),
        })))?
        .relation_id
        .ok_or("missing rel")?;

    // Items -> Invoices (Composition + Cascade)
    let c_item_inv = ColumnId::new_v7();
    let _ = db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(c_item_inv),
        source_table_id: t_items,
        target_table_id: t_invoices,
        api_name: api("invoice")?,
        display_name: disp("Rechnung")?,
        kind: RelationKind::Composition1ToN,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: Some(api("items")?),
        reverse_display_name: Some(disp("Positionen")?),
    })))?;

    // Invoices <-> Tags (M:N)
    let r_inv_tags: RelationId = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
            relation_id: None,
            source_column_id: None,
            source_table_id: t_invoices,
            target_table_id: t_tags,
            api_name: api("tags")?,
            display_name: disp("Tags")?,
            kind: RelationKind::ManyToMany,
            on_delete: OnDeletePolicy::Cascade,
            reverse_api_name: None,
            reverse_display_name: None,
        })))?
        .relation_id
        .ok_or("missing mn rel")?;

    // Insert Customer -> Invoice -> 2 Items + 1 Tag linked.
    let mut cust_vals = BTreeMap::new();
    cust_vals.insert(c_cust_name, CellValue::Text("Acme".to_owned()));
    let cust_id = db
        .execute(Command::InsertRecord {
            table_id: t_customers,
            record_id: None,
            values: cust_vals,
        })?
        .record_id
        .ok_or("cust_id")?;

    let mut inv_vals = BTreeMap::new();
    inv_vals.insert(c_inv_cust, CellValue::Relation(cust_id));
    let inv_id = db
        .execute(Command::InsertRecord {
            table_id: t_invoices,
            record_id: None,
            values: inv_vals,
        })?
        .record_id
        .ok_or("inv_id")?;

    let mut item_vals = BTreeMap::new();
    item_vals.insert(c_item_inv, CellValue::Relation(inv_id));
    let item1 = db
        .execute(Command::InsertRecord {
            table_id: t_items,
            record_id: None,
            values: item_vals.clone(),
        })?
        .record_id
        .ok_or("item1")?;
    let item2 = db
        .execute(Command::InsertRecord {
            table_id: t_items,
            record_id: None,
            values: item_vals,
        })?
        .record_id
        .ok_or("item2")?;

    let tag_id = db
        .execute(Command::InsertRecord {
            table_id: t_tags,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("tag_id")?;

    db.execute(Command::LinkRecords {
        relation_id: r_inv_tags,
        source_id: inv_id,
        target_id: tag_id,
        sort_order: 1,
    })?;
    assert_eq!(db.list_linked_targets(r_inv_tags, inv_id)?, vec![tag_id]);

    // Deleting Customer is blocked by Restrict!
    let restrict_err = db.execute(Command::SoftDeleteRecord {
        table_id: t_customers,
        record_id: cust_id,
    });
    assert!(matches!(
        restrict_err,
        Err(StorageError::DeleteRestricted {
            relation_id,
            referencing_count: 1
        }) if relation_id == r_inv_cust
    ));

    // Deleting Invoice cascades to item1, item2, and soft-unlinks tag_id.
    db.execute(Command::SoftDeleteRecord {
        table_id: t_invoices,
        record_id: inv_id,
    })?;
    assert!(db.get_record(t_invoices, inv_id, false)?.is_none());
    assert!(db.get_record(t_items, item1, false)?.is_none());
    assert!(db.get_record(t_items, item2, false)?.is_none());
    assert_eq!(db.list_linked_targets(r_inv_tags, inv_id)?, Vec::new());

    // Single Undo restores Invoice, both Items, AND the M:N tag link!
    db.execute(Command::Undo)?;
    assert!(db.get_record(t_invoices, inv_id, false)?.is_some());
    assert!(db.get_record(t_items, item1, false)?.is_some());
    assert!(db.get_record(t_items, item2, false)?.is_some());
    assert_eq!(db.list_linked_targets(r_inv_tags, inv_id)?, vec![tag_id]);

    // Redo soft-deletes them all again.
    db.execute(Command::Redo)?;
    assert!(db.get_record(t_invoices, inv_id, false)?.is_none());
    assert!(db.get_record(t_items, item1, false)?.is_none());

    // Switch Invoices -> Customers from Restrict to SetNull via rebuild, restore invoice, delete customer.
    db.execute(Command::Undo)?;
    db.execute(Command::Schema(Box::new(
        SchemaOp::UpdateRelationOnDelete {
            relation_id: r_inv_cust,
            new_on_delete: OnDeletePolicy::SetNull,
        },
    )))?;
    db.execute(Command::SoftDeleteRecord {
        table_id: t_customers,
        record_id: cust_id,
    })?;
    assert_eq!(
        db.get_record(t_invoices, inv_id, false)?
            .and_then(|r| r.values.get(&c_inv_cust).cloned()),
        Some(CellValue::Null)
    );
    db.execute(Command::Undo)?;
    assert_eq!(
        db.get_record(t_invoices, inv_id, false)?
            .and_then(|r| r.values.get(&c_inv_cust).cloned()),
        Some(CellValue::Relation(cust_id))
    );

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
fn tiered_blob_store_dedup_corruption_detection_and_gc() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("blobs_test");
    let db = Database::create(&db_dir, &CreateConfig::new("Blobs"))?;

    let small_bytes = vec![0x11u8; INLINE_BLOB_THRESHOLD_BYTES - 1];
    let large_bytes = vec![0x22u8; INLINE_BLOB_THRESHOLD_BYTES + 128];
    let orphan_bytes = vec![0x33u8; INLINE_BLOB_THRESHOLD_BYTES + 256];

    let small = db.put_blob(
        "application/octet-stream",
        Some("small.bin"),
        &small_bytes,
        None,
    )?;
    let large = db.put_blob("application/pdf", Some("doc.pdf"), &large_bytes, None)?;
    let large_dup = db.put_blob("application/pdf", Some("doc-copy.pdf"), &large_bytes, None)?;
    let orphan = db.put_blob("application/pdf", Some("orphan.pdf"), &orphan_bytes, None)?;

    assert_eq!(small.tier, BlobTier::Inline);
    assert_eq!(large.tier, BlobTier::External);
    assert_eq!(large.hash, large_dup.hash);

    // Reference `small` and `large` from an active record; leave `orphan` unreferenced.
    let c_att = ColumnId::new_v7();
    let tid: TableId = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("docs")?,
            display_name: disp("Docs")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_att),
                api_name: api("files")?,
                display_name: disp("Files")?,
                field_type: FieldType::Attachment,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("tid")?;

    let mut vals = BTreeMap::new();
    vals.insert(c_att, CellValue::Attachments(vec![small.hash, large.hash]));
    let _: RecordId = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: vals,
        })?
        .record_id
        .ok_or("rid")?;

    // Roundtrip verified read.
    let (_, got_small) = db.get_blob(small.hash)?;
    let (_, got_large) = db.get_blob(large.hash)?;
    assert_eq!(got_small, small_bytes);
    assert_eq!(got_large, large_bytes);

    // GC with 0ms grace removes ONLY `orphan`, preserving referenced `small` and `large`.
    let gc = db.gc_blobs(0)?;
    assert_eq!(gc.removed_catalog_entries, 1);
    assert_eq!(gc.removed_external_files, 1);
    assert!(matches!(
        db.get_blob(orphan.hash),
        Err(StorageError::BlobNotFound(_))
    ));
    assert!(db.get_blob(large.hash).is_ok());

    // Corrupting an external blob file on disk is caught by BOTH `get_blob` and `verify`.
    let ext_path = db_dir
        .join("blobs")
        .join(large.hash.shard_prefix())
        .join(large.hash.to_hex());
    let mut tampered = fs::read(&ext_path)?;
    tampered[0] ^= 0xff;
    fs::write(&ext_path, &tampered)?;

    assert!(matches!(
        db.get_blob(large.hash),
        Err(StorageError::BlobCorrupted { .. })
    ));
    let report = db.verify()?;
    assert!(!report.ok);
    assert!(report.issues.iter().any(|i| i.category == "blob"));

    Ok(())
}

#[test]
fn chained_type_changes_preserve_and_recover_quarantine_values() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("qchain"), &CreateConfig::new("Quarantine"))?;

    let c_val = ColumnId::new_v7();
    let tid = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("entries")?,
            display_name: disp("Entries")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_val),
                api_name: api("val")?,
                display_name: disp("Val")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("tid")?;

    let mut v = BTreeMap::new();
    v.insert(c_val, CellValue::Text("ca. 50€".to_owned()));
    let rid = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v,
        })?
        .record_id
        .ok_or("rid")?;

    // 1. Text -> Decimal: "ca. 50€" quarantined.
    db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_val,
        new_type: FieldType::Decimal,
        new_config: TypeConfig {
            decimal_scale: 2,
            ..TypeConfig::default()
        },
    })))?;
    let issues1 = db.list_cell_issues(Some(tid))?;
    assert_eq!(issues1.len(), 1);
    assert!(issues1[0].raw_value_json.contains("ca. 50€"));

    // 2. Decimal -> Float: still unconvertible, original quarantine MUST be preserved verbatim!
    db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_val,
        new_type: FieldType::Float,
        new_config: TypeConfig::default(),
    })))?;
    let issues2 = db.list_cell_issues(Some(tid))?;
    assert_eq!(issues2.len(), 1);
    assert_eq!(issues2[0].raw_value_json, issues1[0].raw_value_json);

    // 3. Float -> Text: previously quarantined text is automatically recovered!
    db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_val,
        new_type: FieldType::Text,
        new_config: TypeConfig::default(),
    })))?;
    assert_eq!(db.list_cell_issues(Some(tid))?, Vec::new());
    assert_eq!(
        db.get_record(tid, rid, false)?
            .and_then(|r| r.values.get(&c_val).cloned()),
        Some(CellValue::Text("ca. 50€".to_owned()))
    );
    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn schema_guards_block_relation_type_mutations_invalid_scale_and_referenced_table_purge()
-> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("guards");
    let db = Database::create(&db_dir, &CreateConfig::new("Guards"))?;

    // Reject Relation field type inside CreateTable.
    let bad_create = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: api("bad")?,
        display_name: disp("Bad")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: None,
            api_name: api("link")?,
            display_name: disp("Link")?,
            field_type: FieldType::Relation1ToN,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })));
    assert!(matches!(
        bad_create,
        Err(StorageError::InvalidState {
            code: "use_relation_ops_for_relations"
        })
    ));

    // Reject decimal_scale > 6.
    let bad_scale = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: api("bad_scale")?,
        display_name: disp("BadScale")?,
        description: String::new(),
        columns: vec![ColumnSpec {
            column_id: None,
            api_name: api("amt")?,
            display_name: disp("Amt")?,
            field_type: FieldType::Decimal,
            type_config: TypeConfig {
                decimal_scale: 9,
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }],
    })));
    assert!(matches!(bad_scale, Err(StorageError::Decimal(_))));

    // Create Parent and Child with 1:N relation.
    let t_parent = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("parents")?,
            display_name: disp("Parents")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("parent")?;
    let t_child = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("children")?,
            display_name: disp("Children")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("child")?;

    let c_rel = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(c_rel),
        source_table_id: t_child,
        target_table_id: t_parent,
        api_name: api("parent")?,
        display_name: disp("Parent")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    // Reject ChangeColumnType on a relation column (and verify no backup is created).
    let bad_change = db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: t_child,
        column_id: c_rel,
        new_type: FieldType::Text,
        new_config: TypeConfig::default(),
    })));
    assert!(matches!(
        bad_change,
        Err(StorageError::InvalidState {
            code: "use_relation_ops_for_relations"
        })
    ));
    assert_eq!(fs::read_dir(db_dir.join("backups"))?.count(), 0);

    // Archive Parent and try PurgeTable: MUST fail while Child references Parent, with 0 backups!
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t_parent,
    })))?;
    let bad_purge = db.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: t_parent,
        confirm_irreversible: true,
    })));
    assert!(matches!(
        bad_purge,
        Err(StorageError::InvalidState {
            code: "table_referenced_by_relation"
        })
    ));
    assert_eq!(fs::read_dir(db_dir.join("backups"))?.count(), 0);

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
fn undo_fencing_prevents_wedging_after_rebuild_and_irreversible_ops() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("fence"), &CreateConfig::new("Fence"))?;

    let c_num = ColumnId::new_v7();
    let tid = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("t")?,
            display_name: disp("T")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_num),
                api_name: api("n")?,
                display_name: disp("N")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("tid")?;

    let mut v = BTreeMap::new();
    v.insert(c_num, CellValue::Text("42".to_owned()));
    let rid = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v,
        })?
        .record_id
        .ok_or("rid")?;

    let mut p = BTreeMap::new();
    p.insert(c_num, CellValue::Text("99".to_owned()));
    db.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: rid,
        patch: p,
    })?;

    // Type rebuild fences undo history so prior Text patch cannot wedge Undo!
    db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_num,
        new_type: FieldType::Integer,
        new_config: TypeConfig::default(),
    })))?;
    assert!(matches!(
        db.execute(Command::Undo),
        Err(StorageError::EmptyHistory { direction: "undo" })
    ));

    // Archive + PurgeTable also fences undo history cleanly.
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: tid,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: tid,
        confirm_irreversible: true,
    })))?;
    assert!(matches!(
        db.execute(Command::Undo),
        Err(StorageError::EmptyHistory { direction: "undo" })
    ));
    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn restore_record_revalidates_fk_hard_unique_and_archived_table() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("restore"), &CreateConfig::new("Restore"))?;

    let t_parent = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("p")?,
            display_name: disp("P")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("p")?;

    let c_code = ColumnId::new_v7();
    let t_child = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("c")?,
            display_name: disp("C")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_code),
                api_name: api("code")?,
                display_name: disp("Code")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints {
                    unique: Some(Enforcement::Hard),
                    ..ColumnConstraints::default()
                },
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("c")?;

    let c_parent_fk = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(c_parent_fk),
        source_table_id: t_child,
        target_table_id: t_parent,
        api_name: api("parent")?,
        display_name: disp("Parent")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    let pid = db
        .execute(Command::InsertRecord {
            table_id: t_parent,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("pid")?;

    let mut cv = BTreeMap::new();
    cv.insert(c_code, CellValue::Text("A1".to_owned()));
    cv.insert(c_parent_fk, CellValue::Relation(pid));
    let cid = db
        .execute(Command::InsertRecord {
            table_id: t_child,
            record_id: None,
            values: cv,
        })?
        .record_id
        .ok_or("cid")?;

    // Cascade-delete parent -> child is also soft-deleted.
    db.execute(Command::SoftDeleteRecord {
        table_id: t_parent,
        record_id: pid,
    })?;

    // Restoring child while parent is still deleted MUST fail with BrokenRelationTarget!
    let err_fk = db.execute(Command::RestoreRecord {
        table_id: t_child,
        record_id: cid,
    });
    assert!(matches!(
        err_fk,
        Err(StorageError::ValidationFailed(ref issues))
        if issues.iter().any(|i| matches!(i.code, ValidationCode::BrokenRelationTarget { .. }))
    ));

    // Restore parent, insert a colliding active child with code "A1", then try restoring cid.
    db.execute(Command::RestoreRecord {
        table_id: t_parent,
        record_id: pid,
    })?;
    let mut cv2 = BTreeMap::new();
    cv2.insert(c_code, CellValue::Text("A1".to_owned()));
    db.execute(Command::InsertRecord {
        table_id: t_child,
        record_id: None,
        values: cv2,
    })?;
    let err_uniq = db.execute(Command::RestoreRecord {
        table_id: t_child,
        record_id: cid,
    });
    assert!(matches!(
        err_uniq,
        Err(StorageError::ValidationFailed(ref issues))
        if issues.iter().any(|i| matches!(i.code, ValidationCode::UniqueViolation { .. }))
    ));

    // Archiving child table blocks restore with table_is_archived.
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t_child,
    })))?;
    assert!(matches!(
        db.execute(Command::RestoreRecord {
            table_id: t_child,
            record_id: cid,
        }),
        Err(StorageError::InvalidState {
            code: "table_is_archived"
        })
    ));

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
fn undo_preserves_quarantine_and_reconciles_soft_unique_warnings() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("undo_issues"), &CreateConfig::new("Issues"))?;

    let c_num = ColumnId::new_v7();
    let c_tag = ColumnId::new_v7();
    let tid = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("rows")?,
            display_name: disp("Rows")?,
            description: String::new(),
            columns: vec![
                ColumnSpec {
                    column_id: Some(c_num),
                    api_name: api("num")?,
                    display_name: disp("Num")?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c_tag),
                    api_name: api("tag")?,
                    display_name: disp("Tag")?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints {
                        unique: Some(Enforcement::Soft),
                        ..ColumnConstraints::default()
                    },
                    default_value: None,
                },
            ],
        })))?
        .table_id
        .ok_or("tid")?;

    let mut v1 = BTreeMap::new();
    v1.insert(c_num, CellValue::Text("not-a-number".to_owned()));
    v1.insert(c_tag, CellValue::Text("dup".to_owned()));
    let r1 = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v1,
        })?
        .record_id
        .ok_or("r1")?;

    // Trigger quarantine on r1.c_num.
    db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_num,
        new_type: FieldType::Integer,
        new_config: TypeConfig::default(),
    })))?;
    let q_before = db.list_cell_issues(Some(tid))?;
    assert_eq!(q_before.len(), 1);
    assert_eq!(q_before[0].severity, IssueSeverity::Quarantine);

    // Fix r1.c_num -> quarantine disappears; Undo -> exact quarantine entry returns!
    let mut fix = BTreeMap::new();
    fix.insert(c_num, CellValue::Integer(10));
    db.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: r1,
        patch: fix,
    })?;
    assert_eq!(db.list_cell_issues(Some(tid))?, Vec::new());

    db.execute(Command::Undo)?;
    let q_after_undo = db.list_cell_issues(Some(tid))?;
    assert_eq!(q_after_undo.len(), 1);
    assert_eq!(q_after_undo[0].severity, IssueSeverity::Quarantine);
    assert_eq!(q_after_undo[0].raw_value_json, q_before[0].raw_value_json);

    // Redo fix so r1 has 0 issues, then insert r2 with duplicate Soft Unique tag "dup".
    db.execute(Command::Redo)?;
    let mut v2 = BTreeMap::new();
    v2.insert(c_tag, CellValue::Text("dup".to_owned()));
    let r2 = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v2,
        })?
        .record_id
        .ok_or("r2")?;
    assert_eq!(db.list_cell_issues(Some(tid))?.len(), 1);

    // Soft-deleting r1 resolves r2's stale Soft Unique warning!
    db.execute(Command::SoftDeleteRecord {
        table_id: tid,
        record_id: r1,
    })?;
    assert_eq!(db.list_cell_issues(Some(tid))?, Vec::new());

    // Undo restores r1 AND restores r2's Soft Unique warning!
    db.execute(Command::Undo)?;
    let restored_issues = db.list_cell_issues(Some(tid))?;
    assert_eq!(restored_issues.len(), 1);
    assert_eq!(restored_issues[0].record_id, r2);
    assert_eq!(restored_issues[0].issue_kind, IssueKind::Unique);

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn cyclic_cascade_with_restrict_and_set_null_required_enforcement() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("cycle"), &CreateConfig::new("Cycle"))?;

    let t_a = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("tbl_a")?,
            display_name: disp("A")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("a")?;
    let t_b = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("tbl_b")?,
            display_name: disp("B")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("b")?;

    // B -> A (Cascade), A -> B (Restrict).
    let c_b_to_a = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(c_b_to_a),
        source_table_id: t_b,
        target_table_id: t_a,
        api_name: api("ref_a")?,
        display_name: disp("RefA")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    let c_a_to_b = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(c_a_to_b),
        source_table_id: t_a,
        target_table_id: t_b,
        api_name: api("ref_b")?,
        display_name: disp("RefB")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    let a1 = db
        .execute(Command::InsertRecord {
            table_id: t_a,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("a1")?;
    let mut bv = BTreeMap::new();
    bv.insert(c_b_to_a, CellValue::Relation(a1));
    let b1 = db
        .execute(Command::InsertRecord {
            table_id: t_b,
            record_id: None,
            values: bv,
        })?
        .record_id
        .ok_or("b1")?;
    let mut ap = BTreeMap::new();
    ap.insert(c_a_to_b, CellValue::Relation(b1));
    db.execute(Command::UpdateRecord {
        table_id: t_a,
        record_id: a1,
        patch: ap,
    })?;

    // Deleting a1 cascades to b1; b1's Restrict edge back to a1 ignores a1 (already visited)!
    db.execute(Command::SoftDeleteRecord {
        table_id: t_a,
        record_id: a1,
    })?;
    assert!(db.get_record(t_a, a1, false)?.is_none());
    assert!(db.get_record(t_b, b1, false)?.is_none());
    db.execute(Command::Undo)?;
    assert!(db.get_record(t_a, a1, false)?.is_some());
    assert!(db.get_record(t_b, b1, false)?.is_some());

    // SetNull on a Hard Required FK MUST fail with ValidationFailed(Required).
    let t_p = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("owners")?,
            display_name: disp("Owners")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("owners")?;
    let t_c = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("docs")?,
            display_name: disp("Docs")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("docs")?;
    let c_fk = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(c_fk),
        source_table_id: t_c,
        target_table_id: t_p,
        api_name: api("owner")?,
        display_name: disp("Owner")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    db.execute(Command::Schema(Box::new(
        SchemaOp::UpdateColumnConstraints {
            table_id: t_c,
            column_id: c_fk,
            new_constraints: ColumnConstraints {
                required: Some(Enforcement::Hard),
                ..ColumnConstraints::default()
            },
        },
    )))?;

    let owner_id = db
        .execute(Command::InsertRecord {
            table_id: t_p,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("owner_id")?;
    let mut doc_v = BTreeMap::new();
    doc_v.insert(c_fk, CellValue::Relation(owner_id));
    db.execute(Command::InsertRecord {
        table_id: t_c,
        record_id: None,
        values: doc_v,
    })?;

    let err_req = db.execute(Command::SoftDeleteRecord {
        table_id: t_p,
        record_id: owner_id,
    });
    assert!(matches!(
        err_req,
        Err(StorageError::ValidationFailed(ref issues))
        if issues.iter().any(|i| matches!(i.code, ValidationCode::Required))
    ));
    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn update_column_constraints_and_select_option_removal_validate_existing_rows() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("schema_val"), &CreateConfig::new("Val"))?;

    let c_code = ColumnId::new_v7();
    let c_status = ColumnId::new_v7();
    let tid = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("tasks")?,
            display_name: disp("Tasks")?,
            description: String::new(),
            columns: vec![
                ColumnSpec {
                    column_id: Some(c_code),
                    api_name: api("code")?,
                    display_name: disp("Code")?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c_status),
                    api_name: api("status")?,
                    display_name: disp("Status")?,
                    field_type: FieldType::SingleSelect,
                    type_config: TypeConfig {
                        select_options: vec![
                            SelectOption {
                                id: "open".to_owned(),
                                label: "Open".to_owned(),
                                color_token: None,
                            },
                            SelectOption {
                                id: "legacy".to_owned(),
                                label: "Legacy".to_owned(),
                                color_token: None,
                            },
                        ],
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
            ],
        })))?
        .table_id
        .ok_or("tid")?;

    for (code, st) in [("X", "open"), ("X", "legacy")] {
        let mut v = BTreeMap::new();
        v.insert(c_code, CellValue::Text(code.to_owned()));
        v.insert(c_status, CellValue::SingleSelect(st.to_owned()));
        db.execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v,
        })?;
    }

    // Tightening Hard Unique fails preview & execution with ValidationFailed (NOT raw SQLite error).
    let tighten_hard = SchemaOp::UpdateColumnConstraints {
        table_id: tid,
        column_id: c_code,
        new_constraints: ColumnConstraints {
            unique: Some(Enforcement::Hard),
            ..ColumnConstraints::default()
        },
    };
    let preview = db.preview_schema_op(&tighten_hard)?;
    assert_eq!(preview.hard_constraint_violations, 1);
    assert!(matches!(
        db.execute(Command::Schema(Box::new(tighten_hard))),
        Err(StorageError::ValidationFailed(_))
    ));

    // Tightening Soft Unique succeeds and backfills 1 warning.
    let soft_out = db.execute(Command::Schema(Box::new(
        SchemaOp::UpdateColumnConstraints {
            table_id: tid,
            column_id: c_code,
            new_constraints: ColumnConstraints {
                unique: Some(Enforcement::Soft),
                ..ColumnConstraints::default()
            },
        },
    )))?;
    assert_eq!(soft_out.soft_warnings, 1);

    // Removing the referenced "legacy" option triggers rebuild & quarantines that cell.
    let remove_opt = SchemaOp::UpdateColumnConfig {
        table_id: tid,
        column_id: c_status,
        new_config: TypeConfig {
            select_options: vec![SelectOption {
                id: "open".to_owned(),
                label: "Open".to_owned(),
                color_token: None,
            }],
            ..TypeConfig::default()
        },
    };
    let opt_preview = db.preview_schema_op(&remove_opt)?;
    assert!(opt_preview.requires_table_rebuild);
    assert_eq!(opt_preview.quarantine_rows, 1);
    db.execute(Command::Schema(Box::new(remove_opt)))?;

    let issues = db.list_cell_issues(Some(tid))?;
    assert!(issues.iter().any(|i| {
        i.column_id == c_status
            && i.severity == IssueSeverity::Quarantine
            && i.raw_value_json.contains("legacy")
    }));
    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn link_upsert_undo_restores_sort_order_and_foreign_open_does_not_mutate_fs() -> TestResult {
    let tmp = TempDir::new()?;

    // Opening a foreign SQLite file must NOT create blobs/, tmp/, or backups/ subdirectories!
    let foreign_dir = tmp.path().join("foreign_ro");
    fs::create_dir_all(&foreign_dir)?;
    {
        let c = Connection::open(foreign_dir.join("data.sqlite"))?;
        c.execute_batch("CREATE TABLE foreign_tbl(x INTEGER);")?;
    }
    assert!(matches!(
        Database::open(&foreign_dir, StoragePolicy::default()),
        Err(StorageError::NotASkraDatabase { .. })
    ));
    assert!(!foreign_dir.join("blobs").exists());
    assert!(!foreign_dir.join("tmp").exists());
    assert!(!foreign_dir.join("backups").exists());

    // LinkRecords upsert + Undo restores prior sort_order!
    let db = Database::create(tmp.path().join("mn_upsert"), &CreateConfig::new("MN"))?;
    let t_a = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("src")?,
            display_name: disp("Src")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("t_a")?;
    let t_b = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("dst")?,
            display_name: disp("Dst")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("t_b")?;
    let rel_id = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
            relation_id: None,
            source_column_id: None,
            source_table_id: t_a,
            target_table_id: t_b,
            api_name: api("links")?,
            display_name: disp("Links")?,
            kind: RelationKind::ManyToMany,
            on_delete: OnDeletePolicy::Cascade,
            reverse_api_name: None,
            reverse_display_name: None,
        })))?
        .relation_id
        .ok_or("rel_id")?;

    let a1 = db
        .execute(Command::InsertRecord {
            table_id: t_a,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("a1")?;
    let b1 = db
        .execute(Command::InsertRecord {
            table_id: t_b,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("b1")?;
    let b2 = db
        .execute(Command::InsertRecord {
            table_id: t_b,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("b2")?;

    db.execute(Command::LinkRecords {
        relation_id: rel_id,
        source_id: a1,
        target_id: b1,
        sort_order: 1,
    })?;
    db.execute(Command::LinkRecords {
        relation_id: rel_id,
        source_id: a1,
        target_id: b2,
        sort_order: 5,
    })?;
    assert_eq!(db.list_linked_targets(rel_id, a1)?, vec![b1, b2]);

    // Update b1's sort_order to 10 (now b2 precedes b1).
    db.execute(Command::LinkRecords {
        relation_id: rel_id,
        source_id: a1,
        target_id: b1,
        sort_order: 10,
    })?;
    assert_eq!(db.list_linked_targets(rel_id, a1)?, vec![b2, b1]);

    // Undo restores b1's sort_order = 1 (NOT unlinking b1)!
    db.execute(Command::Undo)?;
    assert_eq!(db.list_linked_targets(rel_id, a1)?, vec![b1, b2]);

    // GC preserves blobs referenced in column defaults.
    let def_blob = db.put_blob("text/plain", Some("def.txt"), b"default blob", None)?;
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_a,
        column: Box::new(ColumnSpec {
            column_id: None,
            api_name: api("default_file")?,
            display_name: disp("DefaultFile")?,
            field_type: FieldType::Attachment,
            type_config: TypeConfig::default(),
            constraints: ColumnConstraints::default(),
            default_value: Some(CellValue::Attachments(vec![def_blob.hash])),
        }),
    })))?;
    let gc = db.gc_blobs(0)?;
    assert_eq!(gc.removed_catalog_entries, 0);
    assert!(db.get_blob(def_blob.hash).is_ok());
    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
fn quarantine_survives_soft_delete_and_restore_record() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("qtrash"), &CreateConfig::new("QTrash"))?;

    let c_val = ColumnId::new_v7();
    let tid = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("items")?,
            display_name: disp("Items")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_val),
                api_name: api("val")?,
                display_name: disp("Val")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("tid")?;

    // Path A: quarantined while active -> SoftDeleteRecord -> RestoreRecord preserves quarantine.
    let mut v1 = BTreeMap::new();
    v1.insert(c_val, CellValue::Text("keep-me-a".to_owned()));
    let r1 = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v1,
        })?
        .record_id
        .ok_or("r1")?;

    // Path B: soft-deleted BEFORE ChangeColumnType -> quarantined in trash -> RestoreRecord preserves it.
    let mut v2 = BTreeMap::new();
    v2.insert(c_val, CellValue::Text("keep-me-b".to_owned()));
    let r2 = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v2,
        })?
        .record_id
        .ok_or("r2")?;
    db.execute(Command::SoftDeleteRecord {
        table_id: tid,
        record_id: r2,
    })?;

    db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_val,
        new_type: FieldType::Integer,
        new_config: TypeConfig::default(),
    })))?;

    // Only active r1 appears in active issue listing; r2's quarantine stays safely hidden in trash.
    let active_issues = db.list_cell_issues(Some(tid))?;
    assert_eq!(active_issues.len(), 1);
    assert_eq!(active_issues[0].record_id, r1);

    // Trash r1 and restore both r1 and r2: BOTH quarantine entries MUST survive!
    db.execute(Command::SoftDeleteRecord {
        table_id: tid,
        record_id: r1,
    })?;
    assert_eq!(db.list_cell_issues(Some(tid))?, Vec::new());

    db.execute(Command::RestoreRecord {
        table_id: tid,
        record_id: r1,
    })?;
    db.execute(Command::RestoreRecord {
        table_id: tid,
        record_id: r2,
    })?;

    let restored_issues = db.list_cell_issues(Some(tid))?;
    assert_eq!(restored_issues.len(), 2);
    assert!(
        restored_issues
            .iter()
            .any(|i| i.record_id == r1 && i.raw_value_json.contains("keep-me-a"))
    );
    assert!(
        restored_issues
            .iter()
            .any(|i| i.record_id == r2 && i.raw_value_json.contains("keep-me-b"))
    );
    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
fn gc_blobs_preserves_escaped_undo_quarantine_and_put_blob_heals_corruption() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("blob_rt");
    let db = Database::create(&db_dir, &CreateConfig::new("BlobRT"))?;

    let payload = vec![0xABu8; INLINE_BLOB_THRESHOLD_BYTES + 64];
    let blob = db.put_blob("application/pdf", Some("a.pdf"), &payload, None)?;

    let c_att = ColumnId::new_v7();
    let tid = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("docs")?,
            display_name: disp("Docs")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_att),
                api_name: api("file")?,
                display_name: disp("File")?,
                field_type: FieldType::Attachment,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("tid")?;

    let mut v = BTreeMap::new();
    v.insert(c_att, CellValue::Attachments(vec![blob.hash]));
    let rid = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v,
        })?
        .record_id
        .ok_or("rid")?;

    // Attachment -> Integer quarantines the attachment hash in `_skra_cell_issues`.
    db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_att,
        new_type: FieldType::Integer,
        new_config: TypeConfig::default(),
    })))?;

    // Mark oplog synced so ONLY `_skra_undo_log` (escaped JSON inside SavedCellIssue!) references blob.hash.
    {
        let conn = Connection::open(db_dir.join("data.sqlite"))?;
        conn.execute("UPDATE _skra_oplog SET synced_batch = 1", [])?;
    }

    // Overwrite cell -> clears quarantine from `_skra_cell_issues`, moves escaped hash into `_skra_undo_log`.
    let mut patch = BTreeMap::new();
    patch.insert(c_att, CellValue::Integer(42));
    db.execute(Command::UpdateRecord {
        table_id: tid,
        record_id: rid,
        patch,
    })?;

    // GC MUST NOT delete `blob.hash` despite escaped `\"<hash>\"` inside `_skra_undo_log`!
    let gc = db.gc_blobs(0)?;
    assert_eq!(gc.removed_catalog_entries, 0);
    assert!(db.get_blob(blob.hash).is_ok());

    // Corrupt external file on disk, then re-upload valid bytes: `put_blob` self-heals!
    let ext_path = db_dir
        .join("blobs")
        .join(blob.hash.shard_prefix())
        .join(blob.hash.to_hex());
    fs::write(&ext_path, b"corrupted")?;
    assert!(db.get_blob(blob.hash).is_err());
    db.put_blob("application/pdf", Some("a.pdf"), &payload, None)?;
    assert_eq!(db.get_blob(blob.hash)?.1, payload);

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn purge_self_ref_restrict_table_and_restore_fk_liveness_and_diamond_cascade() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("rel_rt"), &CreateConfig::new("RelRT"))?;

    // 1. Self-referencing RESTRICT table can be archived and purged even with linked rows!
    let t_nodes = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("nodes")?,
            display_name: disp("Nodes")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("nodes")?;
    let c_parent = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(c_parent),
        source_table_id: t_nodes,
        target_table_id: t_nodes,
        api_name: api("parent")?,
        display_name: disp("Parent")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    let n1 = db
        .execute(Command::InsertRecord {
            table_id: t_nodes,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("n1")?;

    // Verify readable view projects NULL 1:N FK as SQL NULL (NOT empty string '').
    {
        let reader = db.open_reader()?;
        let parent_val: Option<String> =
            reader.query_row("SELECT \"Parent\" FROM \"Nodes\"", [], |r| r.get(0))?;
        assert_eq!(parent_val, None);
    }

    // Self-referencing row can be soft-deleted AND restored via RestoreRecord!
    let mut self_patch = BTreeMap::new();
    self_patch.insert(c_parent, CellValue::Relation(n1));
    db.execute(Command::UpdateRecord {
        table_id: t_nodes,
        record_id: n1,
        patch: self_patch,
    })?;
    db.execute(Command::SoftDeleteRecord {
        table_id: t_nodes,
        record_id: n1,
    })?;
    db.execute(Command::RestoreRecord {
        table_id: t_nodes,
        record_id: n1,
    })?;

    // Archive + PurgeTable on self-referencing RESTRICT table succeeds cleanly.
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t_nodes,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: t_nodes,
        confirm_irreversible: true,
    })))?;

    // 2. Diamond Cascade + Restrict succeeds regardless of relation creation order!
    let t_a = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("da")?,
            display_name: disp("DA")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("da")?;
    let t_b = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("db")?,
            display_name: disp("DB")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("db")?;
    let t_c = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("dc")?,
            display_name: disp("DC")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("dc")?;

    let mid_to_root = ColumnId::new_v7();
    let leaf_to_root = ColumnId::new_v7();
    let leaf_to_mid = ColumnId::new_v7();
    // Created in the adversarial order: B->A (Cascade) BEFORE C->A (Cascade), plus C->B (Restrict).
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(mid_to_root),
        source_table_id: t_b,
        target_table_id: t_a,
        api_name: api("a_ref")?,
        display_name: disp("ARef")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(leaf_to_root),
        source_table_id: t_c,
        target_table_id: t_a,
        api_name: api("a_ref")?,
        display_name: disp("ARef")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(leaf_to_mid),
        source_table_id: t_c,
        target_table_id: t_b,
        api_name: api("b_ref")?,
        display_name: disp("BRef")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    let a1 = db
        .execute(Command::InsertRecord {
            table_id: t_a,
            record_id: None,
            values: BTreeMap::new(),
        })?
        .record_id
        .ok_or("a1")?;
    let mut bv = BTreeMap::new();
    bv.insert(mid_to_root, CellValue::Relation(a1));
    let b1 = db
        .execute(Command::InsertRecord {
            table_id: t_b,
            record_id: None,
            values: bv,
        })?
        .record_id
        .ok_or("b1")?;
    let mut cv = BTreeMap::new();
    cv.insert(leaf_to_root, CellValue::Relation(a1));
    cv.insert(leaf_to_mid, CellValue::Relation(b1));
    let c1 = db
        .execute(Command::InsertRecord {
            table_id: t_c,
            record_id: None,
            values: cv,
        })?
        .record_id
        .ok_or("c1")?;

    db.execute(Command::SoftDeleteRecord {
        table_id: t_a,
        record_id: a1,
    })?;
    assert!(db.get_record(t_b, b1, false)?.is_none());
    assert!(db.get_record(t_c, c1, false)?.is_none());

    // 3. ArchiveColumn -> SoftDelete parent -> RestoreColumn MUST reject dangling 1:N FK!
    db.execute(Command::Undo)?;
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_c,
        column_id: leaf_to_mid,
    })))?;
    db.execute(Command::SoftDeleteRecord {
        table_id: t_b,
        record_id: b1,
    })?;
    let bad_restore = db.execute(Command::Schema(Box::new(SchemaOp::RestoreColumn {
        table_id: t_c,
        column_id: leaf_to_mid,
    })));
    assert!(matches!(
        bad_restore,
        Err(StorageError::ValidationFailed(ref issues))
        if issues.iter().any(|i| matches!(i.code, ValidationCode::BrokenRelationTarget { .. }))
    ));

    // 4. Backup targeting the live `data.sqlite` is rejected cleanly!
    let live_sqlite = db.root_dir().join("data.sqlite");
    assert!(matches!(
        db.create_backup(&live_sqlite),
        Err(StorageError::InvalidState {
            code: "backup_target_is_live_database"
        })
    ));

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn select_readd_recovers_quarantine_and_undo_preserves_history_and_no_orphan_backups() -> TestResult
{
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("sel_rt");
    let db = Database::create(&db_dir, &CreateConfig::new("SelRT"))?;

    let c_status = ColumnId::new_v7();
    let c_req = ColumnId::new_v7();
    let tid = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("t")?,
            display_name: disp("T")?,
            description: String::new(),
            columns: vec![
                ColumnSpec {
                    column_id: Some(c_status),
                    api_name: api("status")?,
                    display_name: disp("Status")?,
                    field_type: FieldType::SingleSelect,
                    type_config: TypeConfig {
                        select_options: vec![SelectOption {
                            id: "opt1".to_owned(),
                            label: "One".to_owned(),
                            color_token: None,
                        }],
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c_req),
                    api_name: api("req")?,
                    display_name: disp("Req")?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints {
                        required: Some(Enforcement::Hard),
                        ..ColumnConstraints::default()
                    },
                    default_value: None,
                },
            ],
        })))?
        .table_id
        .ok_or("tid")?;

    // Add opt2 -> insert row with opt2 -> Undo insert -> Undo UpdateColumnConfig:
    // Undo MUST stay on fast path and MUST NOT wipe Undo history!
    db.execute(Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
        table_id: tid,
        column_id: c_status,
        new_config: TypeConfig {
            select_options: vec![
                SelectOption {
                    id: "opt1".to_owned(),
                    label: "One".to_owned(),
                    color_token: None,
                },
                SelectOption {
                    id: "opt2".to_owned(),
                    label: "Two".to_owned(),
                    color_token: None,
                },
            ],
            ..TypeConfig::default()
        },
    })))?;
    let mut v = BTreeMap::new();
    v.insert(c_status, CellValue::SingleSelect("opt2".to_owned()));
    v.insert(c_req, CellValue::Text("abc".to_owned()));
    let rid = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v,
        })?
        .record_id
        .ok_or("rid")?;

    db.execute(Command::Undo)?; // undo insert (soft-deletes rid)
    db.execute(Command::Undo)?; // undo UpdateColumnConfig (fast path!)
    // Redo both MUST succeed cleanly because undo history was NOT wiped!
    db.execute(Command::Redo)?;
    db.execute(Command::Redo)?;
    assert_eq!(
        db.get_record(tid, rid, false)?
            .and_then(|r| r.values.get(&c_status).cloned()),
        Some(CellValue::SingleSelect("opt2".to_owned()))
    );

    // Rejected rebuild (Hard Required text "abc" -> Integer) leaks ZERO backups!
    let backups_before = fs::read_dir(db_dir.join("backups"))?.count();
    let bad_conv = db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
        table_id: tid,
        column_id: c_req,
        new_type: FieldType::Integer,
        new_config: TypeConfig::default(),
    })));
    assert!(matches!(bad_conv, Err(StorageError::ValidationFailed(_))));
    assert_eq!(
        fs::read_dir(db_dir.join("backups"))?.count(),
        backups_before
    );

    // Removing active "opt2" quarantines it; re-adding "opt2" automatically recovers it!
    db.execute(Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
        table_id: tid,
        column_id: c_status,
        new_config: TypeConfig {
            select_options: vec![SelectOption {
                id: "opt1".to_owned(),
                label: "One".to_owned(),
                color_token: None,
            }],
            ..TypeConfig::default()
        },
    })))?;
    assert_eq!(db.list_cell_issues(Some(tid))?.len(), 1);
    db.execute(Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
        table_id: tid,
        column_id: c_status,
        new_config: TypeConfig {
            select_options: vec![
                SelectOption {
                    id: "opt1".to_owned(),
                    label: "One".to_owned(),
                    color_token: None,
                },
                SelectOption {
                    id: "opt2".to_owned(),
                    label: "Two".to_owned(),
                    color_token: None,
                },
            ],
            ..TypeConfig::default()
        },
    })))?;
    assert_eq!(db.list_cell_issues(Some(tid))?, Vec::new());
    assert_eq!(
        db.get_record(tid, rid, false)?
            .and_then(|r| r.values.get(&c_status).cloned()),
        Some(CellValue::SingleSelect("opt2".to_owned()))
    );

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn wave2_redteam_rollup_filter_preview_utf8_and_fts_parity() -> TestResult {
    use skra_model::{
        CmpOp, ColumnRef, FilterExpr, FilterValue, Predicate, RelationDirection, RollupAgg,
        RollupConfig,
    };

    let tmp = TempDir::new()?;
    // 1. Non-ASCII UTF-8 bundle path works for create, verify_readonly, open_readonly_validated, and backup_readonly!
    let db_dir = tmp.path().join("Büro_Ångström_2026");
    let db = Database::create(&db_dir, &CreateConfig::new("Utf8Path"))?;

    let c_p_name = ColumnId::new_v7();
    let t_parent = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("orders")?,
            display_name: disp("Orders")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_p_name),
                api_name: api("name")?,
                display_name: disp("Name")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("t_parent")?;

    let c_amt = ColumnId::new_v7();
    let c_active = ColumnId::new_v7();
    let t_child = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("items")?,
            display_name: disp("Items")?,
            description: String::new(),
            columns: vec![
                ColumnSpec {
                    column_id: Some(c_amt),
                    api_name: api("amt")?,
                    display_name: disp("Amt")?,
                    field_type: FieldType::Integer,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c_active),
                    api_name: api("active")?,
                    display_name: disp("Active")?,
                    field_type: FieldType::Boolean,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
            ],
        })))?
        .table_id
        .ok_or("t_child")?;

    let rel_id = RelationId::new_v7();
    let c_fk = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_column_id: Some(c_fk),
        source_table_id: t_child,
        target_table_id: t_parent,
        api_name: api("order")?,
        display_name: disp("Order")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    // 2. RollupConfig::filter referencing a nonexistent column is rejected!
    let bad_filter_rollup = db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parent,
        column: Box::new(ColumnSpec {
            column_id: None,
            api_name: api("bad_rollup")?,
            display_name: disp("BadRollup")?,
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(RollupConfig {
                    relation_id: rel_id,
                    direction: RelationDirection::Reverse,
                    target_column_id: Some(c_amt),
                    agg: RollupAgg::Sum,
                    filter: Some(Box::new(FilterExpr::Predicate(Predicate::Compare {
                        column: ColumnRef::User(ColumnId::new_v7()),
                        op: CmpOp::Gt,
                        value: FilterValue::Integer(0),
                    }))),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })));
    assert!(bad_filter_rollup.is_err());

    // Valid filtered rollup depending on `c_active` ONLY via `RollupConfig::filter`!
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parent,
        column: Box::new(ColumnSpec {
            column_id: None,
            api_name: api("active_sum")?,
            display_name: disp("ActiveSum")?,
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(RollupConfig {
                    relation_id: rel_id,
                    direction: RelationDirection::Reverse,
                    target_column_id: Some(c_amt),
                    agg: RollupAgg::Sum,
                    filter: Some(Box::new(FilterExpr::Predicate(Predicate::BoolIs {
                        column: c_active,
                        value: true,
                    }))),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // `preview_schema_op` surfaces dependency guard violations (F-029), while `apply_schema_op` strictly blocks!
    let archive_active = SchemaOp::ArchiveColumn {
        table_id: t_child,
        column_id: c_active,
    };
    let archive_preview = db.preview_schema_op(&archive_active)?;
    assert!(archive_preview.hard_constraint_violations >= 1);
    assert!(matches!(
        db.execute(Command::Schema(Box::new(archive_active))),
        Err(StorageError::InvalidState {
            code: "column_referenced_by_rollup"
        })
    ));
    let retype_active = SchemaOp::ChangeColumnType {
        table_id: t_child,
        column_id: c_active,
        new_type: FieldType::Text,
        new_config: TypeConfig::default(),
    };
    let retype_preview = db.preview_schema_op(&retype_active)?;
    assert!(retype_preview.hard_constraint_violations >= 1);
    assert!(matches!(
        db.execute(Command::Schema(Box::new(retype_active))),
        Err(StorageError::InvalidState {
            code: "column_referenced_by_rollup"
        })
    ));

    // Insert a row so FTS has content, then test UTF-8 read-only open/verify/backup!
    let mut pv = BTreeMap::new();
    pv.insert(c_p_name, CellValue::Text("Auftrag 42".to_owned()));
    db.execute(Command::InsertRecord {
        table_id: t_parent,
        record_id: None,
        values: pv,
    })?;
    drop(db);

    let (ro_conn, ver) = skra_storage::codec::open_readonly_validated(&db_dir)?;
    assert_eq!(ver, skra_storage::CATALOG_SCHEMA_VERSION.0);
    drop(ro_conn);

    let ro_rep = Database::verify_readonly(&db_dir)?;
    assert!(ro_rep.ok, "verify_readonly issues: {:?}", ro_rep.issues);

    let bkp_path = tmp.path().join("Büro_backup.sqlite");
    Database::backup_readonly(&db_dir, &bkp_path)?;
    assert!(bkp_path.exists());

    // 3. Corrupt `_skra_fts.table_tok = NULL` -> `verify_readonly` MUST detect it via `IS NOT`!
    {
        let raw = Connection::open(db_dir.join("data.sqlite"))?;
        raw.execute("UPDATE _skra_fts SET table_tok = NULL", [])?;
    }
    let bad_fts_rep = Database::verify_readonly(&db_dir)?;
    assert!(!bad_fts_rep.ok);
    assert!(
        bad_fts_rep
            .issues
            .iter()
            .any(|i| i.category == "catalog_parity"
                && i.detail.contains("mismatched_fts_rowid_or_tok=1")),
        "expected mismatched_fts_rowid_or_tok=1, got {:?}",
        bad_fts_rep.issues
    );

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn m2b_formulas_dag_cross_table_actions_triggers_and_v2_to_v3_migration() -> TestResult {
    use skra_model::{
        FormulaConfig, FormulaResultType, IsoDate, Locale, QueryContext, ScriptId, ScriptKind,
        ScriptTrust, TriggerEvent,
    };

    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("m2b_full");
    let db = Database::create(&db_dir, &CreateConfig::new("M2bFull"))?;

    // Tables: `customers` (with tax_rate & reverse-relation total formula) and `orders` (with chained formulas).
    let c_cust_name = ColumnId::new_v7();
    let c_cust_tax = ColumnId::new_v7();
    let t_customers = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("customers")?,
            display_name: disp("Customers")?,
            description: String::new(),
            columns: vec![
                ColumnSpec {
                    column_id: Some(c_cust_name),
                    api_name: api("name")?,
                    display_name: disp("Name")?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c_cust_tax),
                    api_name: api("tax_rate")?,
                    display_name: disp("Tax Rate")?,
                    field_type: FieldType::Decimal,
                    type_config: TypeConfig {
                        decimal_scale: 2,
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
            ],
        })))?
        .table_id
        .ok_or("t_customers")?;

    let c_netto = ColumnId::new_v7();
    let c_qty = ColumnId::new_v7();
    let t_orders = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("orders")?,
            display_name: disp("Orders")?,
            description: String::new(),
            columns: vec![
                ColumnSpec {
                    column_id: Some(c_netto),
                    api_name: api("netto")?,
                    display_name: disp("Netto")?,
                    field_type: FieldType::Decimal,
                    type_config: TypeConfig {
                        decimal_scale: 2,
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c_qty),
                    api_name: api("qty")?,
                    display_name: disp("Qty")?,
                    field_type: FieldType::Integer,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
            ],
        })))?
        .table_id
        .ok_or("t_orders")?;

    let rel_id = RelationId::new_v7();
    let c_customer_fk = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_column_id: Some(c_customer_fk),
        source_table_id: t_orders,
        target_table_id: t_customers,
        api_name: api("customer")?,
        display_name: disp("Customer")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: Some(api("orders")?),
        reverse_display_name: Some(disp("Orders")?),
    })))?;

    // Insert 1 customer + 1 order BEFORE adding formulas to verify AddColumn backfill!
    let mut cv = BTreeMap::new();
    cv.insert(c_cust_name, CellValue::Text("Acme".to_owned()));
    cv.insert(c_cust_tax, CellValue::Decimal("1.19".parse()?));
    let cust_id = db
        .execute(Command::InsertRecord {
            table_id: t_customers,
            record_id: None,
            values: cv,
        })?
        .record_id
        .ok_or("cust_id")?;

    let mut ov = BTreeMap::new();
    ov.insert(c_customer_fk, CellValue::Relation(cust_id));
    ov.insert(c_netto, CellValue::Decimal("100.00".parse()?));
    ov.insert(c_qty, CellValue::Integer(2));
    let ord_id = db
        .execute(Command::InsertRecord {
            table_id: t_orders,
            record_id: None,
            values: ov,
        })?
        .record_id
        .ok_or("ord_id")?;

    // 1. Add chained materialized formulas: `subtotal` and `gross` (1-hop `row.customer.tax_rate`)!
    let c_subtotal = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_orders,
        column: Box::new(ColumnSpec {
            column_id: Some(c_subtotal),
            api_name: api("subtotal")?,
            display_name: disp("Subtotal")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "dec(row.netto).mul(row.qty).round(2)".to_owned(),
                    result_type: FormulaResultType::Decimal,
                    decimal_scale: 2,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    let c_gross = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_orders,
        column: Box::new(ColumnSpec {
            column_id: Some(c_gross),
            api_name: api("gross")?,
            display_name: disp("Gross")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "dec(row.subtotal).mul(row.customer.tax_rate).round(2)".to_owned(),
                    result_type: FormulaResultType::Decimal,
                    decimal_scale: 2,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // Verify backfilled values: subtotal = 200.00, gross = 238.00!
    let ord = db.get_record(t_orders, ord_id, false)?.ok_or("ord")?;
    assert_eq!(
        ord.values[&c_subtotal],
        CellValue::Decimal("200.00".parse()?)
    );
    assert_eq!(ord.values[&c_gross], CellValue::Decimal("238.00".parse()?));

    // Direct writes to a Formula column are rejected!
    let mut bad_patch = BTreeMap::new();
    bad_patch.insert(c_gross, CellValue::Decimal("999.00".parse()?));
    assert!(matches!(
        db.execute(Command::UpdateRecord {
            table_id: t_orders,
            record_id: ord_id,
            patch: bad_patch,
        }),
        Err(StorageError::InvalidState {
            code: "formula_column_read_only"
        })
    ));

    // 2. Updating customer's `tax_rate` from 1.19 -> 1.07 propagates 1-hop cross-table to `orders.gross`!
    let mut tax_patch = BTreeMap::new();
    tax_patch.insert(c_cust_tax, CellValue::Decimal("1.07".parse()?));
    db.execute(Command::UpdateRecord {
        table_id: t_customers,
        record_id: cust_id,
        patch: tax_patch,
    })?;
    let ord_after_tax = db.get_record(t_orders, ord_id, false)?.ok_or("ord")?;
    assert_eq!(
        ord_after_tax.values[&c_gross],
        CellValue::Decimal("214.00".parse()?)
    );

    // Undo restores customer tax_rate AND reverts cross-table `orders.gross` back to 238.00!
    db.execute(Command::Undo)?;
    let ord_after_undo = db.get_record(t_orders, ord_id, false)?.ok_or("ord")?;
    assert_eq!(
        ord_after_undo.values[&c_gross],
        CellValue::Decimal("238.00".parse()?)
    );

    // 3. Runtime FormulaError (e.g. `netto = NULL` -> `dec(null)` throws) MUST NOT block save!
    let mut null_patch = BTreeMap::new();
    null_patch.insert(c_netto, CellValue::Null);
    let warn_out = db.execute(Command::UpdateRecord {
        table_id: t_orders,
        record_id: ord_id,
        patch: null_patch,
    })?;
    assert!(warn_out.soft_warnings >= 1);
    let ord_err = db.get_record(t_orders, ord_id, false)?.ok_or("ord")?;
    assert_eq!(ord_err.values[&c_subtotal], CellValue::Null);
    assert!(
        db.list_cell_issues(Some(t_orders))?
            .iter()
            .any(|i| i.issue_kind == IssueKind::FormulaError)
    );
    db.execute(Command::Undo)?;

    // 4. Preview reports affected formulas & guard violation (F-029), while execute strictly blocks!
    let archive_netto_preview = db.preview_schema_op(&SchemaOp::ArchiveColumn {
        table_id: t_orders,
        column_id: c_netto,
    })?;
    assert!(archive_netto_preview.hard_constraint_violations >= 1);
    assert!(
        archive_netto_preview
            .affected_formulas
            .contains(&c_subtotal)
    );
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
            table_id: t_orders,
            column_id: c_netto,
        }))),
        Err(StorageError::InvalidState {
            code: "column_referenced_by_formula"
        })
    ));
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::RenameColumnApi {
            table_id: t_orders,
            column_id: c_netto,
            new_api_name: api("net_amount")?,
        }))),
        Err(StorageError::InvalidState {
            code: "column_referenced_by_formula"
        })
    ));

    // 5. Stage-2 Action script: Untrusted blocked; Trusted commits atomically & rolls back on throw!
    let sid_action = ScriptId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(sid_action),
        table_id: Some(t_orders),
        api_name: api("bump_order")?,
        display_name: disp("Bump Order")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: r#"
            const r = db.get("orders", input.id);
            db.update("orders", input.id, { qty: r.qty + input.delta });
            if (input.fail) { throw new Error("abort!"); }
            return { new_qty: r.qty + input.delta };
        "#
        .to_owned(),
        trust_state: ScriptTrust::Untrusted,
        enabled: true,
    })))?;

    let qctx = QueryContext::new(0, IsoDate::new(2026, 12, 29)?, 0, Locale::En);
    assert!(matches!(
        db.run_action_script(
            sid_action,
            &serde_json::json!({ "id": ord_id.to_string(), "delta": 3, "fail": false }),
            &qctx,
            None,
        ),
        Err(StorageError::Script(
            skra_script::ScriptError::UntrustedScript
        ))
    ));

    db.execute(Command::Schema(Box::new(SchemaOp::SetScriptTrust {
        script_id: sid_action,
        trust_state: ScriptTrust::Trusted,
    })))?;

    // Failing action rolls back the `db.update` cleanly!
    assert!(
        db.run_action_script(
            sid_action,
            &serde_json::json!({ "id": ord_id.to_string(), "delta": 3, "fail": true }),
            &qctx,
            None,
        )
        .is_err()
    );
    assert_eq!(
        db.get_record(t_orders, ord_id, false)?.ok_or("ord")?.values[&c_qty],
        CellValue::Integer(2)
    );

    // Succeeding action updates `qty` -> 5, recomputes `subtotal` -> 500.00 & `gross` -> 595.00, and is 1x Undoable!
    let ret = db.run_action_script(
        sid_action,
        &serde_json::json!({ "id": ord_id.to_string(), "delta": 3, "fail": false }),
        &qctx,
        None,
    )?;
    assert_eq!(ret["new_qty"], 5);
    assert_eq!(
        db.get_record(t_orders, ord_id, false)?.ok_or("ord")?.values[&c_gross],
        CellValue::Decimal("595.00".parse()?)
    );
    db.execute(Command::Undo)?;
    assert_eq!(
        db.get_record(t_orders, ord_id, false)?.ok_or("ord")?.values[&c_qty],
        CellValue::Integer(2)
    );

    // 6. Trigger re-entrancy guard (infinite AfterUpdate self-trigger rolls back cleanly at depth 8)!
    let sid_trig = ScriptId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(sid_trig),
        table_id: Some(t_orders),
        api_name: api("loop_trig")?,
        display_name: disp("Loop Trigger")?,
        kind: ScriptKind::Trigger,
        trigger_event: Some(TriggerEvent::AfterUpdate),
        source: r#"
            const r = db.get("orders", input.record_id);
            db.update("orders", input.record_id, { qty: r.qty + 1 });
        "#
        .to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;
    let mut trig_patch = BTreeMap::new();
    trig_patch.insert(c_qty, CellValue::Integer(10));
    let loop_res = db.execute(Command::UpdateRecord {
        table_id: t_orders,
        record_id: ord_id,
        patch: trig_patch,
    });
    assert!(matches!(
        loop_res,
        Err(StorageError::Script(
            skra_script::ScriptError::TriggerReentrancyExceeded { .. }
        ))
    ));
    // Transaction rolled back -> qty is still 2!
    assert_eq!(
        db.get_record(t_orders, ord_id, false)?.ok_or("ord")?.values[&c_qty],
        CellValue::Integer(2)
    );

    // Archive trigger, verify database, and test v2 -> v3 engine migration!
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveScript {
        script_id: sid_trig,
    })))?;
    assert!(db.verify()?.ok);
    drop(db);

    // Simulate a v2 bundle (no `_skra_scripts`, `user_version = 2`) and reopen to verify v2->v5 upgrade!
    {
        let raw = Connection::open(db_dir.join("data.sqlite"))?;
        raw.execute_batch(
            "DROP TABLE _skra_views;
             DROP TABLE _skra_dashboards;
             DROP TABLE _skra_import_profiles;
             DROP TABLE _skra_scripts;
             PRAGMA user_version = 2;",
        )?;
    }
    let reopened = Database::open(&db_dir, StoragePolicy::default())?;
    assert_eq!(
        reopened.db.manifest().format_version,
        skra_storage::CATALOG_SCHEMA_VERSION.0
    );
    assert!(reopened.db.verify()?.ok);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn m2b_redteam_storage_regressions() -> TestResult {
    use skra_model::{
        FormulaConfig, FormulaResultType, Locale, QueryContext, ScriptId, ScriptKind, ScriptTrust,
        TriggerEvent,
    };

    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("m2b_rt"), &CreateConfig::new("M2bRedTeam"))?;

    // Tables: parents, children (1:N SetNull -> parents), tags (M:N <-> parents), audit_log.
    let c_p_name = ColumnId::new_v7();
    let c_p_price = ColumnId::new_v7();
    let t_parents = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("parents")?,
            display_name: disp("Parents")?,
            description: String::new(),
            columns: vec![
                ColumnSpec {
                    column_id: Some(c_p_name),
                    api_name: api("name")?,
                    display_name: disp("Name")?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c_p_price),
                    api_name: api("price")?,
                    display_name: disp("Price")?,
                    field_type: FieldType::Decimal,
                    type_config: TypeConfig {
                        decimal_scale: 2,
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
            ],
        })))?
        .table_id
        .ok_or("t_parents")?;

    let c_c_note = ColumnId::new_v7();
    let t_children = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("children")?,
            display_name: disp("Children")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_c_note),
                api_name: api("note")?,
                display_name: disp("Note")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("t_children")?;

    let c_t_label = ColumnId::new_v7();
    let t_tags = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("tags")?,
            display_name: disp("Tags")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_t_label),
                api_name: api("label")?,
                display_name: disp("Label")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("t_tags")?;

    let c_a_msg = ColumnId::new_v7();
    let t_audit = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("audit")?,
            display_name: disp("Audit")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_a_msg),
                api_name: api("msg")?,
                display_name: disp("Msg")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("t_audit")?;

    let c_fk = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: Some(c_fk),
        source_table_id: t_children,
        target_table_id: t_parents,
        api_name: api("parent")?,
        display_name: disp("Parent")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(api("kids")?),
        reverse_display_name: Some(disp("Kids")?),
    })))?;

    let rel_mn = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
            relation_id: None,
            source_column_id: None,
            source_table_id: t_parents,
            target_table_id: t_tags,
            api_name: api("tags")?,
            display_name: disp("Tags")?,
            kind: RelationKind::ManyToMany,
            on_delete: OnDeletePolicy::Cascade,
            reverse_api_name: Some(api("tagged_parents")?),
            reverse_display_name: Some(disp("Tagged Parents")?),
        })))?
        .relation_id
        .ok_or("rel_mn")?;

    // Materialized formulas:
    // - children.parent_price = row.parent ? row.parent.price : dec(0)
    // - parents.kid_count = rel.kids.length
    // - parents.tag_count = rel.tags.length
    // - parents.price_tax = dec(row.price).mul("1.10").round(2)
    let c_child_f = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_children,
        column: Box::new(ColumnSpec {
            column_id: Some(c_child_f),
            api_name: api("parent_price")?,
            display_name: disp("Parent Price")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.parent ? row.parent.price : dec(0)".to_owned(),
                    result_type: FormulaResultType::Decimal,
                    decimal_scale: 2,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    let c_parent_kids = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parents,
        column: Box::new(ColumnSpec {
            column_id: Some(c_parent_kids),
            api_name: api("kid_count")?,
            display_name: disp("Kid Count")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.kids.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    let c_parent_tags = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parents,
        column: Box::new(ColumnSpec {
            column_id: Some(c_parent_tags),
            api_name: api("tag_count")?,
            display_name: disp("Tag Count")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "rel.tags.length".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    let c_parent_tax = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parents,
        column: Box::new(ColumnSpec {
            column_id: Some(c_parent_tax),
            api_name: api("price_tax")?,
            display_name: disp("Price Tax")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "dec(row.price).mul('1.10').round(2)".to_owned(),
                    result_type: FormulaResultType::Decimal,
                    decimal_scale: 2,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // [C4] Disallow ChangeColumnType to/from FieldType::Formula!
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
            table_id: t_parents,
            column_id: c_parent_tax,
            new_type: FieldType::Text,
            new_config: TypeConfig::default(),
        }))),
        Err(StorageError::InvalidState {
            code: "cannot_change_formula_column_type"
        })
    ));
    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
            table_id: t_parents,
            column_id: c_p_name,
            new_type: FieldType::Formula,
            new_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "'x'".to_owned(),
                    result_type: FormulaResultType::Text,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
        }))),
        Err(StorageError::InvalidState {
            code: "cannot_change_formula_column_type"
        })
    ));

    // Seed parents p1 (10.00), p2 (20.00), tag1, child1 -> p1.
    let mut p1v = BTreeMap::new();
    p1v.insert(c_p_name, CellValue::Text("P1".to_owned()));
    p1v.insert(c_p_price, CellValue::Decimal("10.00".parse()?));
    let p1 = db
        .execute(Command::InsertRecord {
            table_id: t_parents,
            record_id: None,
            values: p1v,
        })?
        .record_id
        .ok_or("p1")?;

    let mut p2v = BTreeMap::new();
    p2v.insert(c_p_name, CellValue::Text("P2".to_owned()));
    p2v.insert(c_p_price, CellValue::Decimal("20.00".parse()?));
    let p2 = db
        .execute(Command::InsertRecord {
            table_id: t_parents,
            record_id: None,
            values: p2v,
        })?
        .record_id
        .ok_or("p2")?;

    let mut tv = BTreeMap::new();
    tv.insert(c_t_label, CellValue::Text("VIP".to_owned()));
    let tag1 = db
        .execute(Command::InsertRecord {
            table_id: t_tags,
            record_id: None,
            values: tv,
        })?
        .record_id
        .ok_or("tag1")?;

    db.execute(Command::LinkRecords {
        relation_id: rel_mn,
        source_id: p2,
        target_id: tag1,
        sort_order: 0,
    })?;
    assert_eq!(
        db.get_record(t_parents, p2, false)?.ok_or("p2")?.values[&c_parent_tags],
        CellValue::Integer(1)
    );

    let mut cv = BTreeMap::new();
    cv.insert(c_c_note, CellValue::Text("C1".to_owned()));
    cv.insert(c_fk, CellValue::Relation(p1));
    let child1 = db
        .execute(Command::InsertRecord {
            table_id: t_children,
            record_id: None,
            values: cv,
        })?
        .record_id
        .ok_or("child1")?;
    assert_eq!(
        db.get_record(t_children, child1, false)?
            .ok_or("c1")?
            .values[&c_child_f],
        CellValue::Decimal("10.00".parse()?)
    );
    assert_eq!(
        db.get_record(t_parents, p1, false)?.ok_or("p1")?.values[&c_parent_kids],
        CellValue::Integer(1)
    );

    // [L1] Readable SQLite VIEW divides materialized Decimal formula by 10^scale (11.0, not 1100)!
    let view_val: f64 = db.with_reader(|conn| {
        Ok(conn.query_row(
            "SELECT \"Price Tax\" FROM \"Parents\" WHERE \"Name\" = 'P1'",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert!((view_val - 11.0).abs() < 1e-6);

    // [H1] Reassign child1 FK p1 -> p2, then Undo: p2.kid_count MUST drop back to 0!
    let mut fk_patch = BTreeMap::new();
    fk_patch.insert(c_fk, CellValue::Relation(p2));
    db.execute(Command::UpdateRecord {
        table_id: t_children,
        record_id: child1,
        patch: fk_patch,
    })?;
    assert_eq!(
        db.get_record(t_parents, p1, false)?.ok_or("p1")?.values[&c_parent_kids],
        CellValue::Integer(0)
    );
    assert_eq!(
        db.get_record(t_parents, p2, false)?.ok_or("p2")?.values[&c_parent_kids],
        CellValue::Integer(1)
    );
    db.execute(Command::Undo)?;
    assert_eq!(
        db.get_record(t_parents, p1, false)?.ok_or("p1")?.values[&c_parent_kids],
        CellValue::Integer(1)
    );
    assert_eq!(
        db.get_record(t_parents, p2, false)?.ok_or("p2")?.values[&c_parent_kids],
        CellValue::Integer(0)
    );

    // [C2] + [M3]: AfterUpdate trigger on `children`, then soft-delete `p1` (SetNull) and `tag1` (M:N):
    // - child1.parent_price recomputes to 0.00 AND AfterUpdate trigger writes to `audit`!
    // - p2.tag_count recomputes from 1 to 0!
    let sid_child_upd = ScriptId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(sid_child_upd),
        table_id: Some(t_children),
        api_name: api("on_child_upd")?,
        display_name: disp("On Child Update")?,
        kind: ScriptKind::Trigger,
        trigger_event: Some(TriggerEvent::AfterUpdate),
        source: "db.insert('audit', { msg: 'child_updated:' + input.record_id });".to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;
    // [M2] Creating a script fences undo history!
    assert!(matches!(
        db.execute(Command::Undo),
        Err(StorageError::EmptyHistory { direction: "undo" })
    ));

    db.execute(Command::SoftDeleteRecord {
        table_id: t_parents,
        record_id: p1,
    })?;
    assert_eq!(
        db.get_record(t_children, child1, false)?
            .ok_or("c1")?
            .values[&c_child_f],
        CellValue::Decimal("0.00".parse()?)
    );
    let audit_rows: i64 = db.with_reader(|conn| {
        let tbl = db
            .catalog()?
            .tables
            .into_iter()
            .find(|t| t.id == t_audit)
            .ok_or(StorageError::TableNotFound(t_audit))?;
        Ok(conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM \"{}\" WHERE _deleted_at IS NULL",
                tbl.physical_name
            ),
            [],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(audit_rows, 1);

    db.execute(Command::SoftDeleteRecord {
        table_id: t_tags,
        record_id: tag1,
    })?;
    assert_eq!(
        db.get_record(t_parents, p2, false)?.ok_or("p2")?.values[&c_parent_tags],
        CellValue::Integer(0)
    );

    // [C3] Caught error in `TxScriptHost` (`try { db.softDelete(...) } catch (e) {}`) rolls back
    // failed host op via SAVEPOINT so partial mutations never leak!
    let sid_savepoint = ScriptId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(sid_savepoint),
        table_id: None,
        api_name: api("try_catch_host")?,
        display_name: disp("Try Catch Host")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: r#"
            try { db.insert("audit", { unknown_col: "boom" }); } catch (_) {}
            const okId = db.insert("audit", { msg: "clean_after_catch" });
            return { okId };
        "#
        .to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;
    let qctx = QueryContext::new(
        1_798_502_400_000,
        IsoDate::new(2026, 12, 29)?,
        0,
        Locale::En,
    );
    let act_out = db.run_action_script(sid_savepoint, &serde_json::Value::Null, &qctx, None)?;
    assert!(act_out["okId"].is_string());

    // [H3] ArchiveColumn + RestoreColumn re-validates and backfills formula!
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_parents,
        column_id: c_parent_tax,
    })))?;
    let mut p2_price_patch = BTreeMap::new();
    p2_price_patch.insert(c_p_price, CellValue::Decimal("50.00".parse()?));
    db.execute(Command::UpdateRecord {
        table_id: t_parents,
        record_id: p2,
        patch: p2_price_patch,
    })?;
    db.execute(Command::Schema(Box::new(SchemaOp::RestoreColumn {
        table_id: t_parents,
        column_id: c_parent_tax,
    })))?;
    // 50.00 * 1.10 = 55.00 backfilled automatically on RestoreColumn!
    assert_eq!(
        db.get_record(t_parents, p2, false)?.ok_or("p2")?.values[&c_parent_tax],
        CellValue::Decimal("55.00".parse()?)
    );

    // [C1] PurgeTable succeeds cleanly even when the archived table owns scripts!
    let t_temp = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("temp_scripted")?,
            display_name: disp("Temp Scripted")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("t_temp")?;
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: None,
        table_id: Some(t_temp),
        api_name: api("temp_trig")?,
        display_name: disp("Temp Trig")?,
        kind: ScriptKind::Trigger,
        trigger_event: Some(TriggerEvent::AfterInsert),
        source: "return null;".to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveTable {
        table_id: t_temp,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::PurgeTable {
        table_id: t_temp,
        confirm_irreversible: true,
    })))?;

    assert!(db.verify()?.ok);
    Ok(())
}

#[cfg(unix)]
#[test]
fn audit001_f001_symlink_rejection_on_tmp_blobs_and_external_files() -> TestResult {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new()?;
    let decoy = tmp.path().join("decoy");
    fs::create_dir_all(&decoy)?;

    // 1. Symlinked `tmp/` is rejected on Database::open.
    let db_tmp_sym = tmp.path().join("db_tmp_sym");
    let db = Database::create(&db_tmp_sym, &CreateConfig::new("TmpSym"))?;
    drop(db);
    fs::remove_dir_all(db_tmp_sym.join("tmp"))?;
    symlink(&decoy, db_tmp_sym.join("tmp"))?;
    assert!(matches!(
        Database::open(&db_tmp_sym, StoragePolicy::default()),
        Err(StorageError::InvalidState {
            code: "symlink_not_allowed"
        })
    ));

    // 2. Symlinked `blobs/` is rejected on Database::open.
    let db_blobs_sym = tmp.path().join("db_blobs_sym");
    let db = Database::create(&db_blobs_sym, &CreateConfig::new("BlobsSym"))?;
    drop(db);
    fs::remove_dir_all(db_blobs_sym.join("blobs"))?;
    symlink(&decoy, db_blobs_sym.join("blobs"))?;
    assert!(matches!(
        Database::open(&db_blobs_sym, StoragePolicy::default()),
        Err(StorageError::InvalidState {
            code: "symlink_not_allowed"
        })
    ));

    // 3. Symlinked external blob file is rejected by `get_blob` and `verify`.
    let db_ext_sym = tmp.path().join("db_ext_sym");
    let db = Database::create(&db_ext_sym, &CreateConfig::new("ExtSym"))?;
    let payload = vec![0x5Au8; INLINE_BLOB_THRESHOLD_BYTES + 128];
    let meta = db.put_blob("application/octet-stream", Some("f.bin"), &payload, None)?;
    let shard = meta.hash.shard_prefix();
    let blob_path = db_ext_sym
        .join("blobs")
        .join(&shard)
        .join(meta.hash.to_hex());
    let outside_file = tmp.path().join("secret.txt");
    fs::write(&outside_file, &payload)?;
    fs::remove_file(&blob_path)?;
    symlink(&outside_file, &blob_path)?;

    assert!(matches!(
        db.get_blob(meta.hash),
        Err(StorageError::InvalidState {
            code: "symlink_not_allowed"
        })
    ));
    let vrep = db.verify()?;
    assert!(!vrep.ok);
    assert!(vrep.issues.iter().any(|i| i.category == "blob"));

    // 4. Symlinked `blobs/<ab>` shard directory is rejected on `put_blob` & `get_blob`.
    fs::remove_dir_all(db_ext_sym.join("blobs").join(&shard))?;
    symlink(&decoy, db_ext_sym.join("blobs").join(&shard))?;
    assert!(matches!(
        db.get_blob(meta.hash),
        Err(StorageError::InvalidState {
            code: "symlink_not_allowed"
        })
    ));
    assert!(matches!(
        db.put_blob("application/octet-stream", Some("f.bin"), &payload, None),
        Err(StorageError::InvalidState {
            code: "symlink_not_allowed"
        })
    ));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn audit001_f017_f018_f021_f029_f032_f033_regressions() -> TestResult {
    use skra_model::{
        FormulaConfig, FormulaResultType, RelationDirection, RollupAgg, RollupConfig, ScriptId,
        ScriptKind, ScriptTrust,
    };

    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("audit001_core");
    let db = Database::create(&db_dir, &CreateConfig::new("Audit001"))?;

    // F-032: `create_backup` rejects `data.sqlite-wal` and `data.sqlite-shm` as well as `data.sqlite`.
    assert!(matches!(
        db.create_backup(db_dir.join("data.sqlite-wal")),
        Err(StorageError::InvalidState {
            code: "backup_target_is_live_database"
        })
    ));
    assert!(matches!(
        db.create_backup(db_dir.join("data.sqlite-shm")),
        Err(StorageError::InvalidState {
            code: "backup_target_is_live_database"
        })
    ));

    // Create table for F-017, F-018, F-021, F-022, F-029.
    let c_num = ColumnId::new_v7();
    let c_status = ColumnId::new_v7();
    let c_def = ColumnId::new_v7();
    let t_items = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("items")?,
            display_name: disp("Items")?,
            description: String::new(),
            columns: vec![
                ColumnSpec {
                    column_id: Some(c_num),
                    api_name: api("num")?,
                    display_name: disp("Num")?,
                    field_type: FieldType::Integer,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c_status),
                    api_name: api("status")?,
                    display_name: disp("Status")?,
                    field_type: FieldType::SingleSelect,
                    type_config: TypeConfig {
                        select_options: vec![
                            SelectOption {
                                id: "open".to_owned(),
                                label: "Open".to_owned(),
                                color_token: None,
                            },
                            SelectOption {
                                id: "legacy".to_owned(),
                                label: "Legacy".to_owned(),
                                color_token: None,
                            },
                        ],
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(c_def),
                    api_name: api("tag")?,
                    display_name: disp("Tag")?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: Some(CellValue::Text("default_tag".to_owned())),
                },
            ],
        })))?
        .table_id
        .ok_or("t_items")?;

    // Add materialized formula `calc` (initially Decimal) + volatile formula `today_col`.
    let c_calc = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_items,
        column: Box::new(ColumnSpec {
            column_id: Some(c_calc),
            api_name: api("calc")?,
            display_name: disp("Calc")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "dec(row.num ?? 0).mul(2)".to_owned(),
                    result_type: FormulaResultType::Decimal,
                    decimal_scale: 2,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    let c_vol = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_items,
        column: Box::new(ColumnSpec {
            column_id: Some(c_vol),
            api_name: api("today_col")?,
            display_name: disp("Today Col")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "today()".to_owned(),
                    result_type: FormulaResultType::Date,
                    decimal_scale: 0,
                    volatile: true,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    // F-022: Inserting explicit `Null` into a column with non-null default emits `CellSet(Null)` in OpLog.
    let mut row_vals = BTreeMap::new();
    row_vals.insert(c_num, CellValue::Integer(10));
    row_vals.insert(c_status, CellValue::SingleSelect("legacy".to_owned()));
    row_vals.insert(c_def, CellValue::Null);
    let r_del = db
        .execute(Command::InsertRecord {
            table_id: t_items,
            record_id: None,
            values: row_vals,
        })?
        .record_id
        .ok_or("r_del")?;

    let null_op_logged: bool = db.with_reader(|conn| {
        Ok(conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM _skra_oplog
                WHERE op_kind = 'cell_set' AND target_record = ?1 AND target_column = ?2
             )",
            rusqlite::params![r_del.as_bytes().as_slice(), c_def.as_bytes().as_slice()],
            |r| r.get(0),
        )?)
    })?;
    assert!(null_op_logged);

    // Soft-delete `r_del` (holds Decimal formula value `20.00` AND SelectOption `"legacy"`).
    db.execute(Command::SoftDeleteRecord {
        table_id: t_items,
        record_id: r_del,
    })?;

    // F-017: Change formula `calc` result_type from Decimal -> Text while `r_del` is soft-deleted!
    db.execute(Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
        table_id: t_items,
        column_id: c_calc,
        new_config: TypeConfig {
            formula: Some(FormulaConfig {
                source: "'v:' + String(row.num ?? 0)".to_owned(),
                result_type: FormulaResultType::Text,
                decimal_scale: 0,
                volatile: false,
                dependencies: vec![],
            }),
            ..TypeConfig::default()
        },
    })))?;
    let trashed = db.get_record(t_items, r_del, true)?.ok_or("trashed")?;
    assert_eq!(trashed.values[&c_calc], CellValue::Null);

    // F-018: Remove SelectOption `"legacy"` while ONLY soft-deleted `r_del` references it!
    db.execute(Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
        table_id: t_items,
        column_id: c_status,
        new_config: TypeConfig {
            select_options: vec![SelectOption {
                id: "open".to_owned(),
                label: "Open".to_owned(),
                color_token: None,
            }],
            ..TypeConfig::default()
        },
    })))?;

    // Restore `r_del`: MUST succeed cleanly! `calc` recomputes as Text `"v:10"` AND `"legacy"` is quarantined!
    db.execute(Command::RestoreRecord {
        table_id: t_items,
        record_id: r_del,
    })?;
    let restored = db.get_record(t_items, r_del, false)?.ok_or("restored")?;
    assert_eq!(restored.values[&c_calc], CellValue::Text("v:10".to_owned()));
    assert_eq!(restored.values[&c_status], CellValue::Null);
    assert!(
        db.list_cell_issues(Some(t_items))?
            .iter()
            .any(|i| i.record_id == r_del
                && i.column_id == c_status
                && i.issue_kind == IssueKind::TypeConversion)
    );

    // F-021a: `RestoreColumn` on a Formula column preserves `FormulaError` and reports `soft_warnings > 0`!
    let c_err_f = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_items,
        column: Box::new(ColumnSpec {
            column_id: Some(c_err_f),
            api_name: api("boom")?,
            display_name: disp("Boom")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "dec(row.num).div(0)".to_owned(),
                    result_type: FormulaResultType::Decimal,
                    decimal_scale: 2,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_items,
        column_id: c_err_f,
    })))?;
    let restore_out = db.execute(Command::Schema(Box::new(SchemaOp::RestoreColumn {
        table_id: t_items,
        column_id: c_err_f,
    })))?;
    assert!(restore_out.soft_warnings >= 1);
    assert!(
        db.list_cell_issues(Some(t_items))?
            .iter()
            .any(|i| i.record_id == r_del
                && i.column_id == c_err_f
                && i.issue_kind == IssueKind::FormulaError)
    );

    // F-029a: `preview_schema_op` on `RenameColumnApi` reports `affected_formulas` AND `affected_scripts`!
    let sid = ScriptId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(sid),
        table_id: Some(t_items),
        api_name: api("on_item")?,
        display_name: disp("On Item")?,
        kind: ScriptKind::Action,
        trigger_event: None,
        source: "return null;".to_owned(),
        trust_state: ScriptTrust::Trusted,
        enabled: true,
    })))?;
    let rename_preview = db.preview_schema_op(&SchemaOp::RenameColumnApi {
        table_id: t_items,
        column_id: c_num,
        new_api_name: api("amount")?,
    })?;
    assert!(rename_preview.hard_constraint_violations >= 1);
    assert!(rename_preview.affected_formulas.contains(&c_calc));
    assert!(rename_preview.affected_scripts.contains(&sid));

    // F-029b: Materialized formula allowed in Rollup target; volatile formula still rejected!
    db.execute(Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
        table_id: t_items,
        column_id: c_calc,
        new_config: TypeConfig {
            formula: Some(FormulaConfig {
                source: "dec(row.num ?? 0).mul(2)".to_owned(),
                result_type: FormulaResultType::Decimal,
                decimal_scale: 2,
                volatile: false,
                dependencies: vec![],
            }),
            ..TypeConfig::default()
        },
    })))?;

    let t_groups = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("groups")?,
            display_name: disp("Groups")?,
            description: String::new(),
            columns: vec![],
        })))?
        .table_id
        .ok_or("t_groups")?;
    let rel_id = RelationId::new_v7();
    let rel_col = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_column_id: Some(rel_col),
        source_table_id: t_items,
        target_table_id: t_groups,
        api_name: api("group_ref")?,
        display_name: disp("Group")?,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::SetNull,
        reverse_api_name: Some(api("items")?),
        reverse_display_name: Some(disp("Items")?),
    })))?;

    let c_rollup_ok = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_groups,
        column: Box::new(ColumnSpec {
            column_id: Some(c_rollup_ok),
            api_name: api("sum_calc")?,
            display_name: disp("Sum Calc")?,
            field_type: FieldType::Rollup,
            type_config: TypeConfig {
                rollup: Some(RollupConfig {
                    relation_id: rel_id,
                    direction: RelationDirection::Reverse,
                    agg: RollupAgg::Sum,
                    target_column_id: Some(c_calc),
                    filter: None,
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    assert!(matches!(
        db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
            table_id: t_groups,
            column: Box::new(ColumnSpec {
                column_id: None,
                api_name: api("max_vol")?,
                display_name: disp("Max Vol")?,
                field_type: FieldType::Rollup,
                type_config: TypeConfig {
                    rollup: Some(RollupConfig {
                        relation_id: rel_id,
                        direction: RelationDirection::Reverse,
                        agg: RollupAgg::Max,
                        target_column_id: Some(c_vol),
                        filter: None,
                    }),
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
            }),
        }))),
        Err(StorageError::InvalidState {
            code: "invalid_rollup_target_type"
        })
    ));

    // F-021b: `ArchiveColumn` on a relation-backing column fences `_skra_undo_log`!
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_groups,
        column_id: c_rollup_ok,
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
        table_id: t_items,
        column_id: rel_col,
    })))?;
    assert!(matches!(
        db.execute(Command::Undo),
        Err(StorageError::EmptyHistory { direction: "undo" })
    ));

    // F-033: `Database::verify()` validates `manifest.json` parity too!
    let orig_manifest = fs::read(db_dir.join("manifest.json"))?;
    fs::write(db_dir.join("manifest.json"), b"{corrupt")?;
    let bad_manifest_rep = db.verify()?;
    assert!(!bad_manifest_rep.ok);
    assert!(
        bad_manifest_rep
            .issues
            .iter()
            .any(|i| i.category == "manifest")
    );
    fs::write(db_dir.join("manifest.json"), orig_manifest)?;

    assert!(db.verify()?.ok);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn loop2_f008_full_table_soft_delete_with_materialized_formula_clears_fts() -> TestResult {
    use skra_model::{
        FormulaConfig, FormulaResultType, HlcTimestamp, NodeId, OpId, SyncOp, SyncOpKind,
    };

    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("f008_fts_formula");
    let db = Database::create(&db_dir, &CreateConfig::new("F008FtsFormula"))?;

    let c_name = ColumnId::new_v7();
    let tid = db
        .execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: None,
            api_name: api("items")?,
            display_name: disp("Items")?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_name),
                api_name: api("name")?,
                display_name: disp("Name")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        })))?
        .table_id
        .ok_or("tid")?;

    let c_tag = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(ColumnSpec {
            column_id: Some(c_tag),
            api_name: api("tag")?,
            display_name: disp("Tag")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.name + '!'".to_owned(),
                    result_type: FormulaResultType::Text,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    })))?;

    let rid = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: BTreeMap::from([(c_name, CellValue::Text("alpha".to_owned()))]),
        })?
        .record_id
        .ok_or("rid")?;
    assert!(db.verify()?.ok);

    // Apply a remote batch that simultaneously changes schema AND soft-deletes the last active
    // row in the table: `refresh_formulas_and_fts_after_sync` takes the full-table backfill path
    // where `backfill_table_formulas` sees `active_ids.is_empty()` and MUST still rebuild FTS5!
    let peer = NodeId::new("peer-f008").ok_or("node")?;
    let future_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis(),
    )
    .unwrap_or(0)
    .saturating_add(5_000);
    let remote_ops = vec![
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: future_ms,
                counter: 0,
                node_id: peer.clone(),
            },
            kind: SyncOpKind::SchemaOp,
            target_table: Some(tid),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&SchemaOp::RenameTableDisplay {
                table_id: tid,
                new_display_name: disp("Items Renamed")?,
            })?,
        },
        SyncOp {
            op_id: OpId::new_v7(),
            hlc: HlcTimestamp {
                physical_ms: future_ms,
                counter: 1,
                node_id: peer,
            },
            kind: SyncOpKind::RecordTombstone,
            target_table: Some(tid),
            target_record: Some(rid),
            target_column: None,
            payload_json: format!(r#"{{"deleted_at":{future_ms}}}"#),
        },
    ];
    db.apply_remote_ops(&remote_ops)?;

    assert!(db.get_record(tid, rid, false)?.is_none());
    let rep = db.verify()?;
    assert!(
        rep.ok,
        "FTS5 drifted after full-table soft-delete with materialized formula: {:?}",
        rep.issues
    );
    Ok(())
}
