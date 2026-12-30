//! What the tests share.

#![allow(dead_code, clippy::unwrap_used)]

use allmedia_subtitles::{Subtitles, Text, Track};

/// Every cue on a line of its own: `1000-2000 words`. Words with marks or a
/// speaker stand in brackets: `[bi Ann|words]`. A line break is a `/`.
pub(crate) fn show(track: &Track) -> Vec<String> {
    track
        .cues
        .iter()
        .map(|cue| format!("{}-{} {}", cue.start, cue.end, show_text(&cue.text)))
        .collect()
}

fn show_text(text: &Text) -> String {
    let mut out = String::new();
    for span in text.spans() {
        let words = span.text.replace('\n', "/");
        let mut look = String::new();
        for (is_set, mark) in [
            (span.style.bold, 'b'),
            (span.style.italic, 'i'),
            (span.style.underline, 'u'),
        ] {
            if is_set {
                look.push(mark);
            }
        }
        if let Some(speaker) = &span.speaker {
            look.push(' ');
            look.push_str(speaker);
        }
        if look.is_empty() {
            out.push_str(&words);
        } else {
            out.push_str(&format!("[{look}|{words}]"));
        }
    }
    out
}

/// A case of a table: what it is about, the file, the cues it must give and
/// how many are left out.
pub(crate) type Case<'a> = (&'a str, &'a str, &'a [&'a str], usize);

pub(crate) fn check(
    cases: &[Case<'_>],
    read: impl Fn(&str) -> Result<Subtitles, allmedia_subtitles::Error>,
) {
    for (name, text, cues, left_out) in cases {
        let subtitles = read(text).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(show(&subtitles.track), *cues, "{name}");
        assert_eq!(subtitles.left_out, *left_out, "{name}: left out");
        assert_eq!(subtitles.first_left_out.is_some(), *left_out > 0, "{name}");
    }
}

/// A xorshift generator: the same numbers on every run.
pub(crate) struct Random(pub(crate) u64);

impl Random {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number below `bound`, which is not 0.
    pub(crate) fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    pub(crate) fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}
