//! A long stream takes no more memory than a short one.
//!
//! The process is asked for its size while it works, so this is the only
//! test in the file: another beside it would be measured too.
#![cfg(unix)]

mod support;

use std::{
    fs,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

use allmedia_media::{Container, MediaOp, Output, StreamDesc, VideoCodec};

use support::{read, ts};

/// The memory of this process that is in use, in bytes.
fn in_use() -> usize {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("run ps");
    let kilobytes = String::from_utf8_lossy(&output.stdout);
    kilobytes.trim().parse::<usize>().expect("a number") * 1024
}

struct Over<'a>(&'a AtomicBool);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The most this process has in use while `work` runs.
fn most_in_use(work: impl FnOnce()) -> usize {
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            let mut most = 0;
            while !done.load(Ordering::SeqCst) {
                most = most.max(in_use());
                thread::sleep(Duration::from_millis(10));
            }
            most
        });
        // Also when the work panics, or the watcher would go on for ever.
        let over = Over(&done);
        work();
        drop(over);
        watcher.join().expect("watched")
    })
}

/// Size of the padding in each picture. Freed blocks of a megabyte are kept
/// by the allocator of some systems, which would be measured with the rest.
const PADDING: usize = 64 << 10;

/// Pictures in a piece.
const PICTURES: usize = 32;

#[test]
fn memory_does_not_grow_with_the_length_of_a_stream() {
    let dir = support::scratch("memory");
    // One key picture of the fixture with padding (a unit of
    // type 12, which decoders pass over), a few times in every piece.
    let origin = ts::origin("plain");
    let video = origin.video();
    let mut picture = Vec::new();
    let sets = &video.extradata;
    let sps_len = usize::from(u16::from_be_bytes([sets[6], sets[7]]));
    let (sps, rest) = sets[8..].split_at(sps_len);
    for unit in [&[9, 0xF0], sps, &rest[3..]] {
        picture.extend([0, 0, 0, 1]);
        picture.extend(unit);
    }
    for unit in ts::all_units(&video.samples[0].payload) {
        picture.extend([0, 0, 0, 1]);
        picture.extend(unit);
    }
    picture.extend([0, 0, 0, 1, 12]);
    picture.resize(picture.len() + PADDING, 0xFF);
    picture.push(0x80);

    let tables = [
        ts::programs(&[(1, 0x200)]),
        ts::program(0x200, 1, &[(ts::H264, ts::PICTURE)]),
    ]
    .concat();
    let join = |name: &str, pieces: usize| {
        let mut count = 0;
        let mut paths = Vec::new();
        for number in 0..pieces {
            let mut piece = tables.clone();
            for at in number * PICTURES..(number + 1) * PICTURES {
                let time = i64::try_from(at).expect("small") * 3600;
                let packet = ts::pes(0xE0, time, &picture);
                piece.extend(ts::packets(ts::PICTURE, &packet, &mut count));
            }
            let path = dir.join(format!("{name}-{number}.ts"));
            fs::write(&path, piece).expect("write");
            paths.push(path);
        }
        let op = MediaOp::JoinSegments {
            init: None,
            segments: paths.clone(),
            streams: vec![StreamDesc::video(VideoCodec::H264).in_container(Container::Ts)],
            out: Output::new(dir.join(format!("{name}.mp4")), Container::Mp4),
        };
        let most = most_in_use(|| {
            support::run(op).expect("joined");
        });
        for path in paths {
            fs::remove_file(path).expect("remove");
        }
        most
    };

    // The first run has the process take what it needs in any case.
    let short = join("short", 10);
    let long = join("long", 80);
    let size = fs::metadata(dir.join("long.mp4"))
        .expect("the output")
        .len();
    let pictures = u64::try_from(80 * PICTURES * PADDING).expect("small");
    assert!(size > pictures, "{size}");
    // 160 MB went through, and 20 before.
    let grown = long.saturating_sub(short);
    assert!(grown < 8 << 20, "grew by {grown} from {short} bytes");
    let written = read(&dir.join("short.mp4")).expect("read back");
    assert_eq!(written.video().samples.len(), 10 * PICTURES);
    fs::remove_file(dir.join("long.mp4")).expect("remove");
}
