//! The segment bar: a thin track with what is on disk drawn on it, and a
//! head where a connection is writing. It is drawn where the numbers say and
//! never moves between two updates.
//!
//! It has two sizes. [`segment_bar`] is the one of a row. [`details_bar`] is
//! the one of the details pane: with a scale, with the connections that try
//! again, and with a tooltip for each range.

use std::{rc::Rc, time::Duration};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, Canvas, Div, ElementId, Hsla, Pixels,
    SharedString, TransformationMatrix, Window, canvas, div, fill, point, prelude::*, px,
    quadratic, relative, size,
};

use super::{motion::Stage, tooltip::TooltipExt};
use crate::{
    assets,
    theme::{
        BAR_H, BAR_HEAD, BAR_RANGE_MIN, BAR_RETRY_H, BAR_TICK_H, BORDER, DETAILS_BAR_H,
        DETAILS_BAR_HEAD, MARK, MARK_RANGES, MS_DONE_FADE, MS_DONE_HOLD, R_BAR, ReduceMotion, SP_2,
        Theme,
    },
};

/// What a bar shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BarFill {
    /// The track alone.
    Empty,
    /// The download has just completed: the whole track in the colour of a
    /// finished download, held, then faded out. It plays once.
    Completed,
    /// One range from the start of the file.
    Range {
        fraction: f32,
        /// Live (transferring, finishing) or at rest (paused, queued).
        live: bool,
        /// A connection is writing at the range's end.
        head: bool,
    },
    /// Every range of the file that is on disk, in any order.
    #[allow(dead_code)] // For the details pane, and for the rows with it.
    Ranges {
        ranges: Rc<[BarRange]>,
        /// The size of the file.
        total: u64,
        /// As above. At rest nothing is written and nothing is tried again.
        live: bool,
    },
    /// The same for a torrent, whose pieces come from everywhere at once: a
    /// column of the bar is filled when all that lies under it is there. So
    /// many small pieces do not look like the whole file.
    #[allow(dead_code)] // As above.
    Pieces {
        ranges: Rc<[BarRange]>,
        total: u64,
        live: bool,
    },
}

/// A range of a file that is on disk, in bytes. `end` is the first byte that
/// is not in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BarRange {
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) work: Work,
}

/// What happens at the end of a range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Work {
    #[default]
    Resting,
    /// A connection is writing there.
    Writing,
    /// The connection has failed and tries again.
    Retrying,
}

/// The two sizes of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Row,
    Details,
}

impl Look {
    fn height(self) -> f32 {
        match self {
            Self::Row => BAR_H,
            Self::Details => DETAILS_BAR_H,
        }
    }

    fn head(self) -> (f32, f32) {
        match self {
            Self::Row => BAR_HEAD,
            Self::Details => DETAILS_BAR_HEAD,
        }
    }
}

/// A bar that fills the width it is given. `id` names the animation of a
/// completed bar and has to differ from row to row.
pub(crate) fn segment_bar(id: impl Into<ElementId>, fill: BarFill, t: &Theme) -> AnyElement {
    let bar = frame().child(track(t.seg_empty));
    match fill {
        BarFill::Empty => bar.into_any_element(),
        BarFill::Completed => frame()
            .child(Completion {
                id: id.into(),
                color: t.seg_done_ok,
            })
            .into_any_element(),
        BarFill::Range {
            fraction,
            live,
            head,
        } => {
            let color = if live { t.seg_done } else { t.seg_paused };
            bar.child(range(0., fraction, color, head.then_some(t.seg_head)))
                .into_any_element()
        }
        BarFill::Ranges {
            ranges,
            total,
            live,
        } => {
            let place = move |width| ranges_on(&ranges, total, live, width, Look::Row);
            bar.child(drawing(place, live, Look::Row, None, t))
                .into_any_element()
        }
        BarFill::Pieces {
            ranges,
            total,
            live,
        } => {
            let place = move |width| pieces_on(&ranges, total, width);
            bar.child(drawing(place, live, Look::Row, None, t))
                .into_any_element()
        }
    }
}

/// Gives the text of the tooltip of a range, by its place in the list.
#[allow(dead_code)] // For the details pane.
pub(crate) type RangeTip = Rc<dyn Fn(usize) -> SharedString>;

/// The bar of the details pane, with the scale under it. It fills the width
/// it is given.
#[allow(dead_code)] // As above.
pub(crate) fn details_bar(
    id: impl Into<ElementId>,
    fill: BarFill,
    tip: Option<RangeTip>,
    t: &Theme,
) -> AnyElement {
    let id = id.into();
    let look = Look::Details;
    let bar = || details_frame().child(track(t.seg_empty));
    let bar = match fill {
        BarFill::Empty => bar(),
        BarFill::Completed => details_frame().child(Completion {
            id: id.clone(),
            color: t.seg_done_ok,
        }),
        BarFill::Range {
            fraction,
            live,
            head,
        } => bar().child(drawing(
            move |width| one_range_on(fraction, live && head, width, look),
            live,
            look,
            None,
            t,
        )),
        BarFill::Ranges {
            ranges,
            total,
            live,
        } => bar().child(drawing(
            move |width| ranges_on(&ranges, total, live, width, look),
            live,
            look,
            tip,
            t,
        )),
        BarFill::Pieces {
            ranges,
            total,
            live,
        } => bar().child(drawing(
            move |width| pieces_on(&ranges, total, width),
            live,
            look,
            None,
            t,
        )),
    };
    div()
        .id(id)
        .w_full()
        .flex_none()
        .child(bar)
        .child(scale(t))
        .into_any_element()
}

/// The bar of the details pane for work without a number. It is as high as
/// the other one, and has no scale: there is no size to measure.
#[allow(dead_code)] // As above.
pub(crate) fn details_working_bar(stage: &Stage, t: &Theme) -> Div {
    div().w_full().flex_none().pb(px(BAR_TICK_H)).child(
        details_frame()
            .child(track(t.seg_empty))
            .child(stage.block(t.accent)),
    )
}

/// The quarters of the file.
fn scale(t: &Theme) -> Div {
    let tick = || {
        div()
            .absolute()
            .top_0()
            .w(px(BORDER))
            .h(px(BAR_TICK_H))
            .bg(t.border_control)
    };
    let inner = [0., 0.25, 0.5, 0.75].map(|at| tick().left(relative(at)));
    div()
        .relative()
        .w_full()
        .h(px(BAR_TICK_H))
        .children(inner)
        // The last one ends with the bar.
        .child(tick().right_0())
}

/// The bar of work without a number: a block crosses the track at a steady
/// rate. `stage` moves it.
pub(crate) fn working_bar(stage: &Stage, t: &Theme) -> Div {
    frame()
        .child(track(t.seg_empty))
        .child(stage.block(t.accent))
}

/// The track of a download that has just completed. Nothing is left of the
/// bar when the fade ends, the track included: the row is a record then.
/// When motion is reduced it is one from the start.
#[derive(IntoElement)]
struct Completion {
    id: ElementId,
    color: Hsla,
}

impl RenderOnce for Completion {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let step = Duration::from_millis(MS_DONE_HOLD + MS_DONE_FADE);
        div()
            .absolute()
            .inset_0()
            .children((!ReduceMotion::is_on(cx)).then(|| {
                track(self.color).with_animation(self.id, Animation::new(step), |track, at| {
                    track.opacity(completion_opacity(at))
                })
            }))
    }
}

/// The product's mark at the size of a row bar: a track with two ranges and
/// their heads. It never moves and has no colour.
pub(crate) fn mark_bar(t: &Theme) -> Div {
    frame()
        .child(track(t.seg_empty))
        .children(MARK_RANGES.map(|(from, to)| range(from, to, t.seg_paused, Some(t.seg_head))))
}

fn frame() -> Div {
    div().relative().w_full().h(px(BAR_H))
}

fn details_frame() -> Div {
    div().relative().w_full().h(px(DETAILS_BAR_H))
}

fn track(color: Hsla) -> Div {
    div().absolute().inset_0().rounded(px(R_BAR)).bg(color)
}

/// How much of the completed bar shows at a point of its step, from 0 at
/// the start to 1 at the end: all of it through the hold, then less and
/// less, slowly at first, through the fade.
fn completion_opacity(at: f32) -> f32 {
    let (hold, fade) = (MS_DONE_HOLD as f32, MS_DONE_FADE as f32);
    let faded = ((at * (hold + fade) - hold) / fade).clamp(0., 1.);
    1. - quadratic(faded)
}

/// The least width a range is drawn at, whatever the track's width makes of
/// its fractions. A range with a head is never thinner than the head, so a
/// start can be seen; a range that holds anything is never thinner than one
/// pixel, so a little saved progress can be seen beside its "<1%". An empty
/// range without a head is not drawn at all.
fn least_width(from: f32, to: f32, head: bool) -> Option<f32> {
    if head {
        Some(BAR_HEAD.0)
    } else if to > from {
        Some(BAR_RANGE_MIN)
    } else {
        None
    }
}

/// A square-ended range between two fractions of the track. A head sits at
/// its end and stands above and below the track.
fn range(from: f32, to: f32, color: Hsla, head: Option<Hsla>) -> Div {
    let (from, to) = (from.clamp(0., 1.), to.clamp(0., 1.));
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(relative(from))
        .w(relative((to - from).max(0.)))
        .when_some(least_width(from, to, head.is_some()), |range, least| {
            range.min_w(px(least))
        })
        .bg(color)
        .children(head.map(|head| {
            div()
                .absolute()
                .right_0()
                .top(px((BAR_H - BAR_HEAD.1) / 2.))
                .w(px(BAR_HEAD.0))
                .h(px(BAR_HEAD.1))
                .bg(head)
        }))
}

// ---- a list of ranges -----------------------------------------------------------

/// A part of the track, in px from its left end.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    from: f32,
    to: f32,
}

/// What is drawn on a track, in px from its left end.
#[derive(Clone, Debug, Default, PartialEq)]
struct Drawn {
    /// At the full height of the bar.
    solid: Vec<Span>,
    /// At half its height.
    retrying: Vec<Span>,
    /// The left edge of each head.
    heads: Vec<f32>,
    /// The left edge of the mark of each range that is tried again.
    marks: Vec<f32>,
    /// What belongs to each range, by its place in the list.
    places: Vec<(usize, Span)>,
}

/// Where a byte of a file of `total` lies on a track of `width`. The sizes
/// are too large for the steps of an `f32`, so it is worked out in `f64`.
fn at_byte(byte: u64, total: u64, width: f32) -> f64 {
    byte.min(total) as f64 / total as f64 * f64::from(width)
}

/// Puts the ranges of a file on a track of `width`. They may come in any
/// order, and more of them than the track has pixels.
fn ranges_on(ranges: &[BarRange], total: u64, live: bool, width: f32, look: Look) -> Drawn {
    let mut drawn = Drawn::default();
    if total == 0 || width <= 0. {
        return drawn;
    }
    let mut order: Vec<usize> = (0..ranges.len()).collect();
    order.sort_by_key(|&ix| (ranges[ix].start, ranges[ix].end));

    let head_width = look.head().0;
    // The end of a range that is tried again, until it is known how much
    // empty track follows.
    let mut waiting: Option<f32> = None;
    let mut last_is_retry = false;
    for ix in order {
        let BarRange { start, end, work } = ranges[ix];
        if start > end || start >= total {
            continue;
        }
        let head = live && work == Work::Writing;
        // Only the details have the room to tell it from the others.
        let retry = live && work == Work::Retrying && look == Look::Details;
        let least = if head {
            head_width
        } else if end > start {
            BAR_RANGE_MIN
        } else if retry {
            0.
        } else {
            continue;
        };
        let from = at_byte(start, total, width) as f32;
        let to = (at_byte(end, total, width) as f32).max(from + least);
        // At the very end of the file the least width goes to the left.
        let span = Span {
            from: from.min(width - least).max(0.),
            to: to.min(width),
        };

        if let Some(end) = waiting.take() {
            drawn.mark_after(end, span.from);
        }
        if retry {
            waiting = Some(span.to);
        }
        drawn.places.push((ix, span));
        if head {
            let at = (span.to - head_width).max(0.);
            if drawn
                .heads
                .last()
                .is_none_or(|last| at - last >= head_width)
            {
                drawn.heads.push(at);
            }
        }
        let spans = if retry {
            &mut drawn.retrying
        } else {
            &mut drawn.solid
        };
        if span.to > span.from {
            match spans.last_mut() {
                Some(last) if last_is_retry == retry && span.from - last.to < BAR_RANGE_MIN => {
                    last.to = last.to.max(span.to);
                }
                _ => spans.push(span),
            }
            last_is_retry = retry;
        }
    }
    if let Some(end) = waiting {
        drawn.mark_after(end, width);
    }
    drawn
}

impl Drawn {
    /// Puts the mark behind a range that is tried again, if there is room
    /// for it before the track is filled again at `next`. The mark belongs
    /// to the range, which was placed last.
    fn mark_after(&mut self, end: f32, next: f32) {
        if next - end < SP_2 + MARK + SP_2 {
            return;
        }
        let mark = end + SP_2;
        self.marks.push(mark);
        if let Some((_, span)) = self.places.last_mut() {
            span.to = mark + MARK;
        }
    }
}

impl Drawn {
    /// Where the pointer finds the tooltip of each range. No place lies on
    /// another, and none is narrower than a pixel: of the ranges that share
    /// one, the first has it. So there are never more than the bar has pixels.
    fn tip_places(&self) -> Vec<(usize, Span)> {
        // A pixel that lost its last digits in a division is still one.
        const PIXEL: f32 = 0.99;
        let mut taken = 0_f32;
        let places = self.places.iter().filter_map(|&(ix, span)| {
            let from = span.from.max(taken);
            if span.to - from < PIXEL {
                return None;
            }
            taken = span.to;
            Some((ix, Span { from, to: span.to }))
        });
        places.collect()
    }
}

/// One range from the start of the file.
fn one_range_on(fraction: f32, head: bool, width: f32, look: Look) -> Drawn {
    // As good as any size, and the fraction has no more digits than this.
    const WHOLE: u64 = 1 << 24;
    let range = BarRange {
        start: 0,
        end: (f64::from(fraction.clamp(0., 1.)) * WHOLE as f64) as u64,
        work: if head { Work::Writing } else { Work::Resting },
    };
    ranges_on(&[range], WHOLE, head, width, look)
}

/// Puts the pieces of a torrent on a track of `width`: the columns, one
/// pixel each, under which nothing is missing.
fn pieces_on(ranges: &[BarRange], total: u64, width: f32) -> Drawn {
    let mut drawn = Drawn::default();
    if total == 0 || width <= 0. {
        return drawn;
    }
    let mut ranges: Vec<(u64, u64)> = ranges
        .iter()
        .filter(|range| range.start < range.end)
        .map(|range| (range.start, range.end))
        .collect();
    ranges.sort_unstable();
    // A seam that lies on the edge of a column is on it, whatever the last
    // digits of the division say.
    const EXACT: f64 = 1e-6;
    let mut fill = |start: u64, end: u64| {
        let from = (at_byte(start, total, width) - EXACT).ceil() as f32;
        let to = if end >= total {
            width
        } else {
            (at_byte(end, total, width) + EXACT).floor() as f32
        };
        if to > from {
            drawn.solid.push(Span { from, to });
        }
    };
    // Pieces that touch are one: a column may lie over the seam.
    let mut open: Option<(u64, u64)> = None;
    for (start, end) in ranges {
        open = match open {
            Some((from, to)) if start <= to => Some((from, to.max(end))),
            Some((from, to)) => {
                fill(from, to);
                Some((start, end))
            }
            None => Some((start, end)),
        };
    }
    if let Some((from, to)) = open {
        fill(from, to);
    }
    drawn
}

/// Draws what `place` puts on a track of the width this turns out to have.
fn drawing(
    place: impl Fn(f32) -> Drawn + 'static,
    live: bool,
    look: Look,
    tip: Option<RangeTip>,
    t: &Theme,
) -> Canvas<(Drawn, Vec<AnyElement>)> {
    let color = if live { t.seg_done } else { t.seg_paused };
    let (retry, head, warning) = (t.seg_retry, t.seg_head, t.state_warning);
    canvas(
        move |bounds: Bounds<Pixels>, window, cx| {
            let drawn = place(bounds.size.width.into());
            let tips = tip.map_or_else(Vec::new, |tip| {
                let tips = drawn.tip_places().into_iter();
                tips.map(|(ix, span)| range_tip(ix, span, tip(ix), bounds, window, cx))
                    .collect()
            });
            (drawn, tips)
        },
        move |bounds, (drawn, tips), window, cx| {
            // On the pixels of the screen, so that every edge is sharp.
            let scale = window.scale_factor();
            let sharp = |x: f32| bounds.left() + px((x * scale).round() / scale);
            let block = |from: f32, to: f32, top: f32, height: f32| {
                let top = bounds.top() + px(top);
                Bounds::from_corners(point(sharp(from), top), point(sharp(to), top + px(height)))
            };
            let bar = look.height();
            for span in &drawn.solid {
                window.paint_quad(fill(block(span.from, span.to, 0., bar), color));
            }
            for span in &drawn.retrying {
                let lower = block(span.from, span.to, bar - BAR_RETRY_H, BAR_RETRY_H);
                window.paint_quad(fill(lower, retry));
            }
            let (width, height) = look.head();
            for &at in &drawn.heads {
                let tick = block(at, at + width, (bar - height) / 2., height);
                window.paint_quad(fill(tick, head));
            }
            for &at in &drawn.marks {
                let mark = block(at, at + MARK, (bar - MARK) / 2., MARK);
                let unit = TransformationMatrix::unit();
                // The half height says the same as the mark.
                let _ = window.paint_svg(mark, assets::icon("mark-warning"), unit, warning, cx);
            }
            for mut tip in tips {
                tip.paint(window, cx);
            }
        },
    )
    .absolute()
    .inset_0()
}

/// An unseen element over a range, for its tooltip.
fn range_tip(
    ix: usize,
    span: Span,
    text: SharedString,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let mut over = div()
        .id(("range", ix))
        .debug_selector(move || format!("range {ix}"))
        .size_full()
        .tip(text)
        .into_any_element();
    let place = bounds.origin + point(px(span.from), px(0.));
    let room = size(px(span.to - span.from), bounds.size.height);
    over.prepaint_as_root(place, room.into(), window, cx);
    over
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_completed_bar_holds_and_then_fades_out() {
        let step = (MS_DONE_HOLD + MS_DONE_FADE) as f32;
        let at = |ms: f32| completion_opacity(ms / step);
        // All of it through the hold.
        assert_eq!(at(0.), 1.);
        assert_eq!(at(MS_DONE_HOLD as f32 / 2.), 1.);
        assert_eq!(at(MS_DONE_HOLD as f32), 1.);
        // Then down, and gone at the end.
        let half = at(MS_DONE_HOLD as f32 + MS_DONE_FADE as f32 / 2.);
        assert!(half < 1. && half > 0.5, "{half}");
        assert_eq!(completion_opacity(1.), 0.);
        // Never up again on the way.
        let mut last = 1.;
        for i in 0..=100 {
            let now = completion_opacity(i as f32 / 100.);
            assert!(now <= last, "at {i}%: {now} after {last}");
            last = now;
        }
    }

    #[test]
    fn a_range_that_holds_anything_is_at_least_a_pixel_wide() {
        // 0.1% of a 200 px track is a fifth of a pixel.
        assert_eq!(least_width(0., 0.001, false), Some(BAR_RANGE_MIN));
        assert_eq!(least_width(0.6, 0.78, false), Some(BAR_RANGE_MIN));
    }

    #[test]
    fn a_range_with_a_head_is_at_least_as_wide_as_the_head() {
        assert_eq!(least_width(0., 0.001, true), Some(BAR_HEAD.0));
        // A transfer that has nothing yet still shows where it starts.
        assert_eq!(least_width(0., 0., true), Some(BAR_HEAD.0));
    }

    #[test]
    fn an_empty_range_at_rest_has_no_width() {
        assert_eq!(least_width(0., 0., false), None);
        assert_eq!(least_width(0.5, 0.5, false), None);
    }

    // ---- a list of ranges ---------------------------------------------------

    const GB: u64 = 1024 * 1024 * 1024;

    fn on_disk(start: u64, end: u64, work: Work) -> BarRange {
        BarRange { start, end, work }
    }

    fn resting(start: u64, end: u64) -> BarRange {
        on_disk(start, end, Work::Resting)
    }

    fn span(from: f32, to: f32) -> Span {
        Span { from, to }
    }

    /// A file of 1000 bytes on a track of 1000 px: a byte is a pixel.
    fn details(ranges: &[BarRange]) -> Drawn {
        ranges_on(ranges, 1000, true, 1000., Look::Details)
    }

    #[test]
    fn ranges_lie_where_their_bytes_are() {
        let drawn = details(&[
            on_disk(0, 200, Work::Writing),
            resting(300, 400),
            on_disk(900, 1000, Work::Writing),
        ]);
        let solid = [span(0., 200.), span(300., 400.), span(900., 1000.)];
        assert_eq!(drawn.solid, solid);
        // Each head is the end of its range, and inside the track.
        assert_eq!(drawn.heads, [198., 998.]);
        assert_eq!((drawn.retrying, drawn.marks), (vec![], vec![]));
        assert_eq!(drawn.places, [(0, solid[0]), (1, solid[1]), (2, solid[2])]);
    }

    #[test]
    fn the_order_of_the_ranges_does_not_matter() {
        let mut ranges = vec![
            on_disk(700, 750, Work::Writing),
            on_disk(100, 150, Work::Retrying),
            resting(400, 500),
            on_disk(0, 50, Work::Writing),
        ];
        let mixed = details(&ranges);
        // A tooltip still finds the range it speaks of.
        assert_eq!(mixed.places[0], (3, span(0., 50.)));
        ranges.sort_by_key(|range| range.start);
        let sorted = details(&ranges);
        assert_eq!(mixed.solid, sorted.solid);
        assert_eq!(mixed.retrying, sorted.retrying);
        assert_eq!(mixed.heads, sorted.heads);
        assert_eq!(mixed.marks, sorted.marks);
    }

    #[test]
    fn one_byte_of_a_large_file_is_a_pixel() {
        let total = 100 * GB;
        for start in [0, 1, total / 3, total - 1] {
            let byte = [resting(start, start + 1)];
            let drawn = ranges_on(&byte, total, false, 200., Look::Row);
            let [only] = drawn.solid[..] else {
                panic!("one span, not {drawn:?}");
            };
            assert!((only.to - only.from - BAR_RANGE_MIN).abs() < 1e-3);
            assert!(only.from >= 0. && only.to <= 200., "{only:?}");
        }
    }

    #[test]
    fn ranges_less_than_a_pixel_apart_are_one() {
        // Ten bytes are a pixel.
        let on = |ranges: &[BarRange]| ranges_on(ranges, 1000, false, 100., Look::Row).solid;
        assert_eq!(on(&[resting(0, 100), resting(109, 200)]), [span(0., 20.)]);
        let apart = [span(0., 10.), span(11., 20.)];
        assert_eq!(on(&[resting(0, 100), resting(110, 200)]), apart);
        // One inside another takes nothing away from it.
        assert_eq!(on(&[resting(0, 500), resting(100, 200)]), [span(0., 50.)]);
    }

    #[test]
    fn thousands_of_ranges_are_never_more_than_the_pixels() {
        let total = 100 * GB;
        let step = total / 10_000;
        let ranges: Vec<_> = (0..10_000)
            .rev()
            .map(|i| resting(i * step, i * step + step / 2))
            .collect();
        let drawn = ranges_on(&ranges, total, true, 700., Look::Details);
        // Less than a tenth of a pixel lies between two of them.
        assert_eq!(drawn.solid.len(), 1);
        assert_eq!(drawn.places.len(), 10_000);

        let sparse: Vec<_> = ranges.iter().copied().skip(20).step_by(40).collect();
        let drawn = ranges_on(&sparse, total, true, 700., Look::Details);
        assert_eq!(drawn.solid.len(), sparse.len());
        for pair in drawn.solid.windows(2) {
            assert!(pair[1].from - pair[0].to >= BAR_RANGE_MIN);
        }
    }

    #[test]
    fn ranges_that_share_a_pixel_share_a_tooltip() {
        let total = 100 * GB;
        let step = total / 10_000;
        let ranges: Vec<_> = (0..10_000)
            .map(|i| resting(i * step, i * step + step / 2))
            .collect();
        let places = ranges_on(&ranges, total, true, 700., Look::Details).tip_places();
        assert!((600..=708).contains(&places.len()), "{}", places.len());
        for pair in places.windows(2) {
            assert!(pair[1].1.from >= pair[0].1.to, "{pair:?}");
        }

        // Ten bytes are a pixel. A wide range keeps its own, whatever begins
        // in the same pixel before it.
        let tips =
            |ranges: &[BarRange]| ranges_on(ranges, 1000, true, 100., Look::Details).tip_places();
        let wide = tips(&[resting(0, 2), resting(3, 4), resting(5, 500)]);
        assert_eq!(wide, [(0, span(0., 1.)), (2, span(1., 50.))]);
        // Where there is room, each is where it is drawn.
        let apart = [on_disk(0, 100, Work::Retrying), resting(500, 600)];
        let drawn = ranges_on(&apart, 1000, true, 1000., Look::Details);
        assert_eq!(drawn.tip_places(), drawn.places);
        // Nothing to point at.
        assert_eq!(tips(&[on_disk(995, 995, Work::Retrying)]), []);
    }

    #[test]
    fn a_head_is_there_before_the_first_byte_and_after_the_last() {
        let start = details(&[on_disk(500, 500, Work::Writing)]);
        assert_eq!(start.solid, [span(500., 502.)]);
        assert_eq!(start.heads, [500.]);
        let end = details(&[on_disk(999, 1000, Work::Writing)]);
        assert_eq!(end.solid, [span(998., 1000.)]);
        assert_eq!(end.heads, [998.]);
        // Nothing on disk and nobody at work: nothing to draw.
        assert_eq!(details(&[resting(500, 500)]), Drawn::default());
    }

    #[test]
    fn heads_that_would_lie_on_each_other_are_one() {
        let many: Vec<_> = (0..1000)
            .map(|i| on_disk(i, i + 1, Work::Writing))
            .collect();
        let heads = ranges_on(&many, 1000, true, 100., Look::Row).heads;
        assert!(heads.len() <= 50, "{}", heads.len());
    }

    #[test]
    fn at_rest_there_is_no_head_and_nothing_is_tried_again() {
        let ranges = [
            on_disk(0, 100, Work::Writing),
            on_disk(500, 600, Work::Retrying),
        ];
        let drawn = ranges_on(&ranges, 1000, false, 1000., Look::Details);
        assert_eq!(drawn.solid, [span(0., 100.), span(500., 600.)]);
        assert_eq!((drawn.heads.len(), drawn.marks.len()), (0, 0));
        assert_eq!(drawn.retrying, []);
    }

    #[test]
    fn a_row_does_not_tell_that_a_connection_tries_again() {
        let ranges = [on_disk(500, 600, Work::Retrying)];
        let drawn = ranges_on(&ranges, 1000, true, 1000., Look::Row);
        assert_eq!(drawn.solid, [span(500., 600.)]);
        assert_eq!((drawn.heads, drawn.marks), (vec![], vec![]));
    }

    #[test]
    fn a_range_that_is_tried_again_has_a_mark_where_there_is_room() {
        let with_next = |next: u64| {
            details(&[
                on_disk(100, 200, Work::Retrying),
                on_disk(next, next + 10, Work::Writing),
            ])
        };
        let roomy = with_next(216);
        assert_eq!(roomy.retrying, [span(100., 200.)]);
        assert_eq!(roomy.marks, [202.]);
        // The mark is a part of the place that has the tooltip.
        assert_eq!(roomy.places[0], (0, span(100., 214.)));
        assert!(with_next(215).marks.is_empty());
        assert_eq!(with_next(215).places[0], (0, span(100., 200.)));
        // It is not one with the range beside it, which works.
        assert_eq!(with_next(200).retrying, [span(100., 200.)]);
        assert_eq!(with_next(200).solid, [span(200., 210.)]);
        // The end of the track counts as well.
        let last = |end| details(&[on_disk(900, end, Work::Retrying)]).marks;
        assert_eq!(last(984), [986.]);
        assert!(last(985).is_empty());
        // Without a byte on disk the mark is all there is.
        let bare = details(&[on_disk(300, 300, Work::Retrying)]);
        assert_eq!((bare.retrying, bare.marks), (vec![], vec![302.]));
    }

    #[test]
    fn a_file_without_a_size_or_a_bar_without_a_width_shows_nothing() {
        let ranges = [resting(0, 10)];
        let none = Drawn::default();
        assert_eq!(ranges_on(&ranges, 0, true, 100., Look::Row), none);
        assert_eq!(ranges_on(&ranges, 10, true, 0., Look::Row), none);
        assert_eq!(pieces_on(&ranges, 0, 100.), none);
        // More than there is of the file, and the wrong way round.
        let odd = [resting(20, 10), resting(900, 2000), resting(5000, 6000)];
        assert_eq!(details(&odd).solid, [span(900., 1000.)]);
    }

    #[test]
    fn a_fraction_is_one_range_from_the_start() {
        let drawn = one_range_on(0.25, true, 800., Look::Details);
        assert_eq!(drawn.solid, [span(0., 200.)]);
        assert_eq!(drawn.heads, [198.]);
        assert!(
            one_range_on(1., false, 800., Look::Details)
                .heads
                .is_empty()
        );
        assert_eq!(one_range_on(0., false, 800., Look::Details).solid, []);
    }

    #[test]
    fn a_column_of_pieces_is_filled_when_nothing_under_it_is_missing() {
        // Ten bytes are a column.
        let on = |ranges: &[BarRange]| pieces_on(ranges, 1000, 100.).solid;
        assert_eq!(on(&[resting(0, 100)]), [span(0., 10.)]);
        assert_eq!(on(&[resting(5, 95)]), [span(1., 9.)]);
        assert_eq!(on(&[resting(5, 12)]), []);
        // Two pieces that touch have the column over their seam.
        assert_eq!(on(&[resting(55, 80), resting(30, 55)]), [span(3., 8.)]);
        assert_eq!(on(&[resting(0, 1000)]), [span(0., 100.)]);

        // Every second piece of many: half the torrent, and no column of it.
        let half: Vec<_> = (0..500).map(|i| resting(i * 2, i * 2 + 1)).collect();
        assert_eq!(on(&half), []);
    }

    #[test]
    fn whole_columns_survive_the_division() {
        // A seam on every column edge, for sizes that do not divide evenly.
        for width in [76., 333., 700.] {
            let total = 7 * width as u64 * 1000;
            for column in 0..width as u64 {
                let ranges = [resting(column * 7000, (column + 1) * 7000)];
                let drawn = pieces_on(&ranges, total, width);
                let at = column as f32;
                assert_eq!(drawn.solid, [span(at, at + 1.)], "{width}");
            }
        }
    }
}
