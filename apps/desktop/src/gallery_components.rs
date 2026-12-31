//! Interactive M5.1b Component Workbench state & section renderers for the Skra Design Lab
//! (`Buttons`, `Controls`, `Inputs`, `Menus`, `Feedback`).

use std::rc::Rc;

use gpui_kit::base::input::InputState;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Div, Entity, FocusHandle, ParentElement as _, SharedString,
    Styled as _, Window, div,
};

use crate::gallery::GalleryFoundationView;
use crate::theme::tabular_nums;
use crate::ui::ControlSize;
use crate::ui::UiIcon;
use crate::ui::button::{
    ButtonInteractionState, ButtonProps, ButtonVariant, CloseButtonProps, CloseButtonSize,
    CloseButtonVariant, close_button, skra_button,
};
use crate::ui::checkbox::{CheckboxProps, CheckboxState, CheckboxUiState, checkbox};
use crate::ui::input::{TextInputProps, TextInputUiState, skra_text_input};
use crate::ui::kbd::{KbdVariant, KeyToken, Shortcut, kbd};
use crate::ui::menu::{MenuController, MenuItem, MenuItemTone, MenuTriggerKind, SubmenuMode};
use crate::ui::segmented::{
    SegmentedItem, SegmentedMeasureState, SegmentedProps, SegmentedSize, segmented_control,
};
use crate::ui::slider::{SliderProps, SliderRange, SliderUiState, slider};
use crate::ui::switch::{SwitchProps, SwitchUiState, switch};
use crate::ui::toast::{ToastAction, ToastHost, ToastSeverity, ToastSpec};
use crate::ui::tooltip::{TooltipController, TooltipSide};

/// Self-contained interactive demo state for all M5.1b UI primitives in the Design Lab.
pub struct LabComponentsState {
    // Global top bar real animated segmented control measures
    pub mode_seg: SegmentedMeasureState,
    pub contrast_seg: SegmentedMeasureState,
    pub scale_seg: SegmentedMeasureState,
    pub motion_seg: SegmentedMeasureState,
    pub backdrop_seg: SegmentedMeasureState,

    // Buttons tab
    pub btn_clicks: u32,
    pub btn_states: [ButtonInteractionState; 14],
    pub btn_focuses: [FocusHandle; 13],

    // Controls tab
    pub demo_seg_idx: usize,
    pub demo_seg_sm_idx: usize,
    pub demo_seg_measure: SegmentedMeasureState,
    pub demo_seg_sm_measure: SegmentedMeasureState,
    pub demo_seg_focuses: [FocusHandle; 2],
    pub cb_checked: CheckboxState,
    pub cb_indet: CheckboxState,
    pub cb_unchecked: CheckboxState,
    pub cb_ui: [CheckboxUiState; 4],
    pub cb_focuses: [FocusHandle; 3],
    pub sw_on: bool,
    pub sw_off: bool,
    pub sw_ui: [SwitchUiState; 3],
    pub sw_focuses: [FocusHandle; 3],
    pub slider_cont: f32,
    pub slider_stepped: f32,
    pub slider_ui: [SliderUiState; 2],
    pub slider_focuses: [FocusHandle; 2],

    // Inputs tab
    pub input_name: Entity<InputState>,
    pub input_search: Entity<InputState>,
    pub input_email: Entity<InputState>,
    pub input_disabled: Entity<InputState>,
    pub input_ui: [TextInputUiState; 4],
    pub email_error: Option<SharedString>,
    pub validate_btn: ButtonInteractionState,

    // Menus tab
    pub select_view: Entity<MenuController>,
    pub dropdown_actions: Entity<MenuController>,
    pub last_menu_action: SharedString,

    // Feedback tab
    pub tooltips: [Entity<TooltipController>; 4],
    pub tooltip_btns: [ButtonInteractionState; 4],
    pub toast_host: Entity<ToastHost>,
    pub toast_btns: [ButtonInteractionState; 5],
}

impl LabComponentsState {
    /// Initializes interactive demo entities and focus handles for the Design Lab.
    #[must_use]
    pub fn new(window: &mut Window, cx: &mut Context<GalleryFoundationView>) -> Self {
        let input_name = cx.new(|cx| InputState::new(window, cx).placeholder("Invoice #2026-042"));
        let input_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search records..."));
        let input_email = cx.new(|cx| InputState::new(window, cx).placeholder("name@company.com"));
        let input_disabled = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Read-only field");
            s.set_disabled(true, cx);
            s
        });

        let select_view = build_demo_select(cx);
        let dropdown_actions = cx.new(|cx| {
            MenuController::new(
                "lab-dropdown-actions",
                MenuTriggerKind::Dropdown,
                "Record Actions",
                build_demo_dropdown_items(),
                cx,
            )
        });
        let tooltips = build_demo_tooltips(cx);
        let toast_host = cx.new(|_| ToastHost::new());

        Self {
            mode_seg: SegmentedMeasureState::new(),
            contrast_seg: SegmentedMeasureState::new(),
            scale_seg: SegmentedMeasureState::new(),
            motion_seg: SegmentedMeasureState::new(),
            backdrop_seg: SegmentedMeasureState::new(),
            btn_clicks: 0,
            btn_states: core::array::from_fn(|_| ButtonInteractionState::new()),
            btn_focuses: core::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            demo_seg_idx: 0,
            demo_seg_sm_idx: 1,
            demo_seg_measure: SegmentedMeasureState::new(),
            demo_seg_sm_measure: SegmentedMeasureState::new(),
            demo_seg_focuses: core::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            cb_checked: CheckboxState::Checked,
            cb_indet: CheckboxState::Indeterminate,
            cb_unchecked: CheckboxState::Unchecked,
            cb_ui: core::array::from_fn(|_| CheckboxUiState::new()),
            cb_focuses: core::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            sw_on: true,
            sw_off: false,
            sw_ui: core::array::from_fn(|_| SwitchUiState::new()),
            sw_focuses: core::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            slider_cont: 64.0,
            slider_stepped: 50.0,
            slider_ui: core::array::from_fn(|_| SliderUiState::new()),
            slider_focuses: core::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            input_name,
            input_search,
            input_email,
            input_disabled,
            input_ui: core::array::from_fn(|_| TextInputUiState::new()),
            email_error: None,
            validate_btn: ButtonInteractionState::new(),
            select_view,
            dropdown_actions,
            last_menu_action: "None".into(),
            tooltips,
            tooltip_btns: core::array::from_fn(|_| ButtonInteractionState::new()),
            toast_host,
            toast_btns: core::array::from_fn(|_| ButtonInteractionState::new()),
        }
    }
}

fn build_demo_select(cx: &mut Context<GalleryFoundationView>) -> Entity<MenuController> {
    cx.new(|cx| {
        let mut ctrl = MenuController::new(
            "lab-select-view",
            MenuTriggerKind::Select,
            "Choose View",
            vec![
                MenuItem::action("table", "Table View"),
                MenuItem::action("kanban", "Kanban Board"),
                MenuItem::action("calendar", "Calendar"),
                MenuItem::action("gallery", "Gallery"),
            ],
            cx,
        );
        ctrl.set_selected_id(Some("table".into()));
        ctrl
    })
}

fn build_demo_tooltips(cx: &mut Context<GalleryFoundationView>) -> [Entity<TooltipController>; 4] {
    [
        cx.new(|_| {
            TooltipController::new(
                "tt-new",
                "New Record",
                Some(Shortcut::primary("N")),
                TooltipSide::Top,
            )
        }),
        cx.new(|_| {
            TooltipController::new(
                "tt-filter",
                "Filter View",
                Some(Shortcut::primary("F")),
                TooltipSide::Top,
            )
        }),
        cx.new(|_| {
            TooltipController::new(
                "tt-export",
                "Export Bundle",
                Some(Shortcut::primary_shift("E")),
                TooltipSide::Top,
            )
        }),
        cx.new(|_| {
            TooltipController::new(
                "tt-palette",
                "Command Palette",
                Some(Shortcut::primary("K")),
                TooltipSide::Top,
            )
        }),
    ]
}

fn build_demo_dropdown_items() -> Vec<MenuItem> {
    vec![
        MenuItem::Header("Record".into()),
        MenuItem::Action {
            id: "duplicate".into(),
            label: "Duplicate".into(),
            shortcut: Some(Shortcut::primary("D")),
            icon: Some(UiIcon::Copy),
            tone: MenuItemTone::Default,
            checked: false,
            disabled: false,
        },
        MenuItem::Submenu {
            id: "export-flyout".into(),
            label: "Export As".into(),
            icon: Some(UiIcon::Download),
            mode: SubmenuMode::Flyout,
            items: vec![
                MenuItem::action("exp-csv", "CSV Spreadsheet"),
                MenuItem::action("exp-xlsx", "Excel (.xlsx)"),
                MenuItem::action("exp-sqlite", "SQLite Bundle"),
                MenuItem::action("exp-pdf", "PDF Report"),
            ],
            disabled: false,
        },
        MenuItem::Submenu {
            id: "move-morph".into(),
            label: "Move to Folder".into(),
            icon: Some(UiIcon::Folder),
            mode: SubmenuMode::Morph,
            items: vec![
                MenuItem::Action {
                    id: "dir-projects".into(),
                    label: "Projects".into(),
                    shortcut: None,
                    icon: Some(UiIcon::Folder),
                    tone: MenuItemTone::Default,
                    checked: false,
                    disabled: false,
                },
                MenuItem::Action {
                    id: "dir-invoices".into(),
                    label: "Invoices 2026".into(),
                    shortcut: None,
                    icon: Some(UiIcon::Folder),
                    tone: MenuItemTone::Default,
                    checked: false,
                    disabled: false,
                },
                MenuItem::Action {
                    id: "dir-archive".into(),
                    label: "Archive".into(),
                    shortcut: None,
                    icon: Some(UiIcon::Folder),
                    tone: MenuItemTone::Default,
                    checked: false,
                    disabled: false,
                },
                MenuItem::Submenu {
                    id: "dir-nested".into(),
                    label: "Client Workspaces".into(),
                    icon: Some(UiIcon::Folder),
                    mode: SubmenuMode::Morph,
                    items: vec![
                        MenuItem::action("cli-nord", "Nordic Studio"),
                        MenuItem::action("cli-alpen", "Alpen GmbH"),
                    ],
                    disabled: false,
                },
            ],
            disabled: false,
        },
        MenuItem::Separator,
        MenuItem::Action {
            id: "delete".into(),
            label: "Delete Record".into(),
            shortcut: Some(Shortcut::key_only(KeyToken::Delete)),
            icon: Some(UiIcon::Trash),
            tone: MenuItemTone::Destructive,
            checked: false,
            disabled: false,
        },
    ]
}

impl GalleryFoundationView {
    fn bump_clicks(
        weak: gpui_kit::WeakEntity<Self>,
    ) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
        move |_ev, _w, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.lab.btn_clicks = this.lab.btn_clicks.saturating_add(1);
                cx.notify();
            });
        }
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
                    .child(self.subheading("Close Buttons"))
                    .child(self.render_close_buttons_card(window, cx)),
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
                        ButtonProps {
                            id: "lab-btn-icon".into(),
                            label: None,
                            leading_icon: Some(UiIcon::Search),
                            trailing_icon: None,
                            variant: ButtonVariant::Secondary,
                            size: ControlSize::Md,
                            disabled: false,
                            focus_handle: Some(self.lab.btn_focuses[8].clone()),
                        },
                        &self.lab.btn_states[8],
                        window,
                        Self::bump_clicks(entity),
                    )),
            )
    }

    fn render_close_buttons_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity().downgrade();
        let mk_close = |id, var, sz, fh: &FocusHandle| CloseButtonProps {
            focus_handle: Some(fh.clone()),
            ..CloseButtonProps::new(id, var, sz)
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

    pub(crate) fn section_controls(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(24.0))
            .child(self.section_title("Controls"))
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Segmented Control"))
                    .child(self.render_controls_segmented_card(window, cx)),
            )
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Checkbox and Switch"))
                    .child(self.render_controls_toggles_card(window, cx)),
            )
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Slider"))
                    .child(self.render_controls_slider_card(window, cx)),
            )
    }

    fn render_controls_segmented_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let weak_md = cx.entity().downgrade();
        let weak_sm = cx.entity().downgrade();
        let md_items = [
            SegmentedItem::new("lab-seg-table", "Table"),
            SegmentedItem::new("lab-seg-kanban", "Kanban"),
            SegmentedItem::new("lab-seg-calendar", "Calendar"),
            SegmentedItem::new("lab-seg-gallery", "Gallery"),
        ];
        let sm_items = [
            SegmentedItem::new("lab-seg-day", "Day"),
            SegmentedItem::new("lab-seg-week", "Week"),
            SegmentedItem::new("lab-seg-month", "Month"),
        ];

        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                v_flex()
                    .gap(self.theme.scaled(16.0))
                    .items_start()
                    .child(segmented_control(
                        &self.theme,
                        SegmentedProps {
                            id_prefix: "lab-seg-md",
                            size: SegmentedSize::Md,
                            items: &md_items,
                            selected: self.lab.demo_seg_idx,
                            focus_handle: Some(self.lab.demo_seg_focuses[0].clone()),
                        },
                        &self.lab.demo_seg_measure,
                        window,
                        move |idx, _w, cx| {
                            let _ = weak_md.update(cx, |this, cx| {
                                this.lab.demo_seg_idx = idx;
                                cx.notify();
                            });
                        },
                    ))
                    .child(segmented_control(
                        &self.theme,
                        SegmentedProps {
                            id_prefix: "lab-seg-sm",
                            size: SegmentedSize::Sm,
                            items: &sm_items,
                            selected: self.lab.demo_seg_sm_idx,
                            focus_handle: Some(self.lab.demo_seg_focuses[1].clone()),
                        },
                        &self.lab.demo_seg_sm_measure,
                        window,
                        move |idx, _w, cx| {
                            let _ = weak_sm.update(cx, |this, cx| {
                                this.lab.demo_seg_sm_idx = idx;
                                cx.notify();
                            });
                        },
                    )),
            )
    }

    fn render_controls_toggles_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_start()
                    .gap(self.theme.scaled(24.0))
                    .child(self.render_checkbox_column(window, cx))
                    .child(self.render_switch_column(window, cx)),
            )
    }

    fn render_checkbox_column(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let w1 = cx.entity().downgrade();
        let w2 = cx.entity().downgrade();
        let w3 = cx.entity().downgrade();
        v_flex()
            .flex_1()
            .min_w(self.theme.scaled(220.0))
            .gap(self.theme.scaled(10.0))
            .child(checkbox(
                &self.theme,
                CheckboxProps {
                    id: "lab-cb-checked",
                    state: self.lab.cb_checked,
                    label: Some("Auto-save changes".into()),
                    disabled: false,
                    focus_handle: Some(self.lab.cb_focuses[0].clone()),
                },
                &self.lab.cb_ui[0],
                window,
                move |_, _, cx| {
                    let _ = w1.update(cx, |this, cx| {
                        this.lab.cb_checked = this.lab.cb_checked.toggled();
                        cx.notify();
                    });
                },
            ))
            .child(checkbox(
                &self.theme,
                CheckboxProps {
                    id: "lab-cb-indet",
                    state: self.lab.cb_indet,
                    label: Some("Select all rows (cycle tri-state)".into()),
                    disabled: false,
                    focus_handle: Some(self.lab.cb_focuses[1].clone()),
                },
                &self.lab.cb_ui[1],
                window,
                move |_, _, cx| {
                    let _ = w2.update(cx, |this, cx| {
                        this.lab.cb_indet = match this.lab.cb_indet {
                            CheckboxState::Unchecked => CheckboxState::Indeterminate,
                            CheckboxState::Indeterminate => CheckboxState::Checked,
                            CheckboxState::Checked => CheckboxState::Unchecked,
                        };
                        cx.notify();
                    });
                },
            ))
            .child(checkbox(
                &self.theme,
                CheckboxProps {
                    id: "lab-cb-unchecked",
                    state: self.lab.cb_unchecked,
                    label: Some("Include archived tables".into()),
                    disabled: false,
                    focus_handle: Some(self.lab.cb_focuses[2].clone()),
                },
                &self.lab.cb_ui[2],
                window,
                move |_, _, cx| {
                    let _ = w3.update(cx, |this, cx| {
                        this.lab.cb_unchecked = this.lab.cb_unchecked.toggled();
                        cx.notify();
                    });
                },
            ))
    }

    fn render_switch_column(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let w4 = cx.entity().downgrade();
        let w5 = cx.entity().downgrade();
        v_flex()
            .flex_1()
            .min_w(self.theme.scaled(220.0))
            .gap(self.theme.scaled(12.0))
            .child(switch(
                &self.theme,
                SwitchProps {
                    id: "lab-sw-on",
                    checked: self.lab.sw_on,
                    label: Some("Local-first encryption".into()),
                    disabled: false,
                    focus_handle: Some(self.lab.sw_focuses[0].clone()),
                },
                &self.lab.sw_ui[0],
                window,
                move |_, _, cx| {
                    let _ = w4.update(cx, |this, cx| {
                        this.lab.sw_on = !this.lab.sw_on;
                        cx.notify();
                    });
                },
            ))
            .child(switch(
                &self.theme,
                SwitchProps {
                    id: "lab-sw-off",
                    checked: self.lab.sw_off,
                    label: Some("LAN peer sync".into()),
                    disabled: false,
                    focus_handle: Some(self.lab.sw_focuses[1].clone()),
                },
                &self.lab.sw_ui[1],
                window,
                move |_, _, cx| {
                    let _ = w5.update(cx, |this, cx| {
                        this.lab.sw_off = !this.lab.sw_off;
                        cx.notify();
                    });
                },
            ))
            .child(switch(
                &self.theme,
                SwitchProps {
                    id: "lab-sw-disabled",
                    checked: true,
                    label: Some("Disabled switch".into()),
                    disabled: true,
                    focus_handle: Some(self.lab.sw_focuses[2].clone()),
                },
                &self.lab.sw_ui[2],
                window,
                |_, _, _| {},
            ))
    }

    fn render_controls_slider_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let w1 = cx.entity().downgrade();
        let w2 = cx.entity().downgrade();
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(20.0))
                    .child(slider(
                        &self.theme,
                        SliderProps {
                            id: "lab-slider-cont",
                            label: Some("Row Density".into()),
                            value_label: Some(format!("{:.0}%", self.lab.slider_cont).into()),
                            range: SliderRange::new(0.0, 100.0, None),
                            value: self.lab.slider_cont,
                            show_ticks: false,
                            disabled: false,
                            focus_handle: Some(self.lab.slider_focuses[0].clone()),
                        },
                        &self.lab.slider_ui[0],
                        window,
                        move |val, _w, cx| {
                            let _ = w1.update(cx, |this, cx| {
                                this.lab.slider_cont = val;
                                cx.notify();
                            });
                        },
                    ))
                    .child(slider(
                        &self.theme,
                        SliderProps {
                            id: "lab-slider-step",
                            label: Some("Backup Retention".into()),
                            value_label: Some(
                                format!("{:.0} days", self.lab.slider_stepped).into(),
                            ),
                            range: SliderRange::new(0.0, 100.0, Some(25.0)),
                            value: self.lab.slider_stepped,
                            show_ticks: true,
                            disabled: false,
                            focus_handle: Some(self.lab.slider_focuses[1].clone()),
                        },
                        &self.lab.slider_ui[1],
                        window,
                        move |val, _w, cx| {
                            let _ = w2.update(cx, |this, cx| {
                                this.lab.slider_stepped = val;
                                cx.notify();
                            });
                        },
                    )),
            )
    }

    pub(crate) fn section_inputs(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let name_ent = self.lab.input_name.clone();
        let search_ent = self.lab.input_search.clone();

        let card = self
            .level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(18.0))
                    .child(skra_text_input(
                        &self.theme,
                        TextInputProps {
                            label: Some("Document Title".into()),
                            ..TextInputProps::new("lab-in-name")
                        },
                        &self.lab.input_name,
                        &self.lab.input_ui[0],
                        window,
                        cx,
                        move |window, cx| {
                            name_ent.update(cx, |s, cx| s.set_value("", window, cx));
                        },
                    ))
                    .child(skra_text_input(
                        &self.theme,
                        TextInputProps {
                            label: Some("Quick Filter".into()),
                            leading_icon: Some(UiIcon::Search),
                            ..TextInputProps::new("lab-in-search")
                        },
                        &self.lab.input_search,
                        &self.lab.input_ui[1],
                        window,
                        cx,
                        move |window, cx| {
                            search_ent.update(cx, |s, cx| s.set_value("", window, cx));
                        },
                    ))
                    .child(self.render_validate_input_row(window, cx))
                    .child(skra_text_input(
                        &self.theme,
                        TextInputProps {
                            label: Some("Disabled".into()),
                            disabled: true,
                            clearable: false,
                            ..TextInputProps::new("lab-in-disabled")
                        },
                        &self.lab.input_disabled,
                        &self.lab.input_ui[3],
                        window,
                        cx,
                        |_, _| {},
                    )),
            );

        v_flex()
            .w_full()
            .gap(self.theme.scaled(24.0))
            .child(self.section_title("Inputs"))
            .child(card)
    }

    fn render_validate_input_row(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let email_ent = self.lab.input_email.clone();
        let weak_val = cx.entity().downgrade();
        v_flex()
            .w_full()
            .gap(self.theme.scaled(6.0))
            .child(
                div()
                    .text_size(self.theme.scaled(14.0))
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(self.theme.palette.on_surface)
                    .child("Validate on Commit"),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(self.theme.scaled(12.0))
                    .child(div().flex_1().min_w_0().child(skra_text_input(
                        &self.theme,
                        TextInputProps {
                            label: None,
                            error: self.lab.email_error.clone().map(|_| "".into()),
                            ..TextInputProps::new("lab-in-email")
                        },
                        &self.lab.input_email,
                        &self.lab.input_ui[2],
                        window,
                        cx,
                        move |window, cx| {
                            email_ent.update(cx, |s, cx| s.set_value("", window, cx));
                        },
                    )))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-btn-validate", "Validate")
                            .variant(ButtonVariant::Secondary),
                        &self.lab.validate_btn,
                        window,
                        move |_ev, _w, cx| {
                            let _ = weak_val.update(cx, |this, cx| {
                                let val = this.lab.input_email.read(cx).value();
                                if val.contains('@') && val.contains('.') {
                                    this.lab.email_error = None;
                                } else {
                                    this.lab.email_error =
                                        Some("Enter a valid email address.".into());
                                    this.lab.input_ui[2].trigger_error_pulse();
                                }
                                cx.notify();
                            });
                        },
                    )),
            )
            .children(self.lab.email_error.clone().map(|msg| {
                div()
                    .text_size(self.theme.scaled(13.0))
                    .text_color(self.theme.palette.error)
                    .child(msg)
            }))
    }

    pub(crate) fn section_menus(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = self.theme.clone();
        let select_el = self
            .lab
            .select_view
            .update(cx, |ctrl, cx| ctrl.render_menu(&theme, window, cx));
        let dropdown_el = self
            .lab
            .dropdown_actions
            .update(cx, |ctrl, cx| ctrl.render_menu(&theme, window, cx));

        let card = self
            .level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(18.0))
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .items_center()
                            .gap(self.theme.scaled(16.0))
                            .child(select_el)
                            .child(dropdown_el),
                    )
                    .child(
                        div()
                            .font_family(self.theme.mono_font_family.clone())
                            .text_size(self.theme.scaled(13.5))
                            .text_color(self.theme.palette.on_surface_variant)
                            .child(format!("Last Action: {}", self.lab.last_menu_action)),
                    ),
            );

        v_flex()
            .w_full()
            .gap(self.theme.scaled(24.0))
            .child(self.section_title("Menus"))
            .child(card)
    }

    pub(crate) fn section_feedback(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(24.0))
            .child(self.section_title("Feedback"))
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Tooltips (Warm Group)"))
                    .child(self.render_tooltips_card(window, cx)),
            )
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Toasts"))
                    .child(self.render_toasts_card(window)),
            )
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Shortcuts (Kbd)"))
                    .child(self.render_kbd_card()),
            )
    }

    fn render_kbd_card(&self) -> Div {
        let p = self.theme.palette;
        let row = |label: &'static str, sc: Shortcut| {
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .py(self.theme.scaled(6.0))
                .child(
                    div()
                        .text_size(self.theme.scaled(14.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(p.on_surface)
                        .child(label),
                )
                .child(kbd(&self.theme, &sc, KbdVariant::Inline, false))
        };
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                v_flex()
                    .w_full()
                    .max_w(self.theme.scaled(360.0))
                    .gap(self.theme.scaled(4.0))
                    .child(row("Command Palette", Shortcut::primary("K")))
                    .child(row("Export Bundle", Shortcut::primary_shift("E")))
                    .child(row(
                        "Go to Inbox",
                        Shortcut::key_only(KeyToken::Char("G".into()))
                            .then(KeyToken::Char("I".into())),
                    ))
                    .child(row("Dismiss Overlay", Shortcut::key_only(KeyToken::Escape))),
            )
    }

    fn render_tooltips_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = self.theme.clone();
        let labels = ["New", "Filter", "Export", "Palette"];
        let mut tt_row = h_flex().w_full().flex_wrap().gap(self.theme.scaled(10.0));
        for (idx, lbl) in labels.iter().enumerate() {
            let btn = skra_button(
                &theme,
                ButtonProps::labeled(SharedString::from(format!("lab-tt-btn-{idx}")), *lbl)
                    .variant(ButtonVariant::Secondary),
                &self.lab.tooltip_btns[idx],
                window,
                |_, _, _| {},
            );
            let wrapped = self.lab.tooltips[idx]
                .update(cx, |ctrl, cx| ctrl.wrap_target(&theme, btn, window, cx));
            tt_row = tt_row.child(wrapped);
        }
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(tt_row)
    }

    fn render_toasts_card(&self, window: &Window) -> Div {
        let host = self.lab.toast_host.clone();
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(self.theme.scaled(10.0))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-toast-success", "Success")
                            .variant(ButtonVariant::Secondary),
                        &self.lab.toast_btns[0],
                        window,
                        make_toast_push_handler(
                            host.clone(),
                            "Changes saved",
                            Some("3 records updated locally."),
                            ToastSeverity::Success,
                            false,
                        ),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-toast-undo", "Delete + Undo")
                            .variant(ButtonVariant::Secondary),
                        &self.lab.toast_btns[1],
                        window,
                        make_toast_push_handler(
                            host.clone(),
                            "Record moved to trash",
                            Some("Invoice #2026-042"),
                            ToastSeverity::Neutral,
                            true,
                        ),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-toast-warn", "Warning")
                            .variant(ButtonVariant::Secondary),
                        &self.lab.toast_btns[2],
                        window,
                        make_toast_push_handler(
                            host.clone(),
                            "Sync conflict detected",
                            Some("Local value preserved in history."),
                            ToastSeverity::Warning,
                            false,
                        ),
                    ))
                    .child(skra_button(
                        &self.theme,
                        ButtonProps::labeled("lab-toast-err", "Error (Persistent)")
                            .variant(ButtonVariant::Destructive),
                        &self.lab.toast_btns[3],
                        window,
                        make_toast_push_handler(
                            host,
                            "Export failed",
                            Some("Destination path is read-only."),
                            ToastSeverity::Error,
                            false,
                        ),
                    )),
            )
    }
}

fn make_toast_push_handler(
    host: Entity<ToastHost>,
    title: &'static str,
    desc: Option<&'static str>,
    sev: ToastSeverity,
    with_undo: bool,
) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
    move |_ev, window, cx| {
        let host_for_undo = host.clone();
        let action = with_undo.then(|| ToastAction {
            label: "Undo".into(),
            on_trigger: Rc::new(move |window, cx| {
                host_for_undo.update(cx, |h, cx| {
                    h.push(
                        ToastSpec {
                            title: "Record restored".into(),
                            description: None,
                            severity: ToastSeverity::Success,
                            dedupe_key: Some("undo-restored".into()),
                            action: None,
                        },
                        window,
                        cx,
                    );
                });
            }),
        });
        host.update(cx, |h, cx| {
            h.push(
                ToastSpec {
                    title: title.into(),
                    description: desc.map(Into::into),
                    severity: sev,
                    dedupe_key: None,
                    action,
                },
                window,
                cx,
            );
        });
    }
}
