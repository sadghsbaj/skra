//! Animated `SegmentedControl` primitive with a calm soft-neutral sliding spring pill.
//!
//! - Concentric `n = 4.0` super-ellipse geometry (`r_track = r_pill + padding`).
//! - Never uses inverted `primary` glare on the sliding pill — text polarity stays constant
//!   so there is zero contrast flash mid-flight.
//! - Animates both `left` and `width` via `motion::spatial_control()` (`k = 560, ζ = 0.84`)
//!   across variable-width items measured cleanly via `on_children_prepainted`.
//! - Full keyboard navigation (`ArrowLeft`, `ArrowRight`, `Home`, `End`) and `focus_visible`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    AnimationExt as _, App, Bounds, ElementId, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, SharedString, SpringAnimation,
    SpringPlayback, StatefulInteractiveElement as _, Styled as _, Window, div, hsla, px,
};

use crate::theme::SkraTheme;
use crate::theme::motion::{effects_transition, spatial_control};
use crate::theme::squircle::{
    DEFAULT_SQUIRCLE_EXPONENT, ShadowElevation, SquircleStyle, lerp_rgba, scale_alpha, squircle_box,
};
use crate::ui::{focus_ring_overlay_custom, is_focus_visible};

/// Sizing tiers for [`segmented_control`] aligned flush with [`crate::ui::ControlSize`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SegmentedSize {
    /// Compact (`28 px` track, `24 px` pill, `9 / 7 px` concentric radii).
    Sm,
    /// Standard (`36 px` track, `30 px` pill, `12 / 9 px` concentric radii).
    #[default]
    Md,
}

impl SegmentedSize {
    #[must_use]
    const fn track_h(self) -> f32 {
        match self {
            Self::Sm => 28.0,
            Self::Md => 36.0,
        }
    }

    #[must_use]
    const fn pad(self) -> f32 {
        match self {
            Self::Sm => 2.0,
            Self::Md => 3.0,
        }
    }

    #[must_use]
    const fn track_r(self) -> f32 {
        match self {
            Self::Sm => 9.0,
            Self::Md => 12.0,
        }
    }

    #[must_use]
    const fn pill_r(self) -> f32 {
        match self {
            Self::Sm => 7.0,
            Self::Md => 9.0,
        }
    }

    #[must_use]
    const fn item_px(self) -> f32 {
        match self {
            Self::Sm => 10.0,
            Self::Md => 14.0,
        }
    }

    #[must_use]
    const fn font_px(self) -> f32 {
        match self {
            Self::Sm => 14.0,
            Self::Md => 15.0,
        }
    }
}

/// Single selectable option inside a [`segmented_control`].
#[derive(Clone, Debug)]
pub struct SegmentedItem {
    /// Stable element ID for deterministic tests.
    pub id: ElementId,
    /// Display label.
    pub label: SharedString,
    /// Whether this item is non-interactive.
    pub disabled: bool,
}

impl SegmentedItem {
    /// Creates an enabled [`SegmentedItem`].
    #[must_use]
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
        }
    }
}

/// Cached layout measurements for smooth sliding-pill spring transitions.
#[derive(Clone, Debug, Default)]
pub struct SegmentedMeasureState {
    item_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    hovered_idx: Rc<RefCell<Option<usize>>>,
}

impl SegmentedMeasureState {
    /// Creates empty measurement state for a [`segmented_control`] instance.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes `(left_offset, width)` of `selected` relative to the first item's left edge.
    #[must_use]
    pub fn pill_geometry(&self, selected: usize) -> Option<(Pixels, Pixels)> {
        let guard = self.item_bounds.borrow();
        let first = guard.first()?;
        let target = guard.get(selected)?;
        let left = (f32::from(target.origin.x) - f32::from(first.origin.x)).max(0.0);
        let width = f32::from(target.size.width);
        if left.is_finite() && width.is_finite() && width > 1.0 {
            Some((px(left), px(width)))
        } else {
            None
        }
    }
}

/// Pure keyboard step helper for [`segmented_control`] (skips disabled items).
#[must_use]
pub fn next_enabled_segment(
    items: &[SegmentedItem],
    current: usize,
    delta: isize,
) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let len = items.len();
    let clamped = current.min(len.saturating_sub(1));
    for step in 1..=len {
        let candidate = if delta >= 0 {
            (clamped + step) % len
        } else {
            (clamped + len - (step % len)) % len
        };
        if items.get(candidate).is_some_and(|it| !it.disabled) {
            return Some(candidate);
        }
    }
    None
}

/// Configuration for [`segmented_control`].
pub struct SegmentedProps<'a> {
    /// Stable ID prefix for the track and sliding pill springs.
    pub id_prefix: &'static str,
    /// Compact `Sm` or standard `Md` size.
    pub size: SegmentedSize,
    /// Selectable items.
    pub items: &'a [SegmentedItem],
    /// Currently selected item index.
    pub selected: usize,
    /// Optional keyboard [`FocusHandle`].
    pub focus_handle: Option<FocusHandle>,
}

#[must_use]
fn segmented_styles(theme: &SkraTheme, size: SegmentedSize) -> (SquircleStyle, SquircleStyle) {
    let p = theme.palette;
    let hc = theme.is_high_contrast;
    let dark = theme.is_dark;
    let track_bg = if hc {
        p.surface_container
    } else if dark {
        hsla(0.0, 0.0, 1.0, 0.052)
    } else {
        hsla(0.0, 0.0, 0.0, 0.052)
    };
    let mut track = SquircleStyle::filled(theme.scaled(size.track_r()), track_bg);
    if hc {
        track = track.with_border(p.outline_variant, px(1.0));
    }
    let pill = if hc {
        SquircleStyle::filled(theme.scaled(size.pill_r()), p.surface_container_highest)
            .with_border(p.outline, px(1.5))
    } else if dark {
        SquircleStyle::filled(theme.scaled(size.pill_r()), hsla(0.0, 0.0, 1.0, 0.12))
            .with_elevation_shadow(ShadowElevation::Micro, hsla(0.0, 0.0, 0.0, 0.30))
    } else {
        SquircleStyle::filled(theme.scaled(size.pill_r()), p.surface_bright)
            .with_elevation_shadow(ShadowElevation::Micro, hsla(0.0, 0.0, 0.0, 0.12))
            .with_border(hsla(0.0, 0.0, 0.0, 0.04), px(0.5))
    };
    (track, pill)
}

type SegSelectFn = Rc<dyn Fn(usize, &mut Window, &mut App)>;

fn build_segmented_row(
    theme: &SkraTheme,
    props: &SegmentedProps<'_>,
    pill_style: SquircleStyle,
    has_measured: bool,
    show_focus: bool,
    measure: &SegmentedMeasureState,
    on_select: &SegSelectFn,
) -> gpui_kit::Div {
    let p = theme.palette;
    let hovered_now = *measure.hovered_idx.borrow();
    let fx_playback = if theme.reduced_motion || theme.is_high_contrast {
        SpringPlayback::Completed
    } else {
        SpringPlayback::Running
    };
    let mut row = h_flex().relative().h_full().items_center();

    for (idx, item) in props.items.iter().enumerate() {
        let active = idx == props.selected;
        let hovered = hovered_now == Some(idx) && !item.disabled;
        let fg_target: f32 = if item.disabled {
            0.0
        } else if active {
            1.0
        } else if hovered {
            0.55
        } else {
            0.0
        };
        let base_fg = if item.disabled {
            scale_alpha(p.on_surface_variant, 0.42)
        } else {
            p.on_surface_variant
        };
        let active_fg = p.on_surface;

        let mut cell = if active && !has_measured {
            let mut fallback_pill = squircle_box(pill_style);
            if show_focus {
                let focus_gap = match props.size {
                    SegmentedSize::Sm => 1.0,
                    SegmentedSize::Md => 1.5,
                };
                fallback_pill = fallback_pill.child(focus_ring_overlay_custom(
                    theme,
                    props.size.pill_r(),
                    DEFAULT_SQUIRCLE_EXPONENT,
                    focus_gap,
                    false,
                ));
            }
            fallback_pill
        } else {
            div()
        }
        .id(item.id.clone())
        .h_full()
        .px(theme.scaled(props.size.item_px()))
        .flex()
        .items_center()
        .justify_center()
        .text_size(theme.scaled(props.size.font_px()))
        .font_weight(FontWeight::MEDIUM)
        .child(item.label.clone());

        if !item.disabled {
            let hov_ref = Rc::clone(&measure.hovered_idx);
            let cb = Rc::clone(on_select);
            cell = cell
                .on_hover(move |is_hov, window, _cx| {
                    let mut guard = hov_ref.borrow_mut();
                    if *is_hov {
                        *guard = Some(idx);
                    } else if *guard == Some(idx) {
                        *guard = None;
                    }
                    drop(guard);
                    window.refresh();
                })
                .on_click(move |_ev, window, cx| {
                    cb(idx, window, cx);
                });
        }
        let animated_cell = cell.with_spring(
            SharedString::from(format!("{}-seg-fg-{idx}", props.id_prefix)),
            SpringAnimation::new(effects_transition())
                .to(fg_target)
                .with_epsilon(0.005)
                .playback(fx_playback),
            move |el, t: f32| el.text_color(lerp_rgba(base_fg, active_fg, t.clamp(0.0, 1.0))),
        );
        row = row.child(animated_cell);
    }

    let bounds_sink = Rc::clone(&measure.item_bounds);
    row.on_children_prepainted(move |children_bounds, window, _cx| {
        let mut guard = bounds_sink.borrow_mut();
        if *guard != children_bounds {
            *guard = children_bounds;
            drop(guard);
            window.on_next_frame(|window, _cx| window.refresh());
        }
    })
}

/// Renders an animated `SegmentedControl` with a calm soft-neutral sliding pill.
pub fn segmented_control(
    theme: &SkraTheme,
    props: SegmentedProps<'_>,
    measure: &SegmentedMeasureState,
    window: &Window,
    on_select: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> gpui_kit::AnyElement {
    let on_select: SegSelectFn = Rc::new(on_select);
    let (track_style, pill_style) = segmented_styles(theme, props.size);
    let pill_geom = if props.selected < props.items.len() {
        measure.pill_geometry(props.selected)
    } else {
        None
    };

    let show_focus = props
        .focus_handle
        .as_ref()
        .is_some_and(|fh| is_focus_visible(fh, window));
    let pill_focus_gap = match props.size {
        SegmentedSize::Sm => 1.0,
        SegmentedSize::Md => 1.5,
    };

    let mut inner = div().relative().h_full().flex().items_center();
    if let Some((pill_left, pill_w)) = pill_geom {
        let mut pill_box = squircle_box(pill_style).h_full();
        if show_focus {
            pill_box = pill_box.child(focus_ring_overlay_custom(
                theme,
                props.size.pill_r(),
                DEFAULT_SQUIRCLE_EXPONENT,
                pill_focus_gap,
                false,
            ));
        }
        let inner_pill = pill_box.with_spring(
            SharedString::from(format!("{}-pill-w", props.id_prefix)),
            SpringAnimation::new(spatial_control())
                .to(pill_w)
                .with_epsilon(0.15),
            gpui_kit::Styled::w,
        );
        let sliding_pill = div()
            .absolute()
            .top_0()
            .h_full()
            .child(inner_pill)
            .with_spring(
                SharedString::from(format!("{}-pill-x", props.id_prefix)),
                SpringAnimation::new(spatial_control())
                    .to(pill_left)
                    .with_epsilon(0.15),
                gpui_kit::Styled::left,
            );
        inner = inner.child(sliding_pill);
    }

    inner = inner.child(build_segmented_row(
        theme,
        &props,
        pill_style,
        pill_geom.is_some(),
        show_focus,
        measure,
        &on_select,
    ));

    let mut root = squircle_box(track_style)
        .id(SharedString::from(format!("{}-track", props.id_prefix)))
        .h(theme.scaled(props.size.track_h()))
        .p(theme.scaled(props.size.pad()))
        .flex()
        .items_center()
        .child(inner);

    if let Some(fh) = props.focus_handle {
        let items_owned = props.items.to_vec();
        let selected = props.selected;
        root = root.track_focus(&fh.tab_stop(true)).on_key_down(
            move |ev: &KeyDownEvent, window, cx| {
                let is_nav = matches!(
                    ev.keystroke.key.as_str(),
                    "left" | "right" | "up" | "down" | "home" | "end" | "space"
                );
                if !is_nav {
                    return;
                }
                cx.stop_propagation();
                window.prevent_default();
                let next = match ev.keystroke.key.as_str() {
                    "left" | "up" => next_enabled_segment(&items_owned, selected, -1),
                    "right" | "down" => next_enabled_segment(&items_owned, selected, 1),
                    "home" => items_owned.iter().position(|it| !it.disabled),
                    "end" => items_owned.iter().rposition(|it| !it.disabled),
                    _ => None,
                };
                if let Some(target) = next
                    && target != selected
                {
                    on_select(target, window, cx);
                }
            },
        );
    }
    root.test_support().into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_segment_navigation_wraps_and_skips_disabled() {
        let mut items = vec![
            SegmentedItem::new("a", "A"),
            SegmentedItem::new("b", "B"),
            SegmentedItem::new("c", "C"),
        ];
        items[1].disabled = true;
        assert_eq!(next_enabled_segment(&items, 0, 1), Some(2));
        assert_eq!(next_enabled_segment(&items, 2, 1), Some(0));
        assert_eq!(next_enabled_segment(&items, 0, -1), Some(2));
        assert_eq!(next_enabled_segment(&[], 0, 1), None);
        for item in &mut items {
            item.disabled = true;
        }
        assert_eq!(next_enabled_segment(&items, 0, 1), None);
    }
}
