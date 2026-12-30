//! Transactional tabular import execution (column-wide date detection, Upsert with canonical
//! keys, shared/self-referential Relation FK caches, cell quarantine, OpLog/HLC sync recording,
//! batched FTS5/formula recomputation, and unified Undo).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, TransactionBehavior, params};
use skra_model::{
    CellValue, ColumnDef, ColumnId, DateFormatHint, FieldType, FkLookupPolicy, FormulaDep,
    ImportColumnMapping, ImportErrorPolicy, ImportProfileConfig, ImportReport, ImportRowDiagnostic,
    ImportUpsertMode, IsoDate, IssueKind, IssueSeverity, RecordId, TableDef, TableId,
    ValidationCode, ValidationIssue,
};

pub use crate::exchange::preview::preview_tabular_import;

use crate::Database;
use crate::catalog;
use crate::convert::decode_sql_value;
use crate::ddl::quote_ident;
use crate::error::StorageError;
use crate::exchange::preview::{
    canonical_key_component, canonical_lookup_key, compute_upsert_key, load_tabular_source,
    parse_cell_value,
};
use crate::exchange::{MAX_IMPORT_DIAGNOSTICS, parse_date_with_hint, split_date_parts};
use crate::undo::{SavedCellIssue, UndoAction, record_undo_tx};
use crate::{formulas, fts, records};

type FkCacheKey = (TableId, ColumnId);

/// Resolved column mapping pairing a source column index with target column metadata.
struct ResolvedMapping {
    source_index: usize,
    source_header: String,
    target_col: ColumnDef,
    date_format: DateFormatHint,
    auto_slash_hint: Option<DateFormatHint>,
    fk_lookup_column_id: Option<ColumnId>,
    fk_cache_key: Option<FkCacheKey>,
}

impl ResolvedMapping {
    fn effective_date_hint(&self, raw: &str) -> DateFormatHint {
        if self.date_format == DateFormatHint::Auto
            && let Some(slash_hint) = self.auto_slash_hint
            && raw.contains('/')
        {
            return slash_hint;
        }
        self.date_format
    }
}

/// In-memory FK resolution cache shared across all columns targeting `(target_table_id, lookup_col.id)`.
struct FkCache {
    target_table_id: TableId,
    lookup_col: ColumnDef,
    active_ids: HashSet<RecordId>,
    by_value: HashMap<String, RecordId>,
}

/// Pending cell quarantine item to persist once the target row's `RecordId` is committed.
struct PendingQuarantine {
    column_id: ColumnId,
    column_name: String,
    raw_value: String,
    code: &'static str,
    detail: String,
}

/// Tracks newly created related stubs within one row savepoint so rollback keeps `fk_caches` clean.
struct RowStubEntry {
    cache_key: FkCacheKey,
    stub_rid: RecordId,
    canonical_key: Option<String>,
}

/// Executes a tabular import according to `profile` inside a single atomic SQLite transaction
/// with OpLog/HLC recording, formula recomputation, FTS5 indexing, and a unified Undo fence.
///
/// # Errors
/// Returns [`StorageError`] if the source file cannot be read, profile mappings or upsert keys
/// are invalid, `DateFormatHint::Auto` encounters an ambiguous slash date column, or
/// `ImportErrorPolicy::AbortOnError` triggers on an invalid cell or row.
#[allow(clippy::too_many_lines)]
pub fn run_tabular_import(
    db: &Database,
    table_id: TableId,
    path: &Path,
    profile: &ImportProfileConfig,
) -> Result<ImportReport, StorageError> {
    let data = load_tabular_source(
        path,
        profile.format,
        profile.delimiter,
        profile.sheet_name.as_deref(),
        profile.has_header,
    )?;

    let mut conn = db.lock_writer()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let table = catalog::load_table(&tx, table_id)?;
    if table.archived_at.is_some() {
        return Err(StorageError::InvalidState {
            code: "table_is_archived",
        });
    }
    let active_cols: Vec<ColumnDef> = catalog::load_table_columns(&tx, table_id)?
        .into_iter()
        .filter(|c| c.archived_at.is_none() && c.field_type.has_physical_column())
        .collect();

    let mut mappings = resolve_mappings(&data.headers, &active_cols, profile, table_id)?;
    if mappings.is_empty() {
        return Err(StorageError::InvalidState {
            code: "import_no_mapped_columns",
        });
    }

    // Validate upsert key columns (must be mapped!) and build narrow SQL lookup index.
    let mut upsert_index = build_upsert_index(&tx, &table, &active_cols, &mappings, profile)?;

    // Build shared FK lookup caches keyed by `(target_table_id, lookup_col.id)` via narrow SQL.
    let mut fk_caches = build_fk_caches(&tx, &mut mappings)?;

    // Column-wide date format detection for `DateFormatHint::Auto` BEFORE processing rows.
    resolve_column_date_formats(&data.rows, &mut mappings, &fk_caches)?;

    // Check once whether this table can use deferred FTS5 + materialized formula backfill.
    let (defer_post_hooks, mat_formula_cols) = detect_batch_deferral(&tx, table_id, &active_cols)?;

    let mut report = ImportReport {
        total_rows: u64::try_from(data.rows.len()).unwrap_or(u64::MAX),
        ..ImportReport::default()
    };
    let mut forward_actions: Vec<UndoAction> = Vec::new();
    let mut inverse_actions: Vec<UndoAction> = Vec::new();

    for (row_idx, row) in data.rows.iter().enumerate() {
        let row_number = u64::try_from(row_idx + 1).unwrap_or(u64::MAX);
        let sp = format!("skra_imp_row_{row_number}");
        let fwd_mark = forward_actions.len();
        let inv_mark = inverse_actions.len();
        let stubs_before = report.created_related_stubs;

        tx.execute_batch(&format!("SAVEPOINT {sp};"))?;

        let mut row_stubs: Vec<RowStubEntry> = Vec::new();
        let outcome = process_single_import_row(
            &tx,
            &table,
            &active_cols,
            row_number,
            row,
            profile,
            &mappings,
            &mut upsert_index,
            &mut fk_caches,
            &mut row_stubs,
            &mut forward_actions,
            &mut inverse_actions,
            &mut report,
            defer_post_hooks,
        );

        match outcome {
            Ok(RowOutcome::Committed) => {
                tx.execute_batch(&format!("RELEASE SAVEPOINT {sp};"))?;
            }
            Ok(RowOutcome::Skipped) => {
                tx.execute_batch(&format!(
                    "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp};"
                ))?;
                for entry in row_stubs {
                    if let Some(cache) = fk_caches.get_mut(&entry.cache_key) {
                        cache.active_ids.remove(&entry.stub_rid);
                        if let Some(ref k) = entry.canonical_key
                            && cache.by_value.get(k) == Some(&entry.stub_rid)
                        {
                            cache.by_value.remove(k);
                        }
                    }
                }
                forward_actions.truncate(fwd_mark);
                inverse_actions.truncate(inv_mark);
                report.created_related_stubs = stubs_before;
                report.skipped_rows += 1;
            }
            Err(err) => {
                let _ = tx.execute_batch(&format!(
                    "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp};"
                ));
                return Err(err);
            }
        }
    }

    if defer_post_hooks && (report.inserted_rows > 0 || report.updated_rows > 0) {
        if mat_formula_cols.is_empty() {
            fts::rebuild_table_fts(&tx, table_id)?;
        } else {
            // `backfill_table_formulas` already calls `fts::rebuild_table_fts` once done.
            let _ = formulas::backfill_table_formulas(&tx, table_id, &mat_formula_cols)?;
        }
    }

    if !forward_actions.is_empty() || !inverse_actions.is_empty() {
        inverse_actions.reverse();
        let _ = record_undo_tx(&tx, "import.tabular", &forward_actions, &inverse_actions)?;
    }

    tx.commit()?;
    Ok(report)
}

fn detect_batch_deferral(
    tx: &Connection,
    table_id: TableId,
    active_cols: &[ColumnDef],
) -> Result<(bool, Vec<ColumnId>), StorageError> {
    let has_scripts_table: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_skra_scripts')",
        [],
        |r| r.get(0),
    )?;
    if has_scripts_table {
        let has_triggers: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM _skra_scripts
                WHERE table_id = ?1
                  AND kind = 'trigger'
                  AND archived_at IS NULL
                  AND enabled = 1
                  AND trust_state = 'trusted'
                  AND trigger_event IN ('after_insert', 'after_update')
             )",
            params![table_id.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        if has_triggers {
            return Ok((false, Vec::new()));
        }
    }

    // Check if any active formula on another table depends on `table_id`.
    let cat = catalog::load_catalog(tx)?;
    let has_cross_table_dependents = cat.columns.iter().any(|c| {
        c.table_id != table_id
            && c.archived_at.is_none()
            && c.field_type == FieldType::Formula
            && c.type_config.formula.as_ref().is_some_and(|fc| {
                !fc.volatile
                    && fc.dependencies.iter().any(|d| {
                        matches!(
                            d,
                            FormulaDep::RelationColumn {
                                remote_table_id, ..
                            } if *remote_table_id == table_id
                        )
                    })
            })
    });
    if has_cross_table_dependents {
        return Ok((false, Vec::new()));
    }

    let mat_formula_cols: Vec<ColumnId> = active_cols
        .iter()
        .filter(|c| {
            c.field_type == FieldType::Formula
                && c.type_config
                    .formula
                    .as_ref()
                    .is_some_and(|fc| !fc.volatile)
        })
        .map(|c| c.id)
        .collect();
    Ok((true, mat_formula_cols))
}

fn resolve_column_date_formats(
    rows: &[Vec<String>],
    mappings: &mut [ResolvedMapping],
    fk_caches: &HashMap<FkCacheKey, FkCache>,
) -> Result<(), StorageError> {
    for mapping in mappings.iter_mut() {
        if mapping.date_format != DateFormatHint::Auto {
            continue;
        }
        let is_date_target = mapping.target_col.field_type == FieldType::Date;
        let is_fk_date_lookup = mapping.target_col.field_type == FieldType::Relation1ToN
            && mapping
                .fk_cache_key
                .and_then(|k| fk_caches.get(&k))
                .is_some_and(|c| c.lookup_col.field_type == FieldType::Date);
        if !is_date_target && !is_fk_date_lookup {
            continue;
        }

        let mut dmy_only = 0usize;
        let mut mdy_only = 0usize;
        let mut both_slash = 0usize;
        let mut saw_iso_or_dot = false;

        for row in rows {
            let trimmed = row
                .get(mapping.source_index)
                .map_or("", String::as_str)
                .trim();
            if trimmed.is_empty() {
                continue;
            }
            if is_fk_date_lookup && trimmed.parse::<RecordId>().is_ok() {
                continue;
            }
            if split_date_parts(trimmed, '/').is_some() {
                let valid_dmy = parse_date_with_hint(trimmed, DateFormatHint::DmySlash).is_some();
                let valid_mdy = parse_date_with_hint(trimmed, DateFormatHint::MdySlash).is_some();
                match (valid_dmy, valid_mdy) {
                    (true, false) => dmy_only += 1,
                    (false, true) => mdy_only += 1,
                    (true, true) => both_slash += 1,
                    (false, false) => {}
                }
            } else if trimmed.parse::<IsoDate>().is_ok()
                || parse_date_with_hint(trimmed, DateFormatHint::DmyDot).is_some()
            {
                saw_iso_or_dot = true;
            }
        }

        if (dmy_only > 0 && mdy_only > 0) || (both_slash > 0 && dmy_only == 0 && mdy_only == 0) {
            return Err(StorageError::InvalidState {
                code: "ambiguous_date_format",
            });
        }
        if dmy_only > 0 {
            if saw_iso_or_dot {
                mapping.auto_slash_hint = Some(DateFormatHint::DmySlash);
            } else {
                mapping.date_format = DateFormatHint::DmySlash;
            }
        } else if mdy_only > 0 {
            if saw_iso_or_dot {
                mapping.auto_slash_hint = Some(DateFormatHint::MdySlash);
            } else {
                mapping.date_format = DateFormatHint::MdySlash;
            }
        }
    }
    Ok(())
}

enum RowOutcome {
    Committed,
    Skipped,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn process_single_import_row(
    tx: &Connection,
    table: &TableDef,
    active_cols: &[ColumnDef],
    row_number: u64,
    row: &[String],
    profile: &ImportProfileConfig,
    mappings: &[ResolvedMapping],
    upsert_index: &mut HashMap<Vec<String>, RecordId>,
    fk_caches: &mut HashMap<FkCacheKey, FkCache>,
    row_stubs: &mut Vec<RowStubEntry>,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
    report: &mut ImportReport,
    defer_post_hooks: bool,
) -> Result<RowOutcome, StorageError> {
    let table_id = table.id;
    let mut values: BTreeMap<ColumnId, CellValue> = BTreeMap::new();
    let mut pending_quarantine: Vec<PendingQuarantine> = Vec::new();
    let mut failed_columns: HashSet<ColumnId> = HashSet::new();

    for mapping in mappings {
        let raw = row.get(mapping.source_index).map_or("", String::as_str);
        let col = &mapping.target_col;
        let date_hint = mapping.effective_date_hint(raw.trim());

        if col.field_type == FieldType::Relation1ToN {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                values.insert(col.id, CellValue::Null);
                continue;
            }
            let Some(cache_key) = mapping.fk_cache_key else {
                return Err(StorageError::InvalidState {
                    code: "relation_missing_target_table",
                });
            };
            let Some(cache) = fk_caches.get_mut(&cache_key) else {
                return Err(StorageError::InvalidState {
                    code: "relation_missing_target_table",
                });
            };

            // 1. Check direct UUID RecordId first.
            let matched_rid = if let Ok(parsed_rid) = trimmed.parse::<RecordId>()
                && cache.active_ids.contains(&parsed_rid)
            {
                Some(parsed_rid)
            } else {
                // 2. Normalize incoming token via parse_cell_value + canonical key encoding.
                let parsed_lookup = parse_cell_value(trimmed, &cache.lookup_col, date_hint);
                parsed_lookup
                    .ok()
                    .and_then(|v| canonical_lookup_key(&v))
                    .and_then(|k| cache.by_value.get(&k).copied())
            };

            if let Some(target_rid) = matched_rid {
                values.insert(col.id, CellValue::Relation(target_rid));
            } else {
                match profile.fk_policy {
                    FkLookupPolicy::QuarantineMissing => {
                        values.insert(col.id, CellValue::Null);
                        failed_columns.insert(col.id);
                        pending_quarantine.push(PendingQuarantine {
                            column_id: col.id,
                            column_name: mapping.source_header.clone(),
                            raw_value: raw.to_owned(),
                            code: "fk_lookup_missing",
                            detail: format!(
                                "no active target record matched `{trimmed}` for column `{}`",
                                col.api_name.as_str()
                            ),
                        });
                    }
                    FkLookupPolicy::SkipRow => {
                        push_diagnostic(
                            report,
                            ImportRowDiagnostic {
                                row_number,
                                column_name: Some(mapping.source_header.clone()),
                                column_id: Some(col.id),
                                raw_value: Some(raw.to_owned()),
                                code: "fk_lookup_missing".to_owned(),
                                detail: format!(
                                    "skipped row: no active target record matched `{trimmed}`"
                                ),
                            },
                        );
                        return Ok(RowOutcome::Skipped);
                    }
                    FkLookupPolicy::CreateRelatedStub => {
                        let stub_res = try_create_related_stub(
                            tx,
                            cache,
                            cache_key,
                            trimmed,
                            date_hint,
                            row_number,
                            forward_actions,
                            inverse_actions,
                            row_stubs,
                            report,
                        );
                        match stub_res {
                            Ok(stub_rid) => {
                                values.insert(col.id, CellValue::Relation(stub_rid));
                            }
                            Err(StubCreateError::Validation { detail, issues }) => {
                                match profile.error_policy {
                                    ImportErrorPolicy::QuarantineCell => {
                                        values.insert(col.id, CellValue::Null);
                                        failed_columns.insert(col.id);
                                        pending_quarantine.push(PendingQuarantine {
                                            column_id: col.id,
                                            column_name: mapping.source_header.clone(),
                                            raw_value: raw.to_owned(),
                                            code: "fk_stub_creation_failed",
                                            detail,
                                        });
                                    }
                                    ImportErrorPolicy::SkipRow => {
                                        push_diagnostic(
                                            report,
                                            ImportRowDiagnostic {
                                                row_number,
                                                column_name: Some(mapping.source_header.clone()),
                                                column_id: Some(col.id),
                                                raw_value: Some(raw.to_owned()),
                                                code: "fk_stub_creation_failed".to_owned(),
                                                detail,
                                            },
                                        );
                                        return Ok(RowOutcome::Skipped);
                                    }
                                    ImportErrorPolicy::AbortOnError => {
                                        return Err(StorageError::ValidationFailed(issues));
                                    }
                                }
                            }
                            Err(StubCreateError::Fatal(err)) => return Err(err),
                        }
                    }
                }
            }
            continue;
        }

        match parse_cell_value(raw, col, date_hint) {
            Ok(val) => {
                values.insert(col.id, val);
            }
            Err(detail) => match profile.error_policy {
                ImportErrorPolicy::QuarantineCell => {
                    values.insert(col.id, CellValue::Null);
                    failed_columns.insert(col.id);
                    pending_quarantine.push(PendingQuarantine {
                        column_id: col.id,
                        column_name: mapping.source_header.clone(),
                        raw_value: raw.to_owned(),
                        code: "type_conversion",
                        detail,
                    });
                }
                ImportErrorPolicy::SkipRow => {
                    push_diagnostic(
                        report,
                        ImportRowDiagnostic {
                            row_number,
                            column_name: Some(mapping.source_header.clone()),
                            column_id: Some(col.id),
                            raw_value: Some(raw.to_owned()),
                            code: "type_conversion".to_owned(),
                            detail,
                        },
                    );
                    return Ok(RowOutcome::Skipped);
                }
                ImportErrorPolicy::AbortOnError => {
                    return Err(StorageError::ValidationFailed(vec![ValidationIssue {
                        table_id,
                        record_id: None,
                        column_id: col.id,
                        code: ValidationCode::TypeMismatch { expected: detail },
                    }]));
                }
            },
        }
    }

    // Determine Upsert match key; reject/skip rows with NULL or quarantined key columns in Upsert/UpdateOnly.
    let key_failed = profile
        .upsert_key_columns
        .iter()
        .any(|cid| failed_columns.contains(cid));
    let match_key = if key_failed {
        None
    } else {
        compute_upsert_key(&values, &profile.upsert_key_columns)
    };
    if matches!(
        profile.upsert_mode,
        ImportUpsertMode::Upsert | ImportUpsertMode::UpdateOnly
    ) && match_key.is_none()
    {
        push_diagnostic(
            report,
            ImportRowDiagnostic {
                row_number,
                column_name: None,
                column_id: profile.upsert_key_columns.first().copied(),
                raw_value: None,
                code: "upsert_key_null_or_invalid".to_owned(),
                detail: "skipped row: upsert key column is empty or failed parsing".to_owned(),
            },
        );
        return Ok(RowOutcome::Skipped);
    }

    let existing_rid = match_key
        .as_ref()
        .and_then(|k| upsert_index.get(k).copied());

    let write_res: Result<Option<(RecordId, bool)>, StorageError> = match profile.upsert_mode {
        ImportUpsertMode::InsertOnly => insert_row_in_tx(
            tx,
            table,
            active_cols,
            &values,
            forward_actions,
            inverse_actions,
            defer_post_hooks,
        )
        .map(|(rid, _)| Some((rid, true))),
        ImportUpsertMode::UpdateOnly => {
            if let Some(rid) = existing_rid {
                update_row_in_tx(
                    tx,
                    table,
                    active_cols,
                    rid,
                    &values,
                    forward_actions,
                    inverse_actions,
                    defer_post_hooks,
                )
                .map(|_| Some((rid, false)))
            } else {
                Ok(None)
            }
        }
        ImportUpsertMode::Upsert => {
            if let Some(rid) = existing_rid {
                update_row_in_tx(
                    tx,
                    table,
                    active_cols,
                    rid,
                    &values,
                    forward_actions,
                    inverse_actions,
                    defer_post_hooks,
                )
                .map(|_| Some((rid, false)))
            } else {
                insert_row_in_tx(
                    tx,
                    table,
                    active_cols,
                    &values,
                    forward_actions,
                    inverse_actions,
                    defer_post_hooks,
                )
                .map(|(rid, _)| Some((rid, true)))
            }
        }
    };

    let (target_rid, was_inserted) = match write_res {
        Ok(Some(pair)) => pair,
        Ok(None) => return Ok(RowOutcome::Skipped),
        Err(err @ StorageError::ValidationFailed(_)) => match profile.error_policy {
            ImportErrorPolicy::AbortOnError => return Err(err),
            ImportErrorPolicy::SkipRow | ImportErrorPolicy::QuarantineCell => {
                push_diagnostic(
                    report,
                    ImportRowDiagnostic {
                        row_number,
                        column_name: None,
                        column_id: None,
                        raw_value: None,
                        code: "row_validation_failed".to_owned(),
                        detail: err.to_string(),
                    },
                );
                return Ok(RowOutcome::Skipped);
            }
        },
        Err(fatal) => return Err(fatal),
    };

    if was_inserted {
        report.inserted_rows += 1;
        if let Some(key) = match_key {
            upsert_index.insert(key, target_rid);
        }
    } else {
        report.updated_rows += 1;
    }

    // Update any self-referential FK caches targeting `table_id` so subsequent rows resolve
    // newly inserted/updated records in the same import batch!
    for cache in fk_caches.values_mut() {
        if cache.target_table_id == table_id {
            cache.active_ids.insert(target_rid);
            if let Some(val) = values.get(&cache.lookup_col.id)
                && let Some(key) = canonical_lookup_key(val)
            {
                cache.by_value.entry(key).or_insert(target_rid);
            }
        }
    }

    // Persist any quarantined cells into `_skra_cell_issues`, preserving raw input verbatim.
    if !pending_quarantine.is_empty() {
        let mut saved_batch = Vec::with_capacity(pending_quarantine.len());
        for pq in pending_quarantine {
            let raw_json = serde_json::to_string(&pq.raw_value)?;
            let details_json = serde_json::json!({
                "code": pq.code,
                "reason": pq.detail,
                "row_number": row_number,
            })
            .to_string();
            catalog::upsert_cell_issue(
                tx,
                table_id,
                target_rid,
                pq.column_id,
                &raw_json,
                IssueKind::TypeConversion,
                IssueSeverity::Quarantine,
                &details_json,
            )?;
            saved_batch.push(SavedCellIssue {
                table_id,
                record_id: target_rid,
                column_id: pq.column_id,
                raw_value_json: raw_json,
                issue_kind: IssueKind::TypeConversion,
                severity: IssueSeverity::Quarantine,
                details_json,
            });
            inverse_actions.push(UndoAction::DeleteCellIssueKind {
                table_id,
                record_id: target_rid,
                column_id: pq.column_id,
                issue_kind: IssueKind::TypeConversion,
            });
            report.quarantined_cells += 1;
            push_diagnostic(
                report,
                ImportRowDiagnostic {
                    row_number,
                    column_name: Some(pq.column_name),
                    column_id: Some(pq.column_id),
                    raw_value: Some(pq.raw_value),
                    code: pq.code.to_owned(),
                    detail: pq.detail,
                },
            );
        }
        forward_actions.push(UndoAction::UpsertCellIssues {
            issues: saved_batch,
        });
    }

    Ok(RowOutcome::Committed)
}

enum StubCreateError {
    Validation {
        detail: String,
        issues: Vec<ValidationIssue>,
    },
    Fatal(StorageError),
}

#[allow(clippy::too_many_arguments)]
fn try_create_related_stub(
    tx: &Connection,
    cache: &mut FkCache,
    cache_key: FkCacheKey,
    trimmed: &str,
    date_format: DateFormatHint,
    row_number: u64,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
    row_stubs: &mut Vec<RowStubEntry>,
    report: &mut ImportReport,
) -> Result<RecordId, StubCreateError> {
    let stub_val = match parse_cell_value(trimmed, &cache.lookup_col, date_format) {
        Ok(v) => v,
        Err(msg) => {
            return Err(StubCreateError::Validation {
                detail: msg.clone(),
                issues: vec![ValidationIssue {
                    table_id: cache.target_table_id,
                    record_id: None,
                    column_id: cache.lookup_col.id,
                    code: ValidationCode::TypeMismatch { expected: msg },
                }],
            });
        }
    };
    let canonical_key = canonical_lookup_key(&stub_val);
    let mut stub_cells = BTreeMap::new();
    stub_cells.insert(cache.lookup_col.id, stub_val);

    let sp = format!("skra_imp_stub_{row_number}_{}", row_stubs.len());
    let fwd_mark = forward_actions.len();
    let inv_mark = inverse_actions.len();
    tx.execute_batch(&format!("SAVEPOINT {sp};"))
        .map_err(StorageError::from)
        .map_err(StubCreateError::Fatal)?;

    match records::insert_record_with_budget_in_tx(
        tx,
        cache.target_table_id,
        None,
        &stub_cells,
        forward_actions,
        inverse_actions,
        0,
        None,
    ) {
        Ok((stub_rid, _)) => {
            tx.execute_batch(&format!("RELEASE SAVEPOINT {sp};"))
                .map_err(StorageError::from)
                .map_err(StubCreateError::Fatal)?;
            cache.active_ids.insert(stub_rid);
            if let Some(ref k) = canonical_key {
                cache.by_value.insert(k.clone(), stub_rid);
            }
            row_stubs.push(RowStubEntry {
                cache_key,
                stub_rid,
                canonical_key,
            });
            report.created_related_stubs += 1;
            Ok(stub_rid)
        }
        Err(StorageError::ValidationFailed(issues)) => {
            let _ = tx.execute_batch(&format!(
                "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp};"
            ));
            forward_actions.truncate(fwd_mark);
            inverse_actions.truncate(inv_mark);
            let detail = format!(
                "related stub validation failed for `{trimmed}` ({} issue(s))",
                issues.len()
            );
            Err(StubCreateError::Validation { detail, issues })
        }
        Err(fatal) => {
            let _ = tx.execute_batch(&format!(
                "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp};"
            ));
            forward_actions.truncate(fwd_mark);
            inverse_actions.truncate(inv_mark);
            Err(StubCreateError::Fatal(fatal))
        }
    }
}

fn insert_row_in_tx(
    tx: &Connection,
    table: &TableDef,
    active_cols: &[ColumnDef],
    values: &BTreeMap<ColumnId, CellValue>,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
    defer_post_hooks: bool,
) -> Result<(RecordId, u64), StorageError> {
    if defer_post_hooks {
        records::insert_record_deferred_in_tx(
            tx,
            table,
            active_cols,
            None,
            values,
            forward_actions,
            inverse_actions,
        )
    } else {
        records::insert_record_with_budget_in_tx(
            tx,
            table.id,
            None,
            values,
            forward_actions,
            inverse_actions,
            0,
            None,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn update_row_in_tx(
    tx: &Connection,
    table: &TableDef,
    active_cols: &[ColumnDef],
    record_id: RecordId,
    values: &BTreeMap<ColumnId, CellValue>,
    forward_actions: &mut Vec<UndoAction>,
    inverse_actions: &mut Vec<UndoAction>,
    defer_post_hooks: bool,
) -> Result<u64, StorageError> {
    if defer_post_hooks {
        records::update_record_deferred_in_tx(
            tx,
            table,
            active_cols,
            record_id,
            values,
            forward_actions,
            inverse_actions,
        )
    } else {
        records::update_record_with_budget_in_tx(
            tx,
            table.id,
            record_id,
            values,
            forward_actions,
            inverse_actions,
            0,
            None,
        )
    }
}

fn push_diagnostic(report: &mut ImportReport, diag: ImportRowDiagnostic) {
    if report.diagnostics.len() < MAX_IMPORT_DIAGNOSTICS {
        report.diagnostics.push(diag);
    }
}

fn resolve_mappings(
    headers: &[String],
    active_cols: &[ColumnDef],
    profile: &ImportProfileConfig,
    table_id: TableId,
) -> Result<Vec<ResolvedMapping>, StorageError> {
    if profile.mappings.is_empty() {
        let mut out = Vec::new();
        for (idx, hdr) in headers.iter().enumerate() {
            let lower = hdr.trim().to_lowercase();
            if let Some(col) = active_cols.iter().find(|c| {
                !matches!(c.field_type, FieldType::Formula | FieldType::Rollup)
                    && (c.api_name.as_str().to_lowercase() == lower
                        || c.display_name.as_str().to_lowercase() == lower)
            }) {
                out.push(ResolvedMapping {
                    source_index: idx,
                    source_header: hdr.clone(),
                    target_col: col.clone(),
                    date_format: profile.date_format,
                    auto_slash_hint: None,
                    fk_lookup_column_id: None,
                    fk_cache_key: None,
                });
            }
        }
        return Ok(out);
    }

    let mut out = Vec::with_capacity(profile.mappings.len());
    for m in &profile.mappings {
        let col = active_cols
            .iter()
            .find(|c| c.id == m.target_column_id)
            .ok_or(StorageError::ColumnNotFound {
                table_id,
                column_id: m.target_column_id,
            })?;
        if matches!(col.field_type, FieldType::Formula | FieldType::Rollup) {
            return Err(StorageError::InvalidState {
                code: "formula_column_read_only",
            });
        }
        let source_index = find_source_index(headers, m)?;
        out.push(ResolvedMapping {
            source_index,
            source_header: m.source_header.clone(),
            target_col: col.clone(),
            date_format: m.date_format.unwrap_or(profile.date_format),
            auto_slash_hint: None,
            fk_lookup_column_id: m.fk_lookup_column_id,
            fk_cache_key: None,
        });
    }
    Ok(out)
}

fn find_source_index(headers: &[String], m: &ImportColumnMapping) -> Result<usize, StorageError> {
    if let Some(idx) = headers.iter().position(|h| h == &m.source_header) {
        return Ok(idx);
    }
    let lower = m.source_header.trim().to_lowercase();
    if let Some(idx) = headers
        .iter()
        .position(|h| h.trim().to_lowercase() == lower)
    {
        return Ok(idx);
    }
    if let Ok(parsed) = m.source_header.trim().parse::<usize>()
        && parsed < headers.len()
    {
        return Ok(parsed);
    }
    Err(StorageError::InvalidState {
        code: "import_source_header_not_found",
    })
}

fn build_upsert_index(
    tx: &Connection,
    table: &TableDef,
    active_cols: &[ColumnDef],
    mappings: &[ResolvedMapping],
    profile: &ImportProfileConfig,
) -> Result<HashMap<Vec<String>, RecordId>, StorageError> {
    if profile.upsert_mode == ImportUpsertMode::InsertOnly {
        return Ok(HashMap::new());
    }
    if profile.upsert_key_columns.is_empty() {
        return Err(StorageError::InvalidState {
            code: "upsert_key_columns_required",
        });
    }
    let mapped_col_ids: HashSet<ColumnId> = mappings.iter().map(|m| m.target_col.id).collect();
    let mut key_cols: Vec<&ColumnDef> = Vec::with_capacity(profile.upsert_key_columns.len());
    for cid in &profile.upsert_key_columns {
        let col =
            active_cols
                .iter()
                .find(|c| c.id == *cid)
                .ok_or(StorageError::ColumnNotFound {
                    table_id: table.id,
                    column_id: *cid,
                })?;
        if matches!(col.field_type, FieldType::Formula | FieldType::Rollup) {
            return Err(StorageError::InvalidState {
                code: "upsert_key_cannot_be_formula",
            });
        }
        if !mapped_col_ids.contains(cid) {
            return Err(StorageError::InvalidState {
                code: "upsert_key_column_not_mapped",
            });
        }
        key_cols.push(col);
    }

    // Narrow SQL projection: fetch ONLY `_id` and the upsert key columns.
    let tbl_q = quote_ident(&table.physical_name);
    let mut select_cols = vec!["_id".to_owned()];
    for col in &key_cols {
        select_cols.push(quote_ident(&col.physical_name));
    }
    let sql = format!(
        "SELECT {} FROM {tbl_q} WHERE _deleted_at IS NULL ORDER BY _id ASC",
        select_cols.join(", ")
    );
    let mut stmt = tx.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut index = HashMap::new();
    while let Some(r) = rows.next()? {
        let id_b: Vec<u8> = r.get(0)?;
        let rid = RecordId::from_slice(&id_b)?;
        let mut key_parts = Vec::with_capacity(key_cols.len());
        let mut complete = true;
        for (idx, col) in key_cols.iter().enumerate() {
            let sql_v: SqlValue = r.get(idx + 1)?;
            let val = decode_sql_value(sql_v, col.field_type, &col.type_config)?;
            if let Some(part) = canonical_key_component(&val) {
                key_parts.push(part);
            } else {
                complete = false;
                break;
            }
        }
        if complete {
            index.entry(key_parts).or_insert(rid);
        }
    }
    Ok(index)
}

fn build_fk_caches(
    tx: &Connection,
    mappings: &mut [ResolvedMapping],
) -> Result<HashMap<FkCacheKey, FkCache>, StorageError> {
    let mut caches: HashMap<FkCacheKey, FkCache> = HashMap::new();
    for m in mappings.iter_mut() {
        if m.target_col.field_type != FieldType::Relation1ToN {
            continue;
        }
        let target_tid =
            m.target_col
                .type_config
                .target_table_id
                .ok_or(StorageError::InvalidState {
                    code: "relation_missing_target_table",
                })?;
        let target_tbl = catalog::load_table(tx, target_tid)?;
        if target_tbl.archived_at.is_some() {
            return Err(StorageError::InvalidState {
                code: "table_is_archived",
            });
        }
        let target_cols: Vec<ColumnDef> = catalog::load_table_columns(tx, target_tid)?
            .into_iter()
            .filter(|c| c.archived_at.is_none() && c.field_type.has_physical_column())
            .collect();

        let lookup_col = if let Some(lookup_cid) = m.fk_lookup_column_id {
            target_cols
                .iter()
                .find(|c| c.id == lookup_cid)
                .cloned()
                .ok_or(StorageError::ColumnNotFound {
                    table_id: target_tid,
                    column_id: lookup_cid,
                })?
        } else {
            target_cols
                .iter()
                .find(|c| c.field_type == FieldType::Text)
                .or_else(|| {
                    target_cols
                        .iter()
                        .find(|c| !matches!(c.field_type, FieldType::Formula | FieldType::Rollup))
                })
                .cloned()
                .ok_or(StorageError::InvalidState {
                    code: "relation_target_has_no_lookup_column",
                })?
        };

        let key: FkCacheKey = (target_tid, lookup_col.id);
        m.fk_cache_key = Some(key);
        if caches.contains_key(&key) {
            continue;
        }

        // Narrow SQL projection: fetch ONLY `_id` and `lookup_col`.
        let tbl_q = quote_ident(&target_tbl.physical_name);
        let col_q = quote_ident(&lookup_col.physical_name);
        let sql =
            format!("SELECT _id, {col_q} FROM {tbl_q} WHERE _deleted_at IS NULL ORDER BY _id ASC");
        let mut stmt = tx.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        let mut active_ids = HashSet::new();
        let mut by_value = HashMap::new();
        while let Some(r) = rows.next()? {
            let id_b: Vec<u8> = r.get(0)?;
            let rid = RecordId::from_slice(&id_b)?;
            active_ids.insert(rid);
            let sql_v: SqlValue = r.get(1)?;
            let val = decode_sql_value(sql_v, lookup_col.field_type, &lookup_col.type_config)?;
            if let Some(lookup_key) = canonical_lookup_key(&val) {
                by_value.entry(lookup_key).or_insert(rid);
            }
        }

        caches.insert(
            key,
            FkCache {
                target_table_id: target_tid,
                lookup_col,
                active_ids,
                by_value,
            },
        );
    }
    Ok(caches)
}
