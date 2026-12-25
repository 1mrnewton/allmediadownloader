//! What the window says when something asked of the core did not work. The
//! core's own text is for the log and is never shown.

use allmedia_core::CoreError;

use super::model::{NOT_A_LINK, looks_like_link};
use crate::log;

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

/// What the log may hold of a text the core did not take for a link. Never
/// the text as it is: a link can have a login in it, and a word pasted by
/// mistake can be a password.
pub(super) fn refused_text(text: &str, error: &CoreError) -> String {
    if looks_like_link(text) {
        let (link, why) = (allmedia_log::bare_link(text), log::refusal(text, error));
        format!("{link}: {why}")
    } else {
        "a text that isn't a link".to_owned()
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
    }

    #[test]
    fn a_list_that_cannot_be_read_is_said_in_the_same_words() {
        let (what, then) = LIST_UNREADABLE;
        // A heading has no full stop.
        assert!(!what.ends_with('.'));
        check(&format!("{what}. {then}"));
    }

    #[test]
    fn a_refused_text_brings_no_secret_into_the_log() {
        let error = CoreError::InvalidUrl("ftp links aren't supported yet".to_owned());
        let refused = |text| refused_text(text, &error);
        assert_eq!(
            refused("ftp://name:SECRET@h.test/v.mp4?token=SECRET"),
            "ftp://h.test/v.mp4: invalid link: ftp links aren't supported yet"
        );
        for text in [
            "SECRET",
            "name:SECRET@h.test/v",
            "magnet:?xt=urn:btih:SECRET",
            "https://name:SECRET@h.test:port/v",
            "https://name:SEC/SECRET@h.test/v",
        ] {
            let line = refused(text);
            assert!(!line.contains("SEC") && !line.contains("name"), "{line}");
        }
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
