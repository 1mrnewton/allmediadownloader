//! The pane as a person uses it: with keys and a mouse, in a window that is
//! never on screen.

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

use gpui::{
    Bounds, Entity, FocusHandle, KeyDownEvent, Keystroke, Modifiers, MouseButton, MouseMoveEvent,
    Pixels, Point, Render, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext,
    Window, div, point, prelude::*, px, size,
};

use super::*;
use crate::{
    theme::{
        DETAILS_BREAK_FACTS, DETAILS_H, DETAILS_MIN_H, KeyboardNav, MS_DONE_FADE, MS_DONE_HOLD,
        ReduceMotion, TABLE_ROW_H, Theme,
    },
    ui::{Sample, Work, keyboard_root},
};

/// The size of the main column in the window of the tests.
const COLUMN: (f32, f32) = (920., 692.);

/// The pane at the foot of a column, as in the main window.
struct Column {
    pane: Entity<DetailsPane>,
    focus: FocusHandle,
}

impl Render for Column {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let room = window.viewport_size();
        self.pane.update(cx, |pane, cx| pane.set_room(room, cx));
        keyboard_root(div(), &self.focus)
            .flex()
            .flex_col()
            .size_full()
            .child(div().flex_1().min_h_0())
            .child(self.pane.clone())
    }
}

struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    pane: Entity<DetailsPane>,
    events: Rc<RefCell<Vec<DetailsEvent>>>,
}

fn open(details: Details, cx: &mut TestAppContext) -> Harness<'_> {
    cx.update(|cx| {
        cx.set_global(Theme::dark());
        cx.set_global(ReduceMotion(true));
        cx.set_global(KeyboardNav(false));
    });
    let (column, cx) = cx.add_window_view(|window, cx| {
        let focus = cx.focus_handle();
        window.focus(&focus);
        let pane = cx.new(|cx| DetailsPane::new(window, cx));
        Column { pane, focus }
    });
    let pane = column.read_with(cx, |column, _| column.pane.clone());
    let events = Rc::new(RefCell::new(Vec::new()));
    let heard = events.clone();
    cx.update(|window, cx| {
        cx.subscribe(&pane, move |_, event: &DetailsEvent, _| {
            heard.borrow_mut().push(*event);
        })
        .detach();
        window.activate_window();
        pane.update(cx, |pane, cx| pane.set(details, cx));
    });
    let mut harness = Harness { cx, pane, events };
    harness.resize(COLUMN);
    harness
}

impl Harness<'_> {
    fn resize(&mut self, (width, height): (f32, f32)) {
        self.cx.simulate_resize(size(px(width), px(height)));
        self.cx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
    }

    fn bounds(&mut self, name: &'static str) -> Bounds<Pixels> {
        let found = self.cx.debug_bounds(name);
        found.unwrap_or_else(|| panic!("{name} is not drawn"))
    }

    /// Whether it has been drawn at any time: gpui keeps the places of what
    /// is gone.
    fn was_drawn(&mut self, name: &'static str) -> bool {
        self.cx.debug_bounds(name).is_some()
    }

    fn read<R>(&mut self, read: impl FnOnce(&DetailsPane) -> R) -> R {
        self.pane.read_with(self.cx, |pane, _| read(pane))
    }

    fn click(&mut self, name: &'static str) {
        let at = self.bounds(name).center();
        self.cx.simulate_click(at, Modifiers::none());
    }

    fn move_to(&mut self, at: Point<Pixels>, pressed_button: Option<MouseButton>) {
        self.cx.simulate_event(MouseMoveEvent {
            position: at,
            pressed_button,
            modifiers: Modifiers::none(),
        });
    }

    /// Takes the edge and moves it up by so much, without letting go.
    fn take_edge(&mut self, up: f32) -> Point<Pixels> {
        let at = self.bounds("edge").center();
        self.cx
            .simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        let to = point(at.x, at.y - px(up));
        self.move_to(to, Some(MouseButton::Left));
        to
    }

    fn let_go(&mut self, at: Point<Pixels>) {
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    }

    fn height(&mut self) -> f32 {
        self.bounds("details").size.height.into()
    }

    fn tab(&mut self) -> Tab {
        self.read(DetailsPane::tab)
    }

    fn edit(&mut self, change: impl FnOnce(&mut Download)) {
        self.pane.update(self.cx, |pane, cx| {
            let one = |details: &mut Details| match details {
                Details::One(download) => change(download),
                _ => panic!("no single download"),
            };
            pane.edit(one, cx);
        });
        self.cx.run_until_parked();
    }

    fn set(&mut self, details: Details) {
        self.pane.update(self.cx, |pane, cx| pane.set(details, cx));
        self.cx.run_until_parked();
    }

    /// What came out since the last time.
    fn events(&mut self) -> Vec<DetailsEvent> {
        self.events.take()
    }
}

fn plain() -> Download {
    Download {
        id: 1,
        name: "image.iso".into(),
        state: State::Downloading,
        connections: 2,
        done: 300,
        total: Some(1000),
        host: Some("example.org".into()),
        folder: Some("/downloads".into()),
        link: "https://example.org/files/of/2026/image.iso".into(),
        ranges: vec![
            DiskRange {
                start: 0,
                end: 200,
                until: 500,
                work: Work::Writing,
                connection: Some(1),
                speed: 10,
            },
            DiskRange {
                start: 500,
                end: 600,
                until: 1000,
                work: Work::Retrying,
                connection: Some(2),
                speed: 0,
            },
        ],
        log: vec![LogLine::default()],
        ..Download::default()
    }
}

fn torrent(files: usize) -> Download {
    let file = |ix| File {
        name: format!("file {ix}").into(),
        size: 100,
        done: 0,
        ticked: ix % 2 == 0,
    };
    Download {
        id: 2,
        files: Arc::new((0..files).map(file).collect()),
        torrent: Some(Torrent::default()),
        ..plain()
    }
}

fn one(download: Download) -> Details {
    Details::One(Box::new(download))
}

// ---- tabs -----------------------------------------------------------------------

#[gpui::test]
fn the_tabs_are_one_stop_and_the_arrows_change_them(cx: &mut TestAppContext) {
    let mut pane = open(one(torrent(3)), cx);
    pane.keys("tab");
    for tab in &Tab::ALL[1..] {
        pane.keys("right");
        assert_eq!(pane.tab(), *tab);
        assert_eq!(pane.events(), [DetailsEvent::TabChanged(*tab)]);
    }
    // There is nothing after the last, and nothing to tell.
    pane.keys("right");
    assert_eq!((pane.tab(), pane.events()), (Tab::Log, vec![]));
    pane.keys("left");
    assert_eq!(pane.tab(), Tab::Trackers);
    pane.keys("home left");
    assert_eq!(pane.tab(), Tab::Overview);
    pane.keys("end");
    assert_eq!(pane.tab(), Tab::Log);
    // With a modifier the key is somebody else's.
    pane.events();
    pane.keys("cmd-left ctrl-left");
    assert_eq!((pane.tab(), pane.events()), (Tab::Log, vec![]));
}

#[gpui::test]
fn a_click_on_a_word_shows_its_tab(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    pane.click("tab Speed");
    assert_eq!(pane.events(), [DetailsEvent::TabChanged(Tab::Speed)]);
    pane.click("tab Speed");
    assert_eq!(pane.events(), []);
    // The arrows go on from there.
    pane.keys("right");
    assert_eq!(pane.events(), [DetailsEvent::TabChanged(Tab::Log)]);
}

#[gpui::test]
fn the_words_do_not_move_when_the_tab_changes(cx: &mut TestAppContext) {
    let mut pane = open(one(torrent(3)), cx);
    let before = pane.bounds("tab Log");
    pane.click("tab Speed");
    assert_eq!(pane.bounds("tab Log"), before);
    pane.click("tab Log");
    assert_eq!(pane.bounds("tab Log"), before);
}

#[gpui::test]
fn a_download_without_the_tab_shows_its_overview_until_one_has_it(cx: &mut TestAppContext) {
    let mut pane = open(one(torrent(3)), cx);
    pane.click("tab Files");
    pane.events();
    pane.set(one(plain()));
    assert_eq!(pane.tab(), Tab::Overview);
    pane.set(Details::Several(Several::default()));
    assert_eq!(pane.tab(), Tab::Overview);
    pane.set(Details::Nothing);
    assert_eq!(pane.tab(), Tab::Overview);
    pane.set(one(torrent(3)));
    assert_eq!(pane.tab(), Tab::Files);
    // The user has changed nothing.
    assert_eq!(pane.events(), []);
}

#[gpui::test]
fn tab_goes_from_the_tabs_through_the_overview_to_close(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    pane.keys("tab tab enter");
    assert_eq!(pane.events(), [DetailsEvent::OpenFolder]);
    pane.keys("tab space");
    assert_eq!(pane.events(), [DetailsEvent::CopyLink]);
    pane.keys("tab enter");
    assert_eq!(pane.events(), [DetailsEvent::Close]);
    // And round again.
    pane.keys("tab right");
    assert_eq!(pane.events(), [DetailsEvent::TabChanged(Tab::Speed)]);
}

// ---- overview -------------------------------------------------------------------

#[gpui::test]
fn the_overview_fits_at_the_default_height_and_scrolls_at_the_least(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    assert_eq!(pane.height(), DETAILS_H);
    // §5.11: 208 with the 32 of the tab bar.
    assert_eq!(pane.bounds("overview").size.height, px(208. - 32.));
    let hidden = |pane: &mut Harness| {
        let area = pane.bounds("area").size.height;
        f32::from(pane.bounds("overview").size.height - area)
    };
    assert!(hidden(&mut pane) < 0.);
    let to = pane.take_edge(-300.);
    pane.let_go(to);
    assert!(hidden(&mut pane) > 0.);
    let before = pane.bounds("fact Link").top();
    let position = pane.bounds("area").center();
    pane.cx.simulate_event(ScrollWheelEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(-500.))),
        ..ScrollWheelEvent::default()
    });
    let moved = f32::from(before - pane.bounds("fact Link").top());
    assert_eq!(moved, hidden(&mut pane));
}

#[gpui::test]
fn tab_scrolls_to_the_button_it_goes_to(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    pane.resize((520., 452.));
    let link = |pane: &mut Harness| pane.bounds("fact Link").bottom();
    let foot = pane.bounds("details").bottom();
    assert!(link(&mut pane) > foot);
    pane.keys("tab tab tab");
    assert!(link(&mut pane) < foot);
    pane.keys("enter");
    assert_eq!(pane.events(), [DetailsEvent::CopyLink]);
    // And back up.
    pane.keys("shift-tab");
    let area = pane.bounds("area");
    assert!(pane.bounds("fact Saved to").top() >= area.top());
}

#[gpui::test]
fn the_facts_stand_in_four_columns_or_two(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    let columns = |pane: &mut Harness| {
        let names = [
            "fact Source",
            "fact Saved to",
            "fact Added",
            "fact Average speed",
        ];
        let first = pane.bounds(names[0]).top();
        names
            .iter()
            .filter(|name| pane.bounds(name).top() == first)
            .count()
    };
    assert_eq!(columns(&mut pane), 4);
    pane.resize((DETAILS_BREAK_FACTS, 692.));
    assert_eq!(columns(&mut pane), 4);
    pane.resize((DETAILS_BREAK_FACTS - 1., 692.));
    assert_eq!(columns(&mut pane), 2);
}

#[gpui::test]
fn a_folder_with_a_line_break_and_a_signed_link_are_drawn(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    // Where the button behind the link is says how long the link is.
    let link_end = |pane: &mut Harness| {
        let place = pane.read(|pane| pane.link_button.place.get());
        place.left() - pane.bounds("fact Link").left()
    };
    pane.edit(|download| {
        download.folder = Some("/downloads/a\nb".into());
        download.link = "https://files.example.org/image.iso".into();
    });
    let short = link_end(&mut pane);
    assert!(short > px(100.));
    let signature = "aB3/x9~Q".repeat(200);
    let signed = format!("https://files.example.org/image.iso?Signature={signature}");
    pane.edit(|download| download.link = signed.into());
    assert_eq!(link_end(&mut pane), short);
    // And in a window that leaves neither of them its room.
    pane.resize((520., 692.));
    pane.edit(|download| {
        download.folder = Some(format!("/downloads/{}", "a\n".repeat(200)).into());
        download.link = "https://example.org/a\nb".into();
    });
    assert!(link_end(&mut pane) > px(0.));
}

#[gpui::test]
fn each_range_of_the_bar_has_a_place_for_its_tooltip(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    let bar = pane.bounds("details bar");
    let width = f32::from(bar.size.width);
    let near = |a: f32, b: f32| (a - b).abs() < 0.5;
    let first = pane.bounds("range 0");
    assert_eq!(first.left(), bar.left());
    assert!(near(first.size.width.into(), width * 0.2));
    // With the mark behind it.
    let second = pane.bounds("range 1");
    assert!(near((second.left() - bar.left()).into(), width * 0.5));
    assert!(near(second.size.width.into(), width * 0.1 + 14.));
}

#[gpui::test]
fn the_bar_says_that_the_download_has_completed_and_is_gone(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    pane.edit(|download| download.state = State::Done);
    assert!(pane.read(DetailsPane::is_completing));
    let shown = Duration::from_millis(MS_DONE_HOLD + MS_DONE_FADE);
    pane.cx.executor().advance_clock(shown);
    pane.cx.run_until_parked();
    assert!(!pane.read(DetailsPane::is_completing));

    // One that was complete before says nothing of the kind.
    pane.set(one(Download {
        id: 7,
        state: State::Done,
        ..plain()
    }));
    assert!(!pane.read(DetailsPane::is_completing));
}

#[gpui::test]
fn the_facts_stay_where_they_are_when_the_download_completes(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    let before = pane.bounds("fact Link");
    pane.edit(|download| download.state = State::Done);
    assert_eq!(pane.bounds("fact Link"), before);
    let shown = Duration::from_millis(MS_DONE_HOLD + MS_DONE_FADE);
    pane.cx.executor().advance_clock(shown);
    pane.cx.run_until_parked();
    assert!(!pane.read(DetailsPane::is_completing));
    assert_eq!(pane.bounds("fact Link"), before);
}

// ---- files ----------------------------------------------------------------------

#[gpui::test]
fn space_ticks_the_file_the_ring_is_on(cx: &mut TestAppContext) {
    let mut pane = open(one(torrent(3)), cx);
    pane.click("tab Files");
    pane.events();
    pane.keys("tab space");
    let tick = |file, on| DetailsEvent::TickFile { file, on };
    assert_eq!(pane.events(), [tick(0, false)]);
    pane.keys("down space");
    assert_eq!(pane.events(), [tick(1, true)]);
    // The pane shows what it is given: nothing has changed yet.
    pane.keys("space");
    assert_eq!(pane.events(), [tick(1, true)]);
    pane.edit(|download| Arc::make_mut(&mut download.files)[1].ticked = true);
    pane.keys("space");
    assert_eq!(pane.events(), [tick(1, false)]);
    // The last row is the end.
    pane.keys("down down down space");
    assert_eq!(pane.events(), [tick(2, false)]);
    pane.keys("home space");
    assert_eq!(pane.events(), [tick(0, false)]);
    // The table is one stop.
    pane.keys("tab enter");
    assert_eq!(pane.events(), [DetailsEvent::Close]);
}

#[gpui::test]
fn a_held_space_ticks_once(cx: &mut TestAppContext) {
    let mut pane = open(one(torrent(3)), cx);
    pane.click("tab Files");
    pane.keys("tab");
    pane.events();
    for is_held in [false, true, true] {
        let keystroke = Keystroke::parse("space").unwrap();
        pane.cx.simulate_event(KeyDownEvent { keystroke, is_held });
    }
    assert_eq!(pane.events().len(), 1);
}

#[gpui::test]
fn a_click_anywhere_on_a_row_ticks_its_file(cx: &mut TestAppContext) {
    let mut pane = open(one(torrent(3)), cx);
    pane.click("tab Files");
    pane.events();
    pane.click("file 1");
    let row = pane.bounds("file 2");
    let end = point(row.right() - px(20.), row.center().y);
    pane.cx.simulate_click(end, Modifiers::none());
    let tick = |file, on| DetailsEvent::TickFile { file, on };
    assert_eq!(pane.events(), [tick(1, true), tick(2, false)]);
    // The keys go on from there.
    pane.keys("up space");
    assert_eq!(pane.events(), [tick(1, true)]);
}

#[gpui::test]
fn the_only_ticked_file_is_known_as_that(cx: &mut TestAppContext) {
    let mut pane = open(one(torrent(3)), cx);
    pane.click("tab Files");
    assert_eq!(pane.read(|pane| pane.last_ticked), None);
    pane.edit(|download| Arc::make_mut(&mut download.files)[0].ticked = false);
    assert_eq!(pane.read(|pane| pane.last_ticked), Some(2));
    // The owner says why it stays.
    pane.click("file 2");
    assert_eq!(
        pane.events(),
        [
            DetailsEvent::TabChanged(Tab::Files),
            DetailsEvent::TickFile { file: 2, on: false }
        ]
    );
    pane.edit(|download| Arc::make_mut(&mut download.files)[1].ticked = true);
    assert_eq!(pane.read(|pane| pane.last_ticked), None);
}

#[gpui::test]
fn what_finds_peers_has_a_line_after_the_trackers(cx: &mut TestAppContext) {
    let tracker = Tracker {
        address: "udp://tracker.test:80".into(),
        status: Some(TrackerStatus::Refused),
        message: Some("no".into()),
        ..Tracker::default()
    };
    let with = |change: fn(&mut Torrent)| {
        let mut lists = Torrent {
            trackers: vec![tracker.clone()],
            dht: Some(Tracker::default()),
            exchange: Some(3),
            ..Torrent::default()
        };
        change(&mut lists);
        one(Download {
            torrent: Some(lists),
            ..torrent(1)
        })
    };
    // Each in a window of its own: gpui keeps the places of what is gone.
    for (details, dht, exchange, private) in [
        (with(|_| {}), true, true, false),
        (with(|it| it.dht = None), false, true, false),
        (with(|it| it.trackers.clear()), false, false, false),
        (with(|it| it.told = Told::NotYet), false, false, false),
        (with(|it| it.told = Told::NoDetails), false, false, false),
        (
            with(|it| (it.dht, it.exchange, it.is_private) = (None, None, true)),
            false,
            false,
            true,
        ),
    ] {
        let mut pane = open(details, cx);
        pane.click("tab Trackers");
        pane.cx.run_until_parked();
        assert_eq!(pane.was_drawn("DHT"), dht);
        assert_eq!(pane.was_drawn("Peer exchange"), exchange);
        assert_eq!(pane.was_drawn("only trackers"), private);
    }
}

#[gpui::test]
fn the_ring_stays_in_view_among_thousands_of_files(cx: &mut TestAppContext) {
    let mut pane = open(one(torrent(5000)), cx);
    pane.click("tab Files");
    pane.keys("tab end");
    let foot = pane.bounds("details").bottom();
    let last = pane.bounds("file 4999");
    assert_eq!(last.bottom(), foot);
    // Only what is in view is drawn.
    assert!(!pane.was_drawn("file 2500"));
    // One row up is in view already: nothing moves.
    pane.keys("up");
    assert_eq!(pane.bounds("file 4999"), last);
    // Whoever scrolls away comes back to it with Tab.
    pane.keys("shift-tab");
    pane.read(|pane| {
        let rows = pane.list.0.borrow().base_handle.clone();
        rows.set_offset(point(px(0.), px(0.)));
    });
    pane.keys("tab");
    let end = pane.read(|pane| {
        let rows = pane.list.0.borrow().base_handle.clone();
        rows.bounds().size.height - rows.offset().y
    });
    assert_eq!(end, px(4999. * TABLE_ROW_H));
    pane.keys("home");
    let first = pane.bounds("file 0");
    assert_eq!(first.size.height, px(TABLE_ROW_H));
    assert!(first.top() > pane.bounds("tab Files").bottom());
    // With fewer files the ring is on one that is there.
    pane.keys("end");
    pane.edit(|download| Arc::make_mut(&mut download.files).truncate(2));
    pane.events();
    pane.keys("space");
    let tick = DetailsEvent::TickFile { file: 1, on: true };
    assert_eq!(pane.events(), [tick]);
}

// ---- speed and log --------------------------------------------------------------

#[gpui::test]
fn the_pointer_reads_the_graph(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    pane.edit(|download| {
        for second in 0..60 {
            let sample = Sample {
                down: 5000 + second,
                up: 0,
            };
            download.speeds.push(sample, second as i64 * 1000);
        }
    });
    pane.click("tab Speed");
    let graph = pane.bounds("speed graph");
    let pointed = |pane: &mut Harness| pane.read(|pane| pane.pointed);
    // Four minutes ago there was no download.
    pane.move_to(
        point(graph.left() + graph.size.width / 5., graph.center().y),
        None,
    );
    assert!(!pane.was_drawn("reading"));
    pane.move_to(point(graph.right() - px(1.), graph.center().y), None);
    assert_eq!(pointed(&mut pane), Some(0));
    assert!(pane.was_drawn("reading"));
    pane.move_to(point(graph.center().x, px(10.)), None);
    assert_eq!(pointed(&mut pane), None);
}

#[gpui::test]
fn the_log_opens_at_its_end_and_follows_it(cx: &mut TestAppContext) {
    let line = || LogLine {
        text: "Something happened.".into(),
        ..LogLine::default()
    };
    let mut pane = open(one(plain()), cx);
    pane.edit(|download| download.log = vec![line(); 100]);
    pane.click("tab Log");
    pane.cx.run_until_parked();
    let is_at_end = |pane: &mut Harness| pane.read(DetailsPane::is_at_end);
    assert!(is_at_end(&mut pane));
    pane.edit(|download| download.log.push(line()));
    assert!(is_at_end(&mut pane));

    // Whoever reads further up is left there.
    let position = pane.bounds("area").center();
    pane.cx.simulate_event(ScrollWheelEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(200.))),
        ..ScrollWheelEvent::default()
    });
    assert!(!is_at_end(&mut pane));
    pane.edit(|download| download.log.push(line()));
    assert!(!is_at_end(&mut pane));

    pane.events();
    pane.keys("tab enter");
    assert_eq!(pane.events(), [DetailsEvent::CopyLog]);
}

#[gpui::test]
fn an_error_in_the_log_has_a_dot_beside_the_word(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    let word = pane.bounds("tab Log");
    assert!(!pane.was_drawn("error dot"));
    pane.edit(|download| {
        let is_error = true;
        download.log.push(LogLine {
            is_error,
            ..LogLine::default()
        });
    });
    // The word stays where it was, and the dot is in the space around it.
    assert_eq!(pane.bounds("tab Log"), word);
    let dot = pane.bounds("error dot");
    assert!(dot.right() <= word.right(), "{dot:?} in {word:?}");
    // Also beside the ring.
    pane.keys("tab end");
    let ring = pane.bounds("ring tab");
    assert!(dot.left() >= ring.right(), "{dot:?} beside {ring:?}");
    assert!((dot.center().y - word.center().y).abs() < px(1.));
}

// ---- height ---------------------------------------------------------------------

#[gpui::test]
fn the_edge_changes_the_height_within_its_limits(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    let foot = pane.bounds("details").bottom();
    let to = pane.take_edge(50.);
    assert_eq!(pane.height(), DETAILS_H + 50.);
    assert_eq!(pane.bounds("details").bottom(), foot);
    // It is told once, at the end.
    assert_eq!(pane.events(), []);
    pane.let_go(to);
    assert_eq!(pane.events(), [DetailsEvent::HeightChanged(270.)]);

    let to = pane.take_edge(1000.);
    pane.let_go(to);
    let most = COLUMN.1 / 2.;
    assert_eq!(pane.height(), most);
    assert_eq!(pane.events(), [DetailsEvent::HeightChanged(most)]);

    let to = pane.take_edge(-1000.);
    pane.let_go(to);
    assert_eq!(pane.height(), DETAILS_MIN_H);
    assert_eq!(pane.events(), [DetailsEvent::HeightChanged(DETAILS_MIN_H)]);

    // No way, no change.
    let to = pane.take_edge(0.);
    pane.let_go(to);
    assert_eq!(pane.events(), []);
    // After that the pointer is only a pointer.
    pane.move_to(point(to.x, to.y - px(90.)), None);
    assert_eq!(pane.height(), DETAILS_MIN_H);
}

#[gpui::test]
fn a_drag_that_ends_outside_the_window_ends(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    let to = pane.take_edge(40.);
    pane.move_to(to, None);
    assert_eq!(pane.events(), [DetailsEvent::HeightChanged(260.)]);
    pane.move_to(point(to.x, to.y - px(40.)), None);
    assert_eq!(pane.height(), 260.);
}

#[gpui::test]
fn a_low_window_takes_height_and_a_high_one_gives_it_back(cx: &mut TestAppContext) {
    let mut pane = open(one(plain()), cx);
    let to = pane.take_edge(100.);
    pane.let_go(to);
    pane.events();
    pane.resize((920., 452.));
    assert_eq!(pane.height(), 226.);
    pane.resize(COLUMN);
    assert_eq!(pane.height(), 320.);
    assert_eq!(pane.events(), []);
}
