//! Web seeds that are out of order, or not what they seem.

use std::time::Duration;

use allmedia_net::{HostPermit, Net, NetConfig};
use allmedia_torrent::session::{
    PeerSource, Session, SessionConfig, TorrentHandle, TorrentRequest, WebSeedInfo, WebSeedState,
};
use allmedia_torrent::webseed::Fault;
use tokio::time::sleep;

use crate::servers::HttpTracker;
use crate::storage_support::{Folder, Torrent};
use crate::support::{
    KIB, LIMIT, address, assert_same, config, downloaded, metainfo_with, seed, stop, until,
};
use crate::web_seeds::{until_web, web_config, web_request};
use crate::web_server::{Ask, Does, WebServer, files};

/// More than fits into the first request.
fn torrent() -> Torrent {
    Torrent::single("t", 64 * KIB, 1600 * KIB)
}

/// A session that loads the torrent from `server`, and its folder.
async fn start(
    torrent: &Torrent,
    server: &WebServer,
    config: SessionConfig,
) -> (Session, TorrentHandle, Folder) {
    let folder = Folder::new();
    let session = Session::start(config).await.unwrap();
    let request = web_request(torrent, &folder, &[server.link("/t")]);
    let handle = session.add(request).unwrap();
    (session, handle, folder)
}

/// Names a peer that has everything, and sees that the torrent gets done.
async fn finish(
    torrent: &Torrent,
    server: WebServer,
    (session, handle, folder): (Session, TorrentHandle, Folder),
) {
    let (seeder, _, _seeds) = seed(torrent, |_| {}).await;
    let peer = address(&seeder);
    handle.add_peers(PeerSource::Caller, [peer]).await.unwrap();
    downloaded(&handle).await;
    assert_same(torrent, &folder);
    server.stop();
    stop([session, seeder]).await;
}

fn is_dropped(web: &WebSeedInfo) -> bool {
    matches!(web.state, WebSeedState::Dropped { .. })
}

fn is_resting(web: &WebSeedInfo) -> bool {
    matches!(web.state, WebSeedState::Resting { .. })
}

/// Sees that a web seed is dropped for this reason after one request.
async fn is_dropped_at_once(torrent: Torrent, server: WebServer, reason: Fault) {
    let started = start(&torrent, &server, web_config()).await;
    let web = until_web(&started.1, 0, "dropped", is_dropped).await;
    assert_eq!(web.state, WebSeedState::Dropped { reason });
    assert_eq!(web.downloaded, 0);
    assert_eq!(server.asks().len(), 1);
    finish(&torrent, server, started).await;
}

#[tokio::test]
async fn one_that_does_not_have_the_file_is_dropped() {
    let torrent = torrent();
    let server = WebServer::with([].into(), |_, _| Does::Serve).await;
    is_dropped_at_once(torrent, server, Fault::Refused(404)).await;
}

#[tokio::test]
async fn one_with_a_shorter_file_is_dropped() {
    let torrent = torrent();
    let mut files = files(&torrent);
    files.get_mut("/t").unwrap().pop();
    let server = WebServer::with(files, |_, _| Does::Serve).await;
    is_dropped_at_once(torrent, server, Fault::OtherSize).await;
}

#[tokio::test]
async fn one_with_hardly_anything_of_the_file_is_dropped() {
    // The file ends before most ranges begin.
    let torrent = torrent();
    let mut files = files(&torrent);
    files.get_mut("/t").unwrap().truncate(1);
    let server = WebServer::with(files, |_, _| Does::Serve).await;
    is_dropped_at_once(torrent, server, Fault::OtherSize).await;
}

#[tokio::test]
async fn one_without_ranges_is_dropped_if_a_part_is_wanted() {
    let torrent = torrent();
    let server = WebServer::of(&torrent, |_, _| Does::Whole).await;
    is_dropped_at_once(torrent, server, Fault::NoRanges).await;
}

#[tokio::test]
async fn one_without_ranges_is_good_for_a_torrent_that_is_one_request() {
    let torrent = Torrent::new("t", 64 * KIB, &[("a", 200 * KIB), ("b", 90 * KIB)]);
    let server = WebServer::of(&torrent, |_, _| Does::Whole).await;
    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let request = web_request(&torrent, &folder, &[server.link("/")]);
    let handle = session.add(request).unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    assert_eq!(server.asks().len(), 2);
    server.stop();
    stop([session]).await;
}

/// Sees that a web seed rests for this reason, and others give the rest.
/// Nothing is asked of it again while anybody looks.
async fn is_left_alone(does: fn() -> Does, mut config: SessionConfig, reason: Fault, came: usize) {
    let torrent = torrent();
    let server = WebServer::of(&torrent, move |_, _| does()).await;
    config.timing.redial = LIMIT * 60;
    let started = start(&torrent, &server, config).await;
    let web = until_web(&started.1, 0, "resting", is_resting).await;
    let WebSeedState::Resting { reason: why, .. } = web.state else {
        unreachable!("checked above");
    };
    assert_eq!((why, web.downloaded), (reason, came as u64));
    assert_eq!(server.asks().len(), 1);
    finish(&torrent, server, started).await;
}

#[tokio::test]
async fn one_without_ranges_is_dropped_however_small_the_files_are() {
    // The first request is for 1 MiB, wherever it begins. That is never a
    // number of whole files.
    let names: Vec<String> = (10..30).map(|at| at.to_string()).collect();
    let files: Vec<(&str, usize)> = names.iter().map(|name| (&**name, 100 * KIB)).collect();
    let torrent = Torrent::new("t", 64 * KIB, &files);
    let server = WebServer::of(&torrent, |_, _| Does::Whole).await;
    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let request = web_request(&torrent, &folder, &[server.link("/")]);
    let handle = session.add(request).unwrap();
    let web = until_web(&handle, 0, "dropped", is_dropped).await;
    let reason = Fault::NoRanges;
    assert_eq!(web.state, WebSeedState::Dropped { reason });
    // It has given the files that were asked for as a whole, until one was
    // not.
    let asks = server.asks();
    let (last, whole) = asks.split_last().unwrap();
    assert!(last.range.len() < 100 * KIB, "{asks:?}");
    assert!(whole.iter().all(|ask| ask.range == (0..100 * KIB)));
    assert_eq!(web.downloaded, (whole.len() * 100 * KIB) as u64);
    finish(&torrent, server, (session, handle, folder)).await;
}

#[tokio::test]
async fn one_that_never_answers_is_left_alone() {
    let mut config = web_config();
    config.timing.request = Duration::from_secs(2);
    is_left_alone(|| Does::Nothing, config, Fault::Silent, 0).await;
}

/// The client gives up before the session does. So it is by default, only
/// later.
fn web_config_with_a_hasty_client() -> SessionConfig {
    let net = NetConfig {
        read_timeout: Duration::from_millis(300),
        ..NetConfig::default()
    };
    let mut config = web_config();
    config.net = Net::new(&net).unwrap();
    config
}

#[tokio::test]
async fn the_client_can_lose_its_patience_first() {
    let config = web_config_with_a_hasty_client();
    is_left_alone(|| Does::Nothing, config, Fault::Silent, 0).await;
}

#[tokio::test]
async fn one_that_goes_silent_in_the_middle_is_not_cut_off() {
    let config = web_config_with_a_hasty_client();
    is_left_alone(|| Does::Stall(1000), config, Fault::Silent, 1000).await;
}

#[tokio::test]
async fn four_that_trickle_do_not_keep_a_good_one_out() {
    let torrent = Torrent::single("t", 64 * KIB, 8192 * KIB);
    let pause = Duration::from_millis(50);
    let slow = WebServer::of(&torrent, move |_, _| Does::Trickle(pause)).await;
    let good = WebServer::good(&torrent).await;
    let mut links: Vec<String> = (0..4).map(|at| slow.link(&format!("/t?{at}"))).collect();
    links.push(good.link("/t"));
    let mut config = web_config();
    config.timing.request = Duration::from_secs(1);
    let folder = Folder::new();
    let session = Session::start(config).await.unwrap();
    let handle = session.add(web_request(&torrent, &folder, &links)).unwrap();
    // All that the four do not hold. The picker gives that to others as well,
    // but takes its time.
    until_web(&handle, 4, "at work", |web| {
        web.downloaded >= 4 * 1024 * KIB as u64
    })
    .await;
    slow.stop();
    good.stop();
    stop([session]).await;
}

#[tokio::test]
async fn two_that_trickle_do_not_keep_the_only_piece() {
    let torrent = Torrent::single("t", 4096 * KIB, 4096 * KIB);
    let pause = Duration::from_millis(50);
    for has_good_one in [true, false] {
        let slow = WebServer::of(&torrent, move |_, _| Does::Trickle(pause)).await;
        let good = WebServer::good(&torrent).await;
        let (seeder, _, _seeds) = seed(&torrent, |_| {}).await;
        let mut links: Vec<String> = (0..2).map(|at| slow.link(&format!("/t?{at}"))).collect();
        if has_good_one {
            links.push(good.link("/t"));
        }
        let mut config = web_config();
        config.timing.request = Duration::from_secs(1);
        let folder = Folder::new();
        let session = Session::start(config).await.unwrap();
        let handle = session.add(web_request(&torrent, &folder, &links)).unwrap();
        if !has_good_one {
            let peer = address(&seeder);
            handle.add_peers(PeerSource::Caller, [peer]).await.unwrap();
        }
        downloaded(&handle).await;
        assert_same(&torrent, &folder);
        slow.stop();
        good.stop();
        stop([session, seeder]).await;
    }
}

/// Takes the only connection that is allowed to a host, and starts to load
/// from `links` there and at others.
async fn start_at_a_busy_host(
    torrent: &Torrent,
    busy: &WebServer,
    links: &[String],
) -> (HostPermit, Session, TorrentHandle, Folder) {
    let net = NetConfig {
        max_connections_per_host: 1,
        ..NetConfig::default()
    };
    let mut config = web_config();
    config.net = Net::new(&net).unwrap();
    let url = busy.link("/t").parse().unwrap();
    let taken = config.net.limiter().acquire(&url).await.unwrap();
    let folder = Folder::new();
    let session = Session::start(config).await.unwrap();
    let handle = session.add(web_request(torrent, &folder, links)).unwrap();
    (taken, session, handle, folder)
}

#[tokio::test]
async fn four_at_a_host_without_a_free_connection_do_not_keep_another_out() {
    // With one piece, whoever has it has everything.
    for pieces in [1, 128] {
        let torrent = Torrent::single("t", 64 * KIB, pieces * 64 * KIB);
        let busy = WebServer::good(&torrent).await;
        let good = WebServer::good(&torrent).await;
        let mut links: Vec<String> = (0..4).map(|at| busy.link(&format!("/t?{at}"))).collect();
        links.push(good.link("/t"));
        let (taken, session, handle, folder) = start_at_a_busy_host(&torrent, &busy, &links).await;
        downloaded(&handle).await;
        assert_same(&torrent, &folder);
        // They were not to blame.
        for web in &handle.web_seeds().await.unwrap()[..4] {
            assert_eq!((web.state, web.downloaded), (WebSeedState::Waiting, 0));
        }
        assert_eq!(busy.asks(), []);
        drop(taken);
        busy.stop();
        good.stop();
        stop([session]).await;
    }
}

#[tokio::test]
async fn two_at_two_busy_hosts_do_not_keep_each_other_from_a_connection() {
    // For each file of a piece they have to wait anew.
    let two = [("a", 32 * KIB), ("b", 32 * KIB)];
    for (torrent, path) in [
        (Torrent::single("t", 64 * KIB, 64 * KIB), "/t"),
        (Torrent::new("t", 64 * KIB, &two), "/"),
    ] {
        get_past_two_busy_hosts(&torrent, path).await;
    }
}

async fn get_past_two_busy_hosts(torrent: &Torrent, path: &str) {
    let servers = [
        WebServer::good(torrent).await,
        WebServer::good(torrent).await,
    ];
    let links = servers.each_ref().map(|server| server.link(path));
    let net = NetConfig {
        max_connections_per_host: 1,
        ..NetConfig::default()
    };
    let mut config = web_config();
    config.net = Net::new(&net).unwrap();
    // Three others take turns at each host, so there is always somebody in the
    // queue.
    let mut others = tokio::task::JoinSet::new();
    for link in &links {
        let url: allmedia_net::Url = link.parse().unwrap();
        let first = config.net.limiter().acquire(&url).await.unwrap();
        let mut first = Some(first);
        for _ in 0..3 {
            let (limiter, url) = (config.net.limiter().clone(), url.clone());
            let mut permit = first.take();
            others.spawn(async move {
                loop {
                    let held = match permit.take() {
                        Some(held) => held,
                        None => limiter.acquire(&url).await.unwrap(),
                    };
                    sleep(Duration::from_millis(400)).await;
                    drop(held);
                }
            });
        }
    }
    let folder = Folder::new();
    let session = Session::start(config).await.unwrap();
    let handle = session.add(web_request(torrent, &folder, &links)).unwrap();
    downloaded(&handle).await;
    assert_same(torrent, &folder);
    others.shutdown().await;
    for server in servers {
        server.stop();
    }
    stop([session]).await;
}

#[tokio::test]
async fn at_a_busy_host_they_go_on_when_there_is_a_connection() {
    let torrent = Torrent::single("t", 64 * KIB, 8192 * KIB);
    let busy = WebServer::good(&torrent).await;
    let links: Vec<String> = (0..6).map(|at| busy.link(&format!("/t?{at}"))).collect();
    let (taken, session, handle, folder) = start_at_a_busy_host(&torrent, &busy, &links).await;
    sleep(Duration::from_secs(2)).await;
    assert_eq!(busy.asks(), []);
    drop(taken);
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    busy.stop();
    stop([session]).await;
}

#[tokio::test]
async fn one_that_sends_a_bad_piece_gets_another_chance() {
    let torrent = torrent();
    let server = WebServer::of(&torrent, |number, _| match number {
        0 => Does::Spoil,
        _ => Does::Serve,
    })
    .await;
    let (session, handle, folder) = start(&torrent, &server, web_config()).await;
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    assert!(handle.stats().wasted > 0);
    // After it one piece, and more only when that was good.
    let asks: Vec<usize> = server.asks().iter().map(|ask| ask.range.len()).collect();
    assert_eq!(asks[..2], [1024 * KIB, 64 * KIB]);
    assert!(asks[2] > 64 * KIB, "{asks:?}");
    server.stop();
    stop([session]).await;
}

#[tokio::test]
async fn one_that_sends_three_bad_pieces_is_dropped() {
    let torrent = torrent();
    let server = WebServer::of(&torrent, |_, _| Does::Spoil).await;
    let started = start(&torrent, &server, web_config()).await;
    let web = until_web(&started.1, 0, "dropped", is_dropped).await;
    let reason = Fault::BadPiece;
    assert_eq!(web.state, WebSeedState::Dropped { reason });
    let asks: Vec<usize> = server.asks().iter().map(|ask| ask.range.len()).collect();
    assert_eq!(asks, [1024 * KIB, 64 * KIB, 64 * KIB]);
    // All that came was for nothing, and it is known. How much that is depends
    // on when a piece is checked: with the first bad one the rest of what was
    // asked for is broken off, and what is still on its way is not counted.
    let (asked, piece) = (asks.iter().sum::<usize>() as u64, 64 * KIB as u64);
    let stats = until(&started.1, "through with it", |stats| {
        stats.wasted >= 3 * piece
    })
    .await;
    assert!(stats.wasted <= stats.downloaded, "{stats:#?}");
    assert!(stats.downloaded <= asked, "{stats:#?}");
    finish(&torrent, server, started).await;
}

#[tokio::test]
async fn one_that_is_busy_is_asked_when_it_says() {
    let torrent = torrent();
    let hour = "Retry-After: 1800\r\n";
    let server = WebServer::of(&torrent, move |number, _| match number {
        0 => Does::Refuse("503 Service Unavailable", ""),
        1 => Does::Refuse("429 Too Many Requests", "Retry-After: 0\r\n"),
        2 => Does::Serve,
        _ => Does::Refuse("429 Too Many Requests", hour),
    })
    .await;
    let started = start(&torrent, &server, web_config()).await;
    let web = until_web(&started.1, 0, "left alone", |web| {
        matches!(web.state, WebSeedState::Resting { next, .. } if next > Duration::from_secs(60))
    })
    .await;
    let WebSeedState::Resting { reason, next } = web.state else {
        unreachable!("checked above");
    };
    assert_eq!(reason, Fault::Busy(429));
    assert!(next <= Duration::from_secs(1800));
    assert_eq!(
        (web.downloaded, server.asks().len()),
        (1024 * KIB as u64, 4)
    );
    finish(&torrent, server, started).await;
}

#[tokio::test]
async fn after_a_cut_it_goes_on_where_it_was() {
    let torrent = torrent();
    let server = WebServer::of(&torrent, |number, _| match number {
        0 => Does::Cut(100 * KIB),
        _ => Does::Serve,
    })
    .await;
    let (session, handle, folder) = start(&torrent, &server, web_config()).await;
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    let ranges: Vec<_> = server.asks().into_iter().map(|ask| ask.range).collect();
    // One piece and two blocks of the next had come.
    assert_eq!(ranges[1].start, ranges[0].start + 96 * KIB);
    assert_eq!(handle.stats().wasted, 0);
    server.stop();
    stop([session]).await;
}

#[tokio::test]
async fn an_address_in_a_private_network_is_never_asked() {
    let torrent = Torrent::single("t", 64 * KIB, 320 * KIB);
    let server = WebServer::good(&torrent).await;
    let port = server.address.port();
    let folder = Folder::new();
    let session = Session::start(config()).await.unwrap();
    let links = [
        server.link("/t"),
        format!("http://localhost:{port}/t"),
        format!("http://2130706433:{port}/t"),
        format!("http://[::ffff:127.0.0.1]:{port}/t"),
        "http://192.168.1.1/t".to_owned(),
        "https://router/t".to_owned(),
    ];
    let handle = session.add(web_request(&torrent, &folder, &links)).unwrap();
    until(&handle, "checked", |stats| stats.bytes_wanted > 0).await;
    // Long enough for several looks at the web seeds.
    sleep(Duration::from_secs(1)).await;
    let all = handle.web_seeds().await.unwrap();
    assert_eq!(all.len(), links.len());
    let reason = Fault::NotAllowed;
    for web in all {
        assert_eq!(web.state, WebSeedState::Dropped { reason }, "{web:?}");
    }
    assert_eq!(server.connections(), 0);
    finish(&torrent, server, (session, handle, folder)).await;
}

#[tokio::test]
async fn a_tracker_at_the_same_host_makes_it_allowed() {
    let torrent = Torrent::single("t", 64 * KIB, 320 * KIB);
    let server = WebServer::good(&torrent).await;
    let tracker = HttpTracker::saying(b"d8:intervali60e5:peers0:e").await;
    let folder = Folder::new();
    let session = Session::start(config()).await.unwrap();
    let mut request = web_request(&torrent, &folder, &[]);
    // Another name for this machine is another host.
    let other = format!("http://localhost:{}/t", server.address.port());
    let links = [other, server.link("/t")];
    let metainfo = metainfo_with(&torrent, &[tracker.link("/announce")], &links);
    request = with_metainfo(request, metainfo);
    let handle = session.add(request).unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    let web = handle.web_seeds().await.unwrap();
    let reason = Fault::NotAllowed;
    assert_eq!(web[0].state, WebSeedState::Dropped { reason });
    assert_eq!(web[1].downloaded, torrent.data.len() as u64);
    tokio::time::timeout(crate::support::LIMIT, session.stop())
        .await
        .unwrap();
}

fn with_metainfo(
    mut request: TorrentRequest,
    metainfo: allmedia_torrent::Metainfo,
) -> TorrentRequest {
    use allmedia_torrent::session::TorrentSource;
    if let TorrentSource::Known {
        metainfo: known, ..
    } = &mut request.source
    {
        *known = metainfo;
    }
    request
}

#[tokio::test]
async fn a_login_goes_to_its_own_server_only_and_is_not_shown() {
    let torrent = Torrent::single("t", 64 * KIB, 320 * KIB);
    let other = WebServer::good(&torrent).await;
    let away = other.link("/t?signed=1");
    let server = WebServer::of(&torrent, move |_, ask: &Ask| match ask.query.as_str() {
        "key=7" => Does::Redirect("/here/t".to_owned()),
        _ => Does::Redirect(away.clone()),
    })
    .await;
    let folder = Folder::new();
    let session = Session::start(web_config()).await.unwrap();
    let link = format!("http://me:secret@{}/t?key=7", server.address);
    let handle = session
        .add(web_request(&torrent, &folder, &[link]))
        .unwrap();
    downloaded(&handle).await;
    assert_same(&torrent, &folder);
    let web = handle.web_seeds().await.unwrap().remove(0);
    assert_eq!(web.name, server.link("/t"));
    let logins = |server: &WebServer| -> Vec<bool> {
        let asks = server.asks();
        asks.iter().map(|ask| ask.login.is_some()).collect()
    };
    assert_eq!(logins(&server), [true, true]);
    assert_eq!(logins(&other), [false]);
    server.stop();
    other.stop();
    stop([session]).await;
}

#[tokio::test]
async fn one_that_only_leads_on_is_dropped() {
    let torrent = torrent();
    let server = WebServer::of(&torrent, |number, _| Does::Redirect(format!("/{number}"))).await;
    let started = start(&torrent, &server, web_config()).await;
    let web = until_web(&started.1, 0, "dropped", is_dropped).await;
    let reason = Fault::BadRedirect;
    assert_eq!(web.state, WebSeedState::Dropped { reason });
    assert_eq!(server.asks().len(), 6);
    finish(&torrent, server, started).await;
}

#[tokio::test]
async fn they_can_be_switched_off() {
    let torrent = Torrent::single("t", 64 * KIB, 320 * KIB);
    let server = WebServer::good(&torrent).await;
    let mut config = config();
    config.web_seeds = None;
    let started = start(&torrent, &server, config).await;
    assert_eq!(started.1.web_seeds().await.unwrap(), []);
    let connections = server.connections();
    finish(&torrent, server, started).await;
    assert_eq!(connections, 0);
}
