//! Settings as JSON: written and read again, and read from files that are
//! wrong in one place.

#![allow(clippy::unwrap_used)]

mod common;

use allmedia_settings::{
    Category, Change, Days, Field, FileKind, Invalid, MAX_CATEGORIES, MAX_TIMES, OnClose, Problem,
    Quality, Settings, Slot, ThemeChoice, Time, standard,
};
use common::{Random, change};
use serde_json::Value;

/// The settings in this text, which has nothing wrong in it.
fn read(json: &str) -> Settings {
    let (settings, problems) = Settings::from_json(json);
    assert_eq!(problems, [], "{json}");
    settings
}

/// The settings that were read, and the names of the fields that were wrong.
fn read_wrong(json: &str) -> (Settings, Vec<&'static str>) {
    let (settings, problems) = Settings::from_json(json);
    let names = problems.iter().map(|problem| match problem {
        Problem::Invalid(Invalid { field, .. }) => field.name(),
        other => panic!("{other} in {json}"),
    });
    (settings, names.collect())
}

fn with(changes: impl IntoIterator<Item = Change>) -> Settings {
    let mut settings = Settings::default();
    for change in changes {
        settings.apply(change).unwrap();
    }
    settings
}

fn value(settings: &Settings) -> Value {
    serde_json::from_str(&settings.to_json()).unwrap()
}

/// What is on the disks of users has to stay readable. If this fails, the
/// form has changed and older settings need a way into it.
#[test]
fn the_form_is_this_one() {
    let night = Slot {
        days: Days::of([4, 5, 0]),
        start: Time::new(22, 0).unwrap(),
        stop: Time::new(7, 30).unwrap(),
        limit: Some(2048),
    };
    let clips = Category {
        name: "Clips".into(),
        sites: vec!["youtube.com".into()],
        ..Category::default()
    };
    let settings = with([
        Change::OnClose(OnClose::Quit),
        Change::DefaultQuality(Quality::UpTo(1080)),
        Change::Subtitles(Some("en".into())),
        Change::Times(vec![night]),
        Change::TorrentPort(Some(51_413)),
        Change::Categories(vec![standard().swap_remove(1), clips]),
    ]);
    let json = concat!(
        r#"{"version":1,"theme":"system","density":"comfortable","reduce_motion":false,"#,
        r#""on_close":"quit","notify":true,"watch_clipboard":false,"save_to":null,"#,
        r#""downloads_at_once":3,"connections":8,"when_done":"nothing","#,
        r#""when_all_done":"nothing","then_run":"","limit_download":{"on":false,"kbs":1024},"#,
        r#""limit_upload":{"on":false,"kbs":256},"ask_quality":"always","#,
        r#""default_quality":{"up_to":1080},"subtitles":"en","ffmpeg":null,"scheduled":false,"#,
        r#""times":[{"days":["mon","fri","sat"],"start":"22:00","stop":"07:30","limit":2048}],"#,
        r#""categories":[{"name":"Audio","kind":"audio","#,
        r#""types":["mp3","m4a","aac","opus","ogg","flac","wav"],"sites":[],"folder":"Audio"},"#,
        r#"{"name":"Clips","kind":"other","types":[],"sites":["youtube.com"],"folder":null}],"#,
        r#""torrent_port":51413,"seed_ratio":{"on":true,"tenths":10},"#,
        r#""seed_time":{"on":false,"minutes":60},"upload_slots":4,"find_peers":true,"#,
        r#""check_updates":true}"#,
    );
    assert_eq!(settings.to_json(), json);
    assert_eq!(read(json), settings);
    // Every setting is in it, under its name.
    for field in Field::ALL {
        assert!(
            json.contains(&format!("\"{}\":", field.name())),
            "{field:?}"
        );
    }
}

#[test]
fn the_form_in_the_readme_is_read() {
    let readme = include_str!("../README.md");
    let json = readme.split("```json\n").nth(1).unwrap();
    let settings = read(json.split("```").next().unwrap());
    assert_eq!(settings.default_quality, Quality::UpTo(1080));
    assert_eq!((settings.times.len(), settings.categories.len()), (1, 1));
}

#[test]
fn each_quality_has_a_form() {
    for (quality, json) in [
        (Quality::Best, r#""best""#),
        (Quality::UpTo(720), r#"{"up_to":720}"#),
        (Quality::Compatible, r#""compatible""#),
        (Quality::Audio, r#""audio""#),
        (
            Quality::Selector("bv*+ba/b".into()),
            r#"{"selector":"bv*+ba/b"}"#,
        ),
    ] {
        let read = read(&format!(r#"{{"default_quality":{json}}}"#));
        assert_eq!(read.default_quality, quality);
        assert!(read.to_json().contains(json));
    }
}

/// JSON of any kind, for a field that a newer version may have written.
fn any_json(random: &mut Random, depth: usize) -> String {
    match random.below(if depth == 0 { 6 } else { 8 }) {
        0 => "null".into(),
        1 => "true".into(),
        // No number type of ours holds these as they are.
        2 => "123456789012345678901234567890.10".into(),
        3 => "1E+999".into(),
        4 => format!("-{}", random.below(1000)),
        5 => serde_json::to_string(&common::text(random, 6)).unwrap(),
        6 => {
            let (a, b) = (any_json(random, depth - 1), any_json(random, depth - 1));
            format!("[ {a} ,\n{b}]")
        }
        _ => format!(r#"{{"theme": {}, "a":{{}}}}"#, any_json(random, depth - 1)),
    }
}

#[test]
fn any_settings_are_the_same_when_they_are_read_again() {
    let mut random = Random(0x5eed_0301);
    let mut settings = Settings::default();
    for round in 0..3000 {
        // Some of them, so that old values stand beside new ones.
        for field in Field::ALL {
            if random.below(3) == 0 {
                settings.apply(change(*field, &mut random)).unwrap();
            }
        }
        let json = settings.to_json();
        assert_eq!(read(&json), settings, "{json}");
        assert_eq!(read(&json).to_json(), json);

        // From here on with fields that are not known.
        if round % 10 == 0 {
            let name = format!("new {}", common::text(&mut random, 5));
            let name = serde_json::to_string(&name).unwrap();
            let value = any_json(&mut random, 3);
            settings = read(&format!("{},{name}:{value}}}", &json[..json.len() - 1]));
            assert!(settings.to_json().contains(&value));
        }
        if round % 100 == 0 {
            settings = Settings::default();
        }
    }
}

/// Every setting is the wrong one once with every other one missing.
#[test]
fn one_wrong_one_missing_and_one_unknown_field_cost_nothing_else() {
    let mut random = Random(0x5eed_0302);
    let unknown = r#""from_tomorrow":{ "a" : [1.0, 12345678901234567890123, "\u00e9"], "a": 2 }"#;
    let new = value(&Settings::default());
    for wrong in Field::ALL {
        for missing in Field::ALL.iter().filter(|field| *field != wrong) {
            let changes: Vec<_> = Field::ALL.iter().map(|f| change(*f, &mut random)).collect();
            let whole = value(&with(changes));
            let mut fields = vec![unknown.to_owned()];
            for (name, value) in whole.as_object().unwrap() {
                if name == wrong.name() {
                    fields.push(format!(r#""{name}":{{"no":"such value"}}"#));
                } else if name != missing.name() {
                    fields.push(format!(r#""{name}":{value}"#));
                }
            }
            let json = format!("{{{}}}", fields.join(","));

            let (settings, problems) = read_wrong(&json);
            assert_eq!(problems, [wrong.name()], "{json}");
            assert!(settings.to_json().contains(unknown));
            // All but these two are as they were.
            let now = value(&settings);
            for field in Field::ALL {
                let name = field.name();
                let is_lost = field == wrong || field == missing;
                let expected = if is_lost { &new[name] } else { &whole[name] };
                assert_eq!(&now[name], expected, "{name} in {json}");
            }
        }
    }
}

#[test]
fn a_wrong_value_is_reported_with_its_name_and_what_it_was() {
    let said = |json: &str| {
        let (settings, problems) = Settings::from_json(json);
        assert_eq!(settings, Settings::default());
        assert_eq!(problems.len(), 1);
        problems[0].to_string()
    };
    assert_eq!(
        said(r#"{"connections":99}"#),
        "`connections` can't be 99: it goes from 1 to 32"
    );
    let eight = said(r#"{"connections":"eight"}"#);
    assert!(
        eight.starts_with("`connections` can't be \"eight\": "),
        "{eight}"
    );
    for wrong in [
        r#""theme":"purple""#,
        r#""notify":null"#,
        r#""notify":1"#,
        r#""save_to":"Downloads""#,
        r#""save_to":"""#,
        r#""downloads_at_once":0"#,
        r#""connections":-1"#,
        r#""connections":8.5"#,
        r#""connections":1e999"#,
        r#""connections":99999999999999999999"#,
        r#""then_run":["say"]"#,
        r#""limit_download":{"on":true}"#,
        r#""limit_upload":{"on":true,"kbs":0}"#,
        r#""default_quality":"worst""#,
        r#""default_quality":{"up_to":0}"#,
        r#""subtitles":"en_US""#,
        r#""times":{}"#,
        r#""categories":"Video""#,
        r#""torrent_port":80"#,
        r#""torrent_port":65536"#,
        r#""seed_ratio":1.5"#,
        r#""seed_ratio":{"on":true,"tenths":0}"#,
        r#""seed_time":{"on":true,"minutes":0}"#,
        r#""upload_slots":21"#,
    ] {
        let field = wrong.split('"').nth(1).unwrap();
        let (settings, names) = read_wrong(&format!("{{{wrong}}}"));
        assert_eq!(names, [field], "{wrong}");
        assert_eq!(settings, Settings::default(), "{wrong}");
    }
}

#[test]
fn only_the_wrong_row_of_a_list_is_lost() {
    let slot = |days: &str, start: &str| {
        format!(r#"{{"days":[{days}],"start":"{start}","stop":"06:00"}}"#)
    };
    let (first, last) = (slot(r#""mon""#, "00:00"), slot(r#""tue""#, "05:00"));
    for wrong in [
        slot(r#""mon""#, "25:00"),
        slot(r#""monday""#, "00:00"),
        slot("", "00:00"),
        r#"{"days":["mon"],"start":"00:00","stop":"01:00","limit":0}"#.into(),
        "7".into(),
    ] {
        let json = format!(r#"{{"scheduled":true,"times":[{first},{wrong},{last}]}}"#);
        let (settings, names) = read_wrong(&json);
        assert_eq!(names, ["times"], "{wrong}");
        let starts: Vec<_> = settings.times.iter().map(|t| t.start.to_string()).collect();
        assert_eq!(starts, ["00:00", "05:00"], "{wrong}");
        assert!(settings.scheduled);
    }

    let json = r#"{"categories":[
        {"name":"Films","types":["mkv"]},
        {"name":"Torrents","types":"torrent"},
        {"name":"films"},
        {"name":"Songs","types":["MP3"]},
        {"name":"Clips","sites":["youtube.com"],"colour":"red"}
    ]}"#;
    let (settings, names) = read_wrong(json);
    assert_eq!(names, ["categories"; 3]);
    let left: Vec<_> = settings
        .categories
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(left, ["Films", "Clips"]);

    // With nothing left, there are the standard ones.
    let (settings, names) = read_wrong(r#"{"categories":[1,2]}"#);
    assert_eq!((settings, names.len()), (Settings::default(), 2));
    // Unless the user has deleted them all.
    assert_eq!(read(r#"{"categories":[]}"#).categories, []);
}

#[test]
fn a_category_of_an_unknown_kind_stays_with_its_rules() {
    for kind in [
        r#""font""#,
        r#""Video""#,
        "null",
        "7",
        "1e999",
        r#"{"font":{"x":[1]}}"#,
    ] {
        let json = format!(
            r#"{{"categories":[
                {{"name":"Fonts","kind":{kind},"types":["ttf"],"sites":["a.example"],"folder":"Fonts"}},
                {{"name":"Films","kind":"video","types":["mkv"]}}
            ]}}"#
        );
        // It is no problem: nothing is lost but the glyph.
        let settings = read(&json);
        let fonts = Category {
            name: "Fonts".into(),
            kind: FileKind::Other,
            types: vec!["ttf".into()],
            sites: vec!["a.example".into()],
            folder: Some("Fonts".into()),
        };
        assert_eq!(settings.categories[0], fonts, "{kind}");
        assert_eq!(settings.categories[1].kind, FileKind::Video);
        // From then on it is saved as what it was read as.
        assert!(
            settings
                .to_json()
                .contains(r#""name":"Fonts","kind":"other""#)
        );
        assert_eq!(read(&settings.to_json()), settings);
    }
}

#[test]
fn a_list_that_is_too_long_is_one_problem() {
    for (name, most) in [("times", MAX_TIMES), ("categories", MAX_CATEGORIES)] {
        let entries = vec!["0"; most + 1].join(",");
        let (settings, names) = read_wrong(&format!(r#"{{"{name}":[{entries}]}}"#));
        assert_eq!((settings, names), (Settings::default(), vec![name]));
    }
}

#[test]
fn a_file_with_nothing_in_it_has_the_defaults() {
    assert_eq!(read("{}"), Settings::default());
    assert_eq!(read(" {\n} "), Settings::default());
    assert_eq!(read(&Settings::default().to_json()), Settings::default());
}

#[test]
fn the_last_of_two_fields_with_the_same_name_counts() {
    let settings = read(r#"{"connections":4,"x":1,"connections":5,"x":2}"#);
    assert_eq!(settings.connections, 5);
    assert!(settings.to_json().ends_with(r#","x":2}"#));
}

#[test]
fn a_newer_version_finds_its_settings_again() {
    let mut settings = read(r#"{"version":7,"theme":"dark","connections_for_each":16}"#);
    assert_eq!(settings.theme, ThemeChoice::Dark);
    settings.apply(Change::Theme(ThemeChoice::Light)).unwrap();
    let json = settings.to_json();
    assert!(
        json.starts_with(r#"{"version":7,"theme":"light","#),
        "{json}"
    );
    assert!(json.ends_with(r#","connections_for_each":16}"#), "{json}");

    // One that is older than the first, or none, is the one of today.
    for json in [r#"{"version":0}"#, "{}"] {
        assert!(read(json).to_json().starts_with(r#"{"version":1,"#));
    }
    let (settings, problems) = Settings::from_json(r#"{"version":"new","connections":4}"#);
    assert_eq!(problems, [Problem::Version("\"new\"".into())]);
    assert_eq!(settings.connections, 4);
}

#[test]
fn the_name_of_an_unknown_field_can_be_anything() {
    let json = r#"{"":1,"a\"b\\":2,"\u0000":3,"Theme":4,"$serde_json::private::RawValue":"5"}"#;
    let settings = read(json);
    assert_eq!(settings.theme, ThemeChoice::System);
    assert_eq!(read(&settings.to_json()), settings);
    let written = value(&settings);
    for (name, value) in [("", 1), ("a\"b\\", 2), ("\0", 3), ("Theme", 4)] {
        assert_eq!(written[name], value);
    }
}
