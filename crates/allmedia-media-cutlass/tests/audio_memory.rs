//! Two hours of sound take no more memory than two minutes.
//!
//! The process is asked for its size while it works, so this is the only
//! test in the file: another beside it would be measured too.
#![cfg(unix)]

mod support;

use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use allmedia_media::{AudioCodec, AudioTarget, Container, Input, MediaOp, Output};

use support::{
    aac,
    memory::most_in_use,
    sound::{Aac, FRAME, Mp3},
};

/// Few samples, so that a debug build is through with them in seconds. The
/// number of frames in a file is what memory could grow with.
const RATE: u32 = 8000;

/// By so much the longer runs may go over the shorter ones. The index of an
/// MP4 is read as a whole and needs a part of it; the rest is what the
/// allocator of the system does.
const MOST: usize = 16 << 20;

/// Writes a raw file with these frames over and over.
fn raw(sound: &Aac, seconds: usize, to: &Path) -> usize {
    let round = sound.raw();
    let rounds = (seconds * RATE as usize).div_ceil(sound.frames.len() * FRAME);
    let mut file = io::BufWriter::new(fs::File::create(to).expect("create"));
    for _ in 0..rounds {
        file.write_all(&round).expect("write");
    }
    file.flush().expect("flush");
    rounds * sound.frames.len()
}

#[test]
fn memory_does_not_grow_with_the_length_of_the_sound() {
    let dir = support::scratch("audio-memory");
    let sound = Aac::tones(RATE, 1, 4.0);
    let extract = |file: &Path, from, to: Container| {
        let out: PathBuf = file.with_extension(format!("out.{}", to.extension()));
        let op = MediaOp::ExtractAudio {
            input: Input::new(file, vec![aac(from)]),
            out: Output::new(&out, to),
            convert: (to == Container::Mp3).then(|| AudioTarget::new(AudioCodec::Mp3)),
        };
        let most = most_in_use(|| {
            support::run_long(op).expect("done");
        });
        (most, out)
    };
    // Every way through, one after the other. The first round has the
    // process take what it needs in any case.
    let round = |name: &str, seconds: usize| {
        let file = dir.join(format!("{name}.aac"));
        let frames = raw(&sound, seconds, &file);
        let (into_m4a, m4a) = extract(&file, Container::Aac, Container::M4a);
        let (into_raw, copy) = extract(&m4a, Container::M4a, Container::Aac);
        assert_eq!(
            fs::metadata(&copy).expect("the copy").len(),
            fs::metadata(&file).expect("the input").len()
        );
        let (into_mp3, mp3) = extract(&m4a, Container::M4a, Container::Mp3);
        let heard = Mp3::length(&mp3);
        assert_eq!(heard, u64::try_from(frames * FRAME).expect("small"));
        for file in [file, m4a, copy, mp3] {
            fs::remove_file(file).expect("remove");
        }
        [into_m4a, into_raw, into_mp3]
    };
    let short = round("short", 2 * 60);
    let long = round("long", 2 * 60 * 60);
    println!("at most in use, in bytes: {short:?}, then {long:?}");
    let most = short.into_iter().max().expect("three");
    for long in long {
        let grown = long.saturating_sub(most);
        assert!(grown < MOST, "grew by {grown} from {most} bytes");
    }
}
