//! Platform-agnostic Vector Chart Scene engine (`ChartScene`, `ChartPrimitive`, `HitRegion`),
//! nice axis tick calculation (1/2/5×10^n), and SQLite pushdown data querying via [`QueryEngine`].

use serde::{Deserialize, Serialize};
use skra_model::{ChartConfig, ChartKind, FilterValue, Locale};

use crate::charts_draw;
pub use crate::charts_query::{query_chart_data, query_chart_data_with_options};
use crate::error::RenderError;

const fn default_one() -> f64 {
    1.0
}

/// Semantic Material 3 color role referenced by vector chart primitives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "role", content = "index", rename_all = "snake_case")]
pub enum ChartColorRole {
    /// Material 3 primary accent.
    Primary,
    /// Material 3 secondary accent.
    Secondary,
    /// Material 3 tertiary accent.
    Tertiary,
    /// Primary foreground text/axis ink.
    OnSurface,
    /// Muted foreground labels and captions.
    OnSurfaceVariant,
    /// Subtle gridlines and axis rules.
    OutlineVariant,
    /// Primary chart canvas background.
    Surface,
    /// Subtle container fill (tooltips / cards).
    SurfaceContainerLow,
    /// Indexed perceptually uniform chart series palette entry (`0..8`, wraps modulo palette length).
    ChartSeries(usize),
}

/// Horizontal text alignment anchor for [`ChartPrimitive::Text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAnchor {
    /// Left-aligned (in LTR).
    Start,
    /// Horizontally centered.
    Middle,
    /// Right-aligned (in LTR).
    End,
}

/// Semantic typography role for [`ChartPrimitive::Text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartTextRole {
    /// Chart header title.
    Title,
    /// Axis tick or category label.
    AxisLabel,
    /// Inline numeric value annotation.
    DataLabel,
    /// Series legend item label.
    Legend,
    /// Centered empty-data placeholder message.
    EmptyState,
}

/// Platform-agnostic vector drawing primitive emitted inside a [`ChartScene`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "primitive", rename_all = "snake_case")]
pub enum ChartPrimitive {
    /// Axis-aligned rectangle with optional rounded corner radius `rx`.
    Rect {
        /// Left X coordinate.
        x: f64,
        /// Top Y coordinate.
        y: f64,
        /// Width.
        w: f64,
        /// Height.
        h: f64,
        /// Corner radius.
        rx: f64,
        /// Optional fill color role.
        fill: Option<ChartColorRole>,
        /// Optional stroke color role.
        stroke: Option<ChartColorRole>,
    },
    /// Straight line segment (axes, gridlines, zero baselines).
    Line {
        /// Start X coordinate.
        x1: f64,
        /// Start Y coordinate.
        y1: f64,
        /// End X coordinate.
        x2: f64,
        /// End Y coordinate.
        y2: f64,
        /// Stroke color role.
        stroke: ChartColorRole,
        /// Stroke width in logical px/dp.
        stroke_width: f64,
        /// Dashed line hint (typically used for background gridlines).
        dashed: bool,
    },
    /// Circular marker (line/area vertices, scatter dots, legend swatches).
    Circle {
        /// Center X coordinate.
        cx: f64,
        /// Center Y coordinate.
        cy: f64,
        /// Radius.
        r: f64,
        /// Optional fill color role.
        fill: Option<ChartColorRole>,
        /// Optional stroke color role.
        stroke: Option<ChartColorRole>,
    },
    /// SVG-compatible vector path (`M`, `L`, `A`, `Z`).
    Path {
        /// Path command string.
        d: String,
        /// Optional fill color role.
        fill: Option<ChartColorRole>,
        /// Fill opacity in `[0.0, 1.0]` (defaults to `1.0`).
        #[serde(default = "default_one")]
        fill_opacity: f64,
        /// Optional stroke color role.
        stroke: Option<ChartColorRole>,
        /// Stroke width in logical px/dp.
        stroke_width: f64,
    },
    /// Positioned text label.
    Text {
        /// Anchor X coordinate.
        x: f64,
        /// Baseline Y coordinate.
        y: f64,
        /// UTF-8 label content (plain unescaped text; SVG serializer escapes XML entities).
        content: String,
        /// Text alignment anchor.
        anchor: TextAnchor,
        /// Semantic typography role.
        role: ChartTextRole,
        /// Text ink color role.
        fill: ChartColorRole,
    },
}

/// Interactive hit-test region enabling cross-platform hover tooltips and click-to-filter (`select_by`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HitRegion {
    /// Deterministic region identifier unique within the scene.
    pub id: String,
    /// Bounding box left X.
    pub x: f64,
    /// Bounding box top Y.
    pub y: f64,
    /// Bounding box width.
    pub w: f64,
    /// Bounding box height.
    pub h: f64,
    /// Series label shown in tooltips.
    pub series_label: String,
    /// Category label shown in tooltips.
    pub category_label: String,
    /// Canonical unformatted numeric string.
    pub raw_value: String,
    /// Locale-formatted display string.
    pub formatted_value: String,
    /// Optional typed filter value injected into downstream `select_by` widgets when clicked.
    #[serde(default)]
    pub category_filter_value: Option<FilterValue>,
}

/// Series legend entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartLegendItem {
    /// User-facing series or slice label.
    pub label: String,
    /// Assigned color role.
    pub color: ChartColorRole,
}

/// Complete platform-agnostic vector chart scene rendered natively on Compose Canvas or as SVG.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChartScene {
    /// Visual chart kind.
    pub kind: ChartKind,
    /// Optional chart title.
    #[serde(default)]
    pub title: Option<String>,
    /// Scene logical width.
    pub width: f64,
    /// Scene logical height.
    pub height: f64,
    /// Ordered vector primitives painted back-to-front.
    pub primitives: Vec<ChartPrimitive>,
    /// Legend items (empty when `show_legend == false` or sparkline).
    pub legend: Vec<ChartLegendItem>,
    /// Hit-test regions for tooltips and interactive selection.
    pub hit_regions: Vec<HitRegion>,
    /// `true` when no plottable data points exist.
    pub is_empty: bool,
}

/// Single plotted data point inside a [`ChartSeriesData`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChartDataPoint {
    /// Category or point label.
    pub category_label: String,
    /// Optional numeric X coordinate (used by [`ChartKind::Scatter`]).
    #[serde(default)]
    pub x: Option<f64>,
    /// Numeric Y / magnitude value.
    pub value: f64,
    /// Canonical string representation of the raw metric.
    pub raw_value: String,
    /// Locale-formatted display representation.
    pub formatted_value: String,
    /// Optional filter value representing this point's category bucket for `select_by`.
    #[serde(default)]
    pub category_filter_value: Option<FilterValue>,
}

/// Ordered series of [`ChartDataPoint`]s.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChartSeriesData {
    /// Series display label.
    pub label: String,
    /// Points aligned to [`ChartData::categories`] (or arbitrary points for `Scatter`).
    pub points: Vec<ChartDataPoint>,
}

/// Tabular/aggregated chart dataset passed into [`build_chart_scene`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChartData {
    /// Ordered category axis labels.
    pub categories: Vec<String>,
    /// One or more plotted series.
    pub series: Vec<ChartSeriesData>,
}

/// Clean human-friendly axis scale (`1/2/5 × 10^n`) with guaranteed finite bounds and step.
#[derive(Clone, Debug, PartialEq)]
pub struct NiceScale {
    /// Lower axis bound (`<= min_val`).
    pub min: f64,
    /// Upper axis bound (`>= max_val`, strictly `> min`).
    pub max: f64,
    /// Positive finite tick step.
    pub step: f64,
    /// Ordered tick values from `min` to `max`.
    pub ticks: Vec<f64>,
}

/// Maps `val` into `[0.0, 1.0]` relative to `[min, max]` without ever overflowing `max - min`
/// or `val - min` even for extreme finite `f64` ranges such as `[-1e308, 1e308]`.
#[must_use]
pub(crate) fn normalize_ratio(val: f64, min: f64, max: f64) -> f64 {
    if !val.is_finite() || !min.is_finite() || !max.is_finite() {
        return 0.0;
    }
    let scale = min.abs().max(max.abs());
    if scale == 0.0 {
        return 0.0;
    }
    let lo = min / scale;
    let hi = max / scale;
    let span = hi - lo;
    if !span.is_finite() || span.abs() <= 1e-15 {
        return 0.0;
    }
    let v = (val / scale).clamp(lo - 1e6 * span.abs(), hi + 1e6 * span.abs());
    let ratio = (v - lo) / span;
    if ratio.is_finite() { ratio } else { 0.0 }
}

/// Computes clean `1/2/5 × 10^n` axis ticks covering `[min_val, max_val]` with zero `NaN`/`Inf`,
/// including extreme finite `f64` spans such as `[-1e308, 1e308]`.
#[must_use]
pub fn compute_nice_ticks(min_val: f64, max_val: f64, max_ticks: usize) -> NiceScale {
    let target_ticks = max_ticks.clamp(2, 16);
    let (mut lo, mut hi) = if min_val.is_finite() && max_val.is_finite() {
        if min_val <= max_val {
            (min_val, max_val)
        } else {
            (max_val, min_val)
        }
    } else {
        (0.0, 1.0)
    };

    // Scale into [-10, 10] by a power of 10 so `hi - lo` and `nice_number` can NEVER overflow.
    let max_abs = lo.abs().max(hi.abs());
    if max_abs == 0.0 {
        lo = 0.0;
        hi = 1.0;
    }
    let scale = if max_abs > 1e100 || (max_abs > 0.0 && max_abs < 1e-100) {
        let exp = max_abs.log10().floor();
        let s = 10.0_f64.powf(exp);
        if s.is_finite() && s > 0.0 { s } else { 1.0 }
    } else {
        1.0
    };

    let mut slo = lo / scale;
    let mut shi = hi / scale;
    if (shi - slo).abs() <= f64::EPSILON * shi.abs().max(1.0) {
        if slo.abs() <= f64::EPSILON {
            slo = 0.0;
            shi = 1.0;
        } else if slo > 0.0 {
            slo = 0.0;
        } else {
            shi = 0.0;
        }
    }

    let s_range = shi - slo;
    let s_nice_range = nice_number(s_range, false);
    #[allow(clippy::cast_precision_loss)]
    let s_rough_step = s_nice_range / ((target_ticks - 1) as f64);
    let s_step = nice_number(s_rough_step, true).max(1e-12);

    let mut s_min = (slo / s_step).floor() * s_step;
    let mut s_max = (shi / s_step).ceil() * s_step;
    if !s_min.is_finite() || !s_max.is_finite() || s_max <= s_min {
        s_min = slo;
        s_max = if shi > slo { shi } else { slo + 1.0 };
    }

    let mut nice_min = s_min * scale;
    let mut nice_max = s_max * scale;
    if !nice_min.is_finite() {
        nice_min = lo;
    }
    if !nice_max.is_finite() {
        nice_max = hi;
    }
    if nice_max <= nice_min {
        nice_min = 0.0;
        nice_max = 1.0;
    }

    let mut step = s_step * scale;
    if !step.is_finite() || step <= 0.0 {
        let half_span = (nice_max * 0.5 - nice_min * 0.5).abs();
        #[allow(clippy::cast_precision_loss)]
        let fallback = (half_span / ((target_ticks - 1) as f64)) * 2.0;
        step = if fallback.is_finite() && fallback > 0.0 {
            fallback
        } else {
            half_span.max(1e-12)
        };
    }

    let mut ticks = Vec::with_capacity(target_ticks + 2);
    let limit = s_max + s_step * 0.5;
    for k in 0..32usize {
        #[allow(clippy::cast_precision_loss)]
        let sv = s_min + (k as f64) * s_step;
        if sv > limit {
            break;
        }
        let cleaned_s = if sv.abs() < s_step * 1e-9 { 0.0 } else { sv };
        let tv = cleaned_s * scale;
        if tv.is_finite() && tv >= nice_min && tv <= nice_max {
            ticks.push(tv);
        }
    }
    if ticks.len() < 2 {
        ticks = vec![nice_min, nice_max];
    }

    NiceScale {
        min: nice_min,
        max: nice_max,
        step,
        ticks,
    }
}

fn nice_number(range: f64, round: bool) -> f64 {
    if !range.is_finite() || range <= 0.0 {
        return 1.0;
    }
    let exp = range.log10().floor();
    let pow10 = 10.0_f64.powf(exp);
    let frac = range / pow10;
    let nice_frac = if round {
        if frac < 1.5 {
            1.0
        } else if frac < 3.0 {
            2.0
        } else if frac < 7.0 {
            5.0
        } else {
            10.0
        }
    } else if frac <= 1.0 {
        1.0
    } else if frac <= 2.0 {
        2.0
    } else if frac <= 5.0 {
        5.0
    } else {
        10.0
    };
    let res = nice_frac * pow10;
    if res.is_finite() && res > 0.0 {
        res
    } else {
        1.0
    }
}

/// Builds a deterministic [`ChartScene`] for any of the 9 supported [`ChartKind`]s.
///
/// # Errors
/// Returns [`RenderError::InvalidGeometry`] when `width` or `height` is non-finite or `<= 0.0`.
pub fn build_chart_scene(
    config: &ChartConfig,
    data: &ChartData,
    width: f64,
    height: f64,
    locale: Locale,
) -> Result<ChartScene, RenderError> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err(RenderError::InvalidGeometry {
            detail: format!(
                "chart canvas dimensions must be finite and positive, got {width}x{height}"
            ),
        });
    }
    Ok(charts_draw::render_scene(
        config, data, width, height, locale,
    ))
}

/// Checks that every floating-point coordinate in a [`ChartScene`] is finite (never `NaN`/`Inf`).
#[must_use]
pub fn scene_coords_are_finite(scene: &ChartScene) -> bool {
    if !scene.width.is_finite() || !scene.height.is_finite() {
        return false;
    }
    for prim in &scene.primitives {
        let ok = match prim {
            ChartPrimitive::Rect { x, y, w, h, rx, .. } => {
                x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && rx.is_finite()
            }
            ChartPrimitive::Line {
                x1,
                y1,
                x2,
                y2,
                stroke_width,
                ..
            } => {
                x1.is_finite()
                    && y1.is_finite()
                    && x2.is_finite()
                    && y2.is_finite()
                    && stroke_width.is_finite()
            }
            ChartPrimitive::Circle { cx, cy, r, .. } => {
                cx.is_finite() && cy.is_finite() && r.is_finite()
            }
            ChartPrimitive::Path {
                d,
                fill_opacity,
                stroke_width,
                ..
            } => {
                fill_opacity.is_finite()
                    && stroke_width.is_finite()
                    && !d.contains("NaN")
                    && !d.contains("inf")
                    && !d.contains("Inf")
            }
            ChartPrimitive::Text { x, y, .. } => x.is_finite() && y.is_finite(),
        };
        if !ok {
            return false;
        }
    }
    for hr in &scene.hit_regions {
        if !hr.x.is_finite() || !hr.y.is_finite() || !hr.w.is_finite() || !hr.h.is_finite() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use skra_model::{AggregateFunc, TableId};

    use super::*;

    fn sample_config(kind: ChartKind) -> ChartConfig {
        ChartConfig {
            kind,
            table_id: TableId::new_v7(),
            filter: None,
            category_column: None,
            value_columns: Vec::new(),
            aggregate: AggregateFunc::CountRows,
            series_column: None,
            x_column: None,
            y_column: None,
            title: Some("Sales <Q4>".to_owned()),
            show_legend: true,
            show_grid: true,
            max_categories: None,
        }
    }

    fn sample_data() -> ChartData {
        ChartData {
            categories: vec!["Q1".to_owned(), "Q2".to_owned(), "Q3".to_owned()],
            series: vec![
                ChartSeriesData {
                    label: "North".to_owned(),
                    points: vec![
                        ChartDataPoint {
                            category_label: "Q1".to_owned(),
                            x: Some(1.0),
                            value: 120.0,
                            raw_value: "120".to_owned(),
                            formatted_value: "120".to_owned(),
                            category_filter_value: Some(FilterValue::Text("Q1".to_owned())),
                        },
                        ChartDataPoint {
                            category_label: "Q2".to_owned(),
                            x: Some(2.0),
                            value: -40.0,
                            raw_value: "-40".to_owned(),
                            formatted_value: "-40".to_owned(),
                            category_filter_value: Some(FilterValue::Text("Q2".to_owned())),
                        },
                        ChartDataPoint {
                            category_label: "Q3".to_owned(),
                            x: Some(3.0),
                            value: 260.0,
                            raw_value: "260".to_owned(),
                            formatted_value: "260".to_owned(),
                            category_filter_value: Some(FilterValue::Text("Q3".to_owned())),
                        },
                    ],
                },
                ChartSeriesData {
                    label: "South".to_owned(),
                    points: vec![
                        ChartDataPoint {
                            category_label: "Q1".to_owned(),
                            x: Some(1.5),
                            value: 80.0,
                            raw_value: "80".to_owned(),
                            formatted_value: "80".to_owned(),
                            category_filter_value: Some(FilterValue::Text("Q1".to_owned())),
                        },
                        ChartDataPoint {
                            category_label: "Q2".to_owned(),
                            x: Some(2.5),
                            value: 95.0,
                            raw_value: "95".to_owned(),
                            formatted_value: "95".to_owned(),
                            category_filter_value: Some(FilterValue::Text("Q2".to_owned())),
                        },
                        ChartDataPoint {
                            category_label: "Q3".to_owned(),
                            x: Some(3.5),
                            value: 150.0,
                            raw_value: "150".to_owned(),
                            formatted_value: "150".to_owned(),
                            category_filter_value: Some(FilterValue::Text("Q3".to_owned())),
                        },
                    ],
                },
            ],
        }
    }

    #[test]
    fn nice_ticks_handles_edge_cases_without_nan_or_inf() {
        for (lo, hi) in [
            (0.0, 0.0),
            (42.0, 42.0),
            (-100.0, -100.0),
            (-250.0, 750.0),
            (0.0, 1e12),
            (f64::NAN, f64::INFINITY),
        ] {
            let scale = compute_nice_ticks(lo, hi, 5);
            assert!(scale.step.is_finite() && scale.step > 0.0);
            assert!(scale.min.is_finite() && scale.max.is_finite() && scale.max > scale.min);
            assert!(scale.ticks.len() >= 2);
            assert!(scale.ticks.iter().all(|t| t.is_finite()));
        }
    }

    #[test]
    fn all_nine_chart_kinds_render_cleanly_with_finite_coords_and_hit_regions()
    -> Result<(), Box<dyn std::error::Error>> {
        let data = sample_data();
        for kind in [
            ChartKind::Bar,
            ChartKind::HorizontalBar,
            ChartKind::StackedBar,
            ChartKind::Line,
            ChartKind::Area,
            ChartKind::Donut,
            ChartKind::Pie,
            ChartKind::Scatter,
            ChartKind::Sparkline,
        ] {
            let cfg = sample_config(kind);
            let scene = build_chart_scene(&cfg, &data, 640.0, 360.0, Locale::En)?;
            assert!(!scene.is_empty, "kind {kind:?} should not be empty");
            assert!(
                !scene.primitives.is_empty(),
                "kind {kind:?} missing primitives"
            );
            assert!(
                !scene.hit_regions.is_empty(),
                "kind {kind:?} missing hit regions"
            );
            assert!(
                scene_coords_are_finite(&scene),
                "non-finite coords in {kind:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn empty_all_zero_and_single_point_datasets_never_produce_nan()
    -> Result<(), Box<dyn std::error::Error>> {
        let empty = ChartData::default();
        let all_zero = ChartData {
            categories: vec!["A".to_owned(), "B".to_owned()],
            series: vec![ChartSeriesData {
                label: "Zero".to_owned(),
                points: vec![
                    ChartDataPoint {
                        category_label: "A".to_owned(),
                        x: Some(0.0),
                        value: 0.0,
                        raw_value: "0".to_owned(),
                        formatted_value: "0".to_owned(),
                        category_filter_value: None,
                    },
                    ChartDataPoint {
                        category_label: "B".to_owned(),
                        x: Some(0.0),
                        value: 0.0,
                        raw_value: "0".to_owned(),
                        formatted_value: "0".to_owned(),
                        category_filter_value: None,
                    },
                ],
            }],
        };
        let single = ChartData {
            categories: vec!["Only".to_owned()],
            series: vec![ChartSeriesData {
                label: "One".to_owned(),
                points: vec![ChartDataPoint {
                    category_label: "Only".to_owned(),
                    x: Some(5.0),
                    value: 99.0,
                    raw_value: "99".to_owned(),
                    formatted_value: "99".to_owned(),
                    category_filter_value: None,
                }],
            }],
        };

        for kind in [
            ChartKind::Bar,
            ChartKind::HorizontalBar,
            ChartKind::StackedBar,
            ChartKind::Line,
            ChartKind::Area,
            ChartKind::Donut,
            ChartKind::Pie,
            ChartKind::Scatter,
            ChartKind::Sparkline,
        ] {
            let cfg = sample_config(kind);
            let s_empty = build_chart_scene(&cfg, &empty, 400.0, 240.0, Locale::De)?;
            assert!(s_empty.is_empty);
            assert!(scene_coords_are_finite(&s_empty));

            let s_zero = build_chart_scene(&cfg, &all_zero, 400.0, 240.0, Locale::En)?;
            assert!(scene_coords_are_finite(&s_zero));

            let s_single = build_chart_scene(&cfg, &single, 400.0, 240.0, Locale::En)?;
            assert!(scene_coords_are_finite(&s_single));
        }

        assert!(matches!(
            build_chart_scene(
                &sample_config(ChartKind::Bar),
                &empty,
                0.0,
                100.0,
                Locale::En
            ),
            Err(RenderError::InvalidGeometry { .. })
        ));
        Ok(())
    }

    #[test]
    fn f019_extreme_finite_f64_ranges_always_produce_finite_coords()
    -> Result<(), Box<dyn std::error::Error>> {
        // Direct nice_ticks check on extreme spans where `hi - lo` would overflow f64.
        for (lo, hi) in [
            (-1e308, 1e308),
            (0.0, 1.5e308),
            (-1.5e308, 0.0),
            (1e308, 1e308),
            (-1e-305, 1e-305),
        ] {
            let scale = compute_nice_ticks(lo, hi, 5);
            assert!(scale.min.is_finite() && scale.max.is_finite() && scale.max > scale.min);
            assert!(scale.step.is_finite() && scale.step > 0.0);
            assert!(scale.ticks.len() >= 2 && scale.ticks.iter().all(|t| t.is_finite()));
        }

        let extreme_data = ChartData {
            categories: vec!["Min".to_owned(), "Max".to_owned()],
            series: vec![
                ChartSeriesData {
                    label: "S1".to_owned(),
                    points: vec![
                        ChartDataPoint {
                            category_label: "Min".to_owned(),
                            x: Some(-1e308),
                            value: -1e308,
                            raw_value: "-1e308".to_owned(),
                            formatted_value: "-1e308".to_owned(),
                            category_filter_value: None,
                        },
                        ChartDataPoint {
                            category_label: "Max".to_owned(),
                            x: Some(1e308),
                            value: 1e308,
                            raw_value: "1e308".to_owned(),
                            formatted_value: "1e308".to_owned(),
                            category_filter_value: None,
                        },
                    ],
                },
                ChartSeriesData {
                    label: "S2".to_owned(),
                    points: vec![
                        ChartDataPoint {
                            category_label: "Min".to_owned(),
                            x: Some(1e308),
                            value: 1e308,
                            raw_value: "1e308".to_owned(),
                            formatted_value: "1e308".to_owned(),
                            category_filter_value: None,
                        },
                        ChartDataPoint {
                            category_label: "Max".to_owned(),
                            x: Some(1.5e308),
                            value: 1.5e308,
                            raw_value: "1.5e308".to_owned(),
                            formatted_value: "1.5e308".to_owned(),
                            category_filter_value: None,
                        },
                    ],
                },
            ],
        };

        for kind in [
            ChartKind::Bar,
            ChartKind::HorizontalBar,
            ChartKind::StackedBar,
            ChartKind::Line,
            ChartKind::Area,
            ChartKind::Donut,
            ChartKind::Pie,
            ChartKind::Scatter,
            ChartKind::Sparkline,
        ] {
            let scene = build_chart_scene(
                &sample_config(kind),
                &extreme_data,
                500.0,
                300.0,
                Locale::En,
            )?;
            assert!(
                scene_coords_are_finite(&scene),
                "non-finite coords on extreme f64 in {kind:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn f028_line_x_alignment_pie_empty_stacked_zero_and_area_fill_opacity()
    -> Result<(), Box<dyn std::error::Error>> {
        let data = sample_data();
        let line_scene = build_chart_scene(
            &sample_config(ChartKind::Line),
            &data,
            600.0,
            300.0,
            Locale::En,
        )?;

        // Category label X coords must match Line vertex circle X coords (slot centers).
        let label_xs: Vec<f64> = line_scene
            .primitives
            .iter()
            .filter_map(|p| match p {
                ChartPrimitive::Text {
                    x,
                    content,
                    role: ChartTextRole::AxisLabel,
                    ..
                } if matches!(content.as_str(), "Q1" | "Q2" | "Q3") => Some(*x),
                _ => None,
            })
            .collect();
        let circle_xs: Vec<f64> = line_scene
            .primitives
            .iter()
            .filter_map(|p| match p {
                ChartPrimitive::Circle { cx, r, .. } if (*r - 3.5).abs() < 1e-6 => Some(*cx),
                _ => None,
            })
            .take(3)
            .collect();
        assert_eq!(label_xs.len(), 3);
        assert_eq!(circle_xs.len(), 3);
        for (lx, cx) in label_xs.iter().zip(circle_xs.iter()) {
            assert!((lx - cx).abs() < 1e-6, "label x {lx} != line vertex x {cx}");
        }

        // Area chart emits explicit `fill_opacity: 0.22` in ChartPrimitive::Path IR.
        let area_scene = build_chart_scene(
            &sample_config(ChartKind::Area),
            &data,
            600.0,
            300.0,
            Locale::En,
        )?;
        assert!(area_scene.primitives.iter().any(|p| matches!(
            p,
            ChartPrimitive::Path {
                fill: Some(_),
                fill_opacity,
                ..
            } if (*fill_opacity - 0.22).abs() < 1e-6
        )));

        // Pie / Donut with all-zero values sets `is_empty == true`.
        let zero_data = ChartData {
            categories: vec!["A".to_owned()],
            series: vec![ChartSeriesData {
                label: "Zero".to_owned(),
                points: vec![ChartDataPoint {
                    category_label: "A".to_owned(),
                    x: None,
                    value: 0.0,
                    raw_value: "0".to_owned(),
                    formatted_value: "0".to_owned(),
                    category_filter_value: None,
                }],
            }],
        };
        for radial in [ChartKind::Pie, ChartKind::Donut] {
            let scene =
                build_chart_scene(&sample_config(radial), &zero_data, 400.0, 240.0, Locale::En)?;
            assert!(
                scene.is_empty,
                "{radial:?} with zero values must set is_empty=true"
            );
        }

        // StackedBar skips zero-value segments instead of emitting phantom 1px rects/hit regions.
        let stacked_scene = build_chart_scene(
            &sample_config(ChartKind::StackedBar),
            &zero_data,
            400.0,
            240.0,
            Locale::En,
        )?;
        assert_eq!(stacked_scene.hit_regions.len(), 0);
        Ok(())
    }
}
