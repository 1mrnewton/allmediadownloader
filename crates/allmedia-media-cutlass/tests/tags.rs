//! Titles and covers in MP4 files that are finished: what is written is there,
//! what was there stays, and the media is the same.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use allmedia_media::{
    AudioCodec, AudioTarget, CancelToken, Container, Input, MediaBackend as _, MediaError, MediaOp,
    MediaOutput, Output, Progress, StreamDesc, Tags, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;

use cutlass_matroska::{
    ebml::{Children, put_bytes, put_master},
    ids,
};

use support::{
    aac, fixture, h264, read,
    sound::{Dice, Mp3, mp3},
    tags::{boxed, front, id3, item, items, listed, text, with},
    webm::{self, Segment},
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
fn a_title_in_a_second_list_is_replaced_as_well() {
    let dir = support::scratch("tags-second");
    let of = |title| listed(&item(b"\xA9nam", title));
    let before = with(&bytes("av.mp4"), &[of("old one"), of("old two")].concat());
    for before in [front(&before, None, false), before] {
        let output = tagged(&dir, "in.mp4", &before, titled("new"), None).expect("tagged");
        assert!(support::mentions(&output.path, &item(b"\xA9nam", "new")));
        for old in [&b"old one"[..], b"old two"] {
            assert!(!support::mentions(&output.path, old));
        }
        assert_eq!(read(&output.path), read(&dir.join("in.mp4")));
    }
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

/// The fixture with these words in it, under its own name.
fn worded(dir: &Path, name: &str, items: &[Vec<u8>]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, with(&bytes(name), &listed(&items.concat()))).expect("write");
    path
}

/// A title, an artist and a cover.
fn words() -> [Vec<u8>; 3] {
    let cover = [&[0, 0, 0, 13, 0, 0, 0, 0], &bytes("cover.jpg")[..]].concat();
    [
        item(b"\xA9nam", "Zoë 東京"),
        item(b"\xA9ART", "someone"),
        boxed(b"covr", &boxed(b"data", &cover)),
    ]
}

/// The names of the items in a file.
fn names(path: &Path) -> Vec<String> {
    items(path).into_iter().map(|(name, ..)| name).collect()
}

#[test]
fn a_title_in_the_input_goes_into_the_copy() {
    let dir = support::scratch("tags-carried");
    let (mp4, m4a) = (Container::Mp4, Container::M4a);
    let run = |op: MediaOp| support::run(op).expect("copied").path;
    let out = |name: &str, container| Output::new(dir.join(name), container);

    let whole = worded(&dir, "av.mp4", &words());
    let input = || Input::new(&whole, vec![h264(mp4), aac(mp4)]);
    let remuxed = run(MediaOp::Remux {
        input: input(),
        out: out("remuxed.mp4", mp4),
    });
    assert_eq!(items(&remuxed), items(&whole));
    assert_eq!(names(&remuxed), ["©nam", "©ART", "covr"]);
    // The sound alone is given the words and not the picture.
    let sound = run(MediaOp::ExtractAudio {
        input: input(),
        out: out("sound.m4a", m4a),
        convert: None,
    });
    assert_eq!(names(&sound), ["©nam", "©ART"]);
    assert_eq!(text(&sound, "©nam").as_deref(), Some("Zoë 東京"));

    // In a merge the first that has a title says it, whichever it is.
    let untitled = worded(&dir, "h264.mp4", &[item(b"\xA9cmt", "a comment")]);
    let titled = worded(&dir, "aac.m4a", &[item(b"\xA9nam", "of the sound")]);
    let merge = |video: &Path, audio: &Path, name| {
        run(MediaOp::Merge {
            video: Input::new(video, vec![h264(mp4)]),
            audio: vec![Input::new(audio, vec![aac(m4a)])],
            subtitles: vec![],
            out: out(name, mp4),
        })
    };
    let merged = merge(&untitled, &titled, "second.mp4");
    assert_eq!(names(&merged), ["©nam"]);
    assert_eq!(text(&merged, "©nam").as_deref(), Some("of the sound"));
    let silent = support::place("aac.m4a", &support::scratch("tags-carried-2"));
    let merged = merge(&untitled, &silent.expect("place"), "first.mp4");
    assert_eq!(names(&merged), ["©cmt"]);
}

#[test]
fn a_title_under_a_long_name_goes_into_the_copy() {
    let dir = support::scratch("tags-keys");
    let key = |name: &[u8]| boxed(b"mdta", name);
    let keys = [&[0; 8][..], &key(b"encoder"), &key(b"title")].concat();
    let list = [item(&[0, 0, 0, 1], "x"), item(&[0, 0, 0, 2], "Zoë 東京")];
    let kind = b"\0\0\0\0\0\0\0\0mdta\0\0\0\0\0\0\0\0\0\0\0\0\0";
    let meta = [
        &[0; 4][..],
        &boxed(b"hdlr", kind),
        &boxed(b"keys", &keys),
        &boxed(b"ilst", &list.concat()),
    ];
    let words = boxed(b"udta", &boxed(b"meta", &meta.concat()));
    let path = dir.join("in.mp4");
    fs::write(&path, with(&bytes("av.mp4"), &words)).expect("write");
    let copy = |name, container| {
        let output = support::run(MediaOp::Remux {
            input: Input::new(&path, streams("av.mp4")),
            out: Output::new(dir.join(name), container),
        });
        output.expect("copied").path
    };
    let mp4 = copy("out.mp4", Container::Mp4);
    assert_eq!(names(&mp4), ["©nam"]);
    assert_eq!(text(&mp4, "©nam").as_deref(), Some("Zoë 東京"));
    let mkv = copy("out.mkv", Container::Mkv);
    assert_eq!(words_of(&mkv), [("TITLE".into(), "Zoë 東京".into())]);
}

#[test]
fn a_title_in_the_first_piece_goes_into_the_whole() {
    let dir = support::scratch("tags-joined");
    let piece = |name: &str| support::place(name, &dir).expect("place");
    let init = piece(support::INIT);
    let start = fs::read(&init).expect("read");
    fs::write(&init, with(&start, &listed(&words().concat()))).expect("write");
    let output = support::run(MediaOp::JoinSegments {
        init: Some(init),
        segments: support::SEGMENTS.map(piece).to_vec(),
        streams: streams("av.mp4"),
        out: Output::new(dir.join("out.mp4"), Container::Mp4),
    });
    let output = output.expect("joined");
    assert_eq!(names(&output.path), ["©nam", "©ART", "covr"]);
}

#[test]
fn a_title_and_the_note_of_gapless_playing_share_a_list() {
    let dir = support::scratch("tags-noted");
    let m4a = Container::M4a;
    let noted = tagged(&dir, "noted.m4a", &bytes("noted.m4a"), titled("t"), None);
    let noted = noted.expect("tagged").path;
    let output = support::run(MediaOp::Remux {
        input: Input::new(&noted, vec![aac(m4a)]),
        out: Output::new(dir.join("copy.m4a"), m4a),
    });
    let output = output.expect("copied").path;
    assert_eq!(names(&output), ["iTunSMPB", "©nam"]);
    let note = |path: &Path| items(path).into_iter().find(|item| item.0 == "iTunSMPB");
    assert_eq!(note(&output), note(&noted));
}

#[test]
fn a_broken_list_in_an_input_costs_nothing_but_the_tags() {
    let dir = support::scratch("tags-broken-input");
    let cut = item(b"\xA9ART", "someone");
    let many = item(b"\xA9nam", "t").repeat(100_000);
    for list in [&cut[..cut.len() - 1], &many, b"\xFF\xFF\xFF\xFF\xA9nam"] {
        let path = dir.join("in.mp4");
        fs::write(&path, with(&bytes("av.mp4"), &listed(list))).expect("write");
        let output = support::run(MediaOp::Remux {
            input: Input::new(&path, streams("av.mp4")),
            out: Output::new(dir.join("out.mp4"), Container::Mp4),
        });
        let output = output.expect("copied").path;
        assert_eq!(items(&output), []);
        assert_eq!(read(&output).expect("read").tracks.len(), 2);
    }
}

/// An element with the words of a WebM: names and values.
fn elements(words: &[(&str, &str)]) -> Vec<u8> {
    let (mut tag, mut out) = (Vec::new(), Vec::new());
    for (name, text) in words {
        let mut simple = Vec::new();
        put_bytes(&mut simple, 0x45A3, name.as_bytes());
        put_bytes(&mut simple, 0x4487, text.as_bytes());
        put_master(&mut tag, 0x67C8, &simple);
    }
    put_master(&mut out, 0x7373, &tag);
    out
}

/// The same read from a file.
fn words_of(path: &Path) -> Vec<(String, String)> {
    let segment = Segment::of(&fs::read(path).expect("read"));
    let tags = segment.parts.iter().filter(|(id, _)| *id == ids::TAGS);
    let inside = |bytes: &[u8], wanted: u32| -> Vec<Vec<u8>> {
        let parts = Children::new(bytes).map(|part| part.expect("whole"));
        let parts = parts.filter(|part| part.id == wanted);
        parts.map(|part| part.data.to_vec()).collect()
    };
    let text = |bytes: &[u8], id| {
        let found = inside(bytes, id).pop().expect("there");
        String::from_utf8(found).expect("text")
    };
    tags.flat_map(|(_, tags)| inside(tags, 0x7373))
        .flat_map(|tag| inside(&tag, 0x67C8))
        .map(|simple| (text(&simple, 0x45A3), text(&simple, 0x4487)))
        .collect()
}

fn in_webm() -> Vec<StreamDesc> {
    let webm = Container::WebM;
    vec![
        StreamDesc::video(VideoCodec::Vp9).in_container(webm),
        StreamDesc::audio(AudioCodec::Opus).in_container(webm),
    ]
}

#[test]
fn words_in_a_webm_go_into_webm_and_mkv() {
    let dir = support::scratch("tags-webm");
    let long = "é ".repeat(40_000);
    let words = [("TITLE", "Zoë 東京"), ("ARTIST", "A"), ("COMMENT", &long)];
    let segment = Segment::fixture("webm/av.webm");
    let media = segment.parts.iter().position(|(id, _)| *id == ids::CLUSTER);
    // In front of the media, and behind it, where some programs have them.
    for place in [media.expect("media"), segment.parts.len()] {
        let mut segment = segment.clone();
        segment.parts.insert(place, (ids::TAGS, elements(&words)));
        let mut inside = Vec::new();
        for (id, contents) in &segment.parts {
            if matches!(*id, ids::INFO | ids::TRACKS | ids::CLUSTER | ids::TAGS) {
                put_bytes(&mut inside, *id, contents);
            }
        }
        let start = segment.init().len();
        let head = segment.init();
        let head = &head[..start - inside_of(&segment)];
        let path = dir.join("in.webm");
        fs::write(&path, [head, &inside].concat()).expect("write");
        let before = webm::read(&path);
        for out in [Container::WebM, Container::Mkv] {
            let output = support::run(MediaOp::Remux {
                input: Input::new(&path, in_webm()),
                out: Output::new(dir.join("out"), out),
            });
            let output = output.expect("copied").path;
            let got = words_of(&output);
            let got: Vec<_> = got.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            assert_eq!(got, words);
            let after = webm::read(&output);
            assert_eq!(after.len(), before.len());
            for (after, before) in after.iter().zip(&before) {
                assert_eq!(after.blocks.len(), before.blocks.len());
            }
        }
    }
}

/// How long the description and the unit of the times of a segment are.
fn inside_of(segment: &Segment) -> usize {
    let mut inside = Vec::new();
    for (id, contents) in &segment.parts {
        if matches!(*id, ids::INFO | ids::TRACKS) {
            put_bytes(&mut inside, *id, contents);
        }
    }
    inside.len()
}

#[test]
fn a_title_goes_from_an_mp4_into_an_mkv() {
    let dir = support::scratch("tags-mkv");
    let whole = worded(&dir, "av.mp4", &words());
    let output = support::run(MediaOp::Remux {
        input: Input::new(&whole, streams("av.mp4")),
        out: Output::new(dir.join("out.mkv"), Container::Mkv),
    });
    let words = words_of(&output.expect("copied").path);
    let expected = [("TITLE", "Zoë 東京"), ("ARTIST", "someone")];
    assert_eq!(words, expected.map(|(a, b)| (a.into(), b.into())));
}

/// Files whose words were changed at random places. Each is refused in words, or
/// gives a file with the new title; and a copy of it gives one as well.
#[test]
fn words_with_damage_in_them_never_cost_more_than_the_file() {
    let dir = support::scratch("tags-random");
    let mut dice = Dice(0x7A65);
    let words = with(&bytes("aac.m4a"), &listed(&words().concat()));
    let path = dir.join("in.mp3");
    as_mp3(&fixture("aac.m4a"), &path);
    tag_mp3(&path, all(), Some(fixture("cover.png"))).expect("tagged");
    let sound = fs::read(&path).expect("read");
    let mp4 = Container::M4a;
    for (name, whole, from, container) in [
        ("in.m4a", &words, words.len() - 900, mp4),
        ("front.m4a", &front(&words, Some(50), false), 0, mp4),
        ("in.mp3", &sound, 0, Container::Mp3),
    ] {
        for round in 0..400 {
            let mut bytes = whole.clone();
            let near = (bytes.len() - from).min(1500);
            for _ in 0..=dice.below(3) {
                bytes[from + dice.below(near)] = u8::try_from(dice.below(256)).expect("a byte");
            }
            let path = dir.join(name);
            fs::write(&path, &bytes).expect("write");
            let input = match container {
                Container::Mp3 => Input::new(&path, vec![mp3()]),
                _ => Input::new(&path, vec![aac(container)]),
            };
            let out = Output::new(dir.join("out"), container);
            for op in [
                MediaOp::Tag {
                    input: input.clone(),
                    out: out.clone(),
                    tags: titled("t"),
                    cover: None,
                },
                MediaOp::ExtractAudio {
                    input,
                    out,
                    convert: None,
                },
            ] {
                let is_tag = matches!(op, MediaOp::Tag { .. });
                match support::run(op) {
                    Ok(output) if is_tag && container == mp4 => {
                        // Another item may still be broken in itself.
                        assert!(
                            support::mentions(&output.path, &item(b"\xA9nam", "t")),
                            "{name}, round {round}"
                        );
                    }
                    Ok(_)
                    | Err(MediaError::InputUnreadable { .. } | MediaError::InputUnfit { .. }) => {}
                    Err(other) => panic!("{name}, round {round}: {other:?}"),
                }
            }
        }
    }
}

/// The sound of a fixture as an MP3, with its own words if it has some.
fn as_mp3(input: &Path, out: &Path) {
    let op = MediaOp::ExtractAudio {
        input: Input::new(input, vec![aac(Container::M4a)]),
        out: Output::new(out, Container::Mp3),
        convert: Some(AudioTarget::new(AudioCodec::Mp3)),
    };
    support::run(op).expect("converted");
}

fn tag_mp3(path: &Path, tags: Tags, cover: Option<PathBuf>) -> Result<PathBuf, MediaError> {
    let op = MediaOp::Tag {
        input: Input::new(path, vec![mp3()]),
        out: Output::new(path, Container::Mp3),
        tags,
        cover,
    };
    support::run(op).map(|output| output.path)
}

/// Text in UTF-16 as it is in a tag.
fn wide(text: &str) -> Vec<u8> {
    let units = text.encode_utf16().flat_map(u16::to_le_bytes);
    [b"\xFF\xFE".to_vec(), units.collect()].concat()
}

#[test]
fn a_title_in_an_m4a_goes_into_the_mp3_made_from_it() {
    let dir = support::scratch("tags-into-mp3");
    let input = worded(&dir, "aac.m4a", &words());
    let (with, without) = (dir.join("with.mp3"), dir.join("without.mp3"));
    as_mp3(&input, &with);
    as_mp3(&fixture("aac.m4a"), &without);
    let (got, bare) = (id3(&with), id3(&without));
    let value = |name: &str| got.iter().find(|(other, _)| other == name);
    let title = text(&input, "©nam").expect("a title");
    let (_, said) = value("TIT2").expect("a title");
    assert!(
        *said == [b"\x01", &wide(&title)[..]].concat()
            || *said == [b"\0", title.as_bytes()].concat()
    );
    // The note for gapless playing is there as well, and the sound is the same.
    assert_eq!(bare.len(), 1);
    assert!(got.contains(&bare[0]), "{got:?}");
    assert_eq!(Mp3::frames(&with), Mp3::frames(&without));
    assert_eq!(Mp3::length(&with), Mp3::length(&without));
}

#[test]
fn a_finished_mp3_gets_words_and_a_cover_and_keeps_the_rest() {
    let dir = support::scratch("tags-mp3");
    let path = dir.join("in.mp3");
    as_mp3(&fixture("aac.m4a"), &path);
    let (frames, note) = (Mp3::frames(&path), id3(&path).remove(0));
    for (cover, kind) in [("cover.jpg", "image/jpeg"), ("cover.png", "image/png")] {
        tag_mp3(&path, all(), Some(fixture(cover))).expect("tagged");
        let got = id3(&path);
        let names: Vec<&str> = got.iter().map(|(name, _)| name.as_str()).collect();
        let want = [
            "COMM", "TIT2", "TPE1", "TALB", "TYER", "TDAT", "COMM", "APIC",
        ];
        // A second time replaces and does not double.
        assert_eq!(names, want);
        assert_eq!(got[0], note);
        let title = all().title.expect("a title");
        assert_eq!(got[1].1, [b"\x01", &wide(&title)[..]].concat());
        assert_eq!(
            (&got[4].1[..], &got[5].1[..]),
            (&b"\x002024"[..], &b"\x001705"[..])
        );
        let head = format!("\0{kind}\0\x03\0");
        assert_eq!(got[7].1, [head.as_bytes(), &bytes(cover)].concat());
        assert_eq!(Mp3::frames(&path), frames);
    }
    // One word is taken away, and the cover stays.
    let mut less = titled("plain");
    less.comment = Some(String::new());
    tag_mp3(&path, less, None).expect("tagged");
    let got = id3(&path);
    let names: Vec<&str> = got.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        ["COMM", "TPE1", "TALB", "TYER", "TDAT", "APIC", "TIT2"]
    );
    assert_eq!(got[6].1, b"\0plain");
    assert_eq!(support::listing(&dir), ["in.mp3"]);
}

#[test]
fn the_tags_of_other_programs_are_changed_or_left_alone() {
    let dir = support::scratch("tags-mp3-others");
    let path = dir.join("in.mp3");
    as_mp3(&fixture("aac.m4a"), &path);
    let whole = fs::read(&path).expect("read");
    let size = usize::from(whole[9]) + usize::from(whole[8]) * 128 + 10;
    let sound = &whole[size..];
    let run = |front: &[u8], behind: &[u8]| {
        fs::write(&path, [front, sound, behind].concat()).expect("write");
        tag_mp3(&path, titled("Zoë"), None).map(|_| id3(&path))
    };
    let title = || ("TIT2".to_owned(), [b"\x01", &wide("Zoë")[..]].concat());

    // None at all, and the old kind at the end.
    assert_eq!(run(b"", b"").expect("tagged"), [title()]);
    let mut end = [b"TAG".to_vec(), vec![0; 125]].concat();
    end[3..6].copy_from_slice(b"old");
    end[33..36].copy_from_slice(b"she");
    end[127] = 17;
    let got = run(b"", &end).expect("tagged");
    let old = |name: &str, value: &[u8]| (name.to_owned(), value.to_vec());
    assert_eq!(
        got,
        [old("TPE1", b"\0she"), old("TCON", b"\0(17)"), title()]
    );
    assert!(
        fs::read(&path)
            .expect("read")
            .ends_with(&sound[sound.len() - 99..])
    );

    // Both: what only the old kind says is not lost with it.
    let both = b"ID3\x03\0\0\0\0\0\x0CTSSE\0\0\0\x02\0\0\0x";
    let got = run(both, &end).expect("tagged");
    assert_eq!(
        got,
        [
            old("TSSE", b"\0x"),
            old("TPE1", b"\0she"),
            old("TCON", b"\0(17)"),
            title()
        ]
    );

    // The newer version keeps its own way to write.
    let newer = b"ID3\x04\0\0\0\0\0\x18TPE1\0\0\0\x04\0\0\x03she\0\0\0\0\0\0\0\0\0\0";
    let got = run(newer, b"").expect("tagged");
    assert_eq!(
        got,
        [old("TPE1", b"\x03she"), old("TIT2", "\u{3}Zoë".as_bytes())]
    );

    // A picture whose size is written like one of the version before.
    let picture = [b"\0image/png\0\x03\0", &[7; 307][..]].concat();
    let frame = [b"APIC\0\0\x01\x40\0\0", &picture[..], &newer[10..]].concat();
    let length = [
        u8::try_from(frame.len() >> 7),
        u8::try_from(frame.len() & 127),
    ];
    let length = length.map(|byte| byte.expect("a byte"));
    let got = run(&[b"ID3\x04\0\0\0\0", &length[..], &frame].concat(), b"");
    assert_eq!(
        got.expect("tagged"),
        [
            ("APIC".to_owned(), picture),
            old("TPE1", b"\x03she"),
            old("TIT2", "\u{3}Zoë".as_bytes())
        ]
    );

    // Those that are written in ways not known here.
    let older = b"ID3\x02\0\0\0\0\0\x0ATT2\0\0\x04\0old";
    let packed = b"ID3\x03\0\x80\0\0\0\x0ATIT2\0\0\0\0\0\0";
    for front in [&older[..], packed, &[&newer[..], newer].concat()] {
        let error = run(front, b"").expect_err("refused");
        assert!(matches!(error, MediaError::InputUnfit { .. }), "{error}");
        assert!(fs::read(&path).expect("read").starts_with(front));
    }

    // And what is no MP3.
    fs::write(&path, b"<html>Not found</html>").expect("write");
    let error = tag_mp3(&path, titled("t"), None).expect_err("refused");
    assert!(
        matches!(error, MediaError::InputUnreadable { .. }),
        "{error}"
    );
}

mod ffmpeg {
    use std::process::Command;

    use super::*;
    use support::ffmpeg::program;

    /// What a program writes, which finds no error. It warns of every cover that
    /// it has no time scale, of those in ffmpeg's own files as well.
    fn said(name: &str, args: &[&str], path: &Path) -> String {
        let output = Command::new(program(name))
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(args)
            .output()
            .expect("run it");
        let words = String::from_utf8_lossy(&output.stderr);
        assert!(words.is_empty(), "{}: {words}", path.display());
        String::from_utf8(output.stdout).expect("text")
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn ffprobe_reads_the_words_and_the_cover_and_ffmpeg_the_media() {
        let dir = support::scratch("tags-ffprobe");
        for (name, before) in layouts() {
            for (cover, codec) in [("cover.jpg", "mjpeg"), ("cover.png", "png")] {
                let output = tagged(&dir, name, &before, all(), Some(fixture(cover)));
                let path = output.expect("tagged").path;
                let words = said(
                    "ffprobe",
                    &["-show_entries", "format_tags", "-of", "default=nw=1"],
                    &path,
                );
                let tags = all();
                let comment = Some("two\nlines: عربي".to_owned());
                for (key, value) in [
                    ("title", tags.title),
                    ("artist", tags.artist),
                    ("album", tags.album),
                    ("date", tags.date),
                    ("comment", comment),
                ] {
                    let line = format!("TAG:{key}={}\n", value.expect("a value"));
                    assert!(words.contains(&line), "{name}: no {line:?} in {words}");
                }
                let pictures = said(
                    "ffprobe",
                    &[
                        "-show_entries",
                        "stream=codec_name:stream_disposition=attached_pic",
                        "-of",
                        "csv=p=0",
                    ],
                    &path,
                );
                let pictures: Vec<_> = pictures
                    .lines()
                    .filter(|line| line.ends_with(",1"))
                    .collect();
                assert_eq!(pictures, [format!("{codec},1")], "{name}");

                // Every stream but the cover, decoded, is the same as before.
                let media = ["-map", "0:a", "-map", "0:V?", "-f", "streamhash", "-"];
                assert_eq!(
                    said("ffmpeg", &media, &path),
                    said("ffmpeg", &media, &dir.join(name)),
                    "{name}"
                );
            }
        }
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn words_that_ffmpeg_wrote_under_long_names_go_into_the_copy() {
        let dir = support::scratch("tags-ffmpeg-keys");
        let path = dir.join("in.mp4");
        let input = fixture("av.mp4");
        let mut args = vec!["-c", "copy", "-movflags", "use_metadata_tags"];
        args.extend(["-metadata", "title=Zoë", "-metadata", "artist=someone"]);
        args.extend(["-metadata", "date=2024-05-17", "-metadata", "comment=words"]);
        args.push(path.to_str().expect("a plain path"));
        said("ffmpeg", &args, &input);
        let output = support::run(MediaOp::Remux {
            input: Input::new(&path, streams("av.mp4")),
            out: Output::new(dir.join("out.mp4"), Container::Mp4),
        });
        let output = output.expect("copied").path;
        for (name, value) in [
            ("©nam", "Zoë"),
            ("©ART", "someone"),
            ("©day", "2024-05-17"),
            ("©cmt", "words"),
        ] {
            assert_eq!(text(&output, name).as_deref(), Some(value));
        }
    }

    #[test]
    #[ignore = "needs ffmpeg and ffprobe"]
    fn ffprobe_reads_the_words_and_the_cover_of_an_mp3() {
        let dir = support::scratch("tags-ffprobe-mp3");
        let path = dir.join("in.mp3");
        as_mp3(&fixture("aac.m4a"), &path);
        let sound = ["-map", "0:a", "-f", "streamhash", "-"];
        let before = said("ffmpeg", &sound, &path);
        tag_mp3(&path, all(), Some(fixture("cover.png"))).expect("tagged");
        let args = [
            "-show_entries",
            "format_tags:stream=codec_name",
            "-of",
            "default=nw=1",
        ];
        let words = said("ffprobe", &args, &path);
        for line in [
            "codec_name=mp3",
            "codec_name=png",
            "TAG:title=Éléonore & 東京 \"live\" 🎬",
            "TAG:artist=Björk Guðmundsdóttir",
            "TAG:album=Αθήνα / Київ",
            "TAG:date=2024-05-17",
            "TAG:comment=two\nlines: عربي",
        ] {
            assert!(
                words.contains(&format!("{line}\n")),
                "no {line:?} in {words}"
            );
        }
        assert_eq!(said("ffmpeg", &sound, &path), before);
    }
}
