//! On-demand viewport evaluation of volatile `FieldType::Formula` columns (`today()`, `now()`).
//!
//! Volatile formulas are never persisted in SQLite and are evaluated strictly for the returned
//! viewport rows (`<= MAX_PAGE_SIZE`) in topological DAG order using the caller's deterministic
//! [`QueryContext`], honoring live cancellation, remaining query timeout, chained local volatile
//! dependencies, and `QuerySpec::include_cell_issues`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;
use skra_model::{
    CatalogSnapshot, CellIssue, CellValue, ColumnDef, ColumnId, FieldType, FormulaDep, IssueId,
    IssueKind, IssueSeverity, QueryContext, Record, RecordId, RelationDirection, RelationKind,
    TableId,
};
use skra_script::{FormulaDag, QuickJsRuntime, ScriptCancelToken, ScriptError, ScriptLimits};
use skra_storage::codec::{build_formula_row_input, decode_sql_value, quote_ident};

use crate::error::QueryError;
use crate::executor::{QueryOptions, QueryRow};

/// Evaluates all projected volatile formula columns (plus any unprojected upstream local
/// volatile formula dependencies) in topological DAG order on the returned viewport `rows`.
///
/// No-op in O(1) when no volatile formula columns are projected.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn evaluate_volatile_formulas_for_page(
    conn: &Connection,
    catalog: &CatalogSnapshot,
    table_id: TableId,
    physical_cols: &[ColumnDef],
    rows: &mut [QueryRow],
    ctx: &QueryContext,
    opts: &QueryOptions,
    query_start: Instant,
    include_cell_issues: bool,
) -> Result<(), QueryError> {
    if rows.is_empty() {
        return Ok(());
    }

    let projected_volatile_ids: Vec<ColumnId> = physical_cols
        .iter()
        .filter(|c| {
            c.field_type == FieldType::Formula
                && c.type_config.formula.as_ref().is_some_and(|f| f.volatile)
        })
        .map(|c| c.id)
        .collect();

    if projected_volatile_ids.is_empty() {
        return Ok(());
    }

    let projected_set: HashSet<ColumnId> = projected_volatile_ids.iter().copied().collect();
    let dag = FormulaDag::from_catalog(catalog).map_err(|e| QueryError::IncompatiblePredicate {
        detail: format!("invalid formula DAG: {e}"),
    })?;
    let eval_order = dag.volatile_formulas_topo(table_id, &projected_volatile_ids);
    if eval_order.is_empty() {
        return Ok(());
    }

    let col_by_id: HashMap<ColumnId, &ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| c.table_id == table_id && c.archived_at.is_none())
        .map(|c| (c.id, c))
        .collect();

    // Share the caller's live `AtomicBool` so mid-batch cancellation interrupts QuickJS immediately!
    let script_cancel = opts
        .cancel_token
        .as_ref()
        .map(|t| ScriptCancelToken::from_arc(t.raw_flag()));

    // Only fetch full records from SQLite when the projected viewport row is missing a local
    // column required by one of the volatile formulas (eliminates 3*N N+1 queries on default views!).
    let mut required_local_cols: HashSet<ColumnId> = HashSet::new();
    for &cid in &eval_order {
        if let Some(&col) = col_by_id.get(&cid)
            && let Some(ref fcfg) = col.type_config.formula
        {
            for dep in &fcfg.dependencies {
                match dep {
                    FormulaDep::LocalColumn { column_id } if !eval_order.contains(column_id) => {
                        required_local_cols.insert(*column_id);
                    }
                    FormulaDep::RelationColumn {
                        relation_id,
                        direction: RelationDirection::Forward,
                        ..
                    } => {
                        if let Some(rel) = catalog
                            .relations
                            .iter()
                            .find(|r| r.id == *relation_id && r.archived_at.is_none())
                            && matches!(
                                rel.kind,
                                RelationKind::Reference1ToN | RelationKind::Composition1ToN
                            )
                        {
                            required_local_cols.insert(rel.source_column_id);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Batch-fetch all rows missing any required local column in a SINGLE SQL round-trip
    // instead of an N+1 per-row `load_record_readonly` loop.
    let missing_ids: Vec<RecordId> = rows
        .iter()
        .filter(|row| {
            required_local_cols
                .iter()
                .any(|cid| !row.record.values.contains_key(cid))
        })
        .map(|row| row.record.id)
        .collect();

    let mut reloaded_by_id = if missing_ids.is_empty() {
        HashMap::new()
    } else {
        batch_load_records_readonly(conn, catalog, table_id, &missing_ids)?
    };

    let mut full_records = Vec::with_capacity(rows.len());
    for row in rows.iter() {
        let full = reloaded_by_id
            .remove(&row.record.id)
            .unwrap_or_else(|| row.record.clone());
        full_records.push(full);
    }

    let rt = QuickJsRuntime::new();
    let base_limits = ScriptLimits::formula_default();
    let batch_deadline = if opts.timeout_ms > 0 {
        query_start.checked_add(std::time::Duration::from_millis(opts.timeout_ms))
    } else {
        None
    };

    for col_id in eval_order {
        if script_cancel
            .as_ref()
            .is_some_and(ScriptCancelToken::is_cancelled)
        {
            return Err(QueryError::Cancelled);
        }

        let Some(&col) = col_by_id.get(&col_id) else {
            continue;
        };
        let Some(ref fcfg) = col.type_config.formula else {
            continue;
        };

        // Enforce remaining `opts.timeout_ms` across the entire viewport batch.
        let mut limits = base_limits;
        if opts.timeout_ms > 0 {
            let elapsed_ms = u64::try_from(query_start.elapsed().as_millis()).unwrap_or(u64::MAX);
            let remaining = opts.timeout_ms.saturating_sub(elapsed_ms);
            if remaining == 0 {
                return Err(QueryError::Timeout {
                    timeout_ms: opts.timeout_ms,
                });
            }
            limits.timeout_ms = limits.timeout_ms.min(remaining).max(1);
        }

        let mut inputs = Vec::with_capacity(full_records.len());
        for rec in &full_records {
            inputs.push(build_formula_row_input(
                conn,
                catalog,
                table_id,
                rec,
                &fcfg.dependencies,
            )?);
        }

        let batch = rt
            .eval_formula_batch_with_deadline(
                &fcfg.source,
                &inputs,
                fcfg.result_type,
                fcfg.decimal_scale,
                ctx,
                limits,
                script_cancel.as_ref(),
                batch_deadline,
            )
            .map_err(|err| match err {
                ScriptError::Cancelled => QueryError::Cancelled,
                ScriptError::Timeout { timeout_ms } => QueryError::Timeout { timeout_ms },
                other => QueryError::IncompatiblePredicate {
                    detail: format!(
                        "volatile formula `{}` failed: {other}",
                        col.api_name.as_str()
                    ),
                },
            })?;

        for ((row, full_rec), outcome) in rows.iter_mut().zip(full_records.iter_mut()).zip(batch) {
            match outcome {
                Ok(val) => {
                    // Feed evaluated value into `full_rec` so chained volatile formulas see it!
                    full_rec.values.insert(col.id, val.clone());
                    if projected_set.contains(&col.id) {
                        row.record.values.insert(col.id, val);
                    }
                }
                Err(ScriptError::Cancelled) => return Err(QueryError::Cancelled),
                Err(ScriptError::Timeout { timeout_ms }) => {
                    return Err(QueryError::Timeout { timeout_ms });
                }
                Err(other) => {
                    full_rec.values.insert(col.id, CellValue::Null);
                    if projected_set.contains(&col.id) {
                        row.record.values.insert(col.id, CellValue::Null);
                        if include_cell_issues {
                            let details_json = serde_json::to_string(&serde_json::json!({
                                "message": other.to_string(),
                            }))
                            .unwrap_or_else(|_| "{}".to_owned());
                            row.issues.push(CellIssue {
                                id: IssueId::new_v7(),
                                table_id,
                                record_id: row.record.id,
                                column_id: col.id,
                                raw_value_json: "null".to_owned(),
                                issue_kind: IssueKind::FormulaError,
                                severity: IssueSeverity::Warning,
                                details_json,
                                created_at: ctx.now_utc_ms,
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

/// Fetches all requested `record_ids` (including soft-deleted rows) from `table_id` in a single
/// batched SQL `WHERE _id IN (?1, ?2, ...)` round-trip.
fn batch_load_records_readonly(
    conn: &Connection,
    catalog: &CatalogSnapshot,
    table_id: TableId,
    record_ids: &[RecordId],
) -> Result<HashMap<RecordId, Record>, QueryError> {
    if record_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let table = catalog
        .tables
        .iter()
        .find(|t| t.id == table_id)
        .ok_or(QueryError::TableNotFound(table_id))?;

    let cols: Vec<&ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| {
            c.table_id == table_id && c.archived_at.is_none() && c.field_type.has_physical_column()
        })
        .collect();

    let mut select_cols = Vec::with_capacity(4 + cols.len());
    select_cols.push("_id".to_owned());
    select_cols.push("_created_at".to_owned());
    select_cols.push("_updated_at".to_owned());
    select_cols.push("_deleted_at".to_owned());
    for c in &cols {
        select_cols.push(quote_ident(&c.physical_name));
    }

    let placeholders: Vec<String> = (1..=record_ids.len()).map(|i| format!("?{i}")).collect();
    let tbl_q = quote_ident(&table.physical_name);
    let sql = format!(
        "SELECT {} FROM {tbl_q} WHERE _id IN ({})",
        select_cols.join(", "),
        placeholders.join(", ")
    );
    let params: Vec<SqlValue> = record_ids
        .iter()
        .map(|rid| SqlValue::Blob(rid.as_bytes().to_vec()))
        .collect();

    let mut stmt = conn.prepare(&sql)?;
    let mut sql_rows = stmt.query(rusqlite::params_from_iter(params.iter()))?;
    let mut out = HashMap::with_capacity(record_ids.len());
    while let Some(r) = sql_rows.next()? {
        let id_bytes: Vec<u8> = r.get(0)?;
        let id = RecordId::from_slice(&id_bytes)?;
        let created_at: i64 = r.get(1)?;
        let updated_at: i64 = r.get(2)?;
        let deleted_at: Option<i64> = r.get(3)?;
        let mut values = BTreeMap::new();
        for (idx, col) in cols.iter().enumerate() {
            let sql_val: SqlValue = r.get(idx + 4)?;
            let decoded = decode_sql_value(sql_val, col.field_type, &col.type_config)?;
            values.insert(col.id, decoded);
        }
        out.insert(
            id,
            Record {
                id,
                table_id,
                created_at,
                updated_at,
                deleted_at,
                values,
            },
        );
    }
    Ok(out)
}
