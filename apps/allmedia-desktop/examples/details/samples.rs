//! Made-up downloads in every state the pane can show.

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    details::{
        Details, DiskRange, Download, File, LogLine, Peer, Several, State, Torrent, Tracker,
        TrackerStatus,
    },
    theme::SPEED_SAMPLES_GRAPH,
    ui::{Sample as Speed, Work},
};

const KB: u64 = 1024;
const MB: u64 = 1024 * KB;
const GB: u64 = 1024 * MB;

/// What the example opens with.
#[derive(Default)]
pub(crate) struct Sample {
    pub(crate) details: Details,
    /// It goes on: a sample a second, and what comes with it.
    pub(crate) live: bool,
    /// It completes a moment after the window has opened.
    pub(crate) completes: bool,
}

impl Sample {
    fn one(&mut self, download: Download) {
        self.details = Details::One(Box::new(download));
    }

    fn change(&mut self, change: impl FnOnce(&mut Download)) {
        if let Details::One(download) = &mut self.details {
            change(download);
        }
    }
}

type Change = fn(&mut Sample);

/// The states by the names they have on the command line.
pub(crate) const STATES: &[(&str, Change)] = &[
    // What is selected.
    ("nothing", |sample| sample.details = Details::Nothing),
    ("running", |sample| sample.one(running())),
    ("paused", |sample| sample.one(paused())),
    ("failed", |sample| sample.one(failed())),
    ("disk-full", |sample| sample.one(disk_full())),
    ("done", |sample| sample.one(done())),
    ("queued", |sample| sample.one(queued())),
    ("finding", |sample| sample.one(finding())),
    ("finishing", |sample| sample.one(finishing())),
    ("no-size", |sample| sample.one(no_size())),
    ("media", |sample| sample.one(media())),
    ("torrent", |sample| sample.one(torrent())),
    ("checking", |sample| sample.one(checking())),
    ("seeding", |sample| sample.one(seeding())),
    ("many", |sample| sample.one(many())),
    ("three", |sample| sample.details = Details::Several(three())),
    // Changes to what was named before.
    ("no-speed", |sample| {
        sample.change(|it| it.speeds = Default::default());
    }),
    ("idle", |sample| {
        sample.change(|it| it.speeds = speeds(SPEED_SAMPLES_GRAPH, |_| Speed::default()));
    }),
    ("short-speed", |sample| {
        sample.change(|it| it.speeds = speeds(70, downloading));
    }),
    ("no-peers", |sample| {
        sample.change(|it| {
            it.connections = 0;
            it.torrent = Some(Torrent {
                peers: Vec::new(),
                ..it.torrent.take().unwrap_or_default()
            });
        });
    }),
    ("no-trackers", |sample| {
        sample.change(|it| {
            it.torrent = Some(Torrent {
                trackers: Vec::new(),
                ..it.torrent.take().unwrap_or_default()
            });
        });
    }),
    ("private", |sample| {
        sample.change(|it| {
            it.torrent = it.torrent.take().map(|torrent| Torrent {
                dht: None,
                exchange: None,
                is_private: true,
                ..torrent
            });
        });
    }),
    ("one-file", |sample| {
        sample.change(|it| {
            for (ix, file) in Arc::make_mut(&mut it.files).iter_mut().enumerate() {
                file.ticked = ix == 0;
            }
        });
    }),
    ("no-log", |sample| sample.change(|it| it.log.clear())),
    ("long-log", |sample| sample.change(|it| it.log = long_log())),
    ("long-link", |sample| {
        sample.change(|it| it.link = long_link(it.torrent.is_some()).into());
    }),
    ("many-ranges", |sample| {
        sample.change(|it| it.ranges = many_ranges(it.total.unwrap_or(0)));
    }),
    ("live", |sample| sample.live = true),
    ("completes", |sample| sample.completes = true),
];

fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as i64)
}

/// A number between 0 and 1 that looks like chance and is always the same.
fn noise(n: u64) -> f64 {
    let mixed = (n + 1)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .rotate_left(31)
        .wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (mixed >> 40) as f64 / (1_u64 << 24) as f64
}

/// The speed of a download in its `second` second.
pub(crate) fn downloading(second: u64) -> Speed {
    let slow = (second as f64 / 23.).sin() * 0.25 + (second as f64 / 61.).cos() * 0.2;
    let down = 3.1 * (0.75 + slow) + noise(second) * 0.55;
    // It stood still for a while.
    let down = if (96..104).contains(&second) {
        0.05
    } else {
        down
    };
    Speed {
        down: (down.max(0.) * MB as f64) as u64,
        up: 0,
    }
}

fn sharing(second: u64) -> Speed {
    let up = 380. + (second as f64 / 17.).sin() * 160. + noise(second + 9000) * 120.;
    Speed {
        up: (up * KB as f64) as u64,
        ..downloading(second)
    }
}

fn speeds(count: usize, of: fn(u64) -> Speed) -> crate::details::Speeds {
    let mut speeds = crate::details::Speeds::default();
    let (now, count) = (now(), count as u64);
    for second in 0..count {
        speeds.push(of(second), now - (count - 1 - second) as i64 * 1000);
    }
    speeds
}

fn line(ago: i64, text: &str) -> LogLine {
    LogLine {
        at: Some(now() - ago * 1000),
        text: text.to_owned().into(),
        is_error: false,
    }
}

fn error(ago: i64, text: &str) -> LogLine {
    LogLine {
        is_error: true,
        ..line(ago, text)
    }
}

/// A file from a server that takes many connections, one of which has just
/// failed.
fn running() -> Download {
    let total = 5 * GB + 840 * MB;
    let part = total / 8;
    // How much of its part each connection has.
    let shares = [0.93, 0.61, 0.72, 0.34, 0.8, 0.27, 0.55, 0.42];
    let ranges = shares.iter().zip(0..).map(|(share, ix)| {
        let start = part * ix;
        let retrying = ix == 5;
        DiskRange {
            start,
            end: start + (part as f64 * share) as u64,
            until: start + part,
            work: if retrying {
                Work::Retrying
            } else {
                Work::Writing
            },
            connection: Some(ix as usize + 1),
            speed: if retrying { 0 } else { (310 + 23 * ix) * KB },
        }
    });
    let ranges: Vec<_> = ranges.collect();
    let done = ranges.iter().map(|range| range.end - range.start).sum();
    let mut speeds = speeds(SPEED_SAMPLES_GRAPH, downloading);
    speeds.limit = Some(4 * MB);
    Download {
        id: 1,
        name: "ubuntu-26.04-desktop-amd64.iso".into(),
        state: State::Downloading,
        connections: 8,
        done,
        total: Some(total),
        host: Some("releases.ubuntu.com".into()),
        folder: Some(home("Downloads/Disk images")),
        added: Some(now() - 21 * 60_000),
        average_speed: Some(2 * MB + 880 * KB),
        format: Some("ISO".into()),
        time_left: Some(14 * 60 + 52),
        link: "https://releases.ubuntu.com/26.04/ubuntu-26.04-desktop-amd64.iso".into(),
        ranges,
        speeds,
        log: vec![
            line(1262, "Added."),
            line(
                1261,
                "The server allows ranges. The file is split into 8 parts.",
            ),
            line(1260, "Downloading with 8 connections."),
            error(
                204,
                "Connection 6: the server closed the connection before the end of its part (503 Service Unavailable). Trying again in 2 seconds, from the last byte that is on disk.",
            ),
            line(202, "Connection 6: downloading again."),
            error(
                4,
                "Connection 6: no answer for 20 seconds. Trying again in 4 seconds.",
            ),
        ],
        ..Download::default()
    }
}

fn home(folder: &str) -> std::path::PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_else(|| "/".into());
    std::path::Path::new(&home).join(folder)
}

fn at_rest(download: &mut Download) {
    download.connections = 0;
    download.time_left = None;
    for range in &mut download.ranges {
        range.work = Work::Resting;
        range.connection = None;
        range.speed = 0;
    }
}

fn paused() -> Download {
    let mut download = Download {
        id: 2,
        name: "Conference keynote, main stage, second day.mp4".into(),
        state: State::Paused,
        format: Some("1080p MP4".into()),
        host: Some("media.example.org".into()),
        link: "https://media.example.org/2026/talks/keynote-main-stage-day-2.mp4".into(),
        ..running()
    };
    at_rest(&mut download);
    download.log.push(line(2, "Paused."));
    download
}

fn failed() -> Download {
    let message = "The server says this file has changed since the download began, so what is on disk doesn’t fit the rest of it any more. Download it again from the start, or ask whoever runs releases.ubuntu.com for a link that stays the same.";
    let mut download = Download {
        id: 3,
        state: State::Failed,
        message: Some(message.into()),
        ..running()
    };
    at_rest(&mut download);
    download
        .log
        .push(error(1, "The file has changed on the server (412)."));
    download
}

fn disk_full() -> Download {
    let message = "Macintosh HD is full. Free up 2.31 GB, then press Retry.";
    let mut download = Download {
        id: 4,
        state: State::DiskFull,
        message: Some(message.into()),
        ..running()
    };
    at_rest(&mut download);
    download
}

fn done() -> Download {
    let mut download = Download {
        id: 5,
        state: State::Done,
        added: Some(now() - 26 * 3_600_000),
        ranges: Vec::new(),
        ..running()
    };
    at_rest(&mut download);
    download.done = download.total.unwrap_or(0);
    download.log.push(line(1, "Done."));
    download
}

/// It has not begun yet.
fn queued() -> Download {
    Download {
        id: 6,
        name: "field-recordings-2026.zip".into(),
        state: State::Queued,
        host: Some("archive.example.net".into()),
        folder: Some(home("Downloads")),
        added: Some(now() - 40_000),
        link: "https://archive.example.net/field-recordings-2026.zip".into(),
        log: vec![line(40, "Added.")],
        ..Download::default()
    }
}

fn finding() -> Download {
    Download {
        id: 7,
        name: "media.example.org".into(),
        state: State::FindingMedia,
        host: Some("media.example.org".into()),
        ..queued()
    }
}

fn finishing() -> Download {
    let mut download = paused();
    download.id = 8;
    download.state = State::Finishing;
    download.ranges = Vec::new();
    download.done = download.total.unwrap_or(0);
    download
}

fn no_size() -> Download {
    Download {
        id: 9,
        name: "export".into(),
        connections: 1,
        done: 384 * MB,
        total: None,
        time_left: None,
        format: None,
        ranges: Vec::new(),
        ..running()
    }
}

fn file(name: &str, size: u64, part: f64, ticked: bool) -> File {
    File {
        name: name.to_owned().into(),
        size,
        done: (size as f64 * part) as u64,
        ticked,
    }
}

/// A playlist in one download.
fn media() -> Download {
    let files = [
        file("01 Opening.m4a", 8 * MB, 1., true),
        file("02 The river in winter.m4a", 11 * MB, 1., true),
        file("03 Two letters.m4a", 9 * MB, 0.44, true),
        file("04 Interlude.m4a", 3 * MB, 0., true),
        file(
            "05 A long way round, live at the harbour.m4a",
            24 * MB,
            0.,
            false,
        ),
    ];
    let files = Arc::new(files.to_vec());
    Download {
        id: 10,
        name: "Songs from the harbour".into(),
        connections: 2,
        done: files.iter().map(|file| file.done).sum(),
        total: Some(files.iter().map(|file| file.size).sum()),
        host: Some("music.example.org".into()),
        format: Some("audio M4A".into()),
        link: "https://music.example.org/playlist/songs-from-the-harbour".into(),
        ranges: Vec::new(),
        files,
        ..running()
    }
}

fn torrent() -> Download {
    let total = 2 * GB + 310 * MB;
    let piece = 4 * MB;
    // Whole runs of pieces, single ones, and nothing near the end.
    let ranges = (0..total / piece).filter(|&ix| {
        let at = ix as f64 / (total / piece) as f64;
        at < 0.31 || (0.38..0.52).contains(&at) || (at < 0.8 && noise(ix) < 0.35)
    });
    let ranges: Vec<_> = ranges
        .map(|ix| DiskRange {
            start: ix * piece,
            end: ((ix + 1) * piece).min(total),
            ..DiskRange::default()
        })
        .collect();
    let files = [
        file("Film/Sintel.2010.2160p.mkv", 2 * GB, 0.62, true),
        file("Film/Subtitles/English.srt", 48 * KB, 1., true),
        file("Film/Subtitles/Français.srt", 51 * KB, 1., true),
        file("Extras/Making of.mkv", 240 * MB, 0.18, true),
        file("Extras/Storyboards.pdf", 38 * MB, 0., false),
        file(
            "Extras/Production stills, uncompressed, all of the scenes in their order.zip",
            31 * MB,
            0.,
            false,
        ),
        file("readme.txt", 900, 1., true),
        file("empty.nfo", 0, 0., true),
    ];
    let tracker = |address: &str, status, peers, next_check| Tracker {
        address: address.to_owned().into(),
        status,
        message: matches!(status, Some(TrackerStatus::Refused))
            .then(|| "unregistered torrent".into()),
        peers,
        next_check,
    };
    Download {
        id: 11,
        name: "Sintel (2010) 4K".into(),
        connections: 12,
        done: ranges.iter().map(|range| range.end - range.start).sum(),
        total: Some(total),
        host: None,
        format: None,
        link: "magnet:?xt=urn:btih:c9e15763f722f23e98a29decdfae341b98d53056&dn=Sintel".into(),
        ranges,
        speeds: speeds(SPEED_SAMPLES_GRAPH, sharing),
        files: Arc::new(files.to_vec()),
        torrent: Some(Torrent {
            peers: peers(12),
            trackers: vec![
                tracker(
                    "udp://tracker.example.org:6969/announce",
                    Some(TrackerStatus::Working),
                    Some(41),
                    Some(12 * 60 + 9),
                ),
                tracker(
                    "https://tracker.example.net/announce",
                    Some(TrackerStatus::NotAnswering),
                    None,
                    Some(48),
                ),
                tracker(
                    "udp://open.tracker.example.com:1337/announce",
                    Some(TrackerStatus::Refused),
                    None,
                    Some(3600 + 120),
                ),
                tracker("wss://tracker.example.io", None, None, None),
            ],
            dht: Some(tracker(
                "DHT",
                Some(TrackerStatus::Working),
                Some(1204),
                Some(4 * 60),
            )),
            exchange: Some(3),
            ..Torrent::default()
        }),
        ..running()
    }
}

fn peers(count: u64) -> Vec<Peer> {
    let clients = [
        "qBittorrent 5.1",
        "Transmission 4.0.6",
        "libtorrent 2.0",
        "",
    ];
    let peers = (0..count).map(|ix| {
        let port = 6881 + (noise(ix) * 50_000.) as u64;
        let last = 7 + (noise(ix + 50) * 240.) as u64;
        // Addresses that are for examples only.
        let address = match ix % 5 {
            3 => format!("[2001:db8:85a3::8a2e:370:{last:x}]:{port}"),
            4 => format!("198.51.100.{last}:{port}"),
            _ => format!("203.0.113.{last}:{port}"),
        };
        let client = clients[ix as usize % clients.len()];
        Peer {
            address: address.into(),
            client: (!client.is_empty()).then(|| client.into()),
            progress: if ix % 4 == 0 {
                1.
            } else {
                noise(ix + 99) as f32
            },
            down: (noise(ix + 7) * 900.) as u64 * KB,
            up: if ix % 3 == 0 { 0 } else { 40 * KB + ix * 900 },
        }
    });
    peers.collect()
}

fn checking() -> Download {
    let mut download = torrent();
    download.id = 12;
    download.state = State::Checking;
    at_rest(&mut download);
    download
}

fn seeding() -> Download {
    let mut download = torrent();
    download.id = 13;
    download.state = State::Seeding;
    at_rest(&mut download);
    download.connections = 5;
    download.done = download.total.unwrap_or(0);
    for file in Arc::make_mut(&mut download.files) {
        (file.done, file.ticked) = (file.size, true);
    }
    download
}

/// A torrent with more of everything than a pane can draw at once.
fn many() -> Download {
    let mut download = torrent();
    download.id = 14;
    let files = (1..=20_000)
        .map(|ix| {
            let part = noise(ix * 3);
            file(
                &format!("scans/page {ix:05}.tiff"),
                2 * MB + ix * KB,
                part,
                ix % 7 != 0,
            )
        })
        .collect();
    download.files = Arc::new(files);
    if let Some(torrent) = &mut download.torrent {
        torrent.peers = peers(400);
    }
    download
}

fn three() -> Several {
    Several {
        count: 3,
        live: true,
        connections: 21,
        done: 3 * GB + 412 * MB,
        total: Some(9 * GB + 80 * MB),
        speed: 7 * MB + 200 * KB,
        time_left: Some(13 * 60 + 40),
    }
}

/// As much as a bad week leaves behind.
fn long_log() -> Vec<LogLine> {
    (0..1000)
        .map(|ix| {
            let ago = (1000 - ix) * 21;
            if ix % 9 == 4 {
                error(
                    ago,
                    "Connection 3: no answer for 20 seconds. Trying again in 4 seconds.",
                )
            } else {
                line(
                    ago,
                    "Connection 3: downloading again, from the last byte that is on disk.",
                )
            }
        })
        .collect()
}

/// A magnet link that names every tracker there is, or the link of a file
/// that is signed.
fn long_link(is_torrent: bool) -> String {
    if is_torrent {
        let hash = "c9e15763f722f23e98a29decdfae341b98d53056";
        let trackers =
            (1..=25).map(|ix| format!("&tr=udp%3A%2F%2Ftracker{ix}.example.org%3A1337%2Fannounce"));
        format!("magnet:?xt=urn:btih:{hash}{}", trackers.collect::<String>())
    } else {
        let signature = (0..270).map(|ix| format!("{:04x}", (noise(ix) * 65_536.) as u16));
        format!(
            "https://files.example.org/image.iso?Signature={}",
            signature.collect::<String>()
        )
    }
}

/// Far more ranges than the bar has pixels.
fn many_ranges(total: u64) -> Vec<DiskRange> {
    const COUNT: u64 = 5000;
    let part = total / COUNT;
    let range = |ix| DiskRange {
        start: part * ix,
        end: part * ix + (part as f64 * noise(ix)) as u64,
        until: part * (ix + 1),
        ..DiskRange::default()
    };
    (0..COUNT).map(range).collect()
}

/// One more second of a download.
pub(crate) fn go_on(details: &mut Details, second: u64) {
    let Details::One(download) = details else {
        return;
    };
    let has_upload = download.torrent.is_some();
    let speed = if has_upload { sharing } else { downloading }(second);
    download.speeds.push(speed, now());
    if download.state != State::Downloading {
        return;
    }
    let writing = |range: &&mut DiskRange| range.work == Work::Writing && range.end < range.until;
    let count = download.ranges.iter_mut().filter(writing).count() as u64;
    for range in download.ranges.iter_mut().filter(writing) {
        range.speed = speed.down / count;
        range.end = (range.end + range.speed).min(range.until);
    }
    if let Some(total) = download.total {
        download.done = (download.done + speed.down).min(total);
        let left = total - download.done;
        download.time_left = Some(left / speed.down.max(1));
    }
    if let Some(Torrent { peers, .. }) = &mut download.torrent {
        for (peer, ix) in peers.iter_mut().zip(0..) {
            peer.down = (noise(second * 31 + ix) * 900.) as u64 * KB;
        }
    }
}

/// The last byte is there.
pub(crate) fn complete(details: &mut Details) {
    if let Details::One(download) = details {
        at_rest(download);
        download.state = State::Done;
        download.done = download.total.unwrap_or(download.done);
        download.log.push(line(0, "Done."));
    }
}
