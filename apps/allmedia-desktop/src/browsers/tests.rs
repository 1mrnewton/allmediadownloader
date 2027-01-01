//! The row and its panel in the settings window, over a folder that stands in
//! for the computer and scripts that stand in for the native host. One test
//! has the real one, and the socket of an app.

use std::{
    cell::{Cell, RefCell},
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    thread,
    time::{Duration, Instant, SystemTime},
};

use allmedia_core::{Core, CoreConfig, Settings};
use allmedia_ipc::Extension as Speaker;
use gpui::{
    AppContext as _, Entity, KeyDownEvent, Keystroke, Modifiers, MouseButton, Task, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::{Value, json};

use super::{
    folder::tests::put_extension,
    host::{
        Stop,
        tests::{REMOVE_ENTRY, WRITE_ENTRY, arguments, entry, stand_in},
    },
    *,
};
use crate::{
    input,
    instance::{Place, take_place},
    paths::SaveFolder,
    settings::{Facts, Ffmpeg, NO_UPDATES, Options, Row, SettingsView, parts::ReturnHeld},
    testing::{self, PATIENCE},
    theme::{KeyboardNav, ReduceMotion, SETTINGS_DEFAULT, SETTINGS_MIN, SP_8, TEXT_MD, Theme},
};

const ID: &str = "abcdefghijklmnopabcdefghijklmnop";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The settings window at the section with the browsers.
struct Stage<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<SettingsView>,
    heard: Browsers,
    /// How far the clock is ahead.
    ahead: Rc<Cell<Duration>>,
    /// The folders that were shown.
    shown: Rc<RefCell<Vec<PathBuf>>>,
    folders: testing::Folders,
}

/// Where the programs of the app are in these tests.
fn programs(folders: &testing::Folders) -> PathBuf {
    folders.0.data.join("programs")
}

fn open<'a>(name: &str, here: &[Browser], cx: &'a mut TestAppContext) -> Stage<'a> {
    open_with(name, here, Theme::dark(), |setup| setup, cx)
}

/// With these browsers on the computer. Only what is in the folder of the
/// test is looked at and written to.
fn open_with<'a>(
    name: &str,
    here: &[Browser],
    theme: Theme,
    change: impl FnOnce(Setup) -> Setup,
    cx: &'a mut TestAppContext,
) -> Stage<'a> {
    let folders = testing::Folders::new(&format!("set-up-{name}"));
    let computer = folders.0.data.join("computer");
    let programs = programs(&folders);
    for kind in ["chromium", "firefox"] {
        put_extension(&programs.join("browser-extension").join(kind));
    }
    stand_in(&programs, "exit 0");
    let machine = Machine::under(&computer);
    for browser in here {
        machine.add(*browser);
    }
    let heard = Browsers::of(&folders.0.data);
    let ahead: Rc<Cell<Duration>> = Rc::default();
    let shown: Rc<RefCell<Vec<PathBuf>>> = Rc::default();
    let setup = change(Setup {
        heard: heard.clone(),
        host: Host::beside(&programs, machine.root()).within(PATIENCE),
        machine,
        folders: Folders::of(&programs),
        now: Rc::new({
            let ahead = ahead.clone();
            move || SystemTime::now() + ahead.get()
        }),
        show: Rc::new({
            let shown = shown.clone();
            move |folder, _| shown.borrow_mut().push(folder.to_owned())
        }),
    });
    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_global(theme);
        cx.set_global(ReduceMotion(true));
        cx.set_global(KeyboardNav::default());
        input::bind_keys(cx);
    });
    let options = Options {
        font: ".SystemUIFont",
        downloads: SaveFolder {
            system: "/downloads".into(),
            given: None,
        },
        hidden: Vec::new(),
        browsers: Some(setup),
        cookies: None,
        no_notifications: None,
        pick_path: Rc::new(|_, _, _| Task::ready(None)),
    };
    let facts = Facts {
        version: "1.0".into(),
        update: NO_UPDATES,
        ffmpeg: Ffmpeg::LOOKING,
    };
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut view = SettingsView::new(Settings::default(), facts, options, window, cx);
        view.show(Row::Extension, window, cx);
        view
    });
    let (width, height) = SETTINGS_DEFAULT;
    cx.simulate_resize(size(px(width), px(height)));
    cx.update(|window, _| window.activate_window());
    let mut stage = Stage {
        cx,
        view,
        heard,
        ahead,
        shown,
        folders,
    };
    stage.until("the browsers", |stage| stage.lines().is_some());
    stage
}

impl Stage<'_> {
    fn until(&mut self, what: &str, holds: impl Fn(&mut Self) -> bool) {
        let end = Instant::now() + PATIENCE;
        loop {
            self.cx.run_until_parked();
            if holds(self) {
                return;
            }
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn lines(&mut self) -> Option<Vec<[String; 3]>> {
        self.view
            .read_with(self.cx, |view, cx| view.browser_lines(cx))
    }

    /// What is known of the browser on the first line.
    fn standing(&mut self) -> String {
        self.cx.run_until_parked();
        self.lines().unwrap().remove(0)[1].clone()
    }

    fn panel(&mut self) -> Option<Entity<Panel>> {
        self.cx.run_until_parked();
        self.view.read_with(self.cx, |view, _| view.browser_panel())
    }

    fn texts(&mut self) -> Vec<String> {
        let panel = self.panel().expect("the panel");
        panel.read_with(self.cx, |panel, cx| panel.texts(cx))
    }

    fn says(&mut self, text: &str) -> bool {
        self.texts().iter().any(|said| said == text)
    }

    fn id_error(&mut self) -> Option<String> {
        let panel = self.panel()?;
        panel.read_with(self.cx, |panel, cx| panel.id_error(cx))
    }

    /// Lets the native host end, and says what the panel says of it.
    fn failure(&mut self) -> Option<String> {
        self.until("the native host", |stage| {
            let panel = stage.panel().expect("the panel");
            !panel.read_with(stage.cx, |panel, _| panel.is_connecting())
        });
        let panel = self.panel()?;
        panel.read_with(self.cx, |panel, _| panel.failure())
    }

    fn focused(&mut self) -> Option<&'static str> {
        let panel = self.panel()?;
        (self.cx).update(|window, cx| panel.read(cx).focused(window, cx))
    }

    /// The browser whose line has the focus.
    fn line_focused(&mut self) -> Option<Browser> {
        let view = self.view.clone();
        self.cx
            .update(|window, cx| view.read(cx).browser_focus(window))
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn type_in(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    fn click(&mut self, name: &'static str) {
        self.cx.run_until_parked();
        let at = self.cx.debug_bounds(name).expect(name).center();
        self.cx.simulate_click(at, Modifiers::none());
        self.cx.run_until_parked();
    }

    /// What the browser's extension says when the browser has started.
    fn hear(&mut self, browser: Browser) {
        let speaker = Speaker::new(browser.as_heard(), "0.1.0").unwrap();
        self.heard.heard(speaker);
        self.cx.run_until_parked();
    }

    fn arguments(&self) -> Vec<String> {
        arguments(&programs(&self.folders))
    }

    /// The extension that the entry of the stand-in lets in.
    fn entry(&self) -> Option<String> {
        entry(&programs(&self.folders))
    }

    /// What the row says has gone wrong.
    fn refusal(&mut self) -> Option<String> {
        let refusal = (self.view).read_with(self.cx, |view, _| view.extension_refusal());
        refusal.map(|why| why.to_string())
    }

    /// From here on the native host does this.
    fn host_does(&self, then: &str) {
        stand_in(&programs(&self.folders), then);
    }

    fn root(&self) -> PathBuf {
        self.folders.0.data.join("computer")
    }

    fn clipboard(&mut self) -> Option<String> {
        let item = self.cx.update(|_, cx| cx.read_from_clipboard());
        item?.text()
    }
}

// ---- the row ---------------------------------------------------------------------

#[gpui::test]
fn there_is_a_line_for_each_browser_that_is_here(cx: &mut TestAppContext) {
    let here = [Browser::Firefox, Browser::Edge];
    let mut stage = open("lines", &here, cx);
    let line = |name: &str| [name, "Not set up", "Set up…"].map(str::to_owned);
    assert_eq!(stage.lines().unwrap(), [line("Edge"), line("Firefox")]);
    for name in ["browser Edge", "browser Firefox"] {
        assert!(stage.cx.debug_bounds(name).is_some());
    }
    assert!(stage.cx.debug_bounds("browser Chrome").is_none());
    assert!(stage.cx.debug_bounds("no browser").is_none());
}

#[gpui::test]
fn without_a_browser_one_sentence_says_so(cx: &mut TestAppContext) {
    let mut stage = open("none", &[], cx);
    assert_eq!(stage.lines().unwrap().len(), 0);
    assert!(stage.cx.debug_bounds("no browser").is_some());
}

#[gpui::test]
fn a_browser_is_connected_while_it_is_heard_from(cx: &mut TestAppContext) {
    let here = [Browser::Chrome, Browser::Chromium];
    let mut stage = open("clock", &here, cx);
    // One that nobody can set up here, and one that is not on this computer.
    for other in [allmedia_ipc::Browser::Other, allmedia_ipc::Browser::Edge] {
        stage.heard.heard(Speaker::new(other, "0.1.0").unwrap());
    }
    assert_eq!(stage.standing(), "Not set up");
    stage.hear(Browser::Chrome);
    assert_eq!(
        stage.lines().unwrap(),
        [
            ["Chrome", "Connected", "Disconnect"].map(str::to_owned),
            ["Chromium", "Not set up", "Set up…"].map(str::to_owned),
        ]
    );
    stage.ahead.set(30 * DAY - Duration::from_secs(60));
    assert_eq!(stage.standing(), "Connected");
    stage.ahead.set(31 * DAY);
    let heard = stage.lines().unwrap().remove(0);
    let at = stage.heard.known()[0].at;
    let at = at.duration_since(SystemTime::UNIX_EPOCH).unwrap();
    let at = i64::try_from(at.as_millis()).unwrap();
    let today = crate::format::Day::of(SystemTime::now() + 31 * DAY).unwrap();
    let when = crate::format::when(at, today).unwrap();
    assert_eq!(heard[1], format!("Last heard {when}"));
    assert_eq!(heard[2], "Set up…");
}

// ---- the panel -------------------------------------------------------------------

#[gpui::test]
fn a_wrong_id_is_refused_at_its_field(cx: &mut TestAppContext) {
    let mut stage = open("wrong-id", &[Browser::Chrome], cx);
    stage.click("set up Chrome");
    assert_eq!(stage.focused(), Some("id"));
    stage.keys("enter");
    let empty = "Paste the ID of the extension.";
    assert_eq!(stage.id_error().as_deref(), Some(empty));
    for (wrong, why) in [
        (&ID[1..], "An ID has 32 letters. This one has 31 letters."),
        (
            "abcdefghijklmnopabcdefghijklmnoq",
            "An ID has only small letters, from a to p.",
        ),
        (
            " abcdefghijklmnopabcdefghijklmnop",
            "There’s a space before or after the ID.",
        ),
        (
            "abcdefghijklmnopabcdefghijklmnop ",
            "There’s a space before or after the ID.",
        ),
    ] {
        stage.keys("secondary-a");
        stage.type_in(wrong);
        assert_eq!(stage.id_error(), None, "it was changed");
        stage.click("set up action");
        assert_eq!(stage.id_error().as_deref(), Some(why));
        assert_eq!(stage.focused(), Some("id"));
    }
    // Leaving the field is enough to be told, unless nothing is there.
    stage.keys("secondary-a");
    stage.type_in("xyz");
    stage.keys("tab");
    assert!(stage.id_error().is_some());
    stage.keys("shift-tab secondary-a backspace tab");
    assert_eq!(stage.id_error(), None);
    assert_eq!(stage.arguments(), [""; 0], "the host was started");
}

#[gpui::test]
fn the_right_id_starts_the_host_with_these_arguments(cx: &mut TestAppContext) {
    for (browser, word, set_up) in [
        (Browser::Chrome, "chrome", "set up Chrome"),
        (Browser::Edge, "edge", "set up Edge"),
        (Browser::Chromium, "chromium", "set up Chromium"),
        (Browser::Firefox, "firefox", "set up Firefox"),
    ] {
        let mut stage = open(&format!("right-{word}"), &[browser], cx);
        stage.click(set_up);
        let id = if browser == Browser::Firefox {
            "allmedia@1mrnewton.github.io"
        } else {
            stage.type_in(ID);
            ID
        };
        stage.click("set up action");
        assert_eq!(stage.failure(), None);
        let root = stage.root();
        let root = root.to_str().unwrap();
        let expected = ["install", "--browser", word, "--id", id, "--root", root];
        assert_eq!(stage.arguments(), expected);
        // That the host did it is no proof that the extension is there.
        assert!(stage.says("Not connected yet"));
        assert!(!stage.says("Connected"));
        assert_eq!(stage.standing(), "Not set up");
        stage.hear(browser);
        assert!(stage.says("Connected"));
        stage.click("set up action");
        assert!(stage.panel().is_none());
        assert_eq!(stage.standing(), "Connected");
    }
}

#[test]
fn the_id_for_firefox_is_that_of_the_add_on() {
    let manifest = include_str!("../../../../extensions/browser/manifest.firefox.json");
    let manifest: Value = serde_json::from_str(manifest).unwrap();
    let id = &manifest["browser_specific_settings"]["gecko"]["id"];
    assert_eq!(id, super::panel::FIREFOX_ID);
}

#[gpui::test]
fn a_host_that_does_not_do_it_gives_one_sentence(cx: &mut TestAppContext) {
    let mut stage = open("failures", &[Browser::Chrome], cx);
    stage.click("set up Chrome");
    stage.type_in(ID);
    for (then, said) in [
        (
            "exit 1",
            "Couldn’t connect Chrome. Open the log for details.",
        ),
        (
            "echo /home/x/app.allmedia.host.json; echo no >&2; exit 3",
            "Another program has this entry, left as it is: \
             /home/x/app.allmedia.host.json",
        ),
    ] {
        stage.host_does(then);
        stage.click("set up action");
        assert_eq!(stage.failure().as_deref(), Some(said));
        assert!(stage.cx.debug_bounds("failure").is_some());
    }
    fs::remove_dir_all(programs(&stage.folders)).unwrap();
    stage.click("set up action");
    let missing = "A part of the app is missing. Install All Media Downloader again.";
    assert_eq!(stage.failure().as_deref(), Some(missing));
    // The steps are still there, and it can be tried again.
    fs::create_dir_all(programs(&stage.folders)).unwrap();
    stage.host_does("exit 0");
    stage.click("set up action");
    assert_eq!(stage.failure(), None);
    assert!(stage.says("Not connected yet"));
}

#[gpui::test]
fn a_host_that_hangs_is_not_waited_for(cx: &mut TestAppContext) {
    let soon = |setup: Setup| Setup {
        host: setup.host.within(Duration::from_millis(200)),
        ..setup
    };
    let mut stage = open_with("hangs", &[Browser::Edge], Theme::dark(), soon, cx);
    stage.host_does("exec sleep 600");
    stage.click("set up Edge");
    stage.type_in(ID);
    stage.click("set up action");
    let silent = "Couldn’t connect Edge: there was no answer in time. Try again.";
    assert_eq!(stage.failure().as_deref(), Some(silent));
}

#[gpui::test]
fn a_browser_is_disconnected_by_the_host(cx: &mut TestAppContext) {
    let mut stage = open("disconnect", &[Browser::Chrome], cx);
    stage.hear(Browser::Chrome);
    stage.host_does("echo /x/theirs.json; exit 3");
    stage.click("set up Chrome");
    let refusal = |stage: &mut Stage| {
        stage
            .view
            .read_with(stage.cx, |view, _| view.extension_refusal())
    };
    stage.until("the answer", |stage| refusal(stage).is_some());
    let said = "Another program has this entry, left as it is: /x/theirs.json";
    assert_eq!(refusal(&mut stage).unwrap().as_ref(), said);
    assert_eq!(stage.standing(), "Connected");

    stage.host_does("exit 0");
    stage.click("set up Chrome");
    stage.until("the end", |stage| stage.standing() == "Not set up");
    assert_eq!(refusal(&mut stage), None);
    let root = stage.root();
    let root = root.to_str().unwrap();
    let expected = ["uninstall", "--browser", "chrome", "--root", root];
    assert_eq!(stage.arguments(), expected);
    // Also after the app was started again.
    assert_eq!(Browsers::of(&stage.folders.0.data).known(), []);
    // The same place sets it up now. The second half of a double click there
    // is not meant for that.
    assert!(stage.panel().is_none());
}

#[gpui::test]
fn what_is_needed_in_the_browser_can_be_copied(cx: &mut TestAppContext) {
    for (browser, set_up, page, folder) in [
        (
            Browser::Edge,
            "set up Edge",
            "edge://extensions",
            "browser-extension/chromium",
        ),
        (
            Browser::Firefox,
            "set up Firefox",
            "about:debugging",
            "browser-extension/firefox",
        ),
    ] {
        let mut stage = open(&format!("copy-{}", browser.word()), &[browser], cx);
        stage.click(set_up);
        stage.click("copy page");
        assert_eq!(stage.clipboard().as_deref(), Some(page));
        stage.click("copy path");
        let copied = PathBuf::from(stage.clipboard().unwrap());
        let folder = programs(&stage.folders).join(folder);
        assert_eq!(copied, folder.canonicalize().unwrap());
        assert!(stage.shown.borrow().is_empty());
        stage.click("show folder");
        assert_eq!(*stage.shown.borrow(), [copied]);
        // It is the panel's, and not the window's behind it.
        assert!(stage.panel().is_some());
    }
}

#[gpui::test]
fn from_a_place_that_does_not_last_nothing_is_set_up(cx: &mut TestAppContext) {
    let copy = |setup: Setup| Setup {
        folders: Folders::of(Path::new("/x/AppTranslocation/1/d/App.app/Contents/MacOS")),
        ..setup
    };
    let mut stage = open_with("passing", &[Browser::Chrome], Theme::dark(), copy, cx);
    stage.click("set up Chrome");
    assert!(stage.texts()[1].starts_with("macOS runs the app from a place that doesn’t last"));
    assert!(stage.cx.debug_bounds("copy page").is_none());
    assert_eq!(stage.focused(), Some("action"));
    stage.keys("enter");
    assert!(stage.panel().is_none());
    assert_eq!(stage.arguments(), [""; 0], "the host was started");
}

// ---- while the native host is at work --------------------------------------------

impl Stage<'_> {
    /// Presses these keys at once, one after the other: nothing that the first
    /// one asks for is done before the last one.
    fn keys_at_once(&mut self, keys: &[&str]) {
        for key in keys {
            let key = Keystroke::parse(key).unwrap();
            self.cx
                .update(|window, cx| window.dispatch_keystroke(key, cx));
        }
    }

    fn is_connecting(&mut self) -> bool {
        // Not by way of `panel`, which lets everything go on.
        let panel = self.view.read_with(self.cx, |view, _| view.browser_panel());
        panel.is_some_and(|panel| panel.read_with(self.cx, |panel, _| panel.is_connecting()))
    }

    /// The list behind the panel that is open.
    fn list(&mut self) -> Entity<List> {
        let panel = self.panel().expect("the panel");
        panel.read_with(self.cx, |panel, _| panel.list())
    }

    /// Until the line's button can be pressed again.
    fn until_idle(&mut self, list: &Entity<List>) {
        self.until("the native host", |stage| {
            list.read_with(stage.cx, |list, _| {
                Browser::ALL
                    .iter()
                    .all(|browser| !list.is_working(*browser))
            })
        });
    }
}

/// Presses Connect, and Cancel when the native host has done it and nobody has
/// heard of that yet.
fn cancel_at_work(stage: &mut Stage, id: &str) {
    let list = stage.list();
    stage.type_in(id);
    stage.keys_at_once(&["enter"]);
    assert!(stage.is_connecting());
    while stage.entry().as_deref() != Some(id) {
        assert!(
            stage.cx.executor().tick(),
            "the native host was not started"
        );
    }
    assert!(stage.is_connecting());
    stage.keys_at_once(&["escape"]);
    assert!(stage.panel().is_none());
    stage.until_idle(&list);
}

/// A native host that does what it is asked to, and what undoes a setup only
/// after much more time than a setup has left once it was given up.
fn slow(setup: Setup) -> Setup {
    let host = setup.host.and_then(Duration::from_millis(50));
    Setup { host, ..setup }
}

const OTHER_ID: &str = "ponmlkjihgfedcbaponmlkjihgfedcba";

#[gpui::test]
fn what_is_cancelled_at_work_is_undone(cx: &mut TestAppContext) {
    let here = [Browser::Chrome, Browser::Firefox];
    let mut stage = open_with("cancelled", &here, Theme::dark(), slow, cx);
    let undoes = format!("{REMOVE_ENTRY}; else {WRITE_ENTRY}");
    stage.host_does(&format!(
        "if [ $1 = uninstall ]; then sleep 0.5; {undoes}; fi"
    ));
    stage.click("set up Chrome");
    cancel_at_work(&mut stage, ID);
    let root = stage.root();
    let root = root.to_str().unwrap();
    let back = ["uninstall", "--browser", "chrome", "--root", root];
    assert_eq!(stage.arguments(), back);
    assert_eq!(stage.entry(), None);
    assert_eq!(stage.standing(), "Not set up");
    assert_eq!(stage.refusal(), None);

    // It can be set up again, and is then.
    stage.click("set up Chrome");
    let list = stage.list();
    stage.type_in(ID);
    stage.keys("enter");
    assert_eq!(stage.failure(), None);
    stage.keys("escape");
    stage.until_idle(&list);
    assert_eq!(stage.entry().as_deref(), Some(ID));

    // One that did not do it has left nothing to undo.
    stage.host_does("exit 1");
    stage.click("set up Firefox");
    stage.keys_at_once(&["enter"]);
    while stage.arguments()[2] != "firefox" {
        assert!(stage.cx.executor().tick());
    }
    stage.keys_at_once(&["escape"]);
    stage.until_idle(&list);
    assert_eq!(stage.arguments()[..3], ["install", "--browser", "firefox"]);
    assert!(stage.panel().is_none() && stage.refusal().is_none());
}

/// Before the native host has begun there is nothing to undo.
#[gpui::test]
fn what_is_cancelled_at_once_does_not_begin(cx: &mut TestAppContext) {
    let mut stage = open("cancelled-at-once", &[Browser::Chrome], cx);
    stage.click("set up Chrome");
    let list = stage.list();
    stage.type_in(ID);
    stage.keys_at_once(&["enter", "escape"]);
    stage.until_idle(&list);
    assert!(stage.panel().is_none() && stage.arguments().is_empty());
}

/// Whether it was heard, once or never, says nothing of that.
#[gpui::test]
fn an_entry_that_was_there_before_is_there_again(cx: &mut TestAppContext) {
    let mut stage = open("cancelled-again", &[Browser::Chrome], cx);
    stage.host_does(WRITE_ENTRY);
    stage.click("set up Chrome");
    stage.type_in(ID);
    stage.keys("enter");
    assert_eq!(stage.failure(), None);
    stage.keys("enter");
    assert_eq!(stage.standing(), "Not set up");

    stage.click("set up Chrome");
    cancel_at_work(&mut stage, OTHER_ID);
    assert_eq!(stage.entry().as_deref(), Some(ID));

    stage.hear(Browser::Chrome);
    stage.ahead.set(31 * DAY);
    stage.view.update(stage.cx, |_, cx| cx.notify());
    stage.click("set up Chrome");
    cancel_at_work(&mut stage, OTHER_ID);
    assert_eq!(stage.entry().as_deref(), Some(ID));
    assert_eq!(stage.refusal(), None);
}

#[gpui::test]
fn what_could_not_be_undone_is_told(cx: &mut TestAppContext) {
    let mut stage = open("not-undone", &[Browser::Chrome], cx);
    stage.host_does(&format!(
        "if [ $1 = uninstall ]; then exit 1; fi; {WRITE_ENTRY}"
    ));
    stage.click("set up Chrome");
    cancel_at_work(&mut stage, ID);
    let told = "Couldn’t undo the setup of Chrome. Open the log for details.";
    stage.until("the reason", |stage| stage.refusal().is_some());
    assert_eq!(stage.refusal().as_deref(), Some(told));
    // It is gone with the next try.
    stage.click("set up Chrome");
    assert_eq!(stage.refusal(), None);
}

/// An error that comes or goes between the press and its end would take the
/// button away from under it.
#[gpui::test]
fn no_error_moves_the_buttons(cx: &mut TestAppContext) {
    const PLACES: [&str; 3] = ["panel", "set up cancel", "set up action"];
    let mut stage = open("still", &[Browser::Chrome, Browser::Firefox], cx);
    for (width, height) in [SETTINGS_DEFAULT, SETTINGS_MIN] {
        stage.cx.simulate_resize(size(px(width), px(height)));
        for (set_up, has_id) in [("set up Chrome", true), ("set up Firefox", false)] {
            stage.click(set_up);
            let places = |stage: &mut Stage| {
                stage.cx.run_until_parked();
                PLACES.map(|name| stage.cx.debug_bounds(name).expect(name))
            };
            let still = places(&mut stage);
            if has_id {
                stage.type_in("abc");
                assert_eq!(places(&mut stage), still);
                // The field loses the focus with the press, and says so.
                let at = still[2].center();
                let (left, none) = (MouseButton::Left, Modifiers::none());
                stage.cx.simulate_mouse_down(at, left, none);
                assert!(stage.id_error().is_some());
                assert_eq!(places(&mut stage), still);
                stage.cx.simulate_mouse_up(at, left, none);
                let error = stage.cx.debug_bounds("id error").unwrap();
                assert!(error.bottom() <= still[2].top() && error.left() > still[0].left());
                stage.keys("secondary-a");
                stage.type_in(ID);
            }
            for then in [
                "exit 1",
                "echo /home/x/.config/a-browser/NativeMessagingHosts/a.json; exit 3",
            ] {
                stage.host_does(then);
                stage.click("set up action");
                assert!(stage.failure().is_some());
                assert_eq!(places(&mut stage), still, "{then}");
                let line = stage.cx.debug_bounds("failure").unwrap();
                assert!(line.bottom() <= still[2].top() && line.right() <= still[0].right());
            }
            // The path is as long as there is room for.
            let cut = "problem: Another program has this entry, left as it is: \
                       …/a.json";
            assert!(stage.cx.debug_bounds(cut).is_some());
            stage.keys("escape");
        }
    }
}

// ---- a Snap or a Flatpak ---------------------------------------------------------

/// None of them is on a Mac, so the panel is told here what was found.
#[gpui::test]
fn of_a_browser_that_is_shut_in_one_sentence_says_so(cx: &mut TestAppContext) {
    let mut setup = None;
    let keep = |it: Setup| {
        setup = Some(it.clone());
        it
    };
    let _stage = open_with("shut-in", &[], Theme::dark(), keep, cx);
    let found = Found {
        browser: Browser::Chromium,
        is_shut_in: true,
    };
    let (panel, cx) = cx.add_window_view(|window, cx| {
        let list = cx.new(|cx| List::new(setup.unwrap(), cx));
        Panel::open(list, found, ReturnHeld::default(), window, cx)
    });
    let (width, height) = SETTINGS_MIN;
    cx.simulate_resize(size(px(width), px(height)));
    let warning = "A Snap or Flatpak may not be allowed to talk to other apps.";
    let look = |cx: &mut VisualTestContext, controls: &[&'static str]| {
        cx.run_until_parked();
        let texts = panel.read_with(cx, |panel, cx| panel.texts(cx));
        let about = |text: &&String| text.contains("Snap") || text.contains("may talk");
        assert_eq!(texts.iter().filter(about).collect::<Vec<_>>(), [warning]);
        let line = cx.debug_bounds("shut in").unwrap();
        assert_eq!(line.size.height, px(TEXT_MD.line + 2. * SP_8), "one line");
        let whole = cx.debug_bounds("panel").unwrap();
        assert!(whole.top() >= px(0.) && whole.bottom() <= px(height));
        for name in controls {
            let control = cx.debug_bounds(name).expect(name);
            assert!(whole.contains(&control.origin) && whole.contains(&control.bottom_right()));
        }
        texts
    };
    look(cx, &["copy page", "set up cancel", "set up action"]);
    cx.simulate_input(ID);
    cx.simulate_keystrokes("enter");
    let end = Instant::now() + PATIENCE;
    while panel.read_with(cx, |panel, _| panel.is_connecting()) {
        assert!(Instant::now() < end, "the native host doesn't end");
        cx.run_until_parked();
        thread::sleep(Duration::from_millis(5));
    }
    let texts = look(cx, &["set up action"]);
    let open = "Open the extension in Chromium once, from the toolbar or its Extensions button.";
    assert_eq!(texts[1], open);
}

// ---- the keyboard ----------------------------------------------------------------

#[gpui::test]
fn all_of_it_can_be_done_with_the_keyboard_in_both_themes(cx: &mut TestAppContext) {
    for (name, theme) in [("dark", Theme::dark()), ("light", Theme::light())] {
        let here = [Browser::Chrome, Browser::Firefox];
        let mut stage = open_with(&format!("keys-{name}"), &here, theme, |setup| setup, cx);
        while stage.line_focused() != Some(Browser::Chrome) {
            stage.keys("tab");
        }
        stage.keys("space");
        assert_eq!(stage.focused(), Some("id"));
        // Round, and nothing outside of the panel.
        let mut round = Vec::new();
        for _ in 0..7 {
            stage.keys("tab");
            round.push(stage.focused().unwrap());
        }
        let expected = [
            "cancel",
            "action",
            "copy page",
            "show folder",
            "copy path",
            "id",
            "cancel",
        ];
        assert_eq!(round, expected);
        stage.keys("shift-tab");
        assert_eq!(stage.focused(), Some("id"));
        stage.keys("shift-tab space");
        assert!(stage.clipboard().unwrap().ends_with("chromium"));
        stage.keys("shift-tab space");
        assert_eq!(stage.shown.borrow().len(), 1);
        stage.keys("shift-tab space");
        assert_eq!(stage.clipboard().as_deref(), Some("chrome://extensions"));

        // Escape leaves everything as it was, also from the field.
        stage.keys("shift-tab shift-tab shift-tab");
        assert_eq!(stage.focused(), Some("id"));
        stage.type_in("abc");
        stage.keys("escape");
        assert!(stage.panel().is_none());
        assert_eq!(stage.line_focused(), Some(Browser::Chrome));
        assert_eq!(stage.arguments(), [""; 0]);

        stage.keys("space");
        stage.type_in(ID);
        stage.keys("enter");
        assert_eq!(stage.failure(), None);
        assert_eq!(stage.focused(), Some("action"));
        stage.hear(Browser::Chrome);
        assert!(stage.says("Connected"));
        stage.keys("enter");
        assert!(stage.panel().is_none());
        // On the same line, whose button says something else now.
        assert_eq!(stage.line_focused(), Some(Browser::Chrome));
        stage.keys("space");
        stage.until("the end", |stage| stage.standing() == "Not set up");
        assert_eq!(stage.line_focused(), Some(Browser::Chrome));

        // Firefox has a fixed ID, and Return is enough.
        stage.keys("tab enter");
        assert_eq!(stage.focused(), Some("action"));
        stage.keys("enter");
        assert_eq!(stage.failure(), None);
        assert_eq!(stage.arguments()[..3], ["install", "--browser", "firefox"]);
        stage.keys("escape");
        assert_eq!(stage.line_focused(), Some(Browser::Firefox));
    }
}

#[gpui::test]
fn the_press_that_opened_the_panel_does_not_answer_it(cx: &mut TestAppContext) {
    let here = [Browser::Chrome, Browser::Firefox];
    let mut stage = open("held", &here, cx);
    for (browser, error) in [(Browser::Chrome, None), (Browser::Firefox, None)] {
        while stage.line_focused() != Some(browser) {
            stage.keys("tab");
        }
        stage.keys("enter");
        assert!(stage.panel().is_some());
        let held = KeyDownEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
            is_held: true,
        };
        for _ in 0..3 {
            stage.cx.simulate_event(held.clone());
        }
        assert_eq!(stage.id_error(), error);
        assert_eq!(stage.arguments(), [""; 0]);
        stage.keys("escape");
    }
}

// ---- how it looks ----------------------------------------------------------------

/// The panel is inside of the window, and what is in it is inside of that.
fn assert_fits(stage: &mut Stage, controls: &[&'static str]) {
    stage.cx.run_until_parked();
    let window = stage.cx.update(|window, _| window.viewport_size());
    let panel = stage.cx.debug_bounds("panel").unwrap();
    assert!(panel.top() >= px(0.), "{panel:?} in {window:?}");
    assert!(panel.bottom() <= window.height, "{panel:?} in {window:?}");
    assert!(panel.left() >= px(0.) && panel.right() <= window.width);
    for name in controls {
        let control = stage.cx.debug_bounds(name).expect(name);
        assert!(
            panel.contains(&control.origin) && panel.contains(&control.bottom_right()),
            "{name}: {control:?} in {panel:?}"
        );
    }
}

#[gpui::test]
fn the_panel_fits_into_the_smallest_window(cx: &mut TestAppContext) {
    const CONTROLS: [&str; 5] = [
        "copy page",
        "show folder",
        "copy path",
        "set up cancel",
        "set up action",
    ];
    let mut stage = open("smallest", &[Browser::Chromium, Browser::Firefox], cx);
    let (width, height) = SETTINGS_MIN;
    stage.cx.simulate_resize(size(px(width), px(height)));
    // The lines have room for all that they can say.
    stage.hear(Browser::Chromium);
    stage.ahead.set(400 * DAY);
    stage.view.update(stage.cx, |_, cx| cx.notify());
    stage.cx.run_until_parked();
    let content = stage.cx.debug_bounds("content").unwrap();
    let button = stage.cx.debug_bounds("set up Chromium").unwrap();
    assert!(button.right() <= content.right(), "{button:?}");

    stage.host_does("echo /home/x/.config/a-browser/NativeMessagingHosts/a.json; exit 3");
    for set_up in ["set up Chromium", "set up Firefox"] {
        stage.click(set_up);
        assert_fits(&mut stage, &CONTROLS);
        if set_up == "set up Chromium" {
            stage.keys("enter");
            assert!(stage.id_error().is_some());
            assert_fits(&mut stage, &CONTROLS);
            stage.type_in(ID);
        }
        stage.keys("enter");
        assert!(stage.failure().is_some());
        assert_fits(&mut stage, &CONTROLS);
        stage.keys("escape");
    }
    stage.host_does("exit 0");
    stage.click("set up Firefox");
    stage.keys("enter");
    assert_eq!(stage.failure(), None);
    assert_fits(&mut stage, &["state", "set up action"]);
}

#[gpui::test]
fn a_click_beside_the_panel_does_nothing(cx: &mut TestAppContext) {
    let mut stage = open("scrim", &[Browser::Chrome], cx);
    stage.click("set up Chrome");
    let at = point(px(3.), px(300.));
    stage
        .cx
        .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    stage
        .cx
        .simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    assert!(stage.panel().is_some());
}

// ---- with the real programs ------------------------------------------------------

/// The folder with the native host as it is built. It is no part of this
/// crate, so nobody else has seen to it that it is there and up to date.
fn real_programs() -> PathBuf {
    let target = testing::room().parent().unwrap().to_owned();
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let done = Command::new(cargo)
        .args([
            "build",
            "--quiet",
            "--offline",
            "-p",
            "allmedia-native-host",
        ])
        .arg("--target-dir")
        .arg(&target)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
    target.join("debug")
}

/// The manifests in this folder and below.
fn manifests(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).into_iter().flatten() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(manifests(&path));
        } else if path.ends_with("app.allmedia.host.json") {
            found.push(path);
        }
    }
    found
}

/// Starts the program that a manifest names, as the browser does for its
/// extension, with one message. This is its answer.
fn speak(manifest: &Value, data: &Path, message: &Value) -> Value {
    let caller = match &manifest["allowed_origins"][0] {
        Value::String(origin) => origin.clone(),
        _ => manifest["allowed_extensions"][0].as_str().unwrap().into(),
    };
    let mut host = Command::new(manifest["path"].as_str().unwrap())
        .arg(caller)
        .env("ALLMEDIA_DATA_DIR", data)
        // It must not start the app that is installed here.
        .env("ALLMEDIA_APP", data.join("no-such-app"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let message = message.to_string();
    let length = u32::try_from(message.len()).unwrap();
    let mut input = host.stdin.take().unwrap();
    input.write_all(&length.to_ne_bytes()).unwrap();
    input.write_all(message.as_bytes()).unwrap();
    drop(input);
    let mut answer = Vec::new();
    let mut output = host.stdout.take().unwrap();
    output.read_to_end(&mut answer).unwrap();
    assert!(host.wait().unwrap().success());
    serde_json::from_slice(&answer[4..]).unwrap()
}

/// The whole way: from the panel to the manifest that the native host has
/// written, and from the message that this manifest makes possible back to
/// the line in the settings.
#[gpui::test]
fn a_message_through_the_real_host_connects_the_browser(cx: &mut TestAppContext) {
    let real = real_programs();
    let folders = testing::Folders::new("real");
    let data = folders.0.data.clone();
    let Place::App(Ok(claimed)) = take_place(&data, &[]) else {
        panic!("not the app");
    };
    let core = Core::start(CoreConfig::new(&folders.0.downloads)).unwrap();
    let (reception, _tasks) = claimed.serve(core);
    let with_real = {
        let (real, heard) = (real.clone(), reception.browsers());
        move |setup: Setup| Setup {
            host: Host::beside(&real, setup.machine.root()).within(PATIENCE),
            heard,
            ..setup
        }
    };
    let here = [Browser::Chrome, Browser::Firefox];
    let mut stage = open_with("real-row", &here, Theme::dark(), with_real, cx);
    assert_eq!(stage.standing(), "Not set up");
    stage.click("set up Chrome");
    stage.type_in(ID);
    stage.keys("enter");
    assert_eq!(stage.failure(), None);

    let written = manifests(&stage.root());
    let [place] = written.as_slice() else {
        panic!("{written:?}");
    };
    let manifest: Value = serde_json::from_slice(&fs::read(place).unwrap()).unwrap();
    let origin = format!("chrome-extension://{ID}/");
    assert_eq!(manifest["allowed_origins"], json!([origin]));
    let program = Path::new(manifest["path"].as_str().unwrap());
    let host = real.join("allmedia-native-host");
    assert_eq!(
        program.canonicalize().unwrap(),
        host.canonicalize().unwrap()
    );
    // The manifest is there, and nothing has come of it yet: not for the
    // panel and the line, and not for a window that opens now.
    assert!(stage.says("Not connected yet"));
    assert_eq!(stage.standing(), "Not set up");
    let standing = |browser| reception.browsers().standing(browser, SystemTime::now());
    assert_eq!(standing(allmedia_ipc::Browser::Chrome), Standing::NotSetUp);

    // A program that does not say what it is counts for no browser.
    let answer = speak(&manifest, &data, &json!({"v": 1, "id": 1, "type": "ping"}));
    assert_eq!(answer["ok"], true);
    let message = json!({
        "v": 1, "id": 2, "type": "ping",
        "from": {"browser": "firefox", "version": "0.1.0"},
    });
    assert_eq!(speak(&manifest, &data, &message)["ok"], true);
    stage.until("Firefox", |stage| {
        stage.lines().unwrap()[1][1] == "Connected"
    });
    assert_eq!(stage.standing(), "Not set up");
    let message = json!({
        "v": 1, "id": 3, "type": "ping",
        "from": {"browser": "chrome", "version": "0.1.0"},
    });
    assert_eq!(speak(&manifest, &data, &message)["ok"], true);
    stage.until("Chrome", |stage| stage.standing() == "Connected");
    assert!(stage.says("Connected"));
    stage.keys("enter");

    // And back again.
    stage.click("set up Chrome");
    stage.until("the end", |stage| stage.standing() == "Not set up");
    assert_eq!(manifests(&stage.root()), [""; 0].map(PathBuf::from));
    reception.close();
}

/// What is undone with the real one is the manifest as it was.
#[test]
fn the_real_host_gets_its_manifest_back() {
    let folders = testing::Folders::new("real-undone");
    let root = folders.0.data.join("computer");
    let host = Host::beside(&real_programs(), Some(&root)).within(PATIENCE);
    let of = |id: &str| {
        let installed = host.install(Browser::Chrome, id, &Stop::default());
        installed.done.unwrap();
        installed.before.unwrap()
    };
    let written = || {
        let places = manifests(&root).into_iter();
        places.map(|it| fs::read(it).unwrap()).collect::<Vec<_>>()
    };
    let nothing = of(ID);
    let first = written();
    assert_eq!(first.len(), 1);
    let before = of(OTHER_ID);
    assert_ne!(written(), first);
    host.put_back(Browser::Chrome, &before).unwrap();
    assert_eq!(written(), first);
    host.put_back(Browser::Chrome, &nothing).unwrap();
    assert!(written().is_empty());
}

/// Another program has the place of the manifest already.
#[gpui::test]
fn the_real_host_keeps_the_entry_of_another_program(cx: &mut TestAppContext) {
    let real = real_programs();
    let with_real = move |setup: Setup| Setup {
        host: Host::beside(&real, setup.machine.root()).within(PATIENCE),
        ..setup
    };
    let mut stage = open_with("real-taken", &[Browser::Edge], Theme::dark(), with_real, cx);
    stage.click("set up Edge");
    stage.type_in(ID);
    stage.keys("enter");
    assert_eq!(stage.failure(), None);
    stage.keys("enter");
    let [place] = manifests(&stage.root()).try_into().unwrap();
    let theirs = r#"{"name":"com.example.other"}"#;
    fs::write(&place, theirs).unwrap();
    stage.click("set up Edge");
    stage.type_in(ID);
    stage.keys("enter");
    let said = stage.failure().unwrap();
    assert!(said.starts_with("Another program has this entry"), "{said}");
    assert!(said.ends_with(place.to_str().unwrap()), "{said}");
    assert_eq!(fs::read_to_string(&place).unwrap(), theirs);
}
