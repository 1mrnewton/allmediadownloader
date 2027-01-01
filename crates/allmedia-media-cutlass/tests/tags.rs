//! Titles and covers in MP4 files that are finished: what is written is there,
//! what was there stays, and the media is the same.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use allmedia_media::{
    CancelToken, Container, Input, MediaBackend as _, MediaError, MediaOp, MediaOutput, Output,
    Progress, StreamDesc, Tags,
};
use allmedia_media_cutlass::CutlassBackend;

use support::{
    aac, fixture, h264, read,
    tags::{boxed, front, item, items, listed, text, with},
};

/// Everything that can be said, with accents and in several scripts.
fn all() -> Tags {
    let mut tags = Tags::default();
    tags.title = Some("Éléonore & 東京 \"live\" 🎬".into());
    tags.artist = Some("Björk Guðmundsdóttir".into());
    tags.album = Some("Αθήνα / Київ".into());
    tags.date = Some("2024-05-17".into());
    tags.comment = Some("two\r\nlines: عربي".into());
    tags
}

fn titled(title: &str) -> Tags {
    let mut tags = Tags::default();
    tags.title = Some(title.into());
    tags
}

fn streams(name: &str) -> Vec<StreamDesc> {
    match Path::new(name)
        .extension()
        .and_then(|ending| ending.to_str())
    {
        Some("m4a") => vec![aac(Container::M4a)],
        _ => vec![h264(Container::Mp4), aac(Container::Mp4)],
    }
}

/// Writes these bytes and has them tagged into another file.
fn tagged(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    tags: Tags,
    cover: Option<PathBuf>,
) -> Result<MediaOutput, MediaError> {
    let input = dir.join(name);
    fs::write(&input, bytes).expect("write");
    let streams = streams(name);
    let container = streams[0].container.expect("a container");
    let result = support::run(MediaOp::Tag {
        input: Input::new(&input, streams),
        out: Output::new(dir.join("out.mp4"), container),
        tags,
        cover,
    });
    // Whatever comes of it, the original is as it was.
    assert_eq!(fs::read(&input).expect("read"), bytes);
    result
}

fn bytes(name: &str) -> Vec<u8> {
    fs::read(fixture(name)).expect("read a fixture")
}

/// Every layout a finished file may have: what it is called, and its bytes.
fn layouts() -> Vec<(&'static str, Vec<u8>)> {
    let (video, audio) = (bytes("av.mp4"), bytes("aac.m4a"));
    vec![
        ("behind.mp4", video.clone()),
        ("behind.m4a", audio.clone()),
        ("front.mp4", front(&video, None, false)),
        ("front.m4a", front(&audio, None, false)),
        ("wide.mp4", front(&video, None, true)),
        ("free.mp4", front(&video, Some(4000), false)),
        ("free-wide.m4a", front(&audio, Some(4000), true)),
        ("fragments.mp4", bytes("av.frag.mp4")),
        ("fragments.m4a", bytes("aac.frag.m4a")),
        ("noted.m4a", bytes("noted.m4a")),
    ]
}

#[test]
fn title_and_cover_are_in_every_layout_and_the_media_is_the_same() {
    let dir = support::scratch("tags-layouts");
    for (name, before) in layouts() {
        for (cover, kind) in [("cover.jpg", 13), ("cover.png", 14)] {
            let output = tagged(&dir, name, &before, all(), Some(fixture(cover)))
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(output.streams, streams(name), "{name}");
            let told = |name| text(&output.path, name);
            let tags = all();
            assert_eq!(told("©nam"), tags.title, "{name}");
            assert_eq!(told("©ART"), tags.artist, "{name}");
            assert_eq!(told("©alb"), tags.album, "{name}");
            assert_eq!(told("©day"), tags.date, "{name}");
            assert_eq!(told("©cmt").as_deref(), Some("two\nlines: عربي"), "{name}");
            let covers = items(&output.path);
            let mut covers = covers.iter().filter(|(name, ..)| name == "covr");
            let (_, said, picture) = covers.next().expect("a cover");
            assert_eq!((*said, picture), (kind, &bytes(cover)), "{name}");
            // Every sample, its times and its settings, and what is played.
            assert_eq!(read(&output.path), read(&dir.join(name)), "{name}");
        }
    }
}

#[test]
fn media_stays_where_it_is_when_there_is_room() {
    let dir = support::scratch("tags-room");
    let before = front(&bytes("av.mp4"), Some(4000), false);
    let output = tagged(&dir, "in.mp4", &before, all(), None).expect("tagged");
    let after = fs::read(&output.path).expect("read");
    assert_eq!(after.len(), before.len());
    let media = before.len() - 5000;
    assert_eq!(after[media..], before[media..]);
    assert_eq!(
        support::boxes(&output.path),
        ["ftyp", "moov", "free", "mdat"]
    );
}

#[test]
fn what_a_file_has_already_stays() {
    let dir = support::scratch("tags-kept");
    let output = tagged(&dir, "noted.m4a", &bytes("noted.m4a"), all(), None).expect("tagged");
    let mut note = items(&fixture("noted.m4a")).into_iter();
    let note = note.find(|(name, ..)| name == "iTunSMPB").expect("a note");
    assert!(items(&output.path).contains(&note));

    let old = [item(b"\xA9too", "an encoder"), item(b"\xA9ART", "someone")].concat();
    let more = boxed(b"Xtra", b"from a program");
    let more = [listed(&old), boxed(b"uuid", &more)].concat();
    let before = with(&bytes("av.mp4"), &more);
    let output = tagged(&dir, "in.mp4", &before, titled("new"), None).expect("tagged");
    let told = |name| text(&output.path, name);
    assert_eq!(told("©too").as_deref(), Some("an encoder"));
    assert_eq!(told("©ART").as_deref(), Some("someone"));
    assert_eq!(told("©nam").as_deref(), Some("new"));
    assert!(support::mentions(&output.path, b"from a program"));
}

#[test]
fn a_second_run_replaces_and_does_not_double() {
    let dir = support::scratch("tags-twice");
    for (name, before) in layouts() {
        let path = dir.join(name);
        fs::write(&path, &before).expect("write");
        // Onto itself, as a download that is done is tagged.
        let run = |tags, cover: &str| {
            let streams = streams(name);
            let container = streams[0].container.expect("a container");
            support::run(MediaOp::Tag {
                input: Input::new(&path, streams),
                out: Output::new(&path, container),
                tags,
                cover: Some(fixture(cover)),
            })
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        };
        let media = read(&path);
        run(all(), "cover.jpg");
        let once = items(&path);
        run(titled("a second title"), "cover.png");
        let twice = items(&path);
        assert_eq!(twice.len(), once.len(), "{name}");
        assert_eq!(text(&path, "©nam").as_deref(), Some("a second title"));
        assert_eq!(text(&path, "©ART"), all().artist, "{name}");
        assert!(twice.contains(&("covr".into(), 14, bytes("cover.png"))));
        assert_eq!(read(&path), media, "{name}");
        // And again with the same words: the same file.
        let same = fs::read(&path).expect("read");
        run(titled("a second title"), "cover.png");
        let again = fs::read(&path).expect("read");
        assert_eq!(read(&path), media, "{name}");
        assert!(again.len() == same.len() || name == "noted.m4a", "{name}");
    }
    let names: Vec<_> = layouts().into_iter().map(|(name, _)| name).collect();
    assert_eq!(support::listing(&dir).len(), names.len());
}

#[test]
fn a_quicktime_file_is_tagged_as_it_is() {
    let dir = support::scratch("tags-mov");
    let old = |name, text: &[u8]| {
        let size = u16::try_from(text.len()).expect("short").to_be_bytes();
        boxed(name, &[&size[..], &[0x55, 0xC4], text].concat())
    };
    let data = [
        old(b"\xA9nam", b"the old title"),
        old(b"\xA9mak", b"a camera"),
        vec![0; 4],
    ];
    let mut before = with(&bytes("av.mp4"), &boxed(b"udta", &data.concat()));
    before[8..12].copy_from_slice(b"qt  ");
    let output = tagged(
        &dir,
        "in.mov",
        &before,
        titled("new"),
        Some(fixture("cover.jpg")),
    );
    let output = output.expect("tagged");
    let after = fs::read(&output.path).expect("read");
    assert_eq!(&after[8..12], b"qt  ");
    assert_eq!(text(&output.path, "©nam").as_deref(), Some("new"));
    assert!(!support::mentions(&output.path, b"the old title"));
    assert!(support::mentions(&output.path, b"a camera"));
    assert_eq!(read(&output.path), read(&dir.join("in.mov")));
}

#[test]
fn a_cover_that_is_none_is_named() {
    let dir = support::scratch("tags-cover");
    let path = dir.join("cover.webp");
    fs::write(&path, b"RIFF\x1A\0\0\0WEBPVP8 ").expect("write");
    let huge = dir.join("huge.jpg");
    fs::write(&huge, b"\xFF\xD8\xFF\xE0").expect("write");
    let file = fs::File::options().write(true).open(&huge).expect("open");
    file.set_len(100 << 20).expect("grow");
    for (cover, reason) in [
        (&path, "it is not a JPEG or PNG picture"),
        (&huge, "it is larger than the 16 MB a cover may have"),
    ] {
        let error = tagged(&dir, "in.mp4", &bytes("av.mp4"), all(), Some(cover.clone()));
        match error.expect_err("refused") {
            MediaError::InputUnreadable { path, reason: said } => {
                assert_eq!((&path, said.as_str()), (cover, reason));
            }
            other => panic!("{other:?}"),
        }
    }
    let gone = tagged(
        &dir,
        "in.mp4",
        &bytes("av.mp4"),
        all(),
        Some(dir.join("none")),
    );
    assert!(
        matches!(gone, Err(MediaError::InputMissing { .. })),
        "{gone:?}"
    );
    assert_eq!(support::listing(&dir), ["cover.webp", "huge.jpg", "in.mp4"]);
}

#[test]
fn a_broken_list_costs_the_tags_and_not_the_file() {
    let dir = support::scratch("tags-broken");
    let good = item(b"\xA9ART", "someone");
    let many = item(b"\xA9lyr", "").repeat(100_000);
    let cut = &good[..good.len() - 3];
    for list in [cut, b"\xFF\xFF\xFF\xFFnone", b"\0\0\0\0\0\0\0\0\0", &many] {
        let before = with(&bytes("av.mp4"), &listed(list));
        for before in [front(&before, None, false), before] {
            let output = tagged(&dir, "in.mp4", &before, titled("t"), None).expect("tagged");
            let names: Vec<_> = items(&output.path).into_iter().map(|item| item.0).collect();
            assert_eq!(names, ["©nam"]);
            assert_eq!(read(&output.path), read(&fixture("av.mp4")));
        }
    }
}

#[test]
fn a_damaged_file_is_refused_in_words() {
    let dir = support::scratch("tags-damaged");
    let whole = front(&bytes("av.mp4"), None, false);
    let moov = whole.windows(4).position(|four| four == b"moov");
    let moov = moov.expect("a moov") - 4;
    let sized = |at: usize, size: u32| {
        let mut bytes = whole.clone();
        bytes[at..at + 4].copy_from_slice(&size.to_be_bytes());
        bytes
    };
    let table = whole.windows(4).position(|four| four == b"stco");
    let table = table.expect("a table");
    let cases = [
        ("an endless description", sized(moov, u32::MAX)),
        ("a box of no size", sized(moov, 4)),
        ("a track beyond the end", sized(moov + 8 + 108, u32::MAX)),
        ("a table that is too long", sized(table + 8, u32::MAX)),
        ("the first half", whole[..whole.len() / 2].to_vec()),
        ("text", b"<html><body>Not found</body></html>".to_vec()),
        ("nothing", Vec::new()),
    ];
    for (what, bytes) in cases {
        let error = tagged(&dir, "in.mp4", &bytes, all(), None).expect_err(what);
        assert!(
            matches!(error, MediaError::InputUnreadable { .. }),
            "{what}: {error:?}"
        );
        assert_eq!(support::listing(&dir), ["in.mp4"], "{what}");
    }
}

#[test]
fn a_cancel_leaves_the_file_as_it_was() {
    let dir = support::scratch("tags-cancel");
    let path = dir.join("long.mp4");
    support::grow("h264.mp4", 20_000, &path);
    let before = fs::read(&path).expect("read");
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    let sink = move |_: Progress| stop.cancel();
    let op = MediaOp::Tag {
        input: Input::new(&path, vec![h264(Container::Mp4)]),
        out: Output::new(&path, Container::Mp4),
        tags: all(),
        cover: None,
    };
    let result = support::block_on(CutlassBackend::new().run(op, &sink, cancel));
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    assert_eq!(support::listing(&dir), ["long.mp4"]);
    assert!(fs::read(&path).expect("read") == before);
}
