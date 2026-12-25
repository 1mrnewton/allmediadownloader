//! What the list area shows when it has no rows.

use gpui::{FontWeight, div, prelude::*, px};

use super::MainView;
use crate::{theme, ui};

impl MainView {
    pub(super) fn render_empty(&self) -> impl IntoElement {
        let (title, body, icon_name) = if self.list.is_empty() {
            (
                "No downloads yet",
                "Paste a link to a file, or to a page with a video or song. Downloads are saved to your Downloads folder.",
                "download",
            )
        } else {
            (
                "Nothing here",
                "Downloads in this section will show up here.",
                self.filter.icon(),
            )
        };
        let first = self.list.is_empty();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .pb_16()
            .child(
                div()
                    .size(px(64.))
                    .mb_2()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_2xl()
                    .when(first, |d| {
                        d.bg(theme::accent_gradient())
                            .shadow(theme::glow(theme::accent(), 0.6))
                    })
                    .when(!first, |d| {
                        d.bg(theme::surface())
                            .border_1()
                            .border_color(theme::border())
                    })
                    .child(ui::old::icon(
                        icon_name,
                        28.,
                        if first {
                            gpui::white().into()
                        } else {
                            theme::text_tertiary()
                        },
                    )),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(title),
            )
            .child(
                div()
                    .max_w(px(340.))
                    .text_sm()
                    .text_center()
                    .text_color(theme::text_tertiary())
                    .child(body),
            )
    }
}
