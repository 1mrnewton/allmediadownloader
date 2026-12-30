//! The Log tab: what happened to the download, line by line.

use gpui::{AnyElement, Context, Div, div, prelude::*, px};

use super::{DetailsEvent, DetailsPane, LogLine, parts::nothing, words};
use crate::{
    format,
    theme::{
        CONTROL_SM, FeaturesExt, LOG_COL_TIME, SP_8, SP_12, SP_16, TEXT_SM, TextExt, Theme,
        features_data,
    },
    ui::{Button, ButtonKind, ButtonSize},
};

/// The room at the right of the lines that the Copy button takes. (The
/// design gives no number; it is wider than the button in every font.)
const COPY_ROOM: f32 = 64.;

impl DetailsPane {
    pub(super) fn render_log(&self, log: &[LogLine], t: &Theme, cx: &Context<Self>) -> AnyElement {
        if log.is_empty() {
            return nothing(words::NO_LOG, t).into_any_element();
        }
        let copy = Button::new("copy log", "Copy")
            .kind(ButtonKind::Quiet)
            .size(ButtonSize::Small)
            .on_press(cx.listener(|_, _, _, cx| cx.emit(DetailsEvent::CopyLog)));
        let lines = log.iter().map(|line| log_line(line, t));
        div()
            .relative()
            .size_full()
            .child(
                self.scrolling()
                    .py(px(SP_12))
                    .pl(px(SP_16))
                    .pr(px(SP_16 + COPY_ROOM))
                    .text(TEXT_SM)
                    .features(features_data())
                    .children(lines),
            )
            .child(
                div()
                    .absolute()
                    .top(px(SP_8))
                    .right(px(SP_12))
                    .h(px(CONTROL_SM))
                    .child(copy),
            )
            .child(self.area_bar.clone())
            .into_any_element()
    }
}

fn log_line(line: &LogLine, t: &Theme) -> Div {
    let time = line.at.and_then(format::clock).unwrap_or_default();
    let ink = if line.is_error {
        t.state_failed
    } else {
        t.text_secondary
    };
    div()
        .flex()
        .flex_none()
        .items_start()
        .child(
            div()
                .flex_none()
                .w(px(LOG_COL_TIME))
                .text_color(t.text_tertiary)
                .child(time),
        )
        // The text as gpui wraps it, not `cut_text`: there may be hundreds of
        // lines, and each frame lays out all of them.
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(line.text.clone())
                .text_color(ink),
        )
}
