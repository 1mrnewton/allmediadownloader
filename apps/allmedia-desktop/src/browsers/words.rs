//! What is said about the browsers and the extension in them (§8).
//!
//! The steps were checked on 2026-12-30 against what the browsers say
//! themselves:
//!
//! - Chrome, and Chromium with it: `chrome://extensions`, "Developer mode",
//!   "Load unpacked":
//!   <https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world>;
//!   that the ID is on that page:
//!   <https://developer.chrome.com/docs/extensions/reference/manifest/key>.
//! - Edge: `edge://extensions`, "Developer mode", "Load unpacked":
//!   <https://learn.microsoft.com/en-us/microsoft-edge/extensions/getting-started/extension-sideloading>;
//!   the ID:
//!   <https://learn.microsoft.com/en-us/microsoft-edge/extensions/developer-guide/native-messaging>.
//! - Firefox: `about:debugging`, "This Firefox", "Load Temporary Add-on", any
//!   file of the folder, and it stays until Firefox is closed:
//!   <https://extensionworkshop.com/documentation/develop/temporary-installation-in-firefox/>.
//! - macOS: Shift-Command-G asks for a path
//!   (<https://support.apple.com/en-us/102650>), in a window for opening files
//!   as well (<https://www.macworld.com/article/1161022/copy-paste-file-paths.html>).
//!   Nobody could find a folder inside of an app there in any other way.

use gpui::SharedString;

use super::{Browser, Standing, folder::Passing, host::Failure};
use crate::format::{self, Day};

/// Where there is no browser that the extension is for.
pub(crate) const NO_BROWSER: &str =
    "No Chrome, Edge, Chromium or Firefox was found on this computer.";
pub(crate) const SET_UP: &str = "Set up…";
pub(crate) const DISCONNECT: &str = "Disconnect";
pub(crate) const CONNECTED: &str = "Connected";

pub(super) const COPY: &str = "Copy";
pub(super) const COPY_PATH: &str = "Copy path";
pub(super) const COPIED: &str = "Copied";
/// Until the browser was heard.
pub(super) const WAITING: &str = "Not connected yet";

/// What the row says of a browser.
pub(crate) fn standing(standing: Standing, today: Option<Day>) -> String {
    match standing {
        Standing::NotSetUp => "Not set up".to_owned(),
        Standing::Connected => CONNECTED.to_owned(),
        Standing::Silent(at) => {
            let since = at.duration_since(std::time::UNIX_EPOCH).ok();
            let at = since.and_then(|since| i64::try_from(since.as_millis()).ok());
            let when = at
                .zip(today)
                .and_then(|(at, today)| format::when(at, today));
            when.map_or_else(
                || "Not heard for a long time".to_owned(),
                |when| format!("Last heard {when}"),
            )
        }
    }
}

pub(super) fn title(browser: Browser) -> String {
    format!("Set up {}", browser.name())
}

/// Under the title, before the steps.
pub(super) fn body(browser: Browser) -> String {
    match browser {
        Browser::Firefox => "Mozilla hasn’t signed this extension yet, so Firefox drops it when \
                             you close the browser. After that, load it again."
            .to_owned(),
        _ => format!(
            "{} loads the extension from a folder on this computer.",
            browser.name()
        ),
    }
}

/// The page of the browser where an extension is loaded. No other program can
/// open it.
pub(super) fn page(browser: Browser) -> &'static str {
    match browser {
        Browser::Chrome | Browser::Chromium => "chrome://extensions",
        Browser::Edge => "edge://extensions",
        Browser::Firefox => "about:debugging",
    }
}

pub(super) fn open_page(browser: Browser) -> String {
    format!("Open this page in {}:", browser.name())
}

/// What to do on that page first.
pub(super) fn on_page(browser: Browser) -> &'static str {
    match browser {
        Browser::Firefox => "Choose “This Firefox” there.",
        _ => "Turn on “Developer mode” there.",
    }
}

pub(super) fn load(browser: Browser) -> &'static str {
    match browser {
        Browser::Firefox => {
            "Press “Load Temporary Add-on…” and choose manifest.json in this folder:"
        }
        _ => "Press “Load unpacked” and choose this folder:",
    }
}

/// How to get to that folder in the window in which it is chosen.
pub(super) const CHOOSE: Option<&str> = if cfg!(target_os = "macos") {
    Some("In the window that opens, press ⇧⌘G and paste the path.")
} else {
    None
};

pub(super) const PASTE_ID: &str = "Copy the ID that the extension has there, and paste it here:";
pub(super) const PRESS_CONNECT: &str = "Press Connect.";

/// When the native host has done its part. Of a browser that is shut in nobody
/// knows whether that was enough: [`SHUT_IN`] stands below this.
pub(super) fn open_popup(browser: Browser, is_shut_in: bool) -> String {
    let name = browser.name();
    let what =
        format!("Open the extension in {name} once, from the toolbar or its Extensions button.");
    if is_shut_in {
        what
    } else {
        format!("{name} may talk to the app now. {what}")
    }
}

/// Said of a Snap and a Flatpak.
pub(super) const SHUT_IN: &str = "A Snap or Flatpak may not be allowed to talk to other apps.";

/// Why nothing can be set up from where the app is now.
pub(super) fn passing(why: Passing) -> &'static str {
    match why {
        Passing::AppImage => {
            "A browser needs files that stay in one place, and those of an AppImage are gone when \
             the app is closed. Install the app from its .deb package to connect a browser."
        }
        Passing::Translocated => {
            "macOS runs the app from a place that doesn’t last, until the app is moved. Move All \
             Media Downloader to the Applications folder and open it again."
        }
    }
}

/// In place of the folder.
pub(super) const NO_FOLDER: &str = "The folder is missing. Install All Media Downloader again.";
pub(super) const NOT_MADE: &str = "Run “bun run firefox” in extensions/browser to make it.";

/// What is wrong with the ID of an extension in a browser made from Chromium,
/// if anything: it has 32 letters, from a to p.
/// <https://developer.chrome.com/docs/extensions/reference/manifest/key>
pub(super) fn id_problem(id: &str) -> Option<String> {
    const LETTERS: usize = 32;
    if id.trim().is_empty() {
        return Some("Paste the ID of the extension.".to_owned());
    }
    if id.trim() != id {
        return Some("There’s a space before or after the ID.".to_owned());
    }
    if !id.chars().all(|c| matches!(c, 'a'..='p')) {
        return Some("An ID has only small letters, from a to p.".to_owned());
    }
    let letters = id.len();
    (letters != LETTERS).then(|| {
        let letters = if letters == 1 {
            "1 letter".to_owned()
        } else {
            format!("{} letters", format::count(letters))
        };
        format!("An ID has {LETTERS} letters. This one has {letters}.")
    })
}

/// The entry itself stands after it.
pub(super) const TAKEN: &str = "Another program has this entry, left as it is: ";

/// Why the native host did not do what `what` says.
pub(crate) fn failure(failure: &Failure, what: Wanted, browser: Browser) -> SharedString {
    let (what, then) = match what {
        Wanted::Connect => ("connect", " Try again."),
        Wanted::Disconnect => ("disconnect", " Try again."),
        // There is no button for it.
        Wanted::Undo => ("undo the setup of", ""),
    };
    let browser = browser.name();
    match failure {
        Failure::Missing => {
            "A part of the app is missing. Install All Media Downloader again.".into()
        }
        Failure::Taken(entry) => format!("{TAKEN}{entry}").into(),
        Failure::Silent => {
            format!("Couldn’t {what} {browser}: there was no answer in time.{then}").into()
        }
        Failure::Failed => format!("Couldn’t {what} {browser}. Open the log for details.").into(),
    }
}

/// What the native host was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wanted {
    Connect,
    Disconnect,
    /// To put back what was there before a setup that was given up.
    Undo,
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    #[test]
    fn a_wrong_id_is_told_what_is_wrong() {
        let right = "abcdefghijklmnopabcdefghijklmnop";
        assert_eq!(id_problem(right), None);
        for (wrong, why) in [
            ("", "Paste the ID of the extension."),
            ("  ", "Paste the ID of the extension."),
            (
                &right[1..],
                "An ID has 32 letters. This one has 31 letters.",
            ),
            ("a", "An ID has 32 letters. This one has 1 letter."),
            (
                &format!("{right}a"),
                "An ID has 32 letters. This one has 33 letters.",
            ),
            (
                &format!(" {right}"),
                "There’s a space before or after the ID.",
            ),
            (
                &format!("{right}\n"),
                "There’s a space before or after the ID.",
            ),
            (
                &right.replace('p', "q"),
                "An ID has only small letters, from a to p.",
            ),
            (
                &right.to_uppercase(),
                "An ID has only small letters, from a to p.",
            ),
            (
                &right.replace('a', "á"),
                "An ID has only small letters, from a to p.",
            ),
            (
                "abcdefgh ijklmnop",
                "An ID has only small letters, from a to p.",
            ),
            (
                "allmedia@1mrnewton.github.io",
                "An ID has only small letters, from a to p.",
            ),
        ] {
            assert_eq!(id_problem(wrong).as_deref(), Some(why), "{wrong:?}");
        }
    }

    #[test]
    fn a_browser_that_was_not_heard_for_long_says_when_it_was() {
        let at = UNIX_EPOCH + Duration::from_secs(1_798_618_800);
        let day = |days: u64| Day::of(at + Duration::from_secs(days * 24 * 60 * 60));
        let said = |days| standing(Standing::Silent(at), day(days));
        // 28 December 2026, or a day beside it where the clock is far from
        // that of Greenwich.
        assert!(said(0).starts_with("Last heard "), "{}", said(0));
        assert!(said(40).ends_with(" Dec 2026"), "{}", said(40));
        assert_eq!(
            standing(Standing::Silent(at), None),
            "Not heard for a long time"
        );
    }
}
