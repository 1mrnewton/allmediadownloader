//! Links that were not added, in words (§5.2, §5.14). This is the one place
//! that says why: under the link field, in the toast for links that came from
//! outside, and to the process they came from.
//!
//! The texts are not repeated, neither to the user nor in the log: there is
//! no telling what they were.

use std::borrow::Cow;

use allmedia_core::CoreError;

use crate::{format, view::error_text};

/// Said of a text that is no link at all. It ends as the links begin, and a
/// full stop would look like part of them.
const NOT_A_LINK: &str = "This isn’t a link. Links start with http:// or https://";
const NO_MAGNETS: &str = "Magnet links can’t be downloaded yet.";
const NO_FTP: &str = "FTP links can’t be downloaded yet.";
const NOT_ADDED: &str = "The app couldn’t add this link.";
const DAMAGED_LINK: &str = "This link has a mistake in it. Copy it again.";

/// What is wrong with a text that the core did not take for a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    NoLink,
    Magnet,
    Ftp,
    Damaged,
}

impl Fault {
    /// The core has one error for all of them, so the way the text begins has
    /// to tell.
    fn of(text: &str) -> Self {
        match known_scheme(text) {
            "magnet" => Self::Magnet,
            "ftp" | "ftps" | "sftp" => Self::Ftp,
            // It begins as a link does and goes wrong after that.
            "http" | "https" => Self::Damaged,
            _ => Self::NoLink,
        }
    }

    /// Of one link, and of several with the same fault.
    fn said(self) -> &'static str {
        match self {
            Self::NoLink => NOT_A_LINK,
            Self::Magnet => NO_MAGNETS,
            Self::Ftp => NO_FTP,
            Self::Damaged => DAMAGED_LINK,
        }
    }

    /// Of so many among others, which have another fault.
    fn said_of_some(self, count: usize) -> String {
        let one = count == 1;
        let said = match self {
            Self::NoLink if one => "isn’t a link",
            Self::NoLink => "aren’t links",
            Self::Magnet if one => "is a magnet link, which can’t be downloaded yet",
            Self::Magnet => "are magnet links, which can’t be downloaded yet",
            Self::Ftp if one => "is an FTP link, which can’t be downloaded yet",
            Self::Ftp => "are FTP links, which can’t be downloaded yet",
            Self::Damaged if one => "has a mistake in it",
            Self::Damaged => "have a mistake in them",
        };
        format!("{} of them {said}.", format::count(count))
    }
}

/// Why the core did not take a text for a link.
pub(crate) fn reason(text: &str) -> &'static str {
    Fault::of(text).said()
}

/// Why the core has not added one of several links, for the process it came
/// from. Has nothing of the link in it.
pub(crate) fn why(text: &str, error: &CoreError) -> &'static str {
    match is_about_the_link(error) {
        true => reason(text),
        false => NOT_ADDED,
    }
}

/// What the text begins with, if that is a scheme from this list. The word
/// returned is the list's.
fn known_scheme(text: &str) -> &'static str {
    let start = text.split_once(':').map_or("", |(start, _)| start.trim());
    ["http", "https", "ftp", "ftps", "sftp", "magnet", "file"]
        .into_iter()
        .find(|scheme| start.eq_ignore_ascii_case(scheme))
        .unwrap_or("other")
}

/// That `count` of the `of` links given were not added. The full stop is the
/// caller's: it can be a heading.
pub(crate) fn not_added(count: usize, of: usize) -> String {
    let verb = if count == 1 { "wasn’t" } else { "weren’t" };
    let which = match count {
        _ if count < of => format!("{} of {} links", format::count(count), format::count(of)),
        1 => "The link".to_owned(),
        _ => format!("{} links", format::count(count)),
    };
    format!("{which} {verb} added")
}

/// What the core did not take of several links.
pub(crate) struct Refused {
    /// The error that matters most.
    why: CoreError,
    /// The links it did not take, in the order they were given. They may be
    /// anything, a password too.
    texts: Vec<String>,
    /// How many links were too broken to be handed to this process. Nothing
    /// is known of them but that.
    left_out: usize,
    /// How many links there were.
    of: usize,
}

impl Refused {
    /// `refused` are those of the `of` links that were not taken. `None` if
    /// all of them were.
    pub(crate) fn new(refused: Vec<(String, CoreError)>, of: usize) -> Option<Self> {
        let (texts, errors): (Vec<_>, Vec<_>) = refused.into_iter().unzip();
        // A list that can't be saved matters more than a link that is none.
        let worst = errors.iter().position(|e| !is_about_the_link(e));
        let why = errors.into_iter().nth(worst.unwrap_or(0))?;
        Some(Self {
            why,
            texts,
            left_out: 0,
            of,
        })
    }

    /// The same with `left_out` links more that never got here.
    pub(crate) fn and_left_out(refused: Option<Self>, left_out: usize, of: usize) -> Option<Self> {
        let refused = refused.or_else(|| {
            (left_out > 0).then(|| Self {
                why: CoreError::InvalidUrl(String::new()),
                texts: Vec::new(),
                left_out,
                of,
            })
        })?;
        Some(Self {
            left_out,
            of,
            ..refused
        })
    }

    fn count(&self) -> usize {
        self.texts.len() + self.left_out
    }

    pub(crate) fn texts(&self) -> &[String] {
        &self.texts
    }

    pub(crate) fn is_all(&self) -> bool {
        self.count() == self.of
    }

    /// The fault that most of the links have, and how many have it. Of two that
    /// are as frequent it is the one that came first. `None` if the links are
    /// not to blame.
    fn most_frequent(&self) -> Option<(Fault, usize)> {
        if !is_about_the_link(&self.why) {
            return None;
        }
        let of_texts = self.texts.iter().map(|text| (Fault::of(text), 1));
        let mut faults: Vec<(Fault, usize)> = Vec::new();
        for (fault, more) in of_texts.chain([(Fault::Damaged, self.left_out)]) {
            match faults.iter_mut().find(|(known, _)| *known == fault) {
                Some((_, count)) => *count += more,
                None => faults.push((fault, more)),
            }
        }
        // Of several with the greatest number this gives the last.
        faults.into_iter().rev().max_by_key(|(_, count)| *count)
    }

    /// One reason for all of them, or the most frequent one and how many it
    /// holds for. What this file has as one sentence is borrowed.
    pub(crate) fn reason(&self) -> Cow<'static, str> {
        match self.most_frequent() {
            None => error_text(&self.why).into(),
            Some((fault, count)) if count == self.count() => fault.said().into(),
            Some((fault, count)) => fault.said_of_some(count).into(),
        }
    }

    /// Under the link field, which keeps them: why the first one was not
    /// added. `None` if nothing is wrong with what was typed.
    pub(crate) fn in_field(&self) -> Option<String> {
        let first = self.texts.first()?;
        let fault = is_about_the_link(&self.why).then(|| reason(first))?;
        Some(match self.texts.len() {
            1 => fault.to_owned(),
            count => format!("{}. {fault}", not_added(count, count)),
        })
    }

    /// In a toast, where they can't be seen.
    pub(crate) fn toast(&self) -> String {
        let what = not_added(self.count(), self.of);
        format!("{what}. {}", self.reason())
    }

    /// For the log. What the core says of a link can repeat how it begins,
    /// and that may be the beginning of a password. So the line is built from
    /// this file's words alone.
    pub(crate) fn log_line(&self) -> String {
        let (count, of) = (self.count(), self.of);
        let why = match &self.why {
            CoreError::InvalidUrl(_) => "invalid link".to_owned(),
            CoreError::UnsupportedLink { .. } => "unsupported link".to_owned(),
            why => why.to_string(),
        };
        let scheme = self
            .texts
            .first()
            .map_or("other", |text| known_scheme(text));
        format!("{count} of {of} links not added: {why} (scheme of the first: {scheme})")
    }
}

fn is_about_the_link(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::InvalidUrl(_) | CoreError::UnsupportedLink { .. }
    )
}

#[cfg(test)]
mod tests {
    use allmedia_core::{AddRequest, Core, CoreConfig};

    use super::*;
    use crate::{quit::wait_for, testing::PATIENCE};

    const MAGNET: &str = "magnet:?xt=urn:btih:tok3n&tr=hunter2";
    const FTP: &str = "ftp://bob:hunter2@h.test/v.mp4";
    const DAMAGED: &str = "https://bob:hunter2@h.test:port/v";

    fn check(text: &str) {
        assert!(text.chars().count() <= 100, "too long: {text}");
        assert!(text.ends_with('.') || text.ends_with(NOT_A_LINK), "{text}");
        assert!(!text.contains('\'') && !text.contains('!'), "{text}");
    }

    fn refused(texts: &[&str], of: usize) -> Refused {
        let error = |&text: &&str| (text.to_owned(), CoreError::InvalidUrl(text.to_owned()));
        Refused::new(texts.iter().map(error).collect(), of).unwrap()
    }

    #[test]
    fn a_refused_link_is_told_why_by_its_kind() {
        for (text, said) in [
            (MAGNET, "Magnet links can’t be downloaded yet."),
            (
                "MAGNET:?xt=urn:btih:abc",
                "Magnet links can’t be downloaded yet.",
            ),
            (FTP, "FTP links can’t be downloaded yet."),
            ("ftps://h.test/v.mp4", "FTP links can’t be downloaded yet."),
            ("sftp://h.test/v.mp4", "FTP links can’t be downloaded yet."),
            (DAMAGED, "This link has a mistake in it. Copy it again."),
            ("https://", "This link has a mistake in it. Copy it again."),
            ("hunter2", NOT_A_LINK),
            ("", NOT_A_LINK),
            ("hunter2:rest", NOT_A_LINK),
            ("a video about magnets: part 2", NOT_A_LINK),
            ("file:///home/bob/hunter2.txt", NOT_A_LINK),
        ] {
            assert_eq!(reason(text), said, "{text}");
            check(reason(text));
        }
        // Only what the app can download is given as an example.
        assert_eq!(
            NOT_A_LINK,
            "This isn’t a link. Links start with http:// or https://"
        );
    }

    #[test]
    fn refused_links_are_counted_and_not_repeated() {
        for (texts, of, count, why) in [
            (&["hunter2"][..], 1, "The link wasn’t added.", NOT_A_LINK),
            (&["hunter2", "bob"], 2, "2 links weren’t added.", NOT_A_LINK),
            (&[MAGNET], 3, "1 of 3 links wasn’t added.", NO_MAGNETS),
            (&[FTP, FTP], 3, "2 of 3 links weren’t added.", NO_FTP),
            (&[DAMAGED], 1, "The link wasn’t added.", DAMAGED_LINK),
        ] {
            let refused = refused(texts, of);
            let toast = refused.toast();
            assert_eq!(toast, format!("{count} {why}"));
            check(&toast);
            // The field has only these, so it does not count the others.
            let field = match texts.len() {
                1 => why.to_owned(),
                n => format!("{n} links weren’t added. {why}"),
            };
            assert_eq!(refused.in_field(), Some(field));
            for text in [toast, refused.in_field().unwrap()] {
                assert!(!text.contains("hunter2") && !text.contains("bob"), "{text}");
            }
        }
        assert!(Refused::new(Vec::new(), 3).is_none());
    }

    #[test]
    fn of_different_reasons_the_most_frequent_one_is_named() {
        for (texts, of, count, why) in [
            (
                &[MAGNET, "hunter2", MAGNET, "bob", "hunter4"][..],
                5,
                "5 links weren’t added.",
                "3 of them aren’t links.",
            ),
            (
                &["hunter2", DAMAGED, DAMAGED],
                9,
                "3 of 9 links weren’t added.",
                "2 of them have a mistake in them.",
            ),
            (
                &[MAGNET, MAGNET, FTP],
                3,
                "3 links weren’t added.",
                "2 of them are magnet links, which can’t be downloaded yet.",
            ),
            (
                &[MAGNET, FTP, FTP],
                1204,
                "3 of 1,204 links weren’t added.",
                "2 of them are FTP links, which can’t be downloaded yet.",
            ),
            // As frequent: the first one.
            (
                &["hunter2", FTP],
                2,
                "2 links weren’t added.",
                "1 of them isn’t a link.",
            ),
            (
                &[FTP, "hunter2"],
                2,
                "2 links weren’t added.",
                "1 of them is an FTP link, which can’t be downloaded yet.",
            ),
            (
                &[MAGNET, FTP],
                2,
                "2 links weren’t added.",
                "1 of them is a magnet link, which can’t be downloaded yet.",
            ),
            (
                &[DAMAGED, MAGNET, "hunter2"],
                3,
                "3 links weren’t added.",
                "1 of them has a mistake in it.",
            ),
        ] {
            let refused = refused(texts, of);
            let toast = refused.toast();
            assert_eq!(toast, format!("{count} {why}"));
            check(&toast);
            assert!(!toast.contains("hunter2") && !toast.contains("bob"));
            // The field has the links themselves, the first one first.
            let field = format!("{} links weren’t added. {}", texts.len(), reason(texts[0]));
            assert_eq!(refused.in_field(), Some(field));
        }
        // The longest there will be.
        let many = [vec![MAGNET; 1200], vec![FTP; 4]].concat();
        check(&refused(&many, 1205).toast());
    }

    #[test]
    fn links_that_never_got_here_are_counted_with_the_others() {
        let with = |texts: &[&str], left_out, of| {
            let others = (!texts.is_empty()).then(|| refused(texts, of - left_out));
            Refused::and_left_out(others, left_out, of).unwrap()
        };
        for (refused, all, said) in [
            (with(&[], 1, 3), false, "1 of 3 links wasn’t added. "),
            (
                with(&["https://"], 2, 4),
                false,
                "3 of 4 links weren’t added. ",
            ),
            (with(&["https://"], 1, 2), true, "2 links weren’t added. "),
        ] {
            assert_eq!(refused.is_all(), all);
            assert_eq!(refused.toast(), format!("{said}{DAMAGED_LINK}"));
        }
        assert_eq!(
            with(&[], 1, 3).log_line(),
            "1 of 3 links not added: invalid link (scheme of the first: other)"
        );
        assert_eq!(
            with(&[MAGNET], 1, 3).toast(),
            "2 of 3 links weren’t added. 1 of them is a magnet link, which can’t be downloaded yet."
        );
        // They were damaged, and count with those that are.
        assert_eq!(
            with(&[MAGNET, DAMAGED], 2, 4).toast(),
            "4 links weren’t added. 3 of them have a mistake in them."
        );
        assert!(Refused::and_left_out(None, 0, 3).is_none());
    }

    #[test]
    fn a_core_that_cannot_add_matters_more_than_a_bad_link() {
        let errors = vec![
            (MAGNET.to_owned(), CoreError::InvalidUrl(MAGNET.to_owned())),
            ("https://h.test/v".to_owned(), CoreError::Shutdown),
        ];
        let refused = Refused::new(errors, 2).unwrap();
        assert!(refused.is_all());
        assert_eq!(
            refused.toast(),
            "2 links weren’t added. The app is closing, so the list can’t be changed."
        );
        // Nothing is wrong with what the field holds.
        assert_eq!(refused.in_field(), None);
    }

    /// The words of a text: its runs of letters and digits.
    fn words_of(text: &str) -> Vec<String> {
        let words = text.split(|c: char| !c.is_alphanumeric());
        let words = words.filter(|word| !word.is_empty());
        words.map(str::to_lowercase).collect()
    }

    #[test]
    fn a_refused_text_brings_no_secret_into_the_log() {
        let texts = [
            // Before a link, and around it.
            (
                "Username: bob Password: hunter2 https://site.test/login",
                "other",
            ),
            ("hunter4 https://h.test", "other"),
            ("bob hunter2 https://h.test/v tok3n", "other"),
            // Inside it.
            ("ftp://bob:hunter2@h.test/v.mp4?token=tok3n", "ftp"),
            ("sftp://bob:hunter2@h.test/v.mp4", "sftp"),
            ("https://bob:hunter2@h.test:port/v", "https"),
            ("https://bob:hun/ter2@h.test/v#tok3n", "https"),
            ("magnet:?xt=urn:btih:tok3n&tr=hunter2", "magnet"),
            ("FILE:///home/bob/hunter2.txt", "file"),
            // After it.
            ("https://h.test/v hunter2", "https"),
            ("http://h.test/v bob:hunter2", "http"),
            // On lines of their own.
            ("bob\nhunter2\nhttps://h.test/v", "other"),
            ("https://h.test/v\r\nbob\r\nhunter2", "https"),
            ("\thttps://h.test/v\n\ntok3n", "https"),
            // What the core would name as a scheme.
            ("hunter2:rest", "other"),
            ("hunter2://h.test/v", "other"),
            ("bob:hunter2@h.test/v", "other"),
            ("https.hunter2:rest", "other"),
            // No link at all.
            ("hunter2", "other"),
            ("", "other"),
        ];
        let core = Core::start(CoreConfig::new(crate::testing::room())).expect("the core starts");
        for (text, scheme) in texts {
            // The core's real refusal, and one that repeats all of the text.
            // It takes some of these for a link, so nothing may start.
            let request = AddRequest {
                paused: true,
                ..AddRequest::new(text)
            };
            let refused = wait_for(core.add(request), PATIENCE).expect("an answer");
            let repeated = CoreError::InvalidUrl(text.to_owned());
            for error in refused.err().into_iter().chain([repeated]) {
                let kind = match error {
                    CoreError::UnsupportedLink { .. } => "unsupported link",
                    _ => "invalid link",
                };
                let refused = Refused::new(vec![(text.to_owned(), error)], 7).unwrap();
                let line = refused.log_line();
                assert_eq!(
                    line,
                    format!("1 of 7 links not added: {kind} (scheme of the first: {scheme})")
                );
                let said = words_of(&line);
                for word in words_of(text) {
                    assert!(word == scheme || !said.contains(&word), "{word:?}: {line}");
                }
            }
        }
    }
}
