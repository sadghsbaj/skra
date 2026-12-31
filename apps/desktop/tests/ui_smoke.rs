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
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Render, SharedString, Styled as _, TestAppContext, Window,
    WindowAppearance, div, point, px,
};
use skra_desktop::action_protocol_version;
use skra_desktop::app_view::SpikeAppView;
use skra_desktop::assets::register_bundled_fonts;
use skra_desktop::data::SpikeStore;
use skra_desktop::gallery::{GalleryFoundationView, LabSection};
use skra_desktop::prefs::os::OsSignals;
use skra_desktop::prefs::{
    AppPreferences, AppearancePref, ContrastPref, MotionPref, UiScale, WindowBackdropPref,
};
use skra_desktop::theme::SkraTheme;
use skra_desktop::ui::UiIcon;
use skra_desktop::ui::button::{
    ButtonInteractionState, ButtonProps, ButtonStatus, ButtonVariant, skra_button,
};
use skra_desktop::ui::close_button::{
    CloseButtonProps, CloseButtonSize, CloseButtonVariant, close_button,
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

        // Verify Checkbox dedicated tab renders all states & narrow truncation cleanly.
        view.update(cx, |g, cx| g.set_section(LabSection::Checkbox, cx));
        window.render_frame(cx);
        let _ = window.find("lab-cb-checked");
        let _ = window.find("lab-cb-indet");
        let _ = window.find("lab-cb-disabled-on");
        let cb_trunc_b = window.find("lab-cb-truncated").bounds().size;
        assert!(
            f32::from(cb_trunc_b.width) <= 220.5
                && (f32::from(cb_trunc_b.height) - 28.0).abs() < 2.0,
            "truncated checkbox overflowed or wrapped: {cb_trunc_b:?}"
        );

        // Verify Controls section elements exist.
        view.update(cx, |g, cx| g.set_section(LabSection::Controls, cx));
        window.render_frame(cx);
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

        // Verify Checkmark tab renders all curve & tone icons with non-zero bounds.
        view.update(cx, |g, cx| g.set_section(LabSection::Checkmark, cx));
        window.render_frame(cx);
        for tone_id in [
            "lab-chk-tone-neutral",
            "lab-chk-tone-success",
            "lab-chk-tone-inv",
        ] {
            let b = window.find(tone_id).bounds().size;
            assert!(
                (f32::from(b.width) - 20.0).abs() < 1.0 && (f32::from(b.height) - 20.0).abs() < 1.0,
                "tone checkmark `{tone_id}` collapsed: {b:?}"
            );
        }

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

struct ButtonEdgeCaseHarness {
    theme: SkraTheme,
    hits: Arc<AtomicUsize>,
    blocked_hits: Arc<AtomicUsize>,
    parent_hits: Arc<AtomicUsize>,
    states: [ButtonInteractionState; 9],
}

impl ButtonEdgeCaseHarness {
    fn new(
        hits: Arc<AtomicUsize>,
        blocked_hits: Arc<AtomicUsize>,
        parent_hits: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            theme: SkraTheme::resolve(
                &AppPreferences::default(),
                OsSignals::default(),
                WindowAppearance::Dark,
                None,
                None,
            ),
            hits,
            blocked_hits,
            parent_hits,
            states: std::array::from_fn(|_| ButtonInteractionState::default()),
        }
    }
    fn render_truncation_cases(&self, window: &Window) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div().w(px(120.0)).child(skra_button(
                    &self.theme,
                    ButtonProps::labeled(
                        "edge-btn-trunc-primary",
                        "Export entire relational workspace to archive",
                    )
                    .variant(ButtonVariant::Primary),
                    &self.states[0],
                    window,
                    |_, _, _| {},
                )),
            )
            .child(
                div().w(px(120.0)).child(skra_button(
                    &self.theme,
                    ButtonProps::labeled(
                        "edge-btn-trunc-ghost",
                        "Synchronize offline local snapshot immediately",
                    )
                    .variant(ButtonVariant::Ghost),
                    &self.states[1],
                    window,
                    |_, _, _| {},
                )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .w(px(120.0))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("edge-btn-peer", "Very long sibling action label")
                            .variant(ButtonVariant::Secondary),
                        &self.states[2],
                        window,
                        |_, _, _| {},
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::icon_only("edge-btn-icon-sq", UiIcon::Plus)
                            .accessibility_label("Add")
                            .variant(ButtonVariant::Secondary),
                        &self.states[3],
                        window,
                        |_, _, _| {},
                    )),
            )
            .child(div().w(px(110.0)).child(skra_button(
                &self.theme,
                ButtonProps::labeled("edge-btn-success-narrow", "Save").status(
                    ButtonStatus::Success {
                        label: Some(SharedString::from("Saved all pending changes successfully")),
                    },
                ),
                &self.states[4],
                window,
                |_, _, _| {},
            )))
    }

    fn render_locked_cases(&self, window: &Window) -> impl IntoElement {
        let blocked_a = Arc::clone(&self.blocked_hits);
        let blocked_b = Arc::clone(&self.blocked_hits);
        let blocked_c = Arc::clone(&self.blocked_hits);
        let parent_hits = Arc::clone(&self.parent_hits);

        div()
            .flex()
            .flex_row()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, move |_, _, _| {
                parent_hits.fetch_add(1, Ordering::SeqCst);
            })
            .child(skra_button(
                &self.theme,
                ButtonProps::labeled("edge-btn-disabled", "Locked").disabled(true),
                &self.states[5],
                window,
                move |_, _, _| {
                    blocked_a.fetch_add(1, Ordering::SeqCst);
                },
            ))
            .child(skra_button(
                &self.theme,
                ButtonProps::labeled("edge-btn-loading", "Saving").status(ButtonStatus::Loading),
                &self.states[6],
                window,
                move |_, _, _| {
                    blocked_b.fetch_add(1, Ordering::SeqCst);
                },
            ))
            .child(close_button(
                &self.theme,
                CloseButtonProps::new(
                    "edge-close-disabled",
                    CloseButtonVariant::Soft,
                    CloseButtonSize::Md,
                )
                .disabled(true),
                &self.states[7],
                window,
                move |_, _, _| {
                    blocked_c.fetch_add(1, Ordering::SeqCst);
                },
            ))
    }
}

impl Render for ButtonEdgeCaseHarness {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let hits = Arc::clone(&self.hits);
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(16.0))
            .child(self.render_truncation_cases(window))
            .child(self.render_locked_cases(window))
            .child(close_button(
                &self.theme,
                CloseButtonProps::new(
                    "edge-close-active",
                    CloseButtonVariant::Soft,
                    CloseButtonSize::Md,
                ),
                &self.states[8],
                window,
                move |_, _, _| {
                    hits.fetch_add(1, Ordering::SeqCst);
                },
            ))
    }
}

#[gpui_kit::test]
fn button_truncation_disabled_and_close_button_smoke(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(register_bundled_fonts(cx).is_ok());
        gpui_kit::init(cx);
    });

    let hits = Arc::new(AtomicUsize::new(0));
    let blocked_hits = Arc::new(AtomicUsize::new(0));
    let parent_hits = Arc::new(AtomicUsize::new(0));
    let h_c = Arc::clone(&hits);
    let b_c = Arc::clone(&blocked_hits);
    let p_c = Arc::clone(&parent_hits);

    let (_view, visual_cx) =
        cx.add_window_view(move |_, _| ButtonEdgeCaseHarness::new(h_c, b_c, p_c));

    visual_cx.update(|window, cx| {
        window.render_frame(cx);

        // 1. Primary & Ghost narrow buttons truncate on a single 36 px line without overflowing.
        let primary_b = window.find("edge-btn-trunc-primary").bounds().size;
        assert!(
            f32::from(primary_b.width) <= 120.5,
            "primary button overflowed 120 px container: {primary_b:?}"
        );
        assert!(
            (f32::from(primary_b.height) - 36.0).abs() < 1.0,
            "primary button wrapped vertically: {primary_b:?}"
        );

        let ghost_b = window.find("edge-btn-trunc-ghost").bounds().size;
        assert!(
            f32::from(ghost_b.width) <= 120.5,
            "ghost button overflowed 120 px container: {ghost_b:?}"
        );
        assert!(
            (f32::from(ghost_b.height) - 36.0).abs() < 1.0,
            "ghost button wrapped vertically: {ghost_b:?}"
        );

        // 2. Icon-only button in a crowded horizontal row stays exact square (36x36 px).
        let icon_b = window.find("edge-btn-icon-sq").bounds().size;
        assert!(
            (f32::from(icon_b.width) - 36.0).abs() < 1.0
                && (f32::from(icon_b.height) - 36.0).abs() < 1.0,
            "icon-only button squished out of square: {icon_b:?}"
        );

        // 3. Narrow button showing a longer Success label stays bounded to container width.
        let ok_b = window.find("edge-btn-success-narrow").bounds().size;
        assert!(
            f32::from(ok_b.width) <= 110.5 && (f32::from(ok_b.height) - 36.0).abs() < 1.0,
            "success overlay expanded narrow button bounds: {ok_b:?}"
        );

        // 4. Disabled, Loading, and Disabled CloseButton absorb pointer clicks without bubbling.
        window.click("edge-btn-disabled", cx);
        window.click("edge-btn-loading", cx);
        window.click("edge-close-disabled", cx);
        assert_eq!(blocked_hits.load(Ordering::SeqCst), 0);
        assert_eq!(parent_hits.load(Ordering::SeqCst), 0);

        // 5. Active CloseButton still triggers normally.
        window.click("edge-close-active", cx);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    });
}
