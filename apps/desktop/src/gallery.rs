//! Minimal, focused visual foundation workbench (`skra-desktop-gallery`).
//!
//! Validates Neutral Inverted OKLCH palettes (Light/Dark × Standard/High Contrast),
//! continuous-corner GPU `Squircle` islands, bundled `Inter` + `JetBrains Mono` typography,
//! `uiScale` persistence across frames, Motion / Reduced-Motion behavior, and OS backdrop/WM
//! integration — deliberately free of mocked app flows or premature component bloat.

use std::path::PathBuf;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnimationExt as _, Context, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SpringAnimation, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, WindowControlArea, div, px,
};

use crate::prefs::os::{OsSignals, PortalSignals, ResolvedWindowChrome};
use crate::prefs::{
    AppPreferences, AppearancePref, ContrastPref, MotionPref, UiScale, WindowBackdropPref,
};
use crate::theme::SkraTheme;
use crate::theme::motion::spatial_fast;
use crate::theme::palette::generated::breakpoints;
use crate::theme::squircle::{SquircleStyle, squircle_box};

/// Focused M5.1 foundation gallery view.
pub struct GalleryFoundationView {
    prefs: AppPreferences,
    os_signals: OsSignals,
    fonts_dir: Option<PathBuf>,
    theme: SkraTheme,
    motion_expanded: bool,
    _appearance_sub: Subscription,
}

impl GalleryFoundationView {
    /// Creates a new [`GalleryFoundationView`] and applies the resolved [`SkraTheme`] to GPUI.
    pub fn new(
        prefs: AppPreferences,
        os_signals: OsSignals,
        fonts_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = SkraTheme::resolve(
            &prefs,
            os_signals,
            window.appearance(),
            fonts_dir.as_deref(),
            Some(cx),
        );
        theme.apply_to_gpui(Some(window), cx);
        let appearance_sub = cx.observe_window_appearance(window, |this, window, cx| {
            this.recompute_theme(window, cx);
        });
        Self {
            prefs,
            os_signals,
            fonts_dir,
            theme,
            motion_expanded: false,
            _appearance_sub: appearance_sub,
        }
    }

    /// Applies Linux XDG Desktop Portal updates only when at least one signal actually changed.
    pub fn apply_portal_signals(
        &mut self,
        portal: PortalSignals,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next_hc = portal
            .high_contrast
            .unwrap_or(self.os_signals.high_contrast);
        let next_rm = portal
            .reduced_motion
            .unwrap_or(self.os_signals.reduced_motion);
        if next_hc == self.os_signals.high_contrast && next_rm == self.os_signals.reduced_motion {
            return;
        }
        self.os_signals.high_contrast = next_hc;
        self.os_signals.reduced_motion = next_rm;
        self.recompute_theme(window, cx);
    }

    /// Returns the currently active resolved [`SkraTheme`].
    #[must_use]
    pub const fn resolved_theme(&self) -> &SkraTheme {
        &self.theme
    }

    /// Applies an explicit [`UiScale`] (also used by `TestWindowExt` & headless preview).
    pub fn set_scale(&mut self, scale: UiScale, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs.ui_scale = scale;
        self.recompute_theme(window, cx);
    }

    /// Applies an explicit [`ContrastPref`].
    pub fn set_contrast(
        &mut self,
        contrast: ContrastPref,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.contrast = contrast;
        self.recompute_theme(window, cx);
    }

    /// Applies an explicit [`AppearancePref`].
    pub fn set_appearance(
        &mut self,
        appearance: AppearancePref,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.appearance = appearance;
        self.recompute_theme(window, cx);
    }

    /// Applies an explicit [`MotionPref`].
    pub fn set_motion(&mut self, motion: MotionPref, window: &mut Window, cx: &mut Context<Self>) {
        self.prefs.motion = motion;
        self.recompute_theme(window, cx);
    }

    /// Applies an explicit [`WindowBackdropPref`].
    pub fn set_backdrop(
        &mut self,
        backdrop: WindowBackdropPref,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prefs.window_backdrop = backdrop;
        self.recompute_theme(window, cx);
    }

    fn recompute_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.theme = SkraTheme::resolve(
            &self.prefs,
            self.os_signals,
            window.appearance(),
            self.fonts_dir.as_deref(),
            Some(cx),
        );
        self.theme.apply_to_gpui(Some(window), cx);
        cx.notify();
    }

    fn island(&self, radius_px: f32, fill: Hsla) -> Div {
        let mut style = SquircleStyle::filled(self.theme.scaled(radius_px), fill);
        if self.theme.is_high_contrast {
            style = style.with_border(self.theme.palette.outline, px(1.5));
        }
        squircle_box(style)
    }

    fn toggle_chip(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme.palette;
        let fill = if active {
            p.primary
        } else {
            p.surface_container
        };
        let fg = if active { p.on_primary } else { p.on_surface };
        let mut style = SquircleStyle::filled(self.theme.scaled(8.0), fill);
        if self.theme.is_high_contrast {
            style = style.with_border(if active { p.primary } else { p.outline }, px(1.0));
        }

        squircle_box(style)
            .id(id)
            .cursor_pointer()
            .px(self.theme.scaled(10.0))
            .py(self.theme.scaled(5.0))
            .text_color(fg)
            .text_size(self.theme.scaled(12.0))
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .child(label)
    }

    fn render_csd_drag_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        h_flex()
            .w_full()
            .h(self.theme.scaled(32.0))
            .px(self.theme.scaled(20.0))
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .flex()
                    .items_center()
                    .text_size(self.theme.scaled(11.0))
                    .text_color(p.on_surface_variant)
                    .child("Skra Desktop — Foundation Workbench"),
            )
            .child(
                squircle_box(SquircleStyle::filled(
                    self.theme.scaled(6.0),
                    p.surface_container,
                ))
                .id("btn-gallery-close")
                .cursor_pointer()
                .px(self.theme.scaled(8.0))
                .py(self.theme.scaled(2.0))
                .text_size(self.theme.scaled(11.0))
                .text_color(p.on_surface_variant)
                .on_click(cx.listener(|_this, _, window, _cx| {
                    window.remove_window();
                }))
                .child("×"),
            )
    }

    fn control_group(&self, label: &'static str) -> Div {
        let p = self.theme.palette;
        h_flex()
            .flex_wrap()
            .items_center()
            .gap(self.theme.scaled(4.0))
            .child(
                div()
                    .text_size(self.theme.scaled(11.0))
                    .text_color(p.on_surface_variant)
                    .font_weight(FontWeight::MEDIUM)
                    .mr(self.theme.scaled(4.0))
                    .child(label),
            )
    }

    fn render_appearance_and_scale_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_wrap()
            .items_center()
            .gap(self.theme.scaled(14.0))
            .child(
                self.control_group("Modus")
                    .child(self.toggle_chip(
                        "btn-gallery-light",
                        "Hell",
                        !self.theme.is_dark,
                        |this, w, cx| this.set_appearance(AppearancePref::Light, w, cx),
                        cx,
                    ))
                    .child(self.toggle_chip(
                        "btn-gallery-dark",
                        "Dunkel",
                        self.theme.is_dark,
                        |this, w, cx| this.set_appearance(AppearancePref::Dark, w, cx),
                        cx,
                    )),
            )
            .child(
                self.control_group("Kontrast")
                    .child(self.toggle_chip(
                        "btn-gallery-contrast-std",
                        "Standard",
                        !self.theme.is_high_contrast,
                        |this, w, cx| this.set_contrast(ContrastPref::Standard, w, cx),
                        cx,
                    ))
                    .child(self.toggle_chip(
                        "btn-gallery-contrast-hc",
                        "Hoch",
                        self.theme.is_high_contrast,
                        |this, w, cx| this.set_contrast(ContrastPref::High, w, cx),
                        cx,
                    )),
            )
            .child(
                self.control_group("Skala")
                    .child(self.toggle_chip(
                        "btn-gallery-scale-85",
                        "85 %",
                        self.prefs.ui_scale == UiScale::Pct85,
                        |this, w, cx| this.set_scale(UiScale::Pct85, w, cx),
                        cx,
                    ))
                    .child(self.toggle_chip(
                        "btn-gallery-scale-100",
                        "100 %",
                        matches!(self.prefs.ui_scale, UiScale::System | UiScale::Pct100),
                        |this, w, cx| this.set_scale(UiScale::Pct100, w, cx),
                        cx,
                    ))
                    .child(self.toggle_chip(
                        "btn-gallery-scale-110",
                        "110 %",
                        self.prefs.ui_scale == UiScale::Pct110,
                        |this, w, cx| this.set_scale(UiScale::Pct110, w, cx),
                        cx,
                    ))
                    .child(self.toggle_chip(
                        "btn-gallery-scale-125",
                        "125 %",
                        self.prefs.ui_scale == UiScale::Pct125,
                        |this, w, cx| this.set_scale(UiScale::Pct125, w, cx),
                        cx,
                    )),
            )
    }

    fn render_motion_and_backdrop_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_wrap()
            .items_center()
            .gap(self.theme.scaled(14.0))
            .child(
                self.control_group("Motion")
                    .child(self.toggle_chip(
                        "btn-gallery-motion-full",
                        "Voll",
                        !self.theme.reduced_motion,
                        |this, w, cx| this.set_motion(MotionPref::Full, w, cx),
                        cx,
                    ))
                    .child(self.toggle_chip(
                        "btn-gallery-motion-reduced",
                        "Reduziert",
                        self.theme.reduced_motion,
                        |this, w, cx| this.set_motion(MotionPref::Reduced, w, cx),
                        cx,
                    )),
            )
            .child(
                self.control_group("Backdrop")
                    .child(self.toggle_chip(
                        "btn-gallery-backdrop-solid",
                        "Solid",
                        self.theme.backdrop == WindowBackdropPref::Solid,
                        |this, w, cx| this.set_backdrop(WindowBackdropPref::Solid, w, cx),
                        cx,
                    ))
                    .child(self.toggle_chip(
                        "btn-gallery-backdrop-sidebar",
                        "Sidebar",
                        self.theme.backdrop == WindowBackdropPref::Sidebar,
                        |this, w, cx| this.set_backdrop(WindowBackdropPref::Sidebar, w, cx),
                        cx,
                    ))
                    .child(self.toggle_chip(
                        "btn-gallery-backdrop-full",
                        "Fenster",
                        self.theme.backdrop == WindowBackdropPref::FullWindow,
                        |this, w, cx| this.set_backdrop(WindowBackdropPref::FullWindow, w, cx),
                        cx,
                    )),
            )
    }

    fn render_controls_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        self.island(14.0, p.surface_container_low)
            .w_full()
            .px(self.theme.scaled(16.0))
            .py(self.theme.scaled(12.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(self.theme.scaled(12.0))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(self.theme.scaled(10.0))
                            .child(
                                div()
                                    .text_size(self.theme.scaled(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.on_surface)
                                    .child("Skra Foundation"),
                            )
                            .child(
                                squircle_box(SquircleStyle::filled(
                                    self.theme.scaled(6.0),
                                    p.surface_container_high,
                                ))
                                .px(self.theme.scaled(7.0))
                                .py(self.theme.scaled(2.0))
                                .font_family(self.theme.mono_font_family.clone())
                                .text_size(self.theme.scaled(11.0))
                                .text_color(p.on_surface_variant)
                                .child("M5.1"),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap(self.theme.scaled(14.0))
                            .child(self.render_appearance_and_scale_controls(cx))
                            .child(self.render_motion_and_backdrop_controls(cx)),
                    ),
            )
    }

    fn render_surfaces_panel(&self) -> impl IntoElement {
        let p = self.theme.palette;
        self.island(16.0, p.surface_container_low)
            .flex_1()
            .min_w_0()
            .p(self.theme.scaled(18.0))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(self.theme.scaled(12.0))
                    .child(
                        div()
                            .text_size(self.theme.scaled(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.on_surface)
                            .child("Flächen & GPU-Squircles"),
                    )
                    .child(
                        div()
                            .text_size(self.theme.scaled(12.0))
                            .text_color(p.on_surface_variant)
                            .child(
                                "Flächentrennung über Neutral-Inverted-Abstufungen und Weißraum; \
                                 Rahmen schalten sich erst im High-Contrast-Modus zu.",
                            ),
                    )
                    .child(
                        self.island(14.0, p.surface_container)
                            .p(self.theme.scaled(14.0))
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap(self.theme.scaled(10.0))
                                    .child(
                                        div()
                                            .font_family(self.theme.mono_font_family.clone())
                                            .text_size(self.theme.scaled(11.0))
                                            .text_color(p.on_surface_variant)
                                            .child("surface_container · radius 14px · smooth 0.6"),
                                    )
                                    .child(
                                        self.island(10.0, p.surface_container_high)
                                            .p(self.theme.scaled(12.0))
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(self.theme.scaled(8.0))
                                                    .child(
                                                        div()
                                                            .text_size(self.theme.scaled(12.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(p.on_surface)
                                                            .child("surface_container_high"),
                                                    )
                                                    .child(
                                                        squircle_box(SquircleStyle::filled(
                                                            self.theme.scaled(7.0),
                                                            p.primary,
                                                        ))
                                                        .px(self.theme.scaled(10.0))
                                                        .py(self.theme.scaled(4.0))
                                                        .text_size(self.theme.scaled(11.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(p.on_primary)
                                                        .child("Primär-Aktion"),
                                                    ),
                                            ),
                                    ),
                            ),
                    ),
            )
    }

    fn render_typography_panel(&self) -> impl IntoElement {
        let p = self.theme.palette;
        self.island(16.0, p.surface_container_low)
            .flex_1()
            .min_w_0()
            .p(self.theme.scaled(18.0))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(self.theme.scaled(10.0))
                    .child(
                        div()
                            .text_size(self.theme.scaled(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.on_surface)
                            .child("Typografie & Zahlen-Metrik"),
                    )
                    .child(
                        div()
                            .text_size(self.theme.scaled(16.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.on_surface)
                            .child("Inter SemiBold — Ruhige Lesbarkeit auf Desktop"),
                    )
                    .child(
                        div()
                            .text_size(self.theme.scaled(13.0))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(p.on_surface_variant)
                            .child("Umlaute & Sonderzeichen: ÄÖÜ äöüß · 29.12.2026 · € % §"),
                    )
                    .child(
                        self.island(10.0, p.surface_container)
                            .p(self.theme.scaled(12.0))
                            .font_family(self.theme.mono_font_family.clone())
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap(self.theme.scaled(4.0))
                                    .child(self.mono_row("Position 01", "1.234,56 €", p.on_surface))
                                    .child(self.mono_row("Position 02", "98,40 €", p.on_surface))
                                    .child(self.mono_row(
                                        "fx Summe (19 %)",
                                        "= 1.586,22 €",
                                        p.on_surface_variant,
                                    )),
                            ),
                    ),
            )
    }

    fn mono_row(&self, label: &'static str, amount: &'static str, color: Hsla) -> impl IntoElement {
        let p = self.theme.palette;
        h_flex()
            .w_full()
            .flex_wrap()
            .justify_between()
            .gap(self.theme.scaled(8.0))
            .text_size(self.theme.scaled(12.0))
            .child(div().text_color(p.on_surface_variant).child(label))
            .child(
                div()
                    .text_color(color)
                    .font_weight(FontWeight::MEDIUM)
                    .child(amount),
            )
    }

    fn render_palette_panel(&self) -> impl IntoElement {
        let p = self.theme.palette;
        let status_badge = |label: &'static str, bg: Hsla, fg: Hsla| {
            let mut style = SquircleStyle::filled(self.theme.scaled(8.0), bg);
            if self.theme.is_high_contrast {
                style = style.with_border(fg, px(1.0));
            }
            squircle_box(style)
                .px(self.theme.scaled(10.0))
                .py(self.theme.scaled(5.0))
                .text_size(self.theme.scaled(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .child(label)
        };

        self.island(16.0, p.surface_container_low)
            .flex_1()
            .min_w_0()
            .p(self.theme.scaled(18.0))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(self.theme.scaled(12.0))
                    .child(
                        div()
                            .text_size(self.theme.scaled(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.on_surface)
                            .child("Neutral Inverted & Daten-Palette"),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap(self.theme.scaled(8.0))
                            .child(status_badge("Primär", p.primary, p.on_primary))
                            .child(status_badge(
                                "Erfolg",
                                p.success_container,
                                p.on_success_container,
                            ))
                            .child(status_badge(
                                "Warnung",
                                p.warning_container,
                                p.on_warning_container,
                            ))
                            .child(status_badge(
                                "Fehler",
                                p.error_container,
                                p.on_error_container,
                            )),
                    )
                    .child(h_flex().w_full().gap(self.theme.scaled(6.0)).children(
                        p.chart_series.into_iter().map(|color| {
                            squircle_box(SquircleStyle::filled(self.theme.scaled(6.0), color))
                                .flex_1()
                                .h(self.theme.scaled(22.0))
                        }),
                    )),
            )
    }

    fn render_motion_and_os_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        let target_h = if self.motion_expanded {
            self.theme.scaled(52.0)
        } else {
            self.theme.scaled(28.0)
        };
        // Keep a stable element ID so GPUI preserves spring position & velocity across clicks
        // and smoothly retargets mid-flight (while honoring `cx.reduce_motion()` natively).
        let demo_bar = self
            .island(10.0, p.surface_container)
            .w_full()
            .px(self.theme.scaled(12.0))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(self.theme.scaled(12.0))
                    .text_color(p.on_surface)
                    .child(if self.motion_expanded {
                        "Geöffnet (Spring / Reduced-Motion)"
                    } else {
                        "Kompakt"
                    }),
            )
            .child(
                div()
                    .font_family(self.theme.mono_font_family.clone())
                    .text_size(self.theme.scaled(11.0))
                    .text_color(p.on_surface_variant)
                    .child(if self.theme.reduced_motion {
                        "Reduced"
                    } else {
                        "Spring"
                    }),
            )
            .with_spring(
                "gallery-motion-bar",
                SpringAnimation::new(spatial_fast())
                    .to(target_h)
                    .with_epsilon(0.25),
                gpui_kit::Styled::h,
            );

        let wm_label = self
            .os_signals
            .tiling_wm
            .map_or("Floating / Standard", |wm| wm.label());

        self.island(16.0, p.surface_container_low)
            .flex_1()
            .min_w_0()
            .p(self.theme.scaled(18.0))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(self.theme.scaled(10.0))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(self.theme.scaled(8.0))
                            .child(
                                div()
                                    .text_size(self.theme.scaled(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.on_surface)
                                    .child("Motion & OS-Status"),
                            )
                            .child(self.toggle_chip(
                                "btn-gallery-motion-demo",
                                if self.motion_expanded {
                                    "Zuklappen"
                                } else {
                                    "Spring testen"
                                },
                                self.motion_expanded,
                                |this, _w, cx| {
                                    this.motion_expanded = !this.motion_expanded;
                                    cx.notify();
                                },
                                cx,
                            )),
                    )
                    .child(demo_bar)
                    .child(
                        div()
                            .font_family(self.theme.mono_font_family.clone())
                            .text_size(self.theme.scaled(11.0))
                            .text_color(p.on_surface_variant)
                            .child(format!(
                                "WM: {wm_label} · Chrome: {} · Root: {:.1}px · Backdrop: {}",
                                self.theme.window_chrome.label(),
                                f32::from(self.theme.root_font_size()),
                                self.theme.backdrop.label(),
                            )),
                    ),
            )
    }
}

impl Render for GalleryFoundationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        let canvas_bg = match self.theme.backdrop {
            WindowBackdropPref::Solid => p.surface,
            WindowBackdropPref::Sidebar | WindowBackdropPref::FullWindow => p.surface.opacity(0.86),
        };
        let is_narrow = f32::from(window.viewport_size().width) < breakpoints::EXPANDED_MIN;
        let show_csd_bar = self.theme.window_chrome == ResolvedWindowChrome::Integrated;

        let row_1 = if is_narrow {
            v_flex()
                .w_full()
                .gap(self.theme.scaled(14.0))
                .child(self.render_surfaces_panel())
                .child(self.render_typography_panel())
        } else {
            h_flex()
                .w_full()
                .items_stretch()
                .gap(self.theme.scaled(16.0))
                .child(self.render_surfaces_panel())
                .child(self.render_typography_panel())
        };

        let row_2 = if is_narrow {
            v_flex()
                .w_full()
                .gap(self.theme.scaled(14.0))
                .child(self.render_palette_panel())
                .child(self.render_motion_and_os_panel(cx))
        } else {
            h_flex()
                .w_full()
                .items_stretch()
                .gap(self.theme.scaled(16.0))
                .child(self.render_palette_panel())
                .child(self.render_motion_and_os_panel(cx))
        };

        let mut root = v_flex()
            .id("gallery-root")
            .size_full()
            .overflow_y_scroll()
            .bg(canvas_bg)
            .font_family(self.theme.ui_font_family.clone())
            .text_color(p.on_surface);

        if show_csd_bar {
            root = root.child(self.render_csd_drag_bar(cx));
        }

        root.child(
            v_flex()
                .w_full()
                .p(self.theme.scaled(20.0))
                .gap(self.theme.scaled(16.0))
                .child(self.render_controls_bar(cx))
                .child(row_1)
                .child(row_2),
        )
    }
}
