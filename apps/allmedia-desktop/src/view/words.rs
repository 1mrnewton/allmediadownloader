//! What the window says beside the rows: names of actions and keys, the
//! questions before something is lost, and what did not work. The core's own
//! text is for the log and is never shown.

use std::{borrow::Cow, path::PathBuf};

use allmedia_core::{CoreError, FailureKind, TorrentProblem};

use super::{
    files,
    model::{Question, looks_like_link},
    quality::in_words,
};
pub(super) use crate::paths::SHOW_IN_FOLDER;
use crate::{
    clipboard::{Offered, Shown},
    format, refused,
    updates::{Newer, What},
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
    pub(in crate::view) const SETTINGS: &str = on_mac("⌘,", "Ctrl+,");
    pub(in crate::view) const ROW_MENU: &str = on_mac("⌥Return", "Alt+Enter");
    pub(in crate::view) const CLEAR: &str = on_mac("Escape", "Esc");
}

/// How long a download still waits: `2nd in queue`.
pub(super) fn queue_place(place: usize) -> String {
    format!("{} in queue", format::ordinal(place))
}

/// How fast torrents send: `↑ 124 KB/s`.
pub(super) fn up_speed(bytes_per_sec: u64) -> String {
    format!("↑ {}", format::speed(bytes_per_sec))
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
        option: (files > 0).then_some(ALSO_FILES),
        is_danger: true,
    }
}

const ALSO_FILES: &str = "Also delete the finished files from disk";

/// The same where the `losing` that have not finished are torrents, or some of
/// them are, and have something on disk. A file of a torrent that is complete
/// is the user's, and so is what they have put into its folder. The checkbox
/// is about the others, which are finished, so the text is about these alone.
pub(super) fn remove_torrents_question(
    count: usize,
    only: Option<&str>,
    losing: usize,
    files: usize,
) -> Question {
    let question = remove_question(count, only, losing, 0, files);
    let who = question.body.split_once('.').map_or("", |(who, _)| who);
    let (their, folder) = if losing == 1 {
        ("Its", "its folder")
    } else {
        ("Their", "their folders")
    };
    let body = format!(
        "{who}. {their} incomplete files will be deleted from disk. {their} complete files, and \
         files you added to {folder}, stay."
    );
    Question { body, ..question }
}

/// What is asked before `count` downloads leave the list that have all
/// arrived, and of which `sending` still send to others. Nothing is lost
/// unless the checkbox says so, and the text holds with it and without.
/// `folders`: there is a torrent with a folder of its own among them.
pub(super) fn stop_seeding_question(
    count: usize,
    only: Option<&str>,
    sending: usize,
    folders: bool,
) -> Question {
    let question = remove_question(count, only, 0, 0, count);
    let who = match (only, sending) {
        (Some(_), _) => "This torrent stops seeding".to_owned(),
        (None, 1) => "One of them stops seeding".to_owned(),
        (None, n) if n == count => "They stop seeding".to_owned(),
        (None, n) => format!("{} of them stop seeding", format::count(n)),
    };
    let what = match (only, folders) {
        (Some(_), true) => {
            "Its files stay on disk unless you also delete them. Files you added to its folder \
             always stay."
        }
        (Some(_), false) => "Its file stays on disk unless you also delete it.",
        (None, true) => {
            "The files stay on disk unless you also delete them. Files you added to their \
             folders always stay."
        }
        (None, false) => "The files stay on disk unless you also delete them.",
    };
    let body = format!("{who}. {what}");
    Question {
        body,
        is_danger: false,
        ..question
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
        is_danger: true,
    }
}

/// The same if there is a torrent with a folder of its own among them.
pub(super) fn delete_folders_question(count: usize, only: Option<&str>) -> Question {
    let question = delete_question(count, only);
    let (body, action) = match only {
        Some(_) => (
            "Its files are deleted from disk, and the download leaves the list. Files you added \
             to its folder stay. This can’t be undone.",
            "Delete files",
        ),
        None => (
            "The files are deleted from disk, and the downloads leave the list. Files you added \
             to their folders stay. This can’t be undone.",
            question.action,
        ),
    };
    Question {
        body: body.to_owned(),
        action,
        ..question
    }
}

/// Said when several downloads have left the list together.
pub(super) fn removed(count: usize) -> String {
    format!("Removed {} downloads.", format::count(count))
}

/// Said when files were to be deleted and are not the ones that were
/// downloaded: somebody has put others in their place, or changed them.
pub(super) fn files_left(files: &[PathBuf]) -> String {
    let [file] = files else {
        let count = format::count(files.len());
        return format!("{count} files were left: they aren’t the ones that were downloaded.");
    };
    let name = format::cut_to(&files::name_of(file), 32);
    format!("“{name}” was left: it isn’t the file that was downloaded.")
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

/// The banner about a newer version of the app.
pub(super) fn newer(newer: &Newer) -> String {
    let version = &newer.version;
    match newer.what {
        What::Ready { .. } => format!("Version {version} is ready. Restart to install."),
        What::Available | What::ByHand => format!("Version {version} is available."),
    }
}

/// The banner over the list while there is something to download on the
/// clipboard.
pub(super) fn copied(offered: &Offered) -> String {
    let Offered { count, first } = offered;
    let name = match first {
        Shown::Link(name) | Shown::Magnet(Some(name)) => Some(name),
        Shown::Magnet(None) => None,
    };
    let asked = match (count, first) {
        (1, Shown::Link(_)) => "Download the link you copied?".to_owned(),
        (1, Shown::Magnet(_)) => "Download the magnet link you copied?".to_owned(),
        _ => format!("Download the {} links you copied?", format::count(*count)),
    };
    match name {
        Some(name) if *count > 1 => {
            format!("{asked} {name} and {} more", format::count(count - 1))
        }
        Some(name) => format!("{asked} {name}"),
        None => asked,
    }
}

/// The banner over the list while there is no network.
pub(super) const NO_NETWORK: &str = "No internet connection. Downloads resume when it’s back.";

/// The banner over the list while the downloads that run need this much more
/// than there is on their disk.
pub(super) fn disk_low(disk: Option<&str>, missing: u64) -> String {
    let disk = disk.map_or_else(|| "The disk".to_owned(), disk_name);
    let missing = format::size(missing);
    format!("{disk} is almost full. The active downloads need {missing} more.")
}

/// The right of the status bar.
pub(super) fn free_space(disk: Option<&str>, free: u64) -> String {
    let free = format::size(free);
    match disk {
        Some(disk) => format!("{free} free on {}", disk_name(disk)),
        None => format!("{free} free"),
    }
}

/// The name of a disk, with something of the line left for the rest.
fn disk_name(name: &str) -> String {
    const LONGEST: usize = 32;
    format::cut_to(name, LONGEST)
}

/// The banner over the list while some have failed for want of ffmpeg.
pub(super) fn need_ffmpeg(count: usize) -> String {
    match count {
        1 => "1 download needs ffmpeg.".to_owned(),
        _ => format!("{} downloads need ffmpeg.", format::count(count)),
    }
}

/// Said when `count` downloads were tried again, and can't go to the folder
/// that has been chosen since they failed.
pub(super) fn stay_in_folder(count: usize) -> String {
    match count {
        1 => "This download stays in the folder it began in. Add its link again to use another."
            .to_owned(),
        _ => format!(
            "{} downloads stay in the folders they began in. Add their links again to use another.",
            format::count(count)
        ),
    }
}

/// The banner over the list while a folder can't be written to: what stands
/// before and after its path.
pub(super) const FOLDER_BLOCKED: (&str, &str) = ("Can’t write to ", ".");

/// The same as one text.
pub(super) fn folder_blocked(folder: &str) -> String {
    let (before, after) = FOLDER_BLOCKED;
    format!("{before}{}{after}", format::middle(folder))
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

/// Said when the clipboard has nothing that could be a link.
pub(super) const NO_COPIED_LINK: &str = "There’s no link on the clipboard.";

/// Said when a link from outside is for the link field, and that is in use.
pub(super) const FIELD_IN_USE: &str =
    "The link field already has text in it. Clear it, then open the link again.";

/// The app's own list of downloads could not be written.
pub(super) const NOT_SAVED: &str = "Couldn’t save the download list. Open the log for details.";

/// The plain sentence for an error that has no row to stand in.
pub(crate) fn error_text(error: &CoreError) -> String {
    match error {
        CoreError::InvalidUrl(_) => refused::reason("").to_owned(),
        CoreError::UnsupportedLink { scheme } => refused::reason(&format!("{scheme}:")).to_owned(),
        CoreError::Net(e) => net_text(e.status().map(|status| status.as_u16())),
        CoreError::Store(_) => NOT_SAVED.to_owned(),
        CoreError::Io(_) => {
            "Couldn’t read or write a file on this computer. Open the log for details.".to_owned()
        }
        CoreError::InvalidFormat(_) => {
            "The app can’t read its quality setting. Open the log for details.".to_owned()
        }
        CoreError::SameTorrent(_) => refused::SAME_TORRENT.to_owned(),
        CoreError::Failed(why) if why.facts.torrent == Some(TorrentProblem::Unreadable) => {
            refused::UNREADABLE_TORRENT.to_owned()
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

/// Why no page was opened to get another link on.
pub(super) fn no_link_error(error: &CoreError) -> String {
    match error {
        // It has moved on since the button was drawn.
        CoreError::NotAllowed(_) => "This download doesn’t need a fresh link any more.".to_owned(),
        error => error_text(error),
    }
}

/// Why a download can't go on with this `link`, which the user has for it.
pub(super) fn link_error(error: &CoreError, link: &str) -> String {
    match error {
        CoreError::AnotherFile {
            found: Some(found),
            wanted: Some(wanted),
        } if found != wanted => {
            let [found, wanted] = [found, wanted].map(|bytes| format::size(*bytes));
            if found == wanted {
                return format!(
                    "This link leads to another file of about the same size ({found})."
                );
            }
            format!("This link leads to another file: {found} instead of {wanted}.")
        }
        CoreError::AnotherFile { .. } => {
            "This link leads to another file, or its server doesn’t say enough to tell.".to_owned()
        }
        CoreError::NotAllowed(_) => "This download can’t go on with this link.".to_owned(),
        CoreError::Failed(why) if why.kind == FailureKind::LinkExpired => {
            "This link has expired as well.".to_owned()
        }
        CoreError::Failed(why) => in_words(why, link),
        error => error_text(error),
    }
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
    use allmedia_core::{Core, CoreConfig, JobId};

    use super::*;

    /// The store's and the network's errors have no public way to be made,
    /// so the core is made to fail with them.
    fn failed_start(change: impl FnOnce(&mut CoreConfig)) -> CoreError {
        let dir = crate::testing::room();
        let mut config = CoreConfig::new(&dir);
        change(&mut config);
        Core::start(config).expect_err("the core can't start")
    }

    fn every_error() -> Vec<CoreError> {
        let store = failed_start(|config| config.database = Some(crate::testing::room()));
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
        let ends_as_links_begin = text.ends_with(refused::reason(""));
        assert!(text.ends_with('.') || ends_as_links_begin, "{text}");
        assert!(!text.contains('\'') && !text.contains('!'), "{text}");
        let lower = text.to_lowercase();
        for word in ["invalid", "unexpected", "went wrong", "please", "error"] {
            assert!(!lower.contains(word), "{text}");
        }
    }

    #[test]
    fn a_link_that_does_not_fit_is_refused_with_both_sizes() {
        let another = |found, wanted| link_error(&CoreError::AnotherFile { found, wanted }, "");
        let mb = |tenths: u64| Some(tenths * (1 << 20) / 10);
        assert_eq!(
            another(mb(124), mb(5840)),
            "This link leads to another file: 12.4 MB instead of 584 MB."
        );
        assert_eq!(
            another(Some(5 << 20), Some((5 << 20) + 1)),
            "This link leads to another file of about the same size (5.00 MB)."
        );
        let unclear = "This link leads to another file, or its server doesn’t say enough to tell.";
        assert_eq!(another(mb(1), mb(1)), unclear);
        assert_eq!(another(None, mb(1)), unclear);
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
    fn a_question_about_torrents_says_what_stays() {
        let one = remove_torrents_question(1, Some("a"), 1, 0);
        assert!(one.is_danger);
        assert!(one.body.contains("Its incomplete files will be deleted"));
        assert!(one.body.ends_with("files you added to its folder, stay."));
        // The third is finished, and the box is about its files.
        let several = remove_torrents_question(3, None, 2, 1);
        assert!(several.option.is_some());
        assert_eq!(
            several.body,
            "2 of them aren’t finished. Their incomplete files will be deleted from disk. Their \
             complete files, and files you added to their folders, stay."
        );
        let one = remove_torrents_question(3, None, 1, 2);
        assert!(one.body.starts_with("One of them isn’t finished. Its "));
        for (only, count, sending, who) in [
            (Some("a"), 1, 1, "This torrent stops seeding. Its file"),
            (None, 3, 1, "One of them stops seeding. The files"),
            (None, 3, 2, "2 of them stop seeding. The files"),
            (None, 3, 3, "They stop seeding. The files"),
        ] {
            for folders in [true, false] {
                let question = stop_seeding_question(count, only, sending, folders);
                assert!(!question.is_danger);
                let body = question.body;
                assert!(body.starts_with(who), "{body}");
                // Under it is a box that deletes them.
                assert_eq!(question.option, Some(ALSO_FILES));
                assert!(body.contains(" on disk unless you also delete "), "{body}");
                assert_eq!(body.contains(" Files you added to "), folders, "{body}");
                assert_eq!(body.ends_with(" always stay."), folders, "{body}");
            }
        }
        for only in [Some("a"), None] {
            let question = delete_folders_question(only.map_or(2, |_| 1), only);
            assert!(question.is_danger);
            assert!(question.body.contains("Files you added to "));
            assert!(question.body.contains(" stay. This can’t be undone."));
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

    #[test]
    fn what_stands_in_a_toast_or_a_banner_is_short() {
        // The most links that another process hands over at once.
        let count = allmedia_ipc::MAX_LINKS;
        for error in every_error() {
            let repeated = |_| CoreError::InvalidUrl(String::new());
            let mut errors: Vec<_> = (1..count).map(repeated).collect();
            errors.push(error);
            let links = errors.into_iter().map(|e| ("a".to_owned(), e)).collect();
            check(&refused::Refused::new(links, count).unwrap().toast());
        }
        check(&folder_blocked("~/Downloads"));
        check(&need_ffmpeg(2));
        check(NO_NETWORK);
        check(&disk_low(Some(&"Films ".repeat(20)), 999 << 40));
        check(&removed(3));
        let file = PathBuf::from("/a").join("a long name ".repeat(9));
        check(&files_left(std::slice::from_ref(&file)));
        check(&files_left(&[file.clone(), file]));
        check(NO_COPIED_LINK);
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
