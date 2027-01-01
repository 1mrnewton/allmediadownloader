//! What the app does for downloads, beside showing them in the list: the
//! notifications of the system (§5.17), keeping the computer awake, showing or
//! opening what is finished, and what follows the last of them.
//!
//! The view of the main window tells what happens as [`News`], also while
//! there is no window, and is asked for the words of its rows. Nothing of this
//! is kept in it. What the system is asked for goes through one [`System`]: the
//! real one can't be had in a test build ([`system`]).
//!
//! The app begins with [`begin`], once it has its window.

mod countdown;
mod files;
mod power;
mod system;

use std::{any::Any, collections::HashMap, path::PathBuf, rc::Rc, time::Duration};

use allmedia_core::{
    CoreEvent, JobId,
    settings::{WhenAllDone, WhenDone},
};
use allmedia_notify::{Batches, Event, Note, QUIET, Unavailable};
use gpui::{
    App, AppContext, BorrowAppContext, Entity, Global, SharedString, Subscription, Task,
    WindowHandle,
};

use self::{
    countdown::{Countdown, Question, StaysOn},
    files::Act,
};
pub(crate) use self::{
    power::End,
    system::{OfSystem, System},
};
use crate::{tray, ui::Dialog, view::MainView};

/// What the view tells of the downloads, once its list has it. What it finds in
/// the core's list at a start is no news.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum News {
    /// A download is complete: [`CoreEvent::Finished`].
    Finished {
        id: JobId,
        file: PathBuf,
        then: WhenDone,
    },
    /// One has failed, and does not wait for the network as far as is known.
    Failed(JobId),
    /// Nothing is left to do: [`CoreEvent::AllFinished`].
    AllFinished(WhenAllDone),
    /// There is something again: [`CoreEvent::MoreToDo`].
    MoreToDo,
    /// The user adds a download, or has one go on. The core has not said
    /// anything to it yet, and may refuse it.
    UserHasMore,
    /// The settings have changed. Not each change is seen in the window.
    Settings,
}

impl News {
    /// What an event of the core says by itself, whatever is in the list.
    pub(crate) fn of(event: &CoreEvent) -> Option<Self> {
        match event {
            CoreEvent::Finished { id, file, then } => Some(Self::Finished {
                id: *id,
                file: file.clone(),
                then: *then,
            }),
            CoreEvent::AllFinished(then) => Some(Self::AllFinished(*then)),
            CoreEvent::MoreToDo => Some(Self::MoreToDo),
            CoreEvent::Settings(_) => Some(Self::Settings),
            _ => None,
        }
    }
}

/// A download that has failed, in the words of its row.
pub(crate) struct Failure {
    pub(crate) name: String,
    pub(crate) reason: String,
    /// Its server was not there. That may be the network, and then it has not
    /// failed: see [`HOLD`].
    pub(crate) may_be_network: bool,
}

/// So long nothing is said of a download whose server was not there. The core
/// takes the network to be down once several servers were not there within 90
/// seconds (`allmedia-core/src/row_facts/network.rs`), and tells only then that
/// the first of these downloads waits, too, and goes on by itself.
const HOLD: Duration = Duration::from_secs(90);

/// How often is looked whether the app has become the active one: see
/// [`wait_for_click`].
const LOOK: Duration = Duration::from_millis(500);

/// Saves everything, and says whether that worked.
type Save = dyn Fn(&mut App) -> Task<bool>;

/// What this needs of the app.
pub(crate) struct Setup {
    pub(crate) system: Rc<dyn System>,
    /// The save that comes before every end of the app.
    pub(crate) save: Rc<Save>,
    /// The one way out.
    pub(crate) quit: Rc<dyn Fn(&mut App)>,
}

struct Notices {
    setup: Setup,
    view: Entity<MainView>,
    /// Whether the main window is in front, where everything is seen.
    is_in_front: bool,
    /// Whether anybody is to be told now.
    tells: bool,
    /// Which notifications there are, and when.
    batches: Batches,
    /// Waits for the end of the batch.
    batch: Option<Task<()>>,
    /// Failures that may still turn out to be none.
    held: HashMap<JobId, Task<()>>,
    /// Waits for a click on a notification.
    click: Option<Task<()>>,
    /// The system was asked to show [`tell_it_runs`].
    told_it_runs: bool,
    /// Keeps the computer awake.
    awake: Option<Box<dyn Any>>,
    /// The finished files that are to be shown or opened, together.
    files: Vec<(PathBuf, WhenDone)>,
    /// Waits for the last of them.
    act: Option<Task<()>>,
    /// To what follows the last download.
    countdown: Option<Countdown>,
    question: Option<Question>,
    /// Why the last one was taken back.
    stays_on: Option<StaysOn>,
    /// One was over, and the core has stopped for it or is about to.
    is_ending: bool,
    /// The user leaves the app.
    has_quit: bool,
    _heard: [Subscription; 2],
}

impl Global for Notices {}

/// Does all of this from now on for the downloads in `view`. Called once, after
/// [`tray::begin`].
pub(crate) fn begin(setup: Setup, view: &Entity<MainView>, cx: &mut App) {
    let notices = Notices {
        setup,
        is_in_front: tray::is_in_front(cx),
        tells: true,
        batches: Batches::new(),
        batch: None,
        held: HashMap::new(),
        click: None,
        told_it_runs: false,
        awake: None,
        files: Vec::new(),
        act: None,
        countdown: None,
        question: None,
        stays_on: None,
        is_ending: false,
        has_quit: false,
        _heard: [
            cx.subscribe(view, |_, news: &News, cx| hear(news, cx)),
            cx.observe(view, |_, cx| follow(cx)),
        ],
        view: view.clone(),
    };
    cx.set_global(notices);
    // Nothing is told any more, and the computer may sleep again. The tray has
    // asked before what was told ([`told_it_runs`]).
    cx.on_app_quit(|cx| {
        if cx.has_global::<Notices>() {
            cx.remove_global::<Notices>();
        }
        async {}
    })
    .detach();
    follow(cx);
}

fn with<T>(cx: &mut App, f: impl FnOnce(&mut Notices) -> T) -> Option<T> {
    cx.has_global::<Notices>()
        .then(|| cx.update_global(|notices: &mut Notices, _| f(notices)))
}

/// Asks the view, if anybody listens to it.
fn ask<T>(cx: &App, f: impl FnOnce(&MainView) -> T) -> Option<T> {
    let notices = cx.try_global::<Notices>()?;
    Some(f(notices.view.read(cx)))
}

fn hear(news: &News, cx: &mut App) {
    match news {
        News::Finished { id, file, then } => {
            if *then != WhenDone::Nothing {
                act_on(file.clone(), *then, cx);
            }
            if let Some((name, size)) = ask(cx, |view| view.ended(*id)).flatten() {
                let size = Some(size);
                count(Event::Finished { name, size }, cx);
            }
        }
        News::Failed(id) => has_failed(*id, cx),
        News::AllFinished(then) => countdown::begin(*then, cx),
        News::MoreToDo | News::UserHasMore => countdown::stop(StaysOn::MoreToDo, cx),
        News::Settings => follow(cx),
    }
}

/// Goes along with whatever has changed in the view.
fn follow(cx: &mut App) {
    let now = ask(cx, |view| {
        let settings = view.settings();
        let end = End::of(settings.when_all_done);
        let has_more = view.may_finish_soon();
        (settings.notify, view.comes_in(), end, has_more)
    });
    let Some((is_wanted, comes_in, end, has_more)) = now else {
        return;
    };
    let now = cx.background_executor().now();
    with(cx, |notices| {
        notices.tells = is_wanted && !notices.is_in_front;
        // It is all the same to them whether the window shows everything or
        // nobody wants to be told: nothing is kept for later, and what still
        // waits is dropped.
        let in_front = !notices.tells;
        notices.batches.event(Event::Window { in_front }, now);
        if in_front {
            notices.batch = None;
            notices.held.clear();
        }
        // A computer that nobody touches is not to sleep in the middle of it,
        // either.
        let is_needed = comes_in || notices.countdown.is_some();
        if !is_needed {
            notices.awake = None;
        } else if notices.awake.is_none() {
            notices.awake = Some(notices.setup.system.stay_awake());
        }
    });
    // The user has changed the setting. Or there is more to do, and nobody has
    // said so, because it was lost among very many news.
    let counts_to = with(cx, |notices| notices.countdown.as_ref().map(|it| it.end)).flatten();
    if counts_to.is_some_and(|to| Some(to) != end) {
        countdown::stop(StaysOn::OtherWish, cx);
    } else if counts_to.is_some() && has_more {
        countdown::stop(StaysOn::MoreToDo, cx);
    }
}

// ---- the main window ----------------------------------------------------------

/// The main window is there again, or for the first time.
pub(crate) fn has_window(window: WindowHandle<MainView>, cx: &mut App) {
    countdown::ask_in(window, cx);
}

/// It goes, and what was asked in it goes with it. The time goes on.
pub(crate) fn leave_window(cx: &mut App) {
    with(cx, |notices| notices.question = None);
}

/// The user leaves the app, and nothing is to happen to the computer any more.
pub(crate) fn quits(cx: &mut App) {
    with(cx, |notices| notices.has_quit = true);
    countdown::stop(StaysOn::Quit, cx);
}

/// The user opens something that is to be downloaded, outside of the view: see
/// [`News::UserHasMore`].
pub(crate) fn user_has_more(cx: &mut App) {
    hear(&News::UserHasMore, cx);
}

/// The dialog that the window shows over everything else.
pub(crate) fn dialog(cx: &App) -> Option<Entity<Dialog>> {
    let question = cx.try_global::<Notices>()?.question.as_ref()?;
    Some(question.dialog.clone())
}

/// Whether the app counts down to sleep or to shutting down, or is about to do
/// it. It goes on until then, with its window or without.
pub(crate) fn counts_down(cx: &App) -> bool {
    let notices = cx.try_global::<Notices>();
    notices.is_some_and(|notices| notices.countdown.is_some())
}

/// Whether the core has stopped for the end of a countdown, or is about to. The
/// app can only be left then, whatever is in the list.
pub(crate) fn is_ending(cx: &App) -> bool {
    let notices = cx.try_global::<Notices>();
    notices.is_some_and(|notices| notices.is_ending)
}

// ---- notifications ----------------------------------------------------------

/// The main window has come to the front, or has left it.
pub(crate) fn main_window(is_in_front: bool, cx: &mut App) {
    with(cx, |notices| notices.is_in_front = is_in_front);
    follow(cx);
}

/// Why the system shows no notifications, for the setting. `None` as far as
/// anybody knows.
pub(crate) fn why_none(cx: &App) -> Option<SharedString> {
    let notices = cx.try_global::<Notices>()?;
    let why = notices.setup.system.answer()?.err()?;
    Some(match why {
        Unavailable::NotAllowed => {
            "The system doesn’t let the app show notifications. You can allow them in its settings."
        }
        Unavailable::NoBundle => {
            "Notifications are only shown when the app runs from its app bundle."
        }
        _ => "The system couldn’t show the last notification. The log says why.",
    }
    .into())
}

/// Tells of a download that has failed, but only once it is sure that it does
/// not wait for the network.
fn has_failed(id: JobId, cx: &mut App) {
    // What fails while the window shows it is not told later.
    if with(cx, |notices| notices.tells) != Some(true) {
        return;
    }
    let failure = ask(cx, |view| view.failure_of(id)).flatten();
    if failure.is_some_and(|failure| failure.may_be_network) {
        let wait = cx.background_executor().timer(HOLD);
        let held = cx.spawn(async move |cx| {
            wait.await;
            let _ = cx.update(|cx| {
                with(cx, |notices| notices.held.remove(&id));
                tell_failure(id, cx);
            });
        });
        // One that was tried again and has failed once more is held anew.
        with(cx, |notices| notices.held.insert(id, held));
    } else {
        tell_failure(id, cx);
    }
}

/// `None` in the view if it is removed, goes on, or waits for the network now.
fn tell_failure(id: JobId, cx: &mut App) {
    if let Some(Failure { name, reason, .. }) = ask(cx, |view| view.failure_of(id)).flatten() {
        count(Event::Failed { name, reason }, cx);
    }
}

/// Tells that the app goes on without its window, and where it is (§5.22). Only
/// if the user wants to be told of anything.
pub(crate) fn tell_it_runs(place: &str, cx: &mut App) {
    if with(cx, |notices| notices.tells) != Some(true) {
        return;
    }
    let body = format!("Downloads continue. Open it from {place}.");
    show(Note::new(IT_RUNS, &body), cx);
    with(cx, |notices| notices.told_it_runs = true);
}

const IT_RUNS: &str = "All Media Downloader is still running";

/// Whether that is on the screen, or was. Not if the system has not answered:
/// macOS may still be asking the user about notifications.
pub(crate) fn told_it_runs(cx: &App) -> bool {
    cx.try_global::<Notices>().is_some_and(|notices| {
        notices.told_it_runs && matches!(notices.setup.system.answer(), Some(Ok(())))
    })
}

/// Counts this in the notifications.
fn count(event: Event, cx: &mut App) {
    let now = cx.background_executor().now();
    with(cx, |notices| notices.batches.event(event, now));
    wait_for_batch(cx);
}

/// Shows the notification of the batch when that is over.
fn wait_for_batch(cx: &mut App) {
    let now = cx.background_executor().now();
    let due = with(cx, |notices| notices.batches.due()).flatten();
    let batch = due.map(|due| {
        let wait = cx
            .background_executor()
            .timer(due.saturating_duration_since(now));
        cx.spawn(async move |cx| {
            wait.await;
            let _ = cx.update(|cx| {
                let now = cx.background_executor().now();
                if let Some(note) = with(cx, |notices| notices.batches.take(now)).flatten() {
                    show(note, cx);
                }
                wait_for_batch(cx);
            });
        })
    });
    with(cx, |notices| notices.batch = batch);
}

fn show(note: Note, cx: &mut App) {
    with(cx, |notices| notices.setup.system.show(note));
    wait_for_click(cx);
}

/// A click on a notification shows the main window. Where the system tells of
/// it, that is all ([`OfSystem::here`]). macOS tells nobody: a click makes the
/// app the active one. Whether gpui then hears that the app is opened again, as
/// it does after a click on the icon in the Dock, is not documented. So as long
/// as the window is not in front, the app looks whether it has become active.
fn wait_for_click(cx: &mut App) {
    let is_active = |cx: &mut App| with(cx, |notices| notices.setup.system.is_active()).flatten();
    let Some(mut was) = is_active(cx) else {
        return;
    };
    let click = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(LOOK).await;
            let goes_on = cx.update(|cx| {
                let is = is_active(cx).unwrap_or_default();
                // Each look counts, also one that finds the app in the
                // background: it may have been active when this began.
                let was_before = std::mem::replace(&mut was, is);
                let is_opened = is && !was_before;
                // With a window of the app in front, it was that window that
                // was clicked, and all of them have come along.
                if is_opened && cx.active_window().is_none() {
                    tray::show(cx);
                }
                !is_opened && with(cx, |notices| notices.is_in_front) == Some(false)
            });
            if !matches!(goes_on, Ok(true)) {
                return;
            }
        }
    });
    with(cx, |notices| notices.click = Some(click));
}

// ---- files ------------------------------------------------------------------

/// Shows or opens this file, together with others that are finished about now.
/// They are all there when nothing else has come for [`QUIET`], as with the
/// notifications, or at once when there is nothing left that could.
fn act_on(file: PathBuf, then: WhenDone, cx: &mut App) {
    with(cx, |notices| notices.files.push((file, then)));
    let wait = match ask(cx, MainView::may_finish_soon) {
        Some(false) => Duration::ZERO,
        _ => QUIET,
    };
    let wait = cx.background_executor().timer(wait);
    let act = cx.spawn(async move |cx| {
        wait.await;
        let _ = cx.update(act_now);
    });
    with(cx, |notices| notices.act = Some(act));
}

fn act_now(cx: &mut App) {
    let Some(programs) = ask(cx, |view| files::programs(&view.settings().categories)) else {
        return;
    };
    let files = with(cx, |notices| std::mem::take(&mut notices.files)).unwrap_or_default();
    // A disk may take its time.
    let acts = cx.background_spawn(async move { files::acts(files, &programs) });
    cx.spawn(async move |cx| {
        let acts = acts.await;
        let _ = cx.update(|cx| {
            let Some(system) = with(cx, |notices| notices.setup.system.clone()) else {
                return;
            };
            for act in acts {
                match act {
                    Act::Open(file) => system.open(&file, cx),
                    Act::Reveal(file) => system.reveal(&file, cx),
                }
            }
        });
    })
    .detach();
}
