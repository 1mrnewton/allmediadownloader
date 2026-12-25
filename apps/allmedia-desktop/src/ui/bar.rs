//! The segment bar: a thin track with what is on disk drawn on it, and a
//! head where a connection is writing. It is drawn where the numbers say and
//! never moves between two updates.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Div, ElementId, Hsla, Window, div, prelude::*, px,
    quadratic, relative,
};

use crate::theme::{
    BAR_H, BAR_HEAD, BAR_INDETERMINATE, BAR_RANGE_MIN, MARK_RANGES, MS_DONE_FADE, MS_DONE_HOLD,
    MS_INDETERMINATE, R_BAR, ReduceMotion, Theme,
};

/// What a bar shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BarFill {
    /// The track alone.
    Empty,
    /// Work without a number: a block crossing the track at a steady rate.
    Indeterminate,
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
}

/// A bar that fills the width it is given. `id` names the animation of an
/// indeterminate or a completed bar and has to differ from row to row, and
/// between the two.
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
        BarFill::Indeterminate => bar
            .child(Crossing {
                id: id.into(),
                color: t.accent,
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
    }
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

/// The block that crosses the track of an indeterminate bar. It enters and
/// leaves through the track's ends. When motion is reduced it stands still in
/// the middle.
#[derive(IntoElement)]
struct Crossing {
    id: ElementId,
    color: Hsla,
}

impl RenderOnce for Crossing {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let block = div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(relative(BAR_INDETERMINATE))
            .bg(self.color);
        let block = if ReduceMotion::is_on(cx) {
            block.left(relative(block_left(0.5))).into_any_element()
        } else {
            block
                .with_animation(
                    self.id,
                    Animation::new(Duration::from_millis(MS_INDETERMINATE)).repeat(),
                    |block, across| block.left(relative(block_left(across))),
                )
                .into_any_element()
        };
        div().absolute().inset_0().overflow_hidden().child(block)
    }
}

/// Where the block of an indeterminate bar begins, as a share of the track:
/// just before it at 0, just after it at 1, in the middle halfway.
fn block_left(across: f32) -> f32 {
    across * (1. + BAR_INDETERMINATE) - BAR_INDETERMINATE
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
    fn the_block_crosses_from_end_to_end() {
        assert_eq!(block_left(0.), -BAR_INDETERMINATE);
        assert_eq!(block_left(1.), 1.);
        // As much track before it as after it.
        let left = block_left(0.5);
        assert!((left - (1. - left - BAR_INDETERMINATE)).abs() < 1e-6);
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
}
