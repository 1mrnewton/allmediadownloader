//! The speed meter at the foot of the sidebar: the limit, the speed now and
//! the last minute as a graph.

use gpui::{
    Bounds, Div, Hsla, PathBuilder, Pixels, Point, canvas, div, fill, point, prelude::*, px, size,
};

use super::MainView;
use crate::{
    format,
    theme::{
        BORDER, CHART_DASH, CHART_LINE, CHART_LINE_THIN, METER_GRAPH_H, METER_H, SP_4, SP_8, SP_12,
        SP_16, TEXT_LG, TEXT_MD_STRONG, TEXT_SM, TEXT_XL, TextExt, Theme,
    },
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
                speed_graph(self.speeds.iter().copied().collect(), limit, t)
                    .flex_none()
                    .w_full()
                    .h(px(METER_GRAPH_H))
                    .mt(px(SP_8)),
            )
    }
}

/// The last minute, one sample a second, newest at the right: a line over a
/// filled area, straight between samples. With every sample at zero only the
/// baseline is drawn.
fn speed_graph(samples: Vec<u64>, limit: Option<u64>, t: &Theme) -> gpui::Canvas<()> {
    let (grid, line, area, limit_line) =
        (t.chart_grid, t.chart_down, t.chart_down_area, t.chart_limit);
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let thin = px(CHART_LINE_THIN);
            let baseline = Bounds::new(
                point(bounds.left(), bounds.bottom() - thin),
                size(bounds.size.width, thin),
            );
            let largest = samples.iter().copied().max().unwrap_or(0);
            if largest == 0 || samples.len() < 2 {
                window.paint_quad(fill(baseline, grid));
                return;
            }
            let ceiling = format::graph_ceiling(largest, format::GRAPH_FLOOR) as f32;
            let step = bounds.size.width / (samples.len() - 1) as f32;
            let height_of =
                |speed: u64| bounds.size.height * (speed as f32 / ceiling).clamp(0., 1.);
            let points: Vec<Point<Pixels>> = samples
                .iter()
                .enumerate()
                .map(|(i, &speed)| {
                    point(
                        bounds.left() + step * i as f32,
                        bounds.bottom() - height_of(speed),
                    )
                })
                .collect();

            let mut under = PathBuilder::fill();
            under.move_to(point(bounds.left(), bounds.bottom()));
            for &p in &points {
                under.line_to(p);
            }
            under.line_to(point(bounds.right(), bounds.bottom()));
            under.close();
            paint(under, area, window);
            window.paint_quad(fill(baseline, grid));

            if let Some(limit) = limit.filter(|&limit| (limit as f32) <= ceiling) {
                let y = bounds.bottom() - height_of(limit);
                let mut dashes =
                    PathBuilder::stroke(thin).dash_array(&[px(CHART_DASH.0), px(CHART_DASH.1)]);
                dashes.move_to(point(bounds.left(), y));
                dashes.line_to(point(bounds.right(), y));
                paint(dashes, limit_line, window);
            }

            let mut curve = PathBuilder::stroke(px(CHART_LINE));
            curve.move_to(points[0]);
            for &p in &points[1..] {
                curve.line_to(p);
            }
            paint(curve, line, window);
        },
    )
}

/// A path that cannot be built is left out: it is a drawing, not data.
fn paint(path: PathBuilder, color: Hsla, window: &mut gpui::Window) {
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}
