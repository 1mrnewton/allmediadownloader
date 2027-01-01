//! The way from a link to a video to its file: the row that waits, the sheet
//! and the banner. The site is made up, the core and its server are real.

use std::{
    fs,
    net::TcpListener,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use allmedia_core::{
    Ask, FileInfo, Format, FormatKind, GoesTo, Headers, MediaInfo, MediaRouter, Protocol, Registry,
    Url,
};
use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Generic,
    types::{Playlist, PlaylistEntry},
};
use allmedia_testkit::{Page, serve_pages, serve_pages_logged};
use gpui::{FocusHandle, MouseDownEvent, MouseUpEvent, Point};

use super::{
    super::{needs::tests::only, row::all_facts},
    *,
};
use crate::{
    sheet::{Choice, FormatSheet, Message, Preset, Reason},
    theme::{FileKind, SHEET_TOP, SHEET_W, WINDOW_DEFAULT, WINDOW_MIN, features_name},
};

const QUALITIES: [(&str, u32, usize); 3] = [
    ("low", 360, 60_000),
    ("mid", 720, 120_000),
    ("high", 1080, 180_000),
];

type Answer = Box<dyn Fn(&Url) -> Result<Extraction, ExtractError> + Send + Sync>;

/// A site whose pages are under `/watch/`, each with one video.
#[derive(Clone)]
pub(super) struct Site {
    answer: Arc<Mutex<Answer>>,
    looks: Arc<AtomicUsize>,
    /// The pages that don't answer, by how their names begin.
    silent: Arc<Mutex<Vec<&'static str>>>,
}

impl Site {
    /// Each page has the video in three qualities, whose files are the
    /// server's.
    pub(super) fn new(server: &Server) -> Self {
        let formats: Vec<Format> = QUALITIES
            .iter()
            .map(|(id, height, len)| {
                let path = format!("/{id}.mp4");
                server.add_file(&path, *len, "\"v1\"");
                format(id, *height, &server.url_for(&path))
            })
            .collect();
        Self::with(formats)
    }

    pub(super) fn with(formats: Vec<Format>) -> Self {
        let site = Self {
            answer: Arc::new(Mutex::new(Box::new(|_| Err(ExtractError::NotFound)))),
            looks: Arc::default(),
            silent: Arc::default(),
        };
        site.offer(formats);
        site
    }

    /// What the pages offer from now on.
    pub(super) fn offer(&self, formats: Vec<Format>) {
        self.set(move |page| Ok(Extraction::Media(Box::new(media(page, formats.clone())))));
    }

    /// From now on the pages whose names begin so don't answer, and all the
    /// others do.
    fn silence(&self, names: &[&'static str]) {
        *self.silent.lock().unwrap() = names.to_vec();
    }

    fn is_silent(&self, page: &Url) -> bool {
        let silent = self.silent.lock().unwrap();
        let name = page.path().trim_start_matches("/watch/");
        silent.iter().any(|begin| name.starts_with(begin))
    }

    /// `/watch/list`, and whatever begins so, leads to these links from now
    /// on. The other pages offer what they did.
    pub(super) fn list(&self, links: Vec<Url>) {
        let before = std::mem::replace(
            &mut *self.answer.lock().unwrap(),
            Box::new(|_| Err(ExtractError::NotFound)),
        );
        self.set(move |page| {
            let Some(rest) = page.path().strip_prefix("/watch/list") else {
                return before(page);
            };
            let entry = |url: &Url| PlaylistEntry::link(url.clone());
            Ok(Extraction::Playlist(Playlist {
                extractor: "testsite".into(),
                id: "list".into(),
                title: Some(format!("A list{rest}")),
                webpage_url: page.clone(),
                entries: links.iter().map(entry).collect(),
                left_out: vec![],
            }))
        });
    }

    /// What the pages offer from now on, under titles that their links don't
    /// have.
    fn offer_titled(&self, formats: Vec<Format>) {
        self.set(move |page| {
            let mut info = media(page, formats.clone());
            info.title = match page.path() {
                "/watch/one/talk.html" => "A talk on the sea".to_owned(),
                _ => "A talk on the stars".to_owned(),
            };
            Ok(Extraction::Media(Box::new(info)))
        });
    }

    pub(super) fn set(
        &self,
        answer: impl Fn(&Url) -> Result<Extraction, ExtractError> + Send + Sync + 'static,
    ) {
        *self.answer.lock().unwrap() = Box::new(answer);
    }

    pub(super) fn config(&self, ground: &Ground) -> CoreConfig {
        let mut registry = Registry::new();
        registry.add(self.clone());
        registry.set_fallback(Generic);
        let paths = &ground.folders.0;
        let mut config = CoreConfig::new(&paths.downloads);
        config.database = Some(paths.data.join("amd.sqlite3"));
        config.extractors = registry;
        // Nothing that is installed here can join a picture and a sound.
        config.media = Some(MediaRouter::new(Vec::new()));
        config
    }
}

impl Extractor for Site {
    fn id(&self) -> &'static str {
        "testsite"
    }

    fn matches(&self, url: &Url) -> bool {
        url.path().starts_with("/watch/")
    }

    fn extract<'a>(
        &'a self,
        _: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            self.looks.fetch_add(1, Ordering::SeqCst);
            while self.is_silent(url) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            (self.answer.lock().unwrap())(url)
        })
    }
}

pub(super) fn format(id: &str, height: u32, url: &Url) -> Format {
    Format {
        id: id.into(),
        kind: FormatKind::Muxed,
        protocol: Protocol::Http,
        url: url.clone(),
        track: None,
        ext: "mp4".into(),
        vcodec: Some("avc1.640028".into()),
        acodec: Some("mp4a.40.2".into()),
        width: None,
        height: Some(height),
        fps: None,
        tbr_kbps: None,
        filesize: None,
        language: None,
        note: None,
        http_headers: Headers::default(),
    }
}

pub(super) fn media(page: &Url, formats: Vec<Format>) -> MediaInfo {
    let name = page.path().trim_start_matches("/watch/").to_owned();
    MediaInfo {
        extractor: "testsite".into(),
        id: name.clone(),
        title: name,
        webpage_url: page.clone(),
        uploader: None,
        description: None,
        timestamp: None,
        duration_ms: Some(768_000),
        thumbnails: Vec::new(),
        formats,
        subtitles: Vec::new(),
        http_headers: Headers::default(),
        drm: false,
        is_live: false,
        left_out: vec![],
    }
}

/// The playlist of a stream that is protected.
pub(super) const PROTECTED: &str = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
    #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://key\",\
    KEYFORMAT=\"com.apple.streamingkeydelivery\",KEYFORMATVERSIONS=\"1\"\n\
    #EXTINF:4,\n0.ts\n#EXT-X-ENDLIST\n";

/// Where a server was that is gone.
fn dead_link(path: &str) -> Url {
    // Nobody listens there once this is closed.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let link = format!("http://{}{path}", listener.local_addr().unwrap());
    Url::parse(&link).unwrap()
}

/// The stream the core is tested with, served at `/film.mpd`, as an extractor
/// lists it: two pictures, said to be this high, and a sound.
pub(super) fn film(server: &Server, heights: [u32; 2]) -> [Format; 3] {
    let core = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/allmedia-core");
    for file in fs::read_dir(core.join("tests/fixtures/dash")).unwrap() {
        let file = file.unwrap();
        let path = format!("/{}", file.file_name().to_str().unwrap());
        server.add_body(&path, fs::read(file.path()).unwrap(), "\"v1\"");
    }
    let track = |id: &str, kind, height| Format {
        kind,
        protocol: Protocol::Dash,
        track: Some(id.into()),
        ..format(&format!("dash-{id}"), height, &server.url_for("/film.mpd"))
    };
    let picture = |id, height| Format {
        acodec: None,
        ..track(id, FormatKind::VideoOnly, height)
    };
    let sound = Format {
        ext: "m4a".into(),
        vcodec: None,
        height: None,
        ..track("2", FormatKind::AudioOnly, 0)
    };
    [picture("0", heights[0]), picture("1", heights[1]), sound]
}

/// The window with an empty list, and the site.
pub(super) fn open_site<'a>(name: &str, cx: &'a mut TestAppContext) -> (Screen<'a>, Site) {
    let ground = Ground::new(name);
    let site = Site::new(&ground.server);
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.until("the empty list", |view| {
        view.list.area(Filter::All) == Area::NoDownloads
    });
    (screen, site)
}

impl Screen<'_> {
    /// Types a link of the site into the link field and presses Return.
    pub(super) fn paste(&mut self, video: &str) {
        let link = self.server.url_for(&format!("/watch/{video}"));
        self.paste_link(link.as_str());
    }

    fn paste_link(&mut self, link: &str) {
        self.cx
            .write_to_clipboard(ClipboardItem::new_string(link.into()));
        self.keys("secondary-l secondary-v enter");
        let input = self.read(|view| view.input.clone());
        let end = Instant::now() + PATIENCE;
        while !input.read_with(self.cx, |input, _| input.text().is_empty()) {
            assert!(Instant::now() < end, "the link was not taken");
            self.a_while();
        }
    }

    /// Adds a link of the site as the browser does: without the link field.
    pub(super) fn hand_over(&mut self, video: &str) -> JobId {
        let core = self.read_core();
        let request = AddRequest {
            ask: Ask::Always,
            ..AddRequest::new(self.server.url_for(&format!("/watch/{video}")))
        };
        wait_for(core.add(request), PATIENCE).unwrap().unwrap()
    }

    /// Adds links of the site as one command line does. No page is read
    /// before the window knows of all of them. Then all are but the silent.
    pub(super) fn add_together(&mut self, site: &Site, videos: &[&str], silent: &[&'static str]) {
        site.silence(&[""]);
        let link = |video: &&str| {
            // One with a dot is a file.
            let path = match video.contains('.') {
                true => format!("/{video}"),
                false => format!("/watch/{video}"),
            };
            Link::new(self.server.url_for(&path).to_string())
        };
        let links: Vec<Link> = videos.iter().map(link).collect();
        let core = self.read_core();
        let before = self.read(|view| view.list.rows().len());
        let refused = wait_for(add_each(&core, links), PATIENCE).unwrap();
        assert!(refused.is_none());
        let count = before + videos.len();
        self.until("the rows", |view| view.list.rows().len() == count);
        site.silence(silent);
    }

    /// Writes into the field without adding it.
    fn write(&mut self, text: &str) {
        self.cx
            .write_to_clipboard(ClipboardItem::new_string(text.into()));
        self.keys("secondary-l secondary-v");
    }

    pub(super) fn until_waits(&mut self, video: &'static str) -> JobId {
        let link = format!("/watch/{video}");
        let find = move |view: &MainView| {
            let mut rows = view.list.rows().iter();
            let row = rows.find(|row| row.waits() && row.job.url.ends_with(&link))?;
            Some(row.job.id)
        };
        self.until("the row to wait", |view| find(view).is_some());
        self.read(|view| find(view).unwrap())
    }

    pub(super) fn until_sheet(&mut self, video: &str) -> Entity<FormatSheet> {
        let sheet = self.until_some_sheet();
        assert_eq!(self.sheet_title().as_deref(), Some(video));
        sheet
    }

    /// The sheet for links that were added together. Returns the names of
    /// their videos as well.
    pub(super) fn until_shared(&mut self, count: usize) -> (Entity<FormatSheet>, Vec<String>) {
        let sheet = self.until_some_sheet();
        assert_eq!(self.sheet_title(), None);
        let (heading, names) = sheet.read_with(self.cx, |sheet, _| {
            (sheet.heading().0, sheet.videos_named())
        });
        assert_eq!(heading, format!("{count} videos"));
        (sheet, names)
    }

    /// The core has said what can be had of what the open sheet is for.
    pub(super) fn until_told(&mut self) {
        self.until("the core's word", |view| {
            view.choosing.is_open() && !view.choosing.is_asking()
        });
    }

    /// The sheet names where the files go once the core has said so.
    pub(super) fn until_goes_to(&mut self, sheet: &Entity<FormatSheet>, goes_to: &GoesTo) {
        let end = Instant::now() + PATIENCE;
        loop {
            self.cx.run_until_parked();
            let shown = sheet.read_with(self.cx, |sheet, _| sheet.goes_to());
            if shown.as_ref() == Some(goes_to) {
                return;
            }
            assert!(Instant::now() < end, "{shown:?} and not {goes_to:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn until_some_sheet(&mut self) -> Entity<FormatSheet> {
        self.until("the sheet", |view| view.choosing.is_open());
        let sheet = self.read(|view| view.choosing.sheet().unwrap());
        // It takes no answer before anybody can have seen it.
        while !sheet.read_with(self.cx, |sheet, _| sheet.is_seen()) {
            self.a_while();
        }
        sheet
    }

    fn sheet_title(&mut self) -> Option<String> {
        let sheet = self.read(|view| view.choosing.sheet())?;
        sheet.read_with(self.cx, |sheet, _| sheet.title())
    }

    /// What the banner counts.
    fn counted(&mut self) -> Option<usize> {
        self.read(|view| view.waiting_banner().map(|waiting| waiting.count))
    }

    pub(super) fn state(&mut self, id: JobId) -> Option<&'static str> {
        self.read(|view| view.list.get(id).map(|row| row.state().word()))
    }

    pub(super) fn until_state(&mut self, id: JobId, word: &'static str) {
        self.until(word, |view| {
            let row = view.list.get(id);
            row.is_some_and(|row| row.state().word() == word)
        });
    }

    /// What a failed row says.
    fn why(&mut self, id: JobId) -> String {
        self.read(|view| {
            view.list
                .get(id)
                .unwrap()
                .failure_message(&only("~"))
                .unwrap()
        })
    }

    /// The bytes of the file, once it is complete.
    pub(super) fn file(&mut self, id: JobId) -> Vec<u8> {
        self.until("the file", |view| {
            view.list.get(id).is_some_and(|row| row.is_done())
        });
        let file = self.read(|view| view.list.get(id).unwrap().job.dest.clone().unwrap());
        fs::read(file).unwrap()
    }

    /// The banner's button is at its end.
    pub(super) fn press_banner(&mut self) {
        let banner = self.place("banner");
        let at = point(banner.right() - px(48.), banner.center().y);
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    /// One click of several in a row, as the system counts them.
    fn click_at(&mut self, position: Point<Pixels>, click_count: usize) {
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        self.cx.simulate_mouse_move(position, None, modifiers);
        self.cx.simulate_event(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count,
            first_mouse: false,
        });
        self.cx.simulate_event(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count,
        });
        self.cx.run_until_parked();
    }

    pub(super) fn focused(&mut self) -> Option<FocusHandle> {
        self.cx.update(|window, cx| window.focused(cx))
    }

    fn banner_has_focus(&mut self) -> bool {
        let button = self.read(|view| view.choosing.banner_button.clone());
        self.cx.update(|window, _| button.is_focused(window))
    }

    /// Closes the window's core, as quitting does.
    pub(super) fn quit(self) -> Ground {
        let core = self.read_core();
        wait_for(core.shutdown(), PATIENCE).unwrap().unwrap();
        Ground {
            folders: self.folders,
            server: self.server,
            runtime: self.runtime,
        }
    }

    pub(super) fn read_core(&self) -> CoreHandle {
        self.view.read_with(self.cx, |view, _| view.core.clone())
    }
}

#[gpui::test]
fn a_link_waits_and_the_quality_chosen_is_the_file(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-lowest", cx);
    let low = screen.server.add_file("/low.mp4", 60_000, "\"v1\"");
    screen.paste("talk");
    let id = screen.until_waits("talk");
    let sheet = screen.until_sheet("talk");
    assert_eq!(screen.state(id), Some("Choose quality"));
    assert_eq!(screen.counted(), None, "the sheet asks already");

    // By the keyboard: past the four presets, into the open table, to its end.
    screen.keys("tab space shift-tab");
    screen.keys("down down down down down down down");
    let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    assert_eq!(chosen, Some(Choice::Format("low".into())));
    screen.keys("enter");
    assert!(screen.file(id) == *low);
    assert!(!screen.read(|view| view.choosing.is_open()));
    for other in ["/mid.mp4", "/high.mp4"] {
        assert!(screen.server.state.requests_to(other).is_empty(), "{other}");
    }
    assert!(screen.field_has_focus(), "where the link was pasted");
}

#[gpui::test]
fn a_preset_takes_what_it_says(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-preset", cx);
    let mid = screen.server.add_file("/mid.mp4", 120_000, "\"v1\"");
    screen.paste("talk");
    let sheet = screen.until_sheet("talk");
    let id = screen.until_waits("talk");
    screen.keys("down");
    let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    assert_eq!(chosen, Some(Choice::Preset(Preset::UpTo(720))));
    let facts = sheet.read_with(screen.cx, |sheet, _| sheet.facts());
    // Compatible takes the best there is, as it is all of one kind.
    assert_eq!(
        facts,
        ["1080p · MP4", "720p · MP4", "1080p · MP4", ""],
        "nothing of it is sound alone"
    );
    screen.keys("enter");
    assert!(screen.file(id) == *mid);
}

#[gpui::test]
fn a_second_link_does_not_open_a_sheet_over_the_first(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-two", cx);
    screen.paste("first");
    let first = screen.until_waits("first");
    screen.until_sheet("first");
    // As a link from the browser comes.
    screen.hand_over("second");
    let second = screen.until_waits("second");
    screen.a_while();
    assert_eq!(screen.sheet_title().as_deref(), Some("first"));

    screen.keys("enter");
    screen.until("the first to go on", |view| !view.list.waits(first));
    screen.until("the sheet to close", |view| !view.choosing.is_open());
    screen.a_while();
    // It waits for the user now, who has something else to do.
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), Some(1));

    screen.press_banner();
    screen.until_sheet("second");
    assert_eq!(screen.counted(), None);
    // Asked for by hand: Cancel changes nothing.
    screen.keys("escape");
    screen.until("the sheet to close", |view| !view.choosing.is_open());
    assert_eq!(screen.state(second), Some("Choose quality"));
    assert_eq!(screen.counted(), Some(1));
}

#[gpui::test]
fn a_sheet_waits_until_the_report_of_a_crash_is_closed(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-crashed", cx);
    screen.offer_report("x");
    screen.hand_over("talk");
    screen.until_waits("talk");
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert!(screen.offers_report());
    // Now it has its turn, without anybody asking for it.
    screen.keys("escape");
    assert!(!screen.offers_report());
    screen.until_sheet("talk");
    screen.keys("escape");
    screen.until("the sheet to go", |view| !view.choosing.is_open());
    assert!(screen.field_has_focus());
}

#[gpui::test]
fn a_toast_can_be_closed_while_a_sheet_is_open(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("toast-sheet", cx);
    screen.paste("talk");
    screen.until_sheet("talk");
    screen.close_a_toast_over_this();
    assert!(screen.read(|view| view.choosing.is_open()));
    screen.keys("escape");
    screen.until("the sheet to go", |view| !view.choosing.is_open());
}

#[gpui::test]
fn no_sheet_opens_under_the_users_hands(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-busy", cx);
    // The next link is being typed as the page arrives.
    site.silence(&[""]);
    screen.paste("typing");
    screen.write("https://exam");
    site.silence(&[]);
    screen.until_waits("typing");
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), Some(1));
    assert_eq!(screen.typed(), "https://exam");
    // Nor when the field is empty again: its time is over.
    screen.keys("escape");
    assert_eq!(screen.typed(), "");
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));

    // Another window is in front.
    site.silence(&[""]);
    screen.paste("behind");
    screen.cx.deactivate_window();
    site.silence(&[]);
    screen.until_waits("behind");
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));
    screen.cx.update(|window, _| window.activate_window());
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), Some(2));

    // A menu is open.
    site.silence(&[""]);
    screen.paste("menu");
    screen.press("row typing", MouseButton::Right);
    assert!(screen.has_menu());
    site.silence(&[]);
    screen.until_waits("menu");
    screen.a_while();
    assert!(screen.has_menu() && !screen.read(|view| view.choosing.is_open()));
}

#[gpui::test]
fn cancel_takes_away_only_what_opened_by_itself(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-cancel", cx);
    screen.paste("talk");
    screen.until_sheet("talk");
    screen.keys("escape");
    // Without a question: nothing has been downloaded.
    screen.until("the row to go", |view| view.list.rows().is_empty());
    assert_eq!(screen.asks(), None);
    assert!(!screen.read(|view| view.choosing.is_open()));

    // One that was passed by, opened from its row.
    screen.cx.deactivate_window();
    screen.hand_over("later");
    let id = screen.until_waits("later");
    screen.cx.update(|window, _| window.activate_window());
    screen.a_while();
    let opens: [&dyn Fn(&mut Screen); 4] = [
        &|screen| screen.click("choose later"),
        &|screen| {
            screen.select(&[id]);
            screen.focus_list();
            screen.keys("enter");
        },
        &|screen| {
            screen.press("row later", MouseButton::Right);
            screen.click("item Choose quality…");
        },
        &|screen| screen.press_banner(),
    ];
    for open in opens {
        open(&mut screen);
        screen.until_sheet("later");
        screen.keys("escape");
        screen.until("the sheet to close", |view| !view.choosing.is_open());
        screen.a_while();
        assert_eq!(screen.state(id), Some("Choose quality"));
    }
}

#[gpui::test]
fn a_restart_changes_nothing_for_a_download_that_waits(cx: &mut TestAppContext) {
    const PAGES: [&str; 2] = ["one/talk.html", "two/talk.html"];
    fn names(screen: &mut Screen) -> Vec<(String, FileKind)> {
        screen.read(|view| {
            let rows = view.list.rows().iter();
            rows.map(|row| (row.name().into_owned(), row.kind()))
                .collect()
        })
    }

    let (mut screen, site) = open_site("choose-restart", cx);
    let high = screen.server.url_for("/high.mp4");
    site.offer_titled(vec![format("high", 1080, &high)]);
    screen.write("the next link");
    for page in PAGES {
        screen.hand_over(page);
    }
    let [id, _] = PAGES.map(|page| screen.until_waits(page));
    // Their links end the same.
    let titles = ["A talk on the sea", "A talk on the stars"];
    let shown = titles.map(|title| (title.to_owned(), FileKind::Video));
    assert_eq!(names(&mut screen), shown);
    let ground = screen.quit();

    // The page has another quality by now.
    let small = ground.server.add_file("/small.mp4", 30_000, "\"v1\"");
    let link = ground.server.url_for("/small.mp4");
    site.offer_titled(vec![format("small", 240, &link)]);
    let looks = site.looks.load(Ordering::SeqCst);
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    assert_eq!(screen.until_waits(PAGES[0]), id);
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), Some(2));
    assert_eq!(names(&mut screen), shown);
    assert_eq!(site.looks.load(Ordering::SeqCst), looks, "nobody has asked");
    // The core names the folder that they are sorted in.
    let named = |screen: &mut Screen| {
        screen.read(|view| {
            let row = view.list.get(id).unwrap();
            let folder = row.folder().map(Path::to_owned);
            (folder, row.job.details.folder.clone().unwrap())
        })
    };
    let downloads = screen.folders.0.downloads.clone();
    assert_eq!(named(&mut screen), (None, downloads.clone()));

    screen.press_banner();
    let (_, shared) = screen.until_shared(2);
    assert_eq!(shared, titles);
    screen.keys("enter");
    assert!(screen.file(id) == *small);
    let video = downloads.join("Video");
    assert_eq!(named(&mut screen), (Some(video.clone()), video));
}

#[gpui::test]
fn a_plain_file_downloads_without_a_question(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-plain", cx);
    // A video opened by its own address is one, too.
    for (count, path) in ["/file.bin", "/clip.mp4"].into_iter().enumerate() {
        let body = screen.server.add_file(path, 50_000, "\"v1\"");
        let link = screen.server.url_for(path);
        screen.paste_link(link.as_str());
        screen.until("the row", |view| view.list.rows().len() > count);
        let id = screen.read(|view| view.list.rows()[count].job.id);
        assert!(screen.file(id) == *body, "{path}");
    }
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), None);
}

#[gpui::test]
fn the_banner_goes_through_all_that_wait(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-banner", cx);
    let link = screen.server.url_for("/low.mp4");
    site.list(vec![link.clone(), link]);
    screen.write("the next link");
    for video in ["first", "list", "third"] {
        screen.hand_over(video);
    }
    let [first, list, third] = ["first", "list", "third"].map(|name| screen.until_waits(name));
    screen.a_while();
    assert_eq!(screen.counted(), Some(3));

    // The keyboard alone: the banner comes after the toolbar.
    for _ in 0..12 {
        if screen.banner_has_focus() {
            break;
        }
        screen.keys("tab");
    }
    assert!(screen.banner_has_focus());
    screen.keys("enter");
    // The videos share one, and the list has its own.
    let (shared, names) = screen.until_shared(2);
    assert_eq!(names, ["first", "third"]);
    screen.keys("enter");
    screen.until("the next sheet", |view| {
        let gone_on = !view.list.waits(first) && !view.list.waits(third);
        // The videos can be on their way before their sheet has closed.
        let next = view.choosing.sheet();
        gone_on && next.is_some_and(|sheet| sheet != shared)
    });
    screen.until_sheet("A list");
    screen.keys("escape");
    screen.until("the sheet to close", |view| !view.choosing.is_open());
    screen.a_while();
    // What is left is counted, and the focus is where it was.
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), Some(1));
    assert!(screen.banner_has_focus());

    screen.keys("space");
    screen.until_sheet("A list");
    screen.keys("enter");
    screen.until("the last to go on", |view| {
        !view.list.waits(list) && !view.choosing.is_open()
    });
    screen.a_while();
    // The banner is gone, and its button with it.
    assert_eq!(screen.counted(), None);
    assert!(screen.list_has_focus());
}

#[gpui::test]
fn cancel_ends_a_round_that_was_begun_by_hand(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-cancel-round", cx);
    site.list(vec![screen.server.url_for("/low.mp4")]);
    screen.write("the next link");
    let names = ["first", "second", "list"];
    for name in names {
        screen.hand_over(name);
    }
    let ids = names.map(|name| screen.until_waits(name));
    screen.press_banner();
    screen.until_shared(2);
    screen.keys("escape");
    screen.until("the sheet to close", |view| !view.choosing.is_open());
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));
    for id in ids {
        assert_eq!(screen.state(id), Some("Choose quality"));
    }
    assert_eq!(screen.counted(), Some(3));
}

#[gpui::test]
fn cancel_takes_away_all_that_a_sheet_opened_for_by_itself(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-batch", cx);
    site.list(vec![screen.server.url_for("/low.mp4")]);
    screen.add_together(&site, &["first", "list", "second"], &[]);
    let (_, names) = screen.until_shared(2);
    assert_eq!(names, ["first", "second"]);
    assert_eq!(screen.counted(), None, "the sheet asks already");
    screen.keys("escape");
    // That was not about the list.
    screen.until("the next sheet", |view| {
        view.list.rows().len() == 1 && view.choosing.is_open()
    });
    screen.until_sheet("A list");
    screen.keys("escape");
    screen.until("the list to go", |view| view.list.rows().is_empty());
    // One toast for the two of them, and none for the one.
    assert_eq!(screen.told(), ["Removed 2 downloads."]);
}

#[gpui::test]
fn links_added_alone_do_not_share_a_sheet_however_fast(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-fast", cx);
    // Both are in the list before either page has been read.
    site.silence(&[""]);
    screen.hand_over("first");
    screen.hand_over("second");
    screen.until("two rows", |view| view.list.rows().len() == 2);
    site.silence(&[]);
    screen.until_waits("first");
    screen.until_waits("second");
    screen.until_some_sheet();
    let title = screen.sheet_title().expect("a sheet for one video");
    assert!(["first", "second"].contains(&title.as_str()), "{title}");
}

#[gpui::test]
fn the_batch_says_what_was_added_together_and_not_the_time(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-batch-number", cx);
    let mut add = |created_at, batch| {
        let mut details = JobDetails::default();
        details.batch = batch;
        let job = JobView {
            id: JobId::new(),
            url: "https://site.test/watch".into(),
            name: "watch".into(),
            dest: None,
            state: JobState::Queued,
            total: None,
            downloaded: 0,
            created_at,
            details,
        };
        screen.change(CoreEvent::Added(job.clone()));
        job
    };
    let together = [add(1000, Some(3)), add(3000, Some(3))];
    let alone = [add(9000, None), add(9050, None)];
    let mut is_held_when_read = |mut job: JobView| {
        job.state = JobState::Paused;
        job.details.awaiting_choice = true;
        let id = job.id;
        screen.change(CoreEvent::Changed(job));
        // The core does not know it, and there is nothing to find out.
        screen.until("the row to wait", |view| view.list.waits(id));
        screen.read(|view| view.choosing.questions.is_held(id))
    };
    let [first, second] = together;
    assert!(is_held_when_read(first), "the other is still to be read");
    assert!(!is_held_when_read(second));
    for job in alone {
        assert!(!is_held_when_read(job));
    }
}

#[gpui::test]
fn what_is_not_ticked_goes_as_with_cancel(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-unticked", cx);
    let mid = screen.server.add_file("/mid.mp4", 120_000, "\"v1\"");
    screen.add_together(&site, &["first", "second", "third"], &[]);
    let (sheet, _) = screen.until_shared(3);
    let ids = ["first", "second", "third"].map(|name| screen.until_waits(name));
    screen.click("preset 1");
    screen.click("video 1");
    let label = sheet.read_with(screen.cx, |sheet, _| sheet.primary_label());
    assert_eq!(label, "Download 2");
    screen.keys("enter");
    screen.until("the row to go", |view| view.list.rows().len() == 2);
    assert_eq!(screen.state(ids[1]), None);
    for id in [ids[0], ids[2]] {
        assert!(screen.file(id) == *mid);
    }

    // Asked for by hand: it goes on waiting.
    screen.write("the next link");
    screen.hand_over("fourth");
    screen.hand_over("fifth");
    let [fourth, fifth] = ["fourth", "fifth"].map(|name| screen.until_waits(name));
    screen.press_banner();
    screen.until_shared(2);
    screen.click("video 0");
    screen.keys("enter");
    screen.file(fifth);
    screen.until("the sheet to close", |view| !view.choosing.is_open());
    assert_eq!(screen.state(fourth), Some("Choose quality"));
    assert_eq!(screen.counted(), Some(1));
}

#[gpui::test]
fn one_that_goes_away_leaves_the_sheet_it_shared(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-gone-of-three", cx);
    screen.add_together(&site, &["first", "second", "third"], &[]);
    let (sheet, _) = screen.until_shared(3);
    let ids = ["first", "second", "third"].map(|name| screen.until_waits(name));
    let core = screen.read_core();
    let remove = |id| wait_for(core.remove(id, false), PATIENCE).unwrap().unwrap();
    let left = |screen: &mut Screen| sheet.read_with(screen.cx, |sheet, _| sheet.videos_named());
    screen.click("video 2");
    remove(ids[1]);
    screen.until("two rows", |view| view.list.rows().len() == 2);
    screen.a_while();
    assert_eq!(left(&mut screen), ["first", "third"]);
    let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    let first = Choice::Items {
        items: vec![0],
        preset: Some(Preset::Best),
    };
    assert_eq!(chosen, Some(first), "the third is still not wanted");
    // The last one has the sheet of a single video.
    remove(ids[0]);
    screen.until("one row", |view| view.list.rows().len() == 1);
    screen.a_while();
    assert_eq!(screen.sheet_title().as_deref(), Some("third"));
    let formats = sheet.read_with(screen.cx, |sheet, _| sheet.formats().len());
    assert_eq!(formats, 3);
    remove(ids[2]);
    screen.until("the sheet to close", |view| !view.choosing.is_open());
}

#[gpui::test]
fn a_video_does_not_wait_in_secret_for_a_slow_file(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-stuck");
    let site = Site::new(&ground.server);
    let mut config = site.config(&ground);
    config.max_active = Some(1);
    let mut screen = open_on(ground, config, cx);
    screen.server.add_file("/slow.bin", 200_000, "\"v1\"");
    // It never gets past its beginning.
    let hour = Duration::from_secs(3600);
    screen.server.set_chunk_delay("/slow.bin", hour);

    screen.add_together(&site, &["first", "slow.bin", "last"], &[]);
    let first = screen.until_waits("first");
    let [_, slow, last] = [0, 1, 2].map(|at| screen.read(|view| view.list.rows()[at].job.id));
    screen.until_state(slow, "Downloading");
    screen.a_while();
    assert_eq!(screen.state(last), Some("Queued"));
    assert_eq!(screen.counted(), Some(1));
    // Not all of them have been read.
    assert!(!screen.read(|view| view.choosing.is_open()));

    let core = screen.read_core();
    wait_for(core.pause(slow), PATIENCE).unwrap().unwrap();
    let (_, names) = screen.until_shared(2);
    assert_eq!(names, ["first", "last"]);
    screen.keys("enter");
    screen.until("them to go on", |view| {
        !view.list.waits(first) && !view.list.waits(last)
    });
}

#[gpui::test]
fn a_double_click_answers_one_sheet_and_not_the_next(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-double-click", cx);
    site.list(vec![screen.server.url_for("/low.mp4")]);
    screen.add_together(&site, &["list-1", "list-2"], &[]);
    screen.until_sheet("A list-1");
    let first = screen.until_waits("list-1");
    let at = screen.place("primary").center();
    screen.click_at(at, 1);
    screen.until("the next sheet", |view| {
        !view.list.waits(first) && view.choosing.is_open()
    });
    // Its Download stands where that of the first stood.
    screen.click_at(at, 2);
    let second = screen.until_waits("list-2");
    screen.until_sheet("A list-2");
    screen.a_while();
    assert_eq!(screen.state(second), Some("Choose quality"));
    // The next press is about this one.
    screen.click_at(at, 1);
    screen.until("it to go on", |view| view.list.get(second).is_none());
}

#[gpui::test]
fn what_the_core_refuses_is_marked_and_another_is_picked(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-refused");
    let site = Site::new(&ground.server);
    let whole = ground.server.add_file("/low.mp4", 60_000, "\"v1\"");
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
    screen.paste("talk");
    let sheet = screen.until_sheet("talk");
    let id = screen.until_waits("talk");
    screen.keys("tab space shift-tab");
    let step_to_stream = |screen: &mut Screen| {
        for _ in 0..8 {
            let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
            if chosen == Some(Choice::Format("stream".into())) {
                return;
            }
            screen.keys("down");
        }
        panic!("the keys never came to it");
    };
    step_to_stream(&mut screen);
    assert!(screen.read(|view| view.choosing.is_asking()));
    screen.keys("enter");
    let end = Instant::now() + PATIENCE;
    while sheet
        .read_with(screen.cx, |sheet, _| sheet.message_text())
        .is_none()
    {
        assert!(Instant::now() < end, "no word of the refusal");
        screen.a_while();
    }
    let said = sheet.read_with(screen.cx, |sheet, _| sheet.message_text());
    assert!(said.unwrap().ends_with("Pick another one."));
    assert_eq!(sheet.read_with(screen.cx, |sheet, _| sheet.chosen()), None);
    assert_eq!(screen.state(id), Some("Choose quality"));
    // The core is asked for the rest again, and what it says chooses nothing
    // either.
    gate.open();
    screen.until_told();
    assert_eq!(sheet.read_with(screen.cx, |sheet, _| sheet.chosen()), None);
    let said = sheet.read_with(screen.cx, |sheet, _| sheet.message_text());
    assert!(said.unwrap().ends_with("Pick another one."));
    screen.keys("down enter");
    assert!(screen.file(id) == *whole);
}

#[gpui::test]
fn a_page_that_cannot_be_read_any_more_fails_in_its_row(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-unread", cx);
    screen.write("the next link");
    screen.hand_over("talk");
    let id = screen.until_waits("talk");
    let ground = screen.quit();
    site.set(|_| Err(ExtractError::NotFound));
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.until_waits("talk");
    screen.click("choose talk");
    screen.until_state(id, "Failed");
    assert_eq!(screen.why(id), "The file isn’t at this link any more.");
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), None);
    assert!(screen.told().is_empty(), "the row says it");

    // It is there again, and Retry asks the page once more.
    let whole = screen.server.url_for("/low.mp4");
    site.offer(vec![format("low", 360, &whole)]);
    screen.click("retry talk");
    assert_eq!(screen.until_waits("talk"), id);
    assert_eq!(screen.counted(), Some(1));
    screen.click("choose talk");
    screen.until_sheet("talk");
    screen.keys("enter");
    let low = screen.server.add_file("/low.mp4", 60_000, "\"v1\"");
    assert!(screen.file(id) == *low);
}

#[gpui::test]
fn no_sheet_opens_for_what_cannot_be_downloaded_at_all(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-protected", cx);
    screen.write("the next link");
    screen.hand_over("talk");
    let id = screen.until_waits("talk");
    let ground = screen.quit();
    // The site has put it under protection since.
    let link = ground.server.url_for("/low.mp4");
    site.set(move |page| {
        let mut info = media(page, vec![format("low", 360, &link)]);
        info.drm = true;
        Ok(Extraction::Media(Box::new(info)))
    });
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.until_waits("talk");
    screen.click("choose talk");
    screen.until_state(id, "Failed");
    let sentence = "This video is DRM-protected and can’t be downloaded.";
    assert_eq!(screen.why(id), sentence);
    assert!(!screen.read(|view| view.choosing.is_open()));

    // The core has it so as well, for the tray, the next start and others.
    let in_core = |screen: &mut Screen| {
        let jobs = wait_for(screen.read_core().list(), PATIENCE);
        let jobs = jobs.unwrap().unwrap();
        let job = jobs.into_iter().find(|job| job.id == id).unwrap();
        assert!(matches!(job.state, JobState::Failed { .. }), "{job:?}");
        (job.details.failure, job.details.awaiting_choice)
    };
    assert_eq!(in_core(&mut screen), (Some(FailureKind::Drm), false));
    let ground = screen.quit();
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.until_state(id, "Failed");
    assert_eq!(in_core(&mut screen), (Some(FailureKind::Drm), false));
    assert_eq!(screen.why(id), sentence);

    // Retry has the page read once more.
    let whole = screen.server.url_for("/low.mp4");
    site.offer(vec![format("low", 360, &whole)]);
    screen.click("retry talk");
    assert_eq!(screen.until_waits("talk"), id);
}

#[gpui::test]
fn streams_that_all_turn_out_protected_fail_in_their_row(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-protected-streams");
    let stream = |id: &str, kind| {
        let path = format!("/{id}.m3u8");
        ground.server.add_body(&path, PROTECTED.into(), "\"v1\"");
        Format {
            kind,
            protocol: Protocol::Hls,
            height: (kind != FormatKind::AudioOnly).then_some(720),
            ..format(id, 720, &ground.server.url_for(&path))
        }
    };
    let kinds = [
        ("sounds", FormatKind::AudioOnly),
        ("pictures", FormatKind::VideoOnly),
        ("videos", FormatKind::Muxed),
    ];
    let pages = kinds.map(|(name, kind)| (name, ["low", "high"].map(|id| stream(id, kind))));
    let site = Site::with(Vec::new());
    let mut config = site.config(&ground);
    config.media = None;
    let mut screen = open_on(ground, config, cx);
    for (name, formats) in pages {
        // The page itself says nothing of it.
        site.offer(formats.into());
        let id = screen.hand_over(name);
        screen.until_state(id, "Failed");
        let sentence = "This video is DRM-protected and can’t be downloaded.";
        assert_eq!(screen.why(id), sentence, "{name}");
        assert!(!screen.read(|view| view.choosing.is_open()), "{name}");
    }
}

#[gpui::test]
fn a_file_beside_a_stream_on_a_dead_server_can_be_chosen(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-dead-stream");
    let stream = Format {
        protocol: Protocol::Hls,
        ..format("high", 1080, &dead_link("/high.m3u8"))
    };
    let low = ground.server.add_file("/low.mp4", 60_000, "\"v1\"");
    let file = format("low", 360, &ground.server.url_for("/low.mp4"));
    let site = Site::with(vec![stream, file]);
    let mut config = site.config(&ground);
    // What the app itself takes streams with. It asks the server once.
    config.media = None;
    config.net.retry.max_attempts = 1;
    let mut screen = open_on(ground, config, cx);

    screen.paste("talk");
    let id = screen.until_waits("talk");
    let sheet = screen.until_sheet("talk");
    assert_eq!(screen.state(id), Some("Choose quality"));
    // The best is the stream, so the next preset down is chosen: the file.
    let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    assert_eq!(chosen, Some(Choice::Preset(Preset::UpTo(720))));
    let facts = sheet.read_with(screen.cx, |sheet, _| sheet.facts());
    assert_eq!(facts[1], "360p · MP4");
    screen.keys("tab space shift-tab");
    screen.keys("down down down down down down down");
    let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    assert_eq!(chosen, Some(Choice::Format("low".into())));
    screen.keys("enter");
    assert!(screen.file(id) == *low);
}

#[gpui::test]
fn every_quality_of_a_manifest_can_be_chosen(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-manifest");
    let site = Site::with(film(&ground.server, [1080, 720]).into());
    let mut config = site.config(&ground);
    // What the app itself makes files of streams with.
    config.media = None;
    let mut screen = open_on(ground, config, cx);
    let state = screen.server.state.clone();
    let asked = |piece: &str| state.requests_to(piece).len();

    for (video, keys, preset, ext) in [
        ("sound", "down down down", Preset::Audio, "m4a"),
        ("small", "down", Preset::UpTo(720), "mp4"),
    ] {
        screen.paste(video);
        let sheet = screen.until_sheet(video);
        let id = screen.until_waits(video);
        screen.until_told();
        let (offered, facts) =
            sheet.read_with(screen.cx, |sheet, _| (sheet.offered(), sheet.facts()));
        assert_eq!(offered.len(), 4, "{offered:?}");
        assert_eq!(facts, ["1080p · MP4", "720p · MP4", "1080p · MP4", "M4A"]);
        screen.keys(keys);
        let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
        assert_eq!(chosen, Some(Choice::Preset(preset)));
        assert_eq!(asked("/1-1.m4s"), 0, "the smaller picture");
        screen.keys("enter");
        assert!(!screen.file(id).is_empty());
        let file = screen.read(|view| view.list.get(id).unwrap().job.dest.clone().unwrap());
        assert_eq!(file.extension().unwrap(), ext);
    }
    let pieces = ["/0-1.m4s", "/1-1.m4s", "/2-1.m4s"].map(asked);
    assert_eq!(pieces, [0, 1, 2], "the best, the smaller, and the sound");
}

#[gpui::test]
fn a_server_that_does_not_answer_is_waited_for_once(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-asked-once");
    let page = Page::new("/high.m3u8", "text/plain", "busy").with_status(503);
    let busy = ground.runtime.block_on(serve_pages_logged(vec![page]));
    let stream = Format {
        protocol: Protocol::Hls,
        ..format(
            "high",
            1080,
            &Url::parse(&format!("{}/high.m3u8", busy.base)).unwrap(),
        )
    };
    let file = format("low", 360, &ground.server.url_for("/low.mp4"));
    let site = Site::with(vec![stream, file]);
    let mut config = site.config(&ground);
    config.media = None;
    config.net.retry.max_attempts = 1;
    let mut screen = open_on(ground, config, cx);
    let asked = || busy.requests_to("/high.m3u8").len();

    // For a sheet that opens by itself.
    screen.paste("talk");
    screen.until_sheet("talk");
    screen.until_told();
    // Once before it, and once more while it is open.
    assert_eq!(asked(), 2);
    screen.keys("escape");
    screen.until("the row to go", |view| view.list.rows().is_empty());

    // And for one that somebody opens from the row.
    screen.write("the next link");
    screen.hand_over("later");
    let id = screen.until_waits("later");
    assert_eq!(asked(), 3);
    screen.click("choose later");
    screen.until_sheet("later");
    screen.until_told();
    assert_eq!(asked(), 4);
    screen.keys("escape");
    screen.until("the sheet to close", |view| !view.choosing.is_open());
    // Whoever comes back to it wants to know whether it answers by now.
    assert_eq!(screen.state(id), Some("Choose quality"));
    screen.click("choose later");
    screen.until_sheet("later");
    screen.until_told();
    assert_eq!(asked(), 6);
}

#[gpui::test]
fn the_banner_tells_that_the_pages_are_being_read(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-slow-next", cx);
    screen.write("the next link");
    let names = ["first", "second", "third"];
    for video in names {
        screen.hand_over(video);
        screen.until_waits(video);
    }
    // Afterwards nobody remembers what the pages offered.
    let ground = screen.quit();
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    let [first, second, third] = names.map(|name| screen.until_waits(name));
    site.silence(&["second", "third"]);
    screen.press_banner();
    screen.until("the first to be read", |view| {
        !view.choosing.is_reading(first)
    });
    screen.a_while();
    // They are to share a sheet, so it waits for all of them.
    assert!(!screen.read(|view| view.choosing.is_open()));
    let banner = screen.read(|view| view.waiting_banner().map(|now| (now.count, now.is_busy)));
    assert_eq!(banner, Some((3, true)));
    assert!(screen.read(|view| view.choosing.is_reading(second)));
    // One that goes away meanwhile is not waited for, nor asked about.
    let core = screen.read_core();
    wait_for(core.remove(second, false), PATIENCE)
        .unwrap()
        .unwrap();
    screen.until("the row to go", |view| view.list.rows().len() == 2);
    site.silence(&[]);
    let (_, shared) = screen.until_shared(2);
    assert_eq!(shared, ["first", "third"]);
    assert_eq!(screen.counted(), None);
    screen.keys("enter");
    screen.until("them to go on", |view| {
        !view.list.waits(first) && !view.list.waits(third)
    });
}

#[gpui::test]
fn a_manifest_beside_a_stream_on_a_dead_server_can_be_chosen(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-dead-beside-manifest");
    let mut formats = vec![Format {
        protocol: Protocol::Hls,
        ..format("high", 1080, &dead_link("/high.m3u8"))
    }];
    formats.extend(film(&ground.server, [720, 360]));
    let site = Site::with(formats);
    let mut config = site.config(&ground);
    config.media = None;
    config.net.retry.max_attempts = 1;
    let mut screen = open_on(ground, config, cx);
    screen.paste("talk");
    let sheet = screen.until_sheet("talk");
    let id = screen.until_waits("talk");
    screen.until_told();
    // The most compatible is the stream as well.
    let offered = sheet.read_with(screen.cx, |sheet, _| sheet.offered());
    assert_eq!(offered, [Preset::UpTo(720), Preset::Audio]);
    let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    assert_eq!(chosen, Some(Choice::Preset(Preset::UpTo(720))));
    screen.keys("enter");
    assert!(!screen.file(id).is_empty());
    let state = &screen.server.state;
    let pieces = ["/0-1.m4s", "/1-1.m4s", "/2-1.m4s"].map(|piece| state.requests_to(piece).len());
    assert_eq!(pieces, [1, 0, 1]);
}

#[gpui::test]
fn a_manifest_on_a_dead_server_fails_in_its_row(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-dead-manifest");
    let mut formats = film(&ground.server, [1080, 720]);
    let gone = dead_link("/film.mpd");
    for format in &mut formats {
        format.url = gone.clone();
    }
    let site = Site::with(formats.into());
    let mut config = site.config(&ground);
    config.media = None;
    config.net.retry.max_attempts = 1;
    let mut screen = open_on(ground, config, cx);
    let id = screen.hand_over("talk");
    // Three formats, and one server that was asked for all of them.
    screen.until_state(id, "Failed");
    let sentence = "Can’t reach 127.0.0.1. Check the connection, then retry.";
    assert_eq!(screen.why(id), sentence);
    assert!(!screen.read(|view| view.choosing.is_open()));
}

#[gpui::test]
fn a_list_waits_until_somebody_says_what_of_it(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-list", cx);
    let paths = ["/one.bin", "/two.bin", "/three.bin"];
    let bodies = paths.map(|path| screen.server.add_file(path, 40_000 + path.len(), "\"v1\""));
    site.list(paths.map(|path| screen.server.url_for(path)).to_vec());

    screen.write("the next link");
    screen.hand_over("list");
    let list = screen.until_waits("list");
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), Some(1));
    for path in paths {
        assert!(screen.server.state.requests_to(path).is_empty(), "{path}");
    }

    screen.click("choose A list");
    let sheet = screen.until_sheet("A list");
    let (heading, selected) =
        sheet.read_with(screen.cx, |sheet, _| (sheet.heading(), sheet.selected()));
    assert_eq!(heading.1, "3 videos · 127.0.0.1");
    assert_eq!(selected, "3 of 3 selected");
    screen.click("video 1");
    screen.keys("enter");
    screen.until("two downloads", |view| {
        view.list.rows().len() == 2 && view.list.get(list).is_none()
    });
    for (at, body) in [&bodies[0], &bodies[2]].into_iter().enumerate() {
        let id = screen.read(|view| view.list.rows()[at].job.id);
        assert!(screen.file(id) == **body);
    }
    assert!(screen.server.state.requests_to(paths[1]).is_empty());
    assert_eq!(screen.counted(), None);
    assert_eq!(screen.typed(), "the next link");
}

#[gpui::test]
fn a_shared_folder_asks_for_files_and_no_quality(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-files", cx);
    let paths = ["/a/talk.zip", "/b/talk.zip", "/b/notes.pdf"];
    let bodies = paths.map(|path| screen.server.add_file(path, 40_000 + path.len(), "\"v1\""));
    site.list(paths.map(|path| screen.server.url_for(path)).to_vec());

    screen.hand_over("list");
    let list = screen.until_waits("list");
    let sheet = screen.until_sheet("A list");
    let (heading, named, presets) = sheet.read_with(screen.cx, |sheet, _| {
        (sheet.heading(), sheet.videos_named(), sheet.offered())
    });
    assert_eq!(heading.1, "3 files · 127.0.0.1");
    assert_eq!(named, ["a/talk.zip", "b/talk.zip", "notes.pdf"]);
    assert_eq!(presets, []);
    // Not the second.
    screen.keys("down down space enter");
    screen.until("two downloads", |view| {
        view.list.rows().len() == 2 && view.list.get(list).is_none()
    });
    for (at, body) in [&bodies[0], &bodies[2]].into_iter().enumerate() {
        let id = screen.read(|view| view.list.rows()[at].job.id);
        assert!(screen.file(id) == **body);
    }
    assert!(screen.server.state.requests_to(paths[1]).is_empty());
}

/// The names in the list, the newest at the top.
fn listed(screen: &mut Screen) -> Vec<String> {
    let name = |view: &MainView, id| view.list.get(id).unwrap().name().into_owned();
    screen.read(|view| {
        let order = view.order().into_iter();
        order.map(|id| name(view, id)).collect()
    })
}

#[gpui::test]
fn the_items_of_a_list_stand_where_its_link_did(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-list-place", cx);
    let file = |screen: &Screen, name: &str| {
        let path = format!("/{name}.bin");
        screen.server.add_file(&path, 4_000, "\"v1\"");
        screen.server.url_for(&path)
    };
    // The second of them is a list itself.
    let outer = vec![
        file(&screen, "one"),
        screen.server.url_for("/watch/inner"),
        file(&screen, "four"),
    ];
    let inner = vec![file(&screen, "two"), file(&screen, "three")];
    site.set(move |page| {
        let links = match page.path() {
            "/watch/list" => &outer,
            _ => &inner,
        };
        let entry = |url: &Url| PlaylistEntry::link(url.clone());
        Ok(Extraction::Playlist(Playlist {
            extractor: "testsite".into(),
            id: "list".into(),
            title: None,
            webpage_url: page.clone(),
            entries: links.iter().map(entry).collect(),
            left_out: vec![],
        }))
    });
    // Its page answers only after another link was added.
    site.silence(&["list", "inner"]);
    let core = screen.read_core();
    let add = |link: Url| wait_for(core.add(AddRequest::new(link)), PATIENCE).unwrap();
    add(file(&screen, "before")).unwrap();
    screen.hand_over("list");
    add(file(&screen, "after")).unwrap();
    screen.until("the three links", |view| view.list.rows().len() == 3);
    site.silence(&["inner"]);
    screen.until_some_sheet();
    screen.keys("enter");
    // The inner one asks nothing: it has its answer from the outer.
    screen.until("the outer list", |view| view.list.rows().len() == 5);
    let shown = ["after.bin", "four.bin", "inner", "one.bin", "before.bin"];
    assert_eq!(listed(&mut screen), shown);
    site.silence(&[]);
    screen.until("the inner list", |view| view.list.rows().len() == 6);
    let shown = [
        "after.bin",
        "four.bin",
        "three.bin",
        "two.bin",
        "one.bin",
        "before.bin",
    ];
    assert_eq!(listed(&mut screen), shown);

    // As after a restart.
    drop(core);
    let ground = screen.quit();
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.until("the list", |view| view.list.rows().len() == 6);
    assert_eq!(listed(&mut screen), shown);
}

#[gpui::test]
fn a_list_and_videos_added_together_have_a_sheet_each(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-list-and-video", cx);
    site.list(vec![
        screen.server.url_for("/watch/its-first"),
        screen.server.url_for("/watch/its-second"),
    ]);
    screen.add_together(&site, &["list", "alone", "other"], &["its"]);
    // In the order they were added.
    screen.until_sheet("A list");
    screen.keys("enter");
    screen.until("the next sheet", |view| {
        view.list.rows().len() == 4 && view.choosing.is_open()
    });
    let (_, names) = screen.until_shared(2);
    assert_eq!(names, ["alone", "other"]);
    screen.keys("escape");
    screen.until("the rows to go", |view| view.list.rows().len() == 2);
    // Those of the list have their answer.
    site.silence(&[]);
    screen.until("the list to be done", |view| {
        view.list.rows().iter().all(|row| row.is_done())
    });
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), None);
}

#[gpui::test]
fn a_list_that_is_too_long_is_made_shorter_in_the_sheet(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-too-long", cx);
    let body = screen.server.add_file("/0.bin", 40_000, "\"v1\"");
    // One more than the core makes downloads of.
    let link = |n: usize| screen.server.url_for(&format!("/{n}.bin"));
    site.list((0..10_001).map(link).collect());
    screen.paste("list");
    let sheet = screen.until_sheet("A list");
    let id = screen.until_waits("list");
    let look = |screen: &mut Screen| {
        sheet.read_with(screen.cx, |sheet, _| {
            (sheet.primary_label(), sheet.message_text())
        })
    };
    assert_eq!(look(&mut screen), ("Download 10,001".to_owned(), None));
    screen.keys("enter");
    let end = Instant::now() + PATIENCE;
    while look(&mut screen).1.is_none() {
        assert!(Instant::now() < end, "no word of the refusal");
        screen.a_while();
    }
    let text = "One link can become 10,000 downloads at most. Untick some of these.";
    assert_eq!(look(&mut screen).1.as_deref(), Some(text));
    assert_eq!(screen.state(id), Some("Choose quality"));

    // None of them, and then the first.
    screen.keys("tab space");
    assert_eq!(look(&mut screen), ("Download".to_owned(), None));
    screen.keys("down space enter");
    screen.until("the one of the list", |view| {
        view.list.rows().len() == 1 && view.list.get(id).is_none()
    });
    let one = screen.read(|view| view.list.rows()[0].job.id);
    assert!(screen.file(one) == *body);
}

#[gpui::test]
fn a_list_with_nothing_to_be_had_fails_in_its_row(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-list-protected", cx);
    let link = screen.server.url_for("/low.mp4");
    let count = AtomicUsize::new(1);
    site.set(move |page| {
        let mut film = media(page, vec![format("low", 360, &link)]);
        film.drm = true;
        let film = PlaylistEntry::Media(Box::new(film));
        Ok(Extraction::Playlist(Playlist {
            extractor: "testsite".into(),
            id: "list".into(),
            title: Some("Films".into()),
            webpage_url: page.clone(),
            entries: vec![film; count.fetch_add(1, Ordering::SeqCst)],
            left_out: vec![],
        }))
    });
    for name in ["one", "two"] {
        let id = screen.hand_over(name);
        screen.until_state(id, "Failed");
        let sentence = "This video is DRM-protected and can’t be downloaded.";
        assert_eq!(screen.why(id), sentence);
        assert!(!screen.read(|view| view.choosing.is_open()));
    }
}

#[gpui::test]
fn what_led_to_a_video_and_is_a_file_now_just_downloads(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-now-a-file", cx);
    screen.write("the next link");
    screen.hand_over("talk");
    let id = screen.until_waits("talk");
    let ground = screen.quit();
    let body = ground.server.add_file("/report.pdf", 50_000, "\"v1\"");
    let link = ground.server.url_for("/report.pdf");
    site.set(move |page| {
        let file = FileInfo::new("testsite", "report.pdf", link.clone(), page.clone());
        Ok(Extraction::File(Box::new(file)))
    });
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.until_waits("talk");
    screen.click("choose talk");
    assert!(screen.file(id) == *body);
    assert!(!screen.read(|view| view.choosing.is_open()));
}

#[gpui::test]
fn a_sheet_goes_when_its_download_does(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-gone", cx);
    screen.paste("talk");
    screen.until_sheet("talk");
    let id = screen.until_waits("talk");
    let core = screen.read_core();
    wait_for(core.remove(id, false), PATIENCE).unwrap().unwrap();
    screen.until("the sheet to close", |view| !view.choosing.is_open());
    assert!(screen.field_has_focus());
}

#[gpui::test]
fn the_sheet_fits_every_window_and_needs_no_mouse(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-sizes", cx);
    let sizes = [WINDOW_MIN, WINDOW_DEFAULT];
    let looks = [ThemeChoice::Dark, ThemeChoice::Light];
    for (width, height) in sizes {
        for theme in looks {
            screen.cx.simulate_resize(size(px(width), px(height)));
            screen.cx.update(|window, cx| {
                cx.set_global(theme.theme(window.appearance()));
                window.refresh();
            });
            screen.paste("talk");
            let sheet = screen.until_sheet("talk");
            let id = screen.until_waits("talk");
            screen.a_while();
            let inside = |screen: &mut Screen, name| {
                let part = screen.place(name);
                assert!(
                    part.left() >= px(0.)
                        && part.top() >= px(0.)
                        && part.right() <= px(width)
                        && part.bottom() <= px(height),
                    "{name} in {width} x {height}: {part:?}"
                );
                part
            };
            let sheet_box = inside(&mut screen, "sheet");
            assert_eq!(sheet_box.top(), px(SHEET_TOP));
            assert_eq!(sheet_box.size.width, px(SHEET_W));
            let header = inside(&mut screen, "header");
            let body = inside(&mut screen, "body");
            let footer = inside(&mut screen, "footer");
            assert!(header.bottom() <= body.top() && body.bottom() <= footer.top());
            assert!(footer.bottom() <= sheet_box.bottom());
            let download = inside(&mut screen, "primary");
            assert!(download.top() > footer.top() && download.bottom() < footer.bottom());
            // Every preset is in sight without scrolling.
            assert!(screen.place("preset 3").bottom() <= body.bottom());

            // The quality, the table's button, the box, the folder's, Cancel
            // and Download, one after the other, and round again either way.
            let mut stops = vec![screen.focused()];
            for _ in 1..6 {
                screen.keys("tab");
                let now = screen.focused();
                assert!(!stops.contains(&now), "a new stop each time");
                stops.push(now);
            }
            screen.keys("tab");
            assert_eq!(screen.focused(), stops[0]);
            screen.keys("shift-tab");
            assert_eq!(screen.focused(), stops[5]);
            screen.keys("tab");

            // The table, and down to its last row, which comes into sight.
            screen.keys("tab space shift-tab");
            screen.keys("down down down down down down down");
            let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
            assert_eq!(chosen, Some(Choice::Format("low".into())));
            let (body, row) = (screen.place("body"), screen.place("format 2"));
            assert!(
                row.top() >= body.top() && row.bottom() <= body.bottom(),
                "{row:?} in {body:?}"
            );
            // Escape goes back, from wherever the focus is.
            screen.keys("tab tab escape");
            screen.until("the row to go", |view| view.list.get(id).is_none());
            assert!(screen.field_has_focus());
        }
    }
}

#[gpui::test]
fn a_shared_sheet_keeps_its_ticks_when_the_pages_are_read_again(cx: &mut TestAppContext) {
    let (mut screen, site) = open_site("choose-shared-again", cx);
    let mid = screen.server.add_file("/mid.mp4", 120_000, "\"v1\"");
    screen.add_together(&site, &["first", "second", "third"], &[]);
    let (sheet, names) = screen.until_shared(3);
    let ids = ["first", "second", "third"].map(|name| screen.until_waits(name));
    screen.click("preset 1");
    screen.click("video 1");
    let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    let before = sheet.update(screen.cx, |sheet, cx| {
        sheet.set_message(Some(Message::Expired), cx);
        sheet.since()
    });
    screen.a_while();
    let look = |screen: &mut Screen| {
        sheet.read_with(screen.cx, |sheet, _| {
            (sheet.primary_label(), sheet.message_text())
        })
    };
    let said = "Some links have expired. Their pages have to be read again.";
    assert_eq!(look(&mut screen), ("Read again".into(), Some(said.into())));
    screen.keys("enter");
    let end = Instant::now() + PATIENCE;
    while sheet.read_with(screen.cx, |sheet, _| sheet.since()) == before {
        assert!(Instant::now() < end, "the pages were not read");
        screen.a_while();
    }
    screen.until_some_sheet();
    assert_eq!(look(&mut screen), ("Download 2".into(), None));
    assert_eq!(
        sheet.read_with(screen.cx, |sheet, _| sheet.videos_named()),
        names
    );
    assert_eq!(
        sheet.read_with(screen.cx, |sheet, _| sheet.chosen()),
        chosen
    );
    screen.keys("enter");
    for id in [ids[0], ids[2]] {
        assert!(screen.file(id) == *mid);
    }
    screen.until("the other to go", |view| view.list.rows().len() == 2);
}

/// As [`the_sheet_fits_every_window_and_needs_no_mouse`], for a sheet that
/// several links share.
#[gpui::test]
fn a_shared_sheet_fits_the_smallest_window_and_needs_no_mouse(cx: &mut TestAppContext) {
    const NAMES: [&str; 12] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
    let (mut screen, site) = open_site("choose-shared-size", cx);
    let (width, height) = WINDOW_MIN;
    assert_eq!((width, height), (720., 480.));
    screen.cx.simulate_resize(size(px(width), px(height)));
    for theme in [ThemeChoice::Dark, ThemeChoice::Light] {
        screen.cx.update(|window, cx| {
            cx.set_global(theme.theme(window.appearance()));
            window.refresh();
        });
        screen.add_together(&site, &NAMES, &[]);
        let (sheet, _) = screen.until_shared(NAMES.len());
        screen.a_while();
        let sheet_box = screen.place("sheet");
        let [header, body, footer] = ["header", "body", "footer"].map(|name| screen.place(name));
        assert!(sheet_box.top() >= px(0.) && sheet_box.bottom() <= px(height));
        assert!(header.bottom() <= body.top() && body.bottom() <= footer.top());
        assert!(footer.bottom() <= sheet_box.bottom());
        let download = screen.place("primary");
        assert!(download.top() > footer.top() && download.bottom() < footer.bottom());
        assert!(screen.place("preset 3").bottom() <= body.bottom());

        // The quality, the videos, the box, the folder's button, Cancel and
        // Download, and round again.
        let mut stops = vec![screen.focused()];
        for _ in 1..6 {
            screen.keys("tab");
            let now = screen.focused();
            assert!(!stops.contains(&now), "a new stop each time");
            stops.push(now);
        }
        screen.keys("tab");
        assert_eq!(screen.focused(), stops[0]);
        screen.keys("shift-tab");
        assert_eq!(screen.focused(), stops[5]);
        screen.keys("tab");

        // Another quality; then every row of the list, one after the other,
        // each in sight when its turn comes.
        screen.keys("down");
        let label = |screen: &mut Screen| {
            sheet.read_with(screen.cx, |sheet, _| {
                (sheet.primary_label(), sheet.selected())
            })
        };
        screen.keys("tab space");
        let none = ("Download".to_owned(), "0 of 12 selected".to_owned());
        assert_eq!(label(&mut screen), none);
        let rows = [
            "video 0", "video 1", "video 2", "video 3", "video 4", "video 5", "video 6", "video 7",
            "video 8", "video 9", "video 10", "video 11",
        ];
        for row in rows {
            screen.keys("down space");
            let (body, row) = (screen.place("body"), screen.place(row));
            assert!(
                row.top() >= body.top() && row.bottom() <= body.bottom(),
                "{row:?} in {body:?}"
            );
        }
        let every = ("Download 12".to_owned(), "12 of 12 selected".to_owned());
        assert_eq!(label(&mut screen), every);
        let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
        let all = Choice::Items {
            items: (0..12).collect(),
            preset: Some(Preset::UpTo(720)),
        };
        assert_eq!(chosen, Some(all));
        // Cancel, by its button.
        screen.keys("tab tab tab space");
        screen.until("the rows to go", |view| {
            view.list.rows().is_empty() && !view.choosing.is_open()
        });
    }
}

#[gpui::test]
fn space_presses_the_button_that_has_the_focus(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_site("choose-space", cx);
    // Download is the last stop, and Cancel the one before.
    for (keys, goes_on) in [
        ("shift-tab space", true),
        ("shift-tab shift-tab space", false),
    ] {
        screen.paste("talk");
        screen.until_sheet("talk");
        let id = screen.until_waits("talk");
        screen.keys(keys);
        screen.until("an answer", |view| !view.list.waits(id));
        if goes_on {
            screen.file(id);
        } else {
            screen.until("the row to go", |view| view.list.get(id).is_none());
        }
        screen.until("the sheet to close", |view| !view.choosing.is_open());
    }
}

/// A real page and the extractor that reads any page, with nothing made up.
#[gpui::test]
fn a_page_with_three_qualities_gives_the_lowest_when_it_is_chosen(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-page");
    let files = QUALITIES.map(|(id, _, len)| {
        let path = format!("/{id}.mp4");
        let body = ground.server.add_file(&path, len, "\"v1\"");
        (path, body)
    });
    let sources = QUALITIES.map(|(id, height, _)| {
        let link = ground.server.url_for(&format!("/{id}.mp4"));
        format!("<source src=\"{link}\" type=\"video/mp4\" label=\"{height}p\">")
    });
    let page = format!(
        "<html><head><title>A talk</title></head><body><video>{}</video></body></html>",
        sources.concat()
    );
    let page = Page::new("/talk.html", "text/html", page);
    let pages = ground.runtime.block_on(serve_pages_logged(vec![page]));
    let config = CoreConfig::new(&ground.folders.0.downloads);
    let mut screen = open_on(ground, config, cx);
    screen.paste_link(&format!("{}/talk.html", pages.base));
    let sheet = screen.until_sheet("A talk");
    let id = screen.read(|view| view.list.rows()[0].job.id);
    let name = screen.read(|view| view.list.rows()[0].name().into_owned());
    assert_eq!(name, "A talk", "not that of the page");
    let facts = sheet.read_with(screen.cx, |sheet, _| sheet.facts());
    assert_eq!(facts, ["1080p · MP4", "720p · MP4", "1080p · MP4", ""]);

    screen.keys("tab space shift-tab");
    screen.keys("down down down down down down down");
    let chosen = sheet.read_with(screen.cx, |sheet, _| sheet.chosen());
    assert!(matches!(chosen, Some(Choice::Format(_))), "{chosen:?}");
    screen.keys("enter");
    let [(_, low), others @ ..] = files;
    assert!(screen.file(id) == *low);
    // Each time the page is read, the best one is asked whether it is there, for
    // its first byte. Nothing else is asked of it, and nothing of the other.
    let reads = pages.requests_to("/talk.html").len();
    for ((other, _), looks) in others.into_iter().zip([0, reads]) {
        let asked = screen.server.state.requests_to(&other);
        assert_eq!(asked.len(), looks, "{other}");
        let mut ranges = asked.iter().map(|request| request.header("range"));
        assert!(ranges.all(|range| range == Some("bytes=0-0")), "{other}");
    }
}

/// A page that says nothing of its files, which are called the same.
#[gpui::test]
fn a_file_is_chosen_by_its_folder_where_nothing_else_tells(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-folder");
    let folders = ["one", "two", "three"];
    let paths = folders.map(|folder| format!("/{folder}/talk.mp4"));
    let files = paths.each_ref().map(|path| {
        let len = 50_000 + path.len();
        ground.server.add_file(path, len, "\"v1\"")
    });
    let sources = paths.each_ref().map(|path| {
        let link = ground.server.url_for(path);
        format!("<source src=\"{link}\" type=\"video/mp4\">")
    });
    let page = format!(
        "<html><head><title>A talk</title></head><body><video>{}</video></body></html>",
        sources.concat()
    );
    let page = Page::new("/talk.html", "text/html", page);
    let base = ground.runtime.block_on(serve_pages(vec![page]));
    let config = CoreConfig::new(&ground.folders.0.downloads);
    let mut screen = open_on(ground, config, cx);
    screen.paste_link(&format!("{base}/talk.html"));
    let sheet = screen.until_sheet("A talk");
    let id = screen.read(|view| view.list.rows()[0].job.id);
    let formats = sheet.read_with(screen.cx, |sheet, _| sheet.formats());
    assert_eq!(formats, ["one/talk.mp4", "two/talk.mp4", "three/talk.mp4"]);
    screen.keys("tab space");
    screen.click("format 1");
    screen.keys("enter");
    assert!(screen.file(id) == *files[1]);
}

/// The same with five videos on one page.
#[gpui::test]
fn a_page_with_five_videos_becomes_the_three_that_are_ticked(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-page-of-five");
    let names = ["Dawn", "Morning", "Noon", "Evening", "Midnight"];
    let paths = names.map(|name| format!("/{name}.mp4"));
    let files = paths.each_ref().map(|path| {
        let len = 50_000 + 100 * path.len();
        ground.server.add_file(path, len, "\"v1\"")
    });
    let videos = names.map(|name| {
        let link = ground.server.url_for(&format!("/{name}.mp4"));
        format!("<h2>{name}</h2><video src=\"{link}\" title=\"{name}\"></video>")
    });
    let page = format!(
        "<html><head><title>A day</title></head><body>{}</body></html>",
        videos.concat()
    );
    let page = Page::new("/day.html", "text/html", page);
    let base = ground.runtime.block_on(serve_pages(vec![page]));
    let config = CoreConfig::new(&ground.folders.0.downloads);
    let mut screen = open_on(ground, config, cx);
    screen.paste_link(&format!("{base}/day.html"));
    let sheet = screen.until_sheet("A day");
    let (listed, heading) = sheet.read_with(screen.cx, |sheet, _| {
        (sheet.videos_named(), sheet.heading().1)
    });
    assert_eq!(listed, names);
    assert_eq!(heading, "5 videos · 127.0.0.1");
    assert_eq!(screen.read(|view| view.list.rows().len()), 1);

    // One with the mouse and one with the keyboard.
    screen.click("video 1");
    screen.keys("end space");
    let (label, selected) = sheet.read_with(screen.cx, |sheet, _| {
        (sheet.primary_label(), sheet.selected())
    });
    assert_eq!((&*label, &*selected), ("Download 3", "3 of 5 selected"));
    screen.keys("enter");
    screen.until("three downloads", |view| view.list.rows().len() == 3);
    for (at, ticked) in [0, 2, 3].into_iter().enumerate() {
        let id = screen.read(|view| view.list.rows()[at].job.id);
        assert!(screen.file(id) == *files[ticked], "{}", names[ticked]);
    }
    for not_ticked in [1, 4] {
        let asked = screen.server.state.requests_to(&paths[not_ticked]);
        assert!(asked.is_empty(), "{}", names[not_ticked]);
    }
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.counted(), None);
    assert_eq!(screen.read(|view| view.list.rows().len()), 3);
}

/// Two real pages, and one of a site whose picture is a stream that nothing
/// here can take. Its sound is a file.
#[gpui::test]
fn links_pasted_together_get_one_quality_and_one_that_is_refused_stays(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-three-pages");
    let heights = [("sea", [360, 720, 1080]), ("stars", [240, 480, 1440])];
    let mut files = Vec::new();
    let mut pages = Vec::new();
    for (name, heights) in heights {
        let sources = heights.map(|height| {
            let path = format!("/{name}-{height}.mp4");
            let body = ground.server.add_file(&path, 40_000 + height, "\"v1\"");
            files.push((path.clone(), body));
            let link = ground.server.url_for(&path);
            format!("<source src=\"{link}\" type=\"video/mp4\" label=\"{height}p\">")
        });
        let page = format!(
            "<html><head><title>The {name}</title></head><body><video>{}</video></body></html>",
            sources.concat()
        );
        pages.push(Page::new(&format!("/{name}.html"), "text/html", page));
    }
    let base = ground.runtime.block_on(serve_pages(pages));
    let sound = ground.server.add_file("/sound.m4a", 30_000, "\"v1\"");
    let site = Site::with(sound_beside_a_stream(&ground.server).into());
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    let talk = screen.server.url_for("/watch/talk");
    // No page is read before the window knows of all three.
    site.silence(&[""]);
    screen.paste_link(&format!("{base}/sea.html\n{talk}\n{base}/stars.html"));
    screen.until("three rows", |view| view.list.rows().len() == 3);
    site.silence(&[]);
    let (sheet, names) = screen.until_shared(3);
    assert_eq!(names, ["The sea", "talk", "The stars"]);
    let ids = [0, 1, 2].map(|at| screen.read(|view| view.list.rows()[at].job.id));

    screen.keys("down enter");
    // Two go on, each with the best that fits.
    let sent = |path: &str| &files.iter().find(|file| file.0 == path).unwrap().1;
    assert!(screen.file(ids[0]) == **sent("/sea-720.mp4"));
    assert!(screen.file(ids[2]) == **sent("/stars-480.mp4"));
    // The third stays, in a sheet of its own by now, and in its row.
    let end = Instant::now() + PATIENCE;
    let said = loop {
        let said = sheet.read_with(screen.cx, |sheet, _| sheet.message_text());
        if let Some(said) = said {
            break said;
        }
        assert!(Instant::now() < end, "no word of the refusal");
        screen.a_while();
    };
    assert!(said.ends_with("Pick another one."), "{said}");
    assert_eq!(screen.sheet_title().as_deref(), Some("talk"));
    assert_eq!(screen.state(ids[1]), Some("Choose quality"));
    let (chosen, offered) =
        sheet.read_with(screen.cx, |sheet, _| (sheet.chosen(), sheet.offered()));
    assert_eq!(chosen, None);
    assert!(!offered.contains(&Preset::UpTo(720)), "{offered:?}");
    // It is another sheet than the one that was answered.
    screen.until_some_sheet();
    screen.click("preset 3");
    screen.keys("enter");
    assert!(screen.file(ids[1]) == *sound);
    screen.until("the sheet to close", |view| !view.choosing.is_open());
    assert_eq!(screen.read(|view| view.list.rows().len()), 3);
}

/// What can be had of it here is the sound alone.
fn sound_beside_a_stream(server: &Server) -> [Format; 2] {
    let stream = Format {
        protocol: Protocol::Hls,
        ..format("stream", 720, &server.url_for("/mid.m3u8"))
    };
    let sound = Format {
        kind: FormatKind::AudioOnly,
        ext: "m4a".into(),
        vcodec: None,
        height: None,
        ..format("sound", 0, &server.url_for("/sound.m4a"))
    };
    [stream, sound]
}

/// More than one is refused, so they go on sharing the sheet.
#[gpui::test]
fn those_that_are_refused_say_why_in_the_sheet_they_share(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-two-refused");
    let site = Site::new(&ground.server);
    let sound = ground.server.add_file("/sound.m4a", 30_000, "\"v1\"");
    let whole = format("mid", 720, &ground.server.url_for("/mid.mp4"));
    let stream = sound_beside_a_stream(&ground.server).to_vec();
    site.set(move |page| {
        let formats = match page.path() {
            "/watch/whole" => vec![whole.clone()],
            _ => stream.clone(),
        };
        Ok(Extraction::Media(Box::new(media(page, formats))))
    });
    let config = site.config(&ground);
    let mut screen = open_on(ground, config, cx);
    screen.add_together(&site, &["one", "whole", "two", "unwanted"], &[]);
    let (sheet, _) = screen.until_shared(4);
    let ids = ["one", "whole", "two", "unwanted"].map(|name| screen.until_waits(name));
    screen.until_told();
    // It can be unticked only while it can be had.
    screen.click("preset 3");
    screen.click("video 3");
    screen.click("preset 1");
    screen.keys("enter");
    screen.file(ids[1]);
    let look = |screen: &mut Screen| {
        sheet.read_with(screen.cx, |sheet, _| {
            (sheet.primary_label(), sheet.message_text())
        })
    };
    let end = Instant::now() + PATIENCE;
    while look(&mut screen).1.is_none() {
        assert!(Instant::now() < end, "no word of the refusal");
        screen.a_while();
    }
    let (label, said) = look(&mut screen);
    assert_eq!(label, "Download");
    let said = said.unwrap();
    assert!(said.starts_with("2 videos "), "{said}");
    assert!(said.contains("The others have started."), "{said}");
    let (names, whys) = sheet.read_with(screen.cx, |sheet, _| {
        (sheet.videos_named(), sheet.reasons())
    });
    assert_eq!(names, ["one", "two", "unwanted"]);
    // The last can't be had in this quality either.
    assert!(whys.iter().all(|why| *why == Some(Reason::NeedsFfmpeg)));
    for id in [ids[0], ids[2], ids[3]] {
        assert_eq!(screen.state(id), Some("Choose quality"));
    }
    // Another quality for the two. The last was not wanted all along.
    screen.until_some_sheet();
    screen.click("preset 3");
    assert_eq!(look(&mut screen), ("Download 2".to_owned(), None));
    screen.keys("enter");
    screen.until("the sheet to close", |view| !view.choosing.is_open());
    screen.until("the last to go", |view| view.list.rows().len() == 3);
    assert_eq!(screen.state(ids[3]), None);
    for id in [ids[0], ids[2]] {
        assert!(screen.file(id) == *sound);
    }
}

/// On the page of a protected film all that can be had is its trailer, and who
/// gets that hears of the film: in the sheet before, and in the row after.
#[gpui::test]
fn a_page_with_a_protected_video_says_so_in_the_sheet_and_the_row(cx: &mut TestAppContext) {
    let ground = Ground::new("choose-left-out");
    let trailer = ground.server.add_file("/trailer.mp4", 60_000, "\"v1\"");
    let protected = PROTECTED.into();
    (ground.server).add_body("/film.m3u8", protected, "\"v1\"");
    let hls = "application/vnd.apple.mpegurl";
    (ground.server).set_header("/film.m3u8", "Content-Type", hls);
    let [film, clip] = ["/film.m3u8", "/trailer.mp4"].map(|path| ground.server.url_for(path));
    let page = format!(
        r#"<title>Film</title><script type="application/ld+json">[
            {{"@type":"VideoObject","name":"The film","contentUrl":"{film}"}},
            {{"@type":"VideoObject","name":"Trailer","contentUrl":"{clip}"}}]</script>"#
    );
    let page = Page::new("/watch.html", "text/html", page);
    let base = ground.runtime.block_on(serve_pages(vec![page]));
    let config = CoreConfig::new(&ground.folders.0.downloads);
    let mut screen = open_on(ground, config, cx);
    let missing = "1 video is DRM-protected and can’t be downloaded";
    let looks = [ThemeChoice::Dark, ThemeChoice::Light];

    screen.paste_link(&format!("{base}/watch.html"));
    screen.until_sheet("Trailer");
    let id = screen.read(|view| view.list.rows()[0].job.id);
    for ((width, height), look) in [WINDOW_MIN, WINDOW_DEFAULT]
        .into_iter()
        .flat_map(|size| looks.map(|look| (size, look)))
    {
        screen.cx.simulate_resize(size(px(width), px(height)));
        screen.set_look(look);
        let [sheet, header, line, body, footer] =
            ["sheet", "header", "left out", "body", "footer"].map(|name| screen.place(name));
        assert!(header.bottom() <= line.top() && line.bottom() <= body.top());
        assert!(body.bottom() <= footer.top() && footer.bottom() <= sheet.bottom());
        assert!(line.left() >= sheet.left() && line.right() <= sheet.right());
        assert!(line.size.height > px(0.) && sheet.bottom() <= px(height));
        let text = format!("left out: {missing}.");
        let text = screen.place(text.leak());
        assert!(line.contains(&text.origin) && text.bottom() <= line.bottom());
    }

    screen.keys("enter");
    assert!(screen.file(id) == *trailer);
    screen.until("no sheet", |view| !view.choosing.is_open());
    let (name, facts) = screen.read(|view| {
        let row = view.list.get(id).unwrap();
        (row.job.name.clone(), all_facts(row))
    });
    assert_eq!(facts, ["127.0.0.1", "MP4", missing]);
    for ((width, height), look) in [WINDOW_MIN, WINDOW_DEFAULT]
        .into_iter()
        .flat_map(|size| looks.map(|look| (size, look)))
    {
        screen.cx.simulate_resize(size(px(width), px(height)));
        screen.set_look(look);
        let [row, word, facts] =
            ["row", "word", "facts"].map(|what| screen.place(format!("{what} {name}").leak()));
        assert!(word.right() <= facts.left() && facts.right() < row.right());
        assert!(facts.size.width > px(0.) && facts.bottom() <= row.bottom());
    }
    // Where there is no room for all of it, it is the last that is said, and a
    // tooltip has the rest.
    let (width, height) = WINDOW_MIN;
    screen.cx.simulate_resize(size(px(width), px(height)));
    screen.cx.run_until_parked();
    let drawn = |from: usize| {
        let words = missing
            .char_indices()
            .map(|(at, _)| &missing[..at])
            .skip(from);
        let names = words.map(|words| format!("facts:  · {words}…"));
        names.map(|name| &*name.leak()).collect::<Vec<_>>()
    };
    let drawn = drawn("1 video is".len());
    assert!(drawn.into_iter().any(|name| screen.has_drawn(name)));
    screen.point_at(format!("facts {name}").leak());
    screen.cx.executor().advance_clock(Duration::from_secs(1));
    screen.cx.run_until_parked();
    screen.place(format!("tip  · {}", facts.join(" · ")).leak());
    screen.place(format!("tip in {:?}", features_name()).leak());
}
