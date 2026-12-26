//! One notification.

use crate::text::{self, MAX_BODY, MAX_TITLE};

/// What one notification says: a title, and a line under it that may be empty.
///
/// The texts are fit to show, however they came in: each is one line of plain
/// text without control characters and marks that turn its direction, and long
/// ones are cut, a title in its middle so that a file's extension stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    title: String,
    body: String,
}

impl Note {
    pub fn new(title: &str, body: &str) -> Self {
        Self {
            title: text::cut_middle(&text::clean(title), MAX_TITLE),
            body: text::cut_end(&text::clean(body), MAX_BODY),
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// Plain text. Where a system reads markup in it, escaping is up to
    /// whoever shows the note.
    pub fn body(&self) -> &str {
        &self.body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_is_fit_to_show() {
        let note = Note::new("a\u{202e}b\n", "one\r\ntwo");
        assert_eq!((note.title(), note.body()), ("ab", "one two"));

        let note = Note::new(&"n".repeat(300), &"r".repeat(300));
        assert_eq!(note.title().chars().count(), MAX_TITLE);
        assert_eq!(note.body().chars().count(), MAX_BODY);
    }
}
