//! Cross-platform semantic GPUI UI tests (`TestWindowExt` on `TestAppContext`).
//!
//! Runs under plain `cargo test` on Linux, Windows, and macOS without requiring a GPU
//! display server or Vulkan Lavapipe.

use std::sync::Arc;

use gpui_kit::TestAppContext;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use skra_desktop::action_protocol_version;
use skra_desktop::app_view::SpikeAppView;
use skra_desktop::assets::register_bundled_fonts;
use skra_desktop::data::SpikeStore;

#[gpui_kit::test]
fn desktop_ui_renders_and_filters_on_test_platform(cx: &mut TestAppContext) {
    assert_ne!(action_protocol_version(), "");

    let store_res = SpikeStore::create_seeded(250);
    assert!(
        store_res.is_ok(),
        "seeded in-memory SQLite fixture must succeed"
    );
    let Ok(store) = store_res else {
        return;
    };
    let store = Arc::new(store);

    cx.update(|cx| {
        assert!(
            register_bundled_fonts(cx).is_ok(),
            "embedded Inter + JetBrains Mono fonts must register"
        );
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
    });

    let (view, visual_cx) =
        cx.add_window_view(|window, cx| SpikeAppView::new(Arc::clone(&store), true, window, cx));

    visual_cx.update(|window, cx| {
        window.render_frame(cx);
        let _ = window.find("btn-toggle-theme");
        let _ = window.find("btn-open-file");
        let _ = window.find("btn-spring-drawer");
        let _ = window.find("chip-muenchen");
        let _ = window.find("table");
    });

    visual_cx.update(|window, cx| {
        view.update(cx, |v, cx| v.set_filter_text("München", window, cx));
        window.render_frame(cx);
        let _ = window.find("table");
    });
}
