//! Relation membership and nested `RelationMatches` EXISTS subquery compilation.

use std::collections::HashMap;

use rusqlite::types::Value as SqlValue;
use skra_model::{
    FilterExpr, RecordId, RelationDef, RelationDirection, RelationId, RelationKind, TableId,
};

use super::filter::compile_filter_expr;
use super::{CompileState, MAX_IN_LIST_LEN, validate_physical_ident};
use crate::error::QueryError;

// --- Relation Filter Subqueries ---

pub(super) fn compile_relation_in(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    relation_id: RelationId,
    direction: RelationDirection,
    target_ids: &[RecordId],
) -> Result<String, QueryError> {
    if target_ids.len() > MAX_IN_LIST_LEN {
        return Err(QueryError::LimitExceeded {
            limit: "in_list_len",
            max: MAX_IN_LIST_LEN,
        });
    }
    if target_ids.is_empty() {
        return Ok("0".to_owned());
    }

    let rel = st.active_relation(relation_id)?;
    let (remote_table_id, _) = validate_relation_direction(table_id, rel, direction)?;
    let remote_tbl = st.active_table(remote_table_id)?;
    let remote_q = validate_physical_ident(&remote_tbl.physical_name)?;

    let mut ph = Vec::with_capacity(target_ids.len());
    for tid in target_ids {
        ph.push(st.bind(SqlValue::Blob(tid.as_bytes().to_vec()))?);
    }
    let list = ph.join(", ");

    match (rel.kind, direction) {
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Forward,
        ) => {
            let fk_col = st.active_column(rel.source_table_id, rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            Ok(format!(
                "({alias}.{fk_q} IN ({list}) AND EXISTS (SELECT 1 FROM {remote_q} AS _rt WHERE _rt._id = {alias}.{fk_q} AND _rt._deleted_at IS NULL))"
            ))
        }
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Reverse,
        ) => {
            let fk_col = st.active_column(rel.source_table_id, rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            let ra = st.next_alias("_rev");
            Ok(format!(
                "EXISTS (SELECT 1 FROM {remote_q} AS {ra} WHERE {ra}.{fk_q} = {alias}._id AND {ra}._deleted_at IS NULL AND {ra}._id IN ({list}))"
            ))
        }
        (RelationKind::ManyToMany, dir) => {
            let jname = rel
                .join_table_name
                .as_deref()
                .ok_or_else(|| QueryError::CorruptedResult("missing join table".to_owned()))?;
            let jq = validate_physical_ident(jname)?;
            let ja = st.next_alias("_j");
            let ra = st.next_alias("_rt");
            let (own_col, rem_col) = match dir {
                RelationDirection::Forward => ("_source_id", "_target_id"),
                RelationDirection::Reverse => ("_target_id", "_source_id"),
            };
            Ok(format!(
                "EXISTS (SELECT 1 FROM {jq} AS {ja} JOIN {remote_q} AS {ra} ON {ra}._id = {ja}.{rem_col} WHERE {ja}.{own_col} = {alias}._id AND {ja}._deleted_at IS NULL AND {ra}._deleted_at IS NULL AND {ja}.{rem_col} IN ({list}))"
            ))
        }
    }
}

pub(super) fn compile_relation_has_all(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    relation_id: RelationId,
    direction: RelationDirection,
    target_ids: &[RecordId],
) -> Result<String, QueryError> {
    if target_ids.len() > MAX_IN_LIST_LEN {
        return Err(QueryError::LimitExceeded {
            limit: "in_list_len",
            max: MAX_IN_LIST_LEN,
        });
    }
    let mut unique: Vec<RecordId> = target_ids.to_vec();
    unique.sort();
    unique.dedup();
    if unique.is_empty() {
        return Ok("1".to_owned());
    }
    let mut checks = Vec::with_capacity(unique.len());
    for rid in unique {
        checks.push(compile_relation_in(
            st,
            table_id,
            alias,
            relation_id,
            direction,
            &[rid],
        )?);
    }
    Ok(checks.join(" AND "))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_relation_matches(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    relation_id: RelationId,
    direction: RelationDirection,
    filter: &FilterExpr,
    depth: usize,
    rel_depth: usize,
) -> Result<String, QueryError> {
    let rel = st.active_relation(relation_id)?;
    let (remote_table_id, _) = validate_relation_direction(table_id, rel, direction)?;
    let remote_tbl = st.active_table(remote_table_id)?;
    let remote_q = validate_physical_ident(&remote_tbl.physical_name)?;
    let ra = st.next_alias("_rm");
    let empty_preagg = HashMap::new();
    let sub_pred = compile_filter_expr(
        st,
        remote_tbl.id,
        &ra,
        filter,
        &empty_preagg,
        depth + 1,
        rel_depth,
    )?;

    match (rel.kind, direction) {
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Forward,
        ) => {
            let fk_col = st.active_column(rel.source_table_id, rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            Ok(format!(
                "EXISTS (SELECT 1 FROM {remote_q} AS {ra} WHERE {ra}._id = {alias}.{fk_q} AND {ra}._deleted_at IS NULL AND ({sub_pred}))"
            ))
        }
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Reverse,
        ) => {
            let fk_col = st.active_column(rel.source_table_id, rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            Ok(format!(
                "EXISTS (SELECT 1 FROM {remote_q} AS {ra} WHERE {ra}.{fk_q} = {alias}._id AND {ra}._deleted_at IS NULL AND ({sub_pred}))"
            ))
        }
        (RelationKind::ManyToMany, dir) => {
            let jname = rel
                .join_table_name
                .as_deref()
                .ok_or_else(|| QueryError::CorruptedResult("missing join table".to_owned()))?;
            let jq = validate_physical_ident(jname)?;
            let ja = st.next_alias("_jm");
            let (own_col, rem_col) = match dir {
                RelationDirection::Forward => ("_source_id", "_target_id"),
                RelationDirection::Reverse => ("_target_id", "_source_id"),
            };
            Ok(format!(
                "EXISTS (SELECT 1 FROM {jq} AS {ja} JOIN {remote_q} AS {ra} ON {ra}._id = {ja}.{rem_col} WHERE {ja}.{own_col} = {alias}._id AND {ja}._deleted_at IS NULL AND {ra}._deleted_at IS NULL AND ({sub_pred}))"
            ))
        }
    }
}

fn validate_relation_direction(
    table_id: TableId,
    rel: &RelationDef,
    direction: RelationDirection,
) -> Result<(TableId, TableId), QueryError> {
    match direction {
        RelationDirection::Forward => {
            if rel.source_table_id != table_id {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "Forward relation predicate does not match source table".to_owned(),
                });
            }
            Ok((rel.target_table_id, rel.source_table_id))
        }
        RelationDirection::Reverse => {
            if rel.target_table_id != table_id {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "Reverse relation predicate does not match target table".to_owned(),
                });
            }
            Ok((rel.source_table_id, rel.target_table_id))
        }
    }
}
