//! Focused interactive foundation workbench (`skra-desktop-gallery`).
//!
//! Launches a clean window directly against Skra's theme, squircle, font, scaling, motion,
//! and OS accessibility/WM foundation — zero database setup required.

use std::time::Duration;

use gpui_kit::{AppContext as _, Bounds, Size, WindowBounds, WindowOptions, px, size};
use skra_desktop::assets::{SkraAssets, register_bundled_fonts};
use skra_desktop::gallery::GalleryFoundationView;
use skra_desktop::prefs::os::{OsSignals, query_linux_portal_signals};
use skra_desktop::prefs::{AppPreferences, PreferencesStore};

const PORTAL_QUERY_TIMEOUT: Duration = Duration::from_millis(2_500);

fn main() {
    let os_signals = OsSignals::detect_sync();
    let (prefs, fonts_dir) = match PreferencesStore::default_platform() {
        Ok(store) => {
            let dir = Some(store.fonts_dir());
            match store.load_or_default() {
                Ok(outcome) => {
                    if let Some(backup) = outcome.corrupt_backup {
                        eprintln!(
                            "Warning: incompatible/corrupt preferences backed up to {}",
                            backup.display()
                        );
                    }
                    (outcome.prefs, dir)
                }
                Err(err) => {
                    eprintln!("Warning: falling back to default desktop preferences: {err}");
                    (AppPreferences::default(), dir)
                }
            }
        }
        Err(err) => {
            eprintln!("Warning: unable to resolve config dir ({err}); using defaults");
            (AppPreferences::default(), None)
        }
    };
    let chrome = os_signals.resolve_chrome(prefs.window_chrome);

    gpui_kit::application()
        .with_assets(SkraAssets)
        .run(move |cx| {
            if let Err(err) = register_bundled_fonts(cx) {
                eprintln!("Warning: failed to register bundled fonts: {err}");
            }
            gpui_kit::init(cx);

            let bounds = Bounds::centered(
                None,
                Size {
                    width: px(1120.0),
                    height: px(720.0),
                },
                cx,
            );
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(600.0), px(480.0))),
                window_decorations: Some(chrome.gpui_decorations()),
                ..WindowOptions::default()
            };

            let prefs_clone = prefs.clone();
            let fonts_dir_clone = fonts_dir.clone();
            let portal_task = cx
                .background_executor()
                .spawn(async { query_linux_portal_signals().await });
            let timeout_task = cx.background_executor().timer(PORTAL_QUERY_TIMEOUT);

            cx.spawn(async move |cx| {
                let opened = cx.update(|cx| {
                    gpui_kit::open_window(options, cx, move |window, cx| {
                        cx.new(|cx| {
                            GalleryFoundationView::new(
                                prefs_clone,
                                os_signals,
                                fonts_dir_clone,
                                window,
                                cx,
                            )
                        })
                    })
                });
                let (handle, view) = match opened.await {
                    Ok(pair) => pair,
                    Err(err) => {
                        eprintln!("Failed to open skra-desktop-gallery window: {err}");
                        cx.update(|cx| cx.quit());
                        return;
                    }
                };

                // Race XDG portal query against a 2.5 s timeout on the background executor so a
                // stalled portal daemon never pins the window handle indefinitely.
                let portal_result = race_portal_with_timeout(portal_task, timeout_task).await;
                if let Some(portal) = portal_result {
                    let _ = cx.update_window(handle, |_, window, cx| {
                        view.update(cx, |gallery, cx| {
                            gallery.apply_portal_signals(portal, window, cx);
                        });
                    });
                }
            })
            .detach();
        });
}

async fn race_portal_with_timeout(
    portal: gpui_kit::Task<Option<skra_desktop::prefs::os::PortalSignals>>,
    timer: gpui_kit::Task<()>,
) -> Option<skra_desktop::prefs::os::PortalSignals> {
    use std::future::Future as _;
    use std::pin::pin;
    use std::task::Poll;

    let mut portal = pin!(portal);
    let mut timer = pin!(timer);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(res) = portal.as_mut().poll(cx) {
            return Poll::Ready(res);
        }
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}
