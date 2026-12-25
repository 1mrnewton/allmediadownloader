//! Keeps what has the keyboard in sight: a control that Tab reaches while it
//! is scrolled out of the content is brought back, by as little as it takes.

use std::{cell::Cell, collections::HashMap, rc::Rc};

use gpui::{
    App, Bounds, Div, Entity, FocusHandle, IntoElement, Pixels, ScrollHandle, Window, canvas, div,
    point, prelude::*, px,
};

use super::{scrollbar::Scrollbar, values::Row};
use crate::theme::SP_12;

#[derive(Default)]
pub(super) struct Reveal {
    /// What had the focus when the window was drawn last.
    had: Option<FocusHandle>,
    /// Where the part is that is to be seen, once it has been laid out.
    found: Rc<Cell<Option<Bounds<Pixels>>>>,
    due: bool,
    /// Around the controls of each part, to know which one has the focus.
    scopes: HashMap<(Row, usize), FocusHandle>,
}

impl Reveal {
    /// Called for each frame. With the mouse, what is pressed is in sight.
    pub(super) fn follow(&mut self, now: Option<FocusHandle>, keyboard: bool) {
        self.due |= keyboard && now != self.had;
        self.had = now;
    }

    /// What has the keyboard is somewhere else, though the focus is not.
    pub(super) fn again(&mut self) {
        self.due = true;
    }

    /// Marks a part of the content, a row of the window or the `ix`th of a
    /// table in it, that is to be seen while the focus is in it.
    pub(super) fn part(
        &mut self,
        (row, ix): (Row, usize),
        part: Div,
        window: &Window,
        cx: &mut App,
    ) -> Div {
        let scope = self
            .scopes
            .entry((row, ix))
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let has_focus = scope.contains_focused(window, cx);
        self.show(has_focus, part.track_focus(&scope))
    }

    /// Marks a part by hand. `here` says that it is the one to be seen.
    pub(super) fn show(&self, here: bool, part: Div) -> Div {
        if !here || !self.due {
            return part;
        }
        let found = self.found.clone();
        part.relative().child(
            canvas(
                move |bounds, _, _| found.set(Some(bounds)),
                |_, (), _, _| (),
            )
            .absolute()
            .inset_0(),
        )
    }

    /// An unseen element after the content, which scrolls it when the frame
    /// has been drawn.
    pub(super) fn keeper(
        &mut self,
        scroll: &ScrollHandle,
        scrollbar: &Entity<Scrollbar>,
    ) -> impl IntoElement + use<> {
        let due = std::mem::take(&mut self.due);
        let (found, scroll, scrollbar) = (self.found.clone(), scroll.clone(), scrollbar.clone());
        let keeper = canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let Some(part) = found.take().filter(|_| due) else {
                    return;
                };
                window.on_next_frame(move |window, cx| {
                    let to = shift(part, scroll.bounds());
                    if to != px(0.) {
                        let at = scroll.offset();
                        scroll.set_offset(point(at.x, at.y + to));
                        scrollbar.update(cx, Scrollbar::show);
                        window.refresh();
                    }
                });
                window.refresh();
            },
        );
        div().absolute().child(keeper)
    }
}

/// How far the content has to move for `part` to be in `view`, with a little
/// room around it. Of one that is too tall, the top is seen.
fn shift(part: Bounds<Pixels>, view: Bounds<Pixels>) -> Pixels {
    let room = px(SP_12);
    let over = view.top() + room - part.top();
    let under = part.bottom() + room - view.bottom();
    if over > px(0.) {
        over
    } else if under > px(0.) {
        -under.min(-over)
    } else {
        px(0.)
    }
}

#[cfg(test)]
mod tests {
    use gpui::size;

    use super::*;

    #[test]
    fn the_content_moves_as_little_as_it_takes() {
        let part =
            |top: f32, height: f32| Bounds::new(point(px(0.), px(top)), size(px(10.), px(height)));
        let view = part(100., 200.);
        assert_eq!(shift(part(150., 50.), view), px(0.));
        assert_eq!(shift(part(50., 50.), view), px(50. + SP_12));
        assert_eq!(shift(part(280., 40.), view), px(-20. - SP_12));
        // Taller than the view: its top stays in sight.
        assert_eq!(shift(part(120., 400.), view), px(-20. + SP_12));
    }
}
