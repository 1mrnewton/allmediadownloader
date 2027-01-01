//! Torrents made on the spot, and cores that give and take them. All of it
//! stays on 127.0.0.1, and nobody asks the DHT.

use std::{
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use allmedia_core::{
    AddRequest, Ask, Change, Core, CoreConfig, CoreHandle, JobId, JobState, JobView, TorrentFacts,
    TorrentFile, settings::RatioLimit,
};
use allmedia_torrent::{Info, InfoHash, Metainfo, bencode::Item};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::watch,
};

use super::{KIB, LONGEST_WAIT, config, is, wait_for};

pub(crate) const PIECE: usize = 32 * KIB;

/// A torrent and what is in it.
pub(crate) struct Torrent {
    pub(crate) metainfo: Metainfo,
    pub(crate) files: Vec<(PathBuf, Vec<u8>)>,
}

impl Torrent {
    /// A folder `name` with these files, whose bytes no other torrent has.
    pub(crate) fn new(name: &str, files: &[(&str, usize)], trackers: &[&str]) -> Self {
        Self::in_pieces(PIECE, name, files, trackers)
    }

    /// The same with pieces of another length.
    pub(crate) fn in_pieces(
        piece: usize,
        name: &str,
        files: &[(&str, usize)],
        trackers: &[&str],
    ) -> Self {
        let salt = name.bytes().map(usize::from).sum::<usize>();
        let contents: Vec<Vec<u8>> = files
            .iter()
            .enumerate()
            .map(|(at, (_, length))| allmedia_testkit::body_salted(*length, salt + at))
            .collect();
        let hashes: Vec<u8> = contents
            .concat()
            .chunks(piece)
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
            ("piece length", Item::from(piece as i64)),
            ("pieces", Item::from(hashes)),
        ]);
        let mut bytes = b"d".to_vec();
        if !trackers.is_empty() {
            let tier = |link: &&str| Item::list([Item::from(*link)]);
            bytes.extend(b"13:announce-list");
            bytes.extend(Item::list(trackers.iter().map(tier)).encode());
        }
        bytes.extend(b"4:info");
        bytes.extend(info.encode());
        bytes.push(b'e');
        let paths = files.iter().map(|(path, _)| Path::new(name).join(path));
        Self {
            metainfo: Metainfo::from_bytes(&bytes).unwrap(),
            files: paths.zip(contents).collect(),
        }
    }

    /// One file, without a folder.
    pub(crate) fn single(name: &str, length: usize) -> Self {
        let salt = name.bytes().map(usize::from).sum();
        let content = allmedia_testkit::body_salted(length, salt);
        let hashes = content.chunks(PIECE).map(InfoHash::of);
        let hashes: Vec<u8> = hashes.flat_map(|hash| *hash.as_bytes()).collect();
        let info = Item::dict([
            ("length", Item::from(length as i64)),
            ("name", Item::from(name)),
            ("piece length", Item::from(PIECE as i64)),
            ("pieces", Item::from(hashes)),
        ]);
        let bytes = [&b"d4:info"[..], &info.encode(), b"e"].concat();
        Self {
            metainfo: Metainfo::from_bytes(&bytes).unwrap(),
            files: vec![(name.into(), content)],
        }
    }

    /// The same torrent, which names a web server that has its files too.
    pub(crate) fn with_web_seed(mut self, link: &str) -> Self {
        let mut bytes = self.metainfo.to_bytes();
        assert_eq!(bytes.pop(), Some(b'e'));
        bytes.extend(b"8:url-list");
        bytes.extend(Item::from(link).encode());
        bytes.push(b'e');
        self.metainfo = Metainfo::from_bytes(&bytes).unwrap();
        self
    }

    pub(crate) fn info(&self) -> &Info {
        self.metainfo.info()
    }

    pub(crate) fn length(&self) -> u64 {
        self.info().total_length()
    }

    pub(crate) fn bytes(&self) -> TorrentFile {
        TorrentFile::Bytes(self.metainfo.to_bytes().into())
    }

    /// Its link, which names a peer.
    pub(crate) fn magnet(&self, peer: SocketAddr) -> String {
        let magnet = self.metainfo.magnet();
        magnet.with_peer(&peer.to_string()).to_string()
    }

    /// Puts all files where a download into `folder` would have them.
    pub(crate) fn save(&self, folder: &Path) {
        for (path, content) in &self.files {
            let path = folder.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
    }

    /// Which of its files are in `folder` and right. Others may be there in
    /// part.
    pub(crate) fn found_in_part(&self, folder: &Path) -> Vec<usize> {
        let files = self.files.iter().enumerate();
        let right = files.filter(|(_, (path, content))| {
            std::fs::read(folder.join(path)).is_ok_and(|bytes| bytes == *content)
        });
        right.map(|(at, _)| at).collect()
    }

    /// Which of its files are in `folder` and right, byte for byte. One that
    /// is there and wrong ends the test.
    pub(crate) fn found_in(&self, folder: &Path) -> Vec<usize> {
        let mut found = Vec::new();
        for (at, (path, content)) in self.files.iter().enumerate() {
            match std::fs::read(folder.join(path)) {
                Ok(bytes) => {
                    assert!(bytes == *content, "{} is wrong", path.display());
                    found.push(at);
                }
                Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::NotFound),
            }
        }
        found
    }
}

/// Three files, none of which begins or ends where a piece does.
pub(crate) fn three(name: &str) -> Torrent {
    let files = [
        ("one.bin", 300 * KIB + 1),
        ("two.bin", 200 * KIB + 7),
        ("more/three.bin", 250 * KIB + 3),
    ];
    Torrent::new(name, &files, &[])
}

/// As [`config`], which stays on 127.0.0.1, in a folder of its own in `dir`, with a database.
pub(crate) fn torrent_config(dir: &Path) -> CoreConfig {
    std::fs::create_dir_all(dir.join("downloads")).unwrap();
    let mut config = config(dir);
    config.database = Some(dir.join("amd.sqlite3"));
    config
}

/// A core that has all of a torrent and gives it to others.
pub(crate) struct Seeder {
    pub(crate) core: CoreHandle,
    pub(crate) id: JobId,
    pub(crate) address: SocketAddr,
}

impl Seeder {
    pub(crate) async fn new(dir: &Path, torrent: &Torrent) -> Self {
        Self::with(dir, torrent, |_| ()).await
    }

    pub(crate) async fn with(
        dir: &Path,
        torrent: &Torrent,
        change: impl FnOnce(&mut CoreConfig),
    ) -> Self {
        let mut config = torrent_config(&dir.join("seeder"));
        change(&mut config);
        torrent.save(&config.download_dir);
        Self::on(Core::spawn(config).await.unwrap(), torrent).await
    }

    /// On a core that has the files of the torrent in its folder and was not
    /// told of it yet. The download has ended when this comes back, and that
    /// was told: a torrent can be seen to send a moment before its job is
    /// complete.
    pub(crate) async fn on(core: CoreHandle, torrent: &Torrent) -> Self {
        // It gives all of it as often as a test asks.
        let never = RatioLimit {
            on: false,
            tenths: 10,
        };
        core.change_setting(Change::SeedRatio(never)).await.unwrap();
        let id = core
            .add(AddRequest::torrent(torrent.bytes()))
            .await
            .unwrap();
        let sends = |j: &JobView| j.state == JobState::Completed && facts(j).is_seeding();
        wait_for(&core, id, "the seeder", sends).await;
        let address = core.torrent(id).await.unwrap().listens_at.unwrap();
        assert!(address.ip().is_loopback());
        Self { core, id, address }
    }

    /// What it has sent, once nobody is connected any more and the number
    /// has stood still: what a job says is up to a second old.
    pub(crate) async fn uploaded(&self) -> u64 {
        let (mut last, mut same) = (0, 0);
        while same < 6 {
            let alone = |j: &JobView| facts(j).peers == 0;
            let now = facts(&wait_for(&self.core, self.id, "an end", alone).await).uploaded;
            same = if now == last { same + 1 } else { 0 };
            last = now;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        last
    }
}

pub(crate) fn facts(job: &JobView) -> &TorrentFacts {
    job.details.torrent.as_ref().unwrap()
}

pub(crate) fn asking(url: String) -> AddRequest {
    AddRequest {
        ask: Ask::Always,
        ..AddRequest::new(url)
    }
}

pub(crate) async fn completed(core: &CoreHandle, id: JobId) -> JobView {
    let ended = |j: &JobView| {
        assert!(!matches!(j.state, JobState::Failed { .. }), "{j:?}");
        is(JobState::Completed)(j)
    };
    wait_for(core, id, "the torrent", ended).await
}

/// All files below `folder`, as paths with `/`.
pub(crate) fn files_in(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(next) = folders.pop() {
        for entry in std::fs::read_dir(next).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = path.strip_prefix(folder).unwrap();
                found.push(name.to_str().unwrap().replace('\\', "/"));
            }
        }
    }
    found.sort();
    found
}

/// A tracker that has one answer for everybody.
pub(crate) struct Tracker {
    pub(crate) link: String,
    answer: Arc<Mutex<Vec<u8>>>,
    /// Whoever says goodbye is left waiting for the answer.
    is_silent_at_the_end: Arc<AtomicBool>,
    /// The ports of those that have said goodbye.
    goodbyes: watch::Receiver<Vec<u16>>,
}

impl Tracker {
    /// It names no peer yet.
    pub(crate) async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let link = format!("http://{}/announce", listener.local_addr().unwrap());
        let answer = Arc::new(Mutex::new(b"d8:intervali60e5:peers0:e".to_vec()));
        let is_silent_at_the_end = Arc::new(AtomicBool::new(false));
        let (goodbye, goodbyes) = watch::channel(Vec::new());
        let (answers, is_silent) = (answer.clone(), is_silent_at_the_end.clone());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let answer = answers.lock().unwrap().clone();
                let (goodbye, is_silent) = (goodbye.clone(), is_silent.clone());
                tokio::spawn(async move {
                    let mut request = [0; 4096];
                    let length = stream.read(&mut request).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..length]);
                    if request.contains("event=stopped") {
                        let port = request.split(['?', '&', ' ']);
                        let port = port.filter_map(|part| part.strip_prefix("port="));
                        let ports = port.map(|port| port.parse::<u16>().unwrap());
                        goodbye.send_modify(|goodbyes| goodbyes.extend(ports));
                        if is_silent.load(Ordering::Relaxed) {
                            // Until the other side has had enough of it.
                            let _ = stream.read(&mut [0; 1]).await;
                            return;
                        }
                    }
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        answer.len()
                    );
                    let _ = stream.write_all(&[head.as_bytes(), &answer].concat()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            link,
            answer,
            is_silent_at_the_end,
            goodbyes,
        }
    }

    /// Who says goodbye gets no answer from now on.
    pub(crate) fn is_silent_at_the_end(&self) {
        self.is_silent_at_the_end.store(true, Ordering::Relaxed);
    }

    /// Waits until this one says goodbye.
    pub(crate) async fn hears_goodbye_of(&self, peer: SocketAddr) {
        let mut goodbyes = self.goodbyes.clone();
        let heard = goodbyes.wait_for(|ports| ports.contains(&peer.port()));
        let heard = tokio::time::timeout(LONGEST_WAIT, heard).await;
        heard.expect("it says goodbye").unwrap();
    }

    pub(crate) fn names(&self, peer: SocketAddr) {
        let IpAddr::V4(ip) = peer.ip() else {
            panic!("{peer}")
        };
        let mut answer = b"d8:intervali60e5:peers6:".to_vec();
        answer.extend(ip.octets());
        answer.extend(peer.port().to_be_bytes());
        answer.push(b'e');
        *self.answer.lock().unwrap() = answer;
    }

    pub(crate) fn refuses(&self) {
        *self.answer.lock().unwrap() = b"d14:failure reason9:not yourse".to_vec();
    }
}
