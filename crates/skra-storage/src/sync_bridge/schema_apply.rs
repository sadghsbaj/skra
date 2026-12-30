//! Remote [`SchemaOp`] CRDT application with LWW conflict resolution (`_skra_schema_hlc`),
//! purged-entity tombstones (`_skra_sync_purged_entities`), and strictly symmetric deterministic
//! disambiguation on concurrent `DuplicateName` collisions.

use rusqlite::{Connection, params};
use skra_model::{
    ApiName, ColumnId, ConflictKind, DisplayName, RecordId, SchemaOp, ScriptId, SyncOp, TableId,
};

use super::conflicts::insert_conflict;
use super::schema_v4::{
    hlc_op_wins, load_schema_hlc, mark_entity_purged, purge_pending_ops_for_entity,
    schema_op_lww_key, schema_op_targets_purged_entity, upsert_schema_hlc_monotonic,
};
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
    /// Already present, superseded by a strictly newer `_skra_schema_hlc` entry, or targeting an
    /// irreversibly purged entity.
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

    // Drop any op targeting an irreversibly purged table/column so it never wedges `_skra_sync_pending`.
    if schema_op_targets_purged_entity(conn, &schema_op)? {
        // If a concurrent `CreateScript` for a now-purged table is discarded, also record its
        // `script_id` as purged so concurrent `UpsertDashboard(ActionButtons { script_id })`
        // converges symmetrically with peers that purged the table after receiving the script.
        if let SchemaOp::CreateScript {
            script_id: Some(sid),
            table_id: Some(_),
            ..
        } = &schema_op
        {
            mark_entity_purged(conn, "script", sid.as_bytes(), now_ms())?;
        }
        return Ok(SchemaApplyResult::Superseded);
    }

    // Engine Format v5 views, dashboards, and import profiles use dedicated LWW + tombstone apply.
    if let Some(v5_result) =
        super::v5_sync::try_apply_remote_v5_op(conn, paths, &schema_op, sync_op)?
    {
        return Ok(v5_result);
    }

    // Idempotency & causal deferral checks (matching strictly on `*NotFound` so real DB errors propagate!).
    match &schema_op {
        SchemaOp::CreateTable {
            table_id: Some(tid),
            ..
        } => match catalog::load_table(conn, *tid) {
            Ok(_) => return Ok(SchemaApplyResult::Superseded),
            Err(StorageError::TableNotFound(_)) => {}
            Err(e) => return Err(e),
        },
        SchemaOp::AddColumn { table_id, column } => {
            match catalog::load_table(conn, *table_id) {
                Ok(_) => {}
                Err(StorageError::TableNotFound(_)) => {
                    return Ok(SchemaApplyResult::Defer(format!(
                        "waiting_for_table:{table_id}"
                    )));
                }
                Err(e) => return Err(e),
            }
            if let Some(cid) = column.column_id {
                match schema_ops::load_column(conn, *table_id, cid) {
                    Ok(_) => return Ok(SchemaApplyResult::Superseded),
                    Err(StorageError::ColumnNotFound { .. }) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        SchemaOp::CreateRelation {
            relation_id: Some(rid),
            source_table_id,
            target_table_id,
            ..
        } => {
            match catalog::load_relation(conn, *rid) {
                Ok(_) => return Ok(SchemaApplyResult::Superseded),
                Err(StorageError::RelationNotFound(_)) => {}
                Err(e) => return Err(e),
            }
            for &tid in &[*source_table_id, *target_table_id] {
                match catalog::load_table(conn, tid) {
                    Ok(_) => {}
                    Err(StorageError::TableNotFound(_)) => {
                        return Ok(SchemaApplyResult::Defer(format!(
                            "waiting_for_relation_tables:{rid}"
                        )));
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        SchemaOp::CreateScript {
            script_id: Some(sid),
            table_id,
            ..
        } => {
            match catalog::load_script(conn, *sid) {
                Ok(_) => return Ok(SchemaApplyResult::Superseded),
                Err(StorageError::ScriptNotFound(_)) => {}
                Err(e) => return Err(e),
            }
            if let Some(tid) = table_id {
                match catalog::load_table(conn, *tid) {
                    Ok(_) => {}
                    Err(StorageError::TableNotFound(_)) => {
                        return Ok(SchemaApplyResult::Defer(format!(
                            "waiting_for_script_table:{tid}"
                        )));
                    }
                    Err(e) => return Err(e),
                }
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
            record_schema_hlc_if_applicable(conn, &schema_op, lww_key, sync_op)?;
            record_purge_tombstone_if_applicable(conn, &schema_op)?;
            Ok(SchemaApplyResult::Applied {
                table_id: cmd_out.table_id,
                conflict_logged: false,
            })
        }
        Err(StorageError::DuplicateName { .. }) => {
            resolve_duplicate_name_symmetrically(conn, paths, &schema_op, lww_key, sync_op)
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
            record_schema_hlc_if_applicable(conn, &schema_op, lww_key, sync_op)?;
            Ok(SchemaApplyResult::Superseded)
        }
        Err(
            StorageError::InvalidState {
                code:
                    "must_archive_before_purge"
                    | "table_referenced_by_relation"
                    | "column_referenced_by_formula"
                    | "relation_referenced_by_formula"
                    | "table_referenced_by_formula"
                    | "formula_referenced_by_materialized_formula"
                    | "formula_referenced_by_relation_formula"
                    | "relation_referenced_by_rollup"
                    | "table_referenced_by_rollup"
                    | "column_referenced_by_rollup"
                    | "cannot_archive_relation_column"
                    | "table_is_archived"
                    | "column_is_archived"
                    | "relation_is_archived"
                    | "relation_target_table_archived",
            }
            | StorageError::ValidationFailed { .. }
            | StorageError::Formula(_)
            | StorageError::Script(_),
        ) => {
            // Causal race (dependency not yet archived/restored or formula/script prerequisite missing):
            // defer cleanly instead of aborting the entire sync batch.
            Ok(SchemaApplyResult::Defer(
                "schema_precondition_pending".to_owned(),
            ))
        }
        Err(other) => Err(other),
    }
}

/// Strictly symmetric `DuplicateName` resolution so all peers converge to identical entity names:
/// - Across ALL distinct-entity collisions (`CreateTable`, `AddColumn`, `CreateRelation`,
///   `CreateScript`, `RenameTable*`, `RenameColumn*`), the **smaller entity UUID**
///   (`incoming_id < existing_id`) wins the canonical unsuffixed name.
/// - Only the colliding attribute (`api_name` and/or `display_name`) is suffixed, both when
///   renaming an existing local entity and when disambiguating the incoming op.
#[allow(clippy::too_many_lines)]
fn resolve_duplicate_name_symmetrically(
    conn: &mut Connection,
    paths: &BundlePaths,
    schema_op: &SchemaOp,
    lww_key: Option<(&'static str, [u8; 16], &'static str)>,
    sync_op: &SyncOp,
) -> Result<SchemaApplyResult, StorageError> {
    let Some((effective_op, existing_disambiguated)) =
        prepare_symmetric_disambiguation(conn, paths, schema_op, sync_op)?
    else {
        log_schema_conflict(conn, schema_op, sync_op, "duplicate_name_superseded")?;
        return Ok(SchemaApplyResult::Superseded);
    };

    match schema_ops::apply_schema_op_with_sync_flag(conn, paths, &effective_op, false, None, false)
    {
        Ok(cmd_out) => {
            record_schema_hlc_if_applicable(conn, schema_op, lww_key, sync_op)?;
            let reason = if existing_disambiguated {
                "duplicate_name_existing_disambiguated"
            } else {
                "duplicate_name_disambiguated"
            };
            log_schema_conflict(conn, schema_op, sync_op, reason)?;
            Ok(SchemaApplyResult::Applied {
                table_id: cmd_out.table_id,
                conflict_logged: true,
            })
        }
        Err(StorageError::DuplicateName { .. }) => {
            log_schema_conflict(conn, schema_op, sync_op, "duplicate_name_superseded")?;
            Ok(SchemaApplyResult::Superseded)
        }
        Err(other) => Err(other),
    }
}

/// Resolves each colliding attribute (`api_name` and/or `display_name`) independently using
/// `incoming_id < existing_id`: when incoming wins an attribute, the colliding local entity's
/// attribute ONLY is renamed (`record_sync = false`); when incoming loses an attribute, ONLY
/// incoming's colliding attribute is suffixed.
#[allow(clippy::too_many_lines)]
fn prepare_symmetric_disambiguation(
    conn: &mut Connection,
    paths: &BundlePaths,
    schema_op: &SchemaOp,
    sync_op: &SyncOp,
) -> Result<Option<(SchemaOp, bool)>, StorageError> {
    match schema_op {
        SchemaOp::CreateTable {
            table_id,
            api_name,
            display_name,
            description,
            columns,
        } => {
            let incoming_id =
                table_id.unwrap_or_else(|| TableId::from_bytes(*sync_op.op_id.as_bytes()));
            let incoming_sfx = short_suffix(incoming_id.as_bytes());
            let tables = catalog::load_all_tables(conn)?;
            let api_coll = tables
                .iter()
                .find(|t| {
                    t.archived_at.is_none()
                        && t.id != incoming_id
                        && t.api_name.as_str().eq_ignore_ascii_case(api_name.as_str())
                })
                .cloned();
            let disp_coll = tables
                .iter()
                .find(|t| {
                    t.archived_at.is_none()
                        && t.id != incoming_id
                        && t.display_name
                            .as_str()
                            .eq_ignore_ascii_case(display_name.as_str())
                })
                .cloned();
            if api_coll.is_none() && disp_coll.is_none() {
                return Ok(None);
            }

            let mut next_api = api_name.clone();
            let mut next_disp = display_name.clone();
            let mut existing_renamed = false;

            if let Some(existing) = api_coll {
                if incoming_id < existing.id {
                    let sfx = short_suffix(existing.id.as_bytes());
                    let Some(new_api) = append_api_suffix(&existing.api_name, &sfx) else {
                        return Ok(None);
                    };
                    let op = SchemaOp::RenameTableApi {
                        table_id: existing.id,
                        new_api_name: new_api,
                    };
                    if schema_ops::apply_schema_op_with_sync_flag(
                        conn, paths, &op, false, None, false,
                    )
                    .is_err()
                    {
                        return Ok(None);
                    }
                    existing_renamed = true;
                } else {
                    let Some(suffixed) = append_api_suffix(api_name, &incoming_sfx) else {
                        return Ok(None);
                    };
                    next_api = suffixed;
                }
            }

            if let Some(existing) = disp_coll {
                if incoming_id < existing.id {
                    let sfx = short_suffix(existing.id.as_bytes());
                    let Some(new_disp) = append_display_suffix(&existing.display_name, &sfx) else {
                        return Ok(None);
                    };
                    let op = SchemaOp::RenameTableDisplay {
                        table_id: existing.id,
                        new_display_name: new_disp,
                    };
                    if schema_ops::apply_schema_op_with_sync_flag(
                        conn, paths, &op, false, None, false,
                    )
                    .is_err()
                    {
                        return Ok(None);
                    }
                    existing_renamed = true;
                } else {
                    let Some(suffixed) = append_display_suffix(display_name, &incoming_sfx) else {
                        return Ok(None);
                    };
                    next_disp = suffixed;
                }
            }

            Ok(Some((
                SchemaOp::CreateTable {
                    table_id: *table_id,
                    api_name: next_api,
                    display_name: next_disp,
                    description: description.clone(),
                    columns: columns.clone(),
                },
                existing_renamed,
            )))
        }
        SchemaOp::AddColumn { table_id, column } => {
            let incoming_id = column
                .column_id
                .unwrap_or_else(|| ColumnId::from_bytes(*sync_op.op_id.as_bytes()));
            let Some((next_api, next_disp, existing_renamed)) = resolve_column_name_collision(
                conn,
                paths,
                *table_id,
                incoming_id,
                &column.api_name,
                &column.display_name,
            )?
            else {
                return Ok(None);
            };
            let mut next = column.as_ref().clone();
            next.api_name = next_api;
            next.display_name = next_disp;
            Ok(Some((
                SchemaOp::AddColumn {
                    table_id: *table_id,
                    column: Box::new(next),
                },
                existing_renamed,
            )))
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
            // Use `source_column_id` as the canonical column UUID (falling back to `relation_id`
            // only if `source_column_id` is absent) so `AddColumn` vs `CreateRelation` and
            // `CreateRelation` vs `CreateRelation` share the exact same tie-break and suffix.
            let incoming_col_id = source_column_id.unwrap_or_else(|| {
                relation_id.map_or_else(
                    || ColumnId::from_bytes(*sync_op.op_id.as_bytes()),
                    |r| ColumnId::from_bytes(*r.as_bytes()),
                )
            });
            let Some((next_api, next_disp, existing_renamed)) = resolve_column_name_collision(
                conn,
                paths,
                *source_table_id,
                incoming_col_id,
                api_name,
                display_name,
            )?
            else {
                return Ok(None);
            };
            Ok(Some((
                SchemaOp::CreateRelation {
                    relation_id: *relation_id,
                    source_column_id: *source_column_id,
                    source_table_id: *source_table_id,
                    target_table_id: *target_table_id,
                    api_name: next_api,
                    display_name: next_disp,
                    kind: *kind,
                    on_delete: *on_delete,
                    reverse_api_name: reverse_api_name.clone(),
                    reverse_display_name: reverse_display_name.clone(),
                },
                existing_renamed,
            )))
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
            let incoming_id =
                script_id.unwrap_or_else(|| ScriptId::from_bytes(*sync_op.op_id.as_bytes()));
            let colliding = catalog::load_all_scripts(conn)?.into_iter().find(|s| {
                s.archived_at.is_none()
                    && s.id != incoming_id
                    && s.table_id == *table_id
                    && s.api_name.as_str().eq_ignore_ascii_case(api_name.as_str())
            });
            let Some(existing) = colliding else {
                return Ok(None);
            };
            if incoming_id < existing.id {
                let sfx = short_suffix(existing.id.as_bytes());
                let Some(new_api) = append_api_suffix(&existing.api_name, &sfx) else {
                    return Ok(None);
                };
                conn.execute(
                    "UPDATE _skra_scripts SET api_name = ?1, updated_at = ?2 WHERE script_id = ?3",
                    params![
                        new_api.as_str(),
                        now_ms(),
                        existing.id.as_bytes().as_slice()
                    ],
                )?;
                Ok(Some((schema_op.clone(), true)))
            } else {
                let sfx = short_suffix(incoming_id.as_bytes());
                let Some(new_api) = append_api_suffix(api_name, &sfx) else {
                    return Ok(None);
                };
                Ok(Some((
                    SchemaOp::CreateScript {
                        script_id: *script_id,
                        table_id: *table_id,
                        api_name: new_api,
                        display_name: display_name.clone(),
                        kind: *kind,
                        trigger_event: *trigger_event,
                        source: source.clone(),
                        trust_state: *trust_state,
                        enabled: *enabled,
                    },
                    false,
                )))
            }
        }
        SchemaOp::RenameTableDisplay {
            table_id,
            new_display_name,
        } => {
            let colliding = catalog::load_all_tables(conn)?.into_iter().find(|t| {
                t.archived_at.is_none()
                    && t.id != *table_id
                    && t.display_name
                        .as_str()
                        .eq_ignore_ascii_case(new_display_name.as_str())
            });
            let Some(existing) = colliding else {
                return Ok(None);
            };
            if *table_id < existing.id {
                let sfx = short_suffix(existing.id.as_bytes());
                let Some(new_disp) = append_display_suffix(&existing.display_name, &sfx) else {
                    return Ok(None);
                };
                let op = SchemaOp::RenameTableDisplay {
                    table_id: existing.id,
                    new_display_name: new_disp,
                };
                if schema_ops::apply_schema_op_with_sync_flag(conn, paths, &op, false, None, false)
                    .is_err()
                {
                    return Ok(None);
                }
                Ok(Some((schema_op.clone(), true)))
            } else {
                let sfx = short_suffix(table_id.as_bytes());
                let Some(new_disp) = append_display_suffix(new_display_name, &sfx) else {
                    return Ok(None);
                };
                Ok(Some((
                    SchemaOp::RenameTableDisplay {
                        table_id: *table_id,
                        new_display_name: new_disp,
                    },
                    false,
                )))
            }
        }
        SchemaOp::RenameTableApi {
            table_id,
            new_api_name,
        } => {
            let colliding = catalog::load_all_tables(conn)?.into_iter().find(|t| {
                t.archived_at.is_none()
                    && t.id != *table_id
                    && t.api_name
                        .as_str()
                        .eq_ignore_ascii_case(new_api_name.as_str())
            });
            let Some(existing) = colliding else {
                return Ok(None);
            };
            if *table_id < existing.id {
                let sfx = short_suffix(existing.id.as_bytes());
                let Some(new_api) = append_api_suffix(&existing.api_name, &sfx) else {
                    return Ok(None);
                };
                let op = SchemaOp::RenameTableApi {
                    table_id: existing.id,
                    new_api_name: new_api,
                };
                if schema_ops::apply_schema_op_with_sync_flag(conn, paths, &op, false, None, false)
                    .is_err()
                {
                    return Ok(None);
                }
                Ok(Some((schema_op.clone(), true)))
            } else {
                let sfx = short_suffix(table_id.as_bytes());
                let Some(new_api) = append_api_suffix(new_api_name, &sfx) else {
                    return Ok(None);
                };
                Ok(Some((
                    SchemaOp::RenameTableApi {
                        table_id: *table_id,
                        new_api_name: new_api,
                    },
                    false,
                )))
            }
        }
        SchemaOp::RenameColumnDisplay {
            table_id,
            column_id,
            new_display_name,
        } => {
            let colliding = catalog::load_table_columns(conn, *table_id)?
                .into_iter()
                .find(|c| {
                    c.archived_at.is_none()
                        && c.id != *column_id
                        && c.display_name
                            .as_str()
                            .eq_ignore_ascii_case(new_display_name.as_str())
                });
            let Some(existing) = colliding else {
                return Ok(None);
            };
            if *column_id < existing.id {
                let sfx = short_suffix(existing.id.as_bytes());
                let Some(new_disp) = append_display_suffix(&existing.display_name, &sfx) else {
                    return Ok(None);
                };
                let op = SchemaOp::RenameColumnDisplay {
                    table_id: *table_id,
                    column_id: existing.id,
                    new_display_name: new_disp,
                };
                if schema_ops::apply_schema_op_with_sync_flag(conn, paths, &op, false, None, false)
                    .is_err()
                {
                    return Ok(None);
                }
                Ok(Some((schema_op.clone(), true)))
            } else {
                let sfx = short_suffix(column_id.as_bytes());
                let Some(new_disp) = append_display_suffix(new_display_name, &sfx) else {
                    return Ok(None);
                };
                Ok(Some((
                    SchemaOp::RenameColumnDisplay {
                        table_id: *table_id,
                        column_id: *column_id,
                        new_display_name: new_disp,
                    },
                    false,
                )))
            }
        }
        SchemaOp::RenameColumnApi {
            table_id,
            column_id,
            new_api_name,
        } => {
            let colliding = catalog::load_table_columns(conn, *table_id)?
                .into_iter()
                .find(|c| {
                    c.archived_at.is_none()
                        && c.id != *column_id
                        && c.api_name
                            .as_str()
                            .eq_ignore_ascii_case(new_api_name.as_str())
                });
            let Some(existing) = colliding else {
                return Ok(None);
            };
            if *column_id < existing.id {
                let sfx = short_suffix(existing.id.as_bytes());
                let Some(new_api) = append_api_suffix(&existing.api_name, &sfx) else {
                    return Ok(None);
                };
                let op = SchemaOp::RenameColumnApi {
                    table_id: *table_id,
                    column_id: existing.id,
                    new_api_name: new_api,
                };
                if schema_ops::apply_schema_op_with_sync_flag(conn, paths, &op, false, None, false)
                    .is_err()
                {
                    return Ok(None);
                }
                Ok(Some((schema_op.clone(), true)))
            } else {
                let sfx = short_suffix(column_id.as_bytes());
                let Some(new_api) = append_api_suffix(new_api_name, &sfx) else {
                    return Ok(None);
                };
                Ok(Some((
                    SchemaOp::RenameColumnApi {
                        table_id: *table_id,
                        column_id: *column_id,
                        new_api_name: new_api,
                    },
                    false,
                )))
            }
        }
        _ => Ok(None),
    }
}

fn resolve_column_name_collision(
    conn: &mut Connection,
    paths: &BundlePaths,
    table_id: TableId,
    incoming_col_id: ColumnId,
    api_name: &ApiName,
    display_name: &DisplayName,
) -> Result<Option<(ApiName, DisplayName, bool)>, StorageError> {
    let cols = catalog::load_table_columns(conn, table_id)?;
    let api_coll = cols
        .iter()
        .find(|c| {
            c.archived_at.is_none()
                && c.id != incoming_col_id
                && c.api_name.as_str().eq_ignore_ascii_case(api_name.as_str())
        })
        .cloned();
    let disp_coll = cols
        .iter()
        .find(|c| {
            c.archived_at.is_none()
                && c.id != incoming_col_id
                && c.display_name
                    .as_str()
                    .eq_ignore_ascii_case(display_name.as_str())
        })
        .cloned();
    if api_coll.is_none() && disp_coll.is_none() {
        return Ok(None);
    }

    let incoming_sfx = short_suffix(incoming_col_id.as_bytes());
    let mut next_api = api_name.clone();
    let mut next_disp = display_name.clone();
    let mut existing_renamed = false;

    if let Some(existing) = api_coll {
        if incoming_col_id < existing.id {
            let sfx = short_suffix(existing.id.as_bytes());
            let Some(new_api) = append_api_suffix(&existing.api_name, &sfx) else {
                return Ok(None);
            };
            let op = SchemaOp::RenameColumnApi {
                table_id,
                column_id: existing.id,
                new_api_name: new_api,
            };
            if schema_ops::apply_schema_op_with_sync_flag(conn, paths, &op, false, None, false)
                .is_err()
            {
                return Ok(None);
            }
            existing_renamed = true;
        } else {
            let Some(suffixed) = append_api_suffix(api_name, &incoming_sfx) else {
                return Ok(None);
            };
            next_api = suffixed;
        }
    }

    if let Some(existing) = disp_coll {
        if incoming_col_id < existing.id {
            let sfx = short_suffix(existing.id.as_bytes());
            let Some(new_disp) = append_display_suffix(&existing.display_name, &sfx) else {
                return Ok(None);
            };
            let op = SchemaOp::RenameColumnDisplay {
                table_id,
                column_id: existing.id,
                new_display_name: new_disp,
            };
            if schema_ops::apply_schema_op_with_sync_flag(conn, paths, &op, false, None, false)
                .is_err()
            {
                return Ok(None);
            }
            existing_renamed = true;
        } else {
            let Some(suffixed) = append_display_suffix(display_name, &incoming_sfx) else {
                return Ok(None);
            };
            next_disp = suffixed;
        }
    }

    Ok(Some((next_api, next_disp, existing_renamed)))
}

fn record_schema_hlc_if_applicable(
    conn: &Connection,
    schema_op: &SchemaOp,
    lww_key: Option<(&'static str, [u8; 16], &'static str)>,
    sync_op: &SyncOp,
) -> Result<(), StorageError> {
    if let SchemaOp::ChangeColumnType { column_id, .. } = schema_op {
        for attr in ["field_type", "type_config", "constraints"] {
            upsert_schema_hlc_monotonic(
                conn,
                "column",
                column_id.as_bytes(),
                attr,
                &sync_op.hlc,
                sync_op.op_id,
            )?;
        }
        return Ok(());
    }
    if let Some((ekind, eid, attr)) = lww_key {
        upsert_schema_hlc_monotonic(conn, ekind, &eid, attr, &sync_op.hlc, sync_op.op_id)?;
    }
    Ok(())
}

fn record_purge_tombstone_if_applicable(
    conn: &Connection,
    schema_op: &SchemaOp,
) -> Result<(), StorageError> {
    let ts = now_ms();
    match schema_op {
        SchemaOp::PurgeTable { table_id, .. } => {
            mark_entity_purged(conn, "table", table_id.as_bytes(), ts)?;
            purge_pending_ops_for_entity(conn, Some(*table_id), None, ts)?;
        }
        SchemaOp::PurgeColumn { column_id, .. } => {
            mark_entity_purged(conn, "column", column_id.as_bytes(), ts)?;
            purge_pending_ops_for_entity(conn, None, Some(*column_id), ts)?;
        }
        _ => {}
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
