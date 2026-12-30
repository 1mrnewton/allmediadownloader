//! A long WebM file takes no more memory than a short one.
//!
//! The process is asked for its size while it works, so nothing may run
//! beside a test of this file: one is run by default, and the other, which
//! needs more than a gigabyte of disk for a moment, is ignored:
//!
//! ```text
//! cargo test -p allmedia-media-cutlass --test matroska_memory -- --ignored --nocapture
//! ```
#![cfg(unix)]

mod support;

use std::{
    fs::{self, File},
    io::{BufWriter, Write as _},
    path::Path,
};

use allmedia_media::{AudioCodec, Container, Input, MediaOp, Output, StreamDesc, VideoCodec};
use cutlass_matroska::{
    ebml::{put_bytes, put_master, put_uint},
    ids,
};

use support::{
    memory::most_in_use,
    webm::{Segment, read},
};

/// Writes a file like this fixture, of so many seconds, with `blocks` in each
/// of them that are filled up to `size` bytes.
fn long(fixture: &str, to: &Path, seconds: u64, blocks: u64, size: usize) {
    let packets = &read(&support::fixture(fixture))[0].blocks;
    let mut file = BufWriter::new(File::create(to).expect("create"));
    let init = Segment::fixture(fixture).init();
    file.write_all(&init).expect("write");
    for second in 0..seconds {
        let mut inside = Vec::new();
        put_uint(&mut inside, ids::TIMESTAMP, second * 1000);
        for number in 0..blocks {
            let packet = &packets[usize::try_from(number).expect("small") % packets.len()];
            let at = i16::try_from(number * 1000 / blocks).expect("small");
            let mut block = vec![0x81];
            block.extend(at.to_be_bytes());
            block.push(if number == 0 { 0x80 } else { 0 });
            block.extend(&packet.bytes);
            block.resize(size.max(block.len()), 0x55);
            put_bytes(&mut inside, ids::SIMPLE_BLOCK, &block);
        }
        let mut cluster = Vec::new();
        put_master(&mut cluster, ids::CLUSTER, &inside);
        file.write_all(&cluster).expect("write");
    }
    file.flush().expect("write");
}

/// Merges a picture of 3 MB a second with sound. Returns the size of the
/// result and the most memory that was in use.
fn merge(dir: &Path, seconds: u64) -> (u64, usize) {
    let (video, audio) = (dir.join("video.webm"), dir.join("audio.webm"));
    long("webm/vp9.webm", &video, seconds, 30, 100 << 10);
    long("webm/opus.webm", &audio, seconds, 50, 0);
    let (webm, out) = (Container::WebM, dir.join("out.webm"));
    let one = |codec: StreamDesc| vec![codec.in_container(webm)];
    let op = MediaOp::Merge {
        video: Input::new(&video, one(StreamDesc::video(VideoCodec::Vp9))),
        audio: vec![Input::new(&audio, one(StreamDesc::audio(AudioCodec::Opus)))],
        subtitles: vec![],
        out: Output::new(&out, webm),
    };
    let most = most_in_use(|| {
        support::run(op).expect("merged");
    });
    let size = fs::metadata(&out).expect("the output").len();
    for path in [video, audio, out] {
        fs::remove_file(path).expect("remove");
    }
    (size, most)
}

#[test]
fn memory_does_not_grow_with_the_length_of_a_file() {
    let dir = support::scratch("webm-memory");
    // The first run has the process take what it needs in any case.
    let (_, short) = merge(&dir, 8);
    let (size, long) = merge(&dir, 60);
    assert!(size > 170 << 20, "{size}");
    let grown = long.saturating_sub(short);
    assert!(grown < 16 << 20, "grew by {grown} from {short} bytes");
}

#[test]
#[ignore = "writes more than a gigabyte, and has to run alone"]
fn half_a_gigabyte_goes_through_in_little_memory() {
    let dir = support::scratch("webm-half-a-gigabyte");
    let before = support::memory::in_use();
    let (size, most) = merge(&dir, 180);
    println!(
        "{} MB merged with {} MB in use at most, {} MB of them before the start",
        size >> 20,
        most >> 20,
        before >> 20
    );
    assert!(size > 500 << 20, "{size}");
    assert!(most < 100 << 20, "{most}");
}
