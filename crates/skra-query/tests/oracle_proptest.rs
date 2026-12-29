//! Differential property-based oracle tests comparing a pure in-memory Rust reference
//! implementation against SQLite `QueryEngine` execution across random schemas, NULLs,
//! German umlauts, SQL metacharacters, filters (`AND`/`OR`/`NOT`), multi-column sorts,
//! forward & backward keyset pagination, rollups, and exact `i128` decimal aggregations.

use core::cmp::Ordering;
use std::collections::BTreeMap;

use proptest::prelude::*;
use skra_model::{
    AggregateClause, AggregateFunc, AggregateSpec, AggregateValue, ApiName, CellValue, CmpOp,
    ColumnConstraints, ColumnId, ColumnRef, ColumnSpec, Command, Decimal, DisplayName, FieldType,
    FilterExpr, FilterValue, GroupByClause, IsoDate, Locale, NullsOrder, OnDeletePolicy,
    OpaqueCursor, PageDirection, PaginationSpec, Predicate, QueryContext, QuerySpec, RecordId,
    RelationDirection, RelationId, RelationKind, RollupAgg, RollupConfig, SchemaOp, SelectOption,
    SortClause, SortDirection, SystemColumn, TableId, TypeConfig,
};
use skra_query::{QueryEngine, QueryOptions, cmp_unicode_nocase, div_round_half_to_even};
use skra_storage::{CreateConfig, Database};
use tempfile::TempDir;

#[derive(Clone, Debug)]
struct OracleRow {
    id: RecordId,
    text: Option<String>,
    int_val: Option<i64>,
    dec_val: Option<Decimal>,
    date_val: Option<IsoDate>,
    tags: Option<Vec<String>>,
}

#[derive(Clone, Debug)]
enum GenPred {
    IsNull(u8),
    IsEmpty(u8),
    TextContains { needle: String, cs: bool },
    IntCmp(CmpOp, i64),
    DecCmp(CmpOp, Decimal),
    DateCmp(CmpOp, IsoDate),
    TagsHasAny(Vec<String>),
    TagsHasAll(Vec<String>),
}

#[derive(Clone, Debug)]
enum GenExpr {
    Pred(GenPred),
    Not(Box<GenExpr>),
    And(Vec<GenExpr>),
    Or(Vec<GenExpr>),
}

#[derive(Clone, Copy, Debug)]
struct GenSort {
    col_idx: u8, // 0=text, 1=int, 2=dec, 3=date
    dir: SortDirection,
    nulls: NullsOrder,
    ci: bool,
}

fn arb_text() -> impl Strategy<Value = Option<String>> {
    prop_oneof![
        3 => Just(None),
        1 => Just(Some(String::new())),
        6 => prop::sample::select(vec![
            "Alpha".to_owned(),
            "alpha".to_owned(),
            "Ärger".to_owned(),
            "ärger".to_owned(),
            "Öl_100%".to_owned(),
            "öl_100%".to_owned(),
            "Übung\\x".to_owned(),
            "Straße".to_owned(),
            "O'Brien".to_owned(),
            "Beta".to_owned(),
        ]).prop_map(Some),
    ]
}

fn arb_decimal() -> impl Strategy<Value = Option<Decimal>> {
    prop_oneof![
        3 => Just(None),
        7 => (-50_000i64..=50_000i64).prop_map(|m| Decimal::new(i128::from(m), 2).ok()),
    ]
}

fn arb_date() -> impl Strategy<Value = Option<IsoDate>> {
    prop_oneof![
        3 => Just(None),
        7 => (19_000i32..20_800i32).prop_map(|d| IsoDate::from_days_since_epoch(d).ok()),
    ]
}

fn arb_tags() -> impl Strategy<Value = Option<Vec<String>>> {
    let tag = prop::sample::select(vec!["t1".to_owned(), "t2".to_owned(), "t3".to_owned()]);
    prop_oneof![
        3 => Just(None),
        7 => prop::collection::vec(tag, 0..=3).prop_map(|mut v| {
            v.sort();
            v.dedup();
            Some(v)
        }),
    ]
}

fn arb_cmp_op() -> impl Strategy<Value = CmpOp> {
    prop::sample::select(vec![
        CmpOp::Eq,
        CmpOp::Ne,
        CmpOp::Lt,
        CmpOp::Lte,
        CmpOp::Gt,
        CmpOp::Gte,
    ])
}

fn arb_pred() -> impl Strategy<Value = GenPred> {
    let needle = prop::sample::select(vec![
        "ärg".to_owned(),
        "ÄRG".to_owned(),
        "_100%".to_owned(),
        "\\x".to_owned(),
        "a".to_owned(),
        "o'b".to_owned(),
    ]);
    let tag = prop::sample::select(vec!["t1".to_owned(), "t2".to_owned(), "t3".to_owned()]);
    prop_oneof![
        (0u8..5).prop_map(GenPred::IsNull),
        (0u8..5).prop_map(GenPred::IsEmpty),
        (needle, any::<bool>()).prop_map(|(n, cs)| GenPred::TextContains { needle: n, cs }),
        (arb_cmp_op(), -20i64..=20i64).prop_map(|(op, n)| GenPred::IntCmp(op, n)),
        (arb_cmp_op(), -50_000i64..=50_000i64, 0u8..=4u8).prop_filter_map(
            "valid decimal",
            |(op, m, sc)| Decimal::new(i128::from(m), sc)
                .ok()
                .map(|d| GenPred::DecCmp(op, d))
        ),
        (arb_cmp_op(), 19_000i32..20_800i32).prop_filter_map("valid date", |(op, d)| {
            IsoDate::from_days_since_epoch(d)
                .ok()
                .map(|iso| GenPred::DateCmp(op, iso))
        }),
        prop::collection::vec(tag.clone(), 0..=3).prop_map(GenPred::TagsHasAny),
        prop::collection::vec(tag, 0..=3).prop_map(GenPred::TagsHasAll),
    ]
}

fn arb_expr() -> impl Strategy<Value = GenExpr> {
    arb_pred()
        .prop_map(GenExpr::Pred)
        .prop_recursive(3, 12, 3, |inner| {
            prop_oneof![
                inner.clone().prop_map(|e| GenExpr::Not(Box::new(e))),
                prop::collection::vec(inner.clone(), 1..=3).prop_map(GenExpr::And),
                prop::collection::vec(inner, 1..=3).prop_map(GenExpr::Or),
            ]
        })
}

fn arb_sort() -> impl Strategy<Value = Vec<GenSort>> {
    let single = (
        0u8..4,
        prop_oneof![Just(SortDirection::Asc), Just(SortDirection::Desc)],
        prop_oneof![Just(NullsOrder::First), Just(NullsOrder::Last)],
        any::<bool>(),
    )
        .prop_map(|(col_idx, dir, nulls, ci)| GenSort {
            col_idx,
            dir,
            nulls,
            ci: col_idx == 0 && ci,
        });
    prop::collection::vec(single, 0..=3).prop_map(|v| {
        // Avoid duplicate sort columns in one spec.
        let mut out: Vec<GenSort> = Vec::new();
        for s in v {
            if !out.iter().any(|x| x.col_idx == s.col_idx) {
                out.push(s);
            }
        }
        out
    })
}

struct ColIds {
    text: ColumnId,
    int: ColumnId,
    dec: ColumnId,
    date: ColumnId,
    tags: ColumnId,
}

fn to_filter_expr(expr: &GenExpr, cols: &ColIds) -> FilterExpr {
    match expr {
        GenExpr::Not(inner) => FilterExpr::Not(Box::new(to_filter_expr(inner, cols))),
        GenExpr::And(items) => {
            FilterExpr::And(items.iter().map(|i| to_filter_expr(i, cols)).collect())
        }
        GenExpr::Or(items) => {
            FilterExpr::Or(items.iter().map(|i| to_filter_expr(i, cols)).collect())
        }
        GenExpr::Pred(p) => FilterExpr::Predicate(match p {
            GenPred::IsNull(idx) => Predicate::IsNull {
                column: col_ref(*idx, cols),
            },
            GenPred::IsEmpty(idx) => Predicate::IsEmpty {
                column: col_ref(*idx, cols),
            },
            GenPred::TextContains { needle, cs } => Predicate::TextContains {
                column: cols.text,
                value: needle.clone(),
                case_sensitive: *cs,
            },
            GenPred::IntCmp(op, n) => Predicate::Compare {
                column: ColumnRef::User(cols.int),
                op: *op,
                value: FilterValue::Integer(*n),
            },
            GenPred::DecCmp(op, d) => Predicate::Compare {
                column: ColumnRef::User(cols.dec),
                op: *op,
                value: FilterValue::Decimal(*d),
            },
            GenPred::DateCmp(op, d) => Predicate::Compare {
                column: ColumnRef::User(cols.date),
                op: *op,
                value: FilterValue::Date(*d),
            },
            GenPred::TagsHasAny(ids) => Predicate::MultiSelectHasAny {
                column: cols.tags,
                option_ids: ids.clone(),
            },
            GenPred::TagsHasAll(ids) => Predicate::MultiSelectHasAll {
                column: cols.tags,
                option_ids: ids.clone(),
            },
        }),
    }
}

const fn col_ref(idx: u8, cols: &ColIds) -> ColumnRef {
    match idx {
        0 => ColumnRef::User(cols.text),
        1 => ColumnRef::User(cols.int),
        2 => ColumnRef::User(cols.dec),
        3 => ColumnRef::User(cols.date),
        _ => ColumnRef::User(cols.tags),
    }
}

fn eval_cmp<T: Ord>(lhs: &T, op: CmpOp, rhs: &T) -> bool {
    match op {
        CmpOp::Eq => lhs == rhs,
        CmpOp::Ne => lhs != rhs,
        CmpOp::Lt => lhs < rhs,
        CmpOp::Lte => lhs <= rhs,
        CmpOp::Gt => lhs > rhs,
        CmpOp::Gte => lhs >= rhs,
    }
}

fn eval_oracle_expr(expr: &GenExpr, row: &OracleRow) -> bool {
    match expr {
        GenExpr::Not(inner) => !eval_oracle_expr(inner, row),
        GenExpr::And(items) => items.iter().all(|i| eval_oracle_expr(i, row)),
        GenExpr::Or(items) => items.iter().any(|i| eval_oracle_expr(i, row)),
        GenExpr::Pred(p) => match p {
            GenPred::IsNull(0) => row.text.is_none(),
            GenPred::IsNull(1) | GenPred::IsEmpty(1) => row.int_val.is_none(),
            GenPred::IsNull(2) | GenPred::IsEmpty(2) => row.dec_val.is_none(),
            GenPred::IsNull(3) | GenPred::IsEmpty(3) => row.date_val.is_none(),
            GenPred::IsNull(_) => row.tags.is_none(),
            GenPred::IsEmpty(0) => row.text.as_deref().is_none_or(str::is_empty),
            GenPred::IsEmpty(_) => row.tags.as_ref().is_none_or(Vec::is_empty),
            GenPred::TextContains { needle, cs } => row.text.as_deref().is_some_and(|t| {
                if *cs {
                    t.contains(needle.as_str())
                } else {
                    t.to_lowercase().contains(&needle.to_lowercase())
                }
            }),
            GenPred::IntCmp(op, n) => row.int_val.is_some_and(|v| eval_cmp(&v, *op, n)),
            GenPred::DecCmp(op, d) => row.dec_val.is_some_and(|v| eval_cmp(&v, *op, d)),
            GenPred::DateCmp(op, d) => row.date_val.is_some_and(|v| eval_cmp(&v, *op, d)),
            GenPred::TagsHasAny(ids) => {
                !ids.is_empty()
                    && row
                        .tags
                        .as_ref()
                        .is_some_and(|t| t.iter().any(|x| ids.contains(x)))
            }
            GenPred::TagsHasAll(ids) => {
                if ids.is_empty() {
                    true
                } else {
                    row.tags
                        .as_ref()
                        .is_some_and(|t| ids.iter().all(|req| t.contains(req)))
                }
            }
        },
    }
}

fn cmp_opt<T>(
    a: Option<&T>,
    b: Option<&T>,
    dir: SortDirection,
    nulls: NullsOrder,
    cmp_val: impl Fn(&T, &T) -> Ordering,
) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => match nulls {
            NullsOrder::First => Ordering::Less,
            NullsOrder::Last => Ordering::Greater,
        },
        (Some(_), None) => match nulls {
            NullsOrder::First => Ordering::Greater,
            NullsOrder::Last => Ordering::Less,
        },
        (Some(x), Some(y)) => {
            let ord = cmp_val(x, y);
            match dir {
                SortDirection::Asc => ord,
                SortDirection::Desc => ord.reverse(),
            }
        }
    }
}

fn cmp_oracle_rows(a: &OracleRow, b: &OracleRow, sorts: &[GenSort]) -> Ordering {
    for s in sorts {
        let ord = match s.col_idx {
            0 => cmp_opt(a.text.as_ref(), b.text.as_ref(), s.dir, s.nulls, |x, y| {
                if s.ci {
                    cmp_unicode_nocase(x, y)
                } else {
                    x.cmp(y)
                }
            }),
            1 => cmp_opt(
                a.int_val.as_ref(),
                b.int_val.as_ref(),
                s.dir,
                s.nulls,
                Ord::cmp,
            ),
            2 => cmp_opt(
                a.dec_val.as_ref(),
                b.dec_val.as_ref(),
                s.dir,
                s.nulls,
                Ord::cmp,
            ),
            _ => cmp_opt(
                a.date_val.as_ref(),
                b.date_val.as_ref(),
                s.dir,
                s.nulls,
                Ord::cmp,
            ),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    let tie_dir = match sorts.first() {
        Some(first) if sorts.iter().all(|s| s.dir == first.dir) => first.dir,
        _ => SortDirection::Asc,
    };
    let id_ord = a.id.as_bytes().cmp(b.id.as_bytes());
    match tie_dir {
        SortDirection::Asc => id_ord,
        SortDirection::Desc => id_ord.reverse(),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn sqlite_query_engine_matches_rust_oracle_on_filter_sort_and_keyset_pagination(
        raw_rows in prop::collection::vec(
            (arb_text(), prop_oneof![3 => Just(None), 7 => (-20i64..=20i64).prop_map(Some)], arb_decimal(), arb_date(), arb_tags()),
            1..=18
        ),
        filter_expr in prop::option::of(arb_expr()),
        sorts in arb_sort(),
        page_size in 1u16..=6u16,
    ) {
        let tmp = TempDir::new().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let db = Database::create(tmp.path().join("oracle"), &CreateConfig::new("Oracle"))
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        let tid = TableId::new_v7();
        let cols = ColIds {
            text: ColumnId::new_v7(),
            int: ColumnId::new_v7(),
            dec: ColumnId::new_v7(),
            date: ColumnId::new_v7(),
            tags: ColumnId::new_v7(),
        };

        let tag_cfg = TypeConfig {
            select_options: ["t1", "t2", "t3"]
                .into_iter()
                .map(|id| SelectOption {
                    id: id.to_owned(),
                    label: id.to_owned(),
                    color_token: None,
                })
                .collect(),
            ..TypeConfig::default()
        };

        db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: Some(tid),
            api_name: ApiName::new("tbl").map_err(|e| TestCaseError::fail(e.to_string()))?,
            display_name: DisplayName::new("Tbl").map_err(|e| TestCaseError::fail(e.to_string()))?,
            description: String::new(),
            columns: vec![
                ColumnSpec {
                    column_id: Some(cols.text),
                    api_name: ApiName::new("text_col").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    display_name: DisplayName::new("Text").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    field_type: FieldType::Text,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(cols.int),
                    api_name: ApiName::new("int_col").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    display_name: DisplayName::new("Int").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    field_type: FieldType::Integer,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(cols.dec),
                    api_name: ApiName::new("dec_col").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    display_name: DisplayName::new("Dec").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    field_type: FieldType::Decimal,
                    type_config: TypeConfig { decimal_scale: 2, ..TypeConfig::default() },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(cols.date),
                    api_name: ApiName::new("date_col").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    display_name: DisplayName::new("Date").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    field_type: FieldType::Date,
                    type_config: TypeConfig::default(),
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
                ColumnSpec {
                    column_id: Some(cols.tags),
                    api_name: ApiName::new("tags_col").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    display_name: DisplayName::new("Tags").map_err(|e| TestCaseError::fail(e.to_string()))?,
                    field_type: FieldType::MultiSelect,
                    type_config: tag_cfg,
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                },
            ],
        }))).map_err(|e| TestCaseError::fail(e.to_string()))?;

        let mut oracle_rows = Vec::with_capacity(raw_rows.len());
        for (text, int_val, dec_val, date_val, tags) in raw_rows {
            let rid = RecordId::new_v7();
            let mut vals = BTreeMap::new();
            if let Some(ref s) = text {
                vals.insert(cols.text, CellValue::Text(s.clone()));
            }
            if let Some(n) = int_val {
                vals.insert(cols.int, CellValue::Integer(n));
            }
            if let Some(d) = dec_val {
                vals.insert(cols.dec, CellValue::Decimal(d));
            }
            if let Some(dt) = date_val {
                vals.insert(cols.date, CellValue::Date(dt));
            }
            if let Some(ref t) = tags {
                vals.insert(cols.tags, CellValue::MultiSelect(t.clone()));
            }
            db.execute(Command::InsertRecord {
                table_id: tid,
                record_id: Some(rid),
                values: vals,
            }).map_err(|e| TestCaseError::fail(e.to_string()))?;
            oracle_rows.push(OracleRow {
                id: rid,
                text,
                int_val,
                dec_val,
                date_val,
                tags,
            });
        }

        // Compute pure Rust reference result.
        let mut expected: Vec<OracleRow> = oracle_rows
            .into_iter()
            .filter(|r| filter_expr.as_ref().is_none_or(|e| eval_oracle_expr(e, r)))
            .collect();
        expected.sort_by(|a, b| cmp_oracle_rows(a, b, &sorts));
        let expected_ids: Vec<RecordId> = expected.iter().map(|r| r.id).collect();

        // Execute paginated forward walk through QueryEngine.
        let engine = QueryEngine::new(&db);
        let today = IsoDate::new(2026, 12, 29).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let ctx = QueryContext::new(0, today, 0, Locale::En);
        let opts = QueryOptions::default();
        let compiled_filter = filter_expr.as_ref().map(|e| to_filter_expr(e, &cols));
        let sort_clauses: Vec<SortClause> = sorts
            .iter()
            .map(|s| SortClause {
                column: col_ref(s.col_idx, &cols),
                direction: s.dir,
                nulls: s.nulls,
                case_insensitive: s.ci,
            })
            .collect();

        let mut fwd_ids: Vec<RecordId> = Vec::new();
        let mut cursor: Option<OpaqueCursor> = None;
        let mut last_cursor: Option<OpaqueCursor>;
        let mut last_page_ids: Vec<RecordId>;
        let mut guard_steps = 0usize;
        loop {
            guard_steps += 1;
            prop_assert!(guard_steps <= 30, "pagination loop did not terminate");
            let page = engine
                .query_page(
                    &QuerySpec {
                        table_id: tid,
                        filter: compiled_filter.clone(),
                        sort: sort_clauses.clone(),
                        pagination: PaginationSpec {
                            limit: page_size,
                            cursor: cursor.clone(),
                            direction: PageDirection::Forward,
                        },
                        ..QuerySpec::new(tid)
                    },
                    &ctx,
                    &opts,
                )
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            last_page_ids = page.rows.iter().map(|r| r.record.id).collect();
            fwd_ids.extend_from_slice(&last_page_ids);
            last_cursor = page.prev_cursor;
            if !page.has_next {
                break;
            }
            cursor = page.next_cursor;
        }
        prop_assert_eq!(&fwd_ids, &expected_ids);

        // Also verify backward pagination walk from the last page back to row 0!
        if expected_ids.len() > last_page_ids.len() {
            let mut back_chunks: Vec<Vec<RecordId>> = vec![last_page_ids];
            let mut bcur = last_cursor;
            let mut bsteps = 0usize;
            while let Some(c) = bcur {
                bsteps += 1;
                prop_assert!(bsteps <= 30, "backward pagination loop did not terminate");
                let p = engine
                    .query_page(
                        &QuerySpec {
                            table_id: tid,
                            filter: compiled_filter.clone(),
                            sort: sort_clauses.clone(),
                            pagination: PaginationSpec {
                                limit: page_size,
                                cursor: Some(c),
                                direction: PageDirection::Backward,
                            },
                            ..QuerySpec::new(tid)
                        },
                        &ctx,
                        &opts,
                    )
                    .map_err(|e| TestCaseError::fail(e.to_string()))?;
                if p.rows.is_empty() {
                    break;
                }
                back_chunks.push(p.rows.iter().map(|r| r.record.id).collect());
                if !p.has_prev {
                    break;
                }
                bcur = p.prev_cursor;
            }
            back_chunks.reverse();
            let back_ids: Vec<RecordId> = back_chunks.into_iter().flatten().collect();
            prop_assert_eq!(&back_ids, &expected_ids);
        }
    }

    #[test]
    fn grouped_decimal_aggregates_and_rollups_match_i128_oracle(
        groups in prop::collection::vec(
            prop::collection::vec(
                prop_oneof![2 => Just(None), 8 => (-1_000_000i64..=1_000_000i64).prop_map(Some)],
                0..=5
            ),
            1..=6
        )
    ) {
        let tmp = TempDir::new().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let db = Database::create(tmp.path().join("agg_oracle"), &CreateConfig::new("AggOracle"))
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        let t_parent = TableId::new_v7();
        let t_child = TableId::new_v7();
        let c_pname = ColumnId::new_v7();
        let c_camt = ColumnId::new_v7();

        db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: Some(t_parent),
            api_name: ApiName::new("parents").map_err(|e| TestCaseError::fail(e.to_string()))?,
            display_name: DisplayName::new("Parents").map_err(|e| TestCaseError::fail(e.to_string()))?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_pname),
                api_name: ApiName::new("name").map_err(|e| TestCaseError::fail(e.to_string()))?,
                display_name: DisplayName::new("Name").map_err(|e| TestCaseError::fail(e.to_string()))?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        }))).map_err(|e| TestCaseError::fail(e.to_string()))?;

        db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
            table_id: Some(t_child),
            api_name: ApiName::new("children").map_err(|e| TestCaseError::fail(e.to_string()))?,
            display_name: DisplayName::new("Children").map_err(|e| TestCaseError::fail(e.to_string()))?,
            description: String::new(),
            columns: vec![ColumnSpec {
                column_id: Some(c_camt),
                api_name: ApiName::new("amt").map_err(|e| TestCaseError::fail(e.to_string()))?,
                display_name: DisplayName::new("Amt").map_err(|e| TestCaseError::fail(e.to_string()))?,
                field_type: FieldType::Decimal,
                type_config: TypeConfig { decimal_scale: 2, ..TypeConfig::default() },
                constraints: ColumnConstraints::default(),
                default_value: None,
            }],
        }))).map_err(|e| TestCaseError::fail(e.to_string()))?;

        let rel_id = RelationId::new_v7();
        let c_fk = ColumnId::new_v7();
        db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
            relation_id: Some(rel_id),
            source_table_id: t_child,
            source_column_id: Some(c_fk),
            api_name: ApiName::new("parent").map_err(|e| TestCaseError::fail(e.to_string()))?,
            display_name: DisplayName::new("Parent").map_err(|e| TestCaseError::fail(e.to_string()))?,
            target_table_id: t_parent,
            kind: RelationKind::Reference1ToN,
            on_delete: OnDeletePolicy::Restrict,
            reverse_api_name: None,
            reverse_display_name: None,
        }))).map_err(|e| TestCaseError::fail(e.to_string()))?;

        let c_rsum = ColumnId::new_v7();
        let c_ravg = ColumnId::new_v7();
        for (cid, api, agg) in [
            (c_rsum, "rsum", RollupAgg::Sum),
            (c_ravg, "ravg", RollupAgg::Avg),
        ] {
            db.execute(Command::Schema(Box::new(SchemaOp::AddColumn {
                table_id: t_parent,
                column: Box::new(ColumnSpec {
                    column_id: Some(cid),
                    api_name: ApiName::new(api).map_err(|e| TestCaseError::fail(e.to_string()))?,
                    display_name: DisplayName::new(api).map_err(|e| TestCaseError::fail(e.to_string()))?,
                    field_type: FieldType::Rollup,
                    type_config: TypeConfig {
                        rollup: Some(RollupConfig {
                            relation_id: rel_id,
                            direction: RelationDirection::Reverse,
                            target_column_id: Some(c_camt),
                            agg,
                            filter: None,
                        }),
                        ..TypeConfig::default()
                    },
                    constraints: ColumnConstraints::default(),
                    default_value: None,
                }),
            }))).map_err(|e| TestCaseError::fail(e.to_string()))?;
        }

        let mut expected_by_parent: BTreeMap<RecordId, (Option<Decimal>, Option<Decimal>)> = BTreeMap::new();
        for (idx, children) in groups.iter().enumerate() {
            let pid = RecordId::new_v7();
            let mut pv = BTreeMap::new();
            pv.insert(c_pname, CellValue::Text(format!("P{idx}")));
            db.execute(Command::InsertRecord {
                table_id: t_parent,
                record_id: Some(pid),
                values: pv,
            }).map_err(|e| TestCaseError::fail(e.to_string()))?;

            let mut sum: i128 = 0;
            let mut cnt: i128 = 0;
            for opt_m in children {
                let mut cv = BTreeMap::new();
                cv.insert(c_fk, CellValue::Relation(pid));
                if let Some(m) = opt_m {
                    sum += i128::from(*m);
                    cnt += 1;
                    cv.insert(
                        c_camt,
                        CellValue::Decimal(
                            Decimal::new(i128::from(*m), 2)
                                .map_err(|e| TestCaseError::fail(e.to_string()))?,
                        ),
                    );
                }
                db.execute(Command::InsertRecord {
                    table_id: t_child,
                    record_id: None,
                    values: cv,
                }).map_err(|e| TestCaseError::fail(e.to_string()))?;
            }
            let exp_sum = if cnt == 0 {
                None
            } else {
                Some(Decimal::new(sum, 2).map_err(|e| TestCaseError::fail(e.to_string()))?)
            };
            let exp_avg = if cnt == 0 {
                None
            } else {
                Some(
                    Decimal::new(div_round_half_to_even(sum, cnt), 2)
                        .map_err(|e| TestCaseError::fail(e.to_string()))?,
                )
            };
            expected_by_parent.insert(pid, (exp_sum, exp_avg));
        }

        let engine = QueryEngine::new(&db);
        let today = IsoDate::new(2026, 12, 29).map_err(|e| TestCaseError::fail(e.to_string()))?;
        let ctx = QueryContext::new(0, today, 0, Locale::En);
        let opts = QueryOptions::default();

        // Check rollup values on every parent row.
        let page = engine
            .query_page(
                &QuerySpec {
                    table_id: t_parent,
                    sort: vec![SortClause {
                        column: ColumnRef::System(SystemColumn::Id),
                        direction: SortDirection::Asc,
                        nulls: NullsOrder::First,
                        case_insensitive: false,
                    }],
                    ..QuerySpec::new(t_parent)
                },
                &ctx,
                &opts,
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        for row in &page.rows {
            let Some((exp_sum, exp_avg)) = expected_by_parent.get(&row.record.id) else {
                return Err(TestCaseError::fail("missing expected parent"));
            };
            let got_sum = row.rollups.get(&c_rsum);
            let got_avg = row.rollups.get(&c_ravg);
            let exp_sum_val = exp_sum.map_or(AggregateValue::Null, AggregateValue::Decimal);
            let exp_avg_val = exp_avg.map_or(AggregateValue::Null, AggregateValue::Decimal);
            prop_assert_eq!(got_sum, Some(&exp_sum_val));
            prop_assert_eq!(got_avg, Some(&exp_avg_val));
        }

        // Also check AggregateSpec grouped by child.fk matches the exact same i128 sums!
        let agg = engine
            .query_aggregate(
                &AggregateSpec {
                    table_id: t_child,
                    filter: None,
                    group_by: vec![GroupByClause {
                        column: ColumnRef::User(c_fk),
                        date_bucket: None,
                    }],
                    aggregates: vec![
                        AggregateClause {
                            alias: "s".to_owned(),
                            func: AggregateFunc::Sum(ColumnRef::User(c_camt)),
                        },
                        AggregateClause {
                            alias: "a".to_owned(),
                            func: AggregateFunc::Avg(ColumnRef::User(c_camt)),
                        },
                    ],
                    sort: vec![],
                    include_deleted: false,
                    limit: None,
                },
                &ctx,
                &opts,
            )
            .map_err(|e| TestCaseError::fail(e.to_string()))?;

        for grp in &agg.groups {
            if let Some(CellValue::Relation(pid)) = grp.keys.first()
                && let Some((exp_sum, exp_avg)) = expected_by_parent.get(pid)
            {
                let exp_sum_val = exp_sum.map_or(AggregateValue::Null, AggregateValue::Decimal);
                let exp_avg_val = exp_avg.map_or(AggregateValue::Null, AggregateValue::Decimal);
                prop_assert_eq!(grp.values.get("s"), Some(&exp_sum_val));
                prop_assert_eq!(grp.values.get("a"), Some(&exp_avg_val));
            }
        }
    }
}
