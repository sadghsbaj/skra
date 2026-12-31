//! Rendering & interaction handlers for [`MenuController`] (`DropdownMenu`, `Select`,
//! `Flyout Submenu`, and `Morph Submenu`).

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::v_flex;
use gpui_kit::{
    Anchor, Animation, AnimationExt as _, AnyElement, Context, Div, ElementId, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, SharedString, SpringAnimation, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window, anchored, deferred, div, hsla, point, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{REDUCED_FADE_MS, ease_out_cubic, spatial_overlay};
use crate::theme::squircle::{SquircleStyle, scale_alpha, squircle_box, squircle_canvas};
use crate::ui::kbd::{KbdVariant, kbd};
use crate::ui::menu::{
    MENU_EXIT_DURATION, MenuController, MenuItem, MenuItemTone, MenuTriggerKind, MorphDirection,
    OpenGesture, SubmenuMode, first_interactive_index, last_interactive_index,
    step_interactive_index,
};
use crate::ui::{
    IconStroke, UiIcon, focus_ring_overlay, is_focus_visible, overlay_panel_style, render_icon,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowVisualState {
    Idle,
    ParentTrail,
    Active,
    Pressed,
}

/// Estimated logical height per row used for smooth `Morph Submenu` height spring targeting.
#[must_use]
fn estimate_page_height(items: &[MenuItem], has_back_header: bool) -> f32 {
    let mut h = 12.0_f32; // 6 px top + 6 px bottom outer padding
    if has_back_header {
        h += 45.0;
    }
    for item in items {
        h += match item {
            MenuItem::Action { .. } | MenuItem::Submenu { .. } => 34.0,
            MenuItem::Separator => 11.0,
            MenuItem::Header(_) => 26.0,
        };
    }
    h.min(380.0)
}

impl MenuController {
    /// Renders the menu trigger plus deferred anchored popover (and Flyout submenu if open).
    pub fn render_menu(&self, theme: &SkraTheme, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut root = div()
            .relative()
            .child(self.render_trigger(theme, window, cx));
        if self.is_open() {
            root = root.child(self.render_popover(theme, cx));
        } else if let Some(closing_epoch) = self.closing_epoch {
            root = root.child(self.render_closing_popover(theme, closing_epoch, cx));
        }
        root
    }

    fn trigger_surface_style(&self, theme: &SkraTheme) -> SquircleStyle {
        let p = theme.palette;
        let open = self.is_open();
        let hovered = self.trigger_hovered.get();
        let (bg, border) = if theme.is_high_contrast {
            (
                if open {
                    p.surface_container_high
                } else {
                    p.surface
                },
                Some((if open { p.primary } else { p.outline }, 1.5)),
            )
        } else if theme.is_dark {
            let fill_a = if open {
                0.115
            } else if hovered {
                0.088
            } else {
                0.062
            };
            (
                hsla(0.0, 0.0, 1.0, fill_a),
                open.then_some((hsla(0.0, 0.0, 1.0, 0.14), 1.0)),
            )
        } else {
            let fill_a = if open {
                0.095
            } else if hovered {
                0.072
            } else {
                0.052
            };
            (
                hsla(0.0, 0.0, 0.0, fill_a),
                open.then_some((hsla(0.0, 0.0, 0.0, 0.12), 1.0)),
            )
        };
        let mut style = SquircleStyle::filled(theme.scaled(11.0), bg);
        if let Some((bc, bw)) = border {
            style = style.with_border(bc, px(bw));
        }
        style
    }

    fn render_trigger(
        &self,
        theme: &SkraTheme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = theme.palette;
        let style = self.trigger_surface_style(theme);
        let icon = match self.kind {
            MenuTriggerKind::Dropdown => UiIcon::ChevronDown,
            MenuTriggerKind::Select => UiIcon::ChevronsUpDown,
        };
        let show_focus = is_focus_visible(&self.trigger_focus, window);
        let hov = Rc::clone(&self.trigger_hovered);
        let bounds_sink = Rc::clone(&self.trigger_bounds);

        let is_open_now = self.is_open();
        let mut trigger = div()
            .id(ElementId::from(SharedString::from(format!(
                "{}-trigger",
                self.id
            ))))
            .relative()
            .h(theme.scaled(36.0))
            .min_w(theme.scaled(168.0))
            .px(theme.scaled(13.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(theme.scaled(10.0))
            .child(squircle_canvas(style).absolute().inset_0().size_full())
            .child(
                div()
                    .text_size(theme.scaled(14.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.on_surface)
                    .child(self.resolved_trigger_label()),
            )
            .child(render_icon(
                icon,
                theme.scaled(15.0),
                IconStroke::Medium,
                p.on_surface_variant,
            ))
            .track_focus(&self.trigger_focus)
            .on_prepaint(move |b, window, _cx| {
                if bounds_sink.get() != b {
                    bounds_sink.set(b);
                    if is_open_now {
                        window.on_next_frame(|w, _cx| w.refresh());
                    }
                }
            })
            .on_hover(move |is_hov, window, _cx| {
                hov.set(*is_hov);
                window.refresh();
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_from_pointer_down(ev.position, window, cx);
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "enter" | "space" | "down" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.open_latched(window, cx);
                    }
                    "up" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.open_latched_at_end(window, cx);
                    }
                    _ => {}
                }
            }));

        if show_focus {
            trigger = trigger.child(focus_ring_overlay(theme, 11.0, false));
        }
        trigger
    }

    fn build_animated_page(&self, theme: &SkraTheme, cx: &mut Context<Self>) -> AnyElement {
        let (back_title, page_items) = self.current_page();
        let mut list = v_flex().w_full().p(theme.scaled(6.0));
        if let Some(title) = back_title {
            list = list.child(self.render_morph_back_header(theme, title, cx));
        }
        let has_leading = page_items.iter().any(|it| match it {
            MenuItem::Action { icon, checked, .. } => icon.is_some() || *checked,
            MenuItem::Submenu { icon, .. } => icon.is_some(),
            _ => false,
        }) || self.kind == MenuTriggerKind::Select;

        for (idx, item) in page_items.iter().enumerate() {
            list = list.child(self.render_menu_item(theme, idx, item, has_leading, false, cx));
        }

        if self.morph_dir == MorphDirection::None || theme.reduced_motion {
            return list.into_any_element();
        }
        let start_x = match self.morph_dir {
            MorphDirection::Forward => 16.0_f32,
            MorphDirection::Backward => -16.0_f32,
            MorphDirection::None => 0.0,
        };
        list.with_animation(
            SharedString::from(format!("{}-morph-{}", self.id, self.morph_epoch)),
            Animation::new(Duration::from_millis(160)),
            move |el, delta: f32| {
                let eased = ease_out_cubic(delta);
                el.opacity(0.15 + 0.85 * eased)
                    .left(px(start_x * (1.0 - eased)))
            },
        )
        .into_any_element()
    }

    fn popover_min_width(
        &self,
        theme: &SkraTheme,
        trigger_b: gpui_kit::Bounds<gpui_kit::Pixels>,
    ) -> f32 {
        match self.kind {
            MenuTriggerKind::Select => {
                f32::from(trigger_b.size.width).max(f32::from(theme.scaled(176.0)))
            }
            MenuTriggerKind::Dropdown => f32::from(theme.scaled(214.0)),
        }
    }

    fn render_closing_popover(
        &self,
        theme: &SkraTheme,
        closing_epoch: u64,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (back_title, page_items) = self.current_page();
        let target_h = theme.scaled(estimate_page_height(page_items, back_title.is_some()));
        let trigger_b = self.trigger_bounds.get();
        let min_w = self.popover_min_width(theme, trigger_b);
        let animated_list = self.build_animated_page(theme, cx);
        let scroll_body = div()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(animated_list);

        let panel_box = squircle_box(overlay_panel_style(theme, 14.0))
            .min_w(px(min_w))
            .max_w(theme.scaled(320.0))
            .h(target_h)
            .flex()
            .flex_col()
            .child(scroll_body);

        let reduced = theme.reduced_motion;
        let exit_dur = if reduced {
            Duration::from_millis(75)
        } else {
            MENU_EXIT_DURATION
        };
        let exit_wrapped = div().child(panel_box).with_animation(
            SharedString::from(format!("{}-close-{closing_epoch}", self.id)),
            Animation::new(exit_dur),
            move |el, d: f32| {
                let eased = ease_out_cubic(d);
                let dy = if reduced { 0.0 } else { -3.5 * eased };
                el.opacity((1.0 - eased).clamp(0.0, 1.0)).top(px(dy))
            },
        );

        deferred(
            anchored()
                .attach(trigger_b, Anchor::BottomLeft)
                .anchor(Anchor::TopLeft)
                .offset(point(px(0.0), theme.scaled(6.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(exit_wrapped),
        )
        .with_priority(10)
    }

    fn render_popover(&self, theme: &SkraTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let (back_title, page_items) = self.current_page();
        let target_h = theme.scaled(estimate_page_height(page_items, back_title.is_some()));
        let trigger_b = self.trigger_bounds.get();
        let min_w = self.popover_min_width(theme, trigger_b);
        let animated_list = self.build_animated_page(theme, cx);

        // Keep overflow clipping strictly on the inner scroll child so outer `squircle_box`
        // Gaussian shadows are NEVER clipped into a rectangle!
        let scroll_body = div()
            .id(ElementId::from(SharedString::from(format!(
                "{}-scroll",
                self.id
            ))))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(animated_list);

        let panel_box = squircle_box(overlay_panel_style(theme, 14.0))
            .id(ElementId::from(SharedString::from(format!(
                "{}-panel",
                self.id
            ))))
            .min_w(px(min_w))
            .max_w(theme.scaled(320.0))
            .flex()
            .flex_col()
            .occlude()
            .track_focus(&self.menu_focus)
            .on_key_down(cx.listener(Self::handle_menu_key_down))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev, _window, _cx| {
                    this.latch_if_press_hold();
                }),
            )
            .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                let in_flyout = this.flyout_idx.is_some()
                    && this.flyout_panel_bounds.get().contains(&ev.position);
                if this.trigger_bounds.get().contains(&ev.position) || in_flyout {
                    return;
                }
                this.close(false, window, cx);
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                    let in_flyout = this.flyout_idx.is_some()
                        && this.flyout_panel_bounds.get().contains(&ev.position);
                    if in_flyout {
                        return;
                    }
                    this.handle_pointer_up_outside(ev.position, window, cx);
                }),
            )
            .child(scroll_body)
            .test_support()
            .with_spring(
                SharedString::from(format!("{}-panel-h", self.id)),
                SpringAnimation::new(spatial_overlay())
                    .to(target_h)
                    .with_epsilon(0.25),
                gpui_kit::Styled::h,
            );

        let reduced = theme.reduced_motion;
        let open_dur = if reduced {
            Duration::from_millis(REDUCED_FADE_MS)
        } else {
            Duration::from_millis(130)
        };
        let open_wrapped = div().child(panel_box).with_animation(
            SharedString::from(format!("{}-open-{}", self.id, self.open_epoch)),
            Animation::new(open_dur),
            move |el, d: f32| {
                let eased = ease_out_cubic(d);
                let dy = if reduced { 0.0 } else { -5.0 * (1.0 - eased) };
                el.opacity(0.15 + 0.85 * eased).top(px(dy))
            },
        );

        let mut overlay = div().child(
            deferred(
                anchored()
                    .attach(trigger_b, Anchor::BottomLeft)
                    .anchor(Anchor::TopLeft)
                    .offset(point(px(0.0), theme.scaled(6.0)))
                    .snap_to_window_with_margin(px(8.0))
                    .child(open_wrapped),
            )
            .with_priority(10),
        );
        if let Some(sub_items) = self.flyout_items() {
            overlay = overlay.child(self.render_flyout_panel(theme, sub_items, cx));
        }
        overlay
    }

    fn morph_back_header_style(theme: &SkraTheme, hovered: bool, pressed: bool) -> SquircleStyle {
        let p = theme.palette;
        let bg = if theme.is_high_contrast {
            if hovered || pressed {
                p.surface_container_highest
            } else {
                hsla(0.0, 0.0, 0.0, 0.0)
            }
        } else if theme.is_dark {
            hsla(
                0.0,
                0.0,
                1.0,
                if pressed {
                    0.125
                } else if hovered {
                    0.075
                } else {
                    0.0
                },
            )
        } else {
            hsla(
                0.0,
                0.0,
                0.0,
                if pressed {
                    0.095
                } else if hovered {
                    0.055
                } else {
                    0.0
                },
            )
        };
        let mut style = SquircleStyle::filled(theme.scaled(9.0), bg);
        if theme.is_high_contrast && (hovered || pressed) {
            style = style.with_border(p.outline, px(1.0));
        }
        if pressed && !theme.is_high_contrast && !theme.reduced_motion {
            style = style.with_inset(px(0.5));
        }
        style
    }

    fn render_morph_back_header(
        &self,
        theme: &SkraTheme,
        title: &SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = theme.palette;
        let hovered = self.back_hovered.get();
        let pressed = self.back_pressed.get();
        let style = Self::morph_back_header_style(theme, hovered, pressed);
        let sep_color = if theme.is_high_contrast {
            p.outline_variant
        } else if theme.is_dark {
            hsla(0.0, 0.0, 1.0, 0.11)
        } else {
            hsla(0.0, 0.0, 0.0, 0.09)
        };
        let chevron_color = if hovered || pressed {
            p.on_surface
        } else {
            p.on_surface_variant
        };
        let chevron_nudge = if theme.reduced_motion {
            0.0
        } else if pressed {
            -3.0
        } else if hovered {
            -2.0
        } else {
            0.0
        };

        let hov = Rc::clone(&self.back_hovered);
        let prs_d = Rc::clone(&self.back_pressed);
        let prs_u = Rc::clone(&self.back_pressed);
        let prs_o = Rc::clone(&self.back_pressed);

        v_flex()
            .w_full()
            .child(
                squircle_box(style)
                    .id(ElementId::from(SharedString::from(format!(
                        "{}-morph-back",
                        self.id
                    ))))
                    .w_full()
                    .h(theme.scaled(34.0))
                    .px(theme.scaled(10.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(theme.scaled(8.0))
                    .on_hover(cx.listener(move |this, is_hov, window, cx| {
                        hov.set(*is_hov);
                        if *is_hov && this.highlighted.is_some() {
                            this.highlighted = None;
                            cx.notify();
                        } else {
                            window.refresh();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, move |_ev, window, _cx| {
                        prs_d.set(true);
                        window.refresh();
                    })
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _window, cx| {
                            prs_u.set(false);
                            cx.stop_propagation();
                            this.pop_morph(cx);
                        }),
                    )
                    .on_mouse_up_out(MouseButton::Left, move |_ev, window, _cx| {
                        if prs_o.replace(false) {
                            window.refresh();
                        }
                    })
                    .child(
                        div()
                            .relative()
                            .left(theme.scaled(chevron_nudge))
                            .child(render_icon(
                                UiIcon::ChevronLeft,
                                theme.scaled(15.0),
                                IconStroke::Semibold,
                                chevron_color,
                            )),
                    )
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(theme.scaled(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.on_surface)
                            .child(title.clone()),
                    )
                    .test_support(),
            )
            .child(
                div()
                    .w_full()
                    .px(theme.scaled(4.0))
                    .py(theme.scaled(5.0))
                    .child(div().w_full().h(px(1.0)).bg(sep_color)),
            )
    }

    fn render_flyout_panel(
        &self,
        theme: &SkraTheme,
        sub_items: &[MenuItem],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let fly_idx = self.flyout_idx.unwrap_or(0);
        let row_b = self
            .flyout_row_bounds
            .borrow()
            .get(&fly_idx)
            .copied()
            .unwrap_or_else(|| self.trigger_bounds.get());
        let has_leading = sub_items.iter().any(|it| match it {
            MenuItem::Action { icon, checked, .. } => icon.is_some() || *checked,
            MenuItem::Submenu { icon, .. } => icon.is_some(),
            _ => false,
        });
        let mut list = v_flex().w_full().p(theme.scaled(6.0));
        for (idx, item) in sub_items.iter().enumerate() {
            list = list.child(self.render_menu_item(theme, idx, item, has_leading, true, cx));
        }

        let bounds_sink = Rc::clone(&self.flyout_panel_bounds);
        let reduced = theme.reduced_motion;
        let dur = if reduced {
            Duration::from_millis(REDUCED_FADE_MS)
        } else {
            Duration::from_millis(120)
        };
        let flyout_scroll = div()
            .id(ElementId::from(SharedString::from(format!(
                "{}-flyout-scroll",
                self.id
            ))))
            .w_full()
            .max_h(theme.scaled(360.0))
            .overflow_y_scroll()
            .child(list);

        let panel = squircle_box(overlay_panel_style(theme, 14.0))
            .id(ElementId::from(SharedString::from(format!(
                "{}-flyout",
                self.id
            ))))
            .min_w(theme.scaled(144.0))
            .max_w(theme.scaled(280.0))
            .occlude()
            .on_prepaint(move |b, _window, _cx| {
                bounds_sink.set(b);
            })
            .on_hover(cx.listener(|this, is_hov, _window, _cx| {
                if *is_hov {
                    this.cancel_flyout_close();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev, _window, _cx| {
                    this.latch_if_press_hold();
                }),
            )
            .child(flyout_scroll)
            .with_animation(
                SharedString::from(format!("{}-fly-in-{fly_idx}", self.id)),
                Animation::new(dur),
                move |el, d: f32| {
                    let eased = ease_out_cubic(d);
                    let dx = if reduced { 0.0 } else { -5.0 * (1.0 - eased) };
                    el.opacity(0.15 + 0.85 * eased).left(px(dx))
                },
            );

        deferred(
            anchored()
                .attach(row_b, Anchor::TopRight)
                .anchor(Anchor::TopLeft)
                .offset(point(px(-2.0), px(-5.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(panel),
        )
        .with_priority(20)
    }

    fn render_menu_item(
        &self,
        theme: &SkraTheme,
        idx: usize,
        item: &MenuItem,
        reserve_leading: bool,
        in_flyout: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = theme.palette;
        match item {
            MenuItem::Separator => {
                let c = if theme.is_high_contrast {
                    p.outline_variant
                } else if theme.is_dark {
                    hsla(0.0, 0.0, 1.0, 0.11)
                } else {
                    hsla(0.0, 0.0, 0.0, 0.09)
                };
                div()
                    .w_full()
                    .px(theme.scaled(4.0))
                    .py(theme.scaled(5.0))
                    .child(div().w_full().h(px(1.0)).bg(c))
                    .into_any_element()
            }
            MenuItem::Header(title) => div()
                .w_full()
                .h(theme.scaled(26.0))
                .px(theme.scaled(10.0))
                .pt(theme.scaled(5.0))
                .whitespace_nowrap()
                .text_size(theme.scaled(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(scale_alpha(p.on_surface_variant, 0.72))
                .child(title.clone())
                .into_any_element(),
            MenuItem::Action { .. } => {
                self.render_action_row(theme, idx, item, reserve_leading, in_flyout, cx)
            }
            MenuItem::Submenu { .. } => {
                self.render_submenu_row(theme, idx, item, reserve_leading, in_flyout, cx)
            }
        }
    }

    fn render_action_row(
        &self,
        theme: &SkraTheme,
        idx: usize,
        item: &MenuItem,
        reserve_leading: bool,
        in_flyout: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let MenuItem::Action {
            id,
            label,
            shortcut,
            icon,
            tone,
            checked,
            disabled,
        } = item
        else {
            return div().into_any_element();
        };
        let is_selected = *checked
            || (self.kind == MenuTriggerKind::Select && self.selected_id.as_ref() == Some(id));
        let active = if in_flyout {
            self.flyout_highlighted == Some(idx)
        } else {
            self.highlighted == Some(idx)
        } && !*disabled;
        let pressed = !*disabled && self.pressed_item.get() == Some((in_flyout, idx));
        let row_state = if pressed {
            RowVisualState::Pressed
        } else if active {
            RowVisualState::Active
        } else {
            RowVisualState::Idle
        };

        let (label_fg, icon_fg) = Self::item_colors(theme, *tone, active, *disabled);
        let mut row = self.item_row_shell(theme, idx, row_state, in_flyout);
        if reserve_leading {
            let lead_icon = if is_selected {
                Some(UiIcon::Check)
            } else {
                *icon
            };
            row = row.child(Self::render_leading_slot(theme, lead_icon, icon_fg));
        }
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme.scaled(14.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(label_fg)
                .child(label.clone()),
        );
        if let Some(sc) = shortcut {
            row = row.child(div().pl(theme.scaled(22.0)).child(kbd(
                theme,
                sc,
                KbdVariant::Menu,
                *disabled,
            )));
        }
        if !*disabled {
            let action_id = id.clone();
            let prs_d = Rc::clone(&self.pressed_item);
            let prs_u = Rc::clone(&self.pressed_item);
            let prs_o = Rc::clone(&self.pressed_item);
            row = row
                .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, window, cx| {
                    this.on_item_pointer_move(idx, in_flyout, ev.dragging(), None, window, cx);
                }))
                .on_mouse_down(MouseButton::Left, move |_ev, window, cx| {
                    cx.stop_propagation();
                    prs_d.set(Some((in_flyout, idx)));
                    window.refresh();
                })
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _ev, window, cx| {
                        prs_u.set(None);
                        cx.stop_propagation();
                        this.commit_action(&action_id, false, window, cx);
                    }),
                )
                .on_mouse_up_out(MouseButton::Left, move |_ev, window, _cx| {
                    if prs_o.get() == Some((in_flyout, idx)) {
                        prs_o.set(None);
                        window.refresh();
                    }
                });
        }
        row.into_any_element()
    }

    fn render_submenu_row(
        &self,
        theme: &SkraTheme,
        idx: usize,
        item: &MenuItem,
        reserve_leading: bool,
        in_flyout: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let MenuItem::Submenu {
            label,
            icon,
            mode,
            disabled,
            ..
        } = item
        else {
            return div().into_any_element();
        };
        let is_flyout_parent = !in_flyout && self.flyout_idx == Some(idx);
        let flyout_has_focus = is_flyout_parent && self.flyout_highlighted.is_some();
        let active = if in_flyout {
            self.flyout_highlighted == Some(idx)
        } else {
            self.highlighted == Some(idx) && !flyout_has_focus
        } && !*disabled;
        // Subtle parent trail ONLY when pointer/keyboard is actively inside this row's flyout.
        let parent_trail = flyout_has_focus && self.highlighted == Some(idx) && !*disabled;
        let pressed = !*disabled && self.pressed_item.get() == Some((in_flyout, idx));
        let row_state = if pressed {
            RowVisualState::Pressed
        } else if active {
            RowVisualState::Active
        } else if parent_trail {
            RowVisualState::ParentTrail
        } else {
            RowVisualState::Idle
        };

        let (label_fg, icon_fg) = Self::item_colors(
            theme,
            MenuItemTone::Default,
            active || parent_trail,
            *disabled,
        );
        let mut row = self.item_row_shell(theme, idx, row_state, in_flyout);
        if reserve_leading {
            row = row.child(Self::render_leading_slot(theme, *icon, icon_fg));
        }
        row = row
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pr(theme.scaled(14.0))
                    .text_size(theme.scaled(14.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(label_fg)
                    .child(label.clone()),
            )
            .child(render_icon(
                UiIcon::ChevronRight,
                theme.scaled(14.0),
                IconStroke::Medium,
                if active || parent_trail {
                    theme.palette.on_surface
                } else {
                    scale_alpha(theme.palette.on_surface_variant, 0.78)
                },
            ));

        if !*disabled && !in_flyout {
            row = self.attach_submenu_pointer(row, idx, *mode, cx);
        }
        row.into_any_element()
    }

    fn attach_submenu_pointer(
        &self,
        row: Stateful<Div>,
        idx: usize,
        sub_mode: SubmenuMode,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let sink = Rc::clone(&self.flyout_row_bounds);
        let is_this_flyout_open = sub_mode == SubmenuMode::Flyout && self.flyout_idx == Some(idx);
        let prs_d = Rc::clone(&self.pressed_item);
        let prs_u = Rc::clone(&self.pressed_item);
        let prs_o = Rc::clone(&self.pressed_item);

        row.on_prepaint(move |b, window, _cx| {
            if sub_mode == SubmenuMode::Flyout {
                let mut map = sink.borrow_mut();
                let prev = map.insert(idx, b);
                if is_this_flyout_open && prev != Some(b) {
                    window.on_next_frame(|w, _cx| w.refresh());
                }
            }
        })
        .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, window, cx| {
            this.on_item_pointer_move(idx, false, ev.dragging(), Some(sub_mode), window, cx);
        }))
        .on_mouse_down(MouseButton::Left, move |_ev, window, cx| {
            cx.stop_propagation();
            prs_d.set(Some((false, idx)));
            window.refresh();
        })
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _ev, _window, cx| {
                prs_u.set(None);
                cx.stop_propagation();
                this.latch_if_press_hold();
                match sub_mode {
                    SubmenuMode::Morph => {
                        this.push_morph(idx, cx);
                    }
                    SubmenuMode::Flyout => {
                        this.open_flyout(idx, cx);
                    }
                }
            }),
        )
        .on_mouse_up_out(MouseButton::Left, move |_ev, window, _cx| {
            if prs_o.get() == Some((false, idx)) {
                prs_o.set(None);
                window.refresh();
            }
        })
    }

    /// Resolves `(label_color, icon_color)` for a menu item.
    ///
    /// Destructive items avoid tinted red soft-backgrounds: idle shows a crisp red icon with
    /// calm neutral text, and hovering promotes both label and icon to full `error` red over a
    /// standard neutral hover surface.
    fn item_colors(
        theme: &SkraTheme,
        tone: MenuItemTone,
        active: bool,
        disabled: bool,
    ) -> (gpui_kit::Hsla, gpui_kit::Hsla) {
        let p = theme.palette;
        let (label, icon) = match tone {
            MenuItemTone::Default => (
                p.on_surface,
                if active {
                    p.on_surface
                } else {
                    p.on_surface_variant
                },
            ),
            MenuItemTone::Destructive => {
                if active {
                    (p.error, p.error)
                } else {
                    (p.on_surface, p.on_surface_variant)
                }
            }
        };
        if disabled {
            let dim = if theme.is_high_contrast { 0.55 } else { 0.42 };
            (scale_alpha(label, dim), scale_alpha(icon, dim))
        } else {
            (label, icon)
        }
    }

    fn item_row_shell(
        &self,
        theme: &SkraTheme,
        idx: usize,
        state: RowVisualState,
        in_flyout: bool,
    ) -> Stateful<Div> {
        let p = theme.palette;
        let bg = if state == RowVisualState::Idle {
            hsla(0.0, 0.0, 0.0, 0.0)
        } else if theme.is_high_contrast {
            p.surface_container_highest
        } else if theme.is_dark {
            let alpha = match state {
                RowVisualState::Pressed => 0.135,
                RowVisualState::Active => 0.088,
                RowVisualState::ParentTrail => 0.044,
                RowVisualState::Idle => 0.0,
            };
            hsla(0.0, 0.0, 1.0, alpha)
        } else {
            let alpha = match state {
                RowVisualState::Pressed => 0.098,
                RowVisualState::Active => 0.062,
                RowVisualState::ParentTrail => 0.032,
                RowVisualState::Idle => 0.0,
            };
            hsla(0.0, 0.0, 0.0, alpha)
        };

        let mut style = SquircleStyle::filled(theme.scaled(8.5), bg);
        if matches!(state, RowVisualState::Active | RowVisualState::Pressed)
            && theme.is_high_contrast
        {
            style = style.with_border(p.outline, px(1.0));
        }
        if state == RowVisualState::Pressed && !theme.is_high_contrast && !theme.reduced_motion {
            style = style.with_inset(px(0.5));
        }

        let item_id = if in_flyout {
            format!("{}-fly-item-{idx}", self.id)
        } else {
            format!("{}-item-{idx}", self.id)
        };

        squircle_box(style)
            .id(ElementId::from(SharedString::from(item_id)))
            .w_full()
            .h(theme.scaled(34.0))
            .px(theme.scaled(10.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(theme.scaled(10.0))
    }

    fn render_leading_slot(theme: &SkraTheme, icon: Option<UiIcon>, color: gpui_kit::Hsla) -> Div {
        let slot = div()
            .w(theme.scaled(16.0))
            .h(theme.scaled(16.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center();
        match icon {
            Some(ic) => slot.child(render_icon(
                ic,
                theme.scaled(15.0),
                IconStroke::Medium,
                color,
            )),
            None => slot,
        }
    }

    fn on_item_pointer_move(
        &mut self,
        idx: usize,
        in_flyout: bool,
        dragging: bool,
        submenu_mode: Option<SubmenuMode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dragging
            && let OpenGesture::PressHold {
                ref mut entered_item,
                ..
            } = self.gesture
        {
            *entered_item = true;
        }
        let mut changed = false;
        if in_flyout {
            self.cancel_flyout_close();
            if self.highlighted != self.flyout_idx {
                self.highlighted = self.flyout_idx;
                changed = true;
            }
            if self.flyout_highlighted != Some(idx) {
                self.flyout_highlighted = Some(idx);
                changed = true;
            }
        } else {
            if self.highlighted != Some(idx) {
                self.highlighted = Some(idx);
                changed = true;
            }
            if self.flyout_idx != Some(idx) && self.flyout_highlighted.is_some() {
                self.flyout_highlighted = None;
                changed = true;
            }
            if submenu_mode == Some(SubmenuMode::Flyout) {
                self.open_flyout(idx, cx);
                return;
            } else if self.flyout_idx.is_some() {
                self.schedule_flyout_close(window, cx);
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn handle_menu_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev.keystroke.key.as_str() {
            "escape" => {
                if self.handle_escape(window, cx) {
                    cx.stop_propagation();
                    window.prevent_default();
                }
            }
            "tab" => {
                self.close(true, window, cx);
                cx.stop_propagation();
                window.prevent_default();
            }
            "home" => {
                if let Some(sub) = self.flyout_items() {
                    self.flyout_highlighted = first_interactive_index(sub);
                } else {
                    self.highlighted = first_interactive_index(self.current_page_items());
                }
                cx.stop_propagation();
                window.prevent_default();
                cx.notify();
            }
            "end" => {
                if let Some(sub) = self.flyout_items() {
                    self.flyout_highlighted = last_interactive_index(sub);
                } else {
                    self.highlighted = last_interactive_index(self.current_page_items());
                }
                cx.stop_propagation();
                window.prevent_default();
                cx.notify();
            }
            "down" | "up" => {
                let delta = if ev.keystroke.key == "down" { 1 } else { -1 };
                if let Some(sub) = self.flyout_items() {
                    self.flyout_highlighted =
                        step_interactive_index(sub, self.flyout_highlighted, delta);
                } else {
                    self.highlighted =
                        step_interactive_index(self.current_page_items(), self.highlighted, delta);
                }
                cx.stop_propagation();
                window.prevent_default();
                cx.notify();
            }
            "right" => {
                if self.flyout_idx.is_none()
                    && let Some(idx) = self.highlighted
                    && let Some(MenuItem::Submenu {
                        mode,
                        disabled: false,
                        ..
                    }) = self.current_page_items().get(idx).cloned()
                {
                    match mode {
                        SubmenuMode::Flyout => self.open_flyout(idx, cx),
                        SubmenuMode::Morph => {
                            self.push_morph(idx, cx);
                        }
                    }
                    cx.stop_propagation();
                    window.prevent_default();
                }
            }
            "left" | "backspace" => {
                if self.flyout_idx.is_some() {
                    self.clear_flyout();
                    cx.stop_propagation();
                    window.prevent_default();
                    cx.notify();
                } else if self.pop_morph(cx) {
                    cx.stop_propagation();
                    window.prevent_default();
                }
            }
            "enter" | "space" => {
                cx.stop_propagation();
                window.prevent_default();
                self.activate_highlighted(window, cx);
            }
            _ => {}
        }
    }

    fn activate_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sub) = self.flyout_items()
            && let Some(idx) = self.flyout_highlighted
            && let Some(MenuItem::Action {
                id,
                disabled: false,
                ..
            }) = sub.get(idx).cloned()
        {
            self.commit_action(&id, true, window, cx);
            return;
        }

        if let Some(idx) = self.highlighted {
            match self.current_page_items().get(idx).cloned() {
                Some(MenuItem::Action {
                    id,
                    disabled: false,
                    ..
                }) => self.commit_action(&id, true, window, cx),
                Some(MenuItem::Submenu {
                    mode: SubmenuMode::Morph,
                    disabled: false,
                    ..
                }) => {
                    self.push_morph(idx, cx);
                }
                Some(MenuItem::Submenu {
                    mode: SubmenuMode::Flyout,
                    disabled: false,
                    ..
                }) => self.open_flyout(idx, cx),
                _ => {}
            }
        }
    }
}
