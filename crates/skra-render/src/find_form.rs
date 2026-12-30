//! FileMaker-style Find Mode ("Query by Form") compiler producing typed [`FilterExpr`] ASTs.
//!
//! Semantics:
//! - Within each [`FindFormRow`], non-empty field criteria are combined with `AND`.
//! - Across non-omit (`omit == false`) rows, row predicates are combined with `OR`.
//! - Each `omit == true` row is negated (`NOT`) and `AND`ed onto the overall query.
//! - Supports prefix operators (`>=`, `<=`, `!=`, `>`, `<`, `!`, `=`), range syntax
//!   (`10..50`, `2026-01-01..2026-12-31`), empty/non-empty (`=`, `!`, `*`), locale-aware
//!   exact `Decimal` parsing (`,` vs `.`), and EN/DE smart-date resolution via `skra-query`.

use std::collections::BTreeMap;

use skra_model::{
    CatalogSnapshot, ColumnDef, ColumnId, ColumnRef, FieldType, FilterExpr, FindFormRequest,
    FindFormRow, IsoDate, Locale, Predicate, QueryContext, SchemaVersion, TableDef,
};

use crate::error::RenderError;

/// Maximum accepted raw input byte length for a single Find Mode field criterion.
pub const MAX_QUERY_INPUT_BYTES: usize = skra_query::MAX_QUERY_INPUT_BYTES;

/// Compiles a [`FindFormRequest`] against `table` and its `columns` into a [`FilterExpr`]
/// using UTC+0 (`utc_offset_minutes = 0`, `now_utc_ms = today.to_utc_day_start_ms(0)`).
///
/// Callers with a non-zero local UTC offset should use [`compile_find_form_with_context`]
/// or [`compile_find_form_with_catalog`].
///
/// # Errors
/// Returns [`RenderError::TableNotFound`], [`RenderError::ColumnNotFound`], or
/// [`RenderError::FindFormParseError`] when the request targets a mismatched/archived table,
/// an unknown column, or an unparseable criterion.
pub fn compile_find_form(
    request: &FindFormRequest,
    table: &TableDef,
    columns: &[ColumnDef],
    locale: Locale,
    today: IsoDate,
) -> Result<Option<FilterExpr>, RenderError> {
    let ctx = QueryContext::new(today.to_utc_day_start_ms(0), today, 0, locale);
    compile_find_form_with_context(request, table, columns, &ctx)
}

/// Compiles a [`FindFormRequest`] against `table` and its `columns` using an explicit
/// [`QueryContext`] (honoring caller `utc_offset_minutes`, `today`, and `locale`).
///
/// # Errors
/// Returns [`RenderError::TableNotFound`], [`RenderError::ColumnNotFound`], or
/// [`RenderError::FindFormParseError`] when the request targets a mismatched/archived table,
/// an unknown column, or an unparseable criterion.
pub fn compile_find_form_with_context(
    request: &FindFormRequest,
    table: &TableDef,
    columns: &[ColumnDef],
    ctx: &QueryContext,
) -> Result<Option<FilterExpr>, RenderError> {
    if request.table_id != table.id || table.archived_at.is_some() {
        return Err(RenderError::TableNotFound(request.table_id));
    }

    let table_cols: Vec<ColumnDef> = columns
        .iter()
        .filter(|c| c.table_id == table.id && c.archived_at.is_none())
        .cloned()
        .collect();

    let catalog = CatalogSnapshot {
        schema_version: SchemaVersion(1),
        tables: vec![table.clone()],
        columns: table_cols,
        relations: Vec::new(),
        scripts: Vec::new(),
        views: Vec::new(),
        dashboards: Vec::new(),
        import_profiles: Vec::new(),
    };

    compile_find_form_with_catalog(request, &catalog, ctx)
}

/// Compiles a [`FindFormRequest`] against a full [`CatalogSnapshot`] and [`QueryContext`].
///
/// # Errors
/// Returns [`RenderError`] if the table/column is missing or any criterion cannot be parsed.
pub fn compile_find_form_with_catalog(
    request: &FindFormRequest,
    catalog: &CatalogSnapshot,
    ctx: &QueryContext,
) -> Result<Option<FilterExpr>, RenderError> {
    if !catalog
        .tables
        .iter()
        .any(|t| t.id == request.table_id && t.archived_at.is_none())
    {
        return Err(RenderError::TableNotFound(request.table_id));
    }

    let mut positive_rows: Vec<FilterExpr> = Vec::new();
    let mut omit_rows: Vec<FilterExpr> = Vec::new();

    for row in &request.rows {
        let mut and_terms: Vec<FilterExpr> = Vec::new();
        for (&col_id, raw_expr) in &row.criteria {
            let trimmed = raw_expr.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !catalog.columns.iter().any(|c| {
                c.table_id == request.table_id && c.id == col_id && c.archived_at.is_none()
            }) {
                return Err(RenderError::ColumnNotFound {
                    table_id: request.table_id,
                    column_id: col_id,
                });
            }
            let expr = compile_single_criterion(catalog, request.table_id, col_id, trimmed, ctx)?;
            and_terms.push(expr);
        }

        if and_terms.is_empty() {
            continue;
        }
        let row_expr = if and_terms.len() == 1 {
            and_terms.remove(0)
        } else {
            FilterExpr::And(and_terms)
        };
        if row.omit {
            omit_rows.push(FilterExpr::Not(Box::new(row_expr)));
        } else {
            positive_rows.push(row_expr);
        }
    }

    let mut parts: Vec<FilterExpr> = Vec::new();
    if !positive_rows.is_empty() {
        if positive_rows.len() == 1 {
            parts.push(positive_rows.remove(0));
        } else {
            parts.push(FilterExpr::Or(positive_rows));
        }
    }
    parts.extend(omit_rows);

    Ok(match parts.len() {
        0 => None,
        1 => Some(parts.remove(0)),
        _ => Some(FilterExpr::And(parts)),
    })
}

fn compile_single_criterion(
    catalog: &CatalogSnapshot,
    table_id: skra_model::TableId,
    column_id: ColumnId,
    trimmed: &str,
    ctx: &QueryContext,
) -> Result<FilterExpr, RenderError> {
    if trimmed.len() > MAX_QUERY_INPUT_BYTES {
        let preview: String = trimmed.chars().take(64).collect();
        return Err(RenderError::FindFormParseError {
            column_id,
            raw: preview,
            detail: format!("criterion exceeds maximum length of {MAX_QUERY_INPUT_BYTES} bytes"),
        });
    }

    // Validate column eligibility (rejecting volatile formulas and unsupported column types)
    // BEFORE short-circuiting standalone `=` / `!` / `*` shorthands.
    let col = catalog
        .columns
        .iter()
        .find(|c| c.table_id == table_id && c.id == column_id && c.archived_at.is_none())
        .ok_or(RenderError::ColumnNotFound {
            table_id,
            column_id,
        })?;
    validate_find_column_eligible(col, trimmed)?;

    // Iterative negation parity loop (`!expr`, `!!expr`, ...): prevents unbounded recursion
    // and guarantees at most one level of `FilterExpr::Not`.
    let mut negate = false;
    let mut cur = trimmed;
    while let Some(rest) = cur.strip_prefix('!') {
        if rest.starts_with('=') {
            // `!=expr` is passed directly as inequality operator.
            break;
        }
        let rest_trimmed = rest.trim();
        if rest_trimmed.is_empty() {
            // Standalone `!` means "field is empty".
            break;
        }
        negate = !negate;
        cur = rest_trimmed;
    }

    // FileMaker Find Mode standalone `=` or `!` means "field is empty"; `*` means "non-empty".
    let base_expr = if cur == "=" || cur == "!" {
        FilterExpr::Predicate(Predicate::IsEmpty {
            column: ColumnRef::User(column_id),
        })
    } else if cur == "*" {
        FilterExpr::Predicate(Predicate::IsNotEmpty {
            column: ColumnRef::User(column_id),
        })
    } else {
        let mut criteria = BTreeMap::new();
        criteria.insert(column_id, cur.to_owned());
        let single_req = FindFormRequest {
            table_id,
            rows: vec![FindFormRow {
                omit: false,
                criteria,
            }],
        };

        let (compiled, hints) = skra_query::compile_find_form(catalog, &single_req, ctx)?;
        if let Some(first_hint) = hints.first() {
            return Err(RenderError::FindFormParseError {
                column_id,
                raw: trimmed.to_owned(),
                detail: format!("{first_hint:?}"),
            });
        }
        compiled.ok_or_else(|| RenderError::FindFormParseError {
            column_id,
            raw: trimmed.to_owned(),
            detail: "criterion produced no filter predicate".to_owned(),
        })?
    };

    if negate {
        match base_expr {
            FilterExpr::Not(inner) => Ok(*inner),
            other => Ok(FilterExpr::Not(Box::new(other))),
        }
    } else {
        Ok(base_expr)
    }
}

fn validate_find_column_eligible(col: &ColumnDef, raw: &str) -> Result<(), RenderError> {
    let effective_ft = match col.field_type {
        FieldType::Formula => match col.type_config.formula.as_ref() {
            Some(fcfg) if !fcfg.volatile => fcfg.result_type.to_field_type(),
            _ => {
                return Err(RenderError::FindFormParseError {
                    column_id: col.id,
                    raw: raw.to_owned(),
                    detail: "volatile formula columns cannot be filtered in Find Mode".to_owned(),
                });
            }
        },
        other => other,
    };

    if !matches!(
        effective_ft,
        FieldType::Text
            | FieldType::Integer
            | FieldType::Decimal
            | FieldType::Float
            | FieldType::Boolean
            | FieldType::Date
            | FieldType::DateTime
            | FieldType::Duration
            | FieldType::SingleSelect
            | FieldType::MultiSelect
            | FieldType::Attachment
    ) {
        return Err(RenderError::FindFormParseError {
            column_id: col.id,
            raw: raw.to_owned(),
            detail: format!(
                "column type `{}` is not supported in Find Mode",
                effective_ft.as_tag()
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use skra_model::{
        ApiName, CmpOp, ColumnConstraints, Decimal, DisplayName, FieldType, FilterValue,
        RelativeDateSpec, SelectOption, TableId, TypeConfig,
    };

    use super::*;

    struct Fixture {
        table: TableDef,
        cols: Vec<ColumnDef>,
        c_status: ColumnId,
        c_amount: ColumnId,
        c_due: ColumnId,
        c_notes: ColumnId,
    }

    #[allow(clippy::too_many_lines)]
    fn fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
        let tid = TableId::new_v7();
        let c_status = ColumnId::new_v7();
        let c_amount = ColumnId::new_v7();
        let c_due = ColumnId::new_v7();
        let c_notes = ColumnId::new_v7();
        let table = TableDef {
            id: tid,
            physical_name: tid.physical_name(),
            api_name: ApiName::new("invoices")?,
            display_name: DisplayName::new("Invoices")?,
            description: String::new(),
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
            archived_at: None,
        };
        let cols = vec![
            ColumnDef {
                id: c_status,
                table_id: tid,
                physical_name: c_status.physical_name(),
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
                            id: "archived".to_owned(),
                            label: "Archived".to_owned(),
                            color_token: None,
                        },
                    ],
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 0,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
            ColumnDef {
                id: c_amount,
                table_id: tid,
                physical_name: c_amount.physical_name(),
                api_name: ApiName::new("amount")?,
                display_name: DisplayName::new("Amount")?,
                field_type: FieldType::Decimal,
                type_config: TypeConfig {
                    decimal_scale: 2,
                    ..TypeConfig::default()
                },
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 1,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
            ColumnDef {
                id: c_due,
                table_id: tid,
                physical_name: c_due.physical_name(),
                api_name: ApiName::new("due_date")?,
                display_name: DisplayName::new("Due Date")?,
                field_type: FieldType::Date,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 2,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
            ColumnDef {
                id: c_notes,
                table_id: tid,
                physical_name: c_notes.physical_name(),
                api_name: ApiName::new("notes")?,
                display_name: DisplayName::new("Notes")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 3,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            },
        ];
        Ok(Fixture {
            table,
            cols,
            c_status,
            c_amount,
            c_due,
            c_notes,
        })
    }

    #[test]
    fn compiles_multi_row_or_plus_omit_not_and_operators() -> Result<(), Box<dyn std::error::Error>>
    {
        let f = fixture()?;
        let today: IsoDate = "2026-12-30".parse()?;

        let mut row1 = BTreeMap::new();
        row1.insert(f.c_amount, ">=1.250,50".to_owned());
        row1.insert(f.c_due, "heute..+7t".to_owned());

        let mut row2 = BTreeMap::new();
        row2.insert(f.c_amount, "10,00..50,00".to_owned());
        row2.insert(f.c_notes, "=".to_owned());

        let mut omit_row = BTreeMap::new();
        omit_row.insert(f.c_status, "archived".to_owned());

        let req = FindFormRequest {
            table_id: f.table.id,
            rows: vec![
                FindFormRow {
                    omit: false,
                    criteria: row1,
                },
                FindFormRow {
                    omit: false,
                    criteria: row2,
                },
                FindFormRow {
                    omit: true,
                    criteria: omit_row,
                },
            ],
        };

        let compiled = compile_find_form(&req, &f.table, &f.cols, Locale::De, today)?;
        let Some(FilterExpr::And(top)) = compiled else {
            return Err("expected top-level And(Or(row1, row2), Not(omit))".into());
        };
        assert_eq!(top.len(), 2);
        assert!(matches!(top[0], FilterExpr::Or(ref branches) if branches.len() == 2));
        assert!(matches!(top[1], FilterExpr::Not(_)));

        // Verify German decimal parsed as exact 1250.50 and smart date resolved to 2026-12-30..2027-01-06.
        if let FilterExpr::Or(ref pos_rows) = top[0]
            && let FilterExpr::And(ref r1_terms) = pos_rows[0]
        {
            assert!(
                r1_terms.contains(&FilterExpr::Predicate(Predicate::Compare {
                    column: ColumnRef::User(f.c_amount),
                    op: CmpOp::Gte,
                    value: FilterValue::Decimal(Decimal::new(125_050, 2)?),
                }))
            );
            assert!(
                r1_terms.contains(&FilterExpr::Predicate(Predicate::RelativeDate {
                    column: ColumnRef::User(f.c_due),
                    range: RelativeDateSpec::DateRange {
                        start: "2026-12-30".parse()?,
                        end: "2027-01-06".parse()?,
                    },
                }))
            );
        } else {
            return Err("unexpected positive rows AST shape".into());
        }
        Ok(())
    }

    #[test]
    fn supports_negation_prefix_and_empty_nonempty_operators()
    -> Result<(), Box<dyn std::error::Error>> {
        let f = fixture()?;
        let today: IsoDate = "2026-12-30".parse()?;

        let mut criteria = BTreeMap::new();
        criteria.insert(f.c_status, "!archived".to_owned());
        criteria.insert(f.c_notes, "*".to_owned());
        let req = FindFormRequest {
            table_id: f.table.id,
            rows: vec![FindFormRow {
                omit: false,
                criteria,
            }],
        };
        let expr = compile_find_form(&req, &f.table, &f.cols, Locale::En, today)?;
        let Some(FilterExpr::And(terms)) = expr else {
            return Err("expected And of two criteria".into());
        };
        assert!(
            terms.contains(&FilterExpr::Not(Box::new(FilterExpr::Predicate(
                Predicate::SelectEq {
                    column: f.c_status,
                    option_id: "archived".to_owned(),
                }
            ))))
        );
        assert!(
            terms.contains(&FilterExpr::Predicate(Predicate::IsNotEmpty {
                column: ColumnRef::User(f.c_notes),
            }))
        );
        Ok(())
    }

    #[test]
    fn returns_parse_error_for_invalid_decimal_criterion() -> Result<(), Box<dyn std::error::Error>>
    {
        let f = fixture()?;
        let today: IsoDate = "2026-12-30".parse()?;
        let mut criteria = BTreeMap::new();
        criteria.insert(f.c_amount, ">not-a-number".to_owned());
        let req = FindFormRequest {
            table_id: f.table.id,
            rows: vec![FindFormRow {
                omit: false,
                criteria,
            }],
        };
        let err = compile_find_form(&req, &f.table, &f.cols, Locale::En, today);
        assert!(matches!(err, Err(RenderError::FindFormParseError { .. })));
        Ok(())
    }

    #[test]
    fn f017_rejects_huge_bang_chains_and_volatile_formula_shorthands()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut f = fixture()?;
        let c_volatile = ColumnId::new_v7();
        f.cols.push(ColumnDef {
            id: c_volatile,
            table_id: f.table.id,
            physical_name: c_volatile.physical_name(),
            api_name: ApiName::new("age_days")?,
            display_name: DisplayName::new("Age Days")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(skra_model::FormulaConfig {
                    source: "today()".to_owned(),
                    result_type: skra_model::FormulaResultType::Integer,
                    decimal_scale: 0,
                    volatile: true,
                    dependencies: Vec::new(),
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
            sort_order: 4,
            created_at: 0,
            updated_at: 0,
            archived_at: None,
        });
        let today: IsoDate = "2026-12-30".parse()?;

        // 50k `!` must NOT overflow the stack and must be rejected via MAX_QUERY_INPUT_BYTES.
        let mut huge = BTreeMap::new();
        huge.insert(f.c_status, format!("{}archived", "!".repeat(50_000)));
        let req_huge = FindFormRequest {
            table_id: f.table.id,
            rows: vec![FindFormRow {
                omit: false,
                criteria: huge,
            }],
        };
        assert!(matches!(
            compile_find_form(&req_huge, &f.table, &f.cols, Locale::En, today),
            Err(RenderError::FindFormParseError { .. })
        ));

        // 1001 `!` within size limit collapses cleanly via parity to a single Not(SelectEq).
        let mut odd_bangs = BTreeMap::new();
        odd_bangs.insert(f.c_status, format!("{}archived", "!".repeat(1_001)));
        let req_odd = FindFormRequest {
            table_id: f.table.id,
            rows: vec![FindFormRow {
                omit: false,
                criteria: odd_bangs,
            }],
        };
        let compiled_odd = compile_find_form(&req_odd, &f.table, &f.cols, Locale::En, today)?;
        assert_eq!(
            compiled_odd,
            Some(FilterExpr::Not(Box::new(FilterExpr::Predicate(
                Predicate::SelectEq {
                    column: f.c_status,
                    option_id: "archived".to_owned(),
                }
            ))))
        );

        // Volatile formula columns must be rejected even on `=`, `!`, `*`.
        for raw in ["=", "!", "*"] {
            let mut vol_crit = BTreeMap::new();
            vol_crit.insert(c_volatile, raw.to_owned());
            let req_vol = FindFormRequest {
                table_id: f.table.id,
                rows: vec![FindFormRow {
                    omit: false,
                    criteria: vol_crit,
                }],
            };
            assert!(
                matches!(
                    compile_find_form(&req_vol, &f.table, &f.cols, Locale::En, today),
                    Err(RenderError::FindFormParseError { .. })
                ),
                "volatile formula should reject shorthand `{raw}`"
            );
        }

        // `compile_find_form_with_context` honors non-zero utc_offset_minutes cleanly.
        let ctx_cet = QueryContext::new(today.to_utc_day_start_ms(60), today, 60, Locale::De);
        let mut due_crit = BTreeMap::new();
        due_crit.insert(f.c_due, "heute".to_owned());
        let req_due = FindFormRequest {
            table_id: f.table.id,
            rows: vec![FindFormRow {
                omit: false,
                criteria: due_crit,
            }],
        };
        let compiled_cet = compile_find_form_with_context(&req_due, &f.table, &f.cols, &ctx_cet)?;
        assert!(compiled_cet.is_some());
        Ok(())
    }
}
