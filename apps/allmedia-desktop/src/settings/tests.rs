//! The window as a person uses it: with keys and a mouse, in a window that is
//! never on screen.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use allmedia_core::{
    Settings, TakenPort,
    settings::{
        AskQuality, Change, Days, Density, Limit, OnClose, PORTS, Quality, RatioLimit, Slot,
        ThemeChoice, Time, TimeLimit, WhenAllDone, WhenDone, standard,
    },
};
use gpui::{
    App, Bounds, ClipboardItem, Entity, FocusHandle, KeyDownEvent, KeyUpEvent, Keystroke,
    Modifiers, MouseButton, Pixels, Point, Task, TestAppContext, VisualTestContext, Window, point,
    px, size,
};

use super::{dialog::CategoryDialog, ffmpeg::FfmpegState, view::Update, *};
use crate::{
    input,
    paths::SaveFolder,
    theme::{FONT_UI, KeyboardNav, ReduceMotion, SETTINGS_DEFAULT, SETTINGS_MIN, Theme},
};

struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    view: Entity<SettingsView>,
    events: Rc<RefCell<Vec<SettingsEvent>>>,
    owner: Rc<Owner>,
    /// What the next picker gives back.
    picks: Rc<RefCell<Option<PathBuf>>>,
    /// How often a picker was opened.
    pickers: Rc<Cell<usize>>,
}

/// Stands in for the core: it has the settings and makes the changes.
struct Owner {
    settings: RefCell<Settings>,
    /// It takes its time. The test gives the answers.
    waits: Cell<bool>,
}

impl Owner {
    /// Makes a change, as the core does before it answers.
    fn make(&self, change: Change) -> Settings {
        let mut settings = self.settings.borrow_mut();
        settings.apply(change).unwrap();
        settings.clone()
    }
}

/// What a new install has, with these changes.
fn values(changes: impl IntoIterator<Item = Change>) -> Settings {
    let mut values = Settings::default();
    for change in changes {
        values.apply(change).unwrap();
    }
    values
}

fn facts() -> Facts {
    Facts {
        version: "1.0".into(),
        update: Update::NotChecked,
        ffmpeg: Ffmpeg {
            state: FfmpegState::NotFound,
            problem: None,
        },
        taken_port: None,
    }
}

fn open(row: Row, cx: &mut TestAppContext) -> Harness<'_> {
    open_with(row, values([]), Vec::new(), cx)
}

/// A window at the section of `row`, and the first Tab in it: the nav has the
/// focus.
fn open_with(row: Row, values: Settings, hidden: Vec<Row>, cx: &mut TestAppContext) -> Harness<'_> {
    cx.update(|cx| {
        cx.set_global(Theme::dark());
        cx.set_global(ReduceMotion(true));
        input::bind_keys(cx);
    });
    let picks: Rc<RefCell<Option<PathBuf>>> = Rc::default();
    let pickers: Rc<Cell<usize>> = Rc::default();
    let options = Options {
        font: FONT_UI,
        downloads: SaveFolder {
            system: "/downloads".into(),
            given: None,
        },
        hidden,
        browsers: None,
        cookies: None,
        no_notifications: None,
        pick_path: Rc::new({
            let (picks, pickers) = (picks.clone(), pickers.clone());
            move |_, _, _| {
                pickers.set(pickers.get() + 1);
                Task::ready(picks.take())
            }
        }),
    };
    let owner = Rc::new(Owner {
        settings: RefCell::new(values.clone()),
        waits: Cell::new(false),
    });
    let (view, cx) =
        cx.add_window_view(|window, cx| SettingsView::new(values, facts(), options, window, cx));
    let events = Rc::new(RefCell::new(Vec::new()));
    let (heard, answers) = (events.clone(), owner.clone());
    cx.update(|window, cx| {
        let heard = move |view: Entity<SettingsView>,
                          event: &SettingsEvent,
                          window: &mut Window,
                          cx: &mut App| {
            heard.borrow_mut().push(event.clone());
            if let SettingsEvent::Changed { id, change } = event
                && !answers.waits.get()
            {
                let now = answers.make(change.clone());
                view.update(cx, |view, cx| view.confirm(*id, &now, window, cx));
            }
        };
        window.subscribe(&view, cx, heard).detach();
        window.activate_window();
        view.update(cx, |view, cx| view.show(row, window, cx));
    });
    let mut harness = Harness {
        cx,
        view,
        events,
        owner,
        picks,
        pickers,
    };
    harness.resize(SETTINGS_DEFAULT);
    harness.keys("tab");
    harness
}

impl Harness<'_> {
    fn resize(&mut self, (width, height): (f32, f32)) {
        self.cx.simulate_resize(size(px(width), px(height)));
        self.cx.run_until_parked();
    }

    /// Presses one key after the other. Each has settled before the next.
    fn keys(&mut self, keys: &str) {
        for key in keys.split(' ') {
            self.cx.simulate_keystrokes(key);
            self.let_go(key);
        }
    }

    fn let_go(&mut self, key: &str) {
        let keystroke = Keystroke::parse(key).unwrap();
        self.cx.simulate_event(KeyUpEvent { keystroke });
    }

    /// Presses a key and does not let go of it: it is sent again and again.
    fn hold(&mut self, key: &str) {
        self.cx.simulate_keystrokes(key);
        for _ in 0..3 {
            let keystroke = Keystroke::parse(key).unwrap();
            self.cx.simulate_event(KeyDownEvent {
                keystroke,
                is_held: true,
            });
        }
    }

    fn bounds(&mut self, name: &'static str) -> Bounds<Pixels> {
        let found = self.cx.debug_bounds(name);
        found.unwrap_or_else(|| panic!("{name} is not drawn"))
    }

    fn rows(&mut self) -> Vec<Row> {
        let groups = self.view.read_with(self.cx, |view, _| view.shown_groups());
        groups.concat()
    }

    fn has_open_days(&mut self) -> bool {
        self.view
            .read_with(self.cx, |view, cx| view.has_open_days(0, cx))
    }

    fn landing_line(&mut self) -> Option<usize> {
        self.view.read_with(self.cx, |view, _| view.landing_line())
    }

    fn clash(&mut self) -> Option<String> {
        let note = self.view.read_with(self.cx, |view, _| view.clash_note());
        note.map(|note| note.to_string())
    }

    fn click(&mut self, name: &'static str) {
        let at = self.bounds(name).center();
        self.cx.simulate_click(at, Modifiers::default());
    }

    fn focused(&mut self) -> Option<FocusHandle> {
        self.cx.update(|window, cx| window.focused(cx))
    }

    fn events(&mut self) -> Vec<SettingsEvent> {
        self.events.take()
    }

    /// The changes that were reported since the last time.
    fn changes(&mut self) -> Vec<Change> {
        self.reported().into_iter().map(|(_, it)| it).collect()
    }

    fn reported(&mut self) -> Vec<(ChangeId, Change)> {
        let changes = self.events().into_iter().map(|event| match event {
            SettingsEvent::Changed { id, change } => (id, change),
            other => panic!("a change, not {other:?}"),
        });
        changes.collect()
    }

    /// From now on no change is answered until the test does it.
    fn wait(&mut self) {
        self.owner.waits.set(true);
    }

    /// The owner makes a change that was reported.
    fn confirm_id(&mut self, id: ChangeId, change: Change) {
        let now = self.owner.make(change);
        self.view.update_in(self.cx, |view, window, cx| {
            view.confirm(id, &now, window, cx);
        });
        self.cx.run_until_parked();
    }

    /// The one change that was reported, refused by the owner.
    fn refuse(&mut self, reason: &'static str) {
        let reported = self.reported();
        let [(id, _)] = reported.as_slice() else {
            panic!("one change, not {reported:?}");
        };
        self.refuse_id(*id, reason);
    }

    fn refuse_id(&mut self, id: ChangeId, reason: &'static str) {
        self.view.update_in(self.cx, |view, window, cx| {
            view.refuse(id, reason, window, cx);
        });
        self.cx.run_until_parked();
    }

    fn values(&mut self) -> Settings {
        self.view.read_with(self.cx, |view, _| view.values.clone())
    }

    fn field(&mut self, row: Row) -> (String, Option<String>) {
        self.view.read_with(self.cx, |view, cx| {
            let field = view.field(row).read(cx);
            let error = field.error().map(ToString::to_string);
            (field.text(cx).to_owned(), error)
        })
    }

    /// The first time of the schedule, as its field has it.
    fn start(&mut self) -> (String, Option<String>) {
        self.view.read_with(self.cx, |view, cx| {
            let field = view.start_field(0).read(cx);
            let error = field.error().map(ToString::to_string);
            (field.text(cx).to_owned(), error)
        })
    }

    fn names(&mut self) -> Vec<String> {
        let list = self.values().categories.clone();
        list.into_iter().map(|category| category.name).collect()
    }

    fn dialog(&mut self) -> Option<Entity<CategoryDialog>> {
        self.view.read_with(self.cx, |view, _| match &view.over {
            Some((view::Over::Category(dialog), _)) => Some(dialog.clone()),
            _ => None,
        })
    }

    /// The name in the category dialog, if that is open.
    fn dialog_name(&mut self) -> Option<String> {
        let dialog = self.dialog()?;
        let name = dialog.read_with(self.cx, |dialog, cx| dialog.name(cx).to_owned());
        Some(name)
    }

    fn has_dialog(&mut self) -> bool {
        self.view.read_with(self.cx, |view, _| view.over.is_some())
    }

    /// Takes the pointer from one place to another with the button down.
    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        let (button, none) = (MouseButton::Left, Modifiers::default());
        self.cx.simulate_mouse_down(from, button, none);
        // The first move begins it, the next one says where it is.
        let between = point(from.x, from.y + (to.y - from.y) / 2.);
        self.cx.simulate_mouse_move(between, Some(button), none);
        self.cx.simulate_mouse_move(to, Some(button), none);
    }

    fn drop(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    }
}

fn slot(days: Days, start: &str, stop: &str, limit: Option<u32>) -> Slot {
    Slot {
        days,
        start: Time::parse(start).unwrap(),
        stop: Time::parse(stop).unwrap(),
        limit,
    }
}

fn with_times(times: Vec<Slot>) -> Settings {
    values([Change::Scheduled(true), Change::Times(times)])
}

// ---- keyboard -------------------------------------------------------------------

/// Every section, how many stops Tab makes in it with everything switched on,
/// and the nav's one.
#[gpui::test]
fn tab_reaches_every_control_and_comes_round(cx: &mut TestAppContext) {
    let limit = Limit { on: true, kbs: 9 };
    let all = values([
        Change::Scheduled(true),
        Change::Times(vec![Slot::NEW]),
        Change::LimitDownload(limit),
        Change::LimitUpload(limit),
        Change::SeedTime(TimeLimit {
            on: true,
            minutes: 60,
        }),
        Change::Ffmpeg(Some("/opt/ffmpeg".into())),
    ]);
    let mut window = open_with(Row::Theme, all, Vec::new(), cx);
    window.resize(SETTINGS_MIN);
    let nav = window.focused();
    for (section, stops) in [
        ("General", 7),
        ("Downloads", 7),
        ("Speed", 5),
        ("Media", 8),
        ("Torrents", 9),
        ("Schedule", 8),
        ("Categories", 9),
        ("About", 6),
    ] {
        let mut seen = vec![window.focused()];
        assert_eq!(seen[0], nav, "{section} begins at the nav");
        let content = window.bounds("content");
        for _ in 1..stops {
            window.keys("tab");
            let now = window.focused();
            assert!(
                now.is_some() && !seen.contains(&now),
                "{section}: a new stop"
            );
            seen.push(now);
        }
        assert!(window.cx.update(|_, cx| cx.global::<KeyboardNav>().0));
        window.keys("tab");
        assert_eq!(window.focused(), nav, "{section}: after the last, the nav");
        for before in seen.iter().rev() {
            window.keys("shift-tab");
            assert_eq!(window.focused(), *before, "{section}: and back");
        }
        assert_eq!(window.bounds("content"), content);
        window.keys("down enter");
    }
    assert_eq!(window.changes(), [], "to look at things changes nothing");
}

#[gpui::test]
fn the_nav_goes_to_a_section_with_the_arrows_and_return(cx: &mut TestAppContext) {
    let mut window = open(Row::Theme, cx);
    window.keys("down down");
    assert_eq!(
        window.rows()[0],
        Row::Theme,
        "the arrows only move the ring"
    );
    window.keys("enter");
    assert_eq!(window.rows(), [Row::LimitDownload, Row::LimitUpload]);
    window.keys("up space");
    assert_eq!(window.rows()[0], Row::SaveTo);
    window.click("nav About");
    assert_eq!(window.rows()[0], Row::Version);
}

#[gpui::test]
fn general_is_set_with_keys_alone(cx: &mut TestAppContext) {
    let mut window = open(Row::Theme, cx);
    window.keys("tab right");
    assert_eq!(window.changes(), [Change::Theme(ThemeChoice::Light)]);
    window.keys("tab right");
    assert_eq!(window.changes(), [Change::Density(Density::Compact)]);
    window.keys("tab space");
    assert_eq!(window.changes(), [Change::ReduceMotion(true)]);
    window.keys("tab enter down enter");
    assert_eq!(window.changes(), [Change::OnClose(OnClose::Quit)]);
    window.keys("tab space");
    assert_eq!(window.changes(), [Change::Notify(false)]);
    window.keys("tab space");
    assert_eq!(window.changes(), [Change::WatchClipboard(true)]);
}

#[gpui::test]
fn downloads_are_set_with_keys_alone(cx: &mut TestAppContext) {
    let mut window = open(Row::SaveTo, cx);
    window.picks.replace(Some("/media".into()));
    window.keys("tab enter");
    assert_eq!(window.changes(), [Change::SaveTo(Some("/media".into()))]);
    // Tab selects what is there, so typing replaces it.
    window.keys("tab 5 tab");
    assert_eq!(window.changes(), [Change::DownloadsAtOnce(5)]);
    window.keys("1 6 enter");
    assert_eq!(window.changes(), [Change::Connections(16)]);
    window.keys("tab enter down enter");
    assert_eq!(window.changes(), [Change::WhenDone(WhenDone::Show)]);
    window.keys("tab enter down down enter");
    assert_eq!(
        window.changes(),
        [Change::WhenAllDone(WhenAllDone::ShutDown)]
    );
    window.keys("tab");
    window.cx.simulate_input("tag --all");
    assert_eq!(window.changes(), [], "not while it is typed");
    window.keys("tab");
    assert_eq!(window.changes(), [Change::ThenRun("tag --all".into())]);
}

#[gpui::test]
fn media_and_speed_are_set_with_keys_alone(cx: &mut TestAppContext) {
    let mut window = open(Row::AskQuality, cx);
    window.keys("tab enter down enter");
    assert_eq!(
        window.changes(),
        [Change::AskQuality(AskQuality::Playlists)]
    );
    window.keys("tab enter down enter");
    assert_eq!(
        window.changes(),
        [Change::DefaultQuality(Quality::UpTo(2160))]
    );
    window.keys("tab enter down enter");
    let [Change::Subtitles(Some(first))] = &window.changes()[..] else {
        panic!("the first language");
    };
    assert_eq!(first, words::LANGUAGES[0].0);
    window.picks.replace(Some("/opt/ffmpeg".into()));
    window.keys("tab enter");
    assert_eq!(window.events(), [SettingsEvent::LookForFfmpeg]);
    window.keys("tab");
    // The line to install it with, which can be copied.
    window.keys("enter");
    let copied = window.cx.update(|_, cx| cx.read_from_clipboard());
    assert_eq!(copied.unwrap().text().unwrap(), super::ffmpeg::INSTALL);
    window.keys("tab enter");
    assert_eq!(
        window.changes(),
        [Change::Ffmpeg(Some("/opt/ffmpeg".into()))]
    );
    // Back to the one that the app finds.
    window.keys("tab enter");
    assert_eq!(window.changes(), [Change::Ffmpeg(None)]);

    let mut window = open(Row::LimitDownload, window.cx);
    window.keys("tab space");
    let limit = |on, kbs| Change::LimitDownload(Limit { on, kbs });
    assert_eq!(window.changes(), [limit(true, 1024)]);
    window.keys("tab up shift-up");
    assert_eq!(window.changes(), [limit(true, 1088), limit(true, 1728)]);
    window.keys("down");
    assert_eq!(window.changes(), [limit(true, 1664)]);
}

#[gpui::test]
fn torrents_are_set_with_keys_alone(cx: &mut TestAppContext) {
    let mut window = open(Row::TorrentPort, cx);
    // None is chosen so far.
    assert_eq!(window.field(Row::TorrentPort), (String::new(), None));
    window.keys("tab");
    window.cx.simulate_input("51413");
    window.keys("tab");
    assert_eq!(window.changes(), [Change::TorrentPort(Some(51413))]);
    window.keys("enter");
    let changes = window.changes();
    let [Change::TorrentPort(Some(other))] = changes[..] else {
        panic!("another port, not {changes:?}");
    };
    assert!(other != 51413 && PORTS.contains(&other));
    assert_eq!(window.field(Row::TorrentPort).0, other.to_string());

    let ratio = |on, tenths| Change::SeedRatio(RatioLimit { on, tenths });
    window.keys("tab tab");
    window.cx.simulate_input("1.5");
    window.keys("up shift-down");
    let steps = [ratio(true, 16), ratio(true, 6)];
    assert_eq!(window.changes(), steps, "a step from what is typed");
    assert_eq!(window.field(Row::SeedRatio).0, "0.6");
    window.keys("shift-tab space");
    assert_eq!(window.changes(), [ratio(false, 6)]);

    let time = |on, minutes| Change::SeedTime(TimeLimit { on, minutes });
    window.keys("tab space tab 9 0 enter");
    assert_eq!(window.changes(), [time(true, 60), time(true, 90)]);
    window.keys("tab 7 tab space");
    let last = [Change::UploadSlots(7), Change::FindPeers(false)];
    assert_eq!(window.changes(), last);
}

#[gpui::test]
fn a_number_for_torrents_that_cannot_be_goes_nowhere(cx: &mut TestAppContext) {
    let limits = values([
        Change::TorrentPort(Some(51413)),
        Change::LimitUpload(Limit { on: true, kbs: 256 }),
        Change::SeedTime(TimeLimit {
            on: true,
            minutes: 60,
        }),
    ]);
    let before = limits.clone();
    let mut window = open_with(Row::TorrentPort, limits, Vec::new(), cx);
    let port = "Enter a number from 1,024 to 65,535.";
    let ratio = "Enter a number from 0.1 to 100.0, with one digit after the point.";
    for (row, name, old, texts, says) in [
        (
            Row::TorrentPort,
            "port",
            "51413",
            ["1023", "65536", ""],
            port,
        ),
        (
            Row::SeedRatio,
            "ratio",
            "1.0",
            ["0", "100.1", "1.25"],
            ratio,
        ),
        (
            Row::SeedTime,
            "seed time",
            "60",
            ["0", "525601", "1.5"],
            "Enter a number from 1 to 525,600.",
        ),
        (
            Row::UploadSlots,
            "upload slots",
            "4",
            ["0", "21", "a"],
            "Enter a number from 1 to 20.",
        ),
    ] {
        for text in texts {
            window.click(name);
            window.keys("secondary-a backspace");
            window.cx.simulate_input(text);
            window.keys("tab");
            let wrong = (text.to_owned(), Some(says.to_owned()));
            assert_eq!(window.field(row), wrong);
        }
        window.click(name);
        window.keys("escape");
        assert_eq!(window.field(row), (old.to_owned(), None));
    }
    assert_eq!(window.changes(), []);
    assert_eq!(window.values(), before);
}

#[gpui::test]
fn a_port_that_somebody_else_has_is_told(cx: &mut TestAppContext) {
    let port = values([Change::TorrentPort(Some(51413))]);
    let mut window = open_with(Row::TorrentPort, port, Vec::new(), cx);
    let fact = |window: &mut Harness| {
        let fact = window.view.read_with(window.cx, |view, _| view.port_fact());
        fact.map(|fact| fact.to_string())
    };
    assert_eq!(fact(&mut window), None);
    let tell = |window: &mut Harness, is_in_use| {
        let mut taken = TakenPort::default();
        (taken.wanted, taken.used, taken.is_in_use) = (51413, 51987, is_in_use);
        window.view.update(window.cx, |view, cx| {
            let taken_port = Some(taken);
            view.set_facts(
                Facts {
                    taken_port,
                    ..facts()
                },
                cx,
            );
        });
    };
    tell(&mut window, false);
    let text = "Port 51413 can’t be used. This run uses 51987.";
    assert_eq!(fact(&mut window).as_deref(), Some(text));
    tell(&mut window, true);
    let text = "Port 51413 is in use. This run uses 51987.";
    assert_eq!(fact(&mut window).as_deref(), Some(text));
    // It is about this port, and not about the next.
    window.keys("tab tab enter");
    assert_eq!(window.changes().len(), 1);
    assert_eq!(fact(&mut window), None);
}

#[gpui::test]
fn about_passes_every_wish_on(cx: &mut TestAppContext) {
    let mut window = open(Row::Version, cx);
    window.keys("tab enter");
    assert_eq!(window.events(), [SettingsEvent::CheckForUpdates]);
    window.keys("tab space");
    assert_eq!(window.changes(), [Change::CheckUpdates(false)]);
    window.keys("tab enter tab enter");
    let folders = [
        SettingsEvent::OpenDataFolder,
        SettingsEvent::OpenCrashReports,
    ];
    assert_eq!(window.events(), folders);
    window.keys("tab");
    let button = window.focused();
    window.keys("enter");
    assert!(window.has_dialog());
    window.keys("pagedown end tab tab escape");
    assert!(!window.has_dialog());
    assert_eq!(window.focused(), button, "the focus comes back");
}

#[gpui::test]
fn the_buttons_of_an_update_tell_the_owner(cx: &mut TestAppContext) {
    let mut window = open(Row::Version, cx);
    let version = || "2.0".into();
    for (update, wish) in [
        (
            Update::Available { version: version() },
            SettingsEvent::DownloadUpdate,
        ),
        (
            Update::ByHand { version: version() },
            SettingsEvent::OpenReleasePage,
        ),
        (
            Update::Ready {
                version: version(),
                is_busy: false,
            },
            SettingsEvent::Restart,
        ),
        (
            Update::Failed {
                ready: Some(version()),
            },
            SettingsEvent::Restart,
        ),
    ] {
        window.view.update(window.cx, |view, cx| {
            view.set_facts(Facts { update, ..facts() }, cx);
        });
        window.keys("tab enter shift-tab");
        assert_eq!(window.events(), [wish]);
    }
}

#[gpui::test]
fn what_tab_reaches_is_scrolled_into_sight(cx: &mut TestAppContext) {
    let mut window = open(Row::SaveTo, cx);
    // Half as high as the smallest window.
    window.resize((SETTINGS_MIN.0, SETTINGS_MIN.1 / 2.));
    let in_sight = |window: &mut Harness, name| {
        let (content, row) = (window.bounds("content"), window.bounds(name));
        content.top() <= row.top() && row.bottom() <= content.bottom()
    };
    assert!(!in_sight(&mut window, "row ThenRun"));
    window.keys("shift-tab");
    assert!(in_sight(&mut window, "row ThenRun"));
    assert!(!in_sight(&mut window, "row SaveTo"));
    window.keys("tab tab");
    assert!(in_sight(&mut window, "row SaveTo"));
}

// ---- numbers --------------------------------------------------------------------

#[gpui::test]
fn a_bad_number_stays_in_its_field_and_goes_nowhere(cx: &mut TestAppContext) {
    let mut window = open(Row::SaveTo, cx);
    for text in ["0", "11", "a", "-", "9 9"] {
        window.click("at once");
        window.keys("secondary-a backspace");
        window.cx.simulate_input(text);
        window.keys("tab");
        let (now, error) = window.field(Row::DownloadsAtOnce);
        assert_eq!(now, text);
        assert_eq!(
            error.as_deref(),
            Some("Enter a number from 1 to 10."),
            "{text}"
        );
        assert_eq!(window.values().downloads_at_once, 3);
    }
    assert_eq!(window.changes(), []);
    // The next letter takes the message away; Escape, what was typed.
    window.click("at once");
    window.keys("1");
    assert_eq!(window.field(Row::DownloadsAtOnce).1, None);
    window.keys("enter");
    assert!(window.field(Row::DownloadsAtOnce).1.is_some());
    window.keys("escape");
    assert_eq!(window.field(Row::DownloadsAtOnce), ("3".into(), None));
    window.keys("tab");
    assert_eq!(window.changes(), []);
}

#[gpui::test]
fn a_number_is_reported_once_and_only_when_it_is_another(cx: &mut TestAppContext) {
    let mut window = open(Row::SaveTo, cx);
    window.click("at once");
    window.keys("secondary-a 7 enter enter tab");
    assert_eq!(window.changes(), [Change::DownloadsAtOnce(7)]);
    window.click("at once");
    window.keys("secondary-a 0 7 tab");
    assert_eq!(window.field(Row::DownloadsAtOnce), ("7".into(), None));
    assert_eq!(window.changes(), [], "the same number, written otherwise");
}

#[gpui::test]
fn what_is_typed_counts_when_the_window_closes_or_goes_on(cx: &mut TestAppContext) {
    let mut window = open(Row::SaveTo, cx);
    window.click("at once");
    window.keys("secondary-a 7");
    window
        .view
        .update_in(window.cx, |view, window, cx| view.settle(window, cx));
    assert_eq!(window.changes(), [Change::DownloadsAtOnce(7)]);
    window.keys("secondary-a 9");
    window.click("nav Speed");
    assert_eq!(window.changes(), [Change::DownloadsAtOnce(9)]);
    // What is wrong is not there any more when the section is seen again.
    window.click("nav Downloads");
    window.click("at once");
    window.keys("secondary-a 9 9");
    window.click("nav Speed");
    window.click("nav Downloads");
    assert_eq!(window.field(Row::DownloadsAtOnce), ("9".into(), None));
    assert_eq!(window.changes(), []);
}

#[gpui::test]
fn a_number_that_was_typed_goes_with_the_checkbox(cx: &mut TestAppContext) {
    let mut window = open_with(
        Row::LimitDownload,
        values([Change::LimitDownload(Limit {
            on: true,
            kbs: 1024,
        })]),
        Vec::new(),
        cx,
    );
    window.click("download limit");
    window.keys("secondary-a 5 0 0 shift-tab space");
    let limit = |on, kbs| Change::LimitDownload(Limit { on, kbs });
    assert_eq!(window.changes(), [limit(true, 500), limit(false, 500)]);
}

// ---- the owner's answers --------------------------------------------------------

#[gpui::test]
fn a_refused_change_is_taken_back_with_its_reason(cx: &mut TestAppContext) {
    let mut window = open(Row::SaveTo, cx);
    window.wait();
    // A field says it itself.
    window.click("connections");
    window.keys("secondary-a 2 0 tab");
    window.refuse("Not more than 16 here.");
    let wrong = ("8".into(), Some("Not more than 16 here.".into()));
    assert_eq!(window.field(Row::Connections), wrong);
    assert_eq!(window.values().connections, 8);
    // Passing through it again changes nothing.
    window.click("connections");
    window.keys("tab");
    assert_eq!(window.field(Row::Connections), wrong);
    assert_eq!(window.changes(), []);
    // A folder, a select and a choice of two.
    window.picks.replace(Some("/readonly".into()));
    window.keys("shift-tab shift-tab shift-tab enter");
    window.refuse("Nothing can be saved in this folder.");
    assert_eq!(window.values().save_to, None);
    let shown = |window: &mut Harness, row| {
        let reason = window
            .view
            .read_with(window.cx, |view, _| view.refusal(row));
        reason.map(|reason| reason.to_string())
    };
    let reason = shown(&mut window, Row::SaveTo);
    assert_eq!(
        reason.as_deref(),
        Some("Nothing can be saved in this folder.")
    );
    window.keys("tab tab tab enter down enter");
    window.refuse("Not possible here.");
    assert_eq!(window.values().when_done, WhenDone::Nothing);
    let place = window.view.read_with(window.cx, |view, cx| {
        view.select(Row::WhenDone).read(cx).chosen()
    });
    assert_eq!(place, 0, "the select shows the old value");
    // It still has the focus, and the next try is a change like any other.
    window.keys("enter down enter");
    assert_eq!(window.changes(), [Change::WhenDone(WhenDone::Show)]);
    assert_eq!(shown(&mut window, Row::WhenDone), None);
}

#[gpui::test]
fn a_change_is_shown_once_it_is_made(cx: &mut TestAppContext) {
    let mut window = open(Row::Theme, cx);
    window.wait();
    window.keys("tab right tab tab space");
    let changes = window.reported();
    let [(theme, dark), (motion, less)] = changes.as_slice() else {
        panic!("two changes, not {changes:?}");
    };
    assert_eq!(window.values(), values([]), "nobody has made them");
    window.confirm_id(*theme, dark.clone());
    assert_eq!(window.values(), values([dark.clone()]));
    window.confirm_id(*motion, less.clone());
    assert_eq!(window.values(), values([dark.clone(), less.clone()]));
    // The same is so of a select, which takes the choice by itself.
    window.click("nav Media");
    window.keys("tab enter down enter");
    let changes = window.reported();
    let chosen = |window: &mut Harness| {
        window.view.read_with(window.cx, |view, cx| {
            view.select(Row::AskQuality).read(cx).chosen()
        })
    };
    assert_eq!(chosen(&mut window), 0);
    let [(id, change)] = changes.as_slice() else {
        panic!("one change, not {changes:?}");
    };
    window.confirm_id(*id, change.clone());
    assert_eq!(chosen(&mut window), 1);
}

#[gpui::test]
fn what_is_wanted_next_builds_on_what_has_no_answer_yet(cx: &mut TestAppContext) {
    let limit = |on, kbs| Change::LimitDownload(Limit { on, kbs });
    let on = values([limit(true, 1024)]);
    let mut window = open_with(Row::LimitDownload, on, Vec::new(), cx);
    window.wait();
    window.click("download limit");
    window.keys("up up shift-tab space");
    let changes = window.reported();
    let wanted: Vec<_> = changes.iter().map(|(_, change)| change.clone()).collect();
    assert_eq!(
        wanted,
        [limit(true, 1088), limit(true, 1152), limit(false, 1152)]
    );
    // The answers come one by one, and the field never goes back.
    for (id, change) in changes {
        assert_eq!(window.field(Row::LimitDownload).0, "1152");
        window.confirm_id(id, change);
    }
    assert_eq!(window.values(), values([limit(false, 1152)]));
}

#[gpui::test]
fn an_answer_that_comes_late_leaves_the_newer_value(cx: &mut TestAppContext) {
    let mut window = open(Row::SaveTo, cx);
    window.wait();
    window.click("connections");
    window.keys("secondary-a 2 0 enter secondary-a 1 2 enter");
    let ids: Vec<_> = window.reported().into_iter().map(|(id, _)| id).collect();
    window.refuse_id(ids[0], "Too many.");
    assert_eq!(window.field(Row::Connections), ("12".into(), None));
    window.refuse_id(ids[1], "Still too many.");
    let old = ("8".into(), Some("Still too many.".into()));
    assert_eq!(window.field(Row::Connections), old, "neither of the two");
    assert_eq!(window.values().connections, 8);
}

#[gpui::test]
fn an_answer_that_comes_late_leaves_what_is_being_typed(cx: &mut TestAppContext) {
    let mut window = open(Row::SaveTo, cx);
    window.wait();
    window.click("connections");
    window.keys("secondary-a 2 0 enter secondary-a 1");
    window.refuse("Too many.");
    let typing = ("1".into(), Some("Too many.".into()));
    assert_eq!(window.field(Row::Connections), typing);
    assert_eq!(window.values().connections, 8);
    window.keys("2 tab");
    let reported = window.reported();
    let [(id, twelve)] = reported.as_slice() else {
        panic!("one change, not {reported:?}");
    };
    assert_eq!(*twelve, Change::Connections(12));
    window.confirm_id(*id, twelve.clone());
    // Escape brings back what is in force, not what was refused.
    window.click("connections");
    window.keys("secondary-a 2 0 enter secondary-a 1");
    window.refuse("Too many.");
    window.keys("escape");
    assert_eq!(window.field(Row::Connections), ("12".into(), None));
    // What was left there and is wrong is not being typed.
    window.keys("secondary-a 2 0 enter secondary-a 9 9 tab");
    window.refuse("Too many.");
    let back = ("12".into(), Some("Too many.".into()));
    assert_eq!(window.field(Row::Connections), back);
}

#[gpui::test]
fn a_limit_that_may_not_be_switched_on_keeps_no_number(cx: &mut TestAppContext) {
    let mut window = open(Row::LimitDownload, cx);
    window.wait();
    window.keys("tab space");
    window.refuse("Not now.");
    let off = ("1024".into(), Some("Not now.".into()));
    assert_eq!(window.field(Row::LimitDownload), off);
    window
        .view
        .update_in(window.cx, |view, window, cx| view.settle(window, cx));
    assert_eq!(window.changes(), []);
}

#[gpui::test]
fn a_late_answer_leaves_the_time_that_is_being_typed(cx: &mut TestAppContext) {
    let mut window = open_with(Row::Times, with_times(vec![Slot::NEW]), Vec::new(), cx);
    window.wait();
    window.click("start");
    window.keys("secondary-a 7 enter secondary-a 8");
    window.refuse("Not now.");
    assert_eq!(window.values().times, [Slot::NEW]);
    assert_eq!(window.start(), ("8".into(), None));
    window.keys("tab");
    let eight = slot(Slot::NEW.days, "8", "6", None);
    assert_eq!(window.changes(), [Change::Times(vec![eight])]);
}

#[gpui::test]
fn what_the_owner_sets_is_shown_and_not_reported(cx: &mut TestAppContext) {
    let mut window = open(Row::LimitDownload, cx);
    let limit = Limit { on: true, kbs: 512 };
    window.view.update_in(window.cx, |view, window, cx| {
        let now = values([
            Change::LimitDownload(limit),
            Change::DefaultQuality(Quality::Audio),
        ]);
        view.set(&now, window, cx);
    });
    window.cx.run_until_parked();
    assert_eq!(window.field(Row::LimitDownload), ("512".into(), None));
    assert_eq!(window.values().limit_download, limit);
    let place = window.view.read_with(window.cx, |view, cx| {
        view.select(Row::DefaultQuality).read(cx).chosen()
    });
    assert_eq!(place, words::Choices::place(&Quality::Audio));
    assert_eq!(window.changes(), []);
}

#[gpui::test]
fn one_picker_at_a_time(cx: &mut TestAppContext) {
    let mut window = open(Row::SaveTo, cx);
    window
        .view
        .update(window.cx, |view, _| view.is_picking = true);
    window.keys("tab enter");
    assert_eq!(window.pickers.get(), 0);
    window
        .view
        .update(window.cx, |view, _| view.is_picking = false);
    window.keys("enter enter");
    assert_eq!(window.pickers.get(), 2, "the first one was closed again");
    assert_eq!(window.changes(), [], "nothing was chosen");
}

// ---- what is there --------------------------------------------------------------

#[gpui::test]
fn a_hidden_row_is_gone_and_an_empty_section_with_it(cx: &mut TestAppContext) {
    let hidden = vec![Row::Theme, Row::LimitDownload, Row::LimitUpload];
    let mut window = open_with(Row::Density, values([]), hidden, cx);
    assert_eq!(window.rows()[..2], [Row::Density, Row::ReduceMotion]);
    let sections = window
        .view
        .read_with(window.cx, |view, _| view.section_names());
    assert_eq!(sections[..3], ["General", "Downloads", "Media"]);
    // The arrows pass over it.
    window.keys("down down enter");
    assert_eq!(window.rows()[0], Row::AskQuality);
}

#[gpui::test]
fn an_app_that_the_system_updates_does_not_look_for_updates(cx: &mut TestAppContext) {
    let mut window = open(Row::Version, cx);
    assert!(window.rows().contains(&Row::CheckUpdates));
    window.view.update(window.cx, |view, cx| {
        let update = Update::BySystem;
        view.set_facts(Facts { update, ..facts() }, cx);
    });
    window.cx.run_until_parked();
    assert_eq!(window.rows(), [Row::Version, Row::Data, Row::Licences]);
}

// ---- times ----------------------------------------------------------------------

#[gpui::test]
fn a_time_is_added_set_and_removed_with_keys(cx: &mut TestAppContext) {
    let mut window = open(Row::Scheduled, cx);
    window.keys("tab space");
    assert_eq!(window.changes(), [Change::Scheduled(true)]);
    window.keys("tab enter");
    assert_eq!(window.changes(), [Change::Times(vec![Slot::NEW])]);
    // The focus is on the days of the new row. The menu stays open while
    // days are ticked, and has each change at once.
    window.keys("enter down down down space down space");
    let days = |days| slot(days, "0", "6", None);
    let (six, five) = (Days::of(1..7), Days::of(2..7));
    let expected = [
        Change::Times(vec![days(six)]),
        Change::Times(vec![days(five)]),
    ];
    assert_eq!(window.changes(), expected);
    assert!(window.has_open_days());
    window.keys("escape");
    assert!(!window.has_open_days());
    // A preset closes it.
    window.keys("enter up up up up up enter");
    window.changes();
    assert!(!window.has_open_days());
    window.keys("tab");
    window.cx.simulate_input("22:30");
    window.keys("tab");
    let [Change::Times(times)] = &window.changes()[..] else {
        panic!("one change");
    };
    assert_eq!(times[0].start.to_string(), "22:30");
    window.keys("tab enter down enter");
    let [Change::Times(times)] = &window.changes()[..] else {
        panic!("one change");
    };
    assert_eq!(times[0].limit, words::TIME_LIMITS[1]);
    window.keys("tab enter");
    assert_eq!(window.changes(), [Change::Times(Vec::new())]);
    // The focus is on "Add time" now.
    window.keys("enter");
    assert_eq!(window.changes(), [Change::Times(vec![Slot::NEW])]);
}

#[gpui::test]
fn the_menus_of_a_time_go_to_the_name_that_is_typed(cx: &mut TestAppContext) {
    let monday = with_times(vec![slot(Days::of([0]), "8", "9", None)]);
    let mut window = open_with(Row::Times, monday, Vec::new(), cx);
    window.keys("tab tab enter t h enter");
    let on = |window: &mut Harness| window.values().times[0].days;
    assert_eq!(on(&mut window), Days::of([0, 3]), "Thursday, not Tuesday");
    // Space ticks as well, right after the letters.
    window.keys("escape enter s u space");
    assert_eq!(on(&mut window), Days::of([0, 3, 6]), "Sunday, not Saturday");
    // One letter goes on through the names, and a name can have a space.
    window.keys("escape tab tab tab enter 5 enter");
    let limit = |window: &mut Harness| window.values().times[0].limit;
    assert_eq!(limit(&mut window), Some(512));
    window.keys("enter 5 space m enter");
    assert_eq!(limit(&mut window), Some(5 * 1024));
    window.keys("enter 1 1 enter");
    assert_eq!(
        limit(&mut window),
        Some(1024),
        "after 10 MB/s, round the end"
    );
    assert_eq!(window.changes().len(), 5);
}

#[gpui::test]
fn the_last_day_cannot_be_taken_away(cx: &mut TestAppContext) {
    let one = with_times(vec![slot(Days::of([2]), "8", "9", None)]);
    let mut window = open_with(Row::Times, one, Vec::new(), cx);
    // The menu opens at the day that is ticked.
    window.keys("tab tab enter space space");
    assert!(window.has_open_days());
    assert_eq!(window.changes(), []);
    assert_eq!(window.values().times[0].days, Days::of([2]));
}

#[gpui::test]
fn what_is_no_time_stays_in_its_field_and_goes_nowhere(cx: &mut TestAppContext) {
    let mut window = open_with(Row::Times, with_times(vec![Slot::NEW]), Vec::new(), cx);
    window.click("start");
    window.keys("secondary-a");
    window.cx.simulate_input("25:00");
    window.keys("tab");
    assert_eq!(window.changes(), []);
    assert_eq!(window.values().times, [Slot::NEW]);
    // The other controls of the row go on as if it had not been typed.
    window.keys("tab enter down enter");
    let [Change::Times(times)] = &window.changes()[..] else {
        panic!("one change");
    };
    assert_eq!(times[0].start, Slot::NEW.start);
    // And it is still there to be put right.
    window.click("start");
    window.keys("secondary-a 7 enter");
    let [Change::Times(times)] = &window.changes()[..] else {
        panic!("one change");
    };
    assert_eq!(times[0].start.to_string(), "07:00");
}

#[gpui::test]
fn times_that_overlap_and_disagree_say_which_one_counts(cx: &mut TestAppContext) {
    let (night, noon) = (
        slot(Days::EVERY, "22", "7", None),
        slot(Days::of([5]), "6", "12", Some(512)),
    );
    let mut window = open_with(Row::Times, with_times(vec![night, noon]), Vec::new(), cx);
    let note = "Rows 1 and 2 overlap. Where they do, row 1 counts.";
    assert_eq!(window.clash().as_deref(), Some(note));
    window.click("remove 0");
    assert_eq!(window.changes(), [Change::Times(vec![noon])]);
    assert_eq!(window.clash(), None);
}

#[gpui::test]
fn the_table_is_off_with_its_checkbox(cx: &mut TestAppContext) {
    let off = values([Change::Times(vec![Slot::NEW])]);
    let mut window = open_with(Row::Times, off, Vec::new(), cx);
    for name in ["days 0", "start", "remove 0", "add time"] {
        window.click(name);
    }
    assert_eq!(window.changes(), []);
    // Tab goes from the checkbox out of the section.
    window.click("nav Schedule");
    let nav = window.focused();
    window.keys("tab tab");
    assert_eq!(window.focused(), nav);
    assert!(!window.has_open_days());
}

#[gpui::test]
fn a_wrong_time_goes_when_the_table_is_switched_off(cx: &mut TestAppContext) {
    let mut window = open_with(Row::Times, with_times(vec![Slot::NEW]), Vec::new(), cx);
    window.click("start");
    window.keys("secondary-a 9 9 tab");
    let wrong = Some("Enter a time from 00:00 to 23:59.".into());
    assert_eq!(window.start(), ("99".into(), wrong));
    // Back to the checkbox, past the days.
    window.keys("shift-tab shift-tab shift-tab space");
    assert_eq!(window.changes(), [Change::Scheduled(false)]);
    assert_eq!(window.start(), ("00:00".into(), None));
    window.keys("space");
    assert_eq!(window.changes(), [Change::Scheduled(true)]);
    assert_eq!(window.start(), ("00:00".into(), None));
}

#[gpui::test]
fn the_times_of_a_refused_change_come_back(cx: &mut TestAppContext) {
    let mut window = open_with(Row::Times, with_times(vec![Slot::NEW]), Vec::new(), cx);
    window.wait();
    window.click("remove 0");
    window.refuse("Not while something is scheduled.");
    assert_eq!(window.values().times, [Slot::NEW]);
    window.click("days 0");
    assert!(window.has_open_days(), "the row works as before");
}

// ---- categories -----------------------------------------------------------------

const STANDARD: [&str; 6] = [
    "Video",
    "Audio",
    "Images",
    "Archives",
    "Documents",
    "Programs",
];

#[gpui::test]
fn categories_change_their_order_by_menu(cx: &mut TestAppContext) {
    let mut window = open(Row::Categories, cx);
    assert_eq!(window.names(), STANDARD);
    // The menu of the second row: Edit, Move up, Move down.
    window.keys("tab down alt-enter down enter");
    assert_eq!(window.names()[..3], ["Audio", "Video", "Images"]);
    assert_eq!(window.changes().len(), 1);
    // The row that moved keeps the ring.
    window.keys("alt-enter down enter");
    assert_eq!(
        window.names()[..3],
        ["Video", "Audio", "Images"],
        "down again"
    );
    assert_eq!(window.changes().len(), 1);
}

#[gpui::test]
fn categories_change_their_order_by_dragging(cx: &mut TestAppContext) {
    let mut window = open(Row::Categories, cx);
    let row = |window: &mut Harness, name| window.bounds(name).center();
    let (first, third) = (
        row(&mut window, "category 0"),
        row(&mut window, "category 2"),
    );
    let below = point(third.x, third.y + px(4.));
    window.drag(first, below);
    assert_eq!(window.landing_line(), Some(3));
    window.drop(below);
    assert_eq!(window.names()[..3], ["Audio", "Images", "Video"]);
    assert_eq!(window.changes().len(), 1);
    assert_eq!(window.landing_line(), None);
    // Beside itself it stays, and outside the table as well.
    window.drag(first, point(first.x, first.y + px(8.)));
    assert_eq!(window.landing_line(), None);
    window.drop(point(first.x, first.y + px(8.)));
    let outside = point(first.x, px(4.));
    window.drag(third, outside);
    window.drop(outside);
    // Escape lets go of it.
    window.drag(third, first);
    window.keys("escape");
    assert_eq!(window.landing_line(), None);
    window.drop(first);
    assert_eq!(window.changes(), []);
    assert_eq!(window.names()[..3], ["Audio", "Images", "Video"]);
}

#[gpui::test]
fn a_category_is_edited_in_a_dialog(cx: &mut TestAppContext) {
    let mut window = open(Row::Categories, cx);
    window.keys("tab down");
    let table = window.focused();
    window.keys("enter");
    assert!(window.dialog().is_some());
    // The name of another one is not taken.
    window.keys("secondary-a");
    window.cx.simulate_input("video");
    window.keys("enter");
    assert!(window.dialog().is_some());
    assert_eq!(window.changes(), []);
    window.keys("secondary-a");
    window.cx.simulate_input("Music");
    window.keys("tab");
    window.cx.simulate_input("mp3 .FLAC");
    window.keys("tab");
    window.cx.simulate_input("https://music.example.com/top");
    window.picks.replace(Some("/music".into()));
    // Return is Save, wherever the focus is. Space presses the button.
    window.keys("tab space enter");
    assert!(window.dialog().is_none());
    let [Change::Categories(list)] = &window.changes()[..] else {
        panic!("one change");
    };
    let music = &list[1];
    assert_eq!((music.name.as_str(), list.len()), ("Music", 6));
    assert_eq!(music.types, ["mp3", "flac"]);
    assert_eq!(music.sites, ["music.example.com"]);
    assert_eq!(music.folder, Some("/music".into()));
    assert_eq!(window.focused(), table);
    // Double-click opens it as well, and Escape leaves it as it was.
    let at = window.bounds("category 3").center();
    for count in [1, 2] {
        let none = Modifiers::default();
        window.cx.simulate_event(gpui::MouseDownEvent {
            position: at,
            modifiers: none,
            button: MouseButton::Left,
            click_count: count,
            first_mouse: false,
        });
        window.cx.simulate_event(gpui::MouseUpEvent {
            position: at,
            modifiers: none,
            button: MouseButton::Left,
            click_count: count,
        });
    }
    assert!(window.dialog().is_some());
    window.keys("x escape");
    assert!(window.dialog().is_none());
    assert_eq!(window.changes(), []);
}

#[gpui::test]
fn the_keys_go_on_from_the_category_that_was_clicked(cx: &mut TestAppContext) {
    let mut window = open(Row::Categories, cx);
    window.click("category 2");
    window.keys("enter");
    assert_eq!(window.dialog_name().as_deref(), Some("Images"));
    window.keys("escape");
    window.click("category 2");
    window.keys("down enter");
    assert_eq!(window.dialog_name().as_deref(), Some("Archives"));
    window.keys("escape");
    // The button in the row has keys of its own: Return opens its menu.
    window.click("more 4");
    window.keys("escape enter");
    assert_eq!(window.dialog_name(), None);
    window.keys("down enter");
    assert_eq!(window.dialog_name().as_deref(), Some("Documents"));
    assert_eq!(window.changes(), []);
}

#[gpui::test]
fn a_new_category_needs_a_name_and_something_to_match(cx: &mut TestAppContext) {
    let mut window = open(Row::Categories, cx);
    window.keys("shift-tab enter");
    assert!(window.dialog().is_some());
    window.keys("enter");
    assert!(window.dialog().is_some(), "it has no name");
    window.cx.simulate_input("Talks");
    window.keys("enter");
    assert!(window.dialog().is_some(), "nothing would go there");
    // The focus went to the file types, which are the first to fill in.
    window.cx.simulate_input("mkv");
    window.keys("enter");
    assert!(window.dialog().is_none());
    assert_eq!(window.changes().len(), 1);
    assert_eq!(window.names().last().map(String::as_str), Some("Talks"));
}

#[gpui::test]
fn the_press_that_opens_the_dialog_does_not_answer_it(cx: &mut TestAppContext) {
    let mut window = open(Row::Categories, cx);
    let name_error = |window: &mut Harness| {
        let dialog = window.dialog().expect("the dialog is open");
        dialog.read_with(window.cx, |dialog, cx| dialog.name_error(cx))
    };
    // From the list, from its menu, and for a new category.
    window.keys("tab");
    window.hold("enter");
    assert_eq!(window.dialog_name().as_deref(), Some("Video"));
    window.let_go("enter");
    window.keys("escape alt-enter");
    window.hold("enter");
    assert_eq!(window.dialog_name().as_deref(), Some("Video"));
    window.let_go("enter");
    window.keys("escape");
    window.click("nav Categories");
    window.keys("shift-tab");
    window.hold("enter");
    assert_eq!(name_error(&mut window), None);
    // The next press is one.
    window.let_go("enter");
    window.keys("enter");
    assert_eq!(name_error(&mut window).as_deref(), Some("Enter a name."));
    window.keys("escape");
    // It was let go in another window, a picker for example.
    window.cx.simulate_keystrokes("enter");
    assert!(window.dialog().is_some());
    window.cx.deactivate_window();
    window.cx.update(|window, _| window.activate_window());
    window.cx.run_until_parked();
    window.cx.simulate_keystrokes("enter");
    assert_eq!(name_error(&mut window).as_deref(), Some("Enter a name."));
}

#[gpui::test]
fn the_dialog_stays_in_the_window_whatever_is_wrong(cx: &mut TestAppContext) {
    let mut list = standard();
    list[1].name = "a".repeat(200);
    let long = values([Change::Categories(list)]);
    let mut window = open_with(Row::Categories, long, Vec::new(), cx);
    window.resize(SETTINGS_MIN);
    window.click("nav Categories");
    window.keys("shift-tab enter");
    // A mistake in each field.
    for text in [
        "a".repeat(200),
        format!("https://example.com/{}", "a".repeat(180)),
        "b".repeat(186),
    ] {
        window
            .cx
            .write_to_clipboard(ClipboardItem::new_string(text));
        window.keys("secondary-v tab");
    }
    let dialog = window.dialog().expect("the dialog is open");
    let errors = dialog.read_with(window.cx, |dialog, cx| dialog.errors(cx).len());
    assert_eq!(errors, 3);
    let panel = window.bounds("panel");
    let height = px(SETTINGS_MIN.1);
    assert!(
        panel.top() >= px(0.) && panel.bottom() <= height,
        "{panel:?} in {height}"
    );
}

#[gpui::test]
fn a_category_goes_only_after_a_question(cx: &mut TestAppContext) {
    let mut window = open(Row::Categories, cx);
    window.keys("tab");
    let table = window.focused();
    window.keys("alt-enter up enter");
    assert!(window.has_dialog());
    window.keys("escape");
    assert!(!window.has_dialog());
    assert_eq!(window.changes(), []);
    window.keys("alt-enter up enter enter");
    assert_eq!(window.changes().len(), 1);
    assert_eq!(window.names(), STANDARD[1..]);
    assert_eq!(window.focused(), table);
}

#[gpui::test]
fn without_categories_the_standard_ones_can_come_back(cx: &mut TestAppContext) {
    let one = values([Change::Categories(standard()[..1].to_vec())]);
    let mut window = open_with(Row::Categories, one, Vec::new(), cx);
    window.keys("tab alt-enter up enter enter");
    assert_eq!(window.changes(), [Change::Categories(Vec::new())]);
    // "Add category" has the focus, and after it comes the way back.
    window.keys("tab enter");
    assert_eq!(window.names(), STANDARD);
}
