//! Downloads whose link has expired, from their row to another link: over a
//! core and a server that are real. The browser is this test.

use std::{cell::RefCell, sync::atomic::Ordering};

use allmedia_core::{CaughtPage, FreshLink};

use super::{super::commands::Command as Act, *};

const PAGE: &str = "https://files.example/get/42?visit=1";
const LEN: usize = 1024 * 1024;
const HINT: &str = "Press the download in your browser again";

impl Screen<'_> {
    /// Has the browser note what it opens.
    fn opens(&mut self) -> Rc<RefCell<Vec<String>>> {
        let opened = Rc::<RefCell<Vec<String>>>::default();
        let log = opened.clone();
        self.view.update(self.cx, |view, _| {
            view.open_page = Rc::new(move |page, _| log.borrow_mut().push(page.to_owned()));
        });
        opened
    }

    /// Puts a download in the list that has failed so. `has_page` is `None`
    /// if another link is of no use.
    pub(super) fn show_expired(
        &mut self,
        name: &str,
        kind: FailureKind,
        has_page: Option<bool>,
    ) -> JobId {
        let reason = "expired".to_owned();
        let id = self.show(name, JobState::Failed { reason });
        let mut job = self.read(|view| view.list.get(id).unwrap().job.clone());
        job.details.failure = Some(kind);
        job.details.fresh_link = has_page.map(|has_page| {
            let mut fresh = FreshLink::default();
            fresh.has_page = has_page;
            fresh
        });
        self.change(CoreEvent::Added(job));
        id
    }

    /// A download from the server whose link expires on the way.
    pub(super) fn expired(&mut self, path: &str) -> JobId {
        self.server
            .state
            .expired_status
            .store(410, Ordering::SeqCst);
        self.server.add_file(path, LEN, "\"a\"");
        let gate = self.server.hold(path, 300 * 1024);
        let id = self.add_caught(path);
        self.until("progress", |view| {
            view.list.get(id).is_some_and(|row| row.job.downloaded > 0)
        });
        self.server.expire(path);
        gate.open();
        self.until("the failure", |view| {
            view.list.get(id).unwrap().has_failed()
        });
        id
    }

    /// The browser hands over what the user has pressed on the page.
    fn add_caught(&mut self, path: &str) -> JobId {
        let page = CaughtPage {
            url: PAGE.to_owned(),
            wants_link: true,
            ..CaughtPage::default()
        };
        let request = AddRequest {
            page: Some(page),
            ..AddRequest::new(self.server.url_for(path))
        };
        let core = self.read(|view| view.core.clone());
        wait_for(core.add(request), PATIENCE).unwrap().unwrap()
    }

    fn items(&mut self, ids: &[JobId]) -> Vec<String> {
        let entries = self
            .view
            .update(self.cx, |view, cx| view.row_menu_entries(ids, cx));
        let texts = entries.iter().filter_map(|entry| entry.text());
        texts.map(ToString::to_string).collect()
    }

    fn row_says(&mut self, id: JobId) -> (Option<String>, String) {
        self.read(|view| {
            let (row, around) = (view.list.get(id).unwrap(), view.surroundings());
            (row.hint(&around), row.failure_message(&around).unwrap())
        })
    }

    /// Waits until the dialog has an answer to the link, and returns it.
    fn no_from_dialog(&mut self) -> String {
        let end = Instant::now() + PATIENCE;
        loop {
            self.cx.run_until_parked();
            let dialog = self.read(|view| view.link_dialog()).expect("a dialog");
            let error = dialog.read_with(self.cx, |dialog, cx| {
                dialog.error(cx).filter(|_| !dialog.is_looking())
            });
            if let Some(error) = error {
                return error;
            }
            assert!(Instant::now() < end, "no answer to the link");
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn has_link_dialog(&mut self) -> bool {
        self.read(|view| view.link_dialog().is_some())
    }

    fn type_link(&mut self, path: &str) {
        let link = self.server.url_for(path);
        self.keys("secondary-a");
        self.cx.simulate_input(link.as_str());
    }
}

#[gpui::test]
fn another_link_is_offered_only_where_it_helps(cx: &mut TestAppContext) {
    use FailureKind as K;
    let mut screen = open("fresh-offers", cx);
    let (page, by_hand) = ("Get a fresh link", "Use another link…");
    for (name, kind, has_page, button, items) in [
        (
            "a.bin",
            K::LinkExpired,
            Some(true),
            "link a.bin",
            vec![page, by_hand],
        ),
        (
            "b.bin",
            K::LinkExpired,
            Some(false),
            "retry b.bin",
            vec![by_hand],
        ),
        ("c.bin", K::LinkExpired, None, "retry c.bin", vec![]),
        (
            "d.bin",
            K::Refused,
            Some(true),
            "retry d.bin",
            vec![page, by_hand],
        ),
        ("e.bin", K::Network, None, "retry e.bin", vec![]),
    ] {
        let id = screen.show_expired(name, kind, has_page);
        // It is there, or this panics.
        screen.place(button);
        let all = screen.items(&[id]);
        assert_eq!(all[0], "Retry", "{name}");
        let of_links = all
            .iter()
            .filter(|item| [page, by_hand].contains(&item.as_str()));
        assert_eq!(of_links.collect::<Vec<_>>(), items, "{name}");
    }
    // Each has a link of its own.
    let ids = screen.read(|view| view.order());
    assert!(!screen.items(&ids).iter().any(|item| item.contains("link…")));
}

#[gpui::test]
fn the_page_opens_once_and_the_row_goes_on_with_what_comes(cx: &mut TestAppContext) {
    let mut screen = open("fresh-page", cx);
    let opened = screen.opens();
    let id = screen.expired("/film.bin?sig=1");
    assert_eq!(
        screen.row_says(id),
        (
            None,
            "This link has expired. Get a fresh link from its page, and the download goes on."
                .to_owned()
        )
    );
    let waits = |view: &MainView| {
        let link = view.list.get(id).unwrap().job.details.fresh_link;
        link.is_some_and(|link| link.is_awaited)
    };
    screen.click("link film.bin");
    screen.until("the wait", waits);
    assert_eq!(*opened.borrow(), [PAGE]);
    let (hint, message) = screen.row_says(id);
    assert_eq!(hint.as_deref(), Some(HINT));
    assert!(
        HINT.chars().count() <= 45 && message.starts_with(HINT),
        "{message}"
    );
    // Pressed again, it opens the page again.
    screen.view.update_in(screen.cx, |view, window, cx| {
        view.perform(Act::FreshLink, &[id], window, cx);
    });
    screen.until("the page again", |_| opened.borrow().len() == 2);
    screen.a_while();
    assert_eq!(*opened.borrow(), [PAGE; 2]);

    screen.server.add_file("/film.bin?sig=2", LEN, "\"a\"");
    assert_eq!(screen.add_caught("/film.bin?sig=2"), id);
    screen.until("the end", |view| {
        view.list.get(id).unwrap().job.state == JobState::Completed
    });
    assert_eq!(screen.read(|view| view.order()), [id]);
}

#[gpui::test]
fn a_link_that_is_pasted_goes_on_or_is_refused_in_the_dialog(cx: &mut TestAppContext) {
    let mut screen = open("fresh-dialog", cx);
    let id = screen.expired("/film.bin?sig=1");
    screen.select(&[id]);
    screen.focus_list();
    screen.keys("alt-enter");
    screen.click("item Use another link…");
    assert!(screen.has_link_dialog());
    // Nothing behind it takes a key, and Return does nothing yet.
    screen.keys("enter");
    screen.a_while();
    assert!(screen.has_link_dialog());
    screen.click("link action");
    assert_eq!(screen.no_from_dialog(), "Paste a link first.");

    screen.server.add_file("/other.bin", LEN / 2, "\"a\"");
    screen.type_link("/other.bin");
    screen.keys("enter");
    assert_eq!(
        screen.no_from_dialog(),
        "This link leads to another file: 512 KB instead of 1.00 MB."
    );
    screen.type_link("/gone.bin");
    screen.click("link action");
    assert_eq!(
        screen.no_from_dialog(),
        "The file isn’t at this link any more (410)."
    );
    let has_failed = |view: &MainView| view.list.get(id).unwrap().has_failed();
    assert!(screen.read(has_failed));

    // Escape first takes the text back, then closes the dialog.
    screen.keys("escape");
    screen.until("no dialog", |view| view.link_dialog().is_none());
    assert!(screen.list_has_focus() && screen.read(has_failed));

    screen.view.update_in(screen.cx, |view, window, cx| {
        view.perform(Act::UseLink, &[id], window, cx);
    });
    screen.server.add_file("/mirror/film.bin", LEN, "\"a\"");
    screen.type_link("/mirror/film.bin");
    screen.keys("enter");
    screen.until("the end", |view| {
        view.list.get(id).unwrap().job.state == JobState::Completed
    });
    screen.until("no dialog", |view| view.link_dialog().is_none());
}
