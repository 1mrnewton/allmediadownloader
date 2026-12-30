//! Turns a subtitle file into SRT or WebVTT.
//!
//! ```text
//! cargo run -p allmedia-subtitles --example subtitles-convert -- <srt|vtt> <file>
//! ```
//!
//! The file is WebVTT, SRT or TTML, whatever its name says. The result goes to
//! the standard output, and what was left out to the standard error.

use std::process::ExitCode;

use allmedia_subtitles::{read_srt, read_ttml, read_webvtt};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [format, path] = arguments.as_slice() else {
        eprintln!("usage: subtitles-convert <srt|vtt> <file>");
        return ExitCode::from(2);
    };
    match run(format, path) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("subtitles-convert: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(format: &str, path: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let start = text.trim_start_matches('\u{feff}').trim_start();
    let subtitles = if start.starts_with("WEBVTT") {
        read_webvtt(&text)
    } else if start.starts_with('<') {
        read_ttml(&text)
    } else {
        read_srt(&text)
    }
    .map_err(|error| format!("{path}: {error}"))?;
    if let Some(place) = subtitles.first_left_out {
        eprintln!("{} cues left out, the first at {place}", subtitles.left_out);
    }
    match format {
        "srt" => Ok(subtitles.track.to_srt()),
        "vtt" => Ok(subtitles.track.to_webvtt()),
        other => Err(format!("{other}: write srt or vtt")),
    }
}
