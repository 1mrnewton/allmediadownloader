//! What was asked in a window that has closed since: it is let go of, so that
//! it can be asked again, and an answer that was given counts all the same.

use std::{
    cell::RefCell,
    fmt::{self, Write as _},
    io::{Read, Write as _},
    net::TcpListener,
    sync::{Arc, Mutex, mpsc},
};

use allmedia_core::{
    Choice as CoreChoice, Format, Protocol, Settings,
    settings::{AskQuality, Change, Quality},
};
use gpui::{FocusHandle, Task};
use tokio::sync::oneshot;
use tracing::{Event, Metadata, Subscriber, field, span};

use super::{
    choosing::{PROTECTED, Site, film, format, open_site},
    torrents::{Torrent, goes_on, open_torrents, write},
    *,
};
use crate::{
    clipboard::{Shown, tests::watch_the_one_of_tests},
    cookies::tests::{VALID, cookies_txt},
    settings::PathKind,
    sheet::Choice,
    tray,
};

/// More than comes in while a test looks at it, at [`SLOW`].
const LEN: usize = 4 << 20;
const SITE: &str = "files.test";

impl Screen<'_> {
    /// The app has something to do, and goes on without its window.
    fn works(&mut self) -> JobId {
        goes_on(self);
        self.download("/works.bin", LEN, JobState::Downloading)
    }

    fn is_downloading(&mut self, id: JobId) -> bool {
        self.read(|view| view.list.get(id).unwrap().job.state == JobState::Downloading)
    }

    /// Presses a key and closes the window before anything can come of it.
    fn press_and_close(&mut self, key: &str) {
        self.cx.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
        });
        let cx: &TestAppContext = self.cx;
        cx.update(tray::close);
        assert!(self.is_hidden());
    }

    /// Has each picker stay open until it is answered with what this returns.
    fn pickers(&mut self) -> Pickers {
        let pickers = Pickers::default();
        let open = pickers.clone();
        self.view.update(self.cx, |view, _| {
            view.pick_path = Rc::new(move |kind, _, cx| {
                assert_eq!(kind, PathKind::Cookies);
                let (answer, picked) = oneshot::channel();
                open.borrow_mut().push(answer);
                cx.spawn(async move |_| picked.await.ok().flatten())
            });
        });
        pickers
    }

    fn picks_cookies(&mut self) {
        let file = cookies_txt(&self.folders.0.data, "one.txt", &[(SITE, VALID)]);
        self.view.update(self.cx, |view, _| {
            view.pick_path = Rc::new(move |_, _, _| Task::ready(Some(file.clone())));
        });
    }

    fn cookie_sites(&mut self) -> Vec<String> {
        let sites = wait_for(self.read_core().cookie_sites(), PATIENCE);
        let sites = sites.unwrap().unwrap().into_iter();
        sites.map(|saved| saved.site).collect()
    }

    fn until_imported(&mut self) {
        let end = Instant::now() + PATIENCE;
        while self.cookie_sites() != [SITE] {
            assert!(Instant::now() < end, "nothing was imported");
            self.a_while();
        }
    }

    fn saved_settings(&mut self) -> Arc<Settings> {
        wait_for(self.read_core().settings(), PATIENCE)
            .unwrap()
            .unwrap()
    }

    fn until_remembered(&mut self, quality: &Quality) {
        let end = Instant::now() + PATIENCE;
        loop {
            self.a_while();
            let now = self.saved_settings();
            if now.default_quality == *quality && now.ask_quality == AskQuality::Playlists {
                return;
            }
            assert!(Instant::now() < end, "it was not remembered");
        }
    }

    fn until_waiting(&mut self) -> JobId {
        self.until("a row that waits", |view| {
            view.list.rows().iter().any(|row| row.waits())
        });
        self.read(|view| {
            let mut rows = view.list.rows().iter();
            rows.find(|row| row.waits()).unwrap().job.id
        })
    }

    /// Cancels the sheet, which opened by itself, and its row goes with it.
    fn cancel_sheet(&mut self) {
        let count = self.read(|view| view.list.rows().len());
        self.keys("escape");
        self.until("the sheet to close", |view| {
            !view.choosing.is_open() && view.list.rows().len() == count - 1
        });
        self.a_while();
    }

    /// Where Tab stops, one after another, until it comes round.
    fn stops(&mut self) -> Vec<Option<FocusHandle>> {
        let mut seen = Vec::new();
        loop {
            self.keys("tab");
            let now = self.focused();
            if seen.contains(&now) {
                return seen;
            }
            seen.push(now);
            assert!(seen.len() < 20, "it never comes round");
        }
    }
}

type Picker = oneshot::Sender<Option<PathBuf>>;
type Pickers = Rc<RefCell<Vec<Picker>>>;

// ---- cookies ----------------------------------------------------------------

/// The window closes with the picker open. Then this becomes of the picker,
/// and the window comes back.
fn import_again(name: &str, then: impl FnOnce(Picker, PathBuf), cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site(name, cx);
    let works = screen.works();
    screen.show_needing("film.mp4");
    let pickers = screen.pickers();
    screen.click("cookies film.mp4");
    assert_eq!(pickers.borrow().len(), 1);
    screen.close();
    assert!(screen.is_hidden());
    let picker = pickers.borrow_mut().pop().unwrap();
    let old = cookies_txt(&screen.folders.0.data, "old.txt", &[(SITE, VALID)]);
    then(picker, old);
    screen.a_while();
    screen.show_again();
    screen.a_while();
    assert!(!screen.is_asking());

    // A sheet opens by itself, which it does not while a picker is open.
    screen.paste("talk");
    screen.until_sheet("talk");
    screen.cancel_sheet();

    screen.picks_cookies();
    screen.click("cookies film.mp4");
    let texts = screen.until_asked();
    assert_eq!(texts[0], format!("Import cookies for {SITE}?"));
    assert!(screen.cookie_sites().is_empty());
    screen.keys("enter");
    screen.until_imported();
    assert!(screen.is_downloading(works));
}

// Nobody may be there to hear the answer.

#[gpui::test]
fn an_import_works_again_when_a_file_was_picked_too_late(cx: &mut TestAppContext) {
    import_again("closed-picked", |it, file| drop(it.send(Some(file))), cx);
}

#[gpui::test]
fn an_import_works_again_when_the_picker_was_cancelled_too_late(cx: &mut TestAppContext) {
    import_again("closed-cancelled", |it, _| drop(it.send(None)), cx);
}

#[gpui::test]
fn an_import_works_again_while_the_old_picker_is_still_open(cx: &mut TestAppContext) {
    let mut still_open = None;
    import_again("closed-open", |it, _| still_open = Some(it), cx);
}

#[gpui::test]
fn the_question_about_cookies_goes_with_its_window(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("closed-question", cx);
    let works = screen.works();
    screen.show_needing("film.mp4");
    screen.picks_cookies();
    screen.focus_list();
    let ask = |screen: &mut Screen| {
        screen.click("cookies film.mp4");
        screen.until_asked();
    };
    ask(&mut screen);
    screen.close();
    screen.show_again();
    screen.a_while();
    assert!(!screen.is_asking());
    assert!(screen.cookie_sites().is_empty());
    // Not on a button of the dialog, which is there no more.
    assert!(screen.list_has_focus());

    // The next one has the keys, and keeps them.
    ask(&mut screen);
    let stops = screen.stops();
    // Cancel and Import.
    assert_eq!(stops.len(), 2);
    assert!(!screen.list_has_focus() && !screen.field_has_focus());
    screen.keys("escape");
    screen.a_while();
    assert!(!screen.is_asking() && screen.cookie_sites().is_empty());
    ask(&mut screen);
    // No sheet opens over it.
    screen.hand_over("talk");
    screen.until_waits("talk");
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));
    screen.keys("enter");
    screen.until_imported();
    assert!(!screen.is_asking());
    // The banner leads to it.
    screen.press_banner();
    screen.until_sheet("talk");
    assert!(screen.is_downloading(works));
}

#[gpui::test]
fn an_import_that_was_confirmed_is_done_without_the_window(cx: &mut TestAppContext) {
    let mut screen = open("closed-confirmed", cx);
    screen.works();
    screen.show_needing("film.mp4");
    screen.picks_cookies();
    screen.click("cookies film.mp4");
    screen.until_asked();
    screen.press_and_close("enter");
    screen.until_imported();
    assert!(screen.is_hidden());
    let said = format!("Cookies for {SITE} imported.");
    screen.until_it_says(&said);
    screen.show_again();
    assert!(!screen.is_asking());
}

// ---- another link -----------------------------------------------------------

#[gpui::test]
fn the_dialog_for_another_link_goes_with_its_window(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("closed-link", cx);
    screen.works();
    let id = screen.show_expired("b.zip", FailureKind::LinkExpired, Some(false));
    let ask = |screen: &mut Screen| {
        screen.view.update_in(screen.cx, |view, window, cx| {
            view.use_another_link(&[id], window, cx);
        });
        assert!(screen.has_link_dialog());
    };
    screen.focus_list();
    ask(&mut screen);
    screen.close();
    screen.show_again();
    assert!(!screen.has_link_dialog() && screen.list_has_focus());
    // Nothing is in the way of a sheet, or of the dialog.
    screen.paste("talk");
    screen.until_sheet("talk");
    screen.cancel_sheet();
    ask(&mut screen);
    screen.keys("escape");
    screen.a_while();
    assert!(!screen.has_link_dialog());
}

/// A server that takes its time: it leads to this path of the other one, and
/// says so when it is let.
struct Slow {
    link: String,
    asked: mpsc::Receiver<()>,
    may_answer: mpsc::Sender<()>,
}

impl Slow {
    fn before(screen: &Screen, path: &str) -> Self {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let link = format!("http://{}{path}", server.local_addr().unwrap());
        let to = screen.server.url_for(path);
        let (ask, asked) = mpsc::channel();
        let (may_answer, may) = mpsc::channel();
        thread::spawn(move || {
            for client in server.incoming() {
                let (mut client, mut request) = (client.unwrap(), [0; 4096]);
                // Whoever has gone away meanwhile is no matter of this.
                let _ = client.read(&mut request);
                // The test is over.
                if ask.send(()).is_err() || may.recv().is_err() {
                    return;
                }
                let _ = write!(
                    client,
                    "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\
                     Connection: close\r\n\r\n"
                );
            }
        });
        Self {
            link,
            asked,
            may_answer,
        }
    }

    /// Lets it answer whoever asks from now on.
    fn answers(&self) {
        for _ in 0..100 {
            let _ = self.may_answer.send(());
        }
    }
}

/// Opens the dialog for a download whose link has expired, with this in it.
fn ask_with(screen: &mut Screen, id: JobId, link: &str) {
    screen.view.update_in(screen.cx, |view, window, cx| {
        view.use_another_link(&[id], window, cx);
    });
    screen.cx.run_until_parked();
    screen.cx.simulate_input(link);
}

/// Nothing else is going on: the app would quit with its window.
#[gpui::test]
fn a_link_that_was_confirmed_is_used_without_the_window(cx: &mut TestAppContext) {
    let mut screen = open("closed-link-used", cx);
    let id = screen.expired("/film.bin?sig=1");
    goes_on(&mut screen);
    let whole = screen.server.add_file("/mirror/film.bin", 1 << 20, "\"a\"");
    let slow = Slow::before(&screen, "/mirror/film.bin");
    ask_with(&mut screen, id, &slow.link);
    screen.press_and_close("enter");
    // The core looks at the link only now.
    screen.a_while();
    slow.asked.recv_timeout(PATIENCE).unwrap();
    assert!(screen.read(|view| view.list.get(id).unwrap().has_failed()));
    slow.answers();
    assert!(screen.file(id) == *whole);
    let refused = |told: &[String]| told.iter().any(|text| text.contains("another link"));
    assert!(screen.is_hidden() && !refused(&screen.told()));
    screen.show_again();
    assert!(!screen.has_link_dialog());
}

/// The next window has no dialog for it, and may close as well before there is
/// an answer.
#[gpui::test]
fn a_link_that_was_confirmed_is_used_though_the_next_window_closes_too(cx: &mut TestAppContext) {
    let mut screen = open("closed-link-twice", cx);
    let id = screen.expired("/film.bin?sig=1");
    goes_on(&mut screen);
    let whole = screen.server.add_file("/mirror/film.bin", 1 << 20, "\"a\"");
    let slow = Slow::before(&screen, "/mirror/film.bin");
    ask_with(&mut screen, id, &slow.link);
    screen.press_and_close("enter");
    screen.a_while();
    slow.asked.recv_timeout(PATIENCE).unwrap();
    screen.show_again();
    assert!(!screen.has_link_dialog());
    assert!(screen.read(|view| view.goes_on()));
    screen.close();
    assert!(screen.is_hidden());
    slow.answers();
    assert!(screen.file(id) == *whole);
    // That was all there was to do.
    screen.until("the end of the look", |view| !view.goes_on());
}

#[gpui::test]
fn a_link_that_is_refused_without_the_window_is_told(cx: &mut TestAppContext) {
    let mut screen = open("closed-link-refused", cx);
    let id = screen.expired("/film.bin?sig=1");
    goes_on(&mut screen);
    screen.server.add_file("/other.bin", 1 << 19, "\"a\"");
    let link = screen.server.url_for("/other.bin");
    ask_with(&mut screen, id, link.as_str());
    screen.press_and_close("enter");
    let told = "This link leads to another file: 512 KB instead of 1.00 MB. \
                “film.bin” still needs another link.";
    screen.until_it_says(told);
    assert!(screen.is_hidden());
    screen.show_again();
    assert!(screen.told().iter().any(|text| text == told));
    assert!(!screen.has_link_dialog());
    assert!(screen.read(|view| view.list.get(id).unwrap().has_failed()));
}

/// Who cancels has not confirmed anything, whatever becomes of the window.
#[gpui::test]
fn a_link_that_was_cancelled_is_not_used(cx: &mut TestAppContext) {
    let mut screen = open("closed-link-cancelled", cx);
    let id = screen.expired("/film.bin?sig=1");
    screen.works();
    screen.server.add_file("/mirror/film.bin", 1 << 20, "\"a\"");
    let slow = Slow::before(&screen, "/mirror/film.bin");
    ask_with(&mut screen, id, &slow.link);
    screen.keys("enter");
    slow.asked.recv_timeout(PATIENCE).unwrap();
    screen.press_and_close("escape");
    screen.a_while();
    slow.answers();
    screen.a_while();
    screen.show_again();
    assert!(!screen.has_link_dialog());
    assert!(screen.read(|view| view.list.get(id).unwrap().has_failed()));
    let asked = screen.server.state.requests_to("/mirror/film.bin");
    assert!(asked.is_empty(), "{asked:?}");
}

// ---- a copied link ----------------------------------------------------------

/// The window that comes back looks at the clipboard at once, as one does that
/// comes to the front.
#[gpui::test]
fn a_link_that_was_copied_meanwhile_is_offered_in_the_next_window(cx: &mut TestAppContext) {
    cx.update(watch_the_one_of_tests);
    let mut screen = open("closed-copied", cx);
    screen.works();
    let core = screen.read_core();
    let watch = core.change_setting(Change::WatchClipboard(true));
    wait_for(watch, PATIENCE).unwrap().unwrap();
    screen.until("the setting", |view| view.settings.watch_clipboard);
    screen.close();
    screen.copy("https://a.example/a.zip");
    screen.show_again();
    let link = Shown::Link("a.example/a.zip".to_owned());
    screen.until("the offer", |view| {
        let offered = view.offered.as_ref();
        offered.is_some_and(|offered| offered.first == link)
    });
}

// ---- a quality --------------------------------------------------------------

#[gpui::test]
fn a_quality_is_remembered_though_the_window_closed_at_once(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("closed-remember", cx);
    let mid = screen.server.add_file("/mid.mp4", 120_000, "\"v1\"");
    screen.works();
    screen.paste("talk");
    screen.until_sheet("talk");
    let id = screen.until_waits("talk");
    screen.click("preset 1");
    screen.click("remember box");
    assert_eq!(screen.saved_settings().ask_quality, AskQuality::Always);
    screen.press_and_close("enter");
    screen.until_remembered(&Quality::UpTo(720));
    assert!(screen.file(id) == *mid);
    assert!(screen.is_hidden());

    screen.show_again();
    assert!(!screen.read(|view| view.choosing.is_open()));
    let saved = "Quality saved. Single videos now start at once.";
    assert_eq!(screen.told()[0], saved);
}

/// What is said while a test looks, on the thread it runs on.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<String>>);

impl field::Visit for Log {
    fn record_debug(&mut self, _: &field::Field, value: &dyn fmt::Debug) {
        let _ = write!(self.0.lock().unwrap(), "{value:?} ");
    }
}

impl Subscriber for Log {
    fn enabled(&self, about: &Metadata<'_>) -> bool {
        *about.level() == tracing::Level::WARN
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        event.record(&mut self.clone());
    }

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
}

impl Log {
    fn says(&self, what: &str) -> bool {
        self.0.lock().unwrap().contains(what)
    }
}

#[gpui::test]
fn a_quality_that_is_refused_without_a_window_is_told(cx: &mut TestAppContext) {
    let ground = Ground::new("closed-refused");
    let site = Site::new(&ground.server);
    let protected = PROTECTED.into();
    ground.server.add_body("/high.m3u8", protected, "\"v1\"");
    // The core can't say of each format whether it can be had before this
    // has answered.
    let [slow, ..] = film(&ground.server, [240, 144]);
    let gate = ground.server.hold("/film.mpd", 0);
    site.offer(vec![
        Format {
            protocol: Protocol::Hls,
            ..format("stream", 1080, &ground.server.url_for("/high.m3u8"))
        },
        format("low", 360, &ground.server.url_for("/low.mp4")),
        slow,
    ]);
    let mut config = site.config(&ground);
    config.media = None;
    config.net.retry.max_attempts = 1;
    let mut screen = open_on(ground, config, cx);
    let log = Log::default();
    let _listens = tracing::subscriber::set_default(log.clone());
    screen.works();
    screen.paste("talk");
    let sheet = screen.until_sheet("talk");
    let id = screen.until_waits("talk");
    screen.keys("tab space shift-tab");
    let stream = Some(Choice::Format("stream".into()));
    for _ in 0..8 {
        if sheet.read_with(screen.cx, |sheet, _| sheet.chosen()) != stream {
            screen.keys("down");
        }
    }
    let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    assert_eq!(chosen, stream);
    screen.press_and_close("enter");
    gate.open();
    let end = Instant::now() + PATIENCE;
    while screen.told().is_empty() {
        assert!(Instant::now() < end, "no word of the refusal");
        screen.a_while();
    }
    assert!(log.says("a quality was refused"));
    assert!(screen.is_hidden());
    screen.show_again();
    let told = screen.told();
    assert!(told[0].ends_with("Pick another one."), "{told:?}");
    // It waits on, and can be asked about.
    assert_eq!(screen.state(id), Some("Choose quality"));
    assert!(!screen.read(|view| view.choosing.is_open()));
    screen.press_banner();
    screen.until_sheet("talk");
}

/// Somebody else has answered for one of the three meanwhile.
#[gpui::test]
fn several_get_their_quality_though_the_window_closed_at_once(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("closed-several", cx);
    let mid = screen.server.add_file("/mid.mp4", 120_000, "\"v1\"");
    screen.works();
    screen.add_together(&site, &["first", "second", "third"], &[]);
    screen.until_shared(3);
    let ids = ["first", "second", "third"].map(|name| screen.until_waits(name));
    screen.until_told();
    screen.click("preset 1");
    screen.click("video 2");
    screen.click("remember box");
    let low = CoreChoice::Selector("low".to_owned());
    wait_for(screen.read_core().choose(ids[0], low), PATIENCE)
        .unwrap()
        .unwrap();
    screen.press_and_close("enter");
    screen.until_remembered(&Quality::UpTo(720));
    assert!(screen.file(ids[1]) == *mid);
    let told = "This download doesn’t wait for a quality any more.";
    screen.until_it_says(told);
    screen.show_again();
    assert!(screen.told().iter().any(|text| text == told));
    // Nothing is taken out of the list without a window.
    assert_eq!(screen.state(ids[2]), Some("Choose quality"));
}

// ---- the files of a torrent -------------------------------------------------

/// Not about a window that has closed, but the log is read here.
#[gpui::test]
fn a_file_picker_that_does_not_open_is_told(cx: &mut TestAppContext) {
    let mut screen = open("no-picker", cx);
    let log = Log::default();
    let _listens = tracing::subscriber::set_default(log.clone());
    let why = Rc::new(RefCell::new(Some("no portal".to_owned())));
    let answers = why.clone();
    screen.view.update(screen.cx, |view, _| {
        view.pick_files =
            Rc::new(move |_| Task::ready(answers.borrow_mut().take().map_or(Ok(Vec::new()), Err)));
    });
    screen.keys("secondary-o");
    assert_eq!(screen.told(), ["Couldn’t open the file picker."]);
    assert!(log.says("no portal"));
    // It is asked for again, and nobody picks anything.
    screen.keys("secondary-o");
    assert!(why.borrow().is_none());
    assert_eq!(screen.told().len(), 1);
}

#[gpui::test]
fn files_that_are_refused_without_a_window_are_told(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("closed-files", cx);
    let log = Log::default();
    let _listens = tracing::subscriber::set_default(log.clone());
    screen.works();
    let file = write(&screen, "x.torrent", &Torrent::three("refused").bytes());
    screen.drop_files(&[file]);
    screen.until_files();
    let id = screen.until_waiting();
    // Somebody was faster.
    let files = CoreChoice::Torrent {
        files: vec![0],
        folder: None,
        sequential: false,
        seed_limit: None,
    };
    wait_for(screen.read_core().choose(id, files), PATIENCE)
        .unwrap()
        .unwrap();
    screen.press_and_close("enter");
    let told = "This download doesn’t wait for a choice any more.";
    screen.until_it_says(told);
    assert!(log.says("a choice of files was refused"));
    screen.show_again();
    assert!(screen.told().iter().any(|text| text == told));
    assert!(!screen.read(|view| view.choosing.is_open()));
}
