//! Spec-accurate UTF-8 JavaScript lexer, expression balance guard, static dependency extractor,
//! lexical parameter shadow tracker, volatility detector, and soundness validator for Skra formulas.
//!
//! Guarantees that materialized formulas can only reference statically resolved columns and
//! 1-hop relations, rejecting dynamic `row[expr]` / `arguments` / opaque `row` leakage at save time.

use std::collections::HashSet;

use skra_model::{
    CatalogSnapshot, ColumnDef, FieldType, FormulaConfig, FormulaDep, FormulaResultType,
    MAX_DECIMAL_SCALE, RelationDef, RelationDirection, TableId,
};

use crate::error::{FormulaError, MAX_SCRIPT_SOURCE_BYTES};
use crate::lexer::{JsTok, ensure_balanced_expression, lex_js};
use crate::sandbox::QuickJsRuntime;

/// Result of analyzing and validating a candidate formula expression against a catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalyzedFormula {
    /// Fully populated [`FormulaConfig`] with resolved `volatile` flag and `dependencies`.
    pub config: FormulaConfig,
}

/// Analyzes `source` against `table_id` in `catalog`, validates strict JS syntax via QuickJS-ng,
/// resolves all `row.*` / `rel.*` dependencies, rejects unsound dynamic access, and detects
/// volatile calls (`today()`, `now()`, `Date`, `Math.random()`, `globalThis`, `ctx.localToday`,
/// or references to volatile local formulas).
///
/// # Errors
/// Returns [`FormulaError`] on empty/oversized source, invalid decimal scale, syntax error,
/// dynamic `row`/`rel`/`arguments` access, or unknown/archived/unsupported references.
pub fn analyze_formula(
    catalog: &CatalogSnapshot,
    table_id: TableId,
    source: &str,
    result_type: FormulaResultType,
    decimal_scale: u8,
) -> Result<AnalyzedFormula, FormulaError> {
    if source.trim().is_empty() {
        return Err(FormulaError::EmptySource);
    }
    if source.len() > MAX_SCRIPT_SOURCE_BYTES {
        return Err(FormulaError::SourceTooLarge {
            max_bytes: MAX_SCRIPT_SOURCE_BYTES,
        });
    }
    if result_type == FormulaResultType::Decimal && decimal_scale > MAX_DECIMAL_SCALE {
        return Err(FormulaError::Decimal(
            skra_model::DecimalError::ScaleOutOfRange(decimal_scale),
        ));
    }

    // 1. Lex source & verify single balanced expression BEFORE touching QuickJS.
    let tokens = lex_js(source)?;
    ensure_balanced_expression(source)?;

    // 2. Validate strict-mode JavaScript syntax via hardened QuickJS-ng (zero execution).
    let rt = QuickJsRuntime::new();
    rt.validate_formula_syntax(source)
        .map_err(|e| FormulaError::SyntaxError(e.to_string()))?;

    // 3. Extract all static dependencies and check soundness + volatility.
    let mut deps = Vec::new();
    let mut dep_set = HashSet::new();
    let mut volatile = false;

    let active_cols: Vec<&ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| c.table_id == table_id && c.archived_at.is_none())
        .collect();

    extract_from_tokens(
        catalog,
        table_id,
        &active_cols,
        &tokens,
        &mut deps,
        &mut dep_set,
        &mut volatile,
    )?;

    Ok(AnalyzedFormula {
        config: FormulaConfig {
            source: source.to_owned(),
            result_type,
            decimal_scale: if result_type == FormulaResultType::Decimal {
                decimal_scale
            } else {
                0
            },
            volatile,
            dependencies: deps,
        },
    })
}

// --- Dependency Extraction, Lexical Shadow Tracking & Soundness Validation ---

#[allow(clippy::too_many_lines)]
fn extract_from_tokens(
    catalog: &CatalogSnapshot,
    table_id: TableId,
    active_cols: &[&ColumnDef],
    tokens: &[JsTok],
    deps: &mut Vec<FormulaDep>,
    dep_set: &mut HashSet<FormulaDep>,
    volatile: &mut bool,
) -> Result<(), FormulaError> {
    let mut i = 0usize;
    let mut active_shadows: Vec<(usize, HashSet<String>)> = Vec::new();
    let mut destructured_row_indices: HashSet<usize> = HashSet::new();

    while i < tokens.len() {
        active_shadows.retain(|(end_idx, _)| i <= *end_idx);

        // Detect `function [name](params...) { ... }` parameter shadowing (`row`/`rel`).
        if let JsTok::Ident(kw) = &tokens[i]
            && kw == "function"
            && let Some((params, body_open)) = parse_function_header(tokens, i)
        {
            if let Some(body_close) = find_matching_brace(tokens, body_open)
                && !params.is_empty()
            {
                active_shadows.push((body_close, params));
            }
            i = body_open + 1;
            continue;
        }

        // Detect single-param arrow `row => ...` or `rel => ...`.
        if let JsTok::Ident(param) = &tokens[i]
            && matches!(param.as_str(), "row" | "rel")
            && tokens.get(i + 1) == Some(&JsTok::Arrow)
        {
            let body_start = i + 2;
            let body_end = find_arrow_body_end(tokens, body_start);
            let mut set = HashSet::new();
            set.insert(param.clone());
            active_shadows.push((body_end, set));
            i = body_start;
            continue;
        }

        // Detect parenthesized arrow `(a, row) => ...`.
        if tokens[i] == JsTok::LParen
            && let Some((params, arrow_idx)) = parse_paren_arrow_header(tokens, i)
        {
            let body_start = arrow_idx + 1;
            let body_end = find_arrow_body_end(tokens, body_start);
            if !params.is_empty() {
                active_shadows.push((body_end, params));
            }
            i = body_start;
            continue;
        }

        // Detect object destructuring `const|let|var { a, b: alias } = row` (when `row` is NOT shadowed).
        let row_shadowed = is_shadowed(&active_shadows, "row");
        if !row_shadowed
            && let JsTok::Ident(kw) = &tokens[i]
            && matches!(kw.as_str(), "const" | "let" | "var")
            && tokens.get(i + 1) == Some(&JsTok::LBrace)
            && let Some(close_idx) = find_matching_brace(tokens, i + 1)
            && tokens.get(close_idx + 1) == Some(&JsTok::Eq)
            && let Some(JsTok::Ident(rhs)) = tokens.get(close_idx + 2)
            && rhs == "row"
            && !matches!(
                tokens.get(close_idx + 3),
                Some(JsTok::Dot | JsTok::QuestionDot | JsTok::LBracket)
            )
        {
            let names = extract_destructured_keys(&tokens[i + 2..close_idx])?;
            for name in names {
                resolve_row_property(
                    catalog,
                    table_id,
                    active_cols,
                    &name,
                    None,
                    false,
                    deps,
                    dep_set,
                    volatile,
                )?;
            }
            destructured_row_indices.insert(close_idx + 2);
            i = close_idx + 3;
            continue;
        }

        let prev = if i > 0 { tokens.get(i - 1) } else { None };
        let next = tokens.get(i + 1);
        let is_prop_name = matches!(prev, Some(JsTok::Dot | JsTok::QuestionDot));
        let is_obj_key = matches!(prev, Some(JsTok::LBrace | JsTok::Comma))
            && matches!(next, Some(JsTok::Colon));

        if let JsTok::Ident(ident) = &tokens[i]
            && !is_prop_name
            && !is_obj_key
        {
            // Forbid `arguments` (cannot bypass static dependency tracking).
            if ident == "arguments" {
                return Err(FormulaError::DynamicAccessNotAllowed {
                    ident: "arguments",
                    detail: "`arguments` is not allowed in formulas".to_owned(),
                });
            }

            // Sound volatility detection (catches aliasing, bracket access, globalThis, etc.).
            if is_volatile_reference(ident, tokens, i) {
                *volatile = true;
            }

            // Root `row` access (unless shadowed by an inner callback parameter).
            if ident == "row" && !row_shadowed && !destructured_row_indices.contains(&i) {
                let (prop_name, after_prop) = parse_static_member_access(tokens, i, "row")?;
                let (second_hop, next_i) = if matches!(
                    tokens.get(after_prop),
                    Some(JsTok::Dot | JsTok::QuestionDot | JsTok::LBracket)
                ) {
                    let is_rel_col = active_cols
                        .iter()
                        .find(|c| c.api_name.as_str() == prop_name)
                        .is_some_and(|c| c.field_type == FieldType::Relation1ToN);
                    if is_rel_col {
                        let (remote_prop, after_remote) =
                            parse_static_member_access(tokens, after_prop - 1, "row")?;
                        (Some(remote_prop), after_remote)
                    } else {
                        (None, after_prop)
                    }
                } else {
                    (None, after_prop)
                };

                let is_rel_existence_check = second_hop.is_none()
                    && (matches!(prev, Some(JsTok::Other('!')))
                        || matches!(
                            tokens.get(after_prop),
                            None | Some(
                                JsTok::RParen
                                    | JsTok::Comma
                                    | JsTok::Colon
                                    | JsTok::Semi
                                    | JsTok::Other('?' | '&' | '|' | '~')
                            )
                        ));

                resolve_row_property(
                    catalog,
                    table_id,
                    active_cols,
                    &prop_name,
                    second_hop.as_deref(),
                    is_rel_existence_check,
                    deps,
                    dep_set,
                    volatile,
                )?;
                i = next_i;
                continue;
            }

            // Root `rel` access (`rel.items` or `rel["items"]`, unless shadowed).
            if ident == "rel" && !is_shadowed(&active_shadows, "rel") {
                let (rel_name, after_prop) = parse_static_member_access(tokens, i, "rel")?;
                resolve_rel_collection(catalog, table_id, active_cols, &rel_name, deps, dep_set)?;
                i = after_prop;
                continue;
            }
        }
        i += 1;
    }

    Ok(())
}

fn is_volatile_reference(ident: &str, tokens: &[JsTok], idx: usize) -> bool {
    match ident {
        // Any reference to `today`, `now`, `Date`, or global object escapes is conservatively volatile.
        "today" | "now" | "Date" | "globalThis" | "window" | "self" => true,
        // `Math` is deterministic ONLY for static `.ident` / `?.ident` where `ident != "random"`.
        "Math" => !matches!(
            (tokens.get(idx + 1), tokens.get(idx + 2)),
            (
                Some(JsTok::Dot | JsTok::QuestionDot),
                Some(JsTok::Ident(m))
            ) if m != "random"
        ),
        // `ctx` is deterministic ONLY for static `.locale` / `.utcOffsetMinutes`.
        "ctx" => !matches!(
            (tokens.get(idx + 1), tokens.get(idx + 2)),
            (
                Some(JsTok::Dot | JsTok::QuestionDot),
                Some(JsTok::Ident(m))
            ) if matches!(m.as_str(), "locale" | "utcOffsetMinutes")
        ),
        _ => false,
    }
}

fn is_shadowed(shadows: &[(usize, HashSet<String>)], name: &str) -> bool {
    shadows.iter().any(|(_, set)| set.contains(name))
}

fn parse_function_header(tokens: &[JsTok], fn_idx: usize) -> Option<(HashSet<String>, usize)> {
    let mut p = fn_idx + 1;
    if matches!(tokens.get(p), Some(JsTok::Ident(_))) {
        p += 1;
    }
    if tokens.get(p) != Some(&JsTok::LParen) {
        return None;
    }
    let close_paren = find_matching_paren(tokens, p)?;
    let body_open = close_paren + 1;
    if tokens.get(body_open) != Some(&JsTok::LBrace) {
        return None;
    }
    let params = extract_shadowed_params(&tokens[p + 1..close_paren]);
    Some((params, body_open))
}

fn parse_paren_arrow_header(tokens: &[JsTok], open_idx: usize) -> Option<(HashSet<String>, usize)> {
    let close_paren = find_matching_paren(tokens, open_idx)?;
    let arrow_idx = close_paren + 1;
    if tokens.get(arrow_idx) != Some(&JsTok::Arrow) {
        return None;
    }
    let params = extract_shadowed_params(&tokens[open_idx + 1..close_paren]);
    Some((params, arrow_idx))
}

fn extract_shadowed_params(inner: &[JsTok]) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut depth = 0usize;
    let mut expect_param = true;
    for tok in inner {
        if depth > 0 {
            match tok {
                JsTok::LParen | JsTok::LBracket | JsTok::LBrace => depth += 1,
                JsTok::RParen | JsTok::RBracket | JsTok::RBrace => depth -= 1,
                _ => {}
            }
            continue;
        }
        match tok {
            JsTok::Comma => expect_param = true,
            JsTok::Spread => {}
            JsTok::LParen | JsTok::LBracket | JsTok::LBrace => {
                depth += 1;
                expect_param = false;
            }
            JsTok::Ident(name) if expect_param => {
                if matches!(name.as_str(), "row" | "rel") {
                    out.insert(name.clone());
                }
                expect_param = false;
            }
            _ => expect_param = false,
        }
    }
    out
}

fn find_arrow_body_end(tokens: &[JsTok], body_start: usize) -> usize {
    if tokens.get(body_start) == Some(&JsTok::LBrace)
        && let Some(close) = find_matching_brace(tokens, body_start)
    {
        return close;
    }
    let mut depth = 0usize;
    let mut j = body_start;
    while j < tokens.len() {
        match tokens[j] {
            JsTok::LParen | JsTok::LBracket | JsTok::LBrace => depth += 1,
            JsTok::RParen | JsTok::RBracket | JsTok::RBrace => {
                if depth == 0 {
                    return j.saturating_sub(1);
                }
                depth -= 1;
            }
            JsTok::Comma | JsTok::Semi if depth == 0 => {
                return j.saturating_sub(1);
            }
            _ => {}
        }
        j += 1;
    }
    tokens.len().saturating_sub(1)
}

fn find_matching_paren(tokens: &[JsTok], open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, tok) in tokens[open_idx..].iter().enumerate() {
        match tok {
            JsTok::LParen => depth += 1,
            JsTok::RParen => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open_idx + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// Parses `.ident`, `?.ident`, `["lit"]`, or `?.["lit"]` starting right after `base_idx`.
fn parse_static_member_access(
    tokens: &[JsTok],
    base_idx: usize,
    root_label: &'static str,
) -> Result<(String, usize), FormulaError> {
    match tokens.get(base_idx + 1) {
        Some(JsTok::Dot) => match tokens.get(base_idx + 2) {
            Some(JsTok::Ident(name)) => Ok((name.clone(), base_idx + 3)),
            _ => Err(FormulaError::DynamicAccessNotAllowed {
                ident: root_label,
                detail: "expected static property name after `.`".to_owned(),
            }),
        },
        Some(JsTok::QuestionDot) => match tokens.get(base_idx + 2) {
            Some(JsTok::Ident(name)) => Ok((name.clone(), base_idx + 3)),
            Some(JsTok::LBracket) => match (tokens.get(base_idx + 3), tokens.get(base_idx + 4)) {
                (Some(JsTok::StringLit(name)), Some(JsTok::RBracket)) => {
                    Ok((name.clone(), base_idx + 5))
                }
                _ => Err(FormulaError::DynamicAccessNotAllowed {
                    ident: root_label,
                    detail: "bracket access must use a static string literal".to_owned(),
                }),
            },
            _ => Err(FormulaError::DynamicAccessNotAllowed {
                ident: root_label,
                detail: "expected static property name after `?.`".to_owned(),
            }),
        },
        Some(JsTok::LBracket) => match (tokens.get(base_idx + 2), tokens.get(base_idx + 3)) {
            (Some(JsTok::StringLit(name)), Some(JsTok::RBracket)) => {
                Ok((name.clone(), base_idx + 4))
            }
            _ => Err(FormulaError::DynamicAccessNotAllowed {
                ident: root_label,
                detail: "dynamic bracket access `row[expr]` is forbidden; use `row.field` or `row[\"field\"]`"
                    .to_owned(),
            }),
        },
        _ => Err(FormulaError::DynamicAccessNotAllowed {
            ident: root_label,
            detail: format!(
                "bare `{root_label}` reference cannot be passed, spread, or inspected dynamically"
            ),
        }),
    }
}

fn find_matching_brace(tokens: &[JsTok], open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, tok) in tokens[open_idx..].iter().enumerate() {
        match tok {
            JsTok::LBrace => depth += 1,
            JsTok::RBrace => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open_idx + offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_destructured_keys(inner: &[JsTok]) -> Result<Vec<String>, FormulaError> {
    let mut keys = Vec::new();
    let mut i = 0usize;
    let mut nested = 0usize;
    let mut expect_key = true;

    while i < inner.len() {
        let tok = &inner[i];
        if nested > 0 {
            match tok {
                JsTok::LBrace | JsTok::LBracket | JsTok::LParen => nested += 1,
                JsTok::RBrace | JsTok::RBracket | JsTok::RParen => nested -= 1,
                _ => {}
            }
            i += 1;
            continue;
        }
        match tok {
            JsTok::Spread => {
                return Err(FormulaError::DynamicAccessNotAllowed {
                    ident: "row",
                    detail: "rest spread `...rest` while destructuring `row` is not allowed"
                        .to_owned(),
                });
            }
            JsTok::LBracket if expect_key => {
                return Err(FormulaError::DynamicAccessNotAllowed {
                    ident: "row",
                    detail: "computed property keys while destructuring `row` are not allowed"
                        .to_owned(),
                });
            }
            JsTok::Comma => {
                expect_key = true;
            }
            JsTok::LBrace | JsTok::LBracket | JsTok::LParen => {
                nested += 1;
            }
            JsTok::Ident(name) if expect_key => {
                keys.push(name.clone());
                expect_key = false;
            }
            JsTok::StringLit(name) if expect_key => {
                keys.push(name.clone());
                expect_key = false;
            }
            _ => {}
        }
        i += 1;
    }
    Ok(keys)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn resolve_row_property(
    catalog: &CatalogSnapshot,
    table_id: TableId,
    active_cols: &[&ColumnDef],
    prop_name: &str,
    second_hop: Option<&str>,
    is_rel_existence_check: bool,
    deps: &mut Vec<FormulaDep>,
    dep_set: &mut HashSet<FormulaDep>,
    volatile: &mut bool,
) -> Result<(), FormulaError> {
    // Allow system fields (`_id`, `_created_at`, `_updated_at`) without column dependency edge.
    if matches!(prop_name, "_id" | "_created_at" | "_updated_at") {
        return Ok(());
    }

    let Some(col) = active_cols
        .iter()
        .find(|c| c.api_name.as_str() == prop_name)
    else {
        return Err(FormulaError::UnknownReference {
            name: prop_name.to_owned(),
            detail: format!("no active column `{prop_name}` on table {table_id}"),
        });
    };

    if col.field_type == FieldType::RelationManyToMany {
        return Err(FormulaError::UnsupportedReference {
            name: prop_name.to_owned(),
            detail: "access M:N relations via `rel.<api_name>` instead of `row.<api_name>`"
                .to_owned(),
        });
    }
    if col.field_type == FieldType::Rollup {
        return Err(FormulaError::UnsupportedReference {
            name: prop_name.to_owned(),
            detail: "Rollup columns cannot be referenced inside materialized formulas".to_owned(),
        });
    }

    // Propagate volatility whenever a formula references a volatile local formula!
    if col.field_type == FieldType::Formula
        && col.type_config.formula.as_ref().is_some_and(|f| f.volatile)
    {
        *volatile = true;
    }

    push_dep(FormulaDep::LocalColumn { column_id: col.id }, deps, dep_set);

    if col.field_type == FieldType::Relation1ToN {
        let rel_id =
            col.type_config
                .relation_id
                .ok_or_else(|| FormulaError::UnsupportedReference {
                    name: prop_name.to_owned(),
                    detail: "Relation1ToN column missing relation_id".to_owned(),
                })?;
        let rel = active_relation(catalog, rel_id)?;
        if second_hop.is_none() && is_rel_existence_check {
            // Pure truthiness / null-check (`row.parent ? ...`, `row.parent !== null`):
            // only depends on the local FK column, never on unrelated remote formulas!
            return Ok(());
        }
        let remote_col_id = if let Some(remote_prop) = second_hop {
            if matches!(remote_prop, "_id" | "_created_at" | "_updated_at") {
                None
            } else {
                let remote_col = catalog
                    .columns
                    .iter()
                    .find(|c| {
                        c.table_id == rel.target_table_id
                            && c.archived_at.is_none()
                            && c.api_name.as_str() == remote_prop
                    })
                    .ok_or_else(|| FormulaError::UnknownReference {
                        name: format!("{prop_name}.{remote_prop}"),
                        detail: format!(
                            "no active column `{remote_prop}` on target table {}",
                            rel.target_table_id
                        ),
                    })?;
                if matches!(
                    remote_col.field_type,
                    FieldType::Rollup | FieldType::RelationManyToMany
                ) {
                    return Err(FormulaError::UnsupportedReference {
                        name: format!("{prop_name}.{remote_prop}"),
                        detail: "cannot read Rollup or M:N across 1-hop formula relation"
                            .to_owned(),
                    });
                }
                if remote_col.field_type == FieldType::Formula
                    && remote_col
                        .type_config
                        .formula
                        .as_ref()
                        .is_some_and(|f| f.volatile)
                {
                    return Err(FormulaError::UnsupportedReference {
                        name: format!("{prop_name}.{remote_prop}"),
                        detail: "cannot reference a volatile formula across a 1-hop relation"
                            .to_owned(),
                    });
                }
                Some(remote_col.id)
            }
        } else {
            None
        };
        push_dep(
            FormulaDep::RelationColumn {
                relation_id: rel.id,
                direction: RelationDirection::Forward,
                remote_table_id: rel.target_table_id,
                remote_column_id: remote_col_id,
            },
            deps,
            dep_set,
        );
    }

    Ok(())
}

fn resolve_rel_collection(
    catalog: &CatalogSnapshot,
    table_id: TableId,
    active_cols: &[&ColumnDef],
    rel_name: &str,
    deps: &mut Vec<FormulaDep>,
    dep_set: &mut HashSet<FormulaDep>,
) -> Result<(), FormulaError> {
    if let Some(col) = active_cols.iter().find(|c| {
        c.api_name.as_str() == rel_name
            && matches!(
                c.field_type,
                FieldType::Relation1ToN | FieldType::RelationManyToMany
            )
    }) && let Some(rel_id) = col.type_config.relation_id
    {
        let rel = active_relation(catalog, rel_id)?;
        push_dep(
            FormulaDep::RelationColumn {
                relation_id: rel.id,
                direction: RelationDirection::Forward,
                remote_table_id: rel.target_table_id,
                remote_column_id: None,
            },
            deps,
            dep_set,
        );
        return Ok(());
    }

    if let Some(rel) = catalog.relations.iter().find(|r| {
        r.archived_at.is_none()
            && r.target_table_id == table_id
            && r.reverse_api_name
                .as_ref()
                .is_some_and(|n| n.as_str() == rel_name)
    }) {
        let remote_tbl_active = catalog
            .tables
            .iter()
            .any(|t| t.id == rel.source_table_id && t.archived_at.is_none());
        if !remote_tbl_active {
            return Err(FormulaError::InvalidRelation {
                relation_id: rel.id,
            });
        }
        push_dep(
            FormulaDep::RelationColumn {
                relation_id: rel.id,
                direction: RelationDirection::Reverse,
                remote_table_id: rel.source_table_id,
                remote_column_id: None,
            },
            deps,
            dep_set,
        );
        return Ok(());
    }

    Err(FormulaError::UnknownReference {
        name: format!("rel.{rel_name}"),
        detail: format!("no active relation `{rel_name}` available from table {table_id}"),
    })
}

fn active_relation(
    catalog: &CatalogSnapshot,
    relation_id: skra_model::RelationId,
) -> Result<&RelationDef, FormulaError> {
    let rel = catalog
        .relations
        .iter()
        .find(|r| r.id == relation_id && r.archived_at.is_none())
        .ok_or(FormulaError::InvalidRelation { relation_id })?;
    let target_active = catalog
        .tables
        .iter()
        .any(|t| t.id == rel.target_table_id && t.archived_at.is_none());
    if !target_active {
        return Err(FormulaError::InvalidRelation { relation_id });
    }
    Ok(rel)
}

fn push_dep(dep: FormulaDep, deps: &mut Vec<FormulaDep>, seen: &mut HashSet<FormulaDep>) {
    if seen.insert(dep.clone()) {
        deps.push(dep);
    }
}
