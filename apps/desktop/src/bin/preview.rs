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
use std::time::{Duration, Instant};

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
use skra_desktop::ui::button::ButtonStatus;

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

#[derive(Clone, Copy)]
enum GallerySetup {
    Default,
    InputsError,
    MenuOpen,
    MenuMorph,
    FeedbackOpen,
}

fn render_gallery_png(spec: &GallerySceneSpec, out_path: &PathBuf) -> Result<(), String> {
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
        appearance: spec.appearance,
        contrast: spec.contrast,
        ui_scale: spec.scale,
        ..AppPreferences::default()
    };
    let section = spec.section;
    let width = spec.width;
    let height = spec.height;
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
    let (handle, view_entity) =
        poll_ready(opening)?.map_err(|e| format!("failed opening gallery window: {e}"))?;

    // Frame 1 populates `on_prepaint` / `on_children_prepainted` layout bounds (SegmentedControl
    // sliding pills, menu trigger anchors, tooltip target bounds).
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .map_err(|e| format!("gallery layout frame failed: {e}"))?;
    cx.run_until_parked();

    if !matches!(spec.setup, GallerySetup::Default) {
        let setup = spec.setup;
        cx.update_window(handle, |_, window, cx| {
            view_entity.update(cx, |view, cx| match setup {
                GallerySetup::Default => {}
                GallerySetup::InputsError => view.prepare_inputs_error_preview(cx),
                GallerySetup::MenuOpen => view.prepare_menu_preview(false, window, cx),
                GallerySetup::MenuMorph => view.prepare_menu_preview(true, window, cx),
                GallerySetup::FeedbackOpen => view.prepare_feedback_preview(window, cx),
            });
        })
        .map_err(|e| format!("gallery setup failed: {e}"))?;
        cx.run_until_parked();
    }

    // Frame 2 starts overlay entrance animations (anchored popovers, tooltips, toasts).
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .map_err(|e| format!("gallery render_frame failed: {e}"))?;

    if matches!(
        spec.setup,
        GallerySetup::MenuOpen | GallerySetup::MenuMorph | GallerySetup::FeedbackOpen
    ) {
        // Advance GPUI's simulated scheduler clock so entrance animations & springs settle cleanly.
        cx.advance_clock(Duration::from_millis(320));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .map_err(|e| format!("gallery settled render_frame failed: {e}"))?;
    }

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
    setup: GallerySetup,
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
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Surfaces,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-colors-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Colors,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-colors-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Colors,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-dark-hc.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::High,
        scale: UiScale::Pct100,
        section: LabSection::Surfaces,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-scale-125.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct125,
        section: LabSection::Typography,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-narrow-600.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Motion,
        setup: GallerySetup::Default,
        width: 600.0,
        height: 760.0,
    },
    GallerySceneSpec {
        filename: "gallery-buttons-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Buttons,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 840.0,
    },
    GallerySceneSpec {
        filename: "gallery-buttons-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Buttons,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 840.0,
    },
    GallerySceneSpec {
        filename: "gallery-checkbox-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Checkbox,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-checkbox-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Checkbox,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-controls-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Controls,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 880.0,
    },
    GallerySceneSpec {
        filename: "gallery-controls-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Controls,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 880.0,
    },
    GallerySceneSpec {
        filename: "gallery-inputs-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Inputs,
        setup: GallerySetup::InputsError,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-menus-open-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Menus,
        setup: GallerySetup::MenuOpen,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-menus-open-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Menus,
        setup: GallerySetup::MenuOpen,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-menus-morph-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Menus,
        setup: GallerySetup::MenuMorph,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-spinners-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Spinners,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-spinners-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Spinners,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-checkmark-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Checkmark,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-checkmark-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Checkmark,
        setup: GallerySetup::Default,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-feedback-dark.png",
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Feedback,
        setup: GallerySetup::FeedbackOpen,
        width: 1240.0,
        height: 800.0,
    },
    GallerySceneSpec {
        filename: "gallery-feedback-light.png",
        appearance: AppearancePref::Light,
        contrast: ContrastPref::Standard,
        scale: UiScale::Pct100,
        section: LabSection::Feedback,
        setup: GallerySetup::FeedbackOpen,
        width: 1240.0,
        height: 800.0,
    },
];

fn capture_motion_frames(
    cx: &mut HeadlessAppContext,
    handle: gpui_kit::AnyWindowHandle,
    out_dir: &std::path::Path,
    frame_idx: &mut usize,
    count: usize,
) -> Result<(), String> {
    let step = Duration::from_micros(16_667);
    for _ in 0..count {
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
        })
        .map_err(|e| format!("motion render_frame failed: {e}"))?;
        let image = cx
            .capture_screenshot(handle)
            .map_err(|e| format!("motion capture_screenshot failed: {e}"))?;
        let path = out_dir.join(format!("frame_{:04}.png", *frame_idx));
        image
            .save(&path)
            .map_err(|e| format!("failed saving {}: {e}", path.display()))?;
        *frame_idx += 1;
        cx.advance_clock(step);
        cx.run_until_parked();
    }
    Ok(())
}

fn open_buttons_motion_window(
    cx: &mut HeadlessAppContext,
) -> Result<
    (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<GalleryFoundationView>,
    ),
    String,
> {
    cx.update(|cx| {
        if let Err(err) = register_bundled_fonts(cx) {
            eprintln!("Warning: failed to register bundled fonts: {err}");
        }
        gpui_kit::init(cx);
    });
    let prefs = AppPreferences {
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        ui_scale: UiScale::Pct100,
        ..AppPreferences::default()
    };
    let opening = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: gpui_kit::Point::default(),
                    size: size(px(1080.0), px(840.0)),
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
                    view.set_section(LabSection::Buttons, cx);
                    view
                })
            },
        )
    });
    cx.run_until_parked();
    let (handle, view_entity) =
        poll_ready(opening)?.map_err(|e| format!("failed opening motion window: {e}"))?;
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
    })
    .map_err(|e| format!("motion warmup frame failed: {e}"))?;
    cx.advance_clock(Duration::from_millis(400));
    cx.run_until_parked();
    Ok((handle, view_entity))
}

fn render_button_motion_sequence(out_dir: &std::path::Path) -> Result<(), String> {
    let start = Instant::now();
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("failed creating {}: {e}", out_dir.display()))?;

    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(SkraAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    let (handle, view_entity) = open_buttons_motion_window(&mut cx)?;

    let mut frame_idx = 0;
    // Phase 0: Idle (100 ms)
    capture_motion_frames(&mut cx, handle, out_dir, &mut frame_idx, 6)?;

    // Phase 1: Idle -> Loading across all 4 demo buttons (600 ms)
    cx.update_window(handle, |_, _, cx| {
        view_entity.update(cx, |view, cx| {
            for slot in 0..4 {
                view.set_button_loading_status(slot, ButtonStatus::Loading, cx);
            }
        });
    })
    .map_err(|e| format!("phase 1 status update failed: {e}"))?;
    capture_motion_frames(&mut cx, handle, out_dir, &mut frame_idx, 36)?;

    // Phase 2: Loading -> Success (slots 0 & 3) and Loading -> Idle (slots 1 & 2) (800 ms)
    cx.update_window(handle, |_, _, cx| {
        view_entity.update(cx, |view, cx| {
            view.set_button_loading_status(
                0,
                ButtonStatus::Success {
                    label: Some("Saved".into()),
                },
                cx,
            );
            view.set_button_loading_status(1, ButtonStatus::Idle, cx);
            view.set_button_loading_status(2, ButtonStatus::Idle, cx);
            view.set_button_loading_status(3, ButtonStatus::Success { label: None }, cx);
        });
    })
    .map_err(|e| format!("phase 2 status update failed: {e}"))?;
    capture_motion_frames(&mut cx, handle, out_dir, &mut frame_idx, 48)?;

    // Phase 3: Success -> Idle (slots 0 & 3) (500 ms)
    cx.update_window(handle, |_, _, cx| {
        view_entity.update(cx, |view, cx| {
            view.set_button_loading_status(0, ButtonStatus::Idle, cx);
            view.set_button_loading_status(3, ButtonStatus::Idle, cx);
        });
    })
    .map_err(|e| format!("phase 3 status update failed: {e}"))?;
    capture_motion_frames(&mut cx, handle, out_dir, &mut frame_idx, 30)?;

    println!(
        "Rendered {frame_idx} button-motion frames to {} in {} ms",
        out_dir.display(),
        start.elapsed().as_millis()
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--button-motion") {
        let out_dir = args
            .get(1)
            .map_or_else(|| PathBuf::from("button-motion"), PathBuf::from);
        if let Err(err) = render_button_motion_sequence(&out_dir) {
            eprintln!("Button motion capture failed: {err}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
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
        if let Err(err) = render_gallery_png(spec, &out_path) {
            eprintln!("Gallery preview failed for {}: {err}", spec.filename);
            return ExitCode::FAILURE;
        }
    }

    ExitCode::SUCCESS
}
