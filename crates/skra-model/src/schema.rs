//! Schema definitions: field types, configurations, constraints, relations, and catalog snapshots.

use serde::{Deserialize, Serialize};

use crate::decimal::DEFAULT_DECIMAL_SCALE;
use crate::exchange::ImportProfileDef;
use crate::ids::{ColumnId, RelationId, SchemaVersion, ScriptId, TableId};
use crate::names::{ApiName, DisplayName};
use crate::query::{RelationDirection, RollupConfig};
use crate::value::CellValue;
use crate::views::{DashboardDef, ViewDef};

/// Semantic field type of a logical Skra column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    /// UTF-8 text (with optional semantic subtype in [`TypeConfig`]).
    Text,
    /// 64-bit signed integer.
    Integer,
    /// Exact fixed-point decimal (stored as scaled SQLite `INTEGER`).
    Decimal,
    /// IEEE-754 finite double-precision floating-point number.
    Float,
    /// Boolean flag (`0` / `1`).
    Boolean,
    /// Calendar date (`YYYY-MM-DD`, timezone-independent).
    Date,
    /// UTC timestamp in milliseconds since UNIX epoch.
    DateTime,
    /// Signed duration in milliseconds.
    Duration,
    /// Single choice referencing a stable [`SelectOption::id`].
    SingleSelect,
    /// Multiple choices referencing stable [`SelectOption::id`] values.
    MultiSelect,
    /// Direct 1:N / N:1 foreign-key link to another table.
    Relation1ToN,
    /// Many-to-many link backed by a dedicated join table `r_<hex32>`.
    RelationManyToMany,
    /// Attachment list referencing content-addressed BLAKE3 hashes in `_skra_blobs`.
    Attachment,
    /// Validated JSON payload.
    Json,
    /// Computed formula column (evaluated in M3 via QuickJS-ng DAG).
    Formula,
    /// Aggregated rollup over a relation (evaluated in M2).
    Rollup,
}

impl FieldType {
    /// Returns the canonical `snake_case` tag persisted in `_skra_columns.field_type`.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Integer => "integer",
            Self::Decimal => "decimal",
            Self::Float => "float",
            Self::Boolean => "boolean",
            Self::Date => "date",
            Self::DateTime => "date_time",
            Self::Duration => "duration",
            Self::SingleSelect => "single_select",
            Self::MultiSelect => "multi_select",
            Self::Relation1ToN => "relation_1_to_n",
            Self::RelationManyToMany => "relation_many_to_many",
            Self::Attachment => "attachment",
            Self::Json => "json",
            Self::Formula => "formula",
            Self::Rollup => "rollup",
        }
    }

    /// Parses a [`FieldType`] from its persisted `snake_case` tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "text" => Some(Self::Text),
            "integer" => Some(Self::Integer),
            "decimal" => Some(Self::Decimal),
            "float" => Some(Self::Float),
            "boolean" => Some(Self::Boolean),
            "date" => Some(Self::Date),
            "date_time" => Some(Self::DateTime),
            "duration" => Some(Self::Duration),
            "single_select" => Some(Self::SingleSelect),
            "multi_select" => Some(Self::MultiSelect),
            "relation_1_to_n" => Some(Self::Relation1ToN),
            "relation_many_to_many" => Some(Self::RelationManyToMany),
            "attachment" => Some(Self::Attachment),
            "json" => Some(Self::Json),
            "formula" => Some(Self::Formula),
            "rollup" => Some(Self::Rollup),
            _ => None,
        }
    }

    /// Returns whether this field type occupies a physical column on `t_<hex32>`.
    #[must_use]
    pub const fn has_physical_column(self) -> bool {
        !matches!(self, Self::RelationManyToMany)
    }

    /// Returns the SQLite `STRICT` storage type keyword for physical columns.
    #[must_use]
    pub const fn sqlite_strict_type(self) -> Option<&'static str> {
        match self {
            Self::Text
            | Self::Date
            | Self::SingleSelect
            | Self::MultiSelect
            | Self::Attachment
            | Self::Json => Some("TEXT"),
            Self::Integer | Self::Decimal | Self::Boolean | Self::DateTime | Self::Duration => {
                Some("INTEGER")
            }
            Self::Float => Some("REAL"),
            Self::Relation1ToN => Some("BLOB"),
            Self::Formula | Self::Rollup => Some("ANY"),
            Self::RelationManyToMany => None,
        }
    }
}

/// Optional semantic subtype for [`FieldType::Text`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSubtype {
    /// Plain single- or multi-line text.
    #[default]
    Plain,
    /// Markdown-formatted text.
    Markdown,
    /// Email address.
    Email,
    /// Web URL.
    Url,
    /// Phone number.
    Phone,
    /// Barcode / QR payload.
    Barcode,
}

/// A selectable option for `SingleSelect` and `MultiSelect` fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectOption {
    /// Stable option identifier persisted in cell values (immune to label renames).
    pub id: String,
    /// User-facing label.
    pub label: String,
    /// Optional semantic M3 color token name.
    #[serde(default)]
    pub color_token: Option<String>,
}

/// Concrete scalar/JSON storage type produced by a [`FieldType::Formula`] column.
///
/// Declaring the output type ensures materialized formula columns map deterministically
/// to typed SQLite storage, keyset cursors, `ORDER BY`, `Decimal` aggregates, and `.d.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormulaResultType {
    /// UTF-8 text string.
    Text,
    /// 64-bit signed integer.
    Integer,
    /// Exact fixed-point decimal (scaled by `FormulaConfig::decimal_scale`).
    Decimal,
    /// IEEE-754 finite double-precision floating-point number.
    Float,
    /// Boolean flag (`0` / `1`).
    Boolean,
    /// Calendar date (`YYYY-MM-DD`).
    Date,
    /// UTC timestamp in milliseconds since UNIX epoch.
    DateTime,
    /// Signed duration in milliseconds.
    Duration,
    /// Validated JSON value.
    Json,
}

impl FormulaResultType {
    /// Converts this formula output type to its corresponding scalar [`FieldType`].
    #[must_use]
    pub const fn to_field_type(self) -> FieldType {
        match self {
            Self::Text => FieldType::Text,
            Self::Integer => FieldType::Integer,
            Self::Decimal => FieldType::Decimal,
            Self::Float => FieldType::Float,
            Self::Boolean => FieldType::Boolean,
            Self::Date => FieldType::Date,
            Self::DateTime => FieldType::DateTime,
            Self::Duration => FieldType::Duration,
            Self::Json => FieldType::Json,
        }
    }

    /// Returns the canonical `snake_case` tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        self.to_field_type().as_tag()
    }

    /// Parses a [`FormulaResultType`] from its `snake_case` tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "text" => Some(Self::Text),
            "integer" => Some(Self::Integer),
            "decimal" => Some(Self::Decimal),
            "float" => Some(Self::Float),
            "boolean" => Some(Self::Boolean),
            "date" => Some(Self::Date),
            "date_time" => Some(Self::DateTime),
            "duration" => Some(Self::Duration),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

/// Resolved static dependency edge recorded for a [`FieldType::Formula`] column.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FormulaDep {
    /// Dependency on a column in the same table (`row.<api_name>`).
    LocalColumn {
        /// Referenced local column.
        column_id: ColumnId,
    },
    /// Dependency on a 1-hop related table column (`row.<rel>.<col>` or `rel.<rel>`).
    RelationColumn {
        /// Traversed relation.
        relation_id: RelationId,
        /// Traversal direction from the formula's owning table.
        direction: RelationDirection,
        /// Target table reached by the relation.
        remote_table_id: TableId,
        /// Specific remote column (`None` means link existence / row-set membership).
        #[serde(default)]
        remote_column_id: Option<ColumnId>,
    },
}

/// Configuration for a [`FieldType::Formula`] column stored inside [`TypeConfig::formula`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormulaConfig {
    /// Strict-mode JavaScript expression evaluated against `(row, rel, ctx)`.
    pub source: String,
    /// Declared result type controlling SQLite encoding, query operators, and `.d.ts`.
    pub result_type: FormulaResultType,
    /// Fractional digit scale (`0..=6`) when `result_type == FormulaResultType::Decimal`.
    #[serde(default = "default_decimal_scale")]
    pub decimal_scale: u8,
    /// `true` when static analysis detected non-deterministic/time-dependent calls (`today()`, `now()`).
    /// Volatile formulas are never materialized and are evaluated on-demand for viewport rows only.
    #[serde(default)]
    pub volatile: bool,
    /// Statically resolved dependency edges used for DAG cycle checks, incremental recalc, and schema guards.
    #[serde(default)]
    pub dependencies: Vec<FormulaDep>,
}

/// Classification of a persisted database script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptKind {
    /// Manually triggered action script (button / command palette / CLI).
    Action,
    /// Automatically fired record lifecycle trigger.
    Trigger,
}

impl ScriptKind {
    /// Returns the persisted catalog tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Action => "action",
            Self::Trigger => "trigger",
        }
    }

    /// Parses a [`ScriptKind`] from its persisted catalog tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "action" => Some(Self::Action),
            "trigger" => Some(Self::Trigger),
            _ => None,
        }
    }
}

/// Record lifecycle event firing a [`ScriptKind::Trigger`] script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerEvent {
    /// Fires after a record is inserted inside the same transaction.
    AfterInsert,
    /// Fires after a record is updated inside the same transaction.
    AfterUpdate,
    /// Fires after a record is soft-deleted inside the same transaction.
    AfterSoftDelete,
}

impl TriggerEvent {
    /// Returns the persisted catalog tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::AfterInsert => "after_insert",
            Self::AfterUpdate => "after_update",
            Self::AfterSoftDelete => "after_soft_delete",
        }
    }

    /// Parses a [`TriggerEvent`] from its persisted catalog tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "after_insert" => Some(Self::AfterInsert),
            "after_update" => Some(Self::AfterUpdate),
            "after_soft_delete" => Some(Self::AfterSoftDelete),
            _ => None,
        }
    }
}

/// Trust state enforced before executing Stage-2 action or trigger scripts (ADR-0004).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptTrust {
    /// Explicitly trusted by the local user; eligible to execute.
    Trusted,
    /// Imported / unreviewed script; execution is refused until explicitly trusted.
    Untrusted,
}

impl ScriptTrust {
    /// Returns the persisted catalog tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
        }
    }

    /// Parses a [`ScriptTrust`] from its persisted catalog tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "trusted" => Some(Self::Trusted),
            "untrusted" => Some(Self::Untrusted),
            _ => None,
        }
    }
}

/// Metadata definition of a persisted Stage-2 action script or trigger in `_skra_scripts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptDef {
    /// Stable UUIDv7 script identifier.
    pub id: ScriptId,
    /// Optional owning table (required for triggers; optional for database-wide actions).
    #[serde(default)]
    pub table_id: Option<TableId>,
    /// Stable script identifier.
    pub api_name: ApiName,
    /// User-facing label.
    pub display_name: DisplayName,
    /// Action vs. Trigger.
    pub kind: ScriptKind,
    /// Lifecycle event (present iff `kind == ScriptKind::Trigger`).
    #[serde(default)]
    pub trigger_event: Option<TriggerEvent>,
    /// JavaScript source body.
    pub source: String,
    /// Security trust state (`Untrusted` scripts cannot execute).
    pub trust_state: ScriptTrust,
    /// Whether the script is enabled.
    pub enabled: bool,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Last modification timestamp (UTC ms).
    pub updated_at: i64,
    /// Soft-archive timestamp (`None` when active).
    pub archived_at: Option<i64>,
}

/// Field-type-specific configuration serialized into `_skra_columns.type_config_json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TypeConfig {
    /// Semantic subtype for `Text` columns.
    #[serde(default)]
    pub text_subtype: TextSubtype,
    /// Fractional digit scale (`0..=6`) for `Decimal` columns.
    #[serde(default = "default_decimal_scale")]
    pub decimal_scale: u8,
    /// Optional ISO-4217 currency code (e.g. `"EUR"`, `"USD"`) for `Decimal` display.
    #[serde(default)]
    pub currency_code: Option<String>,
    /// Optional IANA timezone hint for `DateTime` formatting.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Configured options for `SingleSelect` / `MultiSelect`.
    #[serde(default)]
    pub select_options: Vec<SelectOption>,
    /// Target table for `Relation1ToN` / `RelationManyToMany`.
    #[serde(default)]
    pub target_table_id: Option<TableId>,
    /// Relation ID linking this column to `_skra_relations`.
    #[serde(default)]
    pub relation_id: Option<RelationId>,
    /// Legacy expression source field kept for backward-compatible JSON deserialization.
    #[serde(default)]
    pub formula_source: Option<String>,
    /// Structured formula configuration for `Formula` columns (M2b).
    #[serde(default)]
    pub formula: Option<FormulaConfig>,
    /// Rollup configuration for `Rollup` columns (evaluated in M2).
    #[serde(default)]
    pub rollup: Option<RollupConfig>,
}

const fn default_decimal_scale() -> u8 {
    DEFAULT_DECIMAL_SCALE
}

impl Default for TypeConfig {
    fn default() -> Self {
        Self {
            text_subtype: TextSubtype::Plain,
            decimal_scale: DEFAULT_DECIMAL_SCALE,
            currency_code: None,
            timezone: None,
            select_options: Vec::new(),
            target_table_id: None,
            relation_id: None,
            formula_source: None,
            formula: None,
            rollup: None,
        }
    }
}

/// Enforcement level for column validation rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Enforcement {
    /// Violating mutations are rejected and rolled back.
    Hard,
    /// Violating mutations commit and record a warning in `_skra_cell_issues`.
    Soft,
}

/// Optional range bound paired with its [`Enforcement`] policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundRule {
    /// Canonical string representation of the bound (`i64`, `Decimal`, `f64`, or `YYYY-MM-DD`).
    pub value: String,
    /// Hard vs. soft enforcement.
    pub enforcement: Enforcement,
}

/// Optional maximum text length rule paired with its [`Enforcement`] policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaxLengthRule {
    /// Maximum allowed character count.
    pub max_chars: usize,
    /// Hard vs. soft enforcement.
    pub enforcement: Enforcement,
}

/// Optional regular expression rule paired with its [`Enforcement`] policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegexRule {
    /// Regular expression pattern.
    pub pattern: String,
    /// Hard vs. soft enforcement.
    pub enforcement: Enforcement,
}

/// Declarative per-column validation rules stored in `_skra_columns.constraints_json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnConstraints {
    /// Disallow null (and empty strings for `Text`).
    #[serde(default)]
    pub required: Option<Enforcement>,
    /// Enforce uniqueness among non-null values on active (non-deleted) records.
    #[serde(default)]
    pub unique: Option<Enforcement>,
    /// Optional minimum value rule.
    #[serde(default)]
    pub min_value: Option<BoundRule>,
    /// Optional maximum value rule.
    #[serde(default)]
    pub max_value: Option<BoundRule>,
    /// Optional maximum character length rule (for `Text`).
    #[serde(default)]
    pub max_length: Option<MaxLengthRule>,
    /// Optional regular expression rule (for `Text`).
    #[serde(default)]
    pub regex: Option<RegexRule>,
}

/// Structural relation kind distinguishing loose references, owned compositions, and M:N links.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    /// Loose 1:N / N:1 reference (e.g., Customer -> Project).
    Reference1ToN,
    /// Owned parent-child composition (e.g., Invoice -> `InvoiceItems`).
    Composition1ToN,
    /// Many-to-many link backed by a dedicated join table `r_<hex32>`.
    ManyToMany,
}

impl RelationKind {
    /// Returns the persisted catalog tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Reference1ToN => "reference_1_to_n",
            Self::Composition1ToN => "composition_1_to_n",
            Self::ManyToMany => "many_to_many",
        }
    }

    /// Parses a [`RelationKind`] from its persisted catalog tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "reference_1_to_n" => Some(Self::Reference1ToN),
            "composition_1_to_n" => Some(Self::Composition1ToN),
            "many_to_many" => Some(Self::ManyToMany),
            _ => None,
        }
    }
}

/// Referential behavior enforced on both soft-delete and hard purge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnDeletePolicy {
    /// Block deletion while any active child record references the target.
    Restrict,
    /// Clear the foreign-key cell to `NULL` on active child records.
    SetNull,
    /// Recursively soft-delete (or purge) child records.
    Cascade,
}

impl OnDeletePolicy {
    /// Returns the persisted catalog tag.
    #[must_use]
    pub const fn as_tag(self) -> &'static str {
        match self {
            Self::Restrict => "restrict",
            Self::SetNull => "set_null",
            Self::Cascade => "cascade",
        }
    }

    /// Parses an [`OnDeletePolicy`] from its persisted catalog tag.
    #[must_use]
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "restrict" => Some(Self::Restrict),
            "set_null" => Some(Self::SetNull),
            "cascade" => Some(Self::Cascade),
            _ => None,
        }
    }

    /// Returns the SQLite `ON DELETE` clause corresponding to this policy.
    #[must_use]
    pub const fn sqlite_clause(self) -> &'static str {
        match self {
            Self::Restrict => "RESTRICT",
            Self::SetNull => "SET NULL",
            Self::Cascade => "CASCADE",
        }
    }
}

/// Metadata definition of a logical table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableDef {
    /// Stable UUIDv7 table identifier.
    pub id: TableId,
    /// Stable physical SQLite name (`t_<hex32>`).
    pub physical_name: String,
    /// Stable script / `.d.ts` identifier.
    pub api_name: ApiName,
    /// User-facing label.
    pub display_name: DisplayName,
    /// Optional description.
    pub description: String,
    /// Display ordering weight.
    pub sort_order: i64,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Last modification timestamp (UTC ms).
    pub updated_at: i64,
    /// Soft-archive timestamp (`None` when active).
    pub archived_at: Option<i64>,
}

/// Metadata definition of a logical column.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnDef {
    /// Stable UUIDv7 column identifier.
    pub id: ColumnId,
    /// Owning table identifier.
    pub table_id: TableId,
    /// Stable physical SQLite column name (`c_<hex32>`).
    pub physical_name: String,
    /// Stable script / `.d.ts` identifier.
    pub api_name: ApiName,
    /// User-facing label.
    pub display_name: DisplayName,
    /// Semantic field type.
    pub field_type: FieldType,
    /// Type-specific settings.
    pub type_config: TypeConfig,
    /// Hard/soft validation constraints.
    pub constraints: ColumnConstraints,
    /// Optional default value applied on insert when omitted.
    pub default_value: Option<CellValue>,
    /// Display ordering weight.
    pub sort_order: i64,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Last modification timestamp (UTC ms).
    pub updated_at: i64,
    /// Soft-archive timestamp (`None` when active).
    pub archived_at: Option<i64>,
}

/// Metadata definition of a relation between two tables.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationDef {
    /// Stable UUIDv7 relation identifier.
    pub id: RelationId,
    /// Table holding the relation column (or source of M:N).
    pub source_table_id: TableId,
    /// Column representing this relation on `source_table_id`.
    pub source_column_id: ColumnId,
    /// Referenced target table.
    pub target_table_id: TableId,
    /// Reference, composition, or many-to-many.
    pub kind: RelationKind,
    /// Physical join-table name (`r_<hex32>`) when `kind == RelationKind::ManyToMany`.
    pub join_table_name: Option<String>,
    /// Referential integrity rule on delete.
    pub on_delete: OnDeletePolicy,
    /// Optional reverse API identifier on `target_table_id`.
    pub reverse_api_name: Option<ApiName>,
    /// Optional reverse display label on `target_table_id`.
    pub reverse_display_name: Option<DisplayName>,
    /// Creation timestamp (UTC ms).
    pub created_at: i64,
    /// Soft-archive timestamp (`None` when active).
    pub archived_at: Option<i64>,
}

/// Point-in-time snapshot of the logical database catalog.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CatalogSnapshot {
    /// Current logical schema version.
    pub schema_version: SchemaVersion,
    /// All tables (active and archived).
    pub tables: Vec<TableDef>,
    /// All columns (active and archived).
    pub columns: Vec<ColumnDef>,
    /// All relations (active and archived).
    pub relations: Vec<RelationDef>,
    /// All persisted Stage-2 action scripts and triggers (active and archived).
    #[serde(default)]
    pub scripts: Vec<ScriptDef>,
    /// All persisted table views (Engine v5).
    #[serde(default)]
    pub views: Vec<ViewDef>,
    /// All persisted dashboards (Engine v5).
    #[serde(default)]
    pub dashboards: Vec<DashboardDef>,
    /// All persisted import profiles (Engine v5).
    #[serde(default)]
    pub import_profiles: Vec<ImportProfileDef>,
}
