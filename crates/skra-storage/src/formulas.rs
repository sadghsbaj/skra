//! Formula materialization, DAG-ordered incremental recomputation, 1-hop relation projection,
//! and graceful `FormulaError` issue logging for `skra-storage` (shared projection helper for `skra-query`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use rusqlite::{Connection, params};
use skra_model::{
    CatalogSnapshot, CellValue, ColumnDef, ColumnId, FieldType, FormulaDep, IsoDate, IssueKind,
    IssueSeverity, Locale, QueryContext, Record, RecordId, RelationDirection, RelationId,
    RelationKind, TableId,
};
use skra_script::{
    FormulaField, FormulaRelationInput, FormulaRowInput, MAX_FORMULA_REL_ROWS, QuickJsRuntime,
    ScriptLimits,
};

use crate::catalog::{self, now_ms};
use crate::convert::encode_cell_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::fts;
use crate::records;

/// Hard upper bound on rows recalculated by a single 1-hop cross-table mutation cascade.
pub const MAX_CASCADE_RECALC_ROWS: usize = 5_000;

/// Builds a UTC [`QueryContext`] for deterministic (non-volatile) formula materialization.
pub(crate) fn materialization_query_context() -> Result<QueryContext, StorageError> {
    let ms = now_ms();
    let days = i32::try_from(ms.div_euclid(86_400_000)).unwrap_or(0);
    let today = IsoDate::from_days_since_epoch(days)?;
    Ok(QueryContext::new(ms, today, 0, Locale::En))
}

struct RelGroup {
    dir: RelationDirection,
    remote_tid: TableId,
    col_filter: Option<HashSet<ColumnId>>,
}

/// Projects ONLY the columns and 1-hop relations declared in `deps` for `record` into a
/// [`FormulaRowInput`] (Soundness by Construction: formulas literally cannot read undeclared fields).
///
/// # Errors
/// Returns [`StorageError`] if loading related records fails.
#[allow(clippy::too_many_lines)]
pub fn build_formula_row_input(
    conn: &Connection,
    catalog: &CatalogSnapshot,
    table_id: TableId,
    record: &Record,
    deps: &[FormulaDep],
) -> Result<FormulaRowInput, StorageError> {
    let col_by_id: HashMap<ColumnId, &ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| c.archived_at.is_none())
        .map(|c| (c.id, c))
        .collect();

    let mut fields: Vec<FormulaField> = vec![
        ("_id".to_owned(), CellValue::Text(record.id.to_string())),
        (
            "_created_at".to_owned(),
            CellValue::DateTime(record.created_at),
        ),
        (
            "_updated_at".to_owned(),
            CellValue::DateTime(record.updated_at),
        ),
    ];

    let mut seen_local = HashSet::new();
    let mut local_1ton_cols: Vec<&ColumnDef> = Vec::new();
    let mut rel_groups: BTreeMap<(RelationId, u8), RelGroup> = BTreeMap::new();

    for dep in deps {
        match dep {
            FormulaDep::LocalColumn { column_id } => {
                if seen_local.insert(*column_id)
                    && let Some(col) = col_by_id.get(column_id)
                {
                    let val = record
                        .values
                        .get(column_id)
                        .cloned()
                        .unwrap_or(CellValue::Null);
                    // Forward 1:N relations are exposed via `relations` (full remote object when
                    // remote columns are read, or lightweight `{ _id }` / `null` for null-checks).
                    if col.field_type == FieldType::Relation1ToN {
                        local_1ton_cols.push(*col);
                    } else {
                        fields.push((col.api_name.as_str().to_owned(), val));
                    }
                }
            }
            FormulaDep::RelationColumn {
                relation_id,
                direction,
                remote_table_id,
                remote_column_id,
            } => {
                let dir_tag = match direction {
                    RelationDirection::Forward => 0,
                    RelationDirection::Reverse => 1,
                };
                let entry = rel_groups
                    .entry((*relation_id, dir_tag))
                    .or_insert_with(|| RelGroup {
                        dir: *direction,
                        remote_tid: *remote_table_id,
                        col_filter: Some(HashSet::new()),
                    });
                match remote_column_id {
                    Some(rcid) => {
                        if let Some(ref mut set) = entry.col_filter {
                            set.insert(*rcid);
                        }
                    }
                    None => {
                        // `None` means full remote row projection (e.g. `rel.<api>`).
                        entry.col_filter = None;
                    }
                }
            }
        }
    }

    let projected_forward_rels: HashSet<RelationId> = rel_groups
        .keys()
        .filter_map(|&(rid, dir_tag)| (dir_tag == 0).then_some(rid))
        .collect();
    let mut relations = Vec::with_capacity(rel_groups.len());
    for (
        (rel_id, _),
        RelGroup {
            dir,
            remote_tid,
            col_filter,
        },
    ) in rel_groups
    {
        let Some(rel) = catalog
            .relations
            .iter()
            .find(|r| r.id == rel_id && r.archived_at.is_none())
        else {
            continue;
        };
        let (rel_api_name, is_single) = match dir {
            RelationDirection::Forward => {
                let Some(src_col) = col_by_id.get(&rel.source_column_id) else {
                    continue;
                };
                (
                    src_col.api_name.as_str().to_owned(),
                    matches!(
                        rel.kind,
                        RelationKind::Reference1ToN | RelationKind::Composition1ToN
                    ),
                )
            }
            RelationDirection::Reverse => {
                let Some(ref rev) = rel.reverse_api_name else {
                    continue;
                };
                (rev.as_str().to_owned(), false)
            }
        };

        let remote_ids = load_related_record_ids(conn, catalog, rel, dir, table_id, record)?;
        let remote_cols: Vec<&ColumnDef> = catalog
            .columns
            .iter()
            .filter(|c| {
                c.table_id == remote_tid
                    && c.archived_at.is_none()
                    && c.field_type.has_physical_column()
                    && !matches!(c.field_type, FieldType::Rollup)
                    && col_filter.as_ref().is_none_or(|set| set.contains(&c.id))
            })
            .collect();

        let mut projected_rows = Vec::with_capacity(remote_ids.len());
        for rid in remote_ids {
            if let Some(remote_rec) = records::get_record(conn, remote_tid, rid, false)? {
                let mut rfields = Vec::with_capacity(remote_cols.len() + 3);
                rfields.push(("_id".to_owned(), CellValue::Text(remote_rec.id.to_string())));
                rfields.push((
                    "_created_at".to_owned(),
                    CellValue::DateTime(remote_rec.created_at),
                ));
                rfields.push((
                    "_updated_at".to_owned(),
                    CellValue::DateTime(remote_rec.updated_at),
                ));
                for rc in &remote_cols {
                    let v = remote_rec
                        .values
                        .get(&rc.id)
                        .cloned()
                        .unwrap_or(CellValue::Null);
                    rfields.push((rc.api_name.as_str().to_owned(), v));
                }
                projected_rows.push(rfields);
            }
        }

        relations.push(FormulaRelationInput {
            api_name: rel_api_name,
            single: is_single,
            rows: projected_rows,
        });
    }

    // Add lightweight `{ _id }` / `null` stubs for 1:N columns used purely as existence checks
    // (when no `RelationColumn` entry already populated that relation).
    for col in local_1ton_cols {
        let already_projected = col
            .type_config
            .relation_id
            .is_some_and(|rid| projected_forward_rels.contains(&rid));
        if !already_projected {
            let stub_rows = match record.values.get(&col.id) {
                Some(CellValue::Relation(target_rid)) => {
                    vec![vec![(
                        "_id".to_owned(),
                        CellValue::Text(target_rid.to_string()),
                    )]]
                }
                _ => Vec::new(),
            };
            relations.push(FormulaRelationInput {
                api_name: col.api_name.as_str().to_owned(),
                single: true,
                rows: stub_rows,
            });
        }
    }

    Ok(FormulaRowInput { fields, relations })
}

fn load_related_record_ids(
    conn: &Connection,
    catalog: &CatalogSnapshot,
    rel: &skra_model::RelationDef,
    dir: RelationDirection,
    _owner_table_id: TableId,
    record: &Record,
) -> Result<Vec<RecordId>, StorageError> {
    let lim = i64::try_from(MAX_FORMULA_REL_ROWS).unwrap_or(1_000);
    match (rel.kind, dir) {
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Forward,
        ) => {
            if let Some(CellValue::Relation(target_rid)) = record.values.get(&rel.source_column_id)
            {
                Ok(vec![*target_rid])
            } else {
                Ok(Vec::new())
            }
        }
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Reverse,
        ) => {
            let Some(src_tbl) = catalog.tables.iter().find(|t| t.id == rel.source_table_id) else {
                return Ok(Vec::new());
            };
            let Some(src_col) = catalog
                .columns
                .iter()
                .find(|c| c.id == rel.source_column_id)
            else {
                return Ok(Vec::new());
            };
            let tbl_q = quote_ident(&src_tbl.physical_name);
            let col_q = quote_ident(&src_col.physical_name);
            let mut stmt = conn.prepare(&format!(
                "SELECT _id FROM {tbl_q}
                 WHERE _deleted_at IS NULL AND {col_q} = ?1
                 ORDER BY _id ASC
                 LIMIT ?2"
            ))?;
            let mut rows = stmt.query(params![record.id.as_bytes().as_slice(), lim])?;
            let mut ids = Vec::new();
            while let Some(r) = rows.next()? {
                let b: Vec<u8> = r.get(0)?;
                ids.push(RecordId::from_slice(&b)?);
            }
            Ok(ids)
        }
        (RelationKind::ManyToMany, dir) => {
            let Some(ref jname) = rel.join_table_name else {
                return Ok(Vec::new());
            };
            let jq = quote_ident(jname);
            let (match_col, out_col) = match dir {
                RelationDirection::Forward => ("_source_id", "_target_id"),
                RelationDirection::Reverse => ("_target_id", "_source_id"),
            };
            let mut stmt = conn.prepare(&format!(
                "SELECT {out_col} FROM {jq}
                 WHERE _deleted_at IS NULL AND {match_col} = ?1
                 ORDER BY _sort_order ASC, {out_col} ASC
                 LIMIT ?2"
            ))?;
            let mut rows = stmt.query(params![record.id.as_bytes().as_slice(), lim])?;
            let mut ids = Vec::new();
            while let Some(r) = rows.next()? {
                let b: Vec<u8> = r.get(0)?;
                ids.push(RecordId::from_slice(&b)?);
            }
            Ok(ids)
        }
    }
}

/// Fast-path probe returning `false` when the database has zero active formula columns,
/// avoiding unnecessary catalog loads and DAG construction on every record mutation.
fn has_active_formula_columns(conn: &Connection) -> Result<bool, StorageError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM _skra_columns c
            JOIN _skra_tables t ON t.table_id = c.table_id
            WHERE c.field_type = 'formula'
              AND c.archived_at IS NULL
              AND t.archived_at IS NULL
         )",
        [],
        |r| r.get(0),
    )?;
    Ok(exists)
}

/// Incrementally recomputes materialized formula columns on a single active record in
/// topological DAG order inside an existing SQLite transaction.
///
/// Runtime JS errors never abort the mutation: the formula cell is set to `NULL` and a
/// structured `IssueKind::FormulaError` warning is upserted in `_skra_cell_issues`.
///
/// Returns `(soft_warnings_added, any_formula_changed)`.
pub(crate) fn recompute_record_formulas(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    changed_cols: Option<&[ColumnId]>,
    explicit_formula_cols: Option<&[ColumnId]>,
) -> Result<(u64, bool), StorageError> {
    if let Some(explicit) = explicit_formula_cols {
        if explicit.is_empty() {
            return Ok((0, false));
        }
    } else if !has_active_formula_columns(tx)? {
        return Ok((0, false));
    }

    let catalog = catalog::load_catalog(tx)?;
    let formula_cols: Vec<ColumnId> = if let Some(explicit) = explicit_formula_cols {
        explicit.to_vec()
    } else {
        let dag = skra_script::FormulaDag::from_catalog(&catalog)?;
        if let Some(changed) = changed_cols {
            dag.affected_local_formulas_topo(table_id, changed)
        } else {
            dag.all_materialized_formulas_topo(table_id)
        }
    };

    if formula_cols.is_empty() {
        return Ok((0, false));
    }

    let Some(table) = catalog
        .tables
        .iter()
        .find(|t| t.id == table_id && t.archived_at.is_none())
    else {
        return Ok((0, false));
    };
    let Some(mut rec) = records::get_record(tx, table_id, record_id, false)? else {
        return Ok((0, false));
    };

    let rt = QuickJsRuntime::new();
    let qctx = materialization_query_context()?;
    let limits = ScriptLimits::formula_default();
    let tbl_q = quote_ident(&table.physical_name);
    let mut warnings = 0u64;
    let mut changed_any = false;

    for f_cid in formula_cols {
        let Some(col) = catalog
            .columns
            .iter()
            .find(|c| c.table_id == table_id && c.id == f_cid && c.archived_at.is_none())
        else {
            continue;
        };
        let Some(ref fcfg) = col.type_config.formula else {
            continue;
        };
        if fcfg.volatile {
            continue;
        }

        let input = build_formula_row_input(tx, &catalog, table_id, &rec, &fcfg.dependencies)?;
        let col_q = quote_ident(&col.physical_name);

        match rt.eval_formula(
            &fcfg.source,
            &input,
            fcfg.result_type,
            fcfg.decimal_scale,
            &qctx,
            limits,
            None,
        ) {
            Ok(val) => {
                let sql_val = encode_cell_value(&val, FieldType::Formula, &col.type_config)
                    .map_err(|code| StorageError::CorruptedCatalog(format!("{code:?}")))?;
                tx.execute(
                    &format!("UPDATE {tbl_q} SET {col_q} = ?1 WHERE _id = ?2"),
                    params![sql_val, record_id.as_bytes().as_slice()],
                )?;
                clear_formula_error_issue(tx, table_id, record_id, f_cid)?;
                if rec.values.get(&f_cid) != Some(&val) {
                    changed_any = true;
                }
                rec.values.insert(f_cid, val);
            }
            Err(err) => {
                tx.execute(
                    &format!("UPDATE {tbl_q} SET {col_q} = NULL WHERE _id = ?1"),
                    params![record_id.as_bytes().as_slice()],
                )?;
                upsert_formula_error_issue(tx, table_id, record_id, f_cid, &err.to_string())?;
                rec.values.insert(f_cid, CellValue::Null);
                warnings = warnings.saturating_add(1);
                changed_any = true;
            }
        }
    }

    Ok((warnings, changed_any))
}

/// Batch-backfills one or more materialized formula columns across all active rows of `table_id`
/// in topological order (compiles each formula once per table via `eval_formula_batch`).
#[allow(clippy::too_many_lines)]
pub(crate) fn backfill_table_formulas(
    tx: &Connection,
    table_id: TableId,
    seed_formula_cols: &[ColumnId],
) -> Result<u64, StorageError> {
    if seed_formula_cols.is_empty() || !has_active_formula_columns(tx)? {
        return Ok(0);
    }
    let catalog = catalog::load_catalog(tx)?;
    let dag = skra_script::FormulaDag::from_catalog(&catalog)?;

    // Expand seeds to include transitive downstream materialized formulas in topological order!
    let mut seen = HashSet::new();
    for &c in seed_formula_cols {
        seen.insert(c);
    }
    for dep in dag.affected_local_formulas_topo(table_id, seed_formula_cols) {
        seen.insert(dep);
    }
    let ordered: Vec<ColumnId> = dag
        .all_materialized_formulas_topo(table_id)
        .into_iter()
        .filter(|cid| seen.contains(cid))
        .collect();
    if ordered.is_empty() {
        return Ok(0);
    }

    let Some(table) = catalog
        .tables
        .iter()
        .find(|t| t.id == table_id && t.archived_at.is_none())
    else {
        return Ok(0);
    };
    let tbl_q = quote_ident(&table.physical_name);

    // Null out materialized formula values on soft-deleted rows first so changing `result_type`
    // never leaves stale incompatible values that break `get_record(..., true)` or `RestoreRecord`.
    for &f_cid in &ordered {
        if let Some(col) = catalog
            .columns
            .iter()
            .find(|c| c.table_id == table_id && c.id == f_cid && c.archived_at.is_none())
            && col
                .type_config
                .formula
                .as_ref()
                .is_some_and(|f| !f.volatile)
        {
            let col_q = quote_ident(&col.physical_name);
            tx.execute(
                &format!("UPDATE {tbl_q} SET {col_q} = NULL WHERE _deleted_at IS NOT NULL"),
                [],
            )?;
        }
    }

    let mut stmt = tx.prepare(&format!(
        "SELECT _id FROM {tbl_q} WHERE _deleted_at IS NULL ORDER BY _id ASC"
    ))?;
    let mut rows = stmt.query([])?;
    let mut active_ids = Vec::new();
    while let Some(r) = rows.next()? {
        let b: Vec<u8> = r.get(0)?;
        active_ids.push(RecordId::from_slice(&b)?);
    }
    drop(rows);
    drop(stmt);

    if active_ids.is_empty() {
        fts::rebuild_table_fts(tx, table_id)?;
        return Ok(0);
    }

    let rt = QuickJsRuntime::new();
    let qctx = materialization_query_context()?;
    let limits = ScriptLimits::formula_default();
    let backfill_deadline = Instant::now().checked_add(Duration::from_secs(30));
    let mut total_warnings = 0u64;

    for f_cid in ordered {
        let Some(col) = catalog
            .columns
            .iter()
            .find(|c| c.table_id == table_id && c.id == f_cid && c.archived_at.is_none())
        else {
            continue;
        };
        let Some(ref fcfg) = col.type_config.formula else {
            continue;
        };
        if fcfg.volatile {
            continue;
        }

        let mut batch_inputs = Vec::with_capacity(active_ids.len());
        for &rid in &active_ids {
            if let Some(rec) = records::get_record(tx, table_id, rid, false)? {
                batch_inputs.push((
                    rid,
                    build_formula_row_input(tx, &catalog, table_id, &rec, &fcfg.dependencies)?,
                ));
            }
        }
        let inputs_only: Vec<FormulaRowInput> =
            batch_inputs.iter().map(|(_, inp)| inp.clone()).collect();
        let outcomes = rt.eval_formula_batch_with_deadline(
            &fcfg.source,
            &inputs_only,
            fcfg.result_type,
            fcfg.decimal_scale,
            &qctx,
            limits,
            None,
            backfill_deadline,
        )?;

        let col_q = quote_ident(&col.physical_name);
        for ((rid, _), outcome) in batch_inputs.into_iter().zip(outcomes) {
            match outcome {
                Ok(val) => {
                    let sql_val = encode_cell_value(&val, FieldType::Formula, &col.type_config)
                        .map_err(|code| StorageError::CorruptedCatalog(format!("{code:?}")))?;
                    tx.execute(
                        &format!("UPDATE {tbl_q} SET {col_q} = ?1 WHERE _id = ?2"),
                        params![sql_val, rid.as_bytes().as_slice()],
                    )?;
                    clear_formula_error_issue(tx, table_id, rid, f_cid)?;
                }
                Err(err) => {
                    tx.execute(
                        &format!("UPDATE {tbl_q} SET {col_q} = NULL WHERE _id = ?1"),
                        params![rid.as_bytes().as_slice()],
                    )?;
                    upsert_formula_error_issue(tx, table_id, rid, f_cid, &err.to_string())?;
                    total_warnings = total_warnings.saturating_add(1);
                }
            }
        }
    }

    // Re-sync FTS5 for all active rows whose materialized formulas were backfilled.
    fts::rebuild_table_fts(tx, table_id)?;
    Ok(total_warnings)
}

/// Backfills all active materialized local AND 1-hop cross-table formulas depending on
/// `(table_id, column_id)` (used after rebuild `UpdateColumnConfig` or formula definition edits).
pub(crate) fn backfill_dependent_formulas_for_column(
    tx: &Connection,
    table_id: TableId,
    column_id: ColumnId,
    include_local: bool,
) -> Result<u64, StorageError> {
    if !has_active_formula_columns(tx)? {
        return Ok(0);
    }
    let catalog = catalog::load_catalog(tx)?;
    let dag = skra_script::FormulaDag::from_catalog(&catalog)?;
    let mut warnings = 0u64;

    if include_local {
        let local_targets = dag.affected_local_formulas_topo(table_id, &[column_id]);
        if !local_targets.is_empty() {
            warnings =
                warnings.saturating_add(backfill_table_formulas(tx, table_id, &local_targets)?);
        }
    }

    let cross_targets = dag.affected_cross_table_formulas(table_id, Some(&[column_id]));
    for target in cross_targets {
        warnings = warnings.saturating_add(backfill_table_formulas(
            tx,
            target.formula_table_id,
            &target.formula_columns,
        )?);
    }

    Ok(warnings)
}

/// Propagates 1-hop cross-table materialized formula recalculations after a record in
/// `mutated_table_id` is inserted, updated, soft-deleted, restored, or linked/unlinked.
#[allow(clippy::too_many_lines)]
pub(crate) fn recompute_cross_table_formulas(
    tx: &Connection,
    mutated_table_id: TableId,
    mutated_record_id: RecordId,
    changed_cols: Option<&[ColumnId]>,
    extra_target_rows: &[(TableId, RecordId)],
) -> Result<u64, StorageError> {
    if !has_active_formula_columns(tx)? {
        return Ok(0);
    }
    let catalog = catalog::load_catalog(tx)?;
    let dag = skra_script::FormulaDag::from_catalog(&catalog)?;
    let targets = dag.affected_cross_table_formulas(mutated_table_id, changed_cols);
    if targets.is_empty() {
        return Ok(0);
    }

    let rt = QuickJsRuntime::new();
    let qctx = materialization_query_context()?;
    let limits = ScriptLimits::formula_default();
    let batch_deadline = Instant::now().checked_add(Duration::from_millis(5_000));
    let mut warnings = 0u64;
    let lim = i64::try_from(MAX_CASCADE_RECALC_ROWS).unwrap_or(5_000);

    for target in targets {
        let Some(rel) = catalog
            .relations
            .iter()
            .find(|r| r.id == target.relation_id && r.archived_at.is_none())
        else {
            continue;
        };
        let Some(formula_table) = catalog
            .tables
            .iter()
            .find(|t| t.id == target.formula_table_id && t.archived_at.is_none())
        else {
            continue;
        };

        let mut affected_rids: Vec<RecordId> = Vec::new();
        let mut seen = HashSet::new();

        for &(etid, erid) in extra_target_rows {
            if etid == target.formula_table_id && seen.insert(erid) {
                affected_rids.push(erid);
            }
        }

        let queried = find_referencing_formula_rows(
            tx,
            &catalog,
            rel,
            target.direction,
            mutated_record_id,
            lim,
        )?;
        for rid in queried {
            if affected_rids.len() >= MAX_CASCADE_RECALC_ROWS {
                break;
            }
            if seen.insert(rid) {
                affected_rids.push(rid);
            }
        }

        if affected_rids.is_empty() {
            continue;
        }

        let mut active_recs: Vec<Record> = Vec::with_capacity(affected_rids.len());
        for rid in affected_rids {
            if let Some(rec) = records::get_record(tx, target.formula_table_id, rid, false)? {
                active_recs.push(rec);
            }
        }
        if active_recs.is_empty() {
            continue;
        }

        let tbl_q = quote_ident(&formula_table.physical_name);
        let mut changed_rids: HashSet<RecordId> = HashSet::new();

        for &f_cid in &target.formula_columns {
            let Some(col) = catalog.columns.iter().find(|c| {
                c.table_id == target.formula_table_id && c.id == f_cid && c.archived_at.is_none()
            }) else {
                continue;
            };
            let Some(ref fcfg) = col.type_config.formula else {
                continue;
            };
            if fcfg.volatile {
                continue;
            }

            let mut inputs = Vec::with_capacity(active_recs.len());
            for rec in &active_recs {
                inputs.push(build_formula_row_input(
                    tx,
                    &catalog,
                    target.formula_table_id,
                    rec,
                    &fcfg.dependencies,
                )?);
            }

            let outcomes = rt.eval_formula_batch_with_deadline(
                &fcfg.source,
                &inputs,
                fcfg.result_type,
                fcfg.decimal_scale,
                &qctx,
                limits,
                None,
                batch_deadline,
            )?;

            let col_q = quote_ident(&col.physical_name);
            let mut upd_stmt =
                tx.prepare(&format!("UPDATE {tbl_q} SET {col_q} = ?1 WHERE _id = ?2"))?;
            let mut null_stmt =
                tx.prepare(&format!("UPDATE {tbl_q} SET {col_q} = NULL WHERE _id = ?1"))?;

            for (rec, outcome) in active_recs.iter_mut().zip(outcomes) {
                match outcome {
                    Ok(val) => {
                        let sql_val = encode_cell_value(&val, FieldType::Formula, &col.type_config)
                            .map_err(|code| StorageError::CorruptedCatalog(format!("{code:?}")))?;
                        upd_stmt.execute(params![sql_val, rec.id.as_bytes().as_slice()])?;
                        clear_formula_error_issue(tx, target.formula_table_id, rec.id, f_cid)?;
                        if rec.values.get(&f_cid) != Some(&val) {
                            changed_rids.insert(rec.id);
                        }
                        rec.values.insert(f_cid, val);
                    }
                    Err(err) => {
                        null_stmt.execute(params![rec.id.as_bytes().as_slice()])?;
                        upsert_formula_error_issue(
                            tx,
                            target.formula_table_id,
                            rec.id,
                            f_cid,
                            &err.to_string(),
                        )?;
                        rec.values.insert(f_cid, CellValue::Null);
                        warnings = warnings.saturating_add(1);
                        changed_rids.insert(rec.id);
                    }
                }
            }
        }

        for rid in changed_rids {
            fts::upsert_record_fts(tx, target.formula_table_id, rid)?;
        }
    }

    Ok(warnings)
}

fn find_referencing_formula_rows(
    tx: &Connection,
    catalog: &CatalogSnapshot,
    rel: &skra_model::RelationDef,
    formula_direction: RelationDirection,
    mutated_record_id: RecordId,
    limit: i64,
) -> Result<Vec<RecordId>, StorageError> {
    match (rel.kind, formula_direction) {
        // Formula table is `source_table` with FK column pointing at `mutated_record_id` in `target_table`.
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Forward,
        ) => {
            let Some(src_tbl) = catalog.tables.iter().find(|t| t.id == rel.source_table_id) else {
                return Ok(Vec::new());
            };
            let Some(src_col) = catalog
                .columns
                .iter()
                .find(|c| c.id == rel.source_column_id)
            else {
                return Ok(Vec::new());
            };
            let tbl_q = quote_ident(&src_tbl.physical_name);
            let col_q = quote_ident(&src_col.physical_name);
            let mut stmt = tx.prepare(&format!(
                "SELECT _id FROM {tbl_q}
                 WHERE _deleted_at IS NULL AND {col_q} = ?1
                 LIMIT ?2"
            ))?;
            let mut rows = stmt.query(params![mutated_record_id.as_bytes().as_slice(), limit])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let b: Vec<u8> = r.get(0)?;
                out.push(RecordId::from_slice(&b)?);
            }
            Ok(out)
        }
        // Formula table is `target_table` (reverse); mutated record in `source_table` holds FK to formula row!
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Reverse,
        ) => {
            let Some(src_tbl) = catalog.tables.iter().find(|t| t.id == rel.source_table_id) else {
                return Ok(Vec::new());
            };
            let Some(src_col) = catalog
                .columns
                .iter()
                .find(|c| c.id == rel.source_column_id)
            else {
                return Ok(Vec::new());
            };
            let tbl_q = quote_ident(&src_tbl.physical_name);
            let col_q = quote_ident(&src_col.physical_name);
            let mut stmt = tx.prepare(&format!(
                "SELECT {col_q} FROM {tbl_q} WHERE _id = ?1 AND {col_q} IS NOT NULL"
            ))?;
            let mut rows = stmt.query(params![mutated_record_id.as_bytes().as_slice()])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let b: Vec<u8> = r.get(0)?;
                out.push(RecordId::from_slice(&b)?);
            }
            Ok(out)
        }
        (RelationKind::ManyToMany, dir) => {
            let Some(ref jname) = rel.join_table_name else {
                return Ok(Vec::new());
            };
            let jq = quote_ident(jname);
            let (mutated_col, formula_col) = match dir {
                RelationDirection::Forward => ("_target_id", "_source_id"),
                RelationDirection::Reverse => ("_source_id", "_target_id"),
            };
            let mut stmt = tx.prepare(&format!(
                "SELECT {formula_col} FROM {jq}
                 WHERE _deleted_at IS NULL AND {mutated_col} = ?1
                 LIMIT ?2"
            ))?;
            let mut rows = stmt.query(params![mutated_record_id.as_bytes().as_slice(), limit])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let b: Vec<u8> = r.get(0)?;
                out.push(RecordId::from_slice(&b)?);
            }
            Ok(out)
        }
    }
}

fn clear_formula_error_issue(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
) -> Result<(), StorageError> {
    tx.execute(
        "DELETE FROM _skra_cell_issues
         WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3 AND issue_kind = 'formula_error'",
        params![
            table_id.as_bytes().as_slice(),
            record_id.as_bytes().as_slice(),
            column_id.as_bytes().as_slice(),
        ],
    )?;
    Ok(())
}

fn upsert_formula_error_issue(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    column_id: ColumnId,
    message: &str,
) -> Result<(), StorageError> {
    let details_json = serde_json::to_string(&serde_json::json!({ "message": message }))?;
    catalog::upsert_cell_issue(
        tx,
        table_id,
        record_id,
        column_id,
        "null",
        IssueKind::FormulaError,
        IssueSeverity::Warning,
        &details_json,
    )
}
