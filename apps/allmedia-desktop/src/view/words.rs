//! What the window says when something asked of the core did not work. The
//! core's own text is for the log and is never shown.

use allmedia_core::CoreError;

use super::model::{NOT_A_LINK, looks_like_link};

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
        CoreError::Net(_) => "network error",
        CoreError::Store(_) => "database error",
        CoreError::Io(_) => "file error",
        CoreError::InvalidFormat(_) => "invalid format",
        CoreError::NoSuchJob(_) => "unknown download",
        CoreError::NotAllowed(_) => "not allowed",
        CoreError::SomeRefused { .. } => "partly refused",
        CoreError::Failed(_) => "failed look",
        CoreError::Shutdown => "stopped core",
        _ => "unnamed error",
    }
}

/// What the text begins with, if that is a scheme from this list. The word
/// returned is the list's.
fn known_scheme(text: &str) -> &'static str {
    let start = text.split_once(':').map_or("", |(start, _)| start.trim());
    ["http", "https", "ftp", "magnet", "file"]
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
            CoreError::InvalidFormat("expected a filter at 3".to_owned()),
            CoreError::NoSuchJob(JobId::new()),
            CoreError::NotAllowed("this download isn't paused"),
            CoreError::SomeRefused {
                action: "paused",
                refused: 1,
                of: 3,
            },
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
                assert_eq!(
                    line,
                    format!("the text was not added: invalid link (scheme: {scheme})")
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
