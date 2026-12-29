//! Pure, side-effect-free, 100% bound-parameterized SQL compiler for `skra-query`.
//!
//! Compiles [`QuerySpec`] (with keyset pagination, all 16 field types, relations, cell issues,
//! FTS5, and 2-mode Rollups) and [`AggregateSpec`] (with `DateBucket` grouping and exact `i128`
//! decimal aggregates) against a [`CatalogSnapshot`] and [`QueryContext`].

use core::fmt::Write as _;
use std::collections::{HashMap, HashSet};

use rusqlite::types::Value as SqlValue;
use skra_model::{
    AggregateClause, AggregateFunc, AggregateSortTarget, AggregateSpec, CatalogSnapshot, CellValue,
    CmpOp, ColumnDef, ColumnId, ColumnRef, CountMode, DateBucket, Decimal, FieldType, FilterExpr,
    FilterValue, GroupByClause, IsoDate, MAX_DECIMAL_SCALE, NullsOrder, PageDirection, Predicate,
    QueryContext, QuerySpec, RecordId, RelationDef, RelationDirection, RelationId, RelationKind,
    RelativeDateSpec, RollupAgg, RollupConfig, SortClause, SortDirection, SystemColumn, TableDef,
    TableId, TypeConfig, Weekday,
};
use skra_storage::codec::{encode_cell_value, quote_ident};

use crate::cursor::decode_cursor;
use crate::error::QueryError;
use crate::fts_query::{encode_fts_match, extract_plain_search_terms};
use crate::sqlite_ext::{
    SKRA_NOCASE_COLLATION, encode_order_preserving_i128, fold_diacritics_lower,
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
struct CompileState<'a> {
    catalog: &'a CatalogSnapshot,
    ctx: &'a QueryContext,
    params: Vec<SqlValue>,
    alias_counter: usize,
    filter_nodes: usize,
}

impl<'a> CompileState<'a> {
    fn new(catalog: &'a CatalogSnapshot, ctx: &'a QueryContext) -> Self {
        Self {
            catalog,
            ctx,
            params: Vec::new(),
            alias_counter: 0,
            filter_nodes: 0,
        }
    }

    fn bind(&mut self, val: SqlValue) -> Result<String, QueryError> {
        if self.params.len() >= MAX_SQL_PARAMS {
            return Err(QueryError::LimitExceeded {
                limit: "sql_params",
                max: MAX_SQL_PARAMS,
            });
        }
        self.params.push(val);
        Ok(format!("?{}", self.params.len()))
    }

    fn next_alias(&mut self, prefix: &str) -> String {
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

    fn active_table(&self, table_id: TableId) -> Result<&'a TableDef, QueryError> {
        self.catalog
            .tables
            .iter()
            .find(|t| t.id == table_id && t.archived_at.is_none())
            .ok_or(QueryError::TableNotFound(table_id))
    }

    fn active_column(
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

    fn active_relation(&self, relation_id: RelationId) -> Result<&'a RelationDef, QueryError> {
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
#[allow(clippy::too_many_lines)]
pub fn compile_page_query(
    catalog: &CatalogSnapshot,
    spec: &QuerySpec,
    ctx: &QueryContext,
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
        let (cte_sql, meta, expr_sql) =
            compile_rollup_preagg_cte(&mut st, table.id, col, idx, spec.include_deleted)?;
        let cte_name = format!("_rollup_{idx}");
        cte_defs.push(format!("{cte_name} AS ({cte_sql})"));
        preagg_joins.push(format!("LEFT JOIN {cte_name} ON {cte_name}._key = t._id"));
        preagg_exprs.insert(cid, expr_sql);
        preagg_metas.insert(cid, meta);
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

    // Build effective sort keys (appending implicit `_id ASC` if Id is not already present).
    let has_explicit_id = user_sort
        .iter()
        .any(|s| s.column == ColumnRef::System(SystemColumn::Id));
    let mut effective_sort = user_sort.clone();
    if !has_explicit_id {
        effective_sort.push(SortClause {
            column: ColumnRef::System(SystemColumn::Id),
            direction: SortDirection::Asc,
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

    // Decode & apply keyset cursor predicate if provided.
    if let Some(cursor) = &spec.pagination.cursor {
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
#[allow(clippy::too_many_lines)]
pub fn compile_aggregate_query(
    catalog: &CatalogSnapshot,
    spec: &AggregateSpec,
    ctx: &QueryContext,
) -> Result<CompiledAggregateQuery, QueryError> {
    if spec.group_by.len() > MAX_GROUP_BY_COLS {
        return Err(QueryError::LimitExceeded {
            limit: "group_by_cols",
            max: MAX_GROUP_BY_COLS,
        });
    }
    if spec.aggregates.is_empty() || spec.aggregates.len() > MAX_AGGREGATES {
        return Err(QueryError::LimitExceeded {
            limit: "aggregates",
            max: MAX_AGGREGATES,
        });
    }

    let mut st = CompileState::new(catalog, ctx);
    let table = st.active_table(spec.table_id)?;
    let table_q = validate_physical_ident(&table.physical_name)?;

    // Pre-aggregate any rollups referenced in filter, group_by, or count/fill aggregates.
    let mut preagg_ids = Vec::new();
    let mut preagg_set = HashSet::new();
    if let Some(filter) = &spec.filter {
        let mut visited = 0usize;
        collect_rollup_refs_in_filter(
            &st,
            table.id,
            filter,
            &mut preagg_ids,
            &mut preagg_set,
            0,
            &mut visited,
        )?;
    }
    for gb in &spec.group_by {
        if let ColumnRef::User(cid) = gb.column
            && let Ok(col) = st.active_column(table.id, cid)
            && col.field_type == FieldType::Rollup
            && preagg_set.insert(cid)
        {
            preagg_ids.push(cid);
        }
    }
    for agg in &spec.aggregates {
        let maybe_col = match agg.func {
            AggregateFunc::CountNonEmpty(c)
            | AggregateFunc::EmptyCount(c)
            | AggregateFunc::FilledPercent(c) => Some(c),
            _ => None,
        };
        if let Some(ColumnRef::User(cid)) = maybe_col
            && let Ok(col) = st.active_column(table.id, cid)
            && col.field_type == FieldType::Rollup
            && preagg_set.insert(cid)
        {
            preagg_ids.push(cid);
        }
    }
    if preagg_ids.len() > MAX_ROLLUPS_PER_QUERY {
        return Err(QueryError::LimitExceeded {
            limit: "rollups_per_query",
            max: MAX_ROLLUPS_PER_QUERY,
        });
    }

    let mut cte_defs = Vec::new();
    let mut preagg_exprs = HashMap::new();
    let mut preagg_metas = HashMap::new();
    let mut preagg_joins = Vec::new();
    for (idx, &cid) in preagg_ids.iter().enumerate() {
        let col = st.active_column(table.id, cid)?;
        let (cte_sql, meta, expr_sql) =
            compile_rollup_preagg_cte(&mut st, table.id, col, idx, spec.include_deleted)?;
        let cte_name = format!("_rollup_{idx}");
        cte_defs.push(format!("{cte_name} AS ({cte_sql})"));
        preagg_joins.push(format!("LEFT JOIN {cte_name} ON {cte_name}._key = t._id"));
        preagg_exprs.insert(cid, expr_sql);
        preagg_metas.insert(cid, meta);
    }

    let mut select_exprs = Vec::new();
    let mut group_by_exprs = Vec::new();
    let mut group_keys = Vec::with_capacity(spec.group_by.len());

    for (idx, gb) in spec.group_by.iter().enumerate() {
        let (expr, meta) =
            compile_group_by_expr(&st, table.id, "t", gb, &preagg_exprs, &preagg_metas)?;
        select_exprs.push(format!("{expr} AS _g{idx}"));
        group_by_exprs.push(expr);
        group_keys.push(meta);
    }

    let mut aggregates = Vec::with_capacity(spec.aggregates.len());
    let mut alias_to_sql_col: HashMap<String, String> = HashMap::new();
    for (idx, agg) in spec.aggregates.iter().enumerate() {
        let (expr, meta) = compile_aggregate_clause(&st, table.id, "t", agg, &preagg_exprs)?;
        let col_alias = format!("_a{idx}");
        // For FilledPercent we project TWO columns: non_empty count and total count,
        // and sort by the exact ratio rather than raw non-empty count.
        if matches!(agg.func, AggregateFunc::FilledPercent(_)) {
            select_exprs.push(format!("{expr} AS {col_alias}"));
            select_exprs.push(format!("COUNT(*) AS _a{idx}_tot"));
            alias_to_sql_col.insert(
                agg.alias.clone(),
                format!("CASE WHEN _a{idx}_tot = 0 THEN 0.0 ELSE CAST({col_alias} AS REAL) / _a{idx}_tot END"),
            );
        } else {
            select_exprs.push(format!("{expr} AS {col_alias}"));
            alias_to_sql_col.insert(agg.alias.clone(), col_alias);
        }
        aggregates.push(meta);
    }

    let mut where_parts = Vec::new();
    if !spec.include_deleted {
        where_parts.push("t._deleted_at IS NULL".to_owned());
    }
    if let Some(filter) = &spec.filter {
        let f_sql = compile_filter_expr(&mut st, table.id, "t", filter, &preagg_exprs, 0, 0)?;
        where_parts.push(format!("({f_sql})"));
    }

    let mut sql = String::new();
    if !cte_defs.is_empty() {
        let _ = write!(sql, "WITH {} ", cte_defs.join(", "));
    }
    let _ = write!(
        sql,
        "SELECT {} FROM {table_q} AS t {}",
        select_exprs.join(", "),
        preagg_joins.join(" ")
    );
    if !where_parts.is_empty() {
        let _ = write!(sql, " WHERE {}", where_parts.join(" AND "));
    }
    if !group_by_exprs.is_empty() {
        let _ = write!(sql, " GROUP BY {}", group_by_exprs.join(", "));
    }

    if !spec.sort.is_empty() {
        let mut order_terms = Vec::with_capacity(spec.sort.len());
        for s in &spec.sort {
            let target_col = match &s.target {
                AggregateSortTarget::GroupKey(idx) => {
                    if *idx >= group_keys.len() {
                        return Err(QueryError::IncompatiblePredicate {
                            detail: format!("group sort index {idx} out of bounds"),
                        });
                    }
                    format!("_g{idx}")
                }
                AggregateSortTarget::Aggregate(alias) => alias_to_sql_col
                    .get(alias)
                    .cloned()
                    .ok_or_else(|| QueryError::IncompatiblePredicate {
                        detail: format!("unknown aggregate sort alias `{alias}`"),
                    })?,
            };
            let dir = match s.direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            let nulls = match s.nulls {
                NullsOrder::First => "NULLS FIRST",
                NullsOrder::Last => "NULLS LAST",
            };
            order_terms.push(format!("{target_col} {dir} {nulls}"));
        }
        let _ = write!(sql, " ORDER BY {}", order_terms.join(", "));
    }

    if !group_by_exprs.is_empty() {
        let raw_lim = spec.limit.unwrap_or(skra_model::MAX_PAGE_SIZE);
        let lim = raw_lim.clamp(1, skra_model::MAX_PAGE_SIZE);
        let lim_p = st.bind(SqlValue::Integer(i64::from(lim)))?;
        let _ = write!(sql, " LIMIT {lim_p}");
    }

    Ok(CompiledAggregateQuery {
        sql,
        params: st.params,
        group_keys,
        aggregates,
    })
}

fn compile_group_by_expr(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    gb: &GroupByClause,
    preagg_exprs: &HashMap<ColumnId, String>,
    preagg_metas: &HashMap<ColumnId, CompiledRollupMeta>,
) -> Result<(String, CompiledGroupKey), QueryError> {
    let base_expr = sort_key_sql_expr(st, table_id, alias, gb.column, preagg_exprs)?;
    let (field_type, rollup_meta) =
        match gb.column {
            ColumnRef::System(SystemColumn::Id) => (None, None),
            ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => {
                (Some(FieldType::DateTime), None)
            }
            ColumnRef::User(cid) => {
                let col = st.active_column(table_id, cid)?;
                if col.field_type == FieldType::Rollup {
                    let meta = preagg_metas.get(&cid).cloned().ok_or_else(|| {
                        QueryError::InvalidRollup {
                            detail: format!("rollup {cid} missing preagg metadata"),
                        }
                    })?;
                    let eff_ft = match meta.agg {
                        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
                            meta.target_field_type
                        }
                        _ => None,
                    };
                    (eff_ft, Some(meta))
                } else {
                    (Some(col.field_type), None)
                }
            }
        };

    let week_start_sun = i64::from(st.ctx.week_start == Weekday::Sun);
    let expr = match (gb.date_bucket, field_type) {
        (None, _) => base_expr,
        (Some(bucket), Some(FieldType::Date)) => {
            compile_date_str_bucket(&base_expr, bucket, week_start_sun)
        }
        (Some(bucket), Some(FieldType::DateTime)) => compile_datetime_ms_bucket(
            &base_expr,
            bucket,
            st.ctx.utc_offset_minutes,
            week_start_sun,
        ),
        (Some(_), _) => {
            return Err(QueryError::IncompatiblePredicate {
                detail: "date_bucket is only valid on Date, DateTime, or system timestamp columns"
                    .to_owned(),
            });
        }
    };

    Ok((
        expr,
        CompiledGroupKey {
            column: gb.column,
            date_bucket: gb.date_bucket,
            rollup_meta,
        },
    ))
}

fn compile_date_str_bucket(expr: &str, bucket: DateBucket, week_start_sun: i64) -> String {
    match bucket {
        DateBucket::Day => expr.to_owned(),
        DateBucket::Month => format!("substr({expr}, 1, 7)"),
        DateBucket::Year => format!("substr({expr}, 1, 4)"),
        DateBucket::Quarter => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE substr({expr}, 1, 4) || '-Q' || ((CAST(substr({expr}, 6, 2) AS INTEGER) - 1) / 3 + 1) END"
        ),
        DateBucket::Week => format!("skra_week_bucket({expr}, 0, 0, {week_start_sun})"),
    }
}

fn compile_datetime_ms_bucket(
    expr: &str,
    bucket: DateBucket,
    utc_offset_minutes: i16,
    week_start_sun: i64,
) -> String {
    let offset_min = i64::from(utc_offset_minutes);
    let offset_sec = offset_min * 60;
    // Floor-divide ms -> s so negative pre-1970 sub-second timestamps (-1..-999ms) stay in 1969-12-31.
    let unix_expr = format!(
        "(({expr} / 1000) - (CASE WHEN {expr} < 0 AND {expr} % 1000 != 0 THEN 1 ELSE 0 END) + ({offset_sec}))"
    );
    match bucket {
        DateBucket::Day => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE strftime('%Y-%m-%d', {unix_expr}, 'unixepoch') END"
        ),
        DateBucket::Month => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE strftime('%Y-%m', {unix_expr}, 'unixepoch') END"
        ),
        DateBucket::Year => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE strftime('%Y', {unix_expr}, 'unixepoch') END"
        ),
        DateBucket::Quarter => format!(
            "CASE WHEN {expr} IS NULL THEN NULL ELSE strftime('%Y', {unix_expr}, 'unixepoch') || '-Q' || ((CAST(strftime('%m', {unix_expr}, 'unixepoch') AS INTEGER) - 1) / 3 + 1) END"
        ),
        DateBucket::Week => {
            format!("skra_week_bucket({expr}, 1, {offset_min}, {week_start_sun})")
        }
    }
}

fn compile_aggregate_clause(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    clause: &AggregateClause,
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<(String, CompiledAggregateMeta), QueryError> {
    match &clause.func {
        AggregateFunc::CountRows => Ok((
            "COUNT(*)".to_owned(),
            CompiledAggregateMeta {
                alias: clause.alias.clone(),
                func: clause.func.clone(),
                field_type: None,
                decimal_scale: 0,
            },
        )),
        AggregateFunc::CountNonEmpty(col_ref)
        | AggregateFunc::EmptyCount(col_ref)
        | AggregateFunc::FilledPercent(col_ref) => {
            let (non_empty_pred, ft, scale) =
                non_empty_sql_expr(st, table_id, alias, *col_ref, preagg_exprs)?;
            let sql = match clause.func {
                AggregateFunc::CountNonEmpty(_) | AggregateFunc::FilledPercent(_) => {
                    format!("COALESCE(SUM(CASE WHEN {non_empty_pred} THEN 1 ELSE 0 END), 0)")
                }
                AggregateFunc::EmptyCount(_) => {
                    format!(
                        "COUNT(*) - COALESCE(SUM(CASE WHEN {non_empty_pred} THEN 1 ELSE 0 END), 0)"
                    )
                }
                _ => "0".to_owned(),
            };
            Ok((
                sql,
                CompiledAggregateMeta {
                    alias: clause.alias.clone(),
                    func: clause.func.clone(),
                    field_type: ft,
                    decimal_scale: scale,
                },
            ))
        }
        AggregateFunc::Sum(col_ref) | AggregateFunc::Avg(col_ref) => {
            let (expr, ft, scale) = resolve_physical_col_ref(st, table_id, alias, *col_ref)?;
            let is_sum = matches!(clause.func, AggregateFunc::Sum(_));
            let sql = match ft {
                FieldType::Integer | FieldType::Decimal | FieldType::Duration => {
                    if is_sum {
                        format!("skra_dec_sum({expr})")
                    } else {
                        format!("skra_dec_avg({expr})")
                    }
                }
                FieldType::Float => {
                    if is_sum {
                        format!("SUM({expr})")
                    } else {
                        format!("AVG({expr})")
                    }
                }
                _ => {
                    return Err(QueryError::IncompatiblePredicate {
                        detail: format!("SUM/AVG not supported on field type {}", ft.as_tag()),
                    });
                }
            };
            Ok((
                sql,
                CompiledAggregateMeta {
                    alias: clause.alias.clone(),
                    func: clause.func.clone(),
                    field_type: Some(ft),
                    decimal_scale: scale,
                },
            ))
        }
        AggregateFunc::Min(col_ref) | AggregateFunc::Max(col_ref) => {
            let (expr, ft, scale) = resolve_physical_col_ref(st, table_id, alias, *col_ref)?;
            if ft == FieldType::Relation1ToN {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "MIN/MAX not supported on Relation1ToN columns".to_owned(),
                });
            }
            let fn_name = if matches!(clause.func, AggregateFunc::Min(_)) {
                "MIN"
            } else {
                "MAX"
            };
            Ok((
                format!("{fn_name}({expr})"),
                CompiledAggregateMeta {
                    alias: clause.alias.clone(),
                    func: clause.func.clone(),
                    field_type: Some(ft),
                    decimal_scale: scale,
                },
            ))
        }
    }
}

fn non_empty_sql_expr(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    col_ref: ColumnRef,
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<(String, Option<FieldType>, u8), QueryError> {
    match col_ref {
        ColumnRef::System(sys) => {
            let col = system_col_sql(alias, sys);
            Ok((format!("{col} IS NOT NULL"), None, 0))
        }
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if col.field_type == FieldType::Formula {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "Formula columns are not yet queryable in M2".to_owned(),
                });
            }
            if col.field_type == FieldType::Rollup {
                let expr = preagg_exprs
                    .get(&cid)
                    .ok_or_else(|| QueryError::InvalidRollup {
                        detail: format!("rollup {cid} cannot be evaluated without preagg CTE"),
                    })?;
                let vr = validate_rollup_column(st, table_id, col)?;
                let pred = match vr.config.agg {
                    RollupAgg::Count | RollupAgg::CountNonEmpty => format!("({expr} > 0)"),
                    RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
                        match vr.target_col.map(|c| c.field_type) {
                            Some(FieldType::Text) => {
                                format!("({expr} IS NOT NULL AND {expr} != '')")
                            }
                            Some(FieldType::MultiSelect | FieldType::Attachment) => {
                                format!("({expr} IS NOT NULL AND {expr} != '[]' AND {expr} != '')")
                            }
                            _ => format!("{expr} IS NOT NULL"),
                        }
                    }
                    _ => format!("{expr} IS NOT NULL"),
                };
                return Ok((
                    pred,
                    vr.target_col.map(|c| c.field_type),
                    vr.target_col.map_or(0, |c| c.type_config.decimal_scale),
                ));
            }
            if col.field_type == FieldType::RelationManyToMany {
                let rel_id = col.type_config.relation_id.ok_or_else(|| {
                    QueryError::IncompatiblePredicate {
                        detail: "M:N column missing relation_id".to_owned(),
                    }
                })?;
                let rel = st.active_relation(rel_id)?;
                let jname = rel
                    .join_table_name
                    .as_deref()
                    .ok_or_else(|| QueryError::CorruptedResult("missing join table".to_owned()))?;
                let jq = validate_physical_ident(jname)?;
                let pred = format!(
                    "EXISTS (SELECT 1 FROM {jq} AS _mn WHERE _mn._source_id = {alias}._id AND _mn._deleted_at IS NULL)"
                );
                return Ok((pred, Some(col.field_type), 0));
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let expr = format!("{alias}.{cq}");
            let pred = match col.field_type {
                FieldType::Text => format!("({expr} IS NOT NULL AND {expr} != '')"),
                FieldType::MultiSelect | FieldType::Attachment => {
                    format!("({expr} IS NOT NULL AND {expr} != '[]' AND {expr} != '')")
                }
                _ => format!("{expr} IS NOT NULL"),
            };
            Ok((pred, Some(col.field_type), col.type_config.decimal_scale))
        }
    }
}

fn resolve_physical_col_ref(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    col_ref: ColumnRef,
) -> Result<(String, FieldType, u8), QueryError> {
    match col_ref {
        ColumnRef::System(SystemColumn::CreatedAt) => {
            Ok((format!("{alias}._created_at"), FieldType::DateTime, 0))
        }
        ColumnRef::System(SystemColumn::UpdatedAt) => {
            Ok((format!("{alias}._updated_at"), FieldType::DateTime, 0))
        }
        ColumnRef::System(SystemColumn::Id) => Err(QueryError::IncompatiblePredicate {
            detail: "cannot aggregate on _id".to_owned(),
        }),
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if !col.field_type.has_physical_column()
                || matches!(col.field_type, FieldType::Rollup | FieldType::Formula)
            {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "cannot run direct aggregate over column type {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            Ok((
                format!("{alias}.{cq}"),
                col.field_type,
                col.type_config.decimal_scale,
            ))
        }
    }
}

// --- Rollup Compilation (Mode A & Mode B) ---

fn collect_rollup_refs_in_filter(
    st: &CompileState<'_>,
    table_id: TableId,
    filter: &FilterExpr,
    order: &mut Vec<ColumnId>,
    seen: &mut HashSet<ColumnId>,
    depth: usize,
    visited: &mut usize,
) -> Result<(), QueryError> {
    if depth > MAX_FILTER_DEPTH {
        return Err(QueryError::LimitExceeded {
            limit: "filter_depth",
            max: MAX_FILTER_DEPTH,
        });
    }
    *visited += 1;
    if *visited > MAX_FILTER_NODES {
        return Err(QueryError::LimitExceeded {
            limit: "filter_nodes",
            max: MAX_FILTER_NODES,
        });
    }
    match filter {
        FilterExpr::And(items) | FilterExpr::Or(items) => {
            for item in items {
                collect_rollup_refs_in_filter(st, table_id, item, order, seen, depth + 1, visited)?;
            }
        }
        FilterExpr::Not(inner) => {
            collect_rollup_refs_in_filter(st, table_id, inner, order, seen, depth + 1, visited)?;
        }
        FilterExpr::Predicate(pred) => {
            let col_ref = match pred {
                Predicate::IsNull { column }
                | Predicate::IsNotNull { column }
                | Predicate::IsEmpty { column }
                | Predicate::IsNotEmpty { column }
                | Predicate::Compare { column, .. }
                | Predicate::Between { column, .. }
                | Predicate::InValues { column, .. }
                | Predicate::RelativeDate { column, .. } => Some(*column),
                _ => None,
            };
            if let Some(ColumnRef::User(cid)) = col_ref
                && let Ok(col) = st.active_column(table_id, cid)
                && col.field_type == FieldType::Rollup
                && seen.insert(cid)
            {
                order.push(cid);
            }
        }
    }
    Ok(())
}

struct ValidatedRollup<'a> {
    config: &'a RollupConfig,
    rel: &'a RelationDef,
    remote_table: &'a TableDef,
    target_col: Option<&'a ColumnDef>,
}

fn validate_rollup_column<'a>(
    st: &CompileState<'a>,
    table_id: TableId,
    col: &'a ColumnDef,
) -> Result<ValidatedRollup<'a>, QueryError> {
    let config = col
        .type_config
        .rollup
        .as_ref()
        .ok_or_else(|| QueryError::InvalidRollup {
            detail: format!("rollup column {} missing RollupConfig", col.id),
        })?;
    let rel = st.active_relation(config.relation_id)?;

    let remote_table_id = match config.direction {
        RelationDirection::Forward => {
            if rel.source_table_id != table_id {
                return Err(QueryError::InvalidRollup {
                    detail: "Forward rollup relation source_table_id mismatch".to_owned(),
                });
            }
            rel.target_table_id
        }
        RelationDirection::Reverse => {
            if rel.target_table_id != table_id {
                return Err(QueryError::InvalidRollup {
                    detail: "Reverse rollup relation target_table_id mismatch".to_owned(),
                });
            }
            rel.source_table_id
        }
    };
    let remote_table = st.active_table(remote_table_id)?;

    let target_col = if config.agg == RollupAgg::Count {
        None
    } else {
        let tcid = config
            .target_column_id
            .ok_or_else(|| QueryError::InvalidRollup {
                detail: "rollup aggregation requires target_column_id".to_owned(),
            })?;
        let tc = st.active_column(remote_table.id, tcid)?;
        if !tc.field_type.has_physical_column()
            || matches!(tc.field_type, FieldType::Rollup | FieldType::Formula)
        {
            return Err(QueryError::InvalidRollup {
                detail: format!("rollup target column cannot be {}", tc.field_type.as_tag()),
            });
        }
        if matches!(config.agg, RollupAgg::Sum | RollupAgg::Avg)
            && !matches!(
                tc.field_type,
                FieldType::Integer | FieldType::Decimal | FieldType::Float | FieldType::Duration
            )
        {
            return Err(QueryError::InvalidRollup {
                detail: format!("SUM/AVG rollup unsupported on {}", tc.field_type.as_tag()),
            });
        }
        if matches!(config.agg, RollupAgg::Min | RollupAgg::Max)
            && tc.field_type == FieldType::Relation1ToN
        {
            return Err(QueryError::InvalidRollup {
                detail: "MIN/MAX rollup unsupported on Relation1ToN".to_owned(),
            });
        }
        Some(tc)
    };

    Ok(ValidatedRollup {
        config,
        rel,
        remote_table,
        target_col,
    })
}

fn rollup_agg_sql_expr(
    agg: RollupAgg,
    remote_alias: &str,
    target_col: Option<&ColumnDef>,
) -> Result<String, QueryError> {
    if agg == RollupAgg::Count {
        return Ok("COUNT(*)".to_owned());
    }
    let tc = target_col.ok_or_else(|| QueryError::InvalidRollup {
        detail: "missing target column for rollup".to_owned(),
    })?;
    let tcq = validate_physical_ident(&tc.physical_name)?;
    let col_expr = format!("{remote_alias}.{tcq}");

    Ok(match agg {
        RollupAgg::Count => "COUNT(*)".to_owned(),
        RollupAgg::CountNonEmpty => match tc.field_type {
            FieldType::Text => {
                format!(
                    "COALESCE(SUM(CASE WHEN {col_expr} IS NOT NULL AND {col_expr} != '' THEN 1 ELSE 0 END), 0)"
                )
            }
            FieldType::MultiSelect | FieldType::Attachment => {
                format!(
                    "COALESCE(SUM(CASE WHEN {col_expr} IS NOT NULL AND {col_expr} != '[]' AND {col_expr} != '' THEN 1 ELSE 0 END), 0)"
                )
            }
            _ => format!("COUNT({col_expr})"),
        },
        RollupAgg::Sum => match tc.field_type {
            FieldType::Float => format!("SUM({col_expr})"),
            _ => format!("skra_dec_sum({col_expr})"),
        },
        RollupAgg::Avg => match tc.field_type {
            FieldType::Float => format!("AVG({col_expr})"),
            _ => format!("skra_dec_avg({col_expr})"),
        },
        RollupAgg::Min => format!("MIN({col_expr})"),
        RollupAgg::Max => format!("MAX({col_expr})"),
        RollupAgg::LookupSingle => col_expr,
        RollupAgg::LookupList => format!("json_group_array({col_expr})"),
    })
}

/// Mode B: Pre-aggregated CTE grouped by owning table `_id`.
#[allow(clippy::too_many_lines)]
fn compile_rollup_preagg_cte(
    st: &mut CompileState<'_>,
    table_id: TableId,
    col: &ColumnDef,
    cte_idx: usize,
    include_deleted: bool,
) -> Result<(String, CompiledRollupMeta, String), QueryError> {
    let vr = validate_rollup_column(st, table_id, col)?;
    let remote_q = validate_physical_ident(&vr.remote_table.physical_name)?;
    let ra = st.next_alias("_rr");
    let empty_preagg = HashMap::new();

    let mut sub_where = vec![format!("{ra}._deleted_at IS NULL")];
    if let Some(sub_filter) = &vr.config.filter {
        let f_sql =
            compile_filter_expr(st, vr.remote_table.id, &ra, sub_filter, &empty_preagg, 0, 1)?;
        sub_where.push(format!("({f_sql})"));
    }

    let agg_expr = rollup_agg_sql_expr(vr.config.agg, &ra, vr.target_col)?;
    let cte_sql = match (vr.rel.kind, vr.config.direction) {
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Reverse,
        ) => {
            let fk_col = st.active_column(vr.rel.source_table_id, vr.rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            sub_where.push(format!("{ra}.{fk_q} IS NOT NULL"));
            if matches!(
                vr.config.agg,
                RollupAgg::LookupSingle | RollupAgg::LookupList
            ) {
                return Err(QueryError::InvalidRollup {
                    detail: "LookupSingle/LookupList rollups cannot be filtered or sorted directly"
                        .to_owned(),
                });
            }
            format!(
                "SELECT {ra}.{fk_q} AS _key, {agg_expr} AS _val FROM {remote_q} AS {ra} WHERE {} GROUP BY {ra}.{fk_q}",
                sub_where.join(" AND ")
            )
        }
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Forward,
        ) => {
            let own_table = st.active_table(table_id)?;
            let own_q = validate_physical_ident(&own_table.physical_name)?;
            let fk_col = st.active_column(vr.rel.source_table_id, vr.rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            let oa = st.next_alias("_ro");
            if matches!(vr.config.agg, RollupAgg::LookupList) {
                return Err(QueryError::InvalidRollup {
                    detail: "LookupList rollup cannot be filtered or sorted directly".to_owned(),
                });
            }
            if !include_deleted {
                sub_where.insert(0, format!("{oa}._deleted_at IS NULL"));
            }
            if vr.config.agg == RollupAgg::LookupSingle {
                format!(
                    "SELECT {oa}._id AS _key, {agg_expr} AS _val FROM {own_q} AS {oa} JOIN {remote_q} AS {ra} ON {ra}._id = {oa}.{fk_q} WHERE {}",
                    sub_where.join(" AND ")
                )
            } else {
                format!(
                    "SELECT {oa}._id AS _key, {agg_expr} AS _val FROM {own_q} AS {oa} JOIN {remote_q} AS {ra} ON {ra}._id = {oa}.{fk_q} WHERE {} GROUP BY {oa}._id",
                    sub_where.join(" AND ")
                )
            }
        }
        (RelationKind::ManyToMany, dir) => {
            if matches!(
                vr.config.agg,
                RollupAgg::LookupSingle | RollupAgg::LookupList
            ) {
                return Err(QueryError::InvalidRollup {
                    detail: "LookupSingle/LookupList rollups cannot be filtered or sorted directly"
                        .to_owned(),
                });
            }
            let jname = vr
                .rel
                .join_table_name
                .as_deref()
                .ok_or_else(|| QueryError::CorruptedResult("missing join table".to_owned()))?;
            let jq = validate_physical_ident(jname)?;
            let ja = st.next_alias("_rj");
            let (own_col, remote_col) = match dir {
                RelationDirection::Forward => ("_source_id", "_target_id"),
                RelationDirection::Reverse => ("_target_id", "_source_id"),
            };
            sub_where.push(format!("{ja}._deleted_at IS NULL"));
            format!(
                "SELECT {ja}.{own_col} AS _key, {agg_expr} AS _val FROM {jq} AS {ja} JOIN {remote_q} AS {ra} ON {ra}._id = {ja}.{remote_col} WHERE {} GROUP BY {ja}.{own_col}",
                sub_where.join(" AND ")
            )
        }
    };

    let meta = CompiledRollupMeta {
        column_id: col.id,
        agg: vr.config.agg,
        target_field_type: vr.target_col.map(|c| c.field_type),
        target_decimal_scale: vr.target_col.map_or(0, |c| c.type_config.decimal_scale),
        target_type_config: vr.target_col.map(|c| Box::new(c.type_config.clone())),
    };

    let cte_name = format!("_rollup_{cte_idx}");
    let outer_expr = if matches!(vr.config.agg, RollupAgg::Count | RollupAgg::CountNonEmpty) {
        format!("COALESCE({cte_name}._val, 0)")
    } else {
        format!("{cte_name}._val")
    };

    Ok((cte_sql, meta, outer_expr))
}

/// Mode A: Late-materialized correlated subquery evaluated only for rows in `_page`.
#[allow(clippy::too_many_lines)]
fn compile_rollup_correlated_subquery(
    st: &mut CompileState<'_>,
    table_id: TableId,
    col: &ColumnDef,
) -> Result<(String, CompiledRollupMeta), QueryError> {
    let vr = validate_rollup_column(st, table_id, col)?;
    let remote_q = validate_physical_ident(&vr.remote_table.physical_name)?;
    let ra = st.next_alias("_lr");
    let empty_preagg = HashMap::new();

    let mut sub_where = vec![format!("{ra}._deleted_at IS NULL")];
    if let Some(sub_filter) = &vr.config.filter {
        let f_sql =
            compile_filter_expr(st, vr.remote_table.id, &ra, sub_filter, &empty_preagg, 0, 1)?;
        sub_where.push(format!("({f_sql})"));
    }

    let (from_clause, order_clause) = match (vr.rel.kind, vr.config.direction) {
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Reverse,
        ) => {
            let fk_col = st.active_column(vr.rel.source_table_id, vr.rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            sub_where.push(format!("{ra}.{fk_q} = _page._id"));
            (format!("{remote_q} AS {ra}"), format!("{ra}._id ASC"))
        }
        (
            RelationKind::Reference1ToN | RelationKind::Composition1ToN,
            RelationDirection::Forward,
        ) => {
            let own_table = st.active_table(table_id)?;
            let own_q = validate_physical_ident(&own_table.physical_name)?;
            let fk_col = st.active_column(vr.rel.source_table_id, vr.rel.source_column_id)?;
            let fk_q = validate_physical_ident(&fk_col.physical_name)?;
            let oa = st.next_alias("_lo");
            sub_where.push(format!("{oa}._id = _page._id"));
            (
                format!("{own_q} AS {oa} JOIN {remote_q} AS {ra} ON {ra}._id = {oa}.{fk_q}"),
                format!("{ra}._id ASC"),
            )
        }
        (RelationKind::ManyToMany, dir) => {
            let jname = vr
                .rel
                .join_table_name
                .as_deref()
                .ok_or_else(|| QueryError::CorruptedResult("missing join table".to_owned()))?;
            let jq = validate_physical_ident(jname)?;
            let ja = st.next_alias("_lj");
            let (own_col, remote_col) = match dir {
                RelationDirection::Forward => ("_source_id", "_target_id"),
                RelationDirection::Reverse => ("_target_id", "_source_id"),
            };
            sub_where.push(format!("{ja}.{own_col} = _page._id"));
            sub_where.push(format!("{ja}._deleted_at IS NULL"));
            (
                format!("{jq} AS {ja} JOIN {remote_q} AS {ra} ON {ra}._id = {ja}.{remote_col}"),
                format!("{ja}._sort_order ASC, {ra}._id ASC"),
            )
        }
    };

    let sql = match vr.config.agg {
        RollupAgg::LookupSingle => {
            let tc = vr.target_col.ok_or_else(|| QueryError::InvalidRollup {
                detail: "LookupSingle requires target_column_id".to_owned(),
            })?;
            let tcq = validate_physical_ident(&tc.physical_name)?;
            format!(
                "SELECT {ra}.{tcq} FROM {from_clause} WHERE {} ORDER BY {order_clause} LIMIT 1",
                sub_where.join(" AND ")
            )
        }
        RollupAgg::LookupList => {
            let tc = vr.target_col.ok_or_else(|| QueryError::InvalidRollup {
                detail: "LookupList requires target_column_id".to_owned(),
            })?;
            let tcq = validate_physical_ident(&tc.physical_name)?;
            // `json_group_array` rejects raw SQLite BLOBs, so hex-encode Relation1ToN UUID bytes.
            let proj = if tc.field_type == FieldType::Relation1ToN {
                format!("CASE WHEN {ra}.{tcq} IS NOT NULL THEN lower(hex({ra}.{tcq})) END")
            } else {
                format!("{ra}.{tcq}")
            };
            format!(
                "SELECT COALESCE(json_group_array(_v), '[]') FROM (SELECT {proj} AS _v FROM {from_clause} WHERE {} ORDER BY {order_clause} LIMIT {MAX_ROLLUP_LOOKUP_LIST})",
                sub_where.join(" AND ")
            )
        }
        other => {
            let agg_expr = rollup_agg_sql_expr(other, &ra, vr.target_col)?;
            let raw = format!(
                "SELECT {agg_expr} FROM {from_clause} WHERE {}",
                sub_where.join(" AND ")
            );
            if matches!(other, RollupAgg::Count | RollupAgg::CountNonEmpty) {
                format!("COALESCE(({raw}), 0)")
            } else {
                raw
            }
        }
    };

    let meta = CompiledRollupMeta {
        column_id: col.id,
        agg: vr.config.agg,
        target_field_type: vr.target_col.map(|c| c.field_type),
        target_decimal_scale: vr.target_col.map_or(0, |c| c.type_config.decimal_scale),
        target_type_config: vr.target_col.map(|c| Box::new(c.type_config.clone())),
    };

    Ok((sql, meta))
}

// --- Filter AST Compilation ---

#[allow(clippy::too_many_lines)]
fn compile_filter_expr(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    expr: &FilterExpr,
    preagg_exprs: &HashMap<ColumnId, String>,
    depth: usize,
    rel_depth: usize,
) -> Result<String, QueryError> {
    if depth > MAX_FILTER_DEPTH {
        return Err(QueryError::LimitExceeded {
            limit: "filter_depth",
            max: MAX_FILTER_DEPTH,
        });
    }
    st.count_node()?;

    match expr {
        FilterExpr::And(items) => {
            if items.is_empty() {
                return Ok("1".to_owned());
            }
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let s = compile_filter_expr(
                    st,
                    table_id,
                    alias,
                    item,
                    preagg_exprs,
                    depth + 1,
                    rel_depth,
                )?;
                parts.push(format!("({s})"));
            }
            Ok(parts.join(" AND "))
        }
        FilterExpr::Or(items) => {
            if items.is_empty() {
                return Ok("0".to_owned());
            }
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let s = compile_filter_expr(
                    st,
                    table_id,
                    alias,
                    item,
                    preagg_exprs,
                    depth + 1,
                    rel_depth,
                )?;
                parts.push(format!("({s})"));
            }
            Ok(parts.join(" OR "))
        }
        FilterExpr::Not(inner) => {
            // 2-valued NOT: NULL inner evaluates to FALSE -> NOT(FALSE) = TRUE!
            let s = compile_filter_expr(
                st,
                table_id,
                alias,
                inner,
                preagg_exprs,
                depth + 1,
                rel_depth,
            )?;
            Ok(format!("NOT COALESCE(({s}), 0)"))
        }
        FilterExpr::Predicate(pred) => {
            compile_predicate(st, table_id, alias, pred, preagg_exprs, depth, rel_depth)
        }
    }
}

#[allow(clippy::too_many_lines)]
fn compile_predicate(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    pred: &Predicate,
    preagg_exprs: &HashMap<ColumnId, String>,
    depth: usize,
    rel_depth: usize,
) -> Result<String, QueryError> {
    match pred {
        Predicate::IsNull { column } => {
            let expr = sort_key_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
            Ok(format!("{expr} IS NULL"))
        }
        Predicate::IsNotNull { column } => {
            let expr = sort_key_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
            Ok(format!("{expr} IS NOT NULL"))
        }
        Predicate::IsEmpty { column } => {
            let (non_empty, _, _) = non_empty_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
            Ok(format!("NOT ({non_empty})"))
        }
        Predicate::IsNotEmpty { column } => {
            let (non_empty, _, _) = non_empty_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
            Ok(non_empty)
        }

        // --- Text predicates ---
        Predicate::TextEq {
            column,
            value,
            case_sensitive,
        } => {
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let p = st.bind(SqlValue::Text(value.clone()))?;
            if *case_sensitive {
                Ok(format!("{expr} = {p}"))
            } else {
                Ok(format!("{expr} COLLATE {SKRA_NOCASE_COLLATION} = {p}"))
            }
        }
        Predicate::TextContains {
            column,
            value,
            case_sensitive,
        } => {
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let p = st.bind(SqlValue::Text(value.clone()))?;
            let cs = i64::from(*case_sensitive);
            Ok(format!("skra_contains({expr}, {p}, {cs}) = 1"))
        }
        Predicate::TextStartsWith {
            column,
            value,
            case_sensitive,
        } => {
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let p = st.bind(SqlValue::Text(value.clone()))?;
            let cs = i64::from(*case_sensitive);
            Ok(format!("skra_starts_with({expr}, {p}, {cs}) = 1"))
        }
        Predicate::TextEndsWith {
            column,
            value,
            case_sensitive,
        } => {
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let p = st.bind(SqlValue::Text(value.clone()))?;
            let cs = i64::from(*case_sensitive);
            Ok(format!("skra_ends_with({expr}, {p}, {cs}) = 1"))
        }
        Predicate::TextIn {
            column,
            values,
            case_sensitive,
        } => {
            if values.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            if values.is_empty() {
                return Ok("0".to_owned());
            }
            let expr = text_col_expr(st, table_id, alias, *column)?;
            let mut placeholders = Vec::with_capacity(values.len());
            for v in values {
                placeholders.push(st.bind(SqlValue::Text(v.clone()))?);
            }
            if *case_sensitive {
                Ok(format!("{expr} IN ({})", placeholders.join(", ")))
            } else {
                Ok(format!(
                    "{expr} COLLATE {SKRA_NOCASE_COLLATION} IN ({})",
                    placeholders.join(", ")
                ))
            }
        }

        // --- Ordered / Numeric / Temporal predicates ---
        Predicate::Compare { column, op, value } => {
            compile_ordered_cmp(st, table_id, alias, *column, *op, value, preagg_exprs)
        }
        Predicate::Between {
            column,
            low,
            high,
            inclusive_low,
            inclusive_high,
        } => {
            let low_op = if *inclusive_low {
                CmpOp::Gte
            } else {
                CmpOp::Gt
            };
            let high_op = if *inclusive_high {
                CmpOp::Lte
            } else {
                CmpOp::Lt
            };
            let lo_sql =
                compile_ordered_cmp(st, table_id, alias, *column, low_op, low, preagg_exprs)?;
            let hi_sql =
                compile_ordered_cmp(st, table_id, alias, *column, high_op, high, preagg_exprs)?;
            Ok(format!("({lo_sql}) AND ({hi_sql})"))
        }
        Predicate::InValues { column, values } => {
            if values.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            if values.is_empty() {
                return Ok("0".to_owned());
            }
            let mut parts = Vec::with_capacity(values.len());
            for v in values {
                let eq =
                    compile_ordered_cmp(st, table_id, alias, *column, CmpOp::Eq, v, preagg_exprs)?;
                parts.push(format!("({eq})"));
            }
            Ok(parts.join(" OR "))
        }
        Predicate::RelativeDate { column, range } => {
            let (start_date, end_date) = resolve_date_range(*range, st.ctx)?;
            match column {
                ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => {
                    let expr = sort_key_sql_expr(st, table_id, alias, *column, preagg_exprs)?;
                    let start_ms = start_date.to_utc_day_start_ms(st.ctx.utc_offset_minutes);
                    let end_excl = end_date.to_utc_day_end_exclusive_ms(st.ctx.utc_offset_minutes);
                    let p1 = st.bind(SqlValue::Integer(start_ms))?;
                    let p2 = st.bind(SqlValue::Integer(end_excl))?;
                    Ok(format!("({expr} >= {p1} AND {expr} < {p2})"))
                }
                ColumnRef::User(cid) => {
                    let col = st.active_column(table_id, *cid)?;
                    let cq = validate_physical_ident(&col.physical_name)?;
                    let expr = format!("{alias}.{cq}");
                    match col.field_type {
                        FieldType::Date => {
                            let p1 = st.bind(SqlValue::Text(start_date.to_string()))?;
                            let p2 = st.bind(SqlValue::Text(end_date.to_string()))?;
                            Ok(format!("({expr} >= {p1} AND {expr} <= {p2})"))
                        }
                        FieldType::DateTime => {
                            let start_ms =
                                start_date.to_utc_day_start_ms(st.ctx.utc_offset_minutes);
                            let end_excl =
                                end_date.to_utc_day_end_exclusive_ms(st.ctx.utc_offset_minutes);
                            let p1 = st.bind(SqlValue::Integer(start_ms))?;
                            let p2 = st.bind(SqlValue::Integer(end_excl))?;
                            Ok(format!("({expr} >= {p1} AND {expr} < {p2})"))
                        }
                        other => Err(QueryError::IncompatiblePredicate {
                            detail: format!(
                                "RelativeDate not supported on field type {}",
                                other.as_tag()
                            ),
                        }),
                    }
                }
                ColumnRef::System(SystemColumn::Id) => Err(QueryError::IncompatiblePredicate {
                    detail: "RelativeDate not supported on _id".to_owned(),
                }),
            }
        }

        // --- Boolean ---
        Predicate::BoolIs { column, value } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::Boolean {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "BoolIs requires Boolean column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Integer(i64::from(*value)))?;
            Ok(format!("{alias}.{cq} = {p}"))
        }

        // --- Select / MultiSelect ---
        Predicate::SelectEq { column, option_id } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::SingleSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "SelectEq requires SingleSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Text(option_id.clone()))?;
            Ok(format!("{alias}.{cq} = {p}"))
        }
        Predicate::SelectIn { column, option_ids } => {
            if option_ids.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            if option_ids.is_empty() {
                return Ok("0".to_owned());
            }
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::SingleSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "SelectIn requires SingleSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let mut ph = Vec::with_capacity(option_ids.len());
            for id in option_ids {
                ph.push(st.bind(SqlValue::Text(id.clone()))?);
            }
            Ok(format!("{alias}.{cq} IN ({})", ph.join(", ")))
        }
        Predicate::MultiSelectHasAny { column, option_ids } => {
            if option_ids.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            if option_ids.is_empty() {
                return Ok("0".to_owned());
            }
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::MultiSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "MultiSelectHasAny requires MultiSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let mut ph = Vec::with_capacity(option_ids.len());
            for id in option_ids {
                ph.push(st.bind(SqlValue::Text(id.clone()))?);
            }
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND EXISTS (SELECT 1 FROM json_each({alias}.{cq}) WHERE value IN ({})))",
                ph.join(", ")
            ))
        }
        Predicate::MultiSelectHasAll { column, option_ids } => {
            if option_ids.len() > MAX_IN_LIST_LEN {
                return Err(QueryError::LimitExceeded {
                    limit: "in_list_len",
                    max: MAX_IN_LIST_LEN,
                });
            }
            let mut unique: Vec<String> = option_ids.clone();
            unique.sort();
            unique.dedup();
            if unique.is_empty() {
                return Ok("1".to_owned());
            }
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::MultiSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "MultiSelectHasAll requires MultiSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let mut ph = Vec::with_capacity(unique.len());
            for id in &unique {
                ph.push(st.bind(SqlValue::Text(id.clone()))?);
            }
            let need = st.bind(SqlValue::Integer(
                i64::try_from(unique.len()).unwrap_or(i64::MAX),
            ))?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND (SELECT COUNT(DISTINCT value) FROM json_each({alias}.{cq}) WHERE value IN ({})) = {need})",
                ph.join(", ")
            ))
        }
        Predicate::MultiSelectExact { column, option_ids } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::MultiSelect {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "MultiSelectExact requires MultiSelect column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let mut canonical = option_ids.clone();
            canonical.sort();
            canonical.dedup();
            let json = serde_json::to_string(&canonical)?;
            let p = st.bind(SqlValue::Text(json))?;
            Ok(format!("{alias}.{cq} = {p}"))
        }

        // --- Relations (1:N & M:N, Forward & Reverse) ---
        Predicate::RelationEq {
            relation_id,
            direction,
            target_id,
        } => compile_relation_in(st, table_id, alias, *relation_id, *direction, &[*target_id]),
        Predicate::RelationIn {
            relation_id,
            direction,
            target_ids,
        } => compile_relation_in(st, table_id, alias, *relation_id, *direction, target_ids),
        Predicate::RelationHasAll {
            relation_id,
            direction,
            target_ids,
        } => compile_relation_has_all(st, table_id, alias, *relation_id, *direction, target_ids),
        Predicate::RelationMatches {
            relation_id,
            direction,
            filter,
        } => {
            if rel_depth >= MAX_RELATION_DEPTH {
                return Err(QueryError::LimitExceeded {
                    limit: "relation_depth",
                    max: MAX_RELATION_DEPTH,
                });
            }
            compile_relation_matches(
                st,
                table_id,
                alias,
                *relation_id,
                *direction,
                filter,
                depth,
                rel_depth + 1,
            )
        }

        // --- Attachments ---
        Predicate::HasAttachments { column } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::Attachment {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "HasAttachments requires Attachment column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND json_array_length({alias}.{cq}) > 0)"
            ))
        }
        Predicate::AttachmentCount { column, op, count } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::Attachment {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "AttachmentCount requires Attachment column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Integer(i64::from(*count)))?;
            let op_s = cmp_op_sql(*op);
            Ok(format!(
                "COALESCE(json_array_length({alias}.{cq}), 0) {op_s} {p}"
            ))
        }
        Predicate::AttachmentContainsBlob { column, hash } => {
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::Attachment {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "AttachmentContainsBlob requires Attachment column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Text(hash.to_hex()))?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND EXISTS (SELECT 1 FROM json_each({alias}.{cq}) WHERE value = {p}))"
            ))
        }

        // --- JSON ---
        Predicate::JsonPathExists { column, path } => {
            validate_json_path(path)?;
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::Json {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "JsonPathExists requires Json column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let p = st.bind(SqlValue::Text(path.clone()))?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {p}) IS NOT NULL)"
            ))
        }
        Predicate::JsonPathEq {
            column,
            path,
            value,
        } => {
            validate_json_path(path)?;
            let col = st.active_column(table_id, *column)?;
            if col.field_type != FieldType::Json {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "JsonPathEq requires Json column, got {}",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            let pp = st.bind(SqlValue::Text(path.clone()))?;
            let (target_type, sql_val) = match value {
                serde_json::Value::Null => {
                    return Ok(format!(
                        "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {pp}) = 'null')"
                    ));
                }
                serde_json::Value::Bool(b) => (
                    if *b { "true" } else { "false" },
                    SqlValue::Integer(i64::from(*b)),
                ),
                serde_json::Value::Number(n) => {
                    if let Some(i) = n.as_i64() {
                        ("integer", SqlValue::Integer(i))
                    } else if let Some(f) = n.as_f64().filter(|x| x.is_finite()) {
                        ("real", SqlValue::Real(f))
                    } else {
                        return Err(QueryError::IncompatiblePredicate {
                            detail: "JSON number out of finite i64/f64 range".to_owned(),
                        });
                    }
                }
                serde_json::Value::String(s) => ("text", SqlValue::Text(s.clone())),
                serde_json::Value::Array(_) => {
                    let canon = serde_json::to_string(value)?;
                    let vp = st.bind(SqlValue::Text(canon))?;
                    return Ok(format!(
                        "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {pp}) = 'array' AND json_extract({alias}.{cq}, {pp}) = json({vp}))"
                    ));
                }
                serde_json::Value::Object(_) => {
                    let canon = serde_json::to_string(value)?;
                    let vp = st.bind(SqlValue::Text(canon))?;
                    return Ok(format!(
                        "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {pp}) = 'object' AND json_extract({alias}.{cq}, {pp}) = json({vp}))"
                    ));
                }
            };
            let vp = st.bind(sql_val)?;
            let tp = st.bind(SqlValue::Text(target_type.to_owned()))?;
            Ok(format!(
                "({alias}.{cq} IS NOT NULL AND json_type({alias}.{cq}, {pp}) = {tp} AND json_extract({alias}.{cq}, {pp}) = {vp})"
            ))
        }

        // --- Quarantine & Soft Warnings (`_skra_cell_issues`) ---
        Predicate::HasIssue {
            column,
            severity,
            issue_kind,
        } => {
            let tid_p = st.bind(SqlValue::Blob(table_id.as_bytes().to_vec()))?;
            let mut conds = vec![
                format!("_ci.table_id = {tid_p}"),
                format!("_ci.record_id = {alias}._id"),
            ];
            if let Some(cid) = column {
                let _ = st.active_column(table_id, *cid)?;
                let cp = st.bind(SqlValue::Blob(cid.as_bytes().to_vec()))?;
                conds.push(format!("_ci.column_id = {cp}"));
            }
            if let Some(sev) = severity {
                let sp = st.bind(SqlValue::Text(sev.as_tag().to_owned()))?;
                conds.push(format!("_ci.severity = {sp}"));
            }
            if let Some(ik) = issue_kind {
                let kp = st.bind(SqlValue::Text(ik.as_tag().to_owned()))?;
                conds.push(format!("_ci.issue_kind = {kp}"));
            }
            Ok(format!(
                "EXISTS (SELECT 1 FROM _skra_cell_issues AS _ci WHERE {})",
                conds.join(" AND ")
            ))
        }

        // --- Full-Text Search (FTS5) ---
        Predicate::FullTextMatch { query, columns } => {
            let Some(match_expr) = encode_fts_match(query, Some(table_id)) else {
                return Ok("1".to_owned());
            };
            let mp = st.bind(SqlValue::Text(match_expr))?;
            let tid_p = st.bind(SqlValue::Blob(table_id.as_bytes().to_vec()))?;
            let fts_sub = format!(
                "{alias}._id IN (SELECT _fm.record_id FROM _skra_fts JOIN _skra_fts_map AS _fm ON _fm.fts_rowid = _skra_fts.rowid WHERE _fm.table_id = {tid_p} AND _skra_fts MATCH {mp})"
            );

            // When column-scoped, use FTS5 as fast O(log N) prefilter + verify each term in `columns`.
            if let Some(col_ids) = columns
                && !col_ids.is_empty()
            {
                let terms = extract_plain_search_terms(query);
                let mut scoped_cols: Vec<&ColumnDef> = Vec::with_capacity(col_ids.len());
                for cid in col_ids {
                    let col = st.active_column(table_id, *cid)?;
                    if matches!(
                        col.field_type,
                        FieldType::Relation1ToN
                            | FieldType::RelationManyToMany
                            | FieldType::Attachment
                            | FieldType::Rollup
                            | FieldType::Formula
                    ) {
                        return Err(QueryError::IncompatiblePredicate {
                            detail: format!(
                                "column-scoped FullTextMatch not supported on {}",
                                col.field_type.as_tag()
                            ),
                        });
                    }
                    scoped_cols.push(col);
                }
                let mut term_checks = vec![fts_sub];
                for term in terms {
                    let folded_term = fold_diacritics_lower(&term);
                    let mut per_col: Vec<String> = Vec::new();
                    for col in &scoped_cols {
                        let cq = validate_physical_ident(&col.physical_name)?;
                        match col.field_type {
                            FieldType::SingleSelect => {
                                let matching_ids: Vec<&str> = col
                                    .type_config
                                    .select_options
                                    .iter()
                                    .filter(|o| {
                                        fold_diacritics_lower(&o.label).contains(&folded_term)
                                    })
                                    .map(|o| o.id.as_str())
                                    .collect();
                                if !matching_ids.is_empty() {
                                    let mut ph = Vec::with_capacity(matching_ids.len());
                                    for id in matching_ids {
                                        ph.push(st.bind(SqlValue::Text(id.to_owned()))?);
                                    }
                                    per_col.push(format!("{alias}.{cq} IN ({})", ph.join(", ")));
                                }
                            }
                            FieldType::MultiSelect => {
                                let matching_ids: Vec<&str> = col
                                    .type_config
                                    .select_options
                                    .iter()
                                    .filter(|o| {
                                        fold_diacritics_lower(&o.label).contains(&folded_term)
                                    })
                                    .map(|o| o.id.as_str())
                                    .collect();
                                if !matching_ids.is_empty() {
                                    let mut ph = Vec::with_capacity(matching_ids.len());
                                    for id in matching_ids {
                                        ph.push(st.bind(SqlValue::Text(id.to_owned()))?);
                                    }
                                    per_col.push(format!(
                                        "({alias}.{cq} IS NOT NULL AND EXISTS (SELECT 1 FROM json_each({alias}.{cq}) WHERE value IN ({})))",
                                        ph.join(", ")
                                    ));
                                }
                            }
                            FieldType::Decimal => {
                                let tp = st.bind(SqlValue::Text(term.clone()))?;
                                let sc = i64::from(col.type_config.decimal_scale);
                                per_col.push(format!(
                                    "skra_contains_folded(skra_dec_fmt({alias}.{cq}, {sc}), {tp}) = 1"
                                ));
                            }
                            _ => {
                                let tp = st.bind(SqlValue::Text(term.clone()))?;
                                per_col.push(format!(
                                    "skra_contains_folded(CAST({alias}.{cq} AS TEXT), {tp}) = 1"
                                ));
                            }
                        }
                    }
                    if per_col.is_empty() {
                        return Ok("0".to_owned());
                    }
                    term_checks.push(format!("({})", per_col.join(" OR ")));
                }
                return Ok(term_checks.join(" AND "));
            }

            Ok(fts_sub)
        }
    }
}

fn text_col_expr(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    column: ColumnId,
) -> Result<String, QueryError> {
    let col = st.active_column(table_id, column)?;
    if col.field_type != FieldType::Text {
        return Err(QueryError::IncompatiblePredicate {
            detail: format!(
                "text predicate requires Text column, got {}",
                col.field_type.as_tag()
            ),
        });
    }
    let cq = validate_physical_ident(&col.physical_name)?;
    Ok(format!("{alias}.{cq}"))
}

#[allow(clippy::too_many_lines)]
fn compile_ordered_cmp(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    column: ColumnRef,
    op: CmpOp,
    value: &FilterValue,
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<String, QueryError> {
    match column {
        ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => {
            let expr = sort_key_sql_expr(st, table_id, alias, column, preagg_exprs)?;
            let (FilterValue::DateTime(ms) | FilterValue::Integer(ms)) = value else {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "system timestamp comparison requires DateTime or Integer".to_owned(),
                });
            };
            let p = st.bind(SqlValue::Integer(*ms))?;
            Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
        }
        ColumnRef::System(SystemColumn::Id) => Err(QueryError::IncompatiblePredicate {
            detail: "ordered Compare not supported on _id".to_owned(),
        }),
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if col.field_type == FieldType::Rollup {
                let expr =
                    preagg_exprs
                        .get(&cid)
                        .cloned()
                        .ok_or_else(|| QueryError::InvalidRollup {
                            detail: format!("rollup {cid} missing preagg CTE"),
                        })?;
                let vr = validate_rollup_column(st, table_id, col)?;
                return compile_rollup_cmp(st, &expr, &vr, op, value);
            }

            let cq = validate_physical_ident(&col.physical_name)?;
            let expr = format!("{alias}.{cq}");
            match (col.field_type, value) {
                (FieldType::Integer, FilterValue::Integer(n))
                | (FieldType::DateTime, FilterValue::DateTime(n) | FilterValue::Integer(n))
                | (FieldType::Duration, FilterValue::Duration(n) | FilterValue::Integer(n)) => {
                    let p = st.bind(SqlValue::Integer(*n))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Float, FilterValue::Float(f)) if f.is_finite() => {
                    let p = st.bind(SqlValue::Real(*f))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Float, FilterValue::Integer(n)) => {
                    // Bind as exact SQLite INTEGER so comparisons above 2^53 stay exact.
                    let p = st.bind(SqlValue::Integer(*n))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Decimal, FilterValue::Decimal(d)) => {
                    compile_decimal_i64_cmp(st, &expr, col.type_config.decimal_scale, op, *d)
                }
                (FieldType::Decimal, FilterValue::Integer(n)) => {
                    let d = Decimal::new(i128::from(*n), 0)?;
                    compile_decimal_i64_cmp(st, &expr, col.type_config.decimal_scale, op, d)
                }
                (FieldType::Date, FilterValue::Date(d)) => {
                    let p = st.bind(SqlValue::Text(d.to_string()))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Text, FilterValue::Text(s)) => {
                    let p = st.bind(SqlValue::Text(s.clone()))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                _ => Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "value {value:?} incompatible with column type {}",
                        col.field_type.as_tag()
                    ),
                }),
            }
        }
    }
}

fn compile_rollup_cmp(
    st: &mut CompileState<'_>,
    expr: &str,
    vr: &ValidatedRollup<'_>,
    op: CmpOp,
    value: &FilterValue,
) -> Result<String, QueryError> {
    match vr.config.agg {
        RollupAgg::Count | RollupAgg::CountNonEmpty => {
            let FilterValue::Integer(n) = value else {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "Count rollup comparison requires Integer".to_owned(),
                });
            };
            let p = st.bind(SqlValue::Integer(*n))?;
            Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
        }
        RollupAgg::Sum | RollupAgg::Avg => {
            let tc = vr.target_col.ok_or_else(|| QueryError::InvalidRollup {
                detail: "missing target col".to_owned(),
            })?;
            match (tc.field_type, value) {
                (FieldType::Float, FilterValue::Float(f)) if f.is_finite() => {
                    let p = st.bind(SqlValue::Real(*f))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (
                    FieldType::Integer | FieldType::Duration,
                    FilterValue::Integer(n) | FilterValue::Duration(n),
                ) => {
                    let p =
                        st.bind(SqlValue::Blob(encode_order_preserving_i128(i128::from(*n))))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Decimal, FilterValue::Decimal(d)) => {
                    compile_decimal_i128_blob_cmp(st, expr, tc.type_config.decimal_scale, op, *d)
                }
                (FieldType::Decimal, FilterValue::Integer(n)) => {
                    let d = Decimal::new(i128::from(*n), 0)?;
                    compile_decimal_i128_blob_cmp(st, expr, tc.type_config.decimal_scale, op, d)
                }
                _ => Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "value {value:?} incompatible with rollup target {}",
                        tc.field_type.as_tag()
                    ),
                }),
            }
        }
        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
            let tc = vr.target_col.ok_or_else(|| QueryError::InvalidRollup {
                detail: "missing target col".to_owned(),
            })?;
            match (tc.field_type, value) {
                (FieldType::Integer, FilterValue::Integer(n))
                | (FieldType::DateTime, FilterValue::DateTime(n) | FilterValue::Integer(n))
                | (FieldType::Duration, FilterValue::Duration(n) | FilterValue::Integer(n)) => {
                    let p = st.bind(SqlValue::Integer(*n))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Decimal, FilterValue::Decimal(d)) => {
                    compile_decimal_i64_cmp(st, expr, tc.type_config.decimal_scale, op, *d)
                }
                (FieldType::Float, FilterValue::Float(f)) if f.is_finite() => {
                    let p = st.bind(SqlValue::Real(*f))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Date, FilterValue::Date(d)) => {
                    let p = st.bind(SqlValue::Text(d.to_string()))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                (FieldType::Text, FilterValue::Text(s)) => {
                    let p = st.bind(SqlValue::Text(s.clone()))?;
                    Ok(format!("{expr} {} {p}", cmp_op_sql(op)))
                }
                _ => Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "value {value:?} incompatible with rollup {}",
                        tc.field_type.as_tag()
                    ),
                }),
            }
        }
        RollupAgg::LookupList => Err(QueryError::IncompatiblePredicate {
            detail: "ordered Compare not supported on LookupList rollup".to_owned(),
        }),
    }
}

/// Exact mathematical boundary conversion for `x * 10^(-col_scale) <op> target` where `x: i64`.
fn compile_decimal_i64_cmp(
    st: &mut CompileState<'_>,
    expr: &str,
    col_scale: u8,
    op: CmpOp,
    target: Decimal,
) -> Result<String, QueryError> {
    let (eff_op, bound_i128) = match exact_decimal_threshold(col_scale, op, target) {
        DecimalThreshold::AlwaysFalse => return Ok("0".to_owned()),
        DecimalThreshold::AlwaysTrueIfNotNull => return Ok(format!("{expr} IS NOT NULL")),
        DecimalThreshold::Compare(o, b) => (o, b),
    };

    if bound_i128 > i128::from(i64::MAX) {
        return Ok(match eff_op {
            CmpOp::Lt | CmpOp::Lte | CmpOp::Ne => format!("{expr} IS NOT NULL"),
            CmpOp::Eq | CmpOp::Gt | CmpOp::Gte => "0".to_owned(),
        });
    }
    if bound_i128 < i128::from(i64::MIN) {
        return Ok(match eff_op {
            CmpOp::Gt | CmpOp::Gte | CmpOp::Ne => format!("{expr} IS NOT NULL"),
            CmpOp::Eq | CmpOp::Lt | CmpOp::Lte => "0".to_owned(),
        });
    }
    let bound_i64 = i64::try_from(bound_i128).unwrap_or(i64::MAX);
    let p = st.bind(SqlValue::Integer(bound_i64))?;
    Ok(format!("{expr} {} {p}", cmp_op_sql(eff_op)))
}

/// Exact mathematical boundary conversion for 16-byte order-preserving `i128` `BLOB` rollups.
fn compile_decimal_i128_blob_cmp(
    st: &mut CompileState<'_>,
    expr: &str,
    col_scale: u8,
    op: CmpOp,
    target: Decimal,
) -> Result<String, QueryError> {
    match exact_decimal_threshold(col_scale, op, target) {
        DecimalThreshold::AlwaysFalse => Ok("0".to_owned()),
        DecimalThreshold::AlwaysTrueIfNotNull => Ok(format!("{expr} IS NOT NULL")),
        DecimalThreshold::Compare(eff_op, bound) => {
            let p = st.bind(SqlValue::Blob(encode_order_preserving_i128(bound)))?;
            Ok(format!("{expr} {} {p}", cmp_op_sql(eff_op)))
        }
    }
}

enum DecimalThreshold {
    AlwaysFalse,
    AlwaysTrueIfNotNull,
    Compare(CmpOp, i128),
}

fn exact_decimal_threshold(col_scale: u8, op: CmpOp, target: Decimal) -> DecimalThreshold {
    let cs = col_scale.min(MAX_DECIMAL_SCALE);
    let ts = target.scale().min(MAX_DECIMAL_SCALE);
    if ts <= cs {
        let factor = 10_i128.pow(u32::from(cs - ts));
        match target.mantissa().checked_mul(factor) {
            Some(exact) => DecimalThreshold::Compare(op, exact),
            None => {
                if target.mantissa() > 0 {
                    match op {
                        CmpOp::Lt | CmpOp::Lte | CmpOp::Ne => DecimalThreshold::AlwaysTrueIfNotNull,
                        CmpOp::Eq | CmpOp::Gt | CmpOp::Gte => DecimalThreshold::AlwaysFalse,
                    }
                } else {
                    match op {
                        CmpOp::Gt | CmpOp::Gte | CmpOp::Ne => DecimalThreshold::AlwaysTrueIfNotNull,
                        CmpOp::Eq | CmpOp::Lt | CmpOp::Lte => DecimalThreshold::AlwaysFalse,
                    }
                }
            }
        }
    } else {
        let factor = 10_i128.pow(u32::from(ts - cs));
        let q = target.mantissa().div_euclid(factor);
        let r = target.mantissa().rem_euclid(factor);
        if r == 0 {
            DecimalThreshold::Compare(op, q)
        } else {
            // Strictly between `q` and `q + 1`:
            match op {
                CmpOp::Eq => DecimalThreshold::AlwaysFalse,
                CmpOp::Ne => DecimalThreshold::AlwaysTrueIfNotNull,
                CmpOp::Lt | CmpOp::Lte => DecimalThreshold::Compare(CmpOp::Lte, q),
                CmpOp::Gt | CmpOp::Gte => match q.checked_add(1) {
                    Some(next) => DecimalThreshold::Compare(CmpOp::Gte, next),
                    None => DecimalThreshold::AlwaysFalse,
                },
            }
        }
    }
}

// --- Relation Filter Subqueries ---

fn compile_relation_in(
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

fn compile_relation_has_all(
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
fn compile_relation_matches(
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

// --- Sort & Keyset Pagination Compilation ---

fn validate_sort_column(
    st: &CompileState<'_>,
    table_id: TableId,
    clause: &SortClause,
) -> Result<(), QueryError> {
    match clause.column {
        ColumnRef::System(_) => {
            if clause.case_insensitive {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "case_insensitive sort only supported on Text columns".to_owned(),
                });
            }
            Ok(())
        }
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if !col.field_type.has_physical_column() || col.field_type == FieldType::Formula {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!("cannot sort on column type {}", col.field_type.as_tag()),
                });
            }
            if clause.case_insensitive && col.field_type != FieldType::Text {
                return Err(QueryError::IncompatiblePredicate {
                    detail: "case_insensitive sort only supported on Text columns".to_owned(),
                });
            }
            if col.field_type == FieldType::Rollup {
                let vr = validate_rollup_column(st, table_id, col)?;
                if matches!(vr.config.agg, RollupAgg::LookupList) {
                    return Err(QueryError::IncompatiblePredicate {
                        detail: "cannot sort on LookupList rollup".to_owned(),
                    });
                }
            }
            Ok(())
        }
    }
}

fn sort_key_sql_expr(
    st: &CompileState<'_>,
    table_id: TableId,
    alias: &str,
    col_ref: ColumnRef,
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<String, QueryError> {
    match col_ref {
        ColumnRef::System(sys) => Ok(system_col_sql(alias, sys)),
        ColumnRef::User(cid) => {
            if let Some(rollup_expr) = preagg_exprs.get(&cid) {
                return Ok(rollup_expr.clone());
            }
            let col = st.active_column(table_id, cid)?;
            if col.field_type == FieldType::Rollup {
                return Err(QueryError::InvalidRollup {
                    detail: format!("rollup {cid} cannot be evaluated in this context"),
                });
            }
            if !col.field_type.has_physical_column() || col.field_type == FieldType::Formula {
                return Err(QueryError::IncompatiblePredicate {
                    detail: format!(
                        "column type {} cannot be referenced directly as a scalar column",
                        col.field_type.as_tag()
                    ),
                });
            }
            let cq = validate_physical_ident(&col.physical_name)?;
            Ok(format!("{alias}.{cq}"))
        }
    }
}

fn system_col_sql(alias: &str, sys: SystemColumn) -> String {
    match sys {
        SystemColumn::Id => format!("{alias}._id"),
        SystemColumn::CreatedAt => format!("{alias}._created_at"),
        SystemColumn::UpdatedAt => format!("{alias}._updated_at"),
    }
}

/// Compiles exact keyset cursor predicate in Horner form (with B-Tree tuple fast-path when safe).
#[allow(clippy::too_many_lines)]
fn compile_keyset_predicate(
    st: &mut CompileState<'_>,
    table_id: TableId,
    alias: &str,
    exec_sort: &[SortClause],
    cursor_vals: &[CellValue],
    preagg_exprs: &HashMap<ColumnId, String>,
) -> Result<String, QueryError> {
    if exec_sort.is_empty() || exec_sort.len() != cursor_vals.len() {
        return Err(QueryError::InvalidCursor {
            reason: "sort_key_count_mismatch",
        });
    }

    // Encode every cursor value to its exact SQLite representation.
    let mut exprs: Vec<String> = Vec::with_capacity(exec_sort.len());
    let mut encoded_vals: Vec<SqlValue> = Vec::with_capacity(exec_sort.len());
    for (clause, val) in exec_sort.iter().zip(cursor_vals.iter()) {
        exprs.push(sort_key_sql_expr(
            st,
            table_id,
            alias,
            clause.column,
            preagg_exprs,
        )?);
        encoded_vals.push(encode_cursor_cell(st, table_id, clause.column, val)?);
    }

    // B-Tree index seek fast-path: safe iff all cursor values are non-null, directions are
    // uniform, no custom collations are needed, and no nullable key uses `NULLS LAST`
    // (because SQL row-value comparisons evaluate to UNKNOWN on NULL and would drop
    // trailing NULL rows that sort AFTER non-null keys under `NULLS LAST`).
    let all_non_null = encoded_vals.iter().all(|v| !matches!(v, SqlValue::Null));
    let first_dir = exec_sort[0].direction;
    let uniform_dir = exec_sort.iter().all(|s| s.direction == first_dir);
    let no_custom_coll = exec_sort.iter().all(|s| !s.case_insensitive);
    let tuple_null_safe = exec_sort
        .iter()
        .all(|s| s.column == ColumnRef::System(SystemColumn::Id) || s.nulls == NullsOrder::First);

    if all_non_null && uniform_dir && no_custom_coll && tuple_null_safe {
        let op = match first_dir {
            SortDirection::Asc => ">",
            SortDirection::Desc => "<",
        };
        if exec_sort.len() == 1 {
            let p = st.bind(encoded_vals.remove(0))?;
            return Ok(format!("{} {op} {p}", exprs[0]));
        }
        let mut ph = Vec::with_capacity(encoded_vals.len());
        for v in encoded_vals {
            ph.push(st.bind(v)?);
        }
        return Ok(format!("({}) {op} ({})", exprs.join(", "), ph.join(", ")));
    }

    // General nested Horner form handling arbitrary mixed directions, NULLS FIRST/LAST,
    // NULL cursor values, and COLLATE SKRA_NOCASE.
    let mut acc: Option<String> = None;
    for i in (0..exec_sort.len()).rev() {
        let clause = &exec_sort[i];
        let expr = &exprs[i];
        let val = &encoded_vals[i];
        let coll = if clause.case_insensitive {
            format!(" COLLATE {SKRA_NOCASE_COLLATION}")
        } else {
            String::new()
        };
        let strict_op = match clause.direction {
            SortDirection::Asc => ">",
            SortDirection::Desc => "<",
        };

        let (eq_cond, gt_cond): (String, Option<String>) = if matches!(val, SqlValue::Null) {
            let eq = format!("{expr} IS NULL");
            let gt = match clause.nulls {
                NullsOrder::First => Some(format!("{expr} IS NOT NULL")),
                NullsOrder::Last => None, // Nothing sorts strictly after NULL under NULLS LAST.
            };
            (eq, gt)
        } else {
            let p_eq = st.bind(val.clone())?;
            let eq = format!("{expr}{coll} = {p_eq}");
            let p_gt = st.bind(val.clone())?;
            let gt = match clause.nulls {
                NullsOrder::First => format!("{expr}{coll} {strict_op} {p_gt}"),
                NullsOrder::Last => {
                    format!("({expr}{coll} {strict_op} {p_gt} OR {expr} IS NULL)")
                }
            };
            (eq, Some(gt))
        };

        acc = match (gt_cond, acc) {
            (Some(gt), None) => Some(gt),
            (None, None) => Some("0".to_owned()),
            (None, Some(rest)) => Some(format!("({eq_cond} AND ({rest}))")),
            (Some(gt), Some(rest)) => Some(format!("(({gt}) OR ({eq_cond} AND ({rest})))")),
        };
    }

    Ok(acc.unwrap_or_else(|| "1".to_owned()))
}

fn encode_cursor_cell(
    st: &CompileState<'_>,
    table_id: TableId,
    col_ref: ColumnRef,
    val: &CellValue,
) -> Result<SqlValue, QueryError> {
    if col_ref == ColumnRef::System(SystemColumn::Id) {
        return match val {
            CellValue::Relation(rid) => Ok(SqlValue::Blob(rid.as_bytes().to_vec())),
            _ => Err(QueryError::InvalidCursor {
                reason: "invalid_id_cursor_value",
            }),
        };
    }
    if val.is_null() {
        return Ok(SqlValue::Null);
    }
    match col_ref {
        ColumnRef::System(SystemColumn::Id) => Err(QueryError::InvalidCursor {
            reason: "invalid_id_cursor_value",
        }),
        ColumnRef::System(SystemColumn::CreatedAt | SystemColumn::UpdatedAt) => match val {
            CellValue::DateTime(ms) | CellValue::Integer(ms) => Ok(SqlValue::Integer(*ms)),
            _ => Err(QueryError::InvalidCursor {
                reason: "invalid_timestamp_cursor_value",
            }),
        },
        ColumnRef::User(cid) => {
            let col = st.active_column(table_id, cid)?;
            if col.field_type == FieldType::Rollup {
                let vr = validate_rollup_column(st, table_id, col)?;
                return encode_rollup_cursor_cell(&vr, val);
            }
            encode_cell_value(val, col.field_type, &col.type_config).map_err(|_| {
                QueryError::InvalidCursor {
                    reason: "cursor_value_type_mismatch",
                }
            })
        }
    }
}

fn encode_rollup_cursor_cell(
    vr: &ValidatedRollup<'_>,
    val: &CellValue,
) -> Result<SqlValue, QueryError> {
    match vr.config.agg {
        RollupAgg::Count | RollupAgg::CountNonEmpty => match val {
            CellValue::Integer(n) => Ok(SqlValue::Integer(*n)),
            _ => Err(QueryError::InvalidCursor {
                reason: "invalid_rollup_count_cursor",
            }),
        },
        RollupAgg::Sum | RollupAgg::Avg => {
            let tc = vr.target_col.ok_or(QueryError::InvalidCursor {
                reason: "missing_rollup_target",
            })?;
            match (tc.field_type, val) {
                (FieldType::Float, CellValue::Float(f)) if f.is_finite() => Ok(SqlValue::Real(*f)),
                (
                    FieldType::Integer | FieldType::Duration,
                    CellValue::Integer(n) | CellValue::Duration(n),
                ) => Ok(SqlValue::Blob(encode_order_preserving_i128(i128::from(*n)))),
                (FieldType::Integer | FieldType::Duration, CellValue::Decimal(d))
                    if d.scale() == 0 =>
                {
                    Ok(SqlValue::Blob(encode_order_preserving_i128(d.mantissa())))
                }
                (FieldType::Decimal, CellValue::Decimal(d)) => {
                    let rescaled = d.rescale_exact(tc.type_config.decimal_scale).map_err(|_| {
                        QueryError::InvalidCursor {
                            reason: "invalid_rollup_decimal_cursor",
                        }
                    })?;
                    Ok(SqlValue::Blob(encode_order_preserving_i128(
                        rescaled.mantissa(),
                    )))
                }
                _ => Err(QueryError::InvalidCursor {
                    reason: "invalid_rollup_sum_cursor",
                }),
            }
        }
        RollupAgg::Min | RollupAgg::Max | RollupAgg::LookupSingle => {
            let tc = vr.target_col.ok_or(QueryError::InvalidCursor {
                reason: "missing_rollup_target",
            })?;
            encode_cell_value(val, tc.field_type, &tc.type_config).map_err(|_| {
                QueryError::InvalidCursor {
                    reason: "invalid_rollup_scalar_cursor",
                }
            })
        }
        RollupAgg::LookupList => Err(QueryError::InvalidCursor {
            reason: "unsupported_list_cursor",
        }),
    }
}

const fn cmp_op_sql(op: CmpOp) -> &'static str {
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
    use super::*;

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
}
