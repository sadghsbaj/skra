//! Direct GPU renderer for platform-agnostic `skra_render::ChartScene` using GPUI `canvas()`.
//!
//! Draws `Rect`, `Line`, `Circle`, `Path` (`M`, `L`, `Z`), and shaped `Text` primitives straight
//! onto the GPU scene without SVG DOM overhead, using the OKLCH-derived `SkraPalette`.

use std::sync::Arc;

use gpui_kit::{
    Bounds, Corners, Font, FontWeight, Hsla, IntoElement, PathBuilder, Pixels, Point, ShapedLine,
    SharedString, Styled, TextRun, Window, canvas, point, px, quad, size,
};
use skra_render::{ChartPrimitive, ChartScene, ChartTextRole, TextAnchor};

use crate::tokens::SkraPalette;

struct ShapedChartLabel {
    line: ShapedLine,
    origin: Point<Pixels>,
}

/// Renders any `skra_render::ChartScene` natively on GPUI's GPU canvas.
#[must_use]
pub fn chart_canvas(scene: Arc<ChartScene>, palette: &SkraPalette) -> impl IntoElement {
    let prepaint_scene = Arc::clone(&scene);
    let palette_copy = *palette;
    canvas(
        move |bounds: Bounds<Pixels>, window: &mut Window, _cx| {
            shape_chart_labels(&prepaint_scene, bounds, &palette_copy, window)
        },
        move |bounds: Bounds<Pixels>, labels: Vec<ShapedChartLabel>, window: &mut Window, cx| {
            paint_chart_primitives(&scene, bounds, &palette_copy, window);
            for label in labels {
                let line_height = px(16.0);
                let _ = label.line.paint(
                    label.origin,
                    line_height,
                    gpui_kit::TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
        },
    )
    .size_full()
}

fn shape_chart_labels(
    scene: &ChartScene,
    bounds: Bounds<Pixels>,
    palette: &SkraPalette,
    window: &Window,
) -> Vec<ShapedChartLabel> {
    let (sx, sy) = scene_scale(scene, bounds);
    let font_family: SharedString = window.text_style().font_family.clone();
    let mut labels = Vec::new();
    for prim in &scene.primitives {
        if let ChartPrimitive::Text {
            x,
            y,
            content,
            anchor,
            role,
            fill: color_role,
        } = prim
        {
            let (font_size_f, weight) = match role {
                ChartTextRole::Title => (13.0_f32, FontWeight::SEMIBOLD),
                ChartTextRole::AxisLabel | ChartTextRole::Legend => (10.5_f32, FontWeight::NORMAL),
                ChartTextRole::DataLabel => (10.5_f32, FontWeight::MEDIUM),
                ChartTextRole::EmptyState => (13.0_f32, FontWeight::NORMAL),
            };
            let font_size = px(font_size_f);
            let color = palette.resolve_chart_color(*color_role);
            let run = TextRun {
                len: content.len(),
                font: Font {
                    family: font_family.clone(),
                    weight,
                    ..Font::default()
                },
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(
                SharedString::from(content.clone()),
                font_size,
                &[run],
                None,
            );
            let base_x = bounds.origin.x + px(f64_to_f32(*x) * sx);
            let base_y = bounds.origin.y + px(f64_to_f32(*y) * sy) - font_size * 0.85;
            let aligned_x = match anchor {
                TextAnchor::Start => base_x,
                TextAnchor::Middle => base_x - shaped.width * 0.5,
                TextAnchor::End => base_x - shaped.width,
            };
            labels.push(ShapedChartLabel {
                line: shaped,
                origin: point(aligned_x, base_y),
            });
        }
    }
    labels
}

fn paint_chart_primitives(
    scene: &ChartScene,
    bounds: Bounds<Pixels>,
    palette: &SkraPalette,
    window: &mut Window,
) {
    let (sx, sy) = scene_scale(scene, bounds);
    let scale_min = sx.min(sy);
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
                let rect = Bounds {
                    origin: point(
                        bounds.origin.x + px(f64_to_f32(*x) * sx),
                        bounds.origin.y + px(f64_to_f32(*y) * sy),
                    ),
                    size: size(px(f64_to_f32(*w) * sx), px(f64_to_f32(*h) * sy)),
                };
                paint_styled_quad(
                    rect,
                    px(f64_to_f32(*rx) * scale_min),
                    *fill,
                    *stroke,
                    px(1.0),
                    palette,
                    window,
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
                let color = palette.resolve_chart_color(*stroke);
                let p1 = point(
                    bounds.origin.x + px(f64_to_f32(*x1) * sx),
                    bounds.origin.y + px(f64_to_f32(*y1) * sy),
                );
                let p2 = point(
                    bounds.origin.x + px(f64_to_f32(*x2) * sx),
                    bounds.origin.y + px(f64_to_f32(*y2) * sy),
                );
                let width = px((f64_to_f32(*stroke_width) * scale_min).max(1.0));
                let draw_color = if *dashed { color.opacity(0.45) } else { color };
                let mut builder = PathBuilder::stroke(width);
                builder.move_to(p1);
                builder.line_to(p2);
                if let Ok(path) = builder.build() {
                    window.paint_path(path, draw_color);
                }
            }
            ChartPrimitive::Circle {
                cx: cx_pos,
                cy,
                r,
                fill,
                stroke,
            } => {
                let rad = px((f64_to_f32(*r) * scale_min).max(1.5));
                let center = point(
                    bounds.origin.x + px(f64_to_f32(*cx_pos) * sx),
                    bounds.origin.y + px(f64_to_f32(*cy) * sy),
                );
                let rect = Bounds {
                    origin: point(center.x - rad, center.y - rad),
                    size: size(rad * 2.0, rad * 2.0),
                };
                paint_styled_quad(rect, rad, *fill, *stroke, px(1.25), palette, window);
            }
            ChartPrimitive::Path {
                d,
                fill,
                fill_opacity,
                stroke,
                stroke_width,
            } => {
                paint_svg_polyline_path(
                    d,
                    bounds,
                    sx,
                    sy,
                    scale_min,
                    *fill,
                    *fill_opacity,
                    *stroke,
                    *stroke_width,
                    palette,
                    window,
                );
            }
            ChartPrimitive::Text { .. } => {}
        }
    }
}

fn paint_styled_quad(
    rect: Bounds<Pixels>,
    radius: Pixels,
    fill_role: Option<skra_render::ChartColorRole>,
    stroke_role: Option<skra_render::ChartColorRole>,
    stroke_width: Pixels,
    palette: &SkraPalette,
    window: &mut Window,
) {
    let bg = fill_role.map_or(Hsla::transparent_black(), |r| {
        palette.resolve_chart_color(r)
    });
    let border = stroke_role.map_or(Hsla::transparent_black(), |r| {
        palette.resolve_chart_color(r)
    });
    let bw = if stroke_role.is_some() {
        stroke_width
    } else {
        px(0.0)
    };
    window.paint_quad(quad(
        rect,
        Corners::all(radius),
        bg,
        gpui_kit::Edges::all(bw),
        border,
        gpui_kit::BorderStyle::Solid,
    ));
}

fn scene_scale(scene: &ChartScene, bounds: Bounds<Pixels>) -> (f32, f32) {
    let w = f64_to_f32(scene.width).max(1.0);
    let h = f64_to_f32(scene.height).max(1.0);
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    (bw / w, bh / h)
}

#[allow(clippy::too_many_arguments)]
fn paint_svg_polyline_path(
    d: &str,
    bounds: Bounds<Pixels>,
    sx: f32,
    sy: f32,
    scale_min: f32,
    fill_role: Option<skra_render::ChartColorRole>,
    fill_opacity: f64,
    stroke_role: Option<skra_render::ChartColorRole>,
    stroke_width: f64,
    palette: &SkraPalette,
    window: &mut Window,
) {
    let pts = parse_mlz_path(d);
    if pts.points.len() < 2 {
        return;
    }

    if let Some(role) = fill_role {
        let mut builder = PathBuilder::fill();
        for (ix, &(x, y)) in pts.points.iter().enumerate() {
            let p = point(bounds.origin.x + px(x * sx), bounds.origin.y + px(y * sy));
            if ix == 0 {
                builder.move_to(p);
            } else {
                builder.line_to(p);
            }
        }
        if pts.closed {
            builder.close();
        }
        if let Ok(path) = builder.build() {
            let alpha = f64_to_f32(fill_opacity.clamp(0.0, 1.0));
            window.paint_path(path, palette.resolve_chart_color(role).opacity(alpha));
        }
    }

    if let Some(role) = stroke_role {
        let width = px((f64_to_f32(stroke_width) * scale_min).max(1.5));
        let mut builder = PathBuilder::stroke(width);
        for (ix, &(x, y)) in pts.points.iter().enumerate() {
            let p = point(bounds.origin.x + px(x * sx), bounds.origin.y + px(y * sy));
            if ix == 0 {
                builder.move_to(p);
            } else {
                builder.line_to(p);
            }
        }
        if pts.closed {
            builder.close();
        }
        if let Ok(path) = builder.build() {
            window.paint_path(path, palette.resolve_chart_color(role));
        }
    }
}

struct ParsedMlz {
    points: Vec<(f32, f32)>,
    closed: bool,
}

fn parse_mlz_path(d: &str) -> ParsedMlz {
    let mut points = Vec::new();
    let mut closed = false;
    let tokens: Vec<&str> = d.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        if tok == "Z" || tok == "z" {
            closed = true;
            i += 1;
            continue;
        }
        let coord_str = tok
            .strip_prefix('M')
            .or_else(|| tok.strip_prefix('L'))
            .or_else(|| tok.strip_prefix('m'))
            .or_else(|| tok.strip_prefix('l'));
        if let Some(rest) = coord_str {
            if let Some((xs, ys)) = rest.split_once(',') {
                if let (Ok(x), Ok(y)) = (xs.parse::<f32>(), ys.parse::<f32>()) {
                    points.push((x, y));
                }
                i += 1;
                continue;
            }
            if !rest.is_empty()
                && let (Ok(x), Some(Ok(y))) = (
                    rest.parse::<f32>(),
                    tokens.get(i + 1).map(|s| s.parse::<f32>()),
                )
            {
                points.push((x, y));
                i += 2;
                continue;
            }
            if rest.is_empty()
                && let (Some(Ok(x)), Some(Ok(y))) = (
                    tokens.get(i + 1).map(|s| s.parse::<f32>()),
                    tokens.get(i + 2).map(|s| s.parse::<f32>()),
                )
            {
                points.push((x, y));
                i += 3;
                continue;
            }
        } else if let Some((xs, ys)) = tok.split_once(',')
            && let (Ok(x), Ok(y)) = (xs.parse::<f32>(), ys.parse::<f32>())
        {
            points.push((x, y));
            i += 1;
            continue;
        }
        i += 1;
    }
    ParsedMlz { points, closed }
}

#[allow(clippy::cast_possible_truncation)]
fn f64_to_f32(v: f64) -> f32 {
    if v.is_finite() { v as f32 } else { 0.0 }
}
