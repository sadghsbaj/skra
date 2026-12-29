//! Compaction / Checkpoint snapshot exporter (`export_checkpoint_ops`).
//!
//! Exports a complete, self-contained, CRDT-faithful set of [`SyncOp`]s that preserves:
//! - Active AND archived tables, columns, relations, and scripts (with collision-safe creation
//!   followed by archive ops carrying stored `_skra_schema_hlc` watermarks)
//! - Formula columns in `FormulaDag` topological order
//! - Active AND soft-deleted records with strictly older `RecordInsert` genesis HLCs so
//!   `RecordTombstone` ALWAYS wins and deleted rows are NEVER resurrected
//! - ALL cell values including explicitly cleared (`NULL`) cells tracked in `_skra_cell_hlc`
//!   and values stored in archived physical columns
//! - Active M:N links AND unlinked M:N tombstones tracked in `_skra_link_hlc`

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;
use skra_model::{
    ApiName, CellValue, ColumnId, ColumnSpec, DisplayName, FieldType, HlcTimestamp, NodeId, OpId,
    RecordId, RelationKind, SchemaOp, SyncOp, SyncOpKind,
};

use super::schema_v4::{load_cell_hlc, load_link_hlc, load_record_hlc, load_schema_hlc};
use crate::catalog::{self, now_ms_u64};
use crate::convert::decode_sql_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;

/// Exports the full database state as a deterministic, replay-safe sequence of [`SyncOp`]s.
#[allow(clippy::too_many_lines)]
pub(super) fn export_checkpoint_ops_on_conn(
    conn: &Connection,
) -> Result<Vec<SyncOp>, StorageError> {
    let catalog = catalog::load_catalog(conn)?;
    let node_raw = catalog::get_meta(conn, "local_node_id")?;
    let node_id = NodeId::new(node_raw)
        .ok_or_else(|| StorageError::CorruptedCatalog("invalid local_node_id".to_owned()))?;
    let fallback_hlc = HlcTimestamp {
        physical_ms: now_ms_u64(),
        counter: 0,
        node_id: node_id.clone(),
    };
    let mut ops = Vec::new();

    // Track active table/column names so archived entities with colliding names are created
    // safely with temporary disambiguated names before being archived.
    let active_table_api: HashSet<String> = catalog
        .tables
        .iter()
        .filter(|t| t.archived_at.is_none())
        .map(|t| t.api_name.as_str().to_owned())
        .collect();
    let active_table_disp: HashSet<String> = catalog
        .tables
        .iter()
        .filter(|t| t.archived_at.is_none())
        .map(|t| t.display_name.as_str().to_lowercase())
        .collect();

    // 1. Tables + non-relation/non-formula/non-rollup columns.
    for tbl in &catalog.tables {
        let active_col_api: HashSet<String> = catalog
            .columns
            .iter()
            .filter(|c| c.table_id == tbl.id && c.archived_at.is_none())
            .map(|c| c.api_name.as_str().to_owned())
            .collect();
        let active_col_disp: HashSet<String> = catalog
            .columns
            .iter()
            .filter(|c| c.table_id == tbl.id && c.archived_at.is_none())
            .map(|c| c.display_name.as_str().to_lowercase())
            .collect();

        let base_cols: Vec<ColumnSpec> = catalog
            .columns
            .iter()
            .filter(|c| {
                c.table_id == tbl.id
                    && !matches!(
                        c.field_type,
                        FieldType::Relation1ToN
                            | FieldType::RelationManyToMany
                            | FieldType::Formula
                            | FieldType::Rollup
                    )
            })
            .map(|c| {
                let (api_name, display_name) = if c.archived_at.is_some()
                    && (active_col_api.contains(c.api_name.as_str())
                        || active_col_disp.contains(&c.display_name.as_str().to_lowercase()))
                {
                    let sfx = short_id(c.id.as_bytes());
                    (
                        safe_api(&c.api_name, &sfx),
                        safe_disp(&c.display_name, &sfx),
                    )
                } else {
                    (c.api_name.clone(), c.display_name.clone())
                };
                ColumnSpec {
                    column_id: Some(c.id),
                    api_name,
                    display_name,
                    field_type: c.field_type,
                    type_config: c.type_config.clone(),
                    constraints: c.constraints.clone(),
                    default_value: c.default_value.clone(),
                }
            })
            .collect();

        let (tbl_api, tbl_disp) = if tbl.archived_at.is_some()
            && (active_table_api.contains(tbl.api_name.as_str())
                || active_table_disp.contains(&tbl.display_name.as_str().to_lowercase()))
        {
            let sfx = short_id(tbl.id.as_bytes());
            (
                safe_api(&tbl.api_name, &sfx),
                safe_disp(&tbl.display_name, &sfx),
            )
        } else {
            (tbl.api_name.clone(), tbl.display_name.clone())
        };

        let create_op = SchemaOp::CreateTable {
            table_id: Some(tbl.id),
            api_name: tbl_api,
            display_name: tbl_disp,
            description: tbl.description.clone(),
            columns: base_cols,
        };
        ops.push(SyncOp {
            op_id: OpId::new_v7(),
            hlc: genesis_hlc(&node_id),
            kind: SyncOpKind::SchemaOp,
            target_table: Some(tbl.id),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&create_op)?,
        });
    }

    // 2. Relations (including archived relations with collision-safe names).
    for rel in &catalog.relations {
        let Some(src_col) = catalog
            .columns
            .iter()
            .find(|c| c.id == rel.source_column_id)
        else {
            continue;
        };
        let (api_name, display_name, rev_api, rev_disp) = if rel.archived_at.is_some() {
            let sfx = short_id(rel.id.as_bytes());
            (
                safe_api(&src_col.api_name, &sfx),
                safe_disp(&src_col.display_name, &sfx),
                rel.reverse_api_name.as_ref().map(|a| safe_api(a, &sfx)),
                rel.reverse_display_name
                    .as_ref()
                    .map(|d| safe_disp(d, &sfx)),
            )
        } else {
            (
                src_col.api_name.clone(),
                src_col.display_name.clone(),
                rel.reverse_api_name.clone(),
                rel.reverse_display_name.clone(),
            )
        };
        let rel_op = SchemaOp::CreateRelation {
            relation_id: Some(rel.id),
            source_column_id: Some(rel.source_column_id),
            source_table_id: rel.source_table_id,
            target_table_id: rel.target_table_id,
            api_name,
            display_name,
            kind: rel.kind,
            on_delete: rel.on_delete,
            reverse_api_name: rev_api,
            reverse_display_name: rev_disp,
        };
        ops.push(SyncOp {
            op_id: OpId::new_v7(),
            hlc: genesis_hlc(&node_id),
            kind: SyncOpKind::SchemaOp,
            target_table: Some(rel.source_table_id),
            target_record: None,
            target_column: Some(rel.source_column_id),
            payload_json: serde_json::to_string(&rel_op)?,
        });
    }

    // 3. Rollups & Formulas (Formulas in strict FormulaDag topological order!).
    for col in catalog
        .columns
        .iter()
        .filter(|c| c.field_type == FieldType::Rollup)
    {
        push_add_column_op(&mut ops, col, &genesis_hlc(&node_id))?;
    }

    let dag_opt = skra_script::FormulaDag::from_catalog(&catalog).ok();
    for tbl in &catalog.tables {
        let mut emitted = HashSet::new();
        if let Some(ref dag) = dag_opt {
            for cid in dag.all_materialized_formulas_topo(tbl.id) {
                if let Some(col) = catalog.columns.iter().find(|c| c.id == cid) {
                    push_add_column_op(&mut ops, col, &genesis_hlc(&node_id))?;
                    emitted.insert(cid);
                }
            }
        }
        // Emit any remaining volatile or archived formulas not covered by materialized topo order.
        let mut rest: Vec<_> = catalog
            .columns
            .iter()
            .filter(|c| {
                c.table_id == tbl.id
                    && c.field_type == FieldType::Formula
                    && !emitted.contains(&c.id)
            })
            .collect();
        rest.sort_by_key(|c| c.sort_order);
        for col in rest {
            push_add_column_op(&mut ops, col, &genesis_hlc(&node_id))?;
        }
    }

    // 4. Persisted scripts (active AND archived).
    let active_script_api: HashSet<String> = catalog
        .scripts
        .iter()
        .filter(|s| s.archived_at.is_none())
        .map(|s| s.api_name.as_str().to_owned())
        .collect();
    for script in &catalog.scripts {
        let (api_name, display_name) = if script.archived_at.is_some()
            && active_script_api.contains(script.api_name.as_str())
        {
            let sfx = short_id(script.id.as_bytes());
            (
                safe_api(&script.api_name, &sfx),
                safe_disp(&script.display_name, &sfx),
            )
        } else {
            (script.api_name.clone(), script.display_name.clone())
        };
        let s_op = SchemaOp::CreateScript {
            script_id: Some(script.id),
            table_id: script.table_id,
            api_name,
            display_name,
            kind: script.kind,
            trigger_event: script.trigger_event,
            source: script.source.clone(),
            trust_state: script.trust_state,
            enabled: script.enabled,
        };
        ops.push(SyncOp {
            op_id: OpId::new_v7(),
            hlc: genesis_hlc(&node_id),
            kind: SyncOpKind::SchemaOp,
            target_table: script.table_id,
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&s_op)?,
        });
    }

    // 5. All records & winning cell values (including NULL-cleared cells & archived columns,
    //    AND strictly older genesis RecordInsert HLC so tombstones are NEVER resurrected!).
    for tbl in &catalog.tables {
        let tbl_q = quote_ident(&tbl.physical_name);
        let phys_cols: Vec<_> = catalog
            .columns
            .iter()
            .filter(|c| {
                c.table_id == tbl.id
                    && c.field_type.has_physical_column()
                    && c.field_type != FieldType::Formula
            })
            .collect();

        let select_cols = if phys_cols.is_empty() {
            String::new()
        } else {
            let parts: Vec<String> = phys_cols
                .iter()
                .map(|c| quote_ident(&c.physical_name))
                .collect();
            format!(", {}", parts.join(", "))
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT _id, _created_at, _deleted_at{select_cols} FROM {tbl_q} ORDER BY _id ASC"
        ))?;
        let mut rows = stmt.query([])?;

        while let Some(r) = rows.next()? {
            let rid_b: Vec<u8> = r.get(0)?;
            let rid = RecordId::from_slice(&rid_b)?;
            let created_at: i64 = r.get(1)?;
            let deleted_at: Option<i64> = r.get(2)?;

            let (rec_hlc, rec_op_id) = match load_record_hlc(conn, tbl.id, rid)? {
                Some((_, h, oid)) => (h, oid),
                None => (fallback_hlc.clone(), OpId::new_v7()),
            };

            // For deleted records, emit RecordInsert with genesis HLC strictly `< rec_hlc`
            // so `RecordTombstone(rec_hlc, rec_op_id)` ALWAYS wins LWW and never resurrects!
            let (insert_hlc, insert_op_id) = if deleted_at.is_some() {
                (genesis_hlc(&rec_hlc.node_id), OpId::from_bytes([0u8; 16]))
            } else {
                (rec_hlc.clone(), rec_op_id)
            };
            // Ensure unique op_id for genesis inserts across records without exceeding rec_op_id
            // when rec_hlc.physical_ms > 0 (which is always true for real HLCs).
            let insert_op_id = if deleted_at.is_some() && rec_hlc.physical_ms > 0 {
                OpId::new_v7()
            } else {
                insert_op_id
            };

            ops.push(SyncOp {
                op_id: insert_op_id,
                hlc: insert_hlc,
                kind: SyncOpKind::RecordInsert,
                target_table: Some(tbl.id),
                target_record: Some(rid),
                target_column: None,
                payload_json: serde_json::to_string(
                    &serde_json::json!({ "created_at": created_at }),
                )?,
            });

            for (idx, col) in phys_cols.iter().enumerate() {
                let sql_v: rusqlite::types::Value = r.get(3 + idx)?;
                let val = decode_sql_value(sql_v, col.field_type, &col.type_config)?;
                let cell_hlc_opt = load_cell_hlc(conn, tbl.id, rid, col.id)?;

                // Export EVERY non-null cell AND every explicitly tracked NULL cell so cleared
                // values are preserved with their original HLC and cannot be resurrected!
                if matches!(val, CellValue::Null) && cell_hlc_opt.is_none() {
                    continue;
                }
                let (ch, coid) =
                    cell_hlc_opt.unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()));
                ops.push(SyncOp {
                    op_id: coid,
                    hlc: ch,
                    kind: SyncOpKind::CellSet,
                    target_table: Some(tbl.id),
                    target_record: Some(rid),
                    target_column: Some(col.id),
                    payload_json: serde_json::to_string(&val)?,
                });
            }

            if let Some(del_ts) = deleted_at {
                ops.push(SyncOp {
                    op_id: rec_op_id,
                    hlc: rec_hlc,
                    kind: SyncOpKind::RecordTombstone,
                    target_table: Some(tbl.id),
                    target_record: Some(rid),
                    target_column: None,
                    payload_json: serde_json::to_string(
                        &serde_json::json!({ "deleted_at": del_ts }),
                    )?,
                });
            }
        }
    }

    // 6. M:N links (BOTH active links AND unlinked tombstones from `_skra_link_hlc`!).
    let rel_by_id: HashMap<_, _> = catalog.relations.iter().map(|r| (r.id, r)).collect();
    let mut emitted_links: HashSet<(skra_model::RelationId, RecordId, RecordId)> = HashSet::new();
    {
        let mut stmt = conn.prepare(
            "SELECT relation_id, source_id, target_id, is_linked, sort_order,
                    hlc_phys_ms, hlc_counter, hlc_node_id, op_id
             FROM _skra_link_hlc",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let rel_b: Vec<u8> = r.get(0)?;
            let src_b: Vec<u8> = r.get(1)?;
            let dst_b: Vec<u8> = r.get(2)?;
            let is_linked: i64 = r.get(3)?;
            let sort_order: i64 = r.get(4)?;
            let phys: i64 = r.get(5)?;
            let cnt: i64 = r.get(6)?;
            let n_s: String = r.get(7)?;
            let op_b: Vec<u8> = r.get(8)?;
            let rel_id = skra_model::RelationId::from_slice(&rel_b)?;
            let Some(rel) = rel_by_id.get(&rel_id) else {
                continue;
            };
            let src_id = RecordId::from_slice(&src_b)?;
            let dst_id = RecordId::from_slice(&dst_b)?;
            let Some(nid) = NodeId::new(n_s) else {
                continue;
            };
            emitted_links.insert((rel_id, src_id, dst_id));
            ops.push(SyncOp {
                op_id: OpId::from_slice(&op_b)?,
                hlc: HlcTimestamp {
                    physical_ms: u64::try_from(phys).unwrap_or(0),
                    counter: u32::try_from(cnt).unwrap_or(0),
                    node_id: nid,
                },
                kind: if is_linked != 0 {
                    SyncOpKind::RelationLink
                } else {
                    SyncOpKind::RelationUnlink
                },
                target_table: Some(rel.source_table_id),
                target_record: Some(src_id),
                target_column: Some(rel.source_column_id),
                payload_json: serde_json::to_string(&serde_json::json!({
                    "relation_id": rel_id,
                    "target_id": dst_id,
                    "sort_order": sort_order,
                }))?,
            });
        }
    }

    // Also include any active join-table rows not yet tracked in `_skra_link_hlc`.
    for rel in catalog
        .relations
        .iter()
        .filter(|r| r.kind == RelationKind::ManyToMany)
    {
        let Some(ref jname) = rel.join_table_name else {
            continue;
        };
        let jq = quote_ident(jname);
        let mut stmt = conn.prepare(&format!(
            "SELECT _source_id, _target_id, _sort_order FROM {jq} WHERE _deleted_at IS NULL"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let sb: Vec<u8> = r.get(0)?;
            let tb: Vec<u8> = r.get(1)?;
            let sort_order: i64 = r.get(2)?;
            let src_id = RecordId::from_slice(&sb)?;
            let dst_id = RecordId::from_slice(&tb)?;
            if !emitted_links.insert((rel.id, src_id, dst_id)) {
                continue;
            }
            let (lh, loid) = load_link_hlc(conn, rel.id, src_id, dst_id)?.map_or_else(
                || (fallback_hlc.clone(), OpId::new_v7()),
                |(_, _, h, o)| (h, o),
            );
            ops.push(SyncOp {
                op_id: loid,
                hlc: lh,
                kind: SyncOpKind::RelationLink,
                target_table: Some(rel.source_table_id),
                target_record: Some(src_id),
                target_column: Some(rel.source_column_id),
                payload_json: serde_json::to_string(&serde_json::json!({
                    "relation_id": rel.id,
                    "target_id": dst_id,
                    "sort_order": sort_order,
                }))?,
            });
        }
    }

    // 7. Archive ops for archived relations, columns, scripts, and tables (emitted AFTER records
    //    so cell values in archived columns and tables were already populated cleanly!).
    for rel in catalog.relations.iter().filter(|r| r.archived_at.is_some()) {
        let (h, oid) = load_schema_hlc(
            conn,
            "column",
            rel.source_column_id.as_bytes(),
            "archived_at",
        )?
        .or(load_schema_hlc(
            conn,
            "relation",
            rel.id.as_bytes(),
            "archived_at",
        )?)
        .unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()));
        ops.push(SyncOp {
            op_id: oid,
            hlc: h,
            kind: SyncOpKind::SchemaOp,
            target_table: Some(rel.source_table_id),
            target_record: None,
            target_column: Some(rel.source_column_id),
            payload_json: serde_json::to_string(&SchemaOp::ArchiveRelation {
                relation_id: rel.id,
            })?,
        });
    }
    let rel_src_cols: HashSet<ColumnId> = catalog
        .relations
        .iter()
        .map(|r| r.source_column_id)
        .collect();
    for col in catalog
        .columns
        .iter()
        .filter(|c| c.archived_at.is_some() && !rel_src_cols.contains(&c.id))
    {
        let (h, oid) = load_schema_hlc(conn, "column", col.id.as_bytes(), "archived_at")?
            .unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()));
        ops.push(SyncOp {
            op_id: oid,
            hlc: h,
            kind: SyncOpKind::SchemaOp,
            target_table: Some(col.table_id),
            target_record: None,
            target_column: Some(col.id),
            payload_json: serde_json::to_string(&SchemaOp::ArchiveColumn {
                table_id: col.table_id,
                column_id: col.id,
            })?,
        });
    }
    for script in catalog.scripts.iter().filter(|s| s.archived_at.is_some()) {
        let (h, oid) = load_schema_hlc(conn, "script", script.id.as_bytes(), "archived_at")?
            .unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()));
        ops.push(SyncOp {
            op_id: oid,
            hlc: h,
            kind: SyncOpKind::SchemaOp,
            target_table: script.table_id,
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&SchemaOp::ArchiveScript {
                script_id: script.id,
            })?,
        });
    }
    for tbl in catalog.tables.iter().filter(|t| t.archived_at.is_some()) {
        let (h, oid) = load_schema_hlc(conn, "table", tbl.id.as_bytes(), "archived_at")?
            .unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()));
        ops.push(SyncOp {
            op_id: oid,
            hlc: h,
            kind: SyncOpKind::SchemaOp,
            target_table: Some(tbl.id),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&SchemaOp::ArchiveTable { table_id: tbl.id })?,
        });
    }

    Ok(ops)
}

fn push_add_column_op(
    ops: &mut Vec<SyncOp>,
    col: &skra_model::ColumnDef,
    hlc: &HlcTimestamp,
) -> Result<(), StorageError> {
    let add_op = SchemaOp::AddColumn {
        table_id: col.table_id,
        column: Box::new(ColumnSpec {
            column_id: Some(col.id),
            api_name: col.api_name.clone(),
            display_name: col.display_name.clone(),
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

fn genesis_hlc(node_id: &NodeId) -> HlcTimestamp {
    HlcTimestamp {
        physical_ms: 0,
        counter: 0,
        node_id: node_id.clone(),
    }
}

fn short_id(bytes: &[u8; 16]) -> String {
    format!("{:02x}{:02x}{:02x}", bytes[13], bytes[14], bytes[15])
}

fn safe_api(name: &ApiName, sfx: &str) -> ApiName {
    let max_base = 63usize.saturating_sub(sfx.len() + 1);
    let prefix: String = name.as_str().chars().take(max_base).collect();
    ApiName::new(format!("{prefix}_{sfx}")).unwrap_or_else(|_| name.clone())
}

fn safe_disp(name: &DisplayName, sfx: &str) -> DisplayName {
    let max_base = 120usize.saturating_sub(sfx.len() + 3);
    let prefix: String = name.as_str().chars().take(max_base).collect();
    DisplayName::new(format!("{prefix} ({sfx})")).unwrap_or_else(|_| name.clone())
}
