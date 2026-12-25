//! The messages in the corner: an action failed and has no row to say so,
//! or it worked and nothing else on screen shows it.

use std::time::{Duration, Instant};

use allmedia_core::CoreError;
use gpui::{Context, Div, SharedString, Stateful, Task, div, prelude::*, px};
use tracing::warn;

use super::{MainView, words};
use crate::{
    theme::{
        BORDER, CONTROL_SM, MS_TOAST, R_LG, SP_8, SP_12, SP_16, STATUS_BAR_H, TEXT_MD, TOAST_W,
        TextExt, Theme,
    },
    ui,
};

/// Never more than this many at once: the oldest makes room.
const MOST: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// It worked. Leaves by itself.
    Done,
    /// It did not. Stays until it is closed.
    Failed,
}

struct Toast {
    id: u64,
    kind: Kind,
    text: SharedString,
    /// The time it still has. None stays.
    countdown: Option<Countdown>,
    /// Ends the toast; dropping it stops the clock.
    _timer: Option<Task<()>>,
}

/// The toasts on screen, oldest first.
#[derive(Default)]
pub(super) struct Toasts {
    shown: Vec<Toast>,
    next: u64,
}

impl Toasts {
    /// Adds a message. The same words are never on screen twice: the new
    /// one takes the old one's place.
    fn add(&mut self, kind: Kind, text: SharedString) -> u64 {
        let id = self.next;
        self.next += 1;
        self.shown.retain(|toast| toast.text != text);
        if self.shown.len() == MOST {
            self.shown.remove(0);
        }
        self.shown.push(Toast {
            id,
            kind,
            text,
            countdown: match kind {
                Kind::Done => Some(Countdown::new(Duration::from_millis(MS_TOAST))),
                Kind::Failed => None,
            },
            _timer: None,
        });
        id
    }

    fn get(&mut self, id: u64) -> Option<&mut Toast> {
        self.shown.iter_mut().find(|toast| toast.id == id)
    }

    fn close(&mut self, id: u64) {
        self.shown.retain(|toast| toast.id != id);
    }
}

/// Time that runs out, and stands still while the pointer is on the toast.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Countdown {
    left: Duration,
    /// Since when it runs; None while it is stopped.
    since: Option<Instant>,
}

impl Countdown {
    fn new(left: Duration) -> Self {
        Self { left, since: None }
    }

    /// Runs from now on. Returns the time left.
    fn run(&mut self, now: Instant) -> Duration {
        self.stop(now);
        self.since = Some(now);
        self.left
    }

    fn stop(&mut self, now: Instant) {
        if let Some(since) = self.since.take() {
            self.left = self.left.saturating_sub(now.duration_since(since));
        }
    }
}

impl MainView {
    /// Says that something worked.
    pub(super) fn say(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let id = self.toasts.add(Kind::Done, text.into());
        self.run_toast(id, cx);
        cx.notify();
    }

    /// Says that something did not work, until the message is closed.
    pub(super) fn complain(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.toasts.add(Kind::Failed, text.into());
        cx.notify();
    }

    /// An error of the core in the window's words. Its own text is for the
    /// log.
    pub(super) fn show_error(&mut self, error: &CoreError, cx: &mut Context<Self>) {
        warn!("{error}");
        self.complain(words::error_text(error), cx);
    }

    /// Starts a toast's clock, or starts it again where it stopped.
    fn run_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(toast) = self.toasts.get(id) else {
            return;
        };
        let Some(countdown) = &mut toast.countdown else {
            return;
        };
        let left = countdown.run(Instant::now());
        toast._timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(left).await;
            let _ = this.update(cx, |this, cx| {
                this.toasts.close(id);
                cx.notify();
            });
        }));
    }

    fn stop_toast(&mut self, id: u64) {
        if let Some(toast) = self.toasts.get(id) {
            toast._timer = None;
            if let Some(countdown) = &mut toast.countdown {
                countdown.stop(Instant::now());
            }
        }
    }

    /// Bottom right of the main column, newest at the bottom.
    pub(super) fn render_toasts(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if self.toasts.shown.is_empty() {
            return None;
        }
        let toasts = self.toasts.shown.iter();
        Some(
            div()
                .absolute()
                .right(px(SP_16))
                .bottom(px(STATUS_BAR_H + SP_16))
                .w(px(TOAST_W))
                .flex()
                .flex_col()
                .gap(px(SP_8))
                .children(toasts.map(|toast| render_toast(toast, t, cx))),
        )
    }
}

/// A raised surface with the border of its level. Its shadow comes with the
/// toasts built to the full design.
fn render_toast(toast: &Toast, t: &Theme, cx: &mut Context<MainView>) -> Stateful<Div> {
    let id = toast.id;
    let (icon, color) = match toast.kind {
        Kind::Done => ("check", t.state_done),
        Kind::Failed => ("failed", t.state_failed),
    };
    div()
        .id(("toast", id))
        // What lies under a message is not clicked through it.
        .occlude()
        .on_hover(cx.listener(move |this, over: &bool, _, cx| {
            if *over {
                this.stop_toast(id);
            } else {
                this.run_toast(id, cx);
            }
        }))
        .flex()
        .items_start()
        .gap(px(SP_8))
        .p(px(SP_12))
        .rounded(px(R_LG))
        .bg(t.bg_raised)
        .border(px(BORDER))
        .border_color(t.border_raised)
        // The glyph and the button stand on the text's first line.
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(px(TEXT_MD.line))
                .child(ui::icon(icon, color)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text(TEXT_MD)
                .text_color(t.text_primary)
                .child(toast.text.clone()),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(px(TEXT_MD.line))
                .child(
                    ui::icon_button(("dismiss", id), "close", CONTROL_SM, true, t).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.toasts.close(id);
                            cx.notify();
                        }),
                    ),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(toasts: &Toasts) -> Vec<&str> {
        toasts.shown.iter().map(|t| t.text.as_ref()).collect()
    }

    #[test]
    fn an_error_has_no_clock_and_a_plain_message_has() {
        let mut toasts = Toasts::default();
        let failed = toasts.add(Kind::Failed, "Couldn’t do that.".into());
        let done = toasts.add(Kind::Done, "Link copied".into());
        assert_eq!(toasts.get(failed).expect("shown").countdown, None);
        let countdown = toasts.get(done).expect("shown").countdown.expect("a clock");
        assert_eq!(countdown.left, Duration::from_millis(MS_TOAST));
        toasts.close(failed);
        assert_eq!(texts(&toasts), ["Link copied"]);
    }

    #[test]
    fn at_most_three_are_shown_and_none_twice() {
        let mut toasts = Toasts::default();
        for text in ["a", "b", "c", "d"] {
            toasts.add(Kind::Failed, text.into());
        }
        assert_eq!(texts(&toasts), ["b", "c", "d"]);
        // Said again: it moves to the newest place and pushes nothing out.
        toasts.add(Kind::Failed, "b".into());
        assert_eq!(texts(&toasts), ["c", "d", "b"]);
    }

    #[test]
    fn the_clock_stands_still_while_the_pointer_is_on_it() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let ms = Duration::from_millis;
        let mut clock = Countdown::new(ms(4000));
        assert_eq!(clock.run(at(0)), ms(4000));
        clock.stop(at(1500));
        // However long the pointer stays, nothing more is spent.
        assert_eq!(clock.run(at(60_000)), ms(2500));
        clock.stop(at(70_000));
        assert_eq!(clock.run(at(80_000)), Duration::ZERO);
    }
}
