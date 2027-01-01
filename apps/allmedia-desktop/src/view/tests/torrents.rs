//! A torrent from its link or its file to its files on disk, and what the
//! window shows of it meanwhile. Another core has all of it. Both are on
//! 127.0.0.1, and nobody asks the DHT.

use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use allmedia_core::{Change, DiskLook, LookAtDisk, TorrentFile, settings::RatioLimit};
use allmedia_torrent::{InfoHash, Metainfo, bencode::Item};
use gpui::{FileDropEvent, Point};

use super::{super::model::State, choosing::Site, *};
use crate::{theme::ThemeChoice, torrents::TorrentSheet};

mod limits;
mod port;
mod tabs;

const KIB: usize = 1024;
const PIECE: usize = 32 * KIB;
/// With rows or without. A sheet covers it.
const OVER_THE_LIST: Point<Pixels> = point(px(660.), px(360.));

/// A torrent and what is in it.
pub(super) struct Torrent {
    metainfo: Metainfo,
    /// Below the folder it is saved to.
    files: Vec<(PathBuf, Vec<u8>)>,
}

impl Torrent {
    /// A folder `name` with these files, whose bytes no other torrent has.
    fn new(name: &str, files: &[(&str, usize)]) -> Self {
        let salt = name.bytes().map(usize::from).sum::<usize>();
        let contents: Vec<Vec<u8>> = files
            .iter()
            .enumerate()
            .map(|(at, (_, length))| allmedia_testkit::body_salted(*length, salt + at))
            .collect();
        let hashes: Vec<u8> = contents
            .concat()
            .chunks(PIECE)
            .flat_map(|piece| *InfoHash::of(piece).as_bytes())
            .collect();
        let entry = |(path, length): &(&str, usize)| {
            Item::dict([
                ("length", Item::from(*length as i64)),
                ("path", Item::list(path.split('/').map(Item::from))),
            ])
        };
        let info = Item::dict([
            ("files", Item::list(files.iter().map(entry))),
            ("name", Item::from(name)),
            ("piece length", Item::from(PIECE as i64)),
            ("pieces", Item::from(hashes)),
        ]);
        let bytes = [&b"d4:info"[..], &info.encode(), b"e"].concat();
        let paths = files.iter().map(|(path, _)| PathBuf::from(name).join(path));
        Self {
            metainfo: Metainfo::from_bytes(&bytes).unwrap(),
            files: paths.zip(contents).collect(),
        }
    }

    /// Three files, none of which begins or ends where a piece does.
    pub(super) fn three(name: &str) -> Self {
        let files = [
            ("a.bin", 300 * KIB + 1),
            ("b.bin", 200 * KIB + 7),
            ("c.bin", 250 * KIB + 3),
        ];
        Self::new(name, &files)
    }

    pub(super) fn bytes(&self) -> Vec<u8> {
        self.metainfo.to_bytes()
    }

    /// The same with a tracker, which says that this peer has it.
    fn bytes_with(&self, peer: SocketAddr) -> Vec<u8> {
        let tracker = Item::from(&*tracker(peer)).encode();
        let info = self.bytes().strip_prefix(b"d").unwrap().to_vec();
        [&b"d8:announce"[..], &tracker, &info].concat()
    }

    /// Its link, which names a peer.
    fn magnet(&self, peer: SocketAddr) -> String {
        let magnet = self.metainfo.magnet();
        magnet.with_peer(&peer.to_string()).to_string()
    }

    /// Which of its files are in `folder`, byte for byte.
    fn found_in(&self, folder: &Path) -> Vec<usize> {
        let mut found = Vec::new();
        for (at, (path, content)) in self.files.iter().enumerate() {
            if let Ok(bytes) = fs::read(folder.join(path)) {
                assert!(bytes == *content, "{} is wrong", path.display());
                found.push(at);
            }
        }
        found
    }
}

/// A tracker that names this peer to everybody. Returns its link.
fn tracker(peer: SocketAddr) -> String {
    let SocketAddr::V4(at) = peer else {
        panic!("{peer}")
    };
    let mut answer = b"d8:intervali60e5:peers6:".to_vec();
    answer.extend(at.ip().octets());
    answer.extend(at.port().to_be_bytes());
    answer.push(b'e');
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let link = format!("http://{}/announce", listener.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0; 4096]);
            let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n";
            let head = format!("{head}Content-Length: {}\r\n\r\n", answer.len());
            let _ = stream.write_all(&[head.as_bytes(), &answer].concat());
        }
    });
    link
}

/// Torrents stay on this machine: no other address, and no DHT.
pub(super) fn stay_here(config: &mut CoreConfig) {
    config.torrents.ip = Ipv4Addr::LOCALHOST.into();
    config.torrents.port = Some(0);
    config.torrents.dht = Some(false);
    config.timetable = false;
    // Often, and still much longer than a window takes to draw: a test sees the
    // window only when there is nothing left to draw.
    config.progress_interval = Duration::from_millis(200);
    config.save_interval = Duration::from_millis(50);
}

/// A core that has all of some torrents and gives them to others.
struct Seeder {
    core: CoreHandle,
    address: SocketAddr,
}

impl Seeder {
    fn new(screen: &Screen, torrents: &[&Torrent]) -> Self {
        let dir = screen.folders.0.data.join("seeder");
        let mut config = CoreConfig::new(dir.join("downloads"));
        stay_here(&mut config);
        for (path, content) in torrents.iter().flat_map(|torrent| &torrent.files) {
            let path = config.download_dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let core = Core::start(config).unwrap();
        // It gives all of it as often as a test asks.
        let never = RatioLimit {
            on: false,
            tenths: 10,
        };
        wait_for(core.change_setting(Change::SeedRatio(never)), PATIENCE)
            .unwrap()
            .unwrap();
        let mut address = None;
        for torrent in torrents {
            let file = TorrentFile::Bytes(torrent.bytes().into());
            let id = wait_for(core.add(AddRequest::torrent(file)), PATIENCE)
                .unwrap()
                .unwrap();
            crate::testing::wait_until("the seeder", || {
                let jobs = wait_for(core.list(), PATIENCE).unwrap().unwrap();
                let job = jobs.into_iter().find(|job| job.id == id).unwrap();
                job.details.torrent.is_some_and(|t| t.is_seeding())
            });
            let details = wait_for(core.torrent(id), PATIENCE).unwrap().unwrap();
            address = details.listens_at;
        }
        let address = address.unwrap();
        assert!(address.ip().is_loopback());
        Self { core, address }
    }
}

impl Drop for Seeder {
    fn drop(&mut self) {
        let _ = wait_for(self.core.shutdown(), PATIENCE);
    }
}

/// The window with an empty list, whose torrents stay on this machine.
pub(super) fn open_torrents<'a>(name: &str, cx: &'a mut TestAppContext) -> (Screen<'a>, Site) {
    let ground = Ground::new(name);
    let site = Site::new(&ground.server);
    let mut config = site.config(&ground);
    stay_here(&mut config);
    let mut screen = open_on(ground, config, cx);
    screen.until("the empty list", |view| {
        view.list.area(Filter::All) == Area::NoDownloads
    });
    (screen, site)
}

impl Screen<'_> {
    /// Pastes this into the link field and presses Return.
    fn paste_text(&mut self, text: &str) {
        self.copy(text);
        self.keys("secondary-l secondary-v enter");
    }

    /// Types into the link field without adding it.
    fn write_link(&mut self, text: &str) {
        self.copy(text);
        self.keys("secondary-l secondary-v");
    }

    /// Drags these files over the window, as the system tells of it.
    fn drag_files(&mut self, files: &[PathBuf]) {
        let files = files.to_vec();
        self.view
            .update(self.cx, |view, _| view.drags = Some(files));
        let position = OVER_THE_LIST;
        let paths = gpui::ExternalPaths::default();
        self.drag(FileDropEvent::Entered { position, paths });
    }

    fn drag(&mut self, event: FileDropEvent) {
        self.cx.simulate_event(event);
        self.cx.run_until_parked();
    }

    fn let_go(&mut self) {
        let position = OVER_THE_LIST;
        self.drag(FileDropEvent::Submit { position });
    }

    pub(super) fn drop_files(&mut self, files: &[PathBuf]) {
        self.drag_files(files);
        self.let_go();
    }

    fn is_drop_target(&mut self) -> bool {
        self.read(MainView::is_drop_target)
    }

    /// The messages, once there are this many.
    fn until_messages(&mut self, count: usize) -> Vec<String> {
        let end = Instant::now() + PATIENCE;
        while self.told().len() < count {
            assert!(Instant::now() < end, "nothing is told");
            self.a_while();
        }
        self.told()
    }

    /// The only row of the list.
    fn until_row(&mut self) -> JobId {
        self.until("the row", |view| view.list.rows().len() == 1);
        self.read(|view| view.list.rows()[0].job.id)
    }

    /// The torrent sheet, which somebody has had the time to see.
    pub(super) fn until_files(&mut self) -> Entity<TorrentSheet> {
        self.until("the sheet", |view| view.choosing.torrent_sheet().is_some());
        let sheet = self.read(|view| view.choosing.torrent_sheet().unwrap());
        self.has_seen(&sheet);
        sheet
    }

    fn has_seen(&mut self, sheet: &Entity<TorrentSheet>) {
        let ago = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
        sheet.update(self.cx, |sheet, _| sheet.came_up(ago));
    }

    fn title_of(&mut self, sheet: &Entity<TorrentSheet>) -> String {
        sheet.read_with(self.cx, |sheet, _| sheet.title().to_string())
    }

    fn until_closed(&mut self) {
        self.until("the sheet to close", |view| !view.choosing.is_open());
    }

    /// Unticks the third file and starts the download with the others.
    fn take_two(&mut self, torrent: &Torrent, name: &str) -> JobId {
        let id = self.until_row();
        let sheet = self.until_files();
        assert_eq!(self.title_of(&sheet), name);
        assert_eq!(self.state(id), Some("Choose files"));
        // The first line is all of them, and the second is their folder.
        self.keys("down down down down space");
        let choice = sheet.read_with(self.cx, |sheet, _| sheet.choice());
        assert_eq!(choice, (vec![0, 1], false));
        self.keys("enter");
        self.until_closed();
        self.until_state(id, "Seeding");
        let downloads = self.folders.0.downloads.clone();
        assert_eq!(torrent.found_in(&downloads), [0, 1]);
        assert!(!downloads.join(&torrent.files[2].0).exists());
        id
    }
}

#[gpui::test]
fn a_magnet_link_asks_for_its_files_and_the_ticked_ones_arrive(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-magnet", cx);
    let torrent = Torrent::three("a folder");
    // Nobody answers yet.
    let nobody = TcpListener::bind("127.0.0.1:0").unwrap();
    let silent = torrent.magnet(nobody.local_addr().unwrap());
    // In any letter case.
    let silent = silent.replacen("magnet", "MAGNET", 1);
    screen.paste_text(&silent);
    let id = screen.until_row();
    screen.until_state(id, "Getting details");
    let (facts, is_active) = screen.read(|view| {
        let row = view.list.get(id).unwrap();
        (row.facts(), Filter::Active.matches(row.state()))
    });
    assert_eq!(facts, ["looking for peers"]);
    assert!(is_active);
    assert_eq!(screen.typed(), "");
    screen.point_at("row a folder");
    screen.click("more a folder");
    screen.keys("escape");
    let core = screen.read_core();
    wait_for(core.remove(id, false), PATIENCE).unwrap().unwrap();
    screen.until("the row to go", |view| view.list.rows().is_empty());

    let seeder = Seeder::new(&screen, &[&torrent]);
    screen.paste_text(&torrent.magnet(seeder.address));
    let id = screen.take_two(&torrent, "a folder");
    let counts = screen.read(|view| view.list.counts());
    assert_eq!((counts.active, counts.done), (1, 0));

    // It sends until the user has it stop.
    screen.press("row a folder", MouseButton::Right);
    screen.click("item Stop seeding");
    screen.until_state(id, "Done");
    let counts = screen.read(|view| view.list.counts());
    assert_eq!((counts.active, counts.done), (0, 1));
    // And has it go on.
    screen.press("row a folder", MouseButton::Right);
    screen.click("item Seed again");
    screen.until_state(id, "Seeding");
    assert_eq!(screen.told(), Vec::<String>::new());
}

/// Writes this into the test's folder.
pub(super) fn write(screen: &Screen, name: &str, bytes: &[u8]) -> PathBuf {
    let path = screen.folders.0.data.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

#[gpui::test]
fn a_dropped_file_can_go_as_soon_as_it_is_dropped(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-drop", cx);
    let torrent = Torrent::three("dropped");
    let seeder = Seeder::new(&screen, &[&torrent]);
    let bytes = torrent.bytes_with(seeder.address);
    let file = write(&screen, "Mine.TORRENT", &bytes);
    screen.drop_files(std::slice::from_ref(&file));
    screen.until_row();
    fs::remove_file(&file).unwrap();
    screen.take_two(&torrent, "dropped");
}

#[gpui::test]
fn a_link_to_a_torrent_file_is_a_torrent(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-link", cx);
    let torrent = Torrent::three("linked");
    let seeder = Seeder::new(&screen, &[&torrent]);
    let bytes = torrent.bytes_with(seeder.address);
    screen.server.add_body("/linked.torrent", bytes, "\"v1\"");
    let link = screen.server.url_for("/linked.torrent");
    screen.paste_text(link.as_str());
    screen.take_two(&torrent, "linked");
}

#[gpui::test]
fn torrent_files_are_picked_and_each_is_a_download(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-pick", cx);
    let files = ["first", "second"].map(|name| {
        let torrent = Torrent::three(name);
        write(&screen, &format!("{name}.torrent"), &torrent.bytes())
    });
    let asked = Rc::new(Cell::new(0));
    let (count, picked) = (asked.clone(), files.to_vec());
    screen.view.update(screen.cx, |view, _| {
        view.pick_files = Rc::new(move |_| {
            count.set(count.get() + 1);
            Task::ready(picked.clone())
        });
    });
    screen.keys("secondary-o");
    screen.until("the rows", |view| view.list.rows().len() == 2);
    assert_eq!(asked.get(), 1);
    // One sheet after the other, the oldest first.
    for name in ["first", "second"] {
        let sheet = screen.until_files();
        assert_eq!(screen.title_of(&sheet), name);
        // The core takes none of it as long as nobody has it.
        screen.keys("enter");
        screen.until("the next", |view| {
            view.choosing.torrent_sheet().as_ref() != Some(&sheet)
        });
    }
    screen.until_closed();
    screen.until("the running rows", |view| {
        let mut rows = view.list.rows().iter();
        rows.all(|row| row.state() == State::Downloading && row.facts() == ["no peers yet"])
    });
}

#[gpui::test]
fn a_file_that_is_no_torrent_is_refused(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-refused", cx);
    let picture = write(&screen, "a.png", b"x");
    let broken = write(&screen, "b.torrent", b"d4:infode");
    screen.drop_files(std::slice::from_ref(&picture));
    let told = |screen: &mut Screen, count| screen.until_messages(count).pop().unwrap();
    assert_eq!(
        told(&mut screen, 1),
        "The file wasn’t added. The app opens torrent files only."
    );
    screen.drop_files(std::slice::from_ref(&broken));
    assert_eq!(
        told(&mut screen, 2),
        "The file wasn’t added. This torrent file can’t be read. Download it again from its page."
    );
    assert!(screen.read(|view| view.list.rows().is_empty()));

    // What is good among others is there all the same.
    let good = write(&screen, "c.torrent", &Torrent::three("good").bytes());
    screen.drop_files(&[picture, good, broken]);
    let sheet = screen.until_files();
    assert_eq!(screen.title_of(&sheet), "good");
    assert_eq!(screen.read(|view| view.list.rows().len()), 1);
    assert!(told(&mut screen, 3).starts_with("2 of 3 files weren’t added."));
}

#[gpui::test]
fn the_drop_target_shows_over_the_rows_and_goes(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-target", cx);
    screen.show("a.zip", JobState::Paused);
    // Nothing that is no torrent brings it up.
    let torrent = PathBuf::from("/nowhere/a.torrent");
    screen.drag_files(&["/nowhere/a.png".into()]);
    assert!(!screen.is_drop_target());
    screen.drag(FileDropEvent::Exited);
    assert!(!screen.has_drawn("drop target"));
    screen.drag_files(&["/nowhere/a.png".into(), torrent.clone()]);
    assert!(screen.is_drop_target());
    let (list, target) = (screen.place("the list"), screen.place("drop target"));
    assert_eq!(target.origin, list.origin + point(px(8.), px(8.)));
    assert_eq!(
        target.bottom_right(),
        list.bottom_right() - point(px(8.), px(8.))
    );
    // The system says that it has left.
    screen.drag(FileDropEvent::Exited);
    assert!(!screen.is_drop_target());
    assert!(screen.read(|view| view.dragged.is_empty()));

    // A drop ends it.
    screen.drag_files(std::slice::from_ref(&torrent));
    screen.drag(FileDropEvent::Pending {
        position: list.center(),
    });
    assert!(screen.is_drop_target());
    screen.let_go();
    assert!(!screen.is_drop_target());

    // So does a drag whose end nobody has told of.
    screen.drag_files(&[torrent]);
    screen
        .cx
        .update(|window, cx| assert!(cx.stop_active_drag(window)));
    assert!(screen.is_drop_target());
    screen.point_at("the list");
    assert!(!screen.is_drop_target());
}

#[gpui::test]
fn files_are_taken_when_a_sheet_opens_while_they_are_dragged(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-drag", cx);
    let files = ["first", "second", "third"].map(|name| {
        let torrent = Torrent::three(name);
        write(&screen, &format!("{name}.torrent"), &torrent.bytes())
    });
    // The first one's sheet comes up while the second hangs over the window.
    let core = screen.read_core();
    screen.drag_files(&files[1..2]);
    let first = vec![Link::new(files[0].to_str().unwrap())];
    assert!(
        wait_for(add_each(&core, first), PATIENCE)
            .unwrap()
            .is_none()
    );
    let sheet = screen.until_files();
    assert_eq!(screen.title_of(&sheet), "first");
    assert!(screen.is_drop_target());
    let position = OVER_THE_LIST;
    screen.drag(FileDropEvent::Pending { position });
    screen.let_go();
    assert!(!screen.is_drop_target());
    screen.until("the second to wait", |view| view.list.waiting().len() == 2);

    // The third is dropped while the sheet is open.
    screen.drag_files(&files[2..]);
    assert!(screen.is_drop_target());
    screen.let_go();
    assert!(!screen.is_drop_target());
    screen.until("the third to wait", |view| view.list.waiting().len() == 3);
    // What is wrong with a file is said over the sheet.
    let picture = write(&screen, "a.png", b"x");
    screen.drop_files(&[picture]);
    assert_eq!(
        screen.until_messages(1),
        ["The file wasn’t added. The app opens torrent files only."]
    );
    assert!(screen.read(|view| view.choosing.torrent_sheet() == Some(sheet.clone())));

    // They wait their turn, and are asked about by their age.
    screen.keys("enter");
    screen.until_closed();
    screen.press_banner();
    for name in ["second", "third"] {
        let sheet = screen.until_files();
        assert_eq!(screen.title_of(&sheet), name);
        screen.keys("enter");
        screen.until("the next", |view| {
            view.choosing.torrent_sheet().as_ref() != Some(&sheet)
        });
    }
    screen.until_closed();
}

#[gpui::test]
fn files_are_taken_while_a_question_is_open(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-drop-question", cx);
    screen.show("a.zip", JobState::Paused);
    screen.press("row a.zip", MouseButton::Right);
    screen.click("item Remove from list");
    assert!(screen.asks().is_some());
    let file = write(&screen, "x.torrent", &Torrent::three("dropped").bytes());
    screen.drop_files(&[file]);
    screen.until("the torrent to wait", |view| view.list.waiting().len() == 1);
    // The question stays, and nothing opens over it.
    assert!(screen.asks().is_some());
    assert!(!screen.read(|view| view.choosing.is_open()));
}

#[gpui::test]
fn sheets_of_torrents_and_videos_come_one_after_another(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-turns", cx);
    // Under a typing user nothing opens.
    screen.write_link("https://exam");
    let files = ["first", "third"].map(|name| {
        let torrent = Torrent::three(name);
        write(&screen, &format!("{name}.torrent"), &torrent.bytes())
    });
    let links = [
        files[0].to_str().unwrap().to_owned(),
        screen.server.url_for("/watch/second").to_string(),
        files[1].to_str().unwrap().to_owned(),
    ];
    let core = screen.read_core();
    let links = links.into_iter().map(Link::new).collect();
    let refused = wait_for(add_each(&core, links), PATIENCE).unwrap();
    assert!(refused.is_none());
    screen.until("all to wait", |view| view.list.waiting().len() == 3);
    screen.a_while();
    assert!(!screen.read(|view| view.choosing.is_open()));
    let counted = screen.read(|view| view.waiting_banner().map(|waiting| waiting.count));
    assert_eq!(counted, Some(3));
    assert_eq!(screen.typed(), "https://exam");

    // Asked for, they come by their age.
    screen.press_banner();
    let first = screen.until_files();
    assert_eq!(screen.title_of(&first), "first");
    assert!(screen.read(|view| view.choosing.sheet().is_none()));
    screen.keys("enter");
    screen.until("the format sheet", |view| view.choosing.sheet().is_some());
    screen.until_sheet("second");
    assert!(screen.read(|view| view.choosing.torrent_sheet().is_none()));
    screen.keys("enter");
    let third = screen.until_files();
    assert_eq!(screen.title_of(&third), "third");
    // Opened by hand, so Cancel changes nothing.
    screen.keys("escape");
    screen.until_closed();
    assert_eq!(screen.read(|view| view.list.waiting().len()), 1);
}

#[gpui::test]
fn sheets_that_open_by_themselves_follow_each_other_too(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-turns-alone", cx);
    let files = ["first", "second"].map(|name| {
        let torrent = Torrent::three(name);
        write(&screen, &format!("{name}.torrent"), &torrent.bytes())
    });
    screen.drop_files(&files);
    let first = screen.until_files();
    assert_eq!(screen.title_of(&first), "first");
    // It opened by itself: Cancel takes back that it was added.
    screen.keys("escape");
    screen.until("the other sheet", |view| {
        let open = view.choosing.torrent_sheet();
        open.is_some_and(|open| open != first)
    });
    let second = screen.until_files();
    assert_eq!(screen.title_of(&second), "second");
    screen.until("the first to go", |view| view.list.rows().len() == 1);
    assert_eq!(screen.asks(), None);
}

#[gpui::test]
fn a_torrent_that_is_there_already_is_shown(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-same", cx);
    let torrent = Torrent::three("same");
    let file = write(&screen, "same.torrent", &torrent.bytes());
    screen.drop_files(std::slice::from_ref(&file));
    let id = screen.until_row();
    screen.until_files();
    screen.keys("enter");
    screen.until_closed();
    let other = screen.show("other.zip", JobState::Paused);
    screen.select(&[other]);

    // Again, as a link: the sheet says so, and its button leads to the row.
    let nobody = SocketAddr::from((Ipv4Addr::LOCALHOST, 9));
    screen.paste_text(&torrent.magnet(nobody));
    let sheet = screen.until_files();
    let said = sheet.read_with(screen.cx, |sheet, _| sheet.message_text());
    assert_eq!(
        said.as_deref(),
        Some("This torrent is already in the list.")
    );
    assert_eq!(screen.typed(), "");
    assert_eq!(screen.refusal(), None);
    screen.keys("secondary-4 enter");
    screen.until_closed();
    assert_eq!(screen.selected(), [id]);
    assert!(screen.list_has_focus());
    assert_eq!(screen.read(|view| view.list.rows().len()), 2);

    // Where no sheet may open a toast says so.
    screen.write_link("https://exam");
    screen.select(&[other]);
    screen
        .view
        .update(screen.cx, |view, cx| view.set_filter(Filter::Done, cx));
    screen.drop_files(&[file]);
    assert_eq!(
        screen.until_messages(1),
        ["This torrent is already in the list."]
    );
    assert!(!screen.read(|view| view.choosing.is_open()));
    screen.click("toast action");
    assert_eq!(screen.selected(), [id]);
}

#[gpui::test]
fn several_torrents_that_are_there_already_are_counted(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-same-several", cx);
    let torrents = ["first", "second"].map(Torrent::three);
    let files = [0, 1].map(|at| write(&screen, &format!("{at}.torrent"), &torrents[at].bytes()));
    screen.write_link("https://exam");
    screen.drop_files(&files);
    screen.until("both to wait", |view| view.list.waiting().len() == 2);
    screen.keys("secondary-l secondary-a backspace");
    let all = "2 torrents are already in the list.";
    screen.drop_files(&files);
    assert_eq!(screen.until_messages(1), [all]);
    screen.click("toast close");
    assert_eq!(screen.told(), Vec::<String>::new());
    // The same from the link field, which has nothing left to mend.
    let nobody = SocketAddr::from((Ipv4Addr::LOCALHOST, 9));
    let magnets = torrents.each_ref().map(|torrent| torrent.magnet(nobody));
    screen.paste_text(&magnets.join(" "));
    assert_eq!(screen.until_messages(1), [all]);
    assert_eq!(screen.typed(), "");
    assert_eq!(screen.refusal(), None);
    assert!(!screen.read(|view| view.choosing.is_open()));
    // One of them, given twice, is one.
    screen.drop_files(&[files[1].clone(), files[1].clone()]);
    let sheet = screen.until_files();
    assert_eq!(screen.title_of(&sheet), "second");
}

#[gpui::test]
fn a_torrent_that_is_there_already_keeps_its_folder(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-same-folder", cx);
    let other = screen.folders.0.data.join("other");
    fs::create_dir_all(&other).unwrap();
    let asked = Rc::new(Cell::new(0));
    let count = asked.clone();
    screen.view.update(screen.cx, |view, _| {
        view.pick_path = Rc::new(move |_, _, _| {
            count.set(count.get() + 1);
            Task::ready(Some(other.clone()))
        });
    });
    let file = write(&screen, "same.torrent", &Torrent::three("same").bytes());
    // It waits in its row: no sheet opens under a typing user.
    screen.write_link("https://exam");
    screen.drop_files(std::slice::from_ref(&file));
    let id = screen.until_row();
    screen.until_state(id, "Choose files");
    screen.keys("secondary-l secondary-a backspace");
    let folder = |screen: &mut Screen| {
        let core = screen.read_core();
        let jobs = wait_for(core.list(), PATIENCE).unwrap().unwrap();
        jobs[0].details.folder.clone()
    };
    let before = folder(&mut screen);
    for state in ["Choose files", "Downloading"] {
        screen.until_state(id, state);
        screen.drop_files(std::slice::from_ref(&file));
        let sheet = screen.until_files();
        let said = sheet.read_with(screen.cx, |sheet, _| sheet.message_text());
        assert_eq!(
            said.as_deref(),
            Some("This torrent is already in the list.")
        );
        screen.click("change");
        screen.a_while();
        screen.keys("escape");
        screen.until_closed();
        assert_eq!(asked.get(), 0);
        assert_eq!(folder(&mut screen), before);
        assert_eq!(screen.told(), Vec::<String>::new());
        if state == "Choose files" {
            screen.click("choose same");
            screen.until_files();
            screen.keys("enter");
            screen.until_closed();
        }
    }
}

#[gpui::test]
fn a_link_to_a_torrent_that_is_there_leads_to_its_row(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-same-link", cx);
    let torrent = Torrent::three("same");
    let file = write(&screen, "same.torrent", &torrent.bytes());
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    screen.keys("enter");
    screen.until_closed();
    screen
        .server
        .add_body("/x.torrent", torrent.bytes(), "\"v1\"");
    let link = screen.server.url_for("/x.torrent");
    screen.paste_text(link.as_str());
    screen.until("the failure", |view| {
        view.list.rows().iter().any(|row| row.has_failed())
    });
    let (name, why) = screen.read(|view| {
        let mut rows = view.list.rows().iter();
        let row = rows.find(|row| row.has_failed()).unwrap();
        let why = row.failure_message(&view.surroundings()).unwrap();
        (row.job.name.clone(), why)
    });
    assert_eq!(why, "This torrent is already in the list.");
    let button = format!("show {name}");
    screen.click(Box::leak(button.into_boxed_str()));
    assert_eq!(screen.selected(), [id]);
}

#[gpui::test]
fn another_folder_is_measured_and_forgotten_with_the_sheet(cx: &mut TestAppContext) {
    let ground = Ground::new("torrent-folder");
    let site = Site::new(&ground.server);
    let mut config = site.config(&ground);
    stay_here(&mut config);
    // The disk of the other folder has nothing left.
    config.watch.disk = LookAtDisk::new(|folder: &Path| {
        let is_full = folder.ends_with("full");
        Ok(DiskLook {
            id: if is_full { "stick" } else { "disk" }.to_owned(),
            name: Some(if is_full { "Stick" } else { "Macintosh HD" }.to_owned()),
            free: if is_full { 4096 } else { 1 << 40 },
        })
    });
    let mut screen = open_on(ground, config, cx);
    screen.until("the empty list", |view| {
        view.list.area(Filter::All) == Area::NoDownloads
    });
    let other = screen.folders.0.data.join("full");
    fs::create_dir_all(&other).unwrap();
    let picked = other.clone();
    screen.view.update(screen.cx, |view, _| {
        view.pick_path = Rc::new(move |_, _, _| Task::ready(Some(picked.clone())));
    });
    let torrent = Torrent::three("moved");
    let file = write(&screen, "moved.torrent", &torrent.bytes());
    screen.write_link("https://exam");
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_state(id, "Choose files");
    let folder = |screen: &mut Screen| {
        let core = screen.read_core();
        let jobs = wait_for(core.list(), PATIENCE).unwrap().unwrap();
        jobs[0].details.folder.clone()
    };
    let before = folder(&mut screen);
    screen.click("choose moved");
    let sheet = screen.until_files();
    screen.click("change");
    screen.until("what the other disk has", |view| {
        let sheet = view.choosing.torrent_sheet();
        sheet.is_some()
            && view
                .conditions
                .disk_of(&other)
                .is_some_and(|disk| disk.free == 4096)
    });
    let end = Instant::now() + PATIENCE;
    let said = loop {
        let said = sheet.read_with(screen.cx, |sheet, _| sheet.message_text());
        if let Some(said) = said {
            break said;
        }
        assert!(Instant::now() < end, "nothing is said of the disk");
        screen.a_while();
    };
    assert!(said.starts_with("Not enough space on Stick"), "{said}");
    assert_eq!(folder(&mut screen).as_deref(), Some(&*other));
    // The torrent goes on waiting, for the folder it had.
    screen.keys("escape");
    screen.until_closed();
    let end = Instant::now() + PATIENCE;
    while folder(&mut screen) != before {
        assert!(Instant::now() < end, "the folder is still the other one");
        screen.a_while();
    }
    assert_eq!(screen.state(id), Some("Choose files"));
}

#[gpui::test]
fn a_sheet_neutralises_the_names_of_strangers(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-strangers", cx);
    let name = "a\u{202e}gpj\u{200b}.exe";
    let torrent = Torrent::new(name, &[("b\u{202e}4pm\u{200b}.scr", 100), ("c.txt", 100)]);
    let file = write(&screen, "x.torrent", &torrent.bytes());
    screen.drop_files(&[file]);
    let id = screen.until_row();
    let sheet = screen.until_files();
    let row = screen.read(|view| view.list.get(id).unwrap().name().into_owned());
    let mut shown = sheet.read_with(screen.cx, |sheet, _| sheet.names());
    shown.extend([row, screen.title_of(&sheet)]);
    assert!(
        shown.iter().any(|name| name.contains("4pm.scr")),
        "{shown:?}"
    );
    for name in shown {
        assert!(!name.chars().any(crate::format::is_hidden), "{name:?}");
    }
}

#[gpui::test]
fn a_magnet_link_that_names_no_torrent_is_refused_in_the_link_field(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-empty-magnet", cx);
    for link in ["magnet:?", "MAGNET:?dn=something"] {
        screen.paste_text(link);
        screen.until("the refusal", |view| view.not_a_link.is_some());
        let (text, why) = screen.refusal().unwrap();
        let mistake = "This link has a mistake in it. Copy it again.";
        assert_eq!((&*text, &*why), (link, mistake));
        // It stays there to be mended.
        assert_eq!(screen.typed(), link);
        screen.keys("secondary-a backspace");
    }
    assert!(screen.read(|view| view.list.rows().is_empty()));
}

// ---- the window goes ---------------------------------------------------------

/// The app goes on when the window of this screen is closed, and nothing here
/// ends it.
pub(super) fn goes_on(screen: &mut Screen) {
    screen.app(|cx| cx.set_global(ThemeChoice::Dark));
    screen.keep(|_| panic!("the app has something to do"));
}

fn folder_of(screen: &Screen, id: JobId) -> Option<PathBuf> {
    let jobs = wait_for(screen.read_core().list(), PATIENCE).unwrap();
    let job = jobs.unwrap().into_iter().find(|job| job.id == id).unwrap();
    job.details.folder
}

#[gpui::test]
fn a_torrent_waits_on_when_the_window_goes_with_its_sheet(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-window-goes", cx);
    goes_on(&mut screen);
    let other = screen.folders.0.data.join("other");
    fs::create_dir_all(&other).unwrap();
    let picked = other.clone();
    screen.view.update(screen.cx, |view, _| {
        view.pick_path = Rc::new(move |_, _, _| Task::ready(Some(picked.clone())));
    });
    let file = write(&screen, "x.torrent", &Torrent::three("waits").bytes());
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    let before = folder_of(&screen, id);
    screen.click("change");
    let until_folder = |screen: &mut Screen, folder: Option<&Path>| {
        let end = Instant::now() + PATIENCE;
        while folder_of(screen, id).as_deref() != folder {
            assert!(Instant::now() < end, "the folder is not {folder:?}");
            screen.a_while();
        }
    };
    until_folder(&mut screen, Some(&other));

    screen.close();
    assert!(screen.is_hidden());
    screen.show_again();
    assert!(!screen.read(|view| view.choosing.is_open()));
    assert_eq!(screen.state(id), Some("Choose files"));
    // Nothing was chosen, the folder neither.
    until_folder(&mut screen, before.as_deref());

    // The row asks again, and the sheet hears the keys of this window.
    screen.click("choose waits");
    screen.until_files();
    screen.keys("escape");
    screen.until_closed();
    assert_eq!(screen.state(id), Some("Choose files"));
    // So does the banner.
    screen.press_banner();
    screen.until_files();
    screen.keys("enter");
    screen.until_closed();
    screen.until_state(id, "Downloading");
}

/// In whatever order the window and the choice are dealt with.
#[gpui::test(iterations = 8)]
fn files_that_were_chosen_as_the_window_went_are_downloaded(cx: &mut TestAppContext) {
    // Each time has a folder of its own.
    static TIMES: AtomicUsize = AtomicUsize::new(0);
    let time = TIMES.fetch_add(1, Ordering::Relaxed);
    let (mut screen, _site) = open_torrents(&format!("torrent-window-chosen-{time}"), cx);
    goes_on(&mut screen);
    let file = write(&screen, "x.torrent", &Torrent::three("chosen").bytes());
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    screen.cx.update(|window, cx| {
        crate::tray::close_soon(cx);
        window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    });
    screen.cx.run_until_parked();
    assert!(screen.is_hidden());
    screen.until_state(id, "Downloading");
    screen.show_again();
    assert!(!screen.read(|view| view.choosing.is_open()));
}

#[gpui::test]
fn a_torrent_that_is_there_already_is_told_of_without_a_window(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-window-same", cx);
    goes_on(&mut screen);
    let file = write(&screen, "x.torrent", &Torrent::three("same").bytes());
    screen.drop_files(std::slice::from_ref(&file));
    screen.until_row();
    screen.until_files();
    screen.close();
    // From the picker of the system, which was open when the window went.
    screen
        .view
        .update(screen.cx, |view, cx| view.add_files(vec![file], cx));
    let same = "This torrent is already in the list.";
    assert_eq!(screen.until_messages(1), [same]);
    screen.show_again();
    assert_eq!(screen.until_messages(2)[0], same);
    assert!(!screen.read(|view| view.choosing.is_open()));
}

#[gpui::test]
fn files_that_hang_over_the_window_are_forgotten_with_it(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-window-drag", cx);
    goes_on(&mut screen);
    screen.show("a.zip", JobState::Downloading);
    screen.drag_files(&["/nowhere/a.torrent".into()]);
    assert!(screen.is_drop_target());
    screen.close();
    assert!(screen.is_hidden());
    screen.show_again();
    assert!(!screen.has_drawn("drop target"));
    assert!(!screen.cx.update(|_, cx| cx.has_active_drag()));
}

#[gpui::test]
fn the_pieces_of_a_torrent_are_not_asked_for_without_a_window(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-window-pieces", cx);
    goes_on(&mut screen);
    let file = write(&screen, "x.torrent", &Torrent::three("runs").bytes());
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    screen.keys("enter");
    screen.until_state(id, "Downloading");
    let asks = |screen: &mut Screen| {
        screen.until("the last answer", |view| view.asking_pieces.is_none());
        screen.view.update(screen.cx, |view, cx| {
            view.ask_for_pieces(cx);
            view.asking_pieces.is_some()
        })
    };
    assert!(asks(&mut screen));
    screen.close();
    assert!(!asks(&mut screen));
    screen.show_again();
    assert!(asks(&mut screen));
    // A question that waits for a window to be seen goes with that window.
    screen.until("the last answer", |view| view.asking_pieces.is_none());
    screen.view.update(screen.cx, |view, cx| {
        view.pane.lists.sight.hide(true);
        view.ask_for_pieces(cx);
    });
    screen.a_while();
    assert!(screen.read(|view| view.asking_pieces.is_some()));
    screen.close();
    assert!(screen.read(|view| view.asking_pieces.is_none()));
    screen.show_again();
    screen
        .view
        .update(screen.cx, |view, _| view.pane.lists.sight.hide(false));
    assert!(asks(&mut screen));
}
