//! The sheet as a person uses it: with keys and a mouse, in a window that is
//! never on screen.

use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AppContext, Bounds, Context, Entity, FocusHandle, IntoElement, Modifiers, MouseButton, Pixels,
    Render, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext, Window, div, point,
    prelude::*, px, size,
};

use super::*;
use crate::{
    theme::{
        ReduceMotion, SCROLLBAR_LANE, SCROLLBAR_THUMB_W, SHEET_WINDOW_MARGIN, SP_8, TABLE_ROW_H,
        Theme, WINDOW_DEFAULT, WINDOW_MIN, features_data,
    },
    ui::keyboard_root,
};

const MB: u64 = 1024 * 1024;

/// A window with a sheet over a control that had the focus before.
struct Host {
    root: FocusHandle,
    behind: FocusHandle,
    sheet: Option<Entity<TorrentSheet>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        keyboard_root(div().size_full(), &self.root)
            .child(
                div()
                    .id("behind")
                    .track_focus(&self.behind.clone().tab_stop(true)),
            )
            .children(self.sheet.clone())
    }
}

struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    host: Entity<Host>,
    sheet: Entity<TorrentSheet>,
    events: Rc<RefCell<Vec<TorrentEvent>>>,
}

fn open(torrent: Torrent, cx: &mut TestAppContext) -> Harness<'_> {
    open_with(torrent, None, cx)
}

fn open_with(torrent: Torrent, space: Option<DiskSpace>, cx: &mut TestAppContext) -> Harness<'_> {
    cx.update(|cx| {
        cx.set_global(Theme::dark());
        cx.set_global(ReduceMotion(true));
    });
    let (host, cx) = cx.add_window_view(|window, cx| {
        let behind = cx.focus_handle();
        window.focus(&behind);
        Host {
            root: cx.focus_handle(),
            behind,
            sheet: None,
        }
    });
    let (width, height) = WINDOW_DEFAULT;
    cx.simulate_resize(size(px(width), px(height)));
    let options = Options {
        folder: PathBuf::from("/downloads"),
        space,
    };
    let events = Rc::new(RefCell::new(Vec::new()));
    let sheet = cx.update(|window, cx| {
        let sheet = cx.new(|cx| TorrentSheet::new(&torrent, options, window, cx));
        sheet.update(cx, |sheet, _| sheet.came_up(long_ago()));
        let heard = events.clone();
        cx.subscribe(&sheet, move |_, event: &TorrentEvent, _| {
            heard.borrow_mut().push(event.clone());
        })
        .detach();
        host.update(cx, |host, cx| {
            host.sheet = Some(sheet.clone());
            cx.notify();
        });
        sheet
    });
    cx.run_until_parked();
    Harness {
        cx,
        host,
        sheet,
        events,
    }
}

/// Somebody has had the time to see a sheet that came up then.
fn long_ago() -> Instant {
    let ago = Instant::now().checked_sub(Duration::from_secs(5));
    ago.expect("the clock is older than that")
}

impl Harness<'_> {
    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
    }

    fn press(&mut self, key: &str, times: usize) {
        for _ in 0..times {
            self.keys(key);
        }
    }

    fn bounds(&mut self, name: &'static str) -> Bounds<Pixels> {
        let found = self.cx.debug_bounds(name);
        found.unwrap_or_else(|| panic!("{name} is not drawn"))
    }

    fn click(&mut self, name: &'static str) {
        let at = self.bounds(name).center();
        self.cx.simulate_click(at, Modifiers::default());
    }

    /// The row with so many rows before it. gpui remembers the bounds of what
    /// has ever been drawn, so those of a row may be old ones. The list as a
    /// whole is in every frame.
    fn row(&mut self, line: usize) -> Bounds<Pixels> {
        let list = self.bounds("list");
        let down = point(px(0.), px(TABLE_ROW_H) * line as f32);
        Bounds::new(list.origin + down, size(list.size.width, px(TABLE_ROW_H)))
    }

    fn is_in_sight(&mut self, part: Bounds<Pixels>) -> bool {
        let body = self.bounds("body");
        part.top() >= body.top() && part.bottom() <= body.bottom()
    }

    fn is_row_in_sight(&mut self, line: usize) -> bool {
        let row = self.row(line);
        self.is_in_sight(row)
    }

    fn make_window_smallest(&mut self) {
        let (width, height) = WINDOW_MIN;
        self.cx.simulate_resize(size(px(width), px(height)));
    }

    fn scroll_down(&mut self, by: f32) {
        let position = self.bounds("body").center();
        self.cx.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(-by))),
            ..ScrollWheelEvent::default()
        });
    }

    fn update(&mut self, act: impl FnOnce(&mut TorrentSheet, &mut Context<TorrentSheet>)) {
        self.sheet.update(self.cx, act);
        self.cx.run_until_parked();
    }

    fn events(&self) -> Vec<TorrentEvent> {
        self.events.take()
    }

    /// The files that Return downloads now, and whether in order. The sheet
    /// can be used again after that.
    fn answer(&mut self) -> Option<(Vec<usize>, bool)> {
        self.keys("enter");
        self.update(|sheet, cx| sheet.set_busy(false, cx));
        match self.events().as_slice() {
            [] => None,
            [
                TorrentEvent::Download {
                    files, in_order, ..
                },
            ] => Some((files.clone(), *in_order)),
            other => panic!("one download, not {other:?}"),
        }
    }

    fn files(&mut self) -> Option<Vec<usize>> {
        self.answer().map(|(files, _)| files)
    }

    fn message(&mut self) -> Option<String> {
        self.sheet
            .read_with(self.cx, |sheet, _| sheet.message_text())
    }

    fn focused(&mut self) -> Option<FocusHandle> {
        self.cx.update(|window, cx| window.focused(cx))
    }

    fn scrolled(&mut self) -> Pixels {
        self.sheet.read_with(self.cx, TorrentSheet::scrolled)
    }
}

/// A torrent of files such as `extras/notes.txt`.
fn torrent(files: &[(&str, u64)]) -> Torrent {
    Torrent {
        name: "Torrent".into(),
        trackers: 2,
        files: files
            .iter()
            .map(|(path, size)| TorrentFile {
                path: path.split('/').map(str::to_owned).collect(),
                size: *size,
            })
            .collect(),
    }
}

/// The nodes: 0 the torrent, 1 `a`, 2 `a/b`, 3 `one`, 4 `two`, 5 `three`, 6
/// `four`.
fn nested() -> Torrent {
    torrent(&[
        ("a/b/one", MB),
        ("a/b/two", 2 * MB),
        ("a/three", 4 * MB),
        ("four", 8 * MB),
    ])
}

fn many(count: usize) -> Torrent {
    let files = (0..count).map(|ix| TorrentFile {
        path: vec![format!("file {ix}.txt")],
        size: MB,
    });
    Torrent {
        files: files.collect(),
        ..torrent(&[])
    }
}

fn disk(free: u64) -> DiskSpace {
    DiskSpace {
        disk: "Macintosh HD".into(),
        free,
    }
}

// ---- keyboard -------------------------------------------------------------------

#[gpui::test]
fn return_downloads_what_is_ticked_once(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    sheet.keys("enter enter");
    let wanted = TorrentEvent::Download {
        files: vec![0, 1, 2, 3],
        folder: PathBuf::from("/downloads"),
        in_order: false,
    };
    // The second press finds the button busy.
    assert_eq!(sheet.events(), [wanted]);
}

#[gpui::test]
fn a_key_that_was_meant_for_what_was_there_before_does_nothing(cx: &mut TestAppContext) {
    let mut t = open(nested(), cx);
    // Up for no time at all, by a clock that runs ahead of the test.
    let later = Instant::now() + Duration::from_secs(600);
    t.sheet.update(t.cx, |sheet, _| sheet.came_up(later));
    t.keys("enter escape");
    assert!(t.events.borrow().is_empty());
    t.sheet.update(t.cx, |sheet, _| sheet.came_up(long_ago()));
    t.keys("enter");
    assert_eq!(t.events.borrow().len(), 1);
}

#[gpui::test]
fn escape_cancels_and_gives_the_focus_back(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    let behind = sheet
        .host
        .read_with(sheet.cx, |host, _| host.behind.clone());
    assert_ne!(sheet.focused(), Some(behind.clone()));
    sheet.keys("escape escape");
    assert_eq!(sheet.events(), [TorrentEvent::Cancel]);
    assert_eq!(sheet.focused(), Some(behind));
}

#[gpui::test]
fn the_arrows_move_and_space_ticks(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    // All, the torrent, a, b, one, two.
    sheet.keys("down down down down down space");
    assert_eq!(sheet.files(), Some(vec![0, 2, 3]));
    sheet.keys("up up space");
    assert_eq!(sheet.files(), Some(vec![0, 1, 2, 3]), "b was mixed");
    sheet.keys("space");
    assert_eq!(sheet.files(), Some(vec![2, 3]));
    // Past the last, and past the first: they stay there.
    sheet.keys("down down down down down down down down space");
    assert_eq!(sheet.files(), Some(vec![2]));
    sheet.keys("up up up up up up up up up up space");
    assert_eq!(sheet.files(), Some(vec![0, 1, 2, 3]));
}

#[gpui::test]
fn left_and_right_close_and_open_a_folder(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    // On `one`: to its folder, which closes, and to the next.
    sheet.keys("down down down down left left down space");
    assert_eq!(sheet.files(), Some(vec![0, 1, 3]), "three comes after b");
    sheet.keys("up left left down space");
    assert_eq!(sheet.files(), Some(vec![0, 1]), "four comes after a");
    // b is still closed in a. Right does nothing to an open folder.
    sheet.keys("up right right down down space");
    assert_eq!(sheet.files(), Some(vec![0, 1, 2]));
    sheet.keys("up right down space");
    assert_eq!(sheet.files(), Some(vec![1, 2]));
    // On the box for all there is nothing to close.
    sheet.keys("up up up up left right space space");
    assert_eq!(sheet.files(), None);
}

#[gpui::test]
fn tab_goes_round_inside_the_sheet(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    let first = sheet.focused();
    let behind = sheet
        .host
        .read_with(sheet.cx, |host, _| host.behind.clone());
    // The list, the checkbox, Change…, Cancel and Download.
    let mut seen = vec![first.clone()];
    for _ in 1..5 {
        sheet.keys("tab");
        let now = sheet.focused();
        assert!(!seen.contains(&now), "a new stop each time");
        assert_ne!(now, Some(behind.clone()));
        seen.push(now);
    }
    sheet.keys("tab");
    assert_eq!(sheet.focused(), first, "after the last comes the first");
    sheet.keys("shift-tab");
    assert_eq!(Some(&sheet.focused()), seen.last());
}

#[gpui::test]
fn every_control_is_used_with_the_keyboard(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    sheet.keys("tab space");
    assert_eq!(sheet.answer(), Some((vec![0, 1, 2, 3], true)));
    sheet.keys("space");
    assert_eq!(sheet.answer(), Some((vec![0, 1, 2, 3], false)));
    // Left and Right belong to the list alone, Up and Down lead back to it.
    sheet.keys("left right tab space");
    assert_eq!(sheet.events(), [TorrentEvent::ChangeFolder]);
    sheet.keys("down down space");
    assert_eq!(sheet.files(), Some(vec![3]));
    sheet.keys("tab tab tab space");
    assert_eq!(sheet.events(), [TorrentEvent::Cancel]);
}

// ---- mouse ----------------------------------------------------------------------

#[gpui::test]
fn a_click_on_a_row_ticks_it(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    sheet.click("node 4");
    sheet.click("primary");
    let wanted = TorrentEvent::Download {
        files: vec![0, 2, 3],
        folder: PathBuf::from("/downloads"),
        in_order: false,
    };
    assert_eq!(sheet.events(), [wanted]);
    sheet.update(|sheet, cx| sheet.set_busy(false, cx));
    sheet.click("node 1");
    assert_eq!(
        sheet.files(),
        Some(vec![0, 1, 2, 3]),
        "a mixed box ticks all"
    );
    sheet.click("all");
    assert_eq!(sheet.files(), None);
    sheet.click("node 6");
    // The keyboard goes on from there.
    sheet.keys("up space");
    assert_eq!(sheet.files(), Some(vec![2, 3]));
    sheet.click("in order");
    assert_eq!(sheet.answer(), Some((vec![2, 3], true)));
    sheet.click("change");
    sheet.click("cancel");
    let wanted = [TorrentEvent::ChangeFolder, TorrentEvent::Cancel];
    assert_eq!(sheet.events(), wanted);
}

#[gpui::test]
fn the_arrow_opens_and_closes_and_ticks_nothing(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    let below = sheet.bounds("node 6").top();
    sheet.click("arrow 1");
    assert_eq!(sheet.bounds("node 6").top(), below - px(4. * TABLE_ROW_H));
    assert_eq!(sheet.files(), Some(vec![0, 1, 2, 3]));
    // The keyboard is on the folder: it opens again.
    sheet.keys("right");
    assert_eq!(sheet.bounds("node 6").top(), below);
    // The target is larger than the arrow.
    let square = sheet.bounds("arrow 1");
    assert_eq!(square.size, size(px(24.), px(24.)));
    let corner = square.origin + point(px(1.), px(1.));
    sheet.cx.simulate_click(corner, Modifiers::default());
    assert_eq!(sheet.bounds("node 6").top(), below - px(4. * TABLE_ROW_H));
    assert_eq!(sheet.files(), Some(vec![0, 1, 2, 3]));
}

#[gpui::test]
fn one_file_has_one_row(cx: &mut TestAppContext) {
    let mut sheet = open(torrent(&[("deep/down/movie.mkv", MB)]), cx);
    assert!(sheet.cx.debug_bounds("all").is_none());
    sheet.keys("up down left right space");
    assert_eq!(sheet.files(), None);
    sheet.click("node 0");
    assert_eq!(sheet.files(), Some(vec![0]));
}

#[gpui::test]
fn without_a_file_there_is_only_the_way_out(cx: &mut TestAppContext) {
    let mut sheet = open(torrent(&[]), cx);
    sheet.keys("space down left enter");
    assert_eq!(sheet.events(), [TorrentEvent::Cancel], "it has the focus");

    // There is nothing to set for no file.
    let mut sheet = open(torrent(&[]), cx);
    for name in ["in order", "change", "primary"] {
        sheet.click(name);
    }
    assert_eq!(sheet.events(), []);
    let in_order = |sheet: &TorrentSheet, _: &gpui::App| sheet.choice().1;
    assert!(!sheet.sheet.read_with(sheet.cx, in_order));
}

#[gpui::test]
fn tab_stays_on_the_only_control_that_can_be_used(cx: &mut TestAppContext) {
    let mut sheet = open(torrent(&[]), cx);
    let behind = sheet
        .host
        .read_with(sheet.cx, |host, _| host.behind.clone());
    let only = sheet.focused();
    assert_ne!(only, Some(behind.clone()));
    for key in ["tab", "tab", "shift-tab", "shift-tab", "tab"] {
        sheet.keys(key);
        assert_eq!(sheet.focused(), only, "{key}");
    }
    sheet.keys("escape");
    assert_eq!(sheet.events(), [TorrentEvent::Cancel]);
    assert_eq!(sheet.focused(), Some(behind));
}

#[gpui::test]
fn tab_goes_on_from_a_button_that_went_dead(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    let list = sheet.focused();
    sheet.keys("shift-tab enter");
    // The answer: there is no room for what is ticked.
    let full = Message::NoSpace(disk(0));
    sheet.update(|sheet, cx| sheet.set_message(Some(full), cx));
    let primary = sheet.focused();
    assert_ne!(primary, list);
    sheet.keys("enter space");
    assert_eq!(sheet.events().len(), 1, "only the first Return");
    sheet.keys("tab");
    assert_eq!(sheet.focused(), list);
    // The other way round it is no stop any more: Cancel is.
    sheet.keys("shift-tab");
    assert_ne!(sheet.focused(), primary);
    sheet.keys("space");
    assert_eq!(sheet.events(), [TorrentEvent::Cancel]);
}

#[gpui::test]
fn nothing_can_be_pressed_while_the_sheet_fades_out(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    let before = sheet.files();
    let behind = sheet
        .host
        .read_with(sheet.cx, |host, _| host.behind.clone());
    sheet.cx.update(|_, cx| cx.set_global(ReduceMotion(false)));
    sheet.update(|_, cx| cx.notify());
    sheet.click("cancel");
    assert_eq!(sheet.events(), [TorrentEvent::Cancel]);
    let below = sheet.bounds("node 6").top();
    for name in [
        "change", "node 4", "all", "arrow 1", "in order", "primary", "cancel",
    ] {
        sheet.click(name);
        assert_eq!(sheet.focused(), Some(behind.clone()), "{name}");
    }
    assert_eq!(sheet.events(), []);
    let now = |sheet: &TorrentSheet, _: &gpui::App| sheet.choice();
    let (files, in_order) = sheet.sheet.read_with(sheet.cx, now);
    assert_eq!((Some(files), in_order), (before, false));
    assert_eq!(sheet.bounds("node 6").top(), below);
}

// ---- messages -------------------------------------------------------------------

#[gpui::test]
fn nothing_ticked_is_nothing_to_download(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    sheet.keys("space enter");
    sheet.click("primary");
    assert_eq!(sheet.events(), []);
    assert_eq!(sheet.message(), None);
    sheet.click("node 3");
    assert_eq!(sheet.files(), Some(vec![0]));
}

#[gpui::test]
fn the_ticked_files_must_fit_on_the_disk(cx: &mut TestAppContext) {
    let mut sheet = open_with(nested(), Some(disk(7 * MB)), cx);
    let message = "Not enough space on Macintosh HD for the ticked files. Free up 8.00 MB or \
                   untick some.";
    assert_eq!(sheet.message().as_deref(), Some(message));
    assert_eq!(sheet.files(), None);
    // To the last byte.
    sheet.click("node 6");
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.files(), Some(vec![0, 1, 2]));
    sheet.click("node 6");
    assert!(sheet.message().is_some());
    // Another disk, and one of which nothing is known.
    let folder = PathBuf::from("/elsewhere");
    let there = Some(disk(100 * MB));
    sheet.update(|sheet, cx| sheet.set_folder(folder.clone(), there, cx));
    assert_eq!(sheet.message(), None);
    sheet.keys("enter");
    let wanted = TorrentEvent::Download {
        files: vec![0, 1, 2, 3],
        folder: folder.clone(),
        in_order: false,
    };
    assert_eq!(sheet.events(), [wanted]);
    sheet.update(|sheet, cx| sheet.set_folder(folder, None, cx));
    assert_eq!(sheet.message(), None);
}

#[gpui::test]
fn a_refusal_holds_until_less_is_ticked(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    // Without `four`, which is 8 of 15 MB.
    sheet.click("node 6");
    assert_eq!(sheet.files(), Some(vec![0, 1, 2]));
    // Something else has taken the space, or will.
    let full = |free| Some(Message::NoSpace(disk(free)));
    sheet.update(|sheet, cx| sheet.set_message(full(20 * MB), cx));
    assert!(sheet.message().unwrap().contains("Free up some space or"));
    assert_eq!(sheet.files(), None);
    // More does not fit either.
    sheet.click("node 6");
    assert!(sheet.message().is_some());
    assert_eq!(sheet.files(), None);
    // Nor does another choice that is larger: 14 MB.
    sheet.click("node 3");
    assert!(sheet.message().is_some());
    assert_eq!(sheet.files(), None);
    // 6 MB are less than the 7 that were refused.
    sheet.click("node 6");
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.files(), Some(vec![1, 2]));
    // Those 7 again.
    sheet.click("node 3");
    assert!(sheet.message().is_some());
    assert_eq!(sheet.files(), None);

    // Less is not enough when it is more than there is: 1 MB for 6.
    sheet.update(|sheet, cx| sheet.set_message(full(MB), cx));
    sheet.click("node 3");
    assert!(sheet.message().unwrap().contains("Free up 5.00 MB or"));
    sheet.update(|sheet, cx| sheet.set_message(None, cx));
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.files(), Some(vec![1, 2]));
}

#[gpui::test]
fn what_is_known_of_the_disk_outlives_a_message(cx: &mut TestAppContext) {
    let mut sheet = open_with(nested(), Some(disk(MB)), cx);
    let known = sheet.message();
    assert!(known.as_deref().unwrap().contains("Free up 14.0 MB or"));
    for message in [Message::AlreadyListed, Message::NoSpace(disk(0))] {
        sheet.update(|sheet, cx| sheet.set_message(Some(message), cx));
        assert_ne!(sheet.message(), known);
        sheet.update(|sheet, cx| sheet.set_message(None, cx));
        assert_eq!(sheet.message(), known);
        assert_eq!(sheet.files(), None);
    }
    // The same with what is known of another folder.
    let folder = PathBuf::from("/elsewhere");
    sheet.update(|sheet, cx| sheet.set_folder(folder, Some(disk(2 * MB)), cx));
    sheet.update(|sheet, cx| sheet.set_message(None, cx));
    assert!(sheet.message().unwrap().contains("Free up 13.0 MB or"));
}

#[gpui::test]
fn a_torrent_in_the_list_is_shown_there(cx: &mut TestAppContext) {
    let mut sheet = open_with(nested(), Some(disk(0)), cx);
    let label = |sheet: &mut Harness| {
        let label = |sheet: &TorrentSheet, _: &gpui::App| sheet.primary_label();
        sheet.sheet.read_with(sheet.cx, label)
    };
    assert_eq!(label(&mut sheet), "Download");
    sheet.click("change");
    assert_eq!(sheet.events(), [TorrentEvent::ChangeFolder]);
    sheet.update(|sheet, cx| sheet.set_message(Some(Message::AlreadyListed), cx));
    sheet.cx.run_until_parked();
    // It is where it is.
    sheet.click("change");
    assert_eq!(sheet.events(), []);
    let message = "This torrent is already in the list.";
    assert_eq!(sheet.message().as_deref(), Some(message));
    assert_eq!(label(&mut sheet), "Show it");
    // Whatever is ticked, and once.
    sheet.keys("space enter enter");
    assert_eq!(sheet.events(), [TorrentEvent::ShowIt]);
    sheet.update(|sheet, cx| sheet.set_busy(false, cx));
    sheet.click("primary");
    assert_eq!(sheet.events(), [TorrentEvent::ShowIt]);
}

// ---- layout ---------------------------------------------------------------------

#[gpui::test]
fn only_the_rows_in_sight_are_drawn(cx: &mut TestAppContext) {
    let mut sheet = open(many(20_000), cx);
    sheet.bounds("node 3");
    // To the end: the last one is over what follows the list.
    sheet.scroll_down(20_100. * TABLE_ROW_H);
    let last = sheet.row(20_001);
    assert_eq!(sheet.bounds("node 20000"), last);
    assert!(sheet.is_in_sight(last));
    let below = sheet.bounds("in order");
    assert!(sheet.is_in_sight(below));
    for never in ["node 60", "node 1000", "node 19940"] {
        assert!(sheet.cx.debug_bounds(never).is_none(), "{never}");
    }
    sheet.click("node 20000");
    let files = sheet.files().unwrap();
    assert_eq!((files.len(), files.last()), (19_999, Some(&19_998)));
    // One key leads from far down to the folder, the second row.
    assert!(!sheet.is_row_in_sight(1));
    sheet.keys("left");
    assert!(sheet.is_row_in_sight(1));
    let top = sheet.bounds("body").top();
    assert_eq!(sheet.row(1).top(), top + px(SP_8), "as little as it takes");
}

#[gpui::test]
fn the_scrollbar_goes_with_the_rows_to_the_last_one(cx: &mut TestAppContext) {
    let mut sheet = open(many(200), cx);
    let last = 201;
    // Nothing has moved so far.
    assert_eq!(sheet.cx.debug_bounds("thumb"), None);
    assert!(!sheet.is_row_in_sight(last));
    sheet.scroll_down(1.);
    let (body, thumb) = (sheet.bounds("body"), sheet.bounds("thumb"));
    let edge = body.right() - px((SCROLLBAR_LANE - SCROLLBAR_THUMB_W) / 2.);
    assert_eq!(thumb.right(), edge, "over the right edge of the body");
    assert!(thumb.top() >= body.top() && thumb.top() < body.top() + px(1.));
    assert!(thumb.bottom() < body.center().y);

    // Further than there is, with the wheel.
    sheet.scroll_down(300. * TABLE_ROW_H);
    assert_eq!(sheet.bounds("thumb").bottom(), body.bottom());
    assert!(sheet.is_row_in_sight(last));
    assert_eq!(sheet.bounds("node 200"), sheet.row(last));

    // The keys take it back to the top and down again.
    sheet.keys("up");
    assert_eq!(sheet.scrolled(), px(0.));
    assert_eq!(sheet.bounds("thumb").top(), body.top());
    sheet.press("down", last);
    assert!(sheet.is_row_in_sight(last));
    let thumb = sheet.bounds("thumb");
    assert!(thumb.bottom() > body.bottom() - px(TABLE_ROW_H) && thumb.top() > body.center().y);

    // Dragged to the end it shows the same.
    let (from, none) = (thumb.center(), Modifiers::none());
    let to = point(from.x, body.bottom() + px(50.));
    sheet.cx.simulate_mouse_down(from, MouseButton::Left, none);
    sheet.cx.simulate_mouse_move(to, MouseButton::Left, none);
    sheet.cx.simulate_mouse_up(to, MouseButton::Left, none);
    assert_eq!(sheet.bounds("thumb").bottom(), body.bottom());
    assert!(sheet.is_row_in_sight(last));
    // That was no press on a row.
    assert_eq!(sheet.files().map(|files| files.len()), Some(200));
}

#[gpui::test]
fn the_row_of_the_keyboard_is_in_sight(cx: &mut TestAppContext) {
    let mut sheet = open(many(50), cx);
    sheet.make_window_smallest();
    sheet.press("down", 51);
    assert!(sheet.is_row_in_sight(51));
    sheet.keys("tab");
    let below = sheet.bounds("in order");
    assert!(sheet.is_in_sight(below));
    sheet.keys("left shift-tab");
    sheet.press("up", 51);
    assert_eq!(sheet.scrolled(), px(0.));
}

#[gpui::test]
fn rows_stay_under_the_pointer_when_a_message_comes_and_goes(cx: &mut TestAppContext) {
    let mut sheet = open_with(many(50), Some(disk(49 * MB)), cx);
    sheet.make_window_smallest();
    // At the top the message is in sight, and the rows make room for it.
    let below = sheet.bounds("node 1").top();
    sheet.click("node 1");
    assert_eq!(sheet.message(), None);
    let room = below - sheet.bounds("node 1").top();
    assert!(room > px(0.));
    sheet.click("node 1");
    assert_eq!(sheet.bounds("node 1").top(), below);

    // Further down it is not, and the rows stay where they are.
    sheet.scroll_down(500.);
    let row = sheet.row(21);
    assert_eq!(sheet.bounds("node 20"), row);
    assert!(sheet.is_in_sight(row));
    sheet.click("node 20");
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.row(21), row);
    assert_eq!(sheet.scrolled(), px(500.) - room);
    sheet.click("node 20");
    assert!(sheet.message().is_some());
    assert_eq!(sheet.row(21), row);
    assert_eq!(sheet.scrolled(), px(500.));

    // Nor do they under a press on one that is only partly in sight.
    let edge = sheet.bounds("body").bottom();
    let line = (0..).find(|line| sheet.row(*line).bottom() > edge).unwrap();
    let row = sheet.row(line);
    let at = point(row.center().x, row.top() + px(1.));
    for _ in 0..2 {
        sheet.cx.simulate_click(at, Modifiers::default());
        assert_eq!(sheet.row(line), row);
    }

    // An answer to Download is to be read.
    let full = Message::NoSpace(disk(0));
    sheet.update(|sheet, cx| sheet.set_message(Some(full), cx));
    let message = sheet.bounds("message");
    assert!(sheet.is_in_sight(message));
}

#[gpui::test]
fn what_is_wrong_with_another_folder_is_to_be_read(cx: &mut TestAppContext) {
    let mut sheet = open(many(50), cx);
    sheet.make_window_smallest();
    sheet.scroll_down(500.);
    // The folder is the same one, and its disk has filled up meanwhile.
    let mut set = |folder: &str, free: u64| {
        let folder = PathBuf::from(folder);
        sheet.update(|sheet, cx| sheet.set_folder(folder, Some(disk(free)), cx));
        let message = sheet.message().map(|_| sheet.bounds("message"));
        message.map(|message| sheet.is_in_sight(message))
    };
    assert_eq!(set("/downloads", 0), Some(false));
    assert_eq!(set("/full", MB), Some(true));
    // With enough space there, the rows stay where they are.
    sheet.scroll_down(500.);
    let row = sheet.row(21);
    let there = Some(disk(100 * MB));
    sheet.update(|sheet, cx| sheet.set_folder("/elsewhere".into(), there, cx));
    assert_eq!(sheet.message(), None);
    assert_eq!(sheet.row(21), row);
}

#[gpui::test]
fn what_was_said_before_another_folder_leaves_the_rows_where_they_are(cx: &mut TestAppContext) {
    let mut sheet = open(many(50), cx);
    sheet.make_window_smallest();
    let mut set = |folder: &str, free: u64| {
        // Far from the message, if there is one, and the same way each time.
        sheet.scroll_down(-5000.);
        sheet.scroll_down(500.);
        let row = sheet.row(21);
        let folder = PathBuf::from(folder);
        sheet.update(|sheet, cx| sheet.set_folder(folder, Some(disk(free)), cx));
        (sheet.message(), sheet.row(21) == row)
    };
    let (full, stays) = set("/full", 10 * MB);
    assert!(full.is_some() && !stays);
    // The same disk: there is nothing new to read.
    assert_eq!(set("/full/elsewhere", 10 * MB), (full.clone(), true));
    // Another disk, which has even less room.
    let (fuller, stays) = set("/fuller", 5 * MB);
    assert!(fuller.is_some() && fuller != full && !stays);

    // That it is in the list has nothing to do with the folder.
    sheet.update(|sheet, cx| sheet.set_message(Some(Message::AlreadyListed), cx));
    sheet.scroll_down(500.);
    let row = sheet.row(21);
    sheet.update(|sheet, cx| sheet.set_folder("/another".into(), None, cx));
    assert!(sheet.message().is_some());
    assert_eq!(sheet.row(21), row);
}

#[gpui::test]
fn all_of_a_folder_that_was_shortened_is_in_its_tooltip(cx: &mut TestAppContext) {
    let mut sheet = open(nested(), cx);
    let folder = "/downloads/conference-recordings/2026/a-b-c";
    sheet.update(|sheet, cx| sheet.set_folder(folder.into(), None, cx));
    let at = sheet.bounds("folder").center();
    sheet.cx.simulate_mouse_move(at, None, Modifiers::default());
    sheet.cx.executor().advance_clock(Duration::from_secs(1));
    sheet.cx.run_until_parked();
    sheet.bounds(format!("tip {folder}").leak());
    // As a path is drawn, not as a control.
    sheet.bounds(format!("tip in {:?}", features_data()).leak());
}

#[gpui::test]
fn a_message_does_not_push_the_row_of_the_keyboard_out_of_sight(cx: &mut TestAppContext) {
    for smallest in [false, true] {
        let mut sheet = open_with(many(50), Some(disk(49 * MB)), cx);
        if smallest {
            sheet.make_window_smallest();
        }
        // Without the first file there is no message.
        sheet.keys("down down space");
        let (body, top) = (sheet.bounds("body"), sheet.row(0).top());
        let room = body.bottom() - px(SP_8) - top;
        let last = (room / px(TABLE_ROW_H)) as usize - 1;
        // Without the last one in sight there is none either.
        sheet.press("down", last - 2);
        sheet.keys("space");
        sheet.press("up", last - 2);
        sheet.keys("space");
        sheet.press("down", last - 2);
        assert_eq!((sheet.message(), sheet.scrolled()), (None, px(0.)));
        assert!(sheet.is_row_in_sight(last));

        sheet.keys("space");
        assert!(sheet.message().is_some());
        let bottom = sheet.bounds("body").bottom();
        assert_eq!(sheet.row(last).bottom(), bottom - px(SP_8));
        // Nor does it when it goes.
        sheet.keys("space");
        assert_eq!(sheet.message(), None);
        assert!(sheet.is_row_in_sight(last));

        // A click brings the message in the same way.
        let sight = sheet.row(last).center();
        sheet.cx.simulate_click(sight, Modifiers::default());
        assert!(sheet.message().is_some());
        assert!(sheet.is_row_in_sight(last));
    }
}

#[gpui::test]
fn space_after_a_refusal_leads_back_to_its_row(cx: &mut TestAppContext) {
    // Too little for the rest as well, and enough for it.
    for (free, stays) in [(20 * MB, true), (60 * MB, false)] {
        let mut sheet = open(many(50), cx);
        sheet.press("down", 40);
        sheet.keys("enter");
        let full = Message::NoSpace(disk(free));
        sheet.update(|sheet, cx| sheet.set_message(Some(full), cx));
        assert_eq!(sheet.scrolled(), px(0.), "the message is to be read");
        assert!(!sheet.is_row_in_sight(40));
        sheet.keys("space");
        assert_eq!(sheet.message().is_some(), stays);
        assert!(sheet.is_row_in_sight(40));
    }
}

#[gpui::test]
fn a_name_that_was_cut_is_part_of_its_row(cx: &mut TestAppContext) {
    let long = "a name that goes on and on ".repeat(8) + "to its end.mkv";
    let mut sheet = open(torrent(&[(&long, MB), ("short.mkv", MB)]), cx);
    // Its tooltip lies over it and takes no press.
    sheet.click("node 1");
    assert_eq!(sheet.files(), Some(vec![1]));
    let (row, below) = (sheet.bounds("node 1"), sheet.bounds("node 2"));
    assert_eq!(row.size, below.size);
}

#[gpui::test]
fn the_smallest_window_keeps_the_header_and_the_buttons(cx: &mut TestAppContext) {
    let mut sheet = open(many(50), cx);
    sheet.make_window_smallest();
    let whole = sheet.bounds("sheet");
    let (_, window) = WINDOW_MIN;
    assert_eq!(whole.size.height, px(window - SHEET_WINDOW_MARGIN));
    let (header, body, footer) = (
        sheet.bounds("header"),
        sheet.bounds("body"),
        sheet.bounds("footer"),
    );
    assert!(header.top() >= whole.top() && footer.bottom() <= whole.bottom());
    assert_eq!(header.bottom(), body.top());
    assert_eq!(body.bottom(), footer.top());
    assert_eq!(sheet.bounds("node 1").size.height, px(TABLE_ROW_H));
    // The body scrolls, and nothing else moves.
    sheet.scroll_down(50.);
    assert_eq!(sheet.scrolled(), px(50.));
    assert_eq!(sheet.bounds("header"), header);
    assert_eq!(sheet.bounds("footer"), footer);
}

// ---- the boxes of its states ----------------------------------------------------

/// Where everything stands in the states of the sheet: name, left, top, width
/// and height. A change of the sheet that moves something changes this file.
const BOXES: &str = include_str!("boxes.txt");

/// The parts that every state has, but for the message.
const FRAME: [&str; 11] = [
    "sheet", "header", "body", "message", "files", "list", "in order", "footer", "change",
    "cancel", "primary",
];

#[gpui::test]
fn every_state_has_its_boxes(cx: &mut TestAppContext) {
    let mut now = Vec::new();
    let mut look = |state: &str, sheet: &mut Harness, rows: &[&'static str]| {
        now.push(format!("== {state}"));
        for name in FRAME.iter().chain(rows) {
            if let Some(at) = sheet.cx.debug_bounds(name) {
                let sides = [at.left(), at.top(), at.size.width, at.size.height];
                let [left, top, width, height] = sides.map(f32::from);
                now.push(format!("{name}: {left} {top} {width} {height}"));
            }
        }
    };
    let rows = [
        "all",
        "check all",
        "node 1",
        "arrow 1",
        "check 1",
        "name 1",
        "size 1",
        "node 6",
        "check 6",
        "name 6",
        "size 6",
    ];
    let mut sheet = open(nested(), cx);
    look("some files", &mut sheet, &rows);
    sheet.keys("space");
    look("nothing ticked", &mut sheet, &rows);
    let mut sheet = open_with(nested(), Some(disk(7 * MB)), cx);
    look("not enough space", &mut sheet, &rows);
    let mut sheet = open(nested(), cx);
    sheet.update(|sheet, cx| sheet.set_message(Some(Message::AlreadyListed), cx));
    look("in the list already", &mut sheet, &rows);
    sheet.update(|sheet, cx| sheet.set_busy(true, cx));
    look("busy", &mut sheet, &[]);

    let mut sheet = open(torrent(&[("deep/down/movie.mkv", MB)]), cx);
    look(
        "one file",
        &mut sheet,
        &["node 0", "check 0", "name 0", "size 0"],
    );
    let deep = "folder/".repeat(30) + "file.txt";
    let mut sheet = open(torrent(&[(&deep, MB), ("b", MB)]), cx);
    let rows = ["node 5", "arrow 5", "check 5", "name 5", "size 5"];
    look("many folders deep", &mut sheet, &rows);
    let mut sheet = open(many(50), cx);
    sheet.make_window_smallest();
    look(
        "smallest window",
        &mut sheet,
        &["node 1", "check 1", "name 1", "size 1"],
    );
    sheet.scroll_down(5000.);
    look(
        "at its end",
        &mut sheet,
        &["node 50", "check 50", "name 50", "size 50"],
    );
    let mut long = nested();
    long.name = "a name that goes on and on ".repeat(8);
    let mut sheet = open(long, cx);
    look("long title", &mut sheet, &["node 1"]);
    let mut sheet = open(torrent(&[]), cx);
    look("no file", &mut sheet, &[]);

    for (now, then) in now.iter().zip(BOXES.lines()) {
        assert_eq!(now, then);
    }
    assert_eq!(now.len(), BOXES.lines().count(), "{}", now.join("\n"));
}
