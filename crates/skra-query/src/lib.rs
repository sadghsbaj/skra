//! Parameterized SQL query compiler, keyset pagination, exact `i128` aggregations,
//! 2-mode Rollups, global FTS5 search, and deterministic EN/DE Quick-Filter & Find Mode parser.

pub mod compiler;
mod cursor;
pub mod error;
pub mod executor;
mod executor_helpers;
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
    compile_find_form, parse_quick_filter, parse_smart_date,
};
pub use skra_model::MAX_PAGE_SIZE;
pub use sqlite_ext::{
    SKRA_NOCASE_COLLATION, cmp_unicode_nocase, div_round_half_to_even, register_query_extensions,
};
