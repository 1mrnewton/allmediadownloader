//! The Speed tab: the last five minutes as a graph (§5.6). It is the drawing
//! of the meter in the sidebar, larger, with a scale and with the upload.

use gpui::{
    AnyElement, Bounds, Canvas, Context, Div, Hsla, MouseMoveEvent, PathBuilder, Pixels, Point,
    Window, canvas, div, fill, point, prelude::*, px, relative, size,
};

use super::{DetailsPane, Sample, Speeds, parts::nothing, words};
use crate::{
    format,
    theme::{
        BORDER, CHART_DASH, CHART_LINE, CHART_LINE_THIN, MS_SPEED_SAMPLE, R_MD, SP_4, SP_8, SP_12,
        SP_16, SPEED_SAMPLES_GRAPH, TEXT_SM, TEXT_XS, TextExt, Theme,
    },
    ui::floating,
};

/// The room at the right for the values of the scale: the widest is
/// "1000 KB/s". (The design gives no number.)
const VALUES_W: f32 = 60.;
/// Where the lines of the scale are.
const LINES: [f32; 3] = [0.25, 0.5, 0.75];
/// The labels under the graph, one a minute.
const TIMES: [&str; 6] = ["5m", "4m", "3m", "2m", "1m", "now"];

/// The steps between the samples of a full graph.
const STEPS: usize = SPEED_SAMPLES_GRAPH - 1;

/// What the numbers say about the drawing.
#[derive(Clone, Debug, PartialEq)]
struct Scale {
    /// The speed at the top, in bytes per second.
    ceiling: u64,
    has_upload: bool,
    /// Something was transferred. Without that there is only the baseline.
    has_any: bool,
}

impl Scale {
    fn of(speeds: &Speeds) -> Self {
        let samples = speeds.samples().iter();
        let largest = |of: fn(&Sample) -> u64| samples.clone().map(of).max().unwrap_or(0);
        let (down, up) = (largest(|sample| sample.down), largest(|sample| sample.up));
        Self {
            ceiling: format::graph_ceiling(down.max(up), format::GRAPH_FLOOR),
            has_upload: up > 0,
            has_any: down.max(up) > 0,
        }
    }

    /// How high a speed is, as a part of the height.
    fn height(&self, speed: u64) -> f32 {
        ((speed as f64 / self.ceiling as f64) as f32).clamp(0., 1.)
    }

    /// Where the limit is, if the graph is high enough to have it.
    fn limit(&self, limit: Option<u64>) -> Option<f32> {
        let limit = limit.filter(|&limit| self.has_any && limit <= self.ceiling)?;
        Some(self.height(limit))
    }

    fn value_at(&self, height: f32) -> u64 {
        (self.ceiling as f64 * f64::from(height)) as u64
    }
}

/// Where the sample of so many seconds ago is, as a part of the width. The
/// newest is at the right edge.
fn place_of(ago: usize) -> f32 {
    1. - ago as f32 / STEPS as f32
}

/// The sample next to a place of the graph, in seconds ago.
fn ago_at(place: f32) -> usize {
    ((1. - place.clamp(0., 1.)) * STEPS as f32).round() as usize
}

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
        let scale = Scale::of(speeds);
        let graph = div()
            .id("speed graph")
            .debug_selector(|| "speed graph".into())
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(self.graph_place())
            .child(drawing(speeds, &scale, t).absolute().inset_0())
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
            .map(|at| ago_at((at.x - bounds.left()) / bounds.size.width));
        // Most moves stay with the same sample.
        if pointed != self.pointed {
            self.pointed = pointed;
            cx.notify();
        }
    }

    /// The line at the sample under the pointer, and what it was.
    fn reading(&self, speeds: &Speeds, scale: &Scale, t: &Theme) -> Option<Div> {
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
        let place = place_of(ago);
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
fn values(scale: &Scale) -> Div {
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

/// The lines of the scale, the area and the line of the download, the line
/// of the upload, and the limit.
fn drawing(speeds: &Speeds, scale: &Scale, t: &Theme) -> Canvas<()> {
    let samples: Vec<Sample> = speeds.samples().iter().copied().collect();
    let limit = scale.limit(speeds.limit);
    let (scale, t) = (scale.clone(), *t);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let thin = px(CHART_LINE_THIN);
            let at = |place: f32, height: f32| {
                point(
                    bounds.left() + bounds.size.width * place,
                    bounds.bottom() - bounds.size.height * height,
                )
            };
            let across =
                |y: Pixels| Bounds::new(point(bounds.left(), y), size(bounds.size.width, thin));
            let baseline = fill(across(bounds.bottom() - thin), t.chart_grid);
            if !scale.has_any {
                window.paint_quad(baseline);
                return;
            }
            for height in LINES {
                window.paint_quad(fill(across(at(0., height).y.round()), t.chart_grid));
            }
            let line_of = |of: fn(&Sample) -> u64| -> Vec<Point<Pixels>> {
                let newest = samples.len() - 1;
                let places = samples.iter().enumerate();
                places
                    .map(|(ix, sample)| at(place_of(newest - ix), scale.height(of(sample))))
                    .collect()
            };

            let down = line_of(|sample| sample.down);
            if let [first, .., last] = down[..] {
                let mut under = PathBuilder::fill();
                under.move_to(point(first.x, bounds.bottom()));
                for &p in &down {
                    under.line_to(p);
                }
                under.line_to(point(last.x, bounds.bottom()));
                under.close();
                paint(under, t.chart_down_area, window);
            }
            window.paint_quad(baseline);
            if let Some(height) = limit {
                let mut dashes =
                    PathBuilder::stroke(thin).dash_array(&[px(CHART_DASH.0), px(CHART_DASH.1)]);
                dashes.move_to(at(0., height));
                dashes.line_to(at(1., height));
                paint(dashes, t.chart_limit, window);
            }
            if scale.has_upload {
                curve(
                    &line_of(|sample| sample.up),
                    CHART_LINE_THIN,
                    t.chart_up,
                    window,
                );
            }
            curve(&down, CHART_LINE, t.chart_down, window);
        },
    )
}

/// Straight from sample to sample.
fn curve(points: &[Point<Pixels>], width: f32, color: Hsla, window: &mut Window) {
    let [first, rest @ ..] = points else {
        return;
    };
    let mut curve = PathBuilder::stroke(px(width));
    curve.move_to(*first);
    for &p in rest {
        curve.line_to(p);
    }
    if !rest.is_empty() {
        paint(curve, color, window);
    }
}

/// A path that cannot be built is left out: it is a drawing, not data.
fn paint(path: PathBuilder, color: Hsla, window: &mut Window) {
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;

    fn scale(samples: &[(u64, u64)]) -> Scale {
        let mut speeds = Speeds::default();
        for (second, &(down, up)) in samples.iter().enumerate() {
            speeds.push(Sample { down, up }, second as i64 * 1000);
        }
        Scale::of(&speeds)
    }

    #[test]
    fn the_scale_is_the_next_step_over_the_largest_sample() {
        let ceiling = |down| scale(&[(0, 0), (down, 0), (1, 0)]).ceiling;
        for (largest, expected) in [
            (90 * KB, 100 * KB),
            (101 * KB, 200 * KB),
            (201 * KB, 500 * KB),
            (MB, MB),
            (MB + 1, 2 * MB),
            (2 * MB + 1, 5 * MB),
            (6 * MB, 10 * MB),
            (12 * MB, 20 * MB),
        ] {
            assert_eq!(ceiling(largest), expected, "{largest}");
        }
    }

    #[test]
    fn the_scale_is_never_under_100_kb() {
        assert_eq!(scale(&[(3, 0)]).ceiling, 100 * KB);
        assert_eq!(scale(&[(0, 0)]).ceiling, 100 * KB);
        assert!(!scale(&[(0, 0)]).has_any);
    }

    #[test]
    fn the_upload_counts_when_there_is_any() {
        assert!(!scale(&[(3 * MB, 0)]).has_upload);
        let both = scale(&[(MB, 3 * MB)]);
        assert!(both.has_upload);
        assert_eq!(both.ceiling, 5 * MB);
    }

    #[test]
    fn heights_are_parts_of_the_ceiling() {
        let scale = scale(&[(4 * MB, 0)]);
        assert_eq!(scale.height(5 * MB), 1.);
        assert_eq!(scale.height(9 * MB), 1.);
        assert_eq!(scale.height(0), 0.);
        assert!((scale.height(2 * MB) - 0.4).abs() < 1e-6);
        let values = LINES.map(|line| format::speed(scale.value_at(line)));
        assert_eq!(values, ["1.25 MB/s", "2.50 MB/s", "3.75 MB/s"]);
    }

    #[test]
    fn a_limit_over_the_scale_is_not_drawn() {
        let some = scale(&[(4 * MB, 0)]);
        assert_eq!(some.limit(Some(5 * MB)), Some(1.));
        assert_eq!(some.limit(Some(6 * MB)), None);
        assert_eq!(some.limit(None), None);
        assert_eq!(scale(&[(0, 0)]).limit(Some(50 * KB)), None);
    }

    #[test]
    fn a_place_belongs_to_the_sample_nearest_to_it() {
        assert_eq!(ago_at(1.), 0);
        assert_eq!(ago_at(0.), STEPS);
        assert_eq!((ago_at(-3.), ago_at(7.)), (STEPS, 0));
        for ago in [0, 1, 150, STEPS] {
            assert_eq!(ago_at(place_of(ago)), ago);
        }
    }
}
