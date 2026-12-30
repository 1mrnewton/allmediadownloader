//! Links that were not added, in words (§5.2, §5.14). This is the one place
//! that says why: under the link field, in the toast for links that came from
//! outside, and to the process they came from.
//!
//! The texts are not repeated, neither to the user nor in the log: there is
//! no telling what they were.

use std::{borrow::Cow, mem};

use allmedia_core::{CoreError, JobId, TorrentProblem};

use crate::{format, view::error_text};

/// Said of a text that is no link at all. It ends as the links begin, and a
/// full stop would look like part of them.
const NOT_A_LINK: &str = "This isn’t a link. Links start with http://, https:// or magnet:";
const NO_FTP: &str = "FTP links can’t be downloaded yet.";
const NOT_ADDED: &str = "The app couldn’t add this link.";
const DAMAGED_LINK: &str = "This link has a mistake in it. Copy it again.";
const NO_TORRENT_FILE: &str = "The app opens torrent files only.";
/// Also said of a download that has failed because of it, as is the next.
pub(crate) const UNREADABLE_TORRENT: &str =
    "This torrent file can’t be read. Download it again from its page.";
pub(crate) const SAME_TORRENT: &str = "This torrent is already in the list.";

/// What is wrong with a text or a file that the core did not take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    NoLink,
    Ftp,
    Damaged,
    /// A file of another kind.
    NoTorrentFile,
    UnreadableTorrent,
    /// Nothing at all: the torrent is there already.
    SameTorrent(JobId),
}

impl Fault {
    /// The core has one error for every bad link, so the way the text begins
    /// has to tell.
    fn of_link(text: &str) -> Self {
        match known_scheme(text) {
            "ftp" | "ftps" | "sftp" => Self::Ftp,
            // It begins as a link does and goes wrong after that.
            "http" | "https" | "magnet" => Self::Damaged,
            _ => Self::NoLink,
        }
    }

    /// `None` if what was given is not to blame.
    fn of(text: &str, error: &CoreError) -> Option<Self> {
        match error {
            CoreError::InvalidUrl(_) | CoreError::UnsupportedLink { .. } => {
                Some(Self::of_link(text))
            }
            CoreError::SameTorrent(id) => Some(Self::SameTorrent(*id)),
            CoreError::Failed(failure)
                if failure.facts.torrent == Some(TorrentProblem::Unreadable) =>
            {
                Some(Self::UnreadableTorrent)
            }
            _ => None,
        }
    }

    /// Of one, and of several with the same fault.
    fn said(self) -> &'static str {
        match self {
            Self::NoLink => NOT_A_LINK,
            Self::Ftp => NO_FTP,
            Self::Damaged => DAMAGED_LINK,
            Self::NoTorrentFile => NO_TORRENT_FILE,
            Self::UnreadableTorrent => UNREADABLE_TORRENT,
            Self::SameTorrent(_) => SAME_TORRENT,
        }
    }

    /// Of so many among others, which have another fault.
    fn said_of_some(self, count: usize) -> String {
        let one = count == 1;
        let said = match self {
            Self::NoLink if one => "isn’t a link",
            Self::NoLink => "aren’t links",
            Self::Ftp if one => "is an FTP link, which can’t be downloaded yet",
            Self::Ftp => "are FTP links, which can’t be downloaded yet",
            Self::Damaged if one => "has a mistake in it",
            Self::Damaged => "have a mistake in them",
            Self::NoTorrentFile if one => "isn’t a torrent file",
            Self::NoTorrentFile => "aren’t torrent files",
            Self::UnreadableTorrent => "can’t be read",
            Self::SameTorrent(_) if one => "is already in the list",
            Self::SameTorrent(_) => "are already in the list",
        };
        format!("{} of them {said}.", format::count(count))
    }

    /// Whether it is the same for the count of them: each torrent is another.
    fn is_like(self, other: Self) -> bool {
        mem::discriminant(&self) == mem::discriminant(&other)
    }

    /// For the log, which has nothing of the text.
    fn in_log(self, error: &CoreError) -> &'static str {
        match self {
            _ if matches!(error, CoreError::UnsupportedLink { .. }) => "unsupported link",
            Self::NoLink | Self::Ftp | Self::Damaged => "invalid link",
            Self::NoTorrentFile => "no torrent file",
            Self::UnreadableTorrent => "unreadable torrent file",
            Self::SameTorrent(_) => "torrent already in the list",
        }
    }
}

/// Why the core did not take a text for a link.
pub(crate) fn reason(text: &str) -> &'static str {
    Fault::of_link(text).said()
}

/// Why the core has not added one of several links, for the process it came
/// from. Has nothing of the link in it.
pub(crate) fn why(text: &str, error: &CoreError) -> &'static str {
    Fault::of(text, error).map_or(NOT_ADDED, Fault::said)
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

/// What was given to the app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Given {
    #[default]
    Links,
    /// Dropped on the window, or picked.
    Files,
}

impl Given {
    /// That `count` of the `of` links given were not added. The full stop is
    /// the caller's: it can be a heading.
    fn not_added(self, count: usize, of: usize) -> String {
        let (one, several) = match self {
            Self::Links => ("link", "links"),
            Self::Files => ("file", "files"),
        };
        let verb = if count == 1 { "wasn’t" } else { "weren’t" };
        let which = match count {
            _ if count < of => {
                format!(
                    "{} of {} {several}",
                    format::count(count),
                    format::count(of)
                )
            }
            1 => format!("The {one}"),
            _ => format!("{} {several}", format::count(count)),
        };
        format!("{which} {verb} added")
    }
}

/// As [`Given::not_added`], of links.
pub(crate) fn not_added(count: usize, of: usize) -> String {
    Given::Links.not_added(count, of)
}

/// What the core did not take of several links or files.
pub(crate) struct Refused {
    /// The error that matters most.
    why: CoreError,
    given: Given,
    /// Those it did not take, in the order they were given, and what is wrong
    /// with each. They may be anything, a password too.
    texts: Vec<(String, Option<Fault>)>,
    /// How many links were too broken to be handed to this process. Nothing
    /// is known of them but that.
    left_out: usize,
    /// How many there were.
    of: usize,
}

impl Refused {
    /// `refused` are those of the `of` links that were not taken. `None` if
    /// all of them were.
    pub(crate) fn new(refused: Vec<(String, CoreError)>, of: usize) -> Option<Self> {
        let faults = refused.iter().map(|(text, e)| Fault::of(text, e));
        let faults: Vec<_> = faults.collect();
        // A list that can't be saved matters more than a link that is none,
        // and that more than one that is there already.
        let place = |wanted: &dyn Fn(&Option<Fault>) -> bool| faults.iter().position(wanted);
        let worst = place(&|fault| fault.is_none())
            .or_else(|| place(&|fault| !matches!(fault, Some(Fault::SameTorrent(_)))));
        let (texts, errors): (Vec<_>, Vec<_>) = refused.into_iter().unzip();
        let why = errors.into_iter().nth(worst.unwrap_or(0))?;
        Some(Self {
            why,
            given: Given::Links,
            texts: texts.into_iter().zip(faults).collect(),
            left_out: 0,
            of,
        })
    }

    /// The same for files. `others` of the `of` are no torrent files, and were
    /// not given to the core.
    pub(crate) fn of_files(
        refused: Vec<(String, CoreError)>,
        others: usize,
        of: usize,
    ) -> Option<Self> {
        let no_torrent = || (String::new(), Some(Fault::NoTorrentFile));
        let refused = Self::new(refused, of).or_else(|| {
            (others > 0).then(|| Self {
                why: CoreError::InvalidUrl(String::new()),
                given: Given::Files,
                texts: Vec::new(),
                left_out: 0,
                of,
            })
        });
        let mut refused = refused?;
        refused.given = Given::Files;
        refused.texts.extend((0..others).map(|_| no_torrent()));
        Some(refused)
    }

    /// The same with `left_out` links more that never got here.
    pub(crate) fn and_left_out(refused: Option<Self>, left_out: usize, of: usize) -> Option<Self> {
        let refused = refused.or_else(|| {
            (left_out > 0).then(|| Self {
                why: CoreError::InvalidUrl(String::new()),
                given: Given::Links,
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

    /// Those that are for the user to look at again. A torrent that is in the
    /// list is not.
    pub(crate) fn texts(&self) -> Vec<&str> {
        self.to_look_at().map(|(text, _)| text).collect()
    }

    fn to_look_at(&self) -> impl Iterator<Item = (&str, Option<Fault>)> {
        let texts = self.texts.iter();
        let texts = texts.filter(|(_, fault)| !matches!(fault, Some(Fault::SameTorrent(_))));
        texts.map(|(text, fault)| (&**text, *fault))
    }

    pub(crate) fn is_all(&self) -> bool {
        self.count() == self.of
    }

    /// The downloads that have the torrents already, if that is all there is
    /// to say, and else none. Each is there once, however often its torrent
    /// was given.
    pub(crate) fn same_torrents(&self) -> Vec<JobId> {
        let mut ids = Vec::new();
        if self.left_out > 0 || self.to_look_at().next().is_some() {
            return ids;
        }
        for (_, fault) in &self.texts {
            if let Some(Fault::SameTorrent(id)) = fault
                && !ids.contains(id)
            {
                ids.push(*id);
            }
        }
        ids
    }

    /// The fault that most of them have, and how many have it. Of two that
    /// are as frequent it is the one that came first. `None` if they are not
    /// to blame.
    fn most_frequent(&self) -> Option<(Fault, usize)> {
        let of_texts = self.texts.iter().map(|(_, fault)| fault.map(|f| (f, 1)));
        let of_texts: Vec<(Fault, usize)> = of_texts.collect::<Option<_>>()?;
        let mut faults: Vec<(Fault, usize)> = Vec::new();
        for (fault, more) in of_texts
            .into_iter()
            .chain([(Fault::Damaged, self.left_out)])
        {
            match faults.iter_mut().find(|(known, _)| known.is_like(fault)) {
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
        self.most_frequent()?;
        let (_, first) = self.to_look_at().next()?;
        let fault = first?.said();
        Some(match self.to_look_at().count() {
            1 => fault.to_owned(),
            count => format!("{}. {fault}", self.given.not_added(count, count)),
        })
    }

    /// In a toast, where they can't be seen.
    pub(crate) fn toast(&self) -> String {
        match self.same_torrents().len() {
            0 => {}
            1 => return SAME_TORRENT.to_owned(),
            count => {
                return format!("{} torrents are already in the list.", format::count(count));
            }
        }
        let what = self.given.not_added(self.count(), self.of);
        format!("{what}. {}", self.reason())
    }

    /// For the log. What the core says of a link can repeat how it begins,
    /// and that may be the beginning of a password. So the line is built from
    /// this file's words alone.
    pub(crate) fn log_line(&self) -> String {
        let (count, of) = (self.count(), self.of);
        let of_worst = Fault::of("", &self.why);
        let why = match self.texts.first() {
            Some((_, Some(fault @ Fault::NoTorrentFile))) => fault.in_log(&self.why).to_owned(),
            _ => of_worst.map_or_else(
                || self.why.to_string(),
                |fault| fault.in_log(&self.why).to_owned(),
            ),
        };
        if self.given == Given::Files {
            return format!("{count} of {of} files not added: {why}");
        }
        let first = self.texts.first();
        let scheme = first.map_or("other", |(text, _)| known_scheme(text));
        format!("{count} of {of} links not added: {why} (scheme of the first: {scheme})")
    }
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
            (MAGNET, "This link has a mistake in it. Copy it again."),
            ("MAGNET:?", "This link has a mistake in it. Copy it again."),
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
            "This isn’t a link. Links start with http://, https:// or magnet:"
        );
    }

    #[test]
    fn refused_links_are_counted_and_not_repeated() {
        for (texts, of, count, why) in [
            (&["hunter2"][..], 1, "The link wasn’t added.", NOT_A_LINK),
            (&["hunter2", "bob"], 2, "2 links weren’t added.", NOT_A_LINK),
            (&[MAGNET], 3, "1 of 3 links wasn’t added.", DAMAGED_LINK),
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
                "2 of them have a mistake in them.",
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
                "1 of them has a mistake in it.",
            ),
            (
                &[DAMAGED, MAGNET, "hunter2"],
                3,
                "3 links weren’t added.",
                "2 of them have a mistake in them.",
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
    fn a_torrent_that_is_in_the_list_is_no_mistake() {
        let (first, second) = (JobId::new(), JobId::new());
        let same = |id| (MAGNET.to_owned(), CoreError::SameTorrent(id));
        let one = Refused::new(vec![same(first)], 1).unwrap();
        assert_eq!(one.toast(), "This torrent is already in the list.");
        assert_eq!(one.same_torrents(), [first]);
        assert_eq!(one.in_field(), None);
        assert!(one.texts().is_empty());
        let two = Refused::new(vec![same(first), same(second)], 5).unwrap();
        assert_eq!(two.toast(), "2 torrents are already in the list.");
        assert_eq!(two.same_torrents(), [first, second]);
        // The same one twice is still one.
        let twice = Refused::new(vec![same(first), same(first)], 2).unwrap();
        assert_eq!(twice.toast(), "This torrent is already in the list.");
        assert_eq!(twice.same_torrents(), [first]);
        // Beside a link that is wrong the field keeps only that.
        let ftp = (FTP.to_owned(), CoreError::InvalidUrl(String::new()));
        let mixed = Refused::new(vec![same(first), ftp], 2).unwrap();
        assert_eq!(mixed.texts(), [FTP]);
        assert_eq!(mixed.in_field(), Some(NO_FTP.to_owned()));
        assert!(mixed.same_torrents().is_empty());
        assert_eq!(
            mixed.toast(),
            "2 links weren’t added. 1 of them is already in the list."
        );
        assert_eq!(why(MAGNET, &CoreError::SameTorrent(first)), SAME_TORRENT);
    }

    #[test]
    fn files_are_counted_as_files() {
        let same = || (String::new(), CoreError::SameTorrent(JobId::new()));
        for (refused, others, of, said) in [
            (
                vec![],
                1,
                1,
                "The file wasn’t added. The app opens torrent files only.",
            ),
            (
                vec![],
                2,
                3,
                "2 of 3 files weren’t added. The app opens torrent files only.",
            ),
            (
                vec![same()],
                2,
                3,
                "3 files weren’t added. 2 of them aren’t torrent files.",
            ),
            (vec![same()], 0, 1, "This torrent is already in the list."),
        ] {
            let refused = Refused::of_files(refused, others, of).unwrap();
            assert_eq!(refused.toast(), said);
            check(&refused.toast());
        }
        assert!(Refused::of_files(vec![], 0, 2).is_none());
        let line = Refused::of_files(vec![], 1, 1).unwrap().log_line();
        assert_eq!(line, "1 of 1 files not added: no torrent file");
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
            with(&[FTP], 1, 3).toast(),
            "2 of 3 links weren’t added. 1 of them is an FTP link, which can’t be downloaded yet."
        );
        // They were damaged, and count with those that are.
        assert_eq!(
            with(&[FTP, DAMAGED], 2, 4).toast(),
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
