//! The saved cookies in the settings: their table, how they get into it and
//! how they leave it. The files are made here, and so is what is in them.

use allmedia_core::CookiesFrom;

use super::*;
use crate::{
    cookies::tests::{PAST, write},
    format::{self, Day},
    testing::double_click,
};

const THREE: [(&str, u64); 3] = [
    ("www.one.example", VALID),
    ("two.example", VALID),
    ("127.0.0.1", VALID),
];

/// Starts the app. A dialog that is closed is gone at once.
fn begin(ground: Ground, cx: &mut TestAppContext) -> Desk<'_> {
    let config = config(&ground);
    let mut desk = start(ground, config, cx);
    desk.move_less();
    desk
}

impl Desk<'_> {
    fn data(&self) -> PathBuf {
        self.screen.folders.0.data.clone()
    }

    /// Imports the cookies of a host that is alone in its file.
    fn import(&mut self, pane: &mut Pane, host: &str) {
        let file = cookies_txt(&self.data(), "one.txt", &[(host, VALID)]);
        self.picks.replace(Some(file));
        pane.press("import cookies");
        self.until_asked();
        pane.keys("enter");
        self.until("the import", |pane| {
            pane.cookies().iter().any(|[site, ..]| site == host)
        });
    }

    fn until(&mut self, what: &str, holds: impl Fn(&Pane) -> bool) {
        let end = Instant::now() + PATIENCE;
        while !holds(&self.pane().expect("the settings window")) {
            let pane = self.pane().unwrap();
            let shown = (pane.cookies(), pane.error(Row::Cookies));
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}: {shown:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Downloads a file, and tells how many of the requests for it had a
    /// cookie, and how many there were.
    fn sent_with(&mut self, path: &str) -> (usize, usize) {
        self.screen.download(path, 2000, JobState::Completed);
        let requests = self.screen.server.state.requests_to(path);
        let sent = requests.iter().filter(|it| it.header("cookie").is_some());
        (sent.count(), requests.len())
    }
}

impl Pane {
    fn press(&mut self, name: &'static str) {
        let at = self.cx.debug_bounds(name).expect(name).center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    /// Which control of the table has the focus, by the row it is in.
    fn focus(&mut self) -> Option<usize> {
        let view = self.view.clone();
        self.cx
            .update(|window, cx| view.read(cx).cookie_focus(window))
    }

    fn has_ring(&mut self) -> bool {
        self.cx.update(|window, cx| {
            let focus = window.focused(cx);
            focus.is_some_and(|focus| crate::ui::shows_ring(&focus, window, cx))
        })
    }

    fn sites(&self) -> Vec<String> {
        let rows = self.cookies();
        rows.into_iter().map(|[site, ..]| site).collect()
    }
}

#[gpui::test]
fn one_site_of_three_is_taken_and_is_there_after_a_restart(cx: &mut TestAppContext) {
    let mut desk = begin(Ground::new("set-ck-table"), cx);
    let mut pane = desk.open_at(Row::Cookies);
    desk.until("the empty table", |pane| pane.has_no_cookies());
    assert!(pane.cx.debug_bounds("no cookies").is_some());

    // The user closes the picker.
    pane.keys("tab enter");
    assert!(pane.cookies().is_empty());
    assert_eq!(pane.focus(), Some(usize::MAX));

    let file = cookies_txt(&desk.data(), "three.txt", &THREE);
    desk.picks.replace(Some(file));
    pane.keys("enter");
    desk.until_asked();
    // 127.0.0.1, one.example, two.example.
    pane.keys("tab space down down enter enter");
    desk.until_sites(&["two.example"]);
    assert_eq!(pane.focus(), Some(usize::MAX), "as before the dialog");
    assert_eq!(
        desk.screen.told(),
        ["Cookies for two.example imported."],
        "in the main window, wherever they came from"
    );

    let saved = wait(desk.screen.core().cookie_sites()).unwrap();
    let added = format::when(saved[0].added_at, Day::today().unwrap()).unwrap();
    let row = ["two.example".to_owned(), "cookies.txt".to_owned(), added];
    assert_eq!(pane.cookies(), std::slice::from_ref(&row));

    let ground = desk.quit();
    let mut desk = begin(ground, cx);
    let mut pane = desk.open_at(Row::Cookies);
    desk.until_sites(&["two.example"]);
    assert_eq!(pane.cookies(), [row]);

    // The list is as of when the settings are opened.
    assert!(pane.cx.debug_bounds("expired").is_none());
    pane.close();
    let old = cookies_txt(&desk.data(), "old.txt", &[("old.example", PAST)]);
    let old = CookiesFrom::File(old);
    wait(desk.screen.core().import_cookies(old, "old.example")).unwrap();
    let mut pane = desk.open_at(Row::Cookies);
    desk.until_sites(&["old.example", "two.example"]);
    assert!(pane.cx.debug_bounds("expired").is_some());
}

#[gpui::test]
fn what_is_removed_is_not_sent_any_more(cx: &mut TestAppContext) {
    let mut desk = begin(Ground::new("set-ck-gone"), cx);
    let mut pane = desk.open_at(Row::Cookies);
    for host in ["127.0.0.1", "one.example", "two.example"] {
        desk.import(&mut pane, host);
    }
    let (sent, all) = desk.sent_with("/with.bin");
    assert!(sent == all && all > 0, "{sent} of {all}");

    // The one below comes up to the pointer. A double click is for one row.
    let at = pane.cx.debug_bounds("remove cookies 0").unwrap().center();
    double_click(at, &mut pane.cx);
    pane.cx.run_until_parked();
    assert_eq!(pane.sites(), ["one.example", "two.example"]);
    assert_eq!(pane.focus(), Some(0));
    let core = desk.screen.core();
    let kept = || wait(core.cookie_sites()).unwrap().len();
    let end = Instant::now() + PATIENCE;
    while kept() != 2 {
        assert!(Instant::now() < end, "timed out waiting for the core");
        thread::sleep(Duration::from_millis(5));
    }
    let (sent, all) = desk.sent_with("/without.bin");
    assert!(sent == 0 && all > 0, "{sent} of {all}");

    // With keys alone, from the last to none.
    pane.keys("tab");
    assert_eq!(pane.focus(), Some(1));
    pane.keys("space");
    assert_eq!(
        (pane.sites(), pane.focus()),
        (vec!["one.example".into()], Some(0))
    );
    pane.keys("space");
    assert_eq!((pane.sites(), pane.focus()), (vec![], Some(usize::MAX)));
    assert!(pane.error(Row::Cookies).is_none());
}

/// The keys of the table with something in it. Empty, it is in the test of
/// all sections.
#[gpui::test]
fn tab_goes_down_the_table_to_the_button(cx: &mut TestAppContext) {
    let mut desk = begin(Ground::new("set-ck-tab"), cx);
    let mut pane = desk.open_at(Row::Cookies);
    for host in ["one.example", "two.example"] {
        desk.import(&mut pane, host);
    }
    for theme in [Theming::Light, Theming::Dark] {
        wait(desk.screen.core().change_setting(Change::Theme(theme))).unwrap();
        desk.until_set("the theme", |now| now.theme == theme);
        for (width, height) in [SETTINGS_MIN, SETTINGS_DEFAULT] {
            pane.cx.simulate_resize(size(px(width), px(height)));
            pane.click_nav(Row::Cookies);
            for stop in [Some(0), Some(1), Some(usize::MAX), None, Some(0)] {
                pane.keys("tab");
                assert_eq!(pane.focus(), stop, "{theme:?} {width}");
                assert!(pane.has_ring(), "{theme:?} {width}");
            }
            pane.keys("shift-tab shift-tab");
            assert_eq!(pane.focus(), Some(usize::MAX));
            // All of a row is there, also in the smallest window.
            let end = pane.cx.debug_bounds("remove cookies 1").unwrap().right();
            assert!(end < px(width), "{end} of {width}");
        }
    }
}

/// What can't be taken out is back in its place, with a word about it.
#[cfg(unix)]
#[gpui::test]
fn a_site_that_can_not_be_removed_comes_back(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;

    let mut desk = begin(Ground::new("set-ck-stays"), cx);
    let mut pane = desk.open_at(Row::Cookies);
    desk.import(&mut pane, "one.example");
    let data = desk.data();
    let allow = |mode| fs::set_permissions(&data, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o500);
    pane.press("remove cookies 0");
    let error = desk.until_error(Row::Cookies);
    allow(0o700);
    assert_eq!(
        error,
        "Couldn’t remove the cookies for one.example. Open the log for details."
    );
    desk.until_sites(&["one.example"]);
    pane.press("remove cookies 0");
    desk.until_sites(&[]);
    assert!(pane.error(Row::Cookies).is_none());
}

#[gpui::test]
fn a_file_of_no_use_says_so_under_the_table(cx: &mut TestAppContext) {
    let mut desk = begin(Ground::new("set-ck-refused"), cx);
    let mut pane = desk.open_at(Row::Cookies);
    let data = desk.data();
    let large = data.join("large.txt");
    fs::File::create(&large).unwrap().set_len(17 << 20).unwrap();
    let files = [
        (
            write(&data, "letter.txt", "Hello\n"),
            "This isn’t a cookies.txt file.",
        ),
        (
            write(&data, "empty.txt", ""),
            "There are no cookies in this file.",
        ),
        (
            cookies_txt(&data, "old.txt", &[("one.example", PAST)]),
            "The cookies in this file have all expired.",
        ),
        (data.join("gone.txt"), "This file can’t be read."),
        (
            large,
            "This file is too large to be a cookies.txt: it has more than 16 MB.",
        ),
    ];
    pane.keys("tab");
    for (file, sentence) in files {
        desk.picks.replace(Some(file));
        pane.keys("enter");
        assert_eq!(desk.until_error(Row::Cookies), sentence);
        // The next try begins without it.
        pane.keys("enter");
        assert_eq!(pane.error(Row::Cookies), None);
    }
    assert!(pane.cookies().is_empty());
    // It was the business of this window alone.
    assert_eq!(desk.screen.told(), [""; 0]);
}

/// Both windows have one list: what is imported here is there for a row that
/// needs it, until it is removed.
#[gpui::test]
fn a_failed_row_follows_what_is_done_in_the_settings(cx: &mut TestAppContext) {
    let mut desk = begin(Ground::new("set-ck-both"), cx);
    let id = desk.screen.show_needing("post.mp4");
    let has_new = |desk: &mut Desk| {
        desk.screen.read(|view| {
            let row = view.list.get(id).unwrap();
            row.has_new_login(&view.surroundings())
        })
    };
    assert!(!has_new(&mut desk));
    let mut pane = desk.open_at(Row::Cookies);
    desk.import(&mut pane, "other.example");
    assert!(!has_new(&mut desk));
    desk.import(&mut pane, "files.test");
    assert!(has_new(&mut desk));
    assert_eq!(pane.sites(), ["files.test", "other.example"]);
    pane.press("remove cookies 0");
    assert!(!has_new(&mut desk));
}
