//! Focused, calm Skra Design Lab (`skra-desktop-gallery`).
//!
//! Layout & design culture:
//! - 100% English UI, minimal labels, zero explanatory prose paragraphs, zero ASCII/middot noise.
//! - Native default arrow cursor on all desktop controls (zero `cursor_pointer`).
//! - Comfortable 16 px desktop body scale and smooth concentric `n = 4.0` super-ellipses
//!   (`14 px` controls, `20 px` cards, `24 px` islands).
//! - Clean Light vs. Dark depth model:
//!   - Light Mode: content rests directly on the neutral light canvas; white floating cards and
//!     sidebar carry a soft Tailwind `shadow-sm` drop shadow and zero borders; nested surfaces
//!     use flat translucent neutral fills with zero borders or shadows.
//!   - Dark Mode: only Level-1 islands/cards directly on the dark canvas carry a smooth-fading
//!     top-to-side Lichtkante; Level-2+ nested surfaces use flat translucent neutral fills with
//!     zero Lichtkante or borders.
//! - Segmented controls and sidebar items use calm soft-neutral active pills (keeping text
//!   polarity consistent so sliding spring animations never flash); Neutral Inverted (`primary`)
//!   is reserved for primary CTA buttons.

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
    /// Floating surfaces, depth hierarchy, and concentric super-ellipse radii.
    #[default]
    Surfaces,
    /// Inter UI scale & JetBrains Mono tabular numeric alignment.
    Typography,
    /// Neutral dot status badges and modern 8-color OKLCH chart palette.
    Colors,
    /// Live tactile spring physics demos & OS environment readout.
    Motion,
}

impl LabSection {
    /// Ordered navigation tabs shown in the Lab sidebar.
    pub const ALL: [Self; 4] = [Self::Surfaces, Self::Typography, Self::Colors, Self::Motion];

    /// English display label shown in the sidebar.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Surfaces => "Surfaces",
            Self::Typography => "Typography",
            Self::Colors => "Colors",
            Self::Motion => "Motion",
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

    /// Level-1 primary floating card inside the workspace frame.
    ///
    /// - Light Mode (Standard): pure white fill + soft GPU Gaussian `shadow-sm`, **no border**.
    /// - Dark Mode (Standard): stepped graphite fill + continuous gradient rim (`0.11 -> 0.045`).
    /// - High Contrast: explicit `1.5 px` WCAG AAA outline border.
    pub(crate) fn level1_card(&self, radius_px: f32) -> Div {
        let p = self.theme.palette;
        let base_fill = if self.theme.is_dark {
            p.surface_container
        } else {
            p.surface_container_low
        };
        let fill = match self.theme.backdrop {
            WindowBackdropPref::FullWindow if !self.theme.is_high_contrast => {
                base_fill.opacity(0.84)
            }
            _ => base_fill,
        };
        self.level1_surface_with_fill(radius_px, fill)
    }

    pub(crate) fn level1_surface_with_fill(&self, radius_px: f32, fill: Hsla) -> Div {
        let mut style = SquircleStyle::filled(self.theme.scaled(radius_px), fill);
        if self.theme.is_high_contrast {
            style = style.with_border(self.theme.palette.outline, px(1.5));
        } else if self.theme.is_dark {
            style =
                style.with_top_highlight(hsla(0.0, 0.0, 1.0, 0.105), hsla(0.0, 0.0, 1.0, 0.045));
        } else {
            style = style.with_shadow(hsla(0.0, 0.0, 0.0, 0.075));
        }
        squircle_box(style)
    }

    /// Linear/Arc-style inset workspace frame sitting inside the unified shell canvas.
    fn workspace_frame(&self) -> Div {
        let p = self.theme.palette;
        let base_fill = if self.theme.is_dark {
            p.surface_container_low
        } else {
            p.surface
        };
        let fill = match self.theme.backdrop {
            WindowBackdropPref::FullWindow if !self.theme.is_high_contrast => {
                base_fill.opacity(0.82)
            }
            _ => base_fill,
        };
        let mut style = SquircleStyle::filled(self.theme.scaled(20.0), fill);
        if self.theme.is_high_contrast {
            style = style.with_border(p.outline, px(1.5));
        } else if self.theme.is_dark {
            style =
                style.with_top_highlight(hsla(0.0, 0.0, 1.0, 0.095), hsla(0.0, 0.0, 1.0, 0.040));
        } else {
            style = style.with_shadow(hsla(0.0, 0.0, 0.0, 0.065));
        }
        squircle_box(style)
    }

    /// Level-2+ nested surface inside a Level-1 card.
    ///
    /// Uses flat translucent neutral tints so it adapts cleanly to any parent surface without
    /// borders, shadows, or stacked Lichtkanten (High Contrast adds a clean `1 px` outline).
    pub(crate) fn level2_surface(&self, radius_px: f32) -> Div {
        let p = self.theme.palette;
        let fill = if self.theme.is_high_contrast {
            p.surface_container
        } else if self.theme.is_dark {
            hsla(0.0, 0.0, 1.0, 0.048)
        } else {
            hsla(0.0, 0.0, 0.0, 0.042)
        };
        let mut style = SquircleStyle::filled(self.theme.scaled(radius_px), fill);
        if self.theme.is_high_contrast {
            style = style.with_border(p.outline, px(1.0));
        }
        squircle_box(style)
    }

    /// Calm soft-neutral active pill style for segmented controls and toggles (zero inverted glare).
    pub(crate) fn soft_pill_style(&self, radius_px: f32) -> SquircleStyle {
        let p = self.theme.palette;
        let radius = self.theme.scaled(radius_px);
        if self.theme.is_high_contrast {
            SquircleStyle::filled(radius, p.surface_container_highest)
                .with_border(p.outline, px(1.25))
        } else if self.theme.is_dark {
            SquircleStyle::filled(radius, hsla(0.0, 0.0, 1.0, 0.12))
        } else {
            SquircleStyle::filled(radius, p.surface_bright).with_shadow(hsla(0.0, 0.0, 0.0, 0.05))
        }
    }

    /// Segmented control option (native default arrow cursor, calm neutral active pill).
    pub(crate) fn seg_button(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme.palette;
        let style = if active {
            self.soft_pill_style(11.0)
        } else {
            SquircleStyle::filled(self.theme.scaled(11.0), hsla(0.0, 0.0, 0.0, 0.0))
        };
        let fg = if active {
            p.on_surface
        } else {
            p.on_surface_variant
        };

        squircle_box(style)
            .id(id)
            .px(self.theme.scaled(12.0))
            .py(self.theme.scaled(6.0))
            .text_color(fg)
            .text_size(self.theme.scaled(14.0))
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .child(label)
    }

    fn seg_track(&self) -> Div {
        self.level2_surface(14.0)
            .flex()
            .flex_row()
            .items_center()
            .p(self.theme.scaled(3.5))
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
                    .text_size(self.theme.scaled(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.on_surface_variant)
                    .child("Skra Design Lab"),
            )
            .child(
                self.level2_surface(10.0)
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

    fn shell_canvas_bg(&self) -> Hsla {
        let p = self.theme.palette;
        let base = if self.theme.is_dark {
            p.surface
        } else {
            p.surface_container_high
        };
        match self.theme.backdrop {
            WindowBackdropPref::Sidebar | WindowBackdropPref::FullWindow
                if !self.theme.is_high_contrast =>
            {
                base.opacity(if self.theme.is_dark { 0.62 } else { 0.72 })
            }
            _ => base,
        }
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        let nav_items = LabSection::ALL.into_iter().map(|section| {
            let active = self.active_section == section;
            let fill = if active {
                if self.theme.is_high_contrast {
                    p.surface_container_highest
                } else if self.theme.is_dark {
                    hsla(0.0, 0.0, 1.0, 0.085)
                } else {
                    hsla(0.0, 0.0, 0.0, 0.060)
                }
            } else {
                hsla(0.0, 0.0, 0.0, 0.0)
            };
            let fg = if active {
                p.on_surface
            } else {
                p.on_surface_variant
            };
            let mut style = SquircleStyle::filled(self.theme.scaled(12.0), fill);
            if active && self.theme.is_high_contrast {
                style = style.with_border(p.outline, px(1.0));
            }

            squircle_box(style)
                .id(section.id())
                .w_full()
                .px(self.theme.scaled(14.0))
                .py(self.theme.scaled(10.0))
                .text_size(self.theme.scaled(15.0))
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

        // Unified shell sidebar: shares the exact calm window shell ground (zero hard color
        // slab, zero floating rounded card, zero vertical divider line).
        div()
            .w(self.theme.scaled(220.0))
            .flex_shrink_0()
            .h_full()
            .px(self.theme.scaled(14.0))
            .py(self.theme.scaled(20.0))
            .child(
                v_flex()
                    .w_full()
                    .h_full()
                    .gap(self.theme.scaled(20.0))
                    .child(
                        v_flex()
                            .px(self.theme.scaled(10.0))
                            .gap(self.theme.scaled(2.0))
                            .child(
                                div()
                                    .text_size(self.theme.scaled(18.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.on_surface)
                                    .child("Skra"),
                            )
                            .child(
                                div()
                                    .text_size(self.theme.scaled(13.5))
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
                    .text_size(self.theme.scaled(13.5))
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
                "Light",
                !self.theme.is_dark,
                |this, w, cx| this.set_appearance(AppearancePref::Light, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-dark",
                "Dark",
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
                "High",
                self.theme.is_high_contrast,
                |this, w, cx| this.set_contrast(ContrastPref::High, w, cx),
                cx,
            ))
    }

    fn render_scale_track(&self, cx: &mut Context<Self>) -> Div {
        self.seg_track()
            .child(self.seg_button(
                "btn-gallery-scale-85",
                "85%",
                self.prefs.ui_scale == UiScale::Pct85,
                |this, w, cx| this.set_scale(UiScale::Pct85, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-scale-100",
                "100%",
                matches!(self.prefs.ui_scale, UiScale::System | UiScale::Pct100),
                |this, w, cx| this.set_scale(UiScale::Pct100, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-scale-110",
                "110%",
                self.prefs.ui_scale == UiScale::Pct110,
                |this, w, cx| this.set_scale(UiScale::Pct110, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-scale-125",
                "125%",
                self.prefs.ui_scale == UiScale::Pct125,
                |this, w, cx| this.set_scale(UiScale::Pct125, w, cx),
                cx,
            ))
    }

    fn render_motion_track(&self, cx: &mut Context<Self>) -> Div {
        self.seg_track()
            .child(self.seg_button(
                "btn-gallery-motion-full",
                "Full",
                !self.theme.reduced_motion,
                |this, w, cx| this.set_motion(MotionPref::Full, w, cx),
                cx,
            ))
            .child(self.seg_button(
                "btn-gallery-motion-reduced",
                "Reduced",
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
                "Window",
                self.theme.backdrop == WindowBackdropPref::FullWindow,
                |this, w, cx| this.set_backdrop(WindowBackdropPref::FullWindow, w, cx),
                cx,
            ))
    }

    fn render_global_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = div()
            .w_full()
            .px(self.theme.scaled(28.0))
            .py(self.theme.scaled(14.0));
        if self.theme.is_high_contrast {
            bar = bar.border_b_1().border_color(self.theme.palette.outline);
        }
        bar.child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_x(self.theme.scaled(20.0))
                .gap_y(self.theme.scaled(10.0))
                .child(self.control_block("Mode", self.render_mode_track(cx)))
                .child(self.control_block("Contrast", self.render_contrast_track(cx)))
                .child(self.control_block("Scale", self.render_scale_track(cx)))
                .child(self.control_block("Motion", self.render_motion_track(cx)))
                .child(self.control_block("Backdrop", self.render_backdrop_track(cx))),
        )
    }
}

impl Render for GalleryFoundationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        let is_narrow = f32::from(window.viewport_size().width) < breakpoints::EXPANDED_MIN;
        let show_csd_bar = self.theme.window_chrome == ResolvedWindowChrome::Integrated;

        let main_scroll = div()
            .id("gallery-main-scroll")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .px(self.theme.scaled(28.0))
            .py(self.theme.scaled(10.0))
            .child(
                v_flex()
                    .w_full()
                    .max_w(self.theme.scaled(840.0))
                    .gap(self.theme.scaled(28.0))
                    .pb(self.theme.scaled(28.0))
                    .child(self.render_active_section(cx)),
            );

        let workspace = self.workspace_frame().flex_1().min_w_0().h_full().child(
            v_flex()
                .size_full()
                .child(self.render_global_controls(cx))
                .child(main_scroll),
        );

        let mut root = v_flex()
            .id("gallery-root")
            .size_full()
            .bg(self.shell_canvas_bg())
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
                    .p(self.theme.scaled(10.0))
                    .gap(self.theme.scaled(10.0))
                    .child(self.render_narrow_tabs(cx))
                    .child(workspace),
            )
        } else {
            root.child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_sidebar(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .pt(self.theme.scaled(if show_csd_bar { 2.0 } else { 10.0 }))
                            .pr(self.theme.scaled(10.0))
                            .pb(self.theme.scaled(10.0))
                            .child(workspace),
                    ),
            )
        }
    }
}
