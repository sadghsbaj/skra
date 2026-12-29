//! Query execution engine: pooled pre-registered readers, schema-versioned catalog cache,
//! cooperative cancellation & timeout via `sqlite3_progress_handler`, WAL snapshot isolation,
//! paginated record/rollup decoding, grouped aggregations, and global FTS5 search.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, ErrorCode, params};
use serde::{Deserialize, Serialize};
use skra_model::{
    AggregateFunc, AggregateSpec, AggregateValue, BlobHash, CatalogSnapshot, CellIssue, CellValue,
    ColumnId, ColumnRef, CountMode, Decimal, FieldType, FilterExpr, FindFormRequest, IssueId,
    IssueKind, IssueSeverity, MAX_PAGE_SIZE, OpaqueCursor, PageDirection, PaginationSpec,
    Predicate, QueryContext, QuerySpec, Record, RecordId, RollupAgg, SchemaVersion, SortClause,
    SystemColumn, TableId, TypeConfig,
};
use skra_storage::codec::{
    decode_sql_value, load_catalog, open_readonly_validated, read_schema_version,
};
use skra_storage::{CATALOG_SCHEMA_VERSION, Database, StorageError};

use crate::compiler::{
    CompiledAggregateMeta, CompiledGroupKey, CompiledRollupMeta, SortKeyKind,
    compile_aggregate_query, compile_boundary_probe, compile_page_query,
};
use crate::cursor::encode_cursor;
use crate::error::QueryError;
use crate::fts_query::encode_fts_match;
use crate::parser::compile_find_form;
use crate::sqlite_ext::{
    decode_order_preserving_i128, div_round_half_to_even, register_query_extensions,
};

const MAX_QUERY_READERS: usize = 4;
const PROGRESS_STEP_VM_OPS: i32 = 2_000;

/// Thread-safe cooperative cancellation token for long-running queries (mobile/desktop UI).
#[derive(Clone, Debug, Default)]
pub struct QueryCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl QueryCancelToken {
    /// Creates a new uncancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Signals any in-flight query observing this token to abort at the next SQLite VM check.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Returns `true` if [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn raw_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }
}

/// Execution options controlling timeout and cooperative cancellation.
#[derive(Clone, Debug)]
pub struct QueryOptions {
    /// Maximum wall-clock runtime before SQLite interrupts the query (`0` = no timeout).
    pub timeout_ms: u64,
    /// Optional cooperative cancellation token.
    pub cancel_token: Option<QueryCancelToken>,
}

impl Default for QueryOptions {
    fn default() -> Self {
        Self {
            timeout_ms: 2_000,
            cancel_token: None,
        }
    }
}

/// Single row returned by [`QueryEngine::query_page`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueryRow {
    /// Decoded physical record columns.
    pub record: Record,
    /// Computed virtual rollup columns keyed by [`ColumnId`].
    pub rollups: BTreeMap<ColumnId, AggregateValue>,
    /// Open cell issues for this record (populated when `QuerySpec::include_cell_issues` is `true`).
    pub issues: Vec<CellIssue>,
    /// Ready-to-use opaque keyset cursor pointing at this row.
    pub cursor: OpaqueCursor,
}

/// Optional row-count summary returned alongside a [`QueryPage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryCount {
    /// Count of matching rows (up to `max` when `capped == true`).
    pub count: u64,
    /// `true` when `CountMode::ExactCapped` hit its cap (display as `"{count}+"`).
    pub capped: bool,
}

/// Bounded viewport page returned by [`QueryEngine::query_page`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueryPage {
    /// Ordered rows in forward display order.
    pub rows: Vec<QueryRow>,
    /// Whether at least one more row exists after this page.
    pub has_next: bool,
    /// Whether at least one more row exists before this page.
    pub has_prev: bool,
    /// Cursor of the last row in `rows` (pass with `PageDirection::Forward` for next page).
    pub next_cursor: Option<OpaqueCursor>,
    /// Cursor of the first row in `rows` (pass with `PageDirection::Backward` for previous page).
    pub prev_cursor: Option<OpaqueCursor>,
    /// Optional matching row count (`None` when `CountMode::None`).
    pub total_count: Option<QueryCount>,
}

/// Single group bucket returned by [`QueryEngine::query_aggregate`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AggregateGroup {
    /// Decoded group-key values matching `AggregateSpec::group_by` order.
    pub keys: Vec<CellValue>,
    /// Computed aggregate metrics keyed by `AggregateClause::alias`.
    pub values: BTreeMap<String, AggregateValue>,
}

/// Grouped aggregation / table-summary result returned by [`QueryEngine::query_aggregate`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AggregateResult {
    /// Result groups (1 single group with empty `keys` for table footer summaries).
    pub groups: Vec<AggregateGroup>,
}

/// Single ranked hit returned by [`QueryEngine::search_global`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlobalSearchHit {
    /// Owning logical table ID.
    pub table_id: TableId,
    /// User-facing table label.
    pub table_display_name: String,
    /// Matching record ID.
    pub record_id: RecordId,
    /// BM25 relevance score (more negative = better match in SQLite FTS5).
    pub rank: f64,
    /// Highlighted context snippet (`[` / `]` markers).
    pub snippet: String,
}

enum ReaderSource<'a> {
    Database(&'a Database),
    ReadOnlyDir(PathBuf),
}

/// High-level query engine attached to a [`Database`] handle or read-only bundle directory,
/// pooling pre-registered read-only SQLite connections and caching [`CatalogSnapshot`] keyed
/// by `_skra_meta.schema_version`.
pub struct QueryEngine<'a> {
    source: ReaderSource<'a>,
    format_version: u32,
    readers: Mutex<Vec<Connection>>,
    cached_catalog: Mutex<Option<(SchemaVersion, Arc<CatalogSnapshot>)>>,
}

struct ReadTxGuard<'a> {
    conn: &'a Connection,
}

impl<'a> ReadTxGuard<'a> {
    fn enter(conn: &'a Connection) -> Result<Self, QueryError> {
        conn.execute_batch("BEGIN DEFERRED;")?;
        Ok(Self { conn })
    }
}

impl Drop for ReadTxGuard<'_> {
    fn drop(&mut self) {
        let _ = self.conn.execute_batch("ROLLBACK;");
    }
}

struct ProgressGuard<'a> {
    conn: &'a mut Connection,
}

impl<'a> ProgressGuard<'a> {
    fn install(conn: &'a mut Connection, opts: &QueryOptions) -> Self {
        let deadline = if opts.timeout_ms > 0 {
            Instant::now().checked_add(Duration::from_millis(opts.timeout_ms))
        } else {
            None
        };
        let token = opts.cancel_token.clone();
        if deadline.is_some() || token.is_some() {
            let _ = conn.progress_handler(
                PROGRESS_STEP_VM_OPS,
                Some(move || {
                    if let Some(ref t) = token
                        && t.is_cancelled()
                    {
                        return true;
                    }
                    if let Some(dl) = deadline
                        && Instant::now() >= dl
                    {
                        return true;
                    }
                    false
                }),
            );
        }
        Self { conn }
    }

    const fn conn(&self) -> &Connection {
        self.conn
    }
}

impl Drop for ProgressGuard<'_> {
    fn drop(&mut self) {
        let _ = self.conn.progress_handler(0, None::<fn() -> bool>);
    }
}

impl<'a> QueryEngine<'a> {
    /// Creates a new [`QueryEngine`] attached to `db`.
    #[must_use]
    pub const fn new(db: &'a Database) -> Self {
        Self {
            source: ReaderSource::Database(db),
            format_version: CATALOG_SCHEMA_VERSION.0,
            readers: Mutex::new(Vec::new()),
            cached_catalog: Mutex::new(None),
        }
    }

    /// Opens a strictly read-only [`QueryEngine`] directly against a Skra bundle directory
    /// without mutating any files (suitable for CLI diagnostics and read-only media).
    ///
    /// # Errors
    /// Returns [`QueryError`] if the bundle is missing, invalid, or cannot be opened read-only.
    pub fn open_readonly(root: impl AsRef<Path>) -> Result<QueryEngine<'static>, QueryError> {
        let root_buf = root.as_ref().to_path_buf();
        let (conn, format_version) = open_readonly_validated(&root_buf)?;
        register_query_extensions(&conn)?;
        Ok(QueryEngine {
            source: ReaderSource::ReadOnlyDir(root_buf),
            format_version,
            readers: Mutex::new(vec![conn]),
            cached_catalog: Mutex::new(None),
        })
    }

    /// Returns the current [`CatalogSnapshot`] (cached per `_skra_meta.schema_version`).
    ///
    /// # Errors
    /// Returns [`QueryError`] if the catalog cannot be read.
    pub fn catalog_snapshot(&self) -> Result<Arc<CatalogSnapshot>, QueryError> {
        self.with_query_reader(&QueryOptions::default(), |conn| {
            self.load_cached_catalog(conn)
        })
    }

    /// Borrows a pre-registered read-only SQLite connection, executes `f`, and returns it to the pool.
    fn with_query_reader<T>(
        &self,
        opts: &QueryOptions,
        f: impl FnOnce(&Connection) -> Result<T, QueryError>,
    ) -> Result<T, QueryError> {
        if opts
            .cancel_token
            .as_ref()
            .is_some_and(QueryCancelToken::is_cancelled)
        {
            return Err(QueryError::Cancelled);
        }
        let pooled = self.readers.lock().ok().and_then(|mut pool| pool.pop());
        let mut conn = if let Some(c) = pooled {
            c
        } else {
            let c = match &self.source {
                ReaderSource::Database(db) => db.open_reader()?,
                ReaderSource::ReadOnlyDir(dir) => open_readonly_validated(dir)?.0,
            };
            register_query_extensions(&c)?;
            c
        };

        let result = {
            let progress = ProgressGuard::install(&mut conn, opts);
            let _snap = ReadTxGuard::enter(progress.conn())?;
            f(progress.conn())
        };

        // Return connection to pool only after progress_handler and read tx are cleanly cleared.
        if conn.is_autocommit()
            && let Ok(mut pool) = self.readers.lock()
            && pool.len() < MAX_QUERY_READERS
        {
            pool.push(conn);
        }

        result.map_err(|err| map_interrupt_error(err, opts))
    }

    fn load_cached_catalog(&self, conn: &Connection) -> Result<Arc<CatalogSnapshot>, QueryError> {
        let current_ver = read_schema_version(conn)?;
        if let Ok(guard) = self.cached_catalog.lock()
            && let Some((ver, ref snap)) = *guard
            && ver == current_ver
        {
            return Ok(Arc::clone(snap));
        }
        let fresh = Arc::new(load_catalog(conn)?);
        if let Ok(mut guard) = self.cached_catalog.lock() {
            *guard = Some((fresh.schema_version, Arc::clone(&fresh)));
        }
        Ok(fresh)
    }

    /// Executes a keyset-paginated [`QuerySpec`] and returns a bounded [`QueryPage`].
    ///
    /// # Errors
    /// Returns [`QueryError`] on compilation, cursor, timeout, cancellation, or SQLite failures.
    #[allow(clippy::too_many_lines)]
    pub fn query_page(
        &self,
        spec: &QuerySpec,
        ctx: &QueryContext,
        opts: &QueryOptions,
    ) -> Result<QueryPage, QueryError> {
        let query_start = Instant::now();
        if self.format_version < 2 && spec.filter.as_ref().is_some_and(filter_uses_fts) {
            return Err(QueryError::IncompatiblePredicate {
                detail: "full-text search requires bundle format version 2 or newer".to_owned(),
            });
        }
        self.with_query_reader(opts, |conn| {
            let catalog = self.load_cached_catalog(conn)?;
            let compiled = compile_page_query(&catalog, spec, ctx)?;

            let mut stmt = conn.prepare(&compiled.sql)?;
            let mut sql_rows = stmt.query(rusqlite::params_from_iter(compiled.params.iter()))?;

            let phys_count = compiled.physical_cols.len();
            let rollup_count = compiled.rollup_cols.len();
            let sort_count = compiled.sort_select_types.len();

            let mut fetched: Vec<(QueryRow, Vec<CellValue>)> =
                Vec::with_capacity(usize::from(compiled.effective_limit) + 1);

            while let Some(r) = sql_rows.next()? {
                let id_bytes: Vec<u8> = r.get(0)?;
                let record_id = RecordId::from_slice(&id_bytes)?;
                let created_at: i64 = r.get(1)?;
                let updated_at: i64 = r.get(2)?;
                let deleted_at: Option<i64> = r.get(3)?;

                let mut values = BTreeMap::new();
                for (i, col) in compiled.physical_cols.iter().enumerate() {
                    let sql_val: SqlValue = r.get(4 + i)?;
                    let decoded = decode_sql_value(sql_val, col.field_type, &col.type_config)?;
                    values.insert(col.id, decoded);
                }

                let mut rollups = BTreeMap::new();
                for (i, rmeta) in compiled.rollup_cols.iter().enumerate() {
                    let sql_val: SqlValue = r.get(4 + phys_count + i)?;
                    let agg_val = decode_rollup_sql_value(sql_val, rmeta)?;
                    rollups.insert(rmeta.column_id, agg_val);
                }

                let mut sort_values = Vec::with_capacity(sort_count);
                for (i, skind) in compiled.sort_select_types.iter().enumerate() {
                    let sql_val: SqlValue = r.get(4 + phys_count + rollup_count + i)?;
                    sort_values.push(decode_sort_key_value(sql_val, skind)?);
                }

                let cursor = encode_cursor(
                    spec.table_id,
                    catalog.schema_version,
                    &compiled.user_sort,
                    sort_values.clone(),
                    record_id,
                )?;

                fetched.push((
                    QueryRow {
                        record: Record {
                            id: record_id,
                            table_id: spec.table_id,
                            created_at,
                            updated_at,
                            deleted_at,
                            values,
                        },
                        rollups,
                        issues: Vec::new(),
                        cursor,
                    },
                    sort_values,
                ));
            }
            drop(sql_rows);
            drop(stmt);

            let limit_usize = usize::from(compiled.effective_limit);
            let has_extra = fetched.len() > limit_usize;
            if has_extra {
                fetched.truncate(limit_usize);
            }
            if compiled.reverse_rows {
                fetched.reverse();
            }

            let first_boundary = fetched.first().map(|(row, sv)| (sv.clone(), row.record.id));
            let last_boundary = fetched.last().map(|(row, sv)| (sv.clone(), row.record.id));
            let mut rows: Vec<QueryRow> = fetched.into_iter().map(|(row, _)| row).collect();

            // Eagerly attach open cell issues for returned rows when requested (before volatile
            // evaluation so synthetic volatile `FormulaError` warnings append cleanly).
            if spec.include_cell_issues && !rows.is_empty() {
                let record_ids: Vec<RecordId> = rows.iter().map(|r| r.record.id).collect();
                let mut by_record = load_issues_for_records(conn, spec.table_id, &record_ids)?;
                for row in &mut rows {
                    if let Some(list) = by_record.remove(&row.record.id) {
                        row.issues = list;
                    }
                }
            }

            // Evaluate any projected volatile formula columns strictly for the bounded viewport.
            crate::volatile::evaluate_volatile_formulas_for_page(
                conn,
                &catalog,
                spec.table_id,
                &compiled.physical_cols,
                &mut rows,
                ctx,
                opts,
                query_start,
                spec.include_cell_issues,
            )?;

            let total_count = if let Some((count_sql, count_params)) = &compiled.count_query {
                let raw: i64 = conn.query_row(
                    count_sql,
                    rusqlite::params_from_iter(count_params.iter()),
                    |r| r.get(0),
                )?;
                let raw_u64 = u64::try_from(raw).unwrap_or(0);
                match compiled.count_cap {
                    Some(cap) if raw_u64 > cap => Some(QueryCount {
                        count: cap,
                        capped: true,
                    }),
                    _ => Some(QueryCount {
                        count: raw_u64,
                        capped: false,
                    }),
                }
            } else {
                None
            };

            let prev_cursor = rows.first().map(|r| r.cursor.clone());
            let next_cursor = rows.last().map(|r| r.cursor.clone());

            let (has_next, has_prev) = if rows.is_empty() {
                (false, false)
            } else if spec.pagination.cursor.is_none() {
                if compiled.reverse_rows {
                    (false, has_extra)
                } else {
                    (has_extra, false)
                }
            } else if compiled.reverse_rows {
                let has_after = if let Some((ref sv, rid)) = last_boundary {
                    let (probe_sql, probe_params) = compile_boundary_probe(
                        &catalog,
                        spec,
                        ctx,
                        PageDirection::Forward,
                        sv,
                        rid,
                    )?;
                    let mut pstmt = conn.prepare(&probe_sql)?;
                    pstmt.exists(rusqlite::params_from_iter(probe_params.iter()))?
                } else {
                    false
                };
                (has_after, has_extra)
            } else {
                let has_before = if let Some((ref sv, rid)) = first_boundary {
                    let (probe_sql, probe_params) = compile_boundary_probe(
                        &catalog,
                        spec,
                        ctx,
                        PageDirection::Backward,
                        sv,
                        rid,
                    )?;
                    let mut pstmt = conn.prepare(&probe_sql)?;
                    pstmt.exists(rusqlite::params_from_iter(probe_params.iter()))?
                } else {
                    false
                };
                (has_extra, has_before)
            };

            Ok(QueryPage {
                rows,
                has_next,
                has_prev,
                next_cursor,
                prev_cursor,
                total_count,
            })
        })
    }

    /// Executes a grouped aggregation or table-footer summary query ([`AggregateSpec`]).
    ///
    /// # Errors
    /// Returns [`QueryError`] on compilation, timeout, cancellation, or SQLite failures.
    pub fn query_aggregate(
        &self,
        spec: &AggregateSpec,
        ctx: &QueryContext,
        opts: &QueryOptions,
    ) -> Result<AggregateResult, QueryError> {
        if self.format_version < 2 && spec.filter.as_ref().is_some_and(filter_uses_fts) {
            return Err(QueryError::IncompatiblePredicate {
                detail: "full-text search requires bundle format version 2 or newer".to_owned(),
            });
        }
        self.with_query_reader(opts, |conn| {
            let catalog = self.load_cached_catalog(conn)?;
            let compiled = compile_aggregate_query(&catalog, spec, ctx)?;

            let mut stmt = conn.prepare(&compiled.sql)?;
            let mut sql_rows = stmt.query(rusqlite::params_from_iter(compiled.params.iter()))?;
            let mut groups = Vec::new();

            while let Some(r) = sql_rows.next()? {
                let mut col_idx = 0usize;
                let mut keys = Vec::with_capacity(compiled.group_keys.len());
                for gk in &compiled.group_keys {
                    let sql_val: SqlValue = r.get(col_idx)?;
                    col_idx += 1;
                    keys.push(decode_group_key_value(
                        &catalog,
                        spec.table_id,
                        sql_val,
                        gk,
                    )?);
                }

                let mut values = BTreeMap::new();
                for am in &compiled.aggregates {
                    let val = if matches!(am.func, AggregateFunc::FilledPercent(_)) {
                        let non_empty: i64 = r.get(col_idx)?;
                        let total: i64 = r.get(col_idx + 1)?;
                        col_idx += 2;
                        compute_filled_percent(non_empty, total)?
                    } else {
                        let sql_val: SqlValue = r.get(col_idx)?;
                        col_idx += 1;
                        decode_aggregate_sql_value(sql_val, am)?
                    };
                    values.insert(am.alias.clone(), val);
                }

                groups.push(AggregateGroup { keys, values });
            }

            Ok(AggregateResult { groups })
        })
    }

    /// Executes a unified BM25-ranked global FTS5 search across all active tables (`Ctrl+K`).
    ///
    /// # Errors
    /// Returns [`QueryError`] on timeout, cancellation, or SQLite failures.
    pub fn search_global(
        &self,
        query: &str,
        limit: u16,
        opts: &QueryOptions,
    ) -> Result<Vec<GlobalSearchHit>, QueryError> {
        if self.format_version < 2 {
            return Err(QueryError::IncompatiblePredicate {
                detail: "full-text search requires bundle format version 2 or newer".to_owned(),
            });
        }
        let Some(match_expr) = encode_fts_match(query, None) else {
            return Ok(Vec::new());
        };
        let eff_limit = limit.clamp(1, MAX_PAGE_SIZE);

        self.with_query_reader(opts, |conn| {
            let catalog = self.load_cached_catalog(conn)?;
            let table_names: HashMap<TableId, String> = catalog
                .tables
                .iter()
                .filter(|t| t.archived_at.is_none())
                .map(|t| (t.id, t.display_name.as_str().to_owned()))
                .collect();

            let mut stmt = conn.prepare(
                "SELECT m.table_id, m.record_id,
                        bm25(_skra_fts, 0.0, 1.0) AS rank,
                        snippet(_skra_fts, 1, '[', ']', '…', 12) AS snip
                 FROM _skra_fts
                 JOIN _skra_fts_map AS m ON m.fts_rowid = _skra_fts.rowid
                 WHERE _skra_fts MATCH ?1
                 ORDER BY rank ASC, m.record_id ASC
                 LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![match_expr, i64::from(eff_limit)])?;
            let mut hits = Vec::new();
            while let Some(r) = rows.next()? {
                let tid_b: Vec<u8> = r.get(0)?;
                let rid_b: Vec<u8> = r.get(1)?;
                let tid = TableId::from_slice(&tid_b)?;
                let rid = RecordId::from_slice(&rid_b)?;
                let rank: f64 = r.get(2)?;
                let snippet: String = r.get(3)?;
                let table_display_name = table_names
                    .get(&tid)
                    .cloned()
                    .unwrap_or_else(|| tid.to_string());
                hits.push(GlobalSearchHit {
                    table_id: tid,
                    table_display_name,
                    record_id: rid,
                    rank,
                    snippet,
                });
            }
            Ok(hits)
        })
    }

    /// Compiles and executes a FileMaker-style Find Mode request ([`FindFormRequest`]).
    ///
    /// # Errors
    /// Returns [`QueryError`] if compilation or execution fails.
    pub fn execute_find_form(
        &self,
        req: &FindFormRequest,
        sort: Vec<SortClause>,
        pagination: PaginationSpec,
        ctx: &QueryContext,
        opts: &QueryOptions,
    ) -> Result<QueryPage, QueryError> {
        let filter = self.with_query_reader(opts, |conn| {
            let catalog = self.load_cached_catalog(conn)?;
            let (filter, hints) = compile_find_form(&catalog, req, ctx)?;
            if !hints.is_empty() {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!("find form has {} invalid criterion/criteria", hints.len()),
                });
            }
            Ok(filter)
        })?;
        let spec = QuerySpec {
            table_id: req.table_id,
            columns: None,
            filter,
            sort,
            pagination,
            count_mode: CountMode::None,
            include_deleted: false,
            include_cell_issues: false,
        };
        self.query_page(&spec, ctx, opts)
    }
}

fn filter_uses_fts(expr: &FilterExpr) -> bool {
    match expr {
        FilterExpr::And(items) | FilterExpr::Or(items) => items.iter().any(filter_uses_fts),
        FilterExpr::Not(inner) => filter_uses_fts(inner),
        FilterExpr::Predicate(Predicate::FullTextMatch { .. }) => true,
        FilterExpr::Predicate(Predicate::RelationMatches { filter, .. }) => filter_uses_fts(filter),
        FilterExpr::Predicate(_) => false,
    }
}

fn map_interrupt_error(err: QueryError, opts: &QueryOptions) -> QueryError {
    let is_interrupted = matches!(
        &err,
        QueryError::Sqlite(rusqlite::Error::SqliteFailure(inner, _))
            | QueryError::Storage(StorageError::Sqlite(rusqlite::Error::SqliteFailure(
                inner,
                _
            )))
            if inner.code == ErrorCode::OperationInterrupted
    );
    if is_interrupted {
        if let Some(ref token) = opts.cancel_token
            && token.is_cancelled()
        {
            return QueryError::Cancelled;
        }
        return QueryError::Timeout {
            timeout_ms: opts.timeout_ms,
        };
    }
    err
}

fn compute_filled_percent(non_empty: i64, total: i64) -> Result<AggregateValue, QueryError> {
    if total <= 0 {
        return Ok(AggregateValue::Decimal(Decimal::new(0, 2)?));
    }
    // Scale percentage to 2 decimal places (`0.00..=100.00`): non_empty * 10_000 / total (half-to-even).
    let numerator = i128::from(non_empty.max(0)).saturating_mul(10_000);
    let rounded = div_round_half_to_even(numerator, i128::from(total));
    Ok(AggregateValue::Decimal(Decimal::new(rounded, 2)?))
}

fn decode_rollup_sql_value(
    sql_val: SqlValue,
    meta: &CompiledRollupMeta,
) -> Result<AggregateValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(AggregateValue::Null);
    }
    match meta.agg {
        RollupAgg::Count | RollupAgg::CountNonEmpty => match sql_val {
            SqlValue::Integer(n) => Ok(AggregateValue::Count(u64::try_from(n).unwrap_or(0))),
            other => Err(QueryError::CorruptedResult(format!(
                "expected INTEGER count rollup, got {other:?}"
            ))),
        },
        RollupAgg::Sum | RollupAgg::Avg => match (meta.target_field_type, sql_val) {
            (Some(FieldType::Float), SqlValue::Real(f)) => {
                if !f.is_finite() {
                    return Err(QueryError::CorruptedResult(
                        "non-finite float rollup".to_owned(),
                    ));
                }
                Ok(AggregateValue::Float(f))
            }
            (Some(FieldType::Float), SqlValue::Integer(n)) => {
                #[allow(clippy::cast_precision_loss)]
                let f = n as f64;
                Ok(AggregateValue::Float(f))
            }
            (Some(FieldType::Decimal), SqlValue::Blob(b)) => {
                let mantissa = decode_order_preserving_i128(&b)?;
                Ok(AggregateValue::Decimal(Decimal::new(
                    mantissa,
                    meta.target_decimal_scale,
                )?))
            }
            (Some(FieldType::Integer | FieldType::Duration), SqlValue::Blob(b)) => {
                let val = decode_order_preserving_i128(&b)?;
                Ok(AggregateValue::Integer(val))
            }
            (_, other) => Err(QueryError::CorruptedResult(format!(
                "unexpected rollup sum/avg SQL value {other:?}"
            ))),
        },
        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
            decode_scalar_to_aggregate(sql_val, meta.target_field_type, meta.target_decimal_scale)
        }
        RollupAgg::LookupList => {
            let SqlValue::Text(json_s) = sql_val else {
                return Err(QueryError::CorruptedResult(
                    "LookupList expected JSON text".to_owned(),
                ));
            };
            let arr: Vec<serde_json::Value> = serde_json::from_str(&json_s)?;
            let mut list = Vec::with_capacity(arr.len());
            for item in arr {
                list.push(json_elem_to_cell(
                    item,
                    meta.target_field_type,
                    meta.target_decimal_scale,
                )?);
            }
            Ok(AggregateValue::List(list))
        }
    }
}

fn decode_aggregate_sql_value(
    sql_val: SqlValue,
    meta: &CompiledAggregateMeta,
) -> Result<AggregateValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(AggregateValue::Null);
    }
    match &meta.func {
        AggregateFunc::CountRows
        | AggregateFunc::CountNonEmpty(_)
        | AggregateFunc::EmptyCount(_) => match sql_val {
            SqlValue::Integer(n) => Ok(AggregateValue::Count(u64::try_from(n).unwrap_or(0))),
            other => Err(QueryError::CorruptedResult(format!(
                "expected INTEGER count, got {other:?}"
            ))),
        },
        AggregateFunc::Sum(_) | AggregateFunc::Avg(_) => match (meta.field_type, sql_val) {
            (Some(FieldType::Float), SqlValue::Real(f)) => {
                if !f.is_finite() {
                    return Err(QueryError::CorruptedResult(
                        "non-finite float aggregate".to_owned(),
                    ));
                }
                Ok(AggregateValue::Float(f))
            }
            (Some(FieldType::Float), SqlValue::Integer(n)) => {
                #[allow(clippy::cast_precision_loss)]
                let f = n as f64;
                Ok(AggregateValue::Float(f))
            }
            (Some(FieldType::Decimal), SqlValue::Blob(b)) => {
                let m = decode_order_preserving_i128(&b)?;
                Ok(AggregateValue::Decimal(Decimal::new(
                    m,
                    meta.decimal_scale,
                )?))
            }
            (Some(FieldType::Integer | FieldType::Duration), SqlValue::Blob(b)) => {
                let v = decode_order_preserving_i128(&b)?;
                Ok(AggregateValue::Integer(v))
            }
            (_, other) => Err(QueryError::CorruptedResult(format!(
                "unexpected aggregate sum/avg value {other:?}"
            ))),
        },
        AggregateFunc::Min(_) | AggregateFunc::Max(_) => {
            decode_scalar_to_aggregate(sql_val, meta.field_type, meta.decimal_scale)
        }
        AggregateFunc::FilledPercent(_) => Err(QueryError::CorruptedResult(
            "FilledPercent handled separately".to_owned(),
        )),
    }
}

fn decode_scalar_to_aggregate(
    sql_val: SqlValue,
    field_type: Option<FieldType>,
    decimal_scale: u8,
) -> Result<AggregateValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(AggregateValue::Null);
    }
    match (field_type, sql_val) {
        (Some(FieldType::Decimal), SqlValue::Integer(scaled)) => Ok(AggregateValue::Decimal(
            Decimal::from_scaled_i64(scaled, decimal_scale)?,
        )),
        (Some(FieldType::Integer), SqlValue::Integer(n)) => {
            Ok(AggregateValue::Integer(i128::from(n)))
        }
        (Some(FieldType::DateTime), SqlValue::Integer(ms)) => Ok(AggregateValue::DateTime(ms)),
        (Some(FieldType::Duration), SqlValue::Integer(ms)) => Ok(AggregateValue::Duration(ms)),
        (Some(FieldType::Float), SqlValue::Real(f)) => {
            if !f.is_finite() {
                return Err(QueryError::CorruptedResult("non-finite float".to_owned()));
            }
            Ok(AggregateValue::Float(f))
        }
        (Some(FieldType::Date), SqlValue::Text(s)) => Ok(AggregateValue::Date(s.parse()?)),
        (Some(FieldType::Relation1ToN), SqlValue::Blob(b)) => {
            Ok(AggregateValue::Text(RecordId::from_slice(&b)?.to_string()))
        }
        (_, SqlValue::Text(s)) => Ok(AggregateValue::Text(s)),
        (_, SqlValue::Integer(n)) => Ok(AggregateValue::Integer(i128::from(n))),
        (_, SqlValue::Real(f)) if f.is_finite() => Ok(AggregateValue::Float(f)),
        (_, other) => Err(QueryError::CorruptedResult(format!(
            "cannot decode aggregate scalar {other:?}"
        ))),
    }
}

fn decode_sort_key_value(sql_val: SqlValue, kind: &SortKeyKind) -> Result<CellValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(CellValue::Null);
    }
    match kind {
        SortKeyKind::System(SystemColumn::Id) => match sql_val {
            SqlValue::Blob(b) => Ok(CellValue::Relation(RecordId::from_slice(&b)?)),
            other => Err(QueryError::CorruptedResult(format!(
                "non-blob _id sort key: {other:?}"
            ))),
        },
        SortKeyKind::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => match sql_val {
            SqlValue::Integer(ms) => Ok(CellValue::DateTime(ms)),
            other => Err(QueryError::CorruptedResult(format!(
                "non-integer timestamp sort key: {other:?}"
            ))),
        },
        SortKeyKind::Physical(col) => {
            Ok(decode_sql_value(sql_val, col.field_type, &col.type_config)?)
        }
        SortKeyKind::Rollup(meta) => decode_rollup_to_cell(sql_val, meta),
    }
}

fn decode_rollup_to_cell(
    sql_val: SqlValue,
    meta: &CompiledRollupMeta,
) -> Result<CellValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(CellValue::Null);
    }
    if matches!(
        meta.agg,
        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle
    ) && let Some(ft) = meta.target_field_type
    {
        let default_cfg = TypeConfig {
            decimal_scale: meta.target_decimal_scale,
            ..TypeConfig::default()
        };
        let cfg = meta.target_type_config.as_deref().unwrap_or(&default_cfg);
        return Ok(decode_sql_value(sql_val, ft, cfg)?);
    }
    let agg = decode_rollup_sql_value(sql_val, meta)?;
    Ok(match agg {
        AggregateValue::Null | AggregateValue::List(_) => CellValue::Null,
        AggregateValue::Count(c) => CellValue::Integer(i64::try_from(c).unwrap_or(i64::MAX)),
        AggregateValue::Integer(v) => match i64::try_from(v) {
            Ok(n) => CellValue::Integer(n),
            Err(_) => CellValue::Decimal(Decimal::new(v, 0)?),
        },
        AggregateValue::Decimal(d) => CellValue::Decimal(d),
        AggregateValue::Float(f) => CellValue::finite_float(f)?,
        AggregateValue::Date(d) => CellValue::Date(d),
        AggregateValue::DateTime(ms) => CellValue::DateTime(ms),
        AggregateValue::Duration(ms) => CellValue::Duration(ms),
        AggregateValue::Text(s) => CellValue::Text(s),
    })
}

fn decode_group_key_value(
    catalog: &CatalogSnapshot,
    table_id: TableId,
    sql_val: SqlValue,
    gk: &CompiledGroupKey,
) -> Result<CellValue, QueryError> {
    if matches!(sql_val, SqlValue::Null) {
        return Ok(CellValue::Null);
    }
    if gk.date_bucket.is_some() {
        return match sql_val {
            SqlValue::Text(s) => Ok(CellValue::Text(s)),
            other => Err(QueryError::CorruptedResult(format!(
                "expected TEXT date bucket, got {other:?}"
            ))),
        };
    }
    if let Some(ref rmeta) = gk.rollup_meta {
        return decode_rollup_to_cell(sql_val, rmeta);
    }
    match gk.column {
        ColumnRef::System(SystemColumn::Id) => match sql_val {
            SqlValue::Blob(b) => Ok(CellValue::Relation(RecordId::from_slice(&b)?)),
            other => Err(QueryError::CorruptedResult(format!(
                "expected BLOB _id group key, got {other:?}"
            ))),
        },
        ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => match sql_val {
            SqlValue::Integer(ms) => Ok(CellValue::DateTime(ms)),
            other => Err(QueryError::CorruptedResult(format!(
                "expected INTEGER timestamp group key, got {other:?}"
            ))),
        },
        ColumnRef::User(cid) => {
            let col = catalog
                .columns
                .iter()
                .find(|c| c.table_id == table_id && c.id == cid)
                .ok_or(QueryError::ColumnNotFound {
                    table_id,
                    column_id: cid,
                })?;
            Ok(decode_sql_value(sql_val, col.field_type, &col.type_config)?)
        }
    }
}

fn json_elem_to_cell(
    val: serde_json::Value,
    field_type: Option<FieldType>,
    decimal_scale: u8,
) -> Result<CellValue, QueryError> {
    if val.is_null() {
        return Ok(CellValue::Null);
    }
    match (field_type, val) {
        (Some(FieldType::Text), serde_json::Value::String(s)) => Ok(CellValue::Text(s)),
        (Some(FieldType::SingleSelect), serde_json::Value::String(s)) => {
            Ok(CellValue::SingleSelect(s))
        }
        (Some(FieldType::MultiSelect), serde_json::Value::String(s)) => {
            let ids: Vec<String> = serde_json::from_str(&s)?;
            Ok(CellValue::MultiSelect(ids))
        }
        (Some(FieldType::Attachment), serde_json::Value::String(s)) => {
            let hexes: Vec<String> = serde_json::from_str(&s)?;
            let mut hashes = Vec::with_capacity(hexes.len());
            for h in hexes {
                hashes.push(h.parse::<BlobHash>()?);
            }
            Ok(CellValue::Attachments(hashes))
        }
        (Some(FieldType::Json), serde_json::Value::String(s)) => {
            let parsed: serde_json::Value = serde_json::from_str(&s)?;
            Ok(CellValue::Json(parsed))
        }
        (Some(FieldType::Relation1ToN), serde_json::Value::String(hex)) => {
            let rid = decode_hex_record_id(&hex)?;
            Ok(CellValue::Relation(rid))
        }
        (Some(FieldType::Date), serde_json::Value::String(s)) => Ok(CellValue::Date(s.parse()?)),
        (Some(FieldType::Integer), serde_json::Value::Number(n)) => n
            .as_i64()
            .map(CellValue::Integer)
            .ok_or_else(|| QueryError::CorruptedResult("invalid integer in lookup list".into())),
        (Some(FieldType::Decimal), serde_json::Value::Number(n)) => {
            let scaled = n.as_i64().ok_or_else(|| {
                QueryError::CorruptedResult("invalid decimal in lookup list".into())
            })?;
            Ok(CellValue::Decimal(Decimal::from_scaled_i64(
                scaled,
                decimal_scale,
            )?))
        }
        (Some(FieldType::Float), serde_json::Value::Number(n)) => {
            let f = n.as_f64().ok_or_else(|| {
                QueryError::CorruptedResult("invalid float in lookup list".into())
            })?;
            Ok(CellValue::finite_float(f)?)
        }
        (Some(FieldType::Boolean), serde_json::Value::Number(n)) => {
            Ok(CellValue::Boolean(n.as_i64().unwrap_or(0) != 0))
        }
        (Some(FieldType::DateTime), serde_json::Value::Number(n)) => n
            .as_i64()
            .map(CellValue::DateTime)
            .ok_or_else(|| QueryError::CorruptedResult("invalid datetime in lookup list".into())),
        (Some(FieldType::Duration), serde_json::Value::Number(n)) => n
            .as_i64()
            .map(CellValue::Duration)
            .ok_or_else(|| QueryError::CorruptedResult("invalid duration in lookup list".into())),
        (_, other) => Ok(CellValue::Json(other)),
    }
}

fn load_issues_for_records(
    conn: &Connection,
    table_id: TableId,
    record_ids: &[RecordId],
) -> Result<HashMap<RecordId, Vec<CellIssue>>, QueryError> {
    if record_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders: Vec<String> = (2..=(record_ids.len() + 1))
        .map(|i| format!("?{i}"))
        .collect();
    let sql = format!(
        "SELECT issue_id, table_id, record_id, column_id, raw_value_json,
                issue_kind, severity, details_json, created_at
         FROM _skra_cell_issues
         WHERE table_id = ?1 AND record_id IN ({})
         ORDER BY created_at ASC",
        placeholders.join(", ")
    );
    let mut sql_params: Vec<SqlValue> = Vec::with_capacity(record_ids.len() + 1);
    sql_params.push(SqlValue::Blob(table_id.as_bytes().to_vec()));
    for rid in record_ids {
        sql_params.push(SqlValue::Blob(rid.as_bytes().to_vec()));
    }

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(sql_params.iter()))?;
    let mut map: HashMap<RecordId, Vec<CellIssue>> = HashMap::new();
    while let Some(r) = rows.next()? {
        let id_b: Vec<u8> = r.get(0)?;
        let tbl_b: Vec<u8> = r.get(1)?;
        let rec_b: Vec<u8> = r.get(2)?;
        let col_b: Vec<u8> = r.get(3)?;
        let kind_s: String = r.get(5)?;
        let sev_s: String = r.get(6)?;
        let rid = RecordId::from_slice(&rec_b)?;
        let issue = CellIssue {
            id: IssueId::from_slice(&id_b)?,
            table_id: TableId::from_slice(&tbl_b)?,
            record_id: rid,
            column_id: ColumnId::from_slice(&col_b)?,
            raw_value_json: r.get(4)?,
            issue_kind: IssueKind::from_tag(&kind_s).ok_or_else(|| {
                QueryError::CorruptedResult(format!("unknown issue_kind `{kind_s}`"))
            })?,
            severity: IssueSeverity::from_tag(&sev_s).ok_or_else(|| {
                QueryError::CorruptedResult(format!("unknown severity `{sev_s}`"))
            })?,
            details_json: r.get(7)?,
            created_at: r.get(8)?,
        };
        map.entry(rid).or_default().push(issue);
    }
    Ok(map)
}

fn decode_hex_record_id(hex: &str) -> Result<RecordId, QueryError> {
    if hex.len() != 32 || !hex.is_ascii() {
        return Err(QueryError::CorruptedResult(format!(
            "expected 32-char hex RecordId, got `{hex}`"
        )));
    }
    let bytes = hex.as_bytes();
    let mut out = [0u8; 16];
    for (idx, chunk) in bytes.chunks_exact(2).enumerate() {
        let hi = hex_nibble(chunk[0]).ok_or_else(|| {
            QueryError::CorruptedResult(format!("invalid hex byte in RecordId `{hex}`"))
        })?;
        let lo = hex_nibble(chunk[1]).ok_or_else(|| {
            QueryError::CorruptedResult(format!("invalid hex byte in RecordId `{hex}`"))
        })?;
        out[idx] = (hi << 4) | lo;
    }
    Ok(RecordId::from_bytes(out))
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
