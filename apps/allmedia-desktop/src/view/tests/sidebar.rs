//! The sidebar: the filters, the categories of the settings and the torrents,
//! in windows of every size.

use std::net::Ipv4Addr;

use allmedia_core::{
    Change, Settings, TorrentFile,
    settings::{Category, moved, standard},
};

use super::{super::model::NavItem, torrents::Torrent, *};
use crate::theme::{
    GROUP_LABEL_H, METER_H, NAV_ITEM_H, SIDEBAR_W, SP_8, SP_16, TEXT_SM, WINDOW_DEFAULT, WINDOW_MIN,
};

const VIDEO: NavItem = NavItem::Category(0);
const ARCHIVES: NavItem = NavItem::Category(3);

/// What the window calls the items below the filters, with the categories of a
/// new install.
const BELOW: [&str; 8] = [
    "category Video",
    "category Audio",
    "category Images",
    "category Archives",
    "category Documents",
    "category Programs",
    "category Other",
    "Torrents",
];

impl Screen<'_> {
    fn resize_to(&mut self, (width, height): (f32, f32)) {
        self.cx.simulate_resize(size(px(width), px(height)));
        self.draw_again();
    }

    /// Where it is in the window as it is now.
    fn now_at(&mut self, name: &'static str) -> Bounds<Pixels> {
        self.draw_again();
        self.place(name)
    }

    fn is_in_sight(&mut self, name: &'static str) -> bool {
        let (item, nav) = (self.now_at(name), self.now_at("the nav"));
        item.top() >= nav.top() && item.bottom() <= nav.bottom()
    }

    fn choose_item(&mut self, item: NavItem) {
        self.view
            .update(self.cx, |view, cx| view.set_filter(item, cx));
        self.cx.run_until_parked();
    }

    fn filter(&mut self) -> NavItem {
        self.read(|view| view.filter)
    }

    /// The names under "Categories", from the top.
    fn categories(&mut self) -> Vec<String> {
        self.read(|view| {
            let items = view.list.nav().into_iter().skip(Filter::EVERY.len());
            items
                .map(|item| view.list.nav_label(item).to_owned())
                .collect()
        })
    }

    /// Changes the settings as the settings window does, and waits until the
    /// core has told of it.
    fn set_categories(&mut self, categories: Vec<Category>) {
        let core = self.read_core();
        wait(core.change_setting(Change::Categories(categories.clone()))).unwrap();
        self.until("the new categories", |view| {
            view.settings.categories == categories
        });
    }

    fn nav_wheel(&mut self, down: f32) {
        let position = self.place("the nav").center();
        self.cx.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(-down))),
            ..Default::default()
        });
        self.cx.run_until_parked();
    }

    /// The keyboard goes from the link field to the sidebar.
    fn tab_to_nav(&mut self) {
        let view = self.view.clone();
        for _ in 0..6 {
            self.keys("tab");
            let is_there = self
                .cx
                .update(|window, cx| view.read(cx).nav_focus.is_focused(window));
            if is_there {
                return;
            }
        }
        panic!("Tab does not come to the sidebar");
    }
}

/// The window over a core that sorts, whose torrents stay on this machine.
fn open_sorting<'a>(name: &str, cx: &'a mut TestAppContext) -> Screen<'a> {
    let ground = Ground::new(name);
    let config = sorting(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.until("the empty list", |view| {
        view.list.area(Filter::All) == Area::NoDownloads
    });
    screen
}

fn sorting(ground: &Ground) -> CoreConfig {
    let mut config = CoreConfig::new(&ground.folders.0.downloads);
    config.database = Some(ground.folders.0.data.join("amd.sqlite3"));
    config.torrents.ip = Ipv4Addr::LOCALHOST.into();
    config.torrents.port = Some(0);
    config.torrents.dht = Some(false);
    config
}

/// With categories of this many names more than a new install has.
fn with_more(names: &[&str]) -> Vec<Category> {
    let more = names.iter().map(|name| Category {
        name: (*name).to_owned(),
        ..Category::default()
    });
    standard().into_iter().chain(more).collect()
}

// ---- what is in them ------------------------------------------------------------

#[gpui::test]
fn each_download_is_under_its_kind_and_under_all(cx: &mut TestAppContext) {
    let mut screen = open_sorting("nav-kinds", cx);
    let video = screen.download("/a.mp4", 1000, JobState::Completed);
    let archive = screen.download("/b.zip", 1000, JobState::Completed);
    let unknown = screen.download("/c.xyz", 1000, JobState::Completed);
    let core = screen.read_core();
    // With a video in it, for all that it is called.
    let file = TorrentFile::Bytes(Torrent::three("film.mp4").bytes().into());
    let torrent = wait(core.add(AddRequest::torrent(file))).unwrap();
    screen.until("the torrent", |view| {
        let row = view.list.get(torrent);
        row.is_some_and(|row| row.torrent().is_some())
    });

    let kinds = [
        (VIDEO, "category Video: 1", video),
        (ARCHIVES, "category Archives: 1", archive),
        (NavItem::Other, "category Other: 1", unknown),
        (NavItem::Torrents, "Torrents: 1", torrent),
    ];
    screen.place("All: 4");
    for (item, counted, id) in kinds {
        screen.place(counted);
        screen.choose_item(item);
        assert_eq!(screen.read(MainView::order), [id], "{counted}");
        // The status bar counts what is shown.
        assert_eq!(screen.read(|view| view.visible.len()), 1);
    }
    // What holds nothing has no count, and says so in one line.
    assert!(!screen.has_drawn("category Audio: 0"));
    screen.choose_item(NavItem::Category(1));
    let empty = Area::EmptyFilter("Nothing here yet.");
    assert_eq!(screen.read(|view| view.list.area(view.filter)), empty);

    let mut left = 4;
    for (item, counted, id) in kinds {
        wait(core.remove(id, false)).unwrap();
        screen.until("the row to go", |view| view.list.get(id).is_none());
        left -= 1;
        let counts = screen.read(|view| view.list.counts());
        assert_eq!((counts.of(item), counts.all), (0, left), "{counted}");
    }
}

/// Pause all is about all, whatever the list shows.
#[gpui::test]
fn pause_all_does_not_go_by_what_is_shown(cx: &mut TestAppContext) {
    let mut screen = open_sorting("nav-pause", cx);
    let ids =
        ["/a.mp4", "/b.zip"].map(|path| screen.download(path, 4 << 20, JobState::Downloading));
    screen.choose_item(ARCHIVES);
    assert_eq!(screen.read(MainView::order), [ids[1]]);
    screen.keys("secondary-shift-p");
    screen.until("both to be paused", |view| {
        let paused = |id| view.list.get(id).unwrap().job.state == JobState::Paused;
        ids.into_iter().all(paused)
    });
}

// ---- the settings -----------------------------------------------------------------

#[gpui::test]
fn the_categories_follow_the_settings_at_once(cx: &mut TestAppContext) {
    let mut screen = open_sorting("nav-settings", cx);
    let video = screen.download("/a.mp4", 1000, JobState::Completed);
    let standing = [
        "Video",
        "Audio",
        "Images",
        "Archives",
        "Documents",
        "Programs",
        "Other",
        "Torrents",
    ];
    assert_eq!(screen.categories(), standing);
    screen.choose_item(VIDEO);

    // Another place.
    let mut categories = moved(&standard(), 0, 5);
    screen.set_categories(categories.clone());
    assert_eq!(screen.filter(), NavItem::Category(5));
    assert_eq!(screen.read(MainView::order), [video]);
    let (video_at, other_at) = (
        screen.now_at("category Video"),
        screen.now_at("category Other"),
    );
    assert_eq!(video_at.bottom(), other_at.top());

    // Another name. The download is there from the start, and when the core has
    // told of it.
    categories[5].name = "Films".to_owned();
    screen.set_categories(categories.clone());
    assert_eq!(screen.filter(), NavItem::Category(5));
    assert_eq!(screen.read(MainView::order), [video]);
    screen.a_while();
    assert_eq!(screen.read(MainView::order), [video]);
    screen.place("category Films: 1");

    // Gone. What was in it is under Other.
    categories.pop();
    screen.set_categories(categories);
    assert_eq!(screen.filter(), Filter::All.into());
    screen.until("the core to sort again", |view| {
        let row = view.list.get(video).unwrap();
        row.job.details.category.is_none()
    });
    assert_eq!(screen.read(|view| view.list.order(NavItem::Other)), [video]);

    // None left, and then all of them back.
    screen.choose_item(NavItem::Torrents);
    screen.set_categories(Vec::new());
    assert_eq!(screen.categories(), ["Other", "Torrents"]);
    assert_eq!(screen.filter(), NavItem::Torrents);
    screen.set_categories(Settings::default().categories.clone());
    assert_eq!(screen.categories(), standing);
    assert_eq!(screen.filter(), NavItem::Torrents);
}

#[gpui::test]
fn the_window_starts_with_all_of_them(cx: &mut TestAppContext) {
    let mut screen = open_sorting("nav-restart", cx);
    let video = screen.download("/a.mp4", 1000, JobState::Completed);
    screen.choose_item(VIDEO);
    let ground = screen.quit();
    let config = sorting(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.until("the list", |view| view.list.get(video).is_some());
    assert_eq!(screen.filter(), Filter::All.into());
    assert_eq!(screen.read(|view| view.list.order(VIDEO)), [video]);
}

// ---- how it looks -----------------------------------------------------------------

/// Section 5.1 of the design, in both themes and in the smallest window and the
/// one of a first start.
#[gpui::test]
fn the_groups_stand_as_they_are_designed(cx: &mut TestAppContext) {
    let mut screen = open_sorting("nav-look", cx);
    for at in 0..120 {
        screen.show(&format!("{at}.bin"), JobState::Completed);
    }
    for window in [WINDOW_MIN, WINDOW_DEFAULT] {
        screen.resize_to(window);
        for look in [ThemeChoice::Dark, ThemeChoice::Light] {
            screen.set_look(look);
            screen.choose_item(Filter::All.into());
            let nav = screen.now_at("the nav");
            // The line at the sidebar's edge is beside it.
            assert_eq!((nav.left(), nav.right()), (px(0.), px(SIDEBAR_W - 1.)));
            assert_eq!(nav.bottom(), px(window.1 - METER_H));
            let top = nav.top() + px(GROUP_LABEL_H);
            let item = |screen: &mut Screen, name, above: Pixels| {
                let item = screen.place(name);
                assert_eq!(item.top(), above, "{name}");
                assert_eq!(item.size.height, px(NAV_ITEM_H), "{name}");
                assert_eq!(item.left(), px(SP_8), "{name}");
                assert_eq!(item.right(), nav.right() - px(SP_8), "{name}");
                item.bottom()
            };
            let filters = Filter::EVERY.map(Filter::label);
            let end = filters
                .into_iter()
                .fold(top, |at, name| item(&mut screen, name, at));
            let below = end + px(SP_16 + GROUP_LABEL_H);
            let end = BELOW
                .into_iter()
                .fold(below, |at, name| item(&mut screen, name, at));
            // All of it fits only into the larger one.
            assert_eq!(end <= nav.bottom(), window == WINDOW_DEFAULT);
            // The count ends where the padding of its item begins.
            let (count, other) = (
                screen.place("category Other: 120"),
                screen.place("category Other"),
            );
            assert_eq!(count.right(), other.right() - px(SP_8));
            assert_eq!(count.size.height, px(TEXT_SM.line));
        }
    }
}

#[gpui::test]
fn a_long_name_is_cut_and_told_in_a_tooltip(cx: &mut TestAppContext) {
    const LONG: [&str; 2] = [
        "Recordings of every concert that I have been to",
        "Recordings of every concert that I have missed",
    ];
    let mut screen = open_sorting("nav-long", cx);
    screen.set_categories(with_more(&LONG));
    let [other, chosen] = LONG.map(|name| &*format!("category {name}").leak());
    screen.click(chosen);
    assert_eq!(screen.filter(), NavItem::Category(7));
    for (item, name) in [other, chosen].into_iter().zip(LONG) {
        let place = screen.now_at(item);
        assert_eq!(place.size.height, px(NAV_ITEM_H));
        assert_eq!(place.right(), screen.place("the nav").right() - px(SP_8));
        let tip: &'static str = format!("tip {name}").leak();
        assert!(!screen.has_drawn(tip));
        screen.point_at(item);
        screen.cx.executor().advance_clock(Duration::from_secs(1));
        screen.cx.run_until_parked();
        assert!(screen.has_drawn(tip), "{name}");
    }
    // A name that fits has none.
    screen.point_at("category Video");
    screen.cx.executor().advance_clock(Duration::from_secs(1));
    screen.cx.run_until_parked();
    assert!(!screen.has_drawn("tip Video"));
}

// ---- scrolling, and the keyboard ----------------------------------------------------

#[gpui::test]
fn in_the_smallest_window_the_items_scroll_and_the_meter_stays(cx: &mut TestAppContext) {
    let mut screen = open_sorting("nav-scroll", cx);
    // At the size of a first start there is nothing to scroll.
    let all = screen.now_at("All");
    screen.nav_wheel(100.);
    assert_eq!(screen.now_at("All"), all);
    assert!(!screen.has_drawn("thumb"));

    screen.resize_to(WINDOW_MIN);
    let meter = screen.now_at("meter reading");
    assert!(screen.is_in_sight("All") && !screen.is_in_sight("Torrents"));
    screen.nav_wheel(1000.);
    assert!(screen.is_in_sight("Torrents") && !screen.is_in_sight("All"));
    let (last, nav) = (screen.now_at("Torrents"), screen.now_at("the nav"));
    assert_eq!(last.bottom(), nav.bottom() - px(SP_8));
    assert_eq!(screen.now_at("meter reading"), meter);
    // The bar of the app, at the nav's edge and at its end.
    let thumb = screen.now_at("thumb");
    assert!(nav.contains(&thumb.origin));
    assert_eq!(thumb.bottom(), nav.bottom());

    // A press chooses what is under it, and moves nothing.
    screen.click("category Programs");
    assert_eq!(screen.filter(), NavItem::Category(5));
    assert_eq!(screen.now_at("Torrents"), last);
    assert!(screen.field_has_focus());

    // A filter that is chosen from elsewhere comes into view.
    screen.keys("secondary-1");
    assert_eq!(screen.filter(), Filter::All.into());
    assert_eq!(screen.now_at("All").top(), nav.top() + px(GROUP_LABEL_H));
    assert_eq!(screen.now_at("meter reading"), meter);
}

#[gpui::test]
fn the_arrows_go_through_all_groups_and_keep_the_ring_in_sight(cx: &mut TestAppContext) {
    let mut screen = open_sorting("nav-keys", cx);
    screen.resize_to(WINDOW_MIN);
    screen.show("a.bin", JobState::Completed);
    screen.tab_to_nav();
    let names: Vec<_> = Filter::EVERY
        .map(Filter::label)
        .into_iter()
        .chain(BELOW)
        .collect();
    let has_ring = |screen: &mut Screen, name: &str| {
        let ring: &'static str = format!("ring {name}").leak();
        let item: &'static str = name.to_owned().leak();
        assert_eq!(screen.now_at(ring), screen.now_at(item));
        assert!(screen.is_in_sight(item), "{name}");
    };
    has_ring(&mut screen, "All");
    for name in &names[1..] {
        screen.keys("down");
        has_ring(&mut screen, name);
    }
    // The end is the end.
    screen.keys("down");
    has_ring(&mut screen, "Torrents");
    // Nothing is chosen by that.
    assert_eq!(screen.filter(), Filter::All.into());
    screen.keys("up enter");
    assert_eq!(screen.filter(), NavItem::Other);
    for name in names.iter().rev().skip(2) {
        screen.keys("up");
        has_ring(&mut screen, name);
    }
    // The name of the group comes with its first item.
    let nav = screen.now_at("the nav");
    assert_eq!(screen.now_at("All").top(), nav.top() + px(GROUP_LABEL_H));

    // It was one stop. Back in it, the keyboard is on what is chosen, wherever
    // the items were scrolled to.
    screen.keys("tab");
    assert!(screen.list_has_focus());
    assert!(!screen.is_in_sight("category Other"));
    screen.keys("shift-tab");
    has_ring(&mut screen, "category Other");
}
