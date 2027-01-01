//! The settings window in the app: over a real core, with the main window
//! beside it, and again after the app has been started anew.

use std::{cell::RefCell, collections::HashMap, fs, rc::Rc, sync::Arc};

use allmedia_core::{
    GoesTo, Settings,
    settings::{
        AskQuality, Change, Field, Limit, OnClose, Quality, RatioLimit, Slot,
        ThemeChoice as Theming, Time, TimeLimit, WhenAllDone, WhenDone,
    },
};
use gpui::{KeyUpEvent, Keystroke, Task, WindowAppearance};
use tokio::sync::oneshot;

#[cfg(unix)]
use super::super::needs::tests::only;
use super::{super::*, choosing::Site, *};
use crate::{
    browsers::{self, Browser, Browsers, Machine},
    clipboard::tests::watch_the_one_of_tests,
    cookies::tests::{VALID, cookies_txt},
    quit::{LastSave, QUIT_WAIT},
    settings::{
        Ffmpeg, NOT_BUILT, PickPath, Row, SettingsView, Update, WAITING, ffmpeg::FfmpegState,
    },
    settings_window::{self, Setup},
    theme::{SETTINGS_DEFAULT, SETTINGS_MIN, Theme},
    title_bar::tests::take_notes,
};

mod cookies;
mod folders;

/// The app: both windows, and what the system would do for them.
pub(super) struct Desk<'a> {
    pub(super) screen: Screen<'a>,
    /// What the next picker answers. Nothing is the user closing it.
    picks: Rc<RefCell<Option<PathBuf>>>,
    /// What was opened with the system.
    opened: Rc<RefCell<Vec<PathBuf>>>,
    held: Held,
}

/// The folders whose next look ends only when the test says so.
type Held = Rc<RefCell<HashMap<PathBuf, oneshot::Receiver<()>>>>;

/// The settings window.
pub(super) struct Pane {
    pub(super) view: Entity<SettingsView>,
    pub(super) cx: VisualTestContext,
}

/// The settings are kept, and no ffmpeg of this machine is found.
pub(super) fn config(ground: &Ground) -> CoreConfig {
    let paths = &ground.folders.0;
    let mut config = CoreConfig::new(&paths.downloads);
    config.database = Some(paths.data.join("amd.sqlite3"));
    config.ffmpeg_folders = Some(vec![paths.data.join("programs")]);
    config
}

pub(super) fn start<'a>(
    ground: Ground,
    config: CoreConfig,
    cx: &'a mut TestAppContext,
) -> Desk<'a> {
    let mut screen = open_on(ground, config, cx);
    screen.until("the list", |view| {
        !matches!(view.list.area(Filter::All), Area::Blank)
    });
    let picks: Rc<RefCell<Option<PathBuf>>> = Rc::default();
    let opened: Rc<RefCell<Vec<PathBuf>>> = Rc::default();
    let held = Held::default();
    let pick_path: PickPath = Rc::new({
        let picks = picks.clone();
        move |_, _, _| Task::ready(picks.take())
    });
    let data = screen.folders.0.data.clone();
    let machine = Machine::under(data.join("computer"));
    let programs = data.join("programs");
    let setup = Setup {
        core: screen.core(),
        browsers: browsers::Setup {
            host: browsers::Host::beside(&programs, machine.root()),
            machine,
            folders: browsers::Folders::of(&programs),
            ..browsers::Setup::here(Browsers::of(&data))
        },
        cookies: screen.read(|view| view.logins.saved.clone()),
        font: ".SystemUIFont",
        data: screen.folders.0.data.clone(),
        downloads: screen.read(|view| view.downloads.clone()),
        forced: ThemeChoice::System,
        pick_path: pick_path.clone(),
        open_path: Rc::new({
            let opened = opened.clone();
            move |path, _| opened.borrow_mut().push(path.to_owned())
        }),
        try_folder: Rc::new({
            let held = held.clone();
            let look = settings_window::try_folder();
            move |folder, cx| {
                let gate = held.borrow_mut().remove(&folder);
                let look = look(folder, cx);
                cx.spawn(async move |_| {
                    if let Some(gate) = gate {
                        let _ = gate.await;
                    }
                    look.await
                })
            }
        }),
    };
    let now = wait(screen.core().settings()).unwrap();
    let main = screen.view.clone();
    screen.cx.update(|_, cx| {
        settings_window::follow_look(&now, setup.forced, cx);
        settings_window::begin(setup, now, main, cx);
    });
    screen
        .view
        .update(screen.cx, |view, _| view.pick_path = pick_path);
    screen.cx.run_until_parked();
    Desk {
        screen,
        picks,
        opened,
        held,
    }
}

impl Screen<'_> {
    pub(super) fn core(&self) -> CoreHandle {
        self.view.read_with(self.cx, |view, _| view.core.clone())
    }
}

impl Desk<'_> {
    /// Edge is on this computer, for the settings that open from here on.
    fn has_edge(&self) {
        let computer = self.screen.folders.0.data.join("computer");
        Machine::under(computer).add(Browser::Edge);
    }

    /// Lets it read the picked file, until the settings ask about it.
    fn until_asked(&mut self) {
        let end = Instant::now() + PATIENCE;
        loop {
            let pane = self.pane().expect("the settings window");
            let importer = pane.view.read_with(&pane.cx, |view, _| view.importer());
            if importer.unwrap().read_with(&pane.cx, |it, _| it.is_open()) {
                return;
            }
            assert!(Instant::now() < end, "timed out waiting for the question");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets it work until the table has these sites.
    fn until_sites(&mut self, sites: &[&str]) {
        let end = Instant::now() + PATIENCE;
        loop {
            let pane = self.pane().expect("the settings window");
            let shown = pane.cookies();
            if shown.iter().map(|[site, ..]| site).eq(sites) {
                return;
            }
            assert!(Instant::now() < end, "timed out: {shown:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn pane(&mut self) -> Option<Pane> {
        self.screen.cx.run_until_parked();
        let (window, view) = self.screen.cx.update(|_, cx| settings_window::shown(cx))?;
        let cx = VisualTestContext::from_window(window, self.screen.cx);
        Some(Pane { view, cx })
    }

    /// The window at the section of a row, with the nav focused.
    pub(super) fn open_at(&mut self, row: Row) -> Pane {
        self.screen
            .cx
            .update(|_, cx| settings_window::open(Some(row), cx));
        let mut pane = self.pane().expect("the settings window");
        let shown = pane.rows();
        assert!(shown.contains(&row), "{row:?} in {shown:?}");
        pane.cx.simulate_keystrokes("tab");
        pane.click_nav(row);
        pane
    }

    pub(super) fn settings(&self) -> Arc<Settings> {
        wait(self.screen.core().settings()).unwrap()
    }

    /// Lets the app work until the core has this, and the window shows it.
    pub(super) fn until_set(&mut self, what: &str, holds: impl Fn(&Settings) -> bool) {
        let end = Instant::now() + PATIENCE;
        loop {
            self.screen.cx.run_until_parked();
            let shown = self.pane().map(|pane| pane.values());
            let is_shown = match &shown {
                None => true,
                Some(shown) => shown.as_ref().is_some_and(&holds),
            };
            if holds(&self.settings()) && is_shown {
                return;
            }
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}: {shown:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// What is wrong with a row, once that is said.
    fn until_error(&mut self, row: Row) -> String {
        let end = Instant::now() + PATIENCE;
        loop {
            let pane = self.pane().expect("the settings window");
            if let Some(error) = pane.error(row) {
                return error;
            }
            assert!(Instant::now() < end, "timed out waiting for {row:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets it look for ffmpeg, which is not here.
    fn until_not_found(&mut self) {
        self.until_ffmpeg("the look", |state| *state == FfmpegState::NotFound);
    }

    fn until_ffmpeg(&mut self, what: &str, holds: fn(&FfmpegState) -> bool) {
        let end = Instant::now() + PATIENCE;
        while !holds(&self.pane().expect("the settings").ffmpeg().state) {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Leaves the app as its Quit does, and starts it again.
    pub(super) fn quit(self) -> Ground {
        let core = self.screen.core();
        let last_save = Arc::new(LastSave::new(core, QUIT_WAIT));
        self.screen
            .cx
            .update(|_, cx| crate::quit(last_save.clone(), cx));
        self.screen.cx.run_until_parked();
        assert!(last_save.run());
        assert!(
            self.screen
                .cx
                .update(|_, cx| settings_window::shown(cx))
                .is_none(),
            "it goes with the app"
        );
        Ground {
            folders: self.screen.folders,
            server: self.screen.server,
            runtime: self.screen.runtime,
        }
    }
}

impl Pane {
    /// Presses one key after the other. Each has settled before the next.
    pub(super) fn keys(&mut self, keys: &str) {
        for key in keys.split(' ') {
            self.cx.simulate_keystrokes(key);
            let keystroke = Keystroke::parse(key).unwrap();
            self.cx.simulate_event(KeyUpEvent { keystroke });
            self.cx.run_until_parked();
        }
    }

    fn write(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    fn has_no_cookies(&self) -> bool {
        self.view.read_with(&self.cx, |view, cx| {
            view.saved_sites(cx).is_some_and(<[_]>::is_empty)
        })
    }

    /// The table of cookies, as it is read.
    fn cookies(&self) -> Vec<[String; 3]> {
        self.view
            .read_with(&self.cx, |view, cx| view.cookie_lines(cx))
    }

    /// What is wrong in the table of times, or in the dialog of a category.
    fn errors_inside(&self) -> Vec<String> {
        let errors = |view: &SettingsView, cx: &gpui::App| view.errors_inside(cx);
        let errors = self.view.read_with(&self.cx, errors);
        errors.iter().map(ToString::to_string).collect()
    }

    fn close(&mut self) {
        self.cx.simulate_keystrokes("secondary-w");
        self.cx.run_until_parked();
    }

    /// Puts the focus into the nav, from where the first Tab is the first row.
    fn click_nav(&mut self, row: Row) {
        let section = match row {
            Row::Theme | Row::ReduceMotion | Row::OnClose | Row::Notify | Row::WatchClipboard => {
                "nav General"
            }
            Row::SaveTo
            | Row::DownloadsAtOnce
            | Row::Connections
            | Row::WhenDone
            | Row::WhenAllDone
            | Row::ThenRun => "nav Downloads",
            Row::LimitDownload | Row::LimitUpload => "nav Speed",
            Row::AskQuality | Row::DefaultQuality | Row::Ffmpeg => "nav Media",
            Row::Extension | Row::Cookies => "nav Browser",
            Row::TorrentPort
            | Row::SeedRatio
            | Row::SeedTime
            | Row::UploadSlots
            | Row::FindPeers => "nav Torrents",
            Row::Scheduled | Row::Times => "nav Schedule",
            Row::Categories => "nav Categories",
            _ => "nav About",
        };
        let at = self.cx.debug_bounds(section).expect(section).center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    pub(super) fn rows(&self) -> Vec<Row> {
        self.view
            .read_with(&self.cx, |view, _| view.shown_groups().concat())
    }

    /// What it shows, once every change has its answer.
    fn values(&self) -> Option<Settings> {
        self.view
            .read_with(&self.cx, |view, _| view.settled().cloned())
    }

    fn error(&self, row: Row) -> Option<String> {
        self.view
            .read_with(&self.cx, |view, cx| view.error(row, cx))
            .map(|error| error.to_string())
    }

    fn focused(&mut self) -> Option<gpui::FocusHandle> {
        self.cx.update(|window, cx| window.focused(cx))
    }

    fn ffmpeg(&self) -> Ffmpeg {
        self.view
            .read_with(&self.cx, |view, _| view.ffmpeg_shown().clone())
    }
}

// ---- the window ---------------------------------------------------------------

#[gpui::test]
fn the_settings_open_once_and_go_with_the_main_window(cx: &mut TestAppContext) {
    let ground = Ground::new("set-open");
    let config = config(&ground);
    let mut desk = start(ground, config, cx);
    let main = desk
        .screen
        .cx
        .update(|window, _| window.window_handle().window_id());
    assert!(desk.pane().is_none());

    desk.screen.keys("secondary-,");
    let pane = desk.pane().expect("the settings window");
    let first = pane.view.entity_id();
    let front = |desk: &mut Desk| {
        desk.screen
            .cx
            .update(|_, cx| cx.active_window().map(|window| window.window_id()))
    };
    assert_ne!(front(&mut desk), Some(main));
    let settings = front(&mut desk);

    // From the main window again: the same one comes to the front.
    desk.screen.cx.update(|window, _| window.activate_window());
    desk.screen.cx.run_until_parked();
    assert_eq!(front(&mut desk), Some(main));
    desk.screen.keys("secondary-,");
    assert_eq!(front(&mut desk), settings);
    assert_eq!(desk.pane().unwrap().view.entity_id(), first);
    assert_eq!(desk.screen.cx.windows().len(), 2);

    // The toolbar's button does the same.
    desk.pane().unwrap().close();
    assert!(desk.pane().is_none());
    assert_eq!(desk.screen.cx.windows().len(), 1, "the app goes on");
    desk.screen.keys("secondary-l tab enter");
    let mut pane = desk.pane().expect("the settings window");
    // Its own cross.
    assert!(pane.cx.simulate_close());
    assert!(desk.pane().is_none());

    desk.screen
        .cx
        .update(|_, cx| settings_window::open(Some(Row::Ffmpeg), cx));
    let pane = desk.pane().expect("the settings window");
    assert_eq!(
        pane.rows(),
        [Row::AskQuality, Row::DefaultQuality, Row::Ffmpeg]
    );
    // What it is closed by.
    desk.quit();
}

type Section = (&'static str, &'static [(&'static str, Option<Row>)]);

/// Every row of the design (§5.13), by its section and its words. `None`: there
/// is no setting for it so far, so the window has no row that could be hidden.
const DESIGN: [Section; 9] = [
    (
        "General",
        &[
            ("Theme", Some(Row::Theme)),
            ("Density", Some(Row::Density)),
            ("Reduce motion", Some(Row::ReduceMotion)),
            ("When the window is closed", Some(Row::OnClose)),
            ("Tell me when downloads finish or fail", Some(Row::Notify)),
            ("Watch the clipboard for links", Some(Row::WatchClipboard)),
        ],
    ),
    (
        "Downloads",
        &[
            ("Save to", Some(Row::SaveTo)),
            ("Downloads at once", Some(Row::DownloadsAtOnce)),
            ("Connections for each download", Some(Row::Connections)),
            ("When a download finishes", Some(Row::WhenDone)),
            ("When everything has finished", Some(Row::WhenAllDone)),
            ("Then run", Some(Row::ThenRun)),
        ],
    ),
    (
        "Speed",
        &[
            ("Limit download speed", Some(Row::LimitDownload)),
            ("Limit upload speed", Some(Row::LimitUpload)),
        ],
    ),
    (
        "Media",
        &[
            ("Ask for quality", Some(Row::AskQuality)),
            ("Default quality", Some(Row::DefaultQuality)),
            ("Subtitles", Some(Row::Subtitles)),
            ("ffmpeg", Some(Row::Ffmpeg)),
        ],
    ),
    (
        "Browser",
        &[
            ("Extension", Some(Row::Extension)),
            ("Cookies", Some(Row::Cookies)),
        ],
    ),
    (
        "Torrents",
        &[
            ("Port", Some(Row::TorrentPort)),
            ("Stop seeding at ratio", Some(Row::SeedRatio)),
            ("Stop seeding after", Some(Row::SeedTime)),
            ("Upload slots", Some(Row::UploadSlots)),
            ("Find peers without a tracker", Some(Row::FindPeers)),
        ],
    ),
    (
        "Schedule",
        &[
            ("Download only at set times", Some(Row::Scheduled)),
            ("The table of times", Some(Row::Times)),
        ],
    ),
    (
        "Categories",
        &[("The table of categories", Some(Row::Categories))],
    ),
    (
        "About",
        &[
            ("Version", Some(Row::Version)),
            ("Check for updates by itself", Some(Row::CheckUpdates)),
            ("Data", Some(Row::Data)),
            ("Licences", Some(Row::Licences)),
        ],
    ),
];

#[test]
fn every_setting_has_its_row_in_the_design() {
    let rows = || DESIGN.iter().flat_map(|(_, rows)| rows.iter());
    for &field in Field::ALL {
        let row = Row::of(field);
        assert_eq!(rows().filter(|(_, one)| *one == Some(row)).count(), 1);
    }
    // And the list of what is not built holds what has none, and no more.
    let mut unbuilt = Vec::new();
    for (section, rows) in DESIGN {
        let without = rows.iter().filter(|(_, row)| row.is_none());
        unbuilt.extend(without.map(|(words, _)| (section, *words)));
    }
    let listed = NOT_BUILT.iter().map(|(section, words, reason)| {
        assert!(!reason.is_empty());
        (*section, *words)
    });
    assert_eq!(listed.collect::<Vec<_>>(), unbuilt);
}

#[gpui::test]
fn every_row_is_on_the_list_of_what_waits_or_does_something(cx: &mut TestAppContext) {
    let rows = DESIGN.iter().flat_map(|(_, rows)| rows.iter());
    let all: Vec<Row> = rows.filter_map(|(_, row)| *row).collect();
    let ground = Ground::new("set-rows");
    let config = config(&ground);
    let mut desk = start(ground, config, cx);
    desk.has_edge();
    // An app that looks for updates has a row more.
    let update = |_: &mut Window, cx: &mut gpui::App| {
        settings_window::set_update(Update::NotChecked, cx);
    };
    desk.screen.cx.update(update);
    let waits = |row| WAITING.iter().find(|(one, _)| *one == row);
    for row in &all {
        if let Some((_, reason)) = waits(*row) {
            assert!(!reason.is_empty());
            let pane = desk.pane();
            let shown = pane.map(|pane| pane.rows()).unwrap_or_default();
            assert!(!shown.contains(row), "{row:?}");
            continue;
        }
        desk.has_effect(*row);
    }
    let sections = desk
        .pane()
        .unwrap()
        .view
        .read_with(desk.screen.cx, |view, _| view.section_names());
    assert_eq!(
        sections,
        [
            "General",
            "Downloads",
            "Speed",
            "Media",
            "Browser",
            "Torrents",
            "Schedule",
            "Categories",
            "About"
        ]
    );

    // All of it is there when the app is started again.
    let before = desk.settings();
    let ground = desk.quit();
    let other = ground.folders.0.data.join("elsewhere");
    let config = self::config(&ground);
    let mut desk = start(ground, config, cx);
    assert_eq!(desk.settings(), before);
    assert_eq!(desk.screen.read(|view| view.folder.clone()), other);
    assert!(desk.screen.cx.update(|_, cx| cx.global::<ReduceMotion>().0));
    let theme = desk.screen.cx.update(|_, cx| *cx.global::<Theme>());
    assert!(theme == Theme::light());
}

impl Desk<'_> {
    /// Uses a row as a person would, and looks at what comes of it.
    fn has_effect(&mut self, row: Row) {
        let mut pane = self.open_at(row);
        match row {
            Row::Theme => {
                let looks = self.screen.cx.update(|_, cx| take_notes(cx));
                pane.keys("tab right");
                self.until_set("the theme", |now| now.theme == Theming::Light);
                let theme = self.screen.cx.update(|_, cx| *cx.global::<Theme>());
                assert!(theme == Theme::light());
                assert_eq!(*looks.borrow(), [Some(WindowAppearance::Light)]);
            }
            Row::OnClose => {
                self.screen
                    .download("/on.bin", 4 << 20, JobState::Downloading);
                assert!(self.screen.read(MainView::goes_on));
                pane.keys("tab tab tab enter down enter");
                self.until_set("the way out", |now| now.on_close == OnClose::Quit);
                self.screen
                    .until("the change", |view| !MainView::goes_on(view));
                self.remove_all();
            }
            Row::ReduceMotion => {
                assert!(!self.screen.cx.update(|_, cx| cx.global::<ReduceMotion>().0));
                pane.keys("tab tab space");
                self.until_set("less motion", |now| now.reduce_motion);
                assert!(self.screen.cx.update(|_, cx| cx.global::<ReduceMotion>().0));
            }
            Row::WatchClipboard => {
                // Links that are copied are offered from here on.
                assert!(!self.settings().watch_clipboard);
                let reads = self.screen.cx.update(|_, cx| watch_the_one_of_tests(cx));
                pane.keys("tab tab tab tab tab space");
                self.until_set("the clipboard", |now| now.watch_clipboard);
                self.screen.copy("https://a.example/a.zip");
                let end = Instant::now() + PATIENCE;
                while self.screen.read(|view| view.offered.is_none()) {
                    assert!(Instant::now() < end, "nothing is offered");
                    self.screen
                        .cx
                        .executor()
                        .advance_clock(Duration::from_secs(1));
                    self.screen.a_while();
                }
                pane.keys("space");
                self.until_set("the clipboard off", |now| !now.watch_clipboard);
                self.screen.until("the end", |view| view.offered.is_none());
                let before = reads.get();
                self.screen
                    .cx
                    .executor()
                    .advance_clock(Duration::from_secs(60));
                assert!(before > 0 && reads.get() == before);
            }
            Row::Notify => {
                let system = self.screen.notice();
                let told = self.screen.finishes("told.zip");
                self.screen.batch_ends();
                assert_eq!(system.titles(), ["told.zip"]);
                pane.keys("tab tab tab tab space");
                self.until_set("no notifications", |now| !now.notify);
                let not_told = self.screen.finishes("not-told.zip");
                self.screen.batch_ends();
                assert!(system.titles().is_empty());
                for id in [told, not_told] {
                    self.screen.change(CoreEvent::Removed(id));
                }
            }
            Row::Extension => {
                let lines = |pane: &Pane| {
                    let lines = |view: &SettingsView, cx: &gpui::App| view.browser_lines(cx);
                    pane.view.read_with(&pane.cx, lines)
                };
                let end = Instant::now() + PATIENCE;
                while lines(&pane).is_none() {
                    assert!(Instant::now() < end, "the browsers are not found");
                    thread::sleep(Duration::from_millis(5));
                    pane = self.pane().unwrap();
                }
                let line = ["Edge", "Not set up", "Set up…"].map(str::to_owned);
                assert_eq!(lines(&pane).unwrap(), [line]);
                pane.keys("tab space");
                let steps = |pane: &Pane| {
                    let panel = |view: &SettingsView, _: &gpui::App| view.browser_panel();
                    pane.view.read_with(&pane.cx, panel)
                };
                assert!(steps(&pane).is_some());
                pane.keys("escape");
                assert!(steps(&pane).is_none());
            }
            Row::SaveTo => {
                let folder = self.screen.folders.0.data.join("elsewhere");
                self.picks.replace(Some(folder.clone()));
                pane.keys("tab enter");
                self.until_set("the folder", |now| now.save_to.as_ref() == Some(&folder));
                let id = self
                    .screen
                    .download("/small.bin", 2000, JobState::Completed);
                let dest = |view: &MainView| view.list.get(id).unwrap().job.dest.clone();
                assert_eq!(self.screen.read(dest).unwrap().parent(), Some(&*folder));
            }
            Row::DownloadsAtOnce => {
                pane.keys("tab tab 1 tab");
                self.until_set("one at once", |now| now.downloads_at_once == 1);
                self.screen
                    .download("/one.bin", 4 << 20, JobState::Downloading);
                let link = self.screen.server.url_for("/two.bin");
                self.screen.server.add_file("/two.bin", 2000, "\"v1\"");
                let two = wait(self.screen.core().add(AddRequest::new(link))).unwrap();
                self.screen.until("the queue", |view| {
                    let row = view.list.get(two);
                    row.is_some_and(|row| row.job.state == JobState::Queued)
                });
                self.screen.a_while();
                assert!(self.screen.server.state.requests_to("/two.bin").is_empty());
                self.remove_all();
            }
            Row::Connections => {
                pane.keys("tab tab tab 2 enter");
                self.until_set("two connections", |now| now.connections == 2);
                self.screen
                    .download("/wide.bin", 8 << 20, JobState::Downloading);
                self.screen
                    .until("both", |view| view.list.rows()[0].connections == 2);
                self.remove_all();
            }
            Row::LimitDownload => {
                pane.keys("tab space");
                // The number can be set once there is a limit.
                self.until_set("a limit", |now| now.limit_download.on);
                pane.keys("tab 6 4 enter");
                let limit = Limit { on: true, kbs: 64 };
                self.until_set("the limit", |now| now.limit_download == limit);
                self.screen.until("the meter", |view| {
                    view.list.speed_limit() == Some(64 * 1024)
                });
            }
            Row::AskQuality => {
                pane.keys("tab enter down down enter");
                self.until_set("no question", |now| now.ask_quality == AskQuality::Never);
            }
            Row::DefaultQuality => {
                // Best, 2160p, 1440p, 1080p, 720p.
                pane.keys("tab tab enter down down down down enter");
                let quality = Quality::UpTo(720);
                self.until_set("the quality", |now| now.default_quality == quality);
            }
            Row::Ffmpeg => {
                // The one of this machine is hidden, so this is no program.
                let file = self.screen.folders.0.data.join("amd.sqlite3");
                self.picks.replace(Some(file.clone()));
                pane.keys("tab tab tab tab tab enter");
                self.until_set("the file", |now| now.ffmpeg.as_ref() == Some(&file));
                assert_eq!(
                    self.until_error(Row::Ffmpeg),
                    "The chosen file is not ffmpeg."
                );
            }
            Row::WhenDone => {
                let system = self.screen.notice();
                pane.keys("tab tab tab tab enter down enter");
                self.until_set("to show it", |now| now.when_done == WhenDone::Show);
                let id = self
                    .screen
                    .download("/shown.pdf", 2000, JobState::Completed);
                self.screen.batch_ends();
                assert_eq!(system.revealed(), [self.screen.job(id).dest.unwrap()]);
                pane.keys("enter down enter");
                self.until_set("to open it", |now| now.when_done == WhenDone::Open);
                let id = self
                    .screen
                    .download("/opened.pdf", 2000, JobState::Completed);
                self.screen.batch_ends();
                assert_eq!(system.opened(), [self.screen.job(id).dest.unwrap()]);
                assert!(system.revealed().is_empty());
                self.remove_all();
            }
            Row::WhenAllDone => {
                self.screen.keep(|_| {});
                let _system = self.screen.notice();
                pane.keys("tab tab tab tab tab enter down enter");
                let is_set = |now: &Settings| now.when_all_done != WhenAllDone::Nothing;
                self.until_set("what follows", is_set);
                self.screen.download("/last.bin", 2000, JobState::Completed);
                self.screen.until_the_end_is_asked();
                self.screen.cancel_the_end();
                pane.keys("enter up enter");
                self.until_set("nothing", |now| !is_set(now));
                self.remove_all();
            }
            Row::ThenRun => {
                pane.keys("tab tab tab tab tab tab");
                let note = self.screen.folders.0.data.join("then");
                let command = match cfg!(windows) {
                    true => format!("cmd /c echo> {}", note.display()),
                    false => format!("sh -c 'echo \"$1\" > \"$0\"' '{}'", note.display()),
                };
                pane.write(&command);
                pane.keys("enter");
                self.until_set("the command", |now| now.then_run == command);
                let id = self.screen.download("/then.bin", 2000, JobState::Completed);
                let dest = |view: &MainView| view.list.get(id).unwrap().job.dest.clone();
                let dest = self.screen.read(dest).unwrap();
                let end = Instant::now() + PATIENCE;
                while fs::read_to_string(&note)
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
                {
                    assert!(Instant::now() < end, "timed out waiting for the command");
                    self.screen.a_while();
                }
                if cfg!(unix) {
                    let written = fs::read_to_string(&note).unwrap();
                    assert_eq!(written.trim(), dest.to_str().unwrap());
                }
            }
            Row::Scheduled => {
                pane.keys("tab space");
                self.until_set("the schedule", |now| now.scheduled);
                // There is no time, so nothing downloads.
                let link = self.screen.server.url_for("/later.bin");
                self.screen.server.add_file("/later.bin", 2000, "\"v1\"");
                let id = wait(self.screen.core().add(AddRequest::new(link))).unwrap();
                self.screen.until("the wait", |view| {
                    let row = view.list.get(id);
                    row.is_some_and(|row| row.job.details.scheduled)
                });
                self.screen.a_while();
                let requests = self.screen.server.state.requests_to("/later.bin");
                assert!(requests.is_empty());
                // But for what the help of the table says.
                self.screen.press("row later.bin", MouseButton::Right);
                self.screen.click("item Start now");
                self.screen.file(id);
            }
            Row::Times => {
                self.screen.server.add_file("/now.bin", 2000, "\"v1\"");
                let link = self.screen.server.url_for("/now.bin");
                let id = wait(self.screen.core().add(AddRequest::new(link))).unwrap();
                self.screen.until_state(id, "Scheduled");
                // From midnight to midnight, which is always.
                pane.keys("tab tab enter");
                self.until_set("a time", |now| now.times == [Slot::NEW]);
                pane.keys("tab tab 0 enter");
                let always = Slot {
                    stop: Time::MIDNIGHT,
                    ..Slot::NEW
                };
                self.until_set("the whole day", |now| now.times == [always]);
                self.screen.file(id);
            }
            Row::Categories => {
                // Video, of which also is what comes from this site.
                pane.keys("tab enter tab tab");
                pane.write("127.0.0.1");
                pane.keys("enter");
                let sites = |now: &Settings| now.categories[0].sites.concat() == "127.0.0.1";
                self.until_set("the site", sites);
                let id = self
                    .screen
                    .download("/sorted.bin", 2000, JobState::Completed);
                let folder = self.screen.read(|view| view.folder.join("Video"));
                assert_eq!(self.folder_of(id), folder);
            }
            Row::Cookies => {
                let folder = self.screen.folders.0.data.clone();
                let hosts = [("127.0.0.1", VALID)];
                let file = cookies_txt(&folder, "cookies.txt", &hosts);
                self.picks.replace(Some(file));
                // The browser comes first.
                pane.keys("tab tab enter");
                self.until_asked();
                pane.keys("enter");
                self.until_sites(&["127.0.0.1"]);
                // They go with a download from there.
                self.screen.download("/mine.bin", 2000, JobState::Completed);
                let requests = self.screen.server.state.requests_to("/mine.bin");
                let sent = requests.iter().filter_map(|it| it.header("cookie"));
                assert_eq!(sent.count(), requests.len());
            }
            Row::Version => {
                let version = pane
                    .view
                    .read_with(&pane.cx, |view, _| view.version_number());
                assert_eq!(version, env!("CARGO_PKG_VERSION"));
            }
            Row::Data => {
                pane.keys("tab tab tab enter tab enter");
                let data = self.screen.folders.0.data.clone();
                let crashes = data.join("crashes");
                assert!(crashes.is_dir());
                assert_eq!(self.opened.take(), [data, crashes]);
            }
            Row::Licences => {
                pane.keys("tab tab tab tab tab enter");
                assert!(pane.cx.debug_bounds("page").is_some());
                pane.keys("escape");
            }
            Row::LimitUpload => {
                // The other limit has its number by now.
                pane.keys("tab tab tab space");
                self.until_set("a limit", |now| now.limit_upload.on);
                pane.keys("tab 9 6 enter");
                let limit = Limit { on: true, kbs: 96 };
                self.until_set("the limit", |now| now.limit_upload == limit);
            }
            // What comes of the next five is tried with torrents: see
            // `torrents/limits.rs` and the tests of the core.
            Row::TorrentPort => {
                pane.keys("tab");
                pane.write("51413");
                pane.keys("enter");
                self.until_set("the port", |now| now.torrent_port == Some(51413));
                pane.keys("tab enter");
                let is_other = |now: &Settings| now.torrent_port.is_some_and(|it| it != 51413);
                self.until_set("another port", is_other);
            }
            Row::SeedRatio => {
                pane.keys("tab tab tab tab");
                pane.write("2.5");
                pane.keys("enter");
                let limit = RatioLimit {
                    on: true,
                    tenths: 25,
                };
                self.until_set("the ratio", |now| now.seed_ratio == limit);
            }
            Row::SeedTime => {
                pane.keys("tab tab tab tab tab space");
                self.until_set("a time", |now| now.seed_time.on);
                pane.keys("tab 9 0 enter");
                let limit = TimeLimit {
                    on: true,
                    minutes: 90,
                };
                self.until_set("the time", |now| now.seed_time == limit);
            }
            Row::UploadSlots => {
                pane.keys("tab tab tab tab tab tab tab 7 enter");
                self.until_set("the slots", |now| now.upload_slots == 7);
            }
            Row::FindPeers => {
                pane.keys("tab tab tab tab tab tab tab tab space");
                self.until_set("trackers only", |now| !now.find_peers);
            }
            Row::CheckUpdates => {
                pane.keys("tab tab space");
                self.until_set("looks by hand", |now| !now.check_updates);
            }
            Row::Density | Row::Subtitles => {
                panic!("{row:?} is shown now: say here what it does")
            }
        }
    }

    fn remove_all(&mut self) {
        let core = self.screen.core();
        for job in wait(core.list()).unwrap() {
            wait(core.remove(job.id, false)).unwrap();
        }
        self.screen
            .until("an empty list", |view| view.list.rows().is_empty());
    }
}

#[gpui::test]
fn what_is_typed_counts_also_when_the_window_or_the_app_is_closed(cx: &mut TestAppContext) {
    let ground = Ground::new("set-typed");
    let config = config(&ground);
    let mut desk = start(ground, config, cx);
    desk.open_at(Row::DownloadsAtOnce).keys("tab tab 7");
    desk.pane().unwrap().close();
    assert!(desk.pane().is_none());
    desk.until_set("the number", |now| now.downloads_at_once == 7);

    desk.open_at(Row::DownloadsAtOnce).keys("tab tab 9");
    let ground = desk.quit();
    let config = self::config(&ground);
    let desk = start(ground, config, cx);
    assert_eq!(desk.settings().downloads_at_once, 9);
}

#[gpui::test]
fn a_change_from_elsewhere_shows_at_once(cx: &mut TestAppContext) {
    let ground = Ground::new("set-elsewhere");
    let config = config(&ground);
    let mut desk = start(ground, config, cx);
    desk.open_at(Row::Connections);
    wait(desk.screen.core().change_setting(Change::Connections(5))).unwrap();
    desk.until_set("the number", |now| now.connections == 5);
    // And in the look of all windows, also of one that is not open yet.
    desk.pane().unwrap().close();
    wait(
        desk.screen
            .core()
            .change_setting(Change::Theme(Theming::Light)),
    )
    .unwrap();
    let end = Instant::now() + PATIENCE;
    while desk.screen.cx.update(|_, cx| *cx.global::<Theme>()) != Theme::light() {
        assert!(Instant::now() < end, "timed out waiting for the theme");
        desk.screen.a_while();
    }
}

// ---- the keyboard ---------------------------------------------------------------

#[gpui::test]
fn tab_goes_round_each_section_as_it_is_in_the_app(cx: &mut TestAppContext) {
    let ground = Ground::new("set-tab");
    let config = config(&ground);
    let mut desk = start(ground, config, cx);
    desk.has_edge();
    let looks = [Theming::Light, Theming::Dark].into_iter();
    let looks = looks.flat_map(|theme| [SETTINGS_MIN, SETTINGS_DEFAULT].map(|size| (theme, size)));
    for (theme, (width, height)) in looks {
        wait(desk.screen.core().change_setting(Change::Theme(theme))).unwrap();
        desk.until_set("the theme", |now| now.theme == theme);
        // The nav itself is a stop. Without a limit there is no number.
        for (row, stops) in [
            (Row::Theme, 6),
            (Row::SaveTo, 7),
            (Row::LimitDownload, 3),
            (Row::Ffmpeg, 6),
            // One browser, and no cookies.
            (Row::Extension, 3),
            // There is a ratio, and no time.
            (Row::TorrentPort, 8),
            // While it is off, its table is.
            (Row::Scheduled, 2),
            // The list, the menu of each row and the button.
            (Row::Categories, 9),
            (Row::Version, 4),
        ] {
            let mut pane = desk.open_at(row);
            pane.cx.simulate_resize(size(px(width), px(height)));
            pane.cx.run_until_parked();
            if row == Row::Ffmpeg {
                desk.until_not_found();
            }
            let mut seen: Vec<Option<gpui::FocusHandle>> = Vec::new();
            for _ in 0..stops {
                pane.keys("tab");
                let now = pane.focused();
                assert!(now.is_some() && !seen.contains(&now), "{row:?}: {theme:?}");
                let has_ring = pane.cx.update(|window, cx| {
                    let focus = window.focused(cx).unwrap();
                    crate::ui::shows_ring(&focus, window, cx)
                });
                assert!(has_ring, "{row:?}: {theme:?}");
                seen.push(now);
            }
            pane.keys("tab");
            assert_eq!(pane.focused(), seen[0], "{row:?}: round again");
            pane.keys("shift-tab");
            assert_eq!(pane.focused(), seen[stops - 1], "{row:?}: and back");
            // It closes what is open over the window, and never the window.
            pane.keys("escape escape");
            assert!(desk.pane().is_some());
        }
    }
    let before = desk.settings();
    let mut pane = desk.open_at(Row::AskQuality);
    pane.keys("tab enter down escape");
    assert!(desk.pane().is_some());
    pane.keys("tab enter down enter");
    desk.until_set("the other select", |now| {
        now.default_quality != before.default_quality
    });
    assert_eq!(desk.settings().ask_quality, before.ask_quality);
}

// ---- what is refused ----------------------------------------------------------

#[gpui::test]
fn a_refused_value_is_said_and_the_old_one_stays(cx: &mut TestAppContext) {
    let ground = Ground::new("set-refused");
    let config = config(&ground);
    let mut desk = start(ground, config, cx);
    // For a dialog to go at once.
    desk.move_less();
    let before = desk.settings();

    // Numbers: what the field can tell by itself.
    for (row, keys) in [
        (Row::DownloadsAtOnce, "tab tab 9 9 tab"),
        (Row::Connections, "tab tab tab 0 tab"),
    ] {
        desk.open_at(row).keys(keys);
        let error = desk.until_error(row);
        assert!(error.starts_with("Enter a number from 1 to"), "{error}");
        assert_eq!(desk.settings(), before);
    }
    desk.open_at(Row::LimitDownload).keys("tab space");
    desk.until_set("the limit", |now| now.limit_download.on);
    let before = desk.settings();
    desk.pane().unwrap().keys("tab 0 tab");
    desk.until_error(Row::LimitDownload);
    assert_eq!(desk.settings(), before);

    // A command that can't be taken apart, and one that names no program.
    for (command, wrong) in [
        ("say \"all done", "There is a \" without a second one."),
        ("'' all done", "Enter the program first."),
    ] {
        let mut pane = desk.open_at(Row::ThenRun);
        pane.keys("tab tab tab tab tab tab");
        pane.write(command);
        pane.keys("tab");
        assert_eq!(desk.until_error(Row::ThenRun), wrong);
        assert_eq!(desk.settings(), before);
        // Another section, and what was wrong is not kept.
        pane.click_nav(Row::Theme);
    }

    // A time, and the rules of a category.
    let core = desk.screen.core();
    wait(core.change_setting(Change::Times(vec![Slot::NEW]))).unwrap();
    wait(core.change_setting(Change::Scheduled(true))).unwrap();
    desk.until_set("a time", |now| now.scheduled && now.times == [Slot::NEW]);
    let before = desk.settings();
    let mut pane = desk.open_at(Row::Times);
    pane.keys("tab tab tab 2 5 tab");
    assert_eq!(pane.errors_inside(), ["Enter a time from 00:00 to 23:59."]);
    assert_eq!(desk.settings(), before);
    let mut pane = desk.open_at(Row::Categories);
    pane.keys("tab enter tab tab");
    pane.write("nowhere");
    pane.keys("enter");
    let wrong = "“nowhere” is not a site. Write it like youtube.com.";
    assert_eq!(pane.errors_inside(), [wrong]);
    assert_eq!(desk.settings(), before);
    pane.keys("escape");

    // Paths: what the core says.
    desk.open_at(Row::SaveTo);
    desk.picks.replace(Some("not/a/whole/path".into()));
    desk.pane().unwrap().keys("tab enter");
    assert_eq!(
        desk.until_error(Row::SaveTo),
        "Files can’t be saved to this folder. Choose another one."
    );
    desk.open_at(Row::Ffmpeg);
    desk.picks.replace(Some("not/a/whole/path".into()));
    desk.pane().unwrap().keys("tab tab tab tab tab enter");
    assert_eq!(
        desk.until_error(Row::Ffmpeg),
        "The app can’t use this file. Choose another one."
    );
    assert_eq!(desk.settings(), before);

    // What has only good values can still not be saved.
    let core = desk.screen.core();
    wait(core.shutdown()).unwrap();
    for (row, keys) in [
        (Row::Theme, "tab right"),
        (Row::ReduceMotion, "tab tab space"),
        (Row::AskQuality, "tab enter down enter"),
    ] {
        desk.open_at(row).keys(keys);
        let error = desk.until_error(row);
        assert!(error.contains("closing"), "{error}");
        assert!(
            desk.pane().unwrap().values().as_ref() == Some(&*before),
            "{row:?}"
        );
    }
}

// ---- a folder that can't be written to ----------------------------------------

/// Lets nobody write there, as a folder of another user.
#[cfg(unix)]
fn close_folder(folder: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(folder).unwrap();
    fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[gpui::test]
fn there_is_a_way_out_of_a_folder_that_cannot_be_written_to(cx: &mut TestAppContext) {
    let ground = Ground::new("set-folder");
    let config = config(&ground);
    let shut = ground.folders.0.downloads.clone();
    let good = ground.folders.0.data.join("good");
    fs::create_dir_all(&good).unwrap();
    close_folder(&shut, 0o555);
    let mut desk = start(ground, config, cx);
    let fail = |desk: &mut Desk, path: &str| {
        let body = desk.screen.server.add_file(path, 3000, "\"v1\"");
        let link = desk.screen.server.url_for(path);
        let id = wait(desk.screen.core().add(AddRequest::new(link))).unwrap();
        desk.screen.until("the failure", |view| {
            view.list
                .get(id)
                .is_some_and(|row| row.failure_message(&only("")).is_some())
        });
        (id, body)
    };
    let says = |desk: &mut Desk, id: JobId| {
        let message = |view: &MainView| view.list.get(id)?.failure_message(&view.surroundings());
        desk.screen.read(message).unwrap()
    };
    let (first, body) = fail(&mut desk, "/first.bin");
    let sentence = says(&mut desk, first);
    let own = "/downloads. Choose another folder in Settings.";
    assert!(sentence.starts_with("Can’t write to ") && sentence.ends_with(own));
    desk.screen
        .until("the banner", |view| view.blocked_folder().is_some());
    desk.screen.cx.run_until_parked();

    // One that is no better, and the banner is about that one at once.
    let other = desk.screen.folders.0.data.join("shut");
    close_folder(&other, 0o555);
    desk.picks.replace(Some(other.clone()));
    desk.screen.press_banner();
    desk.screen.until("the other folder", |view| {
        view.folder == other && view.blocked_folder() == Some(&*other)
    });
    close_folder(&other, 0o755);

    desk.picks.replace(Some(good.clone()));
    desk.screen.press_banner();
    desk.until_set("the folder", |now| now.save_to.as_ref() == Some(&good));
    desk.screen.until("the end of the banner", |view| {
        view.folder == good && view.blocked_folder().is_none()
    });
    assert_eq!(says(&mut desk, first), sentence, "it names its own folder");

    // Also after a restart, when files go to another one.
    let ground = desk.quit();
    let config = self::config(&ground);
    let mut desk = start(ground, config, cx);
    assert_eq!(says(&mut desk, first), sentence);
    desk.screen.select(&[first]);
    desk.screen.click("retry first.bin");
    desk.screen.until("the file", |view| {
        view.list.get(first).is_some_and(|row| row.is_done())
    });
    assert_eq!(fs::read(good.join("first.bin")).unwrap(), *body);

    // And by the settings.
    wait(desk.screen.core().change_setting(Change::SaveTo(None))).unwrap();
    let (second, body) = fail(&mut desk, "/second.bin");
    desk.open_at(Row::SaveTo);
    desk.picks.replace(Some(good.clone()));
    desk.pane().unwrap().keys("tab enter");
    desk.until_set("the folder", |now| now.save_to.as_ref() == Some(&good));
    desk.screen.until("the folder", |view| view.folder == good);
    desk.screen.click("retry second.bin");
    desk.screen.until("the file", |view| {
        view.list.get(second).is_some_and(|row| row.is_done())
    });
    assert_eq!(fs::read(good.join("second.bin")).unwrap(), *body);
    close_folder(&shut, 0o755);
}

#[cfg(unix)]
#[gpui::test]
fn a_folder_that_cannot_be_written_to_is_refused_at_once(cx: &mut TestAppContext) {
    let ground = Ground::new("set-shut");
    let config = config(&ground);
    let shut = ground.folders.0.data.join("shut");
    let good = ground.folders.0.data.join("good");
    close_folder(&shut, 0o555);
    let mut desk = start(ground, config, cx);
    let before = desk.settings();
    for picked in [shut.clone(), shut.join("inside")] {
        desk.picks.replace(Some(picked));
        desk.open_at(Row::SaveTo).keys("tab enter");
        assert_eq!(
            desk.until_error(Row::SaveTo),
            "Files can’t be saved to this folder. Choose another one."
        );
        assert_eq!(desk.settings(), before);
        assert!(desk.pane().unwrap().values().as_ref() == Some(&*before));
        desk.pane().unwrap().close();
    }
    // Another one takes its place, and what was said goes.
    desk.picks.replace(Some(shut.clone()));
    desk.open_at(Row::SaveTo).keys("tab enter");
    desk.until_error(Row::SaveTo);
    desk.picks.replace(Some(good.clone()));
    desk.pane().unwrap().keys("enter");
    desk.until_set("the folder", |now| now.save_to.as_ref() == Some(&good));
    assert_eq!(desk.pane().unwrap().error(Row::SaveTo), None);
    close_folder(&shut, 0o755);
}

/// A file that goes by its category goes to that one's place in the folder
/// that is chosen now.
#[cfg(unix)]
#[gpui::test]
fn a_retry_goes_where_files_like_it_are_saved_now(cx: &mut TestAppContext) {
    let ground = Ground::new("set-category-folder");
    let config = config(&ground);
    let shut = ground.folders.0.downloads.clone();
    let good = ground.folders.0.data.join("good");
    fs::create_dir_all(&good).unwrap();
    close_folder(&shut, 0o555);
    let mut desk = start(ground, config, cx);
    let song = desk.screen.server.add_file("/song.mp3", 3000, "\"v1\"");
    let link = desk.screen.server.url_for("/song.mp3");
    let id = wait(desk.screen.core().add(AddRequest::new(link))).unwrap();
    let is_failed = |view: &MainView| {
        let row = view.list.get(id);
        row.is_some_and(|row| row.failure_message(&only("")).is_some())
    };
    desk.screen.until("the failure", is_failed);
    // The folder is another one than that for downloads, and yet none that
    // files like it have left.
    assert!(desk.screen.read(|view| view.stuck(id).is_none()));

    let core = desk.screen.core();
    wait(core.change_setting(Change::SaveTo(Some(good.clone())))).unwrap();
    desk.screen.until("the folder", |view| {
        view.folder == *good && view.blocked_folder().is_none()
    });
    desk.screen.click("retry song");
    assert!(desk.screen.file(id) == *song);
    let dest = |view: &MainView| view.list.get(id).unwrap().job.dest.clone();
    let audio = good.join("Audio").join("song.mp3");
    assert_eq!(desk.screen.read(dest), Some(audio));
    close_folder(&shut, 0o755);
}

/// `ALLMEDIA_DOWNLOAD_DIR` stands in for the folder of new downloads, also for
/// one that the user has set. What it does to the folders of the categories is
/// tested in `folders`.
#[gpui::test]
fn a_folder_from_the_environment_counts_for_the_run_and_is_not_saved(cx: &mut TestAppContext) {
    let ground = Ground::new("set-given");
    let data = ground.folders.0.data.clone();
    let [set, given] = ["set", "given"].map(|name| data.join(name));
    let mut desk = {
        let config = config(&ground);
        let desk = start(ground, config, cx);
        let change = Change::SaveTo(Some(set.clone()));
        wait(desk.screen.core().change_setting(change)).unwrap();
        let ground = desk.quit();
        let config = CoreConfig {
            save_to: Some(given.clone()),
            ..self::config(&ground)
        };
        start(ground, config, cx)
    };
    assert_eq!(desk.screen.read(|view| view.folder.clone()), given);
    let id = desk
        .screen
        .download("/first.bin", 2000, JobState::Completed);
    assert_eq!(desk.folder_of(id), given);

    let mut pane = desk.open_at(Row::SaveTo);
    let said = |pane: &Pane| {
        let look =
            |view: &SettingsView, _: &gpui::App| (view.save_to().to_owned(), view.save_to_help());
        pane.view.read_with(&pane.cx, look)
    };
    let (shown, help) = said(&pane);
    assert_eq!(shown, given);
    assert!(help.starts_with("ALLMEDIA_DOWNLOAD_DIR sets"), "{help}");
    // The button is off: the first stop is the number.
    desk.picks.replace(Some(data.join("other")));
    pane.keys("tab 7 enter");
    desk.until_set("the number", |now| now.downloads_at_once == 7);
    assert!(desk.picks.borrow().is_some(), "nobody was asked");
    assert_eq!(desk.settings().save_to.as_ref(), Some(&set));
    pane.close();

    // A change from elsewhere is for later as well.
    let other = data.join("elsewhere");
    let change = Change::SaveTo(Some(other.clone()));
    wait(desk.screen.core().change_setting(change)).unwrap();
    desk.until_set("the change", |now| now.save_to.as_ref() == Some(&other));
    desk.screen.a_while();
    assert_eq!(desk.screen.read(|view| view.folder.clone()), given);

    // Without the variable it is the user's folder again.
    let ground = desk.quit();
    let config = config(&ground);
    let mut desk = start(ground, config, cx);
    let id = desk
        .screen
        .download("/second.bin", 2000, JobState::Completed);
    assert_eq!(desk.folder_of(id), other);
    let pane = desk.open_at(Row::SaveTo);
    let (shown, help) = said(&pane);
    assert_eq!(shown, other);
    assert!(help.starts_with("Categories can"), "{help}");
}

/// As the app starts it.
#[test]
fn the_core_of_the_app_keeps_to_the_folder_of_the_environment() {
    let ground = Ground::new("set-given-core");
    let mut paths = ground.folders.0.paths();
    let [set, given] = ["set", "given"].map(|name| paths.data.join(name));
    let core = crate::start_core(&paths).unwrap();
    wait(core.change_setting(Change::SaveTo(Some(set.clone())))).unwrap();
    wait(core.shutdown()).unwrap();
    paths.downloads.given = Some(given.clone());
    let core = crate::start_core(&paths).unwrap();
    let id = wait(core.add(AddRequest::new(ground.server.url_for("/some.bin")))).unwrap();
    let jobs = wait(core.list()).unwrap();
    assert_eq!((jobs[0].id, &jobs[0].details.folder), (id, &Some(given)));
    assert_eq!(wait(core.settings()).unwrap().save_to, Some(set));
    wait(core.shutdown()).unwrap();
}

/// Its file can't move, so the settings are no way out for it.
#[cfg(unix)]
#[gpui::test]
fn a_download_that_has_begun_says_that_it_stays_in_its_folder(cx: &mut TestAppContext) {
    let ground = Ground::new("set-begun");
    let config = config(&ground);
    let own = ground.folders.0.downloads.clone();
    let good = ground.folders.0.data.join("good");
    fs::create_dir_all(&good).unwrap();
    let mut desk = start(ground, config, cx);
    // Slow enough to be paused on the way.
    let limit = Limit { on: true, kbs: 512 };
    let set = |desk: &Desk, change| wait(desk.screen.core().change_setting(change)).unwrap();
    set(&desk, Change::LimitDownload(limit));
    let id = desk
        .screen
        .download("/big.bin", 1 << 20, JobState::Downloading);
    desk.screen.until("some of it", |view| {
        view.list.get(id).is_some_and(|row| row.job.downloaded > 0)
    });
    wait(desk.screen.core().pause(id)).unwrap();
    desk.screen.until("the pause", |view| {
        view.list.get(id).unwrap().job.state == JobState::Paused
    });
    set(&desk, Change::LimitDownload(Limit { on: false, ..limit }));

    let says = |desk: &mut Desk| {
        let message = |view: &MainView| view.list.get(id)?.failure_message(&only(""));
        desk.screen
            .until("the failure", |view| message(view).is_some());
        desk.screen.read(message).unwrap()
    };
    close_folder(&own, 0o555);
    desk.screen.select(&[id]);
    desk.screen.focus_list();
    desk.screen.keys("space");
    let sentence = says(&mut desk);
    assert!(sentence.starts_with("The download stays in "), "{sentence}");
    let way_out = "/downloads. Make the folder writable, or add the link again.";
    assert!(sentence.ends_with(way_out), "{sentence}");
    assert!(desk.screen.told().is_empty(), "the row has said it");

    // Another folder is for the next ones. Whoever tries this one again is
    // told so.
    set(&desk, Change::SaveTo(Some(good.clone())));
    desk.screen.until("the folder", |view| view.folder == *good);
    desk.screen.click("retry big.bin");
    desk.until_told(&words::stay_in_folder(1));
    assert_eq!(says(&mut desk), sentence);
    assert_eq!(fs::read_dir(&good).unwrap().count(), 0);

    // What the row says works.
    close_folder(&own, 0o755);
    desk.screen.click("retry big.bin");
    desk.screen.until("the file", |view| {
        view.list.get(id).is_some_and(|row| row.is_done())
    });
    assert_eq!(fs::read(own.join("big.bin")).unwrap().len(), 1 << 20);
}

// ---- the quality ----------------------------------------------------------------

#[gpui::test]
fn a_quality_for_from_now_on_needs_no_more_sheet(cx: &mut TestAppContext) {
    let ground = Ground::new("set-quality");
    let site = Site::new(&ground.server);
    let mid = ground.server.add_file("/mid.mp4", 120_000, "\"v1\"");
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    // For the toast to stand still.
    desk.move_less();
    desk.screen.paste("talk");
    desk.screen.until_sheet("talk");
    let id = desk.screen.until_waits("talk");
    // 720p, and past the table's button to the box.
    desk.screen.keys("down tab tab space enter");
    assert!(desk.screen.file(id) == *mid);
    desk.until_told("Quality saved. Single videos now start at once.");
    let now = desk.settings();
    assert_eq!(now.default_quality, Quality::UpTo(720));
    assert_eq!(now.ask_quality, AskQuality::Playlists);

    // The toast leads to where it can be changed back.
    desk.screen.click("toast action");
    assert!(desk.screen.field_has_focus(), "a toast doesn't take it");
    let mut pane = desk.pane().expect("the settings window");
    assert!(pane.rows().contains(&Row::AskQuality));
    pane.close();
    desk.screen.cx.update(|window, _| window.activate_window());

    desk.screen.paste("second");
    let done = |view: &MainView| {
        let mut rows = view.list.rows().iter();
        let row = rows.find(|row| row.job.url.ends_with("/second"))?;
        row.is_done().then_some(row.job.id)
    };
    desk.screen.until("the second", |view| {
        assert!(!view.choosing.is_open(), "nothing is asked");
        done(view).is_some()
    });
    let second = desk.screen.read(done).unwrap();
    assert!(desk.screen.file(second) == *mid);
}

#[gpui::test]
fn a_sheet_can_send_its_file_to_another_folder(cx: &mut TestAppContext) {
    let ground = Ground::new("set-change");
    let site = Site::new(&ground.server);
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    let other = desk.screen.folders.0.data.join("other");
    fs::create_dir_all(&other).unwrap();
    desk.screen.paste("talk");
    desk.screen.until_sheet("talk");
    let id = desk.screen.until_waits("talk");
    desk.picks.replace(Some(other.clone()));
    // Past the table's button and the box to the folder's, and back.
    desk.screen.keys("tab tab tab space");
    desk.screen.keys("shift-tab shift-tab shift-tab enter");
    assert_eq!(desk.folder_of(id), other);
    assert_eq!(desk.settings().save_to, None, "only this one");
}

// ---- ffmpeg ---------------------------------------------------------------------

type Pickers = Rc<RefCell<Vec<oneshot::Sender<PathBuf>>>>;

impl Desk<'_> {
    /// Pickers that answer when the test says so, the last one last.
    fn late_pickers(&mut self) -> Pickers {
        let pickers = Pickers::default();
        let pick_path: PickPath = Rc::new({
            let pickers = pickers.clone();
            move |_, _, cx| {
                let (answer, picked) = oneshot::channel();
                pickers.borrow_mut().push(answer);
                cx.spawn(async move |_| picked.await.ok())
            }
        });
        let view = self.screen.view.clone();
        view.update(self.screen.cx, |view, _| view.pick_path = pick_path);
        pickers
    }

    /// Has a sheet go at once.
    fn move_less(&mut self) {
        let core = self.screen.core();
        wait(core.change_setting(Change::ReduceMotion(true))).unwrap();
        self.until_set("less motion", |now| now.reduce_motion);
    }

    fn folder_of(&mut self, id: JobId) -> PathBuf {
        self.screen.file(id);
        let dest = |view: &MainView| view.list.get(id).unwrap().job.dest.clone();
        let dest = self.screen.read(dest).unwrap();
        dest.parent().unwrap().to_owned()
    }

    fn until_told(&mut self, text: &str) {
        let end = Instant::now() + PATIENCE;
        while self.screen.told() != [text] {
            assert!(Instant::now() < end, "timed out waiting for the toast");
            self.screen.a_while();
        }
    }
}

/// The system's picker is a window beside the app's: a sheet can be closed
/// under it, and the next one opened.
#[gpui::test]
fn a_folder_goes_to_the_sheet_that_asked_for_it(cx: &mut TestAppContext) {
    let ground = Ground::new("set-late");
    let site = Site::new(&ground.server);
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    desk.move_less();
    let pickers = desk.late_pickers();
    let data = desk.screen.folders.0.data.clone();
    let [late, own] = ["late", "own"].map(|name| data.join(name));
    fs::create_dir_all(&late).unwrap();
    fs::create_dir_all(&own).unwrap();

    desk.screen.paste("talk");
    desk.screen.until_sheet("talk");
    // Twice, and there is one.
    desk.screen.keys("tab tab tab space space");
    assert_eq!(pickers.borrow().len(), 1);
    desk.screen.keys("escape");
    desk.screen
        .until("the end of the sheet", |view| !view.choosing.is_open());

    desk.screen.paste("second");
    desk.screen.until_sheet("second");
    let second = desk.screen.until_waits("second");
    // It can ask for its own folder, whatever else is still open.
    desk.screen.keys("tab tab tab space");
    assert_eq!(pickers.borrow().len(), 2);
    let own_picker = pickers.borrow_mut().pop().unwrap();
    let late_picker = pickers.borrow_mut().pop().unwrap();
    own_picker.send(own.clone()).unwrap();
    desk.screen.cx.run_until_parked();
    // Nobody waits for this one any more.
    let _ = late_picker.send(late.clone());
    desk.screen.cx.run_until_parked();
    desk.screen.keys("shift-tab shift-tab shift-tab enter");
    assert_eq!(desk.folder_of(second), own);
    assert_eq!(fs::read_dir(&late).unwrap().count(), 0);
}

/// The same where one of the sheets, or both, are for several downloads.
#[gpui::test]
fn a_folder_goes_to_the_shared_sheet_that_asked_for_it(cx: &mut TestAppContext) {
    let ground = Ground::new("set-late-shared");
    let site = Site::new(&ground.server);
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    desk.move_less();
    let pickers = desk.late_pickers();
    let data = desk.screen.folders.0.data.clone();
    let [late, own] = ["late", "own"].map(|name| data.join(name));
    fs::create_dir_all(&late).unwrap();
    fs::create_dir_all(&own).unwrap();
    let close = |desk: &mut Desk| {
        desk.screen.keys("escape");
        desk.screen.until("the end of the sheet", |view| {
            !view.choosing.is_open() && view.list.rows().is_empty()
        });
    };

    // One video asks, and the answer finds two.
    desk.screen.paste("talk");
    desk.screen.until_sheet("talk");
    desk.screen.keys("tab tab tab space");
    assert_eq!(pickers.borrow().len(), 1);
    close(&mut desk);
    desk.screen.add_together(&site, &["first", "second"], &[]);
    let (sheet, _) = desk.screen.until_shared(2);
    let answer = pickers.borrow_mut().pop().unwrap();
    let _ = answer.send(late.clone());
    desk.screen.cx.run_until_parked();
    // Both are videos, and go where those go by themselves.
    let video = GoesTo::Folder(desk.screen.folders.0.downloads.join("Video"));
    desk.screen.until_goes_to(&sheet, &video);

    // Two ask, and the answer finds two others.
    desk.screen.keys("tab tab tab space");
    close(&mut desk);
    desk.screen.add_together(&site, &["third", "fourth"], &[]);
    let (sheet, _) = desk.screen.until_shared(2);
    let ids = desk.screen.read(|view| {
        let rows = view.list.rows().iter();
        rows.map(|row| row.job.id).collect::<Vec<_>>()
    });
    desk.screen.keys("tab tab tab space");
    let own_picker = pickers.borrow_mut().pop().unwrap();
    let late_picker = pickers.borrow_mut().pop().unwrap();
    let _ = late_picker.send(late.clone());
    desk.screen.cx.run_until_parked();
    desk.screen.until_goes_to(&sheet, &video);
    own_picker.send(own.clone()).unwrap();
    desk.screen.cx.run_until_parked();
    let shown = sheet.read_with(desk.screen.cx, |sheet, _| sheet.goes_to());
    assert_eq!(shown, Some(GoesTo::Folder(own.clone())));

    // It is for all of them, and for these alone.
    desk.screen.keys("shift-tab shift-tab shift-tab enter");
    for id in ids {
        assert_eq!(desk.folder_of(id), own);
    }
    assert_eq!(fs::read_dir(&late).unwrap().count(), 0);
    assert_eq!(desk.settings().save_to, None);
}

#[gpui::test]
fn a_shared_sheet_can_set_the_quality_for_from_now_on(cx: &mut TestAppContext) {
    let ground = Ground::new("set-quality-shared");
    let site = Site::new(&ground.server);
    let mid = ground.server.add_file("/mid.mp4", 120_000, "\"v1\"");
    let config = site.config(&ground);
    let mut desk = start(ground, config, cx);
    desk.move_less();
    desk.screen.add_together(&site, &["first", "second"], &[]);
    desk.screen.until_shared(2);
    let ids = desk.screen.read(|view| {
        let rows = view.list.rows().iter();
        rows.map(|row| row.job.id).collect::<Vec<_>>()
    });
    // 720p, and past the list to the box.
    desk.screen.keys("down tab tab space enter");
    for id in ids {
        assert!(desk.screen.file(id) == *mid);
    }
    desk.until_told("Quality saved. Single videos now start at once.");
    let now = desk.settings();
    assert_eq!(now.default_quality, Quality::UpTo(720));
    assert_eq!(now.ask_quality, AskQuality::Playlists);
}

/// Answers as an ffmpeg does, and writes its own path where the joined file
/// is to be.
#[cfg(unix)]
const PROGRAM: &str = r#"#!/bin/sh
case "$*" in
*-version*) echo 'ffmpeg version 7.1 Copyright (c) the FFmpeg developers' ;;
*-encoders*) echo 'Encoders:' ;;
*-progress*)
    for last; do :; done
    echo "$0" > "${last#file:}"
    ;;
*)
    cat >&2 <<'END'
[info] Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'video':
[info]   Duration: 00:00:01.00, start: 0.000000, bitrate: 100 kb/s
[info]   Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p, 64x64, 10 fps
[info] Input #1, mov,mp4,m4a,3gp,3g2,mj2, from 'sound':
[info]   Duration: 00:00:01.00, start: 0.000000, bitrate: 100 kb/s
[info]   Stream #1:0[0x1](und): Audio: mp3 (mp4a / 0x6134706D), 44100 Hz, stereo, fltp, 128 kb/s
[fatal] At least one output file must be specified
END
    exit 1
    ;;
esac
"#;

#[cfg(unix)]
#[gpui::test]
fn what_waits_for_ffmpeg_goes_on_once_there_is_one(cx: &mut TestAppContext) {
    use std::{os::unix::fs::PermissionsExt, path::Path};

    use allmedia_core::{Format, FormatKind};

    use super::choosing::format;

    let ground = Ground::new("set-ffmpeg");
    let site = Site::new(&ground.server);
    let small = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/allmedia-media-cutlass/tests/fixtures");
    let link = |path: &str, body: Vec<u8>| {
        ground.server.add_body(path, body, "\"v1\"");
        ground.server.url_for(path)
    };
    // The file says that its sound is MP3, and nothing in the app joins that
    // to a picture.
    let mut sound = fs::read(small.join("aac.m4a")).unwrap();
    let aac = [0x40, 0x15];
    let at = sound.windows(2).position(|bytes| bytes == aac).unwrap();
    sound[at] = 0x6b;
    let picture = Format {
        kind: FormatKind::VideoOnly,
        acodec: None,
        ..format(
            "picture",
            720,
            &link("/v.mp4", fs::read(small.join("h264.mp4")).unwrap()),
        )
    };
    let sound = Format {
        kind: FormatKind::AudioOnly,
        ext: "m4a".into(),
        vcodec: None,
        acodec: Some("mp3".into()),
        height: None,
        ..format("sound", 0, &link("/a.m4a", sound))
    };
    site.offer(vec![picture, sound]);
    let mut config = site.config(&ground);
    config.media = None;
    config.ffmpeg_folders = Some(vec![ground.folders.0.data.join("programs")]);
    let mut desk = start(ground, config, cx);
    wait(
        desk.screen
            .core()
            .change_setting(Change::AskQuality(AskQuality::Never)),
    )
    .unwrap();

    desk.screen.paste("talk");
    desk.screen
        .until("the failure", |view| view.list.need_ffmpeg() == 1);
    desk.screen.cx.run_until_parked();
    // The banner leads to where it is said how to get it.
    desk.screen.press_banner();
    desk.until_not_found();
    let mut pane = desk.pane().unwrap();
    assert!(pane.cx.debug_bounds("install line").is_some());

    let program = desk.screen.folders.0.data.join("ffmpeg");
    fs::write(&program, PROGRAM).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    desk.picks.replace(Some(program.clone()));
    pane.click_nav(Row::Ffmpeg);
    pane.keys("tab tab tab tab tab enter");
    desk.until_ffmpeg("the program", |state| {
        matches!(state, FfmpegState::Found { .. })
    });
    desk.screen
        .until("the banner to go", |view| view.has_ffmpeg);

    let id = desk.screen.read(|view| view.list.rows()[0].job.id);
    desk.screen.select(&[id]);
    desk.screen.focus_list();
    desk.screen.keys("space");
    let file = desk.screen.file(id);
    assert_eq!(
        String::from_utf8(file).unwrap().trim(),
        program.to_str().unwrap()
    );
}
