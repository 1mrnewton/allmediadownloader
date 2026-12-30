//! Streams from real encoders, with pictures that stand for long and clocks
//! that start anew.
//!
//! An encoder looks ahead: it has read many pictures before it gives out the
//! first. When pictures are few, that is many seconds, and the sound of all of
//! them is written before the first picture is. With pictures that are stored
//! in another order than they are shown in, the first is also decoded one or
//! two whole picture lengths before it is shown. Both are made here with
//! ffmpeg, so those tests are ignored by default:
//!
//! ```text
//! cargo test -p allmedia-media-cutlass --test encoded -- --ignored
//! ```

mod support;

use std::{
    collections::BTreeMap,
    fs,
    sync::atomic::{AtomicUsize, Ordering},
};

use support::{
    Movie,
    ffmpeg::made,
    read,
    ts::{self, Pieces},
};

const ONE_PACKET: f64 = 1024.0 / 44_100.0;

/// The encoders: a name, and what ffmpeg is told.
const ENCODERS: [(&str, &str); 4] = [
    ("x264-0", "-c:v libx264 -bf 0"),
    ("x264-2", "-c:v libx264 -bf 2"),
    ("x264-3", "-c:v libx264"),
    ("x265", "-c:v libx265 -x265-params log-level=error"),
];

/// Encodes the pictures of a test source that `which` picks, with sound until
/// `seconds`.
fn encoded(name: &str, encoder: &str, rate: &str, which: &str, seconds: f64) -> Pieces {
    // The tests make some of the same clips, side by side.
    static MADE: AtomicUsize = AtomicUsize::new(0);
    let number = MADE.fetch_add(1, Ordering::Relaxed);
    let dir = support::scratch(&format!("encoded-{name}-{number}"));
    made(
        &format!(
            "-f lavfi -i testsrc2=size=64x48:rate={rate},select='{which}' \
             -f lavfi -i sine=frequency=440:sample_rate=44100 -t {seconds} \
             -fps_mode passthrough {encoder} -pix_fmt yuv420p -c:a aac \
             -f hls -hls_time 6 -hls_playlist_type vod"
        ),
        &dir.join("list.m3u8"),
    );
    let pieces = (0..).map(|number| dir.join(format!("list{number}.ts")));
    let pieces = pieces.map_while(|piece| fs::read(piece).ok()).collect();
    fs::remove_dir_all(&dir).expect("clean up");
    Pieces(pieces)
}

fn slides(encoder: usize, every: u32, count: u32) -> Pieces {
    let (name, how) = ENCODERS[encoder];
    encoded(
        &format!("slides-{name}-{every}-{count}"),
        how,
        &format!("1/{every}"),
        "1",
        f64::from(every * count),
    )
}

fn moving(encoder: usize, seconds: f64) -> Pieces {
    let (name, how) = ENCODERS[encoder];
    encoded(&format!("moving-{name}-{seconds}"), how, "25", "1", seconds)
}

fn still_first(encoder: usize, still: f64, pictures: u32) -> Pieces {
    let (name, how) = ENCODERS[encoder];
    encoded(
        &format!("still-{name}-{still}-{pictures}"),
        how,
        "25",
        &format!("eq(n,0)+gte(t,{still}-0.001)"),
        still + f64::from(pictures) / 25.0,
    )
}

/// The clip with its clock moved by so many seconds.
fn at(clip: &Pieces, seconds: f64) -> Pieces {
    let mut clip = clip.clone();
    clip.retime(|_, time| time + (seconds * ts::SECOND as f64) as i64);
    clip
}

/// Joins clips and says what is wrong with the result, if anything is.
fn wrong(name: &str, clips: &[Pieces], most: f64) -> Option<String> {
    let dir = support::scratch(&format!("encoded-join-{name}"));
    let all = Pieces(clips.iter().flat_map(|clip| clip.0.clone()).collect());
    let output = match all.join(&dir) {
        Ok(output) => output,
        Err(error) => return Some(error.to_string()),
    };
    let got = read(&output.path).expect("read back");
    fs::remove_dir_all(&dir).expect("clean up");
    wrong_in(&got, clips, most)
}

/// What is wrong with clips after a join, if anything is: samples that are
/// missing or too many, the furthest a picture is from its sound, and what lies
/// between two clips when that is more than so many seconds.
fn wrong_in(got: &Movie, clips: &[Pieces], most: f64) -> Option<String> {
    let (pictures, sound) = (got.video().shown(), got.audio().shown());
    for (what, there, of) in [
        ("pictures", pictures.len(), ts::PICTURE),
        ("packets of sound", sound.len(), ts::SOUND),
    ] {
        let due: usize = match of {
            ts::PICTURE => clips.iter().map(|clip| clip.shown(of).len()).sum(),
            _ => clips.iter().map(Pieces::sounds).sum(),
        };
        if there != due {
            return Some(format!("there are {there} {what} and not {due}"));
        }
    }
    let (mut pictures, mut sound) = (&pictures[..], &sound[..]);
    let mut ended = 0.0;
    let (mut furthest, mut longest) = (0f64, 0f64);
    for clip in clips {
        let shown = clip.shown(ts::PICTURE);
        let (mine, after) = pictures.split_at(shown.len());
        let (heard, later) = sound.split_at(clip.sounds());
        (pictures, sound) = (after, later);
        for (number, at) in heard.iter().enumerate() {
            let due = heard[0] + number as f64 * ONE_PACKET;
            furthest = furthest.max((at - due).abs());
        }
        // Without sound the first picture is the measure.
        let starts = clip.shown(ts::SOUND).first().copied().zip(heard.first());
        let starts = starts.or(shown.first().copied().zip(mine.first()));
        let Some((due, start)) = starts else {
            continue;
        };
        for (got, want) in mine.iter().zip(&shown) {
            let want = (want - due) as f64 / ts::SECOND as f64;
            let off = got - start - want;
            if off.abs() > furthest.abs() {
                furthest = off;
            }
        }
        let first = mine.iter().copied().fold(*start, f64::min);
        longest = longest.max(first - ended);
        let last = mine.iter().copied().fold(0.0, f64::max);
        ended = heard
            .last()
            .map_or(last, |heard| last.max(heard + ONE_PACKET));
    }
    (furthest.abs() > 0.1 || longest > most)
        .then(|| format!("off by {furthest:.2}, {longest:.2} s of nothing"))
}

/// Tries cases and says at the end which of them are wrong.
fn all_right(cases: impl IntoIterator<Item = (String, Vec<Pieces>)>) {
    all_in_step(cases, 0.3);
}

/// The same where so many seconds may lie between the sound of two clips.
fn all_in_step(cases: impl IntoIterator<Item = (String, Vec<Pieces>)>, most: f64) {
    let mut count = 0;
    let mut bad = BTreeMap::new();
    for (name, clips) in cases {
        count += 1;
        if let Some(wrong) = wrong(&name, &clips, most) {
            bad.insert(name, wrong);
        }
    }
    assert!(bad.is_empty(), "{} of {count}: {bad:#?}", bad.len());
}

#[test]
#[ignore = "needs ffmpeg"]
fn few_pictures_whose_sound_is_written_long_before_them_stay_with_it() {
    let mut cases = Vec::new();
    for (encoder, (name, _)) in ENCODERS.iter().enumerate() {
        let before = moving(encoder, 6.0);
        for every in [10, 12, 15, 20, 30, 45] {
            for count in 1..=4 {
                let clip = slides(encoder, every, count);
                let name = format!("slides-{name}-{every}-{count}");
                cases.push((format!("{name}-alone"), vec![clip.clone()]));
                let whole = Pieces(vec![clip.whole()]);
                cases.push((format!("{name}-whole"), vec![whole]));
                let clips = vec![before.clone(), clip.clone()];
                cases.push((format!("{name}-after"), clips));
                let clips = vec![at(&clip, 600.0), before.clone()];
                cases.push((format!("{name}-before"), clips));
                let clips = vec![clip.clone(), before.clone(), clip];
                cases.push((format!("{name}-around"), clips));
            }
        }
        for still in [15.0, 20.0, 30.0, 45.0] {
            for count in 1..=10 {
                let clip = still_first(encoder, still, count);
                let name = format!("still-{name}-{still}-{count}");
                cases.push((format!("{name}-alone"), vec![clip.clone()]));
                cases.push((format!("{name}-after"), vec![before.clone(), clip]));
            }
        }
    }
    all_right(cases);
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_clip_of_an_encoder_that_starts_with_a_still_picture_is_in_step() {
    let mut cases = Vec::new();
    for (encoder, (name, _)) in ENCODERS.iter().enumerate() {
        for first in [6.0, 10.0, 15.0, 20.0] {
            let before = moving(encoder, first);
            for still in [11.0, 12.0, 15.0, 20.0, 25.0] {
                let clips = vec![before.clone(), still_first(encoder, still, 200)];
                cases.push((format!("{name}-{first}-{still}"), clips));
            }
        }
    }
    all_right(cases);
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_clock_that_goes_back_between_the_still_pictures_of_an_encoder_moves_none() {
    let mut cases = Vec::new();
    for (encoder, (name, _)) in ENCODERS.iter().enumerate() {
        for (every, count) in [(12, 6), (20, 3)] {
            let clip = slides(encoder, every, count);
            let length = f64::from(every * count);
            for back in 1..=60 {
                let clips = vec![
                    at(&clip, 100.0),
                    at(&clip, 100.0 + length - f64::from(back)),
                ];
                cases.push((format!("{name}-{every}-{back}"), clips));
            }
        }
    }
    all_right(cases);
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_piece_with_its_sound_in_one_packet_keeps_it() {
    let mut cases = Vec::new();
    for (encoder, (name, _)) in ENCODERS.iter().enumerate() {
        let long = moving(encoder, 14.0);
        // An encoder puts so little sound into one packet by itself.
        for seconds in [0.2, 0.4, 2.0, 4.0, 6.0] {
            let mut short = moving(encoder, seconds);
            short.gather_sound();
            for clock in [0.0, 50.0, 3000.0] {
                let short = at(&short, clock);
                let name = format!("{name}-{seconds}-{clock}");
                let clips = vec![short.clone(), long.clone()];
                cases.push((format!("{name}-before"), clips));
                let clips = vec![long.clone(), short.clone(), long.clone()];
                cases.push((format!("{name}-between"), clips));
                // A clock that jumps ahead by less than ten seconds leaves a
                // hole.
                if clock > 0.0 {
                    let clips = vec![long.clone(), short.clone(), at(&long, 14.0)];
                    cases.push((format!("{name}-into"), clips));
                }
                let clips = vec![short.clone(), short, long.clone()];
                cases.push((format!("{name}-twice"), clips));
            }
        }
    }
    all_right(cases);
}

/// The same with the fixtures' samples, which need no encoder.
fn paced(fixture: &str, pictures: &[f64], end: f64, long: f64, early: bool) -> Pieces {
    Pieces::led(fixture, pictures, end, 0.0, long, early)
}

#[test]
fn an_advert_after_the_first_piece_of_slides_moves_none_of_them() {
    // An encoder that looks far ahead puts all of the first sound, a little of it
    // or none into the first piece, and not always the same.
    let mut cases = Vec::new();
    for fixture in ["plain", "h264", "hevc"] {
        let moving = |seconds: f64| {
            let count = (seconds * 25.0).round() as u32;
            let pictures: Vec<f64> = (0..count).map(|at| f64::from(at) / 25.0).collect();
            paced(fixture, &pictures, seconds, 6.0, false)
        };
        let clips =
            |first: Pieces, length, clock| vec![first, at(&moving(length), clock), moving(6.0)];
        for (every, keys) in [(5, 1), (5, 2), (12, 1), (12, 2)] {
            for early in [false, true] {
                let pictures: Vec<f64> = (0..8).map(|at| f64::from(at * every)).collect();
                let long = f64::from(every * keys);
                let end = f64::from(every * 8);
                let mut first = paced(fixture, &pictures, end, long, early);
                first.0.truncate(1);
                let starts = first.shown(ts::SOUND).first().copied();
                for (heard, seconds) in [("all", 600.0), ("some", 0.1), ("none", 0.0)] {
                    let mut first = first.clone();
                    let until = starts.map(|start| start + (seconds * ts::SECOND as f64) as i64);
                    first.pack_sound(usize::MAX, |time| until.is_some_and(|until| time < until));
                    for (length, clock) in [(6.0, 100.0), (6.0, 400.0), (0.2, 100.0)] {
                        let name =
                            format!("{fixture}-{every}-{keys}-{early}-{heard}-{length}-{clock}");
                        cases.push((name, clips(first.clone(), length, clock)));
                    }
                }
            }
        }
    }
    all_in_step(cases, 13.0);
}

#[test]
fn samples_that_are_missing_are_wrong() {
    let clip = paced("h264", &[0.0, 0.04, 0.08, 0.12], 2.0, 6.0, false);
    assert_eq!(
        wrong("missing-none", std::slice::from_ref(&clip), 0.3),
        None
    );
    let dir = support::scratch("encoded-missing");
    let output = clip.join(&dir).expect("joined");
    let whole = read(&output.path).expect("read back");
    fs::remove_dir_all(&dir).expect("clean up");
    let clips = std::slice::from_ref(&clip);
    for (stream, what) in [(ts::PICTURE, "pictures"), (ts::SOUND, "packets of sound")] {
        for count in [1, 3] {
            let mut less = whole.clone();
            let mut tracks = less.tracks.iter_mut();
            let track = tracks.find(|track| track.is_video() == (stream == ts::PICTURE));
            let track = track.expect("a track");
            let left = track.samples.len() - count;
            track.samples.truncate(left);
            let want = format!("there are {left} {what} and not {}", left + count);
            assert_eq!(wrong_in(&less, clips, 0.3), Some(want));
        }
    }
    // Nor does one clip's sound stand for that of another.
    let twice = [clip.clone(), clip];
    assert!(wrong_in(&whole, &twice, 0.3).is_some());
}

/// When pictures and sound are shown after a join, from the last sound on.
fn joined(name: &str, pieces: &Pieces) -> Result<[Vec<f64>; 2], String> {
    let dir = support::scratch(&format!("encoded-wrong-{name}"));
    let output = pieces.join(&dir).map_err(|error| error.to_string())?;
    let got = read(&output.path).expect("read back");
    fs::remove_dir_all(&dir).expect("clean up");
    let all = [got.video().shown(), got.audio().shown()];
    let last = all[1].last().copied().unwrap_or(0.0);
    Ok(all.map(|times| times.iter().map(|time| time - last).collect()))
}

#[test]
#[ignore = "needs ffmpeg"]
fn a_wrong_time_of_the_first_picture_of_a_clock_moves_no_other() {
    let mut cases = Vec::new();
    for (encoder, (name, _)) in ENCODERS.iter().enumerate() {
        let clip = slides(encoder, 12, 6);
        cases.push((format!("slides-{name}-alone"), Pieces(Vec::new()), clip));
        for still in [11.0, 12.0, 20.0] {
            let clip = still_first(encoder, still, 100);
            for first in [6.0, 10.0, 20.0] {
                let name = format!("still-{name}-{first}-{still}");
                cases.push((name, moving(encoder, first), clip.clone()));
            }
        }
    }
    let mut count = 0;
    let mut bad = BTreeMap::new();
    for (name, before, clip) in cases {
        let from = [before.shown(ts::PICTURE).len(), before.sounds()];
        let whole = Pieces([before.0, clip.0].concat());
        let want = joined(&name, &whole).expect("join");
        for (at_show, bit) in (12..33).flat_map(|bit| [(true, bit), (false, bit)]) {
            let mut pieces = whole.clone();
            if !pieces.damage_time(ts::PICTURE, from[0], at_show, bit) {
                continue;
            }
            count += 1;
            let name = format!("{name}-{at_show}-{bit}");
            let got = match joined(&name, &pieces) {
                Ok(got) => got,
                Err(error) => {
                    bad.insert(name, error);
                    continue;
                }
            };
            // All but that picture.
            let off = |of: usize, from: usize| {
                let both = got[of].iter().zip(&want[of]).skip(from);
                both.map(|(got, want)| (got - want).abs())
                    .fold(0.0, f64::max)
            };
            let off = off(0, from[0] + 1).max(off(1, from[1]));
            if off > 0.1 {
                bad.insert(name, format!("off by {off:.2}"));
            }
        }
    }
    assert!(bad.is_empty(), "{} of {count}: {bad:#?}", bad.len());
}
