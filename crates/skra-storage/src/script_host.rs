//! Transactional Stage-2 action script and trigger host bridging `skra-script::ScriptDbHost`
//! directly onto an active SQLite transaction with unified Undo and re-entrancy protection.

use std::collections::BTreeMap;

use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Map as JsonMap, Value as JsonValue};
use skra_model::{
    BlobHash, CellValue, ColumnDef, ColumnId, Decimal, FieldType, IsoDate, QueryContext, RecordId,
    ScriptId, ScriptKind, ScriptTrust, TableId, TriggerEvent,
};
use skra_script::{
    DEFAULT_MAX_TRIGGERS_PER_TX, MAX_SCRIPT_OPS_PER_RUN, MAX_TRIGGER_DEPTH, ScriptCancelToken,
    ScriptDbHost, ScriptError, ScriptExecutionBudget, ScriptLimits, run_action_script_with_budget,
};

use crate::catalog;
use crate::error::StorageError;
use crate::formulas::materialization_query_context;
use crate::records;
use crate::undo::{UndoAction, record_undo_tx};

/// Runs a persisted Stage-2 `ScriptKind::Action` script inside a single atomic SQLite
/// transaction (`BEGIN IMMEDIATE`).
///
/// Any JS error, timeout, memory limit, op-count overflow, trigger re-entrancy overflow, or
/// Hard validation failure rolls back every single database mutation atomically. On success,
/// all mutations share a single atomic Undo entry.
pub(crate) fn run_action_script_tx(
    conn: &mut Connection,
    script_id: ScriptId,
    input: &JsonValue,
    qctx: &QueryContext,
    cancel_token: Option<&ScriptCancelToken>,
) -> Result<JsonValue, StorageError> {
    execute_action_script_tx(conn, script_id, input, qctx, cancel_token, false)
}

/// Simulates a persisted Stage-2 `ScriptKind::Action` script inside a `BEGIN IMMEDIATE`
/// transaction and rolls back all database mutations unconditionally, returning the script's
/// JSON output without persisting any writes.
pub(crate) fn dry_run_action_script_tx(
    conn: &mut Connection,
    script_id: ScriptId,
    input: &JsonValue,
    qctx: &QueryContext,
    cancel_token: Option<&ScriptCancelToken>,
) -> Result<JsonValue, StorageError> {
    execute_action_script_tx(conn, script_id, input, qctx, cancel_token, true)
}

fn execute_action_script_tx(
    conn: &mut Connection,
    script_id: ScriptId,
    input: &JsonValue,
    qctx: &QueryContext,
    cancel_token: Option<&ScriptCancelToken>,
    dry_run: bool,
) -> Result<JsonValue, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let script = catalog::load_script(&tx, script_id)?;
    if script.archived_at.is_some() || !script.enabled {
        return Err(StorageError::InvalidState {
            code: "script_not_active",
        });
    }
    if script.kind != ScriptKind::Action {
        return Err(StorageError::InvalidState {
            code: "script_is_not_action",
        });
    }
    if script.trust_state != ScriptTrust::Trusted {
        return Err(StorageError::Script(ScriptError::UntrustedScript));
    }
    if let Some(tid) = script.table_id {
        let tbl = catalog::load_table(&tx, tid)?;
        if tbl.archived_at.is_some() {
            return Err(StorageError::InvalidState {
                code: "table_is_archived",
            });
        }
    }

    let mut forward_actions = Vec::new();
    let mut inverse_actions = Vec::new();
    let mut soft_warnings = 0u64;

    let limits = ScriptLimits::action_default();
    let budget = ScriptExecutionBudget::new(
        limits,
        MAX_SCRIPT_OPS_PER_RUN,
        DEFAULT_MAX_TRIGGERS_PER_TX,
        cancel_token.cloned(),
    );

    let mut host = TxScriptHost {
        tx: &tx,
        forward: &mut forward_actions,
        inverse: &mut inverse_actions,
        soft_warnings: &mut soft_warnings,
        trigger_depth: 0,
        op_seq: 0,
        budget: budget.clone(),
    };

    let ret = run_action_script_with_budget(&script, input, qctx, limits, &budget, &mut host)?;

    if dry_run {
        tx.rollback()?;
    } else {
        if !forward_actions.is_empty() || !inverse_actions.is_empty() {
            inverse_actions.reverse();
            let _ = record_undo_tx(&tx, "script.action", &forward_actions, &inverse_actions)?;
        }
        tx.commit()?;
    }
    Ok(ret)
}

/// Fires all active, enabled, **Trusted** `ScriptKind::Trigger` scripts matching
/// `(table_id, event)` inside the caller's active SQLite transaction.
///
/// Untrusted triggers (e.g. from imported templates) are safely skipped until explicitly approved.
/// Exceeding [`MAX_TRIGGER_DEPTH`] or the shared [`ScriptExecutionBudget`] aborts so the entire
/// transaction rolls back cleanly.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fire_record_triggers(
    tx: &Connection,
    table_id: TableId,
    record_id: RecordId,
    event: TriggerEvent,
    forward: &mut Vec<UndoAction>,
    inverse: &mut Vec<UndoAction>,
    soft_warnings: &mut u64,
    trigger_depth: usize,
    budget: Option<&ScriptExecutionBudget>,
) -> Result<(), StorageError> {
    let scripts = catalog::load_active_trusted_triggers(tx, table_id, event)?;
    if scripts.is_empty() {
        return Ok(());
    }
    if trigger_depth >= MAX_TRIGGER_DEPTH {
        return Err(StorageError::Script(
            ScriptError::TriggerReentrancyExceeded {
                max_depth: MAX_TRIGGER_DEPTH,
            },
        ));
    }

    let limits = ScriptLimits::action_default();
    let owned_budget;
    let active_budget = if let Some(b) = budget {
        b
    } else {
        owned_budget = ScriptExecutionBudget::new(
            limits,
            MAX_SCRIPT_OPS_PER_RUN,
            DEFAULT_MAX_TRIGGERS_PER_TX,
            None,
        );
        &owned_budget
    };

    let qctx = materialization_query_context()?;
    let table = catalog::load_table(tx, table_id)?;
    let input = serde_json::json!({
        "event": event.as_tag(),
        "table": table.api_name.as_str(),
        "record_id": record_id.to_string(),
    });

    for script in &scripts {
        active_budget.try_enter_trigger()?;
        let mut host = TxScriptHost {
            tx,
            forward,
            inverse,
            soft_warnings,
            trigger_depth: trigger_depth + 1,
            op_seq: 0,
            budget: active_budget.clone(),
        };
        let _ =
            run_action_script_with_budget(script, &input, &qctx, limits, active_budget, &mut host)?;
    }

    Ok(())
}

struct TxScriptHost<'tx, 'acc> {
    tx: &'tx Connection,
    forward: &'acc mut Vec<UndoAction>,
    inverse: &'acc mut Vec<UndoAction>,
    soft_warnings: &'acc mut u64,
    trigger_depth: usize,
    op_seq: usize,
    budget: ScriptExecutionBudget,
}

impl TxScriptHost<'_, '_> {
    /// Executes a single mutating host callback inside a nested SQLite `SAVEPOINT` so
    /// catching a JS error (`try { db.softDelete(...) } catch (e) {}`) never leaks partial
    /// writes or orphan Undo actions into the surrounding transaction.
    fn with_savepoint<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, StorageError>,
    ) -> Result<T, ScriptError> {
        self.op_seq = self.op_seq.saturating_add(1);
        let sp = format!("skra_host_op_{}_{}", self.trigger_depth, self.op_seq);
        let fwd_len = self.forward.len();
        let inv_len = self.inverse.len();
        let prev_sw = *self.soft_warnings;

        self.tx
            .execute_batch(&format!("SAVEPOINT {sp};"))
            .map_err(|e| ScriptError::HostError(e.to_string()))?;

        match f(self) {
            Ok(val) => {
                self.tx
                    .execute_batch(&format!("RELEASE SAVEPOINT {sp};"))
                    .map_err(|e| ScriptError::HostError(e.to_string()))?;
                Ok(val)
            }
            Err(err) => {
                let _ = self.tx.execute_batch(&format!(
                    "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp};"
                ));
                self.forward.truncate(fwd_len);
                self.inverse.truncate(inv_len);
                *self.soft_warnings = prev_sw;
                Err(storage_err_to_script_err(err))
            }
        }
    }
}

impl ScriptDbHost for TxScriptHost<'_, '_> {
    fn get_record(
        &mut self,
        table_api: &str,
        record_id: RecordId,
    ) -> Result<Option<JsonValue>, ScriptError> {
        let (table_id, cols) = resolve_active_table_by_api(self.tx, table_api)?;
        let rec_opt = records::get_record(self.tx, table_id, record_id, false)
            .map_err(|e| ScriptError::HostError(e.to_string()))?;
        let Some(rec) = rec_opt else {
            return Ok(None);
        };
        let mut obj = JsonMap::new();
        obj.insert("_id".to_owned(), JsonValue::String(rec.id.to_string()));
        obj.insert("_created_at".to_owned(), JsonValue::from(rec.created_at));
        obj.insert("_updated_at".to_owned(), JsonValue::from(rec.updated_at));
        for col in &cols {
            if let Some(val) = rec.values.get(&col.id) {
                obj.insert(col.api_name.as_str().to_owned(), cell_to_script_json(val));
            }
        }
        Ok(Some(JsonValue::Object(obj)))
    }

    fn insert_record(
        &mut self,
        table_api: &str,
        values: JsonMap<String, JsonValue>,
    ) -> Result<RecordId, ScriptError> {
        let (table_id, cols) = resolve_active_table_by_api(self.tx, table_api)?;
        let typed = map_json_to_typed_cells(&cols, &values)?;
        self.with_savepoint(|host| {
            let budget = host.budget.clone();
            let (rid, sw) = records::insert_record_with_budget_in_tx(
                host.tx,
                table_id,
                None,
                &typed,
                host.forward,
                host.inverse,
                host.trigger_depth,
                Some(&budget),
            )?;
            *host.soft_warnings = host.soft_warnings.saturating_add(sw);
            Ok(rid)
        })
    }

    fn update_record(
        &mut self,
        table_api: &str,
        record_id: RecordId,
        patch: JsonMap<String, JsonValue>,
    ) -> Result<(), ScriptError> {
        let (table_id, cols) = resolve_active_table_by_api(self.tx, table_api)?;
        let typed = map_json_to_typed_cells(&cols, &patch)?;
        self.with_savepoint(|host| {
            let budget = host.budget.clone();
            let sw = records::update_record_with_budget_in_tx(
                host.tx,
                table_id,
                record_id,
                &typed,
                host.forward,
                host.inverse,
                host.trigger_depth,
                Some(&budget),
            )?;
            *host.soft_warnings = host.soft_warnings.saturating_add(sw);
            Ok(())
        })
    }

    fn soft_delete_record(
        &mut self,
        table_api: &str,
        record_id: RecordId,
    ) -> Result<(), ScriptError> {
        let (table_id, _) = resolve_active_table_by_api(self.tx, table_api)?;
        self.with_savepoint(|host| {
            let budget = host.budget.clone();
            let sw = records::soft_delete_record_with_budget_in_tx(
                host.tx,
                table_id,
                record_id,
                host.forward,
                host.inverse,
                host.trigger_depth,
                Some(&budget),
            )?;
            *host.soft_warnings = host.soft_warnings.saturating_add(sw);
            Ok(())
        })
    }
}

fn storage_err_to_script_err(err: StorageError) -> ScriptError {
    match err {
        StorageError::Script(se) => se,
        other => ScriptError::HostError(other.to_string()),
    }
}

fn resolve_active_table_by_api(
    tx: &Connection,
    table_api: &str,
) -> Result<(TableId, Vec<ColumnDef>), ScriptError> {
    let tables = catalog::load_all_tables(tx).map_err(|e| ScriptError::HostError(e.to_string()))?;
    let Some(tbl) = tables
        .into_iter()
        .find(|t| t.archived_at.is_none() && t.api_name.as_str() == table_api)
    else {
        return Err(ScriptError::HostError(format!(
            "unknown active table `{table_api}`"
        )));
    };
    let cols: Vec<ColumnDef> = catalog::load_table_columns(tx, tbl.id)
        .map_err(|e| ScriptError::HostError(e.to_string()))?
        .into_iter()
        .filter(|c| c.archived_at.is_none())
        .collect();
    Ok((tbl.id, cols))
}

fn map_json_to_typed_cells(
    cols: &[ColumnDef],
    map: &JsonMap<String, JsonValue>,
) -> Result<BTreeMap<ColumnId, CellValue>, ScriptError> {
    let mut out = BTreeMap::new();
    for (key, val) in map {
        let Some(col) = cols.iter().find(|c| c.api_name.as_str() == key) else {
            return Err(ScriptError::HostError(format!("unknown column `{key}`")));
        };
        out.insert(col.id, script_json_to_cell(col, val)?);
    }
    Ok(out)
}

fn cell_to_script_json(val: &CellValue) -> JsonValue {
    match val {
        CellValue::Null => JsonValue::Null,
        CellValue::Text(s) | CellValue::SingleSelect(s) => JsonValue::String(s.clone()),
        CellValue::Integer(n) | CellValue::DateTime(n) | CellValue::Duration(n) => {
            JsonValue::from(*n)
        }
        CellValue::Decimal(d) => JsonValue::String(d.to_string()),
        CellValue::Float(f) => JsonValue::from(*f),
        CellValue::Boolean(b) => JsonValue::Bool(*b),
        CellValue::Date(d) => JsonValue::String(d.to_string()),
        CellValue::MultiSelect(ids) => {
            JsonValue::Array(ids.iter().map(|s| JsonValue::String(s.clone())).collect())
        }
        CellValue::Relation(rid) => JsonValue::String(rid.to_string()),
        CellValue::Attachments(hs) => {
            JsonValue::Array(hs.iter().map(|h| JsonValue::String(h.to_hex())).collect())
        }
        CellValue::Json(v) => v.clone(),
    }
}

#[allow(clippy::too_many_lines)]
fn script_json_to_cell(col: &ColumnDef, val: &JsonValue) -> Result<CellValue, ScriptError> {
    if val.is_null() {
        return Ok(CellValue::Null);
    }
    match col.field_type {
        FieldType::Text => val
            .as_str()
            .map(|s| CellValue::Text(s.to_owned()))
            .ok_or_else(|| {
                ScriptError::HostError(format!("column `{}` expects text", col.api_name.as_str()))
            }),
        FieldType::Integer => val.as_i64().map(CellValue::Integer).ok_or_else(|| {
            ScriptError::HostError(format!(
                "column `{}` expects integer",
                col.api_name.as_str()
            ))
        }),
        FieldType::Decimal => {
            let s = match val {
                JsonValue::String(s) => s.clone(),
                JsonValue::Number(n) => n.to_string(),
                _ => {
                    return Err(ScriptError::HostError(format!(
                        "column `{}` expects decimal string or number",
                        col.api_name.as_str()
                    )));
                }
            };
            let d: Decimal = s
                .trim()
                .parse()
                .map_err(|e| ScriptError::HostError(format!("invalid decimal `{s}`: {e}")))?;
            Ok(CellValue::Decimal(d))
        }
        FieldType::Float => val
            .as_f64()
            .ok_or_else(|| {
                ScriptError::HostError(format!("column `{}` expects float", col.api_name.as_str()))
            })
            .and_then(|f| {
                CellValue::finite_float(f).map_err(|e| ScriptError::HostError(e.to_string()))
            }),
        FieldType::Boolean => val.as_bool().map(CellValue::Boolean).ok_or_else(|| {
            ScriptError::HostError(format!(
                "column `{}` expects boolean",
                col.api_name.as_str()
            ))
        }),
        FieldType::Date => val
            .as_str()
            .ok_or_else(|| {
                ScriptError::HostError(format!(
                    "column `{}` expects ISO date",
                    col.api_name.as_str()
                ))
            })
            .and_then(|s| {
                s.parse::<IsoDate>()
                    .map(CellValue::Date)
                    .map_err(|e| ScriptError::HostError(e.to_string()))
            }),
        FieldType::DateTime => val.as_i64().map(CellValue::DateTime).ok_or_else(|| {
            ScriptError::HostError(format!(
                "column `{}` expects timestamp ms",
                col.api_name.as_str()
            ))
        }),
        FieldType::Duration => val.as_i64().map(CellValue::Duration).ok_or_else(|| {
            ScriptError::HostError(format!(
                "column `{}` expects duration ms",
                col.api_name.as_str()
            ))
        }),
        FieldType::SingleSelect => val
            .as_str()
            .map(|s| CellValue::SingleSelect(s.to_owned()))
            .ok_or_else(|| {
                ScriptError::HostError(format!(
                    "column `{}` expects option id",
                    col.api_name.as_str()
                ))
            }),
        FieldType::MultiSelect => {
            let arr = val.as_array().ok_or_else(|| {
                ScriptError::HostError(format!(
                    "column `{}` expects string array",
                    col.api_name.as_str()
                ))
            })?;
            let mut ids = Vec::with_capacity(arr.len());
            for elem in arr {
                let s = elem.as_str().ok_or_else(|| {
                    ScriptError::HostError(format!(
                        "column `{}` expects string array",
                        col.api_name.as_str()
                    ))
                })?;
                ids.push(s.to_owned());
            }
            Ok(CellValue::MultiSelect(ids))
        }
        FieldType::Relation1ToN => val
            .as_str()
            .ok_or_else(|| {
                ScriptError::HostError(format!(
                    "column `{}` expects RecordId string",
                    col.api_name.as_str()
                ))
            })
            .and_then(|s| {
                s.parse::<RecordId>()
                    .map(CellValue::Relation)
                    .map_err(|e| ScriptError::HostError(e.to_string()))
            }),
        FieldType::Attachment => {
            let arr = val.as_array().ok_or_else(|| {
                ScriptError::HostError(format!(
                    "column `{}` expects blob hash array",
                    col.api_name.as_str()
                ))
            })?;
            let mut hashes = Vec::with_capacity(arr.len());
            for elem in arr {
                let s = elem.as_str().ok_or_else(|| {
                    ScriptError::HostError(format!(
                        "column `{}` expects blob hash string",
                        col.api_name.as_str()
                    ))
                })?;
                hashes.push(
                    s.parse::<BlobHash>()
                        .map_err(|e| ScriptError::HostError(e.to_string()))?,
                );
            }
            Ok(CellValue::Attachments(hashes))
        }
        FieldType::Json => Ok(CellValue::Json(val.clone())),
        FieldType::Formula | FieldType::Rollup | FieldType::RelationManyToMany => {
            Err(ScriptError::HostError(format!(
                "column `{}` is read-only or not directly writable",
                col.api_name.as_str()
            )))
        }
    }
}
