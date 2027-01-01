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
    Entity, KeyDownEvent, Keystroke, Modifiers, MouseButton, Task, TestAppContext,
    VisualTestContext, point, px, size,
};
use serde_json::{Value, json};

use super::{
    folder::tests::put_extension,
    host::tests::{arguments, stand_in},
    *,
};
use crate::{
    input,
    instance::{Place, take_place},
    paths::SaveFolder,
    settings::{Facts, Ffmpeg, NO_UPDATES, Options, Row, SettingsView},
    testing::{self, PATIENCE},
    theme::{KeyboardNav, ReduceMotion, SETTINGS_DEFAULT, SETTINGS_MIN, Theme},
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
            "Another program has this entry, and it was left as it is: \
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
    let said = "Another program has this entry, and it was left as it is: /x/theirs.json";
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

    stage.host_does("echo \"/home/x/$(printf 'long/%.0s' 1 2 3 4 5 6 7 8 9)/a.json\"; exit 3");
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
        Value::String(origin) => vec![origin.as_str()],
        // Firefox names the manifest first.
        _ => vec![
            "/app.allmedia.host.json",
            manifest["allowed_extensions"][0].as_str().unwrap(),
        ],
    };
    let mut host = Command::new(manifest["path"].as_str().unwrap())
        .args(caller)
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
    let ping = json!({"v": 1, "id": 1, "type": "ping"});
    assert_eq!(speak(&manifest, &data, &ping)["ok"], true);
    // But for Firefox, whose add-on is known by how the host is started.
    let for_firefox = json!({
        "path": manifest["path"],
        "allowed_extensions": ["allmedia@1mrnewton.github.io"],
    });
    assert_eq!(speak(&for_firefox, &data, &ping)["ok"], true);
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
