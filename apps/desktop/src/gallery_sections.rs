//! Clean, spacious section views for the Skra Design Lab (`Surfaces`, `Typography`, `Colors`,
//! `Motion`). Strictly English, concise labels without prose clutter, native default arrow cursor.

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnimationExt as _, Context, Div, FocusHandle, FontWeight, Hsla, InteractiveElement as _,
    ParentElement as _, SpringAnimation, StatefulInteractiveElement as _, Styled as _, Window, div,
    hsla, px,
};

use crate::gallery::{GalleryFoundationView, LabSection};
use crate::theme::motion::spatial_expressive;
use crate::theme::squircle::{SquircleStyle, squircle_box};
use crate::theme::tabular_nums;
use crate::ui::button::{
    ButtonProps, ButtonStatus, ButtonVariant, CloseButtonProps, CloseButtonSize,
    CloseButtonVariant, close_button, skra_button,
};
use crate::ui::{ControlSize, UiIcon};

const CHART_LABELS: [&str; 8] = [
    "Blue", "Indigo", "Emerald", "Amber", "Rose", "Violet", "Cyan", "Slate",
];

impl GalleryFoundationView {
    /// Renders the currently selected Design Lab section.
    pub(crate) fn render_active_section(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        match self.active_section {
            LabSection::Surfaces => self.section_surfaces(),
            LabSection::Typography => self.section_typography(),
            LabSection::Colors => self.section_colors(),
            LabSection::Motion => self.section_motion(cx),
            LabSection::Buttons => self.section_buttons(window, cx),
            LabSection::Controls => self.section_controls(window, cx),
            LabSection::Inputs => self.section_inputs(window, cx),
            LabSection::Menus => self.section_menus(window, cx),
            LabSection::Spinners => self.section_spinners(),
            LabSection::Feedback => self.section_feedback(window, cx),
        }
    }

    pub(crate) fn section_title(&self, title: &'static str) -> Div {
        div()
            .text_size(self.theme.scaled(26.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.theme.palette.on_surface)
            .child(title)
    }

    pub(crate) fn subheading(&self, title: &'static str) -> Div {
        div()
            .text_size(self.theme.scaled(18.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.theme.palette.on_surface)
            .child(title)
    }

    fn render_surface_hierarchy_card(&self) -> Div {
        let p = self.theme.palette;
        let primary_btn = squircle_box(SquircleStyle::filled(self.theme.scaled(14.0), p.primary))
            .px(self.theme.scaled(18.0))
            .py(self.theme.scaled(10.0))
            .text_size(self.theme.scaled(14.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.on_primary)
            .child("New Record");

        let secondary_fill = if self.theme.is_high_contrast {
            p.surface_container_high
        } else if self.theme.is_dark {
            hsla(0.0, 0.0, 1.0, 0.085)
        } else {
            hsla(0.0, 0.0, 0.0, 0.075)
        };
        let mut secondary_style = SquircleStyle::filled(self.theme.scaled(14.0), secondary_fill);
        if self.theme.is_high_contrast {
            secondary_style = secondary_style.with_border(p.outline, px(1.0));
        }
        let secondary_btn = squircle_box(secondary_style)
            .px(self.theme.scaled(18.0))
            .py(self.theme.scaled(10.0))
            .text_size(self.theme.scaled(14.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.on_surface)
            .child("Export");

        let embedded_group = self
            .level2_surface(16.0)
            .w_full()
            .p(self.theme.scaled(18.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(self.theme.scaled(14.0))
                    .child(
                        v_flex()
                            .gap(self.theme.scaled(3.0))
                            .child(
                                div()
                                    .text_size(self.theme.scaled(16.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.on_surface)
                                    .child("Embedded Group"),
                            )
                            .child(
                                div()
                                    .text_size(self.theme.scaled(14.0))
                                    .text_color(p.on_surface_variant)
                                    .child("Level 2"),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(self.theme.scaled(10.0))
                            .child(secondary_btn)
                            .child(primary_btn),
                    ),
            );

        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(16.0))
                    .child(
                        div()
                            .text_size(self.theme.scaled(15.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.on_surface_variant)
                            .child("Level 1 Card"),
                    )
                    .child(embedded_group),
            )
    }

    fn render_radius_card(&self, label: &'static str, radius: f32) -> Div {
        let p = self.theme.palette;
        self.level1_card(radius)
            .flex_1()
            .min_w(self.theme.scaled(160.0))
            .h(self.theme.scaled(108.0))
            .p(self.theme.scaled(18.0))
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .text_size(self.theme.scaled(16.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.on_surface)
                    .child(label),
            )
            .child(
                div()
                    .font_family(self.theme.mono_font_family.clone())
                    .text_size(self.theme.scaled(14.0))
                    .text_color(p.on_surface_variant)
                    .child(format!("{radius:.0} px")),
            )
    }

    fn section_surfaces(&self) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(28.0))
            .child(self.section_title("Surfaces"))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Layer Hierarchy"))
                    .child(self.render_surface_hierarchy_card()),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Super-Ellipse Radii"))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(self.theme.scaled(16.0))
                            .child(self.render_radius_card("Control", 14.0))
                            .child(self.render_radius_card("Card", 20.0))
                            .child(self.render_radius_card("Island", 24.0)),
                    ),
            )
    }

    fn render_type_scale_card(&self) -> Div {
        let p = self.theme.palette;
        let sample_row =
            |name: &'static str, size: f32, weight: FontWeight, sample: &'static str| {
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_baseline()
                    .justify_between()
                    .gap(self.theme.scaled(12.0))
                    .child(
                        div()
                            .text_size(self.theme.scaled(size))
                            .font_weight(weight)
                            .text_color(p.on_surface)
                            .child(sample),
                    )
                    .child(
                        div()
                            .font_family(self.theme.mono_font_family.clone())
                            .text_size(self.theme.scaled(13.5))
                            .text_color(p.on_surface_variant)
                            .child(format!("{name}  {size:.0} px")),
                    )
            };

        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(24.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(18.0))
                    .child(sample_row(
                        "Title",
                        26.0,
                        FontWeight::SEMIBOLD,
                        "Customers and Invoices",
                    ))
                    .child(sample_row(
                        "Heading",
                        18.0,
                        FontWeight::SEMIBOLD,
                        "Monthly Revenue Summary",
                    ))
                    .child(sample_row(
                        "Body",
                        16.0,
                        FontWeight::NORMAL,
                        "All records stay local on your machine in SQLite.",
                    ))
                    .child(sample_row(
                        "Control",
                        15.0,
                        FontWeight::MEDIUM,
                        "Apply Filter and Save View",
                    ))
                    .child(sample_row(
                        "Caption",
                        13.0,
                        FontWeight::NORMAL,
                        "Changes commit automatically on confirmation.",
                    )),
            )
    }

    fn render_ledger_card(&self) -> Div {
        let p = self.theme.palette;
        let ledger_row = |label: &'static str, value: &'static str, emphasized: bool| {
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .py(self.theme.scaled(9.0))
                .child(
                    div()
                        .text_size(self.theme.scaled(15.5))
                        .text_color(if emphasized {
                            p.on_surface_variant
                        } else {
                            p.on_surface
                        })
                        .child(label),
                )
                .child(
                    div()
                        .font_features(tabular_nums())
                        .text_size(self.theme.scaled(15.5))
                        .font_weight(if emphasized {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(p.on_surface)
                        .child(value),
                )
        };

        self.level1_card(20.0)
            .w_full()
            .px(self.theme.scaled(24.0))
            .py(self.theme.scaled(14.0))
            .child(
                v_flex()
                    .w_full()
                    .child(ledger_row("Consulting Q4", "4,800.00 EUR", false))
                    .child(ledger_row("Retainer", "1,234.56 EUR", false))
                    .child(ledger_row("Travel", "98.40 EUR", false))
                    .child(ledger_row("Subtotal", "6,132.96 EUR", true)),
            )
    }

    fn render_code_card(&self) -> Div {
        let p = self.theme.palette;
        let code_row = |label: &'static str, code: &'static str| {
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .py(self.theme.scaled(8.0))
                .child(
                    div()
                        .text_size(self.theme.scaled(15.0))
                        .text_color(p.on_surface_variant)
                        .child(label),
                )
                .child(
                    div()
                        .font_family(self.theme.mono_font_family.clone())
                        .text_size(self.theme.scaled(14.5))
                        .text_color(p.on_surface)
                        .child(code),
                )
        };

        self.level1_card(20.0)
            .w_full()
            .px(self.theme.scaled(24.0))
            .py(self.theme.scaled(14.0))
            .child(
                v_flex()
                    .w_full()
                    .child(code_row("Formula", "= sum(Amount) * 1.19"))
                    .child(code_row("Record ID", "rec_01J9X4K8M2P7")),
            )
    }

    fn section_typography(&self) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(28.0))
            .child(self.section_title("Typography"))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Scale"))
                    .child(self.render_type_scale_card()),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Tabular Numbers (Sans tnum)"))
                    .child(self.render_ledger_card()),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Formulas and IDs (Mono)"))
                    .child(self.render_code_card()),
            )
    }

    fn section_colors(&self) -> Div {
        let p = self.theme.palette;

        let dot_badge = |label: &'static str, dot_color: Hsla| {
            self.level2_surface(12.0)
                .px(self.theme.scaled(14.0))
                .py(self.theme.scaled(8.0))
                .child(
                    h_flex()
                        .items_center()
                        .gap(self.theme.scaled(9.0))
                        .child(
                            div()
                                .size(self.theme.scaled(9.0))
                                .rounded_full()
                                .bg(dot_color),
                        )
                        .child(
                            div()
                                .text_size(self.theme.scaled(14.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.on_surface)
                                .child(label),
                        ),
                )
        };

        let chart_swatches = p
            .chart_series
            .into_iter()
            .zip(CHART_LABELS)
            .map(|(color, name)| {
                v_flex()
                    .flex_1()
                    .min_w(self.theme.scaled(86.0))
                    .gap(self.theme.scaled(8.0))
                    .child(
                        squircle_box(SquircleStyle::filled(self.theme.scaled(14.0), color))
                            .w_full()
                            .h(self.theme.scaled(54.0)),
                    )
                    .child(
                        div()
                            .text_size(self.theme.scaled(14.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.on_surface_variant)
                            .child(name),
                    )
            });

        v_flex()
            .w_full()
            .gap(self.theme.scaled(28.0))
            .child(self.section_title("Colors"))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Status Badges"))
                    .child(
                        self.level1_card(20.0)
                            .w_full()
                            .p(self.theme.scaled(20.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .flex_wrap()
                                    .gap(self.theme.scaled(10.0))
                                    .child(dot_badge("Paid", p.success))
                                    .child(dot_badge("Pending", p.warning))
                                    .child(dot_badge("Overdue", p.error))
                                    .child(dot_badge("Synced", p.tertiary)),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Chart Palette"))
                    .child(
                        self.level1_card(20.0)
                            .w_full()
                            .p(self.theme.scaled(20.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .flex_wrap()
                                    .gap(self.theme.scaled(12.0))
                                    .children(chart_swatches),
                            ),
                    ),
            )
    }

    fn render_spring_slider(&self, cx: &mut Context<Self>) -> Div {
        let p = self.theme.palette;
        let slot_w = self.theme.scaled(120.0);
        let target_x =
            px(f32::from(slot_w) * f32::from(u16::try_from(self.spring_slot).unwrap_or(0)));

        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(20.0))
            .child(
                self.level2_surface(16.0)
                    .w(self.theme.scaled(368.0))
                    .h(self.theme.scaled(50.0))
                    .p(self.theme.scaled(4.0))
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .child(
                                squircle_box(self.soft_pill_style(12.5))
                                    .absolute()
                                    .top_0()
                                    .h_full()
                                    .w(slot_w)
                                    .with_spring(
                                        "lab-spring-pill",
                                        SpringAnimation::new(spatial_expressive())
                                            .to(target_x)
                                            .with_epsilon(0.15),
                                        gpui_kit::Styled::left,
                                    ),
                            )
                            .child(
                                h_flex().relative().size_full().children(
                                    [(0usize, "Left"), (1, "Center"), (2, "Right")]
                                        .into_iter()
                                        .map(|(idx, label)| {
                                            let active = self.spring_slot == idx;
                                            div()
                                                .id(("btn-spring-slot", idx))
                                                .w(slot_w)
                                                .h_full()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_size(self.theme.scaled(14.5))
                                                .font_weight(if active {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::MEDIUM
                                                })
                                                .text_color(if active {
                                                    p.on_surface
                                                } else {
                                                    p.on_surface_variant
                                                })
                                                .on_click(cx.listener(move |this, _, _w, cx| {
                                                    this.spring_slot = idx;
                                                    cx.notify();
                                                }))
                                                .child(label)
                                        }),
                                ),
                            ),
                    ),
            )
    }

    fn render_spring_drawer(&self, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
        let p = self.theme.palette;
        let header_h = self.theme.scaled(60.0);
        let drawer_target_h = if self.drawer_expanded {
            self.theme.scaled(124.0)
        } else {
            header_h
        };

        self.level1_card(20.0)
            .w_full()
            .child(
                v_flex()
                    .w_full()
                    .h_full()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .w_full()
                            .h(header_h)
                            .flex_shrink_0()
                            .px(self.theme.scaled(20.0))
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(self.theme.scaled(16.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.on_surface)
                                    .child("Detail Drawer"),
                            )
                            .child(self.seg_button(
                                "btn-gallery-motion-demo",
                                if self.drawer_expanded {
                                    "Collapse"
                                } else {
                                    "Expand"
                                },
                                self.drawer_expanded,
                                |this, _w, cx| {
                                    this.drawer_expanded = !this.drawer_expanded;
                                    cx.notify();
                                },
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .px(self.theme.scaled(20.0))
                            .pb(self.theme.scaled(18.0))
                            .text_size(self.theme.scaled(15.0))
                            .text_color(p.on_surface_variant)
                            .child("Expanded content area"),
                    ),
            )
            .with_spring(
                "lab-spring-drawer",
                SpringAnimation::new(spatial_expressive())
                    .to(drawer_target_h)
                    .with_epsilon(0.2),
                gpui_kit::Styled::h,
            )
    }

    fn render_environment_card(&self) -> Div {
        let p = self.theme.palette;
        let wm_label = self
            .os_signals
            .tiling_wm
            .map_or("Standard", |wm| wm.label());

        let kv_row = |k: &'static str, v: String| {
            h_flex()
                .w_full()
                .justify_between()
                .py(self.theme.scaled(7.0))
                .child(
                    div()
                        .text_size(self.theme.scaled(15.0))
                        .text_color(p.on_surface_variant)
                        .child(k),
                )
                .child(
                    div()
                        .font_family(self.theme.mono_font_family.clone())
                        .text_size(self.theme.scaled(14.5))
                        .text_color(p.on_surface)
                        .child(v),
                )
        };

        self.level1_card(20.0)
            .w_full()
            .px(self.theme.scaled(22.0))
            .py(self.theme.scaled(12.0))
            .child(
                v_flex()
                    .w_full()
                    .child(kv_row("Window Manager", wm_label.to_owned()))
                    .child(kv_row(
                        "Window Chrome",
                        self.theme.window_chrome.label().to_owned(),
                    ))
                    .child(kv_row(
                        "Root Font",
                        format!("{:.1} px", f32::from(self.theme.root_font_size())),
                    ))
                    .child(kv_row("Backdrop", self.theme.backdrop.label().to_owned())),
            )
    }

    fn section_motion(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(28.0))
            .child(self.section_title("Motion"))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Segmented Indicator"))
                    .child(self.render_spring_slider(cx)),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Expandable Panel"))
                    .child(self.render_spring_drawer(cx)),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Environment"))
                    .child(self.render_environment_card()),
            )
    }

    pub(crate) fn section_buttons(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(24.0))
            .child(self.section_title("Buttons"))
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Variants"))
                    .child(self.render_button_variants_card(window, cx)),
            )
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Sizes"))
                    .child(self.render_button_sizes_card(window, cx)),
            )
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Loading"))
                    .child(self.render_button_loading_card(window, cx)),
            )
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Close Buttons"))
                    .child(self.render_close_buttons_card(window, cx)),
            )
    }

    fn trigger_button_loading(
        entity: gpui_kit::WeakEntity<Self>,
        slot: usize,
        after_load: ButtonStatus,
    ) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
        use std::time::Duration;
        move |_, window, cx| {
            let Some(ent) = entity.upgrade() else {
                return;
            };
            let mut epoch = 0;
            ent.update(cx, |view, cx| {
                view.lab.btn_loading_next_epoch = view.lab.btn_loading_next_epoch.wrapping_add(1);
                epoch = view.lab.btn_loading_next_epoch;
                if let Some(ep) = view.lab.btn_loading_epochs.get_mut(slot) {
                    *ep = epoch;
                }
                if let Some(st) = view.lab.btn_loading_statuses.get_mut(slot) {
                    *st = ButtonStatus::Loading;
                }
                cx.notify();
            });
            let ent_done = entity.clone();
            let next_status = after_load.clone();
            window
                .spawn(cx, async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1500))
                        .await;
                    if next_status.is_success() {
                        let _ = cx.update(|_w, cx| {
                            if let Some(e) = ent_done.upgrade() {
                                e.update(cx, |view, cx| {
                                    if view.lab.btn_loading_epochs.get(slot) == Some(&epoch) {
                                        view.lab.btn_loading_statuses[slot] = next_status.clone();
                                        cx.notify();
                                    }
                                });
                            }
                        });
                        cx.background_executor()
                            .timer(Duration::from_millis(1350))
                            .await;
                    }
                    let _ = cx.update(|_w, cx| {
                        if let Some(e) = ent_done.upgrade() {
                            e.update(cx, |view, cx| {
                                if view.lab.btn_loading_epochs.get(slot) == Some(&epoch) {
                                    view.lab.btn_loading_statuses[slot] = ButtonStatus::Idle;
                                    cx.notify();
                                }
                            });
                        }
                    });
                })
                .detach();
        }
    }

    fn render_button_loading_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity().downgrade();
        let statuses = &self.lab.btn_loading_statuses;
        let states = &self.lab.btn_loading_states;
        let focuses = &self.lab.btn_loading_focuses;

        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap(self.theme.scaled(12.0))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-load-primary", "Save Changes")
                            .variant(ButtonVariant::Primary)
                            .status(statuses[0].clone())
                            .focus_handle(focuses[0].clone()),
                        &states[0],
                        window,
                        Self::trigger_button_loading(
                            entity.clone(),
                            0,
                            ButtonStatus::Success {
                                label: Some("Saved".into()),
                            },
                        ),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-load-secondary", "Sync Data")
                            .variant(ButtonVariant::Secondary)
                            .status(statuses[1].clone())
                            .focus_handle(focuses[1].clone()),
                        &states[1],
                        window,
                        Self::trigger_button_loading(entity.clone(), 1, ButtonStatus::Idle),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-load-ghost", "Refresh")
                            .variant(ButtonVariant::Ghost)
                            .status(statuses[2].clone())
                            .focus_handle(focuses[2].clone()),
                        &states[2],
                        window,
                        Self::trigger_button_loading(entity.clone(), 2, ButtonStatus::Idle),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::icon_only("lab-btn-load-icon", UiIcon::Download)
                            .variant(ButtonVariant::Secondary)
                            .status(statuses[3].clone())
                            .focus_handle(focuses[3].clone()),
                        &states[3],
                        window,
                        Self::trigger_button_loading(
                            entity,
                            3,
                            ButtonStatus::Success { label: None },
                        ),
                    )),
            )
    }

    fn render_button_variants_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity().downgrade();
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap(self.theme.scaled(10.0))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-primary", "Primary")
                            .variant(ButtonVariant::Primary)
                            .leading_icon(UiIcon::Plus)
                            .focus_handle(self.lab.btn_focuses[0].clone()),
                        &self.lab.btn_states[0],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-secondary", "Secondary")
                            .variant(ButtonVariant::Secondary)
                            .focus_handle(self.lab.btn_focuses[1].clone()),
                        &self.lab.btn_states[1],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-ghost", "Ghost")
                            .variant(ButtonVariant::Ghost)
                            .focus_handle(self.lab.btn_focuses[2].clone()),
                        &self.lab.btn_states[2],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-destructive", "Delete")
                            .variant(ButtonVariant::Destructive)
                            .focus_handle(self.lab.btn_focuses[3].clone()),
                        &self.lab.btn_states[3],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-disabled", "Disabled")
                            .variant(ButtonVariant::Secondary)
                            .disabled(true)
                            .focus_handle(self.lab.btn_focuses[4].clone()),
                        &self.lab.btn_states[4],
                        window,
                        Self::bump_clicks(entity),
                    )),
            )
    }

    fn render_button_sizes_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity().downgrade();
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap(self.theme.scaled(12.0))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-sm", "Small")
                            .variant(ButtonVariant::Primary)
                            .size(ControlSize::Sm)
                            .focus_handle(self.lab.btn_focuses[5].clone()),
                        &self.lab.btn_states[5],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-md", "Medium")
                            .variant(ButtonVariant::Primary)
                            .size(ControlSize::Md)
                            .focus_handle(self.lab.btn_focuses[6].clone()),
                        &self.lab.btn_states[6],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-lg", "Large")
                            .variant(ButtonVariant::Primary)
                            .size(ControlSize::Lg)
                            .focus_handle(self.lab.btn_focuses[7].clone()),
                        &self.lab.btn_states[7],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::icon_only("lab-btn-icon", UiIcon::Search)
                            .focus_handle(self.lab.btn_focuses[8].clone()),
                        &self.lab.btn_states[8],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(
                        div().w(self.theme.scaled(164.0)).child(skra_button(
                            &self.theme,
                            ButtonProps::labeled(
                                "lab-btn-truncated",
                                "Export Relational Workspace",
                            )
                            .variant(ButtonVariant::Secondary)
                            .leading_icon(UiIcon::Download)
                            .focus_handle(self.lab.btn_focuses[13].clone()),
                            &self.lab.btn_states[13],
                            window,
                            Self::bump_clicks(entity),
                        )),
                    ),
            )
    }

    fn render_close_buttons_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity().downgrade();
        let mk_close = |id, var, sz, fh: &FocusHandle| {
            CloseButtonProps::new(id, var, sz).focus_handle(fh.clone())
        };
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap(self.theme.scaled(18.0))
                    .child(close_button(
                        &self.theme,
                        mk_close(
                            "lab-close-ghost-sm",
                            CloseButtonVariant::Ghost,
                            CloseButtonSize::Sm,
                            &self.lab.btn_focuses[9],
                        ),
                        &self.lab.btn_states[9],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(close_button(
                        &self.theme,
                        mk_close(
                            "lab-close-ghost-md",
                            CloseButtonVariant::Ghost,
                            CloseButtonSize::Md,
                            &self.lab.btn_focuses[10],
                        ),
                        &self.lab.btn_states[10],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(close_button(
                        &self.theme,
                        mk_close(
                            "lab-close-soft-sm",
                            CloseButtonVariant::Soft,
                            CloseButtonSize::Sm,
                            &self.lab.btn_focuses[11],
                        ),
                        &self.lab.btn_states[11],
                        window,
                        Self::bump_clicks(entity.clone()),
                    ))
                    .child(close_button(
                        &self.theme,
                        mk_close(
                            "lab-close-soft-md",
                            CloseButtonVariant::Soft,
                            CloseButtonSize::Md,
                            &self.lab.btn_focuses[12],
                        ),
                        &self.lab.btn_states[12],
                        window,
                        Self::bump_clicks(entity),
                    ))
                    .child(
                        div()
                            .font_features(tabular_nums())
                            .text_size(self.theme.scaled(14.0))
                            .text_color(self.theme.palette.on_surface_variant)
                            .child(format!("Clicks: {}", self.lab.btn_clicks)),
                    ),
            )
    }
}
