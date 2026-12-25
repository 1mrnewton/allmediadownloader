//! The list of downloads: virtualized, with rows of one height.

use gpui::{AnyElement, Context, prelude::*, uniform_list};

use super::MainView;

impl MainView {
    pub(super) fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.visible.is_empty() {
            return self.render_empty().into_any_element();
        }
        uniform_list(
            "downloads",
            self.visible.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                range
                    .filter_map(|ix| this.visible.get(ix).copied())
                    .map(|row| this.render_row(row, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .flex_1()
        .px_6()
        .pb_4()
        .into_any_element()
    }
}
