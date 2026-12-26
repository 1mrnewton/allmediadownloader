//! Made-up settings, and what else the window can have to show.

use std::path::PathBuf;

use allmedia_core::{
    Settings,
    settings::{Category, Change, Days, Limit, SPEED, Slot, Time},
};

use crate::settings::{Facts, Ffmpeg, Row, ffmpeg::FfmpegState, view::Update};

/// What the window is opened with.
pub(crate) struct Sample {
    pub(crate) values: Settings,
    pub(crate) facts: Facts,
    pub(crate) hidden: Vec<Row>,
}

impl Sample {
    /// As the app would open it for the first time.
    pub(crate) fn new() -> Self {
        Self {
            values: Settings::default(),
            facts: Facts {
                version: env!("CARGO_PKG_VERSION").into(),
                update: Update::NotChecked,
                ffmpeg: found("/opt/homebrew/bin/ffmpeg"),
            },
            hidden: Vec::new(),
        }
    }

    pub(crate) fn set(&mut self, change: Change) {
        if let Err(e) = self.values.apply(change) {
            eprintln!("{e}");
        }
    }
}

pub(crate) fn found(path: &str) -> Ffmpeg {
    Ffmpeg {
        state: FfmpegState::Found {
            version: "7.1".into(),
            path: path.into(),
        },
        problem: None,
    }
}

/// The file that was chosen is another program.
pub(crate) fn not_ffmpeg() -> Ffmpeg {
    Ffmpeg {
        state: FfmpegState::NotFound,
        problem: Some("The chosen file is not ffmpeg.".into()),
    }
}

fn times() -> Vec<Slot> {
    let slot = |days, start: &str, stop: &str, limit| {
        // They are written here and are times.
        let time = |text| Time::parse(text).unwrap_or(Time::MIDNIGHT);
        Slot {
            days,
            start: time(start),
            stop: time(stop),
            limit,
        }
    };
    vec![
        slot(Days::WEEKDAYS, "22:00", "07:00", None),
        slot(Days::WEEKENDS, "00:00", "23:59", Some(2048)),
        slot(Days::of([0, 2, 4]), "12:30", "13:15", Some(512)),
    ]
}

/// A word for the command line, and what it changes.
pub(crate) type State = (&'static str, fn(&mut Sample));

pub(crate) const STATES: &[State] = &[
    ("no-ffmpeg", |sample| {
        sample.facts.ffmpeg = Ffmpeg {
            state: FfmpegState::NotFound,
            problem: None,
        };
    }),
    ("other-file", |sample| {
        let path = PathBuf::from("/Applications/Utilities/Video Tools.app/Contents/MacOS/convert");
        sample.set(Change::Ffmpeg(Some(path)));
        sample.facts.ffmpeg = not_ffmpeg();
    }),
    ("by-system", |sample| {
        sample.facts.update = Update::BySystem;
    }),
    ("up-to-date", |sample| {
        sample.facts.update = Update::UpToDate {
            checked: "today 14:02".into(),
        };
    }),
    ("checking", |sample| {
        sample.facts.update = Update::Checking;
    }),
    ("available", |sample| {
        sample.facts.update = Update::Available {
            version: "0.2.0".into(),
        };
    }),
    ("downloading", |sample| {
        sample.facts.update = Update::Downloading {
            version: "0.2.0".into(),
            percent: 42,
        };
    }),
    ("ready", |sample| {
        sample.facts.update = Update::Ready {
            version: "0.2.0".into(),
        };
    }),
    ("failed", |sample| {
        sample.facts.update = Update::Failed;
    }),
    // Everything switched on, with the longest texts there are.
    ("full", |sample| {
        let limit = |kbs| Limit { on: true, kbs };
        let folder = "/Volumes/Media Archive/Conference recordings/2026/Keynotes";
        let command = "/usr/local/bin/tag-and-sort --quiet --library \"Media Archive\"";
        let lectures = Category {
            name: "Lectures and recorded talks".into(),
            types: ["mp4", "mkv"].map(str::to_owned).into(),
            sites: ["ocw.example.edu", "talks.example.org"]
                .map(str::to_owned)
                .into(),
            folder: Some("/Volumes/Media Archive/Lectures and recorded talks/2026".into()),
            ..Category::default()
        };
        let mut categories = sample.values.categories.clone();
        categories.insert(0, lectures);
        for change in [
            Change::LimitDownload(limit(*SPEED.end())),
            Change::LimitUpload(limit(256)),
            Change::Scheduled(true),
            Change::Times(times()),
            Change::SaveTo(Some(folder.into())),
            Change::ThenRun(command.into()),
            Change::Categories(categories),
        ] {
            sample.set(change);
        }
    }),
    ("times", |sample| {
        sample.set(Change::Scheduled(true));
        sample.set(Change::Times(times()));
    }),
    // Two rows that overlap and do not agree.
    ("clash", |sample| {
        let mut times = times();
        times[1].days = Days::EVERY;
        sample.set(Change::Scheduled(true));
        sample.set(Change::Times(times));
    }),
    // The schedule is on and says nothing, and all categories are gone.
    ("empty", |sample| {
        sample.set(Change::Scheduled(true));
        sample.set(Change::Categories(Vec::new()));
    }),
    // Only what the core can do already: most of the rows are hidden.
    ("few", |sample| {
        sample.hidden = vec![
            Row::Density,
            Row::ReduceMotion,
            Row::OnClose,
            Row::Notify,
            Row::WatchClipboard,
            Row::WhenDone,
            Row::WhenAllDone,
            Row::ThenRun,
            Row::LimitUpload,
            Row::Subtitles,
            Row::Ffmpeg,
            Row::Scheduled,
            Row::Times,
            Row::Categories,
        ];
    }),
];
