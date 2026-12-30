//! Sound that is cut off, has other bits in it, or is none at all.
//!
//! What comes in is made from fixed seeds. A run has to come back with an
//! error and no file, or with a file that can be read.
//!
//! With ffprobe as the reader, which takes a process for every output:
//!
//! ```text
//! cargo test -p allmedia-media-cutlass --test audio_damage -- --ignored
//! ```

mod support;

use std::{fs, path::Path, process::Command};

use allmedia_media::{AudioCodec, AudioTarget, Container, Input, MediaError, MediaOp, Output};

use support::{
    aac,
    ffmpeg::program,
    fixture, listing, run, scratch,
    sound::{Aac, Dice, Mp3, unframed},
};

const INPUTS: u64 = 3000;

/// Spoils a file in one of several ways.
fn spoil(bytes: &mut Vec<u8>, dice: &mut Dice) {
    let len = bytes.len();
    match dice.below(6) {
        0 => bytes.truncate(dice.below(len)),
        1 => {
            for _ in 0..=dice.below(8) {
                bytes[dice.below(len)] ^= 1 << dice.below(8);
            }
        }
        // Many of them.
        2 => {
            for _ in 0..len / 50 {
                bytes[dice.below(len)] ^= 1 << dice.below(8);
            }
        }
        3 => {
            let from = dice.below(len);
            let to = (from + dice.below(600)).min(len);
            bytes[from..to].fill_with(|| dice.roll().to_le_bytes()[3]);
        }
        4 => {
            let from = dice.below(len);
            let to = (from + dice.below(600)).min(len);
            bytes.drain(from..to);
        }
        // Nothing but noise, behind the first bytes at most.
        _ => {
            let from = dice.below(2) * dice.below(200);
            bytes[from..].fill_with(|| dice.roll().to_le_bytes()[3]);
        }
    }
}

fn spoiled_inputs(test: &str, is_read: impl Fn(&Path, Container)) {
    let dir = scratch(test);
    let sound = Aac::tones(44_100, 2, 0.4);
    let file = dir.join("in");
    sound.m4a(sound.settings(2), true, &file);
    let m4a = fs::read(&file).expect("read");
    let made = run(MediaOp::ExtractAudio {
        input: Input::new(&file, vec![aac(Container::M4a)]),
        out: Output::new(dir.join("out"), Container::Mp3),
        convert: Some(AudioTarget::new(AudioCodec::Mp3)),
    })
    .expect("converted");
    let mp3 = fs::read(&made.path).expect("read");
    fs::remove_file(&made.path).expect("remove");
    let fragments = fs::read(fixture("aac.frag.m4a")).expect("read");
    let sources = [
        (Container::M4a, m4a),
        (Container::M4a, fragments),
        (Container::Ts, sound.ts()),
        (Container::Aac, sound.raw()),
        (Container::Mp3, mp3),
    ];

    let (mut good, mut bad) = ([0; 2], [0; 2]);
    for seed in 1..=INPUTS {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let (from, bytes) = &sources[dice.below(sources.len())];
        let mut bytes = bytes.clone();
        spoil(&mut bytes, &mut dice);
        fs::write(&file, &bytes).expect("write");
        let stream = match from {
            Container::Mp3 => support::sound::mp3(),
            from => aac(*from),
        };
        let to_mp3 = *from == Container::Mp3 || dice.below(2) == 0;
        let to = if to_mp3 {
            Container::Mp3
        } else {
            Container::Aac
        };
        let result = run(MediaOp::ExtractAudio {
            input: Input::new(&file, vec![stream]),
            out: Output::new(dir.join(format!("out.{}", to.extension())), to),
            convert: to_mp3.then(|| AudioTarget::new(AudioCodec::Mp3)),
        });
        match result {
            Ok(output) => {
                assert!(fs::metadata(&output.path).expect("the output").len() > 0);
                is_read(&output.path, to);
                fs::remove_file(&output.path).expect("remove");
                good[usize::from(to_mp3)] += 1;
            }
            Err(MediaError::InputUnreadable { .. } | MediaError::InputUnfit { .. }) => {
                bad[usize::from(to_mp3)] += 1;
            }
            // A panic in the work comes back as an error of the backend.
            Err(error) => panic!("seed {seed}, {from} to {to}: {error:?}"),
        }
        assert_eq!(listing(&dir), ["in"], "seed {seed}");
    }
    println!("raw AAC and MP3: {good:?} written, {bad:?} refused");
    assert!(good.into_iter().chain(bad).all(|count| count > 100));
}

#[test]
fn spoiled_sound_gives_an_error_or_a_file_that_can_be_read() {
    spoiled_inputs("audio-damage", |path, container| match container {
        // An MP3 that is copied keeps what is wrong with it.
        Container::Mp3 => assert!(!Mp3::frames(path).is_empty()),
        _ => {
            let bytes = fs::read(path).expect("read");
            assert!(!unframed(&bytes).is_empty());
        }
    });
}

#[test]
#[ignore = "needs ffprobe"]
fn ffprobe_takes_what_is_made_of_spoiled_sound() {
    let ffprobe = program("ffprobe");
    spoiled_inputs("audio-damage-ffprobe", |path, container| {
        let output = Command::new(&ffprobe)
            .args(["-v", "error", "-show_entries", "stream=codec_name"])
            .args(["-of", "csv=p=0"])
            .arg(path)
            .output()
            .expect("run ffprobe");
        let codec = String::from_utf8_lossy(&output.stdout);
        let wanted = if container == Container::Mp3 {
            "mp3"
        } else {
            "aac"
        };
        let words = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{words}");
        assert_eq!(codec.trim(), wanted, "{words}");
    });
}
