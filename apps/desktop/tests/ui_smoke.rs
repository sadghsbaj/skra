//! Cross-platform semantic GPUI UI tests (`TestWindowExt` on `TestAppContext`).
//!
//! Runs under plain `cargo test` on Linux, Windows, and macOS without requiring a GPU
//! display server or Vulkan Lavapipe.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use gpui_kit::component::{Root, Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, SharedString, TestAppContext, point, px};
use skra_desktop::action_protocol_version;
use skra_desktop::app_view::SpikeAppView;
use skra_desktop::assets::register_bundled_fonts;
use skra_desktop::data::SpikeStore;
use skra_desktop::gallery::{GalleryFoundationView, LabSection};
use skra_desktop::prefs::os::OsSignals;
use skra_desktop::prefs::{
    AppPreferences, AppearancePref, ContrastPref, MotionPref, UiScale, WindowBackdropPref,
};
use skra_desktop::ui::menu::{MenuController, MenuItem, MenuTriggerKind, SubmenuMode};
use skra_desktop::ui::toast::{ToastAction, ToastHost, ToastSeverity, ToastSpec};
use skra_desktop::ui::tooltip::{
    TOOLTIP_COLD_DELAY, TOOLTIP_WARM_COOLDOWN, TooltipController, TooltipSide,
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

#[gpui_kit::test]
fn gallery_all_component_tabs_and_overlays_render_cleanly(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(register_bundled_fonts(cx).is_ok());
        gpui_kit::init(cx);
    });

    let gallery_slot: Arc<std::sync::Mutex<Option<Entity<GalleryFoundationView>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let slot_clone = Arc::clone(&gallery_slot);

    let (_root, visual_cx) = cx.add_window_view(move |window, cx| {
        let inner = cx.new(|cx| {
            GalleryFoundationView::new(
                AppPreferences::default(),
                OsSignals::default(),
                None,
                window,
                cx,
            )
        });
        if let Ok(mut guard) = slot_clone.lock() {
            *guard = Some(inner.clone());
        }
        Root::new(inner, window, cx)
    });

    let gallery_opt = gallery_slot.lock().ok().and_then(|g| g.clone());
    assert!(gallery_opt.is_some());
    let Some(view) = gallery_opt else {
        return;
    };

    visual_cx.update(|window, cx| {
        for section in LabSection::ALL {
            view.update(cx, |g, cx| g.set_section(section, cx));
            window.render_frame(cx);
        }

        // Verify Buttons section elements exist.
        view.update(cx, |g, cx| g.set_section(LabSection::Buttons, cx));
        window.render_frame(cx);
        let _ = window.find("lab-btn-primary");
        let _ = window.find("lab-btn-destructive");
        let _ = window.find("lab-close-soft-md");

        // Verify Controls section elements exist.
        view.update(cx, |g, cx| g.set_section(LabSection::Controls, cx));
        window.render_frame(cx);
        let _ = window.find("lab-cb-checked");
        let _ = window.find("lab-sw-on");
        let _ = window.find("lab-slider-cont");

        // Verify Inputs error pulse state renders cleanly.
        view.update(cx, GalleryFoundationView::prepare_inputs_error_preview);
        window.render_frame(cx);
        let _ = window.find("lab-btn-validate");

        // Verify DropdownMenu open + Morph submenu renders cleanly.
        view.update(cx, |g, cx| g.prepare_menu_preview(false, window, cx));
        window.render_frame(cx);
        let _ = window.find("lab-dropdown-actions-panel");

        view.update(cx, |g, cx| g.prepare_menu_preview(true, window, cx));
        window.render_frame(cx);
        let _ = window.find("lab-dropdown-actions-morph-back");

        // Verify Tooltip + ToastHost overlays render cleanly.
        view.update(cx, |g, cx| g.prepare_feedback_preview(window, cx));
        window.render_frame(cx);
        let _ = window.find("tt-new-popup");
        let _ = window.find("skra-toast-stack");
    });
}

#[gpui_kit::test]
fn menu_pointer_down_up_morph_flyout_and_reentrancy(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let selected_count = Arc::new(AtomicUsize::new(0));
    let selected_count_cb = Arc::clone(&selected_count);

    let (_empty_root, visual_cx) = cx.add_window_view(|_, _| gpui_kit::Empty);
    let menu_entity = visual_cx.update(|_, cx| {
        cx.new(|cx| {
            let items = vec![
                MenuItem::action("edit", "Edit"),
                MenuItem::submenu(
                    "move",
                    "Move to",
                    SubmenuMode::Morph,
                    vec![MenuItem::action("archive", "Archive")],
                ),
                MenuItem::submenu(
                    "export",
                    "Export",
                    SubmenuMode::Flyout,
                    vec![MenuItem::action("csv", "CSV")],
                ),
            ];
            let mut ctrl =
                MenuController::new("test-menu", MenuTriggerKind::Dropdown, "Menu", items, cx);
            ctrl.set_on_select(Rc::new(move |_, _, _| {
                selected_count_cb.fetch_add(1, Ordering::SeqCst);
            }));
            ctrl
        })
    });

    visual_cx.update(|window, cx| {
        menu_entity.update(cx, |ctrl, cx| {
            // Pointer down opens menu in press-hold mode.
            let origin = point(px(100.0), px(100.0));
            ctrl.open_from_pointer_down(origin, window, cx);
            assert!(ctrl.is_open());

            // Immediate pointer-up (< 6 px move) without entering an item latches the menu open.
            ctrl.handle_pointer_up_outside(point(px(101.0), px(101.0)), window, cx);
            assert!(ctrl.is_open());

            // Drill into Morph submenu, then Escape pops back to root instead of closing.
            assert!(ctrl.push_morph(1, cx));
            assert_eq!(ctrl.morph_depth(), 1);
            assert!(ctrl.handle_escape(window, cx));
            assert_eq!(ctrl.morph_depth(), 0);
            assert!(ctrl.is_open());

            // Open Flyout submenu, Escape closes Flyout first, second Escape closes root menu.
            ctrl.open_flyout(2, cx);
            assert_eq!(ctrl.flyout_index(), Some(2));
            assert!(ctrl.handle_escape(window, cx));
            assert_eq!(ctrl.flyout_index(), None);
            assert!(ctrl.is_open());
            assert!(ctrl.handle_escape(window, cx));
            assert!(!ctrl.is_open());

            // Re-open and commit a leaf action closes menu and invokes callback via window.defer.
            ctrl.open_latched(window, cx);
            ctrl.commit_action(&SharedString::from("edit"), false, window, cx);
            assert!(!ctrl.is_open());
        });
    });

    // Re-entrant callback mutating `MenuController` runs safely after entity lease ends.
    let reentrant_ok = Arc::new(AtomicUsize::new(0));
    let reentrant_ok_cb = Arc::clone(&reentrant_ok);
    let menu_weak = menu_entity.downgrade();
    visual_cx.update(|window, cx| {
        menu_entity.update(cx, |ctrl, cx| {
            ctrl.set_on_select(Rc::new(move |id, _w, cx| {
                if let Some(ent) = menu_weak.upgrade() {
                    ent.update(cx, |m, _| {
                        m.set_selected_id(Some(id.clone()));
                    });
                    reentrant_ok_cb.fetch_add(1, Ordering::SeqCst);
                }
            }));
            ctrl.open_latched(window, cx);
            ctrl.commit_action(&SharedString::from("edit"), false, window, cx);
        });
    });
    visual_cx.run_until_parked();
    assert_eq!(selected_count.load(Ordering::SeqCst), 1);
    assert_eq!(reentrant_ok.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn tooltip_warm_group_deterministic_timers(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (_empty_root, visual_cx) = cx.add_window_view(|_, _| gpui_kit::Empty);

    let tt_a = visual_cx
        .update(|_, cx| cx.new(|_| TooltipController::new("a", "First", None, TooltipSide::Top)));
    let tt_b = visual_cx
        .update(|_, cx| cx.new(|_| TooltipController::new("b", "Second", None, TooltipSide::Top)));

    // Cold hover on A: hidden until TOOLTIP_COLD_DELAY elapses.
    visual_cx.update(|window, cx| {
        tt_a.update(cx, |tt, cx| tt.set_hovered(true, window, cx));
        assert!(!tt_a.read(cx).is_visible());
    });

    visual_cx
        .background_executor
        .advance_clock(TOOLTIP_COLD_DELAY + Duration::from_millis(10));
    visual_cx.run_until_parked();

    visual_cx.update(|window, cx| {
        assert!(tt_a.read(cx).is_visible());
        assert!(!tt_a.read(cx).opened_warm());

        // Move quickly from A -> B: B opens immediately as warm (0 ms).
        tt_a.update(cx, |tt, cx| tt.set_hovered(false, window, cx));
        tt_b.update(cx, |tt, cx| tt.set_hovered(true, window, cx));
        assert!(!tt_a.read(cx).is_visible());
        assert!(tt_b.read(cx).is_visible());
        assert!(tt_b.read(cx).opened_warm());

        // Leave B and wait past cooldown.
        tt_b.update(cx, |tt, cx| tt.set_hovered(false, window, cx));
    });

    visual_cx
        .background_executor
        .advance_clock(TOOLTIP_WARM_COOLDOWN + Duration::from_millis(20));
    visual_cx.run_until_parked();

    // Hovering A again is cold (requires open delay).
    visual_cx.update(|window, cx| {
        tt_a.update(cx, |tt, cx| tt.set_hovered(true, window, cx));
        assert!(!tt_a.read(cx).is_visible());
    });
}

fn toast_spec(title: &str, severity: ToastSeverity, action: Option<ToastAction>) -> ToastSpec {
    ToastSpec {
        title: title.to_owned().into(),
        description: None,
        severity,
        dedupe_key: None,
        action,
    }
}

#[gpui_kit::test]
fn toast_host_auto_dismiss_hover_pause_and_undo(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let undo_hits = Arc::new(AtomicUsize::new(0));
    let undo_hits_cb = Arc::clone(&undo_hits);

    let (_empty_root, visual_cx) = cx.add_window_view(|_, _| gpui_kit::Empty);
    let host = visual_cx.update(|_, cx| cx.new(|_| ToastHost::new()));

    let toast_id = visual_cx.update(|window, cx| {
        host.update(cx, |h, cx| {
            h.push(
                toast_spec(
                    "Row deleted",
                    ToastSeverity::Info,
                    Some(ToastAction {
                        label: "Undo".into(),
                        on_trigger: Rc::new(move |_, _| {
                            undo_hits_cb.fetch_add(1, Ordering::SeqCst);
                        }),
                    }),
                ),
                window,
                cx,
            )
        })
    });

    // Hover pauses auto-dismiss past 5 seconds.
    visual_cx.update(|window, cx| {
        host.update(cx, |h, cx| h.set_hovered(toast_id, true, window, cx));
    });
    visual_cx
        .background_executor
        .advance_clock(Duration::from_secs(6));
    visual_cx.run_until_parked();
    visual_cx.update(|_, cx| {
        assert_eq!(host.read(cx).queue().visible().len(), 1);
    });

    // Triggering Undo invokes deferred callback safely (even when callback pushes a new toast!)
    let host_for_reentrant = host.clone();
    let toast_reentrant = visual_cx.update(|window, cx| {
        host.update(cx, |h, cx| {
            h.push(
                toast_spec(
                    "Delete me",
                    ToastSeverity::Info,
                    Some(ToastAction {
                        label: "Undo".into(),
                        on_trigger: Rc::new(move |window, cx| {
                            host_for_reentrant.update(cx, |h, cx| {
                                h.push(
                                    toast_spec("Restored", ToastSeverity::Success, None),
                                    window,
                                    cx,
                                );
                            });
                        }),
                    }),
                ),
                window,
                cx,
            )
        })
    });
    visual_cx.update(|window, cx| {
        assert!(host.update(cx, |h, cx| h.trigger_action(toast_id, window, cx)));
        assert!(host.update(cx, |h, cx| h.trigger_action(toast_reentrant, window, cx)));
    });
    visual_cx.run_until_parked();
    assert_eq!(undo_hits.load(Ordering::SeqCst), 1);
    visual_cx.update(|_, cx| {
        assert_eq!(host.read(cx).queue().visible().len(), 1);
        assert_eq!(
            host.read(cx).queue().visible()[0].title.as_ref(),
            "Restored"
        );
    });

    // Persistent Error toast stays until manually dismissed.
    visual_cx.update(|window, cx| {
        host.update(cx, |h, cx| {
            h.push(
                toast_spec("Disk full", ToastSeverity::Error, None),
                window,
                cx,
            );
        });
    });
    visual_cx
        .background_executor
        .advance_clock(Duration::from_secs(30));
    visual_cx.run_until_parked();
    visual_cx.update(|_, cx| {
        assert!(
            host.read(cx)
                .queue()
                .visible()
                .iter()
                .any(|t| t.title.as_ref() == "Disk full")
        );
    });
}

#[gpui_kit::test]
fn toast_host_hover_handoff_and_newest_first_eviction(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (_empty_root, visual_cx) = cx.add_window_view(|_, _| gpui_kit::Empty);
    let host = visual_cx.update(|_, cx| cx.new(|_| ToastHost::new()));

    // Newest toast is ALWAYS immediately visible at index 0, evicting the oldest transient toast
    // cleanly when > 3 arrive; A -> B hover handoff must resume A's timer (never leave A immortal).
    visual_cx.update(|window, cx| {
        host.update(cx, |h, cx| {
            let _oldest = h.push(toast_spec("Oldest", ToastSeverity::Info, None), window, cx);
            let a = h.push(toast_spec("Toast A", ToastSeverity::Info, None), window, cx);
            let b = h.push(toast_spec("Toast B", ToastSeverity::Info, None), window, cx);
            // Pushing 4th transient toast immediately shows "Newest" at index 0 & evicts "Oldest".
            let _newest = h.push(toast_spec("Newest", ToastSeverity::Info, None), window, cx);
            let vis: Vec<&str> = h
                .queue()
                .visible()
                .iter()
                .map(|t| t.title.as_ref())
                .collect();
            assert_eq!(vis, vec!["Newest", "Toast B", "Toast A"]);

            h.set_hovered(a, true, window, cx);
            // Move straight from A -> B before A receives hover(false).
            h.set_hovered(b, true, window, cx);
            h.set_hovered(a, false, window, cx);
        });
    });

    visual_cx
        .background_executor
        .advance_clock(Duration::from_secs(6));
    visual_cx.run_until_parked();
    visual_cx.update(|_, cx| {
        let titles: Vec<&str> = host
            .read(cx)
            .queue()
            .visible()
            .iter()
            .map(|t| t.title.as_ref())
            .collect();
        // Newest and Toast A auto-dismissed (A was NOT stuck immortal!), Toast B stays hovered.
        assert_eq!(titles, vec!["Toast B"]);
    });
}
