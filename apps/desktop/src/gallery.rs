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
use std::rc::Rc;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    Context, Div, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    WindowControlArea, div, hsla, px,
};

use crate::gallery_components::LabComponentsState;
use crate::prefs::os::{OsSignals, PortalSignals, ResolvedWindowChrome};
use crate::prefs::{
    AppPreferences, AppearancePref, ContrastPref, MotionPref, UiScale, WindowBackdropPref,
};
use crate::theme::SkraTheme;
use crate::theme::palette::generated::breakpoints;
use crate::theme::squircle::{ShadowElevation, SquircleStyle, squircle_box};
use crate::ui::segmented::{SegmentedItem, SegmentedProps, SegmentedSize, segmented_control};
use crate::ui::toast::{ToastSeverity, ToastSpec};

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
    /// Button variants, sizes, icons, disabled states, and `CloseButton` controls.
    Buttons,
    /// Tri-state borderless `Checkbox` backed by Skra's canonical `Checkmark`.
    Checkbox,
    /// `SegmentedControl`, stretched Switch, and Slider.
    Controls,
    /// Recessed `TextInput` with native IME, clear button, and validate-on-commit pulse.
    Inputs,
    /// `DropdownMenu`, Select, Flyout Submenu, and Morph Submenu.
    Menus,
    /// Standalone GPU `Spinner` variants (`Comet`, `Orbit`).
    Spinners,
    /// Standalone GPU `Checkmark` primitive.
    Checkmark,
    /// Warm-group Tooltips and calm bottom-right Toast queue.
    Feedback,
}

impl LabSection {
    /// Foundation navigation tabs.
    pub const FOUNDATIONS: [Self; 4] =
        [Self::Surfaces, Self::Typography, Self::Colors, Self::Motion];

    /// Interactive component workbench tabs.
    pub const COMPONENTS: [Self; 8] = [
        Self::Buttons,
        Self::Checkbox,
        Self::Controls,
        Self::Inputs,
        Self::Menus,
        Self::Spinners,
        Self::Checkmark,
        Self::Feedback,
    ];

    /// Ordered navigation tabs shown in the Lab sidebar / narrow header.
    pub const ALL: [Self; 12] = [
        Self::Surfaces,
        Self::Typography,
        Self::Colors,
        Self::Motion,
        Self::Buttons,
        Self::Checkbox,
        Self::Controls,
        Self::Inputs,
        Self::Menus,
        Self::Spinners,
        Self::Checkmark,
        Self::Feedback,
    ];

    /// English display label shown in the sidebar.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Surfaces => "Surfaces",
            Self::Typography => "Typography",
            Self::Colors => "Colors",
            Self::Motion => "Motion",
            Self::Buttons => "Buttons",
            Self::Checkbox => "Checkbox",
            Self::Controls => "Controls",
            Self::Inputs => "Inputs",
            Self::Menus => "Menus",
            Self::Spinners => "Spinners",
            Self::Checkmark => "Checkmark",
            Self::Feedback => "Feedback",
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
            Self::Buttons => "nav-lab-buttons",
            Self::Checkbox => "nav-lab-checkbox",
            Self::Controls => "nav-lab-controls",
            Self::Inputs => "nav-lab-inputs",
            Self::Menus => "nav-lab-menus",
            Self::Spinners => "nav-lab-spinners",
            Self::Checkmark => "nav-lab-checkmark",
            Self::Feedback => "nav-lab-feedback",
        }
    }
}

/// Focused M5.1 / M5.1b Design Lab view.
pub struct GalleryFoundationView {
    pub(crate) prefs: AppPreferences,
    pub(crate) os_signals: OsSignals,
    fonts_dir: Option<PathBuf>,
    pub(crate) theme: SkraTheme,
    pub(crate) active_section: LabSection,
    pub(crate) spring_slot: usize,
    pub(crate) drawer_expanded: bool,
    pub(crate) lab: LabComponentsState,
    _subscriptions: Vec<Subscription>,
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
        let lab = LabComponentsState::new(window, cx);

        let weak_sel = cx.entity().downgrade();
        let toast_for_sel = lab.toast_host.clone();
        lab.select_view.update(cx, |ctrl, _| {
            ctrl.set_on_select(Rc::new(move |id, window, cx| {
                let _ = weak_sel.update(cx, |this, cx| {
                    this.lab.last_menu_action = SharedString::from(format!("select:{id}"));
                    cx.notify();
                });
                toast_for_sel.update(cx, |h, cx| {
                    h.push(
                        ToastSpec {
                            title: format!("View switched to {id}").into(),
                            description: None,
                            severity: ToastSeverity::Info,
                            dedupe_key: Some("view-switch".into()),
                            action: None,
                        },
                        window,
                        cx,
                    );
                });
            }));
        });

        let weak_dd = cx.entity().downgrade();
        let toast_for_dd = lab.toast_host.clone();
        lab.dropdown_actions.update(cx, |ctrl, _| {
            ctrl.set_on_select(Rc::new(move |id, window, cx| {
                let _ = weak_dd.update(cx, |this, cx| {
                    this.lab.last_menu_action = SharedString::from(format!("action:{id}"));
                    cx.notify();
                });
                let sev = if id.as_ref() == "delete" {
                    ToastSeverity::Warning
                } else {
                    ToastSeverity::Success
                };
                toast_for_dd.update(cx, |h, cx| {
                    h.push(
                        ToastSpec {
                            title: format!("Executed {id}").into(),
                            description: None,
                            severity: sev,
                            dedupe_key: None,
                            action: None,
                        },
                        window,
                        cx,
                    );
                });
            }));
        });

        let mut subs = vec![
            cx.observe_window_appearance(window, |this, window, cx| {
                this.recompute_theme(window, cx);
            }),
            cx.observe(&lab.toast_host, |_, _, cx| cx.notify()),
            cx.observe(&lab.select_view, |_, _, cx| cx.notify()),
            cx.observe(&lab.dropdown_actions, |_, _, cx| cx.notify()),
        ];
        for tt in &lab.tooltips {
            subs.push(cx.observe(tt, |_, _, cx| cx.notify()));
        }

        Self {
            prefs,
            os_signals,
            fonts_dir,
            theme,
            active_section: LabSection::Surfaces,
            spring_slot: 0,
            drawer_expanded: false,
            lab,
            _subscriptions: subs,
        }
    }

    /// Opens the demo dropdown menu (optionally drilling into the Morph submenu) for
    /// deterministic headless preview captures and tests.
    pub fn prepare_menu_preview(
        &mut self,
        morph_into_folder: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_section = LabSection::Menus;
        self.lab.dropdown_actions.update(cx, |ctrl, cx| {
            ctrl.open_latched(window, cx);
            if morph_into_folder {
                let _ = ctrl.push_morph(3, cx);
            }
        });
        cx.notify();
    }

    /// Shows a visible tooltip and sample toasts for deterministic headless preview captures.
    pub fn prepare_feedback_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_section = LabSection::Feedback;
        self.lab.tooltips[0].update(cx, |tt, cx| tt.force_visible(true, cx));
        self.lab.toast_host.update(cx, |host, cx| {
            host.push(
                ToastSpec {
                    title: "Changes saved".into(),
                    description: Some("3 records updated locally.".into()),
                    severity: ToastSeverity::Success,
                    dedupe_key: None,
                    action: None,
                },
                window,
                cx,
            );
            host.push(
                ToastSpec {
                    title: "Record moved to trash".into(),
                    description: Some("Invoice #2026-042".into()),
                    severity: ToastSeverity::Neutral,
                    dedupe_key: None,
                    action: Some(crate::ui::toast::ToastAction {
                        label: "Undo".into(),
                        on_trigger: Rc::new(|_, _| {}),
                    }),
                },
                window,
                cx,
            );
        });
        cx.notify();
    }

    /// Triggers the validate-on-commit error state on the Inputs tab for preview verification.
    pub fn prepare_inputs_error_preview(&mut self, cx: &mut Context<Self>) {
        self.active_section = LabSection::Inputs;
        self.lab.email_error = Some("Enter a valid email address.".into());
        self.lab.input_ui[2].trigger_error_pulse();
        cx.notify();
    }

    /// Sets a Loading-demo button slot status directly for deterministic headless motion captures.
    pub fn set_button_loading_status(
        &mut self,
        slot: usize,
        status: crate::ui::button::ButtonStatus,
        cx: &mut Context<Self>,
    ) {
        self.active_section = LabSection::Buttons;
        if let Some(st) = self.lab.btn_loading_statuses.get_mut(slot) {
            *st = status;
            cx.notify();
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
            SquircleStyle::filled(radius, p.surface_bright)
                .with_elevation_shadow(ShadowElevation::Micro, hsla(0.0, 0.0, 0.0, 0.12))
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

    fn render_sidebar_nav_item(
        &self,
        section: LabSection,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.theme.palette;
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
        let mut style = SquircleStyle::filled(self.theme.scaled(11.0), fill);
        if active && self.theme.is_high_contrast {
            style = style.with_border(p.outline, px(1.0));
        }

        squircle_box(style)
            .id(section.id())
            .w_full()
            .px(self.theme.scaled(12.0))
            .py(self.theme.scaled(8.0))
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
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.theme.palette;
        let group_label = |title: &'static str| {
            div()
                .px(self.theme.scaled(12.0))
                .pb(self.theme.scaled(4.0))
                .text_size(self.theme.scaled(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.on_surface_variant)
                .child(title)
        };

        let mut foundations = v_flex()
            .w_full()
            .gap(self.theme.scaled(2.0))
            .child(group_label("Foundations"));
        for sec in LabSection::FOUNDATIONS {
            foundations = foundations.child(self.render_sidebar_nav_item(sec, cx));
        }
        let mut components = v_flex()
            .w_full()
            .gap(self.theme.scaled(2.0))
            .child(group_label("Components"));
        for sec in LabSection::COMPONENTS {
            components = components.child(self.render_sidebar_nav_item(sec, cx));
        }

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
                    .gap(self.theme.scaled(18.0))
                    .child(
                        v_flex()
                            .px(self.theme.scaled(12.0))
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
                                    .text_size(self.theme.scaled(13.0))
                                    .text_color(p.on_surface_variant)
                                    .child("Design Lab"),
                            ),
                    )
                    .child(foundations)
                    .child(components),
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

    fn control_block(&self, title: &'static str, control: impl IntoElement) -> Div {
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
            .child(control)
    }

    fn render_mode_track(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = [
            SegmentedItem::new("btn-gallery-light", "Light"),
            SegmentedItem::new("btn-gallery-dark", "Dark"),
        ];
        let weak = cx.entity().downgrade();
        segmented_control(
            &self.theme,
            SegmentedProps {
                id_prefix: "top-mode",
                size: SegmentedSize::Sm,
                items: &items,
                selected: usize::from(self.theme.is_dark),
                focus_handle: None,
            },
            &self.lab.mode_seg,
            window,
            move |idx, window, cx| {
                let pref = if idx == 0 {
                    AppearancePref::Light
                } else {
                    AppearancePref::Dark
                };
                let _ = weak.update(cx, |this, cx| this.set_appearance(pref, window, cx));
            },
        )
    }

    fn render_contrast_track(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = [
            SegmentedItem::new("btn-gallery-contrast-std", "Standard"),
            SegmentedItem::new("btn-gallery-contrast-hc", "High"),
        ];
        let weak = cx.entity().downgrade();
        segmented_control(
            &self.theme,
            SegmentedProps {
                id_prefix: "top-contrast",
                size: SegmentedSize::Sm,
                items: &items,
                selected: usize::from(self.theme.is_high_contrast),
                focus_handle: None,
            },
            &self.lab.contrast_seg,
            window,
            move |idx, window, cx| {
                let pref = if idx == 0 {
                    ContrastPref::Standard
                } else {
                    ContrastPref::High
                };
                let _ = weak.update(cx, |this, cx| this.set_contrast(pref, window, cx));
            },
        )
    }

    fn render_scale_track(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = [
            SegmentedItem::new("btn-gallery-scale-85", "85%"),
            SegmentedItem::new("btn-gallery-scale-100", "100%"),
            SegmentedItem::new("btn-gallery-scale-110", "110%"),
            SegmentedItem::new("btn-gallery-scale-125", "125%"),
        ];
        let sel = match self.prefs.ui_scale {
            UiScale::Pct85 => 0,
            UiScale::Pct110 => 2,
            UiScale::Pct125 => 3,
            UiScale::System | UiScale::Pct90 | UiScale::Pct100 => 1,
        };
        let weak = cx.entity().downgrade();
        segmented_control(
            &self.theme,
            SegmentedProps {
                id_prefix: "top-scale",
                size: SegmentedSize::Sm,
                items: &items,
                selected: sel,
                focus_handle: None,
            },
            &self.lab.scale_seg,
            window,
            move |idx, window, cx| {
                let pref = match idx {
                    0 => UiScale::Pct85,
                    2 => UiScale::Pct110,
                    3 => UiScale::Pct125,
                    _ => UiScale::Pct100,
                };
                let _ = weak.update(cx, |this, cx| this.set_scale(pref, window, cx));
            },
        )
    }

    fn render_motion_track(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = [
            SegmentedItem::new("btn-gallery-motion-full", "Full"),
            SegmentedItem::new("btn-gallery-motion-reduced", "Reduced"),
        ];
        let weak = cx.entity().downgrade();
        segmented_control(
            &self.theme,
            SegmentedProps {
                id_prefix: "top-motion",
                size: SegmentedSize::Sm,
                items: &items,
                selected: usize::from(self.theme.reduced_motion),
                focus_handle: None,
            },
            &self.lab.motion_seg,
            window,
            move |idx, window, cx| {
                let pref = if idx == 0 {
                    MotionPref::Full
                } else {
                    MotionPref::Reduced
                };
                let _ = weak.update(cx, |this, cx| this.set_motion(pref, window, cx));
            },
        )
    }

    fn render_backdrop_track(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = [
            SegmentedItem::new("btn-gallery-backdrop-solid", "Solid"),
            SegmentedItem::new("btn-gallery-backdrop-sidebar", "Sidebar"),
            SegmentedItem::new("btn-gallery-backdrop-full", "Window"),
        ];
        let sel = match self.theme.backdrop {
            WindowBackdropPref::Solid => 0,
            WindowBackdropPref::Sidebar => 1,
            WindowBackdropPref::FullWindow => 2,
        };
        let weak = cx.entity().downgrade();
        segmented_control(
            &self.theme,
            SegmentedProps {
                id_prefix: "top-backdrop",
                size: SegmentedSize::Sm,
                items: &items,
                selected: sel,
                focus_handle: None,
            },
            &self.lab.backdrop_seg,
            window,
            move |idx, window, cx| {
                let pref = match idx {
                    1 => WindowBackdropPref::Sidebar,
                    2 => WindowBackdropPref::FullWindow,
                    _ => WindowBackdropPref::Solid,
                };
                let _ = weak.update(cx, |this, cx| this.set_backdrop(pref, window, cx));
            },
        )
    }

    fn render_global_controls(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                .child(self.control_block("Mode", self.render_mode_track(window, cx)))
                .child(self.control_block("Contrast", self.render_contrast_track(window, cx)))
                .child(self.control_block("Scale", self.render_scale_track(window, cx)))
                .child(self.control_block("Motion", self.render_motion_track(window, cx)))
                .child(self.control_block("Backdrop", self.render_backdrop_track(window, cx))),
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
                    .child(self.render_active_section(window, cx)),
            );

        let workspace = self.workspace_frame().flex_1().min_w_0().h_full().child(
            v_flex()
                .size_full()
                .child(self.render_global_controls(window, cx))
                .child(main_scroll),
        );

        let theme_copy = self.theme.clone();
        let toast_overlay = self
            .lab
            .toast_host
            .update(cx, |host, cx| host.render_overlay(&theme_copy, window, cx));

        let mut root = v_flex()
            .id("gallery-root")
            .size_full()
            .bg(self.shell_canvas_bg())
            .font_family(self.theme.ui_font_family.clone())
            .text_color(p.on_surface)
            .child(crate::ui::focus_modality_tracker());

        if show_csd_bar {
            root = root.child(self.render_csd_drag_bar(cx));
        }

        let body = if is_narrow {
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
        };

        if let Some(overlay) = toast_overlay {
            body.child(overlay)
        } else {
            body
        }
    }
}
