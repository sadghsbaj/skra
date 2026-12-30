//! Exhaustive scope-escalation guards across `SchemaOp`, `QuerySpec`, `AggregateSpec`,
//! `FindFormRequest`, `DashboardDef`, `CellValue::Relation`, and `CatalogSnapshot`.

use std::collections::{BTreeMap, BTreeSet};

use skra_model::{
    AggregateFunc, AggregateSpec, CallerKind, CatalogSnapshot, CellValue, ColumnId, ColumnRef,
    DashboardDef, FieldType, FilterExpr, FindFormRequest, FormulaDep, Predicate, QuerySpec,
    RelationDirection, SchemaOp, ScriptTrust, TableId, TypeConfig, WidgetKind,
};

use crate::envelope::{CallerIdentity, EffectiveScope};
use crate::error::{ApiError, ApiErrorCode};
use crate::policy::{check_table_read, check_table_write};

/// Validates all scope-escalation and trust guards on a mutating [`SchemaOp`] exhaustively
/// (ZERO wildcard arm so every future `SchemaOp` variant forces a compile-time security decision!).
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` on any scope or trust escalation attempt.
#[allow(clippy::too_many_lines)]
pub fn check_schema_op_escalation(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    op: &SchemaOp,
) -> Result<(), ApiError> {
    let is_human_ui = identity.interactive_human
        && matches!(identity.kind, CallerKind::ManualUi | CallerKind::Cli);

    match op {
        SchemaOp::CreateTable { columns, .. } => {
            for col in columns {
                check_type_config_scope(identity, catalog, &col.type_config)?;
            }
        }
        SchemaOp::RenameTableDisplay { table_id, .. }
        | SchemaOp::RenameTableApi { table_id, .. }
        | SchemaOp::ArchiveTable { table_id }
        | SchemaOp::RestoreTable { table_id }
        | SchemaOp::RenameColumnDisplay { table_id, .. }
        | SchemaOp::RenameColumnApi { table_id, .. }
        | SchemaOp::UpdateColumnConstraints { table_id, .. }
        | SchemaOp::ReorderColumns { table_id, .. }
        | SchemaOp::ArchiveColumn { table_id, .. }
        | SchemaOp::RestoreColumn { table_id, .. } => {
            check_table_write(identity, *table_id)?;
        }
        SchemaOp::PurgeTable { table_id, .. } | SchemaOp::PurgeColumn { table_id, .. } => {
            if !is_human_ui {
                return Err(ApiError::new(
                    ApiErrorCode::PermissionDenied,
                    "irreversible purge operation requires interactive UI or local TTY",
                ));
            }
            check_table_write(identity, *table_id)?;
        }
        SchemaOp::AddColumn { table_id, column } => {
            check_table_write(identity, *table_id)?;
            check_type_config_scope(identity, catalog, &column.type_config)?;
        }
        SchemaOp::UpdateColumnConfig {
            table_id,
            new_config,
            ..
        }
        | SchemaOp::ChangeColumnType {
            table_id,
            new_config,
            ..
        } => {
            check_table_write(identity, *table_id)?;
            check_type_config_scope(identity, catalog, new_config)?;
        }
        SchemaOp::CreateRelation {
            source_table_id,
            target_table_id,
            ..
        } => {
            check_table_write(identity, *source_table_id)?;
            check_table_read(identity, *target_table_id)?;
        }
        SchemaOp::UpdateRelationOnDelete { relation_id, .. }
        | SchemaOp::ArchiveRelation { relation_id } => {
            if let Some(rel) = catalog.relations.iter().find(|r| &r.id == relation_id) {
                check_table_write(identity, rel.source_table_id)?;
                check_table_read(identity, rel.target_table_id)?;
            } else if !matches!(identity.scope, EffectiveScope::Full) {
                return Err(ApiError::new(
                    ApiErrorCode::RelationNotFound,
                    format!("relation not found: {relation_id}"),
                ));
            }
        }
        SchemaOp::CreateScript {
            table_id,
            trust_state,
            ..
        } => {
            if !is_human_ui && *trust_state == ScriptTrust::Trusted {
                return Err(ApiError::new(
                    ApiErrorCode::PermissionDenied,
                    "non-interactive callers may only create `untrusted` scripts; trust elevation requires UI confirmation",
                ));
            }
            if let Some(tid) = table_id {
                check_table_write(identity, *tid)?;
            }
        }
        SchemaOp::UpdateScript { script_id, .. } => {
            if let Some(existing) = catalog.scripts.iter().find(|s| &s.id == script_id) {
                if !is_human_ui && existing.trust_state == ScriptTrust::Trusted {
                    return Err(ApiError::new(
                        ApiErrorCode::PermissionDenied,
                        "non-interactive callers cannot modify an already-trusted script",
                    )
                    .with_param("script_id", script_id.to_string()));
                }
                if let Some(tid) = existing.table_id {
                    check_table_write(identity, tid)?;
                }
            } else if !matches!(identity.scope, EffectiveScope::Full) {
                return Err(ApiError::new(
                    ApiErrorCode::ScriptNotFound,
                    format!("script not found: {script_id}"),
                ));
            }
        }
        SchemaOp::SetScriptTrust { .. } => {
            if !is_human_ui {
                return Err(ApiError::new(
                    ApiErrorCode::PermissionDenied,
                    "script trust elevation requires interactive UI or local TTY",
                ));
            }
        }
        SchemaOp::ArchiveScript { script_id } => {
            if let Some(existing) = catalog.scripts.iter().find(|s| &s.id == script_id) {
                if !is_human_ui && existing.trust_state == ScriptTrust::Trusted {
                    return Err(ApiError::new(
                        ApiErrorCode::PermissionDenied,
                        "non-interactive callers cannot archive a trusted script",
                    )
                    .with_param("script_id", script_id.to_string()));
                }
                if let Some(tid) = existing.table_id {
                    check_table_write(identity, tid)?;
                }
            } else if !matches!(identity.scope, EffectiveScope::Full) {
                return Err(ApiError::new(
                    ApiErrorCode::ScriptNotFound,
                    format!("script not found: {script_id}"),
                ));
            }
        }
        SchemaOp::UpsertView { view } => {
            check_table_write(identity, view.table_id)?;
            check_table_read(identity, view.table_id)?;
            if let Some(ref f) = view.config.filter {
                check_filter_scope(identity, catalog, f)?;
            }
        }
        SchemaOp::DeleteView { view_id } => {
            if let Some(existing) = catalog.views.iter().find(|v| &v.id == view_id) {
                check_table_write(identity, existing.table_id)?;
            } else if !matches!(identity.scope, EffectiveScope::Full) {
                return Err(ApiError::new(
                    ApiErrorCode::ViewNotFound,
                    format!("view not found: {view_id}"),
                ));
            }
        }
        SchemaOp::UpsertDashboard { dashboard } => {
            check_dashboard_scope(identity, catalog, dashboard)?;
        }
        SchemaOp::DeleteDashboard { dashboard_id } => {
            if let Some(existing) = catalog.dashboards.iter().find(|d| &d.id == dashboard_id) {
                check_dashboard_scope(identity, catalog, existing)?;
            } else if !matches!(identity.scope, EffectiveScope::Full) {
                return Err(ApiError::new(
                    ApiErrorCode::DashboardNotFound,
                    format!("dashboard not found: {dashboard_id}"),
                ));
            }
        }
        SchemaOp::UpsertImportProfile { profile } => {
            check_table_write(identity, profile.table_id)?;
            check_table_read(identity, profile.table_id)?;
        }
        SchemaOp::DeleteImportProfile { profile_id } => {
            if let Some(existing) = catalog.import_profiles.iter().find(|p| &p.id == profile_id) {
                check_table_write(identity, existing.table_id)?;
            } else if !matches!(identity.scope, EffectiveScope::Full) {
                return Err(ApiError::new(
                    ApiErrorCode::ImportProfileNotFound,
                    format!("import profile not found: {profile_id}"),
                ));
            }
        }
    }
    Ok(())
}

/// Validates read-scope access for read-only `schema.preview` so scoped callers cannot probe
/// existence or affected row counts of forbidden tables/views/dashboards/scripts.
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` or `*_NOT_FOUND` on unauthorized targets.
#[allow(clippy::too_many_lines)]
pub fn check_schema_op_preview_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    op: &SchemaOp,
) -> Result<(), ApiError> {
    if matches!(
        identity.scope,
        EffectiveScope::Full | EffectiveScope::ReadOnlyAll
    ) {
        return Ok(());
    }
    match op {
        SchemaOp::CreateTable { columns, .. } => {
            for col in columns {
                check_type_config_scope(identity, catalog, &col.type_config)?;
            }
        }
        SchemaOp::RenameTableDisplay { table_id, .. }
        | SchemaOp::RenameTableApi { table_id, .. }
        | SchemaOp::ArchiveTable { table_id }
        | SchemaOp::RestoreTable { table_id }
        | SchemaOp::PurgeTable { table_id, .. }
        | SchemaOp::RenameColumnDisplay { table_id, .. }
        | SchemaOp::RenameColumnApi { table_id, .. }
        | SchemaOp::UpdateColumnConstraints { table_id, .. }
        | SchemaOp::ReorderColumns { table_id, .. }
        | SchemaOp::ArchiveColumn { table_id, .. }
        | SchemaOp::RestoreColumn { table_id, .. }
        | SchemaOp::PurgeColumn { table_id, .. } => {
            check_table_read(identity, *table_id)?;
        }
        SchemaOp::AddColumn { table_id, column } => {
            check_table_read(identity, *table_id)?;
            check_type_config_scope(identity, catalog, &column.type_config)?;
        }
        SchemaOp::UpdateColumnConfig {
            table_id,
            new_config,
            ..
        }
        | SchemaOp::ChangeColumnType {
            table_id,
            new_config,
            ..
        } => {
            check_table_read(identity, *table_id)?;
            check_type_config_scope(identity, catalog, new_config)?;
        }
        SchemaOp::CreateRelation {
            source_table_id,
            target_table_id,
            ..
        } => {
            check_table_read(identity, *source_table_id)?;
            check_table_read(identity, *target_table_id)?;
        }
        SchemaOp::UpdateRelationOnDelete { relation_id, .. }
        | SchemaOp::ArchiveRelation { relation_id } => {
            let rel = catalog
                .relations
                .iter()
                .find(|r| &r.id == relation_id)
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::RelationNotFound,
                        format!("relation not found: {relation_id}"),
                    )
                })?;
            check_table_read(identity, rel.source_table_id)?;
            check_table_read(identity, rel.target_table_id)?;
        }
        SchemaOp::CreateScript { table_id, .. } => {
            if let Some(tid) = table_id {
                check_table_read(identity, *tid)?;
            }
        }
        SchemaOp::UpdateScript { script_id, .. }
        | SchemaOp::SetScriptTrust { script_id, .. }
        | SchemaOp::ArchiveScript { script_id } => {
            let sc = catalog
                .scripts
                .iter()
                .find(|s| &s.id == script_id)
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::ScriptNotFound,
                        format!("script not found: {script_id}"),
                    )
                })?;
            if let Some(tid) = sc.table_id {
                check_table_read(identity, tid)?;
            }
        }
        SchemaOp::UpsertView { view } => {
            check_table_read(identity, view.table_id)?;
            if let Some(ref f) = view.config.filter {
                check_filter_scope(identity, catalog, f)?;
            }
        }
        SchemaOp::DeleteView { view_id } => {
            let v = catalog
                .views
                .iter()
                .find(|v| &v.id == view_id)
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::ViewNotFound,
                        format!("view not found: {view_id}"),
                    )
                })?;
            check_table_read(identity, v.table_id)?;
        }
        SchemaOp::UpsertDashboard { dashboard } => {
            check_dashboard_scope(identity, catalog, dashboard)?;
        }
        SchemaOp::DeleteDashboard { dashboard_id } => {
            let d = catalog
                .dashboards
                .iter()
                .find(|d| &d.id == dashboard_id)
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::DashboardNotFound,
                        format!("dashboard not found: {dashboard_id}"),
                    )
                })?;
            check_dashboard_scope(identity, catalog, d)?;
        }
        SchemaOp::UpsertImportProfile { profile } => {
            check_table_read(identity, profile.table_id)?;
        }
        SchemaOp::DeleteImportProfile { profile_id } => {
            let p = catalog
                .import_profiles
                .iter()
                .find(|p| &p.id == profile_id)
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::ImportProfileNotFound,
                        format!("import profile not found: {profile_id}"),
                    )
                })?;
            check_table_read(identity, p.table_id)?;
        }
    }
    Ok(())
}

/// Checks that every `CellValue::Relation` written to a `Relation1ToN` column targets a table
/// the caller is authorized to read (preventing existence probing of forbidden records).
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` if any referenced relation target table is outside read scope.
pub fn check_relation_values_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    table_id: TableId,
    values: &BTreeMap<ColumnId, CellValue>,
) -> Result<(), ApiError> {
    if matches!(
        identity.scope,
        EffectiveScope::Full | EffectiveScope::ReadOnlyAll
    ) {
        return Ok(());
    }
    for (col_id, val) in values {
        if matches!(val, CellValue::Relation(_))
            && let Some(col) = catalog
                .columns
                .iter()
                .find(|c| c.table_id == table_id && c.id == *col_id)
            && let Some(target_tid) = col.type_config.target_table_id
        {
            check_table_read(identity, target_tid)?;
        }
    }
    Ok(())
}

/// Validates that `identity` has read access to every table, view, filter, and computed column
/// referenced by `dashboard`.
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` if any widget or global filter touches a forbidden table.
#[allow(clippy::too_many_lines)]
pub fn check_dashboard_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    dashboard: &DashboardDef,
) -> Result<(), ApiError> {
    if matches!(
        identity.scope,
        EffectiveScope::Full | EffectiveScope::ReadOnlyAll
    ) {
        return Ok(());
    }
    for gf in &dashboard.config.global_filters {
        check_table_read(identity, gf.target_table_id)?;
        check_column_transitive_scope(
            identity,
            catalog,
            gf.target_table_id,
            gf.column_id,
            &mut BTreeSet::new(),
        )?;
    }
    for widget in &dashboard.config.widgets {
        match &widget.kind {
            WidgetKind::View {
                view_id, table_id, ..
            } => {
                check_table_read(identity, *table_id)?;
                if let Some(view) = catalog.views.iter().find(|v| v.id == *view_id) {
                    check_table_read(identity, view.table_id)?;
                    if let Some(ref f) = view.config.filter {
                        check_filter_scope(identity, catalog, f)?;
                    }
                    check_all_table_computed_cols(identity, catalog, view.table_id)?;
                }
            }
            WidgetKind::KpiCard {
                table_id,
                filter,
                aggregate,
                ..
            } => {
                check_table_read(identity, *table_id)?;
                if let Some(f) = filter {
                    check_filter_scope(identity, catalog, f)?;
                }
                if let Some(cid) = aggregate_func_column(&aggregate.func) {
                    check_column_transitive_scope(
                        identity,
                        catalog,
                        *table_id,
                        cid,
                        &mut BTreeSet::new(),
                    )?;
                }
            }
            WidgetKind::Chart { config } => {
                check_table_read(identity, config.table_id)?;
                if let Some(ref f) = config.filter {
                    check_filter_scope(identity, catalog, f)?;
                }
                let mut cols = config.value_columns.clone();
                if let Some(c) = config.category_column {
                    cols.push(c);
                }
                if let Some(c) = config.series_column {
                    cols.push(c);
                }
                if let Some(c) = config.x_column {
                    cols.push(c);
                }
                if let Some(c) = config.y_column {
                    cols.push(c);
                }
                if let Some(c) = aggregate_func_column(&config.aggregate) {
                    cols.push(c);
                }
                for cid in cols {
                    check_column_transitive_scope(
                        identity,
                        catalog,
                        config.table_id,
                        cid,
                        &mut BTreeSet::new(),
                    )?;
                }
            }
            WidgetKind::FilterControl {
                target_table_id,
                column_id,
                ..
            } => {
                check_table_read(identity, *target_table_id)?;
                check_column_transitive_scope(
                    identity,
                    catalog,
                    *target_table_id,
                    *column_id,
                    &mut BTreeSet::new(),
                )?;
            }
            WidgetKind::ActionButtons { buttons } => {
                for btn in buttons {
                    if let Some(sc) = catalog.scripts.iter().find(|s| s.id == btn.script_id)
                        && let Some(tid) = sc.table_id
                    {
                        check_table_read(identity, tid)?;
                    }
                }
            }
            WidgetKind::MarkdownNote { .. } => {}
        }
    }
    Ok(())
}

/// Returns `true` iff `dashboard` is completely within `identity`'s read scope.
#[must_use]
pub fn dashboard_readable_by_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    dashboard: &DashboardDef,
) -> bool {
    check_dashboard_scope(identity, catalog, dashboard).is_ok()
}

/// Validates a [`QuerySpec`] against caller table read scopes across projected columns,
/// filter ASTs (including relation predicates & computed filter columns), and sort columns.
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` if any direct or transitive table access is unauthorized.
pub fn check_query_spec_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    spec: &QuerySpec,
) -> Result<(), ApiError> {
    check_table_read(identity, spec.table_id)?;
    if matches!(
        identity.scope,
        EffectiveScope::Full | EffectiveScope::ReadOnlyAll
    ) {
        return Ok(());
    }
    let mut referenced_cols: BTreeSet<ColumnId> = match &spec.columns {
        Some(cols) => cols.iter().copied().collect(),
        None => catalog
            .columns
            .iter()
            .filter(|c| c.table_id == spec.table_id && c.archived_at.is_none())
            .map(|c| c.id)
            .collect(),
    };
    for sort in &spec.sort {
        if let ColumnRef::User(cid) = sort.column {
            referenced_cols.insert(cid);
        }
    }
    if let Some(ref filter) = spec.filter {
        check_filter_scope(identity, catalog, filter)?;
        collect_filter_columns(filter, &mut referenced_cols);
    }
    let mut visited = BTreeSet::new();
    for cid in referenced_cols {
        check_column_transitive_scope(identity, catalog, spec.table_id, cid, &mut visited)?;
    }
    Ok(())
}

/// Validates an [`AggregateSpec`] across its table, filter AST, `group_by` columns, and aggregate
/// metric columns (including transitive `Formula`/`Rollup` dependencies).
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` if any referenced table is unauthorized.
pub fn check_aggregate_spec_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    spec: &AggregateSpec,
) -> Result<(), ApiError> {
    check_table_read(identity, spec.table_id)?;
    if matches!(
        identity.scope,
        EffectiveScope::Full | EffectiveScope::ReadOnlyAll
    ) {
        return Ok(());
    }
    let mut referenced_cols = BTreeSet::new();
    for g in &spec.group_by {
        if let ColumnRef::User(cid) = g.column {
            referenced_cols.insert(cid);
        }
    }
    for agg in &spec.aggregates {
        if let Some(cid) = aggregate_func_column(&agg.func) {
            referenced_cols.insert(cid);
        }
    }
    if let Some(ref filter) = spec.filter {
        check_filter_scope(identity, catalog, filter)?;
        collect_filter_columns(filter, &mut referenced_cols);
    }
    let mut visited = BTreeSet::new();
    for cid in referenced_cols {
        check_column_transitive_scope(identity, catalog, spec.table_id, cid, &mut visited)?;
    }
    Ok(())
}

/// Validates a [`FindFormRequest`] against caller read scopes, checking the owning table and
/// all active columns (since `execute_find_form` projects all active physical + rollup columns).
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` if the table or any projected computed column references a forbidden table.
pub fn check_find_form_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    req: &FindFormRequest,
) -> Result<(), ApiError> {
    check_table_read(identity, req.table_id)?;
    if matches!(
        identity.scope,
        EffectiveScope::Full | EffectiveScope::ReadOnlyAll
    ) {
        return Ok(());
    }
    check_all_table_computed_cols(identity, catalog, req.table_id)
}

fn check_all_table_computed_cols(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    table_id: TableId,
) -> Result<(), ApiError> {
    let mut visited = BTreeSet::new();
    for col in catalog
        .columns
        .iter()
        .filter(|c| c.table_id == table_id && c.archived_at.is_none())
    {
        if matches!(col.field_type, FieldType::Formula | FieldType::Rollup) {
            check_column_transitive_scope(identity, catalog, table_id, col.id, &mut visited)?;
        }
    }
    Ok(())
}

fn check_column_transitive_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    table_id: TableId,
    col_id: ColumnId,
    visited: &mut BTreeSet<(TableId, ColumnId)>,
) -> Result<(), ApiError> {
    if !visited.insert((table_id, col_id)) {
        return Ok(());
    }
    let Some(col) = catalog
        .columns
        .iter()
        .find(|c| c.table_id == table_id && c.id == col_id)
    else {
        return Ok(());
    };
    if matches!(col.field_type, FieldType::Formula | FieldType::Rollup) {
        check_type_config_scope(identity, catalog, &col.type_config)?;
        if let Some(ref formula) = col.type_config.formula {
            for dep in &formula.dependencies {
                match dep {
                    FormulaDep::LocalColumn { column_id } => {
                        check_column_transitive_scope(
                            identity, catalog, table_id, *column_id, visited,
                        )?;
                    }
                    FormulaDep::RelationColumn {
                        remote_table_id,
                        remote_column_id,
                        ..
                    } => {
                        check_table_read(identity, *remote_table_id)?;
                        if let Some(rcid) = remote_column_id {
                            check_column_transitive_scope(
                                identity,
                                catalog,
                                *remote_table_id,
                                *rcid,
                                visited,
                            )?;
                        }
                    }
                }
            }
        }
        if let Some(ref rollup) = col.type_config.rollup
            && let Some(rel) = catalog
                .relations
                .iter()
                .find(|r| r.id == rollup.relation_id)
        {
            let remote = match rollup.direction {
                RelationDirection::Forward => rel.target_table_id,
                RelationDirection::Reverse => rel.source_table_id,
            };
            check_table_read(identity, remote)?;
            if let Some(rcid) = rollup.target_column_id {
                check_column_transitive_scope(identity, catalog, remote, rcid, visited)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn check_type_config_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    cfg: &TypeConfig,
) -> Result<(), ApiError> {
    if let Some(ref formula) = cfg.formula {
        for dep in &formula.dependencies {
            if let FormulaDep::RelationColumn {
                remote_table_id, ..
            } = dep
            {
                check_table_read(identity, *remote_table_id)?;
            }
        }
    }
    if let Some(ref rollup) = cfg.rollup
        && let Some(rel) = catalog
            .relations
            .iter()
            .find(|r| r.id == rollup.relation_id)
    {
        let remote = match rollup.direction {
            RelationDirection::Forward => rel.target_table_id,
            RelationDirection::Reverse => rel.source_table_id,
        };
        check_table_read(identity, remote)?;
    }
    Ok(())
}

/// Recursively walks a [`FilterExpr`] AST and verifies the caller has read access to every
/// remote table referenced by relation predicates.
///
/// # Errors
/// Returns `SKRA_PERMISSION_DENIED` if any referenced remote table is outside read scope.
pub fn check_filter_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    expr: &FilterExpr,
) -> Result<(), ApiError> {
    match expr {
        FilterExpr::And(children) | FilterExpr::Or(children) => {
            for child in children {
                check_filter_scope(identity, catalog, child)?;
            }
            Ok(())
        }
        FilterExpr::Not(inner) => check_filter_scope(identity, catalog, inner),
        FilterExpr::Predicate(pred) => match pred {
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
            } => {
                if let Some(rel) = catalog.relations.iter().find(|r| r.id == *relation_id) {
                    let remote = match direction {
                        RelationDirection::Forward => rel.target_table_id,
                        RelationDirection::Reverse => rel.source_table_id,
                    };
                    check_table_read(identity, remote)?;
                }
                Ok(())
            }
            Predicate::RelationMatches {
                relation_id,
                direction,
                filter,
            } => {
                if let Some(rel) = catalog.relations.iter().find(|r| r.id == *relation_id) {
                    let remote = match direction {
                        RelationDirection::Forward => rel.target_table_id,
                        RelationDirection::Reverse => rel.source_table_id,
                    };
                    check_table_read(identity, remote)?;
                }
                check_filter_scope(identity, catalog, filter)
            }
            _ => Ok(()),
        },
    }
}

fn collect_filter_columns(expr: &FilterExpr, out: &mut BTreeSet<ColumnId>) {
    match expr {
        FilterExpr::And(children) | FilterExpr::Or(children) => {
            for child in children {
                collect_filter_columns(child, out);
            }
        }
        FilterExpr::Not(inner) => collect_filter_columns(inner, out),
        FilterExpr::Predicate(pred) => match pred {
            Predicate::IsNull { column }
            | Predicate::IsNotNull { column }
            | Predicate::IsEmpty { column }
            | Predicate::IsNotEmpty { column }
            | Predicate::Compare { column, .. }
            | Predicate::Between { column, .. }
            | Predicate::InValues { column, .. }
            | Predicate::RelativeDate { column, .. } => {
                if let ColumnRef::User(cid) = *column {
                    out.insert(cid);
                }
            }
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
            | Predicate::JsonPathEq { column, .. } => {
                out.insert(*column);
            }
            Predicate::HasIssue { column, .. } => {
                if let Some(cid) = *column {
                    out.insert(cid);
                }
            }
            Predicate::FullTextMatch { columns, .. } => {
                if let Some(cols) = columns {
                    out.extend(cols.iter().copied());
                }
            }
            Predicate::RelationEq { .. }
            | Predicate::RelationIn { .. }
            | Predicate::RelationHasAll { .. }
            | Predicate::RelationMatches { .. } => {}
        },
    }
}

const fn aggregate_func_column(func: &AggregateFunc) -> Option<ColumnId> {
    let col_ref = match func {
        AggregateFunc::CountRows => return None,
        AggregateFunc::CountNonEmpty(c)
        | AggregateFunc::EmptyCount(c)
        | AggregateFunc::FilledPercent(c)
        | AggregateFunc::Sum(c)
        | AggregateFunc::Avg(c)
        | AggregateFunc::Min(c)
        | AggregateFunc::Max(c) => *c,
    };
    match col_ref {
        ColumnRef::User(cid) => Some(cid),
        ColumnRef::System(_) => None,
    }
}

/// Returns a scope-filtered copy of `catalog` containing only tables, columns, relations,
/// views, dashboards, scripts, and import profiles authorized for `identity`.
#[must_use]
pub fn filter_catalog_for_scope(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
) -> CatalogSnapshot {
    if matches!(
        identity.scope,
        EffectiveScope::Full | EffectiveScope::ReadOnlyAll
    ) {
        return catalog.clone();
    }
    let allowed_tables: BTreeSet<TableId> = catalog
        .tables
        .iter()
        .filter(|t| identity.scope.can_read_table(t.id))
        .map(|t| t.id)
        .collect();

    CatalogSnapshot {
        schema_version: catalog.schema_version,
        tables: catalog
            .tables
            .iter()
            .filter(|t| allowed_tables.contains(&t.id))
            .cloned()
            .collect(),
        columns: catalog
            .columns
            .iter()
            .filter(|c| allowed_tables.contains(&c.table_id))
            .cloned()
            .collect(),
        relations: catalog
            .relations
            .iter()
            .filter(|r| {
                allowed_tables.contains(&r.source_table_id)
                    && allowed_tables.contains(&r.target_table_id)
            })
            .cloned()
            .collect(),
        scripts: catalog
            .scripts
            .iter()
            .filter(|s| s.table_id.is_none_or(|t| allowed_tables.contains(&t)))
            .cloned()
            .collect(),
        views: catalog
            .views
            .iter()
            .filter(|v| allowed_tables.contains(&v.table_id))
            .cloned()
            .collect(),
        dashboards: catalog
            .dashboards
            .iter()
            .filter(|d| dashboard_readable_by_scope(identity, catalog, d))
            .cloned()
            .collect(),
        import_profiles: catalog
            .import_profiles
            .iter()
            .filter(|p| allowed_tables.contains(&p.table_id))
            .cloned()
            .collect(),
    }
}
