//! The message in the corner after an action failed.

use gpui::{Context, SharedString, div, prelude::*, px};

use super::MainView;
use crate::{theme, ui};

/// An error from the last action, shown in the corner for a few seconds.
pub(super) struct Toast {
    pub(super) text: SharedString,
    pub(super) id: u64,
}

impl MainView {
    pub(super) fn render_toast(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let toast = self.toast.as_ref()?;
        Some(
            div()
                .absolute()
                .bottom_6()
                .right_6()
                .max_w(px(440.))
                .flex()
                .items_center()
                .gap_3()
                .pl_4()
                .pr_2()
                .py_2()
                .rounded_xl()
                .bg(theme::surface_hover())
                .border_1()
                .border_color(theme::border_strong())
                .shadow_lg()
                .child(ui::old::icon("failed", 16., theme::danger()))
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(theme::text())
                        .child(toast.text.clone()),
                )
                .child(
                    ui::old::icon_button("dismiss", "close", theme::text_tertiary()).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.toast = None;
                            cx.notify();
                        }),
                    ),
                ),
        )
    }
}
