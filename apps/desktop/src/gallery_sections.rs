//! Clean, spacious section views for the Skra Design Lab (`Flächen`, `Typografie`, `Farben`,
//! `Bewegung`). Strictly free of `cursor_pointer` on controls and free of middot/ASCII noise.

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AnimationExt as _, Context, Div, FontWeight, Hsla, InteractiveElement as _, ParentElement as _,
    SpringAnimation, StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::gallery::{GalleryFoundationView, LabSection};
use crate::theme::motion::spatial_expressive;
use crate::theme::squircle::{SquircleStyle, squircle_box};

const CHART_LABELS: [&str; 8] = [
    "Indigo", "Emerald", "Amber", "Rose", "Violett", "Cyan", "Magenta", "Schiefer",
];

impl GalleryFoundationView {
    /// Renders the currently selected Design Lab section.
    pub(crate) fn render_active_section(&self, cx: &mut Context<Self>) -> Div {
        match self.active_section {
            LabSection::Surfaces => self.section_surfaces(),
            LabSection::Typography => self.section_typography(),
            LabSection::Colors => self.section_colors(),
            LabSection::Motion => self.section_motion(cx),
        }
    }

    fn section_header(&self, title: &'static str, subtitle: &'static str) -> Div {
        let p = self.theme.palette;
        v_flex()
            .w_full()
            .gap(self.theme.scaled(6.0))
            .child(
                div()
                    .text_size(self.theme.scaled(24.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.on_surface)
                    .child(title),
            )
            .child(
                div()
                    .text_size(self.theme.scaled(15.0))
                    .text_color(p.on_surface_variant)
                    .child(subtitle),
            )
    }

    fn subheading(&self, title: &'static str) -> Div {
        div()
            .text_size(self.theme.scaled(16.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.theme.palette.on_surface)
            .child(title)
    }

    fn render_surface_hierarchy_card(&self) -> Div {
        let p = self.theme.palette;
        let primary_btn = squircle_box(SquircleStyle::filled(self.theme.scaled(11.0), p.primary))
            .px(self.theme.scaled(18.0))
            .py(self.theme.scaled(9.0))
            .text_size(self.theme.scaled(14.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.on_primary)
            .child("Neuer Eintrag");

        let neutral_btn_bg = if self.theme.is_dark {
            p.surface_container_highest
        } else {
            p.surface_container_low
        };
        let neutral_btn = self
            .nested_surface(11.0, neutral_btn_bg)
            .px(self.theme.scaled(18.0))
            .py(self.theme.scaled(9.0))
            .text_size(self.theme.scaled(14.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.on_surface)
            .child("Exportieren");

        let focus_panel = self
            .nested_surface(14.0, p.surface_container_high)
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
                                    .text_size(self.theme.scaled(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.on_surface)
                                    .child("Erhöhte Fokus-Fläche"),
                            )
                            .child(
                                div()
                                    .text_size(self.theme.scaled(13.5))
                                    .text_color(p.on_surface_variant)
                                    .child("Standard-Pfeilcursor auf allen Bedienelementen."),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(self.theme.scaled(10.0))
                            .child(neutral_btn)
                            .child(primary_btn),
                    ),
            );

        self.nested_surface(18.0, p.surface_container)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(16.0))
                    .child(
                        div()
                            .text_size(self.theme.scaled(14.0))
                            .text_color(p.on_surface_variant)
                            .child("Eingebettete Container-Ebene"),
                    )
                    .child(focus_panel),
            )
    }

    fn render_radius_card(&self, label: &'static str, radius: f32) -> Div {
        let p = self.theme.palette;
        self.nested_surface(radius, p.surface_container)
            .flex_1()
            .min_w(self.theme.scaled(150.0))
            .h(self.theme.scaled(104.0))
            .p(self.theme.scaled(16.0))
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .text_size(self.theme.scaled(15.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.on_surface)
                    .child(label),
            )
            .child(
                div()
                    .font_family(self.theme.mono_font_family.clone())
                    .text_size(self.theme.scaled(13.0))
                    .text_color(p.on_surface_variant)
                    .child(format!("{radius:.0} px")),
            )
    }

    fn section_surfaces(&self) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(28.0))
            .child(self.section_header(
                "Flächen und Squircles",
                "Ruhige Tiefe über echte Super-Ellipsen, eine subtile Lichtkante im Dunkelmodus \
                 und weiße schwebende Inseln im Hellmodus.",
            ))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Ebenen-Hierarchie"))
                    .child(self.render_surface_hierarchy_card()),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Super-Ellipsen-Radien"))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(self.theme.scaled(14.0))
                            .child(self.render_radius_card("Steuerelement", 10.0))
                            .child(self.render_radius_card("Karte", 16.0))
                            .child(self.render_radius_card("Insel", 22.0)),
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
                            .text_size(self.theme.scaled(13.0))
                            .text_color(p.on_surface_variant)
                            .child(format!("{name}  {size:.0} px")),
                    )
            };

        self.nested_surface(16.0, p.surface_container)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(16.0))
                    .child(sample_row(
                        "Titel",
                        24.0,
                        FontWeight::SEMIBOLD,
                        "Kunden und Rechnungen",
                    ))
                    .child(sample_row(
                        "Abschnitt",
                        18.0,
                        FontWeight::SEMIBOLD,
                        "Monatliche Auswertung",
                    ))
                    .child(sample_row(
                        "Fließtext",
                        15.0,
                        FontWeight::NORMAL,
                        "Alle Daten liegen lokal in deiner Datenbank ohne Cloud-Zwang.",
                    ))
                    .child(sample_row(
                        "Steuerung",
                        14.0,
                        FontWeight::MEDIUM,
                        "Filter anwenden und Ansicht speichern",
                    ))
                    .child(sample_row(
                        "Hinweis",
                        13.0,
                        FontWeight::NORMAL,
                        "Änderungen werden beim Bestätigen automatisch gesichert.",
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
                .py(self.theme.scaled(8.0))
                .child(
                    div()
                        .text_size(self.theme.scaled(14.5))
                        .text_color(if emphasized {
                            p.on_surface_variant
                        } else {
                            p.on_surface
                        })
                        .child(label),
                )
                .child(
                    div()
                        .font_family(self.theme.mono_font_family.clone())
                        .text_size(self.theme.scaled(14.5))
                        .font_weight(if emphasized {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(p.on_surface)
                        .child(value),
                )
        };

        self.nested_surface(16.0, p.surface_container)
            .w_full()
            .px(self.theme.scaled(22.0))
            .py(self.theme.scaled(14.0))
            .child(
                v_flex()
                    .w_full()
                    .child(ledger_row("Beratung Q4", "4.800,00 €", false))
                    .child(ledger_row("Wartungsvertrag", "1.234,56 €", false))
                    .child(ledger_row("Fahrtkosten", "98,40 €", false))
                    .child(ledger_row("Zwischensumme", "6.132,96 €", true)),
            )
    }

    fn section_typography(&self) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(28.0))
            .child(self.section_header(
                "Typografie",
                "Gebündeltes Inter für ruhige Desktop-Lesbarkeit und JetBrains Mono für bündige \
                 Zahlen, Beträge und Formeln.",
            ))
            .child(self.render_type_scale_card())
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Tabellarische Zahlen"))
                    .child(self.render_ledger_card()),
            )
    }

    fn section_colors(&self) -> Div {
        let p = self.theme.palette;

        let dot_badge = |label: &'static str, dot_color: Hsla| {
            self.nested_surface(10.0, p.surface_container)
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
                                .text_size(self.theme.scaled(14.0))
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
                    .min_w(self.theme.scaled(84.0))
                    .gap(self.theme.scaled(8.0))
                    .child(
                        squircle_box(SquircleStyle::filled(self.theme.scaled(12.0), color))
                            .w_full()
                            .h(self.theme.scaled(52.0)),
                    )
                    .child(
                        div()
                            .text_size(self.theme.scaled(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.on_surface_variant)
                            .child(name),
                    )
            });

        v_flex()
            .w_full()
            .gap(self.theme.scaled(28.0))
            .child(self.section_header(
                "Farben",
                "Ruhiges Neutral Inverted für die Oberfläche. Farbe gehört gezielt den Daten, \
                 Status-Indikatoren und Diagrammen.",
            ))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Neutrale Status-Badges"))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(self.theme.scaled(10.0))
                            .child(dot_badge("Bezahlt", p.success))
                            .child(dot_badge("In Prüfung", p.warning))
                            .child(dot_badge("Überfällig", p.error))
                            .child(dot_badge("Synchronisiert", p.tertiary)),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Diagramm-Palette"))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(self.theme.scaled(12.0))
                            .children(chart_swatches),
                    ),
            )
    }

    fn render_spring_slider(&self, cx: &mut Context<Self>) -> Div {
        let p = self.theme.palette;
        let slot_w = self.theme.scaled(116.0);
        let target_x =
            px(f32::from(slot_w) * f32::from(u16::try_from(self.spring_slot).unwrap_or(0)));

        self.nested_surface(14.0, p.surface_container)
            .w(self.theme.scaled(356.0))
            .h(self.theme.scaled(48.0))
            .p(self.theme.scaled(4.0))
            .child(
                div()
                    .relative()
                    .size_full()
                    .child(
                        squircle_box(SquircleStyle::filled(self.theme.scaled(10.0), p.primary))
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
                            [(0usize, "Links"), (1, "Mitte"), (2, "Rechts")]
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
                                        .text_size(self.theme.scaled(14.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(if active {
                                            p.on_primary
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
            )
    }

    fn render_spring_drawer(&self, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
        let p = self.theme.palette;
        let drawer_target_h = if self.drawer_expanded {
            self.theme.scaled(144.0)
        } else {
            self.theme.scaled(68.0)
        };

        self.nested_surface(14.0, p.surface_container)
            .w_full()
            .overflow_hidden()
            .px(self.theme.scaled(18.0))
            .py(self.theme.scaled(15.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(self.theme.scaled(15.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.on_surface)
                                    .child("Ausklappbarer Detailbereich"),
                            )
                            .child(self.seg_button(
                                "btn-gallery-motion-demo",
                                if self.drawer_expanded {
                                    "Zuklappen"
                                } else {
                                    "Aufklappen"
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
                            .text_size(self.theme.scaled(14.0))
                            .text_color(p.on_surface_variant)
                            .child(
                                "Bei reduzierter Bewegung springt der Bereich sofort auf das Ziel, \
                                 ohne Feder-Nachschwingen.",
                            ),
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
                .py(self.theme.scaled(6.0))
                .child(
                    div()
                        .text_size(self.theme.scaled(14.0))
                        .text_color(p.on_surface_variant)
                        .child(k),
                )
                .child(
                    div()
                        .font_family(self.theme.mono_font_family.clone())
                        .text_size(self.theme.scaled(14.0))
                        .text_color(p.on_surface)
                        .child(v),
                )
        };

        self.nested_surface(16.0, p.surface_container)
            .w_full()
            .px(self.theme.scaled(20.0))
            .py(self.theme.scaled(12.0))
            .child(
                v_flex()
                    .w_full()
                    .child(kv_row("Fenstermanager", wm_label.to_owned()))
                    .child(kv_row(
                        "Fensterrahmen",
                        self.theme.window_chrome.label().to_owned(),
                    ))
                    .child(kv_row(
                        "Basisschrift",
                        format!("{:.1} px", f32::from(self.theme.root_font_size())),
                    ))
                    .child(kv_row("Backdrop", self.theme.backdrop.label().to_owned())),
            )
    }

    fn section_motion(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(28.0))
            .child(self.section_header(
                "Bewegung",
                "Lebendige Feder-Physik für direkte Interaktionen und sofortiger Rückfall bei \
                 reduzierter Bewegung.",
            ))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Gleitender Auswahl-Indikator"))
                    .child(self.render_spring_slider(cx)),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(14.0))
                    .child(self.subheading("Flächen-Übergang"))
                    .child(self.render_spring_drawer(cx)),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Umgebung"))
                    .child(self.render_environment_card()),
            )
    }
}
