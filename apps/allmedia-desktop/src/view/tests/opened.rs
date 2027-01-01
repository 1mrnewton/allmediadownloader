//! What the system and other programs open with the app: links and files on
//! the command line, by an event of the system, and by a second start.

use std::fs;

use allmedia_core::Url;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::{
    settings::{Desk, config, start},
    torrents::{Torrent, stay_here, write},
    *,
};
use crate::open_links;

const IN_USE: &str = "The link field already has text in it. Clear it, then open the link again.";
const NO_LINK: &str = "This isn’t a link. Links start with http://, https:// or magnet:";

impl Screen<'_> {
    /// Opens what it is given from here on, as the app does. The system's side
    /// of it is returned.
    fn opens_what_comes(&mut self) -> UnboundedSender<Vec<String>> {
        let (system, opened) = unbounded_channel();
        let core = self.read_core();
        self.app(|cx| open_links::serve(Vec::new(), opened, core, cx));
        system
    }

    /// The names of all rows.
    fn names(&mut self) -> Vec<String> {
        let mut names: Vec<_> = self.read(|view| {
            let rows = view.list.rows().iter();
            rows.map(|row| row.job.name.clone()).collect()
        });
        names.sort();
        names
    }

    /// Waits until this is the newest toast.
    fn until_last_told(&mut self, wanted: &str) {
        let end = Instant::now() + PATIENCE;
        while self.told().last().is_none_or(|last| last != wanted) {
            assert!(Instant::now() < end, "told: {:?}", self.told());
            self.a_while();
        }
    }

    fn until_typed(&mut self, wanted: &str) {
        let end = Instant::now() + PATIENCE;
        while self.typed() != wanted {
            assert!(Instant::now() < end, "in the field: {:?}", self.typed());
            self.a_while();
        }
    }

    /// The window that was closed is there again.
    fn until_shown(&mut self) {
        let end = Instant::now() + PATIENCE;
        while self.is_hidden() {
            assert!(Instant::now() < end, "no window");
            self.a_while();
        }
        self.follow();
    }
}

/// The app with an empty list, whose torrents stay on this machine.
fn app(ground: Ground, cx: &mut TestAppContext) -> Desk<'_> {
    let mut config = config(&ground);
    stay_here(&mut config);
    let mut desk = start(ground, config, cx);
    desk.screen.keep(|_| {});
    desk
}

/// One of our own links, as a web page has it.
fn own(link: &str) -> String {
    let codes = [
        ('%', "%25"),
        (':', "%3A"),
        ('/', "%2F"),
        ('?', "%3F"),
        ('&', "%26"),
    ];
    let link = codes.iter().fold(link.to_owned(), |link, (sign, code)| {
        link.replace(*sign, code)
    });
    format!("allmedia:add?url={link}")
}

/// As macOS and Linux name a file.
fn file_link(path: &Path) -> String {
    Url::from_file_path(path).unwrap().to_string()
}

#[gpui::test]
fn what_is_opened_before_the_app_is_ready_is_added_once_when_it_is(cx: &mut TestAppContext) {
    let ground = Ground::new("opened-early");
    let [first, second, third, last] = ["/a.bin", "/b.bin", "/c.bin", "/d.bin"].map(|path| {
        ground.server.add_file(path, 2000, "\"v1\"");
        ground.server.url_for(path).to_string()
    });
    let file = ground.folders.0.data.join("My file #1.torrent");
    fs::write(&file, Torrent::three("a folder").bytes()).unwrap();
    let file = file_link(&file);
    assert!(file.ends_with("/My%20file%20%231.torrent"), "{file}");

    // There is no core yet, and no window.
    let (system, opened) = unbounded_channel();
    system.send(vec![second, third]).unwrap();
    system.send(vec![file]).unwrap();
    let mut desk = app(ground, cx);
    let screen = &mut desk.screen;
    screen.a_while();
    assert!(screen.names().is_empty());

    let started_with = vec![Link::new(first)];
    let core = screen.read_core();
    screen.app(|cx| open_links::serve(started_with, opened, core, cx));
    screen.until("all of them", |view| view.list.rows().len() == 4);
    // The usual rules: a torrent asks for its files.
    screen.until_files();
    screen.a_while();
    assert_eq!(screen.names(), ["a folder", "a.bin", "b.bin", "c.bin"]);
    assert_eq!(screen.told(), Vec::<String>::new());

    // And later, while the window is closed.
    screen.show("going on", JobState::Downloading);
    screen.close();
    assert!(screen.is_hidden());
    system.send(vec![last]).unwrap();
    screen.until_shown();
    screen.until("the last", |view| view.list.rows().len() == 6);
    screen.a_while();
    let names = ["a folder", "a.bin", "b.bin", "c.bin", "d.bin", "going on"];
    assert_eq!(screen.names(), names);
}

#[gpui::test]
fn an_own_link_fills_the_field_and_adds_nothing(cx: &mut TestAppContext) {
    let mut desk = app(Ground::new("opened-own"), cx);
    let screen = &mut desk.screen;
    let system = screen.opens_what_comes();
    let open = |link: String| system.send(vec![link]).unwrap();
    screen.server.add_file("/a.bin", 2000, "\"v1\"");
    let link = screen.server.url_for("/a.bin").to_string() + "?a=1&b=%20";
    screen.show("going on", JobState::Downloading);
    screen.focus_list();
    screen.close();
    assert!(screen.is_hidden());

    open(own(&link));
    screen.until_shown();
    screen.until_typed(&link);
    assert!(screen.field_has_focus());
    // It is there already.
    open(own(&link));
    // Shows the window, and nothing else.
    open("allmedia:".to_owned());
    screen.a_while();
    assert!(!screen.told().contains(&IN_USE.to_owned()));
    assert_eq!(screen.typed(), link);

    // What is in the field stays.
    screen.keys("escape");
    screen.copy("half a wo");
    screen.keys("secondary-v");
    open(own(&link));
    screen.until_last_told(IN_USE);
    assert_eq!(screen.typed(), "half a wo");
    screen.keys("escape");

    // The core hears of a link only when the user adds it.
    let core = screen.read_core();
    let list = || wait_for(core.list(), PATIENCE).unwrap().unwrap().len();
    open(own(&link));
    screen.until_typed(&link);
    screen.a_while();
    assert_eq!(list(), 0);
    screen.keys("enter");
    screen.until("the download", |view| view.list.rows().len() == 2);
    assert_eq!(list(), 1);
    screen.until_typed("");
}

#[gpui::test]
fn a_question_keeps_the_keyboard_when_the_field_is_filled(cx: &mut TestAppContext) {
    let mut desk = app(Ground::new("opened-asking"), cx);
    let screen = &mut desk.screen;
    let system = screen.opens_what_comes();
    let id = screen.show("a.zip", JobState::Downloading);
    screen.focus_list();
    screen.select(&[id]);
    screen.keys("delete");
    assert!(screen.asks().is_some());
    system.send(vec![own("https://a.example/")]).unwrap();
    screen.until_typed("https://a.example/");
    assert!(!screen.field_has_focus());
    // It is Cancel, and the list has the keyboard again.
    screen.keys("escape");
    assert!(screen.list_has_focus());
    assert_eq!(screen.names(), ["a.zip"]);
}

#[gpui::test]
fn what_the_app_does_not_open_is_refused_in_words(cx: &mut TestAppContext) {
    let mut desk = app(Ground::new("opened-refused"), cx);
    let screen = &mut desk.screen;
    let system = screen.opens_what_comes();
    for (texts, toast) in [
        (
            vec!["allmedia:remove?id=1".to_owned()],
            format!("The link wasn’t added. {NO_LINK}"),
        ),
        (
            vec![own("ftp://a.example/f")],
            "The link wasn’t added. FTP links can’t be downloaded yet.".to_owned(),
        ),
        (
            vec![own("javascript:alert(1)"), "file:///etc/hosts".to_owned()],
            format!("2 links weren’t added. {NO_LINK}"),
        ),
    ] {
        system.send(texts).unwrap();
        screen.until_last_told(&toast);
    }
    assert_eq!(screen.typed(), "");
    assert!(screen.names().is_empty());
}

/// On Windows and on Linux every link starts the program once more.
#[gpui::test]
fn a_second_start_hands_over_an_own_link_and_a_file(cx: &mut TestAppContext) {
    let mut desk = app(Ground::new("opened-second"), cx);
    let screen = &mut desk.screen;
    let data = screen.folders.0.data.clone();
    let Place::App(Ok(claimed)) = take_place(&data, &[]) else {
        panic!("not the app");
    };
    let (_reception, tasks) = claimed.serve(screen.read_core());
    screen.app(|cx| do_for_others(tasks, cx));
    screen.show("going on", JobState::Downloading);
    screen.close();
    let file = write(screen, "b c.torrent", &Torrent::three("files").bytes());

    for arg in [own("https://a.example/f.torrent"), file_link(&file)] {
        let links = instance::links([arg.into()]);
        let data = data.clone();
        let second = thread::spawn(move || take_place(&data, &links));
        while !second.is_finished() {
            screen.a_while();
        }
        assert!(matches!(second.join().unwrap(), Place::HandedOver));
        screen.follow();
    }
    screen.until_typed("https://a.example/f.torrent");
    // Its sheet does not come up by itself over a field with something in it.
    screen.until("the torrent", |view| view.list.rows().len() == 2);
    assert_eq!(screen.names(), ["files", "going on"]);
    let core = screen.read_core();
    let list = wait_for(core.list(), PATIENCE).unwrap().unwrap();
    assert_eq!(list.len(), 1);
}
