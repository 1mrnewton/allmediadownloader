//! The comparison is only worth something if it finds what is wrong. Here a
//! backend spoils its outputs, a little and each time in one way, and the
//! suite has to say so: against the inputs, and against the other backend.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
};

use allmedia_media::{
    BoxFuture, CancelToken, MediaBackend, MediaError, MediaOp, MediaOutput, OpSpec, ProgressSink,
    Support,
};
use allmedia_media_cutlass::CutlassBackend;
use allmedia_media_ffmpeg::Status;
use allmedia_media_parity::{
    compare::{About, Allowed, Samples, Side, compare},
    jobs::{self, Job, Known, Wrong},
    probe::{Ffprobe, Kind},
    sources::{Made, Sources},
    suite::{self, Cell, Compared, Row},
};

use support::Folder;

/// ffmpeg and ffprobe, or `None` with a word about it.
fn tools() -> Option<(PathBuf, Ffprobe)> {
    let backend = support::ffmpeg();
    if let Status::Ready(tool) = backend.status()
        && let Some(probe) = Ffprobe::beside(&tool.program)
    {
        return Some((tool.program.clone(), probe));
    }
    println!("skipped: {}, or no ffprobe with it", backend.status());
    None
}

fn ffmpeg(program: &Path, args: &[&str], input: &Path, to: &Path) {
    let input = input.to_str().expect("a plain path");
    let done = Command::new(program)
        .args(["-hide_banner", "-nostdin", "-v", "error", "-y"])
        .args(
            args.iter()
                .map(|arg| if *arg == "IN" { input } else { arg }),
        )
        .arg(to)
        .output()
        .expect("ffmpeg starts");
    let words = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{args:?}: {words}");
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Damage {
    None,
    /// One bit of one sample of the picture.
    Changed,
    /// The last sample of the picture.
    Dropped,
    /// The sound comes a tenth of a second late.
    Moved,
    /// Everything comes ten seconds late.
    Late,
    /// The subtitles say something else.
    Reworded,
    /// The subtitles say the same at another time.
    Retimed,
    /// The picture lies on its side.
    Turned,
    /// There is no output at all.
    Refused,
}

/// Another backend, and then the damage.
struct Spoiler {
    inner: Arc<dyn MediaBackend>,
    damage: Damage,
    program: PathBuf,
    probe: Ffprobe,
}

impl Spoiler {
    fn spoil(&self, file: &Path) {
        // Gone again before the harness looks at the folder.
        let kind = file.extension().and_then(|kind| kind.to_str());
        let spoiled = file.with_extension(format!("spoiled.{}", kind.expect("a kind")));
        let ffmpeg = |args: &[&str]| {
            ffmpeg(&self.program, args, file, &spoiled);
            fs::rename(&spoiled, file).expect("put it in its place");
        };
        match self.damage {
            Damage::None => {}
            Damage::Changed => {
                let reading = self.probe.read(file).expect("read");
                let picture = reading.first(Kind::Video).expect("a picture");
                let sample = &picture.samples.as_ref().expect("samples")[7];
                let middle = sample.place.expect("a place") + sample.size / 2;
                let mut bytes = fs::read(file).expect("read");
                bytes[middle] ^= 1;
                fs::write(file, bytes).expect("write");
            }
            Damage::Dropped => ffmpeg(&["-i", "IN", "-c", "copy", "-frames:v", "24"]),
            Damage::Moved => ffmpeg(&[
                "-i",
                "IN",
                "-itsoffset",
                "0.1",
                "-i",
                "IN",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-c",
                "copy",
            ]),
            Damage::Late => ffmpeg(&["-itsoffset", "10", "-i", "IN", "-map", "0", "-c", "copy"]),
            Damage::Turned => ffmpeg(&["-display_rotation", "90", "-i", "IN", "-c", "copy"]),
            // Before there was anything to spoil.
            Damage::Refused => {}
            Damage::Reworded => self.subtitle(file, "00:00:00,200 --> 00:00:00,800\nWRONG WORDS\n"),
            Damage::Retimed => self.subtitle(file, "00:00:00,200 --> 00:00:00,300\nHello\n"),
        }
    }

    /// Puts this one cue in the place of the subtitles.
    fn subtitle(&self, file: &Path, cue: &str) {
        let (words, spoiled) = (
            file.with_extension("words.srt"),
            file.with_file_name("spoiled"),
        );
        fs::write(&words, format!("1\n{cue}")).expect("write");
        let (codec, format) = match file.extension().and_then(|kind| kind.to_str()) {
            Some("mp4") => ("mov_text", "mp4"),
            _ => ("srt", "matroska"),
        };
        let words_in = words.to_str().expect("a plain path");
        let args = [
            &[
                "-i", "IN", "-i", words_in, "-map", "0:v", "-map", "0:a", "-map", "1",
            ][..],
            &[
                "-c",
                "copy",
                "-c:s",
                codec,
                "-metadata:s:s:0",
                "language=eng",
                "-f",
                format,
            ],
        ];
        ffmpeg(&self.program, &args.concat(), file, &spoiled);
        fs::rename(&spoiled, file).expect("put it in its place");
        fs::remove_file(&words).expect("clean up");
    }
}

impl MediaBackend for Spoiler {
    fn name(&self) -> &'static str {
        "spoiler"
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        self.inner.supports(spec)
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async move {
            let output = self.inner.run(op, progress, cancel).await?;
            if self.damage == Damage::Refused {
                fs::remove_file(&output.path).expect("take it back");
                return Err(MediaError::backend("spoiler", "it is on its side"));
            }
            self.spoil(&output.path);
            Ok(output)
        })
    }
}

/// A merge of H.264 and AAC, done by Cutlass and by one that spoils it.
fn run(damage: Damage, known: Vec<Known>) -> Option<Row> {
    run_job("merge H.264 + AAC into MP4", damage, known)
}

/// The same with any job that Cutlass does and whose files are all fixtures.
fn run_job(name: &str, damage: Damage, known: Vec<Known>) -> Option<Row> {
    let (program, probe) = tools()?;
    // Named after the test, since tests run side by side.
    let test = thread::current();
    let folder = Folder::new(&format!("damage-{}", test.name().unwrap_or_default()));
    let sources = Arc::new(Sources::prepare(folder.0.join("sources"), None).expect("prepared"));
    let mut jobs = jobs::all().into_iter();
    let mut job: Job = jobs.find(|job| job.name == name).expect("such a job");
    job.known = known;
    let backends: [Arc<dyn MediaBackend>; 2] = [
        Arc::new(CutlassBackend::new()),
        Arc::new(Spoiler {
            inner: Arc::new(CutlassBackend::new()),
            damage,
            program,
            probe: probe.clone(),
        }),
    ];
    let parity = suite::check(&backends, &[&job], &sources, Some(&probe), &folder.0);
    let row = parity.rows()[0].clone();
    assert!(
        matches!(row.cells[0], Cell::Pass { .. }),
        "Cutlass itself: {row:?}"
    );
    assert_eq!(
        parity.problems().is_empty(),
        !matches!(row.cells[1], Cell::Fail { .. })
    );
    Some(row)
}

/// Both comparisons fail, and with these words.
#[track_caller]
fn found(damage: Damage, words: &str) {
    let Some(row) = run(damage, vec![]) else {
        return;
    };
    let (Cell::Fail { why: alone }, Some(Compared::Differ { why: both })) =
        (&row.cells[1], &row.compared)
    else {
        panic!("not found: {row:?}");
    };
    assert!(alone.contains(words), "against the inputs: {alone}");
    assert!(both.contains(words), "against each other: {both}");
}

#[test]
fn an_output_that_nobody_spoiled_is_the_same() {
    let Some(row) = run(Damage::None, vec![]) else {
        return;
    };
    assert_eq!(row.cells[0], row.cells[1]);
    let same = Some(Compared::Same { allowed: vec![] });
    assert_eq!(row.compared, same);
}

#[test]
fn one_changed_sample_is_found() {
    found(
        Damage::Changed,
        "the picture: sample 8 is not the same bytes",
    );
}

#[test]
fn one_dropped_sample_is_found() {
    found(Damage::Dropped, "the picture: sample 25 is in ");
}

#[test]
fn sound_moved_by_a_tenth_of_a_second_is_found() {
    found(Damage::Moved, "against the picture");
    let Some(row) = run(Damage::Moved, vec![]) else {
        return;
    };
    let Cell::Fail { why } = &row.cells[1] else {
        panic!("{row:?}");
    };
    let by = why
        .split_once("the sound is ")
        .and_then(|(_, by)| by.split_once(" s later against the picture"))
        .and_then(|(by, _)| by.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("by how much? {why}"));
    assert!((by - 0.1).abs() < 0.002, "{why}");
}

/// Nothing is wrong between the samples when all of them are late. Pieces of
/// a live stream have hours on their clock, and an output that keeps them
/// begins with hours of nothing.
#[test]
fn a_file_that_begins_with_nothing_is_found() {
    let job = "join HLS pieces (fMP4) from the middle into MP4";
    let Some(row) = run_job(job, Damage::Late, vec![]) else {
        return;
    };
    let why = "it begins with 10.000 s of nothing".to_owned();
    assert_eq!(row.cells[1], Cell::Fail { why });
    let Some(Compared::Differ { why }) = &row.compared else {
        panic!("not found: {row:?}");
    };
    assert!(
        why.starts_with("all of it is ") && why.ends_with(" s earlier in cutlass than in spoiler"),
        "{why}"
    );
}

#[test]
fn a_picture_that_is_turned_is_found() {
    found(Damage::Turned, "the picture: displaymatrix ");

    // And one that is turned no more. The two fixtures differ in that alone.
    let Some((_, probe)) = tools() else {
        return;
    };
    let folder = Folder::new("turned");
    let sources = Sources::prepare(folder.0.join("sources"), None).expect("prepared");
    let read = |name| probe.read(&sources.file(name)).expect("read");
    let (turned, upright) = (read("rotated.mp4"), read("av.mp4"));
    let sides = (Side::new("it", &upright), Side::new("the other", &turned));
    let found = compare(sides.0, sides.1, Samples::Same).expect("compared");
    assert_eq!(
        found.to_string(),
        "the picture: displaymatrix none in it, 0 -65536 0 65536 0 0 0 0 1073741824 in the other"
    );
}

/// A picture that is mirrored and turned stands at the same angle as one that
/// is turned alone.
#[test]
fn a_picture_that_is_mirrored_is_not_taken_for_a_turned_one() {
    let Some((program, probe)) = tools() else {
        return;
    };
    let folder = Folder::new("mirrored");
    let sources = Sources::prepare(folder.0.join("sources"), Some(&program)).expect("prepared");
    let needs = [Made::Mirrored, Made::Transposed];
    if let Some(reason) = sources.missing(&needs) {
        println!("not done: {reason}");
        return;
    }
    let names = ["av.mp4", "rotated.mp4", "mirrored.mp4", "transposed.mp4"];
    let all = names.map(|name| probe.read(&sources.file(name)).expect("read"));
    for (n, one) in all.iter().enumerate() {
        for (m, other) in all.iter().enumerate() {
            let (one, other) = (Side::new("one", one), Side::new("other", other));
            let found = compare(one, other, Samples::Same).expect("compared");
            let differs = found.differences.iter().any(|d| d.about == About::Looks);
            assert_eq!(differs, n != m, "{} and {}: {found}", names[n], names[m]);
        }
    }
}

/// Only ffmpeg puts subtitles into a file, so these are held against the
/// inputs alone.
#[test]
fn subtitles_with_other_words_or_times_are_found() {
    let Some((program, probe)) = tools() else {
        return;
    };
    let folder = Folder::new("damage-subtitles");
    let sources = Sources::prepare(folder.0.join("sources"), Some(&program)).expect("prepared");
    let sources = Arc::new(sources);
    let mut jobs = jobs::all();
    jobs.retain(|job| sources.missing(&job.needs).is_none());
    jobs.retain(|job| job.name.contains("WebVTT") || job.name.contains("SRT"));
    assert!(!jobs.is_empty());
    for (damage, words) in [
        (Damage::None, None),
        (
            Damage::Reworded,
            Some("it says [\"WRONG WORDS\"] in it, [\"Hello\"] in the inputs"),
        ),
        (
            Damage::Retimed,
            Some("cue 1 is shown at 0.200 s for 0.100 s in it, at 0.200 s for 0.600 s in"),
        ),
    ] {
        let spoiler: Arc<dyn MediaBackend> = Arc::new(Spoiler {
            inner: Arc::new(support::ffmpeg()),
            damage,
            program: program.clone(),
            probe: probe.clone(),
        });
        let jobs: Vec<&Job> = jobs.iter().collect();
        let work = folder.0.join(format!("{damage:?}"));
        let parity = suite::check(&[spoiler], &jobs, &sources, Some(&probe), &work);
        for row in parity.rows() {
            match (&row.cells[0], words) {
                (Cell::Pass { .. }, None) => {}
                (Cell::Fail { why }, Some(words)) => assert!(why.contains(words), "{why}"),
                _ => panic!("{damage:?}: {row:?}"),
            }
        }
    }
}

/// All that is wrong when the sound is late: its first packet is no longer
/// before zero, and it ends later.
const LATE: &[About] = &[About::Hidden, About::Sync, About::Length];

fn knows(about: &'static [About]) -> Vec<Known> {
    vec![Known {
        backend: "spoiler",
        wrong: Wrong::Output(about),
        reason: "it is late",
        seen_in: None,
    }]
}

#[test]
fn what_is_known_to_be_wrong_is_marked_and_does_not_fail() {
    let Some(row) = run(Damage::Moved, knows(LATE)) else {
        return;
    };
    assert!(
        matches!(&row.cells[1], Cell::Known { reason, seen, .. }
            if *reason == "it is late" && seen.contains("against the picture")),
        "{row:?}"
    );
    assert!(
        matches!(row.compared, Some(Compared::Known { .. })),
        "{row:?}"
    );
}

#[test]
fn a_mark_covers_what_it_names_and_goes_when_it_is_out_of_date() {
    // Something else is wrong than what is known.
    let Some(row) = run(Damage::Changed, knows(LATE)) else {
        return;
    };
    assert!(
        matches!(&row.cells[1], Cell::Fail { why } if why.contains("sample 8")),
        "{row:?}"
    );
    // Nothing is wrong any more.
    let row = run(Damage::None, knows(LATE)).expect("ffmpeg was there");
    assert!(
        matches!(&row.cells[1], Cell::Fail { why } if why.contains("take that out of the job")),
        "{row:?}"
    );
}

/// What was seen of a program that is not ours may be true of one release and
/// not of the next. That is said, and it fails nothing.
#[test]
fn a_mark_on_a_program_of_others_may_be_out_of_date() {
    let seen = |about| {
        let mut known = knows(about);
        known[0].seen_in = Some("1.0");
        known
    };
    let Some(row) = run(Damage::None, seen(LATE)) else {
        return;
    };
    assert!(matches!(row.cells[1], Cell::Pass { .. }), "{row:?}");
    assert!(
        matches!(row.compared, Some(Compared::Same { .. })),
        "{row:?}"
    );
    let [note] = &row.outdated[..] else {
        panic!("{row:?}");
    };
    assert!(
        note.contains("on spoiler: 1.0 was seen to get Hidden wrong (\"it is late\")"),
        "{note}"
    );

    // Some of it is still true.
    const MORE: &[About] = &[About::Hidden, About::Sync, About::Length, About::Tags];
    let row = run(Damage::Moved, seen(MORE)).expect("ffmpeg was there");
    assert!(matches!(row.cells[1], Cell::Known { .. }), "{row:?}");
    assert_eq!(row.outdated.len(), 1, "{row:?}");

    // What is still true needs no word, and what is not known still fails.
    let row = run(Damage::Moved, seen(LATE)).expect("ffmpeg was there");
    assert!(matches!(row.cells[1], Cell::Known { .. }), "{row:?}");
    assert!(row.outdated.is_empty(), "{row:?}");
    let row = run(Damage::Changed, seen(LATE)).expect("ffmpeg was there");
    assert!(matches!(row.cells[1], Cell::Fail { .. }), "{row:?}");
}

/// A backend can say that it does a job and then fail in it. The mark for that
/// has some of the words of the failure, and holds for no other.
#[test]
fn a_run_that_is_known_to_fail_is_marked_and_does_not_fail_the_suite() {
    let fails = |words| {
        vec![Known {
            backend: "spoiler",
            wrong: Wrong::Run(words),
            reason: "it can't turn pictures",
            seen_in: None,
        }]
    };
    let Some(row) = run(Damage::Refused, fails("on its side")) else {
        return;
    };
    assert!(
        matches!(&row.cells[1], Cell::Known { reason, seen, .. }
            if *reason == "it can't turn pictures" && seen.contains("it is on its side")),
        "{row:?}"
    );
    assert!(
        matches!(&row.compared, Some(Compared::Known { seen, .. })
            if seen == "there is no output of spoiler"),
        "{row:?}"
    );

    // It fails in another way than what is known, and then not at all.
    let row = run(Damage::Refused, fails("upside down")).expect("ffmpeg was there");
    assert!(
        matches!(&row.cells[1], Cell::Fail { why } if why.contains("it is on its side")),
        "{row:?}"
    );
    assert_eq!(row.compared, None);
    let row = run(Damage::None, fails("on its side")).expect("ffmpeg was there");
    assert!(
        matches!(&row.cells[1], Cell::Fail { why } if why.contains("take that out of the job")),
        "{row:?}"
    );
}

/// What a writer does that takes the decoder settings out of the samples of a
/// broadcast is as right as leaving them in.
#[test]
fn settings_repeated_in_the_samples_may_be_there_or_not() {
    let Some((program, probe)) = tools() else {
        return;
    };
    let folder = Folder::new("settings");
    let sources = Sources::prepare(folder.0.join("sources"), Some(&program)).expect("prepared");
    if let Some(reason) = sources.missing(&[Made::Ts]) {
        println!("not done: {reason}");
        return;
    }
    let (with, without) = (folder.0.join("with.mp4"), folder.0.join("without.mp4"));
    let piece = sources.file("piece0.ts");
    ffmpeg(&program, &["-i", "IN", "-c", "copy"], &piece, &with);
    let bare = [
        "-i",
        "IN",
        "-c",
        "copy",
        "-bsf:v",
        "filter_units=remove_types=7-9",
    ];
    ffmpeg(&program, &bare, &piece, &without);

    let read = |file: &Path| probe.read(file).expect("read");
    let (with, without) = (read(&with), read(&without));
    let sides = (Side::new("with", &with), Side::new("without", &without));
    let strict = compare(sides.0, sides.1, Samples::Same).expect("compared");
    assert!(
        strict.differences.iter().any(|d| d.about == About::Bytes),
        "{strict:?}"
    );
    let found = compare(sides.0, sides.1, Samples::Wrapped).expect("compared");
    assert!(found.same(), "{found}");
    let headers = found
        .allowed
        .iter()
        .find(|(what, _)| *what == Allowed::Headers);
    let (_, example) = headers.expect("it is said");
    assert_eq!(example, "the picture: some in with, none in without");
}
