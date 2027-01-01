//! What the app does when downloads end. The system is a stand-in: nothing here
//! can show a real notification ([`crate::notices::OfSystem`]).

use std::{
    any::Any,
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
};

use allmedia_core::{
    Unreached,
    settings::{Change, WhenAllDone, WhenDone},
};
use allmedia_notify::{Note, Unavailable};
use allmedia_testkit::Gate;
use gpui::App;
use tokio::{
    runtime,
    sync::{mpsc::unbounded_channel, oneshot},
};

use super::{
    settings::{config, start},
    *,
};
use crate::{
    notices::{self, End, Setup, System},
    open_links,
    quit::{LastSave, QUIT_WAIT, tests::REFUSES_CHANGES},
    ui::DialogEvent,
};

/// A little more than the end of a batch.
const OVER: Duration = Duration::from_secs(4);
/// The core may still find that the network is down.
const HELD: Duration = Duration::from_secs(91);

/// Stands in for the system, and keeps what it was asked for.
#[derive(Default)]
pub(super) struct StandIn {
    notes: RefCell<Vec<[String; 2]>>,
    answer: RefCell<Option<Result<(), Unavailable>>>,
    is_active: Cell<Option<bool>>,
    /// How many keep the computer awake now, and how many ever did.
    awake: Rc<Cell<[usize; 2]>>,
    opened: RefCell<Vec<PathBuf>>,
    revealed: RefCell<Vec<PathBuf>>,
    /// The save, sleeping or shutting down, and quitting, as they came.
    done: RefCell<Vec<String>>,
    /// Comes once the save is asked for, before the core stops for it.
    before_save: RefCell<Option<Box<dyn FnOnce()>>>,
    /// Everything is saved, and the save goes on until this is there.
    holds_save: RefCell<Option<oneshot::Receiver<()>>>,
    cant_save: Cell<bool>,
    /// What the system says when it can't sleep.
    cant_end: Cell<Option<&'static str>>,
}

struct Guard(Rc<Cell<[usize; 2]>>);

impl Drop for Guard {
    fn drop(&mut self) {
        let [now, ever] = self.0.get();
        self.0.set([now - 1, ever]);
    }
}

impl System for StandIn {
    fn show(&self, note: Note) {
        let note = [note.title(), note.body()].map(str::to_owned);
        self.notes.borrow_mut().push(note);
    }

    fn answer(&self) -> Option<Result<(), Unavailable>> {
        self.answer.borrow().clone()
    }

    fn stay_awake(&self) -> Box<dyn Any> {
        let [now, ever] = self.awake.get();
        self.awake.set([now + 1, ever + 1]);
        Box::new(Guard(self.awake.clone()))
    }

    fn open(&self, file: &Path, _: &mut App) {
        self.opened.borrow_mut().push(file.to_owned());
    }

    fn reveal(&self, file: &Path, _: &mut App) {
        self.revealed.borrow_mut().push(file.to_owned());
    }

    fn end(&self, end: End, _: &mut App) -> Task<Result<(), String>> {
        self.done.borrow_mut().push(format!("{end:?}"));
        let why = self.cant_end.get().map(str::to_owned);
        Task::ready(why.map_or(Ok(()), Err))
    }

    fn is_active(&self) -> Option<bool> {
        self.is_active.get()
    }
}

impl StandIn {
    /// The system answers this to every notification.
    pub(super) fn answers(&self, answer: Result<(), Unavailable>) {
        *self.answer.borrow_mut() = Some(answer);
    }

    /// The notifications since the last time.
    pub(super) fn notes(&self) -> Vec<[String; 2]> {
        self.notes.take()
    }

    /// The files that were opened since the last time.
    pub(super) fn opened(&self) -> Vec<PathBuf> {
        self.opened.take()
    }

    pub(super) fn revealed(&self) -> Vec<PathBuf> {
        self.revealed.take()
    }

    pub(super) fn titles(&self) -> Vec<String> {
        self.notes().into_iter().map(|[title, _]| title).collect()
    }
}

impl Screen<'_> {
    /// Has the app act on what ends, in the place of [`notices::OfSystem`].
    pub(super) fn notice(&mut self) -> Rc<StandIn> {
        let system = Rc::new(StandIn::default());
        let last_save = Arc::new(LastSave::new(self.core(), QUIT_WAIT));
        let view = self.view.clone();
        let setup = Setup {
            system: system.clone(),
            save: Rc::new({
                let (system, last_save) = (system.clone(), last_save.clone());
                move |cx| {
                    if let Some(first) = system.before_save.take() {
                        first();
                    }
                    let saved = crate::save(last_save.clone(), cx);
                    let system = system.clone();
                    cx.spawn(async move |_| {
                        let is_saved = saved.await && !system.cant_save.get();
                        let held = system.holds_save.take();
                        if let Some(held) = held {
                            let _ = held.await;
                        }
                        system.done.borrow_mut().push("saved".to_owned());
                        is_saved
                    })
                }
            }),
            quit: Rc::new({
                let system = system.clone();
                move |cx| {
                    system.done.borrow_mut().push("quit".to_owned());
                    crate::quit(last_save.clone(), cx);
                }
            }),
        };
        self.app(|cx: &mut App| notices::begin(setup, &view, cx));
        system
    }

    /// Another app is in front.
    fn leave(&mut self) {
        self.cx.deactivate_window();
        self.cx.run_until_parked();
    }

    fn come_back(&mut self) {
        self.cx.update(|window, _| window.activate_window());
        self.cx.run_until_parked();
    }

    pub(super) fn job(&mut self, id: JobId) -> JobView {
        self.read(|view| view.list.get(id).unwrap().job.clone())
    }

    /// The core tells that a download is in this state now.
    fn becomes(&mut self, id: JobId, state: JobState) {
        let mut job = self.job(id);
        job.state = state;
        self.change(CoreEvent::Changed(job));
    }

    /// The core tells that a download is complete.
    pub(super) fn finishes(&mut self, name: &str) -> JobId {
        let id = self.show(name, JobState::Downloading);
        self.becomes(id, JobState::Completed);
        self.change(CoreEvent::Finished {
            id,
            file: PathBuf::from("/nowhere").join(name),
            then: WhenDone::Nothing,
        });
        id
    }

    fn fails(&mut self, name: &str) -> JobId {
        let id = self.show(name, JobState::Downloading);
        self.becomes(id, failed());
        id
    }

    /// Its server was not there.
    fn is_not_reached(&mut self, name: &str) -> JobId {
        let id = self.show(name, JobState::Downloading);
        let mut job = self.job(id);
        job.state = failed();
        let mut unreached = Unreached::default();
        unreached.server = "https://files.test".to_owned();
        job.details.facts.unreached = Some(Box::new(unreached));
        self.change(CoreEvent::Changed(job));
        id
    }

    pub(super) fn batch_ends(&mut self) {
        self.passes(OVER);
    }

    fn passes(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        self.cx.run_until_parked();
    }

    fn sentence(&mut self, id: JobId) -> String {
        self.read(|view| view.failure_of(id).unwrap().reason)
    }
}

/// An app that acts on what ends, behind the window of another one.
fn behind<'a>(name: &str, cx: &'a mut TestAppContext) -> (Screen<'a>, Rc<StandIn>) {
    let mut screen = open(name, cx);
    screen.keep(|_| {});
    let system = screen.notice();
    screen.leave();
    (screen, system)
}

// ---- notifications ----------------------------------------------------------

#[gpui::test]
fn one_and_many_are_one_notification_each(cx: &mut TestAppContext) {
    let (mut screen, system) = behind("notices-notes", cx);
    screen.finishes("a.zip");
    assert!(system.notes().is_empty(), "the batch goes on");
    screen.batch_ends();
    assert_eq!(system.notes(), [["a.zip", "Finished · 1000 B"]]);

    for at in 0..5 {
        screen.finishes(&format!("{at}.zip"));
        screen.passes(Duration::from_secs(1));
    }
    screen.batch_ends();
    assert_eq!(system.notes(), [["5 downloads finished", ""]]);

    for at in 5..9 {
        screen.finishes(&format!("{at}.zip"));
    }
    let failed = screen.fails("b.zip");
    screen.batch_ends();
    assert_eq!(system.notes(), [["4 downloads finished", "1 failed"]]);

    // One that fails alone says why, as its row does.
    screen.becomes(failed, JobState::Downloading);
    screen.becomes(failed, super::failed());
    screen.batch_ends();
    let why = format!("Failed · {}", screen.sentence(failed));
    assert_eq!(system.notes(), [["b.zip".to_owned(), why.clone()]]);
    assert!(!why.contains("hunter2") && !why.contains("tok3n"), "{why}");
    screen.passes(HELD);
    assert!(system.notes().is_empty());
}

#[gpui::test]
fn a_name_of_a_stranger_is_cleaned(cx: &mut TestAppContext) {
    let (mut screen, system) = behind("notices-names", cx);
    screen.finishes("invoice\u{202e}fdp.\nexe");
    screen.batch_ends();
    let [note] = &system.notes()[..] else {
        panic!("one notification");
    };
    assert!(!note[0].chars().any(crate::format::is_hidden), "{note:?}");
    assert!(!note[0].contains('\n'), "{note:?}");
}

#[gpui::test]
fn nothing_is_said_while_the_window_shows_it(cx: &mut TestAppContext) {
    let mut screen = open("notices-front", cx);
    screen.keep(|_| {});
    let system = screen.notice();
    screen.finishes("a.zip");
    screen.fails("b.zip");
    screen.is_not_reached("c.zip");
    // Nor later, when it is behind another one.
    screen.leave();
    screen.passes(HELD);
    assert!(system.notes().is_empty());

    // What waits is seen when the window comes to the front.
    screen.finishes("d.zip");
    screen.is_not_reached("e.zip");
    screen.come_back();
    screen.leave();
    screen.passes(HELD);
    assert!(system.notes().is_empty());

    screen.finishes("f.zip");
    screen.batch_ends();
    assert_eq!(system.notes().len(), 1);
}

#[gpui::test]
fn nothing_is_said_with_the_setting_off(cx: &mut TestAppContext) {
    let (mut screen, system) = app("notices-off", cx);
    screen.leave();
    let set = |screen: &mut Screen, to: bool| {
        let core = screen.read(|view| view.core.clone());
        wait_for(core.change_setting(Change::Notify(to)), PATIENCE)
            .unwrap()
            .unwrap();
        screen.until("the setting", |view| view.settings.notify == to);
    };
    screen.finishes("a.zip");
    set(&mut screen, false);
    screen.finishes("b.zip");
    screen.fails("c.zip");
    screen.is_not_reached("d.zip");
    screen.passes(HELD);
    set(&mut screen, true);
    screen.passes(HELD);
    assert!(system.notes().is_empty());

    screen.finishes("e.zip");
    screen.batch_ends();
    assert_eq!(system.notes().len(), 1);
}

#[gpui::test]
fn nothing_is_said_of_what_ended_before_the_start(cx: &mut TestAppContext) {
    let ground = Ground::new("notices-start");
    let config = config(&ground);
    {
        // The run before this one.
        let _runtime = ground.runtime.enter();
        ground.server.add_file("/a.zip", 2000, "\"v1\"");
        let core = Core::start(config.clone()).unwrap();
        let link = ground.server.url_for("/a.zip");
        let id = wait_for(core.add(AddRequest::new(link)), PATIENCE)
            .unwrap()
            .unwrap();
        crate::testing::wait_until("the download", || {
            let jobs = wait_for(core.list(), PATIENCE).unwrap().unwrap();
            jobs.iter()
                .any(|job| job.id == id && job.state == JobState::Completed)
        });
        wait_for(core.shutdown(), PATIENCE).unwrap().unwrap();
    }
    let mut screen = open_on(ground, config, cx);
    screen.keep(|_| {});
    let system = screen.notice();
    screen.leave();
    screen.until("the list", |view| view.order().len() == 1);
    screen.passes(HELD);
    assert!(system.notes().is_empty());
}

#[gpui::test]
fn one_that_waits_for_the_network_has_not_failed(cx: &mut TestAppContext) {
    let (mut screen, system) = behind("notices-network", cx);
    let waits = screen.is_not_reached("a.zip");
    let gone = screen.is_not_reached("b.zip");
    let tried_again = screen.is_not_reached("c.zip");
    screen.batch_ends();
    assert!(system.notes().is_empty());

    // The core has found that the network is down.
    let mut job = screen.job(waits);
    job.details.waits_for_network = true;
    screen.change(CoreEvent::Changed(job));
    screen.change(CoreEvent::Removed(gone));
    screen.becomes(tried_again, JobState::Downloading);
    screen.passes(HELD + OVER);
    assert!(system.notes().is_empty());

    // It was the server after all.
    let failed = screen.is_not_reached("d.zip");
    screen.passes(HELD);
    screen.batch_ends();
    let why = format!("Failed · {}", screen.sentence(failed));
    assert_eq!(system.notes(), [["d.zip".to_owned(), why]]);
}

#[gpui::test]
fn a_click_shows_the_window(cx: &mut TestAppContext) {
    let (mut screen, system) = behind("notices-click", cx);
    system.is_active.set(Some(false));
    screen.finishes("a.zip");
    screen.batch_ends();
    assert_eq!(system.notes().len(), 1);
    let is_in_front = |screen: &mut Screen| screen.app(crate::tray::is_in_front);
    screen.passes(Duration::from_secs(10));
    assert!(!is_in_front(&mut screen));
    system.is_active.set(Some(true));
    screen.passes(Duration::from_secs(3));
    assert!(is_in_front(&mut screen));

    // Not without a notification.
    system.is_active.set(Some(false));
    screen.leave();
    system.is_active.set(Some(true));
    screen.batch_ends();
    assert!(!is_in_front(&mut screen));
}

/// The user has closed the window, and the app stays the active one until they
/// go to another.
#[gpui::test]
fn a_click_shows_the_window_also_after_the_app_was_the_active_one(cx: &mut TestAppContext) {
    let (mut screen, system) = app("notices-click-late", cx);
    system.is_active.set(Some(true));
    screen.show("a.zip", JobState::Downloading);
    // In a test, gpui goes on to name a window as the active one that is gone.
    screen.leave();
    screen.close();
    assert!(screen.is_hidden());
    assert_eq!(system.titles(), ["All Media Downloader is still running"]);
    // That it is active is no click for as long as it has been so all along.
    screen.passes(Duration::from_secs(5));
    assert!(screen.is_hidden());
    system.is_active.set(Some(false));
    screen.passes(Duration::from_secs(5));
    assert!(screen.is_hidden());
    system.is_active.set(Some(true));
    screen.passes(Duration::from_secs(5));
    assert!(!screen.is_hidden());
}

#[gpui::test]
fn the_setting_says_why_nothing_is_shown(cx: &mut TestAppContext) {
    let (mut screen, system) = behind("notices-none", cx);
    let mut why = |answer| {
        *system.answer.borrow_mut() = answer;
        screen.app(|cx| notices::why_none(cx).map(|why| why.to_string()))
    };
    assert_eq!(why(None), None);
    assert_eq!(why(Some(Ok(()))), None);
    let reasons = [
        Unavailable::NotAllowed,
        Unavailable::NoBundle,
        Unavailable::System("Error 7 of the daemon".to_owned()),
    ];
    let said = reasons.map(|reason| why(Some(Err(reason))).unwrap());
    assert!(
        said.iter().all(|text| !text.contains("Error 7")),
        "{said:?}"
    );
    assert!(said[0] != said[1] && said[1] != said[2] && said[0] != said[2]);
}

// ---- awake -------------------------------------------------------------------

#[gpui::test]
fn the_computer_is_awake_while_something_comes_in(cx: &mut TestAppContext) {
    let mut screen = open("notices-awake", cx);
    screen.keep(|_| {});
    let system = screen.notice();
    let paused = screen.show("a.zip", JobState::Paused);
    let queued = screen.show("b.zip", JobState::Queued);
    assert_eq!(system.awake.get(), [0, 0]);

    // One guard for all of them, and for as long as the last one needs.
    screen.becomes(queued, JobState::Probing);
    screen.becomes(queued, JobState::Downloading);
    screen.becomes(paused, JobState::Downloading);
    screen.becomes(queued, JobState::Paused);
    assert_eq!(system.awake.get(), [1, 1]);
    screen.becomes(paused, JobState::Finalizing);
    assert_eq!(system.awake.get(), [1, 1]);
    screen.becomes(paused, JobState::Completed);
    assert_eq!(system.awake.get(), [0, 1]);

    // Whatever the user wants to be told, and wherever the window is.
    screen.leave();
    screen.becomes(queued, JobState::Downloading);
    assert_eq!(system.awake.get(), [1, 2]);
    screen.change(CoreEvent::Removed(queued));
    assert_eq!(system.awake.get(), [0, 2]);
}

#[gpui::test]
fn the_computer_may_sleep_when_the_app_has_quit(cx: &mut TestAppContext) {
    let mut screen = open("notices-asleep", cx);
    screen.keep(|_| {});
    let system = screen.notice();
    let id = screen.show("a.zip", JobState::Downloading);
    assert_eq!(system.awake.get(), [1, 1]);
    screen.end();
    assert_eq!(system.awake.get(), [0, 1]);
    // What still comes from the core changes nothing.
    screen.becomes(id, JobState::Finalizing);
    assert_eq!(system.awake.get(), [0, 1]);
}

// ---- files --------------------------------------------------------------------

impl Screen<'_> {
    fn when_done(&mut self, then: WhenDone) {
        let core = self.read(|view| view.core.clone());
        wait_for(core.change_setting(Change::WhenDone(then)), PATIENCE)
            .unwrap()
            .unwrap();
    }

    /// Downloads all of these, one or many at a time, until each has its file.
    fn finish_all(&mut self, paths: &[&str]) -> Vec<PathBuf> {
        let core = self.read(|view| view.core.clone());
        let ids = paths.iter().map(|path| {
            self.server.add_file(path, 2000, "\"v1\"");
            let link = self.server.url_for(path);
            wait_for(core.add(AddRequest::new(link)), PATIENCE)
                .unwrap()
                .unwrap()
        });
        let ids: Vec<JobId> = ids.collect();
        let is_done = |view: &MainView, id: JobId| {
            let row = view.list.get(id);
            row.is_some_and(|row| row.job.state == JobState::Completed)
        };
        self.until("the files", |view| ids.iter().all(|id| is_done(view, *id)));
        self.a_while();
        let file = |id: &JobId| self.job(*id).dest.unwrap();
        ids.iter().map(file).collect()
    }
}

#[gpui::test]
fn a_finished_file_is_opened_or_shown_once(cx: &mut TestAppContext) {
    let mut screen = open("notices-act", cx);
    let system = screen.notice();
    screen.finish_all(&["/nothing.pdf"]);
    screen.passes(OVER);

    screen.when_done(WhenDone::Show);
    let shown = screen.finish_all(&["/shown.pdf"]);
    screen.passes(OVER);
    assert!(system.opened().is_empty());
    assert_eq!(system.revealed(), shown);

    screen.when_done(WhenDone::Open);
    let opened = screen.finish_all(&["/opened.pdf"]);
    // There is nothing to wait for.
    assert_eq!(system.opened(), opened);
    let program = screen.finish_all(&["/program.exe"]);
    assert_eq!(system.revealed(), program);
    screen.passes(HELD);
    assert!(system.opened().is_empty() && system.revealed().is_empty());
}

#[gpui::test]
fn many_finished_together_show_their_folder_once(cx: &mut TestAppContext) {
    let mut screen = open("notices-many", cx);
    let system = screen.notice();
    screen.when_done(WhenDone::Open);
    // This one goes on, so there may always be another.
    let runs = screen.show("runs.bin", JobState::Downloading);
    let files = screen.finish_all(&["/1.pdf", "/2.pdf", "/3.pdf", "/4.pdf"]);
    assert!(system.revealed.borrow().is_empty());
    screen.passes(OVER);
    assert!(system.opened().is_empty());
    let revealed = system.revealed();
    assert!(
        revealed.len() == 1 && files.contains(&revealed[0]),
        "{revealed:?}"
    );

    // One that ends by itself is not kept waiting for the one that goes on.
    let file = screen.finish_all(&["/5.pdf"]);
    screen.passes(OVER);
    assert_eq!(system.opened(), file);
    screen.change(CoreEvent::Removed(runs));
}

// ---- when everything has finished ------------------------------------------------

const SECOND: Duration = Duration::from_secs(1);

impl Screen<'_> {
    fn when_all_done(&mut self, then: WhenAllDone) {
        wait_for(
            self.core().change_setting(Change::WhenAllDone(then)),
            PATIENCE,
        )
        .unwrap()
        .unwrap();
        self.until("the setting", |view| view.settings.when_all_done == then);
    }

    /// The title and the text of the question before the computer goes off.
    fn asks_about_the_end(&mut self) -> Option<[String; 2]> {
        let dialog = self.app(|cx| notices::dialog(cx))?;
        Some(dialog.read_with(self.cx, |dialog, _| {
            [dialog.title(), dialog.body()].map(str::to_owned)
        }))
    }

    pub(super) fn until_the_end_is_asked(&mut self) {
        let end = Instant::now() + PATIENCE;
        while self.asks_about_the_end().is_none() {
            assert!(Instant::now() < end, "timed out waiting for the question");
            self.a_while();
        }
    }

    pub(super) fn cancel_the_end(&mut self) {
        self.click("dialog cancel");
        self.passes(SECOND);
        assert_eq!(self.asks_about_the_end(), None);
    }

    /// A file of the server whose download does not end before the gate opens.
    fn hold(&mut self, path: &str) -> Gate {
        self.server.add_file(path, 64 << 10, "\"v1\"");
        self.server.hold(path, 16 << 10)
    }

    /// Adds such a download, and waits until it runs.
    fn begin_download(&mut self, path: &str) -> (JobId, Gate) {
        let gate = self.hold(path);
        let link = self.server.url_for(path);
        let id = wait_for(self.core().add(AddRequest::new(link)), PATIENCE)
            .unwrap()
            .unwrap();
        self.until("the download", |view| {
            let row = view.list.get(id);
            row.is_some_and(|row| row.job.state == JobState::Downloading)
        });
        (id, gate)
    }

    fn has_stopped(&self) -> bool {
        wait_for(self.core().list(), PATIENCE).unwrap().is_err()
    }
}

impl Screen<'_> {
    /// Waits until this was done since the last time. The core answers from
    /// threads of its own, and is asked before the save.
    fn until_done(&mut self, system: &StandIn, done: &[&str]) {
        let end = Instant::now() + PATIENCE;
        while system.done.borrow().len() < done.len() {
            assert!(Instant::now() < end, "timed out waiting for {done:?}");
            self.cx.run_until_parked();
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(system.done(), done);
    }

    /// Waits until everything is saved, and the save held.
    fn until_held(&mut self, system: &StandIn) {
        let end = Instant::now() + PATIENCE;
        while system.holds_save.borrow().is_some() {
            assert!(Instant::now() < end, "timed out waiting for the save");
            self.cx.run_until_parked();
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl StandIn {
    fn done(&self) -> Vec<String> {
        self.done.take()
    }
}

/// The app as it is when it runs, so that its window can go and come back.
fn app<'a>(name: &str, cx: &'a mut TestAppContext) -> (Screen<'a>, Rc<StandIn>) {
    app_on(Ground::new(name), cx)
}

fn app_on(ground: Ground, cx: &mut TestAppContext) -> (Screen<'_>, Rc<StandIn>) {
    let config = config(&ground);
    let mut screen = start(ground, config, cx).screen;
    screen.keep(|_| {});
    let system = screen.notice();
    (screen, system)
}

/// An app whose last download has just ended, with this to follow.
fn ended<'a>(
    name: &str,
    then: WhenAllDone,
    cx: &'a mut TestAppContext,
) -> (Screen<'a>, Rc<StandIn>) {
    ended_on(Ground::new(name), then, cx)
}

fn ended_on(
    ground: Ground,
    then: WhenAllDone,
    cx: &mut TestAppContext,
) -> (Screen<'_>, Rc<StandIn>) {
    let (mut screen, system) = app_on(ground, cx);
    screen.when_all_done(then);
    screen.download("/last.bin", 2000, JobState::Completed);
    screen.until_the_end_is_asked();
    (screen, system)
}

/// The two of them, and what the question about them says.
fn sleep(left: &str) -> [String; 2] {
    let text = format!("Everything has finished. The computer goes to sleep in {left}.");
    ["Put the computer to sleep?".to_owned(), text]
}

fn shut_down(left: &str) -> [String; 2] {
    let text = format!("Everything has finished. The computer shuts down in {left}.");
    ["Shut down the computer?".to_owned(), text]
}

#[gpui::test]
fn the_computer_sleeps_after_sixty_seconds_and_the_save(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-sleep", WhenAllDone::Sleep, cx);
    assert_eq!(screen.asks_about_the_end(), Some(sleep("60 seconds")));
    // It stays awake until then.
    assert_eq!(system.awake.get()[0], 1);
    screen.passes(SECOND);
    assert_eq!(screen.asks_about_the_end(), Some(sleep("59 seconds")));
    screen.passes(SECOND * 58);
    assert_eq!(screen.asks_about_the_end(), Some(sleep("1 second")));
    screen.passes(SECOND - Duration::from_millis(1));
    assert!(system.done().is_empty() && !screen.has_stopped());

    screen.passes(Duration::from_millis(1));
    screen.until_done(&system, &["saved", "Sleep", "quit"]);
    assert!(screen.has_stopped());
    assert_eq!(screen.asks_about_the_end(), None);
    assert_eq!(system.awake.get()[0], 0);
    screen.passes(SECOND * 600);
    assert!(system.done().is_empty());
}

#[gpui::test]
fn the_button_does_it_at_once_and_only_once(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-now", WhenAllDone::ShutDown, cx);
    assert_eq!(screen.asks_about_the_end(), Some(shut_down("60 seconds")));
    let at = screen.place("dialog action").center();
    crate::testing::double_click(at, screen.cx);
    screen.cx.run_until_parked();
    screen.until_done(&system, &["saved", "ShutDown", "quit"]);
    screen.passes(SECOND * 600);
    assert!(system.done().is_empty());
}

#[gpui::test]
fn return_is_no_yes_to_a_question_that_nobody_expects(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-return", WhenAllDone::Sleep, cx);
    // The user was typing a link.
    screen.keys("a enter");
    assert!(system.done().is_empty() && screen.asks_about_the_end().is_some());
    // Nor does anything behind it hear the keys.
    screen.keys("secondary-l b");
    assert_eq!(screen.typed(), "");
    screen.keys("tab enter");
    screen.until_done(&system, &["saved", "Sleep", "quit"]);
}

#[gpui::test]
fn cancel_and_escape_leave_the_computer_as_it_is(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-cancel", WhenAllDone::Sleep, cx);
    screen.passes(SECOND * 30);
    screen.cancel_the_end();
    assert_eq!(system.awake.get()[0], 0);
    screen.passes(SECOND * 600);
    assert!(system.done().is_empty() && !screen.has_stopped());

    // The next time everything has finished it asks again, from the start.
    screen.download("/next.bin", 2000, JobState::Completed);
    screen.until_the_end_is_asked();
    assert_eq!(screen.asks_about_the_end(), Some(sleep("60 seconds")));
    screen.keys("escape");
    screen.passes(SECOND * 600);
    assert_eq!(screen.asks_about_the_end(), None);
    assert!(system.done().is_empty() && !screen.has_stopped());
}

/// A link of another program. Only the core knows of it, and says so.
#[gpui::test]
fn a_new_link_takes_the_question_back(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-link", WhenAllDone::Sleep, cx);
    screen.passes(SECOND * 59);
    // It can't end, or everything would have finished once more.
    let (id, _gate) = screen.begin_download("/more.bin");
    assert_eq!(screen.asks_about_the_end(), None);
    screen.passes(SECOND * 600);
    assert!(system.done().is_empty() && !screen.has_stopped());

    // Stopping it is no end.
    wait_for(screen.core().pause(id), PATIENCE)
        .unwrap()
        .unwrap();
    screen.until("the pause", |view| {
        view.list.get(id).unwrap().job.state == JobState::Paused
    });
    screen.a_while();
    assert_eq!(screen.asks_about_the_end(), None);
}

/// The core has nothing to say about any of these: it refuses them. So they
/// show that nobody waits for its word.
#[gpui::test]
fn what_the_user_has_go_on_is_an_answer_at_once(cx: &mut TestAppContext) {
    type Way = fn(&mut MainView, JobId, &mut Context<MainView>);
    let ways: [(&str, Way); 7] = [
        ("a link", |view, _, cx| {
            view.add_links("no-link", false, cx);
        }),
        ("a file", |view, _, cx| {
            view.add_files(vec!["/nowhere/a.torrent".into()], cx);
        }),
        ("one is resumed", |view, id, cx| {
            view.resume_each(vec![id], cx);
        }),
        ("all are resumed", |view, _, cx| view.resume_all(cx)),
        ("one starts now", |view, id, cx| {
            view.start_now(vec![id], cx);
        }),
        ("a fresh link is wanted", |view, id, cx| {
            view.get_fresh_link(&[id], cx);
        }),
        ("a link is offered", |view, _, cx| {
            let offered = ["https://files.test/a.zip".to_owned()];
            let window = view.window.unwrap();
            let view = cx.entity();
            cx.defer(move |cx| {
                let offer = |_: gpui::AnyView, window: &mut Window, cx: &mut App| {
                    view.update(cx, |view, cx| view.offer_links(&offered, window, cx));
                };
                window.update(cx, offer).unwrap();
            });
        }),
    ];
    let (mut screen, system) = app("end-ways", cx);
    screen.when_all_done(WhenAllDone::Sleep);
    let id = screen.show_expired("old.zip", FailureKind::LinkExpired, Some(true));
    for (at, (what, way)) in ways.into_iter().enumerate() {
        let path = format!("/{at}.bin");
        screen.download(&path, 2000, JobState::Completed);
        screen.until_the_end_is_asked();
        screen.passes(SECOND * 59);
        let view = screen.view.clone();
        view.update(screen.cx, |view, cx| way(view, id, cx));
        screen.passes(SECOND * 2);
        assert_eq!(screen.asks_about_the_end(), None, "{what}");
        assert!(system.done().is_empty() && !screen.has_stopped(), "{what}");
        assert_eq!(system.awake.get()[0], 0, "{what}");
    }
}

/// The links go to a core that never answers, as one that is busy for long. So
/// nobody waits for its word, neither on this link nor on the one before.
#[gpui::test]
fn a_link_that_the_system_opens_is_an_answer_at_once(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-opened", WhenAllDone::Sleep, cx);
    let (opens, opened) = unbounded_channel();
    // It runs only while this thread waits for it.
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let config = CoreConfig::new(&screen.folders.0.downloads);
    let silent = runtime.block_on(Core::spawn(config)).unwrap();
    screen.app(|cx| open_links::serve(Vec::new(), opened, silent, cx));
    screen.passes(SECOND * 58);
    // Who only looks has not answered.
    opens.send(vec!["allmedia:".to_owned()]).unwrap();
    screen.passes(SECOND);
    assert_eq!(screen.asks_about_the_end(), Some(sleep("1 second")));
    opens
        .send(vec!["https://files.test/a.zip".to_owned()])
        .unwrap();
    screen.cx.run_until_parked();
    assert_eq!(screen.asks_about_the_end(), None);
    screen.passes(SECOND * 2);
    assert!(system.done().is_empty() && !screen.has_stopped());
}

/// The core has the link, and its word has not been heard yet when the time is
/// up.
#[gpui::test]
fn a_link_that_the_core_has_in_time_keeps_it_going(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-in-time", WhenAllDone::ShutDown, cx);
    let gate = screen.hold("/more.bin");
    let (core, link) = (screen.core(), screen.server.url_for("/more.bin"));
    // Nothing else gets its turn between the two.
    screen.app(|cx| {
        wait_for(core.add(AddRequest::new(link)), PATIENCE)
            .unwrap()
            .unwrap();
        let dialog = notices::dialog(cx).unwrap();
        dialog.update(cx, |_, cx| {
            cx.emit(DialogEvent::Confirmed { option: false });
        });
    });
    screen.a_while();
    // The core has not even stopped, so the download goes on.
    assert!(system.done().is_empty() && !screen.has_stopped());
    screen.passes(SECOND * 120);
    assert!(system.done().is_empty());
    assert_eq!(screen.asks_about_the_end(), None);

    // The next time it is asked anew.
    gate.open();
    screen.until_the_end_is_asked();
    screen.passes(SECOND * 60);
    screen.until_done(&system, &["saved", "ShutDown", "quit"]);
}

/// The same, but the window does not hear the core's word at all. So the core
/// itself is asked, and that before it is stopped.
#[gpui::test]
fn a_link_that_only_the_core_knows_of_keeps_it_going(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-unheard", WhenAllDone::ShutDown, cx);
    screen.hears_nothing();
    let gate = screen.hold("/more.bin");
    let link = screen.server.url_for("/more.bin");
    wait_for(screen.core().add(AddRequest::new(link)), PATIENCE)
        .unwrap()
        .unwrap();
    screen.passes(SECOND * 60);
    let end = Instant::now() + PATIENCE;
    while screen.app(|cx| notices::counts_down(cx)) {
        assert!(Instant::now() < end, "timed out waiting for the answer");
        thread::sleep(Duration::from_millis(5));
    }
    screen.a_while();
    assert!(system.done().is_empty() && !screen.has_stopped());
    drop(gate);
}

/// Nobody could do more for it: the core has stopped by then.
const SOMETHING_NEW: &str = "There is something new to do, so the computer stays on.";
const CHANGED: &str =
    "The setting “When everything has finished” was changed, so the computer stays on.";

impl Screen<'_> {
    /// From now on the core's word does not get through to the window, as when
    /// it has not had its turn yet.
    fn hears_nothing(&mut self) {
        self.view
            .update(self.cx, |view, _| view._events = Task::ready(()));
    }

    /// The app says why the computer stays on, and can only be left.
    fn stays_on(&mut self, system: &StandIn, why: &str) {
        self.until_done(system, &["saved"]);
        let told = self.told();
        assert!(told.iter().any(|told| told.starts_with(why)), "{told:?}");
        assert_eq!(system.awake.get()[0], 0);
        self.passes(SECOND * 600);
        assert!(system.done().is_empty() && self.asks_about_the_end().is_none());
        // Without the core there is nothing to go on with.
        self.close();
        assert!(!self.is_hidden());
        self.click("toast action");
        assert_eq!(system.done(), ["quit"]);
    }
}

/// The app at the end of its countdown. This is done to the core once the save
/// is asked for, before the core stops for it.
fn during_the_save<'a>(
    name: &str,
    hears: bool,
    what: impl AsyncFnOnce(CoreHandle, String) + 'static,
    cx: &'a mut TestAppContext,
) -> (Screen<'a>, Rc<StandIn>, Gate) {
    let (mut screen, system) = ended(name, WhenAllDone::ShutDown, cx);
    if !hears {
        screen.hears_nothing();
    }
    let gate = screen.hold("/more.bin");
    let (core, link) = (screen.core(), screen.server.url_for("/more.bin"));
    *system.before_save.borrow_mut() = Some(Box::new(move || {
        wait_for(what(core, link.into()), PATIENCE).unwrap();
    }));
    screen.passes(SECOND * 60);
    (screen, system, gate)
}

async fn adds(core: CoreHandle, link: String) {
    core.add(AddRequest::new(link)).await.unwrap();
}

async fn wants_nothing(core: CoreHandle, _: String) {
    let nothing = Change::WhenAllDone(WhenAllDone::Nothing);
    core.change_setting(nothing).await.unwrap();
}

#[gpui::test]
fn a_link_that_comes_during_the_save_keeps_the_computer_on(cx: &mut TestAppContext) {
    let (mut screen, system, _gate) = during_the_save("end-saving", true, adds, cx);
    screen.stays_on(&system, SOMETHING_NEW);
}

/// What the core has told is looked for right before the act, whether or not
/// the window has heard it by then.
#[gpui::test]
fn a_link_during_the_save_counts_also_unheard(cx: &mut TestAppContext) {
    let (mut screen, system, _gate) = during_the_save("end-deaf", false, adds, cx);
    screen.stays_on(&system, SOMETHING_NEW);
}

#[gpui::test]
fn another_wish_during_the_save_keeps_the_computer_on(cx: &mut TestAppContext) {
    let (mut screen, system, _gate) = during_the_save("end-wish", true, wants_nothing, cx);
    screen.stays_on(&system, CHANGED);
}

#[gpui::test]
fn another_wish_during_the_save_counts_also_unheard(cx: &mut TestAppContext) {
    let (mut screen, system, _gate) = during_the_save("end-wish-deaf", false, wants_nothing, cx);
    screen.stays_on(&system, CHANGED);
}

#[gpui::test]
fn what_the_user_does_during_the_save_keeps_the_computer_on(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-saved", WhenAllDone::Sleep, cx);
    let (saved, held) = oneshot::channel();
    *system.holds_save.borrow_mut() = Some(held);
    screen.passes(SECOND * 60);
    screen.until_held(&system);
    assert!(system.done().is_empty() && screen.has_stopped());
    // It does not go to sleep by itself in the middle of it.
    assert_eq!(system.awake.get()[0], 1);
    screen.copy("https://files.test/a.zip");
    let view = screen.view.clone();
    view.update(screen.cx, |view, cx| view.add_from_clipboard(cx));
    saved.send(()).unwrap();
    screen.cx.run_until_parked();
    screen.stays_on(&system, SOMETHING_NEW);
}

#[gpui::test]
fn another_wish_takes_the_question_back(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-setting", WhenAllDone::Sleep, cx);
    screen.when_all_done(WhenAllDone::Nothing);
    assert_eq!(screen.asks_about_the_end(), None);
    screen.passes(SECOND * 600);
    assert!(system.done().is_empty());

    // With nothing to follow, nothing is asked.
    screen.download("/next.bin", 2000, JobState::Completed);
    screen.a_while();
    assert_eq!(screen.asks_about_the_end(), None);
}

#[gpui::test]
fn who_quits_wants_nothing_else(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-quit", WhenAllDone::ShutDown, cx);
    let last_save = Arc::new(LastSave::new(screen.core(), QUIT_WAIT));
    screen.app(|cx| crate::quit(last_save, cx));
    screen.passes(SECOND * 600);
    assert!(screen.has_stopped() && system.done().is_empty());
}

#[gpui::test]
fn the_window_comes_to_ask(cx: &mut TestAppContext) {
    let (mut screen, system) = app("end-hidden", cx);
    screen.when_all_done(WhenAllDone::Sleep);
    let (id, gate) = screen.begin_download("/last.bin");
    screen.close();
    assert!(screen.is_hidden());
    gate.open();
    screen.until("the end", |view| {
        view.list.get(id).unwrap().job.state == JobState::Completed
    });
    screen.until_the_end_is_asked();
    screen.follow();
    assert_eq!(screen.asks_about_the_end(), Some(sleep("60 seconds")));
    screen.passes(SECOND * 10);

    // Closing it is no answer, though there is nothing to go on with.
    screen.close();
    assert!(screen.is_hidden() && !screen.has_stopped());
    assert_eq!(screen.asks_about_the_end(), None);
    screen.passes(SECOND * 10);
    screen.show_again();
    assert_eq!(screen.asks_about_the_end(), Some(sleep("40 seconds")));
    screen.keys("escape");
    screen.passes(SECOND * 600);
    assert!(system.done().is_empty());
}

#[gpui::test]
fn the_computer_sleeps_also_without_the_window(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-closed", WhenAllDone::Sleep, cx);
    screen.close();
    assert!(screen.is_hidden());
    screen.passes(SECOND * 60);
    screen.until_done(&system, &["saved", "Sleep", "quit"]);
}

#[gpui::test]
fn the_window_stays_where_nobody_could_get_it_back(cx: &mut TestAppContext) {
    let mut screen = open("end-reach", cx);
    screen.keep_out_of_reach();
    let system = screen.notice();
    screen.when_all_done(WhenAllDone::Sleep);
    screen.download("/last.bin", 2000, JobState::Completed);
    screen.until_the_end_is_asked();
    screen.close();
    assert!(!screen.is_hidden());
    assert_eq!(screen.asks_about_the_end(), Some(sleep("60 seconds")));
    screen.passes(SECOND * 60);
    screen.until_done(&system, &["saved", "Sleep", "quit"]);
}

#[gpui::test]
fn a_system_that_refuses_is_quoted(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-refused", WhenAllDone::ShutDown, cx);
    system.cant_end.set(Some("Not authorized. (-1743)"));
    screen.close();
    screen.passes(SECOND * 60);
    // It is there to say so, and the user decides what comes next.
    screen.until_done(&system, &["saved", "ShutDown"]);
    screen.follow();
    let why = "Couldn’t shut down the computer. Not authorized. (-1743)";
    assert_eq!(screen.told().last().unwrap(), why);
    // Its button is the one that was drawn last.
    screen.click("toast action");
    assert_eq!(system.done(), ["quit"]);
}

const NOT_SAVED: &str = "Couldn’t save every download, so the computer stays on.";

/// The core does not answer.
#[gpui::test]
fn without_the_save_the_computer_stays_on(cx: &mut TestAppContext) {
    let (mut screen, system) = ended("end-unsaved", WhenAllDone::ShutDown, cx);
    system.cant_save.set(true);
    screen.passes(SECOND * 60);
    screen.until_done(&system, &["saved"]);
    assert_eq!(screen.told(), [NOT_SAVED]);
}

/// The core stops as it should, and says that it could not save everything.
#[gpui::test]
fn on_a_full_disk_the_computer_stays_on(cx: &mut TestAppContext) {
    let ground = Ground::new("end-full-disk");
    std::fs::write(config(&ground).database.unwrap(), REFUSES_CHANGES).unwrap();
    let (mut screen, system) = ended_on(ground, WhenAllDone::Sleep, cx);
    screen.passes(SECOND * 60);
    screen.until_done(&system, &["saved"]);
    assert!(screen.has_stopped());
    assert!(screen.told().iter().any(|told| told == NOT_SAVED));
    assert_eq!(system.awake.get()[0], 0);
    screen.passes(SECOND * 600);
    assert!(system.done().is_empty());
}
