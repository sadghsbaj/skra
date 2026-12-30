//! Lexically disjoint dual addressing (`api_name` vs. UUIDv7) with fail-closed collision checks.
//!
//! Because UUIDv7 strings always contain hyphens (`xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`) while
//! [`ApiName`] strictly permits `[a-z][a-z0-9_]*` (no hyphens), the two address namespaces are
//! 100% lexically disjoint. Writes never implicitly match `display_name`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use skra_model::{
    ApiName, CatalogSnapshot, CellValue, ColumnDef, ColumnId, DashboardDef, DashboardId,
    ImportProfileDef, ImportProfileId, RelationDef, RelationId, ScriptDef, ScriptId, TableDef,
    TableId, ViewDef, ViewId,
};
use uuid::Uuid;

use crate::error::{ApiError, ApiErrorCode};

/// Dual entity reference accepting either a canonical UUIDv7 string or a stable `api_name`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EntityRef<Id> {
    /// Stable 128-bit UUIDv7 identifier.
    Id(Id),
    /// Stable `snake_case` `api_name` identifier.
    ApiName(ApiName),
}

impl<Id> EntityRef<Id>
where
    Id: FromStr,
{
    /// Parses a wire string as either UUIDv7 (`Id`) or `ApiName`.
    ///
    /// # Errors
    /// Returns [`ApiError`] (`SKRA_INVALID_INPUT`) if `raw` is neither a valid UUID nor a valid `ApiName`.
    pub fn parse_wire(raw: &str) -> Result<Self, ApiError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ApiError::new(
                ApiErrorCode::InvalidInput,
                "entity reference must not be empty",
            ));
        }
        if trimmed.contains('-') || Uuid::parse_str(trimmed).is_ok() {
            let id = Id::from_str(trimmed).map_err(|_| {
                ApiError::new(
                    ApiErrorCode::InvalidInput,
                    format!("invalid UUID entity reference `{trimmed}`"),
                )
            })?;
            return Ok(Self::Id(id));
        }
        let api_name = ApiName::new(trimmed).map_err(|_| {
            ApiError::new(
                ApiErrorCode::InvalidInput,
                format!(
                    "entity reference `{trimmed}` is neither a valid UUIDv7 nor a valid api_name"
                ),
            )
        })?;
        Ok(Self::ApiName(api_name))
    }
}

impl<Id: fmt::Display> fmt::Display for EntityRef<Id> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => write!(f, "{id}"),
            Self::ApiName(name) => f.write_str(name.as_str()),
        }
    }
}

impl<Id: fmt::Display> Serialize for EntityRef<Id> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de, Id> Deserialize<'de> for EntityRef<Id>
where
    Id: FromStr,
{
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse_wire(&raw).map_err(|e| de::Error::custom(e.message))
    }
}

/// Stateless resolver mapping dual [`EntityRef`] inputs against a [`CatalogSnapshot`].
pub struct CatalogResolver<'a> {
    catalog: &'a CatalogSnapshot,
}

impl<'a> CatalogResolver<'a> {
    /// Creates a new resolver over `catalog`.
    #[must_use]
    pub const fn new(catalog: &'a CatalogSnapshot) -> Self {
        Self { catalog }
    }

    /// Resolves a table by UUIDv7 or `api_name` (active tables preferred; archived matched by ID).
    ///
    /// # Errors
    /// Returns `SKRA_TABLE_NOT_FOUND` if missing or `SKRA_AMBIGUOUS_REFERENCE` if duplicate `api_name`.
    pub fn resolve_table(&self, reference: &EntityRef<TableId>) -> Result<&'a TableDef, ApiError> {
        match reference {
            EntityRef::Id(id) => {
                self.catalog
                    .tables
                    .iter()
                    .find(|t| &t.id == id)
                    .ok_or_else(|| {
                        ApiError::new(
                            ApiErrorCode::TableNotFound,
                            format!("table not found: {id}"),
                        )
                        .with_param("table_id", id.to_string())
                    })
            }
            EntityRef::ApiName(name) => {
                let mut active: Vec<&TableDef> = self
                    .catalog
                    .tables
                    .iter()
                    .filter(|t| t.archived_at.is_none() && t.api_name.as_str() == name.as_str())
                    .collect();
                if active.len() == 1 {
                    return Ok(active.remove(0));
                }
                if active.len() > 1 {
                    return Err(ApiError::new(
                        ApiErrorCode::AmbiguousReference,
                        format!("ambiguous table api_name `{}`", name.as_str()),
                    ));
                }
                Err(ApiError::new(
                    ApiErrorCode::TableNotFound,
                    format!("active table not found: `{}`", name.as_str()),
                )
                .with_param("table", name.as_str()))
            }
        }
    }

    /// Resolves a column on `table_id` by UUIDv7 or `api_name`.
    ///
    /// # Errors
    /// Returns `SKRA_COLUMN_NOT_FOUND` or `SKRA_AMBIGUOUS_REFERENCE`.
    pub fn resolve_column(
        &self,
        table_id: TableId,
        reference: &EntityRef<ColumnId>,
    ) -> Result<&'a ColumnDef, ApiError> {
        match reference {
            EntityRef::Id(id) => self
                .catalog
                .columns
                .iter()
                .find(|c| c.table_id == table_id && &c.id == id)
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::ColumnNotFound,
                        format!("column {id} not found on table {table_id}"),
                    )
                    .with_param("table_id", table_id.to_string())
                    .with_param("column_id", id.to_string())
                }),
            EntityRef::ApiName(name) => {
                let mut matches: Vec<&ColumnDef> = self
                    .catalog
                    .columns
                    .iter()
                    .filter(|c| {
                        c.table_id == table_id
                            && c.archived_at.is_none()
                            && c.api_name.as_str() == name.as_str()
                    })
                    .collect();
                if matches.len() == 1 {
                    return Ok(matches.remove(0));
                }
                if matches.len() > 1 {
                    return Err(ApiError::new(
                        ApiErrorCode::AmbiguousReference,
                        format!("ambiguous column api_name `{}`", name.as_str()),
                    ));
                }
                Err(ApiError::new(
                    ApiErrorCode::ColumnNotFound,
                    format!("column `{}` not found on table {table_id}", name.as_str()),
                )
                .with_param("table_id", table_id.to_string())
                .with_param("column", name.as_str()))
            }
        }
    }

    /// Resolves a JSON key map (`api_name` or UUIDv7 keys) into canonical `BTreeMap<ColumnId, CellValue>`.
    ///
    /// Fails closed with `SKRA_AMBIGUOUS_REFERENCE` if two keys in the same object resolve to
    /// the same `ColumnId` (e.g., passing both `"amount"` and its UUIDv7 in one request).
    ///
    /// # Errors
    /// Returns `SKRA_COLUMN_NOT_FOUND`, `SKRA_INVALID_INPUT`, or `SKRA_AMBIGUOUS_REFERENCE`.
    pub fn resolve_record_values(
        &self,
        table_id: TableId,
        raw: &BTreeMap<String, CellValue>,
    ) -> Result<BTreeMap<ColumnId, CellValue>, ApiError> {
        let mut resolved = BTreeMap::new();
        for (key, value) in raw {
            let col_ref = EntityRef::<ColumnId>::parse_wire(key)?;
            let col = self.resolve_column(table_id, &col_ref)?;
            if resolved.contains_key(&col.id) {
                return Err(ApiError::new(
                    ApiErrorCode::AmbiguousReference,
                    format!(
                        "duplicate column key `{key}` resolves to already-specified column `{}` ({})",
                        col.api_name.as_str(),
                        col.id
                    ),
                )
                .with_param("column_id", col.id.to_string()));
            }
            resolved.insert(col.id, value.clone());
        }
        Ok(resolved)
    }

    /// Resolves a deduplicated list of column references on `table_id`.
    ///
    /// # Errors
    /// Returns `SKRA_COLUMN_NOT_FOUND` or `SKRA_AMBIGUOUS_REFERENCE` if a column is listed twice.
    pub fn resolve_column_list(
        &self,
        table_id: TableId,
        refs: &[EntityRef<ColumnId>],
    ) -> Result<Vec<ColumnId>, ApiError> {
        let mut out = Vec::with_capacity(refs.len());
        let mut seen = BTreeSet::new();
        for r in refs {
            let col = self.resolve_column(table_id, r)?;
            if !seen.insert(col.id) {
                return Err(ApiError::new(
                    ApiErrorCode::AmbiguousReference,
                    format!("duplicate column reference `{r}`"),
                )
                .with_param("column_id", col.id.to_string()));
            }
            out.push(col.id);
        }
        Ok(out)
    }

    /// Resolves a relation by UUIDv7 or source column `api_name` (optionally scoped to `source_table`).
    ///
    /// # Errors
    /// Returns `SKRA_RELATION_NOT_FOUND` or `SKRA_AMBIGUOUS_REFERENCE`.
    pub fn resolve_relation(
        &self,
        source_table: Option<TableId>,
        reference: &EntityRef<RelationId>,
    ) -> Result<&'a RelationDef, ApiError> {
        match reference {
            EntityRef::Id(id) => self
                .catalog
                .relations
                .iter()
                .find(|r| &r.id == id)
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::RelationNotFound,
                        format!("relation not found: {id}"),
                    )
                    .with_param("relation_id", id.to_string())
                }),
            EntityRef::ApiName(name) => {
                let mut matches: Vec<&RelationDef> = self
                    .catalog
                    .relations
                    .iter()
                    .filter(|r| {
                        r.archived_at.is_none()
                            && source_table.is_none_or(|st| r.source_table_id == st)
                            && self.catalog.columns.iter().any(|c| {
                                c.id == r.source_column_id
                                    && c.archived_at.is_none()
                                    && c.api_name.as_str() == name.as_str()
                            })
                    })
                    .collect();
                if matches.len() == 1 {
                    return Ok(matches.remove(0));
                }
                if matches.len() > 1 {
                    return Err(ApiError::new(
                        ApiErrorCode::AmbiguousReference,
                        format!("ambiguous relation api_name `{}`", name.as_str()),
                    ));
                }
                Err(ApiError::new(
                    ApiErrorCode::RelationNotFound,
                    format!("relation `{}` not found", name.as_str()),
                ))
            }
        }
    }

    /// Resolves a saved view by UUIDv7 or `api_name` (optionally scoped to `table_id`).
    ///
    /// # Errors
    /// Returns `SKRA_VIEW_NOT_FOUND` or `SKRA_AMBIGUOUS_REFERENCE`.
    pub fn resolve_view(
        &self,
        table_id: Option<TableId>,
        reference: &EntityRef<ViewId>,
    ) -> Result<&'a ViewDef, ApiError> {
        match reference {
            EntityRef::Id(id) => self
                .catalog
                .views
                .iter()
                .find(|v| &v.id == id && table_id.is_none_or(|t| v.table_id == t))
                .ok_or_else(|| {
                    ApiError::new(ApiErrorCode::ViewNotFound, format!("view not found: {id}"))
                        .with_param("view_id", id.to_string())
                }),
            EntityRef::ApiName(name) => {
                let mut matches: Vec<&ViewDef> = self
                    .catalog
                    .views
                    .iter()
                    .filter(|v| {
                        table_id.is_none_or(|t| v.table_id == t)
                            && v.api_name
                                .as_ref()
                                .is_some_and(|a| a.as_str() == name.as_str())
                    })
                    .collect();
                if matches.len() == 1 {
                    return Ok(matches.remove(0));
                }
                if matches.len() > 1 {
                    return Err(ApiError::new(
                        ApiErrorCode::AmbiguousReference,
                        format!(
                            "view api_name `{}` exists on multiple tables; specify `table`",
                            name.as_str()
                        ),
                    ));
                }
                Err(ApiError::new(
                    ApiErrorCode::ViewNotFound,
                    format!("view `{}` not found", name.as_str()),
                ))
            }
        }
    }

    /// Resolves a saved dashboard by UUIDv7 or `api_name`.
    ///
    /// # Errors
    /// Returns `SKRA_DASHBOARD_NOT_FOUND` or `SKRA_AMBIGUOUS_REFERENCE`.
    pub fn resolve_dashboard(
        &self,
        reference: &EntityRef<DashboardId>,
    ) -> Result<&'a DashboardDef, ApiError> {
        match reference {
            EntityRef::Id(id) => self
                .catalog
                .dashboards
                .iter()
                .find(|d| &d.id == id)
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::DashboardNotFound,
                        format!("dashboard not found: {id}"),
                    )
                    .with_param("dashboard_id", id.to_string())
                }),
            EntityRef::ApiName(name) => {
                let mut matches: Vec<&DashboardDef> = self
                    .catalog
                    .dashboards
                    .iter()
                    .filter(|d| {
                        d.api_name
                            .as_ref()
                            .is_some_and(|a| a.as_str() == name.as_str())
                    })
                    .collect();
                if matches.len() == 1 {
                    return Ok(matches.remove(0));
                }
                if matches.len() > 1 {
                    return Err(ApiError::new(
                        ApiErrorCode::AmbiguousReference,
                        format!("ambiguous dashboard api_name `{}`", name.as_str()),
                    ));
                }
                Err(ApiError::new(
                    ApiErrorCode::DashboardNotFound,
                    format!("dashboard `{}` not found", name.as_str()),
                ))
            }
        }
    }

    /// Resolves an import profile by UUIDv7 or `api_name`.
    ///
    /// # Errors
    /// Returns `SKRA_IMPORT_PROFILE_NOT_FOUND` or `SKRA_AMBIGUOUS_REFERENCE`.
    pub fn resolve_import_profile(
        &self,
        table_id: Option<TableId>,
        reference: &EntityRef<ImportProfileId>,
    ) -> Result<&'a ImportProfileDef, ApiError> {
        match reference {
            EntityRef::Id(id) => self
                .catalog
                .import_profiles
                .iter()
                .find(|p| &p.id == id && table_id.is_none_or(|t| p.table_id == t))
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::ImportProfileNotFound,
                        format!("import profile not found: {id}"),
                    )
                }),
            EntityRef::ApiName(name) => {
                let mut matches: Vec<&ImportProfileDef> = self
                    .catalog
                    .import_profiles
                    .iter()
                    .filter(|p| {
                        table_id.is_none_or(|t| p.table_id == t)
                            && p.api_name
                                .as_ref()
                                .is_some_and(|a| a.as_str() == name.as_str())
                    })
                    .collect();
                if matches.len() == 1 {
                    return Ok(matches.remove(0));
                }
                if matches.len() > 1 {
                    return Err(ApiError::new(
                        ApiErrorCode::AmbiguousReference,
                        format!(
                            "import profile api_name `{}` exists on multiple tables; specify `table`",
                            name.as_str()
                        ),
                    ));
                }
                Err(ApiError::new(
                    ApiErrorCode::ImportProfileNotFound,
                    format!("import profile `{}` not found", name.as_str()),
                ))
            }
        }
    }

    /// Resolves a persisted script by UUIDv7 or `api_name`.
    ///
    /// # Errors
    /// Returns `SKRA_SCRIPT_NOT_FOUND` or `SKRA_AMBIGUOUS_REFERENCE`.
    pub fn resolve_script(
        &self,
        reference: &EntityRef<ScriptId>,
    ) -> Result<&'a ScriptDef, ApiError> {
        match reference {
            EntityRef::Id(id) => self
                .catalog
                .scripts
                .iter()
                .find(|s| &s.id == id)
                .ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::ScriptNotFound,
                        format!("script not found: {id}"),
                    )
                    .with_param("script_id", id.to_string())
                }),
            EntityRef::ApiName(name) => {
                let mut matches: Vec<&ScriptDef> = self
                    .catalog
                    .scripts
                    .iter()
                    .filter(|s| s.archived_at.is_none() && s.api_name.as_str() == name.as_str())
                    .collect();
                if matches.len() == 1 {
                    return Ok(matches.remove(0));
                }
                if matches.len() > 1 {
                    return Err(ApiError::new(
                        ApiErrorCode::AmbiguousReference,
                        format!("ambiguous script api_name `{}`", name.as_str()),
                    ));
                }
                Err(ApiError::new(
                    ApiErrorCode::ScriptNotFound,
                    format!("script `{}` not found", name.as_str()),
                ))
            }
        }
    }
}
