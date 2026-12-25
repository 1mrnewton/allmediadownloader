//! The status bar: what the list holds and how much is still to come.

use gpui::{Div, div, prelude::*, px};

use super::{MainView, model};
use crate::theme::{BORDER, OneLine, SP_16, STATUS_BAR_H, TEXT_SM, TextExt, Theme};

impl MainView {
    /// The right side is for the free disk space, which the core does not
    /// report yet; it stays empty.
    pub(super) fn render_status_bar(&self, t: &Theme) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(STATUS_BAR_H))
            .px(px(SP_16))
            .bg(t.bg_chrome)
            .border_t(px(BORDER))
            .border_color(t.border_hairline)
            .text(TEXT_SM)
            .text_color(t.text_secondary)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .one_line()
                    .child(model::status_text(
                        self.visible.len(),
                        self.selected().len(),
                        self.list.bytes_left(),
                    )),
            )
    }
}
