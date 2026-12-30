//! Writing WebVTT and SRT.

use std::fmt::Write;

use crate::model::{Span, Text, Track};
use crate::srt;

impl Track {
    /// The track as a WebVTT file. Read again, it gives the same track.
    ///
    /// Signs that mean something in WebVTT are written as references, which
    /// are longer. A cue of thousands of them can pass
    /// [`Limits::max_cue_bytes`](crate::Limits::max_cue_bytes) when it is read
    /// again, though it did not before.
    ///
    /// Cues without words or without a time to show them are not written.
    pub fn to_webvtt(&self) -> String {
        let mut out = "WEBVTT\n".to_owned();
        for cue in self.cues.iter().filter(|cue| cue.is_shown()) {
            out.push('\n');
            write_time(&mut out, cue.start, '.');
            out.push_str(" --> ");
            write_time(&mut out, cue.end, '.');
            out.push('\n');
            let mut speaker = None;
            for (index, span) in cue.text.spans().iter().enumerate() {
                if index > 0 && speaker != span.speaker.as_deref() && speaker.is_some() {
                    out.push_str("</v>");
                }
                // A line break belongs behind the end of what was said.
                if index > 0 && ends_line(&cue.text, index - 1) {
                    out.push('\n');
                }
                if speaker != span.speaker.as_deref() {
                    speaker = span.speaker.as_deref();
                    if let Some(name) = speaker {
                        out.push_str("<v ");
                        escape(name, &mut out);
                        out.push('>');
                    }
                }
                write_span(&mut out, span, escape);
            }
            if speaker.is_some() {
                out.push_str("</v>");
            }
            out.push('\n');
        }
        out
    }

    /// The track as an SRT file, with bold, italic and underlined words. Read
    /// again, it gives the same track without the names of the speakers,
    /// which SRT has no place for. For very long cues the same is true as in
    /// [`to_webvtt`](Self::to_webvtt).
    ///
    /// Cues without words or without a time to show them are not written.
    pub fn to_srt(&self) -> String {
        let mut out = String::new();
        let shown = self.cues.iter().filter(|cue| cue.is_shown());
        for (index, cue) in shown.enumerate() {
            if index > 0 {
                out.push('\n');
            }
            // Writing to a string cannot fail.
            let _ = writeln!(out, "{}", index + 1);
            write_time(&mut out, cue.start, ',');
            out.push_str(" --> ");
            write_time(&mut out, cue.end, ',');
            out.push('\n');
            let spans = cue.text.spans();
            let text: Text = spans
                .iter()
                .map(|span| Span {
                    speaker: None,
                    ..span.clone()
                })
                .collect();
            // Words that would be read as the times of another cue.
            let words = text.words();
            let has_arrow = words.lines().any(|line| {
                line.contains("-->") || srt::timing(line).is_some() || srt::is_like_timing(line)
            });
            let mut written = String::new();
            for (index, span) in text.spans().iter().enumerate() {
                if index > 0 && ends_line(&text, index - 1) {
                    written.push('\n');
                }
                write_span(&mut written, span, |words, out| {
                    if has_arrow {
                        let from = out.len();
                        srt::escape(words, out);
                        let escaped = out.split_off(from);
                        out.push_str(&escaped.replace("->", "-&gt;"));
                    } else {
                        srt::escape(words, out);
                    }
                });
            }
            srt::hide_times(&written, &mut out);
            out.push('\n');
        }
        out
    }
}

fn ends_line(text: &Text, span: usize) -> bool {
    text.spans()[span].text.ends_with('\n')
}

/// Writes a span with its marks, but without a line break at its end.
fn write_span(out: &mut String, span: &Span, escape: impl Fn(&str, &mut String)) {
    let marks = [
        (span.style.bold, "b"),
        (span.style.italic, "i"),
        (span.style.underline, "u"),
    ];
    for (is_set, mark) in marks {
        if is_set {
            let _ = write!(out, "<{mark}>");
        }
    }
    escape(span.text.strip_suffix('\n').unwrap_or(&span.text), out);
    for (is_set, mark) in marks.into_iter().rev() {
        if is_set {
            let _ = write!(out, "</{mark}>");
        }
    }
}

/// The three signs that mean something in WebVTT. Without them there is no
/// arrow in the words either.
fn escape(words: &str, out: &mut String) {
    for character in words.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

fn write_time(out: &mut String, time: u64, point: char) {
    let (seconds, thousandths) = (time / 1000, time % 1000);
    let (minutes, seconds) = (seconds / 60, seconds % 60);
    let (hours, minutes) = (minutes / 60, minutes % 60);
    let _ = write!(
        out,
        "{hours:02}:{minutes:02}:{seconds:02}{point}{thousandths:03}"
    );
}
