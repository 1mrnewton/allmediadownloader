//! What moves while a download works without a number: the block that crosses
//! a bar, and the turning mark.
//!
//! gpui draws a view again as a whole. An animation inside a view of many
//! rows would lay out and paint all of them on every frame of the screen, for
//! a few pixels that move. So the rows only leave a place for what moves and
//! note it on a [`Stage`], and [`Motion`], a small view over them, draws it
//! there. While nothing but that changes, the rows are not touched.

use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, ContentMask, Context, Hsla, IntoElement, Pixels, Render, Task,
    TransformationMatrix, Window, canvas, fill, percentage, point, prelude::*, px, size,
};

use crate::{
    assets,
    theme::{BAR_INDETERMINATE, MARK, MS_INDETERMINATE, MS_SPINNER, ReduceMotion},
};

/// Where in a window something moves. Clones share it: the view with the
/// rows writes it, and the [`Motion`] over it reads it.
#[derive(Clone, Default)]
pub(crate) struct Stage(Rc<RefCell<Vec<Mover>>>);

/// One thing that moves, where it was painted last.
struct Mover {
    part: Part,
    bounds: Bounds<Pixels>,
    /// What of the window it may be seen in: a list cuts off its rows.
    mask: ContentMask<Pixels>,
    color: Hsla,
}

#[derive(Clone, Copy)]
enum Part {
    /// The block of an indeterminate bar, on the track at `bounds`.
    Block,
    /// The 12 px mark of a state that works.
    Spinner,
}

impl Stage {
    /// An unseen element that begins a new drawing. It is painted before
    /// everything that moves: what is not there any more is forgotten.
    pub(crate) fn begin(&self) -> impl IntoElement + use<> {
        let stage = self.clone();
        canvas(
            |_, _, _| (),
            move |_, (), _, _| stage.0.borrow_mut().clear(),
        )
        .absolute()
    }

    /// The block that crosses the bar this fills.
    pub(super) fn block(&self, color: Hsla) -> impl IntoElement + use<> {
        self.place(Part::Block, color).absolute().inset_0()
    }

    /// The turning mark of a state that works without a number to show.
    pub(crate) fn spinner(&self, color: Hsla) -> impl IntoElement + use<> {
        self.place(Part::Spinner, color).flex_none().size(px(MARK))
    }

    fn place(&self, part: Part, color: Hsla) -> gpui::Canvas<()> {
        let stage = self.clone();
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                stage.0.borrow_mut().push(Mover {
                    part,
                    bounds,
                    mask: window.content_mask(),
                    color,
                });
            },
        )
    }
}

/// Draws what moves on a [`Stage`]. It covers the window and comes after the
/// view that writes the stage. It is a view of its own, so the frames it asks
/// for are its own too.
pub(crate) struct Motion {
    stage: Stage,
    since: Instant,
    /// Waits for the next drawing, while something moves.
    next: Option<Task<()>>,
}

/// The time from one drawing to the next. The screen may ask for 120 in a
/// second, and each one costs a drawing of the window. Thirty are enough for
/// a few pixels that move slowly, and with them a download that waits costs
/// little more than one that runs. The place on screen follows the clock, not
/// the number of drawings, so the speed stays the same.
const FRAME: Duration = Duration::from_millis(1000 / 30);

impl Motion {
    pub(crate) fn new(stage: Stage) -> Self {
        Self {
            stage,
            since: Instant::now(),
            next: None,
        }
    }

    /// Draws it again in a moment. A window that is out of sight is not
    /// drawn, and nothing here goes on until it is.
    fn go_on(&mut self, cx: &mut Context<Self>) {
        if self.next.is_none() {
            self.next = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(FRAME).await;
                // Without the window there is nothing to draw.
                let _ = this.update(cx, |this, cx| {
                    this.next = None;
                    cx.notify();
                });
            }));
        }
    }
}

impl Render for Motion {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (stage, since, this) = (self.stage.clone(), self.since, cx.entity());
        canvas(
            |_, _, _| (),
            move |_, (), window, cx| {
                let movers = stage.0.borrow();
                if movers.is_empty() {
                    return;
                }
                let at = (!ReduceMotion::is_on(cx)).then(|| since.elapsed());
                for mover in movers.iter() {
                    window.with_content_mask(Some(mover.mask.clone()), |window| {
                        mover.paint(at, window, cx);
                    });
                }
                if at.is_some() {
                    this.update(cx, |this, cx| this.go_on(cx));
                }
            },
        )
        .absolute()
        .inset_0()
    }
}

impl Mover {
    /// `at` is the time it has been moving, or `None` when motion is reduced:
    /// then the block stands in the middle and the mark does not turn.
    fn paint(&self, at: Option<Duration>, window: &mut Window, cx: &App) {
        let bounds = self.bounds;
        match self.part {
            Part::Block => {
                let across = at.map_or(0.5, |at| share(at, MS_INDETERMINATE));
                let width = bounds.size.width;
                let block = Bounds::new(
                    point(bounds.left() + width * block_left(across), bounds.top()),
                    size(width * BAR_INDETERMINATE, bounds.size.height),
                );
                // It enters and leaves through the ends of the track.
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    window.paint_quad(fill(block, self.color));
                });
            }
            Part::Spinner => {
                let turn = percentage(at.map_or(0., |at| share(at, MS_SPINNER))).into();
                let center = bounds.center().scale(window.scale_factor());
                let turned = TransformationMatrix::unit()
                    .translate(center)
                    .rotate(turn)
                    .translate(center.map(|along| along * -1.));
                let mark = assets::icon("mark-spinner");
                // A mark that can't be drawn is no reason to stop: the word
                // beside it says the same.
                let _ = window.paint_svg(bounds, mark, turned, self.color, cx);
            }
        }
    }
}

/// How far a movement that repeats is on its way, from 0 to 1.
fn share(at: Duration, millis: u64) -> f32 {
    let step = Duration::from_millis(millis).as_secs_f64();
    (at.as_secs_f64() / step).fract() as f32
}

/// Where the block of an indeterminate bar begins, as a share of the track:
/// just before it at 0, just after it at 1, in the middle halfway.
fn block_left(across: f32) -> f32 {
    across * (1. + BAR_INDETERMINATE) - BAR_INDETERMINATE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_crosses_from_end_to_end() {
        assert_eq!(block_left(0.), -BAR_INDETERMINATE);
        assert_eq!(block_left(1.), 1.);
        // As much track before it as after it.
        let left = block_left(0.5);
        assert!((left - (1. - left - BAR_INDETERMINATE)).abs() < 1e-6);
    }

    #[test]
    fn a_movement_begins_again_at_its_end() {
        let at = |ms| share(Duration::from_millis(ms), 1400);
        assert_eq!(at(0), 0.);
        assert!((at(700) - 0.5).abs() < 1e-6);
        assert_eq!(at(1400), 0.);
        // Still exact after a day.
        assert!((at(1400 * 61_714 + 350) - 0.25).abs() < 1e-3);
    }
}
