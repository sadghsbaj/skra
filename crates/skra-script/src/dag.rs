//! Formula Dependency Graph (DAG): cycle detection (intra-table and cross-table),
//! transitive volatility propagation, topological ordering, and minimal invalidation sets.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use skra_model::{
    CatalogSnapshot, ColumnId, FieldType, FormulaConfig, FormulaDep, RelationDirection, RelationId,
    TableId,
};

use crate::error::FormulaError;

/// Cross-table formula invalidation target triggered when a related table mutates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrossTableFormulaTarget {
    /// Owning table containing the dependent materialized formula column(s).
    pub formula_table_id: TableId,
    /// Relation linking `formula_table_id` to the mutated table.
    pub relation_id: RelationId,
    /// Direction from `formula_table_id` -> mutated table.
    pub direction: RelationDirection,
    /// Materialized formula columns on `formula_table_id` ordered topologically.
    pub formula_columns: Vec<ColumnId>,
}

#[derive(Clone, Debug)]
struct FormulaNode {
    table_id: TableId,
    column_id: ColumnId,
    volatile: bool,
    dependencies: Vec<FormulaDep>,
}

#[derive(Clone, Debug)]
struct CrossDepEdge {
    remote_col: Option<ColumnId>,
    formula_table: TableId,
    formula_col: ColumnId,
    relation_id: RelationId,
    direction: RelationDirection,
}

/// Directed Acyclic Graph of all active `FieldType::Formula` columns in a [`CatalogSnapshot`].
#[derive(Clone, Debug, Default)]
pub struct FormulaDag {
    nodes: HashMap<(TableId, ColumnId), FormulaNode>,
    /// Global topological order of all formula nodes (dependencies before dependents).
    topo_order: Vec<(TableId, ColumnId)>,
    /// Reverse adjacency map: `(table, col)` -> dependent formula `(table, formula_col)`.
    local_dependents: HashMap<(TableId, ColumnId), Vec<ColumnId>>,
    /// Cross-table reverse index: `remote_table_id` -> dependent cross-table formula edges.
    cross_dependents: HashMap<TableId, Vec<CrossDepEdge>>,
}

impl FormulaDag {
    /// Builds and validates the formula DAG for every active table & formula in `catalog`.
    ///
    /// # Errors
    /// Returns [`FormulaError::CycleDetected`] if any intra-table or cross-table cycle exists.
    pub fn from_catalog(catalog: &CatalogSnapshot) -> Result<Self, FormulaError> {
        Self::build(catalog, None)
    }

    /// Validates a candidate formula column (`AddColumn` or `UpdateColumnConfig`) against
    /// `catalog` before committing, returning the updated DAG if acyclic.
    ///
    /// # Errors
    /// Returns [`FormulaError::CycleDetected`] if adding/updating the candidate creates a cycle.
    pub fn validate_candidate(
        catalog: &CatalogSnapshot,
        table_id: TableId,
        column_id: ColumnId,
        candidate: &FormulaConfig,
    ) -> Result<Self, FormulaError> {
        Self::build(catalog, Some((table_id, column_id, candidate)))
    }

    #[allow(clippy::too_many_lines)]
    fn build(
        catalog: &CatalogSnapshot,
        override_node: Option<(TableId, ColumnId, &FormulaConfig)>,
    ) -> Result<Self, FormulaError> {
        let active_tables: HashSet<TableId> = catalog
            .tables
            .iter()
            .filter(|t| t.archived_at.is_none())
            .map(|t| t.id)
            .collect();

        let mut nodes: HashMap<(TableId, ColumnId), FormulaNode> = HashMap::new();
        for col in &catalog.columns {
            if col.archived_at.is_some()
                || !active_tables.contains(&col.table_id)
                || col.field_type != FieldType::Formula
            {
                continue;
            }
            if let Some(ref cfg) = col.type_config.formula {
                nodes.insert(
                    (col.table_id, col.id),
                    FormulaNode {
                        table_id: col.table_id,
                        column_id: col.id,
                        volatile: cfg.volatile,
                        dependencies: cfg.dependencies.clone(),
                    },
                );
            }
        }

        if let Some((tid, cid, cfg)) = override_node {
            nodes.insert(
                (tid, cid),
                FormulaNode {
                    table_id: tid,
                    column_id: cid,
                    volatile: cfg.volatile,
                    dependencies: cfg.dependencies.clone(),
                },
            );
        }

        // Build formula-to-formula directed edges (`dep -> dependent`) for Kahn's topo sort.
        let mut formulas_by_table: HashMap<TableId, Vec<ColumnId>> = HashMap::new();
        for &(tid, cid) in nodes.keys() {
            formulas_by_table.entry(tid).or_default().push(cid);
        }

        let mut in_degree: BTreeMap<(TableId, ColumnId), usize> = BTreeMap::new();
        let mut adj: HashMap<(TableId, ColumnId), BTreeSet<(TableId, ColumnId)>> = HashMap::new();
        for &key in nodes.keys() {
            in_degree.insert(key, 0);
        }

        let mut local_dependents: HashMap<(TableId, ColumnId), Vec<ColumnId>> = HashMap::new();
        let mut cross_dependents: HashMap<TableId, Vec<CrossDepEdge>> = HashMap::new();

        for (&node_key, node) in &nodes {
            for dep in &node.dependencies {
                match dep {
                    FormulaDep::LocalColumn { column_id } => {
                        let dep_key = (node.table_id, *column_id);
                        if dep_key == node_key {
                            return Err(FormulaError::CycleDetected {
                                cycle: vec![node.column_id],
                            });
                        }
                        local_dependents
                            .entry(dep_key)
                            .or_default()
                            .push(node.column_id);
                        if nodes.contains_key(&dep_key)
                            && adj.entry(dep_key).or_default().insert(node_key)
                            && let Some(d) = in_degree.get_mut(&node_key)
                        {
                            *d += 1;
                        }
                    }
                    FormulaDep::RelationColumn {
                        relation_id,
                        direction,
                        remote_table_id,
                        remote_column_id,
                    } => {
                        cross_dependents
                            .entry(*remote_table_id)
                            .or_default()
                            .push(CrossDepEdge {
                                remote_col: *remote_column_id,
                                formula_table: node.table_id,
                                formula_col: node.column_id,
                                relation_id: *relation_id,
                                direction: *direction,
                            });
                        match remote_column_id {
                            Some(rcid) => {
                                let dep_key = (*remote_table_id, *rcid);
                                if dep_key == node_key {
                                    return Err(FormulaError::CycleDetected {
                                        cycle: vec![node.column_id],
                                    });
                                }
                                if nodes.contains_key(&dep_key)
                                    && adj.entry(dep_key).or_default().insert(node_key)
                                    && let Some(d) = in_degree.get_mut(&node_key)
                                {
                                    *d += 1;
                                }
                            }
                            None => {
                                // Skip intra-table edges for whole-row self-referencing relations
                                // (e.g. `rel.children` on a tree table) so multiple formulas on
                                // the same table referencing `rel.children` do not create
                                // spurious mutual edges and false-positive `CycleDetected` errors.
                                if *remote_table_id != node.table_id
                                    && let Some(remote_formulas) =
                                        formulas_by_table.get(remote_table_id)
                                {
                                    for &rf in remote_formulas {
                                        let dep_key = (*remote_table_id, rf);
                                        if adj.entry(dep_key).or_default().insert(node_key)
                                            && let Some(d) = in_degree.get_mut(&node_key)
                                        {
                                            *d += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Kahn's algorithm with deterministic BTreeMap ordering.
        let mut queue: VecDeque<(TableId, ColumnId)> = in_degree
            .iter()
            .filter_map(|(&k, &deg)| (deg == 0).then_some(k))
            .collect();
        let mut topo_order = Vec::with_capacity(nodes.len());

        while let Some(u) = queue.pop_front() {
            topo_order.push(u);
            if let Some(neighbors) = adj.get(&u) {
                for &v in neighbors {
                    if let Some(deg) = in_degree.get_mut(&v) {
                        *deg -= 1;
                        if *deg == 0 {
                            queue.push_back(v);
                        }
                    }
                }
            }
        }

        if topo_order.len() != nodes.len() {
            let cycle: Vec<ColumnId> = in_degree
                .iter()
                .filter_map(|(&(_, cid), &deg)| (deg > 0).then_some(cid))
                .collect();
            return Err(FormulaError::CycleDetected { cycle });
        }

        // Propagate volatility transitively in topological order: any formula depending on
        // a volatile formula is itself effectively volatile.
        for &node_key in &topo_order {
            let deps_volatile = nodes.get(&node_key).is_some_and(|node| {
                node.dependencies.iter().any(|dep| match dep {
                    FormulaDep::LocalColumn { column_id } => nodes
                        .get(&(node.table_id, *column_id))
                        .is_some_and(|n| n.volatile),
                    FormulaDep::RelationColumn {
                        remote_table_id,
                        remote_column_id: Some(rcid),
                        ..
                    } => nodes
                        .get(&(*remote_table_id, *rcid))
                        .is_some_and(|n| n.volatile),
                    FormulaDep::RelationColumn {
                        remote_column_id: None,
                        ..
                    } => false,
                })
            });
            if deps_volatile && let Some(node) = nodes.get_mut(&node_key) {
                node.volatile = true;
            }
        }

        Ok(Self {
            nodes,
            topo_order,
            local_dependents,
            cross_dependents,
        })
    }

    /// Returns `true` if `(table_id, column_id)` is effectively volatile (directly or transitively).
    #[must_use]
    pub fn is_volatile(&self, table_id: TableId, column_id: ColumnId) -> bool {
        self.nodes
            .get(&(table_id, column_id))
            .is_some_and(|n| n.volatile)
    }

    /// Returns all non-volatile (materialized) formula columns on `table_id` in exact
    /// topological evaluation order (dependencies before dependents).
    #[must_use]
    pub fn all_materialized_formulas_topo(&self, table_id: TableId) -> Vec<ColumnId> {
        self.topo_order
            .iter()
            .filter_map(|&(tid, cid)| {
                if tid == table_id && self.nodes.get(&(tid, cid)).is_some_and(|n| !n.volatile) {
                    Some(cid)
                } else {
                    None
                }
            })
            .collect()
    }

    /// Returns all volatile formula columns on `table_id` required to evaluate `target_cols`
    /// (including any unprojected upstream local volatile dependencies), in topological order.
    #[must_use]
    pub fn volatile_formulas_topo(
        &self,
        table_id: TableId,
        target_cols: &[ColumnId],
    ) -> Vec<ColumnId> {
        let mut needed: HashSet<ColumnId> = HashSet::new();
        let mut queue: VecDeque<ColumnId> = VecDeque::new();

        for &cid in target_cols {
            if self.is_volatile(table_id, cid) && needed.insert(cid) {
                queue.push_back(cid);
            }
        }

        while let Some(cid) = queue.pop_front() {
            if let Some(node) = self.nodes.get(&(table_id, cid)) {
                for dep in &node.dependencies {
                    if let FormulaDep::LocalColumn { column_id: dep_cid } = dep
                        && self.is_volatile(table_id, *dep_cid)
                        && needed.insert(*dep_cid)
                    {
                        queue.push_back(*dep_cid);
                    }
                }
            }
        }

        self.topo_order
            .iter()
            .filter_map(|&(tid, cid)| {
                if tid == table_id && needed.contains(&cid) {
                    Some(cid)
                } else {
                    None
                }
            })
            .collect()
    }

    /// Returns only the materialized formula columns on `table_id` transitively affected by
    /// changes to `changed_cols`, ordered topologically.
    #[must_use]
    pub fn affected_local_formulas_topo(
        &self,
        table_id: TableId,
        changed_cols: &[ColumnId],
    ) -> Vec<ColumnId> {
        let mut affected: HashSet<ColumnId> = HashSet::new();
        let mut queue: VecDeque<ColumnId> = changed_cols.iter().copied().collect();

        while let Some(col_id) = queue.pop_front() {
            if let Some(deps) = self.local_dependents.get(&(table_id, col_id)) {
                for &f_cid in deps {
                    if affected.insert(f_cid) {
                        queue.push_back(f_cid);
                    }
                }
            }
        }

        self.topo_order
            .iter()
            .filter_map(|&(tid, cid)| {
                if tid == table_id
                    && affected.contains(&cid)
                    && self.nodes.get(&(tid, cid)).is_some_and(|n| !n.volatile)
                {
                    Some(cid)
                } else {
                    None
                }
            })
            .collect()
    }

    /// Returns all cross-table materialized formula targets impacted when `mutated_table_id`
    /// changes. When `changed_cols` is `None` (e.g. insert, delete, restore, link/unlink),
    /// every cross-table formula referencing `mutated_table_id` is included.
    ///
    /// Automatically expands `changed_cols` with any local materialized formulas on
    /// `mutated_table_id` affected by `changed_cols` so indirect cross-table dependencies
    /// (e.g. `customers.tax_base -> customers.eff_tax -> orders.order_tax`) always invalidate.
    #[must_use]
    pub fn affected_cross_table_formulas(
        &self,
        mutated_table_id: TableId,
        changed_cols: Option<&[ColumnId]>,
    ) -> Vec<CrossTableFormulaTarget> {
        let Some(entries) = self.cross_dependents.get(&mutated_table_id) else {
            return Vec::new();
        };

        let expanded_changed: Option<HashSet<ColumnId>> = changed_cols.map(|cols| {
            let mut set: HashSet<ColumnId> = cols.iter().copied().collect();
            for local_f in self.affected_local_formulas_topo(mutated_table_id, cols) {
                set.insert(local_f);
            }
            set
        });

        let mut grouped: BTreeMap<(TableId, RelationId, u8), HashSet<ColumnId>> = BTreeMap::new();
        for edge in entries {
            let matches_change = match (&expanded_changed, edge.remote_col) {
                (None, _) | (_, None) => true,
                (Some(cols), Some(rcid)) => cols.contains(&rcid),
            };
            if !matches_change {
                continue;
            }
            let dir_tag = match edge.direction {
                RelationDirection::Forward => 0,
                RelationDirection::Reverse => 1,
            };
            grouped
                .entry((edge.formula_table, edge.relation_id, dir_tag))
                .or_default()
                .insert(edge.formula_col);
        }

        let mut out = Vec::with_capacity(grouped.len());
        for ((f_tid, rel_id, dir_tag), direct_seeds) in grouped {
            let dir = if dir_tag == 0 {
                RelationDirection::Forward
            } else {
                RelationDirection::Reverse
            };
            // Expand transitive local formula dependents on `f_tid`!
            let mut all_affected = direct_seeds.clone();
            let mut queue: VecDeque<ColumnId> = direct_seeds.into_iter().collect();
            while let Some(cid) = queue.pop_front() {
                if let Some(local_deps) = self.local_dependents.get(&(f_tid, cid)) {
                    for &next_cid in local_deps {
                        if all_affected.insert(next_cid) {
                            queue.push_back(next_cid);
                        }
                    }
                }
            }
            let ordered: Vec<ColumnId> = self
                .topo_order
                .iter()
                .filter_map(|&(tid, cid)| {
                    if tid == f_tid
                        && all_affected.contains(&cid)
                        && self.nodes.get(&(tid, cid)).is_some_and(|n| !n.volatile)
                    {
                        Some(cid)
                    } else {
                        None
                    }
                })
                .collect();
            if !ordered.is_empty() {
                out.push(CrossTableFormulaTarget {
                    formula_table_id: f_tid,
                    relation_id: rel_id,
                    direction: dir,
                    formula_columns: ordered,
                });
            }
        }
        out
    }

    /// Returns all active formula columns (both volatile and materialized) across the catalog
    /// that depend on `(table_id, column_id)`, including `rel.<api>` whole-row relation deps.
    #[must_use]
    pub fn formulas_referencing_column(
        &self,
        table_id: TableId,
        column_id: ColumnId,
    ) -> Vec<ColumnId> {
        let mut out = BTreeSet::new();
        for (&(_, f_cid), node) in &self.nodes {
            for dep in &node.dependencies {
                match dep {
                    FormulaDep::LocalColumn { column_id: cid }
                        if node.table_id == table_id && *cid == column_id =>
                    {
                        out.insert(f_cid);
                    }
                    FormulaDep::RelationColumn {
                        remote_table_id,
                        remote_column_id: Some(rcid),
                        ..
                    } if *remote_table_id == table_id && *rcid == column_id => {
                        out.insert(f_cid);
                    }
                    FormulaDep::RelationColumn {
                        remote_table_id,
                        remote_column_id: None,
                        ..
                    } if *remote_table_id == table_id && node.column_id != column_id => {
                        out.insert(f_cid);
                    }
                    _ => {}
                }
            }
        }
        out.into_iter().collect()
    }

    /// Returns all active formula columns referencing `relation_id`.
    #[must_use]
    pub fn formulas_referencing_relation(&self, relation_id: RelationId) -> Vec<ColumnId> {
        let mut out = BTreeSet::new();
        for (&(_, f_cid), node) in &self.nodes {
            if node.dependencies.iter().any(|d| {
                matches!(
                    d,
                    FormulaDep::RelationColumn {
                        relation_id: rid, ..
                    } if *rid == relation_id
                )
            }) {
                out.insert(f_cid);
            }
        }
        out.into_iter().collect()
    }

    /// Returns all active formula columns on OTHER tables referencing `table_id`.
    #[must_use]
    pub fn formulas_referencing_table(&self, table_id: TableId) -> Vec<ColumnId> {
        let mut out = BTreeSet::new();
        for (&(f_tid, f_cid), node) in &self.nodes {
            if f_tid == table_id {
                continue;
            }
            if node.dependencies.iter().any(|d| {
                matches!(
                    d,
                    FormulaDep::RelationColumn {
                        remote_table_id, ..
                    } if *remote_table_id == table_id
                )
            }) {
                out.insert(f_cid);
            }
        }
        out.into_iter().collect()
    }
}
