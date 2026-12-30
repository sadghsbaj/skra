//! Engine Format v5 CRDT sync support: LWW schema apply, purged-entity filtering,
//! `_skra_schema_hlc` tracking, and checkpoint emission for Views, Dashboards, and `ImportProfiles`.

use std::collections::HashSet;

use rusqlite::{Connection, TransactionBehavior, params};
use skra_model::{
    CatalogSnapshot, ColumnId, DashboardId, HlcTimestamp, ImportProfileId, NodeId, OpId, SchemaOp,
    SyncOp, SyncOpKind, TableId, ViewId,
};

use super::schema_apply::SchemaApplyResult;
use super::schema_v4::{
    has_sync_v4_tables, hlc_op_wins, is_entity_purged, load_schema_hlc, mark_op_applied,
    upsert_schema_hlc_monotonic,
};
use crate::bundle::BundlePaths;
use crate::catalog::{self, now_ms};
use crate::error::StorageError;
use crate::schema_ops;
use crate::schema_v5;

/// Computes the canonical `_skra_schema_hlc` LWW key `(entity_kind, entity_id, attr)`
/// for Engine Format v5 `SchemaOp` variants.
#[must_use]
pub(crate) fn v5_lww_key(op: &SchemaOp) -> Option<(&'static str, [u8; 16], &'static str)> {
    match op {
        SchemaOp::UpsertView { view } => Some(("view", *view.id.as_bytes(), "def")),
        SchemaOp::DeleteView { view_id } => Some(("view", *view_id.as_bytes(), "def")),
        SchemaOp::UpsertDashboard { dashboard } => {
            Some(("dashboard", *dashboard.id.as_bytes(), "def"))
        }
        SchemaOp::DeleteDashboard { dashboard_id } => {
            Some(("dashboard", *dashboard_id.as_bytes(), "def"))
        }
        SchemaOp::UpsertImportProfile { profile } => {
            Some(("import_profile", *profile.id.as_bytes(), "def"))
        }
        SchemaOp::DeleteImportProfile { profile_id } => {
            Some(("import_profile", *profile_id.as_bytes(), "def"))
        }
        _ => None,
    }
}

/// Returns `true` if a v5 `SchemaOp` must be pruned when `purged_table` is purged.
///
/// Only table-scoped definitions (`UpsertView`, `UpsertImportProfile`) are deleted by
/// `PurgeTable`. `PurgeColumn` keeps import profiles, and `PurgeTable`/`PurgeColumn` keep
/// dashboards (whose missing widget targets render an `ErrorBanner`), so neither is pruned here.
#[must_use]
pub(crate) fn v5_op_matches_entity(
    op: &SchemaOp,
    purged_table: Option<TableId>,
    _purged_column: Option<ColumnId>,
) -> bool {
    let match_t = |tid: TableId| purged_table == Some(tid);
    match op {
        SchemaOp::UpsertView { view } => match_t(view.table_id),
        SchemaOp::UpsertImportProfile { profile } => match_t(profile.table_id),
        _ => false,
    }
}

/// Returns `true` if a v5 `SchemaOp` targets a table recorded in `_skra_sync_purged_entities`
/// whose purge deletes that v5 definition (`UpsertView`, `UpsertImportProfile`).
///
/// `UpsertDashboard` and `UpsertImportProfile` column references are allowed to apply even when
/// referenced tables/columns are already purged so concurrent `Purge*` + `Upsert*` converge.
pub(crate) fn v5_op_targets_purged_entity(
    conn: &Connection,
    op: &SchemaOp,
) -> Result<bool, StorageError> {
    match op {
        SchemaOp::UpsertView { view } => is_entity_purged(conn, "table", view.table_id.as_bytes()),
        SchemaOp::UpsertImportProfile { profile } => {
            is_entity_purged(conn, "table", profile.table_id.as_bytes())
        }
        _ => Ok(false),
    }
}

/// Prunes any deferred `_skra_sync_pending` v5 ops for `(entity_kind, entity_id)` that are
/// superseded by `(winning_hlc, winning_op_id)` (e.g. after applying a local or remote `Delete*`).
pub(crate) fn prune_superseded_pending_v5_ops(
    conn: &Connection,
    entity_kind: &str,
    entity_id: &[u8; 16],
    winning_hlc: &HlcTimestamp,
    winning_op_id: OpId,
    ts: i64,
) -> Result<(), StorageError> {
    if !has_sync_v4_tables(conn)? {
        return Ok(());
    }
    let mut stmt = conn.prepare("SELECT op_id, op_json FROM _skra_sync_pending")?;
    let mut rows = stmt.query([])?;
    let mut to_remove = Vec::new();
    while let Some(r) = rows.next()? {
        let op_id_b: Vec<u8> = r.get(0)?;
        let op_json: String = r.get(1)?;
        let Ok(op_id) = OpId::from_slice(&op_id_b) else {
            continue;
        };
        let Ok(pending) = serde_json::from_str::<SyncOp>(&op_json) else {
            continue;
        };
        if pending.kind != SyncOpKind::SchemaOp {
            continue;
        }
        let Ok(sop) = serde_json::from_str::<SchemaOp>(&pending.payload_json) else {
            continue;
        };
        if let Some((k, id, "def")) = v5_lww_key(&sop)
            && k == entity_kind
            && id == *entity_id
            && !hlc_op_wins(&pending.hlc, pending.op_id, winning_hlc, winning_op_id)
        {
            to_remove.push(op_id);
        }
    }
    drop(rows);
    drop(stmt);

    for op_id in to_remove {
        conn.execute(
            "DELETE FROM _skra_sync_pending WHERE op_id = ?1",
            params![op_id.as_bytes().as_slice()],
        )?;
        mark_op_applied(conn, op_id, ts)?;
    }
    Ok(())
}

/// Attempts to apply a remote Engine Format v5 `SchemaOp` with LWW tie-breaking by `(hlc, op_id)`,
/// tombstone recording on `Delete*` (even when the entity does not exist locally), and deferral on
/// unseen parent tables/columns/views/scripts.
///
/// Returns `Ok(None)` when `schema_op` is not a v5 variant.
pub(super) fn try_apply_remote_v5_op(
    conn: &mut Connection,
    paths: &BundlePaths,
    schema_op: &SchemaOp,
    sync_op: &SyncOp,
) -> Result<Option<SchemaApplyResult>, StorageError> {
    let Some((ekind, eid, attr)) = v5_lww_key(schema_op) else {
        return Ok(None);
    };

    if let Some((prev_hlc, prev_op)) = load_schema_hlc(conn, ekind, &eid, attr)?
        && !hlc_op_wins(&sync_op.hlc, sync_op.op_id, &prev_hlc, prev_op)
    {
        return Ok(Some(SchemaApplyResult::Superseded));
    }

    // Remote Delete* must always succeed (0 or 1 rows deleted), record the tombstone HLC, and
    // prune any superseded deferred ops so stale Upserts can never resurrect deleted definitions.
    if matches!(
        schema_op,
        SchemaOp::DeleteView { .. }
            | SchemaOp::DeleteDashboard { .. }
            | SchemaOp::DeleteImportProfile { .. }
    ) {
        let ts = now_ms();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let table_id = schema_v5::apply_v5_schema_op(&tx, schema_op, ts)?;
        let _ = catalog::bump_schema_version(&tx)?;
        upsert_schema_hlc_monotonic(&tx, ekind, &eid, attr, &sync_op.hlc, sync_op.op_id)?;
        prune_superseded_pending_v5_ops(&tx, ekind, &eid, &sync_op.hlc, sync_op.op_id, ts)?;
        tx.commit()?;
        return Ok(Some(SchemaApplyResult::Applied {
            table_id,
            conflict_logged: false,
        }));
    }

    match schema_ops::apply_schema_op_with_sync_flag(conn, paths, schema_op, false, None, false) {
        Ok(cmd_out) => {
            upsert_schema_hlc_monotonic(conn, ekind, &eid, attr, &sync_op.hlc, sync_op.op_id)?;
            Ok(Some(SchemaApplyResult::Applied {
                table_id: cmd_out.table_id,
                conflict_logged: false,
            }))
        }
        Err(StorageError::DuplicateName { .. }) => {
            // Deterministically disambiguate colliding concurrent v6 `api_name` values so
            // multi-peer CRDT sync and checkpoint rebootstrap always converge symmetrically!
            let disambiguated = disambiguate_v5_api_name(schema_op);
            let cmd_out = schema_ops::apply_schema_op_with_sync_flag(
                conn,
                paths,
                &disambiguated,
                false,
                None,
                false,
            )?;
            upsert_schema_hlc_monotonic(conn, ekind, &eid, attr, &sync_op.hlc, sync_op.op_id)?;
            Ok(Some(SchemaApplyResult::Applied {
                table_id: cmd_out.table_id,
                conflict_logged: true,
            }))
        }
        Err(
            StorageError::TableNotFound(_)
            | StorageError::ColumnNotFound { .. }
            | StorageError::ViewNotFound(_)
            | StorageError::ScriptNotFound(_),
        ) => Ok(Some(SchemaApplyResult::Defer(
            "missing_v5_schema_target".to_owned(),
        ))),
        Err(other) => Err(other),
    }
}

fn disambiguate_api_name_with_id(
    api: &skra_model::ApiName,
    id_hex: &str,
) -> Option<skra_model::ApiName> {
    let suffix = &id_hex[..id_hex.len().min(6)];
    let base = api.as_str();
    let max_base = 63usize.saturating_sub(suffix.len() + 1);
    let trimmed = &base[..base.len().min(max_base)];
    skra_model::ApiName::new(format!("{trimmed}_{suffix}")).ok()
}

fn disambiguate_v5_api_name(op: &SchemaOp) -> SchemaOp {
    let mut cloned = op.clone();
    match &mut cloned {
        SchemaOp::UpsertView { view } => {
            let id_hex = view.id.to_hex32();
            view.api_name = view
                .api_name
                .as_ref()
                .and_then(|a| disambiguate_api_name_with_id(a, &id_hex));
        }
        SchemaOp::UpsertDashboard { dashboard } => {
            let id_hex = dashboard.id.to_hex32();
            dashboard.api_name = dashboard
                .api_name
                .as_ref()
                .and_then(|a| disambiguate_api_name_with_id(a, &id_hex));
        }
        SchemaOp::UpsertImportProfile { profile } => {
            let id_hex = profile.id.to_hex32();
            profile.api_name = profile
                .api_name
                .as_ref()
                .and_then(|a| disambiguate_api_name_with_id(a, &id_hex));
        }
        _ => {}
    }
    cloned
}

/// Emits ALL live Engine Format v5 definitions (`UpsertView` -> `UpsertImportProfile` ->
/// `UpsertDashboard`) at strictly increasing genesis counters (`physical_ms == 0`, strictly after
/// `CreateScript` and before any `Archive*` ops) AND emits delete tombstones (`physical_ms >= 1`)
/// for every deleted view, dashboard, or `import_profile` recorded in `_skra_schema_hlc`.
///
/// Exact authoritative `_skra_schema_hlc` watermarks for live definitions are restored immediately
/// after checkpoint replay via `restore_schema_hlcs`.
#[allow(clippy::too_many_lines)]
pub(super) fn append_v5_checkpoint_ops(
    conn: &Connection,
    catalog: &CatalogSnapshot,
    has_v4: bool,
    node_id: &NodeId,
    next_genesis_ctr: &mut u32,
    ops: &mut Vec<SyncOp>,
) -> Result<(), StorageError> {
    let mut next_genesis_hlc = || -> HlcTimestamp {
        let ctr = *next_genesis_ctr;
        *next_genesis_ctr = next_genesis_ctr.saturating_add(1);
        HlcTimestamp {
            physical_ms: 0,
            counter: ctr,
            node_id: node_id.clone(),
        }
    };

    // 1. Live Views at genesis order (always before ImportProfiles, Dashboards, and Archive* ops).
    let mut live_views: HashSet<ViewId> = HashSet::with_capacity(catalog.views.len());
    for view in &catalog.views {
        live_views.insert(view.id);
        let schema_op = SchemaOp::UpsertView {
            view: Box::new(view.clone()),
        };
        ops.push(SyncOp {
            op_id: OpId::new_v7(),
            hlc: next_genesis_hlc(),
            kind: SyncOpKind::SchemaOp,
            target_table: Some(view.table_id),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&schema_op)?,
        });
    }

    // 2. Live ImportProfiles at genesis order.
    let mut live_profiles: HashSet<ImportProfileId> =
        HashSet::with_capacity(catalog.import_profiles.len());
    for profile in &catalog.import_profiles {
        live_profiles.insert(profile.id);
        let schema_op = SchemaOp::UpsertImportProfile {
            profile: Box::new(profile.clone()),
        };
        ops.push(SyncOp {
            op_id: OpId::new_v7(),
            hlc: next_genesis_hlc(),
            kind: SyncOpKind::SchemaOp,
            target_table: Some(profile.table_id),
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&schema_op)?,
        });
    }

    // 3. Live Dashboards at genesis order (strictly after Views so View widgets resolve cleanly).
    let mut live_dashboards: HashSet<DashboardId> =
        HashSet::with_capacity(catalog.dashboards.len());
    for dashboard in &catalog.dashboards {
        live_dashboards.insert(dashboard.id);
        let schema_op = SchemaOp::UpsertDashboard {
            dashboard: Box::new(dashboard.clone()),
        };
        ops.push(SyncOp {
            op_id: OpId::new_v7(),
            hlc: next_genesis_hlc(),
            kind: SyncOpKind::SchemaOp,
            target_table: None,
            target_record: None,
            target_column: None,
            payload_json: serde_json::to_string(&schema_op)?,
        });
    }

    // 4. Delete tombstones from `_skra_schema_hlc` for views/dashboards/import_profiles that are
    //    no longer present in the live catalog (prevents zombie resurrection across checkpoints!).
    if has_v4 {
        let mut stmt = conn.prepare(
            "SELECT entity_kind, entity_id, hlc_phys_ms, hlc_counter, hlc_node_id, op_id
             FROM _skra_schema_hlc
             WHERE entity_kind IN ('view', 'dashboard', 'import_profile') AND attr = 'def'
             ORDER BY entity_kind ASC, entity_id ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let kind: String = r.get(0)?;
            let id_b: Vec<u8> = r.get(1)?;
            let phys: i64 = r.get(2)?;
            let cnt: i64 = r.get(3)?;
            let node_s: String = r.get(4)?;
            let op_b: Vec<u8> = r.get(5)?;
            let Some(hlc_node) = NodeId::new(node_s) else {
                continue;
            };
            let hlc = HlcTimestamp {
                physical_ms: u64::try_from(phys).unwrap_or(0).max(1),
                counter: u32::try_from(cnt).unwrap_or(0),
                node_id: hlc_node,
            };
            let op_id = OpId::from_slice(&op_b)?;

            let delete_op = match kind.as_str() {
                "view" => {
                    let vid = ViewId::from_slice(&id_b)?;
                    if live_views.contains(&vid) {
                        continue;
                    }
                    SchemaOp::DeleteView { view_id: vid }
                }
                "dashboard" => {
                    let did = DashboardId::from_slice(&id_b)?;
                    if live_dashboards.contains(&did) {
                        continue;
                    }
                    SchemaOp::DeleteDashboard { dashboard_id: did }
                }
                "import_profile" => {
                    let pid = ImportProfileId::from_slice(&id_b)?;
                    if live_profiles.contains(&pid) {
                        continue;
                    }
                    SchemaOp::DeleteImportProfile { profile_id: pid }
                }
                _ => continue,
            };

            ops.push(SyncOp {
                op_id,
                hlc,
                kind: SyncOpKind::SchemaOp,
                target_table: None,
                target_record: None,
                target_column: None,
                payload_json: serde_json::to_string(&delete_op)?,
            });
        }
    }

    Ok(())
}
