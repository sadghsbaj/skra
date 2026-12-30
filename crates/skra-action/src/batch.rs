//! Composable atomic batch resolver supporting `$ref:<step>.record_id` parent->child
//! ID forwarding and per-step scope enforcement.

use std::collections::BTreeMap;

use skra_model::{CatalogSnapshot, CellValue, ColumnId, Command, RecordId, TableId};

use crate::envelope::CallerIdentity;
use crate::error::{ApiError, ApiErrorCode};
use crate::payloads::{BatchRecordRef, BatchStep};
use crate::policy::{check_relation_values_scope, check_table_read, check_table_write};
use crate::resolver::{CatalogResolver, EntityRef};

/// Resolved batch command list alongside summary flags for policy checks.
pub(crate) struct ResolvedBatch {
    pub commands: Vec<Command>,
    pub first_table: Option<TableId>,
    pub has_soft_delete: bool,
}

/// Resolves all [`BatchStep`]s against `catalog`, enforcing write/read scopes and resolving
/// `"$ref:<idx>.record_id"` references strictly against earlier steps.
#[allow(clippy::too_many_lines)]
pub(crate) fn resolve_batch_steps(
    identity: &CallerIdentity,
    catalog: &CatalogSnapshot,
    steps: &[BatchStep],
) -> Result<ResolvedBatch, ApiError> {
    let resolver = CatalogResolver::new(catalog);
    let mut commands: Vec<Command> = Vec::with_capacity(steps.len());
    let mut generated_ids: Vec<Option<RecordId>> = Vec::with_capacity(steps.len());
    let mut first_table: Option<TableId> = None;
    let mut has_soft_delete = false;

    for (step_idx, step) in steps.iter().enumerate() {
        match step {
            BatchStep::Insert {
                table,
                record_id,
                values,
                relation_refs,
            } => {
                let tbl = resolver.resolve_table(table)?;
                check_table_write(identity, tbl.id)?;
                if first_table.is_none() {
                    first_table = Some(tbl.id);
                }
                let assigned_id = record_id.unwrap_or_else(RecordId::new_v7);
                let mut resolved_vals = resolver.resolve_record_values(tbl.id, values)?;
                apply_batch_relation_refs(
                    identity,
                    &resolver,
                    tbl.id,
                    relation_refs,
                    &generated_ids,
                    step_idx,
                    &mut resolved_vals,
                )?;
                check_relation_values_scope(identity, catalog, tbl.id, &resolved_vals)?;
                generated_ids.push(Some(assigned_id));
                commands.push(Command::InsertRecord {
                    table_id: tbl.id,
                    record_id: Some(assigned_id),
                    values: resolved_vals,
                });
            }
            BatchStep::Update {
                table,
                record_id,
                patch,
                relation_refs,
            } => {
                let tbl = resolver.resolve_table(table)?;
                check_table_write(identity, tbl.id)?;
                if first_table.is_none() {
                    first_table = Some(tbl.id);
                }
                let rid = resolve_batch_record_ref(record_id, &generated_ids, step_idx)?;
                let mut resolved_patch = resolver.resolve_record_values(tbl.id, patch)?;
                apply_batch_relation_refs(
                    identity,
                    &resolver,
                    tbl.id,
                    relation_refs,
                    &generated_ids,
                    step_idx,
                    &mut resolved_patch,
                )?;
                check_relation_values_scope(identity, catalog, tbl.id, &resolved_patch)?;
                generated_ids.push(Some(rid));
                commands.push(Command::UpdateRecord {
                    table_id: tbl.id,
                    record_id: rid,
                    patch: resolved_patch,
                });
            }
            BatchStep::SoftDelete { table, record_id } => {
                let tbl = resolver.resolve_table(table)?;
                check_table_write(identity, tbl.id)?;
                if first_table.is_none() {
                    first_table = Some(tbl.id);
                }
                has_soft_delete = true;
                let rid = resolve_batch_record_ref(record_id, &generated_ids, step_idx)?;
                generated_ids.push(Some(rid));
                commands.push(Command::SoftDeleteRecord {
                    table_id: tbl.id,
                    record_id: rid,
                });
            }
            BatchStep::Restore { table, record_id } => {
                let tbl = resolver.resolve_table(table)?;
                check_table_write(identity, tbl.id)?;
                if first_table.is_none() {
                    first_table = Some(tbl.id);
                }
                let rid = resolve_batch_record_ref(record_id, &generated_ids, step_idx)?;
                generated_ids.push(Some(rid));
                commands.push(Command::RestoreRecord {
                    table_id: tbl.id,
                    record_id: rid,
                });
            }
            BatchStep::Link {
                relation,
                source_table,
                source_id,
                target_id,
                sort_order,
            } => {
                let src_tbl = source_table
                    .as_ref()
                    .map(|t| resolver.resolve_table(t).map(|d| d.id))
                    .transpose()?;
                let rel = resolver.resolve_relation(src_tbl, relation)?;
                check_table_write(identity, rel.source_table_id)?;
                check_table_read(identity, rel.target_table_id)?;
                if first_table.is_none() {
                    first_table = Some(rel.source_table_id);
                }
                let sid = resolve_batch_record_ref(source_id, &generated_ids, step_idx)?;
                let tid = resolve_batch_record_ref(target_id, &generated_ids, step_idx)?;
                generated_ids.push(None);
                commands.push(Command::LinkRecords {
                    relation_id: rel.id,
                    source_id: sid,
                    target_id: tid,
                    sort_order: *sort_order,
                });
            }
            BatchStep::Unlink {
                relation,
                source_table,
                source_id,
                target_id,
            } => {
                let src_tbl = source_table
                    .as_ref()
                    .map(|t| resolver.resolve_table(t).map(|d| d.id))
                    .transpose()?;
                let rel = resolver.resolve_relation(src_tbl, relation)?;
                check_table_write(identity, rel.source_table_id)?;
                check_table_read(identity, rel.target_table_id)?;
                if first_table.is_none() {
                    first_table = Some(rel.source_table_id);
                }
                let sid = resolve_batch_record_ref(source_id, &generated_ids, step_idx)?;
                let tid = resolve_batch_record_ref(target_id, &generated_ids, step_idx)?;
                generated_ids.push(None);
                commands.push(Command::UnlinkRecords {
                    relation_id: rel.id,
                    source_id: sid,
                    target_id: tid,
                });
            }
        }
    }

    Ok(ResolvedBatch {
        commands,
        first_table,
        has_soft_delete,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_batch_relation_refs(
    identity: &CallerIdentity,
    resolver: &CatalogResolver<'_>,
    table_id: TableId,
    relation_refs: &BTreeMap<String, BatchRecordRef>,
    generated_ids: &[Option<RecordId>],
    current_step: usize,
    target_values: &mut BTreeMap<ColumnId, CellValue>,
) -> Result<(), ApiError> {
    for (col_key, rec_ref) in relation_refs {
        let col_ref = EntityRef::<ColumnId>::parse_wire(col_key)?;
        let col = resolver.resolve_column(table_id, &col_ref)?;
        if let Some(target_tid) = col.type_config.target_table_id {
            check_table_read(identity, target_tid)?;
        }
        if target_values.contains_key(&col.id) {
            return Err(ApiError::new(
                ApiErrorCode::AmbiguousReference,
                format!("column `{col_key}` specified in both `values` and `relation_refs`"),
            ));
        }
        let rid = resolve_batch_record_ref(rec_ref, generated_ids, current_step)?;
        target_values.insert(col.id, CellValue::Relation(rid));
    }
    Ok(())
}

fn resolve_batch_record_ref(
    raw: &BatchRecordRef,
    generated_ids: &[Option<RecordId>],
    current_step: usize,
) -> Result<RecordId, ApiError> {
    if let Some(rest) = raw.0.strip_prefix("$ref:") {
        let idx_str = rest.strip_suffix(".record_id").ok_or_else(|| {
            ApiError::new(
                ApiErrorCode::InvalidInput,
                format!(
                    "invalid $ref `{}`; expected `$ref:<step_index>.record_id`",
                    raw.0
                ),
            )
        })?;
        let idx: usize = idx_str.parse().map_err(|_| {
            ApiError::new(
                ApiErrorCode::InvalidInput,
                format!("invalid $ref step index `{idx_str}`"),
            )
        })?;
        if idx >= current_step {
            return Err(ApiError::new(
                ApiErrorCode::InvalidInput,
                format!("$ref step {idx} must refer to a strictly earlier step (< {current_step})"),
            ));
        }
        return generated_ids.get(idx).copied().flatten().ok_or_else(|| {
            ApiError::new(
                ApiErrorCode::InvalidInput,
                format!("$ref step {idx} did not produce a record_id"),
            )
        });
    }
    raw.0.parse::<RecordId>().map_err(|_| {
        ApiError::new(
            ApiErrorCode::InvalidInput,
            format!("invalid record_id `{}`", raw.0),
        )
    })
}
