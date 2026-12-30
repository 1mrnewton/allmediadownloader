//! Raw AAC and MP3 out of Cutlass, read by ffmpeg and held against what
//! ffmpeg makes of the same.

mod support;

use std::{
    fs,
    future::Future,
    path::{Path, PathBuf},
    pin::pin,
    process::Command,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread,
};

use allmedia_media::{
    AudioCodec, AudioTarget, CancelToken, Container, Input, MediaBackend, MediaError, MediaOp,
    MediaOutput, MediaRouter, NoProgress, Output, StreamDesc, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;
use allmedia_media_ffmpeg::{FfmpegBackend, Status};
use allmedia_media_parity::audio::{
    BELOW_NOISE, BELOW_TONES, MP3_FRAME, Sound, WORSE, decode, frames, make,
};

use support::Folder;

/// A chord that swells, with a little noise, and another one beside it.
const TONES: &str = "0.2*sin(2*PI*(440*t+3*sin(5*t)))+0.1*sin(2*PI*1870*t)*sin(3*t)+0.05*sin(2*PI*5200*t)+0.01*(random(0)*2-1)";
const OTHER: &str =
    "0.25*sin(2*PI*(260*t+2*sin(4*t)))+0.08*sin(2*PI*3100*t)*sin(2*t)+0.01*(random(1)*2-1)";
const NOISE: &str = "0.2*(random(2)*2-1)";
const OTHER_NOISE: &str = "0.2*(random(3)*2-1)";

/// The work of a test: a folder, and the ffmpeg to make files with.
struct Bench {
    folder: Folder,
    ffmpeg: FfmpegBackend,
    program: PathBuf,
}

impl Bench {
    /// `None`, with a word about it, when there is no ffmpeg.
    fn new(name: &str) -> Option<Self> {
        let ffmpeg = support::ffmpeg();
        let Status::Ready(tool) = ffmpeg.status() else {
            println!("skipped: {}", ffmpeg.status());
            return None;
        };
        Some(Self {
            folder: Folder::new(&format!("audio-{name}")),
            program: tool.program.clone(),
            ffmpeg,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.0.join(name)
    }

    /// Three seconds and a bit of sound in a file, the way `with` says.
    fn sound(&self, channels: &[&str], rate: u32, with: &str, name: &str) -> PathBuf {
        let sound = channels.join("|").replace(' ', "");
        let to = self.path(name);
        let args = format!("-f lavfi -i aevalsrc=exprs={sound}:s={rate}:d=3.3 {with}");
        make(&self.program, &args, &to).expect("made");
        to
    }

    fn decode(&self, file: &Path) -> Sound {
        decode(&self.program, file).expect("decoded without a warning")
    }

    /// What both make of an operation, Cutlass first.
    fn both(&self, op: impl Fn(PathBuf) -> MediaOp, kind: &str) -> [PathBuf; 2] {
        let backends: [(&str, &dyn MediaBackend); 2] = [
            ("cutlass", &CutlassBackend::new()),
            ("ffmpeg", &self.ffmpeg),
        ];
        backends.map(|(name, backend)| {
            let out = self.path(&format!("{name}.{kind}"));
            let done = block_on(backend.run(op(out.clone()), &NoProgress, CancelToken::new()));
            done.unwrap_or_else(|error| panic!("{name}: {error}"));
            out
        })
    }
}

struct Unpark(thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut work = pin!(work);
    loop {
        if let Poll::Ready(done) = work.as_mut().poll(&mut context) {
            return done;
        }
        thread::park();
    }
}

fn aac(container: Container) -> Vec<StreamDesc> {
    vec![StreamDesc::audio(AudioCodec::Aac).in_container(container)]
}

fn to_raw(file: &Path, streams: Vec<StreamDesc>, out: PathBuf) -> MediaOp {
    MediaOp::ExtractAudio {
        input: Input::new(file, streams),
        out: Output::new(out, Container::Aac),
        convert: None,
    }
}

fn to_mp3(file: &Path, streams: Vec<StreamDesc>, kbps: Option<u32>, out: PathBuf) -> MediaOp {
    let target = AudioTarget::new(AudioCodec::Mp3);
    MediaOp::ExtractAudio {
        input: Input::new(file, streams),
        out: Output::new(out, Container::Mp3),
        convert: Some(kbps.map_or(target, |kbps| target.at_kbps(kbps))),
    }
}

#[test]
fn raw_aac_has_the_frames_of_its_input() {
    let Some(bench) = Bench::new("raw") else {
        return;
    };
    let picture = "-f lavfi -i testsrc=size=64x48:rate=25:duration=3.3 -c:v mpeg4 -c:a aac";
    let with_picture = |container| {
        let picture = StreamDesc::video(VideoCodec::H264).in_container(container);
        [vec![picture], aac(container)].concat()
    };
    let fragments = "-c:a aac -f mp4 -movflags +empty_moov+default_base_moof -frag_duration 500000";
    for (name, with, streams) in [
        ("plain.m4a", "-c:a aac", aac(Container::M4a)),
        ("fragments.mp4", fragments, aac(Container::Mp4)),
        ("sound.ts", "-c:a aac", aac(Container::Ts)),
        ("both.mp4", picture, with_picture(Container::Mp4)),
        ("raw.aac", "-c:a aac", aac(Container::Aac)),
    ] {
        let file = bench.sound(&[TONES, OTHER], 44_100, with, name);
        let made = bench.both(|out| to_raw(&file, streams.clone(), out), "aac");
        let wanted = frames(&bench.program, &file).expect("read");
        assert!(wanted.len() > 140, "{name}: {}", wanted.len());
        for made in made {
            let got = frames(&bench.program, &made).expect("read");
            assert_eq!(got, wanted, "{name}, {}", made.display());
            // Every frame is heard, the one an MP4 hides among them.
            let sound = bench.decode(&made);
            assert_eq!((sound.rate, sound.channels), (44_100, 2), "{name}");
            assert_eq!(sound.len(), wanted.len() * 1024, "{name}");
        }
    }
}

#[test]
fn mp3_sounds_like_its_input_and_is_as_long() {
    let Some(bench) = Bench::new("mp3") else {
        return;
    };
    let sounds = [
        ("tones", [TONES, OTHER], BELOW_TONES),
        ("noise", [NOISE, OTHER_NOISE], BELOW_NOISE),
    ];
    for rate in [44_100, 48_000] {
        for channels in [1, 2] {
            for (kind, sound, level) in sounds {
                let with = "-c:a aac -b:a 192k";
                let file = bench.sound(&sound[..channels], rate, with, "in.m4a");
                let wanted = bench.decode(&file);
                assert_eq!((wanted.rate, wanted.channels), (rate, channels));
                for kbps in [None, Some(192)] {
                    let streams = aac(Container::M4a);
                    let op = |out| to_mp3(&file, streams.clone(), kbps, out);
                    let [cutlass, ffmpeg] = bench.both(op, "mp3").map(|file| bench.decode(&file));
                    let what = format!("{kind}, {rate} Hz, {channels} channels, {kbps:?}");
                    for got in [&cutlass, &ffmpeg] {
                        assert_eq!((got.rate, got.channels), (rate, channels), "{what}");
                        let off = got.len().abs_diff(wanted.len());
                        assert!(off <= MP3_FRAME, "{what}: {off} samples");
                        assert_eq!(wanted.late(got, 1500), 0, "{what}");
                    }
                    let [ours, theirs] = [&cutlass, &ffmpeg].map(|got| wanted.error_below(got));
                    println!(
                        "{what}: the error is {ours:.1} dB below, ffmpeg's {theirs:.1}; {} samples of {}",
                        cutlass.len(),
                        wanted.len()
                    );
                    assert!(ours > level, "{what}: {ours:.1} dB");
                    assert!(
                        ours > theirs - WORSE,
                        "{what}: {ours:.1} and {theirs:.1} dB"
                    );
                }
            }
        }
    }
}

/// Apple's own encoder writes no edit list. A note says what it put before and
/// after the sound.
#[cfg(target_os = "macos")]
#[test]
fn an_m4a_of_apples_encoder_is_as_long_as_what_went_into_it() {
    let Some(bench) = Bench::new("note") else {
        return;
    };
    for rate in [44_100, 48_000] {
        let origin = bench.sound(&[TONES, OTHER], rate, "-c:a pcm_s16be", "in.caf");
        let file = bench.path("in.m4a");
        let done = Command::new("/usr/bin/afconvert")
            .args(["-f", "m4af", "-d", "aac", "-b", "128000"])
            .args([&origin, &file])
            .output()
            .expect("run afconvert");
        assert!(done.status.success(), "{done:?}");
        let bytes = fs::read(&file).expect("read");
        assert!(bytes.windows(8).any(|at| at == b"iTunSMPB"), "no note");

        let origin = bench.decode(&origin);
        let op = |out| to_mp3(&file, aac(Container::M4a), Some(192), out);
        let [cutlass, ffmpeg] = bench.both(op, "mp3").map(|file| bench.decode(&file));
        println!(
            "{rate} Hz: {} samples of {}, ffmpeg {}",
            cutlass.len(),
            origin.len(),
            ffmpeg.len()
        );
        assert_eq!(cutlass.len(), origin.len(), "{rate} Hz");
        for got in [&cutlass, &ffmpeg] {
            assert_eq!(origin.late(got, 3000), 0, "{rate} Hz");
        }
    }
}

/// A copy of such a file plays the same, by ffmpeg and by Apple's own reader, and
/// so does a copy of the copy. The same goes for one that ffmpeg made.
#[cfg(target_os = "macos")]
#[test]
fn a_copied_m4a_of_apples_encoder_plays_as_long() {
    let Some(bench) = Bench::new("copied-note") else {
        return;
    };
    // The line that has the samples to play and those around them.
    let told = |file: &Path| {
        let done = Command::new("/usr/bin/afinfo").arg(file).output();
        let said = String::from_utf8(done.expect("run afinfo").stdout).expect("text");
        let line = said.lines().find(|line| line.contains("valid frames"));
        line.map(str::to_owned).expect("a count")
    };
    let origin = bench.sound(&[TONES, OTHER], 44_100, "-c:a pcm_s16be", "in.caf");
    let file = bench.path("in.m4a");
    let done = Command::new("/usr/bin/afconvert")
        .args(["-f", "m4af", "-d", "aac", "-b", "128000"])
        .args([&origin, &file])
        .output()
        .expect("run afconvert");
    assert!(done.status.success(), "{done:?}");
    let edited = bench.sound(&[TONES, OTHER], 44_100, "-c:a aac", "edited.m4a");
    for (file, from) in [(file, "note"), (edited, "edit")] {
        println!("{from}: {}", told(&file));
        let mut last = file.clone();
        for (number, container) in [
            Container::M4a,
            Container::Mp4,
            Container::Mp4,
            Container::M4a,
        ]
        .into_iter()
        .enumerate()
        {
            let out = bench.path(&format!("{from}-{number}.{}", container.extension()));
            let op = MediaOp::Remux {
                input: Input::new(&last, aac(Container::M4a)),
                out: Output::new(&out, container),
            };
            let backend = CutlassBackend::new();
            block_on(backend.run(op, &NoProgress, CancelToken::new())).expect("copied");
            assert_eq!(told(&out), told(&file), "{from}, copy {number}");
            assert_eq!(bench.decode(&out).len(), bench.decode(&file).len());
            last = out;
        }
    }
}

/// What a run by the router comes to, and if the input is not fit for the
/// first backend, by a router without it. That is how `allmedia-assemble` goes
/// on.
fn first_and_next(
    router: &MediaRouter,
    op: &MediaOp,
    ffmpeg: &FfmpegBackend,
) -> (String, Result<MediaOutput, MediaError>) {
    let planned = router.plan(&op.spec()).expect("planned");
    assert_eq!(planned.name(), "cutlass");
    let first = block_on(router.run(op.clone(), &NoProgress, CancelToken::new()));
    let reason = match first {
        Err(MediaError::InputUnfit { reason, .. }) => reason,
        other => panic!("expected an input that is unfit: {other:?}"),
    };
    let rest = MediaRouter::new(vec![Arc::new(ffmpeg.clone())]);
    let next = block_on(rest.run(op.clone(), &NoProgress, CancelToken::new()));
    (reason, next)
}

#[test]
fn what_cutlass_does_not_convert_goes_on_to_ffmpeg() {
    let Some(bench) = Bench::new("refused") else {
        return;
    };
    let router = MediaRouter::new(vec![
        Arc::new(CutlassBackend::new()),
        Arc::new(bench.ffmpeg.clone()),
    ]);
    let six = [TONES, OTHER, TONES, NOISE, OTHER, TONES];
    let mut files = vec![(
        bench.sound(&six, 48_000, "-c:a aac -channel_layout 5.1", "six.m4a"),
        "6 channels",
    )];

    // Another kind of AAC in the settings: Main, which has all that LC has.
    let main = bench.sound(&[TONES], 44_100, "-c:a aac", "main.m4a");
    let mut bytes = fs::read(&main).expect("read");
    let settings = [0x05, 0x80, 0x80, 0x80, 0x05, 0x12, 0x08];
    let found = bytes.windows(7).position(|at| at == settings);
    bytes[found.expect("the settings") + 5] = 0x0A;
    fs::write(&main, bytes).expect("write");
    files.push((main, "main"));

    // Only Apple's encoder makes HE-AAC, of those ffmpeg may come with.
    let sound = format!(
        "-f lavfi -i aevalsrc=exprs={TONES}|{OTHER}:s=44100:d=3.3 -c:a aac_at -profile:a 4 -b:a 64k"
    );
    for name in ["he.m4a", "he.ts"] {
        let he = bench.path(name);
        match make(&bench.program, &sound, &he) {
            Ok(()) => files.push((he, "HE-AAC")),
            Err(why) => println!("no HE-AAC: {why}"),
        }
    }

    for (file, words) in files {
        let out = bench.path("out.mp3");
        let container = match file.extension() {
            Some(kind) if kind == "ts" => Container::Ts,
            _ => Container::M4a,
        };
        let op = to_mp3(&file, aac(container), Some(192), out.clone());
        let before = fs::read_dir(&bench.folder.0).expect("read").count();
        let (reason, next) = first_and_next(&router, &op, &bench.ffmpeg);
        println!("{}: {reason}", file.display());
        assert!(reason.contains(words), "{}: {reason}", file.display());
        next.expect("ffmpeg does it");
        assert_eq!(
            fs::read_dir(&bench.folder.0).expect("read").count(),
            before + 1,
            "the output and nothing else"
        );
        assert!(!bench.decode(&out).is_empty());
        fs::remove_file(out).expect("remove");
    }
}

#[test]
fn without_ffmpeg_the_router_has_cutlass_do_it() {
    let folder = Folder::new("audio-without");
    let router = MediaRouter::new(vec![
        Arc::new(CutlassBackend::new()),
        Arc::new(support::no_ffmpeg()),
    ]);
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../allmedia-media-cutlass/tests/fixtures/aac.m4a");
    let m4a = || aac(Container::M4a);
    let jobs = [
        to_raw(&fixture, m4a(), folder.0.join("out.aac")),
        to_mp3(&fixture, m4a(), None, folder.0.join("out.mp3")),
        to_mp3(&fixture, m4a(), Some(192), folder.0.join("other.mp3")),
    ];
    for op in jobs {
        let planned = router.plan(&op.spec()).expect("planned");
        assert_eq!(planned.name(), "cutlass");
        let output = block_on(router.run(op, &NoProgress, CancelToken::new())).expect("done");
        assert!(fs::metadata(&output.path).expect("the output").len() > 1000);
    }
}
