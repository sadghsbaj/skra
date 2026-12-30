//! Cycle-safe topological `select_by` widget-link DAG solver (via iterative Kosaraju SCCs
//! and Kahn's algorithm) and global/`FilterControl` filter injector for
//! [`crate::dashboard::RenderEngine`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use skra_model::{
    CatalogSnapshot, CellValue, CmpOp, ColumnId, ColumnRef, DashboardDef, DashboardWidget,
    FieldType, FilterExpr, FilterValue, Predicate, Record, RecordId, RelationDirection, TableId,
    WidgetKind, WidgetLink,
};

use crate::dashboard::DashboardInteractionState;

/// Topologically orders deduplicated widgets by `select_by` links.
///
/// Uses iterative Kosaraju's Strongly Connected Components algorithm so ONLY edges within a
/// cyclic SCC (plus self-loops) are ignored, while valid downstream chains (e.g. `B -> C -> D`
/// attached to cycle `A <-> B`) are preserved in exact topological order.
#[allow(clippy::too_many_lines)]
pub(crate) fn resolve_link_dag(
    widgets: &[DashboardWidget],
    links: &[WidgetLink],
    warnings: &mut Vec<String>,
) -> (Vec<String>, Vec<WidgetLink>) {
    // Deduplicate widget IDs deterministically while preserving insertion order.
    let mut node_ids: Vec<String> = Vec::with_capacity(widgets.len());
    let mut id_to_idx: BTreeMap<String, usize> = BTreeMap::new();
    for w in widgets {
        if !id_to_idx.contains_key(&w.id) {
            let idx = node_ids.len();
            id_to_idx.insert(w.id.clone(), idx);
            node_ids.push(w.id.clone());
        }
    }
    let n = node_ids.len();
    let mut fwd_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut rev_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut candidate_links: Vec<WidgetLink> = Vec::new();

    for link in links {
        if link.source_widget_id == link.target_widget_id {
            warnings.push(format!(
                "self-referential select_by link on widget `{}` ignored",
                link.source_widget_id
            ));
            continue;
        }
        let (Some(&u), Some(&v)) = (
            id_to_idx.get(&link.source_widget_id),
            id_to_idx.get(&link.target_widget_id),
        ) else {
            warnings.push(format!(
                "select_by link `{}` -> `{}` references unknown widget; ignored",
                link.source_widget_id, link.target_widget_id
            ));
            continue;
        };
        fwd_adj[u].push(v);
        rev_adj[v].push(u);
        candidate_links.push(link.clone());
    }

    // Pass 1 (iterative DFS on forward graph) to compute post-order finishing sequence.
    let mut visited = vec![false; n];
    let mut finish_order = Vec::with_capacity(n);
    for start in 0..n {
        if visited[start] {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        visited[start] = true;
        while let Some((u, next_edge)) = stack.last_mut() {
            let u_idx = *u;
            if *next_edge < fwd_adj[u_idx].len() {
                let v = fwd_adj[u_idx][*next_edge];
                *next_edge += 1;
                if !visited[v] {
                    visited[v] = true;
                    stack.push((v, 0));
                }
            } else {
                finish_order.push(u_idx);
                stack.pop();
            }
        }
    }

    // Pass 2 (iterative DFS on reversed graph in reverse finish order) to assign SCC IDs.
    let mut scc_id: Vec<Option<usize>> = vec![None; n];
    let mut scc_members: Vec<Vec<usize>> = Vec::new();
    for &start in finish_order.iter().rev() {
        if scc_id[start].is_some() {
            continue;
        }
        let cid = scc_members.len();
        let mut comp = Vec::new();
        let mut stack = vec![start];
        scc_id[start] = Some(cid);
        while let Some(u) = stack.pop() {
            comp.push(u);
            for &v in &rev_adj[u] {
                if scc_id[v].is_none() {
                    scc_id[v] = Some(cid);
                    stack.push(v);
                }
            }
        }
        scc_members.push(comp);
    }

    // Identify cyclic SCCs (size > 1) and drop ONLY intra-SCC edges.
    let mut cyclic_sccs = BTreeSet::new();
    let mut cyclic_names = Vec::new();
    for (cid, comp) in scc_members.iter().enumerate() {
        if comp.len() > 1 {
            cyclic_sccs.insert(cid);
            for &idx in comp {
                cyclic_names.push(node_ids[idx].clone());
            }
        }
    }
    if !cyclic_names.is_empty() {
        cyclic_names.sort();
        warnings.push(format!(
            "cycle detected in select_by widget links involving [{}]; cyclic links ignored",
            cyclic_names.join(", ")
        ));
    }

    let mut valid_links = Vec::with_capacity(candidate_links.len());
    let mut dag_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];

    for link in candidate_links {
        let Some(&u) = id_to_idx.get(&link.source_widget_id) else {
            continue;
        };
        let Some(&v) = id_to_idx.get(&link.target_widget_id) else {
            continue;
        };
        let same_cyclic_scc = scc_id[u]
            .zip(scc_id[v])
            .is_some_and(|(su, sv)| su == sv && cyclic_sccs.contains(&su));
        if same_cyclic_scc {
            continue;
        }
        dag_adj[u].push(v);
        in_degree[v] += 1;
        valid_links.push(link);
    }

    // Kahn's topological sort over the guaranteed-acyclic remaining DAG (deterministic order).
    let mut ready: BTreeSet<String> = BTreeSet::new();
    for (idx, &deg) in in_degree.iter().enumerate() {
        if deg == 0 {
            ready.insert(node_ids[idx].clone());
        }
    }

    let mut order = Vec::with_capacity(n);
    let mut queue = VecDeque::new();
    while let Some(id) = ready.pop_first() {
        queue.push_back(id);
        while let Some(u_id) = queue.pop_front() {
            let Some(&u) = id_to_idx.get(&u_id) else {
                continue;
            };
            order.push(u_id);
            for &v in &dag_adj[u] {
                in_degree[v] = in_degree[v].saturating_sub(1);
                if in_degree[v] == 0 {
                    ready.insert(node_ids[v].clone());
                }
            }
            if let Some(next) = ready.pop_first() {
                queue.push_back(next);
            }
        }
    }

    // Defensive fallback (should never be needed since all cyclic SCC edges were removed).
    if order.len() < n {
        let placed: BTreeSet<&str> = order.iter().map(String::as_str).collect();
        let remaining: Vec<String> = node_ids
            .iter()
            .filter(|id| !placed.contains(id.as_str()))
            .cloned()
            .collect();
        order.extend(remaining);
    }

    (order, valid_links)
}

/// Resolves the effective active filter values for a `FilterControl` widget from
/// [`DashboardInteractionState`].
///
/// - An empty `Vec` in `state.multi_filter_values` is treated as absent, falling back to
///   `state.global_filter_values`.
/// - When `multi_select == false`, returns at most 1 value (preferring `global_filter_values`,
///   falling back to the first element of a non-empty `multi_filter_values` entry).
/// - When `multi_select == true`, prefers a non-empty `multi_filter_values` entry, falling back
///   to `global_filter_values`.
#[must_use]
pub(crate) fn resolve_filter_control_values(
    widget_id: &str,
    multi_select: bool,
    state: &DashboardInteractionState,
) -> Vec<FilterValue> {
    let non_empty_multi = state
        .multi_filter_values
        .get(widget_id)
        .filter(|vals| !vals.is_empty());
    let single = state.global_filter_values.get(widget_id);

    if multi_select {
        if let Some(vals) = non_empty_multi {
            vals.clone()
        } else if let Some(val) = single {
            vec![val.clone()]
        } else {
            Vec::new()
        }
    } else if let Some(val) = single {
        vec![val.clone()]
    } else if let Some(first) = non_empty_multi.and_then(|vals| vals.first()) {
        vec![first.clone()]
    } else {
        Vec::new()
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn build_widget_injected_filter(
    catalog: &CatalogSnapshot,
    dashboard: &DashboardDef,
    unique_widgets: &[DashboardWidget],
    widget: &DashboardWidget,
    active_links: &[WidgetLink],
    state: &DashboardInteractionState,
    rendered_records: &BTreeMap<String, Vec<Record>>,
    warnings: &mut Vec<String>,
) -> Option<FilterExpr> {
    let target_table_id = widget_table_id(&widget.kind)?;
    let mut terms: Vec<FilterExpr> = Vec::new();

    // 1. Apply matching global dashboard filters (supporting single or multi-value entries).
    for gf in &dashboard.config.global_filters {
        if gf.target_table_id != target_table_id {
            continue;
        }
        if let Some(multi) = state.multi_filter_values.get(&gf.id)
            && !multi.is_empty()
        {
            if let Some(expr) = build_column_filter_for_values(
                catalog,
                target_table_id,
                gf.column_id,
                multi,
                warnings,
            ) {
                terms.push(expr);
            }
            continue;
        }
        let active_val = state
            .global_filter_values
            .get(&gf.id)
            .or(gf.default_value.as_ref());
        if let Some(fv) = active_val
            && let Some(expr) = build_column_filter_for_values(
                catalog,
                target_table_id,
                gf.column_id,
                std::slice::from_ref(fv),
                warnings,
            )
        {
            terms.push(expr);
        }
    }

    // 2. Apply matching deduplicated `FilterControl` widgets on the same dashboard.
    for fc_widget in unique_widgets {
        let WidgetKind::FilterControl {
            target_table_id: fc_table,
            column_id: fc_col,
            multi_select,
            ..
        } = &fc_widget.kind
        else {
            continue;
        };
        if *fc_table != target_table_id {
            continue;
        }

        let active_vals = resolve_filter_control_values(&fc_widget.id, *multi_select, state);

        if !active_vals.is_empty()
            && let Some(expr) = build_column_filter_for_values(
                catalog,
                target_table_id,
                *fc_col,
                &active_vals,
                warnings,
            )
        {
            terms.push(expr);
        }
    }

    // 3. Apply incoming `select_by` widget links.
    for link in active_links {
        if link.target_widget_id != widget.id {
            continue;
        }
        if let Some(sel_records) = state.selected_records.get(&link.source_widget_id)
            && !sel_records.is_empty()
        {
            if let Some(src_col_id) = link.source_value_column {
                let mut extracted = Vec::new();
                if let Some(recs) = rendered_records.get(&link.source_widget_id) {
                    for rec in recs {
                        if sel_records.contains(&rec.id)
                            && let Some(cell) = rec.values.get(&src_col_id)
                            && let Some(fv) = cell_to_filter_value(cell)
                        {
                            extracted.push(fv);
                        }
                    }
                }
                if extracted.is_empty() {
                    // Fail closed: non-empty upstream selection with 0 extracted values
                    // (NULL, stale ID, or off-page selection) must never leak unfiltered rows.
                    terms.push(FilterExpr::Or(Vec::new()));
                } else if let Some(expr) = build_column_filter_for_values(
                    catalog,
                    target_table_id,
                    link.target_filter_column,
                    &extracted,
                    warnings,
                ) {
                    terms.push(expr);
                }
            } else if let Some(expr) = build_record_id_link_filter(
                catalog,
                target_table_id,
                link.target_filter_column,
                sel_records,
            ) {
                terms.push(expr);
            } else {
                warnings.push(format!(
                    "select_by link `{}` -> `{}` target column {} is not a relation column",
                    link.source_widget_id, link.target_widget_id, link.target_filter_column
                ));
            }
        }

        if let Some(sel_cats) = state.selected_categories.get(&link.source_widget_id)
            && !sel_cats.is_empty()
            && let Some(expr) = build_column_filter_for_values(
                catalog,
                target_table_id,
                link.target_filter_column,
                sel_cats,
                warnings,
            )
        {
            terms.push(expr);
        }
    }

    match terms.len() {
        0 => None,
        1 => Some(terms.remove(0)),
        _ => Some(FilterExpr::And(terms)),
    }
}

fn build_record_id_link_filter(
    catalog: &CatalogSnapshot,
    target_table_id: TableId,
    target_col_id: ColumnId,
    target_ids: &[RecordId],
) -> Option<FilterExpr> {
    let col = catalog.columns.iter().find(|c| {
        c.table_id == target_table_id && c.id == target_col_id && c.archived_at.is_none()
    })?;

    if matches!(
        col.field_type,
        FieldType::Relation1ToN | FieldType::RelationManyToMany
    ) {
        let rel_id = col.type_config.relation_id.or_else(|| {
            catalog
                .relations
                .iter()
                .find(|r| r.source_column_id == target_col_id && r.archived_at.is_none())
                .map(|r| r.id)
        })?;
        return Some(FilterExpr::Predicate(Predicate::RelationIn {
            relation_id: rel_id,
            direction: RelationDirection::Forward,
            target_ids: target_ids.to_vec(),
        }));
    }

    if col.field_type == FieldType::Text {
        let vals = target_ids.iter().map(ToString::to_string).collect();
        return Some(FilterExpr::Predicate(Predicate::TextIn {
            column: target_col_id,
            values: vals,
            case_sensitive: false,
        }));
    }
    None
}

#[allow(clippy::too_many_lines)]
fn build_column_filter_for_values(
    catalog: &CatalogSnapshot,
    table_id: TableId,
    column_id: ColumnId,
    values: &[FilterValue],
    warnings: &mut Vec<String>,
) -> Option<FilterExpr> {
    if values.is_empty() {
        return None;
    }
    let col = catalog
        .columns
        .iter()
        .find(|c| c.table_id == table_id && c.id == column_id && c.archived_at.is_none())?;

    let effective_ft = match col.field_type {
        FieldType::Formula => match col.type_config.formula.as_ref() {
            Some(fcfg) if !fcfg.volatile => fcfg.result_type.to_field_type(),
            _ => {
                warnings.push(format!(
                    "filter on volatile formula column {column_id} skipped"
                ));
                return None;
            }
        },
        other => other,
    };

    match effective_ft {
        FieldType::Text => {
            let strs: Vec<String> = values
                .iter()
                .filter_map(|v| match v {
                    FilterValue::Text(s) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            warn_if_dropped(column_id, effective_ft, values.len(), strs.len(), warnings);
            if strs.is_empty() {
                None
            } else {
                Some(FilterExpr::Predicate(Predicate::TextIn {
                    column: column_id,
                    values: strs,
                    case_sensitive: false,
                }))
            }
        }
        FieldType::SingleSelect => {
            let opt_ids: Vec<String> = values
                .iter()
                .filter_map(|v| match v {
                    FilterValue::Text(s) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            warn_if_dropped(
                column_id,
                effective_ft,
                values.len(),
                opt_ids.len(),
                warnings,
            );
            if opt_ids.is_empty() {
                None
            } else {
                Some(FilterExpr::Predicate(Predicate::SelectIn {
                    column: column_id,
                    option_ids: opt_ids,
                }))
            }
        }
        FieldType::MultiSelect => {
            let opt_ids: Vec<String> = values
                .iter()
                .filter_map(|v| match v {
                    FilterValue::Text(s) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            warn_if_dropped(
                column_id,
                effective_ft,
                values.len(),
                opt_ids.len(),
                warnings,
            );
            if opt_ids.is_empty() {
                None
            } else {
                Some(FilterExpr::Predicate(Predicate::MultiSelectHasAny {
                    column: column_id,
                    option_ids: opt_ids,
                }))
            }
        }
        FieldType::Boolean => {
            let mut has_true = false;
            let mut has_false = false;
            let mut accepted = 0usize;
            for v in values {
                let parsed = match v {
                    FilterValue::Integer(n) => Some(*n != 0),
                    FilterValue::Text(s) => match s.to_lowercase().as_str() {
                        "true" | "1" | "yes" | "ja" => Some(true),
                        "false" | "0" | "no" | "nein" => Some(false),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(b) = parsed {
                    accepted += 1;
                    if b {
                        has_true = true;
                    } else {
                        has_false = true;
                    }
                }
            }
            warn_if_dropped(column_id, effective_ft, values.len(), accepted, warnings);
            match (has_true, has_false) {
                (true, true) => Some(FilterExpr::Or(vec![
                    FilterExpr::Predicate(Predicate::BoolIs {
                        column: column_id,
                        value: true,
                    }),
                    FilterExpr::Predicate(Predicate::BoolIs {
                        column: column_id,
                        value: false,
                    }),
                ])),
                (true, false) => Some(FilterExpr::Predicate(Predicate::BoolIs {
                    column: column_id,
                    value: true,
                })),
                (false, true) => Some(FilterExpr::Predicate(Predicate::BoolIs {
                    column: column_id,
                    value: false,
                })),
                (false, false) => None,
            }
        }
        FieldType::Relation1ToN | FieldType::RelationManyToMany => {
            let rids: Vec<RecordId> = values
                .iter()
                .filter_map(|v| match v {
                    FilterValue::Text(s) => s.parse::<RecordId>().ok(),
                    _ => None,
                })
                .collect();
            warn_if_dropped(column_id, effective_ft, values.len(), rids.len(), warnings);
            if rids.is_empty() {
                None
            } else {
                build_record_id_link_filter(catalog, table_id, column_id, &rids)
            }
        }
        FieldType::Integer
        | FieldType::Decimal
        | FieldType::Float
        | FieldType::Date
        | FieldType::DateTime
        | FieldType::Duration => {
            let compatible: Vec<FilterValue> = values
                .iter()
                .filter(|v| is_compatible_scalar_filter_value(effective_ft, v))
                .cloned()
                .collect();
            warn_if_dropped(
                column_id,
                effective_ft,
                values.len(),
                compatible.len(),
                warnings,
            );
            if compatible.is_empty() {
                return None;
            }
            if compatible.len() == 1 {
                Some(FilterExpr::Predicate(Predicate::Compare {
                    column: ColumnRef::User(column_id),
                    op: CmpOp::Eq,
                    value: compatible[0].clone(),
                }))
            } else {
                Some(FilterExpr::Predicate(Predicate::InValues {
                    column: ColumnRef::User(column_id),
                    values: compatible,
                }))
            }
        }
        _ => {
            warnings.push(format!(
                "filter on unsupported column {column_id} of type `{}` skipped",
                effective_ft.as_tag()
            ));
            None
        }
    }
}

const fn is_compatible_scalar_filter_value(ft: FieldType, val: &FilterValue) -> bool {
    match (ft, val) {
        (FieldType::Integer | FieldType::Float, FilterValue::Integer(_))
        | (FieldType::Decimal, FilterValue::Decimal(_) | FilterValue::Integer(_))
        | (FieldType::Date, FilterValue::Date(_))
        | (FieldType::DateTime, FilterValue::DateTime(_) | FilterValue::Integer(_))
        | (FieldType::Duration, FilterValue::Duration(_) | FilterValue::Integer(_)) => true,
        (FieldType::Float, FilterValue::Float(f)) => f.is_finite(),
        _ => false,
    }
}

fn warn_if_dropped(
    column_id: ColumnId,
    ft: FieldType,
    total: usize,
    accepted: usize,
    warnings: &mut Vec<String>,
) {
    if accepted < total {
        let dropped = total - accepted;
        warnings.push(format!(
            "ignored {dropped} incompatible filter value(s) for column {column_id} (expected `{}`)",
            ft.as_tag()
        ));
    }
}

const fn widget_table_id(kind: &WidgetKind) -> Option<TableId> {
    match kind {
        WidgetKind::View { table_id, .. } | WidgetKind::KpiCard { table_id, .. } => Some(*table_id),
        WidgetKind::Chart { config } => Some(config.table_id),
        WidgetKind::FilterControl { .. }
        | WidgetKind::MarkdownNote { .. }
        | WidgetKind::ActionButtons { .. } => None,
    }
}

fn cell_to_filter_value(val: &CellValue) -> Option<FilterValue> {
    match val {
        CellValue::Integer(n) => Some(FilterValue::Integer(*n)),
        CellValue::Boolean(b) => Some(FilterValue::Integer(i64::from(*b))),
        CellValue::Decimal(d) => Some(FilterValue::Decimal(*d)),
        CellValue::Float(f) if f.is_finite() => Some(FilterValue::Float(*f)),
        CellValue::Date(d) => Some(FilterValue::Date(*d)),
        CellValue::DateTime(ms) => Some(FilterValue::DateTime(*ms)),
        CellValue::Duration(ms) => Some(FilterValue::Duration(*ms)),
        CellValue::Text(s) | CellValue::SingleSelect(s) => Some(FilterValue::Text(s.clone())),
        CellValue::Relation(rid) => Some(FilterValue::Text(rid.to_string())),
        _ => None,
    }
}
