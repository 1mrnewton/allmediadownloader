//! An official image of a Linux distribution, by its magnet link and from
//! whoever has it: the people of the swarm, with other programs than this one.
//! Run it once, by hand:
//!
//! ```text
//! cargo test -p allmedia-core --test torrent_live -- --ignored --nocapture
//! ```
//!
//! It makes this machine a peer of that image for as long as it takes, 20
//! minutes at most, and sends 200 KB/s at most. It opens no port on a router.
//! What it has downloaded is deleted at the end. It prints the names that the
//! other programs give themselves, and no address of anybody.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::{BTreeMap, HashMap},
    io::Read,
    net::SocketAddr,
    path::Path,
    time::{Duration, Instant},
};

use allmedia_core::{
    AddRequest, Change, Core, CoreConfig, CoreHandle, JobId, JobState, TorrentCondition,
    TorrentDetails, TorrentPeerSource, TorrentStage, Url, settings::Limit,
};
use allmedia_net::{Net, NetConfig};
use allmedia_torrent::{Magnet, Metainfo};
use support::{temp_dir, torrents::facts};

/// Armbian for the Raspberry Pi 4, without a desktop: 235 MB. The project has
/// the torrent file and the SHA-256 beside the image. When there is a newer
/// one, this one moves away: name another with `AMD_LIVE_IMAGE`, of any
/// project that has `<image>.torrent` and `<image>.sha` at the same place.
const IMAGE: &str = "https://dl.armbian.com/rpi4b/archive/\
                     Armbian_26.11.3_Rpi4b_trixie_current_6.18.65_minimal.img.xz";

const LARGEST: u64 = 300_000_000;
const LONGEST: Duration = Duration::from_secs(20 * 60);
const UPLOAD_KBS: u32 = 200;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "downloads a Linux image of 235 MB from the public, and sends to them"]
async fn a_linux_image_comes_by_magnet_from_other_programs() {
    let image = std::env::var("AMD_LIVE_IMAGE").unwrap_or_else(|_| IMAGE.to_owned());
    let net = Net::new(&NetConfig::default()).unwrap();
    let beside = async |end: &str| {
        let link: Url = format!("{image}.{end}").parse().unwrap();
        assert_eq!(link.scheme(), "https");
        let answer = net.send_builder(net.get(link)).await.unwrap();
        answer.bytes().await.unwrap()
    };
    let torrent = Metainfo::from_bytes(&beside("torrent").await).unwrap();
    let sums = String::from_utf8(beside("sha").await.to_vec()).unwrap();
    let info = torrent.info();
    assert!(info.is_single_file() && info.total_length() <= LARGEST);
    let named = sums
        .lines()
        .filter_map(|line| line.split_once(char::is_whitespace));
    let expected = named
        .filter(|(_, name)| name.trim_start_matches([' ', '*']) == info.name())
        .map(|(sum, _)| sum.to_lowercase())
        .next()
        .unwrap();

    // Nothing but the hash, the name and the trackers: what is in it has to
    // come from peers, and so does all of the file. The web servers that the
    // torrent names as well are left out.
    let mut magnet = Magnet::new(info.info_hash()).with_name(info.name());
    for tracker in torrent.tracker_tiers().into_iter().flatten() {
        magnet = magnet.with_tracker(tracker);
    }
    println!("{}: {} bytes", info.name(), info.total_length());

    let dir = temp_dir("torrent-live");
    let mut config = CoreConfig::new(dir.join("downloads"));
    std::fs::create_dir_all(dir.join("downloads")).unwrap();
    config.database = Some(dir.join("amd.sqlite3"));
    // Any port that is free. The DHT is on, as it is for everybody.
    config.torrents.port = Some(0);
    let core = Core::spawn(config).await.unwrap();
    let upload = Limit {
        on: true,
        kbs: UPLOAD_KBS,
    };
    core.change_setting(Change::LimitUpload(upload))
        .await
        .unwrap();
    let id = core.add(AddRequest::new(magnet.to_string())).await.unwrap();

    let mut seen = Seen::default();
    let result = tokio::time::timeout(LONGEST, watch(&core, id, &mut seen)).await;
    let sent = core.list().await.unwrap();
    let job = sent.into_iter().find(|job| job.id == id).unwrap();
    let _ = core.stop_seeding(id).await;
    // Before anything can go wrong: nobody is to be connected after this.
    core.shutdown().await.unwrap();
    seen.print(info.total_length(), job.downloaded);
    println!("{} bytes were sent to others", facts(&job).uploaded);
    match result {
        Ok(Ok(())) => {}
        Ok(Err(why)) => panic!("the download has failed: {why}"),
        Err(_) => panic!(
            "it was not complete after {} minutes: {} of {} bytes, {} peers, {:?}",
            LONGEST.as_secs() / 60,
            job.downloaded,
            info.total_length(),
            facts(&job).peers,
            facts(&job).stage,
        ),
    }

    let file = dir.join("downloads").join(info.name());
    assert_eq!(job.dest.as_deref(), Some(&*file));
    assert_eq!(std::fs::metadata(&file).unwrap().len(), info.total_length());
    let found = tokio::task::spawn_blocking(move || sha256(&file));
    assert_eq!(found.await.unwrap(), expected, "not what the project says");
    println!("SHA-256 {expected}, as the project says");
    let ours = |name: &String| name.starts_with("All Media Downloader");
    let others = seen.clients().into_keys().filter(|name| !ours(name));
    assert!(others.count() > 0, "from other programs");
}

/// Until it is complete, or has failed.
async fn watch(core: &CoreHandle, id: JobId, seen: &mut Seen) -> Result<(), String> {
    let mut said = Instant::now();
    loop {
        let jobs = core.list().await.unwrap();
        let job = jobs.into_iter().find(|job| job.id == id).unwrap();
        seen.look(&core.torrent(id).await.unwrap(), facts(&job).stage);
        match job.state {
            JobState::Completed => return Ok(()),
            JobState::Failed { reason } => return Err(reason),
            _ => {}
        }
        if said.elapsed() >= Duration::from_secs(15) {
            said = Instant::now();
            println!(
                "{:4} s: {} bytes, {} peers, {:?}",
                seen.start.elapsed().as_secs(),
                job.downloaded,
                facts(&job).peers,
                facts(&job).stage
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[test]
fn what_nobody_was_seen_to_give_is_said() {
    let mut seen = Seen::default();
    assert!(
        seen.untold(10)
            .starts_with("10 of the 10 bytes came between")
    );
    let partner = |before, now| Partner {
        client: None,
        before,
        now,
    };
    let address = |port: u16| SocketAddr::from(([127, 0, 0, 1], port));
    let by = TorrentPeerSource::Dht;
    seen.peers.insert((address(1), by), partner(2, 3));
    seen.peers.insert((address(2), by), partner(0, 4));
    assert!(
        seen.untold(10)
            .starts_with("1 of the 10 bytes came between")
    );
    assert!(seen.untold(9).starts_with("all bytes"));
    assert!(seen.untold(7).starts_with("2 bytes more than the 7"));
}

/// What was seen of the peers, five times a second.
struct Seen {
    start: Instant,
    details_after: Option<Duration>,
    end: Duration,
    peers: HashMap<(SocketAddr, TorrentPeerSource), Partner>,
    finders: BTreeMap<String, usize>,
}

/// Somebody who was connected, once or several times.
#[derive(Default)]
struct Partner {
    client: Option<String>,
    /// From connections that have ended.
    before: u64,
    /// From the one that was seen last.
    now: u64,
}

impl Default for Seen {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            details_after: None,
            end: Duration::ZERO,
            peers: HashMap::new(),
            finders: BTreeMap::new(),
        }
    }
}

impl Seen {
    fn look(&mut self, details: &TorrentDetails, stage: TorrentStage) {
        self.end = self.start.elapsed();
        if stage == TorrentStage::Downloading {
            self.details_after.get_or_insert(self.end);
        }
        for peer in &details.peers {
            let partner = self.peers.entry((peer.address, peer.source)).or_default();
            if peer.downloaded < partner.now {
                partner.before += partner.now;
            }
            partner.now = peer.downloaded;
            if peer.client.is_some() {
                partner.client.clone_from(&peer.client);
            }
        }
        for finder in &details.trackers {
            if let TorrentCondition::Working { peers } = finder.condition {
                let most = self.finders.entry(finder.name.clone()).or_default();
                *most = peers.max(*most);
            }
        }
    }

    /// The programs that something came from, and how much.
    fn clients(&self) -> BTreeMap<String, (usize, u64)> {
        let mut clients = BTreeMap::<String, (usize, u64)>::new();
        for partner in self.peers.values().filter(|partner| partner.bytes() > 0) {
            let entry = clients.entry(partner.name()).or_default();
            entry.0 += 1;
            entry.1 += partner.bytes();
        }
        clients
    }

    /// How much of what is `there` came without anybody being seen to give it.
    /// Peers are looked at five times a second, and the last ones are gone as
    /// soon as the download is complete.
    fn untold(&self, there: u64) -> String {
        let told: u64 = self.peers.values().map(Partner::bytes).sum();
        match there.checked_sub(told) {
            Some(0) => "all bytes were seen to come from somebody".to_owned(),
            Some(rest) => format!(
                "{rest} of the {there} bytes came between two looks at the peers: \
                 nobody knows from whom, and they are missing in the tables"
            ),
            None => format!(
                "{} bytes more than the {there} that are there: they came twice, or were wrong",
                told - there
            ),
        }
    }

    /// `length`: that of the image. `there`: how much of it has come.
    fn print(&self, length: u64, there: u64) {
        let seconds = |time: Duration| time.as_secs_f32();
        if let Some(after) = self.details_after {
            println!("its details were here after {:.1} s", seconds(after));
        }
        println!("the end was after {:.1} s", seconds(self.end));
        for (name, peers) in &self.finders {
            println!("{name} has named {peers} peers");
        }
        println!("{}", self.untold(there));
        let percent = |bytes: u64| bytes as f64 * 100.0 / length as f64;
        println!("found by, connected, gave something, bytes, share:");
        for source in [
            TorrentPeerSource::Tracker,
            TorrentPeerSource::Dht,
            TorrentPeerSource::PeerExchange,
            TorrentPeerSource::Incoming,
        ] {
            let peers = self.peers.iter().filter(|((_, by), _)| *by == source);
            let bytes: Vec<u64> = peers.map(|(_, partner)| partner.bytes()).collect();
            let sum = bytes.iter().sum();
            println!(
                "  {source:?}, {}, {}, {sum}, {:.1} %",
                bytes.len(),
                bytes.iter().filter(|bytes| **bytes > 0).count(),
                percent(sum),
            );
        }
        println!("programs that gave something, peers, bytes, share:");
        for (name, (peers, bytes)) in self.clients() {
            println!("  {name}, {peers}, {bytes}, {:.1} %", percent(bytes));
        }
        let idle = self.peers.values().filter(|partner| partner.bytes() == 0);
        let mut idle: Vec<String> = idle.map(Partner::name).collect();
        idle.sort();
        idle.dedup();
        println!("connected, and gave nothing: {}", idle.join(", "));
    }
}

impl Partner {
    fn bytes(&self) -> u64 {
        self.before + self.now
    }

    /// What it calls itself: text from a stranger.
    fn name(&self) -> String {
        let name = self.client.as_deref().unwrap_or("without a name");
        name.chars().take(40).flat_map(char::escape_debug).collect()
    }
}

fn sha256(file: &Path) -> String {
    let mut file = std::fs::File::open(file).unwrap();
    let mut sum = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 1 << 20];
    loop {
        match file.read(&mut buffer).unwrap() {
            0 => break,
            read => sum.update(&buffer[..read]),
        }
    }
    let sum = sum.finish();
    sum.as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
