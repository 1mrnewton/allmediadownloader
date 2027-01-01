//! Sleep or shutting down after the last download (§5.13): the question, the 60
//! seconds that it waits, and the act.
//!
//! It is the same countdown while the window is closed: closing it is no
//! answer. The question goes with the window then, and is there again with the
//! next one, with the seconds that are left.
//!
//! Who adds a download or has one go on has answered it, and [`stop`] takes the
//! countdown away. What the user does in this app says so itself, before the
//! core has even heard of it. Of anybody else's links the core says it. The
//! countdown is there until the very moment of the act, so this also holds
//! while everything is being saved ([`act`]).

use std::time::{Duration, Instant};

use allmedia_core::{CoreEvent, JobState, JobView, settings::WhenAllDone};
use gpui::{App, DismissEvent, Entity, Subscription, Task, WindowHandle};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};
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

/// What comes, and when. It is there until the computer goes off, or is to
/// stay on.
pub(super) struct Countdown {
    pub(super) end: End,
    until: Instant,
    /// `None` once it is over, and everything is being saved.
    ticks: Option<Task<()>>,
}

/// Why the computer is to stay on after all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StaysOn {
    /// There is more to do, or there may be.
    MoreToDo,
    /// The user has changed what is to follow the last download.
    OtherWish,
    /// The user leaves the app.
    Quit,
    /// Nobody can be asked.
    NoQuestion,
}

impl StaysOn {
    /// What the user reads who finds the computer on, with the core stopped.
    fn words(self) -> &'static str {
        match self {
            Self::MoreToDo => "There is something new to do, so the computer stays on.",
            Self::OtherWish => {
                "The setting “When everything has finished” was changed, so the computer stays on."
            }
            // These come before that, or nobody is left to read it.
            Self::Quit | Self::NoQuestion => STAYS_ON,
        }
    }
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
    if with(cx, |notices| notices.is_ending) == Some(true) {
        return;
    }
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
            ticks: Some(ticks),
        });
    });
    follow(cx);
    // Wherever it is: nobody must be surprised by a computer that goes off. It
    // asks as soon as it is there ([`ask_in`]).
    if tray::show(cx).is_none() {
        error!("nobody can be asked, so the computer stays as it is");
        stop(StaysOn::NoQuestion, cx);
    }
}

/// The seconds that are left, as they are counted aloud: not one too few.
fn seconds(left: Duration) -> u32 {
    u32::try_from(left.as_millis().div_ceil(1000)).unwrap_or(u32::MAX)
}

/// What comes, and how long it takes until then. `None` if nothing does, or if
/// the time is over.
fn now(cx: &mut App) -> Option<(End, Duration)> {
    let now = cx.background_executor().now();
    with(cx, |notices| {
        let countdown = notices.countdown.as_ref()?;
        countdown.ticks.as_ref()?;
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
            return stop(StaysOn::NoQuestion, cx);
        }
    };
    let answers = [
        cx.subscribe(&dialog, |_, answer: &DialogEvent, cx| match answer {
            DialogEvent::Confirmed { .. } => act(cx),
            DialogEvent::Cancelled => {
                info!("the computer stays as it is: the user has cancelled");
                // The dialog fades out by itself.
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

/// There is more to do, or the user wants something else now. Good until the
/// computer goes off, also while everything is being saved.
pub(super) fn stop(why: StaysOn, cx: &mut App) {
    let was_counting = with(cx, |notices| {
        let countdown = notices.countdown.take()?;
        notices.question = None;
        // The first reason is the one that counts.
        notices.stays_on = Some(why);
        Some(countdown)
    });
    if was_counting.flatten().is_some() {
        info!("the computer stays as it is: {why:?}");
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
///
/// What the core has to say comes a moment late, and until the act it may be
/// that there is more to do. So the core is asked before it is stopped: then
/// nothing has happened yet, and the new download goes on. What it has taken
/// after that is looked for once more when it has stopped and everything is
/// saved. From then on it takes nothing.
fn act(cx: &mut App) {
    let begun = with(cx, |notices| {
        let countdown = notices.countdown.as_mut()?;
        // The button, pressed when the time was up.
        let _ticks = countdown.ticks.take()?;
        Some((countdown.end, notices.view.clone()))
    });
    let Some((end, view)) = begun.flatten() else {
        return;
    };
    redraw(cx);
    let core = view.read(cx).core();
    // Before it is asked, so that nothing falls in between.
    let mut heard = core.subscribe();
    cx.spawn(async move |cx| {
        let jobs = core.list().await;
        let saved = cx.update(|cx| {
            if jobs.is_ok_and(|jobs| jobs.iter().any(has_more)) {
                stop(StaysOn::MoreToDo, cx);
            }
            save_if_it_goes_on(cx)
        });
        let Ok(Some(saved)) = saved else {
            return;
        };
        let is_saved = saved.await;
        let done = cx.update(|cx| {
            if let Some(why) = takes_it_back(&mut heard, end) {
                stop(why, cx);
            }
            let (goes_on, stays_on) = with(cx, |notices| {
                (notices.countdown.take().is_some(), notices.stays_on.take())
            })?;
            follow(cx);
            if goes_on && is_saved {
                info!("everything is saved: {end:?} now");
                let system = with(cx, |notices| notices.setup.system.clone())?;
                return Some(system.end(end, cx));
            }
            if goes_on {
                complain(NOT_SAVED.to_owned(), cx);
            } else if !has_quit(cx) {
                let why = stays_on.map_or(STAYS_ON, StaysOn::words);
                complain(format!("{why} {}", go_on_later()), cx);
            }
            None
        });
        let Ok(Some(done)) = done else {
            return;
        };
        let done = done.await;
        let _ = cx.update(|cx| match done {
            Ok(()) => quit(cx),
            Err(why) => {
                let what = match end {
                    End::Sleep => "put the computer to sleep",
                    End::ShutDown => "shut down the computer",
                };
                complain(format!("Couldn’t {what}. {why}"), cx);
            }
        });
    })
    .detach();
}

/// Has everything saved, and the core stopped, unless somebody has taken the
/// countdown away by now. There may even be a new one, which is not over.
fn save_if_it_goes_on(cx: &mut App) -> Option<Task<bool>> {
    let save = with(cx, |notices| {
        let countdown = notices.countdown.as_ref()?;
        notices.is_ending = countdown.ticks.is_none();
        notices.is_ending.then(|| notices.setup.save.clone())
    });
    Some(save.flatten()?(cx))
}

/// Whether the core would not have said that everything has finished, with this
/// one in the list ([`CoreEvent::AllFinished`]).
fn has_more(job: &JobView) -> bool {
    match job.state {
        JobState::Completed => false,
        JobState::Failed { .. } => job.details.waits_for_network,
        JobState::Paused => job.details.awaiting_choice,
        _ => true,
    }
}

/// Whether anything that the core has told since is a reason to leave the
/// computer on. So is too much to hear all of it: nobody knows then.
fn takes_it_back(heard: &mut Receiver<CoreEvent>, end: End) -> Option<StaysOn> {
    loop {
        match heard.try_recv() {
            Ok(CoreEvent::MoreToDo) | Err(TryRecvError::Lagged(_)) => {
                return Some(StaysOn::MoreToDo);
            }
            Ok(CoreEvent::Settings(now)) if End::of(now.when_all_done) != Some(end) => {
                return Some(StaysOn::OtherWish);
            }
            Ok(_) => {}
            Err(TryRecvError::Empty | TryRecvError::Closed) => return None,
        }
    }
}

fn has_quit(cx: &mut App) -> bool {
    with(cx, |notices| notices.has_quit) == Some(true)
}

fn quit(cx: &mut App) {
    if let Some(quit) = with(cx, |notices| notices.setup.quit.clone()) {
        quit(cx);
    }
}

/// What is left to do for the user when the core has stopped.
fn go_on_later() -> String {
    format!("{} the app and open it again to go on.", quit_label())
}

const STAYS_ON: &str = "The computer stays on.";
const NOT_SAVED: &str = "Couldn’t save every download, so the computer stays on.";

/// Says why the computer is still on, where the user sees it on coming back. The
/// core has stopped by now, so there is nothing left to do here but to leave.
fn complain(why: String, cx: &mut App) {
    warn!("the computer stays on: {why}");
    tray::show(cx);
    let Some(view) = with(cx, |notices| notices.view.clone()) else {
        return;
    };
    let toast = Toast::new(ToastKind::Error, why).action(quit_label(), |_, cx| quit(cx));
    view.update(cx, |view, cx| view.show_toast(toast, cx));
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use allmedia_core::{JobDetails, JobId, Settings, settings::Change};
    use tokio::sync::broadcast;

    use super::*;

    #[test]
    fn there_is_more_as_long_as_one_has_something_to_do() {
        type Set = fn(&mut JobDetails);
        let failed = || JobState::Failed {
            reason: "x".to_owned(),
        };
        let table: [(JobState, Set, bool); 10] = [
            (JobState::Queued, |_| {}, true),
            (JobState::Queued, |it| it.scheduled = true, true),
            (JobState::Probing, |_| {}, true),
            (JobState::Downloading, |_| {}, true),
            (JobState::Finalizing, |_| {}, true),
            (JobState::Paused, |_| {}, false),
            (JobState::Paused, |it| it.awaiting_choice = true, true),
            (JobState::Completed, |_| {}, false),
            (failed(), |_| {}, false),
            (failed(), |it| it.waits_for_network = true, true),
        ];
        for (state, set, more) in table {
            let mut details = JobDetails::default();
            set(&mut details);
            let job = JobView {
                id: JobId::new(),
                url: String::new(),
                name: String::new(),
                dest: None,
                state,
                total: None,
                downloaded: 0,
                created_at: 0,
                details,
            };
            assert_eq!(has_more(&job), more, "{job:?}");
        }
    }

    #[test]
    fn what_the_core_told_since_is_heard_before_the_act() {
        // Every system can do this one.
        let (wanted, end) = (WhenAllDone::ShutDown, End::ShutDown);
        let settings = |then| {
            let mut now = Settings::default();
            now.apply(Change::WhenAllDone(then)).unwrap();
            CoreEvent::Settings(Arc::new(now))
        };
        let gone = || CoreEvent::Removed(JobId::new());
        let heard = |events: Vec<CoreEvent>| {
            let (core, mut heard) = broadcast::channel(4);
            for event in events {
                core.send(event).unwrap();
            }
            let open = takes_it_back(&mut heard, end);
            // The core has stopped: nothing more can come.
            drop(core);
            assert_eq!(takes_it_back(&mut heard, end), None);
            open
        };
        assert_eq!(heard(vec![]), None);
        assert_eq!(heard(vec![gone(), settings(wanted), gone()]), None);
        let more = Some(StaysOn::MoreToDo);
        assert_eq!(heard(vec![gone(), CoreEvent::MoreToDo]), more);
        let other = Some(StaysOn::OtherWish);
        assert_eq!(heard(vec![gone(), settings(WhenAllDone::Nothing)]), other);
        // More than it could keep.
        assert_eq!(heard((0..5).map(|_| gone()).collect()), more);
    }
}
