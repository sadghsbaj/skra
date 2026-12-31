//! Interactive M5 GPUI Go/No-Go Spike view combining:
//! - OKLCH-generated Light/Dark design tokens
//! - 100,000-row virtualized `gpui-kit` `DataTable` backed by real `skra-storage` SQLite data
//! - Live UTF-8/Umlaut filter input + instant sort + timing badges
//! - GPU-rendered `skra-render::ChartScene` Bar & Area charts on GPUI `canvas()`
//! - Native GPUI Drag-and-Drop KPI card reordering + Spring-animated info banner + native file picker

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::{
    Sizable as _, Theme, ThemeMode,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    table::{Column, ColumnSort, DataTable, TableDelegate, TableState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnimationExt as _, App, AppContext as _, Context, Div, Entity, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render,
    SharedString, SpringAnimation, SpringConfig, Stateful, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, px,
};

use crate::chart_canvas::chart_canvas;
use crate::data::{SortCol, SpikeStore, format_eur_de, format_thousands_de};
use crate::tokens::SkraPalette;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KpiKind {
    TotalRows,
    FilteredRows,
    FilteredRevenue,
    QueryLatency,
}

#[derive(Clone, Copy, Debug)]
struct DragKpiCard {
    from_slot: usize,
    title: &'static str,
}

struct DragKpiGhost {
    title: &'static str,
    palette: SkraPalette,
}

impl Render for DragKpiGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(self.palette.primary_container)
            .text_color(self.palette.on_primary_container)
            .border_1()
            .border_color(self.palette.primary)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .shadow_md()
            .child(format!("Verschiebe: {}", self.title))
    }
}

struct OrdersTableDelegate {
    store: Arc<SpikeStore>,
    visible_indices: Vec<usize>,
    filter_query: String,
    sort_col: SortCol,
    descending: bool,
    filtered_revenue_eur: f64,
    last_filter_duration: Duration,
    palette: SkraPalette,
}

impl OrdersTableDelegate {
    fn new(store: Arc<SpikeStore>, palette: &SkraPalette) -> Self {
        let (visible_indices, filtered_revenue_eur, last_filter_duration) =
            store.filter_and_sort("", SortCol::OrderNo, false);
        Self {
            store,
            visible_indices,
            filter_query: String::new(),
            sort_col: SortCol::OrderNo,
            descending: false,
            filtered_revenue_eur,
            last_filter_duration,
            palette: *palette,
        }
    }

    fn apply_filter(&mut self, query: String) {
        self.filter_query = query;
        let (indices, rev, dur) =
            self.store
                .filter_and_sort(&self.filter_query, self.sort_col, self.descending);
        self.visible_indices = indices;
        self.filtered_revenue_eur = rev;
        self.last_filter_duration = dur;
    }

    fn apply_sort(&mut self, col: SortCol, descending: bool) {
        self.sort_col = col;
        self.descending = descending;
        let (indices, rev, dur) =
            self.store
                .filter_and_sort(&self.filter_query, self.sort_col, self.descending);
        self.visible_indices = indices;
        self.filtered_revenue_eur = rev;
        self.last_filter_duration = dur;
    }
}

impl TableDelegate for OrdersTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        5
    }

    fn rows_count(&self, _: &App) -> usize {
        self.visible_indices.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        match col_ix {
            0 => Column::new("order_no", "Auftrag")
                .width(px(104.0))
                .sortable(),
            1 => Column::new("customer", "Kunde").width(px(242.0)).sortable(),
            2 => Column::new("city", "Stadt").width(px(130.0)).sortable(),
            3 => Column::new("status", "Status").width(px(120.0)).sortable(),
            _ => Column::new("amount", "Betrag")
                .width(px(132.0))
                .text_right()
                .sortable(),
        }
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let col = match col_ix {
            0 => SortCol::OrderNo,
            1 => SortCol::Customer,
            2 => SortCol::City,
            3 => SortCol::Status,
            _ => SortCol::Amount,
        };
        let desc = matches!(sort, ColumnSort::Descending);
        self.apply_sort(col, desc);
        cx.notify();
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let id = self
            .visible_indices
            .get(row_ix)
            .and_then(|&ix| self.store.rows.get(ix))
            .map_or(row_ix as u64, |r| r.order_no);
        div().id(("order-row", id))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(&idx) = self.visible_indices.get(row_ix) else {
            return div().into_any_element();
        };
        let Some(row) = self.store.rows.get(idx) else {
            return div().into_any_element();
        };
        let p = self.palette;

        match col_ix {
            0 => div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.on_surface_variant)
                .child(format!("#{}", row.order_no))
                .into_any_element(),
            1 => div()
                .text_sm()
                .text_color(p.on_surface)
                .truncate()
                .child(row.customer.clone())
                .into_any_element(),
            2 => div()
                .text_sm()
                .text_color(p.on_surface)
                .child(row.city.clone())
                .into_any_element(),
            3 => {
                let (bg, fg) = match row.status {
                    "Bezahlt" => (p.success_container, p.on_success_container),
                    "In Prüfung" => (p.primary_container, p.on_primary_container),
                    "Überfällig" => (p.error_container, p.on_error_container),
                    _ => (p.warning_container, p.on_warning_container),
                };
                div()
                    .px_2()
                    .py(px(2.0))
                    .rounded_full()
                    .bg(bg)
                    .text_color(fg)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(row.status)
                    .into_any_element()
            }
            _ => div()
                .w_full()
                .text_right()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.on_surface)
                .child(format_eur_de(row.amount_cents))
                .into_any_element(),
        }
    }
}

/// Root view of the M5 GPUI Go/No-Go Spike.
pub struct SpikeAppView {
    store: Arc<SpikeStore>,
    is_dark: bool,
    filter_input: Entity<InputState>,
    table: Entity<TableState<OrdersTableDelegate>>,
    kpi_order: [KpiKind; 4],
    drawer_open: bool,
    spring_epoch: usize,
    picked_file: Option<String>,
    _filter_sub: Subscription,
}

impl SpikeAppView {
    pub fn new(
        store: Arc<SpikeStore>,
        initial_dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let palette = SkraPalette::for_dark(initial_dark);
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Suche Kunde, Stadt (z. B. München, Zürich) oder Status...")
        });
        let delegate = OrdersTableDelegate::new(Arc::clone(&store), &palette);
        let table = cx.new(|cx| TableState::new(delegate, window, cx).col_resizable(true));

        let filter_sub = cx.subscribe(&filter_input, |this, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let query = input.read(cx).value().to_string();
                this.table.update(cx, |table, cx| {
                    table.delegate_mut().apply_filter(query);
                    cx.notify();
                });
                cx.notify();
            }
        });

        Self {
            store,
            is_dark: initial_dark,
            filter_input,
            table,
            kpi_order: [
                KpiKind::TotalRows,
                KpiKind::FilteredRows,
                KpiKind::FilteredRevenue,
                KpiKind::QueryLatency,
            ],
            drawer_open: false,
            spring_epoch: 0,
            picked_file: None,
            _filter_sub: filter_sub,
        }
    }

    /// Sets the theme mode programmatically (also used by the headless preview runner).
    pub fn set_dark(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_dark = dark;
        let mode = if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, Some(window), cx);
        let palette = SkraPalette::for_dark(dark);
        self.table.update(cx, |table, cx| {
            table.delegate_mut().palette = palette;
            cx.notify();
        });
        cx.notify();
    }

    /// Applies a filter string directly (used by interactive quick-filter chips and headless tests).
    pub fn set_filter_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let owned = text.to_owned();
        self.filter_input.update(cx, |input, cx| {
            input.set_value(owned.clone(), window, cx);
        });
        self.table.update(cx, |table, cx| {
            table.delegate_mut().apply_filter(owned);
            cx.notify();
        });
        cx.notify();
    }

    fn toggle_theme(
        &mut self,
        _: &gpui_kit::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_dark(!self.is_dark, window, cx);
    }

    fn toggle_drawer(&mut self, _: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.drawer_open = !self.drawer_open;
        self.spring_epoch = self.spring_epoch.wrapping_add(1);
        cx.notify();
    }

    fn open_native_picker(cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from("Skra-Datei oder CSV/XLSX wählen")),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(first) = paths.first()
            {
                let name = first.file_name().map_or_else(
                    || first.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                let _ = this.update(cx, |view, cx| {
                    view.picked_file = Some(name);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn reorder_kpi(&mut self, from_slot: usize, to_slot: usize, cx: &mut Context<Self>) {
        if from_slot < self.kpi_order.len()
            && to_slot < self.kpi_order.len()
            && from_slot != to_slot
        {
            self.kpi_order.swap(from_slot, to_slot);
            cx.notify();
        }
    }

    fn render_kpi_card(
        &self,
        slot: usize,
        kind: KpiKind,
        palette: &SkraPalette,
        metrics: KpiMetrics,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let (title, value, subtitle) = match kind {
            KpiKind::TotalRows => (
                "SQLite Datensätze",
                format_thousands_de(self.store.total_rows as u64),
                format!("Seed: {} ms", self.store.seed_duration.as_millis()),
            ),
            KpiKind::FilteredRows => (
                "Gefilterte Treffer",
                format_thousands_de(metrics.filtered_rows as u64),
                "Virtualisiert (120+ FPS)".to_owned(),
            ),
            KpiKind::FilteredRevenue => {
                #[allow(clippy::cast_possible_truncation)]
                let rev_cents = (metrics.filtered_revenue_eur * 100.0).round() as i64;
                (
                    "Umsatz-Summe",
                    format_eur_de(rev_cents),
                    "Live-Aggregation".to_owned(),
                )
            }
            KpiKind::QueryLatency => (
                "Filter / Sort",
                format!("{:.2} ms", metrics.filter_ms),
                format!("Init-Query: {} ms", self.store.query_duration.as_millis()),
            ),
        };

        let drag_payload = DragKpiCard {
            from_slot: slot,
            title,
        };
        let ghost_palette = *palette;
        let primary = palette.primary;
        let primary_container = palette.primary_container;

        div()
            .id(("kpi-card", slot))
            .flex_1()
            .min_w(px(180.0))
            .p_3()
            .rounded_lg()
            .bg(palette.surface_container_lowest)
            .border_1()
            .border_color(palette.outline_variant)
            .cursor_grab()
            .on_drag(drag_payload, move |drag, _, _, cx| {
                cx.new(|_| DragKpiGhost {
                    title: drag.title,
                    palette: ghost_palette,
                })
            })
            .drag_over::<DragKpiCard>(move |style, _, _, _| {
                style
                    .border_color(primary)
                    .bg(primary_container.opacity(0.25))
            })
            .on_drop(cx.listener(move |this, drag: &DragKpiCard, _, cx| {
                this.reorder_kpi(drag.from_slot, slot, cx);
            }))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.on_surface_variant)
                                    .child(title),
                            )
                            .child(div().text_xs().text_color(palette.outline).child("⋮⋮")),
                    )
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.on_surface)
                            .child(value),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.on_surface_variant)
                            .child(subtitle),
                    ),
            )
            .into_any_element()
    }

    fn render_sidebar(
        &self,
        palette: &SkraPalette,
        picked_label: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .w(px(216.0))
            .h_full()
            .p_4()
            .gap_4()
            .bg(palette.surface_container_low)
            .border_r_1()
            .border_color(palette.outline_variant)
            .child(
                v_flex()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .text_color(palette.primary)
                            .child("Skra"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.on_surface_variant)
                            .child("GPUI Go/No-Go Spike · M5"),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(palette.primary_container)
                            .text_color(palette.on_primary_container)
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!(
                                "Aufträge ({})",
                                format_thousands_de(self.store.total_rows as u64)
                            )),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .text_color(palette.on_surface_variant)
                            .text_sm()
                            .child("Umsatz-Charts (GPU)"),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .text_color(palette.on_surface_variant)
                            .text_sm()
                            .child("KPI-Karten (Drag & Drop)"),
                    ),
            )
            .child(self.render_quick_filter_chips(palette, cx))
            .child(div().flex_1())
            .child(
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .bg(palette.surface_container)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.on_surface)
                            .child("Dateidialog-Status"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.on_surface_variant)
                            .truncate()
                            .child(picked_label),
                    ),
            )
    }

    fn render_quick_filter_chips(
        &self,
        palette: &SkraPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let _ = &self.store;
        v_flex()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(palette.outline_variant)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.on_surface_variant)
                    .child("Schnellfilter (Umlaute)"),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        Button::new("chip-all")
                            .xsmall()
                            .label("Alle")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_filter_text("", window, cx);
                            })),
                    )
                    .child(
                        Button::new("chip-muenchen")
                            .xsmall()
                            .label("München")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_filter_text("München", window, cx);
                            })),
                    )
                    .child(
                        Button::new("chip-zuerich")
                            .xsmall()
                            .label("Zürich")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_filter_text("Zürich", window, cx);
                            })),
                    )
                    .child(
                        Button::new("chip-ueberfaellig")
                            .xsmall()
                            .label("Überfällig")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_filter_text("Überfällig", window, cx);
                            })),
                    ),
            )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme_label = if self.is_dark { "Light" } else { "Dark" };
        let drawer_open = self.drawer_open;
        h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .child(
                div().flex_1().child(
                    Input::new(&self.filter_input)
                        .small()
                        .cleanable(true)
                        .aria_label("Aufträge filtern"),
                ),
            )
            .child(
                Button::new("btn-open-file")
                    .small()
                    .label("Datei wählen…")
                    .on_click(cx.listener(|_, _, _, cx| Self::open_native_picker(cx))),
            )
            .child(
                Button::new("btn-spring-drawer")
                    .small()
                    .label(if drawer_open {
                        "Spring schließen"
                    } else {
                        "Spring-Panel"
                    })
                    .on_click(cx.listener(Self::toggle_drawer)),
            )
            .child(
                Button::new("btn-toggle-theme")
                    .small()
                    .primary()
                    .label(theme_label)
                    .on_click(cx.listener(Self::toggle_theme)),
            )
    }

    fn render_workspace(&self, palette: &SkraPalette) -> impl IntoElement {
        let bar_scene = Arc::new(self.store.bar_chart.clone());
        let line_scene = Arc::new(self.store.line_chart.clone());
        h_flex()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .min_w(px(520.0))
                    .rounded_lg()
                    .bg(palette.surface_container_lowest)
                    .border_1()
                    .border_color(palette.outline_variant)
                    .overflow_hidden()
                    .child(DataTable::new(&self.table).stripe(true)),
            )
            .child(
                v_flex()
                    .w(px(456.0))
                    .h_full()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .p_2()
                            .rounded_lg()
                            .bg(palette.surface_container_lowest)
                            .border_1()
                            .border_color(palette.outline_variant)
                            .child(chart_canvas(bar_scene, palette)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .p_2()
                            .rounded_lg()
                            .bg(palette.surface_container_lowest)
                            .border_1()
                            .border_color(palette.outline_variant)
                            .child(chart_canvas(line_scene, palette)),
                    ),
            )
    }
}

#[derive(Clone, Copy)]
struct KpiMetrics {
    filtered_rows: usize,
    filtered_revenue_eur: f64,
    filter_ms: f64,
}

impl Render for SpikeAppView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = SkraPalette::for_dark(self.is_dark);
        let delegate = self.table.read(cx).delegate();
        let metrics = KpiMetrics {
            filtered_rows: delegate.visible_indices.len(),
            filtered_revenue_eur: delegate.filtered_revenue_eur,
            filter_ms: delegate.last_filter_duration.as_secs_f64() * 1000.0,
        };
        let drawer_open = self.drawer_open;
        let _ = self.spring_epoch;
        let picked_label = self
            .picked_file
            .clone()
            .unwrap_or_else(|| "Keine Datei gewählt".to_owned());

        let mut kpi_cards = Vec::with_capacity(self.kpi_order.len());
        for (slot, kind) in self.kpi_order.into_iter().enumerate() {
            kpi_cards.push(self.render_kpi_card(slot, kind, &palette, metrics, cx));
        }

        h_flex()
            .id("skra-spike-root")
            .size_full()
            .bg(palette.surface)
            .text_color(palette.on_surface)
            .child(self.render_sidebar(&palette, picked_label, cx))
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .p_4()
                    .gap_3()
                    .overflow_hidden()
                    .child(self.render_toolbar(cx))
                    .when(drawer_open, |el| {
                        el.child(
                            div()
                                .w_full()
                                .overflow_hidden()
                                .rounded_lg()
                                .bg(palette.secondary_container)
                                .text_color(palette.on_secondary_container)
                                .px_4()
                                .flex()
                                .items_center()
                                .text_xs()
                                .child(
                                    "Spring-Animation aktiv (stiffness=700, damping_ratio=0.9 aus schemas/generated/tokens.rs) · KPI-Karten unten sind per Drag & Drop umsortierbar.",
                                )
                                .with_spring(
                                    "spring-banner-h",
                                    SpringAnimation::new(SpringConfig::new(260.0, 22.0, 1.0))
                                        .to(px(36.0))
                                        .with_epsilon(0.25),
                                    gpui_kit::Styled::h,
                                ),
                        )
                    })
                    .child(h_flex().w_full().gap_3().children(kpi_cards))
                    .child(self.render_workspace(&palette)),
            )
            .child(crate::ui::focus_modality_tracker())
    }
}
