//! Helper utilities for compacted checkpoint export (`checkpoint.rs`): bulk HLC loaders,
//! archived entity disambiguation, `AddColumn` op emission, and genesis/clamped HLC helpers.

use std::collections::HashMap;

use rusqlite::{Connection, params};
use skra_model::{
    ApiName, ColumnDef, ColumnId, ColumnSpec, DisplayName, HlcTimestamp, NodeId, OpId, RecordId,
    RelationDef, SchemaOp, SyncOp, SyncOpKind, TableId,
};

use super::super::schema_v4::{hlc_op_wins, load_schema_hlc};
use crate::error::StorageError;

pub(super) type CellHlcMap = HashMap<(RecordId, ColumnId), (HlcTimestamp, OpId)>;

pub(super) fn bulk_load_table_record_hlcs(
    conn: &Connection,
    table_id: TableId,
) -> Result<HashMap<RecordId, (HlcTimestamp, OpId)>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT record_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
         FROM _skra_record_hlc
         WHERE table_id = ?1",
    )?;
    let mut rows = stmt.query(params![table_id.as_bytes().as_slice()])?;
    let mut out = HashMap::new();
    while let Some(r) = rows.next()? {
        let rec_b: Vec<u8> = r.get(0)?;
        let phys: i64 = r.get(1)?;
        let cnt: i64 = r.get(2)?;
        let node_s: String = r.get(3)?;
        let op_b: Vec<u8> = r.get(4)?;
        let node_id = NodeId::new(node_s)
            .ok_or_else(|| StorageError::CorruptedCatalog("invalid hlc_node_id".to_owned()))?;
        out.insert(
            RecordId::from_slice(&rec_b)?,
            (
                HlcTimestamp {
                    physical_ms: u64::try_from(phys).unwrap_or(0),
                    counter: u32::try_from(cnt).unwrap_or(0),
                    node_id,
                },
                OpId::from_slice(&op_b)?,
            ),
        );
    }
    Ok(out)
}

pub(super) fn bulk_load_table_cell_hlcs(
    conn: &Connection,
    table_id: TableId,
) -> Result<CellHlcMap, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT record_id, column_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
         FROM _skra_cell_hlc
         WHERE table_id = ?1",
    )?;
    let mut rows = stmt.query(params![table_id.as_bytes().as_slice()])?;
    let mut out = HashMap::new();
    while let Some(r) = rows.next()? {
        let rec_b: Vec<u8> = r.get(0)?;
        let col_b: Vec<u8> = r.get(1)?;
        let phys: i64 = r.get(2)?;
        let cnt: i64 = r.get(3)?;
        let node_s: String = r.get(4)?;
        let op_b: Vec<u8> = r.get(5)?;
        let node_id = NodeId::new(node_s)
            .ok_or_else(|| StorageError::CorruptedCatalog("invalid hlc_node_id".to_owned()))?;
        out.insert(
            (RecordId::from_slice(&rec_b)?, ColumnId::from_slice(&col_b)?),
            (
                HlcTimestamp {
                    physical_ms: u64::try_from(phys).unwrap_or(0),
                    counter: u32::try_from(cnt).unwrap_or(0),
                    node_id,
                },
                OpId::from_slice(&op_b)?,
            ),
        );
    }
    Ok(out)
}

pub(super) fn disambiguate_archived_col_names(col: &ColumnDef) -> (ApiName, DisplayName) {
    if col.archived_at.is_some() {
        let sfx = short_id(col.id.as_bytes());
        (
            safe_api(&col.api_name, &sfx),
            safe_disp(&col.display_name, &sfx),
        )
    } else {
        (col.api_name.clone(), col.display_name.clone())
    }
}

pub(super) fn push_add_column_op(
    ops: &mut Vec<SyncOp>,
    col: &ColumnDef,
    hlc: &HlcTimestamp,
) -> Result<(), StorageError> {
    let (api_name, display_name) = disambiguate_archived_col_names(col);
    let add_op = SchemaOp::AddColumn {
        table_id: col.table_id,
        column: Box::new(ColumnSpec {
            column_id: Some(col.id),
            api_name,
            display_name,
            field_type: col.field_type,
            type_config: col.type_config.clone(),
            constraints: col.constraints.clone(),
            default_value: col.default_value.clone(),
        }),
    };
    ops.push(SyncOp {
        op_id: OpId::new_v7(),
        hlc: hlc.clone(),
        kind: SyncOpKind::SchemaOp,
        target_table: Some(col.table_id),
        target_record: None,
        target_column: Some(col.id),
        payload_json: serde_json::to_string(&add_op)?,
    });
    Ok(())
}

pub(super) fn load_relation_archive_hlc(
    conn: &Connection,
    rel: &RelationDef,
) -> Result<Option<(HlcTimestamp, OpId)>, StorageError> {
    let col_h = load_schema_hlc(
        conn,
        "column",
        rel.source_column_id.as_bytes(),
        "archived_at",
    )?;
    let rel_h = load_schema_hlc(conn, "relation", rel.id.as_bytes(), "archived_at")?;
    Ok(match (col_h, rel_h) {
        (Some(c), Some(r)) => {
            if hlc_op_wins(&r.0, r.1, &c.0, c.1) {
                Some(r)
            } else {
                Some(c)
            }
        }
        (Some(c), None) => Some(c),
        (None, Some(r)) => Some(r),
        (None, None) => None,
    })
}

pub(super) fn genesis_hlc(node_id: &NodeId) -> HlcTimestamp {
    hlc_step(node_id, 0)
}

pub(super) fn hlc_step(node_id: &NodeId, counter: u32) -> HlcTimestamp {
    HlcTimestamp {
        physical_ms: 0,
        counter,
        node_id: node_id.clone(),
    }
}

pub(super) fn clamp_archive_hlc(h: HlcTimestamp) -> HlcTimestamp {
    if h.physical_ms == 0 {
        HlcTimestamp {
            physical_ms: 1,
            counter: h.counter,
            node_id: h.node_id,
        }
    } else {
        h
    }
}

pub(super) fn short_id(bytes: &[u8; 16]) -> String {
    format!("{:02x}{:02x}{:02x}", bytes[13], bytes[14], bytes[15])
}

pub(super) fn safe_api(name: &ApiName, sfx: &str) -> ApiName {
    let max_base = 63usize.saturating_sub(sfx.len() + 1);
    let prefix: String = name.as_str().chars().take(max_base).collect();
    ApiName::new(format!("{prefix}_{sfx}")).unwrap_or_else(|_| name.clone())
}

pub(super) fn safe_disp(name: &DisplayName, sfx: &str) -> DisplayName {
    let max_base = 120usize.saturating_sub(sfx.len() + 3);
    let prefix: String = name.as_str().chars().take(max_base).collect();
    DisplayName::new(format!("{prefix} ({sfx})")).unwrap_or_else(|_| name.clone())
}
