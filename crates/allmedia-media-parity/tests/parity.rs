//! Every job through every backend, and the table of which does what.

mod support;

use std::{fs, path::Path, time::Instant};

use allmedia_media_ffmpeg::Status;
use allmedia_media_parity::{
    jobs,
    suite::{self, Cell, Compared, Parity, Row},
};

use support::Folder;

#[test]
fn both_backends_make_the_same_of_the_same_inputs() {
    let folder = Folder::new("parity");
    let ffmpeg = support::ffmpeg();
    let (status, started) = (ffmpeg.status().clone(), Instant::now());
    let parity = suite::run(ffmpeg, &jobs::all(), &folder.0).expect("prepared");
    println!("{parity}");
    println!("{status}; {:.1} s", started.elapsed().as_secs_f64());

    let problems = parity.problems();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
    if !matches!(status, Status::Ready(_)) || !parity.notes.is_empty() {
        return;
    }

    // Nothing that both take goes without a comparison.
    for row in parity.rows() {
        let took = row
            .cells
            .iter()
            .filter(|cell| !matches!(cell, Cell::Unsupported { .. }));
        assert_eq!(took.count() == 2, row.compared.is_some(), "{row:?}");
    }
    let same = parity
        .rows()
        .iter()
        .filter(|row| matches!(row.compared, Some(Compared::Same { .. })))
        .count();
    // A job whose files this ffmpeg can't make is not run, and says so.
    let skipped = parity.skipped.len();
    assert!(
        same + skipped >= 20,
        "{same} jobs with the same output from both, {skipped} not run"
    );

    // What was let pass is said, in the rows of one backend alone as well.
    let text = parity.to_string();
    let (_, said) = text
        .split_once("\ndifferent, and allowed to be:\n")
        .expect("something is allowed");
    let mut kinds = 0;
    for row in parity.rows() {
        let cells = row.cells.iter().filter_map(|cell| match cell {
            Cell::Pass { allowed } | Cell::Known { allowed, .. } => Some(allowed),
            _ => None,
        });
        for (kind, _) in cells.flatten() {
            assert!(said.contains(kind.what()), "{kind:?} of {}", row.job);
            kinds += 1;
        }
    }
    assert!(kinds > 0, "nothing was let pass against the inputs: {text}");

    // Not a failure: another change may have moved a job to another backend,
    // and it should not have to know about this file.
    if parity.skipped.is_empty() && !readme_shows(&parity) {
        println!("README.md shows another table than this one. Put this one in its place.");
    }
}

/// An install can lack ffprobe, and then nothing can be read. The jobs still
/// run, and nobody is told that anything was compared.
#[cfg(unix)]
#[test]
fn without_ffprobe_the_suite_says_that_nothing_was_compared() {
    let Status::Ready(tool) = support::ffmpeg().status().clone() else {
        return println!("skipped: there is no ffmpeg");
    };
    let folder = Folder::new("no-ffprobe");
    let alone = folder.0.join("ffmpeg");
    std::os::unix::fs::symlink(&tool.program, &alone).expect("a link to it");
    let ffmpeg = allmedia_media_ffmpeg::Discovery::new()
        .with_program(alone)
        .run();
    let parity = suite::run(ffmpeg, &jobs::all()[..1], &folder.0).expect("prepared");
    let text = parity.to_string();
    let pass = Cell::Pass { allowed: vec![] };
    assert_eq!(parity.rows()[0].cells, [pass.clone(), pass], "{text}");
    assert_eq!(parity.rows()[0].compared, None);
    let heads = text.lines().next().unwrap_or_default();
    assert!(heads.ends_with("  ffmpeg"), "no column for it: {text}");
    assert!(
        text.contains("\nnot done:\n  there is no ffprobe beside "),
        "{text}"
    );
}

fn readme_shows(parity: &Parity) -> bool {
    let readme = Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md");
    let readme = fs::read_to_string(readme).unwrap_or_default();
    let text = parity.to_string();
    let table = text.split("\n\n").next().unwrap_or_default();
    readme.replace("\r\n", "\n").contains(table.trim_end())
}

#[test]
fn without_ffmpeg_the_suite_passes_and_says_what_it_skipped() {
    let folder = Folder::new("without");
    let jobs = jobs::all();
    let parity = suite::run(support::no_ffmpeg(), &jobs, &folder.0).expect("prepared");
    let text = parity.to_string();
    assert_eq!(parity.problems(), [""; 0], "{text}");

    // The other backend still does its part, held to the contract alone.
    assert_eq!(parity.backends(), ["cutlass"]);
    let passed = |row: &&Row| matches!(row.cells[..], [Cell::Pass { .. }]);
    let passed = parity.rows().iter().filter(passed).count();
    assert!(passed >= 30, "{text}: {passed}");
    assert!(parity.rows().iter().all(|row| row.compared.is_none()));

    // And what was not done is said.
    assert!(
        text.contains(
            "\nnot done:\n  ffmpeg was not found: its column is left out, no output was read and \
             none were compared\n"
        ),
        "{text}"
    );
    let need_it = jobs.iter().filter(|job| !job.needs.is_empty());
    let skipped = parity.skipped.iter().map(|(job, _)| *job);
    assert!(skipped.eq(need_it.map(|job| job.name)), "{text}");
    assert!(
        text.contains("\n  merge VP9 + Opus into WebM: ffmpeg makes the files it starts from\n"),
        "{text}"
    );
}
