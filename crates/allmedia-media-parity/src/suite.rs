//! Runs every job through every backend and compares what comes out.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    future::Future,
    io,
    path::Path,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
    time::{Duration, Instant},
};

use allmedia_media::{
    MediaBackend, MediaOutput,
    conformance::{self, Case, Outcome, Report},
};
use allmedia_media_cutlass::CutlassBackend;
use allmedia_media_ffmpeg::{FfmpegBackend, Status};

use crate::{
    compare::{About, Allowed, Comparison, Difference, Side, compare},
    jobs::{Job, Known, Wanted, Wrong},
    probe::{Ffprobe, Kind, Reading, Track},
    sources::Sources,
};

/// What each backend did with each job, and whether they agree.
#[derive(Debug, Clone)]
pub struct Parity {
    backends: Vec<&'static str>,
    rows: Vec<Row>,
    /// Whether the outputs could be read, and so compared.
    read: bool,
    /// What was not done, and why.
    pub notes: Vec<String>,
    /// Jobs that were not run by anyone, with the reason.
    pub skipped: Vec<(&'static str, String)>,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub job: &'static str,
    /// One for each backend.
    pub cells: Vec<Cell>,
    /// The outputs against each other, when there are two.
    pub compared: Option<Compared>,
    /// Marks on a program that is not ours which are not true of this release
    /// of it.
    pub outdated: Vec<String>,
}

/// The differences that were let pass, each kind once with an example.
pub type LetPass = Vec<(Allowed, String)>;

/// One backend on one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cell {
    /// The output is what its inputs say it should be.
    Pass {
        allowed: LetPass,
    },
    /// It is not, or there is none, and that is known: the reason, and what
    /// was seen.
    Known {
        reason: &'static str,
        seen: String,
        allowed: LetPass,
    },
    /// It is not, or the run failed.
    Fail {
        why: String,
    },
    Unsupported {
        reason: String,
    },
}

/// Two outputs of one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compared {
    Same {
        allowed: LetPass,
    },
    /// They differ where one of them is known to be wrong, or there is only
    /// one, because the other run is known to fail.
    Known {
        seen: String,
        allowed: LetPass,
    },
    Differ {
        why: String,
    },
}

impl Parity {
    pub fn backends(&self) -> &[&'static str] {
        &self.backends
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Everything that is wrong and not known to be, a line for each.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for row in &self.rows {
            for (backend, cell) in self.backends.iter().zip(&row.cells) {
                if let Cell::Fail { why } = cell {
                    problems.push(format!("{} on {backend}: {why}", row.job));
                }
            }
            if let Some(Compared::Differ { why }) = &row.compared {
                problems.push(format!("{}, compared: {why}", row.job));
            }
        }
        problems
    }
}

/// The table: a line for each job, and below it what stands behind the words
/// in it.
impl fmt::Display for Parity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let first = self.rows.iter().map(|row| row.job.len()).max();
        let first = first.unwrap_or(0).max("job".len());
        let line = |f: &mut fmt::Formatter<'_>, job: &str, cells: Vec<&str>| {
            let mut line = format!("{job:first$}");
            for (cell, name) in cells.iter().zip(self.backends.iter().chain([&"compared"])) {
                line.push_str(&format!("  {cell:width$}", width = name.len().max(5)));
            }
            writeln!(f, "{}", line.trim_end())
        };
        let mut heads = self.backends.clone();
        if self.read {
            heads.push("compared");
        }
        line(f, "job", heads)?;
        for row in &self.rows {
            let mut cells: Vec<&str> = row
                .cells
                .iter()
                .map(|cell| match cell {
                    Cell::Pass { .. } => "pass",
                    Cell::Known { .. } => "known",
                    Cell::Fail { .. } => "FAIL",
                    Cell::Unsupported { .. } => "-",
                })
                .collect();
            if self.read {
                cells.push(match &row.compared {
                    Some(Compared::Same { .. }) => "same",
                    Some(Compared::Known { .. }) => "known",
                    Some(Compared::Differ { .. }) => "DIFFER",
                    None => "-",
                });
            }
            line(f, row.job, cells)?;
        }

        let section = |f: &mut fmt::Formatter<'_>, title: &str, lines: Vec<String>| {
            if lines.is_empty() {
                return Ok(());
            }
            writeln!(f, "\n{title}:")?;
            lines.iter().try_for_each(|line| writeln!(f, "  {line}"))
        };
        section(f, "wrong", self.problems())?;
        let each = |pick: &dyn Fn(&Cell) -> Option<String>| -> Vec<String> {
            let cells = self.rows.iter().flat_map(|row| {
                let cells = self.backends.iter().zip(&row.cells);
                cells.map(|(backend, cell)| (row.job, *backend, cell))
            });
            cells
                .filter_map(|(job, backend, cell)| {
                    Some(format!("{job} on {backend}: {}", pick(cell)?))
                })
                .collect()
        };
        let known = each(&|cell| match cell {
            Cell::Known { reason, seen, .. } => Some(format!("{reason} ({seen})")),
            _ => None,
        });
        section(f, "known to be wrong", known)?;
        let outdated = self.rows.iter().flat_map(|row| &row.outdated);
        section(
            f,
            "known to be wrong, and right here",
            outdated.cloned().collect(),
        )?;
        let unsupported = each(&|cell| match cell {
            Cell::Unsupported { reason } => Some(reason.clone()),
            _ => None,
        });
        section(f, "not supported", unsupported)?;
        section(f, "different, and allowed to be", self.allowed())?;
        let skipped = self.skipped.iter();
        section(
            f,
            "not run",
            skipped.map(|(job, why)| format!("{job}: {why}")).collect(),
        )?;
        section(f, "not done", self.notes.clone())
    }
}

impl Parity {
    /// Each kind of difference that was let pass, between an output and its
    /// inputs or between two outputs: in how many jobs, why, and one example.
    fn allowed(&self) -> Vec<String> {
        // By kind: the jobs it was seen in, and what was seen first.
        let mut seen: BTreeMap<Allowed, (BTreeSet<&str>, String)> = BTreeMap::new();
        for row in &self.rows {
            let cells = self.backends.iter().zip(&row.cells);
            let mut found: Vec<(String, &LetPass)> = cells
                .filter_map(|(backend, cell)| match cell {
                    Cell::Pass { allowed } | Cell::Known { allowed, .. } => {
                        Some((format!("\"{}\" on {backend}", row.job), allowed))
                    }
                    Cell::Fail { .. } | Cell::Unsupported { .. } => None,
                })
                .collect();
            if let Some(Compared::Same { allowed } | Compared::Known { allowed, .. }) =
                &row.compared
            {
                found.push((format!("\"{}\", compared", row.job), allowed));
            }
            for (place, allowed) in found {
                for (kind, example) in allowed {
                    let first = || (BTreeSet::new(), format!("{place}: {example}"));
                    seen.entry(*kind).or_insert_with(first).0.insert(row.job);
                }
            }
        }
        seen.into_iter()
            .map(|(kind, (jobs, first))| {
                let jobs = match jobs.len() {
                    1 => "1 job".to_owned(),
                    count => format!("{count} jobs"),
                };
                format!(
                    "{}, in {jobs}: {}. First seen in {first}",
                    kind.what(),
                    kind.reason()
                )
            })
            .collect()
    }
}

/// Runs the jobs through Cutlass and through this ffmpeg.
///
/// `work` is a folder of the caller's, and stays as the run leaves it. When
/// there is no ffmpeg its column is left out, and so is every job whose
/// inputs it makes; the notes say so.
pub fn run(ffmpeg: FfmpegBackend, jobs: &[Job], work: &Path) -> io::Result<Parity> {
    let mut backends: Vec<Arc<dyn MediaBackend>> = vec![Arc::new(CutlassBackend::new())];
    let mut notes = Vec::new();
    let mut program = None;
    let mut probe = None;
    let status = ffmpeg.status().clone();
    if let Status::Ready(tool) = &status {
        program = Some(tool.program.clone());
        probe = Ffprobe::beside(&tool.program);
        if probe.is_none() {
            notes.push(format!(
                "there is no ffprobe beside {}: no output was read and none were compared",
                tool.program.display()
            ));
        }
        backends.push(Arc::new(ffmpeg));
    } else {
        notes.push(format!(
            "{status}: its column is left out, no output was read and none were compared"
        ));
    }

    let sources = Arc::new(Sources::prepare(work.join("sources"), program.as_deref())?);
    let (ready, skipped): (Vec<&Job>, Vec<&Job>) = jobs
        .iter()
        .partition(|job| sources.missing(&job.needs).is_none());
    let skipped = skipped
        .into_iter()
        .filter_map(|job| Some((job.name, sources.missing(&job.needs)?.to_owned())))
        .collect();
    let mut parity = check(&backends, &ready, &sources, probe.as_ref(), work);
    parity.notes = notes;
    parity.skipped = skipped;
    Ok(parity)
}

/// Runs jobs whose sources are there through these backends.
pub fn check(
    backends: &[Arc<dyn MediaBackend>],
    jobs: &[&Job],
    sources: &Arc<Sources>,
    probe: Option<&Ffprobe>,
    work: &Path,
) -> Parity {
    let cases: Vec<Case> = jobs
        .iter()
        .map(|job| {
            let (sources, setup) = (Arc::clone(sources), Arc::clone(&job.setup));
            Case::new(job.name, move |dir| setup(&sources, dir))
        })
        .collect();
    let report = block_on(conformance::run(backends, &cases, &work.join("runs")));
    let rows = jobs
        .iter()
        .map(|job| row(job, &report, sources, probe))
        .collect();
    Parity {
        backends: report.backends().to_vec(),
        rows,
        read: probe.is_some(),
        notes: Vec::new(),
        skipped: Vec::new(),
    }
}

/// An output that was read.
struct Read<'a> {
    backend: &'static str,
    output: &'a MediaOutput,
    reading: Reading,
}

fn row(job: &Job, report: &Report, sources: &Sources, probe: Option<&Ffprobe>) -> Row {
    let mut read: Vec<Read<'_>> = Vec::new();
    // Those that are known to write nothing.
    let mut absent = Vec::new();
    let mut outdated = Vec::new();
    let mut cells = Vec::new();
    for backend in report.backends() {
        let cell = match (
            report.outcome(job.name, backend),
            report.output(job.name, backend),
        ) {
            (Some(Outcome::Unsupported { reason }), _) => Cell::Unsupported {
                reason: reason.clone(),
            },
            (Some(Outcome::Failed { reason: error }), _) => {
                let mut known = job.known.iter().filter(|k| k.backend == *backend);
                match known.find(|known| known.fails(error)) {
                    Some(known) => {
                        absent.push(*backend);
                        Cell::Known {
                            reason: known.reason,
                            seen: error.clone(),
                            allowed: vec![],
                        }
                    }
                    None => Cell::Fail { why: error.clone() },
                }
            }
            (Some(Outcome::Passed), Some(output)) => match probe {
                None => Cell::Pass { allowed: vec![] },
                Some(probe) => match probe.read(&output.path) {
                    Err(why) => Cell::Fail { why },
                    Ok(reading) => {
                        let cell =
                            against_inputs(job, backend, &reading, sources, probe, &mut outdated);
                        read.push(Read {
                            backend,
                            output,
                            reading,
                        });
                        cell
                    }
                },
            },
            _ => Cell::Fail {
                why: "the harness has no answer for it".into(),
            },
        };
        cells.push(cell);
    }
    let compared = match (&read[..], &absent[..]) {
        ([a, b, ..], _) => Some(against_each_other(job, a, b)),
        ([_], [other, ..]) => Some(Compared::Known {
            seen: format!("there is no output of {other}"),
            allowed: vec![],
        }),
        _ => None,
    };
    Row {
        job: job.name,
        cells,
        compared,
        outdated,
    }
}

/// The output of one backend against what the inputs say it should be.
fn against_inputs(
    job: &Job,
    backend: &str,
    got: &Reading,
    sources: &Sources,
    probe: &Ffprobe,
    outdated: &mut Vec<String>,
) -> Cell {
    let found = expected(job, sources, probe).and_then(|expected| {
        let (inputs, output) = (Side::wanted("the inputs", &expected), Side::new("it", got));
        compare(output, inputs, job.samples).map_err(|e| e.to_string())
    });
    let found = match found {
        Ok(found) => found,
        Err(why) => return Cell::Fail { why },
    };
    let known: Vec<&Known> = job.known.iter().filter(|k| k.backend == backend).collect();
    let unknown = unknown(&found, &known);
    if !unknown.is_empty() {
        return Cell::Fail {
            why: texts(&unknown),
        };
    }
    for entry in &known {
        let Some(gone) = no_longer(entry, &found) else {
            continue;
        };
        let reason = entry.reason;
        match entry.seen_in {
            None => {
                return Cell::Fail {
                    why: format!(
                        "it is said to {gone} (\"{reason}\"), and it does not any more: take \
                         that out of the job"
                    ),
                };
            }
            Some(release) => outdated.push(format!(
                "{} on {backend}: {release} was seen to {gone} (\"{reason}\"), and this one does \
                 not. That can go from the job when {release} is no longer in use",
                job.name
            )),
        }
    }
    let wrong = |entry: &&&Known| found.differences.iter().any(|d| entry.covers(d.about));
    match known.iter().find(wrong) {
        Some(entry) => Cell::Known {
            reason: entry.reason,
            seen: found.to_string(),
            allowed: found.allowed,
        },
        None => Cell::Pass {
            allowed: found.allowed,
        },
    }
}

/// What a mark says of a backend that is no longer true of this output.
fn no_longer(entry: &Known, found: &Comparison) -> Option<String> {
    match entry.wrong {
        Wrong::Run(words) => Some(format!("fail with {words:?}")),
        Wrong::Output(all) => all
            .iter()
            .find(|about| !found.differences.iter().any(|d| d.about == **about))
            .map(|about| format!("get {about:?} wrong")),
    }
}

fn against_each_other(job: &Job, a: &Read<'_>, b: &Read<'_>) -> Compared {
    let (left, right) = (
        Side::new(a.backend, &a.reading),
        Side::new(b.backend, &b.reading),
    );
    let mut found = match compare(left, right, job.samples) {
        Ok(found) => found,
        Err(why) => {
            return Compared::Differ {
                why: why.to_string(),
            };
        }
    };
    // What the two say they wrote has to agree as well.
    if a.output.streams != b.output.streams {
        found.differences.push(Difference {
            about: About::Report,
            text: format!(
                "{} says it wrote {:?}, {} says {:?}",
                a.backend, a.output.streams, b.backend, b.output.streams
            ),
        });
    }
    let known: Vec<&Known> = job.known.iter().collect();
    let unknown = unknown(&found, &known);
    if !unknown.is_empty() {
        Compared::Differ {
            why: texts(&unknown),
        }
    } else if found.same() {
        Compared::Same {
            allowed: found.allowed,
        }
    } else {
        Compared::Known {
            seen: found.to_string(),
            allowed: found.allowed,
        }
    }
}

fn unknown<'a>(found: &'a Comparison, known: &[&Known]) -> Vec<&'a Difference> {
    let is_known = |d: &&Difference| known.iter().any(|k| k.covers(d.about));
    found.differences.iter().filter(|d| !is_known(d)).collect()
}

fn texts(differences: &[&Difference]) -> String {
    let texts: Vec<&str> = differences.iter().map(|d| d.text.as_str()).collect();
    texts.join("; ")
}

/// What the output should be, put together from the files it is made from.
fn expected(job: &Job, sources: &Sources, probe: &Ffprobe) -> Result<Reading, String> {
    let mut expected = Reading {
        tags: job
            .tags
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
        ..Reading::default()
    };
    let mut mp3 = None;
    for wanted in &job.tracks {
        let source = probe.read(&sources.file(wanted.file))?;
        // What is left out at the end of an MP3 is in its header alone.
        if source.format == "mp3" {
            mp3 = source.length;
        }
        expected.format.clone_from(&source.format);
        expected.tracks.push(track(wanted, &source)?);
    }
    if job.twice {
        again(&mut expected);
    }
    expected.length = mp3.or_else(|| expected.plays());
    // The length of a track that is made anew is that of its source, and
    // that is all its samples are good for. Subtitles say the same words in
    // any form.
    for (track, wanted) in expected.tracks.iter_mut().zip(&job.tracks) {
        if wanted.becomes.is_some() {
            track.settings = None;
            if track.kind != Kind::Subtitle {
                track.samples = None;
            }
        }
    }
    Ok(expected)
}

fn track(wanted: &Wanted, source: &Reading) -> Result<Track, String> {
    // A picture in a file of its own is read as a video of one frame.
    let kind = match wanted.kind {
        Kind::Cover => Kind::Video,
        kind => kind,
    };
    let mut track = source
        .first(kind)
        .ok_or(format!("{} has no {kind:?} track", wanted.file))?
        .clone();
    track.kind = wanted.kind;
    if let Some(codec) = wanted.becomes {
        track.codec = codec.to_owned();
    }
    if let Some(language) = wanted.language {
        track.language = Some(language.to_owned());
    }
    if wanted.bare {
        for sample in track.samples.iter_mut().flatten() {
            sample.hidden = false;
        }
        if track.kind == Kind::Audio {
            track.settings = None;
        }
    }
    Ok(track)
}

/// Everything a second time, after the last track of the first time has
/// ended: all tracks move by one amount, so they stay in step.
fn again(reading: &mut Reading) {
    let lengths = reading.tracks.iter().filter_map(Track::shown);
    let by = lengths.map(|(from, to)| to - from).fold(0.0, f64::max);
    for samples in reading.tracks.iter_mut().filter_map(|t| t.samples.as_mut()) {
        let mut second = samples.clone();
        for sample in &mut second {
            sample.at = sample.at.map(|at| at + by);
        }
        samples.extend(second);
    }
}

/// Wakes by unparking the thread that waits.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// How long all jobs together may take before they count as hung.
const PATIENCE: Duration = Duration::from_secs(300);

/// Runs a future to its end on this thread. Panics when it takes longer than
/// [`PATIENCE`], so that a backend that hangs fails a test.
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "the jobs did not finish in time");
        thread::park_timeout(left);
    }
}
