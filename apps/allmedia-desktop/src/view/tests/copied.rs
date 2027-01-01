//! The banner about a link that was just copied. The clipboard is that of
//! gpui's test platform: these tests never see the one of whoever runs them.

use std::cell::Cell;

use allmedia_core::settings::{AskQuality, Change};

use super::{super::banners::Matter, choosing::open_site, torrents::open_torrents, *};
use crate::{
    clipboard::{Shown, tests::watch_the_one_of_tests},
    theme::{SP_8, SP_16},
};

/// Longer than from one look to the next.
const A_LOOK: Duration = Duration::from_millis(1100);

/// The window with the setting on, and how often the clipboard was read.
fn open_watching<'a>(name: &str, cx: &'a mut TestAppContext) -> (Screen<'a>, Rc<Cell<usize>>) {
    let reads = cx.update(watch_the_one_of_tests);
    let mut screen = open(name, cx);
    screen.set_watching(true);
    (screen, reads)
}

impl Screen<'_> {
    fn set_watching(&mut self, on: bool) {
        self.set(Change::WatchClipboard(on));
    }

    fn set(&mut self, change: Change) {
        let core = self.read_core();
        wait_for(core.change_setting(change), PATIENCE)
            .unwrap()
            .unwrap();
        let wanted = wait_for(core.settings(), PATIENCE).unwrap().unwrap();
        self.until("the setting", |view| view.settings == wanted);
    }

    fn look(&mut self) {
        self.cx.executor().advance_clock(A_LOOK);
        self.cx.run_until_parked();
    }

    /// Copies it somewhere else, until it is offered.
    fn copy_and_wait(&mut self, text: &str) -> Offered {
        self.copy(text);
        self.look();
        self.until("the offer", |view| view.offered.is_some());
        self.read(|view| view.offered.clone().unwrap())
    }

    /// Whether nothing is offered of it, then or a while later.
    fn copies_in_vain(&mut self, text: &str) -> bool {
        self.copy(text);
        for _ in 0..3 {
            self.look();
            self.a_while();
        }
        self.read(|view| view.offered.is_none())
    }

    /// Presses the cross at the end of the banner, or the button before it.
    fn press_in_banner(&mut self, cross: bool) {
        let banner = self.place("banner");
        let cross_at = banner.right() - px(SP_16 + 12.);
        let at = point(
            if cross {
                cross_at
            } else {
                cross_at - px(12. + SP_8 + 24.)
            },
            banner.center().y,
        );
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn matter(&mut self) -> Option<Matter> {
        self.read(MainView::matter)
    }

    fn until_offered(&mut self, first: &Shown) {
        self.until("the offer", |view| {
            let offered = view.offered.as_ref();
            offered.is_some_and(|offered| offered.first == *first)
        });
    }

    /// Nothing can be saved to the folder: a matter that comes first.
    fn block_folder(&mut self, is_blocked: bool) {
        self.view.update(self.cx, |view, cx| {
            view.set_blocked(is_blocked.then_some(Path::new("/nowhere")));
            cx.notify();
        });
        self.cx.run_until_parked();
    }
}

#[gpui::test]
fn a_copied_link_is_offered_in_the_banner_and_downloaded(cx: &mut TestAppContext) {
    for look in [ThemeChoice::Dark, ThemeChoice::Light] {
        let (mut screen, _) = open_watching("copied-add", cx);
        screen.cx.update(|window, cx| {
            cx.set_global(look.theme(window.appearance()));
            window.refresh();
        });
        let path = "/one/two/file.zip?token=tok3n";
        screen.server.add_file(path, 2000, "\"v1\"");
        let link = screen.server.url_for(path);
        screen.copy_and_wait(link.as_str());
        let banner = screen.place("banner Download the link you copied? 127.0.0.1/…/file.zip");
        assert_eq!(banner, screen.place("banner"));
        assert_eq!(banner.left(), px(SIDEBAR_W));
        assert_eq!(banner.size.height, px(crate::theme::BANNER_H));
        // Nothing is added by itself.
        screen.a_while();
        assert_eq!(screen.read(|view| view.list.rows().len()), 0);
        // What the field holds is not touched.
        assert_eq!(screen.typed(), "");

        screen.press_in_banner(false);
        assert!(screen.matter().is_none());
        screen.until("the download", |view| {
            view.list.rows().first().is_some_and(|row| row.is_done())
        });
        // With what the banner doesn't show.
        let url = screen.read(|view| view.list.rows()[0].job.url.clone());
        assert_eq!(url, link.as_str());
        assert!(screen.copies_in_vain(link.as_str()));
        assert_eq!(screen.told(), [""; 0]);
    }
}

#[gpui::test]
fn the_cross_dismisses_the_link_for_good(cx: &mut TestAppContext) {
    let (mut screen, _) = open_watching("copied-cross", cx);
    screen.copy_and_wait("https://a.example/a.zip");
    screen.press_in_banner(true);
    assert!(screen.matter().is_none());
    assert!(screen.copies_in_vain("word"));
    assert!(screen.copies_in_vain("https://a.example/a.zip"));
    assert_eq!(screen.read(|view| view.list.rows().len()), 0);
    let offered = screen.copy_and_wait("https://a.example/b.zip");
    assert_eq!(offered.first, Shown::Link("a.example/b.zip".to_owned()));
    // The next copy takes its place, or takes it away.
    assert!(screen.copies_in_vain("word"));
}

#[gpui::test]
fn the_banner_is_answered_with_keys_alone(cx: &mut TestAppContext) {
    let (mut screen, _) = open_watching("copied-keys", cx);
    screen.keys("secondary-l");
    // Where Tab stops while there is no banner.
    let next = |screen: &mut Screen| {
        screen.keys("tab");
        screen.focused()
    };
    let others: Vec<_> = (0..30).map(|_| next(&mut screen)).collect();
    let to_banner = |screen: &mut Screen| {
        for _ in 0..30 {
            if !others.contains(&next(screen)) {
                return;
            }
        }
        panic!("Tab does not stop in the banner");
    };
    screen.copy_and_wait("https://a.example/a.zip");
    to_banner(&mut screen);
    // The button comes first, and then the cross.
    screen.keys("tab space");
    assert!(screen.matter().is_none());
    assert_eq!(screen.read(|view| view.list.rows().len()), 0);
    // The window takes the focus of a control that is gone in its next frame,
    // which a window of a test never has.
    screen.focus_list();
    let link = screen.server.url_for("/file.zip");
    screen.server.add_file("/file.zip", 2000, "\"v1\"");
    screen.copy_and_wait(link.as_str());
    to_banner(&mut screen);
    screen.keys("enter");
    assert!(screen.matter().is_none());
    screen.until("the download", |view| view.list.rows().len() == 1);
}

#[gpui::test]
fn the_settings_decide_whether_the_quality_is_asked_for(cx: &mut TestAppContext) {
    cx.update(watch_the_one_of_tests);
    let (mut screen, _site) = open_site("copied-sheet", cx);
    screen.set_watching(true);
    let link = screen.server.url_for("/watch/talk");
    screen.copy_and_wait(link.as_str());
    screen.press_in_banner(false);
    screen.until_sheet("talk");
    screen.keys("escape");

    screen.set(Change::AskQuality(AskQuality::Never));
    let link = screen.server.url_for("/watch/other");
    screen.copy_and_wait(link.as_str());
    screen.press_in_banner(false);
    screen.until("the download", |view| {
        let mut rows = view.list.rows().iter();
        rows.any(|row| row.is_done() && row.job.url == link.as_str())
    });
}

#[gpui::test]
fn a_magnet_link_is_offered_by_its_name(cx: &mut TestAppContext) {
    cx.update(watch_the_one_of_tests);
    let (mut screen, _site) = open_torrents("copied-magnet", cx);
    screen.set_watching(true);
    let hash = "c12fe1c06bba254a9dc9f519b335aa7c1367a88a";
    let link = format!("magnet:?xt=urn:btih:{hash}&dn=A+film&tr=http://127.0.0.1:9/tok3n");
    screen.copy_and_wait(&link);
    screen.place("banner Download the magnet link you copied? A film");
    screen.press_in_banner(false);
    screen.until("the torrent", |view| view.list.rows().len() == 1);
    // However it is written, it is the one in the list.
    let again = format!("magnet:?dn=Another+name&xt=urn:btih:{hash}");
    assert!(screen.copies_in_vain(&again));
}

#[gpui::test]
fn what_comes_from_the_app_is_not_offered(cx: &mut TestAppContext) {
    let (mut screen, _) = open_watching("copied-own", cx);
    // The link of a download that only this window knows.
    screen.show("a.zip", JobState::Paused);
    screen.press("row a.zip", MouseButton::Right);
    screen.click("item Copy link");
    let copied = screen.cx.read_from_clipboard().and_then(|item| item.text());
    let copied = copied.unwrap();
    assert!(copied.contains("files.test/a.zip"));
    assert!(screen.copies_in_vain(&copied));
    // Out of the link field, where it was typed.
    screen.keys("secondary-l");
    screen.cx.simulate_input("https://a.example/typed.zip");
    screen.keys("secondary-a secondary-x");
    assert_eq!(screen.typed(), "");
    assert!(screen.copies_in_vain("https://a.example/typed.zip"));
}

#[gpui::test]
fn what_was_pasted_into_the_field_is_not_offered(cx: &mut TestAppContext) {
    let (mut screen, _) = open_watching("copied-pasted", cx);
    // Before anybody has looked.
    screen.copy("https://a.example/a.zip");
    screen.keys("secondary-l secondary-v");
    assert!(screen.copies_in_vain("https://a.example/a.zip"));
    // And after it was offered.
    screen.keys("secondary-a backspace");
    screen.copy_and_wait("https://a.example/b.zip");
    screen.keys("secondary-v");
    assert_eq!(screen.typed(), "https://a.example/b.zip");
    assert!(screen.matter().is_none());
    screen.copy_and_wait("https://a.example/c.zip");
}

#[gpui::test]
fn the_offer_goes_when_the_link_is_added_another_way(cx: &mut TestAppContext) {
    let (mut screen, _) = open_watching("copied-added", cx);
    let link = screen.server.url_for("/file.zip");
    screen.copy_and_wait(link.as_str());
    let core = screen.read_core();
    let add = |link: &str| wait_for(core.add(AddRequest::new(link)), PATIENCE);
    add("http://127.0.0.1:9/other.zip").unwrap().unwrap();
    screen.until("the other", |view| view.list.rows().len() == 1);
    assert!(screen.matter().is_some());
    add(link.as_str()).unwrap().unwrap();
    screen.until("the end of the offer", |view| view.matter().is_none());
}

#[gpui::test]
fn it_waits_in_a_window_that_is_not_in_front(cx: &mut TestAppContext) {
    let (mut screen, reads) = open_watching("copied-behind", cx);
    screen.cx.deactivate_window();
    screen.copy_and_wait("https://a.example/a.zip");
    let is_active = |screen: &mut Screen| screen.cx.update(|window, _| window.is_window_active());
    assert!(
        !is_active(&mut screen),
        "no window comes to the front by itself"
    );
    for _ in 0..100 {
        screen.look();
    }
    assert!(screen.matter().is_some());
    assert_eq!(screen.told(), [""; 0]);

    // Who comes to the window with a new link does not wait for it.
    screen.copy("https://a.example/b.zip");
    let before = reads.get();
    screen.cx.update(|window, _| window.activate_window());
    screen.cx.run_until_parked();
    assert_eq!(reads.get(), before + 1);
    screen.until_offered(&Shown::Link("a.example/b.zip".to_owned()));
}

/// The window looks when it comes to the front, and the clock has it look as
/// well: before that, at the same moment, and after it.
#[gpui::test]
fn one_copy_is_offered_once_when_the_window_comes_to_the_front(cx: &mut TestAppContext) {
    let (mut screen, _) = open_watching("copied-front", cx);
    let offers = Rc::<Cell<usize>>::default();
    let (count, view) = (offers.clone(), screen.view.clone());
    let _heard = screen.cx.update(|_, cx| {
        let was_there = Cell::new(false);
        cx.observe(&view, move |view, cx| {
            let is_there = view.read(cx).offered.is_some();
            if !was_there.replace(is_there) && is_there {
                count.update(|count| count + 1);
            }
        })
    });
    for (round, looks_before) in [(1, false), (2, true)] {
        screen.cx.deactivate_window();
        let name = format!("a.example/{round}.zip");
        screen.copy(&format!("https://{name}"));
        if looks_before {
            // The core has not answered yet when the window comes.
            screen.cx.executor().advance_clock(A_LOOK);
        }
        screen.cx.update(|window, _| window.activate_window());
        screen.until_offered(&Shown::Link(name));
        for _ in 0..3 {
            screen.look();
            screen.a_while();
        }
        assert!(screen.matter().is_some());
        assert_eq!(offers.get(), round);
        screen.press_in_banner(true);
        assert!(screen.copies_in_vain("word"));
    }
    assert_eq!(offers.get(), 2);
}

#[gpui::test]
fn a_link_counts_as_offered_when_the_window_was_in_front(cx: &mut TestAppContext) {
    let (mut screen, _) = open_watching("copied-unseen", cx);
    let link = |at: usize| format!("https://a.example/{at}.zip");
    let shown = |at: usize| Shown::Link(format!("a.example/{at}.zip"));
    // One after the other in a browser that is in front.
    screen.cx.deactivate_window();
    for at in [1, 2, 3] {
        screen.copy(&link(at));
        screen.look();
        screen.until_offered(&shown(at));
    }
    screen.cx.update(|window, _| window.activate_window());
    screen.cx.run_until_parked();
    assert_eq!(screen.copy_and_wait(&link(3)).first, shown(3));
    // Back for the ones that nobody was asked about.
    screen.cx.deactivate_window();
    screen.copy(&link(1));
    screen.look();
    screen.until_offered(&shown(1));
    screen.cx.update(|window, _| window.activate_window());
    screen.cx.run_until_parked();
    screen.copy(&link(2));
    screen.look();
    screen.until_offered(&shown(2));
    // All three have been in a window in front now.
    for at in [1, 3, 2] {
        assert!(screen.copies_in_vain(&link(at)), "{at}");
    }
}

#[gpui::test]
fn a_link_counts_as_offered_when_its_banner_was_the_one(cx: &mut TestAppContext) {
    let (mut screen, _) = open_watching("copied-covered", cx);
    screen.block_folder(true);
    screen.copy_and_wait("https://a.example/one.zip");
    assert!(matches!(screen.matter(), Some(Matter::Folder { .. })));
    assert!(screen.copies_in_vain("some words"));
    screen.block_folder(false);
    assert_eq!(screen.matter(), None);
    // Nobody has seen it.
    screen.copy_and_wait("https://a.example/one.zip");
    assert!(matches!(screen.matter(), Some(Matter::Copied(_))));
    assert!(screen.copies_in_vain("some words"));
    assert!(screen.copies_in_vain("https://a.example/one.zip"));
    // It is seen as soon as what was before it is over.
    screen.block_folder(true);
    screen.copy_and_wait("https://a.example/two.zip");
    screen.block_folder(false);
    assert!(screen.copies_in_vain("some words"));
    assert!(screen.copies_in_vain("https://a.example/two.zip"));
}

#[gpui::test]
fn the_setting_is_off_at_first_and_then_nothing_is_read(cx: &mut TestAppContext) {
    let reads = cx.update(watch_the_one_of_tests);
    let mut screen = open("copied-off", cx);
    assert!(!screen.read(|view| view.settings.watch_clipboard));
    assert!(screen.copies_in_vain("https://a.example/a.zip"));
    screen.cx.deactivate_window();
    screen.cx.update(|window, _| window.activate_window());
    screen.cx.run_until_parked();
    assert_eq!(reads.get(), 0);
    // What is there when it is switched on was not copied for the app.
    screen.set_watching(true);
    assert!(screen.copies_in_vain("https://a.example/a.zip"));
    assert!(reads.get() > 0);
    screen.copy_and_wait("https://a.example/b.zip");
    screen.set_watching(false);
    assert!(screen.matter().is_none());
    let before = reads.get();
    assert!(screen.copies_in_vain("https://a.example/c.zip"));
    assert_eq!(reads.get(), before);
}
