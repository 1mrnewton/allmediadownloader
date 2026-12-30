//! Two and three whole apps that give each other a torrent, each with its own
//! data and downloads. All of them listen on 127.0.0.1 and find each other by
//! a tracker that is there too; nobody asks the DHT.
//!
//! `torrents.rs` has what one core does with a torrent. Here it is about what
//! gets from one to the next.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use allmedia_core::{
    AddRequest, Ask, Change, Choice, Core, CoreConfig, CoreHandle, FilePriority, Inspection, JobId,
    JobState, JobView, TorrentPeerSource, TorrentStage, TorrentTrouble, settings::RatioLimit,
};
use support::{torrents::*, *};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

/// A tracker that knows who is there. Everybody is at 127.0.0.1, so a port is
/// enough to tell them apart.
struct Swarm {
    link: String,
    peers: Arc<Mutex<BTreeSet<u16>>>,
}

impl Swarm {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let link = format!("http://{}/announce", listener.local_addr().unwrap());
        let peers = Arc::<Mutex<BTreeSet<u16>>>::default();
        let known = peers.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let known = known.clone();
                tokio::spawn(async move {
                    let (mut request, mut buffer) = (Vec::new(), [0; 4096]);
                    while !request.ends_with(b"\r\n\r\n") {
                        match stream.read(&mut buffer).await {
                            Ok(read @ 1..) => request.extend(&buffer[..read]),
                            _ => return,
                        }
                    }
                    let request = String::from_utf8(request).unwrap();
                    let answer = Self::answer(&mut known.lock().unwrap(), &request);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        answer.len()
                    );
                    let _ = stream.write_all(&[head.as_bytes(), &answer].concat()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { link, peers }
    }

    /// Notes who has asked, and names all others.
    fn answer(known: &mut BTreeSet<u16>, request: &str) -> Vec<u8> {
        let link = request.split(' ').nth(1).unwrap();
        let (_, query) = link.split_once('?').unwrap();
        let value = |name: &str| {
            let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
            pairs.find(|(key, _)| *key == name).map(|(_, value)| value)
        };
        let port: u16 = value("port").unwrap().parse().unwrap();
        known.remove(&port);
        let mut answer = b"d8:intervali60e5:peers".to_vec();
        answer.extend(format!("{}:", known.len() * 6).bytes());
        for other in known.iter() {
            answer.extend([127, 0, 0, 1]);
            answer.extend(other.to_be_bytes());
        }
        answer.push(b'e');
        if value("event") != Some("stopped") {
            known.insert(port);
        }
        answer
    }

    /// Waits until it can tell others of this one. Whoever asks before that
    /// asks again after a minute only.
    async fn knows(&self, core: &CoreHandle, id: JobId) {
        let address = core.torrent(id).await.unwrap().listens_at.unwrap();
        assert!(address.ip().is_loopback());
        let is_known = || self.peers.lock().unwrap().contains(&address.port());
        wait_until("the tracker", is_known).await;
    }

    /// The one that has all of a torrent, and that the tracker names.
    async fn seeder(&self, dir: &Path, torrent: &Torrent) -> Seeder {
        let seeder = Seeder::new(dir, torrent).await;
        self.knows(&seeder.core, seeder.id).await;
        seeder
    }
}

/// Odd sizes, down to nothing at all.
fn odd(name: &str, tracker: &Swarm) -> Torrent {
    let files = [
        ("read me.txt", 1),
        ("disc 1/one.bin", 2 * PIECE),
        ("disc 1/two.bin", 311_111),
        ("disc 1/empty.nfo", 0),
        ("disc 2/deep/three.bin", 777_777),
        ("disc 2/four.bin", 16_383),
    ];
    Torrent::new(name, &files, &[&tracker.link])
}

/// How many of its bytes are there, by the pieces that are.
async fn there(core: &CoreHandle, id: JobId) -> u64 {
    let ranges = core.torrent(id).await.unwrap().ranges;
    ranges.iter().map(|range| range.end - range.start).sum()
}

/// Ends the sending, and tells how much it was in all.
async fn sent_by(core: &CoreHandle, id: JobId) -> u64 {
    core.pause(id).await.unwrap();
    let idle = |j: &JobView| facts(j).stage == TorrentStage::Idle;
    facts(&wait_for(core, id, "the pause", idle).await).uploaded
}

async fn gives_for_ever(core: &CoreHandle) {
    let never = RatioLimit {
        on: false,
        tenths: 10,
    };
    core.change_setting(Change::SeedRatio(never)).await.unwrap();
}

fn sends(j: &JobView) -> bool {
    facts(j).is_seeding()
}

fn files(files: &[usize]) -> Choice {
    Choice::Torrent {
        files: files.to_vec(),
        folder: None,
        sequential: false,
        seed_limit: None,
    }
}

/// Adds a torrent and waits for the question which files to take.
async fn asked(core: &CoreHandle, request: AddRequest) -> JobId {
    let ask = Ask::Always;
    let id = core.add(AddRequest { ask, ..request }).await.unwrap();
    wait_for(core, id, "the question", |j| j.details.awaiting_choice).await;
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_has_got_it_gives_it_on_when_the_first_is_gone() {
    let dir = temp_dir("swap-chain");
    let tracker = Swarm::new().await;
    let torrent = odd("Chain", &tracker);
    let first = tracker.seeder(&dir, &torrent).await;

    let config = torrent_config(&dir.join("second"));
    let second = Core::spawn(config.clone()).await.unwrap();
    gives_for_ever(&second).await;
    let request = AddRequest::torrent(torrent.bytes());
    let id = second.add(request).await.unwrap();
    completed(&second, id).await;
    assert_eq!(torrent.found_in(&config.download_dir).len(), 6);
    let sent = sent_by(&first.core, first.id).await;
    assert_eq!(sent, torrent.length(), "no block twice");
    first.core.shutdown().await.unwrap();
    second.stop_seeding(id).await.unwrap();

    // The third has a link, and nobody who could tell what is behind it.
    let mut config = torrent_config(&dir.join("third"));
    config.torrents.no_peers_after = Duration::from_millis(100);
    let third = Core::spawn(config.clone()).await.unwrap();
    let link = torrent.metainfo.magnet().to_string();
    let ask = Ask::Always;
    let request = AddRequest {
        ask,
        ..AddRequest::new(link)
    };
    let got = third.add(request).await.unwrap();
    let alone = |j: &JobView| facts(j).trouble == Some(TorrentTrouble::NoPeers);
    let job = wait_for(&third, got, "the trouble", alone).await;
    let stage = facts(&job).stage;
    assert_eq!(stage, TorrentStage::GettingDetails { percent: 0 });
    tracker.knows(&third, got).await;

    // "Seed again": the second hears of the third, and connects to it.
    second.resume(id).await.unwrap();
    wait_for(&third, got, "the question", |j| j.details.awaiting_choice).await;
    let Inspection::Torrent(info) = third.choices(got).await.unwrap() else {
        panic!("not a torrent")
    };
    assert_eq!(info.files.len(), 6);
    assert_eq!(info.size, torrent.length());
    third.choose(got, files(&[0, 1, 2, 3, 4, 5])).await.unwrap();
    completed(&third, got).await;
    assert_eq!(torrent.found_in(&config.download_dir).len(), 6);

    assert!(sent_by(&second, id).await >= torrent.length());
    second.shutdown().await.unwrap();
    third.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn two_that_have_a_part_each_give_each_other_the_rest() {
    let dir = temp_dir("swap-parts");
    let tracker = Swarm::new().await;
    let names = [("a", 150_001), ("b", 90_003), ("c", 222_222)];
    let torrent = Torrent::new("Parts", &names, &[&tracker.link]);
    let first = tracker.seeder(&dir, &torrent).await;
    let part = async |name: &str, chosen: &[usize]| {
        let config = torrent_config(&dir.join(name));
        let core = Core::spawn(config.clone()).await.unwrap();
        let id = asked(&core, AddRequest::torrent(torrent.bytes())).await;
        core.choose(id, files(chosen)).await.unwrap();
        completed(&core, id).await;
        assert_eq!(torrent.found_in_part(&config.download_dir), chosen);
        let sent = sent_by(&core, id).await;
        core.shutdown().await.unwrap();
        (config, id, sent)
    };
    let (left_config, on_left, left_before) = part("left", &[0, 1]).await;
    let (right_config, on_right, right_before) = part("right", &[1, 2]).await;
    first.core.shutdown().await.unwrap();

    // Each wants what only the other has now. They are started one after the
    // other, so that only one of them dials: if both do, one of the two
    // connections is closed again, and what was on its way there comes twice.
    let wants = async |config: &CoreConfig, id: JobId, file: usize| {
        let core = Core::spawn(config.clone()).await.unwrap();
        let one_more = vec![(file, FilePriority::Normal)];
        core.set_files(id, one_more).await.unwrap();
        wait_for(&core, id, "it to run", |j| {
            facts(j).stage != TorrentStage::Idle
        })
        .await;
        tracker.knows(&core, id).await;
        core
    };
    let left = wants(&left_config, on_left, 2).await;
    let right = wants(&right_config, on_right, 0).await;
    completed(&left, on_left).await;
    completed(&right, on_right).await;
    for config in [&left_config, &right_config] {
        assert_eq!(torrent.found_in(&config.download_dir), [0, 1, 2]);
    }

    // The pieces at the ends came with the file in the middle. Nothing has
    // gone over that was there.
    let piece = PIECE as u64;
    let to_right = 150_001 / piece * piece;
    let to_left = torrent.length() - 240_004_u64.div_ceil(piece) * piece;
    let sent = sent_by(&left, on_left).await - left_before;
    assert_eq!(sent, to_right);
    let sent = sent_by(&right, on_right).await - right_before;
    assert_eq!(sent, to_left);
    left.shutdown().await.unwrap();
    right.shutdown().await.unwrap();
}

/// The bytes of the pieces that are on the disk whole and right. This looks at
/// the files and not at what a core says of them.
fn on_disk(torrent: &Torrent, folder: &Path) -> u64 {
    let (mut found, mut right) = (Vec::new(), Vec::new());
    for (path, content) in &torrent.files {
        let mut bytes = std::fs::read(folder.join(path)).unwrap_or_default();
        bytes.truncate(content.len());
        found.extend(bytes.iter().copied().map(Some));
        found.resize(right.len() + content.len(), None);
        right.extend(content.iter().copied().map(Some));
    }
    let pieces = found.chunks(PIECE).zip(right.chunks(PIECE));
    let whole = pieces.filter(|(found, right)| found == right);
    whole.map(|(found, _)| found.len() as u64).sum()
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_is_closed_in_the_middle_fetches_no_piece_again() {
    let dir = temp_dir("swap-restart");
    let tracker = Swarm::new().await;
    let names = [("a", 900_001), ("b", 65_537), ("c", 1_300_003)];
    let torrent = Torrent::new("Closed", &names, &[&tracker.link]);
    let first = tracker.seeder(&dir, &torrent).await;
    let mut config = torrent_config(&dir.join("second"));
    config.speed_limit = Some(128 * KIB as u64);
    let mut id = None;
    let mut had = 0;
    // Closed twice while it runs, as an app is that somebody quits. It goes on
    // by itself when it is opened.
    for _ in 0..2 {
        let core = Core::spawn(config.clone()).await.unwrap();
        let id = match id {
            Some(id) => id,
            None => {
                let request = AddRequest::torrent(torrent.bytes());
                *id.insert(core.add(request).await.unwrap())
            }
        };
        let some = 3 * PIECE as u64;
        let more = had + some;
        let further = |j: &JobView| j.state == JobState::Downloading && j.downloaded >= more;
        wait_for(&core, id, "more of it", further).await;
        let peers = core.torrent(id).await.unwrap().peers;
        let [peer] = &peers[..] else {
            panic!("{peers:?}")
        };
        assert_eq!(peer.address, first.address);
        assert_eq!(peer.source, TorrentPeerSource::Tracker);
        assert!(peer.downloaded >= some, "{peer:?}");
        core.shutdown().await.unwrap();
        let now = on_disk(&torrent, &config.download_dir);
        assert!(now >= more && now < torrent.length(), "{now} after {had}");
        had = now;
    }
    let id = id.unwrap();
    let before = first.uploaded().await;

    config.speed_limit = None;
    let core = Core::spawn(config.clone()).await.unwrap();
    completed(&core, id).await;
    assert_eq!(torrent.found_in(&config.download_dir), [0, 1, 2]);
    core.shutdown().await.unwrap();
    let sent = first.uploaded().await - before;
    assert_eq!(sent, torrent.length() - had, "with {had} on the disk");
    first.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_was_left_out_reaches_the_next_one_when_it_is_taken_later() {
    let dir = temp_dir("swap-later");
    let tracker = Swarm::new().await;
    let names = [
        ("a", 100_001),
        ("b", 200_003),
        ("c", 150_005),
        ("d", 64_007),
    ];
    let torrent = Torrent::new("Later", &names, &[&tracker.link]);
    let first = tracker.seeder(&dir, &torrent).await;

    let config = torrent_config(&dir.join("second"));
    let folder = config.download_dir.clone();
    let second = Core::spawn(config.clone()).await.unwrap();
    gives_for_ever(&second).await;
    let id = asked(&second, AddRequest::torrent(torrent.bytes())).await;
    second.choose(id, files(&[0, 2, 3])).await.unwrap();
    completed(&second, id).await;
    assert_eq!(torrent.found_in_part(&folder), [0, 2, 3]);
    first.core.shutdown().await.unwrap();
    second.shutdown().await.unwrap();

    // It gives on what it has, after a restart and without the first.
    let second = Core::spawn(config).await.unwrap();
    wait_for(&second, id, "it to send by itself", sends).await;
    tracker.knows(&second, id).await;
    let has = there(&second, id).await;
    assert!(has < torrent.length());
    let third_config = torrent_config(&dir.join("third"));
    let third = Core::spawn(third_config.clone()).await.unwrap();
    let link = torrent.metainfo.magnet().to_string();
    let got = third.add(AddRequest::new(link)).await.unwrap();
    wait_for(&third, got, "what there is", |j| j.downloaded >= has).await;
    let (theirs, ours) = (third.torrent(got).await, second.torrent(id).await);
    let (theirs, ours) = (theirs.unwrap(), ours.unwrap());
    assert_eq!(theirs.ranges, ours.ranges);
    let whole = theirs.files.iter().filter(|file| file.has == file.length);
    let whole: Vec<usize> = whole.map(|file| file.index).collect();
    assert_eq!(whole, [0, 2, 3]);
    assert_eq!(job(&third, got).await.state, JobState::Downloading);

    // Now it wants the rest too, and there is nobody yet who has it.
    let later = vec![(1, FilePriority::Normal)];
    second.set_files(id, later).await.unwrap();
    // First it looks at its files again, and cannot say what is there.
    let goes_on = |j: &JobView| facts(j).stage == TorrentStage::Downloading;
    wait_for(&second, id, "it to go on", goes_on).await;
    assert_eq!(there(&second, id).await, has);
    let first = Core::spawn(torrent_config(&dir.join("seeder")))
        .await
        .unwrap();
    completed(&second, id).await;
    completed(&third, got).await;
    assert_eq!(torrent.found_in(&folder), [0, 1, 2, 3]);
    let folder = &third_config.download_dir;
    assert_eq!(torrent.found_in(folder), [0, 1, 2, 3]);
    for core in [first, second, third] {
        core.shutdown().await.unwrap();
    }
}
