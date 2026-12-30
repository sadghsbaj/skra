//! Deterministic, XML-escaped SVG 1.1 serializer for [`ChartScene`] with Light/Dark
//! Material 3 Expressive palettes derived from `schemas/tokens/design-tokens.json`.

use std::fmt::Write as _;

use crate::charts::{ChartColorRole, ChartPrimitive, ChartScene, ChartTextRole, TextAnchor};

/// Concrete sRGB hex color palette matching Skra's Material 3 Expressive OKLCH design tokens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartThemePalette {
    /// Material 3 primary accent (`#RRGGBB`).
    pub primary: String,
    /// Material 3 secondary accent (`#RRGGBB`).
    pub secondary: String,
    /// Material 3 tertiary accent (`#RRGGBB`).
    pub tertiary: String,
    /// Primary foreground ink (`#RRGGBB`).
    pub on_surface: String,
    /// Secondary/muted foreground ink (`#RRGGBB`).
    pub on_surface_variant: String,
    /// Gridline / divider color (`#RRGGBB`).
    pub outline_variant: String,
    /// Canvas background color (`#RRGGBB`).
    pub surface: String,
    /// Elevated container fill (`#RRGGBB`).
    pub surface_container_low: String,
    /// 8-color perceptually uniform chart series palette (`#RRGGBB`).
    pub chart_series: Vec<String>,
}

impl ChartThemePalette {
    /// Light theme sRGB palette matching `schemas/tokens/design-tokens.json` (`SkraColors.Light`).
    #[must_use]
    pub fn light() -> Self {
        Self {
            primary: "#015E79".to_owned(),
            secondary: "#4C616D".to_owned(),
            tertiary: "#5E5B82".to_owned(),
            on_surface: "#181C20".to_owned(),
            on_surface_variant: "#434A50".to_owned(),
            outline_variant: "#C1C6CC".to_owned(),
            surface: "#F7F9FC".to_owned(),
            surface_container_low: "#F1F4F7".to_owned(),
            chart_series: vec![
                "#007493".to_owned(),
                "#1F7C4B".to_owned(),
                "#6C59AA".to_owned(),
                "#9C5300".to_owned(),
                "#A6415E".to_owned(),
                "#007974".to_owned(),
                "#586B80".to_owned(),
                "#7F6600".to_owned(),
            ],
        }
    }

    /// Dark theme sRGB palette matching `schemas/tokens/design-tokens.json` (`SkraColors.Dark`).
    #[must_use]
    pub fn dark() -> Self {
        Self {
            primary: "#88D0EC".to_owned(),
            secondary: "#B3C8D3".to_owned(),
            tertiary: "#C2BFE7".to_owned(),
            on_surface: "#DEE2E6".to_owned(),
            on_surface_variant: "#C1C6CC".to_owned(),
            outline_variant: "#434A50".to_owned(),
            surface: "#0F1316".to_owned(),
            surface_container_low: "#171C1F".to_owned(),
            chart_series: vec![
                "#6DC8EB".to_owned(),
                "#81CF9D".to_owned(),
                "#BCAEF9".to_owned(),
                "#F2A86E".to_owned(),
                "#F99BB1".to_owned(),
                "#6ACEC8".to_owned(),
                "#ACBDCF".to_owned(),
                "#D3B968".to_owned(),
            ],
        }
    }

    /// Resolves a semantic [`ChartColorRole`] into its concrete hex color string.
    #[must_use]
    pub fn resolve(&self, role: ChartColorRole) -> &str {
        match role {
            ChartColorRole::Primary => &self.primary,
            ChartColorRole::Secondary => &self.secondary,
            ChartColorRole::Tertiary => &self.tertiary,
            ChartColorRole::OnSurface => &self.on_surface,
            ChartColorRole::OnSurfaceVariant => &self.on_surface_variant,
            ChartColorRole::OutlineVariant => &self.outline_variant,
            ChartColorRole::Surface => &self.surface,
            ChartColorRole::SurfaceContainerLow => &self.surface_container_low,
            ChartColorRole::ChartSeries(idx) => {
                if self.chart_series.is_empty() {
                    &self.primary
                } else {
                    &self.chart_series[idx % self.chart_series.len()]
                }
            }
        }
    }
}

/// Renders a [`ChartScene`] deterministically into an XML-escaped SVG 1.1 document.
///
/// All text nodes, titles, and attribute values are strictly XML-escaped so untrusted user
/// labels (e.g. `<script>`, quotes, `&`) can never inject raw markup.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn render_chart_to_svg(scene: &ChartScene, palette: &ChartThemePalette) -> String {
    let w = safe_num(scene.width);
    let h = safe_num(scene.height);
    let mut out = String::with_capacity(2_048);
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w} {h}\" width=\"{w}\" height=\"{h}\" role=\"img\">"
    );
    if let Some(ref title) = scene.title {
        let _ = writeln!(out, "  <title>{}</title>", escape_xml(title));
    }

    for prim in &scene.primitives {
        match prim {
            ChartPrimitive::Rect {
                x,
                y,
                w,
                h,
                rx,
                fill,
                stroke,
            } => {
                let fill_attr = fill.map_or("none", |c| palette.resolve(c));
                let stroke_attr = stroke.map_or("none", |c| palette.resolve(c));
                let _ = writeln!(
                    out,
                    "  <rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"{}\" stroke=\"{}\" />",
                    safe_num(*x),
                    safe_num(*y),
                    safe_num(*w),
                    safe_num(*h),
                    safe_num(*rx),
                    escape_xml_attr(fill_attr),
                    escape_xml_attr(stroke_attr),
                );
            }
            ChartPrimitive::Line {
                x1,
                y1,
                x2,
                y2,
                stroke,
                stroke_width,
                dashed,
            } => {
                let dash = if *dashed {
                    " stroke-dasharray=\"4 3\""
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "  <line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"{}\"{dash} />",
                    safe_num(*x1),
                    safe_num(*y1),
                    safe_num(*x2),
                    safe_num(*y2),
                    escape_xml_attr(palette.resolve(*stroke)),
                    safe_num(*stroke_width),
                );
            }
            ChartPrimitive::Circle {
                cx,
                cy,
                r,
                fill,
                stroke,
            } => {
                let fill_attr = fill.map_or("none", |c| palette.resolve(c));
                let stroke_attr = stroke.map_or("none", |c| palette.resolve(c));
                let _ = writeln!(
                    out,
                    "  <circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{}\" stroke=\"{}\" />",
                    safe_num(*cx),
                    safe_num(*cy),
                    safe_num(*r),
                    escape_xml_attr(fill_attr),
                    escape_xml_attr(stroke_attr),
                );
            }
            ChartPrimitive::Path {
                d,
                fill,
                fill_opacity,
                stroke,
                stroke_width,
            } => {
                let fill_attr = fill.map_or("none", |c| palette.resolve(c));
                let stroke_attr = stroke.map_or("none", |c| palette.resolve(c));
                let opacity_attr = if fill.is_some() && fill_opacity.is_finite() {
                    let clamped = fill_opacity.clamp(0.0, 1.0);
                    if (clamped - 1.0).abs() > 1e-6 {
                        format!(" fill-opacity=\"{}\"", safe_num(clamped))
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                let _ = writeln!(
                    out,
                    "  <path d=\"{}\" fill=\"{}\"{opacity_attr} stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\" />",
                    escape_xml_attr(d),
                    escape_xml_attr(fill_attr),
                    escape_xml_attr(stroke_attr),
                    safe_num(*stroke_width),
                );
            }
            ChartPrimitive::Text {
                x,
                y,
                content,
                anchor,
                role,
                fill,
            } => {
                let anchor_str = match anchor {
                    TextAnchor::Start => "start",
                    TextAnchor::Middle => "middle",
                    TextAnchor::End => "end",
                };
                let (font_size, font_weight) = match role {
                    ChartTextRole::Title => (15, 600),
                    ChartTextRole::AxisLabel | ChartTextRole::Legend => (11, 400),
                    ChartTextRole::DataLabel => (11, 500),
                    ChartTextRole::EmptyState => (13, 400),
                };
                let _ = writeln!(
                    out,
                    "  <text x=\"{}\" y=\"{}\" text-anchor=\"{anchor_str}\" font-family=\"system-ui, sans-serif\" font-size=\"{font_size}\" font-weight=\"{font_weight}\" fill=\"{}\">{}</text>",
                    safe_num(*x),
                    safe_num(*y),
                    escape_xml_attr(palette.resolve(*fill)),
                    escape_xml(content),
                );
            }
        }
    }

    out.push_str("</svg>\n");
    out
}

fn safe_num(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_owned();
    }
    let normalized = if v.abs() < 1e-9 { 0.0 } else { v };
    let s = format!("{normalized:.2}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Returns `true` iff `ch` is permitted in XML 1.0 (Fifth Edition, §2.2).
const fn is_valid_xml_char(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n'
            | '\r'
            | '\u{20}'..='\u{D7FF}'
            | '\u{E000}'..='\u{FFFD}'
            | '\u{10000}'..='\u{10FFFF}'
    )
}

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if !is_valid_xml_char(ch) {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn escape_xml_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if !is_valid_xml_char(ch) {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use skra_model::{AggregateFunc, ChartConfig, ChartKind, Locale, TableId};

    use super::*;
    use crate::charts::{ChartData, ChartDataPoint, ChartSeriesData, build_chart_scene};

    #[test]
    fn svg_renderer_escapes_malicious_xml_and_is_deterministic()
    -> Result<(), Box<dyn std::error::Error>> {
        let cfg = ChartConfig {
            kind: ChartKind::Bar,
            table_id: TableId::new_v7(),
            filter: None,
            category_column: None,
            value_columns: Vec::new(),
            aggregate: AggregateFunc::CountRows,
            series_column: None,
            x_column: None,
            y_column: None,
            title: Some("<script>alert(\"xss\")</script> & 'test'".to_owned()),
            show_legend: true,
            show_grid: true,
            max_categories: None,
        };
        let data = ChartData {
            categories: vec!["<b>Cat & 1</b>".to_owned()],
            series: vec![ChartSeriesData {
                label: "S<1>".to_owned(),
                points: vec![ChartDataPoint {
                    category_label: "<b>Cat & 1</b>".to_owned(),
                    x: None,
                    value: 42.0,
                    raw_value: "42".to_owned(),
                    formatted_value: "42".to_owned(),
                    category_filter_value: None,
                }],
            }],
        };

        let scene = build_chart_scene(&cfg, &data, 480.0, 280.0, Locale::En)?;
        let svg_light_1 = render_chart_to_svg(&scene, &ChartThemePalette::light());
        let svg_light_2 = render_chart_to_svg(&scene, &ChartThemePalette::light());
        assert_eq!(svg_light_1, svg_light_2);
        assert!(!svg_light_1.contains("<script>"));
        assert!(svg_light_1.contains("&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt;"));
        assert!(svg_light_1.contains("&#39;test&#39;"));
        assert!(svg_light_1.contains("#007493"));

        let svg_dark = render_chart_to_svg(&scene, &ChartThemePalette::dark());
        assert!(svg_dark.contains("#6DC8EB"));
        assert!(svg_dark.contains("#0F1316"));
        Ok(())
    }

    #[test]
    fn f020_and_f028_svg_strips_xml_control_chars_escapes_attr_newlines_and_normalizes_neg_zero() {
        let scene = ChartScene {
            kind: ChartKind::Area,
            title: Some("Title\0With\x07Illegal\x0BChars\u{FFFE}".to_owned()),
            width: 300.0,
            height: 200.0,
            primitives: vec![
                ChartPrimitive::Path {
                    d: "M 0 0 L 10 10\nZ\0".to_owned(),
                    fill: Some(ChartColorRole::Primary),
                    fill_opacity: 0.22,
                    stroke: None,
                    stroke_width: 0.0,
                },
                ChartPrimitive::Text {
                    x: -0.001,
                    y: 20.0,
                    content: "Hello\0\x07World".to_owned(),
                    anchor: TextAnchor::Start,
                    role: ChartTextRole::AxisLabel,
                    fill: ChartColorRole::OnSurface,
                },
            ],
            legend: Vec::new(),
            hit_regions: Vec::new(),
            is_empty: false,
        };

        let svg = render_chart_to_svg(&scene, &ChartThemePalette::light());
        assert!(!svg.contains('\0'));
        assert!(!svg.contains('\x07'));
        assert!(!svg.contains('\x0B'));
        assert!(!svg.contains('\u{FFFE}'));
        assert!(svg.contains("<title>TitleWithIllegalChars</title>"));
        assert!(svg.contains("HelloWorld"));
        assert!(svg.contains("d=\"M 0 0 L 10 10&#xA;Z\""));
        assert!(svg.contains("fill-opacity=\"0.22\""));
        assert!(svg.contains("x=\"0\""));
        assert!(!svg.contains("x=\"-0\""));
    }
}
