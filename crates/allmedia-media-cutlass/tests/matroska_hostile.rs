//! Files that are cut, damaged or made of noise: each is taken or refused in
//! words, and none of them costs more than a little memory.
//!
//! The process is asked for its size meanwhile, so this is the only test in
//! the file.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
};

use allmedia_media::{
    AudioCodec, Container, Input, MediaBackend, MediaError, MediaOp, Output, StreamDesc, Support,
    VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;

use support::{
    aac, fixture, h264,
    memory::most_in_use,
    webm::{Segment, piece, read_bytes},
};

/// The same numbers each time.
struct Dice(u64);

impl Dice {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(end.max(1)).expect("small")).expect("small")
    }

    fn byte(&mut self) -> u8 {
        u8::try_from(self.below(256)).expect("a byte")
    }

    fn spoil(&mut self, bytes: &mut Vec<u8>, how: u64) {
        match how % 4 {
            // Cut.
            0 => bytes.truncate(self.below(bytes.len())),
            // A few bytes changed, more of them in the description.
            1 | 2 => {
                for _ in 0..=self.below(8) {
                    let end = [700, bytes.len()][self.below(2)];
                    let at = self.below(end.min(bytes.len()));
                    bytes[at] = self.byte();
                }
            }
            // Noise behind a start that is right.
            _ => {
                let start = [0, 4, 50][self.below(3)];
                bytes.truncate(start + self.below(3000));
                for byte in bytes.iter_mut().skip(start) {
                    *byte = self.byte();
                }
            }
        }
    }
}

/// Runs it on files that are bad, and says whether they were taken.
fn harmless(op: MediaOp, out: &Path, name: &str) -> bool {
    let spec = op.spec();
    assert_eq!(
        CutlassBackend::new().supports(&spec),
        Support::Yes,
        "{spec}"
    );
    match support::run(op) {
        Ok(_) => {
            let tracks = read_bytes(&fs::read(out).expect("read"));
            tracks.unwrap_or_else(|error| panic!("{name}: the output: {error}"));
            fs::remove_file(out).expect("remove");
            true
        }
        Err(
            MediaError::InputUnreadable { .. }
            | MediaError::InputUnfit { .. }
            | MediaError::Protected { .. },
        ) => false,
        Err(error) => panic!("{name}: {error:?}"),
    }
}

fn webm(codec: StreamDesc) -> StreamDesc {
    codec.in_container(Container::WebM)
}

#[test]
fn ten_thousand_bad_files_do_no_harm() {
    let dir = support::scratch("webm-hostile");
    let picture = |codec| webm(StreamDesc::video(codec));
    let sound = |codec| webm(StreamDesc::audio(codec));
    let (vp9, opus) = (picture(VideoCodec::Vp9), sound(AudioCodec::Opus));
    let mkv = vec![h264(Container::Mkv), aac(Container::Mkv)];
    let mp4 = vec![h264(Container::Mp4), aac(Container::Mp4)];
    let files: Vec<(&str, Vec<StreamDesc>)> = vec![
        ("webm/av.webm", vec![vp9.clone(), opus.clone()]),
        ("webm/av.mkv", mkv),
        ("webm/vp9.webm", vec![vp9.clone()]),
        ("webm/av1.webm", vec![picture(VideoCodec::Av1)]),
        ("webm/vorbis.webm", vec![sound(AudioCodec::Vorbis)]),
        ("webm/opus.webm", vec![opus.clone()]),
        ("av.mp4", mp4.clone()),
        ("rotated.mp4", mp4),
    ];
    let whole: Vec<Vec<u8>> = files
        .iter()
        .map(|(name, _)| fs::read(fixture(name)).expect("the fixture"))
        .collect();
    let stream = Segment::fixture("webm/av.webm");
    let mut pieces = vec![stream.init()];
    pieces.extend(stream.clusters().iter().map(|cluster| piece(cluster, 0)));
    let paths: Vec<PathBuf> = (0..pieces.len())
        .map(|number| dir.join(format!("piece{number}")))
        .collect();
    let (path, out) = (dir.join("in"), dir.join("out"));

    let mut taken = 0;
    let most = most_in_use(|| {
        for seed in 1..=10_000u64 {
            let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let which = dice.below(files.len() + 2);
            let took = if let Some((name, streams)) = files.get(which) {
                let mut bytes = whole[which].clone();
                dice.spoil(&mut bytes, seed);
                fs::write(&path, &bytes).expect("write");
                let op = MediaOp::Remux {
                    input: Input::new(&path, streams.clone()),
                    out: Output::new(&out, Container::Mkv),
                };
                harmless(op, &out, &format!("{seed} ({name})"))
            } else {
                // One piece of a stream, or the one before them all.
                let bad = dice.below(pieces.len());
                for (number, path) in paths.iter().enumerate() {
                    let mut bytes = pieces[number].clone();
                    if number == bad {
                        dice.spoil(&mut bytes, seed);
                    }
                    fs::write(path, &bytes).expect("write");
                }
                let op = MediaOp::JoinSegments {
                    init: Some(paths[0].clone()),
                    segments: paths[1..].to_vec(),
                    streams: vec![vp9.clone(), opus.clone()],
                    out: Output::new(&out, Container::WebM),
                };
                harmless(op, &out, &format!("{seed} (pieces)"))
            };
            taken += usize::from(took);
            let left = support::listing(&dir).into_iter();
            let mut left = left.filter(|name| name != "in" && !name.starts_with("piece"));
            assert_eq!(left.next(), None, "{seed}");
        }
    });
    assert!(taken > 500, "only {taken} were taken");
    println!("{taken} taken, {} MB in use at most", most >> 20);
    assert!(most < 200 << 20, "{most}");
}
