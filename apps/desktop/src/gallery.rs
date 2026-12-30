//! Focused, calm Skra Design Lab (`skra-desktop-gallery`).
//!
//! Layout structure:
//! - Left floating sidebar island to switch cleanly between design sections (and future
//!   component workbenches).
//! - Fixed top global control strip (Light/Dark, Contrast, Scale, Motion, Backdrop) active
//!   across every section.
//! - Scrollable main island with generous whitespace, comfortable desktop typography (`14–15 px`
//!   at 100%), native default arrow cursor (no `cursor_pointer`), true mathematical super-ellipses
//!   with 1-px Dark-Mode Lichtkante & Light-Mode floating shadows, and neutral dot-badges.

use std::path::PathBuf;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    Context, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window, WindowControlArea,
    div, hsla, px,
};

use crate::prefs::os::{OsSignals, PortalSignals, ResolvedWindowChrome};
use crate::prefs::{
    AppPreferences, AppearancePref, ContrastPref, MotionPref, UiScale, WindowBackdropPref,
};
use crate::theme::SkraTheme;
use crate::theme::palette::generated::breakpoints;
use crate::theme::squircle::{SquircleStyle, squircle_box};

/// Selectable sections in the Design Lab sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LabSection {
    /// Floating surfaces, depth hierarchy, super-ellipse shoulders, and Lichtkante.
    #[default]
    Surfaces,
    /// Inter UI scale & JetBrains Mono tabular numeric alignment.
    Typography,
    /// Neutral Inverted core, neutral dot status badges, and modern 8-color chart palette.
    Colors,
    /// Live tactile spring physics demos & OS environment readout.
    Motion,
}

impl LabSection {
    /// Ordered navigation tabs shown in the Lab sidebar.
    pub const ALL: [Self; 4] = [Self::Surfaces, Self::Typography, Self::Colors, Self::Motion];

    /// German display label shown in the sidebar.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Surfaces => "Flächen",
            Self::Typography => "Typografie",
            Self::Colors => "Farben",
            Self::Motion => "Bewegung",
        }
    }

    /// Stable element ID for testing and event binding.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Surfaces => "nav-lab-surfaces",
            Self::Typography => "nav-lab-typography",
            Self::Colors => "nav-lab-colors",
            Self::Motion => "nav-lab-motion",
        }
    }
}

/// Focused M5.1 Design Lab view.
pub struct GalleryFoundationView {
    pub(crate) prefs: AppPreferences,
    pub(crate) os_signals: OsSignals,
    fonts_dir: Option<PathBuf>,
    pub(crate) theme: SkraTheme,
    pub(crate) active_section: LabSection,
    pub(crate) spring_slot: usize,
    pub(crate) drawer_expanded: bool,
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
            active_section: LabSection::Surfaces,
            spring_slot: 0,
            drawer_expanded: false,
            _appearance_sub: appearance_sub,
        }
    }

    /// Switches the active Design Lab tab.
    pub fn set_section(&mut self, section: LabSection, cx: &mut Context<Self>) {
        if self.active_section != section {
            self.active_section = section;
            cx.notify();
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

    /// Applies an explicit [`UiScale`].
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

    /// Builds a primary floating squircle island with Dark-Mode 1-px top Lichtkante, Light-Mode
    /// soft shadow + subtle hairline, or crisp WCAG AAA borders in High Contrast.
    pub(crate) fn floating_island(&self, radius_px: f32, fill: Hsla) -> Div {
        let mut style = SquircleStyle::filled(self.theme.scaled(radius_px), fill);
        if self.theme.is_high_contrast {
            style = style.with_border(self.theme.palette.outline, px(1.5));
        } else if self.theme.is_dark {
            style = style
                .with_border(hsla(0.0, 0.0, 1.0, 0.045), px(1.0))
                .with_top_highlight(hsla(0.0, 0.0, 1.0, 0.095));
        } else {
            style = style
                .with_shadow(hsla(0.0, 0.0, 0.0, 0.06))
                .with_border(hsla(0.0, 0.0, 0.0, 0.065), px(1.0));
        }
        squircle_box(style)
    }

    /// Builds a recessed or nested squircle card inside a floating island.
    pub(crate) fn nested_surface(&self, radius_px: f32, fill: Hsla) -> Div {
        let mut style = SquircleStyle::filled(self.theme.scaled(radius_px), fill);
        if self.theme.is_high_contrast {
            style = style.with_border(self.theme.palette.outline, px(1.25));
        } else if self.theme.is_dark {
            style = style
                .with_border(hsla(0.0, 0.0, 1.0, 0.04), px(1.0))
                .with_top_highlight(hsla(0.0, 0.0, 1.0, 0.07));
        } else {
            style = style.with_border(hsla(0.0, 0.0, 0.0, 0.055), px(1.0));
        }
        squircle_box(style)
    }

    /// Segmented control pill (strictly default desktop arrow cursor — NO `cursor_pointer`).
    pub(crate) fn seg_button(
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
            hsla(0.0, 0.0, 0.0, 0.0)
        };
        let fg = if active {
            p.on_primary
        } else {
            p.on_surface_variant
        };
        let mut style = SquircleStyle::filled(self.theme.scaled(9.0), fill);
        if active && self.theme.is_high_contrast {
            style = style.with_border(p.primary, px(1.0));
        }

        squircle_box(style)
            .id(id)
            .px(self.theme.scaled(12.0))
            .py(self.theme.scaled(6.0))
            .text_color(fg)
            .text_size(self.theme.scaled(13.5))
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .child(label)
    }

    fn seg_track(&self) -> Div {
        let p = self.theme.palette;
        let mut style = SquircleStyle::filled(self.theme.scaled(11.0), p.surface_container);
        if self.theme.is_high_contrast {
            style = style.with_border(p.outline, px(1.0));
        }
        squircle_box(style)
            .flex()
            .flex_row()
            .items_center()
            .p(self.theme.scaled(3.0))
            .gap(self.theme.scaled(2.0))
    }

    fn render_csd_drag_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        h_flex()
            .w_full()
            .h(self.theme.scaled(34.0))
            .px(self.theme.scaled(18.0))
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .flex()
                    .items_center()
                    .text_size(self.theme.scaled(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.on_surface_variant)
                    .child("Skra Design Lab"),
            )
            .child(
                squircle_box(SquircleStyle::filled(
                    self.theme.scaled(8.0),
                    p.surface_container,
                ))
                .id("btn-gallery-close")
                .px(self.theme.scaled(10.0))
                .py(self.theme.scaled(3.0))
                .text_size(self.theme.scaled(14.0))
                .text_color(p.on_surface_variant)
                .on_click(cx.listener(|_this, _, window, _cx| {
                    window.remove_window();
                }))
                .child("×"),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        let nav_items = LabSection::ALL.into_iter().map(|section| {
            let active = self.active_section == section;
            let fill = if active {
                if self.theme.is_dark {
                    p.surface_container_high
                } else {
                    p.surface_container
                }
            } else {
                hsla(0.0, 0.0, 0.0, 0.0)
            };
            let fg = if active {
                p.on_surface
            } else {
                p.on_surface_variant
            };
            let mut style = SquircleStyle::filled(self.theme.scaled(10.0), fill);
            if active && self.theme.is_high_contrast {
                style = style.with_border(p.outline, px(1.0));
            } else if active && self.theme.is_dark {
                style = style.with_top_highlight(hsla(0.0, 0.0, 1.0, 0.08));
            }

            squircle_box(style)
                .id(section.id())
                .w_full()
                .px(self.theme.scaled(14.0))
                .py(self.theme.scaled(10.0))
                .text_size(self.theme.scaled(14.5))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(fg)
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.set_section(section, cx);
                }))
                .child(section.label())
        });

        let sidebar_fill = match self.theme.backdrop {
            WindowBackdropPref::Sidebar | WindowBackdropPref::FullWindow => {
                p.surface_container_low.opacity(0.82)
            }
            WindowBackdropPref::Solid => p.surface_container_low,
        };

        self.floating_island(18.0, sidebar_fill)
            .w(self.theme.scaled(228.0))
            .flex_shrink_0()
            .h_full()
            .p(self.theme.scaled(16.0))
            .child(
                v_flex()
                    .w_full()
                    .h_full()
                    .gap(self.theme.scaled(20.0))
                    .child(
                        v_flex()
                            .px(self.theme.scaled(10.0))
                            .pt(self.theme.scaled(4.0))
                            .gap(self.theme.scaled(2.0))
                            .child(
                                div()
                                    .text_size(self.theme.scaled(17.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.on_surface)
                                    .child("Skra"),
                            )
                            .child(
                                div()
                                    .text_size(self.theme.scaled(13.0))
                                    .text_color(p.on_surface_variant)
                                    .child("Design Lab"),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .gap(self.theme.scaled(4.0))
                            .children(nav_items),
                    ),
            )
    }

    fn render_narrow_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut track = self.seg_track().w_full().flex_wrap();
        for section in LabSection::ALL {
            track = track.child(self.seg_button(
                section.id(),
                section.label(),
                self.active_section == section,
                move |this, _w, cx| this.set_section(section, cx),
                cx,
            ));
        }
        track
    }

    fn control_block(&self, title: &'static str, track: Div) -> Div {
        h_flex()
            .items_center()
            .gap(self.theme.scaled(8.0))
            .child(
                div()
                    .text_size(self.theme.scaled(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.theme.palette.on_surface_variant)
                    .child(title),
            )
            .child(track)
    }

    fn render_mode_track(&self, cx: &mut Context<Self>) -> Div {
        self.seg_track()
            .child(self.seg_button(
                "btn-gallery-light",
                "Hell",
                !self.theme.is_dark,
                |this, w, cx| this.set_appearance(AppearancePref::Light, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-dark",
                "Dunkel",
                self.theme.is_dark,
                |this, w, cx| this.set_appearance(AppearancePref::Dark, w, cx),
                cx,
            ))
    }

    fn render_contrast_track(&self, cx: &mut Context<Self>) -> Div {
        self.seg_track()
            .child(self.seg_button(
                "btn-gallery-contrast-std",
                "Standard",
                !self.theme.is_high_contrast,
                |this, w, cx| this.set_contrast(ContrastPref::Standard, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-contrast-hc",
                "Hoch",
                self.theme.is_high_contrast,
                |this, w, cx| this.set_contrast(ContrastPref::High, w, cx),
                cx,
            ))
    }

    fn render_scale_track(&self, cx: &mut Context<Self>) -> Div {
        self.seg_track()
            .child(self.seg_button(
                "btn-gallery-scale-85",
                "85 %",
                self.prefs.ui_scale == UiScale::Pct85,
                |this, w, cx| this.set_scale(UiScale::Pct85, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-scale-100",
                "100 %",
                matches!(self.prefs.ui_scale, UiScale::System | UiScale::Pct100),
                |this, w, cx| this.set_scale(UiScale::Pct100, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-scale-110",
                "110 %",
                self.prefs.ui_scale == UiScale::Pct110,
                |this, w, cx| this.set_scale(UiScale::Pct110, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-scale-125",
                "125 %",
                self.prefs.ui_scale == UiScale::Pct125,
                |this, w, cx| this.set_scale(UiScale::Pct125, w, cx),
                cx,
            ))
    }

    fn render_motion_track(&self, cx: &mut Context<Self>) -> Div {
        self.seg_track()
            .child(self.seg_button(
                "btn-gallery-motion-full",
                "Voll",
                !self.theme.reduced_motion,
                |this, w, cx| this.set_motion(MotionPref::Full, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-motion-reduced",
                "Reduziert",
                self.theme.reduced_motion,
                |this, w, cx| this.set_motion(MotionPref::Reduced, w, cx),
                cx,
            ))
    }

    fn render_backdrop_track(&self, cx: &mut Context<Self>) -> Div {
        self.seg_track()
            .child(self.seg_button(
                "btn-gallery-backdrop-solid",
                "Solid",
                self.theme.backdrop == WindowBackdropPref::Solid,
                |this, w, cx| this.set_backdrop(WindowBackdropPref::Solid, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-backdrop-sidebar",
                "Sidebar",
                self.theme.backdrop == WindowBackdropPref::Sidebar,
                |this, w, cx| this.set_backdrop(WindowBackdropPref::Sidebar, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-backdrop-full",
                "Fenster",
                self.theme.backdrop == WindowBackdropPref::FullWindow,
                |this, w, cx| this.set_backdrop(WindowBackdropPref::FullWindow, w, cx),
                cx,
            ))
    }

    fn render_global_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        self.floating_island(16.0, p.surface_container_low)
            .w_full()
            .px(self.theme.scaled(18.0))
            .py(self.theme.scaled(12.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap_x(self.theme.scaled(20.0))
                    .gap_y(self.theme.scaled(10.0))
                    .child(self.control_block("Modus", self.render_mode_track(cx)))
                    .child(self.control_block("Kontrast", self.render_contrast_track(cx)))
                    .child(self.control_block("Skala", self.render_scale_track(cx)))
                    .child(self.control_block("Motion", self.render_motion_track(cx)))
                    .child(self.control_block("Backdrop", self.render_backdrop_track(cx))),
            )
    }
}

impl Render for GalleryFoundationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        let canvas_bg = match self.theme.backdrop {
            WindowBackdropPref::Solid => p.surface,
            WindowBackdropPref::Sidebar | WindowBackdropPref::FullWindow => p.surface.opacity(0.84),
        };
        let is_narrow = f32::from(window.viewport_size().width) < breakpoints::EXPANDED_MIN;
        let show_csd_bar = self.theme.window_chrome == ResolvedWindowChrome::Integrated;

        let main_stage = self
            .floating_island(18.0, p.surface_container_low)
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div()
                    .id("gallery-main-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .p(self.theme.scaled(28.0))
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(self.theme.scaled(860.0))
                            .gap(self.theme.scaled(28.0))
                            .child(self.render_active_section(cx)),
                    ),
            );

        let right_col = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap(self.theme.scaled(14.0))
            .child(self.render_global_controls(cx))
            .child(main_stage);

        let mut root = v_flex()
            .id("gallery-root")
            .size_full()
            .bg(canvas_bg)
            .font_family(self.theme.ui_font_family.clone())
            .text_color(p.on_surface);

        if show_csd_bar {
            root = root.child(self.render_csd_drag_bar(cx));
        }

        if is_narrow {
            root.child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(self.theme.scaled(14.0))
                    .gap(self.theme.scaled(12.0))
                    .child(self.render_narrow_tabs(cx))
                    .child(right_col),
            )
        } else {
            root.child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(self.theme.scaled(16.0))
                    .gap(self.theme.scaled(16.0))
                    .child(self.render_sidebar(cx))
                    .child(right_col),
            )
        }
    }
}
