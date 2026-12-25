//! The list of downloads: virtualized, with rows of one height.

use gpui::{AnyElement, Context, Window, prelude::*, uniform_list};

use super::MainView;
use crate::theme::Theme;

impl MainView {
    pub(super) fn render_list(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.visible.is_empty() {
            return self.render_empty(window, &Theme::of(cx)).into_any_element();
        }
        uniform_list(
            "downloads",
            self.visible.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                let t = Theme::of(cx);
                range
                    .filter_map(|ix| this.visible.get(ix).copied())
                    .map(|row| this.render_row(row, &t, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .flex_1()
        .into_any_element()
    }
}
