//! The comparison is only worth something if it finds what is wrong. Here a
//! backend spoils its outputs, a little and each time in one way, and the
//! suite has to say so: against the inputs, and against the other backend.

mod support;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

use allmedia_media::{
    BoxFuture, CancelToken, MediaBackend, MediaError, MediaOp, MediaOutput, OpSpec, ProgressSink,
    Support,
};
use allmedia_media_cutlass::CutlassBackend;
use allmedia_media_ffmpeg::Status;
use allmedia_media_parity::{
    compare::{About, Allowed, Samples, Side, compare},
    jobs::{self, Job, Known},
    probe::{Ffprobe, Kind},
    sources::Sources,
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
}

/// Cutlass, and then the damage.
struct Spoiler {
    inner: CutlassBackend,
    damage: Damage,
    program: PathBuf,
    probe: Ffprobe,
}

impl Spoiler {
    fn spoil(&self, file: &Path) {
        // Gone again before the harness looks at the folder.
        let spoiled = file.with_extension("spoiled.mp4");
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
        }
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
    let folder = Folder::new(&format!("damage-{damage:?}-{}", known.len()));
    let sources = Arc::new(Sources::prepare(folder.0.join("sources"), None).expect("prepared"));
    let mut jobs = jobs::all().into_iter();
    let mut job: Job = jobs.find(|job| job.name == name).expect("such a job");
    job.known = known;
    let backends: [Arc<dyn MediaBackend>; 2] = [
        Arc::new(CutlassBackend::new()),
        Arc::new(Spoiler {
            inner: CutlassBackend::new(),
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

/// All that is wrong when the sound is late: its first packet is no longer
/// before zero, and it ends later.
const LATE: &[About] = &[About::Hidden, About::Sync, About::Length];

fn knows(about: &'static [About]) -> Vec<Known> {
    vec![Known {
        backend: "spoiler",
        about,
        reason: "it is late",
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

/// What a writer does that takes the decoder settings out of the samples of a
/// broadcast is as right as leaving them in.
#[test]
fn settings_repeated_in_the_samples_may_be_there_or_not() {
    let Some((program, probe)) = tools() else {
        return;
    };
    let folder = Folder::new("settings");
    let sources = Sources::prepare(folder.0.join("sources"), Some(&program)).expect("prepared");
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
