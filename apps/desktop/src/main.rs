//! Interactive Skra GPUI Desktop Go/No-Go Spike binary.

use std::sync::Arc;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{
    AppContext as _, Bounds, Size, TaskExt as _, WindowBounds, WindowOptions, px, size,
};
use skra_desktop::app_view::SpikeAppView;
use skra_desktop::assets::{SkraAssets, register_bundled_fonts};
use skra_desktop::data::{DEFAULT_SPIKE_ROWS, SpikeStore};

fn main() {
    let store = match SpikeStore::create_seeded(DEFAULT_SPIKE_ROWS) {
        Ok(s) => Arc::new(s),
        Err(err) => {
            eprintln!("Skra Spike failed to initialize SQLite database: {err}");
            std::process::exit(1);
        }
    };
    eprintln!(
        "Skra GPUI Spike ready: {} rows seeded in {} ms, initial SQLite query+agg in {} ms",
        store.total_rows,
        store.seed_duration.as_millis(),
        store.query_duration.as_millis(),
    );

    gpui_kit::application()
        .with_assets(SkraAssets)
        .run(move |cx| {
            if let Err(err) = register_bundled_fonts(cx) {
                eprintln!("Warning: failed to register bundled fonts: {err}");
            }
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            let bounds = Bounds::centered(
                None,
                Size {
                    width: px(1440.0),
                    height: px(900.0),
                },
                cx,
            );
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(960.0), px(640.0))),
                ..WindowOptions::default()
            };

            let store = Arc::clone(&store);
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| SpikeAppView::new(store, true, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
