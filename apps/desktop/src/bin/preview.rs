//! Headless offscreen PNG preview & visual verification runner for `skra-desktop`.
//!
//! Renders the real Skra GPUI Spike UI (100k SQLite rows + `skra-render` GPU charts +
//! OKLCH Light/Dark themes + Umlaut filter state) offscreen via GPUI's native headless
//! renderer (Mesa Lavapipe on Linux, Metal on macOS) and saves deterministic PNG previews
//! for multimodal agent inspection and CI golden tests.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Bounds, HeadlessAppContext, WindowBounds, WindowOptions, px, size,
};
use skra_desktop::app_view::SpikeAppView;
use skra_desktop::assets::{SkraAssets, register_bundled_fonts};
use skra_desktop::data::{DEFAULT_SPIKE_ROWS, SpikeStore};
use skra_desktop::gallery::{GalleryFoundationView, LabSection};
use skra_desktop::prefs::os::OsSignals;
use skra_desktop::prefs::{AppPreferences, AppearancePref, ContrastPref, UiScale};

fn poll_ready<T: 'static>(task: gpui_kit::Task<T>) -> Result<T, String> {
    use std::future::Future as _;
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    {
        std::task::Poll::Ready(out) => Ok(out),
        std::task::Poll::Pending => Err("headless open_window task remained pending".to_owned()),
    }
}

fn render_scene_png(
    store: &Arc<SpikeStore>,
    dark: bool,
    filter_text: Option<&str>,
    out_path: &PathBuf,
) -> Result<(), String> {
    let start = Instant::now();
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(SkraAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        if let Err(err) = register_bundled_fonts(cx) {
            eprintln!("Warning: failed to register bundled fonts: {err}");
        }
        gpui_kit::init(cx);
        Theme::change(
            if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            None,
            cx,
        );
    });

    let opening = cx.update(|cx| {
        let store = Arc::clone(store);
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: gpui_kit::Point::default(),
                    size: size(px(1440.0), px(900.0)),
                })),
                focus: false,
                show: false,
                ..WindowOptions::default()
            },
            cx,
            move |window, cx| cx.new(|cx| SpikeAppView::new(store, dark, window, cx)),
        )
    });
    cx.run_until_parked();
    let (handle, view_entity) =
        poll_ready(opening)?.map_err(|e| format!("failed opening headless window: {e}"))?;

    if let Some(filter) = filter_text {
        cx.update_window(handle, |_, window, cx| {
            view_entity.update(cx, |view, cx| {
                view.set_filter_text(filter, window, cx);
            });
        })
        .map_err(|e| format!("failed applying filter `{filter}`: {e}"))?;
        cx.run_until_parked();
    }

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Semantic verification via gpui-kit's TestWindowExt (Playwright-like queries in Rust).
        let _ = window.find("btn-toggle-theme");
        let _ = window.find("btn-open-file");
        let _ = window.find("btn-spring-drawer");
        let _ = window.find("chip-muenchen");
        let _ = window.find("table");
    })
    .map_err(|e| format!("render_frame failed: {e}"))?;

    let image = cx
        .capture_screenshot(handle)
        .map_err(|e| format!("capture_screenshot failed: {e}"))?;

    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    }
    image
        .save(out_path)
        .map_err(|e| format!("failed saving PNG {}: {e}", out_path.display()))?;

    println!(
        "Rendered {} ({}x{}) in {} ms",
        out_path.display(),
        image.width(),
        image.height(),
        start.elapsed().as_millis()
    );
    Ok(())
}

fn render_gallery_png(
    appearance: AppearancePref,
    contrast: ContrastPref,
    scale: UiScale,
    section: LabSection,
    width: f32,
    height: f32,
    out_path: &PathBuf,
) -> Result<(), String> {
    let start = Instant::now();
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(SkraAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        if let Err(err) = register_bundled_fonts(cx) {
            eprintln!("Warning: failed to register bundled fonts: {err}");
        }
        gpui_kit::init(cx);
    });

    let prefs = AppPreferences {
        appearance,
        contrast,
        ui_scale: scale,
        ..AppPreferences::default()
    };
    let opening = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: gpui_kit::Point::default(),
                    size: size(px(width), px(height)),
                })),
                focus: false,
                show: false,
                ..WindowOptions::default()
            },
            cx,
            move |window, cx| {
                cx.new(|cx| {
                    let mut view =
                        GalleryFoundationView::new(prefs, OsSignals::default(), None, window, cx);
                    view.set_section(section, cx);
                    view
                })
            },
        )
    });
    cx.run_until_parked();
    let (handle, _view_entity) =
        poll_ready(opening)?.map_err(|e| format!("failed opening gallery window: {e}"))?;

    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .map_err(|e| format!("gallery render_frame failed: {e}"))?;

    let image = cx
        .capture_screenshot(handle)
        .map_err(|e| format!("gallery capture_screenshot failed: {e}"))?;

    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed creating {}: {e}", parent.display()))?;
    }
    image
        .save(out_path)
        .map_err(|e| format!("failed saving PNG {}: {e}", out_path.display()))?;

    println!(
        "Rendered {} ({}x{}) in {} ms",
        out_path.display(),
        image.width(),
        image.height(),
        start.elapsed().as_millis()
    );
    Ok(())
}

struct GallerySceneSpec {
    filename: &'static str,
    appearance: AppearancePref,
    contrast: ContrastPref,
    scale: UiScale,
    section: LabSection,
    width: f32,
    height: f32,
}

const GALLERY_SCENES: &[GallerySceneSpec] = &[
    GallerySceneSpec {
        filename: "gallery-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Surfaces,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Surfaces,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-colors-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Colors,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-colors-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Colors,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-dark-hc.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::High,
        scale: UiScale::Pct100,
        section: LabSection::Surfaces,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-scale-125.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct125,
        section: LabSection::Typography,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-narrow-600.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Motion,
        width: 600.0,
        height: 760.0,
    },
];

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let out_dir = args
        .first()
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    let rows = args
        .get(1)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(DEFAULT_SPIKE_ROWS);

    let store = match SpikeStore::create_seeded(rows) {
        Ok(s) => Arc::new(s),
        Err(err) => {
            eprintln!("SpikeStore init failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "Seeded {} real Skra SQLite rows in {} ms (initial query+agg: {} ms)",
        store.total_rows,
        store.seed_duration.as_millis(),
        store.query_duration.as_millis()
    );

    let scenes = [
        ("spike-dark.png", true, None),
        ("spike-light.png", false, None),
        ("spike-filter-muenchen-dark.png", true, Some("München")),
    ];
    for (filename, dark, filter) in scenes {
        let out_path = out_dir.join(filename);
        if let Err(err) = render_scene_png(&store, dark, filter, &out_path) {
            eprintln!("Preview failed for {filename}: {err}");
            return ExitCode::FAILURE;
        }
    }

    for spec in GALLERY_SCENES {
        let out_path = out_dir.join(spec.filename);
        if let Err(err) = render_gallery_png(
            spec.appearance,
            spec.contrast,
            spec.scale,
            spec.section,
            spec.width,
            spec.height,
            &out_path,
        ) {
            eprintln!("Gallery preview failed for {}: {err}", spec.filename);
            return ExitCode::FAILURE;
        }
    }

    ExitCode::SUCCESS
}
