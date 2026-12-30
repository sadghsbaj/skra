//! Query execution engine: pooled pre-registered readers, schema-versioned catalog cache,
//! cooperative cancellation & timeout via `sqlite3_progress_handler`, WAL snapshot isolation,
//! paginated record/rollup decoding, grouped aggregations, and global FTS5 search.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use skra_model::{
    AggregateFunc, AggregateSpec, AggregateValue, CatalogSnapshot, CellIssue, CellValue, ColumnId,
    CountMode, FindFormRequest, MAX_PAGE_SIZE, OpaqueCursor, PageDirection, PaginationSpec,
    QueryContext, QuerySpec, Record, RecordId, SchemaVersion, SortClause, TableId,
};
use skra_storage::codec::{decode_sql_value, load_catalog, open_readonly_validated};
use skra_storage::{CATALOG_SCHEMA_VERSION, Database, StorageError};

use crate::compiler::{compile_aggregate_query, compile_boundary_probe, compile_page_query};
use crate::cursor::{compute_sort_fingerprint, encode_cursor_with_fingerprint};
use crate::error::QueryError;
use crate::executor_helpers::{
    compute_filled_percent, decode_aggregate_sql_value, decode_group_key_value,
    decode_rollup_sql_value, decode_sort_key_value, filter_uses_fts, load_issues_for_records,
    map_interrupt_error,
};
use crate::fts_query::encode_fts_match;
use crate::parser::compile_find_form;
use crate::sqlite_ext::register_query_extensions;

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
    SharedDatabase(Arc<Database>),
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
    fn install(conn: &'a mut Connection, opts: &QueryOptions) -> Result<Self, QueryError> {
        let deadline = if opts.timeout_ms > 0 {
            Instant::now().checked_add(Duration::from_millis(opts.timeout_ms))
        } else {
            None
        };
        let token = opts.cancel_token.clone();
        if deadline.is_some() || token.is_some() {
            conn.progress_handler(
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
            )?;
        }
        Ok(Self { conn })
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

fn read_schema_version_cached(conn: &Connection) -> Result<SchemaVersion, QueryError> {
    let mut stmt =
        conn.prepare_cached("SELECT value FROM _skra_meta WHERE key = 'schema_version'")?;
    let raw: String = stmt.query_row([], |r| r.get(0)).map_err(|err| match err {
        rusqlite::Error::QueryReturnedNoRows => QueryError::Storage(
            StorageError::CorruptedCatalog("missing _skra_meta key `schema_version`".to_owned()),
        ),
        other => QueryError::Sqlite(other),
    })?;
    let ver: u32 = raw.parse().map_err(|_| {
        QueryError::Storage(StorageError::CorruptedCatalog(format!(
            "invalid schema_version `{raw}`"
        )))
    })?;
    Ok(SchemaVersion(ver))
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

    /// Creates a `'static` [`QueryEngine`] sharing an [`Arc<Database>`] handle (used by FFI
    /// sessions so reader pooling and catalog caching persist across calls without duplicating
    /// database handles).
    #[must_use]
    pub const fn from_arc(db: Arc<Database>) -> QueryEngine<'static> {
        QueryEngine {
            source: ReaderSource::SharedDatabase(db),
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
                ReaderSource::SharedDatabase(db) => db.open_reader()?,
                ReaderSource::ReadOnlyDir(dir) => open_readonly_validated(dir)?.0,
            };
            register_query_extensions(&c)?;
            c
        };

        let result = {
            let progress = ProgressGuard::install(&mut conn, opts)?;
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
        let current_ver = read_schema_version_cached(conn)?;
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

            let mut fetched: Vec<(Record, BTreeMap<ColumnId, AggregateValue>, Vec<CellValue>)> =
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

                fetched.push((
                    Record {
                        id: record_id,
                        table_id: spec.table_id,
                        created_at,
                        updated_at,
                        deleted_at,
                        values,
                    },
                    rollups,
                    sort_values,
                ));
            }
            drop(sql_rows);
            drop(stmt);

            // Truncate lookahead row BEFORE encoding row cursors.
            let limit_usize = usize::from(compiled.effective_limit);
            let has_extra = fetched.len() > limit_usize;
            if has_extra {
                fetched.truncate(limit_usize);
            }
            if compiled.reverse_rows {
                fetched.reverse();
            }

            let first_boundary = fetched.first().map(|(rec, _, sv)| (sv.clone(), rec.id));
            let last_boundary = fetched.last().map(|(rec, _, sv)| (sv.clone(), rec.id));

            // Compute sort fingerprint ONCE per page outside the row cursor loop.
            let sort_fingerprint = compute_sort_fingerprint(&compiled.user_sort)?;
            let mut rows: Vec<QueryRow> = Vec::with_capacity(fetched.len());
            for (record, rollups, sort_values) in fetched {
                let cursor = encode_cursor_with_fingerprint(
                    spec.table_id,
                    catalog.schema_version,
                    sort_fingerprint,
                    sort_values,
                    record.id,
                )?;
                rows.push(QueryRow {
                    record,
                    rollups,
                    issues: Vec::new(),
                    cursor,
                });
            }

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
                    let mut prows = pstmt.query(rusqlite::params_from_iter(probe_params.iter()))?;
                    prows.next()?.is_some()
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
                    let mut prows = pstmt.query(rusqlite::params_from_iter(probe_params.iter()))?;
                    prows.next()?.is_some()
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

            let mut stmt = conn.prepare_cached(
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
