//! What a new install has, what a setting can't have, and changes one by one.

#![allow(clippy::unwrap_used)]

mod common;

use std::path::Path;

use allmedia_settings::{
    AskQuality, CONNECTIONS, Category, Change, DOWNLOADS_AT_ONCE, Days, Density, Field, FileKind,
    LINES, Limit, MAX_CATEGORIES, MAX_TIMES, OnClose, Quality, RATIO, RatioLimit, SEED_MINUTES,
    SPEED, Settings, Slot, ThemeChoice, Time, TimeLimit, UPLOAD_SLOTS, WhenAllDone, WhenDone,
    read_name, read_sites, read_types,
};
use common::{Random, change, whole};

fn slot() -> Slot {
    Slot {
        days: Days::EVERY,
        start: Time::MIDNIGHT,
        stop: Time::new(6, 0).unwrap(),
        limit: None,
    }
}

fn category(name: &str) -> Category {
    Category {
        name: name.to_owned(),
        ..Category::default()
    }
}

/// What is wrong with the change, as it is said.
fn refused(change: Change) -> String {
    let mut settings = Settings::default();
    let field = change.field();
    let invalid = settings.apply(change).unwrap_err();
    assert_eq!(invalid.field, field);
    assert_eq!(settings, Settings::default());
    invalid.to_string()
}

fn accepted(change: Change) -> bool {
    Settings::default().apply(change).is_ok()
}

#[test]
fn a_new_install_has_the_defaults_of_the_design() {
    let new = Settings::default();
    assert_eq!(new.theme, ThemeChoice::System);
    assert_eq!(new.density, Density::Comfortable);
    assert!(!new.reduce_motion);
    assert_eq!(new.on_close, OnClose::KeepRunning);
    assert!(new.notify);
    assert!(!new.watch_clipboard);
    assert_eq!(new.save_to, None);
    assert_eq!(new.downloads_at_once, 3);
    assert_eq!(new.connections, 8);
    assert_eq!(new.when_done, WhenDone::Nothing);
    assert_eq!(new.when_all_done, WhenAllDone::Nothing);
    assert_eq!(new.then_run, "");
    let off = |kbs| Limit { on: false, kbs };
    assert_eq!(new.limit_download, off(1024));
    assert_eq!(new.limit_upload, off(256));
    assert_eq!(new.ask_quality, AskQuality::Always);
    assert_eq!(new.default_quality, Quality::Best);
    assert_eq!(new.subtitles, None);
    assert_eq!(new.ffmpeg, None);
    assert!(!new.scheduled);
    assert_eq!(new.times, []);
    let names: Vec<_> = new.categories.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Video",
            "Audio",
            "Images",
            "Archives",
            "Documents",
            "Programs"
        ]
    );
    assert_eq!(new.torrent_port, None);
    assert_eq!(new.seed_ratio.ratio(), Some(1.0));
    let hour = TimeLimit {
        on: false,
        minutes: 60,
    };
    assert_eq!(new.seed_time, hour);
    assert_eq!(new.upload_slots, 4);
    assert!(new.find_peers);
    assert!(new.check_updates);
}

/// The other way round: every default is a value that can be set.
#[test]
fn the_defaults_can_be_set() {
    let new = Settings::default();
    for change in [
        Change::DownloadsAtOnce(new.downloads_at_once),
        Change::Connections(new.connections),
        Change::LimitDownload(new.limit_download),
        Change::LimitUpload(new.limit_upload),
        Change::ThenRun(new.then_run.clone()),
        Change::SeedRatio(new.seed_ratio),
        Change::SeedTime(new.seed_time),
        Change::UploadSlots(new.upload_slots),
        Change::Categories(new.categories.clone()),
    ] {
        assert!(accepted(change.clone()), "{change:?}");
    }
}

#[test]
fn a_change_changes_its_setting_and_can_be_taken_back() {
    let mut random = Random(0x5eed_0201);
    let mut settings = Settings::default();
    for _ in 0..200 {
        for field in Field::ALL {
            let before = settings.clone();
            let change = change(*field, &mut random);
            assert_eq!(change.field(), *field);
            let back = settings.apply(change.clone()).unwrap();
            assert_eq!(back.field(), *field);

            let mut undone = settings.clone();
            assert_eq!(undone.apply(back).unwrap(), change);
            assert_eq!(undone, before);
        }
    }
}

#[test]
fn two_writers_do_not_overwrite_each_other() {
    let mut settings = Settings::default();
    settings.apply(Change::Connections(4)).unwrap();
    settings.apply(Change::Theme(ThemeChoice::Dark)).unwrap();
    settings.apply(Change::DownloadsAtOnce(5)).unwrap();
    assert_eq!((settings.connections, settings.downloads_at_once), (4, 5));
    assert_eq!(settings.theme, ThemeChoice::Dark);
}

#[test]
fn numbers_have_limits() {
    type Set = fn(u32) -> Change;
    let on = |kbs| Limit { on: true, kbs };
    let download: Set = |kbs| Change::LimitDownload(Limit { on: false, kbs });
    let time: Set = |kbs| {
        let limit = Some(kbs);
        Change::Times(vec![Slot { limit, ..slot() }])
    };
    for (numbers, set) in [
        (DOWNLOADS_AT_ONCE, Change::DownloadsAtOnce as Set),
        (CONNECTIONS, Change::Connections),
        (SPEED, download),
        (SPEED, time),
        (RATIO, |tenths| {
            Change::SeedRatio(RatioLimit { on: true, tenths })
        }),
        (SEED_MINUTES, |minutes| {
            Change::SeedTime(TimeLimit { on: false, minutes })
        }),
        (UPLOAD_SLOTS, Change::UploadSlots),
        (LINES, |lines| Change::DefaultQuality(Quality::UpTo(lines))),
    ] {
        let (least, most) = numbers.into_inner();
        assert!(least > 0);
        for number in [least, most] {
            assert!(accepted(set(number)), "{number}");
        }
        for number in [0, least - 1, most + 1, u32::MAX] {
            assert!(!accepted(set(number)), "{number}");
        }
    }
    assert_eq!(
        refused(Change::Connections(33)),
        "`connections` can't be 33: it goes from 1 to 32"
    );
    assert_eq!(
        refused(Change::LimitUpload(on(0))),
        "`limit_upload` can't be 0: it goes from 1 to 999999"
    );
    assert_eq!(
        refused(Change::TorrentPort(Some(80))),
        "`torrent_port` can't be 80: it goes from 1024 to 65535"
    );
    assert_eq!(
        refused(Change::SeedRatio(RatioLimit {
            on: true,
            tenths: 1001
        })),
        "`seed_ratio` can't be 100.1: it goes from 0.1 to 100.0"
    );
}

#[test]
fn a_limit_keeps_its_number_while_it_is_off() {
    let mut limit = Limit { on: true, kbs: 512 };
    assert_eq!(limit.bytes_per_second(), Some(512 * 1024));
    limit.on = false;
    assert_eq!(limit.bytes_per_second(), None);
    assert_eq!(limit.kbs, 512);
    let most = Limit {
        on: true,
        kbs: *SPEED.end(),
    };
    assert_eq!(most.bytes_per_second(), Some(1_023_998_976));
}

#[test]
fn the_limits_of_seeding_keep_their_numbers_while_they_are_off() {
    let mut ratio = RatioLimit {
        on: true,
        tenths: 15,
    };
    assert_eq!(ratio.ratio(), Some(1.5));
    ratio.on = false;
    assert_eq!((ratio.ratio(), ratio.tenths), (None, 15));
    let mut time = TimeLimit {
        on: true,
        minutes: 90,
    };
    assert_eq!(time.time().map(|time| time.as_secs()), Some(5400));
    time.on = false;
    assert_eq!((time.time(), time.minutes), (None, 90));
}

#[test]
fn a_path_is_whole() {
    for set in [Change::SaveTo, Change::Ffmpeg] {
        assert!(accepted(set(Some(whole("somewhere else")))));
        assert!(accepted(set(None)));
        for path in ["", "Downloads", "./x", "../x", "/a\0b"] {
            assert!(!accepted(set(Some(path.into()))), "{path}");
        }
    }
    assert_eq!(
        refused(Change::Ffmpeg(Some("ffmpeg".into()))),
        "`ffmpeg` can't be \"ffmpeg\": it has to be a whole path"
    );
}

/// JSON is text, and what can't be written must not be set.
#[cfg(unix)]
#[test]
fn a_path_that_is_no_text_is_refused() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf};
    let path = PathBuf::from(OsStr::from_bytes(b"/caf\xe9"));
    let folder = Some(path.clone());
    assert!(!accepted(Change::SaveTo(Some(path))));
    let category = Category {
        folder,
        ..category("Clips")
    };
    assert_eq!(
        refused(Change::Categories(vec![category])),
        "`categories` can't be \"Clips\": it has a character that can't be saved"
    );
}

#[test]
fn texts_that_mean_nothing_are_refused() {
    for tag in ["en", "fil", "pt-BR", "zh-Hans", "en-orig"] {
        assert!(accepted(Change::Subtitles(Some(tag.into()))), "{tag}");
    }
    for tag in ["", "-", "en-", "en_US", "English language", "ümlaut"] {
        assert!(!accepted(Change::Subtitles(Some(tag.into()))), "{tag}");
    }
    // Whether it is a selector is not known here.
    for (selector, is_one) in [("bv*[res<=?720]+ba/b", true), ("?!", true), (" ", false)] {
        let quality = Quality::Selector(selector.into());
        assert_eq!(accepted(Change::DefaultQuality(quality)), is_one);
    }
    assert!(accepted(Change::ThenRun("say \"done\" &&\n true".into())));
    assert!(!accepted(Change::ThenRun("a\0b".into())));
    assert!(!accepted(Change::ThenRun("say don't".into())));
    assert!(!accepted(Change::ThenRun("'' done".into())));
}

#[test]
fn a_time_of_the_schedule_is_on_a_day() {
    let never = Slot {
        days: Days::of([]),
        ..slot()
    };
    assert_eq!(
        refused(Change::Times(vec![slot(), never])),
        "`times` can't be 00:00 to 06:00: it is on no day"
    );
    assert!(accepted(Change::Times(vec![slot(); MAX_TIMES])));
    assert_eq!(
        refused(Change::Times(vec![slot(); MAX_TIMES + 1])),
        "`times` can't be 101 entries: there can be 100 at most"
    );
}

#[test]
fn a_category_is_as_the_readers_return_it() {
    let one = |change: fn(&mut Category)| {
        let mut one = category("Clips");
        change(&mut one);
        accepted(Change::Categories(vec![one]))
    };
    assert!(one(|_| ()));
    assert!(one(|c| c.types = vec!["mp4".into(), "tar.gz".into()]));
    assert!(one(|c| c.sites = vec!["youtube.com".into()]));
    assert!(one(|c| c.folder = Some("Clips/New".into())));
    assert!(one(|c| c.folder = Some(whole("Clips"))));
    assert!(one(|c| c.kind = FileKind::Video));

    assert!(!one(|c| c.name.clear()));
    assert!(!one(|c| c.name = " Clips".into()));
    assert!(!one(|c| c.name = "other".into()));
    for rule in ["", " ", ".mp4", "MP4", "mp4 mkv", "a/b"] {
        let rules = vec![rule.to_owned()];
        let types = Category {
            types: rules.clone(),
            ..category("Clips")
        };
        let sites = Category {
            sites: rules,
            ..category("Clips")
        };
        for one in [types, sites] {
            assert!(!accepted(Change::Categories(vec![one])), "{rule}");
        }
    }
    assert!(!one(|c| c.sites = vec!["www.youtube.com".into()]));
    for folder in ["", "..", "../x", "./x", "a/../../x"] {
        let folder = Some(folder.into());
        let one = Category {
            folder,
            ..category("Clips")
        };
        assert!(!accepted(Change::Categories(vec![one.clone()])), "{one:?}");
    }
}

/// A dialog that lets something pass must not have it refused afterwards.
#[test]
fn whatever_the_readers_return_can_be_set() {
    let letters: Vec<char> = ('\0'..=char::MAX).filter(|c| c.is_alphanumeric()).collect();
    for some in letters.chunks(500) {
        let mut clips = category("Clips");
        for c in some {
            for typed in [format!("{c}"), format!("*.A{c}.{c}b")] {
                clips.types.extend(read_types(&typed).unwrap_or_default());
            }
            for typed in [format!("www.WWW.{c}.com"), format!("https://a{c}.example/")] {
                clips.sites.extend(read_sites(&typed).unwrap_or_default());
            }
        }
        assert!(!clips.types.is_empty() && !clips.sites.is_empty());
        let mut settings = Settings::default();
        settings.apply(Change::Categories(vec![clips])).unwrap();
    }
    let mut random = Random(0x5eed_0202);
    for _ in 0..5000 {
        if let Ok(name) = read_name(&common::text(&mut random, 10), std::iter::empty()) {
            assert!(
                accepted(Change::Categories(vec![category(&name)])),
                "{name:?}"
            );
        }
    }
}

#[test]
fn no_two_categories_have_the_same_name() {
    let list = ["Clips", "Music", "clips"].map(category).to_vec();
    assert_eq!(
        refused(Change::Categories(list)),
        "`categories` can't be \"clips\": there is one with this name before it"
    );
    let many = |count| (0..count).map(|n| category(&format!("C{n}"))).collect();
    assert!(accepted(Change::Categories(many(MAX_CATEGORIES))));
    assert!(!accepted(Change::Categories(many(MAX_CATEGORIES + 1))));
}

#[test]
fn a_change_that_makes_the_settings_too_long_is_refused() {
    let command = "x".repeat(Settings::MAX_BYTES - 10_000);
    let mut settings = Settings::default();
    settings.apply(Change::ThenRun(command.clone())).unwrap();
    let before = settings.clone();
    let quality = Quality::Selector("b".repeat(20_000));
    let invalid = settings.apply(Change::DefaultQuality(quality)).unwrap_err();
    assert_eq!(invalid.field, Field::DefaultQuality);
    assert!(invalid.why.contains("1048576 bytes"), "{invalid}");
    assert_eq!(settings, before);
    // What is there can be read again, and made shorter.
    let (read, problems) = Settings::from_json(settings.to_json());
    assert_eq!((read, problems), (before, vec![]));
    settings.apply(Change::ThenRun(String::new())).unwrap();
}

/// It may be written to the log.
#[test]
fn what_is_said_of_a_long_value_is_short() {
    let long = "é".repeat(100_000);
    for change in [
        Change::ThenRun(format!("{long}\0")),
        Change::Subtitles(Some(long.clone())),
        Change::SaveTo(Some(long.clone().into())),
        Change::Categories(vec![category(&format!(" {long}"))]),
        Change::Categories(vec![Category {
            types: vec![format!("{long}/")],
            ..category("Clips")
        }]),
    ] {
        let said = refused(change);
        assert!(said.chars().count() < 260, "{said}");
    }
}

#[test]
fn a_download_goes_to_the_folder_of_its_category() {
    let system = whole("Downloads");
    let mut settings = Settings::default();
    let folder = |settings: &Settings, file| settings.folder_for(&system, file, None);
    assert_eq!(settings.download_folder(&system), system);
    assert_eq!(folder(&settings, "a.mp4"), system.join("Video"));
    assert_eq!(folder(&settings, "a.zip"), system);
    assert_eq!(folder(&settings, "a.unknown"), system);

    // The folders inside of the download folder go along with it.
    let chosen = whole("Elsewhere");
    settings
        .apply(Change::SaveTo(Some(chosen.clone())))
        .unwrap();
    assert_eq!(settings.download_folder(&system), chosen);
    assert_eq!(folder(&settings, "a.mp4"), chosen.join("Video"));
    assert_eq!(folder(&settings, "a.zip"), chosen);

    let films = Category {
        sites: vec!["films.example".into()],
        folder: Some(whole("Films")),
        ..category("Films")
    };
    settings.apply(Change::Categories(vec![films])).unwrap();
    let from = |host| settings.folder_for(Path::new(&system), "a.mp4", Some(host));
    assert_eq!(from("www.films.example"), whole("Films"));
    assert_eq!(from("other.example"), chosen);
}

#[test]
fn the_value_of_a_setting_is_the_change_that_would_make_it() {
    let mut other = Settings::default();
    for new in [
        Change::Theme(ThemeChoice::Dark),
        Change::Connections(3),
        Change::SaveTo(Some(whole("media"))),
        Change::Times(vec![slot()]),
        Change::Categories(vec![category("Talks")]),
    ] {
        other.apply(new.clone()).unwrap();
        assert_eq!(other.get(new.field()), new);
    }
    let mut settings = Settings::default();
    for field in Field::ALL {
        let value = other.get(*field);
        assert_eq!(value.field(), *field);
        settings.apply(value).unwrap();
    }
    assert_eq!(settings, other);
}
