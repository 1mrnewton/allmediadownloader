//! New versions of the app, from a server on this machine that publishes them,
//! in both windows. The keys exist for one test. What would put a version in
//! place is a stand-in that writes down what it is asked for, and the clock is
//! the test's.

use std::{
    cell::{Cell, RefCell},
    fs,
    sync::{Mutex, atomic::Ordering},
    time::SystemTime,
};

use allmedia_core::settings::Change;
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_signed::{Kind, SigningKey};
use allmedia_testkit::body;
use allmedia_update::{Config, InstallError, Ready, Running, Sha256, System};

use super::{
    settings::{Desk, config, start},
    *,
};
use crate::{
    REPOSITORY,
    settings::{Row, Update},
    settings_window,
    updates::{self, Doing, GLANCE, InPlace, Installer, Newer, Planned, Setup, What},
    view::CheckForUpdates,
};

const MANIFEST: &str = "/update.signed";
const FILE: &str = "/app.dmg";
const HOUR: Duration = Duration::from_secs(60 * 60);
const FAILED: &str = "Couldn’t check for updates. Try again later.";

/// What puts nothing in place, and keeps a list of what it was asked for.
#[derive(Clone, Default)]
struct StandIn {
    log: Arc<Mutex<Vec<String>>>,
    /// The step that fails.
    fails: Option<&'static str>,
    /// Is asked what the download does when the first step comes.
    core: Option<CoreHandle>,
}

impl StandIn {
    fn step(&self, name: &'static str) -> Result<(), InstallError> {
        self.log.lock().unwrap().push(name.to_owned());
        match self.fails {
            Some(step) if step == name => Err(InstallError::NoApp),
            _ => Ok(()),
        }
    }
}

impl Installer for StandIn {
    fn plan(&self, ready: &Ready) -> Result<Box<dyn Planned>, InstallError> {
        if let Some(core) = &self.core {
            let jobs = wait_for(core.list(), PATIENCE).unwrap().unwrap();
            let states = jobs.iter().map(|job| format!("{:?}", job.state));
            self.log.lock().unwrap().extend(states);
        }
        assert!(ready.path.is_file());
        self.step("plan")?;
        Ok(Box::new(self.clone()))
    }
}

impl Planned for StandIn {
    fn carry_out(self: Box<Self>) -> Doing<Box<dyn InPlace>> {
        Box::pin(async move {
            self.step("carry out")?;
            Ok(self as Box<dyn InPlace>)
        })
    }
}

impl InPlace for StandIn {
    fn start_again(self: Box<Self>) -> Result<(), InstallError> {
        self.step("start again")
    }
}

/// The app with a place to get updates from.
struct Updated<'a> {
    desk: Desk<'a>,
    key: SigningKey,
    now: Rc<Cell<SystemTime>>,
    installer: StandIn,
    pages: Rc<RefCell<Vec<String>>>,
}

fn key() -> SigningKey {
    SigningKey::from_pkcs8(&SigningKey::generate().unwrap()).unwrap()
}

/// What an app is that was installed by hand, in a folder that is made up.
fn installed(ground: &Folders) -> Running {
    let app = ground.0.data.join("Applications/All Media Downloader.app");
    let program = app.join("Contents/MacOS/allmedia");
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::write(&program, "").unwrap();
    Running {
        version: "1.0.0".parse().unwrap(),
        system: Some(System::MacosAarch64),
        program,
        appimage: None,
        programs: None,
    }
}

impl<'a> Updated<'a> {
    /// An app that looks by itself if `automatic`. The server has nothing yet.
    fn new(name: &str, automatic: bool, cx: &'a mut TestAppContext) -> Self {
        Self::with(name, automatic, cx, |_| {})
    }

    fn with(
        name: &str,
        automatic: bool,
        cx: &'a mut TestAppContext,
        change: impl FnOnce(&mut Self),
    ) -> Self {
        let mut this = Self::bare(Ground::new(name), key(), cx);
        if !automatic {
            this.set(Change::CheckUpdates(false));
        }
        change(&mut this);
        this
    }

    /// Like [`Self::bare`], at the next start after one that has downloaded
    /// version 1.1.
    fn with_one_ready(name: &str, cx: &'a mut TestAppContext) -> Self {
        let (ground, key) = {
            let mut app = Updated::new(name, true, cx);
            app.publish(1, "1.1.0");
            app.begin();
            app.until_says("Version 1.1 is ready.");
            (app.desk.quit(), app.key)
        };
        Self::bare(ground, key, cx)
    }

    /// Nothing looks for updates yet.
    fn bare(ground: Ground, key: SigningKey, cx: &'a mut TestAppContext) -> Self {
        let config = config(&ground);
        Self {
            desk: start(ground, config, cx),
            key,
            now: Rc::new(Cell::new(SystemTime::now())),
            installer: StandIn::default(),
            pages: Rc::default(),
        }
    }

    fn setup(&mut self) -> Setup {
        let screen = &self.desk.screen;
        let core = screen.core();
        let net = Net::new(&NetConfig {
            retry: RetryPolicy::NONE,
            ..NetConfig::default()
        });
        let running = installed(&screen.folders);
        let folder = screen.folders.0.data.join("updates");
        let mut config = Config::new(net.unwrap(), folder, running.version.clone());
        config.sources = vec![screen.server.url_for(MANIFEST)];
        config.keys = vec![self.key.public()];
        config.system = running.system;
        config.os = Some("26.0".parse().unwrap());
        let (now, pages) = (self.now.clone(), self.pages.clone());
        let log = self.installer.log.clone();
        Setup {
            core,
            config,
            running,
            installer: Arc::new(self.installer.clone()),
            now: Rc::new(move || now.get()),
            open_page: Rc::new(move |page, _| pages.borrow_mut().push(page.to_owned())),
            // `Desk::quit` is the app's own, and comes after this.
            quit: Rc::new(move |_| log.lock().unwrap().push("quit".to_owned())),
        }
    }

    fn begin(&mut self) {
        let setup = self.setup();
        self.begin_with(Some(setup));
    }

    fn begin_with(&mut self, setup: Option<Setup>) {
        let automatic = self.desk.settings().check_updates;
        let view = self.desk.screen.view.clone();
        let cx = &mut self.desk.screen.cx;
        cx.update(|_, cx| updates::begin(setup, automatic, &view, cx));
        cx.run_until_parked();
    }

    // ---- the server ----------------------------------------------------------------

    fn url(&self, path: &str) -> Url {
        self.desk.screen.server.url_for(path)
    }

    /// Version `version` comes out.
    fn publish(&self, serial: u64, version: &str) {
        let notes = format!("{REPOSITORY}/releases/tag/v{version}");
        self.publish_with(serial, version, &notes, &body(300_000), &self.key);
    }

    /// The manifest is of `file`, and so is what it leads to.
    fn publish_with(&self, serial: u64, version: &str, notes: &str, file: &[u8], key: &SigningKey) {
        let server = &self.desk.screen.server;
        server.add_body(FILE, file.to_vec(), "\"f\"");
        let path = self.desk.screen.folders.0.data.join("sum");
        fs::write(&path, file).unwrap();
        let (size, sum) = Sha256::of_file(&path).unwrap();
        let url = self.url(FILE);
        let json = format!(
            r#"{{"version": "{version}", "date": "2026-12-25", "notes": "{notes}",
                "files": {{"macos-aarch64":
                    {{"url": "{url}", "size": {size}, "sha256": "{sum}"}}}}}}"#
        );
        let signed = key.sign(Kind::Update, serial, json.as_bytes()).unwrap();
        server.add_body(MANIFEST, signed, "\"m\"");
    }

    fn asked(&self, path: &str) -> usize {
        self.desk.screen.server.state.requests_to(path).len()
    }

    // ---- what is shown ---------------------------------------------------------------

    fn in_about(&mut self) -> Update {
        self.desk
            .screen
            .cx
            .update(|_, cx| settings_window::update(cx))
    }

    fn says(&mut self) -> Option<String> {
        self.in_about().text()
    }

    fn until(&mut self, what: &str, holds: impl Fn(&Update) -> bool) {
        let end = Instant::now() + PATIENCE;
        loop {
            self.desk.screen.cx.run_until_parked();
            let now = self.in_about();
            if holds(&now) {
                return;
            }
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}: {now:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn until_says(&mut self, text: &str) {
        self.until(text, |update| update.text().as_deref() == Some(text));
    }

    fn banner(&mut self) -> Option<Newer> {
        self.desk.screen.read(|view| view.newer.clone())
    }

    /// Presses a button of the banner. 2 is the cross where there are two.
    fn press(&mut self, button: &'static str) {
        self.desk.screen.click(button);
    }

    fn close_banner(&mut self) {
        let banner = self.desk.screen.place("banner");
        let at = point(
            banner.right() - px(crate::theme::SP_16 + 12.),
            banner.center().y,
        );
        let cx = &mut self.desk.screen.cx;
        cx.simulate_click(at, Modifiers::default());
        cx.run_until_parked();
    }

    fn check_from_menu(&mut self) {
        let cx = &mut self.desk.screen.cx;
        // The system calls from outside of every window.
        cx.update(|_, cx| cx.defer(|cx| cx.dispatch_action(&CheckForUpdates)));
        cx.run_until_parked();
    }

    fn set(&mut self, change: Change) {
        let core = self.desk.screen.core();
        wait_for(core.change_setting(change), PATIENCE)
            .unwrap()
            .unwrap();
        let wanted = self.desk.settings();
        self.desk
            .screen
            .until("the setting", |view| view.settings == wanted);
    }

    /// So much time passes, and the app has looked at the clock.
    fn pass(&mut self, time: Duration) {
        self.now.set(self.now.get() + time);
        self.desk.screen.cx.executor().advance_clock(GLANCE);
        self.desk.screen.cx.run_until_parked();
    }

    fn log(&self) -> Vec<String> {
        self.installer.log.lock().unwrap().clone()
    }

    fn until_log(&mut self, last: &str) {
        let end = Instant::now() + PATIENCE;
        while self.log().last().is_none_or(|step| step != last) {
            assert!(Instant::now() < end, "timed out: {:?}", self.log());
            self.desk.screen.cx.run_until_parked();
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn is_newer(what: What) -> Option<Newer> {
    Some(Newer {
        version: "1.1".into(),
        what,
        has_notes: true,
    })
}

const READY: What = What::Ready { is_busy: false };

// ---- where there are none ------------------------------------------------------------

/// The app as it is built now, and one that a package manager updates.
#[gpui::test]
fn without_a_key_or_with_a_package_manager_nothing_shows(cx: &mut TestAppContext) {
    for (name, is_packaged) in [("update-none", false), ("update-packaged", true)] {
        let mut app = Updated::new(name, true, cx);
        app.publish(1, "1.1.0");
        let setup = if is_packaged {
            let mut setup = app.setup();
            setup.running.system = Some(System::LinuxX86_64);
            setup.running.program = "/usr/bin/allmedia".into();
            Some(setup)
        } else {
            let data = app.desk.screen.folders.0.data.clone();
            Setup::here(&data, app.desk.screen.core(), Rc::new(|_| {}))
        };
        assert_eq!(setup.is_some(), is_packaged);
        app.begin_with(setup);
        app.pass(25 * HOUR);
        app.check_from_menu();
        app.desk.screen.a_while();

        assert!(!app.desk.screen.cx.update(|_, cx| updates::is_on(cx)));
        assert_eq!((app.asked(MANIFEST), app.asked(FILE)), (0, 0));
        assert_eq!(app.banner(), None);
        assert_eq!(app.in_about(), Update::BySystem);
        assert_eq!(app.says(), None);
        let pane = app.desk.open_at(Row::Version);
        assert!(!pane.rows().contains(&Row::CheckUpdates));
    }
}

// ---- looking and downloading -----------------------------------------------------------

#[gpui::test]
fn what_is_available_is_offered_and_downloaded_on_request(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-manual", false, cx);
    app.publish(1, "1.1.0");
    app.begin();
    // Not by itself, however long it takes.
    app.desk.screen.a_while();
    app.pass(25 * HOUR);
    app.desk.screen.a_while();
    assert_eq!(app.asked(MANIFEST), 0);
    assert_eq!((app.in_about(), app.says()), (Update::NotChecked, None));

    app.check_from_menu();
    app.until_says("Version 1.1 is available.");
    assert_eq!(app.asked(MANIFEST), 1);
    assert_eq!(app.asked(FILE), 0);
    assert_eq!(app.banner(), is_newer(What::Available));
    // The menu has opened About.
    let pane = app.desk.pane().expect("the settings");
    assert!(pane.rows().contains(&Row::CheckUpdates));
    let place = app.desk.screen.place("banner Version 1.1 is available.");
    assert_eq!(place, app.desk.screen.place("banner"));

    // What is new.
    app.press("banner button 1");
    let notes = format!("{REPOSITORY}/releases/tag/v1.1.0");
    assert_eq!(*app.pages.borrow(), [notes]);

    // The download stands still in the middle.
    let gate = app.desk.screen.server.hold(FILE, 150_000);
    app.press("banner button 0");
    app.until("half of it", |update| {
        matches!(
            update,
            Update::Downloading {
                percent: 1..=99,
                ..
            }
        )
    });
    let says = app.says().unwrap();
    assert!(says.starts_with("Downloading version 1.1 · "), "{says}");
    assert!(says.ends_with('%'), "{says}");
    // That is no reason to interrupt.
    assert_eq!(app.banner(), None);
    gate.open();
    app.until_says("Version 1.1 is ready.");
    assert_eq!(app.banner(), is_newer(READY));
    app.desk
        .screen
        .place("banner Version 1.1 is ready. Restart to install.");

    // Another look says the same, and does not download it again.
    let before = app.asked(FILE);
    app.check_from_menu();
    app.until("the second look", |update| *update != Update::Checking);
    assert_eq!(app.says().as_deref(), Some("Version 1.1 is ready."));
    assert_eq!((app.asked(MANIFEST), app.asked(FILE)), (2, before));
}

/// A look can take long. Who wants what it has found before does not wait.
#[gpui::test]
fn a_download_does_not_wait_for_a_look(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-impatient", false, cx);
    app.publish(1, "1.1.0");
    app.begin();
    app.check_from_menu();
    app.until_says("Version 1.1 is available.");
    let gate = app.desk.screen.server.hold(MANIFEST, 0);
    app.check_from_menu();
    app.until("the request", |_| gate.held() == 1);
    assert_eq!(app.in_about(), Update::Checking);
    assert_eq!(app.banner(), is_newer(What::Available));

    app.press("banner button 0");
    app.until_says("Version 1.1 is ready.");
    assert_eq!(app.banner(), is_newer(READY));
    // Nobody hears of that look any more.
    gate.open();
    app.desk.screen.a_while();
    assert_eq!(app.says().as_deref(), Some("Version 1.1 is ready."));
    assert_eq!(app.asked(MANIFEST), 2);
}

#[gpui::test]
fn a_closed_banner_comes_back_at_the_next_start(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-closed", false, cx);
    app.publish(1, "1.1.0");
    app.begin();
    app.check_from_menu();
    app.until_says("Version 1.1 is available.");
    app.close_banner();
    assert_eq!(app.banner(), None);
    // Another look does not bring it back.
    app.check_from_menu();
    app.until("the second look", |update| *update != Update::Checking);
    assert_eq!(app.asked(MANIFEST), 2);
    assert_eq!(app.banner(), None);
    assert_eq!(app.says().as_deref(), Some("Version 1.1 is available."));

    // That it is ready is news.
    app.desk.screen.cx.update(|_, cx| updates::download(cx));
    app.until_says("Version 1.1 is ready.");
    assert_eq!(app.banner(), is_newer(READY));
    app.close_banner();
    assert_eq!(app.banner(), None);

    // It is so at the next start, without a request.
    let key = app.key;
    let ground = app.desk.quit();
    let mut app = Updated::bare(ground, key, cx);
    app.begin();
    app.until_says("Version 1.1 is ready.");
    assert_eq!(app.asked(MANIFEST), 2);
    assert_eq!(app.banner(), is_newer(READY));
    app.press("banner button 1");
    let notes = format!("{REPOSITORY}/releases/tag/v1.1.0");
    assert_eq!(*app.pages.borrow(), [notes]);
}

#[gpui::test]
fn with_automatic_on_it_is_downloaded_and_then_told(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-automatic", true, cx);
    app.publish(1, "1.1.0");
    let gate = app.desk.screen.server.hold(FILE, 150_000);
    app.begin();
    app.until("the download", |update| {
        matches!(
            update,
            Update::Downloading {
                percent: 1..=99,
                ..
            }
        )
    });
    assert_eq!(app.banner(), None);
    gate.open();
    app.until_says("Version 1.1 is ready.");
    assert_eq!(app.banner(), is_newer(READY));
    assert_eq!(app.asked(MANIFEST), 1);
    assert_eq!(app.desk.screen.told(), [""; 0]);
}

#[gpui::test]
fn it_looks_once_a_day_and_not_with_the_setting_off(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-daily", true, cx);
    // The one that runs.
    app.publish(1, "1.0.0");
    app.begin();
    let up_to_date = |update: &Update| matches!(update, Update::UpToDate { .. });
    app.until("the first look", up_to_date);
    let says = app.says().unwrap();
    assert!(says.starts_with("Up to date · checked today "), "{says}");
    assert_eq!(app.asked(MANIFEST), 1);

    for _ in 0..23 {
        app.pass(HOUR);
    }
    app.desk.screen.a_while();
    assert_eq!(app.asked(MANIFEST), 1);
    app.pass(HOUR);
    app.until("the next day", up_to_date);
    assert_eq!(app.asked(MANIFEST), 2);

    // By hand at once, and then a day is counted from there.
    app.pass(12 * HOUR);
    app.check_from_menu();
    app.until("the look by hand", up_to_date);
    assert_eq!(app.asked(MANIFEST), 3);
    app.pass(23 * HOUR);
    app.desk.screen.a_while();
    assert_eq!(app.asked(MANIFEST), 3);

    app.set(Change::CheckUpdates(false));
    app.pass(5 * 24 * HOUR);
    app.desk.screen.a_while();
    assert_eq!(app.asked(MANIFEST), 3);
    let says = app.says().unwrap();
    assert!(says.starts_with("Up to date · checked "), "{says}");
    assert!(!says.contains("today"), "{says}");
    // It is due the moment it is on again.
    app.set(Change::CheckUpdates(true));
    app.until("the look after that", |update| {
        update.text().is_some_and(|text| text.contains("today"))
    });
    assert_eq!(app.asked(MANIFEST), 4);
    assert_eq!(app.banner(), None);
}

/// Once the setting is on, what was offered is downloaded.
#[gpui::test]
fn who_turns_it_on_gets_what_was_offered(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-turned-on", false, cx);
    app.publish(1, "1.1.0");
    app.begin();
    app.check_from_menu();
    app.until_says("Version 1.1 is available.");
    app.set(Change::CheckUpdates(true));
    app.until_says("Version 1.1 is ready.");
    assert_eq!(app.asked(MANIFEST), 1);
}

// ---- what goes wrong -------------------------------------------------------------------

#[gpui::test]
fn what_is_not_right_is_never_offered(cx: &mut TestAppContext) {
    let notes = format!("{REPOSITORY}/releases");
    let file = body(300_000);
    type Publish = fn(&Updated, &str, &[u8]);
    let cases: [(&str, Publish); 4] = [
        ("nothing is there", |_, _, _| {}),
        ("signed by another key", |app, notes, file| {
            app.publish_with(2, "1.1.0", notes, file, &key());
        }),
        ("a login page", |app, _, _| {
            let server = &app.desk.screen.server;
            server.add_body(MANIFEST, b"<html>Sign in</html>".to_vec(), "\"l\"");
        }),
        ("another file than it says", |app, notes, file| {
            app.publish_with(2, "1.1.0", notes, file, &app.key);
            let mut other = file.to_vec();
            other[200_000] ^= 1;
            app.desk.screen.server.add_body(FILE, other, "\"x\"");
        }),
    ];
    for (case, publish) in cases {
        let mut app = Updated::new(&format!("update {case}"), true, cx);
        publish(&app, &notes, &file);
        app.begin();
        app.until_says(FAILED);
        assert_eq!(app.banner(), None, "{case}");
        assert_eq!(app.desk.screen.told(), [""; 0], "{case}");
        // It is tried again before the day is over.
        let before = app.asked(MANIFEST);
        app.publish(3, "1.1.0");
        app.pass(HOUR);
        app.until_says("Version 1.1 is ready.");
        assert!(app.asked(MANIFEST) > before, "{case}");
    }
}

#[gpui::test]
fn an_older_version_or_an_older_manifest_is_no_update(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-older", true, cx);
    app.publish(5, "0.9.0");
    app.begin();
    app.until("the look", |update| {
        matches!(update, Update::UpToDate { .. })
    });
    // Somebody puts an old manifest back.
    app.publish(4, "1.1.0");
    app.check_from_menu();
    app.until_says(FAILED);
    assert_eq!((app.banner(), app.asked(FILE)), (None, 0));
}

/// A look that fails takes nothing away that is there already, also from who has
/// closed the banner.
#[gpui::test]
fn what_is_ready_stays_so_when_a_look_fails(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-stays", true, cx);
    app.publish(1, "1.1.0");
    app.begin();
    app.until_says("Version 1.1 is ready.");
    let server = &app.desk.screen.server;
    server.add_body(MANIFEST, b"broken".to_vec(), "\"b\"");
    app.check_from_menu();
    app.until_says(FAILED);
    assert_eq!(app.banner(), is_newer(READY));

    app.close_banner();
    assert_eq!(app.banner(), None);
    let ready = Some("1.1".into());
    assert_eq!(app.in_about(), Update::Failed { ready });
    app.desk.open_at(Row::Version).keys("tab enter");
    app.until_log("quit");
    let busy = app.in_about();
    assert!(matches!(busy, Update::Ready { is_busy: true, .. }));
}

#[gpui::test]
fn a_server_that_wants_to_be_left_alone_is(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-wait", true, cx);
    app.publish(1, "1.0.0");
    let server = &app.desk.screen.server;
    *server.state.retry_after.lock().unwrap() = (3 * 24 * 60 * 60).to_string();
    server.state.cap_status.store(503, Ordering::SeqCst);
    server.answer_only(0);
    app.begin();
    app.until_says(FAILED);
    assert_eq!(app.asked(MANIFEST), 1);
    app.desk.screen.server.answer_only(None);
    app.pass(2 * 24 * HOUR);
    // Not by hand, either.
    app.check_from_menu();
    app.desk.screen.a_while();
    assert_eq!(app.says().as_deref(), Some(FAILED));
    assert_eq!(app.asked(MANIFEST), 1);
    app.pass(25 * HOUR);
    app.until("the look", |update| {
        matches!(update, Update::UpToDate { .. })
    });
    assert_eq!(app.asked(MANIFEST), 2);
}

/// Started from a build folder, or from a place that can't be changed.
#[gpui::test]
fn who_has_to_install_it_by_hand_gets_the_page(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-by-hand", true, cx);
    app.publish(1, "1.1.0");
    let mut setup = app.setup();
    let folder = app.desk.screen.folders.0.data.join("build/allmedia");
    setup.running.program = folder;
    app.begin_with(Some(setup));
    app.until_says("Version 1.1 is available.");
    assert_eq!(app.banner(), is_newer(What::ByHand));
    assert!(matches!(app.in_about(), Update::ByHand { .. }));
    app.desk.screen.a_while();
    assert_eq!(app.asked(FILE), 0);
    app.desk.screen.place("banner Version 1.1 is available.");
    app.press("banner button 0");
    let page = format!("{REPOSITORY}/releases/latest");
    assert_eq!(app.pages.take(), [&*page]);
    // It has one button, and the one in About does the same.
    assert!(!app.desk.screen.has_drawn("banner button 1"));
    let mut pane = app.desk.open_at(Row::Version);
    pane.keys("tab enter");
    assert_eq!(*app.pages.borrow(), [page]);
}

#[gpui::test]
fn whats_new_leads_only_to_the_project(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-notes", false, cx);
    let elsewhere = "https://github.com.example.com/releases";
    app.publish_with(1, "1.1.0", elsewhere, &body(1000), &app.key);
    app.begin();
    app.check_from_menu();
    app.until_says("Version 1.1 is available.");
    let banner = app.banner().expect("the banner");
    assert!(!banner.has_notes);
    app.desk.screen.cx.update(|_, cx| updates::open_notes(cx));
    app.desk.screen.cx.run_until_parked();
    assert_eq!(*app.pages.borrow(), [""; 0]);
}

// ---- the restart -----------------------------------------------------------------------

/// What is downloaded while the app restarts, and how much there is of it.
const BIG: usize = 4 << 20;

#[gpui::test]
fn a_restart_saves_installs_and_goes_on_where_it_was(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-restart", true, cx);
    app.publish(1, "1.1.0");
    app.installer.core = Some(app.desk.screen.core());
    app.begin();
    app.until_says("Version 1.1 is ready.");
    let id = app
        .desk
        .screen
        .download("/big.bin", BIG, JobState::Downloading);
    app.press("banner button 0");
    app.until_log("quit");
    // It had stopped and waited in its queue before the first step.
    let steps = ["Queued", "plan", "carry out", "start again", "quit"];
    assert_eq!(app.log(), steps);
    assert_eq!(app.desk.screen.told(), [""; 0]);

    let key = app.key;
    let ground = app.desk.quit();
    ground.server.set_chunk_delay("/big.bin", Duration::ZERO);
    let from = ground.server.state.requests_to("/big.bin").len();
    let mut app = Updated::bare(ground, key, cx);
    app.desk.screen.until("the download", |view| {
        view.list.get(id).is_some_and(|row| row.is_done())
    });
    let file = app.desk.screen.folders.0.downloads.join("big.bin");
    let whole = app.desk.screen.server.add_file("/big.bin", BIG, "\"v1\"");
    assert!(fs::read(file).unwrap() == *whole);
    // It went on, and did not start over.
    let asked = app.desk.screen.server.state.requests_to("/big.bin");
    let ranges = asked[from..].iter().filter_map(|one| one.header("range"));
    let ranges: Vec<_> = ranges.filter(|range| *range != "bytes=0-0").collect();
    assert!(!ranges.is_empty());
    assert!(
        ranges.iter().all(|range| !range.starts_with("bytes=0-")),
        "{ranges:?}"
    );
}

/// Every start with the setting on looks, and the banner is there already.
#[gpui::test]
fn a_restart_does_not_wait_for_a_look(cx: &mut TestAppContext) {
    for (fails, last) in [(None, "quit"), (Some("plan"), "plan")] {
        let name = format!("update-at-once-{last}");
        let mut app = Updated::with_one_ready(&name, cx);
        app.installer.fails = fails;
        let gate = app.desk.screen.server.hold(MANIFEST, 0);
        app.begin();
        app.until("the request", |_| gate.held() == 1);
        assert_eq!(app.in_about(), Update::Checking);
        assert_eq!(app.banner(), is_newer(READY));

        app.press("banner button 0");
        app.until_log(last);
        if fails.is_none() {
            let steps = ["plan", "carry out", "start again", "quit"];
            assert_eq!(app.log(), steps);
            continue;
        }
        // The app goes on, and so does the looking.
        app.until("the refusal", |update| {
            matches!(update, Update::Ready { is_busy: false, .. })
        });
        assert_eq!(app.desk.screen.told(), [InstallError::NoApp.to_string()]);
        gate.open();
        let before = app.asked(MANIFEST);
        app.pass(GLANCE);
        app.until_says("Version 1.1 is ready.");
        assert_eq!(app.asked(MANIFEST), before + 1);
    }
}

#[gpui::test]
fn a_step_that_fails_leaves_the_app_as_it_was(cx: &mut TestAppContext) {
    for (fails, steps) in [
        ("plan", &["plan"][..]),
        ("carry out", &["plan", "carry out"]),
        ("start again", &["plan", "carry out", "start again"]),
    ] {
        let mut app = Updated::new(&format!("update {fails}"), true, cx);
        app.publish(1, "1.1.0");
        app.installer.fails = Some(fails);
        app.begin();
        app.until_says("Version 1.1 is ready.");
        let id = app
            .desk
            .screen
            .download("/big.bin", BIG, JobState::Downloading);
        // From About, this time.
        app.desk.open_at(Row::Version).keys("tab enter");
        app.desk
            .screen
            .until("the reason", |view| view.newer == is_newer(READY));
        let end = Instant::now() + PATIENCE;
        while app.desk.screen.told().is_empty() {
            assert!(Instant::now() < end, "timed out waiting for the reason");
            app.desk.screen.a_while();
        }
        assert_eq!(app.log(), steps);
        assert_eq!(app.desk.screen.told(), [InstallError::NoApp.to_string()]);
        assert_eq!(app.says().as_deref(), Some("Version 1.1 is ready."));
        // Nobody has to have it go on.
        let server = &app.desk.screen.server;
        server.set_chunk_delay("/big.bin", Duration::ZERO);
        app.desk.screen.until("the download", |view| {
            view.list.get(id).is_some_and(|row| row.is_done())
        });
    }
}

/// The new version is up: the one before it, which the install has put aside, and
/// the file it came from are of no more use.
#[gpui::test]
fn the_start_after_an_update_cleans_up(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-cleans", false, cx);
    let setup = app.setup();
    let program = setup.running.program.clone();
    let bundle = program.ancestors().nth(3).unwrap().to_owned();
    let list = "<plist><dict>\
        <key>CFBundleExecutable</key><string>allmedia</string>\
        <key>CFBundleIdentifier</key><string>example.app</string>\
        <key>CFBundleShortVersionString</key><string>1.0.0</string>\
        </dict></plist>";
    fs::write(bundle.join("Contents/Info.plist"), list).unwrap();
    let old = bundle.with_file_name(".All Media Downloader.app.update-old");
    fs::create_dir(&old).unwrap();
    fs::write(old.join("program"), "the one before").unwrap();
    let folder = setup.config.folder.clone();
    fs::create_dir(&folder).unwrap();
    let file = folder.join("update-1.0.0-0123456789abcdef.dmg");
    fs::write(&file, "its image").unwrap();

    app.begin_with(Some(setup));
    app.until("the end of both", |_| !old.exists() && !file.exists());
    assert!(program.is_file());
}

/// The file was changed after the user was told that it is ready.
#[gpui::test]
fn a_file_that_has_changed_is_not_installed(cx: &mut TestAppContext) {
    let mut app = Updated::new("update-changed", true, cx);
    app.publish(1, "1.1.0");
    app.begin();
    app.until_says("Version 1.1 is ready.");
    let folder = app.desk.screen.folders.0.data.join("updates");
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ending| ending == "dmg") {
            fs::write(path, body(300_000 - 1)).unwrap();
        }
    }
    app.press("banner button 0");
    app.until("the refusal", |update| *update == Update::NotChecked);
    assert_eq!(app.log(), [""; 0]);
    assert_eq!(app.banner(), None);
    assert_eq!(app.desk.screen.told(), [InstallError::Changed.to_string()]);
    // And the next look gets it again.
    app.check_from_menu();
    app.until_says("Version 1.1 is ready.");
}
