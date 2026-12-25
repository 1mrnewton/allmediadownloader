//! The list of downloads: virtualized, with rows of one height.

use gpui::{Context, Div, Window, div, prelude::*, uniform_list};

use super::{MainView, model::Area};
use crate::theme::Theme;

impl MainView {
    /// The list's place in the window. It is there with or without rows, so
    /// the keyboard focus never sits on something that is gone.
    pub(super) fn render_list(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let place = div().flex_1().min_h_0().w_full().flex().flex_col();
        let place = self.list_actions(place, cx);
        let area = self.list.area(self.filter);
        if area != Area::Rows {
            return place.children(self.render_no_rows(area, window, &Theme::of(cx)));
        }
        place.child(
            uniform_list(
                "downloads",
                self.visible.len(),
                cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                    let t = Theme::of(cx);
                    range
                        .filter_map(|ix| this.visible.get(ix).copied())
                        .map(|row| this.render_row(row, &t, window, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll.clone())
            .flex_1(),
        )
    }
}
