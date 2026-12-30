//! Pure mathematical 12-column dashboard grid layout, collision resolution, vertical
//! gravity compaction, live drag/resize previews, and responsive viewport reflow.
//!
//! Guarantees zero overlaps, strictly in-bounds rectangles (`0 <= x`, `w >= 1`,
//! `x + w <= columns`, `h >= 1`), and deterministic output across all platforms.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use skra_model::{DashboardWidget, ViewportClass, WidgetGridRect};

use crate::error::RenderError;

/// Canonical desktop dashboard column count.
pub const CANONICAL_GRID_COLUMNS: u8 = 12;

/// Maximum input row coordinate (`y`) accepted during layout resolution to guarantee
/// overflow-free `u64` placement arithmetic and strictly representable `u32` output rows.
pub const MAX_GRID_Y: u32 = 1_000_000;

/// Internal overflow-free rectangle using `u64` vertical coordinates.
#[derive(Clone, Copy, Debug)]
struct Rect64 {
    x: u8,
    y: u64,
    w: u8,
    h: u64,
}

impl Rect64 {
    const fn from_grid(rect: WidgetGridRect) -> Self {
        Self {
            x: rect.x,
            y: rect.y as u64,
            w: rect.w,
            h: rect.h as u64,
        }
    }

    const fn bottom(self) -> u64 {
        self.y.saturating_add(self.h)
    }

    fn to_grid(self) -> WidgetGridRect {
        let y = u32::try_from(self.y).unwrap_or(u32::MAX);
        let h = u16::try_from(self.h.max(1)).unwrap_or(u16::MAX);
        WidgetGridRect {
            x: self.x,
            y,
            w: self.w,
            h,
        }
    }
}

const fn rects_overlap_64(a: Rect64, b: Rect64) -> bool {
    let ax1 = a.x as u64;
    let ax2 = ax1 + (a.w as u64);
    let bx1 = b.x as u64;
    let bx2 = bx1 + (b.w as u64);
    if ax1 >= bx2 || bx1 >= ax2 {
        return false;
    }
    let ay1 = a.y;
    let ay2 = a.bottom();
    let by1 = b.y;
    let by2 = b.bottom();
    ay1 < by2 && by1 < ay2
}

/// Deduplicates widgets deterministically by keeping the first occurrence of each widget ID.
pub(crate) fn dedup_widgets(widgets: &[DashboardWidget]) -> Vec<&DashboardWidget> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(widgets.len());
    for w in widgets {
        if seen.insert(w.id.as_str()) {
            out.push(w);
        }
    }
    out
}

/// Single resolved widget placement on a dashboard grid.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacedWidget {
    /// Stable widget identifier matching [`DashboardWidget::id`].
    pub widget_id: String,
    /// Resolved non-overlapping grid rectangle.
    pub rect: WidgetGridRect,
}

/// Complete resolved layout produced by normalization, move/resize preview, or viewport reflow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridLayoutResult {
    /// Active column count (`12`, `6`, `2`, or `1`).
    pub columns: u8,
    /// Total occupied vertical height in grid rows (`0` when empty).
    pub total_rows: u32,
    /// Deterministic widget placements with zero pairwise overlaps.
    pub placements: Vec<PlacedWidget>,
}

/// Returns `true` if two grid rectangles strictly overlap (overflow-safe `u64` math).
#[must_use]
pub const fn rects_overlap(a: WidgetGridRect, b: WidgetGridRect) -> bool {
    rects_overlap_64(Rect64::from_grid(a), Rect64::from_grid(b))
}

/// Clamps invalid coordinates safely, deduplicates widget IDs (keeping first occurrence),
/// resolves any collisions deterministically in reading order `(y, x, id)`, and compacts
/// widgets vertically under gravity (zero overlaps guaranteed).
#[must_use]
pub fn normalize_and_compact(widgets: &[DashboardWidget]) -> GridLayoutResult {
    let unique = dedup_widgets(widgets);
    let mut items: Vec<(String, u32, WidgetGridRect)> = unique
        .into_iter()
        .map(|w| {
            (
                w.id.clone(),
                w.rect.y,
                clamp_rect(w.rect, CANONICAL_GRID_COLUMNS),
            )
        })
        .collect();

    items.sort_by(|(id_a, orig_ya, a), (id_b, orig_yb, b)| {
        (orig_ya, a.x, id_a).cmp(&(orig_yb, b.x, id_b))
    });
    let ordered = items.into_iter().map(|(id, _, r)| (id, r)).collect();
    compact_sorted_items(ordered, CANONICAL_GRID_COLUMNS)
}

/// Computes a live drag-and-drop preview moving `widget_id` to `(target_x, target_y)` without
/// mutating persisted state.
///
/// Moving a widget downward onto an overlapping widget below its original row swaps the
/// displaced widget above the moved widget before compaction so vertical reordering feels
/// natural.
///
/// # Errors
/// Returns [`RenderError::WidgetNotFound`] if `widget_id` is not present in `widgets`.
pub fn preview_widget_move(
    widgets: &[DashboardWidget],
    widget_id: &str,
    target_x: u8,
    target_y: u32,
) -> Result<GridLayoutResult, RenderError> {
    let unique = dedup_widgets(widgets);
    let Some(target) = unique.iter().copied().find(|w| w.id == widget_id) else {
        return Err(RenderError::WidgetNotFound(widget_id.to_owned()));
    };
    let clamped_w = target.rect.w.clamp(1, CANONICAL_GRID_COLUMNS);
    let clamped_h = target.rect.h.max(1);
    let clamped_x = target_x.min(CANONICAL_GRID_COLUMNS - clamped_w);
    let clamped_y = target_y.min(MAX_GRID_Y);
    let target_rect = WidgetGridRect {
        x: clamped_x,
        y: clamped_y,
        w: clamped_w,
        h: clamped_h,
    };
    let orig_y = target.rect.y.min(MAX_GRID_Y);
    Ok(place_with_priority(
        &unique,
        widget_id,
        target_rect,
        Some(orig_y),
    ))
}

/// Computes a live resize preview updating `widget_id` to `(new_w, new_h)` without mutating
/// persisted state.
///
/// # Errors
/// Returns [`RenderError::WidgetNotFound`] if `widget_id` does not exist, or
/// [`RenderError::InvalidGeometry`] if `new_w == 0` or `new_h == 0`.
pub fn preview_widget_resize(
    widgets: &[DashboardWidget],
    widget_id: &str,
    new_w: u8,
    new_h: u16,
) -> Result<GridLayoutResult, RenderError> {
    if new_w == 0 || new_h == 0 {
        return Err(RenderError::InvalidGeometry {
            detail: format!("widget dimensions must be >= 1, got {new_w}x{new_h}"),
        });
    }
    let unique = dedup_widgets(widgets);
    let Some(target) = unique.iter().copied().find(|w| w.id == widget_id) else {
        return Err(RenderError::WidgetNotFound(widget_id.to_owned()));
    };
    let clamped_w = new_w.clamp(1, CANONICAL_GRID_COLUMNS);
    let clamped_x = target.rect.x.min(CANONICAL_GRID_COLUMNS - clamped_w);
    let target_rect = WidgetGridRect {
        x: clamped_x,
        y: target.rect.y.min(MAX_GRID_Y),
        w: clamped_w,
        h: new_h,
    };
    Ok(place_with_priority(&unique, widget_id, target_rect, None))
}

/// Deterministically reflows a 12-column dashboard layout onto any [`ViewportClass`]
/// (`Expanded`: 12, `Medium`: 6, `Compact`: 2, `CompactSingle`: 1) preserving canonical
/// reading order `(y, x, id)` with proportional width clamping and zero collisions.
#[must_use]
pub fn reflow_for_viewport(
    widgets: &[DashboardWidget],
    viewport: ViewportClass,
) -> GridLayoutResult {
    if viewport == ViewportClass::Expanded {
        return normalize_and_compact(widgets);
    }

    let target_cols = viewport.columns();
    let unique = dedup_widgets(widgets);
    let mut ordered: Vec<(&str, u32, WidgetGridRect)> = unique
        .into_iter()
        .map(|w| {
            (
                w.id.as_str(),
                w.rect.y,
                clamp_rect(w.rect, CANONICAL_GRID_COLUMNS),
            )
        })
        .collect();
    ordered.sort_by(|(id_a, orig_ya, a), (id_b, orig_yb, b)| {
        (orig_ya, a.x, id_a).cmp(&(orig_yb, b.x, id_b))
    });

    let mut placed_64: Vec<(String, Rect64)> = Vec::with_capacity(ordered.len());
    let mut min_row: u64 = 0;

    for (id, _, orig) in ordered {
        let scaled_w = scale_width(orig.w, target_cols);
        let h = u64::from(orig.h.max(1));
        let rect = find_first_reading_order_slot_64(&placed_64, target_cols, min_row, scaled_w, h);
        min_row = rect.y;
        placed_64.push((id.to_owned(), rect));
    }

    finalize_layout(placed_64, target_cols)
}

fn clamp_rect(rect: WidgetGridRect, columns: u8) -> WidgetGridRect {
    let w = rect.w.clamp(1, columns);
    let h = rect.h.max(1);
    let x = rect.x.min(columns - w);
    let y = rect.y.min(MAX_GRID_Y);
    WidgetGridRect { x, y, w, h }
}

fn scale_width(orig_w: u8, target_cols: u8) -> u8 {
    let w16 = u16::from(orig_w.clamp(1, CANONICAL_GRID_COLUMNS));
    let cols16 = u16::from(target_cols);
    let scaled = (w16 * cols16 + 6) / u16::from(CANONICAL_GRID_COLUMNS);
    #[allow(clippy::cast_possible_truncation)]
    let out = scaled.clamp(1, cols16) as u8;
    out
}

fn find_lowest_non_overlapping_y_64(
    placed: &[(String, Rect64)],
    x: u8,
    start_y: u64,
    w: u8,
    h: u64,
) -> u64 {
    let mut y = start_y;
    loop {
        let candidate = Rect64 { x, y, w, h };
        let mut next_y = y;
        for (_, existing) in placed {
            if rects_overlap_64(candidate, *existing) {
                let bottom = existing.bottom();
                next_y = next_y.max(bottom.max(y.saturating_add(1)));
            }
        }
        if next_y == y {
            return y;
        }
        y = next_y;
    }
}

fn find_first_reading_order_slot_64(
    placed: &[(String, Rect64)],
    columns: u8,
    min_row: u64,
    w: u8,
    h: u64,
) -> Rect64 {
    let max_x = columns - w;
    let mut y = min_row;
    loop {
        for x in 0..=max_x {
            let candidate = Rect64 { x, y, w, h };
            if !placed.iter().any(|(_, p)| rects_overlap_64(candidate, *p)) {
                return candidate;
            }
        }
        // Jump directly to the smallest bottom edge strictly greater than `y` among blocking rects.
        let mut next_y = u64::MAX;
        for (_, existing) in placed {
            let bottom = existing.bottom();
            if bottom > y {
                next_y = next_y.min(bottom);
            }
        }
        y = if next_y == u64::MAX {
            y.saturating_add(1)
        } else {
            next_y
        };
    }
}

fn compact_sorted_items(items: Vec<(String, WidgetGridRect)>, columns: u8) -> GridLayoutResult {
    let mut placed_64: Vec<(String, Rect64)> = Vec::with_capacity(items.len());
    for (widget_id, rect) in items {
        let h = u64::from(rect.h.max(1));
        let y = find_lowest_non_overlapping_y_64(&placed_64, rect.x, 0, rect.w, h);
        placed_64.push((
            widget_id,
            Rect64 {
                x: rect.x,
                y,
                w: rect.w,
                h,
            },
        ));
    }
    finalize_layout(placed_64, columns)
}

fn place_with_priority(
    widgets: &[&DashboardWidget],
    priority_id: &str,
    priority_rect: WidgetGridRect,
    moved_orig_y: Option<u32>,
) -> GridLayoutResult {
    let pri_64 = Rect64::from_grid(priority_rect);
    let mut others: Vec<(String, Rect64)> = widgets
        .iter()
        .filter(|w| w.id != priority_id)
        .map(|w| {
            (
                w.id.clone(),
                Rect64::from_grid(clamp_rect(w.rect, CANONICAL_GRID_COLUMNS)),
            )
        })
        .collect();
    others.sort_by(|(id_a, a), (id_b, b)| (a.y, a.x, id_a).cmp(&(b.y, b.x, id_b)));

    // Downward drag swap: widgets that started strictly below the moved widget's original row
    // and overlap the target placement are placed above the moved widget before gravity compaction
    // so dragging downward onto a neighbor intuitively swaps their vertical order.
    if let Some(orig_y) = moved_orig_y
        && pri_64.y > u64::from(orig_y)
    {
        let orig_y64 = u64::from(orig_y);
        let mut above = Vec::new();
        let mut below = Vec::new();
        for (id, r) in others {
            let is_displaced_swap = r.y > orig_y64 && rects_overlap_64(r, pri_64);
            let is_already_above = r.y < pri_64.y && !rects_overlap_64(r, pri_64);
            if is_displaced_swap || is_already_above {
                above.push((id, r));
            } else {
                below.push((id, r));
            }
        }

        let mut placed_64: Vec<(String, Rect64)> = Vec::with_capacity(widgets.len());
        for (id, r) in above {
            let y = find_lowest_non_overlapping_y_64(&placed_64, r.x, 0, r.w, r.h);
            placed_64.push((
                id,
                Rect64 {
                    x: r.x,
                    y,
                    w: r.w,
                    h: r.h,
                },
            ));
        }

        // Place the moved widget below any swapped-above widget spanning its horizontal columns.
        let mut min_pri_y = 0u64;
        for (_, r) in &placed_64 {
            let x_overlaps = u64::from(r.x) < u64::from(pri_64.x) + u64::from(pri_64.w)
                && u64::from(pri_64.x) < u64::from(r.x) + u64::from(r.w);
            if x_overlaps {
                min_pri_y = min_pri_y.max(r.bottom());
            }
        }
        let pri_y =
            find_lowest_non_overlapping_y_64(&placed_64, pri_64.x, min_pri_y, pri_64.w, pri_64.h);
        placed_64.push((
            priority_id.to_owned(),
            Rect64 {
                x: pri_64.x,
                y: pri_y,
                w: pri_64.w,
                h: pri_64.h,
            },
        ));

        for (id, r) in below {
            let y = find_lowest_non_overlapping_y_64(&placed_64, r.x, 0, r.w, r.h);
            placed_64.push((
                id,
                Rect64 {
                    x: r.x,
                    y,
                    w: r.w,
                    h: r.h,
                },
            ));
        }
        return finalize_layout(placed_64, CANONICAL_GRID_COLUMNS);
    }

    let mut resolved: Vec<(String, Rect64)> = Vec::with_capacity(widgets.len());
    resolved.push((priority_id.to_owned(), pri_64));

    for (id, rect) in others {
        let y = find_lowest_non_overlapping_y_64(&resolved, rect.x, rect.y, rect.w, rect.h);
        resolved.push((
            id,
            Rect64 {
                x: rect.x,
                y,
                w: rect.w,
                h: rect.h,
            },
        ));
    }

    // Compact vertically under gravity while preserving the resolved reading order
    // (breaking ties in favor of the moved/resized widget).
    resolved.sort_by(|(id_a, a), (id_b, b)| {
        let a_pri = u8::from(id_a != priority_id);
        let b_pri = u8::from(id_b != priority_id);
        (a.y, a.x, a_pri, id_a).cmp(&(b.y, b.x, b_pri, id_b))
    });
    let ordered: Vec<(String, WidgetGridRect)> = resolved
        .into_iter()
        .map(|(id, r)| (id, r.to_grid()))
        .collect();
    compact_sorted_items(ordered, CANONICAL_GRID_COLUMNS)
}

fn finalize_layout(placed_64: Vec<(String, Rect64)>, columns: u8) -> GridLayoutResult {
    let total_rows_64 = placed_64.iter().map(|(_, r)| r.bottom()).max().unwrap_or(0);
    let total_rows = u32::try_from(total_rows_64).unwrap_or(u32::MAX);
    let placements: Vec<PlacedWidget> = placed_64
        .into_iter()
        .map(|(widget_id, r)| PlacedWidget {
            widget_id,
            rect: r.to_grid(),
        })
        .collect();
    GridLayoutResult {
        columns,
        total_rows,
        placements,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use proptest::prelude::*;
    use skra_model::WidgetKind;

    use super::*;

    fn mk_widget(id: &str, x: u8, y: u32, w: u8, h: u16) -> DashboardWidget {
        DashboardWidget {
            id: id.to_owned(),
            title: id.to_owned(),
            rect: WidgetGridRect { x, y, w, h },
            kind: WidgetKind::MarkdownNote {
                title: None,
                body: String::new(),
            },
        }
    }

    fn assert_valid_layout(result: &GridLayoutResult, expected_ids: &BTreeSet<String>) {
        assert_eq!(result.placements.len(), expected_ids.len());
        let actual_ids: BTreeSet<String> = result
            .placements
            .iter()
            .map(|p| p.widget_id.clone())
            .collect();
        assert_eq!(&actual_ids, expected_ids);

        for (i, a) in result.placements.iter().enumerate() {
            assert!(a.rect.w >= 1, "zero width: {a:?}");
            assert!(a.rect.h >= 1, "zero height: {a:?}");
            assert!(
                u16::from(a.rect.x) + u16::from(a.rect.w) <= u16::from(result.columns),
                "out of bounds: {a:?} in {} cols",
                result.columns
            );
            assert!(
                a.rect.y.saturating_add(u32::from(a.rect.h)) <= result.total_rows,
                "exceeds total_rows"
            );
            for b in result.placements.iter().skip(i + 1) {
                assert!(
                    !rects_overlap(a.rect, b.rect),
                    "overlap detected: {a:?} vs {b:?}"
                );
            }
        }
    }

    #[test]
    fn move_and_resize_previews_resolve_collisions_deterministically()
    -> Result<(), Box<dyn std::error::Error>> {
        let widgets = vec![
            mk_widget("w1", 0, 0, 6, 2),
            mk_widget("w2", 6, 0, 6, 2),
            mk_widget("w3", 0, 2, 12, 4),
        ];

        // Move w3 to top row: w1 and w2 should be pushed cleanly underneath w3.
        let moved = preview_widget_move(&widgets, "w3", 0, 0)?;
        let expected: BTreeSet<String> =
            ["w1", "w2", "w3"].into_iter().map(str::to_owned).collect();
        assert_valid_layout(&moved, &expected);
        let w3 = moved
            .placements
            .iter()
            .find(|p| p.widget_id == "w3")
            .ok_or("missing w3")?;
        assert_eq!(w3.rect.y, 0);

        // Resize w1 from width 6 to width 8: w2 must move down to avoid collision.
        let resized = preview_widget_resize(&widgets, "w1", 8, 2)?;
        assert_valid_layout(&resized, &expected);
        let w1 = resized
            .placements
            .iter()
            .find(|p| p.widget_id == "w1")
            .ok_or("missing w1")?;
        assert_eq!(w1.rect.w, 8);

        assert!(matches!(
            preview_widget_resize(&widgets, "w1", 0, 2),
            Err(RenderError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            preview_widget_move(&widgets, "missing", 0, 0),
            Err(RenderError::WidgetNotFound(_))
        ));
        Ok(())
    }

    #[test]
    fn f018_extreme_u32_max_coords_and_duplicate_ids_never_hang_or_overlap()
    -> Result<(), Box<dyn std::error::Error>> {
        let extreme = vec![
            mk_widget("a", 0, u32::MAX, 12, u16::MAX),
            mk_widget("b", 0, u32::MAX, 12, u16::MAX),
            mk_widget("c", 0, u32::MAX - 1, 6, 4),
        ];
        let expected: BTreeSet<String> = ["a", "b", "c"].into_iter().map(str::to_owned).collect();

        let norm = normalize_and_compact(&extreme);
        assert_valid_layout(&norm, &expected);

        for vp in [
            ViewportClass::Expanded,
            ViewportClass::Medium,
            ViewportClass::Compact,
            ViewportClass::CompactSingle,
        ] {
            let reflowed = reflow_for_viewport(&extreme, vp);
            assert_valid_layout(&reflowed, &expected);
        }

        let moved = preview_widget_move(&extreme, "a", 0, u32::MAX)?;
        assert_valid_layout(&moved, &expected);
        let resized = preview_widget_resize(&extreme, "c", 12, u16::MAX)?;
        assert_valid_layout(&resized, &expected);

        // Duplicate widget IDs are deduplicated deterministically (first occurrence wins).
        let dupes = vec![
            mk_widget("dup", 0, 0, 6, 2),
            mk_widget("dup", 6, 0, 6, 4),
            mk_widget("other", 6, 0, 6, 2),
        ];
        let expected_dedup: BTreeSet<String> =
            ["dup", "other"].into_iter().map(str::to_owned).collect();
        let norm_dedup = normalize_and_compact(&dupes);
        assert_valid_layout(&norm_dedup, &expected_dedup);
        let dup_rect = norm_dedup
            .placements
            .iter()
            .find(|p| p.widget_id == "dup")
            .ok_or("missing dup")?;
        assert_eq!(dup_rect.rect.h, 2);
        Ok(())
    }

    #[test]
    fn f029_downward_drag_swaps_adjacent_vertical_widgets() -> Result<(), Box<dyn std::error::Error>>
    {
        let widgets = vec![
            mk_widget("w1", 0, 0, 12, 2),
            mk_widget("w2", 0, 2, 12, 2),
            mk_widget("w3", 0, 4, 12, 2),
        ];
        let expected: BTreeSet<String> =
            ["w1", "w2", "w3"].into_iter().map(str::to_owned).collect();

        // Drag w1 downward onto w2: w2 moves up to y=0, w1 lands at y=2, w3 stays at y=4.
        let swapped = preview_widget_move(&widgets, "w1", 0, 2)?;
        assert_valid_layout(&swapped, &expected);
        let y_of = |id: &str| {
            swapped
                .placements
                .iter()
                .find(|p| p.widget_id == id)
                .map(|p| p.rect.y)
        };
        assert_eq!(y_of("w2"), Some(0));
        assert_eq!(y_of("w1"), Some(2));
        assert_eq!(y_of("w3"), Some(4));
        Ok(())
    }

    proptest! {
        #[test]
        fn normalize_and_reflow_never_overlap_or_exceed_bounds(
            specs in prop::collection::vec((0u8..20, 0u32..50, 0u8..20, 0u16..12), 0..24)
        ) {
            let widgets: Vec<DashboardWidget> = specs
                .into_iter()
                .enumerate()
                .map(|(i, (x, y, w, h))| mk_widget(&format!("w{i:02}"), x, y, w, h))
                .collect();
            let expected_ids: BTreeSet<String> = widgets.iter().map(|w| w.id.clone()).collect();

            let norm = normalize_and_compact(&widgets);
            assert_valid_layout(&norm, &expected_ids);

            for vp in [
                ViewportClass::Expanded,
                ViewportClass::Medium,
                ViewportClass::Compact,
                ViewportClass::CompactSingle,
            ] {
                let reflowed = reflow_for_viewport(&widgets, vp);
                prop_assert_eq!(reflowed.columns, vp.columns());
                assert_valid_layout(&reflowed, &expected_ids);
            }
        }
    }
}
