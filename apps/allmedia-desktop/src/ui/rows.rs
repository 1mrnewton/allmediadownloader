//! Rows to choose from inside a body that scrolls more than the rows, as in
//! the sheets (§5.10, §5.20).

use std::ops::Range;

use gpui::{
    AnyElement, App, Div, ElementId, IntoElement, Pixels, Stateful, Window, canvas, div, point,
    prelude::*, px, size,
};

use super::choice::LINE;
use crate::theme::{R_MD, Ring, SP_8, Theme, focus_ring};

/// One row, `height` high. The whole of it is the target, and the pointer
/// anywhere on it marks the edge of the [`check_box`](super::check_box) in it.
/// One that is not available does nothing and looks it.
///
/// The list has the focus, not the row, so the caller says which one is
/// `ringed`.
pub(crate) fn row(
    id: impl Into<ElementId>,
    height: f32,
    available: bool,
    ringed: bool,
    t: &Theme,
    cx: &App,
) -> Stateful<Div> {
    let (hover, pressed) = (t.fill_hover, t.fill_pressed);
    div()
        .id(id)
        .group(LINE)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .h(px(height))
        .px(px(SP_8))
        .rounded(px(R_MD))
        .when(available, |row| {
            row.hover(move |s| s.bg(hover))
                .active(move |s| s.bg(pressed))
        })
        .when(ringed, |row| row.child(focus_ring(Ring::Inside, R_MD, cx)))
}

/// The room of `count` rows of one `height`, of which only those in sight are
/// drawn. `draw` gives the rows of a range.
///
/// gpui's `uniform_list` does the same but scrolls by itself, and in a sheet
/// the body is the only thing that scrolls.
pub(crate) fn rows(
    count: usize,
    height: f32,
    draw: impl Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement> + 'static,
) -> impl IntoElement {
    let height = px(height);
    canvas(
        move |bounds, window, cx| {
            let seen = window.content_mask().bounds;
            let (top, bottom) = (seen.top() - bounds.top(), seen.bottom() - bounds.top());
            let range = in_sight(top, bottom, height, count);
            let room = size(bounds.size.width, height).map(Into::into);
            let mut rows = draw(range.clone(), window, cx);
            for (row, ix) in rows.iter_mut().zip(range) {
                row.layout_as_root(room, window, cx);
                let down = point(px(0.), height * ix as f32);
                row.prepaint_at(bounds.origin + down, window, cx);
            }
            rows
        },
        |_, rows, window, cx| {
            for mut row in rows {
                row.paint(window, cx);
            }
        },
    )
    .flex_none()
    .w_full()
    .h(height * count as f32)
}

/// The rows between two heights, counted from the top of the first row.
fn in_sight(top: Pixels, bottom: Pixels, height: Pixels, count: usize) -> Range<usize> {
    let row_at = |y: Pixels| (y / height).max(0.);
    let first = (row_at(top).floor() as usize).min(count);
    let end = (row_at(bottom).ceil() as usize).min(count);
    first..end.max(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_rows_in_sight_count() {
        const HEIGHT: f32 = 28.;
        let rows = |top: f32, bottom: f32| {
            let row = |row: f32| px(row * HEIGHT);
            in_sight(row(top), row(bottom), px(HEIGHT), 1000)
        };
        assert_eq!(rows(0., 5.), 0..5);
        // Partly in sight at both edges.
        assert_eq!(rows(0.5, 5.5), 0..6);
        // Below what comes before them, at the end, and out of sight.
        assert_eq!(rows(-3., 2.), 0..2);
        assert_eq!(rows(997.5, 1010.), 997..1000);
        assert_eq!(rows(-9., -2.), 0..0);
        assert_eq!(rows(1000., 1005.), 1000..1000);
    }
}
