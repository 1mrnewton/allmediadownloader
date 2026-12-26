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
const DAMAGED_LINK: &str = "This link has a mistake in it. Copy it again.";

/// Why the core did not take a text for a link. It has one error for all of
/// them, so the way the text begins has to tell.
pub(crate) fn reason(text: &str) -> &'static str {
    match known_scheme(text) {
        "magnet" => NO_MAGNETS,
        "ftp" | "ftps" | "sftp" => NO_FTP,
        // It begins as a link does and goes wrong after that.
        "http" | "https" => DAMAGED_LINK,
        _ => NOT_A_LINK,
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
        Some(Self { why, texts, of })
    }

    pub(crate) fn texts(&self) -> &[String] {
        &self.texts
    }

    pub(crate) fn is_all(&self) -> bool {
        self.texts.len() == self.of
    }

    /// Why the first one was not added, if that is for its own fault.
    pub(crate) fn fault(&self) -> Option<&'static str> {
        is_about_the_link(&self.why).then(|| reason(self.texts.first().map_or("", String::as_str)))
    }

    /// One reason for all of them.
    pub(crate) fn reason(&self) -> Cow<'static, str> {
        self.fault()
            .map_or_else(|| Cow::Owned(error_text(&self.why)), Cow::Borrowed)
    }

    /// Under the link field, which keeps them. `None` if nothing is wrong with
    /// what was typed.
    pub(crate) fn in_field(&self) -> Option<String> {
        let fault = self.fault()?;
        Some(match self.texts.len() {
            1 => fault.to_owned(),
            count => format!("{}. {fault}", not_added(count, count)),
        })
    }

    /// In a toast, where they can't be seen.
    pub(crate) fn toast(&self) -> String {
        let what = not_added(self.texts.len(), self.of);
        format!("{what}. {}", self.reason())
    }

    /// For the log. What the core says of a link can repeat how it begins,
    /// and that may be the beginning of a password. So the line is built from
    /// this file's words alone.
    pub(crate) fn log_line(&self) -> String {
        let (count, of) = (self.texts.len(), self.of);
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

    /// The reason is that of the first.
    #[test]
    fn refused_links_are_counted_and_not_repeated() {
        for (texts, of, count, first) in [
            (&["hunter2"][..], 1, "The link wasn’t added.", NOT_A_LINK),
            (&["hunter2", FTP], 2, "2 links weren’t added.", NOT_A_LINK),
            (&[MAGNET], 3, "1 of 3 links wasn’t added.", NO_MAGNETS),
            (&[FTP, FTP], 3, "2 of 3 links weren’t added.", NO_FTP),
            (&[DAMAGED], 1, "The link wasn’t added.", DAMAGED_LINK),
            (
                &[DAMAGED, MAGNET, "hunter2"],
                1204,
                "3 of 1,204 links weren’t added.",
                DAMAGED_LINK,
            ),
        ] {
            let refused = refused(texts, of);
            let toast = refused.toast();
            assert_eq!(toast, format!("{count} {first}"));
            check(&toast);
            // The field has only these, so it does not count the others.
            let field = match texts.len() {
                1 => first.to_owned(),
                n => format!("{n} links weren’t added. {first}"),
            };
            assert_eq!(refused.in_field(), Some(field));
            for text in [toast, refused.in_field().unwrap()] {
                assert!(!text.contains("hunter2") && !text.contains("bob"), "{text}");
            }
        }
        assert!(Refused::new(Vec::new(), 3).is_none());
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
        assert_eq!((refused.fault(), refused.in_field()), (None, None));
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
