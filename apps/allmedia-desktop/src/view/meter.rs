//! The speed meter at the foot of the sidebar: the limit, the speed now and
//! the last minute as a graph.

use gpui::{Div, div, prelude::*, px};

use super::{MainView, words};
use crate::{
    format,
    theme::{
        BORDER, METER_GRAPH_H, METER_H, SP_4, SP_8, SP_12, SP_16, SPEED_SAMPLES_METER, TEXT_LG,
        TEXT_MD_STRONG, TEXT_SM, TEXT_XL, TextExt, Theme,
    },
    ui::speed_graph,
};

impl MainView {
    pub(super) fn render_meter(&self, t: &Theme) -> Div {
        // The limit comes with the list. Before that neither it nor the speed
        // is known, and both places stay empty.
        let known = self.list.is_known();
        let limit = self.list.speed_limit();
        let (limit_text, limit_color) = match limit {
            Some(limit) => (format!("Limit {}", format::speed(limit)), t.text_secondary),
            None => ("No limit".to_owned(), t.text_tertiary),
        };
        // The two sizes of the reading share a baseline. The reading stands
        // 4 px under the first line.
        let reading = div()
            .debug_selector(|| "meter reading".to_owned())
            .flex()
            .flex_none()
            .items_baseline()
            .gap(px(SP_4))
            .h(px(TEXT_XL.line))
            .mt(px(SP_4));
        let reading = if self.list.is_transferring() {
            let (value, unit) = format::speed_parts(self.list.total_speed());
            reading
                .child(div().text(TEXT_XL).text_color(t.text_primary).child(value))
                .child(
                    div()
                        .text(TEXT_MD_STRONG)
                        .text_color(t.text_secondary)
                        .child(unit),
                )
        } else {
            reading.when(known, |reading| {
                reading.child(
                    div()
                        .text(TEXT_LG)
                        .text_color(t.text_secondary)
                        .child("Idle"),
                )
            })
        };
        // What torrents send stands at the end of the same baseline, while
        // something is sent.
        let up = self.list.total_up_speed();
        let reading = reading.when(up > 0, |reading| {
            reading.child(
                div()
                    .debug_selector(|| "meter-up".to_owned())
                    .flex_none()
                    .ml_auto()
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .child(words::up_speed(up)),
            )
        });
        let samples = self.speeds.iter().copied().collect();
        div()
            .flex_none()
            .h(px(METER_H))
            .flex()
            .flex_col()
            .px(px(SP_16))
            .py(px(SP_12))
            .border_t(px(BORDER))
            .border_color(t.border_hairline)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_between()
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .child("Download")
                    .when(known, |line| {
                        line.child(div().text_color(limit_color).child(limit_text))
                    }),
            )
            .child(reading)
            // The graph stands 8 px under the reading; under the graph there
            // is only the meter's own padding.
            .child(
                speed_graph(samples, SPEED_SAMPLES_METER, &[], limit, t)
                    .flex_none()
                    .w_full()
                    .h(px(METER_GRAPH_H))
                    .mt(px(SP_8)),
            )
    }
}
