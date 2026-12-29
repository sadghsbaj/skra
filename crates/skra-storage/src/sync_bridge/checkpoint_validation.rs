//! Checkpoint schema-validation and dependency-ordering helpers for archived/derived columns.

use std::collections::{HashMap, HashSet};

use skra_model::{
    ApiName, CatalogSnapshot, ColumnDef, ColumnId, ColumnRef, DisplayName, FieldType, FilterExpr,
    FormulaConfig, FormulaDep, FormulaResultType, Predicate, RelationDirection, RelationId,
    RollupAgg, TableId,
};

use super::{disambiguate_archived_col_names, safe_api, safe_disp, short_id};

pub(super) fn build_simulated_active_catalog(catalog: &CatalogSnapshot) -> CatalogSnapshot {
    let mut sim = catalog.clone();
    // Mirror Step 1 archived table disambiguation.
    for t in &mut sim.tables {
        if t.archived_at.is_some() {
            let sfx = short_id(t.id.as_bytes());
            t.api_name = safe_api(&t.api_name, &sfx);
            t.display_name = safe_disp(&t.display_name, &sfx);
        }
        t.archived_at = None;
    }
    // Mirror Step 2 archived relation & source-column disambiguation (keyed by rel.id).
    let mut rel_disambiguated_cols: HashMap<ColumnId, (ApiName, DisplayName)> = HashMap::new();
    for r in &mut sim.relations {
        let src_col = catalog.columns.iter().find(|c| c.id == r.source_column_id);
        let src_col_archived = src_col.is_some_and(|c| c.archived_at.is_some());
        if r.archived_at.is_some() || src_col_archived {
            let sfx = short_id(r.id.as_bytes());
            r.reverse_api_name = r.reverse_api_name.as_ref().map(|a| safe_api(a, &sfx));
            r.reverse_display_name = r.reverse_display_name.as_ref().map(|d| safe_disp(d, &sfx));
            if let Some(sc) = src_col {
                rel_disambiguated_cols.insert(
                    sc.id,
                    (
                        safe_api(&sc.api_name, &sfx),
                        safe_disp(&sc.display_name, &sfx),
                    ),
                );
            }
        }
        r.archived_at = None;
    }
    // Mirror Step 1/3 archived non-relation column disambiguation (keyed by col.id).
    for c in &mut sim.columns {
        if let Some((api, disp)) = rel_disambiguated_cols.get(&c.id) {
            c.api_name = api.clone();
            c.display_name = disp.clone();
        } else if c.archived_at.is_some() {
            let (api, disp) = disambiguate_archived_col_names(c);
            c.api_name = api;
            c.display_name = disp;
        }
        c.archived_at = None;
    }
    sim
}

const fn formula_result_field_type(rt: FormulaResultType) -> FieldType {
    match rt {
        FormulaResultType::Text => FieldType::Text,
        FormulaResultType::Integer => FieldType::Integer,
        FormulaResultType::Decimal => FieldType::Decimal,
        FormulaResultType::Float => FieldType::Float,
        FormulaResultType::Boolean => FieldType::Boolean,
        FormulaResultType::Date => FieldType::Date,
        FormulaResultType::DateTime => FieldType::DateTime,
        FormulaResultType::Duration => FieldType::Duration,
        FormulaResultType::Json => FieldType::Json,
    }
}

fn effective_rollup_col_type(sim_catalog: &CatalogSnapshot, col: &ColumnDef) -> Option<FieldType> {
    match col.field_type {
        FieldType::Rollup | FieldType::RelationManyToMany => None,
        FieldType::Formula => {
            let fresh = analyze_archived_formula(sim_catalog, col)?;
            if fresh.volatile {
                return None;
            }
            Some(formula_result_field_type(fresh.result_type))
        }
        other if other.has_physical_column() => Some(other),
        _ => None,
    }
}

pub(super) fn archived_rollup_still_valid(sim_catalog: &CatalogSnapshot, col: &ColumnDef) -> bool {
    let Some(ref rc) = col.type_config.rollup else {
        return false;
    };
    let Some(rel) = sim_catalog
        .relations
        .iter()
        .find(|r| r.id == rc.relation_id)
    else {
        return false;
    };
    let remote_table_id = match rc.direction {
        RelationDirection::Forward if rel.source_table_id == col.table_id => rel.target_table_id,
        RelationDirection::Reverse if rel.target_table_id == col.table_id => rel.source_table_id,
        _ => return false,
    };
    if !sim_catalog.tables.iter().any(|t| t.id == remote_table_id) {
        return false;
    }
    if rc.agg != RollupAgg::Count {
        let Some(tcid) = rc.target_column_id else {
            return false;
        };
        let Some(tc) = sim_catalog
            .columns
            .iter()
            .find(|c| c.table_id == remote_table_id && c.id == tcid)
        else {
            return false;
        };
        let Some(eff_type) = effective_rollup_col_type(sim_catalog, tc) else {
            return false;
        };
        if matches!(rc.agg, RollupAgg::Sum | RollupAgg::Avg)
            && !matches!(
                eff_type,
                FieldType::Integer | FieldType::Decimal | FieldType::Float | FieldType::Duration
            )
        {
            return false;
        }
        if matches!(rc.agg, RollupAgg::Min | RollupAgg::Max) && eff_type == FieldType::Relation1ToN
        {
            return false;
        }
    }
    if let Some(ref filter) = rc.filter
        && !archived_rollup_filter_valid(sim_catalog, remote_table_id, filter, 0)
    {
        return false;
    }
    true
}

fn archived_rollup_filter_valid(
    sim_catalog: &CatalogSnapshot,
    table_id: TableId,
    expr: &FilterExpr,
    depth: usize,
) -> bool {
    if depth > 16 {
        return false;
    }
    match expr {
        FilterExpr::And(items) | FilterExpr::Or(items) => items
            .iter()
            .all(|it| archived_rollup_filter_valid(sim_catalog, table_id, it, depth + 1)),
        FilterExpr::Not(inner) => {
            archived_rollup_filter_valid(sim_catalog, table_id, inner, depth + 1)
        }
        FilterExpr::Predicate(pred) => {
            archived_rollup_pred_valid(sim_catalog, table_id, pred, depth)
        }
    }
}

fn archived_rollup_pred_valid(
    sim_catalog: &CatalogSnapshot,
    table_id: TableId,
    pred: &Predicate,
    depth: usize,
) -> bool {
    let col_ok = |cid: ColumnId| -> bool {
        sim_catalog
            .columns
            .iter()
            .find(|c| c.table_id == table_id && c.id == cid)
            .is_some_and(|c| effective_rollup_col_type(sim_catalog, c).is_some())
    };
    let col_ref_ok = |cr: ColumnRef| -> bool {
        if let ColumnRef::User(cid) = cr {
            col_ok(cid)
        } else {
            true
        }
    };
    let rel_next_table = |rid: RelationId, dir: RelationDirection| -> Option<TableId> {
        let rel = sim_catalog.relations.iter().find(|r| r.id == rid)?;
        let next_tid = match dir {
            RelationDirection::Forward if rel.source_table_id == table_id => rel.target_table_id,
            RelationDirection::Reverse if rel.target_table_id == table_id => rel.source_table_id,
            _ => return None,
        };
        sim_catalog
            .tables
            .iter()
            .any(|t| t.id == next_tid)
            .then_some(next_tid)
    };
    match pred {
        Predicate::IsNull { column }
        | Predicate::IsNotNull { column }
        | Predicate::IsEmpty { column }
        | Predicate::IsNotEmpty { column }
        | Predicate::Compare { column, .. }
        | Predicate::Between { column, .. }
        | Predicate::InValues { column, .. }
        | Predicate::RelativeDate { column, .. } => col_ref_ok(*column),
        Predicate::TextEq { column, .. }
        | Predicate::TextContains { column, .. }
        | Predicate::TextStartsWith { column, .. }
        | Predicate::TextEndsWith { column, .. }
        | Predicate::TextIn { column, .. }
        | Predicate::BoolIs { column, .. }
        | Predicate::SelectEq { column, .. }
        | Predicate::SelectIn { column, .. }
        | Predicate::MultiSelectHasAny { column, .. }
        | Predicate::MultiSelectHasAll { column, .. }
        | Predicate::MultiSelectExact { column, .. }
        | Predicate::HasAttachments { column }
        | Predicate::AttachmentCount { column, .. }
        | Predicate::AttachmentContainsBlob { column, .. }
        | Predicate::JsonPathExists { column, .. }
        | Predicate::JsonPathEq { column, .. } => col_ok(*column),
        Predicate::HasIssue { column, .. } => column.is_none_or(col_ok),
        Predicate::FullTextMatch { columns, .. } => columns
            .as_ref()
            .is_none_or(|cids| cids.iter().copied().all(col_ok)),
        Predicate::RelationEq {
            relation_id,
            direction,
            ..
        }
        | Predicate::RelationIn {
            relation_id,
            direction,
            ..
        }
        | Predicate::RelationHasAll {
            relation_id,
            direction,
            ..
        } => rel_next_table(*relation_id, *direction).is_some(),
        Predicate::RelationMatches {
            relation_id,
            direction,
            filter,
        } => rel_next_table(*relation_id, *direction)
            .is_some_and(|nt| archived_rollup_filter_valid(sim_catalog, nt, filter, depth + 1)),
    }
}

pub(super) fn analyze_archived_formula(
    sim_catalog: &CatalogSnapshot,
    col: &ColumnDef,
) -> Option<FormulaConfig> {
    let raw_cfg = col.type_config.formula.as_ref()?;
    let analyzed = skra_script::analyze_formula(
        sim_catalog,
        col.table_id,
        &raw_cfg.source,
        raw_cfg.result_type,
        raw_cfg.decimal_scale,
    )
    .ok()?;
    // Reject archived formulas whose resolved dependency IDs changed (e.g. original column was
    // archived and a brand-new column reused its api_name — never silently re-bind!).
    let deps_unchanged = analyzed.config.dependencies.len() == raw_cfg.dependencies.len()
        && analyzed
            .config
            .dependencies
            .iter()
            .all(|d| raw_cfg.dependencies.contains(d));
    if !deps_unchanged {
        return None;
    }
    skra_script::FormulaDag::validate_candidate(
        sim_catalog,
        col.table_id,
        col.id,
        &analyzed.config,
    )
    .ok()?;
    Some(analyzed.config)
}

pub(super) fn derived_col_deps_ready(
    sim_catalog: &CatalogSnapshot,
    col: &ColumnDef,
    emitted_cols: &HashSet<ColumnId>,
) -> bool {
    match col.field_type {
        FieldType::Rollup => {
            let Some(ref rc) = col.type_config.rollup else {
                return true;
            };
            if let Some(tcid) = rc.target_column_id
                && !emitted_cols.contains(&tcid)
            {
                return false;
            }
            rc.filter
                .as_ref()
                .is_none_or(|f| filter_cols_emitted(f, emitted_cols))
        }
        FieldType::Formula => {
            let Some(sim_col) = sim_catalog.columns.iter().find(|c| c.id == col.id) else {
                return true;
            };
            let deps = analyze_archived_formula(sim_catalog, sim_col)
                .map(|cfg| cfg.dependencies)
                .or_else(|| {
                    sim_col
                        .type_config
                        .formula
                        .as_ref()
                        .map(|f| f.dependencies.clone())
                })
                .unwrap_or_default();
            deps.iter().all(|dep| match dep {
                FormulaDep::LocalColumn { column_id } => emitted_cols.contains(column_id),
                FormulaDep::RelationColumn {
                    remote_column_id: Some(cid),
                    ..
                } => emitted_cols.contains(cid),
                FormulaDep::RelationColumn {
                    remote_column_id: None,
                    ..
                } => true,
            })
        }
        _ => true,
    }
}

pub(super) fn collect_filter_user_cols(expr: &FilterExpr, out: &mut Vec<ColumnId>) {
    match expr {
        FilterExpr::And(items) | FilterExpr::Or(items) => {
            for it in items {
                collect_filter_user_cols(it, out);
            }
        }
        FilterExpr::Not(inner) => collect_filter_user_cols(inner, out),
        FilterExpr::Predicate(pred) => {
            let mut push_ref = |cr: ColumnRef| {
                if let ColumnRef::User(cid) = cr {
                    out.push(cid);
                }
            };
            match pred {
                Predicate::IsNull { column }
                | Predicate::IsNotNull { column }
                | Predicate::IsEmpty { column }
                | Predicate::IsNotEmpty { column }
                | Predicate::Compare { column, .. }
                | Predicate::Between { column, .. }
                | Predicate::InValues { column, .. }
                | Predicate::RelativeDate { column, .. } => push_ref(*column),
                Predicate::TextEq { column, .. }
                | Predicate::TextContains { column, .. }
                | Predicate::TextStartsWith { column, .. }
                | Predicate::TextEndsWith { column, .. }
                | Predicate::TextIn { column, .. }
                | Predicate::BoolIs { column, .. }
                | Predicate::SelectEq { column, .. }
                | Predicate::SelectIn { column, .. }
                | Predicate::MultiSelectHasAny { column, .. }
                | Predicate::MultiSelectHasAll { column, .. }
                | Predicate::MultiSelectExact { column, .. }
                | Predicate::HasAttachments { column }
                | Predicate::AttachmentCount { column, .. }
                | Predicate::AttachmentContainsBlob { column, .. }
                | Predicate::JsonPathExists { column, .. }
                | Predicate::JsonPathEq { column, .. } => out.push(*column),
                Predicate::HasIssue {
                    column: Some(c), ..
                } => out.push(*c),
                Predicate::FullTextMatch {
                    columns: Some(cids),
                    ..
                } => out.extend(cids.iter().copied()),
                Predicate::RelationMatches { filter, .. } => collect_filter_user_cols(filter, out),
                Predicate::HasIssue { column: None, .. }
                | Predicate::FullTextMatch { columns: None, .. }
                | Predicate::RelationEq { .. }
                | Predicate::RelationIn { .. }
                | Predicate::RelationHasAll { .. } => {}
            }
        }
    }
}

fn filter_cols_emitted(expr: &FilterExpr, emitted_cols: &HashSet<ColumnId>) -> bool {
    let mut cols = Vec::new();
    collect_filter_user_cols(expr, &mut cols);
    cols.into_iter().all(|cid| emitted_cols.contains(&cid))
}

pub(super) fn column_directly_depends_on(col: &ColumnDef, target_col_id: ColumnId) -> bool {
    match col.field_type {
        FieldType::Rollup => col.type_config.rollup.as_ref().is_some_and(|rc| {
            rc.target_column_id == Some(target_col_id)
                || rc.filter.as_ref().is_some_and(|flt| {
                    let mut fcols = Vec::new();
                    collect_filter_user_cols(flt, &mut fcols);
                    fcols.contains(&target_col_id)
                })
        }),
        FieldType::Formula => col.type_config.formula.as_ref().is_some_and(|fc| {
            fc.dependencies.iter().any(|d| match d {
                FormulaDep::LocalColumn { column_id } => *column_id == target_col_id,
                FormulaDep::RelationColumn {
                    remote_column_id: Some(cid),
                    ..
                } => *cid == target_col_id,
                FormulaDep::RelationColumn {
                    remote_column_id: None,
                    ..
                } => false,
            })
        }),
        _ => false,
    }
}
