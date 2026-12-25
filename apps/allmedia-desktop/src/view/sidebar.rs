//! The sidebar: the filters and the speed card.

use gpui::{Context, Div, FontWeight, SharedString, div, prelude::*, px, relative};

use super::{MainView, SIDEBAR_WIDTH, model::Filter};
use crate::{format, theme};

impl MainView {
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Room for the macOS window buttons, which sit over the sidebar.
        let top = if cfg!(target_os = "macos") { 52. } else { 20. };
        div()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .px_3()
            .pb_3()
            .bg(theme::sidebar())
            .child(div().h(px(top)).flex_none())
            .child(brand())
            .child(
                div()
                    .px_2()
                    .pt_6()
                    .pb_2()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_tertiary())
                    .child("LIBRARY"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .children(Filter::EVERY.map(|f| self.render_nav_item(f, cx))),
            )
            .child(div().flex_1())
            .child(self.render_speed_card())
    }

    fn render_nav_item(&self, filter: Filter, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = self
            .list
            .rows()
            .iter()
            .filter(|r| filter.matches(&r.job.state))
            .count();
        let selected = self.filter == filter;
        let label = match filter {
            Filter::All => "All",
            other => other.label(),
        };
        let attention = filter == Filter::Failed && count > 0;
        div()
            .id(SharedString::from(label))
            .flex()
            .items_center()
            .gap_2p5()
            .h(px(34.))
            .px_2p5()
            .rounded_lg()
            .cursor_pointer()
            .text_sm()
            .when(selected, |d| {
                d.bg(theme::alpha(gpui::white().into(), 0.07))
                    .text_color(theme::text())
                    .font_weight(FontWeight::MEDIUM)
            })
            .when(!selected, |d| {
                d.text_color(theme::text_secondary())
                    .hover(|s| s.bg(theme::alpha(gpui::white().into(), 0.04)))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
            .child(theme::icon(
                filter.icon(),
                16.,
                if selected {
                    theme::accent()
                } else {
                    theme::text_tertiary()
                },
            ))
            .child(div().flex_1().child(label))
            .when(count > 0, |d| {
                d.child(
                    div()
                        .px_1p5()
                        .min_w(px(20.))
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .text_xs()
                        .when(attention, |d| {
                            d.bg(theme::alpha(theme::danger(), 0.15))
                                .text_color(theme::danger())
                        })
                        .when(!attention, |d| {
                            d.bg(theme::alpha(gpui::white().into(), 0.06))
                                .text_color(theme::text_secondary())
                        })
                        .child(count.to_string()),
                )
            })
    }

    fn render_speed_card(&self) -> impl IntoElement {
        let speed = self.list.total_speed();
        let active = self
            .list
            .rows()
            .iter()
            .filter(|r| r.job.state.is_active())
            .count();
        let peak = self.speeds.iter().copied().max().unwrap_or(0).max(1);
        let n = self.speeds.len();
        let bars = self.speeds.iter().enumerate().map(move |(i, &s)| {
            let h = if s == 0 {
                0.06
            } else {
                (s as f32 / peak as f32).max(0.1)
            };
            // Older samples fade out to the left.
            let age = (i + 1) as f32 / n as f32;
            div()
                .flex_1()
                .h(relative(h))
                .rounded_t(px(2.))
                .bg(theme::alpha(theme::accent(), 0.2 + 0.8 * age))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_xl()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(theme::text_tertiary())
                    .child("Speed")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when(active > 0, |d| d.child(theme::dot(theme::success())))
                            .child(if active == 1 {
                                "1 active".to_owned()
                            } else {
                                format!("{active} active")
                            }),
                    ),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(format::speed(speed)),
            )
            .child(
                div()
                    .h(px(34.))
                    .flex()
                    .items_end()
                    .gap(px(2.))
                    .children(bars),
            )
    }
}

/// The tiny brand mark at the top of the sidebar.
fn brand() -> Div {
    div()
        .flex()
        .items_center()
        .gap_2p5()
        .px_2()
        .child(
            div()
                .size(px(30.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded_lg()
                .bg(theme::accent_gradient())
                .shadow(theme::glow(theme::accent(), 0.5))
                .child(theme::icon("download", 16., gpui::white())),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child("All Media"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_tertiary())
                        .child("Downloader"),
                ),
        )
}
