//! The conformance harness, against toy backends that really write files:
//! one that keeps the contract, and the same one breaking a rule at a time.

mod support;

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use allmedia_media::{
    AudioCodec, BoxFuture, CancelToken, Container, Input, MediaBackend, MediaError, MediaOp,
    MediaOutput, MediaRouter, OpKind, OpSpec, Output, Progress, ProgressSink, StreamDesc, Support,
    VideoCodec,
    conformance::{self, Case, Outcome, Report},
};
use support::{block_on, scratch};

/// One way to break the contract.
#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    /// Runs even though the token is cancelled.
    IgnoresCancel,
    /// Writes the output, then notices the cancel.
    WritesBeforeCancel,
    /// Leaves its temporary file next to the output.
    LeavesTemp,
    /// Makes a folder to work in next to the output and never removes it.
    LeavesTempFolder,
    /// Says the output is somewhere else.
    WrongPath,
    /// Says the output is another container.
    WrongContainer,
    /// Writes into an input.
    TouchesInput,
    /// Deletes the inputs when it is done.
    DeletesInputs,
    /// Reports a missing input as a failure of its own.
    HidesMissingInput,
    /// Skips inputs that are not there.
    SkipsMissingInput,
    /// Returns success without writing anything.
    WritesNothing,
    /// Writes a file with nothing in it.
    WritesEmpty,
    /// Says yes, then refuses once it has looked at the files.
    Refuses,
}

/// Joins segments and remuxes by copying bytes, which is all a test of the
/// file handling needs.
struct Toy {
    name: &'static str,
    fault: Fault,
    runs: AtomicUsize,
}

impl Toy {
    fn new(name: &'static str, fault: Fault) -> Arc<Self> {
        Arc::new(Self {
            name,
            fault,
            runs: AtomicUsize::new(0),
        })
    }

    fn good(name: &'static str) -> Arc<Self> {
        Self::new(name, Fault::None)
    }

    fn work(&self, op: &MediaOp, progress: &dyn ProgressSink, cancel: &CancelToken) -> Done {
        let fault = self.fault;
        if cancel.is_cancelled()
            && fault != Fault::IgnoresCancel
            && fault != Fault::WritesBeforeCancel
        {
            return Err(MediaError::Cancelled);
        }
        let streams = op.spec().inputs;
        let inputs = op.input_paths();
        let out = op.out();

        let mut bytes = Vec::new();
        for (done, path) in inputs.iter().enumerate() {
            match fs::read(path) {
                Ok(piece) => bytes.extend(piece),
                Err(_) if fault == Fault::SkipsMissingInput => {}
                Err(e) if fault == Fault::HidesMissingInput => {
                    return Err(MediaError::backend(self.name, e.to_string()));
                }
                Err(e) => return Err(MediaError::input(*path, &e)),
            }
            progress.report(Progress::of(done as u64 + 1, inputs.len() as u64));
        }

        if fault == Fault::Refuses {
            let refused = MediaRouter::new(vec![]).plan(&op.spec());
            return Err(MediaError::Unsupported(
                refused.err().expect("an empty router"),
            ));
        }

        match fault {
            Fault::WritesNothing => return Ok(MediaOutput::of(out, streams)),
            Fault::WritesEmpty => bytes.clear(),
            Fault::WritesBeforeCancel => {
                fs::write(&out.path, &bytes).map_err(|e| MediaError::io(&out.path, e))?;
                if cancel.is_cancelled() {
                    return Err(MediaError::Cancelled);
                }
            }
            _ => {}
        }

        if fault == Fault::LeavesTempFolder {
            let folder = out.path.with_file_name("work");
            fs::create_dir(&folder).map_err(|e| MediaError::io(&folder, e))?;
        }

        // The contract: write under another name, then rename.
        let temp = temp_beside(&out.path);
        fs::write(&temp, &bytes).map_err(|e| MediaError::io(&temp, e))?;
        if fault == Fault::LeavesTemp {
            fs::copy(&temp, &out.path).map_err(|e| MediaError::io(&out.path, e))?;
        } else {
            fs::rename(&temp, &out.path).map_err(|e| MediaError::io(&out.path, e))?;
        }

        match fault {
            Fault::TouchesInput => {
                let first = inputs[0];
                let mut file = fs::OpenOptions::new()
                    .append(true)
                    .open(first)
                    .map_err(|e| MediaError::io(first, e))?;
                file.write_all(b"!").map_err(|e| MediaError::io(first, e))?;
            }
            Fault::DeletesInputs => {
                for path in &inputs {
                    fs::remove_file(path).map_err(|e| MediaError::io(*path, e))?;
                }
            }
            Fault::WrongPath => {
                return Ok(MediaOutput::new(
                    "/somewhere/else.mp4",
                    out.container,
                    streams,
                ));
            }
            Fault::WrongContainer => {
                return Ok(MediaOutput::new(&out.path, Container::Mkv, streams));
            }
            _ => {}
        }
        Ok(MediaOutput::of(out, streams))
    }
}

type Done = Result<MediaOutput, MediaError>;

fn temp_beside(path: &Path) -> PathBuf {
    let name = path.file_name().expect("a file name").to_string_lossy();
    path.with_file_name(format!(".{name}.part"))
}

impl MediaBackend for Toy {
    fn name(&self) -> &'static str {
        self.name
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        match spec.kind {
            OpKind::JoinSegments | OpKind::Remux if spec.out == Container::Mp4 => Support::Yes,
            OpKind::JoinSegments | OpKind::Remux => {
                Support::no(format!("Can't write {}", spec.out))
            }
            other => Support::no(format!("Can't {other}")),
        }
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Done> {
        Box::pin(async move {
            self.runs.fetch_add(1, Ordering::SeqCst);
            self.work(&op, progress, &cancel)
        })
    }
}

fn streams() -> Vec<StreamDesc> {
    vec![
        StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4),
        StreamDesc::audio(AudioCodec::Aac).in_container(Container::Mp4),
    ]
}

/// Three pieces in a folder of their own, joined into one MP4.
fn join_case() -> Case {
    Case::new("join pieces into MP4", |dir: &Path| {
        let parts = dir.join("parts");
        fs::create_dir(&parts)?;
        fs::write(parts.join("init.mp4"), b"init;")?;
        fs::write(parts.join("1.m4s"), b"one;")?;
        fs::write(parts.join("2.m4s"), b"two;")?;
        Ok(MediaOp::JoinSegments {
            init: Some(parts.join("init.mp4")),
            segments: vec![parts.join("1.m4s"), parts.join("2.m4s")],
            streams: streams(),
            out: Output::new(dir.join("clip.mp4"), Container::Mp4),
        })
    })
    .check(|output| {
        let bytes = fs::read(&output.path).map_err(|e| e.to_string())?;
        if bytes != b"init;one;two;" {
            return Err(format!(
                "the pieces are not joined in order: {:?}",
                String::from_utf8_lossy(&bytes)
            ));
        }
        if output.streams != streams() {
            return Err(format!("unexpected streams: {:?}", output.streams));
        }
        Ok(())
    })
}

/// A file rewritten over itself.
fn in_place_case() -> Case {
    Case::new("remux MP4 in place", |dir: &Path| {
        let file = dir.join("clip.mp4");
        fs::write(&file, b"movie")?;
        Ok(MediaOp::Remux {
            input: Input::new(&file, streams()),
            out: Output::new(&file, Container::Mp4),
        })
    })
}

/// Something the toy says no to.
fn webm_case() -> Case {
    Case::new("remux to WebM", |dir: &Path| {
        fs::write(dir.join("clip.mp4"), b"movie")?;
        Ok(MediaOp::Remux {
            input: Input::new(dir.join("clip.mp4"), streams()),
            out: Output::new(dir.join("clip.webm"), Container::WebM),
        })
    })
}

fn run(backends: &[&Arc<Toy>], cases: &[Case], work: &str) -> Report {
    let backends: Vec<Arc<dyn MediaBackend>> = backends
        .iter()
        .map(|toy| Arc::clone(toy) as Arc<dyn MediaBackend>)
        .collect();
    block_on(conformance::run(&backends, cases, &scratch(work)))
}

/// What the harness says about a toy with this fault on the join case.
fn verdict(fault: Fault, work: &str) -> String {
    let toy = Toy::new("toy", fault);
    let report = run(&[&toy], &[join_case()], work);
    match report.outcome("join pieces into MP4", "toy") {
        Some(Outcome::Failed { reason }) => reason.clone(),
        other => panic!("expected a failure, got {other:?}\n{report}"),
    }
}

#[test]
fn a_backend_that_keeps_the_contract_passes() {
    let toy = Toy::good("toy");
    let report = run(&[&toy], &[join_case(), in_place_case()], "good");

    println!("{report}");
    assert!(report.all_passed(), "{report}");
    assert_eq!(
        report.outcome("join pieces into MP4", "toy"),
        Some(&Outcome::Passed)
    );
    assert_eq!(
        report.outcome("remux MP4 in place", "toy"),
        Some(&Outcome::Passed)
    );
    // Each case is run three times: cancelled, with an input missing, for real.
    assert_eq!(toy.runs.load(Ordering::SeqCst), 6);
}

#[test]
fn a_case_the_backend_does_not_support_is_not_run() {
    let toy = Toy::good("toy");
    let report = run(&[&toy], &[webm_case()], "unsupported");

    assert_eq!(
        report.outcome("remux to WebM", "toy"),
        Some(&Outcome::Unsupported {
            reason: "Can't write WebM".into()
        })
    );
    // A gap is not a failure.
    assert!(report.all_passed());
    assert_eq!(toy.runs.load(Ordering::SeqCst), 0);
}

#[test]
fn the_table_shows_which_backend_handles_which_case() {
    let good = Toy::good("good");
    let leaky = Toy::new("leaky", Fault::LeavesTemp);
    let report = run(
        &[&good, &leaky],
        &[join_case(), webm_case(), in_place_case()],
        "table",
    );

    assert_eq!(report.backends(), ["good", "leaky"]);
    assert_eq!(
        report.to_string(),
        "\
case                  good  leaky
join pieces into MP4  pass  FAIL
remux to WebM         -     -
remux MP4 in place    pass  FAIL

failed:
  join pieces into MP4 on leaky: .clip.mp4.part was left behind
  remux MP4 in place on leaky: .clip.mp4.part was left behind

not supported:
  remux to WebM on good: Can't write WebM
  remux to WebM on leaky: Can't write WebM
"
    );
    assert!(!report.all_passed());
}

#[test]
fn every_backend_starts_from_the_same_files() {
    // The first backend deletes its inputs; the second must not notice.
    let wrecker = Toy::new("wrecker", Fault::DeletesInputs);
    let good = Toy::good("good");
    let report = run(&[&wrecker, &good], &[join_case()], "fresh");
    assert_eq!(
        report.outcome("join pieces into MP4", "good"),
        Some(&Outcome::Passed),
        "{report}"
    );
}

#[test]
fn the_outputs_are_left_to_look_at() {
    let toy = Toy::good("toy");
    let work = scratch("kept");
    let backends: Vec<Arc<dyn MediaBackend>> = vec![toy];
    let cases = [join_case()];
    // The run can be handed to an executor that moves it between threads.
    let run: BoxFuture<'_, Report> = Box::pin(conformance::run(&backends, &cases, &work));
    let report = block_on(run);
    assert!(report.all_passed(), "{report}");
    let output = work.join("01-join-pieces-into-mp4/toy/clip.mp4");
    assert_eq!(fs::read(&output).expect("the output"), b"init;one;two;");
    // The report says where, with all the run gave back.
    assert_eq!(
        report.output("join pieces into MP4", "toy"),
        Some(&MediaOutput::new(output, Container::Mp4, streams()))
    );
}

#[test]
fn only_an_output_that_passed_is_handed_out() {
    let (good, leaky) = (Toy::good("good"), Toy::new("leaky", Fault::LeavesTemp));
    let report = run(&[&good, &leaky], &[join_case(), webm_case()], "handed-out");
    let has = |case, backend| report.output(case, backend).is_some();
    assert!(has("join pieces into MP4", "good"), "{report}");
    assert!(!has("join pieces into MP4", "leaky"), "{report}");
    assert!(!has("remux to WebM", "good"), "{report}");
}

#[test]
fn running_when_cancelled_fails() {
    assert_eq!(
        verdict(Fault::IgnoresCancel, "ignores-cancel"),
        "cancelled before the start: the run went ahead and succeeded"
    );
}

#[test]
fn output_left_after_a_cancel_fails() {
    assert_eq!(
        verdict(Fault::WritesBeforeCancel, "writes-before-cancel"),
        "cancelled before the start: clip.mp4 was left behind"
    );
}

#[test]
fn a_temporary_file_left_behind_fails() {
    assert_eq!(
        verdict(Fault::LeavesTemp, "leaves-temp"),
        ".clip.mp4.part was left behind"
    );
}

#[test]
fn a_temporary_folder_left_behind_fails() {
    // The folder is empty: there is no file in it to give it away.
    assert_eq!(
        verdict(Fault::LeavesTempFolder, "leaves-temp-folder"),
        "the folder work was left behind"
    );
}

#[test]
fn an_output_reported_elsewhere_fails() {
    let reason = verdict(Fault::WrongPath, "wrong-path");
    assert!(
        reason.starts_with("the output is reported at /somewhere/else.mp4, not at "),
        "{reason}"
    );
    assert_eq!(
        verdict(Fault::WrongContainer, "wrong-container"),
        "the output is reported as MKV, not as MP4"
    );
}

#[test]
fn a_changed_or_deleted_input_fails() {
    let slash = std::path::MAIN_SEPARATOR;
    assert_eq!(
        verdict(Fault::TouchesInput, "touches-input"),
        format!("parts{slash}init.mp4 was changed")
    );
    assert_eq!(
        verdict(Fault::DeletesInputs, "deletes-inputs"),
        format!(
            "parts{slash}1.m4s was removed, parts{slash}2.m4s was removed, \
             parts{slash}init.mp4 was removed"
        )
    );
}

#[test]
fn a_missing_input_reported_as_something_else_fails() {
    let reason = verdict(Fault::HidesMissingInput, "hides-missing");
    assert!(
        reason.starts_with("an input is missing: expected a missing input, got: toy failed: "),
        "{reason}"
    );
    assert_eq!(
        verdict(Fault::SkipsMissingInput, "skips-missing"),
        "an input is missing: the run succeeded without it"
    );
}

#[test]
fn a_success_without_a_real_output_fails() {
    assert_eq!(
        verdict(Fault::WritesNothing, "writes-nothing"),
        "the run succeeded but the output file is not there"
    );
    assert_eq!(
        verdict(Fault::WritesEmpty, "writes-empty"),
        "the output file is empty"
    );
}

#[test]
fn a_yes_followed_by_a_refusal_fails() {
    assert_eq!(
        verdict(Fault::Refuses, "refuses"),
        "the backend said yes, then refused the operation"
    );
}

#[test]
fn the_cases_own_check_decides_last() {
    let toy = Toy::good("toy");
    let picky = Case::new("join, checked hard", |dir: &Path| {
        fs::write(dir.join("1.ts"), b"one;")?;
        Ok(MediaOp::JoinSegments {
            init: None,
            segments: vec![dir.join("1.ts")],
            streams: streams(),
            out: Output::new(dir.join("clip.mp4"), Container::Mp4),
        })
    })
    .check(|output| match output.streams.len() {
        3 => Ok(()),
        n => Err(format!("{n} streams, expected 3")),
    });
    assert_eq!(picky.name(), "join, checked hard");

    let report = run(&[&toy], &[picky], "own-check");
    assert_eq!(
        report.failures(),
        [("join, checked hard", "toy", "2 streams, expected 3")]
    );
}

#[test]
fn a_case_that_cannot_be_set_up_fails_with_the_reason() {
    let toy = Toy::good("toy");
    let broken = Case::new("broken", |_: &Path| {
        Err(io::Error::other("the fixture is missing"))
    });
    let report = run(&[&toy], &[broken], "broken-setup");
    let Some(Outcome::Failed { reason }) = report.outcome("broken", "toy") else {
        panic!("{report}");
    };
    assert!(
        reason.starts_with("could not set the case up in "),
        "{reason}"
    );
    assert!(reason.ends_with(": the fixture is missing"), "{reason}");
    assert_eq!(toy.runs.load(Ordering::SeqCst), 0);
}

#[test]
fn a_case_that_writes_outside_its_folder_fails() {
    let toy = Toy::good("toy");
    let outside = scratch("outside-target").join("clip.mp4");
    let wanders = Case::new("wanders", move |dir: &Path| {
        fs::write(dir.join("1.ts"), b"one;")?;
        Ok(MediaOp::JoinSegments {
            init: None,
            segments: vec![dir.join("1.ts")],
            streams: streams(),
            out: Output::new(&outside, Container::Mp4),
        })
    });
    let report = run(&[&toy], &[wanders], "outside");
    let Some(Outcome::Failed { reason }) = report.outcome("wanders", "toy") else {
        panic!("{report}");
    };
    assert!(
        reason.ends_with("outside the folder it was given"),
        "{reason}"
    );
}
