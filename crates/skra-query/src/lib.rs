//! Parameterized SQL query compiler, keyset pagination, exact `i128` aggregations,
//! 2-mode Rollups, global FTS5 search, and deterministic EN/DE Quick-Filter & Find Mode parser.

pub mod compiler;
mod cursor;
pub mod error;
pub mod executor;
pub mod fts_query;
pub mod parser;
pub mod sqlite_ext;
mod volatile;

pub use compiler::{
    CompiledAggregateQuery, CompiledPageQuery, MAX_AGGREGATES, MAX_FILTER_DEPTH, MAX_FILTER_NODES,
    MAX_GROUP_BY_COLS, MAX_IN_LIST_LEN, MAX_RELATION_DEPTH, MAX_ROLLUP_LOOKUP_LIST,
    MAX_ROLLUPS_PER_QUERY, MAX_SORT_CLAUSES, MAX_SQL_PARAMS, compile_aggregate_query,
    compile_page_query, resolve_date_range,
};
pub use error::QueryError;
pub use executor::{
    AggregateGroup, AggregateResult, GlobalSearchHit, QueryCancelToken, QueryCount, QueryEngine,
    QueryOptions, QueryPage, QueryRow,
};
pub use fts_query::encode_fts_match;
pub use parser::{
    HighlightSpan, MAX_QUERY_INPUT_BYTES, ParseHint, ParsedQuery, ResolvedChip, SpanKind,
    compile_find_form, parse_quick_filter,
};
pub use skra_model::MAX_PAGE_SIZE;
pub use sqlite_ext::{
    SKRA_NOCASE_COLLATION, cmp_unicode_nocase, div_round_half_to_even, register_query_extensions,
};

use skra_model::RecordId;

/// Bounded keyset-pagination request designed for coarse-grained UI/FFI transfers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRequest {
    /// Optional exclusive cursor pointing to the last record of the previous window.
    pub after: Option<RecordId>,
    /// Requested page size (clamped to `1..=MAX_PAGE_SIZE`).
    limit: u16,
}

impl PageRequest {
    /// Creates a bounded [`PageRequest`], clamping `limit` into `1..=MAX_PAGE_SIZE`.
    #[must_use]
    pub const fn new(after: Option<RecordId>, limit: u16) -> Self {
        let clamped = if limit == 0 {
            1
        } else if limit > MAX_PAGE_SIZE {
            MAX_PAGE_SIZE
        } else {
            limit
        };
        Self {
            after,
            limit: clamped,
        }
    }

    /// Returns the effective bounded page size.
    #[must_use]
    pub const fn limit(&self) -> u16 {
        self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_request_clamps_bounds() {
        assert_eq!(PageRequest::new(None, 0).limit(), 1);
        assert_eq!(PageRequest::new(None, 120).limit(), 120);
        assert_eq!(PageRequest::new(None, 5_000).limit(), MAX_PAGE_SIZE);
    }
}
