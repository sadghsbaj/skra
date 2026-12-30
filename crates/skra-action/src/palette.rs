//! Shared Rust Command Palette search (`palette.search`) combining typed prefixes
//! (`t:`, `v:`, `d:`, `s:`, `>`, `r:`), fuzzy + frecency scoring, and scope-filtered FTS5 records.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use skra_model::CatalogSnapshot;
use skra_query::{QueryEngine, QueryOptions};
use skra_storage::Database;

use crate::envelope::CallerIdentity;
use crate::error::ApiError;
use crate::policy::dashboard_readable_by_scope;
use crate::registry::ActionId;

/// Result category inside the unified Command Palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaletteCategory {
    /// Executable Action Bus command (`>` prefix).
    Action,
    /// Logical table (`t:` prefix).
    Table,
    /// Saved view (`v:` prefix).
    View,
    /// Saved dashboard (`d:` prefix).
    Dashboard,
    /// Persisted script (`s:` prefix).
    Script,
    /// Full-text matched record (`r:` prefix or general query).
    Record,
}

/// Request payload for `palette.search`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaletteQuery {
    /// Raw user search string (supports prefixes `t:`, `v:`, `d:`, `s:`, `>`, `r:`).
    pub query: String,
    /// Maximum items to return (clamped to `1..=50`, default `20`).
    #[serde(default = "default_palette_limit")]
    pub limit: usize,
    /// Optional client-supplied frecency weights keyed by `PaletteItem::id` (capped at 250).
    #[serde(default)]
    pub frecency_boost: BTreeMap<String, u32>,
    /// Whether to include FTS5 record hits when searching globally (default `true`).
    #[serde(default = "default_true")]
    pub include_records: bool,
}

const fn default_palette_limit() -> usize {
    20
}

const fn default_true() -> bool {
    true
}

/// Single ranked Command Palette entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteItem {
    /// Stable palette item key (also usable as `frecency_boost` key).
    pub id: String,
    /// Category tag.
    pub category: PaletteCategory,
    /// Primary label shown in UI.
    pub title: String,
    /// Secondary subtitle (`api_name`, table context, or snippet).
    pub subtitle: String,
    /// Deterministic ranking score (higher = better match).
    pub score: i64,
    /// Optional canonical Action ID to invoke when selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_hint: Option<String>,
    /// Optional target entity UUIDv7 string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
}

/// Ranked response returned by `palette.search`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteResult {
    /// Normalized query string (after stripping any typed prefix).
    pub query: String,
    /// Active category prefix filter, if one was recognized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_filter: Option<PaletteCategory>,
    /// Ranked palette items ordered by `(score DESC, title ASC, id ASC)`.
    pub items: Vec<PaletteItem>,
}

/// Parses an optional typed prefix (`>`, `t:`, `v:`, `d:`, `s:`, `r:`) from a raw palette query.
#[must_use]
pub fn parse_palette_prefix(raw: &str) -> (Option<PaletteCategory>, &str) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('>') {
        return (Some(PaletteCategory::Action), rest.trim());
    }
    for (prefix, cat) in [
        ("t:", PaletteCategory::Table),
        ("v:", PaletteCategory::View),
        ("d:", PaletteCategory::Dashboard),
        ("s:", PaletteCategory::Script),
        ("r:", PaletteCategory::Record),
    ] {
        if let Some(rest) = trimmed
            .strip_prefix(prefix)
            .or_else(|| trimmed.strip_prefix(&prefix.to_ascii_uppercase()))
        {
            return (Some(cat), rest.trim());
        }
    }
    (None, trimmed)
}

/// Computes a deterministic fuzzy match score for `needle` against `haystack`.
/// Returns `None` when `needle` is non-empty and does not match `haystack`.
#[must_use]
pub fn fuzzy_score(needle: &str, haystack: &str) -> Option<i64> {
    if needle.is_empty() {
        return Some(100);
    }
    let n_low = needle.to_ascii_lowercase();
    let h_low = haystack.to_ascii_lowercase();

    if h_low == n_low {
        return Some(1_000);
    }
    if h_low.starts_with(&n_low) {
        return Some(700);
    }
    if let Some(idx) = h_low.find(&n_low) {
        let boundary_bonus = if idx == 0
            || h_low.as_bytes()[idx.saturating_sub(1)].is_ascii_punctuation()
            || h_low.as_bytes()[idx.saturating_sub(1)] == b' '
        {
            120
        } else {
            0
        };
        let pos_penalty = i64::try_from(idx).unwrap_or(50).min(100);
        return Some(450 + boundary_bonus - pos_penalty);
    }

    // Ordered character subsequence match.
    let mut h_chars = h_low.chars().enumerate();
    let mut first_pos: Option<usize> = None;
    let mut prev_pos: usize = 0;
    let mut gaps: i64 = 0;
    for nc in n_low.chars() {
        let mut found = None;
        for (pos, hc) in h_chars.by_ref() {
            if hc == nc {
                found = Some(pos);
                break;
            }
        }
        let pos = found?;
        if let Some(_first) = first_pos {
            let gap = pos.saturating_sub(prev_pos.saturating_add(1));
            gaps = gaps.saturating_add(i64::try_from(gap).unwrap_or(10));
        } else {
            first_pos = Some(pos);
        }
        prev_pos = pos;
    }
    let penalty = gaps.saturating_mul(8).min(140);
    Some(220 - penalty)
}

/// Executes a unified, scope-filtered Command Palette search across tables, views, dashboards,
/// scripts, registered actions, and (when enabled) FTS5 records using a temporary [`QueryEngine`].
///
/// # Errors
/// Returns [`ApiError`] if FTS5 querying fails.
pub fn search_palette(
    db: &Database,
    catalog: &CatalogSnapshot,
    identity: &CallerIdentity,
    req: &PaletteQuery,
) -> Result<PaletteResult, ApiError> {
    let qe = QueryEngine::new(db);
    search_palette_with_engine(&qe, catalog, identity, req, &QueryOptions::default())
}

/// Executes a unified, scope-filtered Command Palette search across tables, views, dashboards,
/// scripts, registered actions, and (when enabled) FTS5 records reusing a persistent
/// [`QueryEngine`] and caller-provided [`QueryOptions`].
///
/// # Errors
/// Returns [`ApiError`] if FTS5 querying fails or is cancelled.
#[allow(clippy::too_many_lines)]
pub fn search_palette_with_engine(
    query_engine: &QueryEngine<'_>,
    catalog: &CatalogSnapshot,
    identity: &CallerIdentity,
    req: &PaletteQuery,
    query_options: &QueryOptions,
) -> Result<PaletteResult, ApiError> {
    let limit = req.limit.clamp(1, 50);
    let (prefix_filter, needle) = parse_palette_prefix(&req.query);
    let mut items: Vec<PaletteItem> = Vec::new();

    let boost_for = |id: &str| -> i64 {
        let raw = req.frecency_boost.get(id).copied().unwrap_or(0);
        i64::from(raw.min(250))
    };

    let wants = |cat: PaletteCategory| prefix_filter.is_none_or(|p| p == cat);

    if wants(PaletteCategory::Table) {
        for tbl in catalog.tables.iter().filter(|t| t.archived_at.is_none()) {
            if !identity.scope.can_read_table(tbl.id) {
                continue;
            }
            let best = best_score(needle, &[tbl.display_name.as_str(), tbl.api_name.as_str()]);
            if let Some(base) = best {
                let id = format!("table:{}", tbl.id);
                items.push(PaletteItem {
                    score: base.saturating_add(boost_for(&id)).saturating_add(40),
                    id,
                    category: PaletteCategory::Table,
                    title: tbl.display_name.as_str().to_owned(),
                    subtitle: tbl.api_name.as_str().to_owned(),
                    action_hint: Some("record.query".to_owned()),
                    entity_id: Some(tbl.id.to_string()),
                });
            }
        }
    }

    if wants(PaletteCategory::View) {
        for view in &catalog.views {
            if !identity.scope.can_read_table(view.table_id) {
                continue;
            }
            let api = view
                .api_name
                .as_ref()
                .map_or("", skra_model::ApiName::as_str);
            if let Some(base) = best_score(needle, &[view.name.as_str(), api]) {
                let id = format!("view:{}", view.id);
                items.push(PaletteItem {
                    score: base.saturating_add(boost_for(&id)).saturating_add(30),
                    id,
                    category: PaletteCategory::View,
                    title: view.name.as_str().to_owned(),
                    subtitle: if api.is_empty() {
                        format!("{:?}", view.kind).to_ascii_lowercase()
                    } else {
                        api.to_owned()
                    },
                    action_hint: Some("view.get".to_owned()),
                    entity_id: Some(view.id.to_string()),
                });
            }
        }
    }

    if wants(PaletteCategory::Dashboard) {
        for dash in &catalog.dashboards {
            if !dashboard_readable_by_scope(identity, catalog, dash) {
                continue;
            }
            let api = dash
                .api_name
                .as_ref()
                .map_or("", skra_model::ApiName::as_str);
            if let Some(base) = best_score(needle, &[dash.name.as_str(), api]) {
                let id = format!("dashboard:{}", dash.id);
                items.push(PaletteItem {
                    score: base.saturating_add(boost_for(&id)).saturating_add(30),
                    id,
                    category: PaletteCategory::Dashboard,
                    title: dash.name.as_str().to_owned(),
                    subtitle: if api.is_empty() {
                        "dashboard".to_owned()
                    } else {
                        api.to_owned()
                    },
                    action_hint: Some("dashboard.render".to_owned()),
                    entity_id: Some(dash.id.to_string()),
                });
            }
        }
    }

    if wants(PaletteCategory::Script) {
        for script in catalog.scripts.iter().filter(|s| s.archived_at.is_none()) {
            if let Some(tid) = script.table_id
                && !identity.scope.can_read_table(tid)
            {
                continue;
            }
            if let Some(base) = best_score(
                needle,
                &[script.display_name.as_str(), script.api_name.as_str()],
            ) {
                let id = format!("script:{}", script.id);
                items.push(PaletteItem {
                    score: base.saturating_add(boost_for(&id)).saturating_add(20),
                    id,
                    category: PaletteCategory::Script,
                    title: script.display_name.as_str().to_owned(),
                    subtitle: script.api_name.as_str().to_owned(),
                    action_hint: Some("script.run".to_owned()),
                    entity_id: Some(script.id.to_string()),
                });
            }
        }
    }

    if wants(PaletteCategory::Action) {
        for &action in ActionId::ALL {
            let meta = action.meta();
            if let Some(base) = best_score(needle, &[meta.id, meta.summary]) {
                let id = format!("action:{}", meta.id);
                items.push(PaletteItem {
                    score: base.saturating_add(boost_for(&id)),
                    id,
                    category: PaletteCategory::Action,
                    title: meta.id.to_owned(),
                    subtitle: meta.summary.to_owned(),
                    action_hint: Some(meta.id.to_owned()),
                    entity_id: None,
                });
            }
        }
    }

    if req.include_records && wants(PaletteCategory::Record) && needle.chars().count() >= 2 {
        let hits = query_engine.search_global(
            needle,
            u16::try_from(limit.saturating_mul(4).min(200)).unwrap_or(200),
            query_options,
        )?;
        let mut allowed_idx: usize = 0;
        for hit in hits {
            if !identity.scope.can_read_table(hit.table_id) {
                continue;
            }
            let id = format!("record:{}:{}", hit.table_id, hit.record_id);
            let rank_score =
                320i64.saturating_sub(i64::try_from(allowed_idx).unwrap_or(50).saturating_mul(6));
            allowed_idx = allowed_idx.saturating_add(1);
            items.push(PaletteItem {
                score: rank_score.saturating_add(boost_for(&id)),
                id,
                category: PaletteCategory::Record,
                title: hit.snippet,
                subtitle: hit.table_display_name,
                action_hint: Some("record.get".to_owned()),
                entity_id: Some(hit.record_id.to_string()),
            });
            if allowed_idx >= limit {
                break;
            }
        }
    }

    items.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.id.cmp(&b.id))
    });
    items.truncate(limit);

    Ok(PaletteResult {
        query: needle.to_owned(),
        prefix_filter,
        items,
    })
}

fn best_score(needle: &str, candidates: &[&str]) -> Option<i64> {
    candidates
        .iter()
        .filter(|s| !s.is_empty())
        .filter_map(|c| fuzzy_score(needle, c))
        .max()
}
