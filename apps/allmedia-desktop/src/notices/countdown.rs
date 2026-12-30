//! Sleep or shutting down after the last download (§5.13): the question, the 60
//! seconds that it waits, and the act.
//!
//! It is the same countdown while the window is closed: closing it is no
//! answer. The question goes with the window then, and is there again with the
//! next one, with the seconds that are left.

use std::time::{Duration, Instant};

use allmedia_core::settings::WhenAllDone;
use gpui::{App, DismissEvent, Entity, Subscription, Task, WindowHandle};
use tracing::{error, info, warn};

use super::{End, Notices, follow, with};
use crate::{
    settings::quit_label,
    tray,
    ui::{Dialog, DialogEvent, DialogText, Toast, ToastKind},
    view::MainView,
};

/// How long the user has to say no.
const LENGTH: Duration = Duration::from_secs(60);
const SECOND: Duration = Duration::from_secs(1);

/// What comes, and when.
pub(super) struct Countdown {
    pub(super) end: End,
    until: Instant,
    _ticks: Task<()>,
}

/// The dialog that asks, in the main window. It may still be fading out when the
/// answer has been given.
pub(super) struct Question {
    pub(super) dialog: Entity<Dialog>,
    _answers: [Subscription; 2],
}

/// Everything has finished, and this is what the user wants then.
pub(super) fn begin(wanted: WhenAllDone, cx: &mut App) {
    let Some(end) = End::of(wanted) else {
        if wanted != WhenAllDone::Nothing {
            info!("everything has finished, but this system can't do it: {wanted:?}");
        }
        return;
    };
    info!(
        "everything has finished: {end:?} in {} seconds",
        LENGTH.as_secs()
    );
    let until = cx.background_executor().now() + LENGTH;
    let ticks = cx.spawn(async move |cx| {
        let clock = cx.background_executor().clone();
        loop {
            let left = until.saturating_duration_since(clock.now());
            // To the next whole second.
            let shown = SECOND * seconds(left).saturating_sub(1);
            clock.timer(left.saturating_sub(shown)).await;
            if !matches!(cx.update(tick), Ok(true)) {
                return;
            }
        }
    });
    with(cx, |notices| {
        notices.question = None;
        notices.countdown = Some(Countdown {
            end,
            until,
            _ticks: ticks,
        });
    });
    follow(cx);
    // Wherever it is: nobody must be surprised by a computer that goes off. It
    // asks as soon as it is there ([`ask_in`]).
    if tray::show(cx).is_none() {
        error!("nobody can be asked, so the computer stays as it is");
        stop(cx);
    }
}

/// The seconds that are left, as they are counted aloud: not one too few.
fn seconds(left: Duration) -> u32 {
    u32::try_from(left.as_millis().div_ceil(1000)).unwrap_or(u32::MAX)
}

/// What comes, and how long it takes until then.
fn now(cx: &mut App) -> Option<(End, Duration)> {
    let now = cx.background_executor().now();
    with(cx, |notices| {
        let countdown = notices.countdown.as_ref()?;
        let left = countdown.until.saturating_duration_since(now);
        Some((countdown.end, left))
    })?
}

/// A second is over. Whether more are to come.
fn tick(cx: &mut App) -> bool {
    let Some((end, left)) = now(cx) else {
        return false;
    };
    if left.is_zero() {
        // One that is answered fades out by itself.
        with(cx, |notices| notices.question = None);
        act(cx);
        return false;
    }
    let dialog = with(cx, |notices| {
        notices.question.as_ref().map(|open| open.dialog.clone())
    });
    if let Some(dialog) = dialog.flatten() {
        dialog.update(cx, |dialog, cx| dialog.set_body(body(end, left), cx));
    }
    true
}

fn body(end: End, left: Duration) -> String {
    let what = match end {
        End::Sleep => "goes to sleep",
        End::ShutDown => "shuts down",
    };
    let left = match seconds(left) {
        1 => "1 second".to_owned(),
        many => format!("{many} seconds"),
    };
    format!("Everything has finished. The computer {what} in {left}.")
}

/// Asks in this window, if it is time to and the question is not there yet.
pub(super) fn ask_in(window: WindowHandle<MainView>, cx: &mut App) {
    if with(cx, |notices| notices.question.is_some()) != Some(false) {
        return;
    }
    let Some((end, left)) = now(cx) else {
        return;
    };
    let (title, action) = match end {
        End::Sleep => ("Put the computer to sleep?", "Sleep now"),
        End::ShutDown => ("Shut down the computer?", "Shut down now"),
    };
    let text = DialogText {
        title: title.into(),
        body: body(end, left).into(),
        action: action.into(),
    };
    let opened = window.update(cx, |_, window, cx| {
        cx.notify();
        Dialog::open_by_itself(text, window, cx)
    });
    let dialog = match opened {
        Ok(dialog) => dialog,
        // Nothing happens that the user could not have stopped.
        Err(e) => {
            error!("the question can't be shown: {e:#}");
            return stop(cx);
        }
    };
    let answers = [
        cx.subscribe(&dialog, |_, answer: &DialogEvent, cx| match answer {
            DialogEvent::Confirmed { .. } => act(cx),
            DialogEvent::Cancelled => {
                info!("the computer stays as it is: the user has cancelled");
                with(cx, |notices| notices.countdown = None);
                redraw(cx);
            }
        }),
        cx.subscribe(&dialog, |gone, _: &DismissEvent, cx| {
            with(cx, |notices| {
                // Another one may have taken its place.
                notices.question.take_if(|open| open.dialog == gone);
            });
            redraw(cx);
        }),
    ];
    let question = Question {
        dialog,
        _answers: answers,
    };
    with(cx, |notices| notices.question = Some(question));
}

/// There is more to do, or the user wants something else now.
pub(super) fn stop(cx: &mut App) {
    let was_counting = with(cx, |notices| {
        let countdown = notices.countdown.take()?;
        notices.question = None;
        Some(countdown)
    });
    if was_counting.flatten().is_some() {
        info!("the computer stays as it is");
        redraw(cx);
    }
}

/// The view draws the question, and everything here follows it.
fn redraw(cx: &mut App) {
    if let Some(notices) = cx.try_global::<Notices>() {
        let view = notices.view.clone();
        view.update(cx, |_, cx| cx.notify());
    }
}

/// Does it: once, for there is one countdown and it is over now. Everything is
/// saved before, in the way that comes before every end of the app. That stops
/// the core for good, so the app ends after it, also when the computer only
/// sleeps.
fn act(cx: &mut App) {
    let begun = with(cx, |notices| {
        let countdown = notices.countdown.take()?;
        notices.is_ending = true;
        let setup = &notices.setup;
        Some((
            countdown.end,
            setup.system.clone(),
            setup.save.clone(),
            setup.quit.clone(),
        ))
    });
    let Some((end, system, save, quit)) = begun.flatten() else {
        return;
    };
    redraw(cx);
    let saved = save(cx);
    cx.spawn(async move |cx| {
        let is_saved = saved.await;
        let Ok(done) = cx.update(|cx| {
            with(cx, |notices| {
                notices.is_ending = false;
                notices.awake = None;
            });
            is_saved.then(|| {
                info!("everything is saved: {end:?} now");
                system.end(end, cx)
            })
        }) else {
            return;
        };
        let done = match done {
            Some(done) => Some(done.await),
            None => None,
        };
        let _ = cx.update(|cx| match done {
            Some(Ok(())) => quit(cx),
            Some(Err(why)) => {
                warn!("{end:?} did not work: {why}");
                let what = match end {
                    End::Sleep => "put the computer to sleep",
                    End::ShutDown => "shut down the computer",
                };
                complain(format!("Couldn’t {what}. {why}"), cx);
            }
            None => complain(NOT_SAVED.to_owned(), cx),
        });
    })
    .detach();
}

const NOT_SAVED: &str = "Couldn’t save every download, so the computer stays on.";

/// Says why the computer is still on, where the user sees it on coming back. The
/// core has stopped by now, so there is nothing left to do here but to leave.
fn complain(why: String, cx: &mut App) {
    tray::show(cx);
    let Some((view, quit)) = with(cx, |notices| {
        (notices.view.clone(), notices.setup.quit.clone())
    }) else {
        return;
    };
    let toast = Toast::new(ToastKind::Error, why).action(quit_label(), move |_, cx| quit(cx));
    view.update(cx, |view, cx| view.show_toast(toast, cx));
}
