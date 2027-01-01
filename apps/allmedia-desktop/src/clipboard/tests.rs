//! No test here looks at the clipboard of whoever runs it. What is copied is
//! in a stand-in, in the clipboard of gpui's test platform, or on a pasteboard
//! that only the test knows. The clock is moved by hand.

use std::{
    cell::{Cell, RefCell},
    env, fs,
    process::Command,
    thread,
    time::Instant,
};

use allmedia_core::{AddRequest, settings::Change};
use gpui::{ClipboardItem, Entity, Image, ImageFormat, TestAppContext};

use super::{system::others::through_gpui, *};
use crate::{
    quit::wait_for,
    start_core,
    testing::{Folders, PATIENCE},
};

/// A clipboard that counts who looks at it.
#[derive(Default)]
struct StandIn {
    holds: RefCell<Option<String>>,
    /// `None` on a system without a counter.
    copies: Cell<Option<isize>>,
    asked: Cell<usize>,
    reads: Cell<usize>,
}

impl StandIn {
    fn copy(&self, text: &str) {
        self.holds.replace(Some(text.to_owned()));
        self.copies.update(|copies| copies.map(|copies| copies + 1));
    }

    /// How often it was asked for its counter, and how often it was read.
    fn looks(&self) -> (usize, usize) {
        (self.asked.get(), self.reads.get())
    }
}

impl Source for Rc<StandIn> {
    fn copies(&self) -> Option<isize> {
        self.asked.update(|asked| asked + 1);
        self.copies.get()
    }

    fn read(&self, _: &App) -> Found {
        self.reads.update(|reads| reads + 1);
        match &*self.holds.borrow() {
            Some(text) if text.len() > links::MOST_TEXT => Found::TooLong,
            Some(text) => Found::Text(text.clone()),
            None => Found::NoText,
        }
    }
}

/// Puts gpui's own clipboard for tests in the place of the system's, for the
/// tests of the window. The number is that of the times it was read.
pub(crate) fn watch_the_one_of_tests(cx: &mut App) -> Rc<Cell<usize>> {
    struct OfTests(Rc<Cell<usize>>);
    impl Source for OfTests {
        fn copies(&self) -> Option<isize> {
            None
        }

        fn read(&self, cx: &App) -> Found {
            self.0.update(|reads| reads + 1);
            through_gpui(cx)
        }
    }
    let reads = Rc::<Cell<usize>>::default();
    cx.set_global(Clipboard(Rc::new(OfTests(reads.clone()))));
    reads
}

/// One who watches, over a core of its own. There is no window, so nothing of
/// the app is on the screen.
struct Desk<'a> {
    watcher: Entity<Watcher>,
    clipboard: Rc<StandIn>,
    settings: Settings,
    core: CoreHandle,
    cx: &'a mut TestAppContext,
    folders: Folders,
}

impl<'a> Desk<'a> {
    fn new(name: &str, has_counter: bool, cx: &'a mut TestAppContext) -> Self {
        // A test may have one with a counter and one without.
        let folders = Folders::new(&format!("{name}-{has_counter}"));
        let core = start_core(&folders.0.paths()).unwrap();
        // It answers from threads of its own.
        cx.executor().allow_parking();
        let clipboard = Rc::<StandIn>::default();
        clipboard.copies.set(has_counter.then_some(7));
        let watcher = cx.update(|cx| {
            cx.set_global(Clipboard(Rc::new(clipboard.clone())));
            cx.new(|_| Watcher::new(core.clone()))
        });
        Self {
            watcher,
            clipboard,
            settings: Settings::default(),
            core,
            cx,
            folders,
        }
    }

    fn set(&mut self, on: bool) {
        self.settings.apply(Change::WatchClipboard(on)).unwrap();
        let settings = &self.settings;
        self.watcher
            .update(self.cx, |watcher, cx| watcher.follow(settings, cx));
        self.cx.run_until_parked();
    }

    /// Until everybody who waits for the clock has had a turn, and the core
    /// has answered.
    fn wait(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        let end = Instant::now() + PATIENCE;
        loop {
            self.cx.run_until_parked();
            let is_asking = |watcher: &Watcher, _: &App| {
                watcher.on.as_ref().is_some_and(|on| on.asking.is_some())
            };
            if !self.watcher.read_with(self.cx, is_asking) {
                return;
            }
            assert!(Instant::now() < end, "the core doesn't answer");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn offered(&self) -> Option<Offered> {
        self.watcher
            .read_with(self.cx, |watcher, _| watcher.offered())
    }

    /// What is offered a moment after this was copied.
    fn copy(&mut self, text: &str) -> Option<Offered> {
        self.clipboard.copy(text);
        self.wait(EVERY_HIDDEN);
        self.offered()
    }

    /// The banner with the offer is on the screen.
    fn see(&mut self) {
        self.update(|watcher, _| watcher.banner_shown());
    }

    fn update<T>(&mut self, what: impl FnOnce(&mut Watcher, &mut Context<Watcher>) -> T) -> T {
        let result = self.watcher.update(self.cx, what);
        self.cx.run_until_parked();
        result
    }
}

fn link(place: &str) -> Option<Offered> {
    Some(Offered {
        count: 1,
        first: Shown::Link(place.to_owned()),
    })
}

fn magnet(name: Option<&str>) -> Option<Offered> {
    Some(Offered {
        count: 1,
        first: Shown::Magnet(name.map(str::to_owned)),
    })
}

const HASH: &str = "c12fe1c06bba254a9dc9f519b335aa7c1367a88a";

// ---- off and on --------------------------------------------------------------

#[gpui::test]
fn nothing_looks_at_the_clipboard_while_it_is_off(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-off", true, cx);
    desk.set(false);
    let hour = Duration::from_secs(3600);
    assert_eq!(desk.copy("https://a.example/a.zip"), None);
    desk.wait(hour);
    // Whatever else happens in the app.
    desk.update(Watcher::look);
    desk.update(|watcher, cx| watcher.copied_here("https://a.example/b.zip", cx));
    desk.update(|watcher, cx| watcher.pasted_here("https://a.example/c.zip", cx));
    desk.update(|watcher, cx| watcher.added("https://a.example/d.zip", cx));
    assert_eq!(desk.clipboard.looks(), (0, 0));

    desk.set(true);
    assert!(desk.copy("https://a.example/e.zip").is_some());
    desk.set(false);
    // The offer goes with the setting.
    assert_eq!(desk.offered(), None);
    let looks = desk.clipboard.looks();
    assert_eq!(desk.copy("https://a.example/f.zip"), None);
    desk.wait(hour);
    assert_eq!(desk.clipboard.looks(), looks);
}

#[gpui::test]
fn without_a_clipboard_to_watch_the_setting_does_nothing(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-none", true, cx);
    desk.cx.update(|cx| cx.remove_global::<Clipboard>());
    desk.set(true);
    assert_eq!(desk.copy("https://a.example/a.zip"), None);
    assert_eq!(desk.clipboard.looks(), (0, 0));
}

#[gpui::test]
fn what_was_copied_before_it_was_on_is_not_offered(cx: &mut TestAppContext) {
    for has_counter in [true, false] {
        let mut desk = Desk::new("clip-before", has_counter, cx);
        desk.clipboard.copy("https://a.example/before.zip");
        desk.set(true);
        desk.wait(20 * EVERY_HIDDEN);
        assert_eq!(desk.offered(), None);
        // Nor is it when the setting is off for a while.
        desk.set(false);
        desk.clipboard.copy("https://a.example/meanwhile.zip");
        desk.set(true);
        desk.wait(20 * EVERY_HIDDEN);
        assert_eq!(desk.offered(), None);
        if has_counter {
            // Nobody has so much as read it.
            assert_eq!(desk.clipboard.reads.get(), 0);
        }
        let after = desk.copy("https://a.example/after.zip");
        assert_eq!(after, link("a.example/after.zip"));
    }
}

#[gpui::test]
fn with_a_counter_it_is_read_once_for_each_copy(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-once", true, cx);
    desk.set(true);
    for (copy, text) in ["https://a.example/a.zip", "word", ""].iter().enumerate() {
        desk.copy(text);
        for _ in 0..10 {
            desk.wait(EVERY_HIDDEN);
        }
        assert_eq!(desk.clipboard.reads.get(), copy + 1);
    }
}

struct Page;

impl gpui::Render for Page {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
        gpui::Empty
    }
}

#[gpui::test]
fn it_looks_every_second_and_less_often_without_a_window(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-pace", true, cx);
    desk.set(true);
    let looks_in = |desk: &mut Desk, seconds: u64| {
        let before = desk.clipboard.asked.get();
        for _ in 0..seconds {
            desk.wait(Duration::from_secs(1));
        }
        desk.clipboard.asked.get() - before
    };
    assert_eq!(looks_in(&mut desk, 10), 2);
    let window = desk.cx.add_window(|_, _| Page);
    // The pause that has begun goes on to its end.
    looks_in(&mut desk, 5);
    assert_eq!(looks_in(&mut desk, 10), 10);
    window
        .update(desk.cx, |_, window, _| window.remove_window())
        .unwrap();
    looks_in(&mut desk, 1);
    assert_eq!(looks_in(&mut desk, 10), 2);
}

// ---- what counts -------------------------------------------------------------

#[gpui::test]
fn only_what_can_be_downloaded_is_offered(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-counts", true, cx);
    desk.set(true);
    let named = format!("magnet:?xt=urn:btih:{HASH}&dn=Some+Linux+26.04&tr=http%3A%2F%2Ft.example");
    let nameless = "MAGNET:?xt=urn:btih:b12fe1c06bba254a9dc9f519b335aa7c1367a88a";
    for (text, wanted) in [
        (
            "https://a.example/one/two/file.zip",
            link("a.example/…/file.zip"),
        ),
        (
            "  https://a.example/spaced.zip\n",
            link("a.example/spaced.zip"),
        ),
        (
            "https://www.a.example/x/SONG.MP3",
            link("a.example/…/SONG.MP3"),
        ),
        (
            "https://vm.tiktok.com/ZMabc123/",
            link("vm.tiktok.com/ZMabc123"),
        ),
        (
            "https://x.com/sample_user/status/1700000000000000001",
            link("x.com/…/1700000000000000001"),
        ),
        // What makes it this video is in its query.
        (
            "https://www.youtube.com/watch?v=jNQXAC9IVRw",
            link("youtube.com/watch"),
        ),
        (&named, magnet(Some("Some Linux 26.04"))),
        (nameless, magnet(None)),
    ] {
        assert_eq!(desk.copy(text), wanted, "{text}");
    }
    let too_many: Vec<String> = (0..=200)
        .map(|at| format!("https://a.example/{at}.zip"))
        .collect();
    let long = format!("https://a.example/{}.zip", "a".repeat(links::MOST_TEXT));
    for text in [
        "",
        "word",
        "correct horse battery staple",
        "Tr0ub4dor&3:zip",
        "user@example.com",
        "a.example/file.zip",
        "file.zip",
        "/home/user/file.zip",
        "file:///home/user/file.zip",
        "ftp://a.example/file.zip",
        // A page, or anything else that the text doesn't tell from one.
        "https://a.example",
        "https://a.example/",
        "https://a.example/news/today",
        "https://a.example/news/today.html",
        "https://a.example/download?name=file.zip",
        "https://a.example/file.zip/",
        "https://a.zip",
        // Known, and nothing is ever downloaded from there.
        "https://www.netflix.com/title/1",
        "https://x.com/sample_user",
        "https://www.youtube.com/playlist?list=PL0123456789",
        // Something else is with it.
        "see https://a.example/c.zip",
        "https://a.example/c.zip, please",
        "https://a.example/c.zip https://a.example/news",
        "magnet:?xt=urn:btih:abc",
        "magnet:?dn=Name",
        &too_many.join("\n"),
        &long,
    ] {
        let shown: String = text.chars().take(80).collect();
        assert_eq!(desk.copy(text), None, "{shown}");
    }
}

#[gpui::test]
fn the_file_types_are_those_of_the_users_categories(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-types", true, cx);
    desk.set(true);
    assert_eq!(desk.copy("https://a.example/letters.woff2"), None);
    let mut categories = desk.settings.categories.clone();
    categories[0].types.push("woff2".to_owned());
    // A site of a category says where its files go, and not what is a file.
    categories[0].sites.push("a.example".to_owned());
    let change = |categories: &[Category]| Change::Categories(categories.to_vec());
    desk.settings.apply(change(&categories)).unwrap();
    desk.set(true);
    let wanted = link("a.example/more.woff2");
    assert_eq!(desk.copy("https://a.example/more.woff2"), wanted);
    assert_eq!(desk.copy("https://a.example/page"), None);
    for category in &mut categories {
        category.types.retain(|one| one != "zip");
    }
    desk.settings.apply(change(&categories)).unwrap();
    desk.set(true);
    assert_eq!(desk.copy("https://a.example/a.zip"), None);
}

#[gpui::test]
fn several_links_are_offered_together(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-several", true, cx);
    desk.set(true);
    let several = |count, name: &str| {
        Some(Offered {
            count,
            first: Shown::Link(name.to_owned()),
        })
    };
    let text = "https://a.example/1.zip\nhttps://a.example/2.zip\r\n\
        https://a.example/1.zip#again https://a.example/3.zip";
    assert_eq!(desk.copy(text), several(3, "a.example/1.zip"));
    let taken = desk.update(Watcher::take);
    assert_eq!(
        taken.as_deref(),
        Some("https://a.example/1.zip\nhttps://a.example/2.zip\nhttps://a.example/3.zip")
    );
    assert_eq!(desk.offered(), None);
    // Of these two are old.
    let text = "https://a.example/3.zip https://a.example/4.zip \
        https://a.example/2.zip https://a.example/5.zip";
    assert_eq!(desk.copy(text), several(2, "a.example/4.zip"));
    let taken = desk.update(Watcher::take);
    let new = "https://a.example/4.zip\nhttps://a.example/5.zip";
    assert_eq!(taken.as_deref(), Some(new));
}

// ---- not twice ---------------------------------------------------------------

#[gpui::test]
fn no_link_is_offered_twice(cx: &mut TestAppContext) {
    for has_counter in [true, false] {
        let mut desk = Desk::new("clip-twice", has_counter, cx);
        desk.set(true);
        // Dismissed.
        assert!(desk.copy("https://a.example/a.zip").is_some());
        desk.update(Watcher::dismiss);
        assert_eq!(desk.offered(), None);
        assert_eq!(desk.copy("https://a.example/a.zip"), None);
        assert_eq!(desk.copy(" https://a.example/a.zip#top"), None);
        // Downloaded.
        assert!(desk.copy("https://a.example/b.zip").is_some());
        assert!(desk.update(Watcher::take).is_some());
        assert_eq!(desk.copy("https://a.example/b.zip"), None);
        // Offered where somebody saw it, and then something else was copied.
        assert!(desk.copy("https://a.example/c.zip").is_some());
        desk.see();
        assert_eq!(desk.copy("word"), None);
        assert_eq!(desk.copy("https://a.example/c.zip"), None);
        // Copied out of the app, or pasted into its field.
        desk.update(|watcher, cx| watcher.copied_here("https://a.example/d.zip", cx));
        assert_eq!(desk.copy("https://a.example/d.zip"), None);
        desk.update(|watcher, cx| watcher.pasted_here("https://a.example/e.zip", cx));
        assert_eq!(desk.copy("https://a.example/e.zip"), None);
        // The same after the setting was off.
        desk.set(false);
        desk.set(true);
        assert_eq!(desk.copy("https://a.example/a.zip"), None);
        // Any other still is.
        let other = desk.copy("https://a.example/f.zip");
        assert_eq!(other, link("a.example/f.zip"));
    }
}

#[gpui::test]
fn an_offer_that_nobody_saw_does_not_count(cx: &mut TestAppContext) {
    for has_counter in [true, false] {
        let mut desk = Desk::new("clip-unseen", has_counter, cx);
        desk.set(true);
        let one = "https://a.example/1.zip";
        let two = "https://a.example/2.zip";
        // Another link, some words, and the setting itself.
        assert_eq!(desk.copy(one), link("a.example/1.zip"));
        assert_eq!(desk.copy(two), link("a.example/2.zip"));
        assert_eq!(desk.copy(one), link("a.example/1.zip"));
        assert_eq!(desk.copy("word"), None);
        assert_eq!(desk.copy(one), link("a.example/1.zip"));
        desk.set(false);
        desk.clipboard.copy("word");
        desk.set(true);
        assert_eq!(desk.copy(one), link("a.example/1.zip"));
        // To have seen it once is enough, and it is about this one alone.
        desk.see();
        assert_eq!(desk.copy(two), link("a.example/2.zip"));
        assert_eq!(desk.copy(one), None);
        assert_eq!(desk.copy(two), link("a.example/2.zip"));
    }
}

/// It is offered together with another one, and nobody sees that.
#[gpui::test]
fn a_link_that_was_seen_is_not_offered_again_after_one_offer_more(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-seen", true, cx);
    desk.set(true);
    let all = |places: &[u32]| {
        let links = places
            .iter()
            .map(|at| format!("https://a.example/{at}.zip"));
        links.collect::<Vec<_>>().join(" ")
    };
    assert_eq!(desk.copy(&all(&[1])), link("a.example/1.zip"));
    desk.see();
    assert_eq!(desk.copy(&all(&[1, 2])).unwrap().count, 2);
    assert_eq!(desk.copy("word"), None);
    assert_eq!(desk.copy(&all(&[1])), None);
    // The other one was not seen.
    assert_eq!(desk.copy(&all(&[2])), link("a.example/2.zip"));

    // One of two that were.
    assert_eq!(desk.copy(&all(&[3, 4])).unwrap().count, 2);
    desk.see();
    assert_eq!(desk.copy(&all(&[4])), link("a.example/4.zip"));
    assert_eq!(desk.copy("word"), None);
    for at in [3, 4] {
        assert_eq!(desk.copy(&all(&[at])), None, "{at}");
    }

    // The next copy comes while the core is asked about the one before.
    assert_eq!(desk.copy(&all(&[5])), link("a.example/5.zip"));
    desk.see();
    desk.clipboard.copy(&all(&[5, 6]));
    let is_asking = desk.watcher.update(desk.cx, |watcher, cx| {
        watcher.look(cx);
        watcher.on.as_ref().is_some_and(|on| on.asking.is_some())
    });
    assert!(is_asking);
    assert_eq!(desk.copy("word"), None);
    assert_eq!(desk.copy(&all(&[5])), None);
    assert_eq!(desk.copy(&all(&[6])), link("a.example/6.zip"));
}

/// The list that the core tells of can be from before.
#[gpui::test]
fn a_link_that_is_added_while_the_core_is_asked_is_not_offered(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-added-meanwhile", true, cx);
    desk.set(true);
    (desk.clipboard).copy("https://a.example/1.zip https://a.example/2.zip");
    desk.watcher.update(desk.cx, |watcher, cx| {
        watcher.look(cx);
        assert!(watcher.on.as_ref().unwrap().asking.is_some());
        watcher.added("https://a.example/1.zip", cx);
    });
    desk.wait(Duration::ZERO);
    assert_eq!(desk.offered(), link("a.example/2.zip"));
    // While nothing is asked, a link that is added is nobody's answer yet.
    desk.update(|watcher, cx| watcher.added("https://a.example/3.zip", cx));
    assert_eq!(
        desk.copy("https://a.example/3.zip"),
        link("a.example/3.zip")
    );
}

/// However often somebody looks, and whatever comes in between.
#[gpui::test]
fn one_copy_is_one_offer(cx: &mut TestAppContext) {
    for has_counter in [true, false] {
        let mut desk = Desk::new("clip-one", has_counter, cx);
        desk.set(true);
        let offers = Rc::<Cell<usize>>::default();
        let (count, was_there) = (offers.clone(), Cell::new(false));
        let _heard = desk.cx.update(|cx| {
            cx.observe(&desk.watcher, move |watcher, cx| {
                let is_there = watcher.read(cx).offered().is_some();
                if is_there && !was_there.replace(is_there) {
                    count.update(|count| count + 1);
                }
                was_there.set(is_there);
            })
        });
        desk.clipboard.copy("https://a.example/a.zip");
        // The window comes to the front while the core is asked, and again
        // with the offer there.
        desk.watcher.update(desk.cx, |watcher, cx| {
            watcher.look(cx);
            watcher.look(cx);
        });
        desk.wait(EVERY_HIDDEN);
        assert_eq!(desk.offered(), link("a.example/a.zip"));
        desk.see();
        desk.update(Watcher::look);
        // A browser can write the same text twice for one copy.
        assert!(desk.copy("https://a.example/a.zip").is_some());
        desk.wait(20 * EVERY_HIDDEN);
        assert_eq!(offers.get(), 1, "{has_counter}");
        desk.update(Watcher::dismiss);
        desk.update(Watcher::look);
        assert_eq!(desk.copy("https://a.example/a.zip"), None);
        assert_eq!(offers.get(), 1, "{has_counter}");
    }
}

#[gpui::test]
fn a_link_on_offer_stays_so_when_it_is_copied_again(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-again", true, cx);
    desk.set(true);
    let count = |offered: Option<Offered>| offered.map(|offered| offered.count);
    let two = "https://a.example/1.zip https://a.example/2.zip";
    assert_eq!(count(desk.copy(two)), Some(2));
    desk.see();
    // One of the two, which is not less wanted for that. The other is gone.
    let one = "https://a.example/2.zip";
    assert_eq!(desk.copy(one), link("a.example/2.zip"));
    desk.see();
    // The two again: the one that is still on offer.
    assert_eq!(desk.copy(two), link("a.example/2.zip"));
    let more = "https://a.example/2.zip https://a.example/3.zip";
    assert_eq!(count(desk.copy(more)), Some(2));
}

#[gpui::test]
fn a_link_that_is_in_the_list_is_not_offered(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-listed", true, cx);
    let add = |core: &CoreHandle, link: &str| {
        let request = AddRequest {
            paused: true,
            ..AddRequest::new(link)
        };
        wait_for(core.add(request), PATIENCE).unwrap().unwrap()
    };
    let core = desk.core.clone();
    // Nobody has told the watcher: they are from before.
    let listed = add(&core, "https://a.example/listed.zip?token=1");
    add(&core, &format!("magnet:?xt=urn:btih:{HASH}&dn=Name"));
    desk.set(true);
    assert_eq!(desk.copy("https://a.example/listed.zip?token=1"), None);
    let written_differently = format!("magnet:?tr=x&xt=urn:btih:{}", HASH.to_uppercase());
    assert_eq!(desk.copy(&written_differently), None);
    // It is another one with another query.
    assert!(desk.copy("https://a.example/listed.zip?token=2").is_some());
    // And no longer listed once it is removed.
    wait_for(core.remove(listed, false), PATIENCE)
        .unwrap()
        .unwrap();
    assert!(desk.copy("https://a.example/listed.zip?token=1").is_some());
}

#[gpui::test]
fn an_offer_goes_when_its_link_is_dealt_with(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-goes", true, cx);
    desk.set(true);
    let mut at = 0;
    let mut offer = |desk: &mut Desk| {
        at += 1;
        let link = format!("https://a.example/{at}.zip");
        assert!(desk.copy(&link).is_some());
        link
    };
    let copied = offer(&mut desk);
    // Not for another one.
    desk.update(|watcher, cx| watcher.added("https://a.example/other.zip", cx));
    desk.update(|watcher, cx| watcher.pasted_here("https://a.example/more.zip and", cx));
    desk.wait(Duration::from_secs(600));
    assert!(desk.offered().is_some());
    // The same once more changes nothing either.
    assert!(desk.copy(&copied).is_some());
    desk.update(|watcher, cx| watcher.added(&copied, cx));
    assert_eq!(desk.offered(), None);

    let copied = offer(&mut desk);
    desk.update(|watcher, cx| watcher.pasted_here(&copied, cx));
    assert_eq!(desk.offered(), None);

    // Whatever takes its place on the clipboard, also from this app, and also
    // before the core has said that the link is new.
    desk.clipboard.copy("https://a.example/early.zip");
    desk.update(Watcher::look);
    desk.update(|watcher, cx| watcher.copied_here("some words", cx));
    desk.wait(EVERY_HIDDEN);
    assert_eq!(desk.offered(), None);
    offer(&mut desk);
    desk.update(|watcher, cx| watcher.copied_here("some words", cx));
    assert_eq!(desk.offered(), None);
    offer(&mut desk);
    assert_eq!(desk.copy("some other words"), None);
    offer(&mut desk);
    desk.clipboard.holds.replace(None);
    desk.clipboard.copies.set(Some(1000));
    desk.wait(EVERY_HIDDEN);
    assert_eq!(desk.offered(), None);
}

#[gpui::test]
fn of_several_links_only_those_that_were_dealt_with_go(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-some", true, cx);
    desk.set(true);
    let link_to = |at: usize| format!("https://a.example/{at}.zip");
    let offer = |count, at: usize| {
        let first = Shown::Link(format!("a.example/{at}.zip"));
        Some(Offered { count, first })
    };
    let four = [1, 2, 3, 4].map(link_to).join("\n");
    assert_eq!(desk.copy(&four), offer(4, 1));
    desk.update(|watcher, cx| watcher.added(&link_to(1), cx));
    assert_eq!(desk.offered(), offer(3, 2));
    let pasted = format!("{} {}", link_to(3), link_to(9));
    desk.update(|watcher, cx| watcher.pasted_here(&pasted, cx));
    assert_eq!(desk.offered(), offer(2, 2));
    // The same text once more brings none of them back.
    assert_eq!(desk.copy(&four), offer(2, 2));
    // One of the others alone, before the banner was seen and after it.
    assert_eq!(desk.copy(&link_to(4)), offer(1, 4));
    assert_eq!(desk.copy(&four), offer(2, 2));
    desk.see();
    assert_eq!(desk.copy(&link_to(4)), offer(1, 4));
    // The last one takes the offer with it.
    desk.update(|watcher, cx| watcher.added(&link_to(4), cx));
    assert_eq!(desk.offered(), None);
    for at in 1..=4 {
        assert_eq!(desk.copy(&link_to(at)), None, "{at}");
    }
}

#[gpui::test]
fn the_oldest_links_are_forgotten_when_there_are_too_many(_: &mut TestAppContext) {
    let mut known = Known::default();
    for key in 0..1500 {
        known.note(key);
        known.note(key);
    }
    assert!(!known.has(499));
    assert!(known.has(500) && known.has(1499));
}

// ---- what is shown -----------------------------------------------------------

#[gpui::test]
fn no_login_and_no_query_is_ever_shown(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-shown", true, cx);
    desk.set(true);
    for (text, place) in [
        (
            "https://ama:hunter2@a.example:8443/x/report.pdf?token=tok3n#tok3n",
            "a.example/…/report.pdf",
        ),
        (
            "https://a.example/file.zip;session=tok3n.zip?a=tok3n",
            "a.example/file.zip",
        ),
        // Encoded, so that it looks like a part of the name.
        (
            "https://a.example/file.zip%3Ftoken%3Dtok3n%26x.zip",
            "a.example/file.zip",
        ),
        (
            "https://a.example/go/https%3A%2F%2Fama%3Ahunter2%40b.example%2Fc.zip",
            "a.example/…/c.zip",
        ),
        (
            "https://a.example/My%20talk%201.mp4",
            "a.example/My talk 1.mp4",
        ),
        // It would read "talkgpj.exe" the other way round.
        (
            "https://a.example/talk%E2%80%AEgpj.exe",
            "a.example/talkgpj.exe",
        ),
        (
            "https://a.example/two%0Alines.zip",
            "a.example/two lines.zip",
        ),
    ] {
        let shown = desk.copy(text);
        assert_eq!(shown, link(place), "{text}");
        let shown = format!("{shown:?}");
        for secret in ["ama", "hunter2", "token", "tok3n", "8443"] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
    let name = "A%20film%0A%E2%80%AE%20of%202026";
    let text = format!("magnet:?xt=urn:btih:{HASH}&dn={name}&tr=http://t.example/tok3n");
    assert_eq!(desk.copy(&text), magnet(Some("A film of 2026")));
}

#[gpui::test]
fn a_long_name_keeps_its_end_and_a_long_host_too(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-long", true, cx);
    desk.set(true);
    let long = |what: &str| what.repeat(40);
    let text = format!("https://{}a.example/b/{}.zip", long("very."), long("long-"));
    let Some(Offered {
        count: 1,
        first: Shown::Link(place),
    }) = desk.copy(&text)
    else {
        panic!("nothing is offered");
    };
    let (host, name) = place.split_once("/…/").unwrap();
    assert!(
        host.starts_with('…') && host.ends_with(".a.example"),
        "{place}"
    );
    assert!(
        name.starts_with("long-") && name.ends_with("long-.zip"),
        "{place}"
    );
    assert!(name.contains('…') && place.chars().count() <= 90, "{place}");

    let text = format!("magnet:?xt=urn:btih:{HASH}&dn={}", long("word+"));
    let Some(Offered {
        first: Shown::Magnet(Some(name)),
        ..
    }) = desk.copy(&text)
    else {
        panic!("nothing is offered");
    };
    assert!(name.contains('…') && name.chars().count() <= 48, "{name}");
}

// ---- the log -----------------------------------------------------------------

const ROLE: &str = "ALLMEDIA_DESKTOP_TEST_CLIPBOARD";

/// Every word of these is found nowhere else.
const SECRETS: [&str; 5] = [
    "zebrafish-0ne",
    "https://ama:zebrafish-tw0@zebrafish-h0st.example/zebrafish-thr3e.zip?zebrafish=f0ur#zebrafish",
    "https://zebrafish-h0st.example/zebrafish-page",
    "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=zebrafish-f1ve",
    "https://vm.tiktok.com/zebrafish/ https://zebrafish.example/zebrafish.zip",
];

/// The app's log belongs to a whole process, so this one is started by the
/// test below. On its own it does nothing.
#[gpui::test]
#[ignore = "a part of another test, which starts it itself"]
fn role(cx: &mut TestAppContext) {
    let Some(data) = env::var_os(ROLE) else {
        return;
    };
    crate::log::start(data.as_ref()).unwrap();
    for has_counter in [true, false] {
        let mut desk = Desk::new("clip-log", has_counter, cx);
        desk.set(true);
        let offers = SECRETS.iter().filter(|text| desk.copy(text).is_some());
        assert!(offers.count() > 1);
        desk.copy(SECRETS[1]);
        desk.update(Watcher::dismiss);
        desk.update(|watcher, cx| watcher.copied_here(SECRETS[1], cx));
        desk.update(|watcher, cx| watcher.pasted_here(SECRETS[1], cx));
        desk.set(false);
        wait_for(desk.core.shutdown(), PATIENCE).unwrap().unwrap();
        // Not in the list or the settings either.
        let files = fs::read_dir(&desk.folders.0.data).unwrap();
        let files: Vec<_> = files.map(|file| file.unwrap().path()).collect();
        assert!(files.iter().any(|file| file.ends_with("downloads.sqlite3")));
        for file in files.iter().filter(|file| file.is_file()) {
            let held = fs::read(file).unwrap();
            let word = b"zebrafish";
            assert!(
                !held.windows(word.len()).any(|part| part == word),
                "{file:?}"
            );
        }
    }
    tracing::info!("the test is done");
}

#[test]
fn nothing_of_the_clipboard_is_in_the_log_or_in_a_file() {
    let folders = Folders::new("clip-role");
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", "clipboard::tests::role", "--ignored"])
        .arg("--nocapture")
        .env(ROLE, &folders.0.data)
        // All that is ever written.
        .env("ALLMEDIA_LOG", "debug")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let log = fs::read_to_string(folders.0.data.join("logs").join("allmedia.log")).unwrap();
    assert!(log.contains("the test is done"), "{log}");
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    let said = said + &String::from_utf8_lossy(&output.stderr) + &log;
    assert!(!said.contains("zebrafish"), "{said}");
}

// ---- what is long ------------------------------------------------------------

const MB: usize = 1024 * 1024;

#[gpui::test]
fn a_long_text_is_left_alone_for_a_while(cx: &mut TestAppContext) {
    let mut desk = Desk::new("clip-mb", false, cx);
    desk.set(true);
    assert!(desk.copy("https://a.example/a.zip").is_some());
    let reads = desk.clipboard.reads.get();
    desk.clipboard.copy(&"a ".repeat(25 * MB));
    desk.wait(EVERY_HIDDEN);
    assert_eq!(desk.offered(), None);
    // Nothing is left of it but that it was long.
    let has_it = |watcher: &Watcher, _: &App| {
        let on = watcher.on.as_ref().unwrap();
        on.seen == Seen::TooLong && on.asking.is_none() && watcher.offer.is_none()
    };
    assert!(desk.watcher.read_with(desk.cx, has_it));
    // It has to be read to see whether it is still there: not every second.
    for _ in 0..600 {
        desk.wait(Duration::from_secs(1));
    }
    assert_eq!(desk.clipboard.reads.get() - reads, 1 + 10);
    // The window coming to the front is a reason to look again.
    desk.clipboard.copy("https://a.example/b.zip");
    desk.update(Watcher::look);
    desk.wait(Duration::ZERO);
    assert_eq!(desk.offered(), link("a.example/b.zip"));
}

#[gpui::test]
fn through_gpui_a_long_text_and_a_picture_are_not_kept(cx: &mut TestAppContext) {
    let found = |item: ClipboardItem| {
        cx.write_to_clipboard(item);
        cx.update(|cx| through_gpui(cx))
    };
    let text = |text: String| ClipboardItem::new_string(text);
    assert!(matches!(found(text("a".into())), Found::Text(it) if it == "a"));
    let long = "a".repeat(links::MOST_TEXT);
    assert!(matches!(found(text(long.clone())), Found::Text(it) if it == long));
    assert!(matches!(found(text(long + "a")), Found::TooLong));
    let picture = |len| Image::from_bytes(ImageFormat::Png, vec![0; len]);
    let small = ClipboardItem::new_image(&picture(100));
    assert!(matches!(found(small), Found::NoText));
    let large = ClipboardItem::new_image(&picture(20 * MB));
    assert!(matches!(found(large), Found::TooLong));
}

// ---- the pasteboard of macOS ---------------------------------------------------

/// On pasteboards that are made for one test each. No other app looks at
/// them, and nothing here looks at the one that Copy writes to.
#[cfg(target_os = "macos")]
mod pasteboard {
    use std::ops::Deref;

    use objc2::rc::Retained;
    use objc2_app_kit::{NSPasteboard, NSPasteboardType};

    use super::*;
    use crate::clipboard::system::macos::text_of;

    const TEXT: &str = "public.utf8-plain-text";

    /// The system keeps what is on a pasteboard when the process that made it
    /// has ended. So it is emptied when its test is over, also by a failure.
    struct Board(Retained<NSPasteboard>);

    impl Deref for Board {
        type Target = NSPasteboard;

        fn deref(&self) -> &NSPasteboard {
            &self.0
        }
    }

    impl Drop for Board {
        fn drop(&mut self) {
            self.0.clearContents();
        }
    }

    fn board(holds: &[(&str, &str)]) -> Board {
        let board = Board(NSPasteboard::pasteboardWithUniqueName());
        put(&board, holds);
        board
    }

    fn put(board: &NSPasteboard, holds: &[(&str, &str)]) {
        board.clearContents();
        for (kind, text) in holds {
            let kind = NSPasteboardType::from_str(kind);
            // The type of a pasteboard and that of a text are the same.
            assert!(board.setString_forType(&NSPasteboardType::from_str(text), &kind));
        }
    }

    #[test]
    fn a_text_is_read_and_a_secret_is_not() {
        let link = "https://a.example/a.zip";
        let found = |holds: &[(&str, &str)]| text_of(&board(holds));
        assert!(matches!(found(&[(TEXT, link)]), Found::Text(text) if text == link));
        let with_more = [("public.html", "<a>"), (TEXT, "Ɛyɛ")];
        assert!(matches!(found(&with_more), Found::Text(text) if text == "Ɛyɛ"));
        assert!(matches!(found(&[]), Found::NoText));
        assert!(matches!(found(&[("public.html", link)]), Found::NoText));
        for kind in [
            "org.nspasteboard.ConcealedType",
            "org.nspasteboard.TransientType",
            "org.nspasteboard.AutoGeneratedType",
            "com.agilebits.onepassword",
            "de.petermaurer.TransientPasteboardType",
            "com.typeit4me.clipping",
            "Pasteboard generator type",
        ] {
            let holds = [(TEXT, link), (kind, "")];
            assert!(matches!(found(&holds), Found::NoText), "{kind}");
        }
    }

    #[test]
    fn the_counter_goes_up_with_every_copy_and_not_with_a_look() {
        let board = board(&[(TEXT, "a")]);
        let first = board.changeCount();
        assert!(matches!(text_of(&board), Found::Text(_)));
        assert_eq!(board.changeCount(), first);
        put(&board, &[(TEXT, "a")]);
        assert!(board.changeCount() > first);
    }

    #[test]
    fn a_text_of_50_mb_is_not_kept() {
        let board = board(&[(TEXT, &"a".repeat(50 * MB))]);
        assert!(matches!(text_of(&board), Found::TooLong));
    }
}
