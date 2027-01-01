//! Tags are written in little memory, whatever the file is.
//!
//! The process is asked for its size while it works, so this is the only
//! test in the file: another beside it would be measured too.
#![cfg(unix)]

mod support;

use std::{
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
};

use allmedia_media::{Container, Input, MediaError, MediaOp, Output, Tags};

use support::{
    aac, fixture, h264,
    memory::most_in_use,
    tags::{apart, front, item, listed, text, with},
};

/// By so much a run may go over the smallest: a cover of 16 MB is the most that
/// is ever held, and nothing here has one.
const MOST: usize = 16 << 20;

/// Tags a file, and returns what became of it and the most memory in use.
fn tag(path: &Path, cover: Option<PathBuf>) -> (Result<(), MediaError>, usize) {
    let out = path.with_extension("out");
    let mut tags = Tags::default();
    tags.title = Some("a title".into());
    let op = MediaOp::Tag {
        input: Input::new(path, vec![h264(Container::Mp4), aac(Container::Mp4)]),
        out: Output::new(&out, Container::Mp4),
        tags,
        cover,
    };
    let mut result = None;
    let most = most_in_use(|| result = Some(support::run(op)));
    let result = result.expect("run").map(|output| {
        assert_eq!(output.path, out);
        let size = |path: &Path| fs::metadata(path).expect("a file").len();
        assert!(size(&out) + (4 << 20) > size(path));
    });
    (result, most)
}

/// Makes a file longer by an empty box of so many bytes.
fn longer(path: &Path, by: u64) {
    let mut file = File::options().append(true).open(path).expect("open");
    let head = [b"\0\0\0\x01free", &by.to_be_bytes()[..]].concat();
    file.write_all(&head).expect("write");
    let len = file.metadata().expect("a length").len();
    file.set_len(len - 16 + by).expect("grow");
}

#[test]
fn tags_take_little_memory_whatever_the_file_is() {
    let dir = support::scratch("tags-memory");
    let bytes = fs::read(fixture("av.mp4")).expect("read");
    let small = dir.join("small.mp4");
    fs::write(&small, &bytes).expect("write");
    // The first run has the process take what it needs in any case.
    let (result, least) = tag(&small, None);
    result.expect("tagged");
    assert_eq!(
        text(&small.with_extension("out"), "©nam").as_deref(),
        Some("a title")
    );

    let check = |what: &str, path: &Path, cover: Option<PathBuf>, is_fine: bool| {
        let (result, most) = tag(path, cover);
        assert_eq!(result.is_ok(), is_fine, "{what}: {result:?}");
        let grown = most.saturating_sub(least);
        assert!(grown < MOST, "{what}: grew by {grown} from {least} bytes");
        let _ = fs::remove_file(path.with_extension("out"));
    };

    // 300 MB of a file, behind its description and with it in front.
    for (name, bytes) in [
        ("behind", bytes.clone()),
        ("front", front(&bytes, None, false)),
    ] {
        let long = dir.join("long.mp4");
        fs::write(&long, bytes).expect("write");
        longer(&long, 300 << 20);
        check(name, &long, None, true);
        fs::remove_file(long).expect("remove");
    }

    // The same of free space between the two, all of which the output has too.
    let space = 300usize << 20;
    let (before, media) = apart(&bytes, space, false);
    let long = dir.join("space.mp4");
    fs::write(&long, before).expect("write");
    longer(&long, u64::try_from(space).expect("fits"));
    let mut file = File::options().append(true).open(&long).expect("open");
    file.write_all(&media).expect("write");
    drop(file);
    check("free space", &long, None, true);
    fs::remove_file(long).expect("remove");

    // A cover of 100 MB.
    let cover = dir.join("cover.jpg");
    fs::write(&cover, b"\xFF\xD8\xFF\xE0").expect("write");
    let file = File::options().write(true).open(&cover).expect("open");
    file.set_len(100 << 20).expect("grow");
    check("a large cover", &small, Some(cover), false);

    // 100,000 items, and a list that says it has no end.
    let many = item(b"\xA9lyr", "").repeat(100_000);
    for (what, list) in [
        ("many items", &many[..]),
        ("no end", b"\xFF\xFF\xFF\xFFcovr"),
    ] {
        let path = dir.join("list.mp4");
        fs::write(&path, with(&bytes, &listed(list))).expect("write");
        check(what, &path, None, true);
    }

    // A description that says it has 4 GB.
    let mut endless = front(&bytes, None, false);
    let at = endless.windows(4).position(|four| four == b"moov");
    let at = at.expect("a moov") - 4;
    endless[at..at + 4].copy_from_slice(&[0xFF; 4]);
    let path = dir.join("endless.mp4");
    fs::write(&path, endless).expect("write");
    check("an endless size", &path, None, false);
}
