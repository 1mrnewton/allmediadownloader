//! The list header: the names of the row's columns, above them.

use gpui::{Div, div, prelude::*, px};

use super::MainView;
use crate::theme::{
    BORDER, COL_ACTIONS_W, COL_RATE_W, LIST_HEADER_H, NAME_MIN_W, SLOT, SP_12, SP_16, TEXT_SM,
    TextExt, Theme,
};

impl MainView {
    /// Plain labels: they do not sort yet. "Name" starts above the name,
    /// not above the picture slot.
    pub(super) fn render_list_header(&self, t: &Theme) -> Div {
        let columns = self.columns;
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(LIST_HEADER_H))
            .pl(px(SP_16 + SLOT.0 + SP_12))
            .pr(px(SP_16))
            .border_b(px(BORDER))
            .border_color(t.border_hairline)
            .text(TEXT_SM)
            .text_color(t.text_tertiary)
            .child(div().flex_1().min_w(px(NAME_MIN_W)).child("Name"))
            .child(
                div()
                    .flex_none()
                    .w(px(columns.progress_width()))
                    .ml(px(SP_16))
                    .child("Progress"),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(px(COL_RATE_W))
                    .ml(px(SP_16))
                    .child("Speed"),
            )
            .when(columns.has_actions(), |header| {
                header.child(div().flex_none().w(px(COL_ACTIONS_W)).ml(px(SP_16)))
            })
    }
}
