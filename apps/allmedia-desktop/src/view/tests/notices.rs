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
    settings::{Change, WhenDone},
};
use allmedia_notify::{Note, Unavailable};
use gpui::App;

use super::{settings::config, *};
use crate::notices::{self, Setup, System};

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
        let (view, setup) = (
            self.view.clone(),
            Setup {
                system: system.clone(),
            },
        );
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
    let ground = Ground::new("notices-off");
    let config = config(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.keep(|_| {});
    let system = screen.notice();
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
