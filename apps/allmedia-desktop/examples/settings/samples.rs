//! Made-up settings, and what else the window can have to show.

use std::{env, fs, path::PathBuf};

use allmedia_core::{
    CookiesFrom, Settings, TakenPort,
    settings::{Category, Change, Days, Limit, SEED_MINUTES, SPEED, Slot, Time, TimeLimit},
};

use crate::browsers::{self, Browsers, Folders, Host, Machine, Setup};
use crate::settings::{Facts, Ffmpeg, Row, WAITING, ffmpeg::FfmpegState, view::Update};

/// What the window is opened with.
pub(crate) struct Sample {
    pub(crate) values: Settings,
    pub(crate) facts: Facts,
    pub(crate) hidden: Vec<Row>,
    /// There are cookies of these.
    pub(crate) sites: &'static [&'static str],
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
                taken_port: None,
            },
            hidden: Vec::new(),
            sites: &[],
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

/// One cookie of a site, as the browser's extension sends it. It has expired
/// if the name of the site begins with that.
pub(crate) fn made_up(site: &str) -> CookiesFrom {
    let until = if site.starts_with("expired") {
        1000_u64
    } else {
        4_102_444_800
    };
    let json = format!(
        r#"[{{"name":"made","value":"up","domain":"{site}","hostOnly":true,"path":"/",
             "secure":true,"httpOnly":true,"session":false,"expirationDate":{until}}}]"#
    );
    CookiesFrom::Extension(json.into_bytes())
}

/// Three browsers in a folder that stands in for the computer: one that is
/// connected, one that was heard long ago, and one that is not set up.
pub(crate) fn some_browsers() -> Setup {
    let root = env::temp_dir().join("allmedia-settings-example");
    let places = if cfg!(target_os = "macos") {
        [
            "Applications/Google Chrome.app",
            "Applications/Microsoft Edge.app",
            "Applications/Firefox.app",
        ]
    } else if cfg!(windows) {
        [
            "Program Files/Google/Chrome/Application/chrome.exe",
            "Program Files/Microsoft/Edge/Application/msedge.exe",
            "Program Files/Mozilla Firefox/firefox.exe",
        ]
    } else {
        [
            "usr/bin/google-chrome",
            "usr/bin/microsoft-edge",
            "usr/bin/firefox",
        ]
    };
    for place in places {
        if let Err(e) = fs::create_dir_all(root.join(place)) {
            eprintln!("no {place}: {e}");
        }
    }
    if let Err(e) = fs::write(root.join("browsers"), "firefox 0.1.0 1700000000\n") {
        eprintln!("nothing was heard: {e}");
    }
    let heard = Browsers::of(&root);
    if let Some(chrome) = allmedia_ipc::Extension::new(allmedia_ipc::Browser::Chrome, "0.1.0") {
        heard.heard(chrome);
    }
    let folders = Folders::here();
    // The example is in a folder beside the programs.
    let programs = folders.programs().parent().unwrap_or(folders.programs());
    Setup {
        host: Host::beside(programs, Some(&root)),
        machine: Machine::under(root),
        ..browsers::Setup::here(heard)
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
            is_busy: false,
        };
    }),
    ("by hand", |sample| {
        sample.facts.update = Update::ByHand {
            version: "0.2.0".into(),
        };
    }),
    ("failed", |sample| {
        sample.facts.update = Update::Failed { ready: None };
    }),
    ("failed and ready", |sample| {
        sample.facts.update = Update::Failed {
            ready: Some("0.2.0".into()),
        };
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
            Change::TorrentPort(Some(51413)),
            Change::SeedTime(TimeLimit {
                on: true,
                minutes: *SEED_MINUTES.end(),
            }),
            Change::Scheduled(true),
            Change::Times(times()),
            Change::SaveTo(Some(folder.into())),
            Change::ThenRun(command.into()),
            Change::Categories(categories),
        ] {
            sample.set(change);
        }
        let mut taken = TakenPort::default();
        (taken.wanted, taken.used, taken.is_in_use) = (51413, 51987, true);
        sample.facts.taken_port = Some(taken);
        sample.sites = &[
            "archive.example",
            "expired.example",
            "recordings-of-the-municipal-orchestra-and-its-many-guests.example",
        ];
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
    // As the app has it: the rows that would do nothing yet are hidden.
    ("few", |sample| {
        sample.hidden = WAITING.iter().map(|(row, _)| *row).collect();
    }),
];
