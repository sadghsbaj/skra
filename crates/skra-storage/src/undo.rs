//! Transactional Undo/Redo log (`_skra_undo_log`) supporting reversible record mutations,
//! cell issue / quarantine preservation, soft-delete cascades, M:N links, and reversible
//! schema operations.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use skra_model::{
    CallerKind, CellValue, ColumnId, CommandOutcome, IssueKind, IssueSeverity, RecordId,
    RelationId, SchemaOp, TableId, TxId, UndoEntrySummary, UndoStatus,
};

use crate::bundle::BundlePaths;
use crate::catalog::{self, now_ms};
use crate::error::StorageError;
use crate::records;
use crate::schema_ops;

/// Snapshot of a persisted `_skra_cell_issues` row captured for lossless Undo/Redo.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedCellIssue {
    pub table_id: TableId,
    pub record_id: RecordId,
    pub column_id: ColumnId,
    pub raw_value_json: String,
    pub issue_kind: IssueKind,
    pub severity: IssueSeverity,
    pub details_json: String,
}

/// Atomic reversible action persisted inside `_skra_undo_log`.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum UndoAction {
    /// Reversible schema operation.
    Schema(SchemaOp),
    /// Restores a previously soft-deleted record.
    RestoreRecord {
        table_id: TableId,
        record_id: RecordId,
    },
    /// Soft-deletes a record (without re-running cascade rules, as each cascaded row has its own action).
    SoftDeleteRaw {
        table_id: TableId,
        record_id: RecordId,
    },
    /// Sets specific cells on a record to exact prior/new values.
    PatchCellsRaw {
        table_id: TableId,
        record_id: RecordId,
        values: BTreeMap<ColumnId, CellValue>,
    },
    /// Restores or creates an M:N link row.
    LinkRaw {
        relation_id: RelationId,
        source_id: RecordId,
        target_id: RecordId,
        sort_order: i64,
    },
    /// Soft-unlinks an M:N link row.
    UnlinkRaw {
        relation_id: RelationId,
        source_id: RecordId,
        target_id: RecordId,
    },
    /// Replaces `_skra_cell_issues` for a record (or a single cell when `column_id` is `Some`).
    /// When `preserve_quarantine` is `true`, `type_conversion` quarantine rows are untouched.
    ReplaceCellIssues {
        table_id: TableId,
        record_id: RecordId,
        column_id: Option<ColumnId>,
        #[serde(default)]
        preserve_quarantine: bool,
        issues: Vec<SavedCellIssue>,
    },
    /// Upserts one or more specific `_skra_cell_issues` rows (e.g., peer soft-unique warnings).
    UpsertCellIssues { issues: Vec<SavedCellIssue> },
    /// Deletes a specific issue kind on a cell (e.g., clearing a peer soft-unique warning).
    DeleteCellIssueKind {
        table_id: TableId,
        record_id: RecordId,
        column_id: ColumnId,
        issue_kind: IssueKind,
    },
}

/// Appends a reversible transaction to `_skra_undo_log`, trimming any stale redo branch.
pub(crate) fn record_undo_tx(
    tx: &Connection,
    label_code: &str,
    forward: &[UndoAction],
    inverse: &[UndoAction],
) -> Result<TxId, StorageError> {
    // Any new forward mutation discards the previously undone redo branch.
    tx.execute("DELETE FROM _skra_undo_log WHERE undone = 1", [])?;

    let tx_id = TxId::new_v7();
    let fwd_json = serde_json::to_string(forward)?;
    let inv_json = serde_json::to_string(inverse)?;
    let ts = now_ms();

    tx.execute(
        "INSERT INTO _skra_undo_log(
            tx_id, label_code, forward_ops_json, inverse_ops_json, created_at, undone
         ) VALUES (?1, ?2, ?3, ?4, ?5, 0)",
        params![
            tx_id.as_bytes().as_slice(),
            label_code,
            fwd_json,
            inv_json,
            ts,
        ],
    )?;
    Ok(tx_id)
}

/// Undoes the latest non-undone transaction in `_skra_undo_log`.
pub(crate) fn execute_undo(
    conn: &mut Connection,
    paths: &BundlePaths,
) -> Result<CommandOutcome, StorageError> {
    let entry: Option<(i64, Vec<u8>, String)> = conn
        .query_row(
            "SELECT tx_seq, tx_id, inverse_ops_json
             FROM _skra_undo_log
             WHERE undone = 0
             ORDER BY tx_seq DESC
             LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let Some((tx_seq, tx_id_bytes, inv_json)) = entry else {
        return Err(StorageError::EmptyHistory { direction: "undo" });
    };
    let tx_id = TxId::from_slice(&tx_id_bytes)?;
    let actions: Vec<UndoAction> = serde_json::from_str(&inv_json)?;

    apply_undo_actions(conn, paths, &actions, tx_seq, 1)?;

    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: None,
        column_id: None,
        relation_id: None,
        record_id: None,
        soft_warnings: 0,
        schema_impact: None,
    })
}

/// Redoes the earliest undone transaction in `_skra_undo_log`.
pub(crate) fn execute_redo(
    conn: &mut Connection,
    paths: &BundlePaths,
) -> Result<CommandOutcome, StorageError> {
    let entry: Option<(i64, Vec<u8>, String)> = conn
        .query_row(
            "SELECT tx_seq, tx_id, forward_ops_json
             FROM _skra_undo_log
             WHERE undone = 1
             ORDER BY tx_seq ASC
             LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let Some((tx_seq, tx_id_bytes, fwd_json)) = entry else {
        return Err(StorageError::EmptyHistory { direction: "redo" });
    };
    let tx_id = TxId::from_slice(&tx_id_bytes)?;
    let actions: Vec<UndoAction> = serde_json::from_str(&fwd_json)?;

    apply_undo_actions(conn, paths, &actions, tx_seq, 0)?;

    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: None,
        column_id: None,
        relation_id: None,
        record_id: None,
        soft_warnings: 0,
        schema_impact: None,
    })
}

#[allow(clippy::too_many_lines)]
fn apply_undo_actions(
    conn: &mut Connection,
    paths: &BundlePaths,
    actions: &[UndoAction],
    tx_seq: i64,
    new_undone_flag: i64,
) -> Result<(), StorageError> {
    // Reversible schema ops are always single-action entries; update `_skra_undo_log.undone`
    // inside the exact same SQLite transaction for full crash atomicity.
    if actions.len() == 1
        && let UndoAction::Schema(op) = &actions[0]
    {
        schema_ops::apply_schema_op(conn, paths, op, false, Some((tx_seq, new_undone_flag)))?;
        return Ok(());
    }

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let all_rels = catalog::load_all_relations(&tx)?;
    let mut touched_records: Vec<(TableId, RecordId)> = Vec::new();
    let mut extra_cross_targets: Vec<(TableId, RecordId)> = Vec::new();
    let mut touched_links: Vec<(RelationId, RecordId, RecordId)> = Vec::new();
    for action in actions {
        match action {
            UndoAction::RestoreRecord {
                table_id,
                record_id,
            } => {
                records::apply_restore_raw(&tx, *table_id, *record_id)?;
                touched_records.push((*table_id, *record_id));
            }
            UndoAction::SoftDeleteRaw {
                table_id,
                record_id,
            } => {
                records::apply_soft_delete_raw(&tx, *table_id, *record_id)?;
                touched_records.push((*table_id, *record_id));
            }
            UndoAction::PatchCellsRaw {
                table_id,
                record_id,
                values,
            } => {
                // Capture prior 1:N FK targets before patching so old parents recompute reverse formulas!
                if let Some(prev_rec) = records::get_record(&tx, *table_id, *record_id, true)? {
                    for rel in all_rels.iter().filter(|r| {
                        r.archived_at.is_none()
                            && r.source_table_id == *table_id
                            && matches!(
                                r.kind,
                                skra_model::RelationKind::Reference1ToN
                                    | skra_model::RelationKind::Composition1ToN
                            )
                            && values.contains_key(&r.source_column_id)
                    }) {
                        if let Some(CellValue::Relation(old_target)) =
                            prev_rec.values.get(&rel.source_column_id)
                        {
                            extra_cross_targets.push((rel.target_table_id, *old_target));
                        }
                    }
                }
                records::apply_patch_raw(&tx, *table_id, *record_id, values)?;
                touched_records.push((*table_id, *record_id));
            }
            UndoAction::LinkRaw {
                relation_id,
                source_id,
                target_id,
                sort_order,
            } => {
                records::apply_link_raw(&tx, *relation_id, *source_id, *target_id, *sort_order)?;
                touched_links.push((*relation_id, *source_id, *target_id));
            }
            UndoAction::UnlinkRaw {
                relation_id,
                source_id,
                target_id,
            } => {
                records::apply_unlink_raw(&tx, *relation_id, *source_id, *target_id)?;
                touched_links.push((*relation_id, *source_id, *target_id));
            }
            UndoAction::ReplaceCellIssues {
                table_id,
                record_id,
                column_id,
                preserve_quarantine,
                issues,
            } => {
                if let Some(cid) = column_id {
                    if *preserve_quarantine {
                        tx.execute(
                            "DELETE FROM _skra_cell_issues
                             WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3
                               AND issue_kind != 'type_conversion'",
                            params![
                                table_id.as_bytes().as_slice(),
                                record_id.as_bytes().as_slice(),
                                cid.as_bytes().as_slice(),
                            ],
                        )?;
                    } else {
                        catalog::clear_cell_issues(&tx, *table_id, *record_id, *cid)?;
                    }
                } else if *preserve_quarantine {
                    tx.execute(
                        "DELETE FROM _skra_cell_issues
                         WHERE table_id = ?1 AND record_id = ?2 AND issue_kind != 'type_conversion'",
                        params![
                            table_id.as_bytes().as_slice(),
                            record_id.as_bytes().as_slice(),
                        ],
                    )?;
                } else {
                    tx.execute(
                        "DELETE FROM _skra_cell_issues WHERE table_id = ?1 AND record_id = ?2",
                        params![
                            table_id.as_bytes().as_slice(),
                            record_id.as_bytes().as_slice(),
                        ],
                    )?;
                }
                for issue in issues {
                    catalog::upsert_cell_issue(
                        &tx,
                        issue.table_id,
                        issue.record_id,
                        issue.column_id,
                        &issue.raw_value_json,
                        issue.issue_kind,
                        issue.severity,
                        &issue.details_json,
                    )?;
                }
            }
            UndoAction::UpsertCellIssues { issues } => {
                for issue in issues {
                    catalog::upsert_cell_issue(
                        &tx,
                        issue.table_id,
                        issue.record_id,
                        issue.column_id,
                        &issue.raw_value_json,
                        issue.issue_kind,
                        issue.severity,
                        &issue.details_json,
                    )?;
                }
            }
            UndoAction::DeleteCellIssueKind {
                table_id,
                record_id,
                column_id,
                issue_kind,
            } => {
                tx.execute(
                    "DELETE FROM _skra_cell_issues
                     WHERE table_id = ?1 AND record_id = ?2 AND column_id = ?3 AND issue_kind = ?4",
                    params![
                        table_id.as_bytes().as_slice(),
                        record_id.as_bytes().as_slice(),
                        column_id.as_bytes().as_slice(),
                        issue_kind.as_tag(),
                    ],
                )?;
            }
            UndoAction::Schema(_) => {
                return Err(StorageError::CorruptedCatalog(
                    "mixed or multi-op schema undo action not supported".to_owned(),
                ));
            }
        }
    }
    for (tid, rid) in touched_records {
        let (_, changed) = crate::formulas::recompute_record_formulas(&tx, tid, rid, None, None)?;
        let _ = crate::formulas::recompute_cross_table_formulas(
            &tx,
            tid,
            rid,
            None,
            &extra_cross_targets,
        )?;
        if changed {
            crate::fts::upsert_record_fts(&tx, tid, rid)?;
        }
    }
    for (rel_id, src_id, dst_id) in touched_links {
        let rel = catalog::load_relation(&tx, rel_id)?;
        let _ = crate::formulas::recompute_cross_table_formulas(
            &tx,
            rel.source_table_id,
            src_id,
            None,
            &[(rel.target_table_id, dst_id)],
        )?;
        let _ = crate::formulas::recompute_cross_table_formulas(
            &tx,
            rel.target_table_id,
            dst_id,
            None,
            &[(rel.source_table_id, src_id)],
        )?;
    }
    tx.execute(
        "UPDATE _skra_undo_log SET undone = ?1 WHERE tx_seq = ?2",
        params![new_undone_flag, tx_seq],
    )?;
    tx.commit()?;
    Ok(())
}

/// Tags an existing `_skra_undo_log` row with the sanitized caller identity (Engine v6).
pub(crate) fn tag_undo_caller(
    conn: &Connection,
    tx_id: TxId,
    caller_kind: CallerKind,
    caller_id: &str,
) -> Result<(), StorageError> {
    if !crate::schema_v6::column_exists(conn, "_skra_undo_log", "caller_kind")? {
        return Ok(());
    }
    let safe_id = crate::schema_v6::truncate_utf8_bytes(caller_id, 128);
    conn.execute(
        "UPDATE _skra_undo_log SET caller_kind = ?1, caller_id = ?2 WHERE tx_id = ?3",
        params![caller_kind.as_tag(), safe_id, tx_id.as_bytes().as_slice()],
    )?;
    Ok(())
}

/// Lists up to `limit` newest entries from `_skra_undo_log` (`tx_seq DESC`).
pub(crate) fn list_undo_entries(
    conn: &Connection,
    limit: usize,
) -> Result<Vec<UndoEntrySummary>, StorageError> {
    let lim = i64::try_from(limit.clamp(1, 200)).unwrap_or(200);
    let has_caller = crate::schema_v6::column_exists(conn, "_skra_undo_log", "caller_kind")?;
    let sql = if has_caller {
        "SELECT tx_seq, tx_id, label_code, caller_kind, caller_id, created_at, undone
         FROM _skra_undo_log
         ORDER BY tx_seq DESC
         LIMIT ?1"
    } else {
        "SELECT tx_seq, tx_id, label_code, 'manual_ui', 'local', created_at, undone
         FROM _skra_undo_log
         ORDER BY tx_seq DESC
         LIMIT ?1"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![lim])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(decode_undo_summary(r)?);
    }
    Ok(out)
}

fn decode_undo_summary(r: &rusqlite::Row<'_>) -> Result<UndoEntrySummary, StorageError> {
    let tx_seq: i64 = r.get(0)?;
    let tx_b: Vec<u8> = r.get(1)?;
    let label_code: String = r.get(2)?;
    let ck_s: String = r.get(3)?;
    let caller_id: String = r.get(4)?;
    let created_at: i64 = r.get(5)?;
    let undone_i: i64 = r.get(6)?;
    Ok(UndoEntrySummary {
        tx_seq,
        tx_id: TxId::from_slice(&tx_b)?,
        label_code,
        caller_kind: CallerKind::from_tag(&ck_s).unwrap_or(CallerKind::ManualUi),
        caller_id,
        created_at,
        undone: undone_i != 0,
    })
}

/// Computes high-level Undo/Redo stack status for toolbars, CLI, and automation.
pub(crate) fn undo_status(conn: &Connection) -> Result<UndoStatus, StorageError> {
    let undo_depth_i: i64 = conn.query_row(
        "SELECT COUNT(*) FROM _skra_undo_log WHERE undone = 0",
        [],
        |r| r.get(0),
    )?;
    let redo_depth_i: i64 = conn.query_row(
        "SELECT COUNT(*) FROM _skra_undo_log WHERE undone = 1",
        [],
        |r| r.get(0),
    )?;
    let has_caller = crate::schema_v6::column_exists(conn, "_skra_undo_log", "caller_kind")?;
    let latest_sql = if has_caller {
        "SELECT tx_seq, tx_id, label_code, caller_kind, caller_id, created_at, undone
         FROM _skra_undo_log WHERE undone = 0 ORDER BY tx_seq DESC LIMIT 1"
    } else {
        "SELECT tx_seq, tx_id, label_code, 'manual_ui', 'local', created_at, undone
         FROM _skra_undo_log WHERE undone = 0 ORDER BY tx_seq DESC LIMIT 1"
    };
    let next_sql = if has_caller {
        "SELECT tx_seq, tx_id, label_code, caller_kind, caller_id, created_at, undone
         FROM _skra_undo_log WHERE undone = 1 ORDER BY tx_seq ASC LIMIT 1"
    } else {
        "SELECT tx_seq, tx_id, label_code, 'manual_ui', 'local', created_at, undone
         FROM _skra_undo_log WHERE undone = 1 ORDER BY tx_seq ASC LIMIT 1"
    };
    let latest_undo = {
        let mut stmt = conn.prepare(latest_sql)?;
        let mut rows = stmt.query([])?;
        rows.next()?.map(decode_undo_summary).transpose()?
    };
    let next_redo = {
        let mut stmt = conn.prepare(next_sql)?;
        let mut rows = stmt.query([])?;
        rows.next()?.map(decode_undo_summary).transpose()?
    };
    let undo_depth = u64::try_from(undo_depth_i).unwrap_or(0);
    let redo_depth = u64::try_from(redo_depth_i).unwrap_or(0);
    Ok(UndoStatus {
        can_undo: undo_depth > 0,
        can_redo: redo_depth > 0,
        undo_depth,
        redo_depth,
        latest_undo,
        next_redo,
    })
}

/// Reverts a specific non-undone transaction ONLY when it was created by the exact matching
/// `(caller_kind, caller_id)` (prevents external/AI callers from hijacking human undo history).
pub(crate) fn undo_own_tx(
    conn: &mut Connection,
    paths: &BundlePaths,
    tx_id: TxId,
    caller_kind: CallerKind,
    caller_id: &str,
) -> Result<CommandOutcome, StorageError> {
    if !crate::schema_v6::column_exists(conn, "_skra_undo_log", "caller_kind")? {
        return Err(StorageError::UndoTxNotOwned);
    }
    let row: Option<(i64, String, String, String, i64)> = conn
        .query_row(
            "SELECT tx_seq, inverse_ops_json, caller_kind, caller_id, undone
             FROM _skra_undo_log
             WHERE tx_id = ?1",
            params![tx_id.as_bytes().as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((tx_seq, inv_json, stored_kind, stored_id, undone)) = row else {
        return Err(StorageError::UndoTxNotOwned);
    };
    if undone != 0 || stored_kind != caller_kind.as_tag() || stored_id != caller_id {
        return Err(StorageError::UndoTxNotOwned);
    }
    let actions: Vec<UndoAction> = serde_json::from_str(&inv_json)?;
    // External/AI scoped undo never reverts schema operations via undo_own_tx.
    if actions.iter().any(|a| matches!(a, UndoAction::Schema(_))) {
        return Err(StorageError::UndoTxNotOwned);
    }
    apply_undo_actions(conn, paths, &actions, tx_seq, 1)?;
    Ok(CommandOutcome {
        tx_id: Some(tx_id),
        table_id: None,
        column_id: None,
        relation_id: None,
        record_id: None,
        soft_warnings: 0,
        schema_impact: None,
    })
}
