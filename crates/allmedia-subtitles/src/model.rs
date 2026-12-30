//! What every format is read into and written from.

use std::sync::Arc;

/// The subtitles of one language, in the order they are shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Track {
    /// Sorted by their start. Of cues that start together, the one that
    /// stood first in the file comes first.
    pub cues: Vec<Cue>,
}

/// One text and the time it is on the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    /// When it appears, in milliseconds.
    pub start: u64,
    /// When it goes, in milliseconds. The readers give no cue that ends
    /// before it starts, or as it starts.
    pub end: u64,
    /// What it says. The readers give no cue without text.
    pub text: Text,
}

impl Cue {
    /// Whether there is anything to see, and a time to see it.
    pub(crate) fn is_shown(&self) -> bool {
        self.start < self.end && !self.text.is_empty()
    }
}

/// The words of a cue, as a list of [`Span`]s.
///
/// The same words have one form only, so two texts that look alike are equal:
///
/// - a line break is a `\n` at the end of a line, never at the end of the
///   text;
/// - no line is empty, and none has spaces around it;
/// - no span is empty, and two in a row differ in more than their words.
///
/// No format can hold an empty line in the middle of a cue, and the spaces at
/// the edges stood for a position, which is not kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Text {
    spans: Vec<Span>,
}

/// Words that look the same and are said by the same person.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Span {
    /// The words themselves: no marks, no entities, `\n` for a line break.
    pub text: String,
    /// How they are set.
    pub style: Style,
    /// Who says them, when the file names somebody.
    pub speaker: Option<Arc<str>>,
}

/// How words are set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Style {
    /// Bold.
    pub bold: bool,
    /// Italic.
    pub italic: bool,
    /// Underlined.
    pub underline: bool,
}

impl Style {
    /// No marks at all.
    pub const PLAIN: Self = Self {
        bold: false,
        italic: false,
        underline: false,
    };
}

impl Text {
    /// The longest name of a speaker, in bytes: 256. A longer one is cut.
    /// It is kept for every span, so a short text could stand for a long one.
    pub const MAX_SPEAKER_BYTES: usize = 256;

    /// Words without any marks.
    pub fn plain(words: &str) -> Self {
        let mut builder = TextBuilder::default();
        builder.push_str(words, &Look::default());
        builder.finish()
    }

    /// The spans, in reading order.
    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    /// Whether there is nothing to read.
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// The words alone, without marks and speakers.
    pub fn words(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }

    /// What it takes in memory beside itself.
    pub(crate) fn memory(&self) -> usize {
        // The least an allocation takes, so what a text of one letter does.
        const ALLOCATION: usize = 16;
        // A text that grew has room for up to twice its length.
        self.spans
            .iter()
            .map(|span| size_of::<Span>() + ALLOCATION + 2 * span.text.len())
            .sum()
    }
}

/// Brings any spans into the one form a text has.
impl FromIterator<Span> for Text {
    fn from_iter<I: IntoIterator<Item = Span>>(spans: I) -> Self {
        let mut builder = TextBuilder::default();
        for span in spans {
            let look = Look {
                style: span.style,
                speaker: span.speaker.as_deref().and_then(speaker),
            };
            builder.push_str(&span.text, &look);
        }
        builder.finish()
    }
}

/// A speaker's name in the one form it has: single spaces, none around it.
/// Nothing when there is no name in it.
pub(crate) fn speaker(name: &str) -> Option<Arc<str>> {
    let mut kept = String::new();
    for word in name.split_whitespace() {
        if !kept.is_empty() {
            kept.push(' ');
        }
        for character in word.chars() {
            if kept.len() + character.len_utf8() > Text::MAX_SPEAKER_BYTES {
                kept.truncate(kept.trim_end().len());
                return Some(kept.into());
            }
            kept.push(if character == '\0' {
                '\u{fffd}'
            } else {
                character
            });
            // The sign that stands for a zero is longer than the zero.
            if kept.len() > Text::MAX_SPEAKER_BYTES {
                kept.pop();
                return Some(kept.into());
            }
        }
    }
    (!kept.is_empty()).then(|| kept.into())
}

/// Everything about words but the words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Look {
    pub(crate) style: Style,
    pub(crate) speaker: Option<Arc<str>>,
}

/// Puts a [`Text`] together in its one form, in one pass.
#[derive(Debug, Default)]
pub(crate) struct TextBuilder {
    spans: Vec<Span>,
    /// Spaces that belong to the text only if more follows on the line.
    spaces: Vec<Span>,
    /// Whether the current line has anything but spaces.
    begun: bool,
    /// Whether a line ended since the last word.
    broken: bool,
}

impl TextBuilder {
    pub(crate) fn push_str(&mut self, words: &str, look: &Look) {
        for character in words.chars() {
            self.push(character, look);
        }
    }

    pub(crate) fn push(&mut self, character: char, look: &Look) {
        match character {
            '\n' | '\r' => {
                self.spaces.clear();
                self.broken |= self.begun;
                self.begun = false;
            }
            space if space.is_whitespace() => {
                if self.begun {
                    append(&mut self.spaces, space, look);
                }
            }
            other => {
                if self.broken {
                    self.broken = false;
                    if let Some(last) = self.spans.last_mut() {
                        last.text.push('\n');
                    }
                }
                for spaces in self.spaces.drain(..) {
                    match self.spans.last_mut() {
                        Some(last) if alike(last, spaces.style, &spaces.speaker) => {
                            last.text.push_str(&spaces.text);
                        }
                        _ => self.spans.push(spaces),
                    }
                }
                self.begun = true;
                let kept = if other == '\0' { '\u{fffd}' } else { other };
                append(&mut self.spans, kept, look);
            }
        }
    }

    pub(crate) fn finish(mut self) -> Text {
        // Most have one span, and the list has room for four.
        self.spans.shrink_to_fit();
        Text { spans: self.spans }
    }
}

fn append(spans: &mut Vec<Span>, character: char, look: &Look) {
    match spans.last_mut() {
        Some(last) if alike(last, look.style, &look.speaker) => last.text.push(character),
        _ => spans.push(Span {
            text: character.into(),
            style: look.style,
            speaker: look.speaker.clone(),
        }),
    }
}

fn alike(span: &Span, style: Style, speaker: &Option<Arc<str>>) -> bool {
    span.style == style && span.speaker == *speaker
}

#[cfg(test)]
mod tests {
    use super::*;

    const ITALIC: Style = Style {
        italic: true,
        ..Style::PLAIN
    };

    fn span(text: &str, style: Style, speaker: Option<&str>) -> Span {
        Span {
            text: text.to_owned(),
            style,
            speaker: speaker.map(Arc::from),
        }
    }

    #[test]
    fn a_text_has_one_form() {
        for (written, kept) in [
            ("", ""),
            (" \n\t\r\n ", ""),
            ("one", "one"),
            ("  one  two ", "one  two"),
            ("\n\none \r\n\r\n  two\n", "one\ntwo"),
            ("one\rtwo", "one\ntwo"),
            ("a\0b", "a\u{fffd}b"),
            ("\u{a0}\n-\u{a0}yes", "-\u{a0}yes"),
        ] {
            assert_eq!(Text::plain(written).words(), kept, "{written:?}");
        }
    }

    #[test]
    fn spans_that_look_alike_are_one() {
        let text: Text = [
            span(" ", ITALIC, None),
            span("a", Style::PLAIN, None),
            span("", ITALIC, None),
            span("b ", Style::PLAIN, None),
            span("\n", ITALIC, None),
            span(" c", ITALIC, None),
            span(" ", Style::PLAIN, None),
            span("d ", ITALIC, None),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            text.spans(),
            [
                span("ab\n", Style::PLAIN, None),
                span("c", ITALIC, None),
                span(" ", Style::PLAIN, None),
                span("d", ITALIC, None),
            ]
        );
        // Bringing it into form again changes nothing.
        assert_eq!(text.spans().iter().cloned().collect::<Text>(), text);
    }

    #[test]
    fn a_speaker_has_one_form() {
        let long = "é".repeat(200);
        for (written, kept) in [
            ("  ", None),
            (" Old \n Man ", Some("Old Man")),
            (long.as_str(), Some(&long[..256])),
        ] {
            assert_eq!(speaker(written).as_deref(), kept);
        }
        let zeros = speaker(&"\0".repeat(300)).unwrap();
        assert!(zeros.len() <= Text::MAX_SPEAKER_BYTES);
        assert_eq!(speaker(&zeros), Some(zeros));
        let cut = speaker(&format!("{} b", "a".repeat(255))).unwrap();
        assert_eq!(speaker(&cut), Some(cut));
    }
}
