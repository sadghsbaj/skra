//! Cross-platform semantic GPUI UI tests (`TestWindowExt` on `TestAppContext`).
//!
//! Runs under plain `cargo test` on Linux, Windows, and macOS without requiring a GPU
//! display server or Vulkan Lavapipe.

use std::sync::Arc;

use gpui_kit::component::{Root, Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext};
use skra_desktop::action_protocol_version;
use skra_desktop::app_view::SpikeAppView;
use skra_desktop::assets::register_bundled_fonts;
use skra_desktop::data::SpikeStore;
use skra_desktop::gallery::GalleryFoundationView;
use skra_desktop::prefs::os::OsSignals;
use skra_desktop::prefs::{
    AppPreferences, AppearancePref, ContrastPref, MotionPref, UiScale, WindowBackdropPref,
};

#[gpui_kit::test]
fn desktop_ui_renders_and_filters_on_test_platform(cx: &mut TestAppContext) {
    assert_ne!(action_protocol_version(), "");

    let store_res = SpikeStore::create_seeded(250);
    assert!(
        store_res.is_ok(),
        "seeded SQLite fixture failed: {:?}",
        store_res.err()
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

#[gpui_kit::test]
fn gallery_theme_scale_persists_across_frames_and_hc_forces_solid(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(register_bundled_fonts(cx).is_ok());
        gpui_kit::init(cx);
    });

    let prefs = AppPreferences {
        appearance: AppearancePref::Dark,
        contrast: ContrastPref::Standard,
        motion: MotionPref::Full,
        ui_scale: UiScale::Pct100,
        window_backdrop: WindowBackdropPref::FullWindow,
        ..AppPreferences::default()
    };

    let gallery_slot: Arc<std::sync::Mutex<Option<Entity<GalleryFoundationView>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let slot_clone = Arc::clone(&gallery_slot);

    let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
        let inner =
            cx.new(|cx| GalleryFoundationView::new(prefs, OsSignals::default(), None, window, cx));
        if let Ok(mut guard) = slot_clone.lock() {
            *guard = Some(inner.clone());
        }
        Root::new(inner, window, cx)
    });

    let gallery_opt = gallery_slot.lock().ok().and_then(|g| g.clone());
    assert!(gallery_opt.is_some(), "gallery entity must be initialized");
    let Some(view) = gallery_opt else {
        return;
    };

    visual_cx.update(|window, cx| {
        window.render_frame(cx);
        assert!((f32::from(window.rem_size()) - 16.0).abs() < 0.01);
        // Verify gpui-component Theme synced Skra's Neutral Inverted primary & translucent backdrop.
        let initial_resolved = view.read(cx).resolved_theme().clone();
        assert_eq!(
            Theme::global(cx).colors.primary,
            initial_resolved.palette.primary
        );
        assert!(Theme::global(cx).colors.background.a < 1.0);

        view.update(cx, |g, cx| g.set_scale(UiScale::Pct125, window, cx));
        // Render multiple frames inside `Root` to verify `RootPlugin::prepare` preserves `Theme.font_size`.
        window.render_frame(cx);
        window.render_frame(cx);
        assert!((f32::from(window.rem_size()) - 20.0).abs() < 0.01);

        view.update(cx, |g, cx| {
            g.set_contrast(ContrastPref::High, window, cx);
            g.set_motion(MotionPref::Reduced, window, cx);
        });
        window.render_frame(cx);

        let resolved = view.read(cx).resolved_theme().clone();
        assert!(resolved.is_high_contrast);
        assert!(resolved.reduced_motion);
        assert_eq!(resolved.backdrop, WindowBackdropPref::Solid);
        assert!((Theme::global(cx).colors.background.a - 1.0).abs() < f32::EPSILON);
        assert!(cx.reduce_motion());
    });
}
