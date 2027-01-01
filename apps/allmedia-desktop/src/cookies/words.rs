//! What the windows say about cookies (§5.13). Of what is in a cookie there
//! is no word here: neither its name nor its value.

use allmedia_core::{CookieSource, CookiesError, CoreError};

use crate::format;

/// Shown in a table or a sentence, a site has at most this many characters.
const SITE_MAX: usize = 40;

/// Under the table of saved ones.
pub(crate) const HELP: &str =
    "For posts that need your login. The app never opens a browser’s own cookies.";
pub(crate) const NONE: &str = "No cookies saved.";
pub(crate) const IMPORT_FILE: &str = "Import cookies.txt…";

/// There is nothing in it that looks like a cookie.
const NOT_COOKIES: &str = "This isn’t a cookies.txt file.";
const EMPTY: &str = "There are no cookies in this file.";
pub(super) const ALL_EXPIRED: &str = "The cookies in this file have all expired.";
const UNREADABLE: &str = "This file can’t be read.";

// What the extension's popup says when nothing came of its cookies. An answer
// that repeats nothing of the question can't give anything of it away.

/// There is a picker or a dialog for cookies already, in whichever window.
pub(crate) const ONE_AT_A_TIME: &str = "Finish the import that is open in the app first.";
/// The same with a dialog about something else.
pub(crate) const ASKING: &str = "Answer the question that is open in the app first.";
pub(crate) const NOTHING_HANDED_OVER: &str =
    "The browser has no login for this site that the app can use.";
pub(crate) const NO_WINDOW: &str = "The app is closing. Open it again and try once more.";

/// Where the user is told to remove them again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// In the settings, under the table of them.
    Settings,
    /// In another window.
    Elsewhere,
}

/// The name of a site, or of the server of a download, for a sentence or a
/// table. The first can be out of a file that anybody may have written.
pub(crate) fn shown(site: &str) -> String {
    let seen = site.chars().filter(|c| !format::is_hidden(*c));
    let seen: String = seen
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect();
    format::ends(&seen, SITE_MAX)
}

/// Where the cookies of a site are from.
pub(crate) fn source(source: Option<CookieSource>) -> &'static str {
    match source {
        Some(CookieSource::CookiesTxt) => "cookies.txt",
        Some(CookieSource::Extension) => "Browser extension",
        // A newer version of the app knew it.
        _ => "Unknown",
    }
}

/// `site` is `None` when there are several to choose from.
pub(super) fn title(site: Option<&str>) -> String {
    match site {
        Some(site) => format!("Import cookies for {}?", shown(site)),
        None => "Import cookies from this file?".to_owned(),
    }
}

pub(super) fn body(site: &str, place: Place) -> String {
    let place = match place {
        Place::Settings => "here",
        Place::Elsewhere => "in Settings",
    };
    format!(
        "They are used only to download posts your account can see. They stay on this computer \
         and are sent only to {}. Remove them {place} at any time.",
        shown(site)
    )
}

pub(super) fn replaces(site: &str) -> String {
    format!("They replace the cookies saved for {}.", shown(site))
}

/// The file has something, and not of the site it was picked for.
pub(super) fn not_in_file(site: &str) -> String {
    format!("There are no cookies for {} in this file.", shown(site))
}

pub(super) fn expired_in_file(site: &str) -> String {
    format!("The cookies for {} in this file have expired.", shown(site))
}

/// What the dialog doesn't offer, in one line. `None` when it offers all.
pub(super) fn left_out(expired: usize, refused: usize) -> Option<String> {
    let some = |n: usize, one: &str, many: &str| {
        (n > 0).then(|| format!("{} {}", format::count(n), if n == 1 { one } else { many }))
    };
    let parts = [
        some(expired, "expired site", "expired sites"),
        some(refused, "unreadable line", "unreadable lines"),
    ];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    (!parts.is_empty()).then(|| format!("Left out: {}.", parts.join(" and ")))
}

/// Why a file has no site to offer.
pub(super) fn nothing_in_file(expired: usize, refused: usize) -> &'static str {
    match (expired, refused) {
        (0, 0) => EMPTY,
        (0, _) => NOT_COOKIES,
        _ => ALL_EXPIRED,
    }
}

/// Why a file can't be used at all.
pub(super) fn file_problem(error: &CoreError) -> String {
    let CoreError::Cookies(error) = error else {
        return UNREADABLE.to_owned();
    };
    match error {
        CookiesError::NotAFile => NOT_COOKIES.to_owned(),
        CookiesError::TooLarge { limit } => format!(
            "This file is too large to be a cookies.txt: it has more than {} MB.",
            limit / (1024 * 1024)
        ),
        CookiesError::TooManyCookies { limit } => format!(
            "There are too many cookies in this file: more than {}.",
            format::count(*limit)
        ),
        _ => UNREADABLE.to_owned(),
    }
}

pub(crate) fn imported(site: &str) -> String {
    format!("Cookies for {} imported.", shown(site))
}

pub(super) fn not_imported(site: &str) -> String {
    format!(
        "Couldn’t save the cookies for {}. Open the log for details.",
        shown(site)
    )
}

pub(super) fn not_removed(site: &str) -> String {
    format!(
        "Couldn’t remove the cookies for {}. Open the log for details.",
        shown(site)
    )
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    /// Of every length a name can have in the end.
    fn sites() -> [String; 3] {
        let long = format!("{}.example", "a".repeat(63));
        ["x.com".to_owned(), "instagram.com".to_owned(), long]
    }

    #[test]
    fn a_name_loses_what_nobody_sees_and_keeps_its_end() {
        assert_eq!(shown("instagram.com"), "instagram.com");
        assert_eq!(
            shown("insta\u{202E}gram\u{200B}.co\u{E0041}m"),
            "instagram.com"
        );
        assert_eq!(shown("a\nb.com"), "a\u{FFFD}b.com");
        let cut = shown(&format!("instagram.com.{}.example", "a".repeat(200)));
        assert_eq!(cut.chars().count(), SITE_MAX);
        assert!(cut.starts_with("instagram.com"), "{cut}");
        assert!(cut.contains('…') && cut.ends_with("aa.example"), "{cut}");
    }

    #[test]
    fn a_file_without_a_site_to_offer_says_why() {
        assert_eq!(nothing_in_file(0, 0), "There are no cookies in this file.");
        assert_eq!(nothing_in_file(0, 3), "This isn’t a cookies.txt file.");
        let expired = "The cookies in this file have all expired.";
        assert_eq!(nothing_in_file(2, 0), expired);
        assert_eq!(nothing_in_file(1, 3), expired);
    }

    #[test]
    fn a_file_that_cannot_be_used_says_why() {
        let gone = io::Error::from(io::ErrorKind::PermissionDenied);
        for (error, said) in [
            (CookiesError::Io(gone), "This file can’t be read."),
            (CookiesError::NotAFile, "This isn’t a cookies.txt file."),
            (
                CookiesError::TooLarge { limit: 16 << 20 },
                "This file is too large to be a cookies.txt: it has more than 16 MB.",
            ),
            (
                CookiesError::TooManyCookies { limit: 10_000 },
                "There are too many cookies in this file: more than 10,000.",
            ),
        ] {
            assert_eq!(file_problem(&CoreError::Cookies(error)), said);
        }
        assert_eq!(file_problem(&CoreError::Shutdown), UNREADABLE);
    }

    #[test]
    fn what_is_left_out_is_one_short_line() {
        let said = |expired, refused| left_out(expired, refused).unwrap();
        assert_eq!(left_out(0, 0), None);
        assert_eq!(said(1, 0), "Left out: 1 expired site.");
        assert_eq!(said(0, 1), "Left out: 1 unreadable line.");
        assert_eq!(
            said(2, 1204),
            "Left out: 2 expired sites and 1,204 unreadable lines."
        );
    }

    #[test]
    fn the_dialog_says_where_they_go_and_how_they_are_removed() {
        assert_eq!(
            title(Some("instagram.com")),
            "Import cookies for instagram.com?"
        );
        assert_eq!(title(None), "Import cookies from this file?");
        assert_eq!(
            body("instagram.com", Place::Settings),
            "They are used only to download posts your account can see. They stay on this \
             computer and are sent only to instagram.com. Remove them here at any time."
        );
        let other = body("instagram.com", Place::Elsewhere);
        assert!(other.ends_with("Remove them in Settings at any time."));
    }

    #[test]
    fn what_the_popup_says_keeps_the_rules_too() {
        for text in [ONE_AT_A_TIME, ASKING, NOTHING_HANDED_OVER, NO_WINDOW] {
            assert!(text.ends_with('.') && !text.contains('\''), "{text}");
            assert!(text.chars().count() <= 64, "too long: {text}");
        }
    }

    #[test]
    fn every_sentence_fits_and_keeps_the_rules() {
        for site in sites() {
            for text in [
                replaces(&site),
                not_in_file(&site),
                expired_in_file(&site),
                imported(&site),
                not_imported(&site),
                not_removed(&site),
            ] {
                assert!(text.ends_with('.'), "{text}");
                assert!(!text.contains('\'') && !text.contains("..."), "{text}");
                let lower = text.to_lowercase();
                for word in ["please", "invalid", "unexpected", "error", "went wrong"] {
                    assert!(!lower.contains(word), "{text}");
                }
                assert!(text.chars().count() <= 110, "too long: {text}");
            }
        }
    }
}
