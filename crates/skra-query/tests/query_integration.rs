//! End-to-end integration tests for `skra-query` and `skra-storage` v2 FTS5 migration.

use std::collections::BTreeMap;

use rusqlite::{Connection, params};
use skra_model::{
    AggregateClause, AggregateFunc, AggregateSortClause, AggregateSortTarget, AggregateSpec,
    AggregateValue, ApiName, CellValue, CmpOp, ColumnConstraints, ColumnId, ColumnRef, ColumnSpec,
    Command, CountMode, DateBucket, DisplayName, Enforcement, FieldType, FilterExpr, FilterValue,
    FindFormRequest, FindFormRow, GroupByClause, IsoDate, IssueKind, IssueSeverity, Locale,
    NullsOrder, OnDeletePolicy, OpaqueCursor, PageDirection, PaginationSpec, Predicate,
    QueryContext, QuerySpec, RecordId, RelationDirection, RelationId, RelationKind,
    RelativeDateSpec, RollupAgg, RollupConfig, SchemaOp, SelectOption, SortClause, SortDirection,
    TableId, TypeConfig,
};
use skra_query::{QueryCancelToken, QueryEngine, QueryError, QueryOptions, parse_quick_filter};
use skra_storage::{CreateConfig, Database, StoragePolicy};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn ctx_en() -> Result<QueryContext, Box<dyn std::error::Error>> {
    Ok(QueryContext::new(
        1_798_545_600_000, // 2026-12-29T12:00:00Z
        "2026-12-29".parse::<IsoDate>()?,
        60, // CET (+01:00)
        Locale::En,
    ))
}

fn ctx_de() -> Result<QueryContext, Box<dyn std::error::Error>> {
    Ok(QueryContext::new(
        1_798_545_600_000,
        "2026-12-29".parse::<IsoDate>()?,
        60,
        Locale::De,
    ))
}

fn col_spec(
    id: ColumnId,
    api: &str,
    disp: &str,
    ft: FieldType,
    cfg: TypeConfig,
) -> Result<ColumnSpec, Box<dyn std::error::Error>> {
    Ok(ColumnSpec {
        column_id: Some(id),
        api_name: ApiName::new(api)?,
        display_name: DisplayName::new(disp)?,
        field_type: ft,
        type_config: cfg,
        constraints: ColumnConstraints::default(),
        default_value: None,
    })
}

#[test]
#[allow(clippy::too_many_lines)]
fn all_field_types_predicates_null_not_semantics_and_umlaut_collation() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("all_types"), &CreateConfig::new("AllTypes"))?;

    let tid = TableId::new_v7();
    let c_text = ColumnId::new_v7();
    let c_int = ColumnId::new_v7();
    let c_dec = ColumnId::new_v7();
    let c_flt = ColumnId::new_v7();
    let c_bool = ColumnId::new_v7();
    let c_date = ColumnId::new_v7();
    let c_dt = ColumnId::new_v7();
    let c_dur = ColumnId::new_v7();
    let c_sel = ColumnId::new_v7();
    let c_tags = ColumnId::new_v7();
    let c_att = ColumnId::new_v7();
    let c_json = ColumnId::new_v7();

    let sel_cfg = TypeConfig {
        select_options: vec![
            SelectOption {
                id: "open".to_owned(),
                label: "Offen".to_owned(),
                color_token: None,
            },
            SelectOption {
                id: "paid".to_owned(),
                label: "Bezahlt".to_owned(),
                color_token: None,
            },
            SelectOption {
                id: "vip".to_owned(),
                label: "VIP".to_owned(),
                color_token: None,
            },
        ],
        ..TypeConfig::default()
    };

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("items")?,
        display_name: DisplayName::new("Items")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_text,
                "name",
                "Name",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_int,
                "qty",
                "Qty",
                FieldType::Integer,
                TypeConfig::default(),
            )?,
            col_spec(
                c_dec,
                "price",
                "Price",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_flt,
                "score",
                "Score",
                FieldType::Float,
                TypeConfig::default(),
            )?,
            col_spec(
                c_bool,
                "active",
                "Active",
                FieldType::Boolean,
                TypeConfig::default(),
            )?,
            col_spec(c_date, "due", "Due", FieldType::Date, TypeConfig::default())?,
            col_spec(c_dt, "ts", "TS", FieldType::DateTime, TypeConfig::default())?,
            col_spec(
                c_dur,
                "dur",
                "Dur",
                FieldType::Duration,
                TypeConfig::default(),
            )?,
            col_spec(
                c_sel,
                "status",
                "Status",
                FieldType::SingleSelect,
                sel_cfg.clone(),
            )?,
            col_spec(c_tags, "tags", "Tags", FieldType::MultiSelect, sel_cfg)?,
            col_spec(
                c_att,
                "files",
                "Files",
                FieldType::Attachment,
                TypeConfig::default(),
            )?,
            col_spec(
                c_json,
                "meta",
                "Meta",
                FieldType::Json,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    let blob = db.put_blob("application/pdf", Some("doc.pdf"), b"hello-pdf-bytes", None)?;

    let r1_id = RecordId::new_v7();
    let r2_id = RecordId::new_v7();
    let r3_id = RecordId::new_v7();

    let mut v1 = BTreeMap::new();
    v1.insert(c_text, CellValue::Text("Ärger_100% GmbH".to_owned()));
    v1.insert(c_int, CellValue::Integer(10));
    v1.insert(c_dec, CellValue::Decimal("10.00".parse()?));
    v1.insert(c_flt, CellValue::finite_float(1.5)?);
    v1.insert(c_bool, CellValue::Boolean(true));
    v1.insert(c_date, CellValue::Date("2026-12-29".parse()?));
    v1.insert(c_dt, CellValue::DateTime(1_798_545_600_000));
    v1.insert(c_dur, CellValue::Duration(3_600_000));
    v1.insert(c_sel, CellValue::SingleSelect("open".to_owned()));
    v1.insert(
        c_tags,
        CellValue::MultiSelect(vec!["open".to_owned(), "vip".to_owned()]),
    );
    v1.insert(c_att, CellValue::Attachments(vec![blob.hash]));
    v1.insert(
        c_json,
        CellValue::Json(serde_json::json!({"tier": "gold", "seats": 5})),
    );
    db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: Some(r1_id),
        values: v1,
    })?;

    let mut v2 = BTreeMap::new();
    v2.insert(c_text, CellValue::Text("ärgerlich".to_owned()));
    v2.insert(c_int, CellValue::Integer(20));
    v2.insert(c_dec, CellValue::Decimal("10.01".parse()?));
    v2.insert(c_flt, CellValue::finite_float(2.5)?);
    v2.insert(c_bool, CellValue::Boolean(false));
    v2.insert(c_date, CellValue::Date("2026-12-20".parse()?));
    v2.insert(c_dt, CellValue::DateTime(1_797_768_000_000));
    v2.insert(c_dur, CellValue::Duration(7_200_000));
    v2.insert(c_sel, CellValue::SingleSelect("paid".to_owned()));
    v2.insert(c_tags, CellValue::MultiSelect(vec!["paid".to_owned()]));
    v2.insert(c_att, CellValue::Attachments(vec![]));
    v2.insert(
        c_json,
        CellValue::Json(serde_json::json!({"tier": "silver"})),
    );
    db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: Some(r2_id),
        values: v2,
    })?;

    // Row 3: all NULLs (critical for 3-valued NOT and NULLS FIRST/LAST tests).
    db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: Some(r3_id),
        values: BTreeMap::new(),
    })?;

    let engine = QueryEngine::new(&db);
    let ctx = ctx_en()?;
    let opts = QueryOptions::default();

    // 1. NOT semantics: `NOT (qty = 10)` MUST include row 2 (20) AND row 3 (NULL)!
    let not_page = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: Some(FilterExpr::Not(Box::new(FilterExpr::Predicate(
                Predicate::Compare {
                    column: ColumnRef::User(c_int),
                    op: CmpOp::Eq,
                    value: FilterValue::Integer(10),
                },
            )))),
            count_mode: CountMode::Exact,
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    )?;
    let ids: Vec<RecordId> = not_page.rows.iter().map(|r| r.record.id).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&r2_id));
    assert!(ids.contains(&r3_id));

    // 2. German umlaut case-insensitive contains + LIKE metacharacter escaping (`_100%`).
    let text_page = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: Some(FilterExpr::Predicate(Predicate::TextContains {
                column: c_text,
                value: "ärger_100%".to_owned(),
                case_sensitive: false,
            })),
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(text_page.rows.len(), 1);
    assert_eq!(text_page.rows[0].record.id, r1_id);

    // 3. Exact cross-scale Decimal filter: `price > 10.005` on scale=2 => matches 10.01 only!
    let dec_page = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: Some(FilterExpr::Predicate(Predicate::Compare {
                column: ColumnRef::User(c_dec),
                op: CmpOp::Gt,
                value: FilterValue::Decimal("10.005".parse()?),
            })),
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(dec_page.rows.len(), 1);
    assert_eq!(dec_page.rows[0].record.id, r2_id);

    // 4. RelativeDate::Today matches r1 on both Date and DateTime.
    let rel_date = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: Some(FilterExpr::And(vec![
                FilterExpr::Predicate(Predicate::RelativeDate {
                    column: ColumnRef::User(c_date),
                    range: RelativeDateSpec::Today,
                }),
                FilterExpr::Predicate(Predicate::RelativeDate {
                    column: ColumnRef::User(c_dt),
                    range: RelativeDateSpec::Today,
                }),
            ])),
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(rel_date.rows.len(), 1);
    assert_eq!(rel_date.rows[0].record.id, r1_id);

    // 5. MultiSelectHasAll + AttachmentContainsBlob + JsonPathEq.
    let rich_page = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: Some(FilterExpr::And(vec![
                FilterExpr::Predicate(Predicate::MultiSelectHasAll {
                    column: c_tags,
                    option_ids: vec!["vip".to_owned(), "open".to_owned()],
                }),
                FilterExpr::Predicate(Predicate::AttachmentContainsBlob {
                    column: c_att,
                    hash: blob.hash,
                }),
                FilterExpr::Predicate(Predicate::JsonPathEq {
                    column: c_json,
                    path: "$.seats".to_owned(),
                    value: serde_json::json!(5),
                }),
            ])),
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(rich_page.rows.len(), 1);
    assert_eq!(rich_page.rows[0].record.id, r1_id);

    // 6. Invalid JSONPath is cleanly rejected.
    let bad_json = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: Some(FilterExpr::Predicate(Predicate::JsonPathExists {
                column: c_json,
                path: "$.a'; DROP TABLE x;".to_owned(),
            })),
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    );
    assert!(matches!(bad_json, Err(QueryError::InvalidJsonPath { .. })));

    // 7. Quarantine / HasIssue filter + eager issue loading.
    // Force a type change with quarantine on `name` -> `Integer` (or add a soft-required constraint).
    db.execute(Command::Schema(Box::new(
        SchemaOp::UpdateColumnConstraints {
            table_id: tid,
            column_id: c_int,
            new_constraints: ColumnConstraints {
                required: Some(Enforcement::Soft),
                ..ColumnConstraints::default()
            },
        },
    )))?;
    let issue_page = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: Some(FilterExpr::Predicate(Predicate::HasIssue {
                column: Some(c_int),
                severity: Some(IssueSeverity::Warning),
                issue_kind: Some(IssueKind::Required),
            })),
            include_cell_issues: true,
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(issue_page.rows.len(), 1);
    assert_eq!(issue_page.rows[0].record.id, r3_id);
    assert_eq!(issue_page.rows[0].issues.len(), 1);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn keyset_pagination_forward_backward_nulls_and_tamper_rejection() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("keyset"), &CreateConfig::new("Keyset"))?;

    let tid = TableId::new_v7();
    let c_name = ColumnId::new_v7();
    let c_rank = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("people")?,
        display_name: DisplayName::new("People")?,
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
                c_rank,
                "rank",
                "Rank",
                FieldType::Integer,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    let samples: Vec<(Option<&str>, Option<i64>)> = vec![
        (Some("Äpfel"), Some(10)),
        (Some("apfel"), Some(10)),
        (Some("Birne"), None),
        (Some("birne"), Some(20)),
        (None, Some(10)),
        (None, None),
        (Some("Zebra"), Some(5)),
        (Some("öl"), Some(10)),
    ];
    for (name, rank) in samples {
        let mut vals = BTreeMap::new();
        if let Some(n) = name {
            vals.insert(c_name, CellValue::Text(n.to_owned()));
        }
        if let Some(r) = rank {
            vals.insert(c_rank, CellValue::Integer(r));
        }
        db.execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: vals,
        })?;
    }

    let engine = QueryEngine::new(&db);
    let ctx = ctx_en()?;
    let opts = QueryOptions::default();

    let sort = vec![
        SortClause {
            column: ColumnRef::User(c_rank),
            direction: SortDirection::Desc,
            nulls: NullsOrder::First,
            case_insensitive: false,
        },
        SortClause {
            column: ColumnRef::User(c_name),
            direction: SortDirection::Asc,
            nulls: NullsOrder::Last,
            case_insensitive: true,
        },
    ];

    // Full unpaginated reference order.
    let full = engine.query_page(
        &QuerySpec {
            table_id: tid,
            sort: sort.clone(),
            pagination: PaginationSpec {
                limit: 50,
                ..PaginationSpec::default()
            },
            count_mode: CountMode::ExactCapped { max: 5 },
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    )?;
    let full_ids: Vec<RecordId> = full.rows.iter().map(|r| r.record.id).collect();
    assert_eq!(full_ids.len(), 8);
    assert_eq!(
        full.total_count.map(|c| (c.count, c.capped)),
        Some((5, true))
    );

    // Forward walk with page size 3.
    let mut fwd_ids = Vec::new();
    let mut cursor: Option<OpaqueCursor> = None;
    let mut last_page_prev_cursor: Option<OpaqueCursor>;
    loop {
        let p = engine.query_page(
            &QuerySpec {
                table_id: tid,
                sort: sort.clone(),
                pagination: PaginationSpec {
                    limit: 3,
                    cursor: cursor.clone(),
                    direction: PageDirection::Forward,
                },
                ..QuerySpec::new(tid)
            },
            &ctx,
            &opts,
        )?;
        for row in &p.rows {
            fwd_ids.push(row.record.id);
        }
        last_page_prev_cursor = p.prev_cursor.clone();
        if !p.has_next {
            break;
        }
        cursor = p.next_cursor;
    }
    assert_eq!(fwd_ids, full_ids);

    // Backward walk from the first row of the last page back to the start.
    let mut back_pages: Vec<Vec<RecordId>> = Vec::new();
    let mut bcursor = last_page_prev_cursor;
    while let Some(c) = bcursor {
        let p = engine.query_page(
            &QuerySpec {
                table_id: tid,
                sort: sort.clone(),
                pagination: PaginationSpec {
                    limit: 3,
                    cursor: Some(c),
                    direction: PageDirection::Backward,
                },
                ..QuerySpec::new(tid)
            },
            &ctx,
            &opts,
        )?;
        if p.rows.is_empty() {
            break;
        }
        back_pages.push(p.rows.iter().map(|r| r.record.id).collect());
        if !p.has_prev {
            break;
        }
        bcursor = p.prev_cursor;
    }
    back_pages.reverse();
    let mut reconstructed: Vec<RecordId> = back_pages.into_iter().flatten().collect();
    reconstructed.extend_from_slice(&full_ids[6..]); // rows of the final page
    assert_eq!(reconstructed, full_ids);

    // Tampered cursor & mismatched sort clause are rejected cleanly.
    let valid_cursor = full.rows[0].cursor.clone();
    let tampered = OpaqueCursor(format!("{}A", valid_cursor.0));
    let err_tamper = engine.query_page(
        &QuerySpec {
            table_id: tid,
            sort: sort.clone(),
            pagination: PaginationSpec {
                limit: 3,
                cursor: Some(tampered),
                direction: PageDirection::Forward,
            },
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    );
    assert!(matches!(err_tamper, Err(QueryError::InvalidCursor { .. })));

    let err_sort = engine.query_page(
        &QuerySpec {
            table_id: tid,
            sort: vec![], // different sort than cursor
            pagination: PaginationSpec {
                limit: 3,
                cursor: Some(valid_cursor.clone()),
                direction: PageDirection::Forward,
            },
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    );
    assert!(matches!(err_sort, Err(QueryError::InvalidCursor { .. })));

    // Schema bump invalidates stale cursor!
    db.execute(Command::Schema(Box::new(SchemaOp::RenameTableDisplay {
        table_id: tid,
        new_display_name: DisplayName::new("People V2")?,
    })))?;
    let err_ver = engine.query_page(
        &QuerySpec {
            table_id: tid,
            sort,
            pagination: PaginationSpec {
                limit: 3,
                cursor: Some(valid_cursor),
                direction: PageDirection::Forward,
            },
            ..QuerySpec::new(tid)
        },
        &ctx,
        &opts,
    );
    assert!(matches!(
        err_ver,
        Err(QueryError::InvalidCursor {
            reason: "schema_version_mismatch"
        })
    ));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn rollups_mode_a_and_mode_b_across_1_to_n_and_m_to_n_with_subfilter_and_sort() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("rollups"), &CreateConfig::new("Rollups"))?;

    let t_cust = TableId::new_v7();
    let t_inv = TableId::new_v7();
    let t_tag = TableId::new_v7();
    let c_cust_name = ColumnId::new_v7();
    let c_inv_amount = ColumnId::new_v7();
    let c_inv_paid = ColumnId::new_v7();
    let c_tag_name = ColumnId::new_v7();

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_cust),
        api_name: ApiName::new("customers")?,
        display_name: DisplayName::new("Customers")?,
        description: String::new(),
        columns: vec![col_spec(
            c_cust_name,
            "name",
            "Name",
            FieldType::Text,
            TypeConfig::default(),
        )?],
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_inv),
        api_name: ApiName::new("invoices")?,
        display_name: DisplayName::new("Invoices")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_inv_amount,
                "amount",
                "Amount",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_inv_paid,
                "paid",
                "Paid",
                FieldType::Boolean,
                TypeConfig::default(),
            )?,
        ],
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_tag),
        api_name: ApiName::new("tags")?,
        display_name: DisplayName::new("Tags")?,
        description: String::new(),
        columns: vec![col_spec(
            c_tag_name,
            "label",
            "Label",
            FieldType::Text,
            TypeConfig::default(),
        )?],
    })))?;

    let rel_inv = RelationId::new_v7();
    let c_inv_fk = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_inv),
        source_table_id: t_inv,
        source_column_id: Some(c_inv_fk),
        api_name: ApiName::new("customer")?,
        display_name: DisplayName::new("Customer")?,
        target_table_id: t_cust,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    let rel_tags = RelationId::new_v7();
    let c_cust_tags = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_tags),
        source_table_id: t_cust,
        source_column_id: Some(c_cust_tags),
        api_name: ApiName::new("tags")?,
        display_name: DisplayName::new("Tags")?,
        target_table_id: t_tag,
        kind: RelationKind::ManyToMany,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    // Rollup 1: Sum of UNPAID invoice amounts per customer (Reverse 1:N with sub_filter).
    let c_unpaid_sum = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_cust,
        column: Box::new(col_spec(
            c_unpaid_sum,
            "unpaid_total",
            "Unpaid Total",
            FieldType::Rollup,
            TypeConfig {
                rollup: Some(RollupConfig {
                    relation_id: rel_inv,
                    direction: RelationDirection::Reverse,
                    target_column_id: Some(c_inv_amount),
                    agg: RollupAgg::Sum,
                    filter: Some(Box::new(FilterExpr::Predicate(Predicate::BoolIs {
                        column: c_inv_paid,
                        value: false,
                    }))),
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;

    // Rollup 2: LookupList of M:N tag labels per customer (Mode A late materialization).
    let c_tag_list = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_cust,
        column: Box::new(col_spec(
            c_tag_list,
            "tag_names",
            "Tag Names",
            FieldType::Rollup,
            TypeConfig {
                rollup: Some(RollupConfig {
                    relation_id: rel_tags,
                    direction: RelationDirection::Forward,
                    target_column_id: Some(c_tag_name),
                    agg: RollupAgg::LookupList,
                    filter: None,
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;

    // Insert 3 customers, invoices, and M:N tags.
    let cust_a = RecordId::new_v7();
    let cust_b = RecordId::new_v7();
    let cust_c = RecordId::new_v7();
    for (id, name) in [(cust_a, "Acme"), (cust_b, "Beta"), (cust_c, "Gamma")] {
        let mut v = BTreeMap::new();
        v.insert(c_cust_name, CellValue::Text(name.to_owned()));
        db.execute(Command::InsertRecord {
            table_id: t_cust,
            record_id: Some(id),
            values: v,
        })?;
    }

    // Acme: 100.50 unpaid + 50.25 unpaid + 999.00 paid => unpaid_total = 150.75
    // Beta: 300.00 unpaid => unpaid_total = 300.00
    // Gamma: no unpaid invoices => unpaid_total = NULL
    for (cust, amt, paid) in [
        (cust_a, "100.50", false),
        (cust_a, "50.25", false),
        (cust_a, "999.00", true),
        (cust_b, "300.00", false),
    ] {
        let mut v = BTreeMap::new();
        v.insert(c_inv_fk, CellValue::Relation(cust));
        v.insert(c_inv_amount, CellValue::Decimal(amt.parse()?));
        v.insert(c_inv_paid, CellValue::Boolean(paid));
        db.execute(Command::InsertRecord {
            table_id: t_inv,
            record_id: None,
            values: v,
        })?;
    }

    let tag_vip = RecordId::new_v7();
    let tag_eu = RecordId::new_v7();
    for (tid_r, lbl) in [(tag_vip, "VIP"), (tag_eu, "EU")] {
        let mut v = BTreeMap::new();
        v.insert(c_tag_name, CellValue::Text(lbl.to_owned()));
        db.execute(Command::InsertRecord {
            table_id: t_tag,
            record_id: Some(tid_r),
            values: v,
        })?;
    }
    db.execute(Command::LinkRecords {
        relation_id: rel_tags,
        source_id: cust_a,
        target_id: tag_vip,
        sort_order: 0,
    })?;
    db.execute(Command::LinkRecords {
        relation_id: rel_tags,
        source_id: cust_a,
        target_id: tag_eu,
        sort_order: 1,
    })?;

    let engine = QueryEngine::new(&db);
    let ctx = ctx_en()?;
    let opts = QueryOptions::default();

    // Sort by unpaid_total DESC NULLS LAST (triggers Mode B pre-agg CTE for unpaid_total
    // AND Mode A late materialization for tag_names in the exact same query!).
    let page = engine.query_page(
        &QuerySpec {
            table_id: t_cust,
            sort: vec![SortClause {
                column: ColumnRef::User(c_unpaid_sum),
                direction: SortDirection::Desc,
                nulls: NullsOrder::Last,
                case_insensitive: false,
            }],
            ..QuerySpec::new(t_cust)
        },
        &ctx,
        &opts,
    )?;

    assert_eq!(page.rows.len(), 3);
    assert_eq!(page.rows[0].record.id, cust_b);
    assert_eq!(
        page.rows[0].rollups.get(&c_unpaid_sum),
        Some(&AggregateValue::Decimal("300.00".parse()?))
    );
    assert_eq!(page.rows[1].record.id, cust_a);
    assert_eq!(
        page.rows[1].rollups.get(&c_unpaid_sum),
        Some(&AggregateValue::Decimal("150.75".parse()?))
    );
    assert_eq!(
        page.rows[1].rollups.get(&c_tag_list),
        Some(&AggregateValue::List(vec![
            CellValue::Text("VIP".to_owned()),
            CellValue::Text("EU".to_owned()),
        ]))
    );
    assert_eq!(page.rows[2].record.id, cust_c);
    assert_eq!(
        page.rows[2].rollups.get(&c_unpaid_sum),
        Some(&AggregateValue::Null)
    );

    // Filter on rollup (`unpaid_total > 200.00`) => only Beta!
    let filtered = engine.query_page(
        &QuerySpec {
            table_id: t_cust,
            filter: Some(FilterExpr::Predicate(Predicate::Compare {
                column: ColumnRef::User(c_unpaid_sum),
                op: CmpOp::Gt,
                value: FilterValue::Decimal("200.00".parse()?),
            })),
            ..QuerySpec::new(t_cust)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(filtered.rows.len(), 1);
    assert_eq!(filtered.rows[0].record.id, cust_b);

    // Keyset pagination on rollup sort key (page size 1)!
    let p1 = engine.query_page(
        &QuerySpec {
            table_id: t_cust,
            sort: vec![SortClause {
                column: ColumnRef::User(c_unpaid_sum),
                direction: SortDirection::Desc,
                nulls: NullsOrder::Last,
                case_insensitive: false,
            }],
            pagination: PaginationSpec {
                limit: 1,
                ..PaginationSpec::default()
            },
            ..QuerySpec::new(t_cust)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(p1.rows[0].record.id, cust_b);
    let p2 = engine.query_page(
        &QuerySpec {
            table_id: t_cust,
            sort: vec![SortClause {
                column: ColumnRef::User(c_unpaid_sum),
                direction: SortDirection::Desc,
                nulls: NullsOrder::Last,
                case_insensitive: false,
            }],
            pagination: PaginationSpec {
                limit: 1,
                cursor: p1.next_cursor,
                direction: PageDirection::Forward,
            },
            ..QuerySpec::new(t_cust)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(p2.rows[0].record.id, cust_a);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn aggregate_date_buckets_exact_i128_decimal_sum_avg_and_filled_percent() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("aggs"), &CreateConfig::new("Aggs"))?;

    let tid = TableId::new_v7();
    let c_date = ColumnId::new_v7();
    let c_amt = ColumnId::new_v7();
    let c_note = ColumnId::new_v7();

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("ledger")?,
        display_name: DisplayName::new("Ledger")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_date,
                "booked",
                "Booked",
                FieldType::Date,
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
            col_spec(
                c_note,
                "note",
                "Note",
                FieldType::Text,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    // Insert large decimals whose sum exceeds i64::MAX (~9.22e18 scaled -> 9.22e16 decimal)!
    // 60_000_000_000_000_000.01 * 2 = 120_000_000_000_000_000.02 (> i64::MAX scaled!)
    for (date, amt, note) in [
        ("2026-01-15", "60000000000000000.01", Some("A")),
        ("2026-01-20", "60000000000000000.01", None),
        ("2026-04-05", "10.00", Some("B")),
        ("2026-04-06", "10.01", Some("C")),
    ] {
        let mut v = BTreeMap::new();
        v.insert(c_date, CellValue::Date(date.parse()?));
        v.insert(c_amt, CellValue::Decimal(amt.parse()?));
        if let Some(n) = note {
            v.insert(c_note, CellValue::Text(n.to_owned()));
        }
        db.execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v,
        })?;
    }

    let engine = QueryEngine::new(&db);
    let ctx = ctx_en()?;
    let opts = QueryOptions::default();

    let agg = engine.query_aggregate(
        &AggregateSpec {
            table_id: tid,
            filter: None,
            group_by: vec![GroupByClause {
                column: ColumnRef::User(c_date),
                date_bucket: Some(DateBucket::Quarter),
            }],
            aggregates: vec![
                AggregateClause {
                    alias: "cnt".to_owned(),
                    func: AggregateFunc::CountRows,
                },
                AggregateClause {
                    alias: "sum_amt".to_owned(),
                    func: AggregateFunc::Sum(ColumnRef::User(c_amt)),
                },
                AggregateClause {
                    alias: "avg_amt".to_owned(),
                    func: AggregateFunc::Avg(ColumnRef::User(c_amt)),
                },
                AggregateClause {
                    alias: "filled".to_owned(),
                    func: AggregateFunc::FilledPercent(ColumnRef::User(c_note)),
                },
            ],
            sort: vec![AggregateSortClause {
                target: AggregateSortTarget::GroupKey(0),
                direction: SortDirection::Asc,
                nulls: NullsOrder::Last,
            }],
            include_deleted: false,
            limit: None,
        },
        &ctx,
        &opts,
    )?;

    assert_eq!(agg.groups.len(), 2);
    // Q1: exact i128 sum without i64 overflow!
    assert_eq!(
        agg.groups[0].keys,
        vec![CellValue::Text("2026-Q1".to_owned())]
    );
    assert_eq!(
        agg.groups[0].values.get("sum_amt"),
        Some(&AggregateValue::Decimal("120000000000000000.02".parse()?))
    );
    assert_eq!(
        agg.groups[0].values.get("avg_amt"),
        Some(&AggregateValue::Decimal("60000000000000000.01".parse()?))
    );
    assert_eq!(
        agg.groups[0].values.get("filled"),
        Some(&AggregateValue::Decimal("50.00".parse()?))
    );

    // Q2: avg(10.00, 10.01) = 10.005 -> half-to-even rounds to 10.00!
    assert_eq!(
        agg.groups[1].keys,
        vec![CellValue::Text("2026-Q2".to_owned())]
    );
    assert_eq!(
        agg.groups[1].values.get("avg_amt"),
        Some(&AggregateValue::Decimal("10.00".parse()?))
    );
    assert_eq!(
        agg.groups[1].values.get("filled"),
        Some(&AggregateValue::Decimal("100.00".parse()?))
    );

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn fts5_sync_across_crud_select_rename_undo_redo_and_v1_to_v2_migration() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("fts_sync");
    let db = Database::create(&db_dir, &CreateConfig::new("FtsSync"))?;

    let tid = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    let c_status = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("tickets")?,
        display_name: DisplayName::new("Tickets")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_title,
                "title",
                "Title",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_status,
                "status",
                "Status",
                FieldType::SingleSelect,
                TypeConfig {
                    select_options: vec![SelectOption {
                        id: "s1".to_owned(),
                        label: "Dringend".to_owned(),
                        color_token: None,
                    }],
                    ..TypeConfig::default()
                },
            )?,
        ],
    })))?;

    let rid = RecordId::new_v7();
    let mut v = BTreeMap::new();
    v.insert(c_title, CellValue::Text("Überweisung prüfen".to_owned()));
    v.insert(c_status, CellValue::SingleSelect("s1".to_owned()));
    db.execute(Command::InsertRecord {
        table_id: tid,
        record_id: Some(rid),
        values: v,
    })?;

    // Diacritic-insensitive FTS5 search finds "Ueberweisung" / "Uberweisung" and Select label "Dringend".
    {
        let engine = QueryEngine::new(&db);
        let hits = engine.search_global("Uberweisung Dringend", 10, &QueryOptions::default())?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].record_id, rid);
    }

    // Rename select option label ("Dringend" -> "Kritisch") updates FTS5 automatically!
    db.execute(Command::Schema(Box::new(SchemaOp::UpdateColumnConfig {
        table_id: tid,
        column_id: c_status,
        new_config: TypeConfig {
            select_options: vec![SelectOption {
                id: "s1".to_owned(),
                label: "Kritisch".to_owned(),
                color_token: None,
            }],
            ..TypeConfig::default()
        },
    })))?;
    {
        let engine = QueryEngine::new(&db);
        assert_eq!(
            engine
                .search_global("Dringend", 10, &QueryOptions::default())?
                .len(),
            0
        );
        assert_eq!(
            engine
                .search_global("Kritisch", 10, &QueryOptions::default())?
                .len(),
            1
        );
    }

    // Soft-delete removes from FTS5, Undo restores it!
    db.execute(Command::SoftDeleteRecord {
        table_id: tid,
        record_id: rid,
    })?;
    {
        let engine = QueryEngine::new(&db);
        assert_eq!(
            engine
                .search_global("Kritisch", 10, &QueryOptions::default())?
                .len(),
            0
        );
    }
    db.execute(Command::Undo)?;
    {
        let engine = QueryEngine::new(&db);
        assert_eq!(
            engine
                .search_global("Kritisch", 10, &QueryOptions::default())?
                .len(),
            1
        );
    }
    assert!(db.verify()?.ok);
    drop(db);

    // Simulate a legacy v1 database by dropping FTS5 tables and resetting `user_version = 1`.
    {
        let raw = Connection::open(db_dir.join("data.sqlite"))?;
        raw.execute_batch(
            "DROP TABLE _skra_fts;
             DROP TABLE _skra_fts_map;
             PRAGMA user_version = 1;",
        )?;
    }

    // Re-opening MUST automatically run v1 -> v2 engine migration with pre-backup and backfill!
    let opened = Database::open(&db_dir, StoragePolicy::default())?;
    assert!(opened.db.verify()?.ok);
    let backups: Vec<_> = std::fs::read_dir(db_dir.join("backups"))?
        .filter_map(Result::ok)
        .collect();
    assert!(
        !backups.is_empty(),
        "v1->v2 migration must create a pre-migration backup"
    );

    let engine = QueryEngine::new(&opened.db);
    let migrated_hits = engine.search_global("Kritisch", 10, &QueryOptions::default())?;
    assert_eq!(migrated_hits.len(), 1);
    assert_eq!(migrated_hits[0].record_id, rid);

    // Check `_skra_migrations` contains an `engine` migration record for version 2.
    let mig_count: i64 = opened.db.with_reader(|conn| {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM _skra_migrations WHERE kind = 'engine' AND schema_version = 2",
            params![],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(mig_count, 1);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn quick_filter_de_en_and_find_mode_and_cancellation() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("find_mode"), &CreateConfig::new("FindMode"))?;

    let tid = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    let c_amt = ColumnId::new_v7();
    let c_due = ColumnId::new_v7();
    let c_status = ColumnId::new_v7();

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("invoices")?,
        display_name: DisplayName::new("Rechnungen")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_title,
                "title",
                "Titel",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_amt,
                "amount",
                "Betrag",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_due,
                "due",
                "Fällig",
                FieldType::Date,
                TypeConfig::default(),
            )?,
            col_spec(
                c_status,
                "status",
                "Status",
                FieldType::SingleSelect,
                TypeConfig {
                    select_options: vec![
                        SelectOption {
                            id: "open".to_owned(),
                            label: "Offen".to_owned(),
                            color_token: None,
                        },
                        SelectOption {
                            id: "paid".to_owned(),
                            label: "Bezahlt".to_owned(),
                            color_token: None,
                        },
                    ],
                    ..TypeConfig::default()
                },
            )?,
        ],
    })))?;

    let mut rows = Vec::new();
    for (title, amt, due, status) in [
        ("Acme Beratung", "1500.50", "2026-12-30", "open"),
        ("Acme Klein", "50.00", "2026-12-30", "open"),
        ("Beta GmbH", "2000.00", "2026-11-01", "paid"),
    ] {
        let rid = RecordId::new_v7();
        let mut v = BTreeMap::new();
        v.insert(c_title, CellValue::Text(title.to_owned()));
        v.insert(c_amt, CellValue::Decimal(amt.parse()?));
        v.insert(c_due, CellValue::Date(due.parse()?));
        v.insert(c_status, CellValue::SingleSelect(status.to_owned()));
        db.execute(Command::InsertRecord {
            table_id: tid,
            record_id: Some(rid),
            values: v,
        })?;
        rows.push(rid);
    }

    let engine = QueryEngine::new(&db);
    let catalog = engine.catalog_snapshot()?;
    let ctx = ctx_de()?;

    // DE Quick-Filter with smart-date (`diese woche`), DE decimal (`>1.200,50`), Select label (`Offen`), and free text.
    let parsed = parse_quick_filter(
        &catalog,
        tid,
        "status:offen betrag:>1.200,50 fällig:\"diese woche\" Acme",
        &ctx,
    );
    assert!(parsed.hints.is_empty(), "hints: {:?}", parsed.hints);
    let qpage = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: parsed.filter,
            ..QuerySpec::new(tid)
        },
        &ctx,
        &QueryOptions::default(),
    )?;
    assert_eq!(qpage.rows.len(), 1);
    assert_eq!(qpage.rows[0].record.id, rows[0]);

    // FileMaker Find Mode: Row 1 (`status = open`) + Row 2 OMIT (`amount < 100`) => only rows[0]!
    let mut crit1 = BTreeMap::new();
    crit1.insert(c_status, "offen".to_owned());
    let mut crit2 = BTreeMap::new();
    crit2.insert(c_amt, "<100".to_owned());
    let find_page = engine.execute_find_form(
        &FindFormRequest {
            table_id: tid,
            rows: vec![
                FindFormRow {
                    omit: false,
                    criteria: crit1,
                },
                FindFormRow {
                    omit: true,
                    criteria: crit2,
                },
            ],
        },
        vec![],
        PaginationSpec::default(),
        &ctx,
        &QueryOptions::default(),
    )?;
    assert_eq!(find_page.rows.len(), 1);
    assert_eq!(find_page.rows[0].record.id, rows[0]);

    // Cooperative cancellation token aborts query cleanly.
    let token = QueryCancelToken::new();
    token.cancel();
    // Insert enough rows to guarantee SQLite VM executes > 0 steps or test with pre-cancelled check.
    // Even if a tiny query finishes within PROGRESS_STEP_VM_OPS, let's verify with a larger table
    // or verify `QueryOptions` cancellation on a multi-row scan.
    for i in 0..250 {
        let mut v = BTreeMap::new();
        v.insert(c_title, CellValue::Text(format!("Bulk item {i}")));
        v.insert(c_amt, CellValue::Decimal("10.00".parse()?));
        db.execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: v,
        })?;
    }
    let cancelled = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: Some(FilterExpr::Predicate(Predicate::TextContains {
                column: c_title,
                value: "nonexistent".to_owned(),
                case_sensitive: false,
            })),
            ..QuerySpec::new(tid)
        },
        &ctx,
        &QueryOptions {
            timeout_ms: 5_000,
            cancel_token: Some(token),
        },
    );
    assert!(matches!(cancelled, Err(QueryError::Cancelled)));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn redteam_compiler_rollup_aggregates_date_buckets_v1_readonly_and_schema_guards() -> TestResult {
    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("redteam_core");
    let db = Database::create(&db_dir, &CreateConfig::new("RedTeamCore"))?;

    let t_parent = TableId::new_v7();
    let t_child = TableId::new_v7();
    let c_p_name = ColumnId::new_v7();
    let c_p_bool = ColumnId::new_v7();
    let c_p_sel = ColumnId::new_v7();
    let c_c_amt = ColumnId::new_v7();
    let c_c_tags = ColumnId::new_v7();
    let c_c_files = ColumnId::new_v7();
    let c_c_json = ColumnId::new_v7();
    let c_c_ts = ColumnId::new_v7();
    let c_c_text = ColumnId::new_v7();

    let sel_cfg = TypeConfig {
        select_options: vec![
            SelectOption {
                id: "p_hi".to_owned(),
                label: "Urgent".to_owned(),
                color_token: None,
            },
            SelectOption {
                id: "p_lo".to_owned(),
                label: "Low".to_owned(),
                color_token: None,
            },
        ],
        ..TypeConfig::default()
    };

    // Rollup inside CreateTable must be rejected cleanly.
    let bad_create = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: ApiName::new("bad_rollup_tbl")?,
        display_name: DisplayName::new("BadRollup")?,
        description: String::new(),
        columns: vec![col_spec(
            ColumnId::new_v7(),
            "r",
            "R",
            FieldType::Rollup,
            TypeConfig::default(),
        )?],
    })));
    assert!(bad_create.is_err());

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_parent),
        api_name: ApiName::new("parents")?,
        display_name: DisplayName::new("Parents")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_p_name,
                "name",
                "Name",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_p_bool,
                "vip",
                "VIP",
                FieldType::Boolean,
                TypeConfig::default(),
            )?,
            col_spec(
                c_p_sel,
                "prio",
                "Prio",
                FieldType::SingleSelect,
                sel_cfg.clone(),
            )?,
        ],
    })))?;

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_child),
        api_name: ApiName::new("children")?,
        display_name: DisplayName::new("Children")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_c_amt,
                "amount",
                "Amount",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(c_c_tags, "tags", "Tags", FieldType::MultiSelect, sel_cfg)?,
            col_spec(
                c_c_files,
                "files",
                "Files",
                FieldType::Attachment,
                TypeConfig::default(),
            )?,
            col_spec(
                c_c_json,
                "meta",
                "Meta",
                FieldType::Json,
                TypeConfig::default(),
            )?,
            col_spec(
                c_c_ts,
                "ts",
                "TS",
                FieldType::DateTime,
                TypeConfig::default(),
            )?,
            col_spec(
                c_c_text,
                "note",
                "Note",
                FieldType::Text,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    let rel_id = RelationId::new_v7();
    let c_fk = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_table_id: t_child,
        source_column_id: Some(c_fk),
        api_name: ApiName::new("parent")?,
        display_name: DisplayName::new("Parent")?,
        target_table_id: t_parent,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    // Rollup with `rollup: None` must be rejected!
    assert!(
        db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
            table_id: t_parent,
            column: Box::new(col_spec(
                ColumnId::new_v7(),
                "empty_r",
                "EmptyR",
                FieldType::Rollup,
                TypeConfig::default(),
            )?),
        })))
        .is_err()
    );

    // Add Sum rollup on parent + LookupList rollups targeting Relation1ToN, MultiSelect, Attachment, Json!
    let c_r_sum = ColumnId::new_v7();
    let c_r_fks = ColumnId::new_v7();
    let c_r_tags = ColumnId::new_v7();
    let c_r_files = ColumnId::new_v7();
    let c_r_json = ColumnId::new_v7();
    for (cid, api, target, agg) in [
        (c_r_sum, "sum_amt", c_c_amt, RollupAgg::Sum),
        (c_r_fks, "fk_list", c_fk, RollupAgg::LookupList),
        (c_r_tags, "tag_list", c_c_tags, RollupAgg::LookupList),
        (c_r_files, "file_list", c_c_files, RollupAgg::LookupList),
        (c_r_json, "json_list", c_c_json, RollupAgg::LookupList),
    ] {
        db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
            table_id: t_parent,
            column: Box::new(col_spec(
                cid,
                api,
                api,
                FieldType::Rollup,
                TypeConfig {
                    rollup: Some(RollupConfig {
                        relation_id: rel_id,
                        direction: RelationDirection::Reverse,
                        target_column_id: Some(target),
                        agg,
                        filter: None,
                    }),
                    ..TypeConfig::default()
                },
            )?),
        })))?;
    }

    // Forward 1:N LookupSingle rollups on child targeting parent Boolean and SingleSelect.
    let c_c_parent_vip = ColumnId::new_v7();
    let c_c_parent_prio = ColumnId::new_v7();
    for (cid, api, target) in [
        (c_c_parent_vip, "parent_vip", c_p_bool),
        (c_c_parent_prio, "parent_prio", c_p_sel),
    ] {
        db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
            table_id: t_child,
            column: Box::new(col_spec(
                cid,
                api,
                api,
                FieldType::Rollup,
                TypeConfig {
                    rollup: Some(RollupConfig {
                        relation_id: rel_id,
                        direction: RelationDirection::Forward,
                        target_column_id: Some(target),
                        agg: RollupAgg::LookupSingle,
                        filter: None,
                    }),
                    ..TypeConfig::default()
                },
            )?),
        })))?;
    }

    // Dependent rollup guards: cannot archive relation, target column, or convert amount -> Text!
    assert!(
        db.execute(Command::Schema(Box::new(SchemaOp::ArchiveRelation {
            relation_id: rel_id,
        })))
        .is_err()
    );
    assert!(
        db.execute(Command::Schema(Box::new(SchemaOp::ArchiveColumn {
            table_id: t_child,
            column_id: c_c_amt,
        })))
        .is_err()
    );
    assert!(
        db.execute(Command::Schema(Box::new(SchemaOp::ChangeColumnType {
            table_id: t_child,
            column_id: c_c_amt,
            new_type: FieldType::Text,
            new_config: TypeConfig::default(),
        })))
        .is_err()
    );

    let blob = db.put_blob("text/plain", Some("a.txt"), b"abc", None)?;
    let p1 = RecordId::new_v7();
    let p2 = RecordId::new_v7();
    for (pid, name, vip, prio) in [
        (p1, "Café One", true, "p_hi"),
        (p2, "Beta Two", false, "p_lo"),
    ] {
        let mut v = BTreeMap::new();
        v.insert(c_p_name, CellValue::Text(name.to_owned()));
        v.insert(c_p_bool, CellValue::Boolean(vip));
        v.insert(c_p_sel, CellValue::SingleSelect(prio.to_owned()));
        db.execute(Command::InsertRecord {
            table_id: t_parent,
            record_id: Some(pid),
            values: v,
        })?;
    }

    // Insert child rows: 1 under p1 (with pre-1970 ts = -500ms, JSON string "[1,2]"),
    // 2 under p2 (2025-12-29 & 2026-01-01 both ISO week 2026-W01, one with JSON array [1,2]).
    let mut c1 = BTreeMap::new();
    c1.insert(c_fk, CellValue::Relation(p1));
    c1.insert(c_c_amt, CellValue::Decimal("12.34".parse()?));
    c1.insert(c_c_tags, CellValue::MultiSelect(vec!["p_hi".to_owned()]));
    c1.insert(c_c_files, CellValue::Attachments(vec![blob.hash]));
    c1.insert(c_c_json, CellValue::Json(serde_json::json!({"x": "[1,2]"})));
    c1.insert(c_c_ts, CellValue::DateTime(-500)); // 1969-12-31T23:59:59.500Z
    c1.insert(c_c_text, CellValue::Text("café".to_owned()));
    db.execute(Command::InsertRecord {
        table_id: t_child,
        record_id: None,
        values: c1,
    })?;

    let mut c2 = BTreeMap::new();
    c2.insert(c_fk, CellValue::Relation(p2));
    c2.insert(c_c_amt, CellValue::Decimal("50.00".parse()?));
    c2.insert(c_c_json, CellValue::Json(serde_json::json!({"x": [1, 2]})));
    c2.insert(c_c_ts, CellValue::DateTime(1_766_966_400_000)); // 2025-12-29T00:00:00Z
    db.execute(Command::InsertRecord {
        table_id: t_child,
        record_id: None,
        values: c2,
    })?;

    let mut c3 = BTreeMap::new();
    c3.insert(c_fk, CellValue::Relation(p2));
    c3.insert(c_c_amt, CellValue::Decimal("25.00".parse()?));
    c3.insert(c_c_ts, CellValue::DateTime(1_767_225_600_000)); // 2026-01-01T00:00:00Z
    db.execute(Command::InsertRecord {
        table_id: t_child,
        record_id: None,
        values: c3,
    })?;

    let engine = QueryEngine::new(&db);
    let ctx = QueryContext::new(0, "2026-12-29".parse()?, 0, Locale::En);
    let opts = QueryOptions {
        timeout_ms: u64::MAX, // must not panic on Instant overflow!
        cancel_token: None,
    };

    // 1. LookupList on Relation1ToN, MultiSelect, Attachment, Json returns exact typed CellValues!
    let p_page = engine.query_page(
        &QuerySpec {
            table_id: t_parent,
            filter: Some(FilterExpr::Predicate(Predicate::IsNotEmpty {
                column: ColumnRef::User(c_r_sum),
            })),
            ..QuerySpec::new(t_parent)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(p_page.rows.len(), 2);
    let p1_row = p_page
        .rows
        .iter()
        .find(|r| r.record.id == p1)
        .ok_or("missing p1")?;
    assert_eq!(
        p1_row.rollups.get(&c_r_fks),
        Some(&AggregateValue::List(vec![CellValue::Relation(p1)]))
    );
    assert_eq!(
        p1_row.rollups.get(&c_r_tags),
        Some(&AggregateValue::List(vec![CellValue::MultiSelect(vec![
            "p_hi".to_owned()
        ])]))
    );
    assert_eq!(
        p1_row.rollups.get(&c_r_files),
        Some(&AggregateValue::List(vec![CellValue::Attachments(vec![
            blob.hash
        ])]))
    );
    assert_eq!(
        p1_row.rollups.get(&c_r_json),
        Some(&AggregateValue::List(vec![CellValue::Json(
            serde_json::json!({"x": "[1,2]"})
        )]))
    );

    // 2. GROUP BY Sum Rollup preserves Decimal group keys (never Null!).
    let grp_rollup = engine.query_aggregate(
        &AggregateSpec {
            table_id: t_parent,
            filter: None,
            group_by: vec![GroupByClause {
                column: ColumnRef::User(c_r_sum),
                date_bucket: None,
            }],
            aggregates: vec![AggregateClause {
                alias: "cnt".to_owned(),
                func: AggregateFunc::CountRows,
            }],
            sort: vec![AggregateSortClause {
                target: AggregateSortTarget::GroupKey(0),
                direction: SortDirection::Asc,
                nulls: NullsOrder::Last,
            }],
            include_deleted: false,
            limit: None,
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(grp_rollup.groups.len(), 2);
    assert_eq!(
        grp_rollup.groups[0].keys,
        vec![CellValue::Decimal("12.34".parse()?)]
    );
    assert_eq!(
        grp_rollup.groups[1].keys,
        vec![CellValue::Decimal("75.00".parse()?)]
    );

    // 3. Forward 1:N LookupSingle rollup sort + Page 2 cursor roundtrip on Boolean & SingleSelect!
    let c_page1 = engine.query_page(
        &QuerySpec {
            table_id: t_child,
            sort: vec![
                SortClause {
                    column: ColumnRef::User(c_c_parent_vip),
                    direction: SortDirection::Desc,
                    nulls: NullsOrder::Last,
                    case_insensitive: false,
                },
                SortClause {
                    column: ColumnRef::User(c_c_parent_prio),
                    direction: SortDirection::Asc,
                    nulls: NullsOrder::Last,
                    case_insensitive: false,
                },
            ],
            pagination: PaginationSpec {
                limit: 1,
                ..PaginationSpec::default()
            },
            ..QuerySpec::new(t_child)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(c_page1.rows.len(), 1);
    assert!(!c_page1.has_prev);
    assert!(c_page1.has_next);
    let c_page2 = engine.query_page(
        &QuerySpec {
            table_id: t_child,
            sort: vec![
                SortClause {
                    column: ColumnRef::User(c_c_parent_vip),
                    direction: SortDirection::Desc,
                    nulls: NullsOrder::Last,
                    case_insensitive: false,
                },
                SortClause {
                    column: ColumnRef::User(c_c_parent_prio),
                    direction: SortDirection::Asc,
                    nulls: NullsOrder::Last,
                    case_insensitive: false,
                },
            ],
            pagination: PaginationSpec {
                limit: 1,
                cursor: c_page1.next_cursor,
                direction: PageDirection::Forward,
            },
            ..QuerySpec::new(t_child)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(c_page2.rows.len(), 1);
    assert!(c_page2.has_prev);

    // Boundary backward cursor on first row returns empty page with has_next=false, has_prev=false!
    let boundary_back = engine.query_page(
        &QuerySpec {
            table_id: t_child,
            sort: vec![
                SortClause {
                    column: ColumnRef::User(c_c_parent_vip),
                    direction: SortDirection::Desc,
                    nulls: NullsOrder::Last,
                    case_insensitive: false,
                },
                SortClause {
                    column: ColumnRef::User(c_c_parent_prio),
                    direction: SortDirection::Asc,
                    nulls: NullsOrder::Last,
                    case_insensitive: false,
                },
            ],
            pagination: PaginationSpec {
                limit: 1,
                cursor: c_page1.prev_cursor,
                direction: PageDirection::Backward,
            },
            ..QuerySpec::new(t_child)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(boundary_back.rows.len(), 0);
    assert!(!boundary_back.has_next);
    assert!(!boundary_back.has_prev);

    // 4. DateBucket::Day pre-1970 (-500ms -> 1969-12-31) AND ISO Week (2025-12-29 + 2026-01-01 -> 2026-W01)!
    let week_agg = engine.query_aggregate(
        &AggregateSpec {
            table_id: t_child,
            filter: None,
            group_by: vec![GroupByClause {
                column: ColumnRef::User(c_c_ts),
                date_bucket: Some(DateBucket::Week),
            }],
            aggregates: vec![
                AggregateClause {
                    alias: "cnt".to_owned(),
                    func: AggregateFunc::CountRows,
                },
                AggregateClause {
                    alias: "fill".to_owned(),
                    func: AggregateFunc::FilledPercent(ColumnRef::User(c_c_text)),
                },
            ],
            sort: vec![AggregateSortClause {
                target: AggregateSortTarget::Aggregate("fill".to_owned()),
                direction: SortDirection::Desc,
                nulls: NullsOrder::Last,
            }],
            include_deleted: false,
            limit: None,
        },
        &ctx,
        &opts,
    )?;
    // Under Locale::En (`week_start = Sun`): 2025-12-29 + 2026-01-01 unify into `2025-W53` (no W00 split!).
    assert_eq!(week_agg.groups.len(), 2);
    assert_eq!(
        week_agg.groups[0].values.get("fill"),
        Some(&AggregateValue::Decimal("100.00".parse()?))
    );
    assert_eq!(
        week_agg.groups[1].keys,
        vec![CellValue::Text("2025-W53".to_owned())]
    );
    assert_eq!(
        week_agg.groups[1].values.get("cnt"),
        Some(&AggregateValue::Count(2))
    );

    // Under Locale::De (`week_start = Mon`): ISO-8601 unifies 2025-12-29 + 2026-01-01 into `2026-W01`!
    let ctx_iso = QueryContext::new(0, "2026-12-29".parse()?, 0, Locale::De);
    let iso_week_agg = engine.query_aggregate(
        &AggregateSpec {
            table_id: t_child,
            filter: Some(FilterExpr::Predicate(Predicate::Compare {
                column: ColumnRef::User(c_c_ts),
                op: CmpOp::Gte,
                value: FilterValue::DateTime(0),
            })),
            group_by: vec![GroupByClause {
                column: ColumnRef::User(c_c_ts),
                date_bucket: Some(DateBucket::Week),
            }],
            aggregates: vec![AggregateClause {
                alias: "cnt".to_owned(),
                func: AggregateFunc::CountRows,
            }],
            sort: vec![],
            include_deleted: false,
            limit: None,
        },
        &ctx_iso,
        &opts,
    )?;
    assert_eq!(iso_week_agg.groups.len(), 1);
    assert_eq!(
        iso_week_agg.groups[0].keys,
        vec![CellValue::Text("2026-W01".to_owned())]
    );
    assert_eq!(
        iso_week_agg.groups[0].values.get("cnt"),
        Some(&AggregateValue::Count(2))
    );

    let day_agg = engine.query_aggregate(
        &AggregateSpec {
            table_id: t_child,
            filter: Some(FilterExpr::Predicate(Predicate::Compare {
                column: ColumnRef::User(c_c_ts),
                op: CmpOp::Lt,
                value: FilterValue::DateTime(0),
            })),
            group_by: vec![GroupByClause {
                column: ColumnRef::User(c_c_ts),
                date_bucket: Some(DateBucket::Day),
            }],
            aggregates: vec![AggregateClause {
                alias: "cnt".to_owned(),
                func: AggregateFunc::CountRows,
            }],
            sort: vec![],
            include_deleted: false,
            limit: None,
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(
        day_agg.groups[0].keys,
        vec![CellValue::Text("1969-12-31".to_owned())]
    );

    // 5. JsonPathEq Array does NOT falsely match JSON string "[1,2]"!
    let json_arr = engine.query_page(
        &QuerySpec {
            table_id: t_child,
            filter: Some(FilterExpr::Predicate(Predicate::JsonPathEq {
                column: c_c_json,
                path: "$.x".to_owned(),
                value: serde_json::json!([1, 2]),
            })),
            ..QuerySpec::new(t_child)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(json_arr.rows.len(), 1);

    // 6. Column-scoped FullTextMatch works on SingleSelect labels, Decimal, and diacritic-folded Text!
    let scoped_sel = engine.query_page(
        &QuerySpec {
            table_id: t_parent,
            filter: Some(FilterExpr::Predicate(Predicate::FullTextMatch {
                query: "Urgent".to_owned(),
                columns: Some(vec![c_p_sel]),
            })),
            ..QuerySpec::new(t_parent)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(scoped_sel.rows.len(), 1);
    assert_eq!(scoped_sel.rows[0].record.id, p1);

    let scoped_dec_txt = engine.query_page(
        &QuerySpec {
            table_id: t_child,
            filter: Some(FilterExpr::And(vec![
                FilterExpr::Predicate(Predicate::FullTextMatch {
                    query: "12.34".to_owned(),
                    columns: Some(vec![c_c_amt]),
                }),
                FilterExpr::Predicate(Predicate::FullTextMatch {
                    query: "cafe".to_owned(),
                    columns: Some(vec![c_c_text]),
                }),
            ])),
            ..QuerySpec::new(t_child)
        },
        &ctx,
        &opts,
    )?;
    assert_eq!(scoped_dec_txt.rows.len(), 1);

    // 7. `verify_readonly` & `inspect_readonly` succeed cleanly on valid unmigrated v1 bundles!
    drop(db);
    {
        let raw = Connection::open(db_dir.join("data.sqlite"))?;
        raw.execute_batch(
            "DROP TABLE _skra_fts;
             DROP TABLE _skra_fts_map;
             PRAGMA user_version = 1;",
        )?;
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(db_dir.join("manifest.json"))?)?;
        manifest["format_version"] = serde_json::json!(1);
        std::fs::write(
            db_dir.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
    }
    let v1_report = Database::verify_readonly(&db_dir)?;
    assert!(v1_report.ok, "v1 verify issues: {:?}", v1_report.issues);
    let (v1_manifest, _, v1_warnings) = Database::inspect_readonly(&db_dir)?;
    assert_eq!(v1_manifest.format_version, 1);
    assert!(
        v1_warnings.is_empty(),
        "unexpected v1 warnings: {v1_warnings:?}"
    );

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn redteam_parser_recursion_locale_numbers_operators_find_mode_and_fts_nfd() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("rt_parser"), &CreateConfig::new("RTParser"))?;

    let tid = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    let c_amt = ColumnId::new_v7();
    let c_qty = ColumnId::new_v7();
    let c_due = ColumnId::new_v7();
    let c_status = ColumnId::new_v7();
    let c_active = ColumnId::new_v7();

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("orders")?,
        display_name: DisplayName::new("Orders")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_title,
                "title",
                "Titel",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(
                c_amt,
                "amount",
                "Betrag",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_qty,
                "qty",
                "Menge",
                FieldType::Integer,
                TypeConfig::default(),
            )?,
            col_spec(
                c_due,
                "due",
                "Fällig",
                FieldType::Date,
                TypeConfig::default(),
            )?,
            col_spec(
                c_status,
                "status",
                "Status",
                FieldType::SingleSelect,
                TypeConfig {
                    select_options: vec![SelectOption {
                        id: "open".to_owned(),
                        label: "Offen".to_owned(),
                        color_token: None,
                    }],
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_active,
                "active",
                "Aktiv",
                FieldType::Boolean,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    let engine = QueryEngine::new(&db);
    let catalog = engine.catalog_snapshot()?;
    let de = ctx_de()?;
    let en = ctx_en()?;

    // 1. Deep nesting does not stack overflow and emits NestingTooDeep hint.
    let deep_parens = parse_quick_filter(&catalog, tid, &"(".repeat(4096), &de);
    assert!(
        deep_parens
            .hints
            .iter()
            .any(|h| matches!(h, skra_query::ParseHint::NestingTooDeep { .. }))
    );
    let deep_not = parse_quick_filter(&catalog, tid, &"NOT ".repeat(1024), &en);
    assert!(
        deep_not
            .hints
            .iter()
            .any(|h| matches!(h, skra_query::ParseHint::NestingTooDeep { .. }))
    );

    // 2. Unmatched `)` emits UnexpectedToken and does NOT truncate trailing filter terms.
    let stray = parse_quick_filter(&catalog, tid, "status:offen ) betrag:>1.200", &de);
    assert!(
        stray
            .hints
            .iter()
            .any(|h| matches!(h, skra_query::ParseHint::UnexpectedToken { .. }))
    );
    assert!(matches!(stray.filter, Some(FilterExpr::And(ref v)) if v.len() == 2));

    // 3. German `1.200` parses as `1200` (not `1.2`), while `1,5` in EN and `1.5` on DE Integer are rejected!
    let de_k = parse_quick_filter(&catalog, tid, "betrag:>1.200", &de);
    assert_eq!(de_k.hints.len(), 0);
    assert_eq!(
        de_k.filter,
        Some(FilterExpr::Predicate(Predicate::Compare {
            column: ColumnRef::User(c_amt),
            op: CmpOp::Gt,
            value: FilterValue::Decimal("1200".parse()?),
        }))
    );
    let en_bad_comma = parse_quick_filter(&catalog, tid, "amount:1,5", &en);
    assert!(en_bad_comma.filter.is_none());
    assert_ne!(en_bad_comma.hints.len(), 0);
    let de_bad_int = parse_quick_filter(&catalog, tid, "qty:1.5", &de);
    assert!(de_bad_int.filter.is_none());
    assert_ne!(de_bad_int.hints.len(), 0);

    // 4. Date ranges: invalid endpoint rejected, `01.03...31.03.` supported, huge relative days rejected, 2-digit year rejected!
    let bad_range = parse_quick_filter(&catalog, tid, "due:2026-03-01..2026-02-31", &en);
    assert!(bad_range.filter.is_none());
    assert_ne!(bad_range.hints.len(), 0);
    let de_short_range = parse_quick_filter(&catalog, tid, "fällig:01.03...31.03.", &de);
    assert_eq!(de_short_range.hints.len(), 0);
    assert!(de_short_range.filter.is_some());
    let huge_days = parse_quick_filter(&catalog, tid, "due:\"next 999999999 days\"", &en);
    assert!(huge_days.filter.is_none());
    assert_ne!(huge_days.hints.len(), 0);
    let two_digit_yr = parse_quick_filter(&catalog, tid, "due:15.03.26", &de);
    assert!(two_digit_yr.filter.is_none());

    // 5. Operators: `==`, `*foo*`, `status=Offen`, `active!=true`, `due:>="diese woche"`, `title:this week`.
    let ops = parse_quick_filter(
        &catalog,
        tid,
        "title:==Acme status=Offen active!=true fällig:>=\"diese woche\"",
        &de,
    );
    assert!(ops.hints.is_empty(), "ops hints: {:?}", ops.hints);
    assert!(matches!(ops.filter, Some(FilterExpr::And(ref v)) if v.len() == 4));

    let wild = parse_quick_filter(&catalog, tid, "title:*acme*", &en);
    assert_eq!(
        wild.filter,
        Some(FilterExpr::Predicate(Predicate::TextContains {
            column: c_title,
            value: "acme".to_owned(),
            case_sensitive: false,
        }))
    );

    // Non-date column does NOT swallow `week` into `title:this`!
    let non_date = parse_quick_filter(&catalog, tid, "title:this week", &en);
    assert!(matches!(non_date.filter, Some(FilterExpr::And(ref v)) if v.len() == 2));

    // 6. Find Mode rejects invalid criteria instead of silently dropping from omit row!
    let mut bad_omit = BTreeMap::new();
    bad_omit.insert(c_status, "Offen".to_owned());
    bad_omit.insert(c_amt, "not_a_number".to_owned());
    let bad_find = engine.execute_find_form(
        &FindFormRequest {
            table_id: tid,
            rows: vec![FindFormRow {
                omit: true,
                criteria: bad_omit,
            }],
        },
        vec![],
        PaginationSpec::default(),
        &de,
        &QueryOptions::default(),
    );
    assert!(bad_find.is_err());

    // 7. FTS5 encoder preserves NFD combining marks & separates control chars in phrases!
    let nfd = skra_query::encode_fts_match("Mu\u{0308}ller", None);
    assert_eq!(nfd.as_deref(), Some("body:(\"Mu\u{0308}ller\"*)"));
    let ctrl_phrase = skra_query::encode_fts_match("\"hello\tworld\"", None);
    assert_eq!(ctrl_phrase.as_deref(), Some("body:(\"hello world\")"));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn wave2_redteam_regression_suite() -> TestResult {
    use skra_query::{ParseHint, compile_aggregate_query, compile_page_query};

    let tmp = TempDir::new()?;
    let db_dir = tmp.path().join("wave2_rt");
    let db = Database::create(&db_dir, &CreateConfig::new("Wave2RT"))?;

    let t_parent = TableId::new_v7();
    let t_child = TableId::new_v7();
    let c_title = ColumnId::new_v7();
    let c_ts = ColumnId::new_v7();
    let c_float = ColumnId::new_v7();
    let c_bool = ColumnId::new_v7();
    let c_amt = ColumnId::new_v7();
    let c_qty = ColumnId::new_v7();
    let c_due = ColumnId::new_v7();
    let c_status = ColumnId::new_v7();
    let c_tags = ColumnId::new_v7();

    let sel_cfg = TypeConfig {
        select_options: vec![
            SelectOption {
                id: "open".to_owned(),
                label: "Offen".to_owned(),
                color_token: None,
            },
            SelectOption {
                id: "closed".to_owned(),
                label: "Geschlossen".to_owned(),
                color_token: None,
            },
        ],
        ..TypeConfig::default()
    };

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_parent),
        api_name: ApiName::new("projects")?,
        display_name: DisplayName::new("Projects")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_title,
                "title",
                "Titel",
                FieldType::Text,
                TypeConfig::default(),
            )?,
            col_spec(c_ts, "ts", "TS", FieldType::DateTime, TypeConfig::default())?,
            col_spec(
                c_float,
                "score",
                "Score",
                FieldType::Float,
                TypeConfig::default(),
            )?,
            col_spec(
                c_bool,
                "active",
                "Active",
                FieldType::Boolean,
                TypeConfig::default(),
            )?,
            col_spec(
                c_amt,
                "amount",
                "Betrag",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 3,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_qty,
                "qty",
                "Menge",
                FieldType::Integer,
                TypeConfig::default(),
            )?,
            col_spec(
                c_due,
                "due",
                "Fällig",
                FieldType::Date,
                TypeConfig::default(),
            )?,
            col_spec(
                c_status,
                "status",
                "Status",
                FieldType::SingleSelect,
                sel_cfg.clone(),
            )?,
            col_spec(c_tags, "tags", "Tags", FieldType::MultiSelect, sel_cfg)?,
        ],
    })))?;

    let c_child_due = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(t_child),
        api_name: ApiName::new("milestones")?,
        display_name: DisplayName::new("Milestones")?,
        description: String::new(),
        columns: vec![col_spec(
            c_child_due,
            "due_on",
            "DueOn",
            FieldType::Date,
            TypeConfig::default(),
        )?],
    })))?;

    let rel_id = RelationId::new_v7();
    let c_fk = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: Some(rel_id),
        source_table_id: t_child,
        source_column_id: Some(c_fk),
        api_name: ApiName::new("project")?,
        display_name: DisplayName::new("Project")?,
        target_table_id: t_parent,
        kind: RelationKind::Reference1ToN,
        on_delete: OnDeletePolicy::Restrict,
        reverse_api_name: None,
        reverse_display_name: None,
    })))?;

    let c_min_due_rollup = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: t_parent,
        column: Box::new(col_spec(
            c_min_due_rollup,
            "earliest_due",
            "EarliestDue",
            FieldType::Rollup,
            TypeConfig {
                rollup: Some(RollupConfig {
                    relation_id: rel_id,
                    direction: RelationDirection::Reverse,
                    target_column_id: Some(c_child_due),
                    agg: RollupAgg::Min,
                    filter: None,
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;

    // 1. Insert rows: extreme i64::MAX / i64::MIN DateTime, 14 KB Text sort key, and Czech diacritics!
    let huge_text_a = format!("A_{}", "x".repeat(14_500));
    let huge_text_b = format!("B_{}", "y".repeat(14_500));
    let p1 = RecordId::new_v7();
    let p2 = RecordId::new_v7();
    let p3 = RecordId::new_v7();
    for (rid, title, ts, status) in [
        (p1, huge_text_a, i64::MAX, "open"),
        (p2, huge_text_b, i64::MIN, "closed"),
        (p3, "Antonín Dvořák Šťastný".to_owned(), 0, "open"),
    ] {
        let mut v = BTreeMap::new();
        v.insert(c_title, CellValue::Text(title));
        v.insert(c_ts, CellValue::DateTime(ts));
        v.insert(c_status, CellValue::SingleSelect(status.to_owned()));
        db.execute(Command::InsertRecord {
            table_id: t_parent,
            record_id: Some(rid),
            values: v,
        })?;
    }

    let mut m1 = BTreeMap::new();
    m1.insert(c_fk, CellValue::Relation(p3));
    m1.insert(c_child_due, CellValue::Date("2026-12-29".parse()?));
    db.execute(Command::InsertRecord {
        table_id: t_child,
        record_id: None,
        values: m1,
    })?;

    let engine = QueryEngine::new(&db);
    let catalog = engine.catalog_snapshot()?;
    let en = ctx_en()?;
    let de = ctx_de()?;

    // 1a. skra_week_bucket on i64::MAX / i64::MIN returns NULL (never "1970-W01")!
    let wb_agg = engine.query_aggregate(
        &AggregateSpec {
            table_id: t_parent,
            filter: None,
            group_by: vec![GroupByClause {
                column: ColumnRef::User(c_ts),
                date_bucket: Some(DateBucket::Week),
            }],
            aggregates: vec![AggregateClause {
                alias: "n".to_owned(),
                func: AggregateFunc::CountRows,
            }],
            sort: vec![],
            limit: None,
            include_deleted: false,
        },
        &de,
        &QueryOptions::default(),
    )?;
    let null_bucket = wb_agg
        .groups
        .iter()
        .find(|g| g.keys == vec![CellValue::Null])
        .ok_or("missing NULL bucket for extreme timestamps")?;
    assert_eq!(null_bucket.values["n"], AggregateValue::Count(2));
    let epoch_bucket = wb_agg
        .groups
        .iter()
        .find(|g| g.keys == vec![CellValue::Text("1970-W01".to_owned())])
        .ok_or("missing 1970-W01 bucket for ts=0")?;
    assert_eq!(epoch_bucket.values["n"], AggregateValue::Count(1));

    // 1b. format_week_bucket on year 0001 Sunday-start does not clamp 0000-12-31!
    assert_eq!(
        skra_query::sqlite_ext::format_week_bucket("0001-01-01".parse()?, true),
        "0001-W01"
    );
    assert_eq!(
        skra_query::sqlite_ext::format_week_bucket("0001-01-07".parse()?, true),
        "0001-W02"
    );

    // 2. Paginating across >14 KB text sort keys works forward & backward without cursor_too_large!
    let sort_title = vec![SortClause {
        column: ColumnRef::User(c_title),
        direction: SortDirection::Asc,
        nulls: NullsOrder::Last,
        case_insensitive: false,
    }];
    let page1 = engine.query_page(
        &QuerySpec {
            table_id: t_parent,
            sort: sort_title.clone(),
            pagination: PaginationSpec {
                limit: 1,
                cursor: None,
                direction: PageDirection::Forward,
            },
            ..QuerySpec::new(t_parent)
        },
        &en,
        &QueryOptions::default(),
    )?;
    assert_eq!(page1.rows.len(), 1);
    assert_eq!(page1.rows[0].record.id, p1);
    assert!(page1.has_next);
    assert!(!page1.has_prev);

    let page2 = engine.query_page(
        &QuerySpec {
            table_id: t_parent,
            sort: sort_title.clone(),
            pagination: PaginationSpec {
                limit: 1,
                cursor: page1.next_cursor.clone(),
                direction: PageDirection::Forward,
            },
            ..QuerySpec::new(t_parent)
        },
        &en,
        &QueryOptions::default(),
    )?;
    assert_eq!(page2.rows.len(), 1);
    assert_eq!(page2.rows[0].record.id, p3); // "Antonín..." sorts between "A_..." and "B_..."
    assert!(page2.has_prev);
    assert!(page2.has_next);

    let page3 = engine.query_page(
        &QuerySpec {
            table_id: t_parent,
            sort: sort_title.clone(),
            pagination: PaginationSpec {
                limit: 1,
                cursor: page2.next_cursor.clone(),
                direction: PageDirection::Forward,
            },
            ..QuerySpec::new(t_parent)
        },
        &en,
        &QueryOptions::default(),
    )?;
    assert_eq!(page3.rows.len(), 1);
    assert_eq!(page3.rows[0].record.id, p2);
    assert!(page3.has_prev);
    assert!(!page3.has_next);

    let back_to_2 = engine.query_page(
        &QuerySpec {
            table_id: t_parent,
            sort: sort_title,
            pagination: PaginationSpec {
                limit: 1,
                cursor: page3.prev_cursor.clone(),
                direction: PageDirection::Backward,
            },
            ..QuerySpec::new(t_parent)
        },
        &en,
        &QueryOptions::default(),
    )?;
    assert_eq!(back_to_2.rows[0].record.id, p3);
    assert!(back_to_2.has_prev);
    assert!(back_to_2.has_next);

    // 3. AggregateSpec::sort > MAX_SORT_CLAUSES and MultiSelectExact > MAX_IN_LIST_LEN rejected!
    let too_many_sorts = vec![
        AggregateSortClause {
            target: AggregateSortTarget::Aggregate("n".to_owned()),
            direction: SortDirection::Asc,
            nulls: NullsOrder::Last,
        };
        skra_query::MAX_SORT_CLAUSES + 1
    ];
    let agg_err = compile_aggregate_query(
        &catalog,
        &AggregateSpec {
            table_id: t_parent,
            filter: None,
            group_by: vec![],
            aggregates: vec![AggregateClause {
                alias: "n".to_owned(),
                func: AggregateFunc::CountRows,
            }],
            sort: too_many_sorts,
            limit: None,
            include_deleted: false,
        },
        &en,
    );
    assert!(matches!(
        agg_err,
        Err(QueryError::LimitExceeded {
            limit: "sort_clauses",
            ..
        })
    ));

    let exact_err = compile_page_query(
        &catalog,
        &QuerySpec {
            table_id: t_parent,
            filter: Some(FilterExpr::Predicate(Predicate::MultiSelectExact {
                column: c_tags,
                option_ids: vec!["open".to_owned(); skra_query::MAX_IN_LIST_LEN + 1],
            })),
            ..QuerySpec::new(t_parent)
        },
        &en,
    );
    assert!(matches!(
        exact_err,
        Err(QueryError::LimitExceeded {
            limit: "in_list_len",
            ..
        })
    ));

    // 4. Column-scoped FullTextMatch rejects Float/Boolean and folds Latin Extended-A (`Dvořák` == `dvorak`)!
    for bad_col in [c_float, c_bool] {
        let res = compile_page_query(
            &catalog,
            &QuerySpec {
                table_id: t_parent,
                filter: Some(FilterExpr::Predicate(Predicate::FullTextMatch {
                    query: "123".to_owned(),
                    columns: Some(vec![bad_col]),
                })),
                ..QuerySpec::new(t_parent)
            },
            &en,
        );
        assert!(matches!(res, Err(QueryError::IncompatiblePredicate { .. })));
    }
    let czech_page = engine.query_page(
        &QuerySpec {
            table_id: t_parent,
            filter: Some(FilterExpr::Predicate(Predicate::FullTextMatch {
                query: "dvorak stastny".to_owned(),
                columns: Some(vec![c_title]),
            })),
            ..QuerySpec::new(t_parent)
        },
        &en,
        &QueryOptions::default(),
    )?;
    assert_eq!(czech_page.rows.len(), 1);
    assert_eq!(czech_page.rows[0].record.id, p3);

    // 5. RelativeDate on Date Min Rollup works!
    let rollup_date_page = engine.query_page(
        &QuerySpec {
            table_id: t_parent,
            filter: Some(FilterExpr::Predicate(Predicate::RelativeDate {
                column: ColumnRef::User(c_min_due_rollup),
                range: RelativeDateSpec::Today,
            })),
            ..QuerySpec::new(t_parent)
        },
        &en,
        &QueryOptions::default(),
    )?;
    assert_eq!(rollup_date_page.rows.len(), 1);
    assert_eq!(rollup_date_page.rows[0].record.id, p3);

    // 6. Parser Wave-2 fixes:
    // 6a. `0.500` in DE is Decimal(0.500) (NOT 500!), and `0.125` on Integer is rejected!
    let p_de_half = parse_quick_filter(&catalog, t_parent, "betrag:0.500", &de);
    assert_eq!(p_de_half.hints, Vec::new());
    assert_eq!(
        p_de_half.filter,
        Some(FilterExpr::Predicate(Predicate::Compare {
            column: ColumnRef::User(c_amt),
            op: CmpOp::Eq,
            value: FilterValue::Decimal("0.500".parse()?),
        }))
    );
    let p_de_zero_int = parse_quick_filter(&catalog, t_parent, "menge:0.125", &de);
    assert!(p_de_zero_int.filter.is_none());
    assert_ne!(p_de_zero_int.hints.len(), 0);

    // 6b. Malformed trailing decimal separator (`1.`, `1,`, `1.200,`) and reversed numeric range (`50..10`) rejected!
    for bad_num in ["betrag:1.", "betrag:1,", "betrag:1.200,", "menge:50..10"] {
        let p = parse_quick_filter(&catalog, t_parent, bad_num, &de);
        assert!(p.filter.is_none(), "expected rejection for {bad_num}");
        assert!(!p.hints.is_empty(), "expected hint for {bad_num}");
    }

    // 6c. 17x NOT status:offen MUST NOT flip to positive status:offen!
    let deep_not = format!("{} status:offen", "NOT ".repeat(17));
    let p_not = parse_quick_filter(&catalog, t_parent, &deep_not, &de);
    assert!(p_not.filter.is_none(), "17x NOT leaked: {:?}", p_not.filter);
    assert!(
        p_not
            .hints
            .iter()
            .any(|h| matches!(h, ParseHint::NestingTooDeep { .. }))
    );

    // 6d. Nested alternating OR/AND parens exceeding compiler MAX_FILTER_DEPTH never produce 0-hint over-deep AST!
    let mut nested = "status:offen".to_owned();
    for _ in 0..9 {
        nested = format!("(status:offen OR (status:geschlossen AND {nested}))");
    }
    let p_nested = parse_quick_filter(&catalog, t_parent, &nested, &en);
    if p_nested.hints.is_empty()
        && let Some(ref f) = p_nested.filter
    {
        compile_page_query(
            &catalog,
            &QuerySpec {
                table_id: t_parent,
                filter: Some(f.clone()),
                ..QuerySpec::new(t_parent)
            },
            &en,
        )?;
    } else {
        assert!(
            p_nested
                .hints
                .iter()
                .any(|h| matches!(h, ParseHint::NestingTooDeep { .. }))
        );
    }

    // 6e. `due: next monday` does not swallow `next monday` into empty `due:`!
    let p_space_date = parse_quick_filter(&catalog, t_parent, "due: next monday", &en);
    assert_ne!(p_space_date.hints.len(), 0);

    // 6f. FindForm `!= Offen` (with space after operator) resolves cleanly!
    let mut ff_crit = BTreeMap::new();
    ff_crit.insert(c_status, "!= Offen".to_owned());
    let ff_page = engine.execute_find_form(
        &FindFormRequest {
            table_id: t_parent,
            rows: vec![FindFormRow {
                omit: false,
                criteria: ff_crit,
            }],
        },
        vec![],
        PaginationSpec::default(),
        &de,
        &QueryOptions::default(),
    )?;
    assert_eq!(ff_page.rows.len(), 1);
    assert_eq!(ff_page.rows[0].record.id, p2);

    // 6g. Unclosed `(`, dangling `NOT`, leading `OR` emit `UnexpectedToken`!
    for bad_syntax in [
        "(status:offen",
        "NOT",
        "OR status:offen",
        "status:offen AND",
    ] {
        let p = parse_quick_filter(&catalog, t_parent, bad_syntax, &en);
        assert!(
            p.hints
                .iter()
                .any(|h| matches!(h, ParseHint::UnexpectedToken { .. })),
            "expected UnexpectedToken for `{bad_syntax}`, got {:?}",
            p.hints
        );
    }

    // 7. Read-only QueryEngine on v1 bundle returns typed `IncompatiblePredicate` for FTS!
    drop(db);
    {
        let raw_conn = Connection::open(db_dir.join("data.sqlite"))?;
        raw_conn.execute_batch(
            "DROP TABLE _skra_fts;
             DROP TABLE _skra_fts_map;
             PRAGMA user_version = 1;",
        )?;
    }
    let ro_v1 = QueryEngine::open_readonly(&db_dir)?;
    let v1_search = ro_v1.search_global("Dvorak", 10, &QueryOptions::default());
    assert!(matches!(
        v1_search,
        Err(QueryError::IncompatiblePredicate { .. })
    ));
    let v1_page_fts = ro_v1.query_page(
        &QuerySpec {
            table_id: t_parent,
            filter: Some(FilterExpr::Predicate(Predicate::FullTextMatch {
                query: "Dvorak".to_owned(),
                columns: None,
            })),
            ..QuerySpec::new(t_parent)
        },
        &en,
        &QueryOptions::default(),
    );
    assert!(matches!(
        v1_page_fts,
        Err(QueryError::IncompatiblePredicate { .. })
    ));

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn m2b_materialized_and_volatile_formula_queries() -> TestResult {
    use skra_model::{FormulaConfig, FormulaResultType};

    let tmp = TempDir::new()?;
    let db = Database::create(tmp.path().join("m2b_query"), &CreateConfig::new("M2bQuery"))?;

    let tid = TableId::new_v7();
    let c_netto = ColumnId::new_v7();
    let c_due = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("invoices")?,
        display_name: DisplayName::new("Rechnungen")?,
        description: String::new(),
        columns: vec![
            col_spec(
                c_netto,
                "netto",
                "Netto",
                FieldType::Decimal,
                TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
            )?,
            col_spec(
                c_due,
                "due",
                "Fällig",
                FieldType::Date,
                TypeConfig::default(),
            )?,
        ],
    })))?;

    let c_gross = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(col_spec(
            c_gross,
            "gross",
            "Brutto",
            FieldType::Formula,
            TypeConfig {
                formula: Some(FormulaConfig {
                    source: "dec(row.netto).mul('1.19').round(2)".to_owned(),
                    result_type: FormulaResultType::Decimal,
                    decimal_scale: 2,
                    volatile: false,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;

    let c_days_left = ColumnId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(col_spec(
            c_days_left,
            "days_left",
            "Tage",
            FieldType::Formula,
            TypeConfig {
                formula: Some(FormulaConfig {
                    source: "dateDiffDays(row.due, today())".to_owned(),
                    result_type: FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false, // analyzer sets volatile = true!
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;

    let mut rids = Vec::new();
    for (netto, due) in [
        ("100.00", "2027-01-05"),
        ("50.00", "2026-12-30"),
        ("200.00", "2027-01-10"),
    ] {
        let mut v = BTreeMap::new();
        v.insert(c_netto, CellValue::Decimal(netto.parse()?));
        v.insert(c_due, CellValue::Date(due.parse()?));
        let rid = db
            .execute(Command::InsertRecord {
                table_id: tid,
                record_id: None,
                values: v,
            })?
            .record_id
            .ok_or("rid")?;
        rids.push(rid);
    }

    let engine = QueryEngine::new(&db);
    let catalog = engine.catalog_snapshot()?;
    let ctx_dec29 = ctx_de()?; // local_today = 2026-12-29

    // 1. Filter (via Quick-Filter DE), sort DESC, and paginate on materialized Decimal formula `gross`!
    let parsed = parse_quick_filter(&catalog, tid, "brutto:>100,00", &ctx_dec29);
    assert_eq!(parsed.hints, Vec::new());
    let page = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: parsed.filter,
            sort: vec![SortClause {
                column: ColumnRef::User(c_gross),
                direction: SortDirection::Desc,
                nulls: NullsOrder::Last,
                case_insensitive: false,
            }],
            ..QuerySpec::new(tid)
        },
        &ctx_dec29,
        &QueryOptions::default(),
    )?;
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.rows[0].record.id, rids[2]); // 238.00
    assert_eq!(page.rows[1].record.id, rids[0]); // 119.00
    // Volatile `days_left` computed on-demand for viewport rows using ctx_dec29 (2026-12-29)!
    assert_eq!(
        page.rows[0].record.values[&c_days_left],
        CellValue::Integer(12)
    );
    assert_eq!(
        page.rows[1].record.values[&c_days_left],
        CellValue::Integer(7)
    );

    // 2. Volatile formula responds dynamically to QueryContext::local_today EVEN when `due` is not projected!
    let ctx_jan01 = QueryContext::new(0, "2027-01-01".parse()?, 60, Locale::De);
    let projected_vol = engine.query_page(
        &QuerySpec {
            table_id: tid,
            columns: Some(vec![c_days_left]),
            sort: vec![SortClause {
                column: ColumnRef::User(c_gross),
                direction: SortDirection::Desc,
                nulls: NullsOrder::Last,
                case_insensitive: false,
            }],
            ..QuerySpec::new(tid)
        },
        &ctx_jan01,
        &QueryOptions::default(),
    )?;
    assert_eq!(
        projected_vol.rows[0].record.values[&c_days_left],
        CellValue::Integer(9)
    );

    // 3. Sorting or filtering by volatile formula in SQL returns typed `IncompatiblePredicate`!
    let bad_vol_sort = engine.query_page(
        &QuerySpec {
            table_id: tid,
            sort: vec![SortClause {
                column: ColumnRef::User(c_days_left),
                direction: SortDirection::Asc,
                nulls: NullsOrder::Last,
                case_insensitive: false,
            }],
            ..QuerySpec::new(tid)
        },
        &ctx_dec29,
        &QueryOptions::default(),
    );
    assert!(matches!(
        bad_vol_sort,
        Err(QueryError::IncompatiblePredicate { .. })
    ));

    // 4. Exact i128 SUM aggregation on materialized Decimal formula `gross`!
    let agg = engine.query_aggregate(
        &AggregateSpec {
            table_id: tid,
            filter: None,
            group_by: Vec::new(),
            aggregates: vec![AggregateClause {
                alias: "sum_gross".to_owned(),
                func: AggregateFunc::Sum(ColumnRef::User(c_gross)),
            }],
            sort: Vec::new(),
            limit: None,
            include_deleted: false,
        },
        &ctx_dec29,
        &QueryOptions::default(),
    )?;
    // 119.00 + 59.50 + 238.00 = 416.50
    assert_eq!(
        agg.groups[0].values["sum_gross"],
        AggregateValue::Decimal("416.50".parse()?)
    );

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn m2b_redteam_query_regressions_chained_volatile_date_filter_and_issues() -> TestResult {
    let tmp = TempDir::new()?;
    let db = Database::create(
        tmp.path().join("m2b_query_rt"),
        &CreateConfig::new("M2bQueryRT"),
    )?;

    let tid = TableId::new_v7();
    let c_due = ColumnId::new_v7();
    let c_due_plus_7 = ColumnId::new_v7();
    let c_vol_days = ColumnId::new_v7();
    let c_vol_overdue = ColumnId::new_v7();
    let c_vol_boom = ColumnId::new_v7();

    db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: Some(tid),
        api_name: ApiName::new("tasks")?,
        display_name: DisplayName::new("Tasks")?,
        description: String::new(),
        columns: vec![col_spec(
            c_due,
            "due",
            "Fällig",
            FieldType::Date,
            TypeConfig::default(),
        )?],
    })))?;

    // Materialized Date formula: due_plus_7 = dateAdd(row.due, 7)
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(col_spec(
            c_due_plus_7,
            "due_plus_7",
            "FälligPlus7",
            FieldType::Formula,
            TypeConfig {
                formula: Some(skra_model::FormulaConfig {
                    source: "row.due ? dateAdd(row.due, 7) : null".to_owned(),
                    result_type: skra_model::FormulaResultType::Date,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;

    // Chained volatile formulas: V1 = dateDiffDays(row.due, today()), V2 = row.days_left < 0!
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(col_spec(
            c_vol_days,
            "days_left",
            "Tage",
            FieldType::Formula,
            TypeConfig {
                formula: Some(skra_model::FormulaConfig {
                    source: "dateDiffDays(row.due, today())".to_owned(),
                    result_type: skra_model::FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(col_spec(
            c_vol_overdue,
            "is_overdue",
            "Überfällig",
            FieldType::Formula,
            TypeConfig {
                formula: Some(skra_model::FormulaConfig {
                    source: "row.days_left < 0".to_owned(),
                    result_type: skra_model::FormulaResultType::Boolean,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;

    // Volatile formula that throws at runtime (to test synthetic `include_cell_issues`).
    db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
        table_id: tid,
        column: Box::new(col_spec(
            c_vol_boom,
            "vol_boom",
            "Boom",
            FieldType::Formula,
            TypeConfig {
                formula: Some(skra_model::FormulaConfig {
                    source: "(() => { today(); throw new Error('volatile boom'); })()".to_owned(),
                    result_type: skra_model::FormulaResultType::Text,
                    decimal_scale: 0,
                    volatile: false,
                    dependencies: vec![],
                }),
                ..TypeConfig::default()
            },
        )?),
    })))?;

    let mut r1v = BTreeMap::new();
    r1v.insert(c_due, CellValue::Date("2026-12-22".parse()?)); // +7 = 2026-12-29 (today!), days_left = -7
    let r1 = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: r1v,
        })?
        .record_id
        .ok_or("r1")?;

    let mut r2v = BTreeMap::new();
    r2v.insert(c_due, CellValue::Date("2027-01-10".parse()?)); // +7 = 2027-01-17, days_left = +12
    let _r2 = db
        .execute(Command::InsertRecord {
            table_id: tid,
            record_id: None,
            values: r2v,
        })?
        .record_id
        .ok_or("r2")?;

    let engine = QueryEngine::new(&db);
    let ctx_de = QueryContext::new(
        1_798_502_400_000,
        IsoDate::new(2026, 12, 29)?,
        60,
        Locale::De,
    );
    let catalog = db.catalog()?;

    // [H4] Quick-Filter date criteria work on materialized `Date` formula (`due_plus_7:heute`)!
    let parsed_date = parse_quick_filter(&catalog, tid, "due_plus_7:heute", &ctx_de);
    assert_eq!(parsed_date.hints.len(), 0);
    let date_page = engine.query_page(
        &QuerySpec {
            table_id: tid,
            filter: parsed_date.filter,
            ..QuerySpec::new(tid)
        },
        &ctx_de,
        &QueryOptions::default(),
    )?;
    assert_eq!(date_page.rows.len(), 1);
    assert_eq!(date_page.rows[0].record.id, r1);

    // [M1] Volatile formula `!` / `*` shorthand returns ParseHint cleanly instead of compiling!
    let parsed_vol_empty = parse_quick_filter(&catalog, tid, "days_left:!", &ctx_de);
    assert!(parsed_vol_empty.filter.is_none());
    assert_ne!(parsed_vol_empty.hints.len(), 0);

    // [H2] Chained volatile formula `is_overdue` evaluates `days_left` upstream even when ONLY
    // `is_overdue` is projected!
    let chained_page = engine.query_page(
        &QuerySpec {
            table_id: tid,
            columns: Some(vec![c_vol_overdue]),
            sort: vec![SortClause {
                column: ColumnRef::User(c_due),
                direction: SortDirection::Asc,
                nulls: NullsOrder::Last,
                case_insensitive: false,
            }],
            ..QuerySpec::new(tid)
        },
        &ctx_de,
        &QueryOptions::default(),
    )?;
    assert_eq!(chained_page.rows.len(), 2);
    assert_eq!(
        chained_page.rows[0].record.values[&c_vol_overdue],
        CellValue::Boolean(true)
    );
    assert_eq!(
        chained_page.rows[1].record.values[&c_vol_overdue],
        CellValue::Boolean(false)
    );
    // Unprojected upstream volatile `days_left` was evaluated internally without polluting output!
    assert!(!chained_page.rows[0].record.values.contains_key(&c_vol_days));

    // [H5] Volatile formula runtime errors surface as synthetic `IssueKind::FormulaError` warnings
    // when `include_cell_issues: true`!
    let issue_page = engine.query_page(
        &QuerySpec {
            table_id: tid,
            columns: Some(vec![c_vol_boom]),
            include_cell_issues: true,
            ..QuerySpec::new(tid)
        },
        &ctx_de,
        &QueryOptions::default(),
    )?;
    assert_eq!(
        issue_page.rows[0].record.values[&c_vol_boom],
        CellValue::Null
    );
    assert!(issue_page.rows[0].issues.iter().any(|i| {
        i.column_id == c_vol_boom
            && i.issue_kind == IssueKind::FormulaError
            && i.severity == IssueSeverity::Warning
    }));

    Ok(())
}
