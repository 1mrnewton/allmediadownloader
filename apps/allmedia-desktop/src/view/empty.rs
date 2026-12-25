//! What the list area shows when it has no rows.

use gpui::{Div, div, prelude::*, px, relative};

use super::MainView;
use crate::{
    theme::{COL_PROGRESS_W, EMPTY_TEXT_W, SP_8, SP_32, TEXT_LG, TEXT_MD, TEXT_SM, TextExt, Theme},
    ui,
};

/// How far down the list area the empty state stands: a little above the
/// middle.
const FROM_TOP: f32 = 0.4;

impl MainView {
    pub(super) fn render_empty(&self, t: &Theme) -> Div {
        // Space above and below in the ratio that puts the content's
        // centre 40% from the top.
        let frame = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .overflow_hidden();
        let above = div()
            .flex_grow()
            .flex_shrink()
            .flex_basis(relative(FROM_TOP));
        let below = div()
            .flex_grow()
            .flex_shrink()
            .flex_basis(relative(1. - FROM_TOP));

        // An empty filter: one line and nothing else.
        if let Some(text) = self.filter.empty_text().filter(|_| !self.list.is_empty()) {
            return frame
                .child(above)
                .child(
                    div()
                        .flex_none()
                        .text(TEXT_MD)
                        .text_color(t.text_tertiary)
                        .child(text),
                )
                .child(below);
        }

        // Nothing at all: the mark at the size of a row bar, a heading and
        // two lines. It does not move and has no colour.
        frame
            .child(above)
            .child(
                div()
                    .flex_none()
                    .w(px(COL_PROGRESS_W))
                    .child(ui::mark_bar(t)),
            )
            .child(
                div()
                    .flex_none()
                    .mt(px(SP_32))
                    .text(TEXT_LG)
                    .text_color(t.text_primary)
                    .child("No downloads yet"),
            )
            .child(
                div()
                    .flex_none()
                    .mt(px(SP_8))
                    .max_w(px(EMPTY_TEXT_W))
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .text_center()
                    .child("Paste a link in the field above."),
            )
            .child(
                div()
                    .flex_none()
                    .mt(px(SP_8))
                    .max_w(px(EMPTY_TEXT_W))
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .text_center()
                    .child(format!("Files are saved to {}.", self.folder)),
            )
            .child(below)
    }
}
