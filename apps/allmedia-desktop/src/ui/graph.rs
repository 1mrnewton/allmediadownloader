//! The graph of a speed over time (§5.6), one sample a second: the meter at
//! the foot of the sidebar and the Speed tab of the details pane are the same
//! drawing in two sizes.

use gpui::{
    Bounds, Canvas, Hsla, PathBuilder, Pixels, Point, Window, canvas, fill, point, px, size,
};

use crate::{
    format,
    theme::{CHART_DASH, CHART_LINE, CHART_LINE_THIN, Theme},
};

/// Bytes per second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sample {
    pub(crate) down: u64,
    pub(crate) up: u64,
}

/// What the numbers say about the drawing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GraphScale {
    /// The speed at the top, in bytes per second.
    ceiling: u64,
    /// Something was uploaded: there is a line for it.
    pub(crate) has_upload: bool,
    /// Something was transferred. Without that there is only the baseline.
    pub(crate) has_any: bool,
}

impl GraphScale {
    pub(crate) fn of<'a>(samples: impl IntoIterator<Item = &'a Sample>) -> Self {
        let (mut down, mut up) = (0, 0);
        for sample in samples {
            (down, up) = (sample.down.max(down), sample.up.max(up));
        }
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

    /// The speed at a part of the height.
    pub(crate) fn value_at(&self, height: f32) -> u64 {
        (self.ceiling as f64 * f64::from(height)) as u64
    }
}

/// Where the sample of so many seconds ago is, as a part of the width of a
/// graph with `room` for that many samples. The newest is at the right edge.
pub(crate) fn place_of(ago: usize, room: usize) -> f32 {
    1. - ago as f32 / (room - 1) as f32
}

/// The sample next to a place of such a graph, in seconds ago.
pub(crate) fn ago_at(place: f32, room: usize) -> usize {
    ((1. - place.clamp(0., 1.)) * (room - 1) as f32).round() as usize
}

/// The area and the line of the download, the line of the upload if there was
/// any, the limit, and a line at each of these parts of the height. The
/// oldest sample comes first, and a full graph has `room` of them.
pub(crate) fn speed_graph(
    samples: Vec<Sample>,
    room: usize,
    lines: &'static [f32],
    limit: Option<u64>,
    t: &Theme,
) -> Canvas<()> {
    let t = *t;
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let scale = GraphScale::of(&samples);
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
            for &height in lines {
                window.paint_quad(fill(across(at(0., height).y.round()), t.chart_grid));
            }
            let line_of = |of: fn(&Sample) -> u64| -> Vec<Point<Pixels>> {
                let newest = samples.len() - 1;
                let places = samples.iter().enumerate();
                places
                    .map(|(ix, sample)| at(place_of(newest - ix, room), scale.height(of(sample))))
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
            if let Some(height) = scale.limit(limit) {
                let mut dashes =
                    PathBuilder::stroke(thin).dash_array(&[px(CHART_DASH.0), px(CHART_DASH.1)]);
                dashes.move_to(at(0., height));
                dashes.line_to(at(1., height));
                paint(dashes, t.chart_limit, window);
            }
            if scale.has_upload {
                let up = line_of(|sample| sample.up);
                curve(&up, CHART_LINE_THIN, t.chart_up, window);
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

    fn scale(samples: &[(u64, u64)]) -> GraphScale {
        let sample = |&(down, up): &(u64, u64)| Sample { down, up };
        GraphScale::of(&samples.iter().map(sample).collect::<Vec<_>>())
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
        assert!(!scale(&[]).has_any);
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
        let values = [0.25, 0.5, 0.75].map(|line| format::speed(scale.value_at(line)));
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
        for room in [60, 300] {
            let oldest = room - 1;
            assert_eq!(ago_at(1., room), 0);
            assert_eq!(ago_at(0., room), oldest);
            assert_eq!((ago_at(-3., room), ago_at(7., room)), (oldest, 0));
            for ago in [0, 1, 40, oldest] {
                assert_eq!(ago_at(place_of(ago, room), room), ago);
            }
        }
    }
}
