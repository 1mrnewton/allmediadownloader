//! The overlay scrollbar (§5.4.5) at the right edge of a scrolling area. It
//! shows while the area scrolls and while the pointer is in its lane, and is
//! gone a moment later.

use std::time::Duration;

use gpui::{
    Context, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Render, ScrollHandle, Task, Window, canvas, div, point, prelude::*, px,
};

use crate::theme::{
    MS_SCROLLBAR_HIDE, SCROLLBAR_LANE, SCROLLBAR_THUMB_MIN, SCROLLBAR_THUMB_W, Theme,
};

pub(super) struct Scrollbar {
    area: ScrollHandle,
    /// The area moved a moment ago.
    moved: bool,
    in_lane: bool,
    /// While the thumb is dragged: how far under its top it was taken.
    held: Option<Pixels>,
    hide: Option<Task<()>>,
}

impl Scrollbar {
    pub(super) fn new(area: ScrollHandle) -> Self {
        Self {
            area,
            moved: false,
            in_lane: false,
            held: None,
            hide: None,
        }
    }

    /// The area has been scrolled, by whatever means.
    pub(super) fn show(&mut self, cx: &mut Context<Self>) {
        self.moved = true;
        self.hide = Some(cx.spawn(async move |bar, cx| {
            let rest = Duration::from_millis(MS_SCROLLBAR_HIDE);
            cx.background_executor().timer(rest).await;
            // The sheet may be gone by now.
            let _ = bar.update(cx, |bar, cx| {
                bar.moved = false;
                cx.notify();
            });
        }));
        cx.notify();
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
        let view = self.area.bounds().size.height;
        let hidden = self.area.max_offset().height;
        let thumb = thumb(view, hidden, -self.area.offset().y);
        let shown = self.moved || self.in_lane || self.held.is_some();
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
        let Some((top, length)) = thumb.filter(|_| shown) else {
            return lane;
        };
        let strong = t.border_strong;
        let ink = if self.held.is_some() {
            strong
        } else {
            t.border_control
        };
        let bar = cx.entity();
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
    use super::*;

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
