//! The speed meter at the foot of the sidebar.

use gpui::{FontWeight, div, prelude::*, px, relative};

use super::MainView;
use crate::{format, theme, ui};

impl MainView {
    pub(super) fn render_speed_card(&self) -> impl IntoElement {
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
                            .when(active > 0, |d| d.child(ui::old::dot(theme::success())))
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
