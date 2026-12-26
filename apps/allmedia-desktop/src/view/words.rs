//! What the window says beside the rows: names of actions and keys, the
//! questions before something is lost, and what did not work. The core's own
//! text is for the log and is never shown.

use std::borrow::Cow;

use allmedia_core::CoreError;

use super::model::{Question, looks_like_link};
use crate::format;

/// The file manager has a name of its own on each system.
pub(super) const SHOW_IN_FOLDER: &str = if cfg!(target_os = "macos") {
    "Show in Finder"
} else if cfg!(windows) {
    "Show in Explorer"
} else {
    "Show in folder"
};

/// The keys as tooltips and menus write them, in the system's own symbols.
pub(super) mod key {
    const fn on_mac(mac: &'static str, other: &'static str) -> &'static str {
        if cfg!(target_os = "macos") {
            mac
        } else {
            other
        }
    }

    pub(in crate::view) const TOGGLE: &str = "Space";
    pub(in crate::view) const OPEN: &str = on_mac("Return", "Enter");
    pub(in crate::view) const REVEAL: &str = on_mac("⇧⌘R", "Ctrl+Shift+R");
    pub(in crate::view) const COPY: &str = on_mac("⌘C", "Ctrl+C");
    pub(in crate::view) const REMOVE: &str = on_mac("Delete", "Del");
    pub(in crate::view) const PAUSE_ALL: &str = on_mac("⇧⌘P", "Ctrl+Shift+P");
    pub(in crate::view) const ROW_MENU: &str = on_mac("⌥Return", "Alt+Enter");
    pub(in crate::view) const CLEAR: &str = on_mac("Escape", "Esc");
}

/// How long a download still waits: `2nd in queue`.
pub(super) fn queue_place(place: usize) -> String {
    format!("{} in queue", format::ordinal(place))
}

/// What is asked before `count` downloads leave the list, of which `losing`
/// have not finished and take the `on_disk` bytes they have with them. `only`
/// is the name of a single one. Those without a byte on disk take only their
/// links with them. `files` of them are finished and keep their
/// files unless the checkbox says otherwise.
pub(super) fn remove_question(
    count: usize,
    only: Option<&str>,
    losing: usize,
    on_disk: u64,
    files: usize,
) -> Question {
    let title = match only {
        Some(name) => format!("Remove “{name}”?"),
        None => format!("Remove {} downloads?", format::count(count)),
    };
    let one = losing == 1;
    let who = match (only, losing == count) {
        (Some(_), _) => "This download isn’t".to_owned(),
        (None, true) => "They aren’t".to_owned(),
        (None, false) if one => "One of them isn’t".to_owned(),
        (None, false) => format!("{} of them aren’t", format::count(losing)),
    };
    let body = if on_disk == 0 {
        let (them, links) = if one {
            ("it", "its link")
        } else {
            ("them", "their links")
        };
        format!("{who} finished. To get {them} later, add {links} again.")
    } else {
        let have = if one { "it has" } else { "they have" };
        let size = format::size(on_disk);
        format!("{who} finished. The {size} {have} on disk will be deleted.")
    };
    Question {
        title,
        body,
        action: "Remove",
        option: (files > 0).then_some("Also delete the finished files from disk"),
    }
}

/// What is asked before the files of `count` finished downloads are deleted.
pub(super) fn delete_question(count: usize, only: Option<&str>) -> Question {
    let (title, body, action) = match only {
        Some(name) => (
            format!("Delete “{name}”?"),
            "The file is deleted from disk, and the download leaves the list. This can’t be undone.",
            "Delete file",
        ),
        None => (
            format!("Delete {} files?", format::count(count)),
            "The files are deleted from disk, and the downloads leave the list. This can’t be undone.",
            "Delete files",
        ),
    };
    Question {
        title,
        body: body.to_owned(),
        action,
        option: None,
    }
}

/// Said when several downloads have left the list together.
pub(super) fn removed(count: usize) -> String {
    format!("Removed {} downloads.", format::count(count))
}

/// The banner over the list while downloads wait for their quality.
pub(super) fn waiting(count: usize) -> String {
    match count {
        1 => "1 download is waiting for your choice.".to_owned(),
        _ => format!(
            "{} downloads are waiting for your choice.",
            format::count(count)
        ),
    }
}

/// Said for a link that leads to more than one video.
pub(super) const SEVERAL_VIDEOS: &str =
    "This link leads to several videos. The app can’t choose among them yet.";

/// The banner over the list while the folder can't be written to.
pub(super) fn folder_blocked(folder: &str) -> String {
    format!("Can’t write to {folder}.")
}

/// Said of a text that is no link at all. It ends as the links begin, and a
/// full stop would look like part of them.
const NOT_A_LINK: &str = "This isn’t a link. Links start with http:// or https://";
const NO_MAGNETS: &str = "Magnet links can’t be downloaded yet.";
const NO_FTP: &str = "FTP links can’t be downloaded yet.";
const DAMAGED_LINK: &str = "This link has a mistake in it. Copy it again.";

/// What a text is that the core did not take for a link, by the way it
/// begins: the core has one error for all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    Magnet,
    Ftp,
    /// It begins as a web link does and goes wrong after that.
    Damaged,
    NoLink,
}

impl Refusal {
    fn of(text: &str) -> Self {
        match known_scheme(text) {
            "magnet" => Self::Magnet,
            "ftp" | "ftps" => Self::Ftp,
            "http" | "https" => Self::Damaged,
            _ => Self::NoLink,
        }
    }
}

/// Why the core did not take a text that was typed or pasted. The text
/// itself is not repeated.
pub(super) fn refused_link(text: &str) -> &'static str {
    match Refusal::of(text) {
        Refusal::Magnet => NO_MAGNETS,
        Refusal::Ftp => NO_FTP,
        Refusal::Damaged => DAMAGED_LINK,
        Refusal::NoLink => NOT_A_LINK,
    }
}

/// Said when the core did not take `texts`, which are some or all of the `of`
/// links the app was given from outside: how many, and why. They are not
/// repeated: there is no telling what they were.
pub(super) fn opened_with(texts: &[String], of: usize, error: &CoreError) -> String {
    let count = texts.len();
    let verb = if count == 1 { "wasn’t" } else { "weren’t" };
    let which = match count {
        _ if count < of => {
            let (count, of) = (format::count(count), format::count(of));
            format!("{count} of {of} links")
        }
        1 => "The link".to_owned(),
        _ => format!("{} links", format::count(count)),
    };
    let why = match error {
        CoreError::InvalidUrl(_) | CoreError::UnsupportedLink { .. } => {
            Cow::Borrowed(refused_links(texts))
        }
        _ => Cow::Owned(error_text(error)),
    };
    format!("{which} {verb} added. {why}")
}

/// One reason for all of these texts.
fn refused_links(texts: &[String]) -> &'static str {
    let mut kinds: Vec<_> = texts.iter().map(|text| Refusal::of(text)).collect();
    kinds.dedup();
    match kinds[..] {
        [Refusal::Magnet] => NO_MAGNETS,
        [Refusal::Ftp] => NO_FTP,
        [Refusal::Damaged] if texts.len() == 1 => "It has a mistake in it.",
        [Refusal::Damaged] => "They have mistakes in them.",
        _ if kinds.contains(&Refusal::Damaged) => "The app can’t download from them.",
        _ => "Only http and https links can be downloaded.",
    }
}

/// The name of the download of `link` as it may be shown. The core names a
/// download by its link while there is nothing better, and a link has its
/// login and its query with it. A link inside a longer name loses them as
/// well.
pub(super) fn shown_name<'a>(name: &'a str, link: &str) -> Cow<'a, str> {
    let scheme = name.split_once(":?").map(|(scheme, _)| scheme.trim());
    // Its query is all there is to a magnet link.
    if scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case("magnet")) {
        return Cow::Borrowed("Magnet link");
    }
    let is_link = name == link;
    if !is_link && !looks_like_link(name) {
        return Cow::Borrowed(name);
    }
    let is_scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    let starts_as_link = name
        .trim()
        .split_once("://")
        .is_some_and(|(scheme, _)| scheme.chars().all(is_scheme));
    Cow::Owned(if is_link || starts_as_link {
        // Taken whole: a query with a space in it goes on after that.
        allmedia_log::bare_link(name)
    } else {
        without_secrets(name)
    })
}

/// A technical text for a report: every link in it without its query and its
/// login. The core leaves them out by itself since it knows how to; a reason
/// it saved before that may still have them.
pub(super) fn without_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for part in text.split_inclusive(char::is_whitespace) {
        let word = part.trim_end();
        out.push_str(&bare_word(word));
        out.push_str(&part[word.len()..]);
    }
    out
}

/// One word of such a text. What stands around a link in it stays.
fn bare_word(word: &str) -> String {
    let is_scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    let Some(at) = word.find("://").or_else(|| word.find(":?")) else {
        // No link. A query or a login gives itself away all the same.
        let cut = word.find('?').filter(|&at| at + 1 < word.len());
        return match cut {
            _ if word.contains('@') && word.contains(':') => "…".to_owned(),
            Some(at) => word[..at].to_owned(),
            None => word.to_owned(),
        };
    };
    let start = word[..at].trim_end_matches(is_scheme).len();
    let end = word
        .trim_end_matches([')', ']', '"', '\'', ',', ';', ':', '.', '>'])
        .len();
    let link = &word[start..end.max(at)];
    format!(
        "{}{}{}",
        &word[..start],
        allmedia_log::bare_link(link),
        &word[end.max(at)..]
    )
}

/// Said in the list's place when the core can't give the list, in two parts:
/// what happened, and what to do.
pub(super) const LIST_UNREADABLE: (&str, &str) = (
    "The download list can’t be read",
    "Close the app and open it again. The log has the details.",
);

const NO_COPIED_LINK: &str = "There’s no link on the clipboard.";
const SEVERAL_COPIED_LINKS: &str =
    "There’s more than one link on the clipboard. Copy one link at a time.";
const MORE_THAN_A_COPIED_LINK: &str =
    "There’s more than a link on the clipboard. Copy the link alone.";

/// The link in a copied text, or what to say when the text is not one link
/// and nothing else. The core would take two links on two lines for one:
/// line breaks mean nothing inside a link.
pub(super) fn copied_link(text: &str) -> Result<&str, &'static str> {
    let text = text.trim();
    let words = text.split_whitespace();
    let is_one_word = words.clone().count() == 1;
    match words.filter(|word| looks_like_link(word)).count() {
        // Whether a single word is a link is for the core to say.
        _ if is_one_word => Ok(text),
        0 => Err(NO_COPIED_LINK),
        1 => Err(MORE_THAN_A_COPIED_LINK),
        _ => Err(SEVERAL_COPIED_LINKS),
    }
}

/// The plain sentence for an error that has no row to stand in.
pub(super) fn error_text(error: &CoreError) -> String {
    match error {
        CoreError::InvalidUrl(_) => NOT_A_LINK.to_owned(),
        CoreError::UnsupportedLink { scheme } => refused_link(&format!("{scheme}:")).to_owned(),
        CoreError::Net(e) => net_text(e.status().map(|status| status.as_u16())),
        CoreError::Store(_) => {
            "Couldn’t save the download list. Open the log for details.".to_owned()
        }
        CoreError::Io(_) => {
            "Couldn’t read or write a file on this computer. Open the log for details.".to_owned()
        }
        CoreError::InvalidFormat(_) => {
            "The app can’t read its quality setting. Open the log for details.".to_owned()
        }
        CoreError::NoSuchJob(_) => "This download isn’t in the list any more.".to_owned(),
        // The core refuses only pausing and resuming this way: the download
        // has moved on since the button was drawn.
        CoreError::NotAllowed(_) => {
            "This download can’t be paused or resumed at the moment.".to_owned()
        }
        CoreError::SomeRefused {
            action,
            refused,
            of,
        } => format!("{refused} of {of} downloads couldn’t be {action}."),
        CoreError::NotSaved(_) => {
            "Couldn’t save this change. It will be lost when the app closes.".to_owned()
        }
        CoreError::Shutdown => "The app is closing, so the list can’t be changed.".to_owned(),
        // The core may grow errors this window does not know yet.
        _ => "Couldn’t do that. Open the log for details.".to_owned(),
    }
}

/// The log's line for a text the core did not take. Nothing in it is the
/// text's own: a password pasted by mistake can stand anywhere, and what the
/// core says of the text can repeat its first word as a scheme. So the line
/// is built from this file's words alone.
pub(super) fn refused_line(text: &str, error: &CoreError) -> String {
    let (kind, scheme) = (error_kind(error), known_scheme(text));
    format!("the text was not added: {kind} (scheme: {scheme})")
}

/// The kind of an error, for the log.
fn error_kind(error: &CoreError) -> &'static str {
    match error {
        CoreError::InvalidUrl(_) => "invalid link",
        CoreError::UnsupportedLink { .. } => "unsupported link",
        CoreError::Net(_) => "network error",
        CoreError::Store(_) => "database error",
        CoreError::Io(_) => "file error",
        CoreError::InvalidFormat(_) => "invalid format",
        CoreError::NoSuchJob(_) => "unknown download",
        CoreError::NotAllowed(_) => "not allowed",
        CoreError::SomeRefused { .. } => "partly refused",
        CoreError::Failed(_) => "failed look",
        CoreError::NotSaved(_) => "not saved",
        CoreError::Shutdown => "stopped core",
        _ => "unnamed error",
    }
}

/// What the text begins with, if that is a scheme from this list. The word
/// returned is the list's.
fn known_scheme(text: &str) -> &'static str {
    let start = text.split_once(':').map_or("", |(start, _)| start.trim());
    ["http", "https", "ftp", "ftps", "magnet", "file"]
        .into_iter()
        .find(|scheme| start.eq_ignore_ascii_case(scheme))
        .unwrap_or("other")
}

/// The error does not say which host it was, so the sentence can't either.
fn net_text(status: Option<u16>) -> String {
    match status {
        None => "Can’t reach the server. Check the connection, then retry.".to_owned(),
        Some(code @ (404 | 410)) => format!("The file isn’t at this link any more ({code})."),
        Some(code @ (401 | 403)) => format!(
            "The server refused the download ({code}). The link may have expired or need a login."
        ),
        Some(code) => format!("The server couldn’t send the file ({code}). Retry later."),
    }
}

#[cfg(test)]
mod tests {
    use allmedia_core::{AddRequest, Core, CoreConfig, JobId};

    use super::*;
    use crate::{quit::wait_for, testing::PATIENCE};

    /// The store's and the network's errors have no public way to be made,
    /// so the core is made to fail with them.
    fn failed_start(change: impl FnOnce(&mut CoreConfig)) -> CoreError {
        let dir = std::env::temp_dir();
        let mut config = CoreConfig::new(&dir);
        change(&mut config);
        Core::start(config).expect_err("the core can't start")
    }

    fn every_error() -> Vec<CoreError> {
        let store = failed_start(|config| config.database = Some(std::env::temp_dir()));
        assert!(matches!(store, CoreError::Store(_)), "{store:?}");
        let net = failed_start(|config| config.net.user_agent = "\n".to_owned());
        assert!(matches!(net, CoreError::Net(_)), "{net:?}");
        vec![
            store,
            net,
            CoreError::Io("permission denied (os error 13)".to_owned()),
            CoreError::InvalidUrl("relative URL without a base".to_owned()),
            CoreError::UnsupportedLink { scheme: "magnet" },
            CoreError::InvalidFormat("expected a filter at 3".to_owned()),
            CoreError::NoSuchJob(JobId::new()),
            CoreError::NotAllowed("this download isn't paused"),
            CoreError::SomeRefused {
                action: "paused",
                refused: 1,
                of: 3,
            },
            CoreError::NotSaved("database is locked".to_owned()),
            CoreError::Shutdown,
        ]
    }

    fn check(text: &str) {
        assert!(text.chars().count() <= 100, "too long: {text}");
        assert!(text.ends_with('.') || text == NOT_A_LINK, "{text}");
        assert!(!text.contains('\'') && !text.contains('!'), "{text}");
        let lower = text.to_lowercase();
        for word in ["invalid", "unexpected", "went wrong", "please", "error"] {
            assert!(!lower.contains(word), "{text}");
        }
    }

    #[test]
    fn every_error_is_said_in_plain_words() {
        let errors = every_error();
        let mut texts = Vec::new();
        for error in &errors {
            let text = error_text(error);
            check(&text);
            assert!(!text.contains(&error.to_string()), "{text}");
            texts.push(text);
        }
        // Each says something of its own.
        texts.sort();
        texts.dedup();
        assert_eq!(texts.len(), errors.len());
    }

    #[test]
    fn each_error_has_its_sentence() {
        let text = |error| error_text(&error);
        assert_eq!(text(CoreError::InvalidUrl(String::new())), NOT_A_LINK);
        assert_eq!(
            text(CoreError::NotAllowed("this download isn't paused")),
            "This download can’t be paused or resumed at the moment."
        );
        assert_eq!(
            text(CoreError::NoSuchJob(JobId::new())),
            "This download isn’t in the list any more."
        );
        assert_eq!(
            text(CoreError::Shutdown),
            "The app is closing, so the list can’t be changed."
        );
        // What Pause all and Resume all show when some would not.
        for action in ["paused", "resumed"] {
            let some = CoreError::SomeRefused {
                action,
                refused: 1,
                of: 3,
            };
            assert_eq!(
                text(some),
                format!("1 of 3 downloads couldn’t be {action}.")
            );
        }
    }

    #[test]
    fn a_list_that_cannot_be_read_is_said_in_the_same_words() {
        let (what, then) = LIST_UNREADABLE;
        // A heading has no full stop.
        assert!(!what.ends_with('.'));
        check(&format!("{what}. {then}"));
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
        let core = Core::start(CoreConfig::new(std::env::temp_dir())).expect("the core starts");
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
                let line = refused_line(text, &error);
                let kind = match error {
                    CoreError::UnsupportedLink { .. } => "unsupported link",
                    _ => "invalid link",
                };
                assert_eq!(
                    line,
                    format!("the text was not added: {kind} (scheme: {scheme})")
                );
                let said = words_of(&line);
                for word in words_of(text) {
                    assert!(word == scheme || !said.contains(&word), "{word:?}: {line}");
                }
            }
        }
    }

    #[test]
    fn the_log_names_every_error_by_a_kind_of_its_own() {
        let errors = every_error();
        let mut kinds: Vec<_> = errors.iter().map(error_kind).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(kinds.len(), errors.len());
        assert!(!kinds.contains(&"unnamed error"));
    }

    #[test]
    fn a_copied_text_is_one_link_or_is_refused() {
        let one = "https://example.com/1.zip";
        assert_eq!(copied_link(one), Ok(one));
        assert_eq!(copied_link("  https://example.com/1.zip\n"), Ok(one));
        // One word goes to the core, which knows what a link is.
        assert_eq!(copied_link("example"), Ok("example"));
        for two in ["\n", "\r\n", " ", "\t", "\n\n"] {
            let text = format!("{one}{two}magnet:?xt=urn:btih:abc");
            assert_eq!(copied_link(&text), Err(SEVERAL_COPIED_LINKS));
        }
        let sentence = format!("See {one} for the file");
        assert_eq!(copied_link(&sentence), Err(MORE_THAN_A_COPIED_LINK));
        for none in ["", " \n", "two words"] {
            assert_eq!(copied_link(none), Err(NO_COPIED_LINK));
        }
        for text in [
            NO_COPIED_LINK,
            SEVERAL_COPIED_LINKS,
            MORE_THAN_A_COPIED_LINK,
        ] {
            check(text);
        }
    }

    #[test]
    fn a_question_says_what_would_be_lost() {
        let mb = 1024 * 1024;
        let said = |question: Question| (question.title, question.body, question.option.is_some());
        let one = |on_disk| said(remove_question(1, Some("film.mp4"), 1, on_disk, 0));
        assert_eq!(
            one(5 * mb),
            (
                "Remove “film.mp4”?".to_owned(),
                "This download isn’t finished. The 5.00 MB it has on disk will be deleted."
                    .to_owned(),
                false
            )
        );
        assert_eq!(
            one(0).1,
            "This download isn’t finished. To get it later, add its link again."
        );
        let several =
            |losing, on_disk, files| said(remove_question(3, None, losing, on_disk, files));
        assert_eq!(
            several(3, 5 * mb, 0),
            (
                "Remove 3 downloads?".to_owned(),
                "They aren’t finished. The 5.00 MB they have on disk will be deleted.".to_owned(),
                false
            )
        );
        assert_eq!(
            several(1, 5 * mb, 2),
            (
                "Remove 3 downloads?".to_owned(),
                "One of them isn’t finished. The 5.00 MB it has on disk will be deleted."
                    .to_owned(),
                true
            )
        );
        assert_eq!(
            several(2, 0, 1).1,
            "2 of them aren’t finished. To get them later, add their links again."
        );
        assert_eq!(delete_question(1, Some("a.zip")).title, "Delete “a.zip”?");
        assert_eq!(delete_question(3, None).title, "Delete 3 files?");
        // The button repeats the verb of the title.
        for question in [
            remove_question(3, None, 3, 1, 0),
            delete_question(1, Some("a.zip")),
            delete_question(3, None),
        ] {
            let verb = question.action.split(' ').next().unwrap();
            assert!(question.title.starts_with(verb), "{question:?}");
            assert!(question.body.ends_with('.') && !question.body.contains('\''));
        }
    }

    #[test]
    fn a_report_loses_what_a_link_must_not_show() {
        let clean = |text| without_secrets(text);
        assert_eq!(clean("connection refused"), "connection refused");
        assert_eq!(
            clean("server returned 503 for https://h.test/v?token=tok3n."),
            "server returned 503 for https://h.test/v."
        );
        for text in [
            "failed (https://bob:hunter2@h.test/v?token=tok3n#frag) twice",
            "no answer from \"http://h.test/?token=tok3n\": bob:hunter2@h.test",
            "bad magnet:?xt=urn:btih:tok3n&tr=hunter2",
            "h.test/v?token=tok3n was refused",
        ] {
            let text = clean(text);
            for secret in ["bob", "hunter2", "token", "tok3n", "frag"] {
                assert!(!text.contains(secret), "{text}");
            }
        }
    }

    #[test]
    fn a_name_that_is_a_link_is_shown_without_its_secrets() {
        for (name, shown) in [
            (
                "http://bob:hunter2@127.0.0.1:8080/?token=tok3n",
                "http://127.0.0.1:8080/",
            ),
            ("https://h.test?token=tok3n", "https://h.test"),
            ("https://h.test/?q=two tok3n", "https://h.test/"),
            ("https://bob:hun/ter2@h.test/", "https://…"),
            ("magnet:?xt=urn:btih:tok3n&tr=hunter2", "Magnet link"),
            ("MAGNET:?xt=tok3n", "Magnet link"),
            (
                "Clip from https://bob:hunter2@h.test/v?token=tok3n",
                "Clip from https://h.test/v",
            ),
            // Any other name is left alone.
            ("film.mp4", "film.mp4"),
            ("Who? Me@home: part 1?.mp4", "Who? Me@home: part 1?.mp4"),
            ("  spaced  .zip", "  spaced  .zip"),
        ] {
            assert_eq!(shown_name(name, "https://h.test/a"), shown, "{name}");
        }
        // It is the link, and does not look like one.
        let link = "https:bob:hunter2@h.test?token=tok3n";
        assert_eq!(shown_name(link, link), "h.test");
    }

    const MAGNET: &str = "magnet:?xt=urn:btih:tok3n&tr=hunter2";
    const FTP: &str = "ftp://bob:hunter2@h.test/v.mp4";
    const DAMAGED: &str = "https://bob:hunter2@h.test:port/v";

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
            (DAMAGED, "This link has a mistake in it. Copy it again."),
            ("https://", "This link has a mistake in it. Copy it again."),
            ("hunter2", NOT_A_LINK),
            ("", NOT_A_LINK),
            ("hunter2:rest", NOT_A_LINK),
            ("a video about magnets: part 2", NOT_A_LINK),
            ("file:///home/bob/hunter2.txt", NOT_A_LINK),
        ] {
            assert_eq!(refused_link(text), said, "{text}");
            check(refused_link(text));
        }
        // Only what the app can download is given as an example.
        assert_eq!(
            NOT_A_LINK,
            "This isn’t a link. Links start with http:// or https://"
        );
    }

    #[test]
    fn links_the_app_was_opened_with_are_counted_and_not_repeated() {
        let none = CoreError::InvalidUrl("hunter2".to_owned());
        let said = |texts: &[&str], of| {
            let texts: Vec<_> = texts.iter().map(|&text| text.to_owned()).collect();
            let said = opened_with(&texts, of, &none);
            check(&said);
            assert!(!said.contains("hunter2") && !said.contains("bob"), "{said}");
            said
        };
        assert_eq!(
            said(&["hunter2"], 1),
            "The link wasn’t added. Only http and https links can be downloaded."
        );
        assert_eq!(
            said(&["hunter2", FTP], 2),
            "2 links weren’t added. Only http and https links can be downloaded."
        );
        assert_eq!(
            said(&[MAGNET], 3),
            "1 of 3 links wasn’t added. Magnet links can’t be downloaded yet."
        );
        assert_eq!(
            said(&[FTP, FTP], 3),
            "2 of 3 links weren’t added. FTP links can’t be downloaded yet."
        );
        assert_eq!(
            said(&[DAMAGED], 1),
            "The link wasn’t added. It has a mistake in it."
        );
        assert_eq!(
            said(&[DAMAGED, DAMAGED], 2),
            "2 links weren’t added. They have mistakes in them."
        );
        assert_eq!(
            said(&[DAMAGED, MAGNET, DAMAGED], 3),
            "3 links weren’t added. The app can’t download from them."
        );
        // The longest sentence there is, with a number nobody reaches.
        let many = vec!["hunter2".to_owned(); 1204];
        for error in every_error() {
            check(&opened_with(&many, many.len(), &error));
        }
        check(&folder_blocked("~/Downloads"));
        check(&removed(3));
    }

    #[test]
    fn a_servers_answer_is_told_by_its_code() {
        for code in [None, Some(403), Some(404), Some(410), Some(503)] {
            check(&net_text(code));
        }
        assert_eq!(
            net_text(Some(404)),
            "The file isn’t at this link any more (404)."
        );
        assert!(net_text(Some(403)).contains("expired"));
        assert!(net_text(None).starts_with("Can’t reach"));
    }
}
