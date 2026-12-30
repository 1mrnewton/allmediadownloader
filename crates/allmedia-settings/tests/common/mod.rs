//! Made-up values for the tests, from a small generator with a fixed seed: the
//! same on every run, so that a failure can be repeated.

// Each test file uses a part of this.
#![allow(dead_code)]

use std::path::PathBuf;

use allmedia_settings::{
    AskQuality, CONNECTIONS, Category, Change, DOWNLOADS_AT_ONCE, Days, Density, Field, FileKind,
    LINES, Limit, OnClose, PORTS, Quality, RATIO, RatioLimit, SEED_MINUTES, SPEED, Slot,
    ThemeChoice, Time, TimeLimit, UPLOAD_SLOTS, WhenAllDone, WhenDone, moved, read_command,
    read_name, read_sites, read_types, standard,
};

/// A xorshift generator.
pub(crate) struct Random(pub(crate) u64);

impl Random {
    pub(crate) fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }

    pub(crate) fn coin(&mut self) -> bool {
        self.below(2) == 0
    }

    pub(crate) fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())].clone()
    }

    pub(crate) fn within(&mut self, numbers: std::ops::RangeInclusive<u32>) -> u32 {
        // The ends are where faults are.
        let (least, most) = numbers.into_inner();
        match self.below(6) {
            0 => least,
            1 => most,
            _ => least + self.below((most - least) as usize) as u32,
        }
    }
}

/// A time of day. Half of them are whole hours, so that slots often begin
/// where another one ends.
pub(crate) fn time(random: &mut Random) -> Time {
    let minute = if random.coin() { 0 } else { random.below(60) };
    Time::new(random.below(24) as u16, minute as u16).unwrap()
}

/// A slot on at least one day.
pub(crate) fn slot(random: &mut Random) -> Slot {
    let start = time(random);
    // Every day, often enough for schedules that never change.
    let days = if random.below(4) == 0 {
        127
    } else {
        1 + random.below(127)
    };
    Slot {
        days: Days::of((0..7).filter(|day| days & 1 << day != 0)),
        start,
        // Now and then a whole day.
        stop: if random.below(8) == 0 {
            start
        } else {
            time(random)
        },
        limit: random.pick(&[None, None, Some(512), Some(1), Some(999_999)]),
    }
}

/// A schedule of up to `most` slots. Few of them make a week with gaps.
pub(crate) fn schedule(random: &mut Random, most: usize) -> Vec<Slot> {
    let count = random.below(most + 1);
    (0..count).map(|_| slot(random)).collect()
}

/// What JSON has to escape, what it does not, and what is longer than a byte.
const PIECES: &[&str] = &[
    "a",
    "B",
    "7",
    " ",
    "-",
    ".",
    "/",
    "\\",
    "\"",
    "'",
    "\n",
    "\t",
    "\u{1}",
    "\u{7f}",
    "{",
    "}",
    "[",
    "]",
    ":",
    ",",
    "null",
    "\\u0000",
    "é",
    "ß",
    "😀",
    "\u{2028}",
    "\u{feff}",
    "العربية",
    "$",
];

/// A text of up to `most` pieces.
pub(crate) fn text(random: &mut Random, most: usize) -> String {
    let count = random.below(most + 1);
    (0..count).map(|_| random.pick(PIECES)).collect()
}

/// Odd text that is a command, or none.
fn command(random: &mut Random) -> String {
    loop {
        let text = text(random, 20);
        if read_command(&text).is_ok() {
            return text;
        }
    }
}

/// A whole path on this system.
pub(crate) fn whole(rest: &str) -> PathBuf {
    PathBuf::from(if cfg!(windows) { "C:\\" } else { "/" }).join(rest)
}

fn path(random: &mut Random) -> PathBuf {
    // Joined to it, a text with a slash at its beginning would stand alone.
    whole(&format!("x{}", text(random, 12)))
}

/// Up to three words that this reader takes, as it returns them.
fn words(random: &mut Random, read: fn(&str) -> Result<Vec<String>, String>) -> Vec<String> {
    const WORDS: &[&str] = &[
        "mp4",
        "*.MKV",
        ".tar.gz",
        "a_b",
        "Ünï",
        "youtube.com",
        "https://www.Example.org/a?b#c",
        "www.www.a.example",
        "10.0.0.1",
        "bücher.example",
        "/",
    ];
    let typed: Vec<_> = (0..random.below(4)).map(|_| random.pick(WORDS)).collect();
    read(&typed.join(" ")).unwrap_or_default()
}

fn categories(random: &mut Random) -> Vec<Category> {
    let mut list = if random.coin() {
        standard()
    } else {
        Vec::new()
    };
    for _ in 0..random.below(6) {
        let taken: Vec<_> = list.iter().map(|c| c.name.clone()).collect();
        let taken = taken.iter().map(String::as_str);
        let Ok(name) = read_name(&text(random, 8), taken) else {
            continue;
        };
        list.push(Category {
            name,
            kind: random.pick(&[FileKind::Other, FileKind::App, FileKind::Archive]),
            types: words(random, read_types),
            sites: words(random, read_sites),
            folder: match random.below(3) {
                0 => None,
                1 => Some(path(random)),
                _ => Some("Inside/of it".into()),
            },
        });
    }
    let (from, to) = (random.below(8), random.below(8));
    moved(&list, from, to)
}

/// A new value for this setting, one that it can have.
pub(crate) fn change(field: Field, random: &mut Random) -> Change {
    let flag = random.coin();
    let limit = Limit {
        on: flag,
        kbs: random.within(SPEED),
    };
    match field {
        Field::Theme => Change::Theme(random.pick(&[
            ThemeChoice::System,
            ThemeChoice::Light,
            ThemeChoice::Dark,
        ])),
        Field::Density => Change::Density(random.pick(&[Density::Comfortable, Density::Compact])),
        Field::ReduceMotion => Change::ReduceMotion(flag),
        Field::OnClose => Change::OnClose(random.pick(&[OnClose::KeepRunning, OnClose::Quit])),
        Field::Notify => Change::Notify(flag),
        Field::WatchClipboard => Change::WatchClipboard(flag),
        Field::SaveTo => Change::SaveTo(flag.then(|| path(random))),
        Field::DownloadsAtOnce => Change::DownloadsAtOnce(random.within(DOWNLOADS_AT_ONCE)),
        Field::Connections => Change::Connections(random.within(CONNECTIONS)),
        Field::WhenDone => {
            Change::WhenDone(random.pick(&[WhenDone::Nothing, WhenDone::Show, WhenDone::Open]))
        }
        Field::WhenAllDone => Change::WhenAllDone(random.pick(&[
            WhenAllDone::Nothing,
            WhenAllDone::Sleep,
            WhenAllDone::ShutDown,
        ])),
        Field::ThenRun => Change::ThenRun(command(random)),
        Field::LimitDownload => Change::LimitDownload(limit),
        Field::LimitUpload => Change::LimitUpload(limit),
        Field::AskQuality => Change::AskQuality(random.pick(&[
            AskQuality::Always,
            AskQuality::Playlists,
            AskQuality::Never,
        ])),
        Field::DefaultQuality => Change::DefaultQuality(match random.below(5) {
            0 => Quality::Best,
            1 => Quality::UpTo(random.within(LINES)),
            2 => Quality::Compatible,
            3 => Quality::Audio,
            _ => Quality::Selector(format!("b{}", text(random, 10))),
        }),
        Field::Subtitles => {
            Change::Subtitles(random.pick(&[None, Some("en".into()), Some("pt-BR".into())]))
        }
        Field::Ffmpeg => Change::Ffmpeg(flag.then(|| path(random))),
        Field::Scheduled => Change::Scheduled(flag),
        Field::Times => Change::Times(schedule(random, 5)),
        Field::Categories => Change::Categories(categories(random)),
        Field::TorrentPort => Change::TorrentPort(flag.then(|| {
            let (least, most) = PORTS.into_inner();
            u16::try_from(random.within(u32::from(least)..=u32::from(most))).unwrap_or(most)
        })),
        Field::SeedRatio => Change::SeedRatio(RatioLimit {
            on: flag,
            tenths: random.within(RATIO),
        }),
        Field::SeedTime => Change::SeedTime(TimeLimit {
            on: flag,
            minutes: random.within(SEED_MINUTES),
        }),
        Field::UploadSlots => Change::UploadSlots(random.within(UPLOAD_SLOTS)),
        Field::FindPeers => Change::FindPeers(flag),
        Field::CheckUpdates => Change::CheckUpdates(flag),
    }
}
