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
use crate::lexer::{JsTok, ensure_balanced_tokens, lex_js};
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
    ensure_balanced_tokens(&tokens)?;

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

    let empty_shadows = HashSet::new();
    extract_from_tokens(
        catalog,
        table_id,
        &active_cols,
        &tokens,
        &empty_shadows,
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

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn extract_from_tokens(
    catalog: &CatalogSnapshot,
    table_id: TableId,
    active_cols: &[&ColumnDef],
    tokens: &[JsTok],
    inherited_shadows: &HashSet<String>,
    deps: &mut Vec<FormulaDep>,
    dep_set: &mut HashSet<FormulaDep>,
    volatile: &mut bool,
) -> Result<(), FormulaError> {
    let mut i = 0usize;
    let mut active_shadows: Vec<(usize, HashSet<String>)> = Vec::new();
    let mut destructured_row_indices: HashSet<usize> = HashSet::new();

    while i < tokens.len() {
        active_shadows.retain(|(end_idx, _)| i <= *end_idx);

        // Detect `function [*] [name](params...) { ... }` parameter shadowing & default initializers.
        if let JsTok::Ident(kw) = &tokens[i]
            && kw == "function"
            && let Some((param_slice, body_open)) = parse_function_header(tokens, i)
        {
            let outer_shadows = current_shadow_set(inherited_shadows, &active_shadows);
            let extracted = extract_param_list(param_slice, &outer_shadows);
            for (expr_shadows, expr_slice) in extracted.initializers {
                extract_from_tokens(
                    catalog,
                    table_id,
                    active_cols,
                    expr_slice,
                    &expr_shadows,
                    deps,
                    dep_set,
                    volatile,
                )?;
            }
            if let Some(body_close) = find_matching_brace(tokens, body_open)
                && !extracted.shadowed.is_empty()
            {
                active_shadows.push((body_close, extracted.shadowed));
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

        // Detect parenthesized arrow `(a, row = expr) => ...` including default initializers.
        if tokens[i] == JsTok::LParen
            && let Some((param_slice, arrow_idx)) = parse_paren_arrow_header(tokens, i)
        {
            let outer_shadows = current_shadow_set(inherited_shadows, &active_shadows);
            let extracted = extract_param_list(param_slice, &outer_shadows);
            for (expr_shadows, expr_slice) in extracted.initializers {
                extract_from_tokens(
                    catalog,
                    table_id,
                    active_cols,
                    expr_slice,
                    &expr_shadows,
                    deps,
                    dep_set,
                    volatile,
                )?;
            }
            let body_start = arrow_idx + 1;
            let body_end = find_arrow_body_end(tokens, body_start);
            if !extracted.shadowed.is_empty() {
                active_shadows.push((body_end, extracted.shadowed));
            }
            i = body_start;
            continue;
        }

        // Detect object destructuring `const|let|var { a = expr, b: alias } = row` (when `row` is NOT shadowed).
        let row_shadowed = is_shadowed(inherited_shadows, &active_shadows, "row");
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
            let (names, init_exprs) = extract_destructured_keys(&tokens[i + 2..close_idx])?;
            let outer_shadows = current_shadow_set(inherited_shadows, &active_shadows);
            for expr_slice in init_exprs {
                extract_from_tokens(
                    catalog,
                    table_id,
                    active_cols,
                    expr_slice,
                    &outer_shadows,
                    deps,
                    dep_set,
                    volatile,
                )?;
            }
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
            if ident == "rel" && !is_shadowed(inherited_shadows, &active_shadows, "rel") {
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

fn is_shadowed(
    inherited: &HashSet<String>,
    local: &[(usize, HashSet<String>)],
    name: &str,
) -> bool {
    inherited.contains(name) || local.iter().any(|(_, set)| set.contains(name))
}

fn current_shadow_set(
    inherited: &HashSet<String>,
    local: &[(usize, HashSet<String>)],
) -> HashSet<String> {
    let mut set = inherited.clone();
    for (_, s) in local {
        set.extend(s.iter().cloned());
    }
    set
}

fn parse_function_header(tokens: &[JsTok], fn_idx: usize) -> Option<(&[JsTok], usize)> {
    let mut p = fn_idx + 1;
    if tokens.get(p) == Some(&JsTok::Other('*')) {
        p += 1;
    }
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
    Some((&tokens[p + 1..close_paren], body_open))
}

fn parse_paren_arrow_header(tokens: &[JsTok], open_idx: usize) -> Option<(&[JsTok], usize)> {
    let close_paren = find_matching_paren(tokens, open_idx)?;
    let arrow_idx = close_paren + 1;
    if tokens.get(arrow_idx) != Some(&JsTok::Arrow) {
        return None;
    }
    Some((&tokens[open_idx + 1..close_paren], arrow_idx))
}

fn split_top_level_commas(tokens: &[JsTok]) -> Vec<&[JsTok]> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            JsTok::LParen | JsTok::LBracket | JsTok::LBrace => depth += 1,
            JsTok::RParen | JsTok::RBracket | JsTok::RBrace => depth = depth.saturating_sub(1),
            JsTok::Comma if depth == 0 => {
                parts.push(&tokens[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= tokens.len() {
        parts.push(&tokens[start..]);
    }
    parts
}

fn split_top_level_eq(tokens: &[JsTok]) -> (&[JsTok], Option<&[JsTok]>) {
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            JsTok::LParen | JsTok::LBracket | JsTok::LBrace => depth += 1,
            JsTok::RParen | JsTok::RBracket | JsTok::RBrace => depth = depth.saturating_sub(1),
            JsTok::Eq if depth == 0 => {
                return (&tokens[..idx], Some(&tokens[idx + 1..]));
            }
            _ => {}
        }
    }
    (tokens, None)
}

fn find_matching_delim(
    tokens: &[JsTok],
    open_idx: usize,
    open: &JsTok,
    close: &JsTok,
) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, tok) in tokens[open_idx..].iter().enumerate() {
        if tok == open {
            depth += 1;
        } else if tok == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(open_idx + offset);
            }
        }
    }
    None
}

fn find_matching_paren(tokens: &[JsTok], open_idx: usize) -> Option<usize> {
    find_matching_delim(tokens, open_idx, &JsTok::LParen, &JsTok::RParen)
}

fn find_matching_brace(tokens: &[JsTok], open_idx: usize) -> Option<usize> {
    find_matching_delim(tokens, open_idx, &JsTok::LBrace, &JsTok::RBrace)
}

fn find_matching_bracket(tokens: &[JsTok], open_idx: usize) -> Option<usize> {
    find_matching_delim(tokens, open_idx, &JsTok::LBracket, &JsTok::RBracket)
}

fn record_shadow_ident(tok: &JsTok, bound_shadows: &mut HashSet<String>) {
    if let JsTok::Ident(name) = tok
        && matches!(name.as_str(), "row" | "rel")
    {
        bound_shadows.insert(name.clone());
    }
}

fn collect_sub_pattern<'a>(
    tokens: &'a [JsTok],
    bound_shadows: &mut HashSet<String>,
    expr_slices: &mut Vec<&'a [JsTok]>,
) {
    let (sub_pat, def_expr) = split_top_level_eq(tokens);
    collect_pattern_bindings_and_exprs(sub_pat, bound_shadows, expr_slices);
    if let Some(expr) = def_expr
        && !expr.is_empty()
    {
        expr_slices.push(expr);
    }
}

struct ExtractedParams<'a> {
    shadowed: HashSet<String>,
    initializers: Vec<(HashSet<String>, &'a [JsTok])>,
}

/// Extracts shadowed `row`/`rel` parameter bindings and every default-value initializer or
/// computed-key expression sub-slice from a function or arrow parameter list.
fn extract_param_list<'a>(
    inner: &'a [JsTok],
    outer_shadows: &HashSet<String>,
) -> ExtractedParams<'a> {
    let mut shadowed = HashSet::new();
    let mut running_shadows = outer_shadows.clone();
    let mut initializers = Vec::new();

    for raw_item in split_top_level_commas(inner) {
        let item = raw_item.strip_prefix(&[JsTok::Spread]).unwrap_or(raw_item);
        if item.is_empty() {
            continue;
        }
        let (pat, default_expr) = split_top_level_eq(item);
        let shadows_for_this_param = running_shadows.clone();
        let mut pat_bound = HashSet::new();
        let mut pat_exprs = Vec::new();
        collect_pattern_bindings_and_exprs(pat, &mut pat_bound, &mut pat_exprs);

        if let Some(expr) = default_expr
            && !expr.is_empty()
        {
            initializers.push((shadows_for_this_param.clone(), expr));
        }
        for expr in pat_exprs {
            if !expr.is_empty() {
                initializers.push((shadows_for_this_param.clone(), expr));
            }
        }
        for name in pat_bound {
            running_shadows.insert(name.clone());
            shadowed.insert(name);
        }
    }
    ExtractedParams {
        shadowed,
        initializers,
    }
}

fn find_top_level_colon(tokens: &[JsTok]) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            JsTok::LParen | JsTok::LBracket | JsTok::LBrace => depth += 1,
            JsTok::RParen | JsTok::RBracket | JsTok::RBrace => depth = depth.saturating_sub(1),
            JsTok::Colon if depth == 0 => return Some(idx),
            _ => {}
        }
    }
    None
}

fn collect_pattern_bindings_and_exprs<'a>(
    pat: &'a [JsTok],
    bound_shadows: &mut HashSet<String>,
    expr_slices: &mut Vec<&'a [JsTok]>,
) {
    match pat {
        [tok @ JsTok::Ident(_)] => record_shadow_ident(tok, bound_shadows),
        [JsTok::LBrace, rest @ .., JsTok::RBrace] => {
            for item in split_top_level_commas(rest) {
                if item.is_empty() {
                    continue;
                }
                if item[0] == JsTok::Spread {
                    collect_pattern_bindings_and_exprs(&item[1..], bound_shadows, expr_slices);
                } else if item[0] == JsTok::LBracket {
                    if let Some(close_b) = find_matching_bracket(item, 0) {
                        expr_slices.push(&item[1..close_b]);
                        if item.get(close_b + 1) == Some(&JsTok::Colon) {
                            collect_sub_pattern(&item[close_b + 2..], bound_shadows, expr_slices);
                        }
                    }
                } else {
                    match item.get(1) {
                        Some(JsTok::Colon) => {
                            collect_sub_pattern(&item[2..], bound_shadows, expr_slices);
                        }
                        Some(JsTok::Eq) => {
                            record_shadow_ident(&item[0], bound_shadows);
                            expr_slices.push(&item[2..]);
                        }
                        None => record_shadow_ident(&item[0], bound_shadows),
                        _ => {
                            if let Some(colon_idx) = find_top_level_colon(item) {
                                collect_sub_pattern(
                                    &item[colon_idx + 1..],
                                    bound_shadows,
                                    expr_slices,
                                );
                            }
                        }
                    }
                }
            }
        }
        [JsTok::LBracket, rest @ .., JsTok::RBracket] => {
            for raw_item in split_top_level_commas(rest) {
                let item = raw_item.strip_prefix(&[JsTok::Spread]).unwrap_or(raw_item);
                if !item.is_empty() {
                    collect_sub_pattern(item, bound_shadows, expr_slices);
                }
            }
        }
        _ => {}
    }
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

fn extract_destructured_keys(
    inner: &[JsTok],
) -> Result<(Vec<String>, Vec<&[JsTok]>), FormulaError> {
    let mut keys = Vec::new();
    let mut expr_slices = Vec::new();
    let mut ignored_shadows = HashSet::new();

    for item in split_top_level_commas(inner) {
        if item.is_empty() {
            continue;
        }
        match &item[0] {
            JsTok::Spread => {
                return Err(FormulaError::DynamicAccessNotAllowed {
                    ident: "row",
                    detail: "rest spread `...rest` while destructuring `row` is not allowed"
                        .to_owned(),
                });
            }
            JsTok::LBracket => {
                return Err(FormulaError::DynamicAccessNotAllowed {
                    ident: "row",
                    detail: "computed property keys while destructuring `row` are not allowed"
                        .to_owned(),
                });
            }
            JsTok::Ident(name) | JsTok::StringLit(name) => {
                keys.push(name.clone());
                match item.get(1) {
                    Some(JsTok::Eq) => {
                        if !item[2..].is_empty() {
                            expr_slices.push(&item[2..]);
                        }
                    }
                    Some(JsTok::Colon) => {
                        collect_sub_pattern(&item[2..], &mut ignored_shadows, &mut expr_slices);
                    }
                    _ => {}
                }
            }
            _ => {
                // Numeric or other literal property keys (e.g. `const { 0: x = today() } = row`):
                // extract any sub-pattern / default initializer for full soundness & volatility
                // scanning AND record the unknown key so `resolve_row_property` rejects it cleanly.
                if let Some(colon_idx) = find_top_level_colon(item) {
                    collect_sub_pattern(
                        &item[colon_idx + 1..],
                        &mut ignored_shadows,
                        &mut expr_slices,
                    );
                }
                keys.push("<numeric>".to_owned());
            }
        }
    }
    Ok((keys, expr_slices))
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
