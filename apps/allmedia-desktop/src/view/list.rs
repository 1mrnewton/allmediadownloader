//! The list of downloads: virtualized, with rows of one height.

use std::{ops::Range, path::Path, sync::Arc};

use gpui::{Context, Div, Pixels, ScrollStrategy, Window, div, prelude::*, px, uniform_list};

use super::{
    MainView,
    keys::{TabPlace, TabPlaceExt},
    model::Area,
};
use crate::{
    theme::{OPACITY_UNDER_DROP, ROW_H, Theme},
    ui::Scrollbar,
};

/// The rows above and below those in sight that have their pictures too, so
/// that they are there when a row comes into sight.
pub(super) const PICTURES_BESIDE: usize = 8;

impl MainView {
    /// The list's place in the window. It is there with or without rows, so
    /// the keyboard focus never sits on something that is gone.
    pub(super) fn render_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        // A stop of Tab while there is a row to be on.
        let focus = self.list_focus.clone();
        let focus = focus.tab_stop(!self.visible.is_empty());
        let place = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .relative()
            .tab_place(TabPlace::List)
            .track_focus(&focus.tab_index(TabPlace::List.index()))
            .child(self.stage.begin());
        let place = self.list_actions(place, cx);
        let under = if self.is_drop_target() {
            OPACITY_UNDER_DROP
        } else {
            1.
        };
        let target = self.render_drop_target(&Theme::of(cx));
        let area = self.list.area(self.filter);
        if area != Area::Rows {
            self.want_pictures(0..0, window, cx);
            let t = Theme::of(cx);
            let nothing = self.render_no_rows(area, window, &t);
            return place
                .children(nothing.map(|nothing| nothing.opacity(under)))
                .children(target);
        }
        let bar = self.scrollbar.clone();
        let rows = uniform_list(
            "downloads",
            self.visible.len(),
            cx.processor(|this, range: Range<usize>, window, cx| {
                // The list also has its first row drawn alone, to measure it.
                if range.len() > 1 || this.visible.len() == 1 {
                    this.want_pictures(range.clone(), window, cx);
                }
                let t = Theme::of(cx);
                range
                    .filter_map(|ix| this.visible.get(ix).copied())
                    .map(|row| this.render_row(row, &t, window, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .on_scroll_wheel(move |_, _, cx| bar.update(cx, Scrollbar::show))
        .size_full();
        let list = place.child(
            div()
                .debug_selector(|| "the list".into())
                .opacity(under)
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(rows)
                .child(self.scrollbar.clone()),
        );
        list.children(target)
    }

    /// Has the pictures of these rows of the list, which are in sight, and of
    /// some beside them.
    fn want_pictures(&self, rows: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let picture = |at: usize| {
            let row = &self.list.rows()[*self.visible.get(at)?];
            row.picture().map(Arc::from)
        };
        let above = rows.start.saturating_sub(PICTURES_BESIDE)..rows.start;
        let below = rows.end..rows.end + PICTURES_BESIDE;
        // The nearest first.
        let files = rows.clone().chain(below).chain(above.rev());
        let files: Vec<Arc<Path>> = files.filter_map(picture).collect();
        self.pictures
            .update(cx, |pictures, cx| pictures.want(files, window, cx));
    }

    /// Brings the row at this place of the list into view.
    pub(super) fn scroll_to(
        &mut self,
        at: usize,
        strategy: ScrollStrategy,
        cx: &mut Context<Self>,
    ) {
        self.scroll.scroll_to_item(at, strategy);
        self.scrollbar.update(cx, Scrollbar::show);
    }

    /// Whether the list is scrolled further than this many rows allow: the
    /// next frame brings all of them down.
    pub(super) fn is_scrolled_past(&self, rows: usize) -> bool {
        let list = &self.scroll.0.borrow().base_handle;
        is_past(-list.offset().y, list.bounds().size.height, rows)
    }
}

fn is_past(scrolled: Pixels, height: Pixels, rows: usize) -> bool {
    scrolled > px(0.) && scrolled > px(rows as f32 * ROW_H) - height
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_scrolled_to_its_end_comes_down_when_a_row_leaves() {
        // Ten rows with room for four: the end is six rows down.
        let is_past = |scrolled, rows| is_past(px(scrolled * ROW_H), px(4. * ROW_H), rows);
        assert!(!is_past(6., 10));
        assert!(is_past(6., 9) && is_past(5.5, 9));
        // Away from the end, and in a list that does not scroll.
        assert!(!is_past(5., 9) && !is_past(0., 9) && !is_past(0., 3));
    }
}
