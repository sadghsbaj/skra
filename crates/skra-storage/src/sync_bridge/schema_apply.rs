//! Remote [`SchemaOp`] CRDT application with LWW conflict resolution (`_skra_schema_hlc`)
//! and deterministic disambiguation on concurrent `DuplicateName` collisions.

use rusqlite::Connection;
use skra_model::{ApiName, ConflictKind, DisplayName, RecordId, SchemaOp, SyncOp, TableId};

use super::conflicts::insert_conflict;
use super::schema_v4::{hlc_op_wins, load_schema_hlc, schema_op_lww_key, upsert_schema_hlc};
use crate::bundle::BundlePaths;
use crate::catalog::{self, now_ms};
use crate::error::StorageError;
use crate::schema_ops;

/// Outcome of attempting to apply one remote [`SchemaOp`].
pub(super) enum SchemaApplyResult {
    /// Applied cleanly; carries the affected `TableId` (if any) and whether a conflict was logged.
    Applied {
        table_id: Option<TableId>,
        conflict_logged: bool,
    },
    /// Already present or superseded by a strictly newer `_skra_schema_hlc` entry.
    Superseded,
    /// Missing causal prerequisite (table/column/relation/script not yet present); defer to pending.
    Defer(String),
}

/// Applies one remote [`SchemaOp`] without echoing a duplicate local `_skra_oplog` entry.
#[allow(clippy::too_many_lines)]
pub(super) fn apply_remote_schema_op(
    conn: &mut Connection,
    paths: &BundlePaths,
    sync_op: &SyncOp,
) -> Result<SchemaApplyResult, StorageError> {
    let schema_op: SchemaOp = serde_json::from_str(&sync_op.payload_json)?;

    // Idempotency & causal deferral checks for CreateTable / AddColumn / CreateRelation / CreateScript.
    match &schema_op {
        SchemaOp::CreateTable {
            table_id: Some(tid),
            ..
        } => {
            if catalog::load_table(conn, *tid).is_ok() {
                return Ok(SchemaApplyResult::Superseded);
            }
        }
        SchemaOp::AddColumn { table_id, column } => {
            if catalog::load_table(conn, *table_id).is_err() {
                return Ok(SchemaApplyResult::Defer(format!(
                    "waiting_for_table:{table_id}"
                )));
            }
            if let Some(cid) = column.column_id
                && schema_ops::load_column(conn, *table_id, cid).is_ok()
            {
                return Ok(SchemaApplyResult::Superseded);
            }
        }
        SchemaOp::CreateRelation {
            relation_id: Some(rid),
            source_table_id,
            target_table_id,
            ..
        } => {
            if catalog::load_relation(conn, *rid).is_ok() {
                return Ok(SchemaApplyResult::Superseded);
            }
            if catalog::load_table(conn, *source_table_id).is_err()
                || catalog::load_table(conn, *target_table_id).is_err()
            {
                return Ok(SchemaApplyResult::Defer(format!(
                    "waiting_for_relation_tables:{rid}"
                )));
            }
        }
        SchemaOp::CreateScript {
            script_id: Some(sid),
            table_id,
            ..
        } => {
            if catalog::load_script(conn, *sid).is_ok() {
                return Ok(SchemaApplyResult::Superseded);
            }
            if let Some(tid) = table_id
                && catalog::load_table(conn, *tid).is_err()
            {
                return Ok(SchemaApplyResult::Defer(format!(
                    "waiting_for_script_table:{tid}"
                )));
            }
        }
        _ => {}
    }

    // LWW check for mutable schema attributes using `_skra_schema_hlc`.
    let lww_key = schema_op_lww_key(conn, &schema_op);
    if let Some((ekind, eid, attr)) = lww_key
        && let Some((prev_hlc, prev_op)) = load_schema_hlc(conn, ekind, &eid, attr)?
        && !hlc_op_wins(&sync_op.hlc, sync_op.op_id, &prev_hlc, prev_op)
    {
        return Ok(SchemaApplyResult::Superseded);
    }

    let res =
        schema_ops::apply_schema_op_with_sync_flag(conn, paths, &schema_op, false, None, false);
    match res {
        Ok(cmd_out) => {
            record_schema_hlc_if_applicable(conn, lww_key, sync_op)?;
            Ok(SchemaApplyResult::Applied {
                table_id: cmd_out.table_id,
                conflict_logged: false,
            })
        }
        Err(StorageError::DuplicateName { .. }) => {
            // Concurrent peers created or renamed distinct entities with the exact same name.
            // Deterministically disambiguate with a short UUID suffix so sync NEVER bricks!
            if let Some(disambiguated) = disambiguate_schema_op_name(&schema_op, sync_op) {
                match schema_ops::apply_schema_op_with_sync_flag(
                    conn,
                    paths,
                    &disambiguated,
                    false,
                    None,
                    false,
                ) {
                    Ok(cmd_out) => {
                        record_schema_hlc_if_applicable(conn, lww_key, sync_op)?;
                        log_schema_conflict(
                            conn,
                            &schema_op,
                            sync_op,
                            "duplicate_name_disambiguated",
                        )?;
                        Ok(SchemaApplyResult::Applied {
                            table_id: cmd_out.table_id,
                            conflict_logged: true,
                        })
                    }
                    Err(StorageError::DuplicateName { .. }) => {
                        log_schema_conflict(
                            conn,
                            &schema_op,
                            sync_op,
                            "duplicate_name_superseded",
                        )?;
                        Ok(SchemaApplyResult::Superseded)
                    }
                    Err(other) => Err(other),
                }
            } else {
                log_schema_conflict(conn, &schema_op, sync_op, "duplicate_name_superseded")?;
                Ok(SchemaApplyResult::Superseded)
            }
        }
        Err(
            StorageError::TableNotFound(_)
            | StorageError::ColumnNotFound { .. }
            | StorageError::RelationNotFound(_)
            | StorageError::ScriptNotFound(_),
        ) => Ok(SchemaApplyResult::Defer("missing_schema_target".to_owned())),
        Err(StorageError::InvalidState {
            code:
                "table_already_archived"
                | "table_not_archived"
                | "column_already_archived"
                | "column_not_archived"
                | "relation_already_archived"
                | "script_is_archived",
        }) => {
            record_schema_hlc_if_applicable(conn, lww_key, sync_op)?;
            Ok(SchemaApplyResult::Superseded)
        }
        Err(
            StorageError::InvalidState {
                code:
                    "must_archive_before_purge"
                    | "table_referenced_by_relation"
                    | "column_referenced_by_formula"
                    | "cannot_archive_relation_column",
            }
            | StorageError::ValidationFailed { .. },
        ) => {
            // Causal race (e.g., formula/relation referencing target or archive not yet applied):
            // defer cleanly instead of aborting the entire sync batch.
            Ok(SchemaApplyResult::Defer(
                "schema_precondition_pending".to_owned(),
            ))
        }
        Err(other) => Err(other),
    }
}

fn record_schema_hlc_if_applicable(
    conn: &Connection,
    lww_key: Option<(&'static str, [u8; 16], &'static str)>,
    sync_op: &SyncOp,
) -> Result<(), StorageError> {
    if let Some((ekind, eid, attr)) = lww_key {
        upsert_schema_hlc(conn, ekind, &eid, attr, &sync_op.hlc, sync_op.op_id)?;
    }
    Ok(())
}

fn short_suffix(bytes: &[u8; 16]) -> String {
    format!("{:02x}{:02x}{:02x}", bytes[13], bytes[14], bytes[15])
}

fn append_api_suffix(name: &ApiName, suffix: &str) -> Option<ApiName> {
    let base = name.as_str();
    let max_base = 63usize.saturating_sub(suffix.len() + 1);
    let prefix: String = base.chars().take(max_base).collect();
    ApiName::new(format!("{prefix}_{suffix}")).ok()
}

fn append_display_suffix(name: &DisplayName, suffix: &str) -> Option<DisplayName> {
    let base = name.as_str();
    let max_base = 120usize.saturating_sub(suffix.len() + 3);
    let prefix: String = base.chars().take(max_base).collect();
    DisplayName::new(format!("{prefix} ({suffix})")).ok()
}

#[allow(clippy::too_many_lines)]
fn disambiguate_schema_op_name(op: &SchemaOp, sync_op: &SyncOp) -> Option<SchemaOp> {
    let sfx = short_suffix(sync_op.op_id.as_bytes());
    match op {
        SchemaOp::CreateTable {
            table_id,
            api_name,
            display_name,
            description,
            columns,
        } => {
            let tag = table_id
                .as_ref()
                .map_or_else(|| sfx.clone(), |t| short_suffix(t.as_bytes()));
            Some(SchemaOp::CreateTable {
                table_id: *table_id,
                api_name: append_api_suffix(api_name, &tag)?,
                display_name: append_display_suffix(display_name, &tag)?,
                description: description.clone(),
                columns: columns.clone(),
            })
        }
        SchemaOp::AddColumn { table_id, column } => {
            let tag = column
                .column_id
                .as_ref()
                .map_or_else(|| sfx.clone(), |c| short_suffix(c.as_bytes()));
            let mut next = column.as_ref().clone();
            next.api_name = append_api_suffix(&next.api_name, &tag)?;
            next.display_name = append_display_suffix(&next.display_name, &tag)?;
            Some(SchemaOp::AddColumn {
                table_id: *table_id,
                column: Box::new(next),
            })
        }
        SchemaOp::CreateRelation {
            relation_id,
            source_column_id,
            source_table_id,
            target_table_id,
            api_name,
            display_name,
            kind,
            on_delete,
            reverse_api_name,
            reverse_display_name,
        } => {
            let tag = relation_id
                .as_ref()
                .map_or_else(|| sfx.clone(), |r| short_suffix(r.as_bytes()));
            Some(SchemaOp::CreateRelation {
                relation_id: *relation_id,
                source_column_id: *source_column_id,
                source_table_id: *source_table_id,
                target_table_id: *target_table_id,
                api_name: append_api_suffix(api_name, &tag)?,
                display_name: append_display_suffix(display_name, &tag)?,
                kind: *kind,
                on_delete: *on_delete,
                reverse_api_name: reverse_api_name
                    .as_ref()
                    .and_then(|a| append_api_suffix(a, &tag)),
                reverse_display_name: reverse_display_name
                    .as_ref()
                    .and_then(|d| append_display_suffix(d, &tag)),
            })
        }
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
            let tag = script_id
                .as_ref()
                .map_or_else(|| sfx.clone(), |s| short_suffix(s.as_bytes()));
            Some(SchemaOp::CreateScript {
                script_id: *script_id,
                table_id: *table_id,
                api_name: append_api_suffix(api_name, &tag)?,
                display_name: append_display_suffix(display_name, &tag)?,
                kind: *kind,
                trigger_event: *trigger_event,
                source: source.clone(),
                trust_state: *trust_state,
                enabled: *enabled,
            })
        }
        SchemaOp::RenameTableDisplay {
            table_id,
            new_display_name,
        } => Some(SchemaOp::RenameTableDisplay {
            table_id: *table_id,
            new_display_name: append_display_suffix(new_display_name, &sfx)?,
        }),
        SchemaOp::RenameTableApi {
            table_id,
            new_api_name,
        } => Some(SchemaOp::RenameTableApi {
            table_id: *table_id,
            new_api_name: append_api_suffix(new_api_name, &sfx)?,
        }),
        SchemaOp::RenameColumnDisplay {
            table_id,
            column_id,
            new_display_name,
        } => Some(SchemaOp::RenameColumnDisplay {
            table_id: *table_id,
            column_id: *column_id,
            new_display_name: append_display_suffix(new_display_name, &sfx)?,
        }),
        SchemaOp::RenameColumnApi {
            table_id,
            column_id,
            new_api_name,
        } => Some(SchemaOp::RenameColumnApi {
            table_id: *table_id,
            column_id: *column_id,
            new_api_name: append_api_suffix(new_api_name, &sfx)?,
        }),
        _ => None,
    }
}

fn log_schema_conflict(
    conn: &Connection,
    schema_op: &SchemaOp,
    sync_op: &SyncOp,
    reason: &str,
) -> Result<(), StorageError> {
    let tid = sync_op
        .target_table
        .unwrap_or_else(|| TableId::from_bytes([0u8; 16]));
    let rid = RecordId::from_bytes(*sync_op.op_id.as_bytes());
    let detail = serde_json::json!({
        "reason": reason,
        "schema_op": schema_op,
    });
    insert_conflict(
        conn,
        tid,
        rid,
        sync_op.target_column,
        ConflictKind::Schema,
        sync_op.op_id,
        sync_op.op_id,
        &serde_json::to_string(&detail)?,
        &sync_op.hlc,
        now_ms(),
    )
}
