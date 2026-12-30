//! SQLite pushdown data extraction for [`crate::charts::ChartData`] via [`QueryEngine`].

use std::collections::BTreeMap;

use skra_model::{
    AggregateClause, AggregateFunc, AggregateSpec, AggregateValue, CatalogSnapshot, CellValue,
    ChartConfig, ChartKind, ColumnDef, ColumnId, ColumnRef, Decimal, FilterExpr, FilterValue,
    GroupByClause, Locale, PageDirection, PaginationSpec, QueryContext, QuerySpec, TypeConfig,
};
use skra_query::{QueryEngine, QueryOptions};

use crate::charts::{ChartData, ChartDataPoint, ChartSeriesData};
use crate::error::RenderError;
use crate::format::{format_aggregate_value, format_cell_value, format_float};

/// Executes SQLite pushdown aggregation (or scatter projection) via [`QueryEngine`] and
/// converts results into a [`ChartData`] dataset ready for [`crate::charts::build_chart_scene`].
///
/// # Errors
/// Returns [`RenderError`] if the referenced table/columns are missing, scatter columns are
/// misconfigured, or SQLite query execution fails.
pub fn query_chart_data(
    engine: &QueryEngine<'_>,
    config: &ChartConfig,
    extra_filter: Option<&FilterExpr>,
    ctx: &QueryContext,
) -> Result<ChartData, RenderError> {
    query_chart_data_with_options(engine, config, extra_filter, ctx, &QueryOptions::default())
}

/// Executes SQLite pushdown chart querying while honoring explicit [`QueryOptions`]
/// (timeout budget and cooperative cancellation).
///
/// # Errors
/// Returns [`RenderError`] if the referenced table/columns are missing, scatter columns are
/// misconfigured, or SQLite query execution fails or is cancelled.
pub fn query_chart_data_with_options(
    engine: &QueryEngine<'_>,
    config: &ChartConfig,
    extra_filter: Option<&FilterExpr>,
    ctx: &QueryContext,
    opts: &QueryOptions,
) -> Result<ChartData, RenderError> {
    let catalog = engine.catalog_snapshot()?;
    query_chart_data_with_catalog(engine, &catalog, config, extra_filter, ctx, opts)
}

pub(crate) fn query_chart_data_with_catalog(
    engine: &QueryEngine<'_>,
    catalog: &CatalogSnapshot,
    config: &ChartConfig,
    extra_filter: Option<&FilterExpr>,
    ctx: &QueryContext,
    opts: &QueryOptions,
) -> Result<ChartData, RenderError> {
    let merged_filter = combine_filters(config.filter.as_ref(), extra_filter);

    if config.kind == ChartKind::Scatter {
        return query_scatter_data(engine, catalog, config, merged_filter, ctx, opts);
    }
    query_aggregated_chart_data(engine, catalog, config, merged_filter, ctx, opts)
}

#[allow(clippy::too_many_lines)]
fn query_scatter_data(
    engine: &QueryEngine<'_>,
    catalog: &CatalogSnapshot,
    config: &ChartConfig,
    filter: Option<FilterExpr>,
    ctx: &QueryContext,
    opts: &QueryOptions,
) -> Result<ChartData, RenderError> {
    let x_col_id = config
        .x_column
        .ok_or_else(|| RenderError::InvalidChartConfig {
            detail: "scatter chart requires x_column".to_owned(),
        })?;
    let y_col_id = config
        .y_column
        .ok_or_else(|| RenderError::InvalidChartConfig {
            detail: "scatter chart requires y_column".to_owned(),
        })?;

    let x_col = find_active_col(catalog, config.table_id, x_col_id)?;
    let y_col = find_active_col(catalog, config.table_id, y_col_id)?;
    let cat_col = match config.category_column {
        Some(cid) => Some(find_active_col(catalog, config.table_id, cid)?),
        None => None,
    };
    let series_col = match config.series_column {
        Some(cid) => Some(find_active_col(catalog, config.table_id, cid)?),
        None => None,
    };

    let mut cols = vec![x_col_id, y_col_id];
    if let Some(cid) = config.category_column
        && !cols.contains(&cid)
    {
        cols.push(cid);
    }
    if let Some(cid) = config.series_column
        && !cols.contains(&cid)
    {
        cols.push(cid);
    }

    let spec = QuerySpec {
        table_id: config.table_id,
        columns: Some(cols),
        filter,
        sort: Vec::new(),
        pagination: PaginationSpec {
            cursor: None,
            direction: PageDirection::Forward,
            limit: config
                .max_categories
                .unwrap_or(500)
                .min(skra_model::MAX_PAGE_SIZE),
        },
        count_mode: skra_model::CountMode::None,
        include_deleted: false,
        include_cell_issues: false,
    };

    let page = engine.query_page(&spec, ctx, opts)?;
    let mut grouped: BTreeMap<String, Vec<ChartDataPoint>> = BTreeMap::new();
    let default_series = y_col.display_name.as_str().to_owned();

    for row in page.rows {
        let Some(xv) = row.record.values.get(&x_col_id).and_then(cell_to_f64) else {
            continue;
        };
        let Some(yv) = row.record.values.get(&y_col_id).and_then(cell_to_f64) else {
            continue;
        };
        if !xv.is_finite() || !yv.is_finite() {
            continue;
        }
        let series_label = series_col.map_or_else(
            || default_series.clone(),
            |sc| {
                row.record
                    .values
                    .get(&sc.id)
                    .map(|v| format_cell_value(v, sc.field_type, &sc.type_config, ctx.locale).text)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| default_empty_label(ctx.locale).to_owned())
            },
        );
        let (cat_label, cat_fv) = if let Some(cc) = cat_col {
            let raw = row.record.values.get(&cc.id);
            let label = raw
                .map(|v| format_cell_value(v, cc.field_type, &cc.type_config, ctx.locale).text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_empty_label(ctx.locale).to_owned());
            (label, raw.and_then(cell_to_filter_value))
        } else {
            let x_fmt = row.record.values.get(&x_col.id).map_or_else(
                || format_float(xv, ctx.locale),
                |v| format_cell_value(v, x_col.field_type, &x_col.type_config, ctx.locale).text,
            );
            (x_fmt, None)
        };
        let y_fmt = row.record.values.get(&y_col.id).map_or_else(
            || format_float(yv, ctx.locale),
            |v| format_cell_value(v, y_col.field_type, &y_col.type_config, ctx.locale).text,
        );
        grouped
            .entry(series_label)
            .or_default()
            .push(ChartDataPoint {
                category_label: cat_label,
                x: Some(xv),
                value: yv,
                raw_value: format!("{yv}"),
                formatted_value: y_fmt,
                category_filter_value: cat_fv,
            });
    }

    let series = grouped
        .into_iter()
        .map(|(label, points)| ChartSeriesData { label, points })
        .collect();
    Ok(ChartData {
        categories: Vec::new(),
        series,
    })
}

#[allow(clippy::too_many_lines)]
fn query_aggregated_chart_data(
    engine: &QueryEngine<'_>,
    catalog: &CatalogSnapshot,
    config: &ChartConfig,
    filter: Option<FilterExpr>,
    ctx: &QueryContext,
    opts: &QueryOptions,
) -> Result<ChartData, RenderError> {
    let cat_col = match config.category_column {
        Some(cid) => Some(find_active_col(catalog, config.table_id, cid)?),
        None => None,
    };
    let series_col = match config.series_column {
        Some(cid) => Some(find_active_col(catalog, config.table_id, cid)?),
        None => None,
    };

    let mut group_by = Vec::new();
    if let Some(cc) = cat_col {
        group_by.push(GroupByClause {
            column: ColumnRef::User(cc.id),
            date_bucket: None,
        });
    }
    if let Some(sc) = series_col {
        group_by.push(GroupByClause {
            column: ColumnRef::User(sc.id),
            date_bucket: None,
        });
    }

    let mut aggregates = Vec::new();
    let mut agg_meta: Vec<(String, String, Option<&TypeConfig>)> = Vec::new();

    if series_col.is_none() && config.value_columns.len() > 1 {
        for (i, &vcid) in config.value_columns.iter().enumerate() {
            let vcol = find_active_col(catalog, config.table_id, vcid)?;
            let alias = format!("v_{i}");
            let func = rebind_aggregate_func(&config.aggregate, ColumnRef::User(vcid));
            aggregates.push(AggregateClause {
                alias: alias.clone(),
                func,
            });
            agg_meta.push((
                alias,
                vcol.display_name.as_str().to_owned(),
                Some(&vcol.type_config),
            ));
        }
    } else {
        let alias = "val".to_owned();
        let (label, vcfg) = resolve_primary_metric_meta(catalog, config)?;
        aggregates.push(AggregateClause {
            alias: alias.clone(),
            func: config.aggregate.clone(),
        });
        agg_meta.push((alias, label, vcfg));
    }

    let spec = AggregateSpec {
        table_id: config.table_id,
        filter,
        group_by,
        aggregates,
        sort: Vec::new(),
        limit: Some(skra_model::MAX_PAGE_SIZE),
        include_deleted: false,
    };

    let res = engine.query_aggregate(&spec, ctx, opts)?;
    if res.groups.is_empty() {
        return Ok(ChartData::default());
    }

    if let Some(sc) = series_col {
        let (alias, _, vcfg) = &agg_meta[0];
        let mut cat_keys: Vec<String> = Vec::new();
        let mut cat_labels: BTreeMap<String, String> = BTreeMap::new();
        let mut cat_fvs: BTreeMap<String, Option<FilterValue>> = BTreeMap::new();
        let mut series_labels: BTreeMap<String, String> = BTreeMap::new();
        let mut series_map: BTreeMap<String, BTreeMap<String, ChartDataPoint>> = BTreeMap::new();

        for group in &res.groups {
            let (cat_key, cat_label, cat_fv, s_idx) = if let Some(cc) = cat_col {
                let raw = group.keys.first().unwrap_or(&CellValue::Null);
                let key = canonical_group_key(raw);
                let lbl = format_group_label(raw, cc, ctx.locale);
                (key, lbl, cell_to_filter_value(raw), 1usize)
            } else {
                (
                    "__total__".to_owned(),
                    default_total_label(ctx.locale).to_owned(),
                    None,
                    0usize,
                )
            };
            let s_raw = group.keys.get(s_idx).unwrap_or(&CellValue::Null);
            let series_key = canonical_group_key(s_raw);
            let series_label = format_group_label(s_raw, sc, ctx.locale);

            if !cat_labels.contains_key(&cat_key) {
                cat_keys.push(cat_key.clone());
                cat_labels.insert(cat_key.clone(), cat_label.clone());
                cat_fvs.insert(cat_key.clone(), cat_fv.clone());
            }
            series_labels
                .entry(series_key.clone())
                .or_insert(series_label);

            let agg_val = group.values.get(alias).unwrap_or(&AggregateValue::Null);
            let num = aggregate_to_f64(agg_val).unwrap_or(0.0);
            let fmt = format_aggregate_value(agg_val, *vcfg, ctx.locale);
            series_map.entry(series_key).or_default().insert(
                cat_key,
                ChartDataPoint {
                    category_label: cat_label,
                    x: None,
                    value: num,
                    raw_value: aggregate_raw_string(agg_val),
                    formatted_value: fmt,
                    category_filter_value: cat_fv,
                },
            );
        }

        let categories: Vec<String> = cat_keys
            .iter()
            .map(|k| cat_labels.get(k).cloned().unwrap_or_default())
            .collect();

        let mut series = Vec::with_capacity(series_map.len());
        for (s_key, mut by_cat) in series_map {
            let s_label = series_labels.remove(&s_key).unwrap_or(s_key);
            let mut points = Vec::with_capacity(cat_keys.len());
            for (k, cat_label) in cat_keys.iter().zip(categories.iter()) {
                if let Some(pt) = by_cat.remove(k) {
                    points.push(pt);
                } else {
                    points.push(ChartDataPoint {
                        category_label: cat_label.clone(),
                        x: None,
                        value: 0.0,
                        raw_value: "0".to_owned(),
                        formatted_value: format_float(0.0, ctx.locale),
                        category_filter_value: cat_fvs.get(k).cloned().flatten(),
                    });
                }
            }
            series.push(ChartSeriesData {
                label: s_label,
                points,
            });
        }

        Ok(apply_max_categories(
            ChartData { categories, series },
            config.max_categories,
            &config.aggregate,
            ctx.locale,
        ))
    } else {
        let mut categories = Vec::with_capacity(res.groups.len());
        let mut series_builders: Vec<(String, Vec<ChartDataPoint>)> = agg_meta
            .iter()
            .map(|(_, label, _)| (label.clone(), Vec::with_capacity(res.groups.len())))
            .collect();

        for group in &res.groups {
            let (cat_label, cat_fv) = if let Some(cc) = cat_col {
                let raw = group.keys.first().unwrap_or(&CellValue::Null);
                (
                    format_group_label(raw, cc, ctx.locale),
                    cell_to_filter_value(raw),
                )
            } else {
                (default_total_label(ctx.locale).to_owned(), None)
            };
            categories.push(cat_label.clone());

            for (idx, (alias, _, vcfg)) in agg_meta.iter().enumerate() {
                let agg_val = group.values.get(alias).unwrap_or(&AggregateValue::Null);
                let num = aggregate_to_f64(agg_val).unwrap_or(0.0);
                let fmt = format_aggregate_value(agg_val, *vcfg, ctx.locale);
                series_builders[idx].1.push(ChartDataPoint {
                    category_label: cat_label.clone(),
                    x: None,
                    value: num,
                    raw_value: aggregate_raw_string(agg_val),
                    formatted_value: fmt,
                    category_filter_value: cat_fv.clone(),
                });
            }
        }

        let series = series_builders
            .into_iter()
            .map(|(label, points)| ChartSeriesData { label, points })
            .collect();

        Ok(apply_max_categories(
            ChartData { categories, series },
            config.max_categories,
            &config.aggregate,
            ctx.locale,
        ))
    }
}

fn canonical_group_key(val: &CellValue) -> String {
    serde_json::to_string(val).unwrap_or_else(|_| format!("{val:?}"))
}

#[derive(Clone, Copy)]
enum TailFold {
    Sum,
    Min,
    Max,
    TruncateOnly,
}

fn apply_max_categories(
    mut data: ChartData,
    max_cat: Option<u16>,
    aggregate: &AggregateFunc,
    locale: Locale,
) -> ChartData {
    let Some(cap) = max_cat.map(usize::from) else {
        return data;
    };
    if cap == 0 || data.categories.len() <= cap {
        return data;
    }

    // Order categories by aggregate magnitude descending (breaking ties by original index).
    let n = data.categories.len();
    let mut order: Vec<usize> = (0..n).collect();
    let magnitudes: Vec<f64> = (0..n)
        .map(|i| {
            data.series
                .iter()
                .filter_map(|s| s.points.get(i))
                .map(|p| {
                    if p.value.is_finite() {
                        p.value.abs()
                    } else {
                        0.0
                    }
                })
                .fold(0.0_f64, |acc, v| {
                    let next = acc + v;
                    if next.is_finite() { next } else { f64::MAX }
                })
        })
        .collect();
    order.sort_by(|&a, &b| {
        magnitudes[b]
            .total_cmp(&magnitudes[a])
            .then_with(|| a.cmp(&b))
    });

    let orig_cats = core::mem::take(&mut data.categories);
    data.categories = order.iter().map(|&i| orig_cats[i].clone()).collect();
    for s in &mut data.series {
        if s.points.len() == n {
            let orig_pts = core::mem::take(&mut s.points);
            s.points = order.iter().map(|&i| orig_pts[i].clone()).collect();
        }
    }

    let fold_mode = match aggregate {
        AggregateFunc::CountRows
        | AggregateFunc::CountNonEmpty(_)
        | AggregateFunc::EmptyCount(_)
        | AggregateFunc::Sum(_) => TailFold::Sum,
        AggregateFunc::Min(_) => TailFold::Min,
        AggregateFunc::Max(_) => TailFold::Max,
        AggregateFunc::Avg(_) | AggregateFunc::FilledPercent(_) => TailFold::TruncateOnly,
    };

    if matches!(fold_mode, TailFold::TruncateOnly) {
        data.categories.truncate(cap);
        for s in &mut data.series {
            s.points.truncate(cap);
        }
        return data;
    }

    let keep = cap.saturating_sub(1);
    let other_label = match locale {
        Locale::En => "Other".to_owned(),
        Locale::De => "Sonstige".to_owned(),
    };
    data.categories.truncate(keep);
    data.categories.push(other_label.clone());

    for s in &mut data.series {
        if s.points.len() <= keep {
            continue;
        }
        let tail = s.points.split_off(keep);
        let folded_val = match fold_mode {
            TailFold::Sum => tail.iter().map(|p| p.value).filter(|v| v.is_finite()).sum(),
            TailFold::Min => tail
                .iter()
                .map(|p| p.value)
                .filter(|v| v.is_finite())
                .fold(f64::INFINITY, f64::min),
            TailFold::Max => tail
                .iter()
                .map(|p| p.value)
                .filter(|v| v.is_finite())
                .fold(f64::NEG_INFINITY, f64::max),
            TailFold::TruncateOnly => 0.0,
        };
        let safe_val = if folded_val.is_finite() {
            folded_val
        } else {
            0.0
        };
        s.points.push(ChartDataPoint {
            category_label: other_label.clone(),
            x: None,
            value: safe_val,
            raw_value: format!("{safe_val}"),
            formatted_value: format_float(safe_val, locale),
            category_filter_value: None,
        });
    }
    data
}

fn combine_filters(a: Option<&FilterExpr>, b: Option<&FilterExpr>) -> Option<FilterExpr> {
    match (a, b) {
        (None, None) => None,
        (Some(f), None) | (None, Some(f)) => Some(f.clone()),
        (Some(f1), Some(f2)) => Some(FilterExpr::And(vec![f1.clone(), f2.clone()])),
    }
}

fn find_active_col(
    catalog: &CatalogSnapshot,
    table_id: skra_model::TableId,
    column_id: ColumnId,
) -> Result<&ColumnDef, RenderError> {
    catalog
        .columns
        .iter()
        .find(|c| c.table_id == table_id && c.id == column_id && c.archived_at.is_none())
        .ok_or(RenderError::ColumnNotFound {
            table_id,
            column_id,
        })
}

fn resolve_primary_metric_meta<'a>(
    catalog: &'a CatalogSnapshot,
    config: &ChartConfig,
) -> Result<(String, Option<&'a TypeConfig>), RenderError> {
    let target_col = match &config.aggregate {
        AggregateFunc::CountRows => None,
        AggregateFunc::CountNonEmpty(c)
        | AggregateFunc::EmptyCount(c)
        | AggregateFunc::FilledPercent(c)
        | AggregateFunc::Sum(c)
        | AggregateFunc::Avg(c)
        | AggregateFunc::Min(c)
        | AggregateFunc::Max(c) => match c {
            ColumnRef::User(cid) => Some(*cid),
            ColumnRef::System(_) => None,
        },
    };
    if let Some(cid) = target_col {
        let col = find_active_col(catalog, config.table_id, cid)?;
        Ok((col.display_name.as_str().to_owned(), Some(&col.type_config)))
    } else if let Some(&cid) = config.value_columns.first() {
        let col = find_active_col(catalog, config.table_id, cid)?;
        Ok((col.display_name.as_str().to_owned(), Some(&col.type_config)))
    } else {
        Ok(("Count".to_owned(), None))
    }
}

const fn rebind_aggregate_func(template: &AggregateFunc, col: ColumnRef) -> AggregateFunc {
    match template {
        AggregateFunc::CountRows => AggregateFunc::CountRows,
        AggregateFunc::CountNonEmpty(_) => AggregateFunc::CountNonEmpty(col),
        AggregateFunc::EmptyCount(_) => AggregateFunc::EmptyCount(col),
        AggregateFunc::FilledPercent(_) => AggregateFunc::FilledPercent(col),
        AggregateFunc::Sum(_) => AggregateFunc::Sum(col),
        AggregateFunc::Avg(_) => AggregateFunc::Avg(col),
        AggregateFunc::Min(_) => AggregateFunc::Min(col),
        AggregateFunc::Max(_) => AggregateFunc::Max(col),
    }
}

fn format_group_label(val: &CellValue, col: &ColumnDef, locale: Locale) -> String {
    if val.is_null() {
        return default_empty_label(locale).to_owned();
    }
    let formatted = format_cell_value(val, col.field_type, &col.type_config, locale).text;
    if formatted.is_empty() {
        default_empty_label(locale).to_owned()
    } else {
        formatted
    }
}

const fn default_empty_label(locale: Locale) -> &'static str {
    match locale {
        Locale::En => "(Empty)",
        Locale::De => "(Leer)",
    }
}

const fn default_total_label(locale: Locale) -> &'static str {
    match locale {
        Locale::En => "Total",
        Locale::De => "Gesamt",
    }
}

fn cell_to_f64(val: &CellValue) -> Option<f64> {
    match val {
        #[allow(clippy::cast_precision_loss)]
        CellValue::Integer(n) | CellValue::Duration(n) => Some(*n as f64),
        CellValue::Decimal(d) => decimal_to_f64(*d),
        CellValue::Float(f) if f.is_finite() => Some(*f),
        _ => None,
    }
}

fn aggregate_to_f64(val: &AggregateValue) -> Option<f64> {
    match val {
        #[allow(clippy::cast_precision_loss)]
        AggregateValue::Count(n) => Some(*n as f64),
        #[allow(clippy::cast_precision_loss)]
        AggregateValue::Integer(n) => Some(*n as f64),
        AggregateValue::Decimal(d) => decimal_to_f64(*d),
        AggregateValue::Float(f) if f.is_finite() => Some(*f),
        #[allow(clippy::cast_precision_loss)]
        AggregateValue::Duration(ms) => Some(*ms as f64),
        _ => None,
    }
}

fn decimal_to_f64(d: Decimal) -> Option<f64> {
    d.to_string().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn aggregate_raw_string(val: &AggregateValue) -> String {
    match val {
        AggregateValue::Null => "0".to_owned(),
        AggregateValue::Count(n) => n.to_string(),
        AggregateValue::Integer(n) => n.to_string(),
        AggregateValue::Decimal(d) => d.to_string(),
        AggregateValue::Float(f) => format!("{f}"),
        AggregateValue::Date(d) => d.to_string(),
        AggregateValue::DateTime(ms) | AggregateValue::Duration(ms) => ms.to_string(),
        AggregateValue::Text(s) => s.clone(),
        AggregateValue::List(items) => items.len().to_string(),
    }
}

fn cell_to_filter_value(val: &CellValue) -> Option<FilterValue> {
    match val {
        CellValue::Integer(n) => Some(FilterValue::Integer(*n)),
        CellValue::Boolean(b) => Some(FilterValue::Integer(i64::from(*b))),
        CellValue::Decimal(d) => Some(FilterValue::Decimal(*d)),
        CellValue::Float(f) if f.is_finite() => Some(FilterValue::Float(*f)),
        CellValue::Date(d) => Some(FilterValue::Date(*d)),
        CellValue::DateTime(ms) => Some(FilterValue::DateTime(*ms)),
        CellValue::Duration(ms) => Some(FilterValue::Duration(*ms)),
        CellValue::Text(s) | CellValue::SingleSelect(s) => Some(FilterValue::Text(s.clone())),
        CellValue::Relation(rid) => Some(FilterValue::Text(rid.to_string())),
        _ => None,
    }
}
