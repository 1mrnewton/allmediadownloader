//! Torrents that don't exist.

use crate::torrents::{DiskSpace, Message, Torrent, TorrentFile};

const KB: u64 = 1024;
const MB: u64 = 1024 * KB;
const GB: u64 = 1024 * MB;

/// A state of the sheet to look at.
pub(crate) struct Sample {
    pub(crate) name: &'static str,
    pub(crate) torrent: fn() -> Torrent,
    /// Free on the disk to save to.
    pub(crate) free: u64,
    pub(crate) message: Option<Message>,
    /// Pressed when the sheet is open.
    pub(crate) keys: &'static str,
}

const PLAIN: Sample = Sample {
    name: "",
    torrent: drawing,
    free: 512 * GB,
    message: None,
    keys: "",
};

pub(crate) const SAMPLES: &[Sample] = &[
    // As section 5.20 of the design system draws it.
    Sample {
        name: "drawing",
        ..PLAIN
    },
    Sample {
        name: "one-file",
        torrent: one_file,
        ..PLAIN
    },
    Sample {
        name: "deep",
        torrent: deep,
        ..PLAIN
    },
    // The folders start closed. The keys open the torrent's and the first box.
    Sample {
        name: "many",
        torrent: many,
        keys: "down right down right",
        ..PLAIN
    },
    Sample {
        name: "some",
        torrent: season,
        keys: "down down down space down down down down space",
        ..PLAIN
    },
    Sample {
        name: "nothing",
        torrent: season,
        keys: "space",
        ..PLAIN
    },
    Sample {
        name: "no-space",
        torrent: season,
        free: 3 * GB,
        ..PLAIN
    },
    Sample {
        name: "listed",
        message: Some(Message::AlreadyListed),
        ..PLAIN
    },
    Sample {
        name: "no-trackers",
        torrent: no_trackers,
        ..PLAIN
    },
    Sample {
        name: "hostile",
        torrent: hostile,
        ..PLAIN
    },
];

/// The disk the example saves to.
pub(crate) fn disk(free: u64) -> DiskSpace {
    DiskSpace {
        disk: "Macintosh HD".into(),
        free,
    }
}

fn torrent(name: &str, trackers: usize, files: &[(&str, u64)]) -> Torrent {
    let files = files.iter().map(|(path, size)| file(path, *size));
    Torrent {
        name: name.to_owned(),
        trackers,
        files: files.collect(),
    }
}

fn file(path: &str, size: u64) -> TorrentFile {
    TorrentFile {
        path: path.split('/').map(str::to_owned).collect(),
        size,
    }
}

fn drawing() -> Torrent {
    let files = [
        ("ubuntu-26.04-desktop-amd64.iso", 6_249_177_088),
        ("SHA256SUMS", 212),
        ("SHA256SUMS.gpg", 833),
    ];
    torrent("ubuntu-26.04-desktop-amd64", 2, &files)
}

fn one_file() -> Torrent {
    let name = "debian-13.2.0-arm64-netinst.iso";
    torrent(name, 1, &[(name, 702 * MB)])
}

fn no_trackers() -> Torrent {
    let files = [
        ("Harmattan morning.flac", 31 * MB),
        ("Rain on the zinc roof.flac", 28 * MB),
        ("cover.jpg", 840 * KB),
    ];
    torrent("Field recordings, Tamale 2026", 0, &files)
}

fn season() -> Torrent {
    let files = [
        ("Season 1/Making of/On the lake.mkv", 410 * MB),
        ("Season 1/Making of/The boats.mkv", 388 * MB),
        ("Season 1/01 The harbour.mkv", 1210 * MB),
        ("Season 1/02 A letter from Keta.mkv", 1184 * MB),
        ("Season 1/03 High water.mkv", 1302 * MB),
        ("Subtitles/01 The harbour.en.srt", 41 * KB),
        ("Subtitles/02 A letter from Keta.en.srt", 38 * KB),
        ("Subtitles/03 High water.en.srt", 44 * KB),
        ("Read me.txt", 2 * KB),
        ("empty.nfo", 0),
    ];
    torrent("The Volta Line", 3, &files)
}

/// Folders in folders, further down than the indent goes.
fn deep() -> Torrent {
    let levels = [
        "archive",
        "2026",
        "december",
        "sound",
        "masters",
        "side a",
        "takes",
        "third",
        "mix",
        "stereo",
        "final",
        "really final",
        "for print",
        "checked",
    ];
    let mut files: Vec<TorrentFile> = (1..=levels.len())
        .map(|level| {
            let path = format!("{}/notes {level}.txt", levels[..level].join("/"));
            file(&path, level as u64 * KB)
        })
        .collect();
    files.push(file("archive/2026/index.pdf", 3 * MB));
    files.push(file("cover.png", 2 * MB));
    Torrent {
        name: "Deep archive".into(),
        trackers: 12,
        files,
    }
}

fn many() -> Torrent {
    let files = (0..20_000).map(|ix| {
        let path = format!("Box {:03}/Photo {ix:05}.jpg", ix / 100 + 1);
        file(&path, 2 * MB + ix * 97)
    });
    Torrent {
        name: "Photo archive of the coast, 1957 to 2026".into(),
        trackers: 4,
        files: files.collect(),
    }
}

/// What a stranger can put in a torrent.
fn hostile() -> Torrent {
    let long = "A very long name that says the same thing again ".repeat(8);
    let accents = format!("Z{}algo.txt", "\u{0301}\u{0327}\u{0334}".repeat(20));
    let paths = [
        // Ends in "exe.jpg" to the eye when the direction is turned around.
        vec!["Holiday \u{202e}gpj.exe".to_owned()],
        vec![format!("{long}part 1 of 2.mkv")],
        vec![format!("{}.mp3", "unbroken".repeat(40))],
        vec!["..".into(), "..".into(), "etc".into(), "passwd".into()],
        vec!["/".into(), "C:\\Windows".into(), "system.dll".into()],
        vec!["line one\nline two\ttabbed\u{0007}\u{0000}.txt".into()],
        vec!["   ".into(), "\u{200b}\u{feff}".into()],
        vec![accents],
        vec!["ملف طويل باللغة العربية 2026.pdf".into()],
        vec!["日本語のとても長いファイル名です".repeat(4) + ".zip"],
        vec!["👩‍👩‍👧‍👦 family.png".into()],
        Vec::new(),
    ];
    let files = paths.into_iter().enumerate().map(|(ix, path)| TorrentFile {
        path,
        // One of them says that it is larger than any disk.
        size: if ix == 2 { u64::MAX / 4 } else { 7 * MB },
    });
    Torrent {
        name: format!("\u{202e}{long}\n{long}"),
        trackers: 1_000_000,
        files: files.collect(),
    }
}
