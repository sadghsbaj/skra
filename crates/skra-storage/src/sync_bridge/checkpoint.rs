//! Compaction / Checkpoint snapshot exporter (`export_checkpoint_ops`).
//!
//! Exports a complete, self-contained, CRDT-faithful set of [`SyncOp`]s that preserves:
//! - Active AND archived tables, columns, relations, and scripts (with collision-safe creation
//!   followed by archive ops carrying stored `_skra_schema_hlc` watermarks)
//! - Non-default constraints on 1:N relation columns (`UpdateColumnConstraints`)
//! - Formula columns in `FormulaDag` topological order (validating archived formulas before export)
//! - Active AND soft-deleted records with strictly older `RecordInsert` genesis HLCs so
//!   `RecordTombstone` ALWAYS wins and deleted rows are NEVER resurrected
//! - ALL cell values including explicitly cleared (`NULL`) cells tracked in `_skra_cell_hlc` or
//!   overriding non-null column defaults, using bulk per-table HLC queries
//! - Active M:N links AND unlinked M:N tombstones tracked in `_skra_link_hlc`
//! - Still-deferred `_skra_sync_pending` operations so out-of-order ops survive checkpoints

#[path = "checkpoint_validation.rs"]
mod validation;

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params};
use skra_model::{
    ApiName, CellValue, ColumnConstraints, ColumnDef, ColumnId, ColumnSpec, DisplayName, FieldType,
    FormulaDep, HlcTimestamp, NodeId, OpId, RecordId, RelationDef, RelationId, RelationKind,
    SchemaOp, SyncOp, SyncOpKind, TableId,
};

use super::schema_v4::{has_sync_v4_tables, hlc_op_wins, load_schema_hlc};
use crate::catalog::{self, now_ms_u64};
use crate::convert::decode_sql_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use validation::{
    analyze_archived_formula, archived_rollup_still_valid, build_simulated_active_catalog,
    column_directly_depends_on, derived_col_deps_ready,
};

/// Exports the full database state as a deterministic, replay-safe sequence of [`SyncOp`]s
/// suitable for bootstrapping a fresh database (and atomic non-empty re-bootstrap).
#[allow(clippy::too_many_lines)]
pub(super) fn export_checkpoint_ops_on_conn(
    conn: &Connection,
) -> Result<Vec<SyncOp>, StorageError> {
    let catalog = catalog::load_catalog(conn)?;
    let has_v4 = has_sync_v4_tables(conn)?;
    let node_raw = catalog::get_meta(conn, "local_node_id")?;
    let node_id = NodeId::new(node_raw)
        .ok_or_else(|| StorageError::CorruptedCatalog("invalid local_node_id".to_owned()))?;
    let fallback_hlc = HlcTimestamp {
        physical_ms: now_ms_u64().max(1),
        counter: 0,
        node_id: node_id.clone(),
    };
    let mut ops = Vec::new();

    // 1. Tables + non-relation/non-formula/non-rollup columns.
    //    Unconditionally disambiguate ALL archived tables and columns using their own `short_id`
    //    so multiple archived entities sharing a historical name never collide during restore.
    for tbl in &catalog.tables {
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
                let (api_name, display_name) = disambiguate_archived_col_names(c);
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

        let (tbl_api, tbl_disp) = if tbl.archived_at.is_some() {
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

    // 2. Relations (including archived relations with collision-safe names + non-default 1:N constraints).
    for rel in &catalog.relations {
        let Some(src_col) = catalog
            .columns
            .iter()
            .find(|c| c.id == rel.source_column_id)
        else {
            continue;
        };
        let (api_name, display_name, rev_api, rev_disp) =
            if rel.archived_at.is_some() || src_col.archived_at.is_some() {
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
            hlc: hlc_step(&node_id, 1),
            kind: SyncOpKind::SchemaOp,
            target_table: Some(rel.source_table_id),
            target_record: None,
            target_column: Some(rel.source_column_id),
            payload_json: serde_json::to_string(&rel_op)?,
        });

        // Preserve non-default constraints (e.g. Required / Unique) on 1:N relation columns
        // strictly BEFORE Step 7 archives (`physical_ms == 0`); exact `_skra_schema_hlc`
        // watermarks are restored right after apply via `restore_schema_hlcs`.
        if matches!(
            rel.kind,
            RelationKind::Reference1ToN | RelationKind::Composition1ToN
        ) && src_col.constraints != ColumnConstraints::default()
        {
            let con_op = SchemaOp::UpdateColumnConstraints {
                table_id: rel.source_table_id,
                column_id: rel.source_column_id,
                new_constraints: src_col.constraints.clone(),
            };
            ops.push(SyncOp {
                op_id: OpId::new_v7(),
                hlc: hlc_step(&node_id, 2),
                kind: SyncOpKind::SchemaOp,
                target_table: Some(rel.source_table_id),
                target_record: None,
                target_column: Some(rel.source_column_id),
                payload_json: serde_json::to_string(&con_op)?,
            });
        }
    }

    // 3. Rollups & Formulas (pruned to a fixed point for BOTH archived columns AND columns inside
    //    archived tables, refreshing re-analyzed formula volatility transitively, then emitted in
    //    dependency-satisfied order so rollups targeting materialized formulas and formulas
    //    referencing rollups restore cleanly without wedging `_skra_sync_pending`!).
    let archived_table_ids: HashSet<TableId> = catalog
        .tables
        .iter()
        .filter(|t| t.archived_at.is_some())
        .map(|t| t.id)
        .collect();
    let mut skipped_archived_cols: HashSet<ColumnId> = HashSet::new();
    let mut simulated_active_catalog = build_simulated_active_catalog(&catalog);

    // Fixed-point pruning & volatility refresh against the exact disambiguated simulated catalog.
    loop {
        let mut changed = false;
        let snapshot_cols = simulated_active_catalog.columns.clone();
        let mut updated_formulas: HashMap<ColumnId, skra_model::FormulaConfig> = HashMap::new();
        for sim_col in &snapshot_cols {
            let is_archived = catalog
                .columns
                .iter()
                .find(|c| c.id == sim_col.id)
                .is_some_and(|c| {
                    c.archived_at.is_some() || archived_table_ids.contains(&c.table_id)
                });
            if !is_archived {
                continue;
            }
            match sim_col.field_type {
                FieldType::Formula => {
                    if let Some(fresh_cfg) =
                        analyze_archived_formula(&simulated_active_catalog, sim_col)
                    {
                        if sim_col
                            .type_config
                            .formula
                            .as_ref()
                            .is_some_and(|old| old.volatile != fresh_cfg.volatile)
                        {
                            updated_formulas.insert(sim_col.id, fresh_cfg);
                            changed = true;
                        }
                    } else {
                        skipped_archived_cols.insert(sim_col.id);
                        changed = true;
                    }
                }
                FieldType::Rollup
                    if !archived_rollup_still_valid(&simulated_active_catalog, sim_col) =>
                {
                    skipped_archived_cols.insert(sim_col.id);
                    changed = true;
                }
                _ => {}
            }
        }
        if !changed {
            break;
        }
        simulated_active_catalog
            .columns
            .retain(|c| !skipped_archived_cols.contains(&c.id));
        for sim_col in &mut simulated_active_catalog.columns {
            if let Some(fresh_cfg) = updated_formulas.remove(&sim_col.id) {
                sim_col.type_config.formula = Some(fresh_cfg);
            }
        }
    }

    // Partition derived columns:
    // - Phase B: active whole-row `rel.*` formulas (which are never archived and would otherwise
    //   block Step 7 `ArchiveColumn` on their remote table!) + any derived columns transitively
    //   depending on them. Emitted AFTER Step 7 archives (`max_archive_phys_ms + 1`).
    // - Phase A: all other non-skipped derived columns. Emitted BEFORE Step 7 archives
    //   (`physical_ms == 0`) in topological order so even 2-peer offline archived dependencies
    //   exist when `AddColumn` validates!
    let mut phase_b_ids: HashSet<ColumnId> = catalog
        .columns
        .iter()
        .filter(|c| {
            c.field_type == FieldType::Formula
                && c.archived_at.is_none()
                && !archived_table_ids.contains(&c.table_id)
                && !skipped_archived_cols.contains(&c.id)
                && c.type_config.formula.as_ref().is_some_and(|f| {
                    f.dependencies.iter().any(|d| {
                        matches!(
                            d,
                            FormulaDep::RelationColumn {
                                remote_column_id: None,
                                ..
                            }
                        )
                    })
                })
        })
        .map(|c| c.id)
        .collect();
    loop {
        let mut added = false;
        for col in &catalog.columns {
            if phase_b_ids.contains(&col.id)
                || skipped_archived_cols.contains(&col.id)
                || !matches!(col.field_type, FieldType::Rollup | FieldType::Formula)
            {
                continue;
            }
            let depends_on_b = match col.field_type {
                FieldType::Rollup => col.type_config.rollup.as_ref().is_some_and(|rc| {
                    rc.target_column_id
                        .is_some_and(|id| phase_b_ids.contains(&id))
                        || rc.filter.as_ref().is_some_and(|flt| {
                            let mut fcols = Vec::new();
                            validation::collect_filter_user_cols(flt, &mut fcols);
                            fcols.iter().any(|id| phase_b_ids.contains(id))
                        })
                }),
                FieldType::Formula => col.type_config.formula.as_ref().is_some_and(|fc| {
                    fc.dependencies.iter().any(|d| match d {
                        FormulaDep::LocalColumn { column_id } => phase_b_ids.contains(column_id),
                        FormulaDep::RelationColumn {
                            remote_column_id: Some(cid),
                            ..
                        } => phase_b_ids.contains(cid),
                        FormulaDep::RelationColumn {
                            remote_column_id: None,
                            ..
                        } => false,
                    })
                }),
                _ => false,
            };
            if depends_on_b {
                phase_b_ids.insert(col.id);
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    // Emit Phase A Rollups and Formulas in dependency-satisfied topological order (`physical_ms == 0`).
    let mut emitted_cols: HashSet<ColumnId> = catalog
        .columns
        .iter()
        .filter(|c| !matches!(c.field_type, FieldType::Rollup | FieldType::Formula))
        .map(|c| c.id)
        .collect();
    let mut pending_phase_a: Vec<&ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| {
            matches!(c.field_type, FieldType::Rollup | FieldType::Formula)
                && !skipped_archived_cols.contains(&c.id)
                && !phase_b_ids.contains(&c.id)
        })
        .collect();
    pending_phase_a.sort_by_key(|c| (c.table_id, c.sort_order, c.id));
    let mut next_genesis_ctr: u32 = 3;

    loop {
        let mut next_pending = Vec::with_capacity(pending_phase_a.len());
        let mut progressed = false;
        for col in pending_phase_a {
            let ready = derived_col_deps_ready(&simulated_active_catalog, col, &emitted_cols);
            if ready {
                let hlc = hlc_step(&node_id, next_genesis_ctr);
                next_genesis_ctr = next_genesis_ctr.saturating_add(1);
                push_add_column_op(&mut ops, col, &hlc)?;
                emitted_cols.insert(col.id);
                progressed = true;
            } else {
                next_pending.push(col);
            }
        }
        pending_phase_a = next_pending;
        if pending_phase_a.is_empty() || !progressed {
            break;
        }
    }
    for col in pending_phase_a {
        let hlc = hlc_step(&node_id, next_genesis_ctr);
        next_genesis_ctr = next_genesis_ctr.saturating_add(1);
        push_add_column_op(&mut ops, col, &hlc)?;
        emitted_cols.insert(col.id);
    }

    // 4. Persisted scripts (active AND archived; archived scripts unconditionally disambiguated).
    for script in &catalog.scripts {
        let (api_name, display_name) = if script.archived_at.is_some() {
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
            hlc: hlc_step(&node_id, next_genesis_ctr),
            kind: SyncOpKind::SchemaOp,
            target_table: script.table_id,
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&s_op)?,
        });
    }

    // 5. All records & winning cell values using 2 bulk HLC queries per table (eliminating
    //    `N * (1 + C)` point lookups!) and preserving NULLs over non-null column defaults!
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

        let (rec_hlc_map, cell_hlc_map) = if has_v4 {
            (
                bulk_load_table_record_hlcs(conn, tbl.id)?,
                bulk_load_table_cell_hlcs(conn, tbl.id)?,
            )
        } else {
            (HashMap::new(), HashMap::new())
        };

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

            let (rec_hlc, rec_op_id) = rec_hlc_map
                .get(&rid)
                .cloned()
                .unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()));

            let (insert_hlc, insert_op_id) = if deleted_at.is_some() {
                let op_id = if rec_hlc.physical_ms > 0 {
                    OpId::new_v7()
                } else {
                    OpId::from_bytes([0u8; 16])
                };
                (genesis_hlc(&rec_hlc.node_id), op_id)
            } else {
                (rec_hlc.clone(), rec_op_id)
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
                let cell_hlc_opt = cell_hlc_map.get(&(rid, col.id)).cloned();
                let has_non_null_default = col
                    .default_value
                    .as_ref()
                    .is_some_and(|d| !matches!(d, CellValue::Null));

                // Export EVERY non-null cell AND any NULL cell that either has a tracked HLC or
                // overrides a non-null column default!
                if matches!(val, CellValue::Null) && cell_hlc_opt.is_none() && !has_non_null_default
                {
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
    let mut emitted_links: HashSet<(RelationId, RecordId, RecordId)> = HashSet::new();
    if has_v4 {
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
            let rel_id = RelationId::from_slice(&rel_b)?;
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

    // Also include any active join-table rows absent from `_skra_link_hlc` (no redundant lookup!).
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
            ops.push(SyncOp {
                op_id: OpId::new_v7(),
                hlc: fallback_hlc.clone(),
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

    // 7. Archive ops for archived relations, columns (excluding Phase B), scripts, and tables
    //    (clamped to `physical_ms >= 1` so they ALWAYS run strictly AFTER Phase A creation ops).
    let mut max_archive_hlc: Option<(u64, u32)> = None;
    let mut track_archive = |h: &HlcTimestamp| {
        let pair = (h.physical_ms, h.counter);
        if max_archive_hlc.is_none_or(|cur| pair > cur) {
            max_archive_hlc = Some(pair);
        }
    };
    for rel in catalog.relations.iter().filter(|r| r.archived_at.is_some()) {
        let (h, oid) = if has_v4 {
            load_relation_archive_hlc(conn, rel)?
                .unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()))
        } else {
            (fallback_hlc.clone(), OpId::new_v7())
        };
        let clamped = clamp_archive_hlc(h);
        track_archive(&clamped);
        ops.push(SyncOp {
            op_id: oid,
            hlc: clamped,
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
    for col in catalog.columns.iter().filter(|c| {
        c.archived_at.is_some()
            && !rel_src_cols.contains(&c.id)
            && !skipped_archived_cols.contains(&c.id)
            && !phase_b_ids.contains(&c.id)
    }) {
        let (h, oid) = if has_v4 {
            load_schema_hlc(conn, "column", col.id.as_bytes(), "archived_at")?
                .unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()))
        } else {
            (fallback_hlc.clone(), OpId::new_v7())
        };
        let clamped = clamp_archive_hlc(h);
        track_archive(&clamped);
        ops.push(SyncOp {
            op_id: oid,
            hlc: clamped,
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
        let (h, oid) = if has_v4 {
            load_schema_hlc(conn, "script", script.id.as_bytes(), "archived_at")?
                .unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()))
        } else {
            (fallback_hlc.clone(), OpId::new_v7())
        };
        let clamped = clamp_archive_hlc(h);
        track_archive(&clamped);
        ops.push(SyncOp {
            op_id: oid,
            hlc: clamped,
            kind: SyncOpKind::SchemaOp,
            target_table: script.table_id,
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&SchemaOp::ArchiveScript {
                script_id: script.id,
            })?,
        });
    }
    let phase_b_archived_tables: HashSet<TableId> = catalog
        .columns
        .iter()
        .filter(|c| phase_b_ids.contains(&c.id) && archived_table_ids.contains(&c.table_id))
        .map(|c| c.table_id)
        .collect();
    for tbl in catalog
        .tables
        .iter()
        .filter(|t| t.archived_at.is_some() && !phase_b_archived_tables.contains(&t.id))
    {
        let (h, oid) = if has_v4 {
            load_schema_hlc(conn, "table", tbl.id.as_bytes(), "archived_at")?
                .unwrap_or_else(|| (fallback_hlc.clone(), OpId::new_v7()))
        } else {
            (fallback_hlc.clone(), OpId::new_v7())
        };
        let clamped = clamp_archive_hlc(h);
        track_archive(&clamped);
        ops.push(SyncOp {
            op_id: oid,
            hlc: clamped,
            kind: SyncOpKind::SchemaOp,
            target_table: Some(tbl.id),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&SchemaOp::ArchiveTable { table_id: tbl.id })?,
        });
    }

    // 7b. Emit Phase B derived columns AND Phase B archives in one unified topological loop so
    //     any active whole-row `rel.*` formula targeting `R` is ALWAYS emitted strictly AFTER all
    //     archived columns on `R` have been archived (handles arbitrary N-table chains!).
    let (mut post_phys, mut post_ctr) = match max_archive_hlc {
        Some((p, c)) if !phase_b_ids.is_empty() => {
            if let Some(nc) = c.checked_add(1) {
                (p, nc)
            } else {
                (p.saturating_add(1), 0)
            }
        }
        _ => (0, next_genesis_ctr.saturating_add(1)),
    };
    let mut next_post_hlc = || -> HlcTimestamp {
        let h = HlcTimestamp {
            physical_ms: post_phys,
            counter: post_ctr,
            node_id: node_id.clone(),
        };
        if let Some(nc) = post_ctr.checked_add(1) {
            post_ctr = nc;
        } else {
            post_phys = post_phys.saturating_add(1);
            post_ctr = 0;
        }
        h
    };
    let mut pending_phase_b_add: Vec<&ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| phase_b_ids.contains(&c.id))
        .collect();
    pending_phase_b_add.sort_by_key(|c| (c.table_id, c.sort_order, c.id));
    let mut pending_phase_b_arch: Vec<&ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| phase_b_ids.contains(&c.id) && c.archived_at.is_some())
        .collect();
    pending_phase_b_arch.sort_by_key(|c| (c.table_id, c.sort_order, c.id));

    loop {
        let mut progressed = false;

        // First, archive any Phase B archived column that is already created and has no
        // remaining unarchived Phase B dependent column referencing it.
        let mut next_arch = Vec::with_capacity(pending_phase_b_arch.len());
        let unarchived_ids: HashSet<ColumnId> = pending_phase_b_arch.iter().map(|c| c.id).collect();
        for col in pending_phase_b_arch {
            let can_archive = emitted_cols.contains(&col.id)
                && !catalog.columns.iter().any(|other| {
                    other.id != col.id
                        && unarchived_ids.contains(&other.id)
                        && column_directly_depends_on(other, col.id)
                });
            if can_archive {
                let oid = if has_v4 {
                    load_schema_hlc(conn, "column", col.id.as_bytes(), "archived_at")?
                        .map_or_else(OpId::new_v7, |(_, oid)| oid)
                } else {
                    OpId::new_v7()
                };
                ops.push(SyncOp {
                    op_id: oid,
                    hlc: next_post_hlc(),
                    kind: SyncOpKind::SchemaOp,
                    target_table: Some(col.table_id),
                    target_record: None,
                    target_column: Some(col.id),
                    payload_json: serde_json::to_string(&SchemaOp::ArchiveColumn {
                        table_id: col.table_id,
                        column_id: col.id,
                    })?,
                });
                progressed = true;
            } else {
                next_arch.push(col);
            }
        }
        pending_phase_b_arch = next_arch;

        // Next, emit any Phase B column whose dependencies are emitted AND (if it is an active
        // whole-row `rel.*` formula) whose remote table(s) have no remaining pending Phase B
        // archived columns!
        let unarchived_tables: HashSet<TableId> =
            pending_phase_b_arch.iter().map(|c| c.table_id).collect();
        let mut next_add = Vec::with_capacity(pending_phase_b_add.len());
        for col in pending_phase_b_add {
            let blocked_by_remote_arch = col.archived_at.is_none()
                && !archived_table_ids.contains(&col.table_id)
                && col.type_config.formula.as_ref().is_some_and(|fc| {
                    fc.dependencies.iter().any(|d| {
                        matches!(
                            d,
                            FormulaDep::RelationColumn {
                                remote_table_id,
                                remote_column_id: None,
                                ..
                            } if unarchived_tables.contains(remote_table_id)
                        )
                    })
                });
            let ready = !blocked_by_remote_arch
                && derived_col_deps_ready(&simulated_active_catalog, col, &emitted_cols);
            if ready {
                let hlc = next_post_hlc();
                push_add_column_op(&mut ops, col, &hlc)?;
                emitted_cols.insert(col.id);
                progressed = true;
            } else {
                next_add.push(col);
            }
        }
        pending_phase_b_add = next_add;

        if (pending_phase_b_add.is_empty() && pending_phase_b_arch.is_empty()) || !progressed {
            break;
        }
    }
    for col in pending_phase_b_add {
        let hlc = next_post_hlc();
        push_add_column_op(&mut ops, col, &hlc)?;
        emitted_cols.insert(col.id);
    }
    for col in pending_phase_b_arch {
        let oid = if has_v4 {
            load_schema_hlc(conn, "column", col.id.as_bytes(), "archived_at")?
                .map_or_else(OpId::new_v7, |(_, oid)| oid)
        } else {
            OpId::new_v7()
        };
        ops.push(SyncOp {
            op_id: oid,
            hlc: next_post_hlc(),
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

    for tbl in catalog
        .tables
        .iter()
        .filter(|t| phase_b_archived_tables.contains(&t.id))
    {
        let oid = if has_v4 {
            load_schema_hlc(conn, "table", tbl.id.as_bytes(), "archived_at")?
                .map_or_else(OpId::new_v7, |(_, oid)| oid)
        } else {
            OpId::new_v7()
        };
        ops.push(SyncOp {
            op_id: oid,
            hlc: next_post_hlc(),
            kind: SyncOpKind::SchemaOp,
            target_table: Some(tbl.id),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&SchemaOp::ArchiveTable { table_id: tbl.id })?,
        });
    }

    // 7c. Preserve exact per-table column `sort_order` strictly after all columns exist.
    for tbl in &catalog.tables {
        let mut tbl_cols: Vec<&ColumnDef> = catalog
            .columns
            .iter()
            .filter(|c| c.table_id == tbl.id && !skipped_archived_cols.contains(&c.id))
            .collect();
        tbl_cols.sort_by_key(|c| (c.sort_order, c.id));
        if !tbl_cols.is_empty() {
            let ordered_column_ids: Vec<ColumnId> = tbl_cols.into_iter().map(|c| c.id).collect();
            let reorder_op = SchemaOp::ReorderColumns {
                table_id: tbl.id,
                ordered_column_ids,
            };
            ops.push(SyncOp {
                op_id: OpId::new_v7(),
                hlc: next_post_hlc(),
                kind: SyncOpKind::SchemaOp,
                target_table: Some(tbl.id),
                target_record: None,
                target_column: None,
                payload_json: serde_json::to_string(&reorder_op)?,
            });
        }
    }

    // 8. Carry forward any deferred `_skra_sync_pending` ops so out-of-order ops survive checkpoints.
    if has_v4 {
        let mut emitted_op_ids: HashSet<OpId> = ops.iter().map(|o| o.op_id).collect();
        let mut stmt =
            conn.prepare("SELECT op_json FROM _skra_sync_pending ORDER BY created_at ASC")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let json: String = r.get(0)?;
            let pending_op: SyncOp = serde_json::from_str(&json).map_err(|e| {
                StorageError::CorruptedCatalog(format!("malformed _skra_sync_pending JSON: {e}"))
            })?;
            if emitted_op_ids.insert(pending_op.op_id) {
                ops.push(pending_op);
            }
        }
    }

    Ok(ops)
}

fn bulk_load_table_record_hlcs(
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

type CellHlcMap = HashMap<(RecordId, ColumnId), (HlcTimestamp, OpId)>;

fn bulk_load_table_cell_hlcs(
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

fn disambiguate_archived_col_names(col: &ColumnDef) -> (ApiName, DisplayName) {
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

fn push_add_column_op(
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

fn load_relation_archive_hlc(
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

fn genesis_hlc(node_id: &NodeId) -> HlcTimestamp {
    hlc_step(node_id, 0)
}

fn hlc_step(node_id: &NodeId, counter: u32) -> HlcTimestamp {
    HlcTimestamp {
        physical_ms: 0,
        counter,
        node_id: node_id.clone(),
    }
}

fn clamp_archive_hlc(h: HlcTimestamp) -> HlcTimestamp {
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
