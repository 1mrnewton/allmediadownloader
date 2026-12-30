//! The overlay scrollbar (§5.4.5) at the right edge of a scrolling area. It
//! shows while the area scrolls and while the pointer is in its lane, and is
//! gone a moment later.
//!
//! The area and its bar are two children of one `relative()` element, the bar
//! after the area. Whatever moves the area, the wheel or a key, says so with
//! [`Scrollbar::show`]:
//!
//! ```ignore
//! div()
//!     .relative()
//!     .child(
//!         uniform_list("rows", 500, rows)
//!             .track_scroll(self.list.clone())
//!             .on_scroll_wheel(move |_, _, cx| bar.update(cx, Scrollbar::show)),
//!     )
//!     .child(self.bar.clone())
//! ```

use std::time::Duration;

use gpui::{
    Context, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Render, ScrollHandle, Task, UniformListScrollHandle, Window, canvas, div, point, prelude::*,
    px,
};

use crate::theme::{
    MS_SCROLLBAR_HIDE, SCROLLBAR_LANE, SCROLLBAR_THUMB_MIN, SCROLLBAR_THUMB_W, Theme,
};

pub(crate) struct Scrollbar {
    area: ScrollHandle,
    /// The area moved a moment ago.
    moved: bool,
    in_lane: bool,
    /// While the thumb is dragged: how far under its top it was taken.
    held: Option<Pixels>,
    hide: Option<Task<()>>,
}

impl Scrollbar {
    /// For an element that scrolls and tracks `area`.
    pub(crate) fn new(area: ScrollHandle) -> Self {
        Self {
            area,
            moved: false,
            in_lane: false,
            held: None,
            hide: None,
        }
    }

    /// For a list that tracks `list`. Such a list scrolls by the plain handle
    /// inside its own, which knows the height of all rows and not only of
    /// those that are drawn. The list has no padding of its own at the top and
    /// the bottom: gpui counts it twice, so the list would scroll on past its
    /// last row and leave a gap there twice as high as the padding.
    pub(crate) fn of_list(list: &UniformListScrollHandle) -> Self {
        Self::new(list.0.borrow().base_handle.clone())
    }

    /// The area has been scrolled, by whatever means.
    pub(crate) fn show(&mut self, cx: &mut Context<Self>) {
        self.moved = true;
        self.hide = Some(cx.spawn(async move |bar, cx| {
            let rest = Duration::from_millis(MS_SCROLLBAR_HIDE);
            cx.background_executor().timer(rest).await;
            // The area may be gone by now.
            let _ = bar.update(cx, |bar, cx| {
                bar.moved = false;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Whether there is a thumb, as long as there is more to see.
    pub(crate) fn is_shown(&self) -> bool {
        self.moved || self.in_lane || self.held.is_some()
    }

    /// The height of the area, how much more there is to see, and how much of
    /// that is over the top.
    fn place(&self) -> (Pixels, Pixels, Pixels) {
        let area = &self.area;
        (
            area.bounds().size.height,
            area.max_offset().height,
            -area.offset().y,
        )
    }

    fn drag_to(&mut self, y: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let Some(held) = self.held else {
            return;
        };
        let (view, hidden) = (self.area.bounds(), self.area.max_offset().height);
        let Some((_, length)) = thumb(view.size.height, hidden, px(0.)) else {
            return;
        };
        let way = view.size.height - length;
        let share = ((y - held - view.top()) / way).clamp(0., 1.);
        let offset = self.area.offset();
        self.area.set_offset(point(offset.x, -hidden * share));
        self.show(cx);
        // The area is drawn by another view.
        window.refresh();
    }

    fn let_go(&mut self, cx: &mut Context<Self>) {
        self.held = None;
        self.show(cx);
    }
}

impl Render for Scrollbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let drawn = self.place();
        let (view, hidden, above) = drawn;
        let thumb = thumb(view, hidden, above).filter(|_| self.is_shown());
        let lane = div()
            .id("scrollbar")
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(SCROLLBAR_LANE))
            .on_hover(cx.listener(|bar, over: &bool, _, cx| {
                bar.in_lane = *over;
                bar.show(cx);
            }));
        let bar = cx.entity();
        // An area finds its size, and a list the row it was told to go to,
        // only when it is laid out. That is after this, so look once more.
        let lane = lane.when(self.is_shown(), |lane| {
            let bar = bar.clone();
            let again = canvas(
                move |_, _, cx| {
                    if bar.read(cx).place() != drawn {
                        cx.defer(move |cx| bar.update(cx, |_, cx| cx.notify()));
                    }
                },
                |_, (), _, _| (),
            );
            lane.child(again.absolute())
        });
        let Some((top, length)) = thumb else {
            return lane;
        };
        let strong = t.border_strong;
        let ink = if self.held.is_some() {
            strong
        } else {
            t.border_control
        };
        lane.child(
            div()
                .id("thumb")
                .debug_selector(|| "thumb".into())
                .absolute()
                .top(top)
                .left(px((SCROLLBAR_LANE - SCROLLBAR_THUMB_W) / 2.))
                .w(px(SCROLLBAR_THUMB_W))
                .h(length)
                .rounded_full()
                .bg(ink)
                .hover(move |s| s.bg(strong))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |bar, event: &MouseDownEvent, window, cx| {
                        // The press is not for what lies behind, and takes no
                        // focus away.
                        cx.stop_propagation();
                        window.prevent_default();
                        bar.held = Some(event.position.y - bar.area.bounds().top() - top);
                        cx.notify();
                    }),
                ),
        )
        // The pointer may leave the lane while it drags.
        .when(self.held.is_some(), |lane| {
            lane.child(
                canvas(
                    |_, _, _| (),
                    move |_, (), window, _| {
                        let dragged = bar.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, _, window, cx| {
                            dragged.update(cx, |bar, cx| {
                                if event.pressed_button == Some(MouseButton::Left) {
                                    bar.drag_to(event.position.y, window, cx);
                                } else if bar.held.is_some() {
                                    // Let go outside the window.
                                    bar.let_go(cx);
                                }
                            });
                        });
                        window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                            bar.update(cx, |bar, cx| {
                                if bar.held.is_some() {
                                    bar.let_go(cx);
                                }
                            });
                        });
                    },
                )
                .absolute(),
            )
        })
    }
}

/// Where the thumb begins and how long it is, for an area `view` high with
/// `hidden` more to see, of which `above` is over the top. `None` when all of
/// it is in sight.
fn thumb(view: Pixels, hidden: Pixels, above: Pixels) -> Option<(Pixels, Pixels)> {
    if hidden <= px(0.) || view <= px(0.) {
        return None;
    }
    let length = (view * (view / (view + hidden)))
        .max(px(SCROLLBAR_THUMB_MIN))
        .min(view);
    let share = (above / hidden).clamp(0., 1.);
    Some(((view - length) * share, length))
}

#[cfg(test)]
mod tests {
    use gpui::{
        Bounds, Entity, Modifiers, Point, ScrollDelta, ScrollStrategy, ScrollWheelEvent, Size,
        TestAppContext, VisualTestContext, size, uniform_list,
    };

    use super::*;

    const VIEW: f32 = 400.;
    const ROW: f32 = 28.;
    const ROWS: usize = 500;
    /// What there is to see beyond the view.
    const HIDDEN: f32 = ROWS as f32 * ROW - VIEW;

    /// The same rows, in a list that draws only those in sight or in an
    /// element that draws all of them.
    struct Area {
        plain: ScrollHandle,
        list: Option<UniformListScrollHandle>,
        bar: Entity<Scrollbar>,
    }

    impl Render for Area {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let row = || div().h(px(ROW)).w_full().flex_none();
            let bar = self.bar.clone();
            let scrolled = move |_: &ScrollWheelEvent, _: &mut Window, cx: &mut gpui::App| {
                bar.update(cx, Scrollbar::show);
            };
            let area = match &self.list {
                Some(list) => uniform_list("rows", ROWS, move |range, _, _| {
                    range.map(|_| row()).collect::<Vec<_>>()
                })
                .track_scroll(list.clone())
                .on_scroll_wheel(scrolled)
                .size_full()
                .into_any_element(),
                None => div()
                    .id("rows")
                    .overflow_y_scroll()
                    .track_scroll(&self.plain)
                    .on_scroll_wheel(scrolled)
                    .size_full()
                    .children((0..ROWS).map(|_| row()))
                    .into_any_element(),
            };
            div()
                .relative()
                .size_full()
                .child(area)
                .child(self.bar.clone())
        }
    }

    struct Shown<'a> {
        area: Entity<Area>,
        cx: &'a mut VisualTestContext,
    }

    fn show(cx: &mut TestAppContext, is_list: bool) -> Shown<'_> {
        cx.update(|cx| cx.set_global(Theme::dark()));
        let (area, cx) = cx.add_window_view(|_, cx| {
            let list = is_list.then(UniformListScrollHandle::new);
            let plain = ScrollHandle::new();
            let bar = cx.new(|_| match &list {
                Some(list) => Scrollbar::of_list(list),
                None => Scrollbar::new(plain.clone()),
            });
            Area { plain, list, bar }
        });
        cx.simulate_resize(size(px(300.), px(VIEW)));
        cx.run_until_parked();
        Shown { area, cx }
    }

    impl Shown<'_> {
        /// Where the thumb is, while it shows.
        fn thumb(&mut self) -> Option<Bounds<Pixels>> {
            self.cx.run_until_parked();
            let area = &self.area;
            // The window remembers where it was last, also when it is gone.
            let shown = area.read_with(self.cx, |area, cx| area.bar.read(cx).is_shown());
            self.cx.debug_bounds("thumb").filter(|_| shown)
        }

        /// How far down the area is, by its own account.
        fn above(&mut self) -> Pixels {
            self.cx.run_until_parked();
            self.area
                .read_with(self.cx, |area, cx| -area.bar.read(cx).area.offset().y)
        }

        fn wheel(&mut self, down: f32) {
            self.cx.simulate_event(ScrollWheelEvent {
                position: point(px(50.), px(50.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-down))),
                ..Default::default()
            });
        }

        /// Takes the thumb in its middle and lets go of it `by` further down.
        fn drag(&mut self, by: f32) {
            let from = self.thumb().expect("a thumb to take").center();
            let to = |share: f32| point(from.x, from.y + px(by * share));
            let (left, none) = (MouseButton::Left, Modifiers::none());
            self.cx.simulate_mouse_down(from, left, none);
            self.cx.simulate_mouse_move(to(0.5), left, none);
            self.cx.simulate_mouse_move(to(1.), left, none);
            self.cx.simulate_mouse_up(to(1.), left, none);
        }

        fn rest(&mut self) {
            let rest = Duration::from_millis(MS_SCROLLBAR_HIDE + 1);
            self.cx.executor().advance_clock(rest);
        }
    }

    /// A thumb whose top is `top` under that of the view.
    fn at(top: f32) -> Option<Bounds<Pixels>> {
        let left = 300. - SCROLLBAR_LANE + (SCROLLBAR_LANE - SCROLLBAR_THUMB_W) / 2.;
        let place: Point<Pixels> = point(px(left), px(top));
        let thumb: Size<Pixels> = size(px(SCROLLBAR_THUMB_W), px(SCROLLBAR_THUMB_MIN));
        Some(Bounds::new(place, thumb))
    }

    /// The way of the thumb from the top to the end.
    const WAY: f32 = VIEW - SCROLLBAR_THUMB_MIN;

    #[gpui::test]
    fn the_thumb_goes_with_the_wheel_from_the_top_to_the_end(cx: &mut TestAppContext) {
        for is_list in [false, true] {
            let mut area = show(cx, is_list);
            // Unseen until something moves.
            assert_eq!(area.thumb(), None);
            area.wheel(0.);
            assert_eq!(area.thumb(), at(0.));
            area.wheel(HIDDEN / 2.);
            assert_eq!(area.thumb(), at(WAY / 2.));
            // Further than there is.
            area.wheel(HIDDEN);
            assert_eq!(area.above(), px(HIDDEN));
            assert_eq!(area.thumb(), at(WAY));
            area.rest();
            assert_eq!(area.thumb(), None);
        }
    }

    #[gpui::test]
    fn the_thumb_takes_the_rows_along(cx: &mut TestAppContext) {
        for is_list in [false, true] {
            let mut area = show(cx, is_list);
            area.wheel(0.);
            area.drag(WAY / 2.);
            assert_eq!(area.above(), px(HIDDEN / 2.));
            assert_eq!(area.thumb(), at(WAY / 2.));
            // It stops at the end, however far the pointer goes.
            area.drag(WAY * 2.);
            assert_eq!(area.above(), px(HIDDEN));
            assert_eq!(area.thumb(), at(WAY));
            area.drag(-WAY * 2.);
            assert_eq!(area.above(), px(0.));
            assert_eq!(area.thumb(), at(0.));
            // Let go of, it hides like after any other move.
            area.rest();
            assert_eq!(area.thumb(), None);
        }
    }

    #[gpui::test]
    fn the_pointer_in_the_lane_keeps_the_thumb(cx: &mut TestAppContext) {
        let mut area = show(cx, true);
        let (none, lane) = (Modifiers::none(), point(px(298.), px(300.)));
        area.cx.simulate_mouse_move(lane, None, none);
        area.rest();
        assert_eq!(area.thumb(), at(0.));
        let beside = point(px(100.), px(300.));
        area.cx.simulate_mouse_move(beside, None, none);
        assert_eq!(area.thumb(), at(0.));
        area.rest();
        assert_eq!(area.thumb(), None);
    }

    #[gpui::test]
    fn the_thumb_follows_a_list_that_was_told_to_go_to_a_row(cx: &mut TestAppContext) {
        let mut area = show(cx, true);
        area.area.update(area.cx, |area, cx| {
            let list = area.list.as_ref().unwrap();
            list.scroll_to_item(ROWS - 1, ScrollStrategy::Top);
            area.bar.update(cx, Scrollbar::show);
            cx.notify();
        });
        assert_eq!(area.above(), px(HIDDEN));
        assert_eq!(area.thumb(), at(WAY));
    }

    #[test]
    fn the_thumb_shows_the_share_in_sight() {
        assert_eq!(thumb(px(200.), px(0.), px(0.)), None);
        let at = |above| thumb(px(200.), px(200.), px(above)).unwrap();
        assert_eq!(at(0.), (px(0.), px(100.)));
        assert_eq!(at(100.), (px(50.), px(100.)));
        assert_eq!(at(200.), (px(100.), px(100.)));
        // Pulled past the end for a moment.
        assert_eq!(at(250.), (px(100.), px(100.)));
    }

    #[test]
    fn the_thumb_of_a_long_list_can_still_be_taken() {
        let (top, length) = thumb(px(200.), px(56_000.), px(56_000.)).unwrap();
        assert_eq!(length, px(SCROLLBAR_THUMB_MIN));
        assert_eq!(top + length, px(200.));
    }
}
