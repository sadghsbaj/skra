//! Pure, side-effect-free, 100% bound-parameterized SQL compiler for `skra-query`.
//!
//! Compiles [`QuerySpec`] (with keyset pagination, all 16 field types, relations, cell issues,
//! FTS5, and 2-mode Rollups) and [`AggregateSpec`] (with `DateBucket` grouping and exact `i128`
//! decimal aggregates) against a [`CatalogSnapshot`] and [`QueryContext`].

mod aggregate;
mod decimal;
mod filter;
mod keyset;
mod relation;
mod rollup;

pub use aggregate::compile_aggregate_query;

use core::fmt::Write as _;
use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use skra_model::{
    AggregateFunc, CatalogSnapshot, CellValue, CmpOp, ColumnDef, ColumnId, ColumnRef, CountMode,
    DateBucket, FieldType, IsoDate, NullsOrder, PageDirection, PaginationSpec, QueryContext,
    QuerySpec, RecordId, RelationDef, RelationId, RelativeDateSpec, RollupAgg, SortClause,
    SortDirection, SystemColumn, TableDef, TableId, TypeConfig,
};
use skra_storage::codec::quote_ident;

use crate::cursor::decode_cursor;
use crate::error::QueryError;
use crate::sqlite_ext::SKRA_NOCASE_COLLATION;
use filter::compile_filter_expr;
use keyset::{compile_keyset_predicate, sort_key_sql_expr, validate_sort_column};
use rollup::{
    collect_rollup_refs_in_filter, compile_rollup_correlated_subquery, compile_rollup_preagg_cte,
};

/// Hard compile-time bounds protecting latency and mobile battery (ADR-0004).
pub const MAX_FILTER_DEPTH: usize = 16;
/// Maximum number of AST nodes allowed in a single [`FilterExpr`].
pub const MAX_FILTER_NODES: usize = 256;
/// Maximum number of literals inside any `IN` / `HasAny` / `HasAll` list.
pub const MAX_IN_LIST_LEN: usize = 500;
/// Maximum number of sort keys in [`QuerySpec::sort`].
pub const MAX_SORT_CLAUSES: usize = 8;
/// Maximum number of `GROUP BY` columns in [`AggregateSpec::group_by`].
pub const MAX_GROUP_BY_COLS: usize = 4;
/// Maximum number of aggregate metrics in [`AggregateSpec::aggregates`].
pub const MAX_AGGREGATES: usize = 16;
/// Maximum nesting depth of `RelationMatches` subqueries.
pub const MAX_RELATION_DEPTH: usize = 3;
/// Maximum number of rollup columns evaluated in a single query.
pub const MAX_ROLLUPS_PER_QUERY: usize = 16;
/// Maximum items returned by `RollupAgg::LookupList`.
pub const MAX_ROLLUP_LOOKUP_LIST: usize = 50;
/// Hard ceiling on bound SQLite parameters per compiled statement.
pub const MAX_SQL_PARAMS: usize = 900;

/// Metadata describing how to decode a projected rollup column from SQLite.
#[derive(Clone, Debug)]
pub(crate) struct CompiledRollupMeta {
    pub column_id: ColumnId,
    pub agg: RollupAgg,
    pub target_field_type: Option<FieldType>,
    pub target_decimal_scale: u8,
    pub target_type_config: Option<Box<TypeConfig>>,
}

/// Output of compiling a [`QuerySpec`] into executable parameterized SQL.
#[derive(Clone, Debug)]
pub struct CompiledPageQuery {
    /// Main paginated `SELECT` SQL string.
    pub sql: String,
    /// Bound SQLite parameters for `sql`.
    pub params: Vec<SqlValue>,
    /// Optional separate count query (`Exact` or `ExactCapped`).
    pub count_query: Option<(String, Vec<SqlValue>)>,
    /// Physical columns projected in order after `_id, _created_at, _updated_at, _deleted_at`.
    pub(crate) physical_cols: Vec<ColumnDef>,
    /// Rollup columns projected in order after `physical_cols`.
    pub(crate) rollup_cols: Vec<CompiledRollupMeta>,
    /// Canonical user sort clauses (without implicit `_id` tie-breaker) for cursor encoding.
    pub(crate) user_sort: Vec<SortClause>,
    /// Expressions / column refs corresponding to `user_sort` (appended after rollups in SELECT).
    pub(crate) sort_select_types: Vec<SortKeyKind>,
    /// Effective clamped page limit.
    pub(crate) effective_limit: u16,
    /// Whether rows must be reversed after fetching (`PageDirection::Backward`).
    pub(crate) reverse_rows: bool,
    /// Optional cap for `CountMode::ExactCapped`.
    pub(crate) count_cap: Option<u64>,
}

/// Type descriptor for decoding sort-key values projected for cursor generation.
#[derive(Clone, Debug)]
pub(crate) enum SortKeyKind {
    System(SystemColumn),
    Physical(Box<ColumnDef>),
    Rollup(CompiledRollupMeta),
}

/// Output of compiling an [`AggregateSpec`] into executable parameterized SQL.
#[derive(Clone, Debug)]
pub struct CompiledAggregateQuery {
    /// Executable `SELECT ... GROUP BY ...` SQL string.
    pub sql: String,
    /// Bound SQLite parameters.
    pub params: Vec<SqlValue>,
    /// Group key metadata for decoding group cells.
    pub(crate) group_keys: Vec<CompiledGroupKey>,
    /// Aggregate metadata for decoding aggregate cells.
    pub(crate) aggregates: Vec<CompiledAggregateMeta>,
}

#[derive(Clone, Debug)]
pub(crate) struct CompiledGroupKey {
    pub column: ColumnRef,
    pub date_bucket: Option<DateBucket>,
    pub rollup_meta: Option<CompiledRollupMeta>,
}

#[derive(Clone, Debug)]
pub(crate) struct CompiledAggregateMeta {
    pub alias: String,
    pub func: AggregateFunc,
    pub field_type: Option<FieldType>,
    pub decimal_scale: u8,
}

/// Pure SQL compiler state tracking bound parameters, aliases, and AST budgets.
pub(super) struct CompileState<'a> {
    pub(super) catalog: &'a CatalogSnapshot,
    pub(super) ctx: &'a QueryContext,
    pub(super) params: Vec<SqlValue>,
    pub(super) alias_counter: usize,
    pub(super) filter_nodes: usize,
}

impl<'a> CompileState<'a> {
    pub(super) fn new(catalog: &'a CatalogSnapshot, ctx: &'a QueryContext) -> Self {
        Self {
            catalog,
            ctx,
            params: Vec::new(),
            alias_counter: 0,
            filter_nodes: 0,
        }
    }

    pub(super) fn bind(&mut self, val: SqlValue) -> Result<String, QueryError> {
        if self.params.len() >= MAX_SQL_PARAMS {
            return Err(QueryError::LimitExceeded {
                limit: "sql_params",
                max: MAX_SQL_PARAMS,
            });
        }
        self.params.push(val);
        Ok(format!("?{}", self.params.len()))
    }

    pub(super) fn next_alias(&mut self, prefix: &str) -> String {
        let id = self.alias_counter;
        self.alias_counter = self.alias_counter.saturating_add(1);
        format!("{prefix}{id}")
    }

    fn count_node(&mut self) -> Result<(), QueryError> {
        self.filter_nodes = self.filter_nodes.saturating_add(1);
        if self.filter_nodes > MAX_FILTER_NODES {
            return Err(QueryError::LimitExceeded {
                limit: "filter_nodes",
                max: MAX_FILTER_NODES,
            });
        }
        Ok(())
    }

    pub(super) fn active_table(&self, table_id: TableId) -> Result<&'a TableDef, QueryError> {
        self.catalog
            .tables
            .iter()
            .find(|t| t.id == table_id && t.archived_at.is_none())
            .ok_or(QueryError::TableNotFound(table_id))
    }

    pub(super) fn active_column(
        &self,
        table_id: TableId,
        column_id: ColumnId,
    ) -> Result<&'a ColumnDef, QueryError> {
        self.catalog
            .columns
            .iter()
            .find(|c| c.table_id == table_id && c.id == column_id && c.archived_at.is_none())
            .ok_or(QueryError::ColumnNotFound {
                table_id,
                column_id,
            })
    }

    pub(super) fn active_relation(
        &self,
        relation_id: RelationId,
    ) -> Result<&'a RelationDef, QueryError> {
        self.catalog
            .relations
            .iter()
            .find(|r| r.id == relation_id && r.archived_at.is_none())
            .ok_or(QueryError::RelationNotFound(relation_id))
    }
}

/// Validates that a physical catalog identifier conforms strictly to `^[tcr]_[0-9a-f]{32}$`.
pub(crate) fn validate_physical_ident(ident: &str) -> Result<String, QueryError> {
    let bytes = ident.as_bytes();
    let valid_prefix =
        ident.starts_with("t_") || ident.starts_with("c_") || ident.starts_with("r_");
    if valid_prefix && bytes.len() == 34 && bytes[2..].iter().all(u8::is_ascii_hexdigit) {
        Ok(quote_ident(ident))
    } else {
        Err(QueryError::CorruptedResult(format!(
            "invalid physical identifier `{ident}`"
        )))
    }
}

/// Validates strict `JSONPath` syntax (`^\$(\.[A-Za-z_][A-Za-z0-9_]*|\[\d+\])*$`).
pub(crate) fn validate_json_path(path: &str) -> Result<(), QueryError> {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes[0] != b'$' {
        return Err(QueryError::InvalidJsonPath {
            path: path.to_owned(),
        });
    }
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
                if i >= bytes.len() || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
                    return Err(QueryError::InvalidJsonPath {
                        path: path.to_owned(),
                    });
                }
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            b'[' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i == start || i >= bytes.len() || bytes[i] != b']' {
                    return Err(QueryError::InvalidJsonPath {
                        path: path.to_owned(),
                    });
                }
                i += 1;
            }
            _ => {
                return Err(QueryError::InvalidJsonPath {
                    path: path.to_owned(),
                });
            }
        }
    }
    Ok(())
}

/// Resolves a [`RelativeDateSpec`] into an inclusive `(start, end)` calendar date pair
/// strictly from [`QueryContext`] (never calling SQLite's `date('now')`).
///
/// # Errors
/// Returns [`QueryError::Model`] if date arithmetic overflows calendar bounds (`1..=9999`),
/// or [`QueryError::IncompatiblePredicate`] if `DateRange` has `start > end`.
pub fn resolve_date_range(
    spec: RelativeDateSpec,
    ctx: &QueryContext,
) -> Result<(IsoDate, IsoDate), QueryError> {
    let today = ctx.local_today;
    let pair = match spec {
        RelativeDateSpec::Today => (today, today),
        RelativeDateSpec::Yesterday => {
            let d = today.add_days(-1)?;
            (d, d)
        }
        RelativeDateSpec::Tomorrow => {
            let d = today.add_days(1)?;
            (d, d)
        }
        RelativeDateSpec::ThisWeek => {
            let start = today.start_of_week(ctx.week_start)?;
            (start, start.add_days(6)?)
        }
        RelativeDateSpec::NextWeek => {
            let start = today.start_of_week(ctx.week_start)?.add_days(7)?;
            (start, start.add_days(6)?)
        }
        RelativeDateSpec::LastWeek => {
            let start = today.start_of_week(ctx.week_start)?.add_days(-7)?;
            (start, start.add_days(6)?)
        }
        RelativeDateSpec::ThisMonth => (today.start_of_month(), today.end_of_month()),
        RelativeDateSpec::NextMonth => {
            let m = today.start_of_month().add_months(1)?;
            (m, m.end_of_month())
        }
        RelativeDateSpec::LastMonth => {
            let m = today.start_of_month().add_months(-1)?;
            (m, m.end_of_month())
        }
        RelativeDateSpec::ThisYear => (today.start_of_year(), today.end_of_year()),
        RelativeDateSpec::NextYear => {
            let y = IsoDate::new(today.year().saturating_add(1), 1, 1)?;
            (y, y.end_of_year())
        }
        RelativeDateSpec::LastYear => {
            let y = IsoDate::new(today.year().saturating_sub(1), 1, 1)?;
            (y, y.end_of_year())
        }
        RelativeDateSpec::NextDays { days } => {
            let delta = i32::try_from(days).unwrap_or(i32::MAX);
            (today, today.add_days(delta)?)
        }
        RelativeDateSpec::LastDays { days } => {
            let delta = i32::try_from(days).unwrap_or(i32::MAX);
            (today.add_days(-delta)?, today)
        }
        RelativeDateSpec::ExactDate { date } => (date, date),
        RelativeDateSpec::DateRange { start, end } => {
            if start > end {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!("date range start {start} exceeds end {end}"),
                });
            }
            (start, end)
        }
    };
    Ok(pair)
}

/// Compiles a [`QuerySpec`] into a parameterized [`CompiledPageQuery`] with keyset pagination
/// and 2-mode Rollup evaluation.
///
/// # Errors
/// Returns [`QueryError`] on unknown tables/columns/relations, invalid cursors, incompatible
/// predicates, or exceeded query limits.
pub fn compile_page_query(
    catalog: &CatalogSnapshot,
    spec: &QuerySpec,
    ctx: &QueryContext,
) -> Result<CompiledPageQuery, QueryError> {
    compile_page_query_inner(catalog, spec, ctx, None)
}

/// Compiles a lightweight `LIMIT 1` boundary-existence probe for `has_prev`/`has_next` directly
/// from already-decoded sort values and `record_id`, avoiding cursor Base64 re-encoding and
/// `MAX_CURSOR_BYTES` limits on very large sort keys.
///
/// # Errors
/// Returns [`QueryError`] if compilation fails.
pub(crate) fn compile_boundary_probe(
    catalog: &CatalogSnapshot,
    spec: &QuerySpec,
    ctx: &QueryContext,
    direction: PageDirection,
    boundary_sort_vals: &[CellValue],
    boundary_record_id: RecordId,
) -> Result<(String, Vec<SqlValue>), QueryError> {
    let probe_spec = QuerySpec {
        table_id: spec.table_id,
        columns: Some(Vec::new()),
        filter: spec.filter.clone(),
        sort: spec.sort.clone(),
        pagination: PaginationSpec {
            limit: 1,
            cursor: None,
            direction,
        },
        count_mode: CountMode::None,
        include_deleted: spec.include_deleted,
        include_cell_issues: false,
    };
    let compiled = compile_page_query_inner(
        catalog,
        &probe_spec,
        ctx,
        Some((boundary_sort_vals, boundary_record_id)),
    )?;
    Ok((compiled.sql, compiled.params))
}

#[allow(clippy::too_many_lines)]
fn compile_page_query_inner(
    catalog: &CatalogSnapshot,
    spec: &QuerySpec,
    ctx: &QueryContext,
    direct_cursor: Option<(&[CellValue], RecordId)>,
) -> Result<CompiledPageQuery, QueryError> {
    if spec.sort.len() > MAX_SORT_CLAUSES {
        return Err(QueryError::LimitExceeded {
            limit: "sort_clauses",
            max: MAX_SORT_CLAUSES,
        });
    }

    let mut st = CompileState::new(catalog, ctx);
    let table = st.active_table(spec.table_id)?;
    let table_q = validate_physical_ident(&table.physical_name)?;

    // Determine projected columns (physical + rollup).
    let active_cols: Vec<&ColumnDef> = catalog
        .columns
        .iter()
        .filter(|c| c.table_id == table.id && c.archived_at.is_none())
        .collect();

    let requested_cols: Vec<&ColumnDef> = match &spec.columns {
        None => active_cols
            .iter()
            .copied()
            .filter(|c| c.field_type.has_physical_column())
            .collect(),
        Some(ids) => {
            let mut out = Vec::with_capacity(ids.len());
            let mut seen = HashSet::new();
            for cid in ids {
                if seen.insert(*cid) {
                    let col = st.active_column(table.id, *cid)?;
                    if col.field_type.has_physical_column() {
                        out.push(col);
                    }
                }
            }
            out
        }
    };

    let mut physical_cols: Vec<ColumnDef> = Vec::new();
    let mut projected_rollups: Vec<ColumnId> = Vec::new();
    for col in requested_cols {
        if col.field_type == FieldType::Rollup {
            projected_rollups.push(col.id);
        } else {
            physical_cols.push(col.clone());
        }
    }

    // Deduplicate sort clauses while preserving order; validate sort columns.
    let mut user_sort: Vec<SortClause> = Vec::new();
    let mut seen_sort_cols: HashSet<ColumnRef> = HashSet::new();
    for clause in &spec.sort {
        if !seen_sort_cols.insert(clause.column) {
            continue;
        }
        validate_sort_column(&st, table.id, clause)?;
        user_sort.push(clause.clone());
    }

    // Collect rollup columns referenced in WHERE or ORDER BY -> Mode B (pre-aggregated CTEs).
    let mut preagg_rollup_ids: Vec<ColumnId> = Vec::new();
    let mut preagg_set: HashSet<ColumnId> = HashSet::new();
    if let Some(filter) = &spec.filter {
        let mut visited = 0usize;
        collect_rollup_refs_in_filter(
            &st,
            table.id,
            filter,
            &mut preagg_rollup_ids,
            &mut preagg_set,
            0,
            &mut visited,
        )?;
    }
    for s in &user_sort {
        if let ColumnRef::User(cid) = s.column
            && let Ok(col) = st.active_column(table.id, cid)
            && col.field_type == FieldType::Rollup
            && preagg_set.insert(cid)
        {
            preagg_rollup_ids.push(cid);
        }
    }

    let mut total_rollups: HashSet<ColumnId> = preagg_set.clone();
    for cid in &projected_rollups {
        total_rollups.insert(*cid);
    }
    if total_rollups.len() > MAX_ROLLUPS_PER_QUERY {
        return Err(QueryError::LimitExceeded {
            limit: "rollups_per_query",
            max: MAX_ROLLUPS_PER_QUERY,
        });
    }

    // Build pre-aggregated rollup CTEs (Mode B).
    let mut cte_defs: Vec<String> = Vec::new();
    let mut preagg_exprs: HashMap<ColumnId, String> = HashMap::new();
    let mut preagg_metas: HashMap<ColumnId, CompiledRollupMeta> = HashMap::new();
    let mut preagg_joins: Vec<String> = Vec::new();

    for (idx, &cid) in preagg_rollup_ids.iter().enumerate() {
        let col = st.active_column(table.id, cid)?;
        let preagg = compile_rollup_preagg_cte(&mut st, table.id, col, idx)?;
        if let Some(cte_def) = preagg.cte_def {
            cte_defs.push(cte_def);
        }
        preagg_joins.push(preagg.join_sql);
        preagg_exprs.insert(cid, preagg.expr_sql);
        preagg_metas.insert(cid, preagg.meta);
    }

    // Build WHERE conditions (soft-delete + user filter).
    let mut where_parts: Vec<String> = Vec::new();
    if !spec.include_deleted {
        where_parts.push("t._deleted_at IS NULL".to_owned());
    }
    if let Some(filter) = &spec.filter {
        let compiled_filter =
            compile_filter_expr(&mut st, table.id, "t", filter, &preagg_exprs, 0, 0)?;
        where_parts.push(format!("({compiled_filter})"));
    }

    // Optional count query shares exact base CTEs + WHERE (before keyset cursor predicate!).
    let (count_query, count_cap) = match spec.count_mode {
        CountMode::None => (None, None),
        CountMode::Exact => {
            let mut count_sql = String::new();
            if !cte_defs.is_empty() {
                let _ = write!(count_sql, "WITH {} ", cte_defs.join(", "));
            }
            let _ = write!(
                count_sql,
                "SELECT COUNT(*) FROM {table_q} AS t {}",
                preagg_joins.join(" ")
            );
            if !where_parts.is_empty() {
                let _ = write!(count_sql, " WHERE {}", where_parts.join(" AND "));
            }
            (Some((count_sql, st.params.clone())), None)
        }
        CountMode::ExactCapped { max } => {
            let cap_plus_one = i64::try_from(max.saturating_add(1)).unwrap_or(i64::MAX);
            let mut count_params = st.params.clone();
            let cap_idx = count_params.len() + 1;
            count_params.push(SqlValue::Integer(cap_plus_one));
            let mut count_sql = String::new();
            if !cte_defs.is_empty() {
                let _ = write!(count_sql, "WITH {} ", cte_defs.join(", "));
            }
            let _ = write!(
                count_sql,
                "SELECT COUNT(*) FROM (SELECT 1 FROM {table_q} AS t {}",
                preagg_joins.join(" ")
            );
            if !where_parts.is_empty() {
                let _ = write!(count_sql, " WHERE {}", where_parts.join(" AND "));
            }
            let _ = write!(count_sql, " LIMIT ?{cap_idx})");
            (Some((count_sql, count_params)), Some(max))
        }
    };

    // Build effective sort keys (appending implicit `_id` tie-breaker matching uniform
    // user_sort direction so SQLite can use row-value tuple B-tree seeks for DESC too).
    let has_explicit_id = user_sort
        .iter()
        .any(|s| s.column == ColumnRef::System(SystemColumn::Id));
    let mut effective_sort = user_sort.clone();
    if !has_explicit_id {
        let tie_dir = match user_sort.first() {
            Some(first) if user_sort.iter().all(|s| s.direction == first.direction) => {
                first.direction
            }
            _ => SortDirection::Asc,
        };
        effective_sort.push(SortClause {
            column: ColumnRef::System(SystemColumn::Id),
            direction: tie_dir,
            nulls: NullsOrder::First,
            case_insensitive: false,
        });
    }

    let reverse_rows = spec.pagination.direction == PageDirection::Backward;
    let exec_sort: Vec<SortClause> = if reverse_rows {
        effective_sort
            .iter()
            .map(|s| SortClause {
                column: s.column,
                direction: s.direction.invert(),
                nulls: s.nulls.invert(),
                case_insensitive: s.case_insensitive,
            })
            .collect()
    } else {
        effective_sort.clone()
    };

    // Decode & apply keyset cursor predicate if provided (or use direct boundary values).
    if let Some((sort_vals, record_id)) = direct_cursor {
        let mut cursor_vals: Vec<CellValue> = sort_vals.to_vec();
        if !has_explicit_id {
            cursor_vals.push(CellValue::Relation(record_id));
        }
        let keyset_sql = compile_keyset_predicate(
            &mut st,
            table.id,
            "t",
            &exec_sort,
            &cursor_vals,
            &preagg_exprs,
        )?;
        where_parts.push(format!("({keyset_sql})"));

        // Boundary existence probe: emit `SELECT 1 ... WHERE <where_and_keyset> LIMIT 1`
        // with NO `ORDER BY` so SQLite short-circuits on the first matching row in O(1).
        let mut probe_sql = String::new();
        if !cte_defs.is_empty() {
            let _ = write!(probe_sql, "WITH {} ", cte_defs.join(", "));
        }
        let _ = write!(probe_sql, "SELECT 1 FROM {table_q} AS t");
        if !preagg_joins.is_empty() {
            let _ = write!(probe_sql, " {}", preagg_joins.join(" "));
        }
        if !where_parts.is_empty() {
            let _ = write!(probe_sql, " WHERE {}", where_parts.join(" AND "));
        }
        probe_sql.push_str(" LIMIT 1");
        return Ok(CompiledPageQuery {
            sql: probe_sql,
            params: st.params,
            count_query: None,
            physical_cols: Vec::new(),
            rollup_cols: Vec::new(),
            user_sort,
            sort_select_types: Vec::new(),
            effective_limit: 1,
            reverse_rows,
            count_cap: None,
        });
    } else if let Some(cursor) = &spec.pagination.cursor {
        let decoded = decode_cursor(cursor, table.id, catalog.schema_version, &user_sort)?;
        let mut cursor_vals: Vec<CellValue> = decoded.sort_values;
        if !has_explicit_id {
            cursor_vals.push(CellValue::Relation(decoded.record_id));
        }
        let keyset_sql = compile_keyset_predicate(
            &mut st,
            table.id,
            "t",
            &exec_sort,
            &cursor_vals,
            &preagg_exprs,
        )?;
        where_parts.push(format!("({keyset_sql})"));
    }

    // Build ORDER BY clause.
    let mut order_terms = Vec::with_capacity(exec_sort.len());
    for s in &exec_sort {
        let expr = sort_key_sql_expr(&st, table.id, "t", s.column, &preagg_exprs)?;
        let coll = if s.case_insensitive {
            format!(" COLLATE {SKRA_NOCASE_COLLATION}")
        } else {
            String::new()
        };
        let dir = match s.direction {
            SortDirection::Asc => "ASC",
            SortDirection::Desc => "DESC",
        };
        let nulls = match s.nulls {
            NullsOrder::First => "NULLS FIRST",
            NullsOrder::Last => "NULLS LAST",
        };
        if s.column == ColumnRef::System(SystemColumn::Id) {
            order_terms.push(format!("{expr} {dir}"));
        } else {
            order_terms.push(format!("{expr}{coll} {dir} {nulls}"));
        }
    }

    // Prepare SELECT projections for physical columns, rollups, and user sort values (for cursors).
    let effective_limit = spec.pagination.effective_limit();
    let fetch_limit_param = st.bind(SqlValue::Integer(i64::from(effective_limit) + 1))?;

    // Check if any projected rollups are Mode A (not already in preagg CTEs).
    let has_late_rollups = projected_rollups
        .iter()
        .any(|cid| !preagg_exprs.contains_key(cid));

    let mut rollup_cols: Vec<CompiledRollupMeta> = Vec::with_capacity(projected_rollups.len());
    let mut sort_select_types: Vec<SortKeyKind> = Vec::with_capacity(user_sort.len());
    for s in &user_sort {
        match s.column {
            ColumnRef::System(sys) => sort_select_types.push(SortKeyKind::System(sys)),
            ColumnRef::User(cid) => {
                let col = st.active_column(table.id, cid)?;
                if col.field_type == FieldType::Rollup {
                    let meta = preagg_metas.get(&cid).cloned().ok_or_else(|| {
                        QueryError::InvalidRollup {
                            detail: format!("rollup {cid} missing preagg metadata"),
                        }
                    })?;
                    sort_select_types.push(SortKeyKind::Rollup(meta));
                } else {
                    sort_select_types.push(SortKeyKind::Physical(Box::new(col.clone())));
                }
            }
        }
    }

    let sql = if has_late_rollups {
        // Mode A Late Materialization: paginate into `_page` first (<= 501 rows),
        // then evaluate correlated rollup subqueries ONLY on `_page`!
        let mut page_select = vec![
            "t._id AS _id".to_owned(),
            "t._created_at AS _created_at".to_owned(),
            "t._updated_at AS _updated_at".to_owned(),
            "t._deleted_at AS _deleted_at".to_owned(),
        ];
        for (i, col) in physical_cols.iter().enumerate() {
            let cq = validate_physical_ident(&col.physical_name)?;
            page_select.push(format!("t.{cq} AS _p{i}"));
        }
        for (i, &cid) in projected_rollups.iter().enumerate() {
            if let Some(expr) = preagg_exprs.get(&cid) {
                page_select.push(format!("{expr} AS _r{i}"));
            }
        }
        for (i, s) in user_sort.iter().enumerate() {
            let expr = sort_key_sql_expr(&st, table.id, "t", s.column, &preagg_exprs)?;
            page_select.push(format!("{expr} AS _s{i}"));
        }
        // Preserve exact row ordering inside `_page` via `AS MATERIALIZED` + `ROW_NUMBER()`.
        let mut inner_page_sql = format!(
            "SELECT {} FROM {table_q} AS t {}",
            page_select.join(", "),
            preagg_joins.join(" ")
        );
        if !where_parts.is_empty() {
            let _ = write!(inner_page_sql, " WHERE {}", where_parts.join(" AND "));
        }
        let _ = write!(
            inner_page_sql,
            " ORDER BY {} LIMIT {fetch_limit_param}",
            order_terms.join(", ")
        );
        cte_defs.push(format!(
            "_page AS MATERIALIZED (SELECT _sub.*, ROW_NUMBER() OVER () AS _ord FROM ({inner_page_sql}) AS _sub)"
        ));

        let mut outer_select = vec![
            "_page._id".to_owned(),
            "_page._created_at".to_owned(),
            "_page._updated_at".to_owned(),
            "_page._deleted_at".to_owned(),
        ];
        for i in 0..physical_cols.len() {
            outer_select.push(format!("_page._p{i}"));
        }
        for (i, &cid) in projected_rollups.iter().enumerate() {
            if let Some(meta) = preagg_metas.get(&cid) {
                rollup_cols.push(meta.clone());
                outer_select.push(format!("_page._r{i}"));
            } else {
                let col = st.active_column(table.id, cid)?;
                let (sub_sql, meta) = compile_rollup_correlated_subquery(&mut st, table.id, col)?;
                rollup_cols.push(meta);
                outer_select.push(format!("({sub_sql}) AS _r{i}"));
            }
        }
        for i in 0..user_sort.len() {
            outer_select.push(format!("_page._s{i}"));
        }

        format!(
            "WITH {} SELECT {} FROM _page ORDER BY _page._ord ASC",
            cte_defs.join(", "),
            outer_select.join(", ")
        )
    } else {
        // Direct single SELECT (no late-materialized rollups).
        let mut select_list = vec![
            "t._id".to_owned(),
            "t._created_at".to_owned(),
            "t._updated_at".to_owned(),
            "t._deleted_at".to_owned(),
        ];
        for col in &physical_cols {
            let cq = validate_physical_ident(&col.physical_name)?;
            select_list.push(format!("t.{cq}"));
        }
        for &cid in &projected_rollups {
            let meta =
                preagg_metas
                    .get(&cid)
                    .cloned()
                    .ok_or_else(|| QueryError::InvalidRollup {
                        detail: format!("rollup {cid} missing preagg metadata"),
                    })?;
            let expr =
                preagg_exprs
                    .get(&cid)
                    .cloned()
                    .ok_or_else(|| QueryError::InvalidRollup {
                        detail: format!("rollup {cid} missing preagg expression"),
                    })?;
            rollup_cols.push(meta);
            select_list.push(expr);
        }
        for s in &user_sort {
            let expr = sort_key_sql_expr(&st, table.id, "t", s.column, &preagg_exprs)?;
            select_list.push(expr);
        }

        let mut full = String::new();
        if !cte_defs.is_empty() {
            let _ = write!(full, "WITH {} ", cte_defs.join(", "));
        }
        let _ = write!(
            full,
            "SELECT {} FROM {table_q} AS t {}",
            select_list.join(", "),
            preagg_joins.join(" ")
        );
        if !where_parts.is_empty() {
            let _ = write!(full, " WHERE {}", where_parts.join(" AND "));
        }
        let _ = write!(
            full,
            " ORDER BY {} LIMIT {fetch_limit_param}",
            order_terms.join(", ")
        );
        full
    };

    Ok(CompiledPageQuery {
        sql,
        params: st.params,
        count_query,
        physical_cols,
        rollup_cols,
        user_sort,
        sort_select_types,
        effective_limit,
        reverse_rows,
        count_cap,
    })
}

/// Compiles an [`AggregateSpec`] into a parameterized [`CompiledAggregateQuery`] supporting
/// `GROUP BY` (with [`DateBucket`]), exact `i128` `Decimal`/`Integer` sums & averages, and
/// `EmptyCount` / `FilledPercent` metrics.
///
/// # Errors
/// Returns [`QueryError`] on invalid columns, incompatible aggregates, or exceeded limits.
/// Returns the effective SQLite scalar `(FieldType, decimal_scale)` of a column for SQL
/// filtering, sorting, aggregation, and keyset encoding.
///
/// Materialized (`!volatile`) `FieldType::Formula` columns resolve to their declared
/// `FormulaResultType`; volatile formulas are rejected with [`QueryError::IncompatiblePredicate`].
pub(super) fn effective_sql_field_type(col: &ColumnDef) -> Result<(FieldType, u8), QueryError> {
    if col.field_type == FieldType::Formula {
        let Some(ref fcfg) = col.type_config.formula else {
            return Err(QueryError::IncompatiblePredicate {
                detail: "formula column missing configuration".to_owned(),
            });
        };
        if fcfg.volatile {
            return Err(QueryError::IncompatiblePredicate {
                detail: format!(
                    "volatile formula `{}` cannot be filtered, sorted, or aggregated in SQL",
                    col.api_name.as_str()
                ),
            });
        }
        return Ok((fcfg.result_type.to_field_type(), fcfg.decimal_scale));
    }
    Ok((col.field_type, col.type_config.decimal_scale))
}

pub(super) const fn cmp_op_sql(op: CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "=",
        CmpOp::Ne => "!=",
        CmpOp::Lt => "<",
        CmpOp::Lte => "<=",
        CmpOp::Gt => ">",
        CmpOp::Gte => ">=",
    }
}

#[cfg(test)]
mod tests {
    use super::decimal::{DecimalThreshold, exact_decimal_threshold};
    use super::*;
    use skra_model::Decimal;

    #[test]
    fn json_path_validator_blocks_injection_attempts() {
        assert!(validate_json_path("$").is_ok());
        assert!(validate_json_path("$.a.b_1[0].c").is_ok());
        assert!(validate_json_path("").is_err());
        assert!(validate_json_path("a.b").is_err());
        assert!(validate_json_path("$.a'; DROP TABLE x;--").is_err());
        assert!(validate_json_path("$.a[]").is_err());
        assert!(validate_json_path("$.a[-1]").is_err());
        assert!(validate_json_path("$..a").is_err());
    }

    #[test]
    fn exact_decimal_threshold_handles_higher_scale_filter_without_precision_loss()
    -> Result<(), skra_model::DecimalError> {
        let d: Decimal = "10.005".parse()?;
        // Column scale = 2: `x > 10.005` => `x >= 1001`!
        assert!(matches!(
            exact_decimal_threshold(2, CmpOp::Gt, d),
            DecimalThreshold::Compare(CmpOp::Gte, 1001)
        ));
        assert!(matches!(
            exact_decimal_threshold(2, CmpOp::Lte, d),
            DecimalThreshold::Compare(CmpOp::Lte, 1000)
        ));
        assert!(matches!(
            exact_decimal_threshold(2, CmpOp::Eq, d),
            DecimalThreshold::AlwaysFalse
        ));
        assert!(matches!(
            exact_decimal_threshold(2, CmpOp::Ne, d),
            DecimalThreshold::AlwaysTrueIfNotNull
        ));
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn boundary_probe_omits_order_by_and_desc_sort_uses_tuple_seek_and_in_clause()
    -> Result<(), Box<dyn std::error::Error>> {
        use skra_model::{
            ApiName, ColumnConstraints, DisplayName, FilterExpr, FilterValue, Locale,
            OnDeletePolicy, Predicate, RelationDirection, RelationKind, RollupConfig,
            SchemaVersion,
        };

        let (t_parent, t_child) = (TableId::new_v7(), TableId::new_v7());
        let (c_p_val, c_c_fk, c_c_int, c_c_rollup) = (
            ColumnId::new_v7(),
            ColumnId::new_v7(),
            ColumnId::new_v7(),
            ColumnId::new_v7(),
        );
        let rel_id = RelationId::new_v7();
        let tbl = |id: TableId, n: &str| -> Result<TableDef, Box<dyn std::error::Error>> {
            Ok(TableDef {
                id,
                api_name: ApiName::new(n)?,
                display_name: DisplayName::new(n)?,
                physical_name: format!("t_{}", id.to_string().replace('-', "")),
                description: String::new(),
                sort_order: 0,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            })
        };
        let col = |id: ColumnId,
                   tid: TableId,
                   n: &str,
                   ft: FieldType,
                   cfg: TypeConfig|
         -> Result<ColumnDef, Box<dyn std::error::Error>> {
            Ok(ColumnDef {
                id,
                table_id: tid,
                api_name: ApiName::new(n)?,
                display_name: DisplayName::new(n)?,
                physical_name: format!("c_{}", id.to_string().replace('-', "")),
                field_type: ft,
                type_config: cfg,
                constraints: ColumnConstraints::default(),
                default_value: None,
                sort_order: 0,
                created_at: 0,
                updated_at: 0,
                archived_at: None,
            })
        };
        let fk_cfg = TypeConfig {
            relation_id: Some(rel_id),
            ..TypeConfig::default()
        };
        let r_cfg = TypeConfig {
            rollup: Some(RollupConfig {
                relation_id: rel_id,
                direction: RelationDirection::Forward,
                target_column_id: Some(c_p_val),
                agg: RollupAgg::LookupSingle,
                filter: None,
            }),
            ..TypeConfig::default()
        };
        let dcfg = TypeConfig::default();
        let catalog = CatalogSnapshot {
            schema_version: SchemaVersion(1),
            tables: vec![tbl(t_parent, "parents")?, tbl(t_child, "children")?],
            columns: vec![
                col(c_p_val, t_parent, "score", FieldType::Integer, dcfg.clone())?,
                col(c_c_fk, t_child, "parent", FieldType::Relation1ToN, fk_cfg)?,
                col(c_c_int, t_child, "qty", FieldType::Integer, dcfg)?,
                col(
                    c_c_rollup,
                    t_child,
                    "parent_score",
                    FieldType::Rollup,
                    r_cfg,
                )?,
            ],
            relations: vec![RelationDef {
                id: rel_id,
                source_table_id: t_child,
                source_column_id: c_c_fk,
                target_table_id: t_parent,
                kind: RelationKind::Reference1ToN,
                on_delete: OnDeletePolicy::Restrict,
                join_table_name: None,
                reverse_api_name: None,
                reverse_display_name: None,
                created_at: 0,
                archived_at: None,
            }],
            scripts: Vec::new(),
            views: Vec::new(),
            dashboards: Vec::new(),
            import_profiles: Vec::new(),
        };
        let ctx = QueryContext::new(0, IsoDate::new(2026, 12, 29)?, 0, Locale::En);
        let sort = vec![SortClause {
            column: ColumnRef::User(c_c_int),
            direction: SortDirection::Desc,
            nulls: NullsOrder::First,
            case_insensitive: false,
        }];
        let rid = RecordId::new_v7();
        let cur = crate::cursor::encode_cursor(
            t_child,
            SchemaVersion(1),
            &sort,
            vec![CellValue::Integer(42)],
            rid,
        )?;
        let spec = QuerySpec {
            table_id: t_child,
            filter: Some(FilterExpr::Predicate(Predicate::InValues {
                column: ColumnRef::User(c_c_int),
                values: vec![FilterValue::Integer(10), FilterValue::Integer(20)],
            })),
            sort,
            pagination: PaginationSpec {
                limit: 10,
                cursor: Some(cur),
                direction: PageDirection::Forward,
            },
            ..QuerySpec::new(t_child)
        };
        let compiled = compile_page_query(&catalog, &spec, &ctx)?;
        assert!(compiled.sql.contains(" IN (?1, ?2)"), "{}", compiled.sql);
        assert!(compiled.sql.contains(", t._id) < ("), "{}", compiled.sql);
        assert!(compiled.sql.contains("t._id DESC"), "{}", compiled.sql);

        let (probe_sql, _) = compile_boundary_probe(
            &catalog,
            &spec,
            &ctx,
            PageDirection::Backward,
            &[CellValue::Integer(42)],
            rid,
        )?;
        assert!(probe_sql.starts_with("SELECT 1 FROM "), "{probe_sql}");
        assert!(probe_sql.ends_with(" LIMIT 1"), "{probe_sql}");
        assert!(!probe_sql.contains("ORDER BY"), "{probe_sql}");

        let r_spec = QuerySpec {
            table_id: t_child,
            sort: vec![SortClause {
                column: ColumnRef::User(c_c_rollup),
                direction: SortDirection::Desc,
                nulls: NullsOrder::Last,
                case_insensitive: false,
            }],
            ..QuerySpec::new(t_child)
        };
        let rc = compile_page_query(&catalog, &r_spec, &ctx)?;
        assert!(!rc.sql.contains("WITH _rollup_"), "{}", rc.sql);
        assert!(!rc.sql.contains("GROUP BY"), "{}", rc.sql);
        assert!(rc.sql.contains("LEFT JOIN "), "{}", rc.sql);
        Ok(())
    }
}
