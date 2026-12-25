//! One set of checks for every backend.
//!
//! A backend's crate runs this from its own tests: it hands over the
//! backend and a list of cases, and gets back a table of case against
//! backend. Each backend is run only on the cases it says it supports, so
//! the table also shows which backend handles which operation.
//!
//! For each case a backend supports, the harness checks what the
//! [`MediaBackend`] contract promises, which needs no knowledge of media:
//!
//! 1. **Cancelled before the start**: the run returns
//!    [`MediaError::Cancelled`] and the folder is exactly as it was.
//! 2. **An input is missing**: the run returns
//!    [`MediaError::InputMissing`] naming that file, and writes nothing.
//! 3. **The real run**: it succeeds, the output is at the path and in the
//!    container the operation asked for, the file is there and not empty,
//!    and nothing else in the folder was added, changed or removed: no
//!    temporary file or folder is left and the inputs are untouched.
//!
//! "The folder" is everything below the case's folder, files and folders
//! alike: a folder counts for itself, so an empty one that a backend made
//! to work in and did not remove fails the step like a leftover file.
//!
//! Then it runs the case's own check on the output. That check is where
//! knowledge of media goes (stream count, codecs, duration, payload bytes),
//! and it is written with the case.
//!
//! What a check cannot see is another backend's output. The files stay where
//! they were written, and [`Report::output`] says what each run that passed
//! gave back, so a caller can lay the outputs of two backends side by side.
//!
//! This module holds the harness only. It has no fixture media and no case
//! list: those come with the first backend. A cancel in the middle of a
//! run is not checked here either, because when it lands depends on
//! timing; each backend tests that itself.
//!
//! ```no_run
//! use std::{path::Path, sync::Arc};
//! use allmedia_media::{conformance, Container, Input, MediaBackend, MediaOp, Output};
//!
//! # async fn suite(backend: Arc<dyn MediaBackend>, work: &Path) {
//! let cases = [conformance::Case::new("remux MP4 to MKV", |dir| {
//!     std::fs::write(dir.join("in.mp4"), b"...")?;
//!     Ok(MediaOp::Remux {
//!         input: Input::new(dir.join("in.mp4"), vec![]),
//!         out: Output::new(dir.join("out.mkv"), Container::Mkv),
//!     })
//! })
//! .check(|output| match output.streams.len() {
//!     2 => Ok(()),
//!     n => Err(format!("{n} streams, expected 2")),
//! })];
//!
//! let report = conformance::run(&[backend], &cases, work).await;
//! println!("{report}");
//! assert!(report.all_passed());
//! # }
//! ```

use std::{
    collections::BTreeMap,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{CancelToken, MediaBackend, MediaError, MediaOp, MediaOutput, NoProgress, Support};

type Setup = Box<dyn Fn(&Path) -> io::Result<MediaOp> + Send + Sync>;
type Check = Box<dyn Fn(&MediaOutput) -> Result<(), String> + Send + Sync>;

/// One thing a backend should be able to do: how to set it up, and how to
/// tell that the result is right.
pub struct Case {
    name: String,
    setup: Setup,
    check: Option<Check>,
}

impl Case {
    /// A case called `name`.
    ///
    /// `setup` is given an empty folder. It writes the case's input files
    /// there and returns the operation to run on them, with the output in
    /// the same folder. It is called once for every run of the case, each
    /// time with a new folder, so every backend starts from the same files.
    pub fn new(
        name: impl Into<String>,
        setup: impl Fn(&Path) -> io::Result<MediaOp> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            setup: Box::new(setup),
            check: None,
        }
    }

    /// Adds the case's own check of a finished output. `Err` holds what is
    /// wrong, in words for the table.
    pub fn check(
        mut self,
        check: impl Fn(&MediaOutput) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.check = Some(Box::new(check));
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Debug for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Case")
            .field("name", &self.name)
            .field("check", &self.check.is_some())
            .finish_non_exhaustive()
    }
}

/// How one backend did on one case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The backend supports the case and every check passed.
    Passed,
    /// The backend said it does not support the case, so it was not run.
    Unsupported { reason: String },
    /// The backend said it supports the case and a check failed.
    Failed { reason: String },
}

/// The result of a conformance run: every case against every backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    backends: Vec<&'static str>,
    /// One row per case, with one cell per backend.
    rows: Vec<(String, Vec<Cell>)>,
}

/// One backend on one case.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cell {
    outcome: Outcome,
    /// What the real run returned, when the case passed.
    output: Option<MediaOutput>,
}

impl From<Outcome> for Cell {
    fn from(outcome: Outcome) -> Self {
        Self {
            outcome,
            output: None,
        }
    }
}

impl Report {
    /// The backends, in the order they were given.
    pub fn backends(&self) -> &[&'static str] {
        &self.backends
    }

    /// The case names, in the order they were given.
    pub fn cases(&self) -> impl Iterator<Item = &str> {
        self.rows.iter().map(|(case, _)| case.as_str())
    }

    /// How `backend` did on `case`.
    pub fn outcome(&self, case: &str, backend: &str) -> Option<&Outcome> {
        self.cell(case, backend).map(|cell| &cell.outcome)
    }

    /// What `backend` wrote for `case`: `None` when it did not pass the
    /// case. The file is still there, in the folder the run was given.
    pub fn output(&self, case: &str, backend: &str) -> Option<&MediaOutput> {
        self.cell(case, backend)?.output.as_ref()
    }

    fn cell(&self, case: &str, backend: &str) -> Option<&Cell> {
        let column = self.backends.iter().position(|name| *name == backend)?;
        let (_, cells) = self.rows.iter().find(|(name, _)| name == case)?;
        cells.get(column)
    }

    /// True when no backend failed a case it said it supports.
    pub fn all_passed(&self) -> bool {
        self.failures().is_empty()
    }

    /// Every failure as (case, backend, what went wrong).
    pub fn failures(&self) -> Vec<(&str, &'static str, &str)> {
        self.cells()
            .filter_map(|(case, backend, outcome)| match outcome {
                Outcome::Failed { reason } => Some((case, backend, reason.as_str())),
                _ => None,
            })
            .collect()
    }

    fn cells(&self) -> impl Iterator<Item = (&str, &'static str, &Outcome)> {
        self.rows.iter().flat_map(|(case, cells)| {
            self.backends
                .iter()
                .zip(cells)
                .map(|(backend, cell)| (case.as_str(), *backend, &cell.outcome))
        })
    }
}

/// The table: one line per case, one column per backend, `pass`, `FAIL`
/// or `-` (not supported) in each cell, then the reasons.
impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let first = self
            .cases()
            .map(|case| case.chars().count())
            .chain(["case".len()])
            .max()
            .unwrap_or(0);
        // Wide enough for the name and for "pass" or "FAIL".
        let widths: Vec<usize> = self.backends.iter().map(|name| name.len().max(4)).collect();

        // Cells are padded to line the columns up, and the padding after
        // the last one is dropped.
        let mut line = format!("{:first$}", "case");
        for (backend, width) in self.backends.iter().zip(&widths) {
            line.push_str(&format!("  {backend:width$}"));
        }
        writeln!(f, "{}", line.trim_end())?;
        for (case, cells) in &self.rows {
            let mut line = format!("{case:first$}");
            for (cell, width) in cells.iter().zip(&widths) {
                let cell = match cell.outcome {
                    Outcome::Passed => "pass",
                    Outcome::Unsupported { .. } => "-",
                    Outcome::Failed { .. } => "FAIL",
                };
                line.push_str(&format!("  {cell:width$}"));
            }
            writeln!(f, "{}", line.trim_end())?;
        }

        let mut heading = true;
        for (case, backend, reason) in self.failures() {
            if std::mem::take(&mut heading) {
                writeln!(f, "\nfailed:")?;
            }
            writeln!(f, "  {case} on {backend}: {reason}")?;
        }
        let mut heading = true;
        for (case, backend, outcome) in self.cells() {
            if let Outcome::Unsupported { reason } = outcome {
                if std::mem::take(&mut heading) {
                    writeln!(f, "\nnot supported:")?;
                }
                writeln!(f, "  {case} on {backend}: {reason}")?;
            }
        }
        Ok(())
    }
}

/// Runs every case on every backend that says it supports it, and reports
/// how each did.
///
/// `work` is a folder the harness may fill: it makes one folder per case,
/// backend and step below it (clearing one left by an earlier run) and
/// leaves them in place afterwards, so a failed output can be looked at.
/// Point it into the build's own temporary folder.
///
/// The returned future can be driven by any executor the backends
/// themselves work under.
pub async fn run(backends: &[Arc<dyn MediaBackend>], cases: &[Case], work: &Path) -> Report {
    let mut rows = Vec::with_capacity(cases.len());
    for (index, case) in cases.iter().enumerate() {
        let folder = work.join(format!("{:02}-{}", index + 1, slug(&case.name)));
        let mut cells = Vec::with_capacity(backends.len());
        for backend in backends {
            cells.push(run_case(backend.as_ref(), case, &folder).await);
        }
        rows.push((case.name.clone(), cells));
    }
    Report {
        backends: backends.iter().map(|backend| backend.name()).collect(),
        rows,
    }
}

async fn run_case(backend: &dyn MediaBackend, case: &Case, folder: &Path) -> Cell {
    let dir = folder.join(format!("{}-cancelled", backend.name()));
    let op = match set_up(case, &dir) {
        Ok(op) => op,
        Err(reason) => return Outcome::Failed { reason }.into(),
    };
    // The question needs the operation's shape only; `supports` opens nothing.
    if let Support::No { reason } = backend.supports(&op.spec()) {
        // Nothing will run here, so the files set up for it can go.
        let _ = fs::remove_dir_all(&dir);
        return Outcome::Unsupported { reason }.into();
    }
    let steps = async {
        cancelled_before_the_start(backend, op, &dir).await?;
        missing_input(backend, case, folder).await?;
        real_run(backend, case, folder).await
    };
    match steps.await {
        Ok(output) => Cell {
            outcome: Outcome::Passed,
            output: Some(output),
        },
        Err(reason) => Outcome::Failed { reason }.into(),
    }
}

async fn cancelled_before_the_start(
    backend: &dyn MediaBackend,
    op: MediaOp,
    dir: &Path,
) -> Result<(), String> {
    let step = "cancelled before the start";
    let before = snapshot(dir)?;

    let cancel = CancelToken::new();
    cancel.cancel();
    match backend.run(op, &NoProgress, cancel).await {
        Err(MediaError::Cancelled) => {}
        Ok(_) => return Err(format!("{step}: the run went ahead and succeeded")),
        Err(other) => return Err(format!("{step}: expected a cancel, got: {other}")),
    }
    match changes(&before, &snapshot(dir)?, None).as_slice() {
        [] => Ok(()),
        changed => Err(format!("{step}: {}", changed.join(", "))),
    }
}

async fn missing_input(
    backend: &dyn MediaBackend,
    case: &Case,
    folder: &Path,
) -> Result<(), String> {
    let step = "an input is missing";
    let dir = folder.join(format!("{}-missing", backend.name()));
    let op = set_up(case, &dir)?;
    let Some(missing) = op.input_paths().first().map(|path| path.to_path_buf()) else {
        // An operation that reads no file has no input to lose.
        return Ok(());
    };
    fs::remove_file(&missing).map_err(|e| format!("{step}: could not remove it: {e}"))?;
    let before = snapshot(&dir)?;

    match backend.run(op, &NoProgress, CancelToken::new()).await {
        Err(MediaError::InputMissing { path }) if path == missing => {}
        Err(MediaError::InputMissing { path }) => {
            return Err(format!(
                "{step}: {} was reported missing, but {} is",
                path.display(),
                missing.display()
            ));
        }
        Ok(_) => return Err(format!("{step}: the run succeeded without it")),
        Err(other) => return Err(format!("{step}: expected a missing input, got: {other}")),
    }
    match changes(&before, &snapshot(&dir)?, None).as_slice() {
        [] => Ok(()),
        changed => Err(format!("{step}: {}", changed.join(", "))),
    }
}

async fn real_run(
    backend: &dyn MediaBackend,
    case: &Case,
    folder: &Path,
) -> Result<MediaOutput, String> {
    let dir = folder.join(backend.name());
    let op = set_up(case, &dir)?;
    let out = op.out().clone();
    let Ok(out_in_dir) = out.path.strip_prefix(&dir).map(Path::to_path_buf) else {
        return Err(format!(
            "the case writes to {}, outside the folder it was given",
            out.path.display()
        ));
    };
    let before = snapshot(&dir)?;

    let output = match backend.run(op, &NoProgress, CancelToken::new()).await {
        Ok(output) => output,
        Err(MediaError::Unsupported(_)) => {
            return Err("the backend said yes, then refused the operation".into());
        }
        Err(error) => return Err(error.to_string()),
    };
    if output.path != out.path {
        return Err(format!(
            "the output is reported at {}, not at {}",
            output.path.display(),
            out.path.display()
        ));
    }
    if output.container != out.container {
        return Err(format!(
            "the output is reported as {}, not as {}",
            output.container, out.container
        ));
    }
    let after = snapshot(&dir)?;
    match after.get(&out_in_dir) {
        None => return Err("the run succeeded but the output file is not there".into()),
        Some(Entry::Folder) => return Err("the output is a folder, not a file".into()),
        Some(Entry::File(bytes)) if bytes.is_empty() => {
            return Err("the output file is empty".into());
        }
        Some(Entry::File(_)) => {}
    }
    let changed = changes(&before, &after, Some(&out_in_dir));
    if !changed.is_empty() {
        return Err(changed.join(", "));
    }
    if let Some(check) = &case.check {
        check(&output)?;
    }
    Ok(output)
}

/// Makes `dir` new and empty and lets the case put its files there.
fn set_up(case: &Case, dir: &Path) -> Result<MediaOp, String> {
    let fresh = || {
        if dir.exists() {
            fs::remove_dir_all(dir)?;
        }
        fs::create_dir_all(dir)?;
        (case.setup)(dir)
    };
    fresh().map_err(|e| format!("could not set the case up in {}: {e}", dir.display()))
}

/// What sits at one path below a folder.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    /// A file, with its bytes. Fixture files are small, so holding them all
    /// is fine.
    File(Vec<u8>),
    /// A folder. Recorded for itself, so that an empty one a backend made
    /// and forgot is seen too.
    Folder,
}

/// Everything below a folder, files and folders, by path inside it.
type Snapshot = BTreeMap<PathBuf, Entry>;

fn snapshot(dir: &Path) -> Result<Snapshot, String> {
    fn walk(root: &Path, dir: &Path, entries: &mut Snapshot) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let inside = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
            if path.is_dir() {
                entries.insert(inside, Entry::Folder);
                walk(root, &path, entries)?;
            } else {
                entries.insert(inside, Entry::File(fs::read(&path)?));
            }
        }
        Ok(())
    }
    let mut entries = Snapshot::new();
    walk(dir, dir, &mut entries)
        .map_err(|e| format!("could not read the folder {}: {e}", dir.display()))?;
    Ok(entries)
}

/// What differs between two snapshots, in words, leaving out the one file
/// that is allowed to be new or different. A folder is named as one
/// (`the folder tmp`), so it is not taken for a file.
fn changes(before: &Snapshot, after: &Snapshot, allowed: Option<&Path>) -> Vec<String> {
    let named = |path: &Path, entry: &Entry| match entry {
        Entry::File(_) => path.display().to_string(),
        Entry::Folder => format!("the folder {}", path.display()),
    };
    let mut changed = Vec::new();
    for (path, entry) in after {
        if Some(path.as_path()) == allowed {
            continue;
        }
        match before.get(path) {
            None => changed.push(format!("{} was left behind", named(path, entry))),
            // Other bytes, or a file where a folder was and the reverse.
            Some(old) if old != entry => changed.push(format!("{} was changed", path.display())),
            Some(_) => {}
        }
    }
    for (path, entry) in before {
        if Some(path.as_path()) != allowed && !after.contains_key(path) {
            changed.push(format!("{} was removed", named(path, entry)));
        }
    }
    changed
}

/// A case name as a folder name: letters and digits kept, the rest dashes.
fn slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug("Merge H.264 + AAC -> MP4"), "merge-h-264-aac-mp4");
        assert_eq!(slug("  tag  "), "tag");
        assert_eq!(slug("../../etc"), "etc");
        assert_eq!(slug(""), "");
    }

    #[test]
    fn changes_between_snapshots() {
        let files = |list: &[(&str, &str)]| -> Snapshot {
            list.iter()
                .map(|(path, bytes)| (PathBuf::from(path), Entry::File(bytes.as_bytes().to_vec())))
                .collect()
        };
        let before = files(&[("in.ts", "abc"), ("cover.jpg", "j")]);
        assert!(changes(&before, &before, None).is_empty());

        let after = files(&[("in.ts", "abX"), ("out.mp4", "o"), ("out.mp4.part", "o")]);
        assert_eq!(
            changes(&before, &after, Some(Path::new("out.mp4"))),
            [
                "in.ts was changed",
                "out.mp4.part was left behind",
                "cover.jpg was removed"
            ]
        );
        // The output may also replace a file that was there.
        let replaced = files(&[("in.ts", "new"), ("cover.jpg", "j")]);
        assert!(changes(&before, &replaced, Some(Path::new("in.ts"))).is_empty());
        assert_eq!(changes(&before, &replaced, None), ["in.ts was changed"]);
    }

    #[test]
    fn folders_count_between_snapshots() {
        let entries = |list: &[(&str, Option<&str>)]| -> Snapshot {
            list.iter()
                .map(|(path, bytes)| {
                    let entry = match bytes {
                        Some(bytes) => Entry::File(bytes.as_bytes().to_vec()),
                        None => Entry::Folder,
                    };
                    (PathBuf::from(path), entry)
                })
                .collect()
        };
        let before = entries(&[("parts", None), ("parts/1.ts", Some("one"))]);
        assert!(changes(&before, &before, None).is_empty());

        // An empty folder is a change, and so is one with a file in it.
        let after = entries(&[
            ("parts", None),
            ("parts/1.ts", Some("one")),
            ("out.mp4", Some("o")),
            ("tmp", None),
            ("work", None),
            ("work/a.part", Some("a")),
        ]);
        assert_eq!(
            changes(&before, &after, Some(Path::new("out.mp4"))),
            [
                "the folder tmp was left behind",
                "the folder work was left behind",
                "work/a.part was left behind",
            ]
        );

        let gone = entries(&[]);
        assert_eq!(
            changes(&before, &gone, None),
            ["the folder parts was removed", "parts/1.ts was removed"]
        );

        // A file where a folder was, and a folder where a file was.
        let swapped = entries(&[("parts", Some("x"))]);
        assert_eq!(
            changes(&before, &swapped, None),
            ["parts was changed", "parts/1.ts was removed"]
        );
        let file = entries(&[("clip.mp4", Some("movie"))]);
        let folder = entries(&[("clip.mp4", None)]);
        assert_eq!(changes(&file, &folder, None), ["clip.mp4 was changed"]);
    }

    fn passed(path: &str) -> Cell {
        Cell {
            outcome: Outcome::Passed,
            output: Some(MediaOutput::new(path, crate::Container::Mp4, vec![])),
        }
    }

    fn report() -> Report {
        Report {
            backends: vec!["cutlass", "ffmpeg"],
            rows: vec![
                (
                    "merge to MP4".into(),
                    vec![passed("cutlass/out.mp4"), passed("ffmpeg/out.mp4")],
                ),
                (
                    "merge to WebM".into(),
                    vec![
                        Outcome::Unsupported {
                            reason: "WebM isn't built yet".into(),
                        }
                        .into(),
                        Outcome::Failed {
                            reason: "the output file is empty".into(),
                        }
                        .into(),
                    ],
                ),
            ],
        }
    }

    #[test]
    fn the_report_is_a_table_of_case_against_backend() {
        assert_eq!(
            report().to_string(),
            "\
case           cutlass  ffmpeg
merge to MP4   pass     pass
merge to WebM  -        FAIL

failed:
  merge to WebM on ffmpeg: the output file is empty

not supported:
  merge to WebM on cutlass: WebM isn't built yet
"
        );
    }

    #[test]
    fn the_report_answers_by_case_and_backend() {
        let report = report();
        assert_eq!(report.backends(), ["cutlass", "ffmpeg"]);
        assert_eq!(
            report.cases().collect::<Vec<_>>(),
            ["merge to MP4", "merge to WebM"]
        );
        assert_eq!(
            report.outcome("merge to MP4", "ffmpeg"),
            Some(&Outcome::Passed)
        );
        assert_eq!(
            report.outcome("merge to WebM", "cutlass"),
            Some(&Outcome::Unsupported {
                reason: "WebM isn't built yet".into()
            })
        );
        assert_eq!(report.outcome("merge to MP4", "gstreamer"), None);
        assert_eq!(report.outcome("tag", "ffmpeg"), None);
        let written = |case, backend| Some(report.output(case, backend)?.path.as_path());
        assert_eq!(
            written("merge to MP4", "ffmpeg"),
            Some(Path::new("ffmpeg/out.mp4"))
        );
        assert_eq!(written("merge to WebM", "cutlass"), None);
        assert_eq!(written("merge to WebM", "ffmpeg"), None);
        assert_eq!(written("tag", "ffmpeg"), None);
        assert!(!report.all_passed());
        assert_eq!(
            report.failures(),
            [("merge to WebM", "ffmpeg", "the output file is empty")]
        );
    }

    #[test]
    fn a_report_without_failures_passes_even_with_gaps() {
        let mut report = report();
        report.rows[1].1[1] = passed("ffmpeg/out.webm");
        assert!(report.all_passed());
        assert!(!report.to_string().contains("failed:"));
        assert!(report.to_string().contains("not supported:"));
    }
}
