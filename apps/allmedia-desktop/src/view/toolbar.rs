//! Above the list: the title with its actions, and the link field.

use gpui::{Context, Focusable, FontWeight, Window, div, prelude::*, px};

use super::{MainView, model::Filter};
use crate::theme;

impl MainView {
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self
            .list
            .rows()
            .iter()
            .filter(|r| r.job.state.is_active())
            .count();
        let shown = self.visible.len();
        let mut subtitle = if shown == 1 {
            "1 item".to_owned()
        } else {
            format!("{shown} items")
        };
        if active > 0 && self.filter == Filter::All {
            subtitle.push_str(&format!(" · {active} active"));
        }
        div()
            .flex()
            .items_end()
            .justify_between()
            .gap_4()
            .px_8()
            .pt(px(30.))
            .pb_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(self.filter.label()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::text_tertiary())
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        theme::ghost_button("pause-all", "pause", "Pause all").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.run(cx, async |core| core.pause_all().await);
                            }),
                        ),
                    )
                    .child(
                        theme::ghost_button("resume-all", "play", "Resume all").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.run(cx, async |core| core.resume_all().await);
                            }),
                        ),
                    ),
            )
    }

    pub(super) fn render_add_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let focused = self.input.focus_handle(cx).is_focused(window);
        let input_focus = self.input.focus_handle(cx);
        div()
            .flex()
            .gap_3()
            .px_8()
            .pb_6()
            .child(
                div()
                    .id("link-field")
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_3()
                    .h(px(44.))
                    .px_4()
                    .rounded_xl()
                    .bg(theme::surface())
                    .border_1()
                    .when(focused, |d| {
                        d.border_color(theme::alpha(theme::accent(), 0.7))
                            .shadow(vec![gpui::BoxShadow {
                                color: theme::alpha(theme::accent(), 0.22),
                                offset: gpui::point(px(0.), px(0.)),
                                blur_radius: px(0.),
                                spread_radius: px(3.),
                            }])
                    })
                    .when(!focused, |d| {
                        d.border_color(theme::border())
                            .hover(|s| s.border_color(theme::border_strong()))
                    })
                    .on_click(move |_, window, _| window.focus(&input_focus))
                    .child(theme::icon(
                        "link",
                        16.,
                        if focused {
                            theme::accent()
                        } else {
                            theme::text_tertiary()
                        },
                    ))
                    .child(self.input.clone()),
            )
            .child(
                theme::primary_button("add", "download", "Download")
                    .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
            )
    }
}
