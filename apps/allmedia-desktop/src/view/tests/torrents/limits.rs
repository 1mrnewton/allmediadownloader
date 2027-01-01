//! The limits of one torrent, set in its row menu, and what comes of them for
//! another core that takes it.

use allmedia_core::{TorrentDetails, TorrentLimits};

use super::{super::super::limits::Kind, *};

/// A core that takes torrents from the one of the window.
struct Taker(CoreHandle);

impl Taker {
    fn new(screen: &Screen, name: &str) -> Self {
        let dir = screen.folders.0.data.join(name);
        let mut config = CoreConfig::new(dir.join("downloads"));
        stay_here(&mut config);
        Self(Core::start(config).unwrap())
    }

    fn add(&self, torrent: &Torrent, from: SocketAddr) -> JobId {
        let file = TorrentFile::Bytes(torrent.bytes_with(from).into());
        wait_for(self.0.add(AddRequest::torrent(file)), PATIENCE)
            .unwrap()
            .unwrap()
    }

    /// How many bytes of it are there.
    fn has(&self, id: JobId) -> u64 {
        let details = wait_for(self.0.torrent(id), PATIENCE).unwrap().unwrap();
        details.files.iter().map(|file| file.has).sum()
    }
}

impl Drop for Taker {
    fn drop(&mut self) {
        let _ = wait_for(self.0.shutdown(), PATIENCE);
    }
}

impl Torrent {
    fn length(&self) -> u64 {
        self.files.iter().map(|(_, it)| it.len() as u64).sum()
    }
}

impl Screen<'_> {
    /// Has this torrent seeded from its files, which are there already.
    fn seeds(&mut self, torrent: &Torrent, name: &str) -> JobId {
        for (path, content) in &torrent.files {
            let path = self.folders.0.downloads.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let before = self.read(|view| view.list.rows().len());
        let file = write(self, &format!("{name}.torrent"), &torrent.bytes());
        self.drop_files(&[file]);
        self.until("the row", |view| view.list.rows().len() == before + 1);
        self.until_files();
        self.keys("enter");
        self.until_closed();
        let id = self.read(|view| {
            let mut rows = view.list.rows().iter();
            rows.find(|row| row.name() == name).unwrap().job.id
        });
        self.until_state(id, "Seeding");
        // The row says so as soon as the files are there. That it sends is
        // told with the progress, a little later.
        self.until("it to send", |view| {
            let row = view.list.get(id).unwrap();
            row.torrent().unwrap().is_seeding()
        });
        id
    }

    fn torrent(&mut self, id: JobId) -> TorrentDetails {
        let core = self.read_core();
        wait_for(core.torrent(id), PATIENCE).unwrap().unwrap()
    }

    /// The general ratio is no end for anybody.
    fn seeds_for_ever(&mut self) {
        let core = self.read_core();
        let never = RatioLimit {
            on: false,
            tenths: 10,
        };
        wait_for(core.change_setting(Change::SeedRatio(never)), PATIENCE)
            .unwrap()
            .unwrap();
    }

    fn limits(&mut self, id: JobId) -> TorrentLimits {
        self.read(|view| view.list.get(id).unwrap().torrent().unwrap().limits)
    }

    /// Waits until the row knows that its limits are so.
    fn until_limits(&mut self, id: JobId, holds: impl Fn(&TorrentLimits) -> bool) {
        self.until("the limits", |view| {
            holds(&view.list.get(id).unwrap().torrent().unwrap().limits)
        });
    }

    fn until_no_dialog(&mut self) {
        self.until("no dialog", |view| view.limit_dialog().is_none());
    }

    fn no_from_limit(&mut self) -> Option<String> {
        let dialog = self.read(MainView::limit_dialog).expect("a dialog");
        dialog.read_with(self.cx, |dialog, cx| dialog.error(cx))
    }
}

#[gpui::test]
fn an_upload_limit_from_the_row_menu_is_for_one_torrent(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-limits-upload", cx);
    screen.seeds_for_ever();
    let (slow, fast) = (Torrent::three("slow"), Torrent::three("fast"));
    let slow_id = screen.seeds(&slow, "slow");
    let fast_id = screen.seeds(&fast, "fast");

    // One of the speeds in the menu, and then one of the user's own.
    screen.press("row slow", MouseButton::Right);
    screen.click("item Limit upload");
    screen.click("item 512 KB/s");
    screen.until_limits(slow_id, |limits| limits.upload == Some(512 * 1024));
    screen.press("row slow", MouseButton::Right);
    screen.click("item Limit upload");
    screen.click("item Custom…");
    for (text, error) in [
        ("0", "Enter a number from 1 to 999,999."),
        ("fast", "Enter a number from 1 to 999,999."),
    ] {
        screen.keys("secondary-a");
        screen.cx.simulate_input(text);
        screen.keys("enter");
        assert_eq!(screen.no_from_limit().as_deref(), Some(error));
    }
    assert_eq!(screen.limits(slow_id).upload, Some(512 * 1024));
    screen.keys("secondary-a");
    screen.cx.simulate_input("1");
    screen.click("limit action");
    screen.until_no_dialog();
    assert!(screen.list_has_focus());
    screen.until_limits(slow_id, |limits| limits.upload == Some(1024));
    assert_eq!(screen.limits(fast_id), TorrentLimits::default());

    // By the time all of the one is there, little of the other can be: at
    // this speed all of it takes a quarter of an hour.
    let address = screen.torrent(slow_id).listens_at.unwrap();
    let taker = Taker::new(&screen, "taker");
    let slow_there = taker.add(&slow, address);
    let fast_there = taker.add(&fast, address);
    screen.until("the fast one", |_| taker.has(fast_there) == fast.length());
    let has = taker.has(slow_there);
    assert!(has < slow.length() / 2, "{has}");

    screen.press("row slow", MouseButton::Right);
    screen.click("item Limit upload");
    screen.click("item As in Settings");
    screen.until_limits(slow_id, |limits| *limits == TorrentLimits::default());
    screen.until("the slow one", |_| taker.has(slow_there) == slow.length());
    assert_eq!(screen.told(), Vec::<String>::new());
}

#[gpui::test]
fn an_own_ratio_ends_the_seeding_and_the_row_says_so(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-limits-ratio", cx);
    screen.seeds_for_ever();
    let torrent = Torrent::three("half");
    let id = screen.seeds(&torrent, "half");
    screen.press("row half", MouseButton::Right);
    screen.click("item Seed until");
    screen.click("item Ratio 0.5");
    screen.until_limits(id, |limits| {
        limits
            .seeding
            .is_some_and(|it| it.ratio.on && it.ratio.tenths == 5 && !it.time.on)
    });
    let address = screen.torrent(id).listens_at.unwrap();
    let taker = Taker::new(&screen, "taker");
    taker.add(&torrent, address);
    screen.until_state(id, "Done");
    let facts = screen.facts(id);
    assert_eq!(facts.len(), 2, "{facts:?}");
    assert!(facts[0].starts_with("ratio "));
    assert_eq!(facts[1], "ratio limit reached");

    // Without that limit it goes on until the user has enough.
    screen.press("row half", MouseButton::Right);
    screen.click("item Seed until");
    screen.click("item As in Settings");
    screen.until_limits(id, |limits| limits.seeding.is_none());
    screen.press("row half", MouseButton::Right);
    screen.click("item Seed again");
    screen.until_state(id, "Seeding");
    assert_eq!(screen.limits(id), TorrentLimits::default());
    let other = Taker::new(&screen, "other");
    let address = screen.torrent(id).listens_at.unwrap();
    let there = other.add(&torrent, address);
    screen.until("all of it", |_| other.has(there) == torrent.length());
    assert_eq!(screen.state(id), Some("Seeding"));
    assert_eq!(screen.told(), Vec::<String>::new());
}

#[gpui::test]
fn the_limits_are_set_with_keys_alone(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-limits-keys", cx);
    let id = screen.seeds(&Torrent::three("keys"), "keys");
    screen.focus_list();
    screen.select(&[id]);
    // The first letters of an item lead to it, and Right opens its menu.
    screen.keys("alt-enter");
    screen.cx.simulate_input("limit u");
    screen.keys("right");
    screen.cx.simulate_input("custom");
    screen.keys("enter");
    assert!(screen.read(|view| view.limit_dialog().is_some()));
    // The general number stands there. Up goes a step on.
    screen.keys("up enter");
    screen.until_no_dialog();
    let first = (256 + 64) * 1024;
    screen.until_limits(id, |limits| limits.upload == Some(first));
    assert!(screen.list_has_focus());

    // Escape closes it, and so does Cancel, which Tab leads to.
    for keys in ["5 escape escape", "tab enter"] {
        screen.view.update_in(screen.cx, |view, window, cx| {
            view.ask_for_limit(&[id], Kind::Upload, window, cx);
        });
        screen.cx.run_until_parked();
        screen.keys(keys);
        screen.until_no_dialog();
    }
    screen.a_while();
    assert_eq!(screen.limits(id).upload, Some(first));
    // No other kind of download has these.
    let other = screen.show("a.bin", JobState::Paused);
    let counted = |screen: &mut Screen, ids: &[JobId]| {
        let view = screen.view.clone();
        view.update(screen.cx, |view, cx| view.limit_entries(ids, cx).len())
    };
    assert_eq!(counted(&mut screen, &[other]), 0);
    assert_eq!(counted(&mut screen, &[id, other]), 0);
    // This one has arrived: there is nothing to slow down.
    assert_eq!(counted(&mut screen, &[id]), 2);
}

#[gpui::test]
fn the_dialog_goes_with_its_window(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-limits-window", cx);
    goes_on(&mut screen);
    let id = screen.seeds(&Torrent::three("window"), "window");
    screen.view.update_in(screen.cx, |view, window, cx| {
        view.ask_for_limit(&[id], Kind::Ratio, window, cx);
    });
    assert!(screen.read(|view| view.limit_dialog().is_some()));
    screen.close();
    screen.show_again();
    assert!(screen.read(|view| view.limit_dialog().is_none()));
    assert_eq!(screen.limits(id), TorrentLimits::default());
}

#[gpui::test]
fn the_dialog_speaks_of_one_torrent_or_of_several(cx: &mut TestAppContext) {
    let (mut screen, _site) = open_torrents("torrent-limits-words", cx);
    let one = screen.seeds(&Torrent::three("one"), "one");
    let two = screen.seeds(&Torrent::three("two"), "two");
    for (ids, kind, title, explained) in [
        (
            &[one][..],
            Kind::Ratio,
            "Stop seeding “one” by itself",
            "It stops when it has uploaded",
        ),
        (
            &[one, two],
            Kind::Ratio,
            "Stop seeding 2 torrents by themselves",
            "Each stops when it has uploaded",
        ),
        (
            &[one, two],
            Kind::Time,
            "Stop seeding 2 torrents by themselves",
            "Each stops when it has been seeding",
        ),
        (
            &[one, two],
            Kind::Upload,
            "Limit the upload of 2 torrents",
            "The limit in Settings counts as well",
        ),
    ] {
        screen.view.update_in(screen.cx, |view, window, cx| {
            view.ask_for_limit(ids, kind, window, cx);
        });
        let dialog = screen.read(MainView::limit_dialog).expect("a dialog");
        dialog.read_with(screen.cx, |dialog, _| {
            let said = dialog.says();
            assert_eq!(said.0, title);
            assert!(said.1.starts_with(explained), "{}", said.1);
        });
        screen.cx.run_until_parked();
        screen.keys("escape");
        screen.until_no_dialog();
    }
}
