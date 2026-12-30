//! The status bar: what the list holds and how much is still to come, and
//! how much room there is for it.

use gpui::{Div, div, prelude::*, px};

use super::{MainView, model, needs, words};
use crate::{
    theme::{BORDER, OneLine, SP_6, SP_16, STATUS_BAR_H, TEXT_SM, TextExt, Theme},
    ui,
};

impl MainView {
    pub(super) fn render_status_bar(&self, t: &Theme) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(SP_16))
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
            .children(self.free_space(t))
    }

    /// The room on the disk that is low, or else on that of new downloads.
    /// Nothing before the core has looked.
    fn free_space(&self, t: &Theme) -> Option<Div> {
        let disk = needs::disk_told(&self.conditions)?;
        let name = needs::called(disk, &self.conditions);
        let text = words::free_space(name.as_deref(), disk.free);
        let is_low = disk.is_low();
        let ink = if is_low {
            t.state_warning
        } else {
            t.text_tertiary
        };
        let mark = is_low.then(|| ui::mark("mark-warning", ink));
        let space = div()
            .debug_selector(|| format!("{}{text}", if is_low { "low: " } else { "" }))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(SP_6))
            .text_color(ink)
            .children(mark);
        Some(space.child(text))
    }
}
