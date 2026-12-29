//! Formula configuration analysis/validation, DAG dependency guards, and persisted script CRUD.

use rusqlite::{Connection, params};
use skra_model::{
    ColumnId, FieldType, FormulaConfig, RelationId, SchemaImpactReport, SchemaOp, ScriptId,
    ScriptKind, TableId, TriggerEvent, TypeConfig,
};
use skra_script::{FormulaDag, QuickJsRuntime, analyze_formula};

use crate::catalog;
use crate::error::StorageError;

/// Validates and analyzes a candidate `FieldType::Formula` column configuration against the
/// current catalog, returning the enriched [`FormulaConfig`] (with resolved `volatile` flag and
/// static `dependencies`) after verifying DAG acyclicity.
pub(super) fn analyze_and_validate_formula_config(
    conn: &Connection,
    table_id: TableId,
    column_id: ColumnId,
    field_type: FieldType,
    config: &TypeConfig,
) -> Result<Option<FormulaConfig>, StorageError> {
    let Some(raw_cfg) = &config.formula else {
        if field_type == FieldType::Formula {
            return Err(StorageError::InvalidState {
                code: "formula_missing_config",
            });
        }
        return Ok(None);
    };
    if field_type != FieldType::Formula {
        return Err(StorageError::InvalidState {
            code: "formula_config_only_valid_on_formula_column",
        });
    }

    let catalog = catalog::load_catalog(conn)?;
    let analyzed = analyze_formula(
        &catalog,
        table_id,
        &raw_cfg.source,
        raw_cfg.result_type,
        raw_cfg.decimal_scale,
    )?;
    let _dag = FormulaDag::validate_candidate(&catalog, table_id, column_id, &analyzed.config)?;
    Ok(Some(analyzed.config))
}

/// Rejects switching a materialized formula to volatile when active materialized formulas
/// OR active 1-hop relation formulas depend on it (preventing stale downstream materialized
/// values and invalid cross-table/self-relation volatile formula references).
pub(super) fn ensure_no_materialized_formula_depends_on_column(
    conn: &Connection,
    table_id: TableId,
    column_id: ColumnId,
) -> Result<(), StorageError> {
    let catalog = catalog::load_catalog(conn)?;
    let dag = FormulaDag::from_catalog(&catalog)?;
    let dependents = dag.formulas_referencing_column(table_id, column_id);
    for dep_cid in dependents {
        if let Some(dep_col) = catalog
            .columns
            .iter()
            .find(|c| c.id == dep_cid && c.archived_at.is_none())
        {
            if !dag.is_volatile(dep_col.table_id, dep_col.id) {
                return Err(StorageError::InvalidState {
                    code: "formula_referenced_by_materialized_formula",
                });
            }
            if dep_col.type_config.formula.as_ref().is_some_and(|f| {
                f.dependencies.iter().any(|d| {
                    matches!(
                        d,
                        skra_model::FormulaDep::RelationColumn {
                            remote_table_id,
                            remote_column_id: Some(cid),
                            ..
                        } if *remote_table_id == table_id && *cid == column_id
                    )
                })
            }) {
                return Err(StorageError::InvalidState {
                    code: "formula_referenced_by_relation_formula",
                });
            }
        }
    }
    Ok(())
}

/// Validates a formula column for restore (temporarily simulating `table_id` as active if
/// restoring an archived table) and returns the freshly analyzed [`FormulaConfig`].
pub(super) fn validate_formula_column_for_restore(
    conn: &Connection,
    table_id: TableId,
    column_id: ColumnId,
    config: &TypeConfig,
) -> Result<FormulaConfig, StorageError> {
    let Some(raw_cfg) = &config.formula else {
        return Err(StorageError::InvalidState {
            code: "formula_missing_config",
        });
    };
    let mut catalog = catalog::load_catalog(conn)?;
    for t in &mut catalog.tables {
        if t.id == table_id {
            t.archived_at = None;
        }
    }
    for c in &mut catalog.columns {
        if c.table_id == table_id && c.id == column_id {
            c.archived_at = None;
        }
    }
    let analyzed = analyze_formula(
        &catalog,
        table_id,
        &raw_cfg.source,
        raw_cfg.result_type,
        raw_cfg.decimal_scale,
    )?;
    let _dag = FormulaDag::validate_candidate(&catalog, table_id, column_id, &analyzed.config)?;
    Ok(analyzed.config)
}

/// Rejects archiving, purging, renaming API name, or incompatible mutations on any column
/// actively referenced by a `FieldType::Formula` column.
pub(super) fn ensure_no_active_formula_depends_on_column(
    conn: &Connection,
    table_id: TableId,
    column_id: ColumnId,
) -> Result<(), StorageError> {
    let catalog = catalog::load_catalog(conn)?;
    let dag = FormulaDag::from_catalog(&catalog)?;
    if !dag
        .formulas_referencing_column(table_id, column_id)
        .is_empty()
    {
        return Err(StorageError::InvalidState {
            code: "column_referenced_by_formula",
        });
    }
    // If this column backs a relation referenced by any formula, block it as well.
    for rel in &catalog.relations {
        if rel.archived_at.is_none()
            && rel.source_table_id == table_id
            && rel.source_column_id == column_id
            && !dag.formulas_referencing_relation(rel.id).is_empty()
        {
            return Err(StorageError::InvalidState {
                code: "relation_referenced_by_formula",
            });
        }
    }
    Ok(())
}

/// Rejects archiving a relation actively referenced by any `FieldType::Formula` column.
pub(super) fn ensure_no_active_formula_depends_on_relation(
    conn: &Connection,
    relation_id: RelationId,
) -> Result<(), StorageError> {
    let catalog = catalog::load_catalog(conn)?;
    let dag = FormulaDag::from_catalog(&catalog)?;
    if !dag.formulas_referencing_relation(relation_id).is_empty() {
        return Err(StorageError::InvalidState {
            code: "relation_referenced_by_formula",
        });
    }
    Ok(())
}

/// Returns active formulas declared directly on `table_id` that reference `column_id` via
/// `FormulaDep::LocalColumn` (used to detect `row.<rel> ? 1 : 0` existence checks without
/// falsely matching unrelated reverse-relation `rel.*` formulas on other tables!).
fn active_local_formulas_referencing_column(
    catalog: &skra_model::CatalogSnapshot,
    table_id: TableId,
    column_id: ColumnId,
) -> Vec<ColumnId> {
    if !catalog
        .tables
        .iter()
        .any(|t| t.id == table_id && t.archived_at.is_none())
    {
        return Vec::new();
    }
    catalog
        .columns
        .iter()
        .filter(|c| {
            c.table_id == table_id
                && c.archived_at.is_none()
                && c.field_type == FieldType::Formula
                && c.type_config.formula.as_ref().is_some_and(|f| {
                    f.dependencies.iter().any(|d| {
                        matches!(
                            d,
                            skra_model::FormulaDep::LocalColumn { column_id: cid }
                                if *cid == column_id
                        )
                    })
                })
        })
        .map(|c| c.id)
        .collect()
}

/// Rejects archiving a table referenced by active formulas on other tables (including 1:N
/// relation existence checks like `row.customer ? 1 : 0` whose `active_relation` check requires
/// the target table to stay active).
pub(super) fn ensure_no_active_formula_depends_on_table(
    conn: &Connection,
    table_id: TableId,
) -> Result<(), StorageError> {
    let catalog = catalog::load_catalog(conn)?;
    let dag = FormulaDag::from_catalog(&catalog)?;
    if !dag.formulas_referencing_table(table_id).is_empty() {
        return Err(StorageError::InvalidState {
            code: "table_referenced_by_formula",
        });
    }
    for rel in &catalog.relations {
        if rel.archived_at.is_none()
            && rel.target_table_id == table_id
            && rel.source_table_id != table_id
            && !active_local_formulas_referencing_column(
                &catalog,
                rel.source_table_id,
                rel.source_column_id,
            )
            .is_empty()
        {
            return Err(StorageError::InvalidState {
                code: "table_referenced_by_formula",
            });
        }
    }
    Ok(())
}

/// Populates `report.affected_formulas` and `report.affected_scripts` for schema dry-runs.
pub(super) fn populate_preview_formula_script_impact(
    conn: &Connection,
    op: &SchemaOp,
    report: &mut SchemaImpactReport,
) -> Result<(), StorageError> {
    let catalog = catalog::load_catalog(conn)?;
    let dag = FormulaDag::from_catalog(&catalog)?;
    match op {
        SchemaOp::ArchiveColumn {
            table_id,
            column_id,
        }
        | SchemaOp::PurgeColumn {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::RenameColumnApi {
            table_id,
            column_id,
            ..
        }
        | SchemaOp::ChangeColumnType {
            table_id,
            column_id,
            ..
        } => {
            let mut formulas = dag.formulas_referencing_column(*table_id, *column_id);
            for rel in &catalog.relations {
                if rel.archived_at.is_none()
                    && rel.source_table_id == *table_id
                    && rel.source_column_id == *column_id
                {
                    for fcid in dag.formulas_referencing_relation(rel.id) {
                        if !formulas.contains(&fcid) {
                            formulas.push(fcid);
                        }
                    }
                }
            }
            report.affected_formulas = formulas;
            report.affected_scripts = catalog
                .scripts
                .iter()
                .filter(|s| s.archived_at.is_none() && s.table_id == Some(*table_id))
                .map(|s| s.id)
                .collect();
        }
        SchemaOp::UpdateColumnConfig {
            table_id,
            column_id,
            ..
        } => {
            report.affected_formulas = dag.formulas_referencing_column(*table_id, *column_id);
        }
        SchemaOp::ArchiveRelation { relation_id } => {
            let mut formulas = dag.formulas_referencing_relation(*relation_id);
            if let Some(rel) = catalog.relations.iter().find(|r| r.id == *relation_id) {
                for fcid in
                    dag.formulas_referencing_column(rel.source_table_id, rel.source_column_id)
                {
                    if !formulas.contains(&fcid) {
                        formulas.push(fcid);
                    }
                }
            }
            report.affected_formulas = formulas;
        }
        SchemaOp::ArchiveTable { table_id }
        | SchemaOp::PurgeTable { table_id, .. }
        | SchemaOp::RenameTableApi { table_id, .. } => {
            let mut formulas = dag.formulas_referencing_table(*table_id);
            for rel in &catalog.relations {
                if rel.archived_at.is_none()
                    && rel.target_table_id == *table_id
                    && rel.source_table_id != *table_id
                {
                    for fcid in active_local_formulas_referencing_column(
                        &catalog,
                        rel.source_table_id,
                        rel.source_column_id,
                    ) {
                        if !formulas.contains(&fcid) {
                            formulas.push(fcid);
                        }
                    }
                }
            }
            report.affected_formulas = formulas;
            report.affected_scripts = catalog
                .scripts
                .iter()
                .filter(|s| s.archived_at.is_none() && s.table_id == Some(*table_id))
                .map(|s| s.id)
                .collect();
        }
        _ => {}
    }
    Ok(())
}

/// Validates preconditions for `CreateScript`, `UpdateScript`, `SetScriptTrust`, `ArchiveScript`.
pub(super) fn validate_script_schema_op(
    conn: &Connection,
    op: &SchemaOp,
) -> Result<(), StorageError> {
    let rt = QuickJsRuntime::new();
    match op {
        SchemaOp::CreateScript {
            table_id,
            api_name,
            kind,
            trigger_event,
            source,
            ..
        } => {
            validate_script_kind_and_table(conn, *table_id, *kind, *trigger_event)?;
            rt.validate_script_syntax(source)?;
            let scope_bytes: &[u8] = table_id
                .as_ref()
                .map_or(&[0u8; 16], |t| t.as_bytes().as_slice());
            let dup: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM _skra_scripts
                    WHERE archived_at IS NULL
                      AND COALESCE(table_id, X'00000000000000000000000000000000') = ?1
                      AND lower(api_name) = lower(?2)
                 )",
                params![scope_bytes, api_name.as_str()],
                |r| r.get(0),
            )?;
            if dup {
                return Err(StorageError::DuplicateName {
                    name: api_name.as_str().to_owned(),
                });
            }
            Ok(())
        }
        SchemaOp::UpdateScript {
            script_id,
            trigger_event,
            source,
            ..
        } => {
            let existing = catalog::load_script(conn, *script_id)?;
            if existing.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "script_is_archived",
                });
            }
            validate_script_kind_and_table(conn, existing.table_id, existing.kind, *trigger_event)?;
            rt.validate_script_syntax(source)?;
            Ok(())
        }
        SchemaOp::SetScriptTrust { script_id, .. } | SchemaOp::ArchiveScript { script_id } => {
            let existing = catalog::load_script(conn, *script_id)?;
            if existing.archived_at.is_some() {
                return Err(StorageError::InvalidState {
                    code: "script_is_archived",
                });
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_script_kind_and_table(
    conn: &Connection,
    table_id: Option<TableId>,
    kind: ScriptKind,
    trigger_event: Option<TriggerEvent>,
) -> Result<(), StorageError> {
    if let Some(tid) = table_id {
        let tbl = catalog::load_table(conn, tid)?;
        if tbl.archived_at.is_some() {
            return Err(StorageError::InvalidState {
                code: "table_is_archived",
            });
        }
    }
    match kind {
        ScriptKind::Trigger => {
            if table_id.is_none() || trigger_event.is_none() {
                return Err(StorageError::InvalidState {
                    code: "trigger_requires_table_and_event",
                });
            }
        }
        ScriptKind::Action => {
            if trigger_event.is_some() {
                return Err(StorageError::InvalidState {
                    code: "action_cannot_have_trigger_event",
                });
            }
        }
    }
    Ok(())
}

/// Applies a script CRUD `SchemaOp` inside an active SQLite transaction, returning
/// `(table_id, canonical_op_with_resolved_id)`.
pub(super) fn apply_script_schema_op(
    tx: &Connection,
    op: &SchemaOp,
    ts: i64,
) -> Result<(Option<TableId>, Option<SchemaOp>), StorageError> {
    match op {
        SchemaOp::CreateScript {
            script_id,
            table_id,
            api_name,
            display_name,
            kind,
            trigger_event,
            source,
            trust_state,
            enabled,
        } => {
            let sid = script_id.unwrap_or_else(ScriptId::new_v7);
            tx.execute(
                "INSERT INTO _skra_scripts(
                    script_id, table_id, api_name, display_name, kind, trigger_event,
                    source, trust_state, enabled, created_at, updated_at, archived_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL)",
                params![
                    sid.as_bytes().as_slice(),
                    table_id.as_ref().map(|t| t.as_bytes().as_slice()),
                    api_name.as_str(),
                    display_name.as_str(),
                    kind.as_tag(),
                    trigger_event.map(TriggerEvent::as_tag),
                    source,
                    trust_state.as_tag(),
                    i64::from(*enabled),
                    ts,
                    ts,
                ],
            )?;
            let canon = SchemaOp::CreateScript {
                script_id: Some(sid),
                table_id: *table_id,
                api_name: api_name.clone(),
                display_name: display_name.clone(),
                kind: *kind,
                trigger_event: *trigger_event,
                source: source.clone(),
                trust_state: *trust_state,
                enabled: *enabled,
            };
            Ok((*table_id, Some(canon)))
        }
        SchemaOp::UpdateScript {
            script_id,
            display_name,
            trigger_event,
            source,
            enabled,
        } => {
            let existing = catalog::load_script(tx, *script_id)?;
            tx.execute(
                "UPDATE _skra_scripts
                 SET display_name = ?1, trigger_event = ?2, source = ?3, enabled = ?4, updated_at = ?5
                 WHERE script_id = ?6",
                params![
                    display_name.as_str(),
                    trigger_event.map(TriggerEvent::as_tag),
                    source,
                    i64::from(*enabled),
                    ts,
                    script_id.as_bytes().as_slice(),
                ],
            )?;
            Ok((existing.table_id, None))
        }
        SchemaOp::SetScriptTrust {
            script_id,
            trust_state,
        } => {
            let existing = catalog::load_script(tx, *script_id)?;
            tx.execute(
                "UPDATE _skra_scripts SET trust_state = ?1, updated_at = ?2 WHERE script_id = ?3",
                params![trust_state.as_tag(), ts, script_id.as_bytes().as_slice(),],
            )?;
            Ok((existing.table_id, None))
        }
        SchemaOp::ArchiveScript { script_id } => {
            let existing = catalog::load_script(tx, *script_id)?;
            tx.execute(
                "UPDATE _skra_scripts SET archived_at = ?1, updated_at = ?1 WHERE script_id = ?2",
                params![ts, script_id.as_bytes().as_slice()],
            )?;
            Ok((existing.table_id, None))
        }
        _ => Ok((None, None)),
    }
}
