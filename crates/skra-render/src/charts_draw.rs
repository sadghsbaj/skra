//! Pure vector geometry builders for Cartesian [`ChartKind`]s (`Bar`, `HorizontalBar`,
//! `StackedBar`, `Line`, `Area`) and shared scene layout orchestration.

use std::fmt::Write as _;

use skra_model::{ChartConfig, ChartKind, Locale};

use crate::charts::{
    ChartColorRole, ChartData, ChartLegendItem, ChartPrimitive, ChartScene, ChartTextRole,
    HitRegion, TextAnchor, compute_nice_ticks, normalize_ratio,
};
use crate::charts_radial::{draw_radial, draw_scatter, draw_sparkline};
use crate::format::format_float;

#[derive(Clone, Copy)]
pub(crate) struct PlotBox {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
}

impl PlotBox {
    pub(crate) fn right(self) -> f64 {
        self.x + self.w
    }

    pub(crate) fn bottom(self) -> f64 {
        self.y + self.h
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn render_scene(
    config: &ChartConfig,
    data: &ChartData,
    width: f64,
    height: f64,
    locale: Locale,
) -> ChartScene {
    let mut primitives = Vec::new();
    let mut hit_regions = Vec::new();
    let mut legend = Vec::new();

    // Background canvas
    primitives.push(ChartPrimitive::Rect {
        x: 0.0,
        y: 0.0,
        w: width,
        h: height,
        rx: 0.0,
        fill: Some(ChartColorRole::Surface),
        stroke: None,
    });

    let has_title = config
        .title
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty())
        && config.kind != ChartKind::Sparkline;
    if has_title && let Some(ref title) = config.title {
        primitives.push(ChartPrimitive::Text {
            x: 16.0,
            y: 26.0,
            content: title.clone(),
            anchor: TextAnchor::Start,
            role: ChartTextRole::Title,
            fill: ChartColorRole::OnSurface,
        });
    }

    let total_points: usize = data.series.iter().map(|s| s.points.len()).sum();
    if data.series.is_empty() || total_points == 0 {
        let msg = match locale {
            Locale::En => "No data to display",
            Locale::De => "Keine Daten vorhanden",
        };
        primitives.push(ChartPrimitive::Text {
            x: width * 0.5,
            y: height * 0.5,
            content: msg.to_owned(),
            anchor: TextAnchor::Middle,
            role: ChartTextRole::EmptyState,
            fill: ChartColorRole::OnSurfaceVariant,
        });
        return ChartScene {
            kind: config.kind,
            title: config.title.clone(),
            width,
            height,
            primitives,
            legend,
            hit_regions,
            is_empty: true,
        };
    }

    let top_pad = if config.kind == ChartKind::Sparkline {
        6.0
    } else if has_title {
        44.0
    } else {
        18.0
    };
    let show_legend = config.show_legend && config.kind != ChartKind::Sparkline;
    let bottom_legend = if show_legend { 26.0 } else { 0.0 };
    let mut is_empty = false;

    match config.kind {
        ChartKind::Bar => {
            let plot = plot_box(width, height, 58.0, top_pad, 18.0, 36.0 + bottom_legend);
            draw_bar(
                config,
                data,
                plot,
                locale,
                &mut primitives,
                &mut hit_regions,
            );
            populate_series_legend(show_legend, data, &mut legend);
        }
        ChartKind::HorizontalBar => {
            let plot = plot_box(width, height, 100.0, top_pad, 24.0, 34.0 + bottom_legend);
            draw_horizontal_bar(
                config,
                data,
                plot,
                locale,
                &mut primitives,
                &mut hit_regions,
            );
            populate_series_legend(show_legend, data, &mut legend);
        }
        ChartKind::StackedBar => {
            let plot = plot_box(width, height, 58.0, top_pad, 18.0, 36.0 + bottom_legend);
            draw_stacked_bar(
                config,
                data,
                plot,
                locale,
                &mut primitives,
                &mut hit_regions,
            );
            populate_series_legend(show_legend, data, &mut legend);
        }
        ChartKind::Line => {
            let plot = plot_box(width, height, 58.0, top_pad, 18.0, 36.0 + bottom_legend);
            draw_line_or_area(
                config,
                data,
                plot,
                locale,
                false,
                &mut primitives,
                &mut hit_regions,
            );
            populate_series_legend(show_legend, data, &mut legend);
        }
        ChartKind::Area => {
            let plot = plot_box(width, height, 58.0, top_pad, 18.0, 36.0 + bottom_legend);
            draw_line_or_area(
                config,
                data,
                plot,
                locale,
                true,
                &mut primitives,
                &mut hit_regions,
            );
            populate_series_legend(show_legend, data, &mut legend);
        }
        ChartKind::Donut | ChartKind::Pie => {
            let plot = plot_box(width, height, 16.0, top_pad, 16.0, 16.0 + bottom_legend);
            let rendered_any = draw_radial(
                config.kind == ChartKind::Donut,
                data,
                plot,
                locale,
                show_legend,
                &mut primitives,
                &mut hit_regions,
                &mut legend,
            );
            is_empty = !rendered_any;
        }
        ChartKind::Scatter => {
            let plot = plot_box(width, height, 58.0, top_pad, 20.0, 36.0 + bottom_legend);
            draw_scatter(
                config,
                data,
                plot,
                locale,
                &mut primitives,
                &mut hit_regions,
            );
            populate_series_legend(show_legend, data, &mut legend);
        }
        ChartKind::Sparkline => {
            let plot = plot_box(width, height, 6.0, 6.0, 6.0, 6.0);
            draw_sparkline(data, plot, &mut primitives, &mut hit_regions);
        }
    }

    if show_legend && !legend.is_empty() {
        draw_legend_strip(&legend, width, height - 10.0, &mut primitives);
    }

    ChartScene {
        kind: config.kind,
        title: config.title.clone(),
        width,
        height,
        primitives,
        legend,
        hit_regions,
        is_empty,
    }
}

fn plot_box(width: f64, height: f64, left: f64, top: f64, right: f64, bottom: f64) -> PlotBox {
    let l = left.min(width * 0.4);
    let r = right.min(width * 0.25);
    let t = top.min(height * 0.4);
    let b = bottom.min(height * 0.4);
    PlotBox {
        x: l,
        y: t,
        w: (width - l - r).max(1.0),
        h: (height - t - b).max(1.0),
    }
}

fn populate_series_legend(show: bool, data: &ChartData, legend: &mut Vec<ChartLegendItem>) {
    if !show {
        return;
    }
    for (idx, series) in data.series.iter().enumerate() {
        legend.push(ChartLegendItem {
            label: series.label.clone(),
            color: ChartColorRole::ChartSeries(idx),
        });
    }
}

fn draw_legend_strip(
    legend: &[ChartLegendItem],
    width: f64,
    baseline_y: f64,
    primitives: &mut Vec<ChartPrimitive>,
) {
    let mut cursor_x = 16.0;
    for item in legend {
        if cursor_x + 40.0 > width {
            break;
        }
        primitives.push(ChartPrimitive::Circle {
            cx: cursor_x + 5.0,
            cy: baseline_y - 4.0,
            r: 4.5,
            fill: Some(item.color),
            stroke: None,
        });
        let label = truncate_label(&item.label, 18);
        primitives.push(ChartPrimitive::Text {
            x: cursor_x + 14.0,
            y: baseline_y,
            content: label.clone(),
            anchor: TextAnchor::Start,
            role: ChartTextRole::Legend,
            fill: ChartColorRole::OnSurfaceVariant,
        });
        #[allow(clippy::cast_precision_loss)]
        let advance = 28.0 + (label.chars().count() as f64) * 6.5;
        cursor_x += advance;
    }
}

pub(crate) fn draw_y_axis_and_grid(
    plot: PlotBox,
    min_val: f64,
    max_val: f64,
    show_grid: bool,
    locale: Locale,
    primitives: &mut Vec<ChartPrimitive>,
) -> (f64, f64) {
    let scale = compute_nice_ticks(min_val, max_val, 5);

    for &tick in &scale.ticks {
        let ratio = normalize_ratio(tick, scale.min, scale.max);
        let y = plot.bottom() - ratio * plot.h;
        if show_grid {
            primitives.push(ChartPrimitive::Line {
                x1: plot.x,
                y1: y,
                x2: plot.right(),
                y2: y,
                stroke: ChartColorRole::OutlineVariant,
                stroke_width: 1.0,
                dashed: (tick.abs() > 1e-12),
            });
        }
        primitives.push(ChartPrimitive::Text {
            x: plot.x - 8.0,
            y: y + 4.0,
            content: format_float(tick, locale),
            anchor: TextAnchor::End,
            role: ChartTextRole::AxisLabel,
            fill: ChartColorRole::OnSurfaceVariant,
        });
    }
    (scale.min, scale.max)
}

fn draw_x_category_labels(
    plot: PlotBox,
    categories: &[String],
    primitives: &mut Vec<ChartPrimitive>,
) {
    if categories.is_empty() {
        return;
    }
    #[allow(clippy::cast_precision_loss)]
    let slot_w = plot.w / (categories.len() as f64);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let step = ((56.0 / slot_w).ceil().clamp(1.0, 1_000.0) as usize).max(1);
    for (idx, cat) in categories.iter().enumerate() {
        if idx % step != 0 {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        let cx = plot.x + (idx as f64 + 0.5) * slot_w;
        primitives.push(ChartPrimitive::Text {
            x: cx,
            y: plot.bottom() + 16.0,
            content: truncate_label(cat, 14),
            anchor: TextAnchor::Middle,
            role: ChartTextRole::AxisLabel,
            fill: ChartColorRole::OnSurfaceVariant,
        });
    }
}

fn draw_bar(
    config: &ChartConfig,
    data: &ChartData,
    plot: PlotBox,
    locale: Locale,
    primitives: &mut Vec<ChartPrimitive>,
    hit_regions: &mut Vec<HitRegion>,
) {
    let cat_count = category_count(data);
    if cat_count == 0 {
        return;
    }
    let (mut min_v, mut max_v) = (0.0_f64, 0.0_f64);
    for s in &data.series {
        for p in &s.points {
            if p.value.is_finite() {
                min_v = min_v.min(p.value);
                max_v = max_v.max(p.value);
            }
        }
    }
    let (y_min, y_max) =
        draw_y_axis_and_grid(plot, min_v, max_v, config.show_grid, locale, primitives);
    let categories = effective_categories(data, cat_count);
    draw_x_category_labels(plot, &categories, primitives);

    let zero_y =
        (plot.bottom() - normalize_ratio(0.0, y_min, y_max) * plot.h).clamp(plot.y, plot.bottom());
    #[allow(clippy::cast_precision_loss)]
    let slot_w = plot.w / (cat_count as f64);
    let group_w = slot_w * 0.76;
    #[allow(clippy::cast_precision_loss)]
    let bar_w = (group_w / (data.series.len().max(1) as f64)).max(2.0);
    let group_offset = (slot_w - group_w) * 0.5;

    for (s_idx, series) in data.series.iter().enumerate() {
        for (c_idx, pt) in series.points.iter().enumerate().take(cat_count) {
            let val = sanitize(pt.value);
            let py = plot.bottom() - normalize_ratio(val, y_min, y_max) * plot.h;
            let top = py.min(zero_y);
            let h = (py - zero_y).abs().max(1.0);
            #[allow(clippy::cast_precision_loss)]
            let bx = plot.x + (c_idx as f64) * slot_w + group_offset + (s_idx as f64) * bar_w;
            let w = (bar_w - 2.0).max(1.5);
            primitives.push(ChartPrimitive::Rect {
                x: bx,
                y: top,
                w,
                h,
                rx: 3.0_f64.min(w * 0.4).min(h * 0.4),
                fill: Some(ChartColorRole::ChartSeries(s_idx)),
                stroke: None,
            });
            hit_regions.push(HitRegion {
                id: format!("bar-{s_idx}-{c_idx}"),
                x: bx,
                y: top,
                w,
                h,
                series_label: series.label.clone(),
                category_label: pt.category_label.clone(),
                raw_value: pt.raw_value.clone(),
                formatted_value: pt.formatted_value.clone(),
                category_filter_value: pt.category_filter_value.clone(),
            });
        }
    }
}

fn draw_horizontal_bar(
    config: &ChartConfig,
    data: &ChartData,
    plot: PlotBox,
    locale: Locale,
    primitives: &mut Vec<ChartPrimitive>,
    hit_regions: &mut Vec<HitRegion>,
) {
    let cat_count = category_count(data);
    if cat_count == 0 {
        return;
    }
    let (mut min_v, mut max_v) = (0.0_f64, 0.0_f64);
    for s in &data.series {
        for p in &s.points {
            if p.value.is_finite() {
                min_v = min_v.min(p.value);
                max_v = max_v.max(p.value);
            }
        }
    }
    let scale = compute_nice_ticks(min_v, max_v, 5);
    for &tick in &scale.ticks {
        let tx = plot.x + normalize_ratio(tick, scale.min, scale.max) * plot.w;
        if config.show_grid {
            primitives.push(ChartPrimitive::Line {
                x1: tx,
                y1: plot.y,
                x2: tx,
                y2: plot.bottom(),
                stroke: ChartColorRole::OutlineVariant,
                stroke_width: 1.0,
                dashed: tick.abs() > 1e-12,
            });
        }
        primitives.push(ChartPrimitive::Text {
            x: tx,
            y: plot.bottom() + 16.0,
            content: format_float(tick, locale),
            anchor: TextAnchor::Middle,
            role: ChartTextRole::AxisLabel,
            fill: ChartColorRole::OnSurfaceVariant,
        });
    }

    let zero_x =
        (plot.x + normalize_ratio(0.0, scale.min, scale.max) * plot.w).clamp(plot.x, plot.right());
    let categories = effective_categories(data, cat_count);
    #[allow(clippy::cast_precision_loss)]
    let slot_h = plot.h / (cat_count as f64);
    let group_h = slot_h * 0.76;
    #[allow(clippy::cast_precision_loss)]
    let bar_h = (group_h / (data.series.len().max(1) as f64)).max(2.0);
    let group_offset = (slot_h - group_h) * 0.5;

    for (c_idx, cat) in categories.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let cy = plot.y + (c_idx as f64 + 0.5) * slot_h;
        primitives.push(ChartPrimitive::Text {
            x: plot.x - 8.0,
            y: cy + 4.0,
            content: truncate_label(cat, 14),
            anchor: TextAnchor::End,
            role: ChartTextRole::AxisLabel,
            fill: ChartColorRole::OnSurfaceVariant,
        });
    }

    for (s_idx, series) in data.series.iter().enumerate() {
        for (c_idx, pt) in series.points.iter().enumerate().take(cat_count) {
            let val = sanitize(pt.value);
            let px = plot.x + normalize_ratio(val, scale.min, scale.max) * plot.w;
            let left = px.min(zero_x);
            let w = (px - zero_x).abs().max(1.0);
            #[allow(clippy::cast_precision_loss)]
            let by = plot.y + (c_idx as f64) * slot_h + group_offset + (s_idx as f64) * bar_h;
            let h = (bar_h - 2.0).max(1.5);
            primitives.push(ChartPrimitive::Rect {
                x: left,
                y: by,
                w,
                h,
                rx: 3.0_f64.min(w * 0.4).min(h * 0.4),
                fill: Some(ChartColorRole::ChartSeries(s_idx)),
                stroke: None,
            });
            hit_regions.push(HitRegion {
                id: format!("hbar-{s_idx}-{c_idx}"),
                x: left,
                y: by,
                w,
                h,
                series_label: series.label.clone(),
                category_label: pt.category_label.clone(),
                raw_value: pt.raw_value.clone(),
                formatted_value: pt.formatted_value.clone(),
                category_filter_value: pt.category_filter_value.clone(),
            });
        }
    }
}

#[allow(clippy::too_many_lines)]
fn draw_stacked_bar(
    config: &ChartConfig,
    data: &ChartData,
    plot: PlotBox,
    locale: Locale,
    primitives: &mut Vec<ChartPrimitive>,
    hit_regions: &mut Vec<HitRegion>,
) {
    let cat_count = category_count(data);
    if cat_count == 0 {
        return;
    }

    // Scale values by `max_abs` before summing so extreme finite `f64` stacks (e.g. 1e308 + 1e308)
    // can NEVER overflow to `+Inf` or produce `NaN` coordinates.
    let mut max_abs = 0.0_f64;
    for s in &data.series {
        for pt in s.points.iter().take(cat_count) {
            let v = sanitize(pt.value);
            max_abs = max_abs.max(v.abs());
        }
    }
    let norm_scale = if max_abs > 0.0 { max_abs } else { 1.0 };

    let mut pos_totals = vec![0.0_f64; cat_count];
    let mut neg_totals = vec![0.0_f64; cat_count];
    for s in &data.series {
        for (c_idx, pt) in s.points.iter().enumerate().take(cat_count) {
            let sv = sanitize(pt.value) / norm_scale;
            if sv > 0.0 {
                pos_totals[c_idx] += sv;
            } else if sv < 0.0 {
                neg_totals[c_idx] += sv;
            }
        }
    }
    let min_scaled = neg_totals.iter().copied().fold(0.0_f64, f64::min);
    let max_scaled = pos_totals.iter().copied().fold(0.0_f64, f64::max);

    let unscaled_min = min_scaled * norm_scale;
    let unscaled_max = max_scaled * norm_scale;
    let (y_min_scaled, y_max_scaled) = if unscaled_min.is_finite() && unscaled_max.is_finite() {
        let (y_min, y_max) = draw_y_axis_and_grid(
            plot,
            unscaled_min,
            unscaled_max,
            config.show_grid,
            locale,
            primitives,
        );
        (y_min / norm_scale, y_max / norm_scale)
    } else {
        // When summed totals exceed `f64::MAX`, compute ticks in normalized space and format labels safely.
        let scale = compute_nice_ticks(min_scaled, max_scaled, 5);
        for &tick in &scale.ticks {
            let ratio = normalize_ratio(tick, scale.min, scale.max);
            let y = plot.bottom() - ratio * plot.h;
            if config.show_grid {
                primitives.push(ChartPrimitive::Line {
                    x1: plot.x,
                    y1: y,
                    x2: plot.right(),
                    y2: y,
                    stroke: ChartColorRole::OutlineVariant,
                    stroke_width: 1.0,
                    dashed: tick.abs() > 1e-12,
                });
            }
            let display_val = tick * norm_scale;
            let label = if display_val.is_finite() {
                format_float(display_val, locale)
            } else {
                format!("{tick:.2}×{norm_scale:.2e}")
            };
            primitives.push(ChartPrimitive::Text {
                x: plot.x - 8.0,
                y: y + 4.0,
                content: label,
                anchor: TextAnchor::End,
                role: ChartTextRole::AxisLabel,
                fill: ChartColorRole::OnSurfaceVariant,
            });
        }
        (scale.min, scale.max)
    };

    let categories = effective_categories(data, cat_count);
    draw_x_category_labels(plot, &categories, primitives);

    #[allow(clippy::cast_precision_loss)]
    let slot_w = plot.w / (cat_count as f64);
    let bar_w = (slot_w * 0.68).max(3.0);
    let bar_offset = (slot_w - bar_w) * 0.5;

    let mut pos_acc = vec![0.0_f64; cat_count];
    let mut neg_acc = vec![0.0_f64; cat_count];

    for (s_idx, series) in data.series.iter().enumerate() {
        for (c_idx, pt) in series.points.iter().enumerate().take(cat_count) {
            let v = sanitize(pt.value);
            if v == 0.0 {
                // Skip zero-value segments instead of emitting phantom 1px rects / hit regions.
                continue;
            }
            let sv = v / norm_scale;
            let (base, top_val) = if sv > 0.0 {
                let b = pos_acc[c_idx];
                pos_acc[c_idx] += sv;
                (b, pos_acc[c_idx])
            } else {
                let b = neg_acc[c_idx];
                neg_acc[c_idx] += sv;
                (b, neg_acc[c_idx])
            };
            let y1 = plot.bottom() - normalize_ratio(base, y_min_scaled, y_max_scaled) * plot.h;
            let y2 = plot.bottom() - normalize_ratio(top_val, y_min_scaled, y_max_scaled) * plot.h;
            let top = y1.min(y2);
            let h = (y1 - y2).abs().max(1.0);
            #[allow(clippy::cast_precision_loss)]
            let bx = plot.x + (c_idx as f64) * slot_w + bar_offset;
            primitives.push(ChartPrimitive::Rect {
                x: bx,
                y: top,
                w: bar_w,
                h,
                rx: 2.0_f64.min(h * 0.4),
                fill: Some(ChartColorRole::ChartSeries(s_idx)),
                stroke: None,
            });
            hit_regions.push(HitRegion {
                id: format!("stack-{s_idx}-{c_idx}"),
                x: bx,
                y: top,
                w: bar_w,
                h,
                series_label: series.label.clone(),
                category_label: pt.category_label.clone(),
                raw_value: pt.raw_value.clone(),
                formatted_value: pt.formatted_value.clone(),
                category_filter_value: pt.category_filter_value.clone(),
            });
        }
    }
}

#[allow(clippy::too_many_lines)]
fn draw_line_or_area(
    config: &ChartConfig,
    data: &ChartData,
    plot: PlotBox,
    locale: Locale,
    filled_area: bool,
    primitives: &mut Vec<ChartPrimitive>,
    hit_regions: &mut Vec<HitRegion>,
) {
    let cat_count = category_count(data);
    if cat_count == 0 {
        return;
    }
    let (mut min_v, mut max_v) = if filled_area {
        (0.0_f64, 0.0_f64)
    } else {
        (f64::INFINITY, f64::NEG_INFINITY)
    };
    for s in &data.series {
        for p in &s.points {
            if p.value.is_finite() {
                min_v = min_v.min(p.value);
                max_v = max_v.max(p.value);
            }
        }
    }
    if !min_v.is_finite() || !max_v.is_finite() {
        min_v = 0.0;
        max_v = 1.0;
    }

    let (y_min, y_max) =
        draw_y_axis_and_grid(plot, min_v, max_v, config.show_grid, locale, primitives);
    let categories = effective_categories(data, cat_count);
    draw_x_category_labels(plot, &categories, primitives);

    let zero_y =
        (plot.bottom() - normalize_ratio(0.0, y_min, y_max) * plot.h).clamp(plot.y, plot.bottom());
    #[allow(clippy::cast_precision_loss)]
    let slot_w = plot.w / (cat_count as f64);

    for (s_idx, series) in data.series.iter().enumerate() {
        if series.points.is_empty() {
            continue;
        }
        let mut line_d = String::new();
        let mut coords: Vec<(f64, f64)> = Vec::with_capacity(series.points.len());

        for (i, pt) in series.points.iter().enumerate().take(cat_count) {
            #[allow(clippy::cast_precision_loss)]
            let x = plot.x + (i as f64 + 0.5) * slot_w;
            let y = plot.bottom() - normalize_ratio(sanitize(pt.value), y_min, y_max) * plot.h;
            if i == 0 {
                let _ = write!(line_d, "M {x:.2} {y:.2}");
            } else {
                let _ = write!(line_d, " L {x:.2} {y:.2}");
            }
            coords.push((x, y));

            hit_regions.push(HitRegion {
                id: format!("pt-{s_idx}-{i}"),
                x: x - 8.0,
                y: y - 8.0,
                w: 16.0,
                h: 16.0,
                series_label: series.label.clone(),
                category_label: pt.category_label.clone(),
                raw_value: pt.raw_value.clone(),
                formatted_value: pt.formatted_value.clone(),
                category_filter_value: pt.category_filter_value.clone(),
            });
        }

        if filled_area
            && let (Some(&(first_x, _)), Some(&(last_x, _))) = (coords.first(), coords.last())
        {
            let mut area_d = line_d.clone();
            let _ = write!(
                area_d,
                " L {last_x:.2} {zero_y:.2} L {first_x:.2} {zero_y:.2} Z"
            );
            primitives.push(ChartPrimitive::Path {
                d: area_d,
                fill: Some(ChartColorRole::ChartSeries(s_idx)),
                fill_opacity: 0.22,
                stroke: None,
                stroke_width: 0.0,
            });
        }

        if coords.len() >= 2 {
            primitives.push(ChartPrimitive::Path {
                d: line_d,
                fill: None,
                fill_opacity: 1.0,
                stroke: Some(ChartColorRole::ChartSeries(s_idx)),
                stroke_width: 2.25,
            });
        }

        for (x, y) in coords {
            primitives.push(ChartPrimitive::Circle {
                cx: x,
                cy: y,
                r: 3.5,
                fill: Some(ChartColorRole::ChartSeries(s_idx)),
                stroke: Some(ChartColorRole::Surface),
            });
        }
    }
}

fn category_count(data: &ChartData) -> usize {
    if data.categories.is_empty() {
        data.series
            .iter()
            .map(|s| s.points.len())
            .max()
            .unwrap_or(0)
    } else {
        data.categories.len()
    }
}

fn effective_categories(data: &ChartData, count: usize) -> Vec<String> {
    if !data.categories.is_empty() {
        return data.categories.clone();
    }
    if let Some(first) = data.series.first() {
        return first
            .points
            .iter()
            .take(count)
            .map(|p| p.category_label.clone())
            .collect();
    }
    Vec::new()
}

pub(crate) fn sanitize(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
