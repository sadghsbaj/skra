//! Radial (Donut, Pie), Scatter, and Sparkline vector chart primitive builders.

use core::f64::consts::{FRAC_PI_2, TAU};
use std::fmt::Write as _;

use skra_model::{ChartConfig, Locale};

use crate::charts::{
    ChartColorRole, ChartData, ChartLegendItem, ChartPrimitive, ChartTextRole, HitRegion,
    TextAnchor, compute_nice_ticks, normalize_ratio,
};
use crate::charts_draw::{PlotBox, draw_y_axis_and_grid, sanitize};
use crate::format::format_float;

/// Draws a Pie or Donut chart and returns `true` iff at least one positive slice was rendered.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_radial(
    is_donut: bool,
    data: &ChartData,
    plot: PlotBox,
    locale: Locale,
    show_legend: bool,
    primitives: &mut Vec<ChartPrimitive>,
    hit_regions: &mut Vec<HitRegion>,
    legend: &mut Vec<ChartLegendItem>,
) -> bool {
    let Some(series) = data.series.first() else {
        return false;
    };
    let positive: Vec<(usize, &crate::charts::ChartDataPoint, f64)> = series
        .points
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let v = sanitize(p.value);
            if v > 0.0 { Some((i, p, v)) } else { None }
        })
        .collect();

    let max_val = positive.iter().map(|(_, _, v)| *v).fold(0.0_f64, f64::max);
    let scaled_total: f64 = if max_val > 0.0 {
        positive.iter().map(|(_, _, v)| *v / max_val).sum()
    } else {
        0.0
    };
    let cx = plot.x + plot.w * 0.5;
    let cy = plot.y + plot.h * 0.5;
    let outer_r = (plot.w.min(plot.h) * 0.44).max(4.0);
    let inner_r = if is_donut { outer_r * 0.56 } else { 0.0 };

    if scaled_total <= 0.0 || !scaled_total.is_finite() || positive.is_empty() {
        let msg = match locale {
            Locale::En => "No positive values",
            Locale::De => "Keine positiven Werte",
        };
        primitives.push(ChartPrimitive::Text {
            x: cx,
            y: cy,
            content: msg.to_owned(),
            anchor: TextAnchor::Middle,
            role: ChartTextRole::EmptyState,
            fill: ChartColorRole::OnSurfaceVariant,
        });
        return false;
    }

    let mut angle = -FRAC_PI_2;
    for (slice_idx, (_, pt, val)) in positive.iter().enumerate() {
        let frac = (val / max_val) / scaled_total;
        let sweep = frac * TAU;
        let end_angle = angle + sweep;
        let role = ChartColorRole::ChartSeries(slice_idx);

        if show_legend {
            legend.push(ChartLegendItem {
                label: pt.category_label.clone(),
                color: role,
            });
        }

        let d = if positive.len() == 1 || sweep >= TAU - 1e-6 {
            full_ring_or_circle_path(cx, cy, outer_r, inner_r)
        } else {
            wedge_or_donut_path(cx, cy, outer_r, inner_r, angle, end_angle)
        };
        primitives.push(ChartPrimitive::Path {
            d,
            fill: Some(role),
            fill_opacity: 1.0,
            stroke: Some(ChartColorRole::Surface),
            stroke_width: 1.5,
        });

        let mid = angle + sweep * 0.5;
        let hit_r = if is_donut {
            f64::midpoint(inner_r, outer_r)
        } else {
            outer_r * 0.55
        };
        let hx = cx + hit_r * mid.cos();
        let hy = cy + hit_r * mid.sin();
        hit_regions.push(HitRegion {
            id: format!("slice-{slice_idx}"),
            x: hx - 12.0,
            y: hy - 12.0,
            w: 24.0,
            h: 24.0,
            series_label: series.label.clone(),
            category_label: pt.category_label.clone(),
            raw_value: pt.raw_value.clone(),
            formatted_value: pt.formatted_value.clone(),
            category_filter_value: pt.category_filter_value.clone(),
        });
        angle = end_angle;
    }
    true
}

fn wedge_or_donut_path(
    cx: f64,
    cy: f64,
    outer_r: f64,
    inner_r: f64,
    start: f64,
    end: f64,
) -> String {
    let large_arc = i32::from((end - start) > core::f64::consts::PI);
    let ox1 = cx + outer_r * start.cos();
    let oy1 = cy + outer_r * start.sin();
    let ox2 = cx + outer_r * end.cos();
    let oy2 = cy + outer_r * end.sin();

    if inner_r <= 0.0 {
        format!(
            "M {cx:.2} {cy:.2} L {ox1:.2} {oy1:.2} A {outer_r:.2} {outer_r:.2} 0 {large_arc} 1 {ox2:.2} {oy2:.2} Z"
        )
    } else {
        let ix1 = cx + inner_r * end.cos();
        let iy1 = cy + inner_r * end.sin();
        let ix2 = cx + inner_r * start.cos();
        let iy2 = cy + inner_r * start.sin();
        format!(
            "M {ox1:.2} {oy1:.2} A {outer_r:.2} {outer_r:.2} 0 {large_arc} 1 {ox2:.2} {oy2:.2} L {ix1:.2} {iy1:.2} A {inner_r:.2} {inner_r:.2} 0 {large_arc} 0 {ix2:.2} {iy2:.2} Z"
        )
    }
}

fn full_ring_or_circle_path(cx: f64, cy: f64, outer_r: f64, inner_r: f64) -> String {
    let top_y = cy - outer_r;
    let bot_y = cy + outer_r;
    if inner_r <= 0.0 {
        format!(
            "M {cx:.2} {top_y:.2} A {outer_r:.2} {outer_r:.2} 0 1 1 {cx:.2} {bot_y:.2} A {outer_r:.2} {outer_r:.2} 0 1 1 {cx:.2} {top_y:.2} Z"
        )
    } else {
        let in_top = cy - inner_r;
        let in_bot = cy + inner_r;
        format!(
            "M {cx:.2} {top_y:.2} A {outer_r:.2} {outer_r:.2} 0 1 1 {cx:.2} {bot_y:.2} A {outer_r:.2} {outer_r:.2} 0 1 1 {cx:.2} {top_y:.2} M {cx:.2} {in_top:.2} A {inner_r:.2} {inner_r:.2} 0 1 0 {cx:.2} {in_bot:.2} A {inner_r:.2} {inner_r:.2} 0 1 0 {cx:.2} {in_top:.2} Z"
        )
    }
}

pub(crate) fn draw_scatter(
    config: &ChartConfig,
    data: &ChartData,
    plot: PlotBox,
    locale: Locale,
    primitives: &mut Vec<ChartPrimitive>,
    hit_regions: &mut Vec<HitRegion>,
) {
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);

    for s in &data.series {
        for (i, pt) in s.points.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let xv = pt.x.unwrap_or(i as f64);
            if xv.is_finite() && pt.value.is_finite() {
                min_x = min_x.min(xv);
                max_x = max_x.max(xv);
                min_y = min_y.min(pt.value);
                max_y = max_y.max(pt.value);
            }
        }
    }
    if !min_x.is_finite() || !min_y.is_finite() {
        min_x = 0.0;
        max_x = 1.0;
        min_y = 0.0;
        max_y = 1.0;
    }

    let (y_min, y_max) =
        draw_y_axis_and_grid(plot, min_y, max_y, config.show_grid, locale, primitives);
    let x_scale = compute_nice_ticks(min_x, max_x, 5);

    for &tick in &x_scale.ticks {
        let tx = plot.x + normalize_ratio(tick, x_scale.min, x_scale.max) * plot.w;
        if config.show_grid {
            primitives.push(ChartPrimitive::Line {
                x1: tx,
                y1: plot.y,
                x2: tx,
                y2: plot.bottom(),
                stroke: ChartColorRole::OutlineVariant,
                stroke_width: 1.0,
                dashed: true,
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

    for (s_idx, series) in data.series.iter().enumerate() {
        for (i, pt) in series.points.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let xv = sanitize(pt.x.unwrap_or(i as f64));
            let yv = sanitize(pt.value);
            let px = plot.x + normalize_ratio(xv, x_scale.min, x_scale.max) * plot.w;
            let py = plot.bottom() - normalize_ratio(yv, y_min, y_max) * plot.h;
            primitives.push(ChartPrimitive::Circle {
                cx: px,
                cy: py,
                r: 4.5,
                fill: Some(ChartColorRole::ChartSeries(s_idx)),
                stroke: Some(ChartColorRole::Surface),
            });
            hit_regions.push(HitRegion {
                id: format!("scatter-{s_idx}-{i}"),
                x: px - 8.0,
                y: py - 8.0,
                w: 16.0,
                h: 16.0,
                series_label: series.label.clone(),
                category_label: pt.category_label.clone(),
                raw_value: pt.raw_value.clone(),
                formatted_value: pt.formatted_value.clone(),
                category_filter_value: pt.category_filter_value.clone(),
            });
        }
    }
}

pub(crate) fn draw_sparkline(
    data: &ChartData,
    plot: PlotBox,
    primitives: &mut Vec<ChartPrimitive>,
    hit_regions: &mut Vec<HitRegion>,
) {
    let Some(series) = data.series.first() else {
        return;
    };
    if series.points.is_empty() {
        return;
    }
    let min_v = series
        .points
        .iter()
        .map(|p| sanitize(p.value))
        .fold(f64::INFINITY, f64::min);
    let max_v = series
        .points
        .iter()
        .map(|p| sanitize(p.value))
        .fold(f64::NEG_INFINITY, f64::max);
    let max_abs = min_v.abs().max(max_v.abs());
    let flat = max_abs == 0.0 || ((max_v / max_abs) - (min_v / max_abs)).abs() <= 1e-12;
    let n = series.points.len();
    #[allow(clippy::cast_precision_loss)]
    let denom = if n > 1 { (n - 1) as f64 } else { 1.0 };

    let mut path_d = String::new();
    let mut last_coord = (plot.x + plot.w * 0.5, plot.y + plot.h * 0.5);

    for (i, pt) in series.points.iter().enumerate() {
        let x = if n == 1 {
            plot.x + plot.w * 0.5
        } else {
            #[allow(clippy::cast_precision_loss)]
            {
                plot.x + ((i as f64) / denom) * plot.w
            }
        };
        let norm = if flat {
            0.5
        } else {
            normalize_ratio(sanitize(pt.value), min_v, max_v)
        };
        let y = plot.bottom() - norm * plot.h;
        if i == 0 {
            let _ = write!(path_d, "M {x:.2} {y:.2}");
        } else {
            let _ = write!(path_d, " L {x:.2} {y:.2}");
        }
        last_coord = (x, y);

        hit_regions.push(HitRegion {
            id: format!("spark-{i}"),
            x: x - 6.0,
            y: y - 6.0,
            w: 12.0,
            h: 12.0,
            series_label: series.label.clone(),
            category_label: pt.category_label.clone(),
            raw_value: pt.raw_value.clone(),
            formatted_value: pt.formatted_value.clone(),
            category_filter_value: pt.category_filter_value.clone(),
        });
    }

    if n >= 2 {
        primitives.push(ChartPrimitive::Path {
            d: path_d,
            fill: None,
            fill_opacity: 1.0,
            stroke: Some(ChartColorRole::Primary),
            stroke_width: 2.0,
        });
    }
    primitives.push(ChartPrimitive::Circle {
        cx: last_coord.0,
        cy: last_coord.1,
        r: 3.0,
        fill: Some(ChartColorRole::Primary),
        stroke: None,
    });
}
