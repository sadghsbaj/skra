//! Design Lab sections for `Buttons` and standalone `Checkmark` primitives.

use std::time::Duration;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    Context, Div, FocusHandle, FontWeight, Hsla, InteractiveElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::gallery::GalleryFoundationView;
use crate::theme::squircle::{SquircleStyle, squircle_box};
use crate::theme::tabular_nums;
use crate::ui::button::{
    ButtonProps, ButtonStatus, ButtonVariant, CloseButtonProps, CloseButtonSize,
    CloseButtonVariant, close_button, skra_button,
};
use crate::ui::checkbox::{CheckboxProps, CheckboxState, checkbox};
use crate::ui::checkmark::{
    CheckmarkMotion, CheckmarkProps, CheckmarkSize, CheckmarkState, checkmark,
};
use crate::ui::segmented::{SegmentedItem, SegmentedProps, SegmentedSize, segmented_control};
use crate::ui::{ControlSize, UiIcon};

impl GalleryFoundationView {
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

    pub(crate) fn section_checkbox(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(24.0))
            .child(self.section_title("Checkbox"))
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("States"))
                    .child(self.render_checkbox_states_card(window, cx)),
            )
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Truncation"))
                    .child(self.render_checkbox_truncation_card(window, cx)),
            )
    }

    fn render_checkbox_states_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let w1 = cx.entity().downgrade();
        let w2 = cx.entity().downgrade();
        let w3 = cx.entity().downgrade();
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_start()
                    .gap(self.theme.scaled(32.0))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(self.theme.scaled(240.0))
                            .gap(self.theme.scaled(10.0))
                            .child(checkbox(
                                &self.theme,
                                CheckboxProps::new("lab-cb-checked", self.lab.cb_checked)
                                    .label("Auto-save changes")
                                    .focus_handle(self.lab.cb_focuses[0].clone()),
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
                                CheckboxProps::new("lab-cb-indet", self.lab.cb_indet)
                                    .label("Select all rows")
                                    .focus_handle(self.lab.cb_focuses[1].clone()),
                                &self.lab.cb_ui[1],
                                window,
                                move |_, _, cx| {
                                    let _ = w2.update(cx, |this, cx| {
                                        this.lab.cb_indet = match this.lab.cb_indet {
                                            CheckboxState::Unchecked => {
                                                CheckboxState::Indeterminate
                                            }
                                            CheckboxState::Indeterminate => CheckboxState::Checked,
                                            CheckboxState::Checked => CheckboxState::Unchecked,
                                        };
                                        cx.notify();
                                    });
                                },
                            ))
                            .child(checkbox(
                                &self.theme,
                                CheckboxProps::new("lab-cb-unchecked", self.lab.cb_unchecked)
                                    .label("Include archived tables")
                                    .focus_handle(self.lab.cb_focuses[2].clone()),
                                &self.lab.cb_ui[2],
                                window,
                                move |_, _, cx| {
                                    let _ = w3.update(cx, |this, cx| {
                                        this.lab.cb_unchecked = this.lab.cb_unchecked.toggled();
                                        cx.notify();
                                    });
                                },
                            )),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(self.theme.scaled(220.0))
                            .gap(self.theme.scaled(10.0))
                            .child(checkbox(
                                &self.theme,
                                CheckboxProps::new("lab-cb-disabled-on", CheckboxState::Checked)
                                    .label("Disabled checked")
                                    .disabled(true)
                                    .focus_handle(self.lab.cb_focuses[3].clone()),
                                &self.lab.cb_ui[3],
                                window,
                                |_, _, _| {},
                            ))
                            .child(checkbox(
                                &self.theme,
                                CheckboxProps::new("lab-cb-disabled-off", CheckboxState::Unchecked)
                                    .label("Disabled unchecked")
                                    .disabled(true)
                                    .focus_handle(self.lab.cb_focuses[4].clone()),
                                &self.lab.cb_ui[4],
                                window,
                                |_, _, _| {},
                            )),
                    ),
            )
    }

    fn render_checkbox_truncation_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let w = cx.entity().downgrade();
        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(22.0))
            .child(
                div().w(self.theme.scaled(220.0)).child(checkbox(
                    &self.theme,
                    CheckboxProps::new("lab-cb-truncated", self.lab.cb_trunc)
                        .label("Synchronize encrypted local snapshots across LAN peers")
                        .focus_handle(self.lab.cb_focuses[5].clone()),
                    &self.lab.cb_ui[5],
                    window,
                    move |_, _, cx| {
                        let _ = w.update(cx, |this, cx| {
                            this.lab.cb_trunc = this.lab.cb_trunc.toggled();
                            cx.notify();
                        });
                    },
                )),
            )
    }

    fn trigger_button_loading(
        entity: gpui_kit::WeakEntity<Self>,
        slot: usize,
        after_load: ButtonStatus,
    ) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static {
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

    pub(crate) fn section_checkmark(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        v_flex()
            .w_full()
            .gap(self.theme.scaled(24.0))
            .child(self.section_title("Checkmark"))
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Sizes"))
                    .child(self.render_checkmark_sizes_card(window, cx)),
            )
            .child(
                v_flex()
                    .gap(self.theme.scaled(12.0))
                    .child(self.subheading("Tones"))
                    .child(self.render_checkmark_tones_card(cx)),
            )
    }

    fn trigger_checkmark_replay(
        entity: gpui_kit::WeakEntity<Self>,
        slots: &'static [usize],
        window: &mut Window,
        cx: &mut gpui_kit::App,
    ) {
        let Some(ent) = entity.upgrade() else {
            return;
        };
        let mut was_hidden = false;
        let mut epoch = 0_u64;
        ent.update(cx, |this, cx| {
            this.lab.chk_replay_next_epoch = this.lab.chk_replay_next_epoch.wrapping_add(1);
            epoch = this.lab.chk_replay_next_epoch;
            if this.lab.chk_state.is_visible() {
                for &slot in slots {
                    this.lab.chk_replay_hidden[slot] = true;
                    this.lab.chk_replay_epochs[slot] = epoch;
                }
            } else {
                was_hidden = true;
                this.lab.chk_state = CheckmarkState::Checked;
                for &slot in slots {
                    this.lab.chk_replay_hidden[slot] = false;
                    this.lab.chk_replay_epochs[slot] = epoch;
                }
            }
            cx.notify();
        });
        if was_hidden {
            return;
        }
        window
            .spawn(cx, async move |cx| {
                // Smoothly retract (~115 ms) + brief empty beat (~150 ms) before redrawing 0 -> 1.
                cx.background_executor()
                    .timer(Duration::from_millis(265))
                    .await;
                let _ = cx.update(|_w, cx| {
                    if let Some(e) = entity.upgrade() {
                        e.update(cx, |this, cx| {
                            for &slot in slots {
                                if this.lab.chk_replay_epochs[slot] == epoch {
                                    this.lab.chk_replay_hidden[slot] = false;
                                }
                            }
                            cx.notify();
                        });
                    }
                });
            })
            .detach();
    }

    fn render_checkmark_motion_toggle(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let weak_motion = cx.entity().downgrade();
        let motion_items = [
            SegmentedItem::new("lab-chk-motion-draw", "Draw"),
            SegmentedItem::new("lab-chk-motion-scale", "Scale"),
        ];
        let motion_idx = usize::from(self.lab.chk_motion == CheckmarkMotion::ScalePop);
        segmented_control(
            &self.theme,
            SegmentedProps {
                id_prefix: "lab-chk-motion",
                size: SegmentedSize::Sm,
                items: &motion_items,
                selected: motion_idx,
                focus_handle: Some(self.lab.chk_motion_focus.clone()),
            },
            &self.lab.chk_motion_seg,
            window,
            move |idx, window, cx| {
                let next = if idx == 1 {
                    CheckmarkMotion::ScalePop
                } else {
                    CheckmarkMotion::DrawPath
                };
                let _ = weak_motion.update(cx, |this, cx| {
                    this.lab.chk_motion = next;
                    cx.notify();
                });
                Self::trigger_checkmark_replay(weak_motion.clone(), &[0, 1], window, cx);
            },
        )
    }

    fn render_checkmark_controls(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let weak_seg = cx.entity().downgrade();
        let weak_replay = cx.entity().downgrade();
        let seg_items = [
            SegmentedItem::new("lab-chk-state-hidden", "Hidden"),
            SegmentedItem::new("lab-chk-state-checked", "Checked"),
            SegmentedItem::new("lab-chk-state-indet", "Indeterminate"),
        ];
        let seg_idx = match self.lab.chk_state {
            CheckmarkState::Hidden => 0,
            CheckmarkState::Checked => 1,
            CheckmarkState::Indeterminate => 2,
        };
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(self.theme.scaled(12.0))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap(self.theme.scaled(10.0))
                    .child(segmented_control(
                        &self.theme,
                        SegmentedProps {
                            id_prefix: "lab-chk-state",
                            size: SegmentedSize::Sm,
                            items: &seg_items,
                            selected: seg_idx,
                            focus_handle: Some(self.lab.chk_state_focus.clone()),
                        },
                        &self.lab.chk_state_seg,
                        window,
                        move |idx, _w, cx| {
                            let next = match idx {
                                0 => CheckmarkState::Hidden,
                                2 => CheckmarkState::Indeterminate,
                                _ => CheckmarkState::Checked,
                            };
                            let _ = weak_seg.update(cx, |this, cx| {
                                this.lab.chk_state = next;
                                this.lab.chk_replay_next_epoch =
                                    this.lab.chk_replay_next_epoch.wrapping_add(1);
                                let ep = this.lab.chk_replay_next_epoch;
                                this.lab.chk_replay_hidden = [false; 2];
                                this.lab.chk_replay_epochs = [ep; 2];
                                cx.notify();
                            });
                        },
                    ))
                    .child(self.render_checkmark_motion_toggle(window, cx)),
            )
            .child(skra_button(
                &self.theme,
                ButtonProps::labeled("lab-chk-replay", "Replay")
                    .variant(ButtonVariant::Secondary)
                    .size(ControlSize::Sm)
                    .focus_handle(self.lab.chk_replay_focus.clone()),
                &self.lab.chk_replay_btn,
                window,
                move |_, window, cx| {
                    Self::trigger_checkmark_replay(weak_replay.clone(), &[0, 1], window, cx);
                },
            ))
    }

    fn render_checkmark_sizes_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let p = self.theme.palette;
        let weak_tile = cx.entity().downgrade();
        let effective_state = if self.lab.chk_replay_hidden[0] {
            CheckmarkState::Hidden
        } else {
            self.lab.chk_state
        };
        let sizes = [
            (CheckmarkSize::Sm, "Sm"),
            (CheckmarkSize::Md, "Md"),
            (CheckmarkSize::Lg, "Lg"),
            (CheckmarkSize::Xl, "Xl"),
        ];
        let mut row = h_flex().items_end().gap(self.theme.scaled(28.0));
        for (s_idx, (sz, sz_lbl)) in sizes.iter().enumerate() {
            let id = format!("lab-chk-size-{s_idx}");
            let props = CheckmarkProps::new(id, effective_state)
                .motion(self.lab.chk_motion)
                .size(*sz);
            row = row.child(
                v_flex()
                    .items_center()
                    .gap(self.theme.scaled(8.0))
                    .child(
                        div()
                            .w(self.theme.scaled(32.0))
                            .h(self.theme.scaled(32.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(checkmark(
                                &self.theme,
                                &props,
                                &self.lab.chk_size_states[s_idx],
                            )),
                    )
                    .child(
                        div()
                            .text_size(self.theme.scaled(12.0))
                            .text_color(p.on_surface_variant)
                            .child(*sz_lbl),
                    ),
            );
        }
        let tile = div()
            .id("lab-chk-sizes-tile")
            .relative()
            .w_full()
            .p(self.theme.scaled(20.0))
            .on_click(move |_, window, cx| {
                Self::trigger_checkmark_replay(weak_tile.clone(), &[0], window, cx);
            })
            .child(row);

        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(20.0))
            .child(
                v_flex()
                    .w_full()
                    .gap(self.theme.scaled(18.0))
                    .child(self.render_checkmark_controls(window, cx))
                    .child(self.level2_surface(14.0).w_full().child(tile)),
            )
    }

    fn render_checkmark_tones_card(&self, cx: &mut Context<Self>) -> Div {
        let p = self.theme.palette;
        let weak_tones = cx.entity().downgrade();
        let effective_state = if self.lab.chk_replay_hidden[1] {
            CheckmarkState::Hidden
        } else {
            self.lab.chk_state
        };
        let mk_tone = |id: &'static str, color: Hsla, idx: usize| {
            let props = CheckmarkProps::new(id, effective_state)
                .motion(self.lab.chk_motion)
                .size(CheckmarkSize::Lg)
                .color(color);
            div()
                .w(self.theme.scaled(24.0))
                .h(self.theme.scaled(24.0))
                .flex()
                .items_center()
                .justify_center()
                .child(checkmark(
                    &self.theme,
                    &props,
                    &self.lab.chk_tone_states[idx],
                ))
        };

        let surface_sample = |label: &'static str, glyph: Div| {
            self.level2_surface(12.0)
                .px(self.theme.scaled(16.0))
                .py(self.theme.scaled(11.0))
                .child(
                    h_flex()
                        .relative()
                        .items_center()
                        .gap(self.theme.scaled(10.0))
                        .child(glyph)
                        .child(
                            div()
                                .text_size(self.theme.scaled(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.on_surface)
                                .child(label),
                        ),
                )
        };
        let inverted_sample =
            squircle_box(SquircleStyle::filled(self.theme.scaled(12.0), p.primary))
                .px(self.theme.scaled(16.0))
                .py(self.theme.scaled(11.0))
                .child(
                    h_flex()
                        .relative()
                        .items_center()
                        .gap(self.theme.scaled(10.0))
                        .child(mk_tone("lab-chk-tone-inv", p.on_primary, 2))
                        .child(
                            div()
                                .text_size(self.theme.scaled(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.on_primary)
                                .child("Inverted"),
                        ),
                );

        self.level1_card(20.0)
            .w_full()
            .p(self.theme.scaled(20.0))
            .child(
                div()
                    .id("lab-chk-tones-row")
                    .relative()
                    .w_full()
                    .on_click(move |_, window, cx| {
                        Self::trigger_checkmark_replay(weak_tones.clone(), &[1], window, cx);
                    })
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap(self.theme.scaled(14.0))
                            .child(surface_sample(
                                "Neutral",
                                mk_tone("lab-chk-tone-neutral", p.on_surface, 0),
                            ))
                            .child(surface_sample(
                                "Success",
                                mk_tone("lab-chk-tone-success", p.success, 1),
                            ))
                            .child(inverted_sample),
                    ),
            )
    }
}
