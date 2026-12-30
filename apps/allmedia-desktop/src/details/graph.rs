//! The Speed tab: the last five minutes as a graph (§5.6). It is the drawing
//! of the meter in the sidebar, larger, with a scale and with the upload.

use gpui::{
    AnyElement, Context, Div, MouseMoveEvent, Pixels, Point, canvas, div, prelude::*, px, relative,
};

use super::{DetailsPane, Speeds, parts::nothing, words};
use crate::{
    format,
    theme::{
        BORDER, MS_SPEED_SAMPLE, R_MD, SP_4, SP_8, SP_12, SP_16, SPEED_SAMPLES_GRAPH, TEXT_SM,
        TEXT_XS, TextExt, Theme,
    },
    ui::{GraphScale, ago_at, floating, place_of, speed_graph},
};

/// The room at the right for the values of the scale: the widest is
/// "1000 KB/s". (The design gives no number.)
const VALUES_W: f32 = 60.;
/// Where the lines of the scale are.
const LINES: [f32; 3] = [0.25, 0.5, 0.75];
/// The labels under the graph, one a minute.
const TIMES: [&str; 6] = ["5m", "4m", "3m", "2m", "1m", "now"];

impl DetailsPane {
    pub(super) fn render_speed(
        &self,
        speeds: &Speeds,
        t: &Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        if speeds.samples().is_empty() {
            return nothing(words::NO_SPEED, t).into_any_element();
        }
        let scale = GraphScale::of(speeds.samples());
        let samples = speeds.samples().iter().copied().collect();
        let drawing = speed_graph(samples, SPEED_SAMPLES_GRAPH, &LINES, speeds.limit, t);
        let graph = div()
            .id("speed graph")
            .debug_selector(|| "speed graph".into())
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(self.graph_place())
            .child(drawing.absolute().inset_0())
            .children(self.reading(speeds, &scale, t))
            .on_mouse_move(cx.listener(|pane, event: &MouseMoveEvent, _, cx| {
                pane.point_at(Some(event.position), cx);
            }))
            .on_hover(cx.listener(|pane, over: &bool, _, cx| {
                if !over {
                    pane.point_at(None, cx);
                }
            }));
        div()
            .flex()
            .flex_col()
            .size_full()
            .px(px(SP_16))
            .py(px(SP_12))
            .text(TEXT_XS)
            .text_color(t.text_tertiary)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(graph)
                    .child(values(&scale)),
            )
            .child(times(scale.has_any))
            .into_any_element()
    }

    /// Remembers where the graph is, for the pointer.
    fn graph_place(&self) -> impl IntoElement + use<> {
        let place = self.graph.clone();
        canvas(move |bounds, _, _| place.set(bounds), |_, (), _, _| ())
            .absolute()
            .inset_0()
    }

    fn point_at(&mut self, pointer: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let bounds = self.graph.get();
        let pointed = pointer
            .filter(|_| bounds.size.width > px(0.))
            .map(|at| (at.x - bounds.left()) / bounds.size.width)
            .map(|place| ago_at(place, SPEED_SAMPLES_GRAPH));
        // Most moves stay with the same sample.
        if pointed != self.pointed {
            self.pointed = pointed;
            cx.notify();
        }
    }

    /// The line at the sample under the pointer, and what it was.
    fn reading(&self, speeds: &Speeds, scale: &GraphScale, t: &Theme) -> Option<Div> {
        let ago = self.pointed.filter(|_| scale.has_any)?;
        let samples = speeds.samples();
        let sample = samples.get(samples.len().checked_sub(ago + 1)?)?;
        let at = speeds.newest_at - ago as i64 * MS_SPEED_SAMPLE as i64;
        let mut text = format::speed(sample.down);
        if let Some(time) = format::clock(at) {
            text = format!("{time} · {text}");
        }
        if scale.has_upload {
            text = format!("{text} · ↑ {}", format::speed(sample.up));
        }
        let place = place_of(ago, SPEED_SAMPLES_GRAPH);
        let line = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(BORDER))
            .bg(t.border_control);
        let card = floating(R_MD, t)
            .absolute()
            .top_0()
            // On the side that has more room.
            .map(|card| {
                if place < 0.5 {
                    card.left(px(SP_8))
                } else {
                    card.right(px(SP_8))
                }
            })
            .px(px(SP_8))
            .py(px(SP_4))
            .text(TEXT_SM)
            .text_color(t.text_primary)
            .whitespace_nowrap()
            .debug_selector(|| "reading".into())
            .child(text);
        Some(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(place))
                .w(px(0.))
                .child(line)
                .child(card),
        )
    }
}

/// The speeds at the lines of the scale.
fn values(scale: &GraphScale) -> Div {
    let label = |height: f32| {
        // The middle of the text is on the line.
        div()
            .absolute()
            .right_0()
            .top(relative(1. - height))
            .mt(px(-TEXT_XS.line / 2.))
            .whitespace_nowrap()
            .child(format::speed(scale.value_at(height)))
    };
    let labels = scale.has_any.then(|| LINES.map(label));
    div()
        .relative()
        .flex_none()
        .w(px(VALUES_W))
        .children(labels.into_iter().flatten())
}

/// The minutes under the graph. The first begins with it and the last ends
/// with it; the others stand around their place.
fn times(shown: bool) -> Div {
    let last = TIMES.len() - 1;
    let labels = TIMES.iter().enumerate().map(|(ix, label)| {
        let place = div()
            .absolute()
            .top_0()
            .left(relative(ix as f32 / last as f32))
            .w(px(0.))
            .flex();
        let place = match ix {
            0 => place.justify_start(),
            _ if ix == last => place.justify_end(),
            _ => place.justify_center(),
        };
        place.child(div().flex_none().whitespace_nowrap().child(*label))
    });
    let labels = shown.then(|| labels.collect::<Vec<_>>());
    div()
        .relative()
        .flex_none()
        .h(px(TEXT_XS.line))
        .mt(px(SP_4))
        .mr(px(VALUES_W))
        .children(labels.into_iter().flatten())
}
