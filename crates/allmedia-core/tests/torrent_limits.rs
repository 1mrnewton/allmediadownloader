//! The limits of a single torrent, beside those that count for all, and what
//! a change of the general ones does to torrents that run. Every core here
//! listens on 127.0.0.1 and has the DHT off: see `config`.
//!
//! How two speed limits work together is tried next to the code, with a clock
//! that stands still. Here it is whether a limit reaches the torrent that it
//! is for: one that is so low that nothing would come of a torrent for half an
//! hour, or one that is counted against a clock that the test feeds.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    net::SocketAddr,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_core::{
    AddRequest, Change, Choice, Core, CoreError, CoreHandle, FilePriority, JobId, JobState,
    JobView, SeedLimit, SeedingEnd, TorrentDetails, TorrentLimits, TorrentStage,
    settings::{Limit, RatioLimit, TimeLimit},
};
use allmedia_net::{Net, NetConfig};
use allmedia_testkit::{Server, ServerConfig, serve};
use allmedia_torrent::{
    session::{Session, SessionConfig, TorrentRequest},
    storage::{MemoryStorage, Selection},
};
use support::{torrents::*, *};

/// The lowest speed limit there is, in bytes per second.
const LEAST: u64 = 1024;

/// At [`LEAST`] a torrent of this length takes half an hour.
const LENGTH: usize = 2 << 20;

fn download(speed: u64) -> TorrentLimits {
    TorrentLimits {
        download: Some(speed),
        ..TorrentLimits::default()
    }
}

fn upload(speed: u64) -> TorrentLimits {
    TorrentLimits {
        upload: Some(speed),
        ..TorrentLimits::default()
    }
}

fn ratio(tenths: u32) -> SeedLimit {
    SeedLimit {
        ratio: RatioLimit { on: true, tenths },
        time: TimeLimit {
            on: false,
            minutes: 60,
        },
    }
}

fn seeding(limit: SeedLimit) -> TorrentLimits {
    TorrentLimits {
        seeding: Some(limit),
        ..TorrentLimits::default()
    }
}

async fn details(core: &CoreHandle, id: JobId) -> TorrentDetails {
    core.torrent(id).await.unwrap()
}

/// A core that downloads, with room for all of a test at once.
async fn taker(dir: &Path) -> CoreHandle {
    let mut config = torrent_config(&dir.join("taker"));
    config.max_active = Some(8);
    Core::spawn(config).await.unwrap()
}

/// Adds a torrent that starts when it is resumed.
async fn add(core: &CoreHandle, request: AddRequest) -> JobId {
    let request = AddRequest {
        paused: true,
        ..request
    };
    core.add(request).await.unwrap()
}

/// One more torrent for a core that gives another already.
async fn give(core: &CoreHandle, dir: &Path, torrent: &Torrent) -> JobId {
    torrent.save(&dir.join("seeder/downloads"));
    let request = AddRequest::torrent(torrent.bytes());
    let id = core.add(request).await.unwrap();
    wait_for(core, id, "the seeder", |j| facts(j).is_seeding()).await;
    id
}

/// A torrent that nobody has but a web server on this machine.
async fn on_the_web(name: &str, length: usize) -> (Torrent, Server, Tracker) {
    let server = serve(ServerConfig::new(1)).await;
    // One on this machine is used only by the word of a tracker that is here
    // too.
    let tracker = Tracker::new().await;
    let torrent = Torrent::new(name, &[("a.bin", length)], &[&tracker.link]);
    let torrent = torrent.with_web_seed(server.url_for("/").as_str());
    let (path, content) = &torrent.files[0];
    let path = format!("/{}", path.to_str().unwrap().replace('\\', "/"));
    server.add_body(&path, content.clone(), "\"1\"");
    (torrent, server, tracker)
}

fn downloads(job: &JobView) -> bool {
    facts(job).stage == TorrentStage::Downloading
}

/// It does not send any more, and has said why.
fn has_ended(job: &JobView) -> bool {
    facts(job).seeding_end.is_some() && facts(job).stage == TorrentStage::Idle
}

/// It has got no more than a beginning.
async fn assert_held(core: &CoreHandle, id: JobId) {
    let job = job(core, id).await;
    assert_ne!(job.state, JobState::Completed);
    assert!(job.downloaded < LENGTH as u64 / 2, "{job:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_limit_is_for_one_torrent() {
    let dir = temp_dir("torrent-limit-down");
    let [one, other] = ["One", "Other"].map(|name| Torrent::new(name, &[("a", LENGTH)], &[]));
    let seeder = Seeder::new(&dir, &one).await;
    give(&seeder.core, &dir, &other).await;
    let (web, _server, _tracker) = on_the_web("Web", LENGTH).await;

    let core = taker(&dir).await;
    let one = add(&core, AddRequest::new(one.magnet(seeder.address))).await;
    let web = add(&core, AddRequest::torrent(web.bytes())).await;
    let other = add(&core, AddRequest::new(other.magnet(seeder.address))).await;
    core.set_torrent_limits(one, download(LEAST)).await.unwrap();
    core.set_torrent_limits(web, download(LEAST)).await.unwrap();
    for id in [one, web] {
        core.resume(id).await.unwrap();
        wait_for(&core, id, "a beginning", downloads).await;
    }
    core.resume(other).await.unwrap();
    completed(&core, other).await;
    assert_held(&core, one).await;
    assert_held(&core, web).await;

    // They run, and hear of it at once.
    for id in [one, web] {
        let limits = TorrentLimits::default();
        core.set_torrent_limits(id, limits).await.unwrap();
        completed(&core, id).await;
    }
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_limit_is_for_one_torrent() {
    let dir = temp_dir("torrent-limit-up");
    let [one, other] = ["One", "Other"].map(|name| Torrent::new(name, &[("a", LENGTH)], &[]));
    let seeder = Seeder::new(&dir, &one).await;
    give(&seeder.core, &dir, &other).await;
    // It sends already, to nobody.
    let set = |limits| seeder.core.set_torrent_limits(seeder.id, limits);
    set(upload(LEAST)).await.unwrap();

    let core = taker(&dir).await;
    let [one, other] = [&one, &other].map(|torrent| torrent.magnet(seeder.address));
    let one = core.add(AddRequest::new(one)).await.unwrap();
    wait_for(&core, one, "a beginning", downloads).await;
    let other = core.add(AddRequest::new(other)).await.unwrap();
    completed(&core, other).await;
    assert_held(&core, one).await;
    // A list says so without asking for more.
    let told = async || facts(&job(&seeder.core, seeder.id).await).limits;
    assert_eq!(told().await, upload(LEAST));
    set(TorrentLimits::default()).await.unwrap();
    assert_eq!(told().await, TorrentLimits::default());
    completed(&core, one).await;
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

/// Each of the two is once the smaller one. A torrent that somebody else
/// gives is there to say when time enough has gone by.
#[tokio::test(flavor = "multi_thread")]
async fn the_general_limit_and_that_of_the_torrent_both_count() {
    const MOST: u64 = 999_999 * 1024;
    let dir = temp_dir("torrent-limit-both");
    let names = ["One", "Two", "Three"];
    let [one, two, three] = names.map(|name| Torrent::new(name, &[("a", LENGTH)], &[]));
    let seeder = Seeder::new(&dir.join("1"), &one).await;
    let free = Seeder::new(&dir.join("2"), &two).await;
    give(&free.core, &dir.join("2"), &three).await;
    let general = async |on: bool| {
        let limit = Limit { on, kbs: 1 };
        let change = Change::LimitUpload(limit);
        seeder.core.change_setting(change).await.unwrap();
    };
    let own = |speed| seeder.core.set_torrent_limits(seeder.id, upload(speed));
    let in_force = async || details(&seeder.core, seeder.id).await.in_force.upload;

    general(true).await;
    own(MOST).await.unwrap();
    assert_eq!(in_force().await, Some(1024));
    let core = taker(&dir).await;
    let magnet = one.magnet(seeder.address);
    let one = core.add(AddRequest::new(magnet)).await.unwrap();
    wait_for(&core, one, "a beginning", downloads).await;
    let get = async |torrent: &Torrent| {
        let magnet = torrent.magnet(free.address);
        let id = core.add(AddRequest::new(magnet)).await.unwrap();
        completed(&core, id).await;
    };
    get(&two).await;
    assert_held(&core, one).await;

    own(LEAST).await.unwrap();
    general(false).await;
    assert_eq!(in_force().await, Some(LEAST));
    get(&three).await;
    assert_held(&core, one).await;

    own(MOST).await.unwrap();
    assert_eq!(in_force().await, Some(MOST));
    completed(&core, one).await;
    for core in [&core, &seeder.core, &free.core] {
        core.shutdown().await.unwrap();
    }
}

/// Lets the clock of tokio run on as long as the test does, in small steps
/// with some work in between. All speed limits go by it.
async fn feed() {
    loop {
        // It would go on by itself while everybody waits, and what is on its
        // way through the system then is not known to it. It does not while
        // there is such a thread.
        let pause = || std::thread::sleep(Duration::from_millis(1));
        tokio::task::spawn_blocking(pause).await.unwrap();
        tokio::time::advance(Duration::from_millis(4)).await;
    }
}

/// Three torrents with a limit, each of another kind, and one without, all at
/// once.
#[tokio::test(start_paused = true)]
async fn the_bytes_keep_to_the_limit_by_a_clock_that_is_fed() {
    const SPEED: u64 = 100 * 1024;
    const LENGTH: usize = 800 * KIB;
    let feeding = tokio::spawn(feed());
    let dir = temp_dir("torrent-limit-fed");
    let names = ["Down", "Up", "Free"];
    let [down, up, free] = names.map(|name| Torrent::new(name, &[("a", LENGTH)], &[]));
    let seeder = Seeder::new(&dir, &down).await;
    give(&seeder.core, &dir, &free).await;
    let sent = give(&seeder.core, &dir, &up).await;
    let limits = seeder.core.set_torrent_limits(sent, upload(SPEED));
    limits.await.unwrap();
    let (web, _server, _tracker) = on_the_web("Web", LENGTH).await;

    let core = taker(&dir).await;
    let from_seeder = |torrent: &Torrent| AddRequest::new(torrent.magnet(seeder.address));
    let down = add(&core, from_seeder(&down)).await;
    let up = add(&core, from_seeder(&up)).await;
    let free = add(&core, from_seeder(&free)).await;
    let web = add(&core, AddRequest::torrent(web.bytes())).await;
    for id in [down, web] {
        core.set_torrent_limits(id, download(SPEED)).await.unwrap();
    }
    let start = tokio::time::Instant::now();
    for id in [down, up, web, free] {
        core.resume(id).await.unwrap();
    }
    // Side by side: after the first one that is slow the others would have had
    // time enough without any limit.
    let time = async |id| {
        completed(&core, id).await;
        start.elapsed().as_secs_f64()
    };
    let (down, up, web, free) = tokio::join!(time(down), time(up), time(web), time(free));
    // What a limiter saves up in a quarter of a second passes at once, and so
    // does the last step of every connection.
    let at_once = SPEED / 4 + 4 * 16 * 1024;
    let least = (LENGTH as u64 - at_once) as f64 / SPEED as f64;
    for (what, fed) in [("down", down), ("up", up), ("web", web)] {
        assert!(fed >= least, "{what}: {fed} s, not {least}");
    }
    assert!(free < least, "without a limit: {free} s");
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
    feeding.abort();
}

/// A torrent of which somebody wants the first file and then the second: that
/// is six tenths of it, and the rest.
fn in_two() -> Torrent {
    Torrent::new("Two", &[("a", 600 * KIB), ("b", 400 * KIB)], &[])
}

/// Downloads these files of a torrent.
async fn get(core: &CoreHandle, torrent: &Torrent, from: SocketAddr, files: &[usize]) -> JobId {
    let id = core.add(asking(torrent.magnet(from))).await.unwrap();
    wait_for(core, id, "the question", |j| j.details.awaiting_choice).await;
    let choice = Choice::Torrent {
        files: files.to_vec(),
        folder: None,
        sequential: false,
        seed_limit: None,
    };
    core.choose(id, choice).await.unwrap();
    completed(core, id).await;
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn an_own_ratio_may_be_lower_than_the_general_one() {
    let dir = temp_dir("torrent-limit-ratio-lower");
    let torrent = in_two();
    let seeder = Seeder::new(&dir, &torrent).await;
    let change = Change::SeedRatio(ratio(20).ratio);
    seeder.core.change_setting(change).await.unwrap();
    let set = seeder.core.set_torrent_limits(seeder.id, seeding(ratio(5)));
    set.await.unwrap();
    assert_eq!(
        details(&seeder.core, seeder.id).await.in_force.seeding,
        ratio(5)
    );

    let core = taker(&dir).await;
    get(&core, &torrent, seeder.address, &[0]).await;
    let over = wait_for(&seeder.core, seeder.id, "enough", has_ended).await;
    assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::Ratio));
    let sent = facts(&over).ratio().unwrap();
    assert!((0.5..0.8).contains(&sent), "{sent}");
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_own_ratio_may_be_higher_than_the_general_one() {
    let dir = temp_dir("torrent-limit-ratio-higher");
    let torrent = in_two();
    let seeder = Seeder::new(&dir, &torrent).await;
    let set = seeder
        .core
        .set_torrent_limits(seeder.id, seeding(ratio(20)));
    set.await.unwrap();
    // A change of the general one is not for this torrent.
    let change = Change::SeedRatio(ratio(5).ratio);
    seeder.core.change_setting(change).await.unwrap();

    let core = taker(&dir).await;
    let id = get(&core, &torrent, seeder.address, &[0]).await;
    let is_past = |j: &JobView| facts(j).ratio() >= Some(0.6);
    let past = wait_for(&seeder.core, seeder.id, "more than a half", is_past).await;
    assert!(facts(&past).is_seeding());
    // Whoever wants the rest still gets it.
    let more = vec![(1, FilePriority::Normal)];
    core.set_files(id, more).await.unwrap();
    let all = |j: &JobView| j.state == JobState::Completed && facts(j).files == Some((2, 2));
    wait_for(&core, id, "the rest", all).await;
    let is_past = |j: &JobView| facts(j).ratio() >= Some(1.0);
    let past = wait_for(&seeder.core, seeder.id, "all of it", is_past).await;
    assert!(facts(&past).is_seeding());

    // It has an end too.
    let second = Core::spawn(torrent_config(&dir.join("second")));
    let second = second.await.unwrap();
    get(&second, &torrent, seeder.address, &[0, 1]).await;
    let over = wait_for(&seeder.core, seeder.id, "enough", has_ended).await;
    assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::Ratio));
    assert!(facts(&over).ratio().unwrap() >= 2.0);
    for core in [&core, &second, &seeder.core] {
        core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_that_has_ended_waits_for_the_user_with_a_higher_limit_too() {
    let dir = temp_dir("torrent-limit-again");
    let torrent = in_two();
    let seeder = Seeder::new(&dir, &torrent).await;
    let (core, id) = (&seeder.core, seeder.id);
    let change = Change::SeedRatio(ratio(5).ratio);
    core.change_setting(change).await.unwrap();
    let taker = taker(&dir).await;
    get(&taker, &torrent, seeder.address, &[0]).await;
    wait_for(core, id, "enough", has_ended).await;

    core.set_torrent_limits(id, seeding(ratio(10)))
        .await
        .unwrap();
    let ended = job(core, id).await;
    assert_eq!(facts(&ended).seeding_end, Some(SeedingEnd::Ratio));
    assert_eq!(facts(&ended).stage, TorrentStage::Idle);

    // Now it goes on, as far as the new limit and no further.
    core.resume(id).await.unwrap();
    let sends = wait_for(core, id, "it to send again", |j| facts(j).is_seeding()).await;
    assert_eq!(facts(&sends).seeding_end, None);
    assert_eq!(details(core, id).await.limits, seeding(ratio(10)));
    let address = details(core, id).await.listens_at.unwrap();
    let second = Core::spawn(torrent_config(&dir.join("second")));
    let second = second.await.unwrap();
    get(&second, &torrent, address, &[0]).await;
    let over = wait_for(core, id, "enough", has_ended).await;
    assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::Ratio));
    assert!(facts(&over).ratio().unwrap() >= 1.0);

    // This one it has reached, so it is off when it begins once more.
    core.resume(id).await.unwrap();
    wait_for(core, id, "it to send again", |j| facts(j).is_seeding()).await;
    let mut off = ratio(10);
    off.ratio.on = false;
    assert_eq!(details(core, id).await.limits, seeding(off));
    // A torrent that sends ends at once if it has given that much.
    core.set_torrent_limits(id, TorrentLimits::default())
        .await
        .unwrap();
    let over = wait_for(core, id, "enough", has_ended).await;
    assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::Ratio));
    for core in [&taker, &second, core] {
        core.shutdown().await.unwrap();
    }
}

/// A torrent that has sent half of itself, as far as the general limit lets
/// it, and is about to end: it has said goodbye to its tracker, and waits for
/// the answer. That takes three seconds, for there is none. If the machine is
/// too busy to do anything in that time, it has ended, and all that is tried
/// here is to be the same.
struct Ending {
    dir: TestDir,
    seeder: Seeder,
    taker: CoreHandle,
    _tracker: Tracker,
}

impl Ending {
    async fn new(name: &str) -> Self {
        let dir = temp_dir(name);
        let tracker = Tracker::new().await;
        tracker.is_silent_at_the_end();
        let files = [("a", 600 * KIB), ("b", 400 * KIB)];
        let torrent = Torrent::new("Ending", &files, &[&tracker.link]);
        let seeder = Seeder::new(&dir, &torrent).await;
        let change = Change::SeedRatio(ratio(5).ratio);
        seeder.core.change_setting(change).await.unwrap();
        let taker = taker(&dir).await;
        get(&taker, &torrent, seeder.address, &[0]).await;
        tracker.hears_goodbye_of(seeder.address).await;
        let is_idle = |j: &JobView| facts(j).stage == TorrentStage::Idle;
        wait_for(&seeder.core, seeder.id, "its goodbye", is_idle).await;
        Self {
            dir,
            seeder,
            taker,
            _tracker: tracker,
        }
    }

    /// It ends by the limit that it had reached, and stays so until somebody
    /// resumes it.
    async fn ends_by_its_ratio(self) {
        let (core, id) = (&self.seeder.core, self.seeder.id);
        let over = wait_for(core, id, "an end", has_ended).await;
        assert_eq!(facts(&over).seeding_end, Some(SeedingEnd::Ratio));
        assert_eq!(facts(&over).stage, TorrentStage::Idle);
        core.resume(id).await.unwrap();
        let sends = |j: &JobView| facts(j).is_seeding();
        wait_for(core, id, "it to send again", sends).await;
        for core in [&self.taker, core] {
            core.shutdown().await.unwrap();
        }
    }
}

/// More than it has sent, or longer than it was there.
fn far_higher() -> SeedLimit {
    SeedLimit {
        time: TimeLimit {
            on: true,
            minutes: 600,
        },
        ..ratio(20)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_own_limit_that_comes_during_the_end_is_too_late() {
    let ending = Ending::new("torrent-limit-late-own").await;
    let (core, id) = (&ending.seeder.core, ending.seeder.id);
    let limits = seeding(ratio(20));
    core.set_torrent_limits(id, limits).await.unwrap();
    assert_eq!(details(core, id).await.limits, limits);
    ending.ends_by_its_ratio().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_general_limit_that_comes_during_the_end_is_too_late() {
    let ending = Ending::new("torrent-limit-late-general").await;
    let higher = far_higher();
    let core = &ending.seeder.core;
    for change in [
        Change::SeedRatio(higher.ratio),
        Change::SeedTime(higher.time),
    ] {
        core.change_setting(change).await.unwrap();
    }
    ending.ends_by_its_ratio().await;
}

/// The next start of the app does not send again without being asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_torrent_that_ends_together_with_the_app_has_ended() {
    let ending = Ending::new("torrent-limit-late-quit").await;
    let (core, id) = (&ending.seeder.core, ending.seeder.id);
    let limits = seeding(far_higher());
    core.set_torrent_limits(id, limits).await.unwrap();
    core.shutdown().await.unwrap();

    let core = Core::spawn(torrent_config(&ending.dir.join("seeder")));
    let core = core.await.unwrap();
    let ended = job(&core, id).await;
    assert_eq!(facts(&ended).seeding_end, Some(SeedingEnd::Ratio));
    assert_eq!(details(&core, id).await.limits, limits);
    for core in [&ending.taker, &core] {
        core.shutdown().await.unwrap();
    }
}

/// The user stops it at that moment, and wants it to go on after all.
#[tokio::test(flavor = "multi_thread")]
async fn one_that_is_resumed_during_the_end_goes_on() {
    let ending = Ending::new("torrent-limit-late-resume").await;
    let (core, id) = (&ending.seeder.core, ending.seeder.id);
    let limits = seeding(far_higher());
    core.set_torrent_limits(id, limits).await.unwrap();
    // Not if it has ended already.
    let _ = core.pause(id).await;
    core.resume(id).await.unwrap();
    let sends = |j: &JobView| facts(j).is_seeding();
    let sends = wait_for(core, id, "it to send again", sends).await;
    assert_eq!(facts(&sends).seeding_end, None);
    assert_eq!(details(core, id).await.limits, limits);
    for core in [&ending.taker, core] {
        core.shutdown().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_limits_are_there_after_a_restart() {
    let dir = temp_dir("torrent-limit-restart");
    let [one, other] = ["One", "Other"].map(|name| Torrent::new(name, &[("a", LENGTH)], &[]));
    let seeder = Seeder::new(&dir, &one).await;
    give(&seeder.core, &dir, &other).await;
    let taker = async || {
        let core = taker(&dir).await;
        let id = core.list().await.unwrap().first().map(|job| job.id);
        (core, id)
    };
    let (core, _) = taker().await;
    let id = add(&core, AddRequest::new(one.magnet(seeder.address))).await;
    let general = SeedLimit::of(&core.settings().await.unwrap());
    let is = async |core: &CoreHandle, limits: TorrentLimits| {
        let details = details(core, id).await;
        assert_eq!(details.limits, limits);
        let (download, upload) = (details.in_force.download, details.in_force.upload);
        assert_eq!((download, upload), (limits.download, limits.upload));
        let seeding = limits.seeding.unwrap_or(general);
        assert_eq!(details.in_force.seeding, seeding);
    };
    is(&core, TorrentLimits::default()).await;
    let limits = TorrentLimits {
        download: Some(LEAST),
        upload: Some(5000),
        seeding: Some(ratio(7)),
    };
    core.set_torrent_limits(id, limits).await.unwrap();
    is(&core, limits).await;
    core.shutdown().await.unwrap();

    let (core, saved) = taker().await;
    assert_eq!(saved, Some(id));
    is(&core, limits).await;
    core.resume(id).await.unwrap();
    wait_for(&core, id, "a beginning", downloads).await;
    let other = AddRequest::new(other.magnet(seeder.address));
    let other = core.add(other).await.unwrap();
    completed(&core, other).await;
    assert_held(&core, id).await;

    core.set_torrent_limits(id, TorrentLimits::default())
        .await
        .unwrap();
    is(&core, TorrentLimits::default()).await;
    completed(&core, id).await;
    core.shutdown().await.unwrap();
    let (core, _) = taker().await;
    is(&core, TorrentLimits::default()).await;
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

/// What the window shows is what the limit goes by, and both count by the files
/// that are wanted. A piece that one of them shares with one that is not comes
/// along, and that is no reason to send more.
#[tokio::test(flavor = "multi_thread")]
async fn the_ratio_is_that_of_the_files_that_are_wanted() {
    let dir = temp_dir("torrent-limit-half");
    // Three pieces. The second is in both files.
    let files = [("a", 150 * KIB), ("b", 150 * KIB)];
    let torrent = Torrent::in_pieces(100 * KIB, "Half", &files, &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let core = taker(&dir).await;
    let change = Change::SeedRatio(ratio(12).ratio);
    core.change_setting(change).await.unwrap();
    let id = get(&core, &torrent, seeder.address, &[0]).await;
    // Or the next one would get a part from there.
    seeder.core.shutdown().await.unwrap();
    let begins = wait_for(&core, id, "it to send", |j| facts(j).is_seeding()).await;
    let size = 150 * KIB as u64;
    assert_eq!((facts(&begins).size, begins.total), (size, Some(size)));
    assert_eq!(facts(&begins).ratio(), Some(0.0));

    // Two pieces are two thirds of the torrent, and more than the limit says
    // of the one file. Of the pieces it has they are just all.
    let address = details(&core, id).await.listens_at.unwrap();
    let second = Core::spawn(torrent_config(&dir.join("second")));
    let second = second.await.unwrap();
    get(&second, &torrent, address, &[0]).await;
    let over = wait_for(&core, id, "enough", has_ended).await;
    let over = facts(&over);
    assert_eq!(over.seeding_end, Some(SeedingEnd::Ratio));
    assert_eq!(over.uploaded, 200 * KIB as u64);
    assert_eq!(over.ratio(), Some(200.0 / 150.0));

    // It has reached this limit, so it goes on without.
    core.resume(id).await.unwrap();
    let mut off = ratio(12);
    off.ratio.on = false;
    assert_eq!(details(&core, id).await.limits, seeding(off));
    core.shutdown().await.unwrap();
    second.shutdown().await.unwrap();
}

/// Of a torrent of which only an empty file is wanted there is nothing to send.
/// So it has no ratio, and reaches no limit for that.
#[tokio::test(flavor = "multi_thread")]
async fn one_that_has_nothing_to_send_has_no_ratio() {
    let dir = temp_dir("torrent-limit-empty");
    let torrent = Torrent::new("Empty", &[("nothing", 0), ("a", 100 * KIB)], &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let core = taker(&dir).await;
    let change = Change::SeedRatio(ratio(10).ratio);
    core.change_setting(change).await.unwrap();
    let id = get(&core, &torrent, seeder.address, &[0]).await;
    // Longer than the session needs to notice that a limit is reached.
    let goes_on = |j: &JobView| facts(j).seeded >= Duration::from_secs(2);
    let sends = wait_for(&core, id, "it to go on", goes_on).await;
    let sends = facts(&sends);
    assert_eq!((sends.ratio(), sends.size), (None, 0));
    assert!(sends.is_seeding() && sends.seeding_end.is_none());
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

/// The files are chosen after the limit, and say nothing about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_limit_holds_for_one_that_waited_for_its_choice() {
    let dir = temp_dir("torrent-limit-choice");
    let [one, other] = ["One", "Other"].map(|name| Torrent::new(name, &[("a", LENGTH)], &[]));
    let seeder = Seeder::new(&dir, &one).await;
    give(&seeder.core, &dir, &other).await;
    let core = taker(&dir).await;
    let magnet = one.magnet(seeder.address);
    let one = core.add(asking(magnet)).await.unwrap();
    wait_for(&core, one, "the question", |j| j.details.awaiting_choice).await;
    let limits = TorrentLimits {
        seeding: Some(ratio(7)),
        ..download(LEAST)
    };
    core.set_torrent_limits(one, limits).await.unwrap();
    let choice = Choice::Torrent {
        files: vec![0],
        folder: None,
        sequential: false,
        seed_limit: None,
    };
    core.choose(one, choice).await.unwrap();
    wait_for(&core, one, "a beginning", downloads).await;
    assert_eq!(details(&core, one).await.limits, limits);
    get(&core, &other, seeder.address, &[0]).await;
    assert_held(&core, one).await;
    core.shutdown().await.unwrap();
    seeder.core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_the_upload_slots_reaches_a_torrent_that_runs() {
    const PEERS: usize = 6;
    let dir = temp_dir("torrent-limit-slots");
    let torrent = Torrent::new("Slots", &[("a", LENGTH)], &[]);
    let seeder = Seeder::new(&dir, &torrent).await;
    let (core, id) = (&seeder.core, seeder.id);
    // Nobody is done before the end of the test.
    core.set_torrent_limits(id, upload(LEAST)).await.unwrap();
    core.change_setting(Change::UploadSlots(1)).await.unwrap();
    let mut takers = Vec::new();
    for _ in 0..PEERS {
        let mut config = SessionConfig::new(Net::new(&NetConfig::default()).unwrap());
        config.listen = "127.0.0.1:0".parse().unwrap();
        config.dht = None;
        let session = Session::start(config).await.unwrap();
        let storage = MemoryStorage::new(torrent.info(), Selection::all()).unwrap();
        let mut request = TorrentRequest::new(torrent.metainfo.clone(), Arc::new(storage));
        request.peers.push(seeder.address);
        session.add(request).unwrap();
        takers.push(session);
    }
    let serves = async |served: usize| {
        let deadline = Instant::now() + LONGEST_WAIT;
        loop {
            let peers = details(core, id).await.peers;
            let now = peers.iter().filter(|peer| peer.is_served).count();
            if peers.len() == PEERS && now == served {
                return;
            }
            assert!(Instant::now() < deadline, "not {served}: {peers:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    // One more than there are slots is on trial.
    serves(2).await;
    core.change_setting(Change::UploadSlots(3)).await.unwrap();
    serves(4).await;
    core.change_setting(Change::UploadSlots(20)).await.unwrap();
    serves(PEERS).await;
    core.change_setting(Change::UploadSlots(2)).await.unwrap();
    serves(3).await;
    for taker in takers {
        taker.stop().await;
    }
    core.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_can_not_be_changes_nothing() {
    let dir = temp_dir("torrent-limit-refused");
    let core = taker(&dir).await;
    let file = add(&core, AddRequest::new("http://127.0.0.1:9/file.bin")).await;
    let before = job(&core, file).await;
    let refused = core.set_torrent_limits(file, download(5000)).await;
    assert!(matches!(refused, Err(CoreError::NotAllowed(_))));
    assert_eq!(job(&core, file).await, before);
    let nobody = JobId::new();
    let refused = core.set_torrent_limits(nobody, download(5000)).await;
    assert!(matches!(refused, Err(CoreError::NoSuchJob(id)) if id == nobody));

    let torrent = Torrent::new("Refused", &[("a", 1000)], &[]);
    let id = add(&core, AddRequest::torrent(torrent.bytes())).await;
    let limits = TorrentLimits {
        download: Some(5000),
        upload: Some(6000),
        seeding: Some(ratio(7)),
    };
    core.set_torrent_limits(id, limits).await.unwrap();
    let long = SeedLimit {
        time: TimeLimit {
            on: true,
            minutes: 525_601,
        },
        ..ratio(7)
    };
    // The other two of each are fine, and not taken either.
    for wrong in [
        download(0),
        download(LEAST - 1),
        download(999_999 * 1024 + 1),
        upload(0),
        upload(u64::MAX),
        seeding(ratio(0)),
        seeding(ratio(1001)),
        seeding(long),
    ] {
        let refused = core.set_torrent_limits(id, wrong).await;
        let is_right = matches!(refused, Err(CoreError::InvalidSetting(_)));
        assert!(is_right, "{wrong:?}: {refused:?}");
        assert_eq!(details(&core, id).await.limits, limits);
    }
    core.shutdown().await.unwrap();
}
