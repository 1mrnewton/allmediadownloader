//! Torrents, made on the spot. All of it stays on 127.0.0.1, and nobody asks
//! the DHT: neither the cores here nor `amd`, which is told its address.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Mutex,
};

use allmedia_core::{
    AddRequest, Change, Choice, Core, CoreConfig, CoreHandle, JobId, JobState, JobView,
    TorrentFile, settings::RatioLimit,
};
use allmedia_torrent::{InfoHash, Metainfo, bencode::Item};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use super::*;

const PIECE: usize = 32 * KIB;

/// A torrent and what is in it.
struct Torrent {
    metainfo: Metainfo,
    files: Vec<(PathBuf, Vec<u8>)>,
}

impl Torrent {
    /// The folder `Album` with three files. The first ends where a piece does,
    /// so it can be had without the others.
    fn new(tracker: &str) -> Self {
        let files = [
            ("one.bin", 10 * PIECE),
            ("two.bin", 200 * KIB + 7),
            ("more/three.bin", 250 * KIB + 3),
        ];
        Self::of(tracker, files)
    }

    /// The same folder with these files.
    fn of<const FILES: usize>(tracker: &str, files: [(&str, usize); FILES]) -> Self {
        let contents = files.map(|(_, length)| allmedia_testkit::body_salted(length, length));
        let hashes = contents.concat();
        let hashes = hashes.chunks(PIECE).map(InfoHash::of);
        let hashes: Vec<u8> = hashes.flat_map(|hash| *hash.as_bytes()).collect();
        let entry = |(path, length): (&str, usize)| {
            Item::dict([
                ("length", Item::from(length as i64)),
                ("path", Item::list(path.split('/').map(Item::from))),
            ])
        };
        let info = Item::dict([
            ("files", Item::list(files.map(entry))),
            ("name", Item::from("Album")),
            ("piece length", Item::from(PIECE as i64)),
            ("pieces", Item::from(hashes)),
        ]);
        let mut bytes = b"d8:announce".to_vec();
        bytes.extend(Item::from(tracker).encode());
        bytes.extend(b"4:info");
        bytes.extend(info.encode());
        bytes.push(b'e');
        let paths = files.map(|(path, _)| Path::new("Album").join(path));
        Self {
            metainfo: Metainfo::from_bytes(&bytes).unwrap(),
            files: paths.into_iter().zip(contents).collect(),
        }
    }

    /// Whether the file at `at` is below `folder` and right.
    fn is_in(&self, folder: &Path, at: usize) -> bool {
        let (path, content) = &self.files[at];
        std::fs::read(folder.join(path)).is_ok_and(|bytes| bytes == *content)
    }

    #[track_caller]
    fn assert_in(&self, sandbox: &Sandbox) {
        assert!((0..3).all(|at| self.is_in(&sandbox.path("out"), at)));
        let all = ["Album/more/three.bin", "Album/one.bin", "Album/two.bin"];
        assert_eq!(sandbox.files("out"), all, "and nothing else");
    }

    fn save_as(&self, path: &Path) -> String {
        std::fs::write(path, self.metainfo.to_bytes()).unwrap();
        path.to_str().unwrap().to_owned()
    }
}

/// A core that has a torrent, or some of its files, and gives them to others.
struct Seeder {
    core: CoreHandle,
    id: JobId,
    address: SocketAddr,
}

impl Seeder {
    /// `files` are the numbers of those that it has.
    async fn new(sandbox: &Sandbox, torrent: &Torrent, files: &[usize]) -> Self {
        let folder = sandbox.path(&format!("seeder-{}", files.len()));
        for at in files {
            let (path, content) = &torrent.files[*at];
            let path = folder.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let mut config = CoreConfig::new(folder);
        config.timetable = false;
        config.torrents.ip = IpAddr::from([127, 0, 0, 1]);
        config.torrents.port = Some(0);
        config.torrents.dht = Some(false);
        let core = Core::spawn(config).await.unwrap();
        // It gives as often as it is asked.
        let never = RatioLimit {
            on: false,
            tenths: 10,
        };
        core.change_setting(Change::SeedRatio(never)).await.unwrap();
        let mut request = AddRequest::torrent(TorrentFile::Bytes(torrent.bytes()));
        request.ask = allmedia_core::Ask::Always;
        let id = core.add(request).await.unwrap();
        let choice = Choice::Torrent {
            files: files.to_vec(),
            folder: None,
            sequential: false,
            seed_limit: None,
        };
        core.choose(id, choice).await.unwrap();
        let has_all = |job: &JobView| job.state == JobState::Completed;
        while !core.list().await.unwrap().iter().all(has_all) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let address = loop {
            if let Some(address) = core.torrent(id).await.unwrap().listens_at {
                break address;
            }
        };
        assert!(address.ip().is_loopback());
        Self { core, id, address }
    }

    fn magnet(&self, torrent: &Torrent) -> String {
        let magnet = torrent.metainfo.magnet();
        magnet.with_peer(&self.address.to_string()).to_string()
    }

    /// What it has sent once nobody is connected any more.
    async fn sent(&self) -> u64 {
        loop {
            let jobs = self.core.list().await.unwrap();
            let job = jobs.into_iter().find(|job| job.id == self.id).unwrap();
            let torrent = job.details.torrent.unwrap();
            if torrent.peers == 0 && torrent.uploaded > 0 {
                return torrent.uploaded;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn stop(self) {
        self.core.shutdown().await.unwrap();
    }
}

impl Torrent {
    fn bytes(&self) -> Arc<[u8]> {
        self.metainfo.to_bytes().into()
    }

    fn length(&self) -> usize {
        self.files.iter().map(|(_, content)| content.len()).sum()
    }
}

/// A tracker that names the same peer to everybody. Its link has a key.
struct Tracker {
    link: String,
    peer: Arc<Mutex<Option<SocketAddr>>>,
}

impl Tracker {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let link = format!("http://{}/tok3n/announce", listener.local_addr().unwrap());
        let peer = Arc::new(Mutex::new(None));
        let named = peer.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut answer = b"d8:intervali60e5:peers".to_vec();
                match *named.lock().unwrap() {
                    Some(SocketAddr::V4(peer)) => {
                        answer.extend(b"6:");
                        answer.extend(peer.ip().octets());
                        answer.extend(peer.port().to_be_bytes());
                    }
                    _ => answer.extend(b"0:"),
                }
                answer.push(b'e');
                tokio::spawn(async move {
                    let _ = stream.read(&mut [0; 4096]).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        answer.len()
                    );
                    let _ = stream.write_all(&[head.as_bytes(), &answer].concat()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { link, peer }
    }

    fn names(&self, seeder: &Seeder) {
        *self.peer.lock().unwrap() = Some(seeder.address);
    }
}

fn command(sandbox: &Sandbox, args: &[&str]) -> Command {
    let mut command = sandbox.command(args);
    command.env("ALLMEDIA_TORRENT_IP", "127.0.0.1");
    command
}

fn run(sandbox: &Sandbox, args: &[&str]) -> Ran {
    finish(command(sandbox, args).spawn().unwrap())
}

/// Starts the command, and gives what tells what it has said so far.
#[cfg(unix)]
fn watched(sandbox: &Sandbox, args: &[&str]) -> (Child, impl Fn() -> String + use<>) {
    let said = sandbox.path("said");
    let mut command = command(sandbox, args);
    command.stderr(std::fs::File::create(&said).unwrap());
    let child = command.spawn().unwrap();
    (child, move || std::fs::read_to_string(&said).unwrap())
}

#[track_caller]
fn assert_saved_all(sandbox: &Sandbox, torrent: &Torrent, ran: &Ran) {
    torrent.assert_in(sandbox);
    let album = sandbox.path("out").join("Album");
    let begin = format!("Downloading {} (3 files, 770 KB)\n", album.display());
    let end = format!("Saved {} (3 files, 770 KB)\n", album.display());
    assert!(ran.err.contains(&begin), "{}", ran.err);
    assert!(ran.err.ends_with(&end), "{}", ran.err);
    assert_eq!(sandbox.files("data"), [""; 0], "nothing is left of it");
    let all = [&*ran.err, &sandbox.log()].concat();
    assert!(!all.contains("tok3n"), "{all}");
}

/// In all three ways to name one. That the command ends at all says that it
/// gives nothing to others afterwards; the tests of the core say it too.
#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_ends_in_all_its_files() {
    let sandbox = Sandbox::new("torrent");
    let tracker = Tracker::new().await;
    let torrent = Torrent::new(&tracker.link);
    let seeder = Seeder::new(&sandbox, &torrent, &[0, 1, 2]).await;
    tracker.names(&seeder);
    let page = Page::new(
        "/get/7",
        "application/x-bittorrent",
        torrent.metainfo.to_bytes(),
    );
    let link = format!("{}/get/7", serve_pages(vec![page]).await);
    let file = torrent.save_as(&sandbox.path("a.torrent"));
    let magnet = seeder.magnet(&torrent);
    for (source, first) in [
        (&magnet, "Asking others what is in the torrent…\n"),
        (&file, "Looking at the torrent…\n"),
        (&link, LOOKING),
    ] {
        let ran = run(&sandbox, &["get", source]).ok();
        assert!(ran.err.starts_with(first), "{}", ran.err);
        assert_saved_all(&sandbox, &torrent, &ran);
        std::fs::remove_dir_all(sandbox.path("out")).unwrap();
    }

    // Who gives it a name wants the torrent file.
    let out = sandbox.path("out").join("b.torrent");
    run(&sandbox, &["get", &link, "-o", out.to_str().unwrap()]).ok();
    assert_eq!(std::fs::read(out).unwrap(), torrent.metainfo.to_bytes());
    seeder.stop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_file_goes_on_where_it_was_stopped() {
    let sandbox = Sandbox::new("torrent-resume");
    goes_on(&sandbox, |torrent| {
        torrent.save_as(&sandbox.path("a.torrent"))
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_magnet_link_goes_on_where_it_was_stopped() {
    let sandbox = Sandbox::new("magnet-resume");
    goes_on(&sandbox, |torrent| torrent.metainfo.magnet().to_string()).await;
}

/// The first who gives it has one file, and the second has them all.
#[cfg(unix)]
async fn goes_on(sandbox: &Sandbox, source: impl Fn(&Torrent) -> String) {
    use std::os::unix::fs::PermissionsExt;

    let tracker = Tracker::new().await;
    let torrent = Torrent::new(&tracker.link);
    let seeder = Seeder::new(sandbox, &torrent, &[0]).await;
    tracker.names(&seeder);
    let source = source(&torrent);
    let args = ["get", &source];
    let child = command(sandbox, &args).spawn().unwrap();
    let out = sandbox.path("out");
    until("the first file", || torrent.is_in(&out, 0)).await;
    interrupt(&child);
    let ran = finish(child).stopped();
    let end = "Paused at 320 KB of 770 KB. Run the same command again to resume.\n";
    assert!(ran.err.ends_with(end), "{}", ran.err);
    seeder.stop().await;

    // What is kept of it has the key of the tracker in it.
    let kept = sandbox.files("data");
    let is_kept = |end: &str| kept.iter().any(|file| file.ends_with(end));
    assert!(is_kept(".torrent") && is_kept(".resume"), "{kept:?}");
    let mut folders = vec![sandbox.path("data")];
    while let Some(folder) = folders.pop() {
        let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700, "{}", folder.display());
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => folders.push(path),
                false => assert_eq!(mode(&path), 0o600, "{}", path.display()),
            }
        }
    }

    // Another download has a record of its own, and leaves this one alone.
    let server = serve(ServerConfig::new(10 * KIB)).await;
    let link = server.url();
    let elsewhere = sandbox.path("elsewhere");
    let elsewhere = elsewhere.to_str().unwrap();
    run(sandbox, &["get", link.as_str(), "-d", elsewhere]).ok();
    assert_eq!(sandbox.files("data"), kept);

    // Nobody gives it now. What there is counts all the same.
    let (child, said) = watched(sandbox, &args);
    let begin = format!(
        "Downloading {} (3 files, 770 KB; 320 KB saved by the last run)\n",
        out.join("Album").display()
    );
    until("what was saved", || said().contains(&begin)).await;
    interrupt(&child);
    finish(child).stopped();
    assert!(said().ends_with(end), "{}", said());

    let seeder = Seeder::new(sandbox, &torrent, &[0, 1, 2]).await;
    tracker.names(&seeder);
    run(sandbox, &args).ok();
    torrent.assert_in(sandbox);
    assert_eq!(sandbox.files("data"), [""; 0]);
    let rest = torrent.length() - 10 * PIECE;
    assert_eq!(seeder.sent().await, rest as u64);
    seeder.stop().await;
}

/// Its files have their names from the start, so the new ones go beside them.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_record_of_a_torrent_leaves_its_files() {
    let sandbox = Sandbox::new("torrent-damaged");
    let tracker = Tracker::new().await;
    let torrent = Torrent::new(&tracker.link);
    let page = Page::new(
        "/get/7",
        "application/x-bittorrent",
        torrent.metainfo.to_bytes(),
    );
    let link = format!("{}/get/7", serve_pages(vec![page]).await);
    let file = torrent.save_as(&sandbox.path("a.torrent"));
    let out = sandbox.path("out");
    for source in [&link, &file] {
        let seeder = Seeder::new(&sandbox, &torrent, &[0]).await;
        tracker.names(&seeder);
        let args = ["get", source];
        let child = command(&sandbox, &args).spawn().unwrap();
        until("the first file", || torrent.is_in(&out, 0)).await;
        interrupt(&child);
        finish(child).stopped();
        seeder.stop().await;
        let records = sandbox.databases();
        let [record] = records.as_slice() else {
            panic!("{records:?}");
        };
        let record = sandbox.path("data").join(record);
        std::fs::write(&record, "no database").unwrap();

        let seeder = Seeder::new(&sandbox, &torrent, &[0, 1, 2]).await;
        tracker.names(&seeder);
        let ran = run(&sandbox, &args).ok();
        let said = format!(
            " The download starts over. If that run left unfinished files of the torrent in {}, \
             they are still there and can be deleted.\n",
            out.display()
        );
        assert!(ran.err.contains(&said), "{}", ran.err);
        assert!(!ran.err.contains(".amdpart"), "{}", ran.err);
        assert!(torrent.is_in(&out, 0), "what the last run left");
        let apart = out.join("Album (1)");
        assert!((0..3).all(|at| torrent.is_in(&apart, at)), "{}", ran.err);
        seeder.stop().await;
        for folder in ["out", "data", "seeder-1", "seeder-3"] {
            std::fs::remove_dir_all(sandbox.path(folder)).unwrap();
        }
    }
}

/// It has so many pieces that it takes a while to see that none is there.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_new_torrent_has_no_files_to_check() {
    const PIECES: usize = 100_000;
    const PIECE: usize = 16 * KIB;
    let sandbox = Sandbox::new("torrent-new");
    let tracker = Tracker::new().await;
    let info = Item::dict([
        ("length", Item::from((PIECES * PIECE) as i64)),
        ("name", Item::from("large.bin")),
        ("piece length", Item::from(PIECE as i64)),
        ("pieces", Item::from(vec![7; 20 * PIECES])),
    ]);
    let mut bytes = b"d8:announce".to_vec();
    bytes.extend(Item::from(&*tracker.link).encode());
    bytes.extend(b"4:info");
    bytes.extend(info.encode());
    bytes.push(b'e');
    let file = sandbox.path("a.torrent");
    std::fs::write(&file, bytes).unwrap();
    let (child, said) = watched(&sandbox, &["get", file.to_str().unwrap()]);
    until("the peers", || said().contains("  0 peers\n")).await;
    interrupt(&child);
    assert_eq!(finish(child).code, Some(130));
    assert!(!said().contains("checking the files"), "{}", said());
}

/// Nobody has it. The lines are for a terminal that is none.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_that_nobody_has_says_so() {
    let sandbox = Sandbox::new("torrent-alone");
    let tracker = Tracker::new().await;
    let torrent = Torrent::new(&tracker.link);
    let file = torrent.save_as(&sandbox.path("a.torrent"));
    let (child, said) = watched(&sandbox, &["get", &file]);
    until("the peers", || said().contains("  0 peers\n")).await;
    let nobody = "  nobody to download from for ";
    until("the silence", || said().contains(nobody)).await;
    interrupt(&child);
    assert_eq!(finish(child).code, Some(130));
    let said = said();
    assert!(
        !said.contains("server") && !said.contains(" conn"),
        "{said}"
    );

    // Nothing of that is in the way of the next run.
    let seeder = Seeder::new(&sandbox, &torrent, &[0, 1, 2]).await;
    tracker.names(&seeder);
    let ran = run(&sandbox, &["get", &file]).ok();
    assert_saved_all(&sandbox, &torrent, &ran);
    seeder.stop().await;
}

/// A file that is to be empty is made at once, and complete with that. It is
/// not in the way of the next run either.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_file_does_not_send_the_next_run_elsewhere() {
    let sandbox = Sandbox::new("torrent-empty-file");
    let tracker = Tracker::new().await;
    let files = [("one.bin", 3 * PIECE + 1), ("more/empty.txt", 0)];
    let torrent = Torrent::of(&tracker.link, files);
    let content = torrent.metainfo.to_bytes();
    let page = Page::new("/get/7", "application/x-bittorrent", content);
    let link = format!("{}/get/7", serve_pages(vec![page]).await);
    let args = ["get", &link];
    let out = sandbox.path("out");
    // Nobody has it yet.
    for run in 1..=4 {
        let mut args = args.to_vec();
        match run {
            // The folder was deleted meanwhile.
            3 => std::fs::remove_dir_all(&out).unwrap(),
            // Another way to ask for it.
            4 => args.extend(["-H", "X-Way: another"]),
            _ => {}
        }
        let (child, said) = watched(&sandbox, &args);
        until("the peers", || said().contains("  0 peers\n")).await;
        until("the empty file", || torrent.is_in(&out, 1)).await;
        interrupt(&child);
        assert_eq!(finish(child).code, Some(130));
        let end = "Stopped before anything was downloaded. Run the same command again to go on.\n";
        assert!(said().ends_with(end), "{}", said());
    }

    let seeder = Seeder::new(&sandbox, &torrent, &[0, 1]).await;
    tracker.names(&seeder);
    let ran = run(&sandbox, &args).ok();
    assert!((0..2).all(|at| torrent.is_in(&out, at)), "{}", ran.err);
    assert_eq!(
        sandbox.files("out"),
        ["Album/more/empty.txt", "Album/one.bin"]
    );
    assert_eq!(sandbox.files("data"), [""; 0]);
    seeder.stop().await;
}

/// The header only serves to get the torrent file. To begin anew for another
/// one would leave what is complete, the empty files among it, and send the
/// rest to `Album (1)`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_goes_on_with_other_headers_too() {
    let sandbox = Sandbox::new("torrent-headers");
    let tracker = Tracker::new().await;
    let files = [
        ("one.bin", 10 * PIECE),
        ("empty.txt", 0),
        ("sub/deep/none.dat", 0),
        ("two.bin", 200 * KIB + 7),
    ];
    let torrent = Torrent::of(&tracker.link, files);
    let content = torrent.metainfo.to_bytes();
    let page = Page::new("/get/7", "application/x-bittorrent", content);
    let link = format!("{}/get/7", serve_pages(vec![page]).await);
    let out = sandbox.path("out");
    let seeder = Seeder::new(&sandbox, &torrent, &[0]).await;
    tracker.names(&seeder);
    let child = command(&sandbox, &["get", &link]).spawn().unwrap();
    until("the first files", || {
        (0..3).all(|at| torrent.is_in(&out, at))
    })
    .await;
    interrupt(&child);
    finish(child).stopped();
    seeder.stop().await;
    let mine = out.join("Album/sub/mine.txt");
    std::fs::write(&mine, "a note").unwrap();

    let seeder = Seeder::new(&sandbox, &torrent, &[0, 1, 2, 3]).await;
    tracker.names(&seeder);
    let args = ["get", &link, "-H", "X-Way: another", "-f", "b"];
    let ran = run(&sandbox, &args).ok();
    assert!((0..4).all(|at| torrent.is_in(&out, at)), "{}", ran.err);
    assert_eq!(std::fs::read(mine).unwrap(), b"a note");
    assert_eq!(sandbox.files("out").len(), 5, "{:?}", sandbox.files("out"));
    // Nor is there a folder with nothing in it.
    let names = |folder: &Path| {
        let found = std::fs::read_dir(folder).unwrap();
        let mut names: Vec<_> = found.map(|entry| entry.unwrap().file_name()).collect();
        names.sort();
        names
    };
    assert_eq!(names(&out), ["Album"]);
    assert_eq!(names(&out.join("Album/sub")), ["deep", "mine.txt"]);
    assert_eq!(sandbox.files("data"), [""; 0]);
    assert_eq!(seeder.sent().await, 200 * KIB as u64 + 7);
    seeder.stop().await;
}

/// A file that was complete is another one when the command goes on.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_was_changed_meanwhile_is_told_with_the_way_on() {
    for is_replaced in [false, true] {
        let sandbox = Sandbox::new(&format!("torrent-changed-{is_replaced}"));
        let tracker = Tracker::new().await;
        let torrent = Torrent::new(&tracker.link);
        let file = torrent.save_as(&sandbox.path("a.torrent"));
        let args = ["get", &file];
        let seeder = Seeder::new(&sandbox, &torrent, &[0]).await;
        tracker.names(&seeder);
        let out = sandbox.path("out");
        let child = command(&sandbox, &args).spawn().unwrap();
        until("the first file", || torrent.is_in(&out, 0)).await;
        interrupt(&child);
        finish(child).stopped();
        seeder.stop().await;

        let first = out.join("Album/one.bin");
        if is_replaced {
            // Both are there for a moment, so they can't pass for one.
            let other = sandbox.path("other");
            std::fs::write(&other, "mine").unwrap();
            std::fs::rename(&other, &first).unwrap();
        } else {
            let mut bytes = std::fs::read(&first).unwrap();
            bytes[5] ^= 1;
            std::fs::write(&first, bytes).unwrap();
        }
        let before = std::fs::read(&first).unwrap();
        let seeder = Seeder::new(&sandbox, &torrent, &[0, 1, 2]).await;
        tracker.names(&seeder);
        let (what, next) = match is_replaced {
            false => (
                "has changed since it was downloaded",
                "The same command downloads those pieces again. To keep a file as it is now, \
                 move it away first.",
            ),
            true => (
                "isn't the file that was downloaded any more, so nothing is written to it",
                "Move it away, and run the same command again.",
            ),
        };
        let shown = first.display();
        let said =
            format!("error: some data on disk didn't pass its check: {shown} {what}\n{next}");
        let ran = run(&sandbox, &args).fails_with(&said);
        assert!(!ran.err.contains("leave this file out"), "{}", ran.err);
        assert!(
            std::fs::read(&first).unwrap() == before,
            "it is not touched"
        );
        if is_replaced {
            std::fs::rename(&first, sandbox.path("mine")).unwrap();
        }
        run(&sandbox, &args).ok();
        torrent.assert_in(&sandbox);
        seeder.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn info_tells_what_a_torrent_says_itself() {
    let sandbox = Sandbox::new("torrent-info");
    let tracker = Tracker::new().await;
    let torrent = Torrent::new(&tracker.link);
    let host = tracker.link.strip_suffix("/tok3n/announce").unwrap();
    let hash = torrent.metainfo.info_hash();
    let file = torrent.save_as(&sandbox.path("a.torrent"));
    let content = torrent.metainfo.to_bytes();
    let path = "/a.torrent?key=tok3n";
    let page = Page::new(path, "application/x-bittorrent", content);
    let link = format!("{}{path}", serve_pages(vec![page]).await);
    let known = format!(
        "name:        Album\ninfo hash:   {hash}\nsize:        770 KB (788490 bytes)\n\
         trackers:    {host}\nfiles:       3\n\n  \
         320 KB  one.bin\n  200 KB  two.bin\n  250 KB  more/three.bin\n"
    );
    let magnet = torrent.metainfo.magnet().to_string();
    let asked = format!(
        "name:        Album\ninfo hash:   {hash}\nsize:        770 KB (788490 bytes), as the link \
         says\ntrackers:    {host}\nfiles:       unknown\n"
    );
    for (source, want) in [(&file, &known), (&link, &known), (&magnet, &asked)] {
        let ran = run(&sandbox, &["info", source]).ok();
        assert!(ran.out.starts_with(want), "{}", ran.out);
        let all = [ran.out, ran.err, sandbox.log()].concat();
        assert!(!all.contains("tok3n"), "{all}");
    }
    assert_eq!(sandbox.files("data"), [""; 0], "nothing is kept");
}

#[test]
fn what_makes_no_sense_for_a_torrent_is_refused() {
    let sandbox = Sandbox::new("torrent-refused");
    let magnet = "magnet:?xt=urn:btih:a9993e364706816aba3e25717850c26c9cd0d89d";
    for (option, value) in [
        ("--output", "a.iso"),
        ("--format", "ba"),
        ("--items", "1"),
        ("--header", "Cookie: a=b"),
    ] {
        let ran = run(&sandbox, &["get", magnet, option, value]);
        let why = format!("error: `{option}` doesn't go with a torrent\n");
        let ran = ran.refused_with(&why);
        assert!(ran.err.contains("--dir says into which folder"));
    }
    run(&sandbox, &["info", magnet, "-H", "Cookie: a=b"]).refused_with("`--header` doesn't");
    let mut wrong = sandbox.command(&["get", magnet]);
    wrong.env("ALLMEDIA_TORRENT_IP", "localhost");
    finish(wrong.spawn().unwrap()).refused_with("ALLMEDIA_TORRENT_IP must be an IP address");
    run(&sandbox, &["get", "gone.torrent"]).refused_with("there is no file gone.torrent");
    assert_eq!(sandbox.files("data"), [""; 0]);
}
