//! Bytes that are no settings: noise, deep nesting, sizes nobody expects, and
//! thousands of settings that were damaged. All of them give settings that can
//! be used and saved, and none a panic.
//!
//! What has to be over in bounded time is tested without a clock: with an
//! effort that grows with more than the size, these tests would not end.

#![allow(clippy::unwrap_used)]

mod common;

use allmedia_settings::{Change, Field, Problem, Settings};
use common::{Random, change};

const MAX: usize = Settings::MAX_BYTES;

/// Enough of it for all settings with their defaults, which are written with
/// what was read.
const ROOM: usize = 3000;

/// Reads it and checks that the result can be saved and read again.
fn read(json: &[u8]) -> (Settings, Vec<Problem>) {
    let (settings, problems) = Settings::from_json(json);
    let saved = settings.to_json();
    assert!(saved.len() <= MAX);
    assert_eq!(Settings::from_json(&saved), (settings.clone(), Vec::new()));
    // What is said about it is for a log.
    for problem in &problems {
        let said = problem.to_string();
        assert!(said.chars().count() < 300, "{said}");
    }
    (settings, problems)
}

/// Nothing of it can be read, which is one problem.
fn unreadable(json: &[u8]) -> String {
    let (settings, problems) = read(json);
    assert_eq!(settings, Settings::default());
    match &problems[..] {
        [Problem::Unreadable(why)] => why.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn what_is_no_json_object_gives_the_defaults() {
    let whole = Settings::default().to_json();
    let cut = &whole.as_bytes()[..whole.len() - 1];
    let twice = [whole.as_bytes(), whole.as_bytes()].concat();
    for json in [
        b"" as &[u8],
        b" ",
        b"\0",
        b"\xff\xfe{\0}\0",
        b"\xef\xbb\xbf{}",
        b"{\"then_run\":\"\xff\"}",
        b"SQLite format 3\0",
        b"theme = dark",
        b"null",
        b"3",
        b"[1,2]",
        b"\"{}\"",
        b"{\"connections\":4,}",
        b"{'connections':4}",
        b"{\"then_run\":\"\\ud800\"",
        cut,
        &twice,
    ] {
        unreadable(json);
    }
}

#[test]
fn deep_nesting_ends() {
    let deep = |open: &str, close: &str| {
        let depth = (MAX - ROOM) / (open.len() + close.len());
        open.repeat(depth) + "1" + &close.repeat(depth)
    };
    let list = deep("[", "]");
    let object = deep(r#"{"a":"#, "}");
    // As the whole text, also without an end.
    unreadable(list.as_bytes());
    unreadable("[".repeat(MAX).as_bytes());
    unreadable(r#"{"a":"#.repeat(MAX / 5).as_bytes());
    for nested in [&list, &object] {
        // In a field that is not known it is kept like any other.
        let (settings, problems) = read(format!(r#"{{"a":{nested}}}"#).as_bytes());
        assert_eq!(problems, []);
        assert!(settings.to_json().contains(nested.as_str()));
        // Within a setting it is a wrong value.
        for field in Field::ALL {
            let json = format!(r#"{{"{}":{nested}}}"#, field.name());
            let (settings, problems) = read(json.as_bytes());
            assert_eq!(settings, Settings::default(), "{field:?}");
            assert_eq!(problems.len(), 1, "{field:?}");
        }
        // And in a row of a list, where nobody asked for it.
        let json = format!(r#"{{"categories":[{{"name":"A","x":{nested}}}]}}"#);
        let (settings, problems) = read(json.as_bytes());
        assert_eq!((settings.categories.len(), problems.len()), (1, 0));
    }
}

#[test]
fn a_file_of_ten_megabytes_is_not_read() {
    const TEN: usize = 10 * 1000 * 1000;
    let too_long = format!("they have more than {MAX} bytes");
    let string = format!(r#"{{"then_run":"{}"}}"#, "x".repeat(TEN));
    let spaces = " ".repeat(TEN) + "{}";
    for json in [string, spaces, "[".repeat(TEN), "\0".repeat(TEN)] {
        assert_eq!(unreadable(json.as_bytes()), too_long);
    }
}

/// As long as a text can be that is read at all.
#[test]
fn a_file_of_the_most_bytes_ends() {
    let filled = |begin: &str, one: &str, end: &str| {
        let count = (MAX - ROOM - begin.len() - end.len()) / one.len();
        let json = format!("{begin}{}{end}", one.repeat(count));
        assert!(json.len() > MAX - ROOM - 100);
        json
    };
    // Entries that are wrong, and more than there can be.
    for field in ["times", "categories"] {
        let json = filled(&format!(r#"{{"{field}":["#), "0,", "0]}");
        let (settings, problems) = read(json.as_bytes());
        assert_eq!((settings, problems.len()), (Settings::default(), 1));
    }
    // One category with very many rules, and with one very long one.
    let json = filled(
        r#"{"categories":[{"name":"A","types":["#,
        r#""a","#,
        r#""b"]}]}"#,
    );
    assert_eq!(read(json.as_bytes()).1, []);
    let json = filled(r#"{"categories":[{"name":"A","types":[""#, "a", r#""]}]}"#);
    assert_eq!(read(json.as_bytes()).1, []);
    // A command as long as there is room for with everything else.
    let room = MAX - Settings::default().to_json().len();
    let json = format!(r#"{{"then_run":"{}"}}"#, "x".repeat(room));
    let (mut settings, problems) = read(json.as_bytes());
    assert_eq!((settings.to_json().len(), problems.len()), (MAX, 0));
    // One more would not fit.
    let longer = settings.then_run.clone() + "x";
    settings.apply(Change::ThenRun(longer)).unwrap_err();
    // It could be read, but never be saved with all that is missing in it.
    let json = format!(r#"{{"then_run":"{}"}}"#, "x".repeat(room + 1));
    assert!(json.len() < MAX);
    unreadable(json.as_bytes());
    // Very many fields that are not known.
    let many: Vec<_> = (0..(MAX - ROOM) / 13)
        .map(|n| format!(r#""{n:07}":0"#))
        .collect();
    let (settings, problems) = read(format!("{{{}}}", many.join(",")).as_bytes());
    assert_eq!(problems, []);
    assert!(settings.to_json().contains(r#""0000000":0,"0000001":0"#));
}

/// What is most likely to hit something.
const PIECES: &[&[u8]] = &[
    b"\"",
    b"\\",
    b"\\u0000",
    b"\\ud800",
    b"{",
    b"}",
    b"[",
    b"]",
    b",",
    b":",
    b"null",
    b"true",
    b"0",
    b"-1",
    b"1e999",
    b"99999999999999999999",
    b"\0",
    b"\xff",
    b"\xc3\xa9",
    b"\"a\":1,",
    b"\"version\":2,",
    b"\"on\":",
    b"\"\"",
    b"/",
    b".",
    b"..",
    b"24:00",
    b"mon",
    b" ",
];

/// The settings with a few pieces put in, put over what is there, or cut out.
fn damaged(json: &str, random: &mut Random) -> Vec<u8> {
    let mut bytes = json.as_bytes().to_vec();
    for _ in 0..=random.below(3) {
        let at = random.below(bytes.len() + 1);
        let end = (at + random.below(8)).min(bytes.len());
        let with = random.pick(PIECES).iter().copied();
        match random.below(3) {
            0 => drop(bytes.drain(at..end)),
            1 => drop(bytes.splice(at..end, with)),
            _ => drop(bytes.splice(at..at, with)),
        }
    }
    bytes
}

#[test]
fn damaged_settings() {
    let mut random = Random(0x5eed_0401);
    let (mut whole, mut partly, mut not) = (0, 0, 0);
    for _ in 0..400 {
        let mut settings = Settings::default();
        for field in Field::ALL {
            settings.apply(change(*field, &mut random)).unwrap();
        }
        let json = settings.to_json();
        for _ in 0..20 {
            match &read(&damaged(&json, &mut random)).1[..] {
                [] => whole += 1,
                [Problem::Unreadable(_)] => not += 1,
                _ => partly += 1,
            }
        }
    }
    // Some of each, or the test tests less than it says.
    assert!(whole.min(partly).min(not) > 100, "{whole} {partly} {not}");
}

#[test]
fn noise() {
    let mut random = Random(0x5eed_0402);
    for _ in 0..20_000 {
        let count = random.below(30);
        let bytes: Vec<u8> = (0..count)
            .flat_map(|_| random.pick(PIECES).to_vec())
            .collect();
        read(&bytes);
    }
}
