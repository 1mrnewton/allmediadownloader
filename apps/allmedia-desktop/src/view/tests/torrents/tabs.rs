//! The tabs of a torrent in the details pane: its files, its peers and its
//! trackers, as another core gives it away.

use allmedia_core::{FilePriority, TorrentLimits};

use super::*;
use crate::details::{Details, Download, Tab, Told, TrackerStatus};

/// So slow that a test has the time to do something in the middle.
const SLOWLY: u64 = 48 * KIB as u64;

impl Screen<'_> {
    /// Adds the torrent, which a peer has, and has it come slowly.
    fn comes_slowly(&mut self, torrent: &Torrent, seeder: &Seeder) -> JobId {
        let file = write(self, "slow.torrent", &torrent.bytes_with(seeder.address));
        self.drop_files(&[file]);
        let id = self.until_row();
        self.until_files();
        self.limit(id, Some(SLOWLY));
        self.keys("enter");
        self.until_closed();
        self.select(&[id]);
        id
    }

    fn limit(&mut self, id: JobId, download: Option<u64>) {
        let core = self.read_core();
        let limits = TorrentLimits {
            download,
            ..TorrentLimits::default()
        };
        wait_for(core.set_torrent_limits(id, limits), PATIENCE)
            .unwrap()
            .unwrap();
    }

    /// Lets seconds go by until the pane shows this.
    #[track_caller]
    fn until_details(&mut self, what: &str, holds: impl Fn(&Download) -> bool) -> Download {
        let end = Instant::now() + PATIENCE;
        loop {
            self.second();
            if let Details::One(download) = self.pane(|pane| pane.shown().clone())
                && holds(&download)
            {
                return *download;
            }
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn ticked(&mut self) -> Vec<bool> {
        let files = self.shown().files;
        files.iter().map(|file| file.ticked).collect()
    }

    fn asked(&mut self) -> usize {
        self.read(|view| view.pane.lists.asked)
    }
}

/// Everything has been said that is shown.
fn is_told(download: &Download) -> bool {
    let torrent = download.torrent.as_ref();
    torrent.is_some_and(|torrent| torrent.told == Told::All)
}

#[gpui::test]
fn a_file_is_left_out_in_the_middle_and_goes_on(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-tabs-files", cx);
    let torrent = Torrent::three("middle");
    let seeder = Seeder::new(&screen, &[&torrent]);
    let id = screen.comes_slowly(&torrent, &seeder);
    screen.keys("secondary-i");
    screen.tab("tab Files");
    let shown = screen.until_details("the second file to come", |it| {
        it.files.len() == 3 && it.files[1].done > 0
    });
    let names = shown.files.iter().map(|file| file.name.to_string());
    assert_eq!(names.collect::<Vec<_>>(), ["a.bin", "b.bin", "c.bin"]);
    assert_eq!(shown.files[1].size, torrent.files[1].1.len() as u64);

    // At once on screen. What there is of it stays, and that is said.
    screen.tab("file 1");
    assert_eq!(screen.ticked(), [true, false, true]);
    assert_eq!(
        screen.told(),
        ["What there is of “b.bin” stays on disk. Tick it again to go on from there."]
    );
    let core = screen.read_core();
    let left_out = |core: &CoreHandle| {
        let details = wait_for(core.torrent(id), PATIENCE).unwrap().unwrap();
        details.files[1].priority == FilePriority::Skip
    };
    screen.until("the core to leave it out", |_| left_out(&core));
    screen.limit(id, None);
    screen.until_state(id, "Seeding");
    let downloads = screen.folders.0.downloads.clone();
    for at in [0, 2] {
        let (path, content) = &torrent.files[at];
        assert!(fs::read(downloads.join(path)).unwrap() == *content);
    }
    let shown = screen.until_details("the others to be there", |it| {
        [0, 2]
            .iter()
            .all(|&at| it.files[at].done == it.files[at].size)
    });
    assert!(shown.files[1].done > 0);
    assert!(shown.files[1].done < shown.files[1].size);
    assert!(!shown.files[1].ticked);

    // And again, with the keyboard.
    screen.tab("tab Files");
    screen.keys("tab space");
    assert_eq!(screen.ticked(), [true; 3]);
    let shown = screen.until_details("all of it", |it| {
        it.files.iter().all(|file| file.done == file.size)
    });
    assert!(shown.files.iter().all(|file| file.ticked));
    screen.until_state(id, "Seeding");
    assert_eq!(torrent.found_in(&downloads), [0, 1, 2]);
}

#[gpui::test]
fn the_last_ticked_file_stays_so(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-tabs-last", cx);
    let file = write(&screen, "x.torrent", &Torrent::three("last").bytes());
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    screen.keys("enter");
    screen.until_state(id, "Downloading");
    screen.select(&[id]);
    screen.keys("secondary-i");
    screen.tab("tab Files");
    screen.until_details("the files", |it| it.files.len() == 3);
    screen.tab("file 0");
    screen.tab("file 2");
    assert_eq!(screen.ticked(), [false, true, false]);
    // Nothing of them is there, so nothing is said of it.
    assert_eq!(screen.told(), Vec::<String>::new());
    screen.tab("file 1");
    assert_eq!(screen.ticked(), [false, true, false]);
    let why = "One file has to stay ticked. To download none of them, pause or remove the torrent.";
    assert_eq!(screen.told(), [why]);
    let core = screen.read_core();
    let wanted = || {
        let details = wait_for(core.torrent(id), PATIENCE).unwrap().unwrap();
        let files = details.files.iter();
        files
            .map(|file| file.priority != FilePriority::Skip)
            .collect::<Vec<_>>()
    };
    screen.until("the core", |_| wanted() == [false, true, false]);
    // What the core says is the same.
    for _ in 0..3 {
        screen.second();
        screen.a_while();
        assert_eq!(screen.ticked(), [false, true, false]);
    }
    // One that is paused can be told as well.
    wait_for(core.pause(id), PATIENCE).unwrap().unwrap();
    screen.until_state(id, "Paused");
    screen.tab("file 2");
    screen.until("the core", |_| wanted() == [false, true, true]);
    assert_eq!(screen.ticked(), [false, true, true]);
}

#[gpui::test]
fn the_peers_and_the_trackers_follow_a_running_torrent(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-tabs-peers", cx);
    let torrent = Torrent::three("peers");
    let seeder = Seeder::new(&screen, &[&torrent]);
    let id = screen.comes_slowly(&torrent, &seeder);
    screen.keys("secondary-i");
    screen.tab("tab Peers");
    let has_peer = |it: &Download| {
        let torrent = it.torrent.as_ref();
        torrent.is_some_and(|it| it.peers.first().is_some_and(|peer| peer.down > 0))
    };
    let shown = screen.until_details("the peer to send", has_peer);
    let peers = shown.torrent.unwrap().peers;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].address, seeder.address.to_string());
    assert_eq!(peers[0].progress, 1.);
    assert!(peers[0].client.is_some());

    screen.tab("tab Trackers");
    let shown = screen.until_details("the tracker", |it| {
        let torrent = it.torrent.as_ref().unwrap();
        torrent.trackers[0].status.is_some()
    });
    let lists = shown.torrent.unwrap();
    assert_eq!(lists.trackers.len(), 1);
    let address = &lists.trackers[0].address;
    assert!(address.starts_with("http://127.0.0.1"), "{address}");
    assert_eq!(lists.trackers[0].status, Some(TrackerStatus::Working));
    assert_eq!(lists.trackers[0].peers, Some(1));
    assert!(lists.trackers[0].next_check.is_some());
    // Nobody asks the DHT here. Peers may still name others, and nobody did.
    assert_eq!((lists.dht, lists.exchange), (None, Some(0)));
    assert!(!lists.is_private);

    // It is gone as soon as the other one is.
    screen.tab("tab Peers");
    drop(seeder);
    screen.until_details("the peer to go", |it| {
        it.torrent.as_ref().unwrap().peers.is_empty()
    });
    assert_eq!(screen.state(id), Some("Downloading"));
}

#[gpui::test]
fn the_core_is_asked_only_while_somebody_looks(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-tabs-asked", cx);
    goes_on(&mut screen);
    let torrent = Torrent::three("asked");
    let file = write(&screen, "x.torrent", &torrent.bytes());
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    screen.keys("enter");
    screen.until_state(id, "Downloading");
    screen.select(&[id]);

    // So many seconds, and how often it was asked in them.
    let seconds = |screen: &mut Screen| {
        let before = screen.asked();
        for _ in 0..5 {
            screen.second();
            screen.a_while();
        }
        screen.asked() - before
    };
    // The pane is closed, and then another tab is open.
    assert_eq!(seconds(&mut screen), 0);
    screen.keys("secondary-i");
    assert_eq!(seconds(&mut screen), 0);
    for name in ["tab Files", "tab Peers", "tab Trackers"] {
        screen.tab(name);
        assert_eq!(seconds(&mut screen), 5, "{name}");
    }
    // Going from one to the other does not ask more often.
    let before = screen.asked();
    for name in ["tab Files", "tab Overview", "tab Peers", "tab Files"] {
        screen.tab(name);
        screen.a_while();
    }
    assert!(screen.asked() <= before + 1);
    screen.tab("tab Overview");
    assert_eq!(seconds(&mut screen), 0);

    // Nobody can see the window. One question waits for that.
    screen.tab("tab Files");
    assert_eq!(seconds(&mut screen), 5);
    let hide = |screen: &mut Screen, is_hidden| {
        let view = screen.view.clone();
        view.update(screen.cx, |view, _| view.pane.lists.sight.hide(is_hidden));
    };
    hide(&mut screen, true);
    assert_eq!(seconds(&mut screen), 0);
    hide(&mut screen, false);
    screen.a_while();
    assert_eq!(seconds(&mut screen), 5);
    // Another download is selected, which is no torrent, and then both.
    let other = screen.show("a.bin", JobState::Paused);
    screen.select(&[other]);
    assert_eq!(seconds(&mut screen), 0);
    screen.select(&[id, other]);
    assert_eq!(seconds(&mut screen), 0);
    screen.select(&[id]);
    assert_eq!(seconds(&mut screen), 5);

    // The window is closed, with the tab open.
    screen.close();
    assert_eq!(seconds(&mut screen), 0);
    screen.show_again();
    assert_eq!(seconds(&mut screen), 5);
    assert_eq!(screen.pane(|pane| pane.tab()), Tab::Files);
    screen.keys("secondary-i");
    assert_eq!(seconds(&mut screen), 0);
}

#[gpui::test]
fn nothing_is_said_before_it_is_known(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-tabs-unknown", cx);
    let torrent = Torrent::three("unknown");
    // Nobody says what is in it.
    let nobody = TcpListener::bind("127.0.0.1:0").unwrap();
    screen.paste_text(&torrent.magnet(nobody.local_addr().unwrap()));
    let id = screen.until_row();
    screen.until_state(id, "Getting details");
    screen.select(&[id]);
    screen.keys("secondary-i");
    let shown = screen.shown();
    assert!(
        !Details::One(Box::new(shown.clone()))
            .tabs()
            .contains(&Tab::Files)
    );
    assert_eq!(shown.torrent.unwrap().told, Told::NoDetails);
    screen.tab("tab Peers");
    screen.second();
    assert_eq!(screen.asked(), 0);

    let seeder = Seeder::new(&screen, &[&torrent]);
    screen.keys("escape");
    let core = screen.read_core();
    wait_for(core.remove(id, false), PATIENCE).unwrap().unwrap();
    screen.until("the row to go", |view| view.list.rows().is_empty());
    let view = screen.view.clone();
    view.update(screen.cx, |view, _| view.pane.lists.sight.hide(true));
    let id = screen.comes_slowly(&torrent, &seeder);
    screen.until_state(id, "Downloading");
    if !screen.read(|view| view.pane.is_open()) {
        screen.keys("secondary-i");
    }
    screen.tab("tab Files");
    // The tab is there, and empty.
    let shown = screen.shown();
    assert!(shown.awaits_files && shown.files.is_empty());
    assert_eq!(shown.torrent.unwrap().told, Told::NotYet);
    view.update(screen.cx, |view, _| view.pane.lists.sight.hide(false));
    let shown = screen.until_details("the files", is_told);
    assert_eq!(shown.files.len(), 3);
}

/// Somebody who connects to nobody, sends nothing of the torrent, and says
/// that their program has this name.
fn stranger(torrent: &Torrent, name: &str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let hash = *torrent.metainfo.info().info_hash().as_bytes();
    let hello = [
        &format!("d1:v{}:", name.len()).into_bytes()[..],
        name.as_bytes(),
        b"e",
    ]
    .concat();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            if stream.read_exact(&mut [0; 68]).is_err() {
                continue;
            }
            let mut answer = b"\x13BitTorrent protocol".to_vec();
            // It speaks the extensions.
            answer.extend([0, 0, 0, 0, 0, 0x10, 0, 0]);
            answer.extend(hash);
            answer.extend(b"-XX0000-abcdefghijkl");
            answer.extend((hello.len() as u32 + 2).to_be_bytes());
            answer.extend([20, 0]);
            answer.extend(&hello);
            let _ = stream.write_all(&answer);
            // Until the other side has enough.
            let _ = stream.read_to_end(&mut Vec::new());
        }
    });
    address
}

#[gpui::test]
fn names_that_strangers_give_are_neutralised_and_cut(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-tabs-names", cx);
    // Of these the file's is as long as a disk takes.
    let long = format!("a\u{202E}gpj.{}", "x".repeat(200));
    let torrent = Torrent::new("names", &[(&long, 40 * KIB), ("sub/b.bin", 40 * KIB)]);
    let name = format!("\u{202E}Evil\u{2066}\n{}", "y".repeat(10_000));
    let address = stranger(&torrent, &name);
    let file = write(&screen, "x.torrent", &torrent.bytes_with(address));
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    screen.keys("enter");
    screen.until_state(id, "Downloading");
    screen.select(&[id]);
    screen.keys("secondary-i");
    screen.tab("tab Peers");
    let shown = screen.until_details("the stranger", |it| {
        let torrent = it.torrent.as_ref().unwrap();
        let first = torrent.peers.first();
        first.is_some_and(|peer| peer.client.is_some())
    });
    let client = shown.torrent.unwrap().peers[0].client.clone().unwrap();
    assert!(client.starts_with("Evil\u{FFFD}yyy"), "{client}");
    assert!(client.chars().count() <= 301);
    let names = shown.files.iter().map(|file| file.name.to_string());
    let names: Vec<_> = names.collect();
    assert_eq!(
        names,
        [long.replace('\u{202E}', ""), "sub/b.bin".to_owned()]
    );
}

#[test]
fn a_client_with_a_name_of_any_length_is_shown_cut() {
    // The torrent crate keeps little of it. What the window does holds for
    // all of it too.
    let name = format!("\u{202E}\u{2067}{}\u{200F}", "y".repeat(10_000));
    let shown = crate::torrents::title(&name);
    assert_eq!(shown, format!("{}…", "y".repeat(300)));
}

#[gpui::test]
fn a_private_torrent_says_that_it_uses_trackers_only(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-tabs-private", cx);
    let mut torrent = Torrent::three("private");
    let secret = Item::from(1).encode();
    let bytes = torrent.bytes();
    let bytes = bytes.strip_suffix(b"ee").unwrap();
    let bytes = [bytes, b"7:private", &secret, b"ee"].concat();
    torrent.metainfo = Metainfo::from_bytes(&bytes).unwrap();
    let seeder = Seeder::new(&screen, &[&Torrent::three("other")]);
    let file = write(&screen, "x.torrent", &torrent.bytes_with(seeder.address));
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    screen.keys("enter");
    screen.until_state(id, "Downloading");
    screen.select(&[id]);
    screen.keys("secondary-i");
    screen.tab("tab Trackers");
    let shown = screen.until_details("the trackers", is_told);
    let lists = shown.torrent.unwrap();
    assert!(lists.is_private);
    assert_eq!(
        (lists.trackers.len(), lists.dht, lists.exchange),
        (1, None, None)
    );
    // So it stays while it rests, where others wait for the DHT.
    let core = screen.read_core();
    wait_for(core.pause(id), PATIENCE).unwrap().unwrap();
    screen.until_state(id, "Paused");
    let lists = screen.shown().torrent.unwrap();
    assert_eq!((lists.dht, lists.exchange), (None, None));
}

#[gpui::test]
fn the_keys_go_through_the_tabs_of_a_torrent(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-tabs-keys", cx);
    let file = write(&screen, "x.torrent", &Torrent::three("keys").bytes());
    screen.drop_files(&[file]);
    let id = screen.until_row();
    screen.until_files();
    screen.keys("enter");
    screen.until_state(id, "Downloading");
    screen.select(&[id]);
    for theme in [ThemeChoice::Light, ThemeChoice::Dark] {
        screen.cx.update(|window, cx| {
            cx.set_global(theme.theme(window.appearance()));
            window.refresh();
        });
        screen.focus_list();
        screen.keys("secondary-i");
        // The button of the row, and then the pane.
        while !screen.pane_has_focus() {
            screen.keys("tab");
        }
        screen.keys("right right");
        assert_eq!(screen.pane(|pane| pane.tab()), Tab::Files);
        screen.until_details("the files", |it| it.files.len() == 3);
        // All files are one stop, with the ring on one of them.
        screen.keys("tab down down");
        let (ring, row) = (screen.at("ring file"), screen.at("file 2"));
        assert!(row.contains(&ring.center()) && ring.size.width <= row.size.width);
        screen.keys("space");
        assert_eq!(screen.ticked(), [true, true, false]);
        screen.keys("space up up");
        assert_eq!(screen.ticked(), [true; 3]);
        // What only is to be read has no stop: after the tabs comes Close.
        for tab in [Tab::Peers, Tab::Trackers] {
            screen.keys(if tab == Tab::Peers {
                "shift-tab right"
            } else {
                "right"
            });
            assert_eq!(screen.pane(|pane| pane.tab()), tab);
            screen.until_details("the lists", is_told);
            screen.keys("tab");
            assert!(screen.pane_has_focus());
            screen.keys("tab");
            assert!(screen.field_has_focus());
            screen.keys("shift-tab shift-tab");
            assert!(screen.pane_has_focus());
        }
        // Escape goes back to the list, and the pane stays.
        screen.keys("escape");
        assert!(screen.list_has_focus());
        assert!(screen.read(|view| view.pane.is_open()));
        screen.tab("tab Overview");
        screen.keys("secondary-i");
        assert!(!screen.read(|view| view.pane.is_open()));
    }
}
