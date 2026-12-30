//! High-level Engine v6 operational helpers exposed on [`crate::Database`] for `skra-action`:
//! atomic `BEGIN IMMEDIATE` optimistic concurrency preconditions, `SAVEPOINT` dry-run simulation,
//! atomic unique-key upsert (and dry-run), HLC watermark inspection, and WAL checkpointing.

use std::collections::BTreeMap;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, TransactionBehavior};
use skra_model::{
    CallerKind, CellValue, ColumnId, Command, CommandOutcome, DryRunReport, HlcTimestamp, NodeId,
    Preconditions, RecordId, TableId,
};

use crate::bundle::BundlePaths;
use crate::catalog;
use crate::convert::encode_cell_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::records;
use crate::schema_ops;
use crate::schema_v6;
use crate::undo::{self, UndoAction, record_undo_tx};

/// Checks optimistic concurrency [`Preconditions`] against an open connection/transaction.
pub(crate) fn check_preconditions(
    conn: &Connection,
    command: Option<&Command>,
    preconditions: Preconditions,
) -> Result<(), StorageError> {
    if let Some(expected_sv) = preconditions.expected_schema_version {
        let actual_sv = catalog::read_schema_version(conn)?;
        if actual_sv != expected_sv {
            return Err(StorageError::SchemaVersionConflict {
                expected: expected_sv.0,
                actual: actual_sv.0,
            });
        }
    }
    if let Some(expected_rev) = preconditions.expected_revision {
        let actual_rev = schema_v6::current_change_revision(conn)?;
        if actual_rev != expected_rev {
            return Err(StorageError::InvalidState {
                code: "revision_conflict",
            });
        }
    }
    if let Some(expected_ts) = preconditions.expected_updated_at
        && let Some(cmd) = command
    {
        let target = match cmd {
            Command::UpdateRecord {
                table_id,
                record_id,
                ..
            }
            | Command::SoftDeleteRecord {
                table_id,
                record_id,
            } => Some((*table_id, *record_id, false)),
            Command::RestoreRecord {
                table_id,
                record_id,
            } => Some((*table_id, *record_id, true)),
            _ => None,
        };
        if let Some((table_id, record_id, include_deleted)) = target {
            check_record_updated_at(conn, table_id, record_id, include_deleted, expected_ts)?;
        }
    }
    Ok(())
}

fn check_record_updated_at(
    conn: &Connection,
    table_id: TableId,
    record_id: RecordId,
    include_deleted: bool,
    expected_ts: i64,
) -> Result<(), StorageError> {
    let rec = records::get_record(conn, table_id, record_id, include_deleted)?.ok_or(
        StorageError::RecordNotFound {
            table_id,
            record_id,
        },
    )?;
    if rec.updated_at != expected_ts {
        return Err(StorageError::OptimisticLockConflict {
            table_id,
            record_id,
            expected_updated_at: expected_ts,
            actual_updated_at: rec.updated_at,
        });
    }
    Ok(())
}

/// Executes a [`Command`] atomically inside `BEGIN IMMEDIATE` with [`Preconditions`] checked
/// under the write lock and `_skra_undo_log` caller attribution written inside the same tx.
pub(crate) fn execute_with_preconditions(
    conn: &mut Connection,
    paths: &BundlePaths,
    command: Command,
    preconditions: Preconditions,
    caller_kind: CallerKind,
    caller_id: &str,
) -> Result<CommandOutcome, StorageError> {
    match command {
        Command::Schema(op) => {
            check_preconditions(conn, None, preconditions)?;
            let outcome = schema_ops::apply_schema_op(conn, paths, &op, true, None)?;
            if let Some(tx_id) = outcome.tx_id {
                undo::tag_undo_caller(conn, tx_id, caller_kind, caller_id)?;
            }
            Ok(outcome)
        }
        Command::Undo => {
            check_preconditions(conn, None, preconditions)?;
            undo::execute_undo(conn, paths)
        }
        Command::Redo => {
            check_preconditions(conn, None, preconditions)?;
            undo::execute_redo(conn, paths)
        }
        record_cmd => {
            let mut outcomes = execute_record_commands_atomic(
                conn,
                &[record_cmd],
                preconditions,
                caller_kind,
                caller_id,
            )?;
            outcomes.pop().ok_or(StorageError::InvalidState {
                code: "empty_command_outcome",
            })
        }
    }
}

/// Executes a composable record/link batch atomically inside a single `BEGIN IMMEDIATE`
/// transaction, verifying [`Preconditions`] under the write lock and tagging `_skra_undo_log`
/// before committing.
pub(crate) fn execute_batch_with_preconditions(
    conn: &mut Connection,
    commands: &[Command],
    preconditions: Preconditions,
    caller_kind: CallerKind,
    caller_id: &str,
) -> Result<Vec<CommandOutcome>, StorageError> {
    if commands.is_empty() {
        check_preconditions(conn, None, preconditions)?;
        return Ok(Vec::new());
    }
    if commands
        .iter()
        .any(|c| matches!(c, Command::Schema(_) | Command::Undo | Command::Redo))
    {
        return Err(StorageError::InvalidState {
            code: "command_not_batchable",
        });
    }
    execute_record_commands_atomic(conn, commands, preconditions, caller_kind, caller_id)
}

#[allow(clippy::too_many_lines)]
fn execute_record_commands_atomic(
    conn: &mut Connection,
    commands: &[Command],
    preconditions: Preconditions,
    caller_kind: CallerKind,
    caller_id: &str,
) -> Result<Vec<CommandOutcome>, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_preconditions(&tx, commands.first(), preconditions)?;

    let mut forward = Vec::new();
    let mut inverse = Vec::new();
    let budget = skra_script::ScriptExecutionBudget::new(
        skra_script::ScriptLimits::action_default(),
        skra_script::MAX_SCRIPT_OPS_PER_RUN,
        skra_script::DEFAULT_MAX_TRIGGERS_PER_TX,
        None,
    );

    let mut outcomes = Vec::with_capacity(commands.len());
    for cmd in commands {
        let outcome = match cmd {
            Command::InsertRecord {
                table_id,
                record_id,
                values,
            } => {
                let (rid, sw) = records::insert_record_with_budget_in_tx(
                    &tx,
                    *table_id,
                    *record_id,
                    values,
                    &mut forward,
                    &mut inverse,
                    0,
                    Some(&budget),
                )?;
                record_outcome(*table_id, rid, sw)
            }
            Command::UpdateRecord {
                table_id,
                record_id,
                patch,
            } => {
                let sw = records::update_record_with_budget_in_tx(
                    &tx,
                    *table_id,
                    *record_id,
                    patch,
                    &mut forward,
                    &mut inverse,
                    0,
                    Some(&budget),
                )?;
                record_outcome(*table_id, *record_id, sw)
            }
            Command::SoftDeleteRecord {
                table_id,
                record_id,
            } => {
                let sw = records::soft_delete_record_with_budget_in_tx(
                    &tx,
                    *table_id,
                    *record_id,
                    &mut forward,
                    &mut inverse,
                    0,
                    Some(&budget),
                )?;
                record_outcome(*table_id, *record_id, sw)
            }
            Command::RestoreRecord {
                table_id,
                record_id,
            } => {
                let sw = records::restore_record_actions_in_tx(
                    &tx,
                    *table_id,
                    *record_id,
                    &mut forward,
                    &mut inverse,
                )?;
                record_outcome(*table_id, *record_id, sw)
            }
            Command::LinkRecords {
                relation_id,
                source_id,
                target_id,
                sort_order,
            } => records::link_records_actions_in_tx(
                &tx,
                *relation_id,
                *source_id,
                *target_id,
                *sort_order,
                &mut forward,
                &mut inverse,
            )?,
            Command::UnlinkRecords {
                relation_id,
                source_id,
                target_id,
            } => records::unlink_records_actions_in_tx(
                &tx,
                *relation_id,
                *source_id,
                *target_id,
                &mut forward,
                &mut inverse,
            )?,
            Command::Schema(_) | Command::Undo | Command::Redo => {
                return Err(StorageError::InvalidState {
                    code: "command_not_batchable",
                });
            }
        };
        outcomes.push(outcome);
    }

    let label = if commands.len() > 1 {
        "record.batch"
    } else {
        match commands.first() {
            Some(Command::InsertRecord { .. }) => "record.insert",
            Some(Command::UpdateRecord { .. }) => "record.update",
            Some(Command::SoftDeleteRecord { .. }) => "record.soft_delete",
            Some(Command::RestoreRecord { .. }) => "record.restore",
            Some(Command::LinkRecords { .. }) => "relation.link",
            Some(Command::UnlinkRecords { .. }) => "relation.unlink",
            _ => "record.batch",
        }
    };
    inverse.reverse();
    let tx_id = record_undo_tx(&tx, label, &forward, &inverse)?;
    undo::tag_undo_caller(&tx, tx_id, caller_kind, caller_id)?;
    tx.commit()?;

    for out in &mut outcomes {
        out.tx_id = Some(tx_id);
    }
    Ok(outcomes)
}

/// Simulates a [`Command`] without modifying persistent database state (`BEGIN IMMEDIATE` + rollback).
pub(crate) fn execute_dry_run(
    conn: &mut Connection,
    command: &Command,
    preconditions: Preconditions,
) -> Result<DryRunReport, StorageError> {
    if let Command::Schema(op) = command {
        check_preconditions(conn, None, preconditions)?;
        let impact = schema_ops::preview_schema_op(conn, op)?;
        return Ok(DryRunReport {
            outcome: CommandOutcome {
                tx_id: None,
                table_id: None,
                column_id: None,
                relation_id: None,
                record_id: None,
                soft_warnings: impact.quarantine_rows,
                schema_impact: Some(impact.clone()),
            },
            affected_rows: impact.total_rows,
            cascade_rows: 0,
            soft_warnings: impact.quarantine_rows,
            schema_impact: Some(impact),
        });
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_preconditions(&tx, Some(command), preconditions)?;
    let report = simulate_record_cmd_in_tx(&tx, command)?;
    tx.rollback()?;
    Ok(report)
}

/// Simulates a composable record/link batch inside a single rolled-back `BEGIN IMMEDIATE`
/// transaction so later steps observe earlier `$ref` parent inserts and exact cascade counts.
pub(crate) fn execute_batch_dry_run(
    conn: &mut Connection,
    commands: &[Command],
    preconditions: Preconditions,
) -> Result<DryRunReport, StorageError> {
    if commands.is_empty() {
        check_preconditions(conn, None, preconditions)?;
        return Ok(empty_dry_run_report());
    }
    if commands
        .iter()
        .any(|c| matches!(c, Command::Schema(_) | Command::Undo | Command::Redo))
    {
        return Err(StorageError::InvalidState {
            code: "command_not_batchable",
        });
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_preconditions(&tx, commands.first(), preconditions)?;
    let mut total_affected: u64 = 0;
    let mut total_cascades: u64 = 0;
    let mut total_warnings: u64 = 0;
    let mut last_outcome = empty_outcome();
    for cmd in commands {
        let rep = simulate_record_cmd_in_tx(&tx, cmd)?;
        total_affected = total_affected.saturating_add(rep.affected_rows);
        total_cascades = total_cascades.saturating_add(rep.cascade_rows);
        total_warnings = total_warnings.saturating_add(rep.soft_warnings);
        last_outcome = rep.outcome;
    }
    tx.rollback()?;
    Ok(DryRunReport {
        outcome: last_outcome,
        affected_rows: total_affected,
        cascade_rows: total_cascades,
        soft_warnings: total_warnings,
        schema_impact: None,
    })
}

const fn empty_outcome() -> CommandOutcome {
    CommandOutcome {
        tx_id: None,
        table_id: None,
        column_id: None,
        relation_id: None,
        record_id: None,
        soft_warnings: 0,
        schema_impact: None,
    }
}

const fn empty_dry_run_report() -> DryRunReport {
    DryRunReport {
        outcome: empty_outcome(),
        affected_rows: 0,
        cascade_rows: 0,
        soft_warnings: 0,
        schema_impact: None,
    }
}

const fn record_outcome(
    table_id: TableId,
    record_id: RecordId,
    soft_warnings: u64,
) -> CommandOutcome {
    CommandOutcome {
        tx_id: None,
        table_id: Some(table_id),
        column_id: None,
        relation_id: None,
        record_id: Some(record_id),
        soft_warnings,
        schema_impact: None,
    }
}

fn count_row_mutation_actions(actions: &[UndoAction]) -> u64 {
    actions
        .iter()
        .filter(|a| {
            matches!(
                a,
                UndoAction::SoftDeleteRaw { .. }
                    | UndoAction::PatchCellsRaw { .. }
                    | UndoAction::UnlinkRaw { .. }
            )
        })
        .count() as u64
}

fn simulate_record_cmd_in_tx(
    tx: &Connection,
    command: &Command,
) -> Result<DryRunReport, StorageError> {
    let mut fwd = Vec::new();
    let mut inv = Vec::new();
    let (outcome, affected_rows, cascade_rows) = match command {
        Command::InsertRecord {
            table_id,
            record_id,
            values,
        } => {
            let (rid, sw) = records::insert_record_with_budget_in_tx(
                tx, *table_id, *record_id, values, &mut fwd, &mut inv, 0, None,
            )?;
            (record_outcome(*table_id, rid, sw), 1, 0)
        }
        Command::UpdateRecord {
            table_id,
            record_id,
            patch,
        } => {
            let sw = records::update_record_with_budget_in_tx(
                tx, *table_id, *record_id, patch, &mut fwd, &mut inv, 0, None,
            )?;
            (record_outcome(*table_id, *record_id, sw), 1, 0)
        }
        Command::SoftDeleteRecord {
            table_id,
            record_id,
        } => {
            let sw = records::soft_delete_record_with_budget_in_tx(
                tx, *table_id, *record_id, &mut fwd, &mut inv, 0, None,
            )?;
            let cascades = count_row_mutation_actions(&fwd).saturating_sub(1);
            (record_outcome(*table_id, *record_id, sw), 1, cascades)
        }
        Command::RestoreRecord {
            table_id,
            record_id,
        } => {
            let sw = records::restore_record_actions_in_tx(
                tx, *table_id, *record_id, &mut fwd, &mut inv,
            )?;
            (record_outcome(*table_id, *record_id, sw), 1, 0)
        }
        Command::LinkRecords {
            relation_id,
            source_id,
            target_id,
            sort_order,
        } => {
            let out = records::link_records_actions_in_tx(
                tx,
                *relation_id,
                *source_id,
                *target_id,
                *sort_order,
                &mut fwd,
                &mut inv,
            )?;
            (out, 1, 0)
        }
        Command::UnlinkRecords {
            relation_id,
            source_id,
            target_id,
        } => {
            let out = records::unlink_records_actions_in_tx(
                tx,
                *relation_id,
                *source_id,
                *target_id,
                &mut fwd,
                &mut inv,
            )?;
            (out, 1, 0)
        }
        Command::Schema(_) | Command::Undo | Command::Redo => {
            return Err(StorageError::InvalidState {
                code: "command_not_dry_runnable",
            });
        }
    };
    let soft_warnings = outcome.soft_warnings;
    Ok(DryRunReport {
        outcome,
        affected_rows,
        cascade_rows,
        soft_warnings,
        schema_impact: None,
    })
}

fn find_upsert_matches_in_tx(
    tx: &Connection,
    table_id: TableId,
    match_columns: &[ColumnId],
    values: &BTreeMap<ColumnId, CellValue>,
) -> Result<Vec<RecordId>, StorageError> {
    if match_columns.is_empty() {
        return Err(StorageError::InvalidState {
            code: "upsert_match_columns_empty",
        });
    }
    let table = catalog::load_table(tx, table_id)?;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let cols = catalog::load_table_columns(tx, table_id)?;
    let mut where_parts = vec!["_deleted_at IS NULL".to_owned()];
    let mut sql_params: Vec<SqlValue> = Vec::with_capacity(match_columns.len());
    for col_id in match_columns {
        let col = cols
            .iter()
            .find(|c| &c.id == col_id && c.archived_at.is_none())
            .ok_or(StorageError::ColumnNotFound {
                table_id,
                column_id: *col_id,
            })?;
        let raw_val = values.get(col_id).ok_or(StorageError::InvalidState {
            code: "upsert_match_key_missing_from_values",
        })?;
        if raw_val.is_null() {
            return Err(StorageError::InvalidState {
                code: "upsert_match_key_null",
            });
        }
        let canonical = records::canonicalize_cell_value(raw_val);
        let encoded =
            encode_cell_value(&canonical, col.field_type, &col.type_config).map_err(|_| {
                StorageError::InvalidState {
                    code: "upsert_match_key_type_mismatch",
                }
            })?;
        sql_params.push(encoded);
        where_parts.push(format!(
            "{} = ?{}",
            quote_ident(&col.physical_name),
            sql_params.len()
        ));
    }

    let sql = format!(
        "SELECT _id FROM {} WHERE {} LIMIT 2",
        quote_ident(&table.physical_name),
        where_parts.join(" AND ")
    );
    let mut matched_ids: Vec<RecordId> = Vec::new();
    let mut stmt = tx.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(sql_params.iter()))?;
    while let Some(r) = rows.next()? {
        let id_b: Vec<u8> = r.get(0)?;
        matched_ids.push(RecordId::from_slice(&id_b)?);
    }
    Ok(matched_ids)
}

/// Atomically upserts a single record inside ONE `BEGIN IMMEDIATE` transaction (preconditions,
/// canonical key lookup, insert/update, unified undo, and caller attribution).
#[allow(clippy::too_many_arguments)]
pub(crate) fn upsert_record(
    conn: &mut Connection,
    table_id: TableId,
    match_columns: &[ColumnId],
    values: &BTreeMap<ColumnId, CellValue>,
    preconditions: Preconditions,
    caller_kind: CallerKind,
    caller_id: &str,
) -> Result<(CommandOutcome, bool), StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_preconditions(&tx, None, preconditions)?;
    let matched_ids = find_upsert_matches_in_tx(&tx, table_id, match_columns, values)?;

    let mut forward = Vec::new();
    let mut inverse = Vec::new();
    let budget = skra_script::ScriptExecutionBudget::new(
        skra_script::ScriptLimits::action_default(),
        skra_script::MAX_SCRIPT_OPS_PER_RUN,
        skra_script::DEFAULT_MAX_TRIGGERS_PER_TX,
        None,
    );

    let (mut outcome, inserted, label) = match matched_ids.as_slice() {
        [] => {
            if let Some(expected_ts) = preconditions.expected_updated_at {
                return Err(StorageError::OptimisticLockConflict {
                    table_id,
                    record_id: RecordId::from_bytes([0u8; 16]),
                    expected_updated_at: expected_ts,
                    actual_updated_at: 0,
                });
            }
            let (rid, sw) = records::insert_record_with_budget_in_tx(
                &tx,
                table_id,
                None,
                values,
                &mut forward,
                &mut inverse,
                0,
                Some(&budget),
            )?;
            (record_outcome(table_id, rid, sw), true, "record.insert")
        }
        [existing_id] => {
            if let Some(expected_ts) = preconditions.expected_updated_at {
                check_record_updated_at(&tx, table_id, *existing_id, false, expected_ts)?;
            }
            let sw = records::update_record_with_budget_in_tx(
                &tx,
                table_id,
                *existing_id,
                values,
                &mut forward,
                &mut inverse,
                0,
                Some(&budget),
            )?;
            (
                record_outcome(table_id, *existing_id, sw),
                false,
                "record.update",
            )
        }
        many => {
            return Err(StorageError::AmbiguousKeyMatch {
                table_id,
                matches: many.len(),
            });
        }
    };

    inverse.reverse();
    let tx_id = record_undo_tx(&tx, label, &forward, &inverse)?;
    undo::tag_undo_caller(&tx, tx_id, caller_kind, caller_id)?;
    tx.commit()?;
    outcome.tx_id = Some(tx_id);
    Ok((outcome, inserted))
}

/// Simulates `upsert_record` inside a rolled-back `BEGIN IMMEDIATE` transaction (preconditions,
/// ambiguity check, validation, and insert/update preview).
pub(crate) fn upsert_record_dry_run(
    conn: &mut Connection,
    table_id: TableId,
    match_columns: &[ColumnId],
    values: &BTreeMap<ColumnId, CellValue>,
    preconditions: Preconditions,
) -> Result<(DryRunReport, bool), StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_preconditions(&tx, None, preconditions)?;
    let matched_ids = find_upsert_matches_in_tx(&tx, table_id, match_columns, values)?;

    let mut fwd = Vec::new();
    let mut inv = Vec::new();
    let (outcome, inserted) = match matched_ids.as_slice() {
        [] => {
            if let Some(expected_ts) = preconditions.expected_updated_at {
                return Err(StorageError::OptimisticLockConflict {
                    table_id,
                    record_id: RecordId::from_bytes([0u8; 16]),
                    expected_updated_at: expected_ts,
                    actual_updated_at: 0,
                });
            }
            let (rid, sw) = records::insert_record_with_budget_in_tx(
                &tx, table_id, None, values, &mut fwd, &mut inv, 0, None,
            )?;
            (record_outcome(table_id, rid, sw), true)
        }
        [existing_id] => {
            if let Some(expected_ts) = preconditions.expected_updated_at {
                check_record_updated_at(&tx, table_id, *existing_id, false, expected_ts)?;
            }
            let sw = records::update_record_with_budget_in_tx(
                &tx,
                table_id,
                *existing_id,
                values,
                &mut fwd,
                &mut inv,
                0,
                None,
            )?;
            (record_outcome(table_id, *existing_id, sw), false)
        }
        many => {
            return Err(StorageError::AmbiguousKeyMatch {
                table_id,
                matches: many.len(),
            });
        }
    };
    tx.rollback()?;
    let soft_warnings = outcome.soft_warnings;
    Ok((
        DryRunReport {
            outcome,
            affected_rows: 1,
            cascade_rows: 0,
            soft_warnings,
            schema_impact: None,
        },
        inserted,
    ))
}

/// Reads the current replica HLC watermark from `_skra_meta`.
pub(crate) fn read_hlc_watermark(conn: &Connection) -> Result<HlcTimestamp, StorageError> {
    let phys = catalog::get_meta(conn, "last_hlc_phys_ms")?
        .parse::<u64>()
        .map_err(|_| StorageError::CorruptedCatalog("invalid last_hlc_phys_ms".to_owned()))?;
    let counter = catalog::get_meta(conn, "last_hlc_counter")?
        .parse::<u32>()
        .map_err(|_| StorageError::CorruptedCatalog("invalid last_hlc_counter".to_owned()))?;
    let node_raw = catalog::get_meta(conn, "local_node_id")?;
    let node_id = NodeId::new(node_raw)
        .ok_or_else(|| StorageError::CorruptedCatalog("invalid local_node_id".to_owned()))?;
    Ok(HlcTimestamp {
        physical_ms: phys,
        counter,
        node_id,
    })
}

/// Executes `PRAGMA wal_checkpoint(TRUNCATE)` and returns `(busy, log_frames, checkpointed_frames)`.
pub(crate) fn wal_checkpoint_truncate(conn: &Connection) -> Result<(i64, i64, i64), StorageError> {
    let row = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    Ok(row)
}
