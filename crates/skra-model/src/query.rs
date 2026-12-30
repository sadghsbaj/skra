//! Platform-agnostic Query IR: filters, sorting, keyset pagination, grouping/aggregations,
//! rollups, and Find Mode criteria.
//!
//! All types are pure `Serialize`/`Deserialize` structures with zero SQLite dependencies so
//! they can be shared across `skra-storage`, `skra-query`, `skra-ffi`, saved views, and UIs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::command::{IssueKind, IssueSeverity};
use crate::decimal::Decimal;
use crate::ids::{BlobHash, ColumnId, RecordId, RelationId, TableId};
use crate::value::{CellValue, IsoDate, Weekday, finite_f64};

/// Hard upper bound on rows returned in a single virtualized viewport window.
pub const MAX_PAGE_SIZE: u16 = 500;

/// Supported built-in locale tags for deterministic date/number/query parsing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Locale {
    /// English (`en`).
    #[default]
    En,
    /// German (`de`).
    De,
}

impl Locale {
    /// Parses a BCP-47 prefix (`"de"`, `"de-DE"`, `"en"`, `"en-US"`) into a [`Locale`].
    #[must_use]
    pub fn from_tag(tag: &str) -> Self {
        let lower = tag.trim().to_ascii_lowercase();
        if lower == "de" || lower.starts_with("de-") || lower.starts_with("de_") {
            Self::De
        } else {
            Self::En
        }
    }

    /// Default first day of week for this locale.
    #[must_use]
    pub const fn default_week_start(self) -> Weekday {
        match self {
            Self::De => Weekday::Mon,
            Self::En => Weekday::Sun,
        }
    }
}

/// Explicit, deterministic evaluation context injected into every query and parser call.
///
/// Queries must never rely on SQLite's `date('now')` so results are timezone-accurate
/// and 100% reproducible in tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryContext {
    /// Current wall-clock UTC timestamp in milliseconds since UNIX epoch.
    pub now_utc_ms: i64,
    /// Current local calendar date in the user's timezone.
    pub local_today: IsoDate,
    /// User timezone offset from UTC in minutes (e.g., `+60` for CET, `+120` for CEST).
    pub utc_offset_minutes: i16,
    /// First day of the week used for `this week` / `next week` / `last week`.
    pub week_start: Weekday,
    /// Active parsing locale (`en` or `de`).
    pub locale: Locale,
}

impl QueryContext {
    /// Convenience constructor deriving `week_start` from `locale`.
    #[must_use]
    pub const fn new(
        now_utc_ms: i64,
        local_today: IsoDate,
        utc_offset_minutes: i16,
        locale: Locale,
    ) -> Self {
        Self {
            now_utc_ms,
            local_today,
            utc_offset_minutes,
            week_start: locale.default_week_start(),
            locale,
        }
    }
}

/// Built-in physical system columns present on every user table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemColumn {
    /// 16-byte UUIDv7 primary key (`_id`).
    Id,
    /// Creation timestamp in UTC ms (`_created_at`).
    CreatedAt,
    /// Last modification timestamp in UTC ms (`_updated_at`).
    UpdatedAt,
}

/// Reference to either a user-defined column or a built-in system column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "scope", content = "id", rename_all = "snake_case")]
pub enum ColumnRef {
    /// User-defined column from `_skra_columns`.
    User(ColumnId),
    /// Built-in system column (`_id`, `_created_at`, `_updated_at`).
    System(SystemColumn),
}

/// Comparison operator for ordered/numeric/temporal predicates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmpOp {
    /// `=`
    Eq,
    /// `!=`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Lte,
    /// `>`
    Gt,
    /// `>=`
    Gte,
}

/// Direction when traversing a relation from the queried table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationDirection {
    /// Queried table is `relation.source_table_id` -> traverse to `target_table_id`.
    Forward,
    /// Queried table is `relation.target_table_id` -> traverse to `source_table_id`.
    Reverse,
}

/// Relative or explicit calendar date specification resolved against [`QueryContext`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelativeDateSpec {
    /// `local_today`.
    Today,
    /// `local_today - 1 day`.
    Yesterday,
    /// `local_today + 1 day`.
    Tomorrow,
    /// Current calendar week (`[week_start, week_start + 6]`).
    ThisWeek,
    /// Next calendar week.
    NextWeek,
    /// Previous calendar week.
    LastWeek,
    /// Current calendar month.
    ThisMonth,
    /// Next calendar month.
    NextMonth,
    /// Previous calendar month.
    LastMonth,
    /// Current calendar year.
    ThisYear,
    /// Next calendar year.
    NextYear,
    /// Previous calendar year.
    LastYear,
    /// Inclusive rolling forward window `[local_today, local_today + days]`.
    NextDays {
        /// Number of days forward.
        days: u32,
    },
    /// Inclusive rolling backward window `[local_today - days, local_today]`.
    LastDays {
        /// Number of days backward.
        days: u32,
    },
    /// Single exact calendar date.
    ExactDate {
        /// Calendar date.
        date: IsoDate,
    },
    /// Inclusive calendar date range `[start, end]`.
    DateRange {
        /// Inclusive start date.
        start: IsoDate,
        /// Inclusive end date.
        end: IsoDate,
    },
}

/// Typed literal value used in ordered filter predicates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum FilterValue {
    /// 64-bit signed integer.
    Integer(i64),
    /// Exact fixed-point decimal.
    Decimal(Decimal),
    /// Finite IEEE-754 double.
    Float(#[serde(with = "finite_f64")] f64),
    /// Calendar date.
    Date(IsoDate),
    /// UTC timestamp in milliseconds.
    DateTime(i64),
    /// Duration in milliseconds.
    Duration(i64),
    /// UTF-8 text.
    Text(String),
}

/// Typed leaf predicate inside a [`FilterExpr`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Predicate {
    /// Matches rows where `column IS NULL`.
    IsNull {
        /// Target column.
        column: ColumnRef,
    },
    /// Matches rows where `column IS NOT NULL`.
    IsNotNull {
        /// Target column.
        column: ColumnRef,
    },
    /// Matches rows where `column` is `NULL`, `""`, `"[]"`, or has 0 active M:N links.
    IsEmpty {
        /// Target column.
        column: ColumnRef,
    },
    /// Inverse of [`Predicate::IsEmpty`].
    IsNotEmpty {
        /// Target column.
        column: ColumnRef,
    },

    /// Exact text equality (Unicode case-insensitive when `case_sensitive == false`).
    TextEq {
        /// Target text column.
        column: ColumnId,
        /// Comparison string.
        value: String,
        /// Case-sensitivity toggle.
        #[serde(default)]
        case_sensitive: bool,
    },
    /// Substring match (no SQL `LIKE` wildcard surprises).
    TextContains {
        /// Target text column.
        column: ColumnId,
        /// Substring needle.
        value: String,
        /// Case-sensitivity toggle.
        #[serde(default)]
        case_sensitive: bool,
    },
    /// Prefix match.
    TextStartsWith {
        /// Target text column.
        column: ColumnId,
        /// Prefix needle.
        value: String,
        /// Case-sensitivity toggle.
        #[serde(default)]
        case_sensitive: bool,
    },
    /// Suffix match.
    TextEndsWith {
        /// Target text column.
        column: ColumnId,
        /// Suffix needle.
        value: String,
        /// Case-sensitivity toggle.
        #[serde(default)]
        case_sensitive: bool,
    },
    /// Set membership for text values.
    TextIn {
        /// Target text column.
        column: ColumnId,
        /// Candidate values.
        values: Vec<String>,
        /// Case-sensitivity toggle.
        #[serde(default)]
        case_sensitive: bool,
    },

    /// Ordered comparison on numeric, temporal, system timestamp, or numeric rollup columns.
    Compare {
        /// Target column.
        column: ColumnRef,
        /// Comparison operator.
        op: CmpOp,
        /// Literal threshold.
        value: FilterValue,
    },
    /// Range predicate (`low <= col <= high` with configurable inclusivity).
    Between {
        /// Target column.
        column: ColumnRef,
        /// Lower bound.
        low: FilterValue,
        /// Upper bound.
        high: FilterValue,
        /// Whether `low` is inclusive.
        #[serde(default = "default_true")]
        inclusive_low: bool,
        /// Whether `high` is inclusive.
        #[serde(default = "default_true")]
        inclusive_high: bool,
    },
    /// Ordered set membership (`col IN (...)`).
    InValues {
        /// Target column.
        column: ColumnRef,
        /// Candidate values.
        values: Vec<FilterValue>,
    },
    /// Calendar date / datetime range resolved against [`QueryContext`].
    RelativeDate {
        /// Target `Date`, `DateTime`, or system timestamp column.
        column: ColumnRef,
        /// Relative or explicit date window.
        range: RelativeDateSpec,
    },

    /// Boolean equality (`0` / `1`).
    BoolIs {
        /// Target boolean column.
        column: ColumnId,
        /// Expected boolean value.
        value: bool,
    },

    /// `SingleSelect` exact option ID match.
    SelectEq {
        /// Target `SingleSelect` column.
        column: ColumnId,
        /// Stable option ID.
        option_id: String,
    },
    /// `SingleSelect` membership across multiple option IDs.
    SelectIn {
        /// Target `SingleSelect` column.
        column: ColumnId,
        /// Stable option IDs.
        option_ids: Vec<String>,
    },
    /// `MultiSelect` contains at least one of `option_ids`.
    MultiSelectHasAny {
        /// Target `MultiSelect` column.
        column: ColumnId,
        /// Candidate option IDs.
        option_ids: Vec<String>,
    },
    /// `MultiSelect` contains every option in `option_ids`.
    MultiSelectHasAll {
        /// Target `MultiSelect` column.
        column: ColumnId,
        /// Required option IDs.
        option_ids: Vec<String>,
    },
    /// `MultiSelect` equals `option_ids` exactly (order-independent).
    MultiSelectExact {
        /// Target `MultiSelect` column.
        column: ColumnId,
        /// Exact option ID set.
        option_ids: Vec<String>,
    },

    /// Relation (1:N or M:N, forward or reverse) links to `target_id`.
    RelationEq {
        /// Target relation definition.
        relation_id: RelationId,
        /// Traversal direction from the queried table.
        direction: RelationDirection,
        /// Related record ID.
        target_id: RecordId,
    },
    /// Relation links to at least one record in `target_ids`.
    RelationIn {
        /// Target relation definition.
        relation_id: RelationId,
        /// Traversal direction.
        direction: RelationDirection,
        /// Candidate related record IDs.
        target_ids: Vec<RecordId>,
    },
    /// M:N or reverse 1:N relation links to ALL records in `target_ids`.
    RelationHasAll {
        /// Target relation definition.
        relation_id: RelationId,
        /// Traversal direction.
        direction: RelationDirection,
        /// Required related record IDs.
        target_ids: Vec<RecordId>,
    },
    /// At least one active related record satisfies the nested `filter`.
    RelationMatches {
        /// Target relation definition.
        relation_id: RelationId,
        /// Traversal direction.
        direction: RelationDirection,
        /// Nested filter evaluated on the remote table.
        filter: Box<FilterExpr>,
    },

    /// `Attachment` column has at least 1 attached blob.
    HasAttachments {
        /// Target attachment column.
        column: ColumnId,
    },
    /// `Attachment` count comparison.
    AttachmentCount {
        /// Target attachment column.
        column: ColumnId,
        /// Comparison operator.
        op: CmpOp,
        /// Expected count.
        count: u32,
    },
    /// `Attachment` list contains a specific content-addressed BLAKE3 hash.
    AttachmentContainsBlob {
        /// Target attachment column.
        column: ColumnId,
        /// Required blob hash.
        hash: BlobHash,
    },

    /// `Json` column contains a value at strict `JSONPath` `$.a.b[0]`.
    JsonPathExists {
        /// Target JSON column.
        column: ColumnId,
        /// Strict `JSONPath` expression.
        path: String,
    },
    /// `Json` column value at strict `JSONPath` equals `value`.
    JsonPathEq {
        /// Target JSON column.
        column: ColumnId,
        /// Strict `JSONPath` expression.
        path: String,
        /// Expected JSON scalar/object/array value.
        value: serde_json::Value,
    },

    /// Matches records having an open entry in `_skra_cell_issues` (quarantine / warning).
    HasIssue {
        /// Optional column scope.
        #[serde(default)]
        column: Option<ColumnId>,
        /// Optional severity filter (`Quarantine` or `Warning`).
        #[serde(default)]
        severity: Option<IssueSeverity>,
        /// Optional issue kind filter.
        #[serde(default)]
        issue_kind: Option<IssueKind>,
    },

    /// Full-text search backed by FTS5 (`_skra_fts`), optionally narrowed to `columns`.
    FullTextMatch {
        /// Raw user search phrase/terms (safely escaped by the compiler).
        query: String,
        /// Optional subset of text/select columns to restrict matches to.
        #[serde(default)]
        columns: Option<Vec<ColumnId>>,
    },
}

const fn default_true() -> bool {
    true
}

/// Composable boolean filter AST compiled to 100% parameterized SQL.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "snake_case")]
pub enum FilterExpr {
    /// Logical conjunction (empty list evaluates to `TRUE`).
    And(Vec<FilterExpr>),
    /// Logical disjunction (empty list evaluates to `FALSE`).
    Or(Vec<FilterExpr>),
    /// 2-valued logical negation (compiled as `NOT COALESCE(<inner>, 0)`).
    Not(Box<FilterExpr>),
    /// Typed leaf predicate.
    Predicate(Predicate),
}

/// Sort direction for a [`SortClause`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    /// Ascending order.
    #[default]
    Asc,
    /// Descending order.
    Desc,
}

impl SortDirection {
    /// Returns the opposite direction (used for backward keyset pagination).
    #[must_use]
    pub const fn invert(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }
}

/// Placement of `NULL` values relative to non-null values in sort order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NullsOrder {
    /// `NULL`s sort before non-null values.
    First,
    /// `NULL`s sort after non-null values (default UX convention).
    #[default]
    Last,
}

impl NullsOrder {
    /// Returns the opposite null placement (used for backward keyset pagination).
    #[must_use]
    pub const fn invert(self) -> Self {
        match self {
            Self::First => Self::Last,
            Self::Last => Self::First,
        }
    }
}

/// Single sort key inside [`QuerySpec::sort`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortClause {
    /// Target column.
    pub column: ColumnRef,
    /// Ascending vs. descending.
    #[serde(default)]
    pub direction: SortDirection,
    /// `NULLS FIRST` vs. `NULLS LAST`.
    #[serde(default)]
    pub nulls: NullsOrder,
    /// Unicode case-insensitive ordering (valid on `Text` columns).
    #[serde(default)]
    pub case_insensitive: bool,
}

/// Keyset pagination direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageDirection {
    /// Fetch rows strictly after `cursor` (or from the beginning when `cursor` is `None`).
    #[default]
    Forward,
    /// Fetch rows strictly before `cursor` (returned in forward display order).
    Backward,
}

/// Opaque, integrity-tagged keyset pagination cursor.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OpaqueCursor(pub String);

/// Bounded keyset pagination parameters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaginationSpec {
    /// Optional exclusive boundary cursor from a previous page.
    #[serde(default)]
    pub cursor: Option<OpaqueCursor>,
    /// Forward vs. backward window traversal.
    #[serde(default)]
    pub direction: PageDirection,
    /// Requested page size (clamped to `1..=MAX_PAGE_SIZE`).
    pub limit: u16,
}

impl Default for PaginationSpec {
    fn default() -> Self {
        Self {
            cursor: None,
            direction: PageDirection::Forward,
            limit: 100,
        }
    }
}

impl PaginationSpec {
    /// Returns the effective limit clamped to `1..=MAX_PAGE_SIZE`.
    #[must_use]
    pub const fn effective_limit(&self) -> u16 {
        if self.limit == 0 {
            1
        } else if self.limit > MAX_PAGE_SIZE {
            MAX_PAGE_SIZE
        } else {
            self.limit
        }
    }
}

/// Optional row-count strategy for paginated queries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CountMode {
    /// Skip counting altogether (fastest O(log N) viewport scrolling).
    #[default]
    None,
    /// Exact `COUNT(*)` over the filtered table.
    Exact,
    /// Bounded count (`LIMIT max + 1`) reporting `"max+"` without full table scans.
    ExactCapped {
        /// Maximum rows to count before reporting `capped = true`.
        max: u64,
    },
}

/// Complete typed query specification for paginated table views.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuerySpec {
    /// Target logical table.
    pub table_id: TableId,
    /// Projected columns (`None` = all active physical + rollup columns).
    #[serde(default)]
    pub columns: Option<Vec<ColumnId>>,
    /// Optional boolean filter AST.
    #[serde(default)]
    pub filter: Option<FilterExpr>,
    /// Ordered list of sort keys (`_id ASC` tie-breaker appended automatically).
    #[serde(default)]
    pub sort: Vec<SortClause>,
    /// Bounded keyset pagination parameters.
    #[serde(default)]
    pub pagination: PaginationSpec,
    /// Optional row count calculation mode.
    #[serde(default)]
    pub count_mode: CountMode,
    /// Whether to include soft-deleted rows (default `false`).
    #[serde(default)]
    pub include_deleted: bool,
    /// Whether to eagerly attach open `_skra_cell_issues` for each returned row.
    #[serde(default)]
    pub include_cell_issues: bool,
}

impl QuerySpec {
    /// Creates a default active-record [`QuerySpec`] targeting `table_id`.
    #[must_use]
    pub const fn new(table_id: TableId) -> Self {
        Self {
            table_id,
            columns: None,
            filter: None,
            sort: Vec::new(),
            pagination: PaginationSpec {
                limit: 100,
                cursor: None,
                direction: PageDirection::Forward,
            },
            count_mode: CountMode::None,
            include_deleted: false,
            include_cell_issues: false,
        }
    }
}

/// Calendar bucketing granularity for `GROUP BY` on date/timestamp columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateBucket {
    /// `YYYY-MM-DD`
    Day,
    /// ISO week bucket (`YYYY-Www` starting on `context.week_start`).
    Week,
    /// `YYYY-MM`
    Month,
    /// `YYYY-Qq`
    Quarter,
    /// `YYYY`
    Year,
}

/// Single grouping key inside [`AggregateSpec::group_by`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GroupByClause {
    /// Target column to group on.
    pub column: ColumnRef,
    /// Optional calendar bucket for `Date` / `DateTime` / system timestamp columns.
    #[serde(default)]
    pub date_bucket: Option<DateBucket>,
}

/// Aggregation function computed per group (or over the whole filtered table).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "fn", content = "column", rename_all = "snake_case")]
pub enum AggregateFunc {
    /// Total matching rows (`COUNT(*)`).
    CountRows,
    /// Rows where `column` is non-empty.
    CountNonEmpty(ColumnRef),
    /// Rows where `column` is empty (`NULL`, `""`, `"[]"`).
    EmptyCount(ColumnRef),
    /// Percentage (`0.00..=100.00` exact `Decimal` scale 2) of non-empty cells.
    FilledPercent(ColumnRef),
    /// Exact `i128` sum (`Decimal`/`Integer`/`Duration`) or `Float` sum.
    Sum(ColumnRef),
    /// Exact half-to-even `Decimal` average or `Float` average.
    Avg(ColumnRef),
    /// Minimum non-null value.
    Min(ColumnRef),
    /// Maximum non-null value.
    Max(ColumnRef),
}

/// Named aggregate expression inside [`AggregateSpec::aggregates`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AggregateClause {
    /// Output key in the aggregate result map.
    pub alias: String,
    /// Aggregation function.
    pub func: AggregateFunc,
}

/// Sort target for grouped aggregate results.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "by", content = "key", rename_all = "snake_case")]
pub enum AggregateSortTarget {
    /// Sort by the `n`-th `group_by` key.
    GroupKey(usize),
    /// Sort by an aggregate output alias.
    Aggregate(String),
}

/// Sort key for [`AggregateSpec::sort`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AggregateSortClause {
    /// Group key or aggregate alias to sort by.
    pub target: AggregateSortTarget,
    /// Ascending vs. descending.
    #[serde(default)]
    pub direction: SortDirection,
    /// `NULLS FIRST` vs. `NULLS LAST`.
    #[serde(default)]
    pub nulls: NullsOrder,
}

/// Specification for grouped aggregations and table footer summaries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AggregateSpec {
    /// Target logical table.
    pub table_id: TableId,
    /// Optional pre-aggregation filter AST.
    #[serde(default)]
    pub filter: Option<FilterExpr>,
    /// `0..=4` grouping columns (`0` produces a single table-summary row).
    #[serde(default)]
    pub group_by: Vec<GroupByClause>,
    /// `1..=16` aggregate metrics to compute.
    pub aggregates: Vec<AggregateClause>,
    /// Optional ordering of grouped result buckets.
    #[serde(default)]
    pub sort: Vec<AggregateSortClause>,
    /// Optional upper bound on returned groups (clamped to `1..=MAX_PAGE_SIZE`).
    #[serde(default)]
    pub limit: Option<u16>,
    /// Whether to include soft-deleted rows (default `false`).
    #[serde(default)]
    pub include_deleted: bool,
}

/// Typed result value for an aggregate or rollup computation (overflow-safe `i128` integers).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum AggregateValue {
    /// SQL `NULL` (e.g., `SUM`/`MIN`/`MAX`/`AVG` over zero non-null values).
    Null,
    /// Unsigned row/item count.
    Count(u64),
    /// Exact `i128` integer sum (never overflows `i64`).
    Integer(i128),
    /// Exact fixed-point decimal (zero `f64` drift).
    Decimal(Decimal),
    /// Finite IEEE-754 float.
    Float(#[serde(with = "finite_f64")] f64),
    /// Calendar date (`MIN`/`MAX`).
    Date(IsoDate),
    /// UTC timestamp in milliseconds (`MIN`/`MAX`).
    DateTime(i64),
    /// Duration in milliseconds (`MIN`/`MAX`).
    Duration(i64),
    /// Text scalar (`MIN`/`MAX` / lookup).
    Text(String),
    /// Bounded list of looked-up cell values (`RollupAgg::LookupList`).
    List(Vec<CellValue>),
}

/// Aggregation mode for a [`crate::FieldType::Rollup`] column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollupAgg {
    /// Count of active related records (`target_column_id` must be `None`).
    Count,
    /// Count of related records where `target_column_id` is non-empty.
    CountNonEmpty,
    /// Exact `i128` `Decimal`/`Integer`/`Duration` sum or `Float` sum.
    Sum,
    /// Exact half-to-even `Decimal` average or `Float` average.
    Avg,
    /// Minimum non-null value across related records.
    Min,
    /// Maximum non-null value across related records.
    Max,
    /// Single-value lookup (forward 1:N scalar or first related record by `_id ASC`).
    LookupSingle,
    /// Ordered list of up to 50 values across related records.
    LookupList,
}

/// Declarative rollup configuration embedded inside `TypeConfig.rollup`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RollupConfig {
    /// Relation to traverse.
    pub relation_id: RelationId,
    /// Traversal direction from the owning table.
    pub direction: RelationDirection,
    /// Target column on the remote table (`None` only for [`RollupAgg::Count`]).
    #[serde(default)]
    pub target_column_id: Option<ColumnId>,
    /// Aggregation or lookup mode.
    pub agg: RollupAgg,
    /// Optional filter applied to related rows before aggregation.
    #[serde(default)]
    pub filter: Option<Box<FilterExpr>>,
}

/// Single criteria row in FileMaker-style Find Mode ("Query by Form").
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindFormRow {
    /// When `true`, records matching this row are excluded (`AND NOT`).
    #[serde(default)]
    pub omit: bool,
    /// Per-column raw operator expressions (e.g., `">500"`, `"10..50"`, `"heute..+7d"`, `"!"`).
    #[serde(default)]
    pub criteria: BTreeMap<ColumnId, String>,
}

/// Structured Find Mode request compiled into a typed [`FilterExpr`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindFormRequest {
    /// Target logical table.
    pub table_id: TableId,
    /// Ordered sequence of positive and omit criteria rows.
    pub rows: Vec<FindFormRow>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_spec_roundtrips_json_cleanly() -> Result<(), Box<dyn std::error::Error>> {
        let tid = TableId::new_v7();
        let cid = ColumnId::new_v7();
        let spec = QuerySpec {
            table_id: tid,
            columns: Some(vec![cid]),
            filter: Some(FilterExpr::And(vec![
                FilterExpr::Predicate(Predicate::Compare {
                    column: ColumnRef::User(cid),
                    op: CmpOp::Gt,
                    value: FilterValue::Decimal(Decimal::new(1050, 2)?),
                }),
                FilterExpr::Not(Box::new(FilterExpr::Predicate(Predicate::IsEmpty {
                    column: ColumnRef::User(cid),
                }))),
            ])),
            sort: vec![SortClause {
                column: ColumnRef::User(cid),
                direction: SortDirection::Desc,
                nulls: NullsOrder::Last,
                case_insensitive: false,
            }],
            pagination: PaginationSpec {
                cursor: None,
                direction: PageDirection::Forward,
                limit: 50,
            },
            count_mode: CountMode::ExactCapped { max: 10_000 },
            include_deleted: false,
            include_cell_issues: true,
        };
        let json = serde_json::to_string(&spec)?;
        let back: QuerySpec = serde_json::from_str(&json)?;
        assert_eq!(spec, back);
        Ok(())
    }
}
