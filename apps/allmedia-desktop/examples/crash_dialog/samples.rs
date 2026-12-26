//! Reports of crashes that never happened, as they are written to the disk.

use std::fmt::Write;

/// A report to look at.
pub(crate) struct Sample {
    pub(crate) name: &'static str,
    pub(crate) text: fn() -> String,
}

pub(crate) const SAMPLES: &[Sample] = &[
    sample("short", short),
    sample("long", long),
    sample("hostile", hostile),
    sample("lines", lines),
    sample("one-line", one_line),
];

const fn sample(name: &'static str, text: fn() -> String) -> Sample {
    Sample { name, text }
}

/// The start of a report.
fn report(thread: &str, place: &str, message: &str) -> String {
    format!(
        "All Media Downloader 0.1.0 crash report\n\nTime: 2026-12-25T09:55:19.123Z\nSystem: \
         macos aarch64\nEnded the app: yes\nThread: {thread}\nPlace: {place}\nMessage: {message}\n"
    )
}

fn short() -> String {
    report(
        "main",
        "apps/allmedia-desktop/src/view/list.rs:108:13",
        "index out of bounds: the len is 3 but the index is 3",
    )
}

/// As long as the app makes them.
fn long() -> String {
    let mut text = report(
        "tokio-runtime-worker",
        "crates/allmedia-core/src/actor/downloads.rs:412:9",
        "a download has no segments: Job { state: Downloading, total: Some(73400320) }",
    );
    text.push_str("\nBacktrace, counted from allmedia_log::crash::on_panic:\n");
    for frame in 0..90 {
        let _ = writeln!(
            text,
            "{}: +0x{:x} <allmedia_core::actor::downloads::Running<allmedia_engine::Task> as \
             core::future::future::Future>::poll::{{{{closure}}}}",
            frame + 11,
            0x5_ed50 + frame * 0x1a4,
        );
    }
    text.push_str("\nThe last lines of the log:\n");
    for line in 0..200 {
        let _ = writeln!(
            text,
            "2026-12-25T09:{:02}:{:02}.473Z INFO  allmedia_engine::segments segment done \
             job={line} from https://media.example/…",
            line / 60,
            line % 60,
        );
    }
    text
}

/// What nobody writes on purpose, or somebody does.
fn hostile() -> String {
    let mut text = report(
        "\u{1b}[31mred\u{1b}[0m",
        "C:\\Users\\Ama\\src\\main.rs:1:2",
        "a\tb\u{0}c\u{7f}d\u{8}e, invoice\u{202e}fdp.exe, \u{200b}\u{feff}nothing here",
    );
    text.push_str("\nBacktrace, counted from allmedia_log::crash::on_panic:\n");
    let _ = writeln!(text, "{}", "a_name_without_an_end".repeat(500));
    let _ = writeln!(text, "{}", "映画の題名はとても長い".repeat(200));
    let _ = writeln!(text, "{}", "\u{1f469}\u{200d}\u{1f680}".repeat(300));
    let _ = writeln!(text, "e{}", "\u{301}".repeat(3000));
    let _ = writeln!(text, "فيلم طويل جدا file.mp4 {}", "من البداية ".repeat(60));
    // Many letters that are all different, for the box to measure.
    let different = ('\u{4e00}'..'\u{9fff}').step_by(3).take(5000);
    text.extend(different);
    text.push_str("\r\none\rtwo\r\n\n\n\n");
    let _ = writeln!(text, "{}end", " ".repeat(3000));
    text
}

/// 10,000 lines.
fn lines() -> String {
    let mut text = short();
    for line in 0..10_000 {
        let _ = writeln!(text, "line {line}");
    }
    text
}

/// A line of 100 KB.
fn one_line() -> String {
    let words = "the quick brown fox jumps over 13 lazy dogs ";
    let all = words.repeat(100 * 1024 / words.len() + 1);
    report("main", "src/main.rs:1:2", &all)
}
