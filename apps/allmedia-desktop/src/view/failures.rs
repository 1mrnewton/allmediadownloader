//! What a failed row says: one sentence for each kind of failure (§8.5),
//! what happened and then what to do.
//!
//! The core gives the kind and a technical text. That text is for the log and
//! for "Copy details" and never shown. Only three facts are read out of it,
//! because the core has no other place for them yet: the status a server
//! answered with, whether a disk was full, and whether a list was too long.

use allmedia_core::FailureKind;

/// Said when there is nothing better to say.
pub(super) const UNKNOWN: &str = "Couldn’t finish this download. Open the log for details.";

/// A message fits a failed row at the window's default size.
const LONGEST: usize = 100;
/// The most of a host or a folder that leaves room for the sentence.
const NAME_MAX: usize = 28;

/// The sentence for a failure. `reason` is the core's technical text, `host`
/// the server the link names, and `folder` where files are saved, as shown.
pub(super) fn sentence(
    kind: Option<FailureKind>,
    reason: &str,
    host: Option<&str>,
    folder: &str,
) -> String {
    use FailureKind as K;
    let who = host.map_or_else(|| "The server".to_owned(), short);
    let text = match kind {
        Some(K::Network) => {
            let who = host.map_or_else(|| "the server".to_owned(), short);
            format!("Can’t reach {who}. Check the connection, then retry.")
        }
        Some(K::Server) => return answered(status(reason), &who),
        Some(K::NotFound) => "The file isn’t at this link any more.".to_owned(),
        Some(K::Refused) => {
            format!("{who} refused the download. The link may have expired or need a login.")
        }
        Some(K::LinkExpired) => {
            "This link has expired. Get a fresh link from the page and add it again.".to_owned()
        }
        Some(K::NoMedia) => "No video or audio was found on this page.".to_owned(),
        Some(K::NeedsStreams) => {
            "This video comes in a form the app can’t download yet.".to_owned()
        }
        Some(K::NeedsFfmpeg) => {
            "Needs ffmpeg to join the video and sound. Install ffmpeg, or pick a \
             format marked “Video + sound”."
                .to_owned()
        }
        Some(K::Drm) => "This video is DRM-protected and can’t be downloaded.".to_owned(),
        Some(K::SignInNeeded) => "This post is private or needs a login.".to_owned(),
        Some(K::GeoBlocked) => "This video isn’t available in your country.".to_owned(),
        Some(K::Unsupported) if is_list_too_long(reason) => {
            "This list is too long to download at once. Add a shorter one, or links to single \
             items."
                .to_owned()
        }
        Some(K::Unsupported) => "The app can’t download from this link yet.".to_owned(),
        Some(K::RateLimited) => {
            format!("{who} is limiting downloads at the moment. Retry later.")
        }
        Some(K::FormatGone) => {
            "The quality chosen isn’t offered any more. Add the link again.".to_owned()
        }
        Some(K::FileChanged) => {
            "The file changed on the server. Retry downloads it again from the start.".to_owned()
        }
        // Which disk, and how much is missing, the core does not say.
        Some(K::Disk) if is_disk_full(reason) => {
            "Not enough space on the disk. Free up some space, then retry.".to_owned()
        }
        Some(K::Disk) => format!(
            "Can’t write to {}. Choose another folder in Settings.",
            short(folder)
        ),
        Some(K::Internal) if is_page_unread(reason) => {
            "Couldn’t read this page. The site may have changed; check for an app update."
                .to_owned()
        }
        // Also the kinds that later versions of the core add.
        _ => UNKNOWN.to_owned(),
    };
    debug_assert!(text.chars().count() <= LONGEST, "too long: {text}");
    text
}

/// What a server's answer means. A code follows where it helps a search.
fn answered(status: Option<u16>, who: &str) -> String {
    match status {
        Some(code @ (404 | 410)) => format!("The file isn’t at this link any more ({code})."),
        Some(code @ (401 | 403)) => format!(
            "{who} refused the download ({code}). The link may have expired or need a login."
        ),
        Some(code) => format!("{who} couldn’t send the file ({code}). Retry later."),
        None => format!("{who} couldn’t send the file. Retry later."),
    }
}

/// The status in "server returned 403 Forbidden for …".
fn status(reason: &str) -> Option<u16> {
    let (_, rest) = reason.split_once("server returned ")?;
    rest.split(' ').next()?.parse().ok()
}

/// The systems number the ways a disk can be full: 28 on macOS and Linux,
/// 39 and 112 on Windows; 69 and 122 are a used-up quota.
fn is_disk_full(reason: &str) -> bool {
    let codes: &[u16] = if cfg!(windows) {
        &[39, 112]
    } else if cfg!(target_os = "macos") {
        &[28, 69]
    } else {
        &[28, 122]
    };
    codes
        .iter()
        .any(|code| reason.contains(&format!("(os error {code})")))
}

/// Whether the folder the files go to can't be written to. A full disk is
/// another matter: it has room for one file and none for the next.
pub(super) fn is_about_folder(kind: Option<FailureKind>, reason: &str) -> bool {
    kind == Some(FailureKind::Disk) && !is_disk_full(reason)
}

/// Whether a list holds more than the core makes downloads of. It says so in
/// one way when it is to take the whole list, and in another when all of the
/// items were chosen.
fn is_list_too_long(reason: &str) -> bool {
    reason.contains("one link can't become more than") || reason.contains("choose no more than")
}

/// Whether an extractor did not understand its site, or several handed the
/// link round. The other failures of this kind are the app's own.
fn is_page_unread(reason: &str) -> bool {
    reason.contains("unexpected response from the site") || reason.contains("too many redirects")
}

/// A host or a folder, with its middle left out when it is long. The end of
/// a host is the part that says whose it is.
fn short(name: &str) -> String {
    let count = name.chars().count();
    if count <= NAME_MAX {
        return name.to_owned();
    }
    let head = NAME_MAX / 3;
    let tail = NAME_MAX - head - 1;
    let start: String = name.chars().take(head).collect();
    let end: String = name.chars().skip(count - tail).collect();
    format!("{start}…{end}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: Option<&str> = Some("example.com");

    fn said(kind: FailureKind, reason: &str) -> String {
        sentence(Some(kind), reason, HOST, "~/Downloads")
    }

    /// Every kind with a text the core gives it, and its sentence.
    fn every_kind() -> Vec<(FailureKind, String, &'static str)> {
        use FailureKind as K;
        let full = if cfg!(windows) { 112 } else { 28 };
        [
            (
                K::Network,
                "network error: connection refused (https://example.com/a)",
                "Can’t reach example.com. Check the connection, then retry.",
            ),
            (
                K::Server,
                "server returned 404 Not Found for https://example.com/a",
                "The file isn’t at this link any more (404).",
            ),
            (
                K::NotFound,
                "what this link leads to is private, deleted or doesn't exist",
                "The file isn’t at this link any more.",
            ),
            (
                K::Server,
                "server returned 403 Forbidden for https://example.com/a",
                "example.com refused the download (403). The link may have expired or need a login.",
            ),
            (
                K::Refused,
                "the site refused: the quota for this file is used up",
                "example.com refused the download. The link may have expired or need a login.",
            ),
            (
                K::Server,
                "server returned 503 Service Unavailable for https://example.com/a",
                "example.com couldn’t send the file (503). Retry later.",
            ),
            (
                K::Server,
                "server error: wrong Content-Range",
                "example.com couldn’t send the file. Retry later.",
            ),
            (
                K::LinkExpired,
                "the download link expired and couldn't be refreshed",
                "This link has expired. Get a fresh link from the page and add it again.",
            ),
            (
                K::NoMedia,
                "no video or audio found on https://example.com/a",
                "No video or audio was found on this page.",
            ),
            (
                K::NeedsStreams,
                "this video needs merging",
                "This video comes in a form the app can’t download yet.",
            ),
            (
                K::NeedsFfmpeg,
                "needs ffmpeg to join the video and sound. Install ffmpeg, or pick a format \
                 marked “Video + sound”",
                "Needs ffmpeg to join the video and sound. Install ffmpeg, or pick a format \
                 marked “Video + sound”.",
            ),
            (
                K::Drm,
                "this content is DRM-protected and can't be downloaded",
                "This video is DRM-protected and can’t be downloaded.",
            ),
            (
                K::Internal,
                "site: unexpected response from the site (no data); the extractor may need an update",
                "Couldn’t read this page. The site may have changed; check for an app update.",
            ),
            (
                K::SignInNeeded,
                "this media requires signing in",
                "This post is private or needs a login.",
            ),
            (
                K::Disk,
                "FULL",
                "Not enough space on the disk. Free up some space, then retry.",
            ),
            (
                K::Disk,
                "disk error: Permission denied (os error 13)",
                "Can’t write to ~/Downloads. Choose another folder in Settings.",
            ),
            (
                K::FileChanged,
                "the file changed on the server during the download: size",
                "The file changed on the server. Retry downloads it again from the start.",
            ),
            (
                K::GeoBlocked,
                "this media isn't available in your country",
                "This video isn’t available in your country.",
            ),
            (
                K::Unsupported,
                "this link isn't supported: https://example.com/a",
                "The app can’t download from this link yet.",
            ),
            (
                K::Unsupported,
                "this list has 10001 items, and one link can't become more than 10000 downloads",
                "This list is too long to download at once. Add a shorter one, or links to \
                 single items.",
            ),
            (
                K::Unsupported,
                "choose no more than 10000 items",
                "This list is too long to download at once. Add a shorter one, or links to \
                 single items.",
            ),
            (
                K::RateLimited,
                "the site is limiting requests right now; try again later",
                "example.com is limiting downloads at the moment. Retry later.",
            ),
            (
                K::FormatGone,
                "the format you chose is not offered here",
                "The quality chosen isn’t offered any more. Add the link again.",
            ),
            (
                K::Internal,
                "the app hit an internal error with this download; try again",
                UNKNOWN,
            ),
            (K::Other, "no format matches the chosen quality", UNKNOWN),
        ]
        .map(|(kind, reason, text)| {
            let full = format!("disk error: No space left on device (os error {full})");
            (kind, reason.replace("FULL", &full), text)
        })
        .into()
    }

    #[test]
    fn every_kind_has_the_sentence_of_the_design() {
        for (kind, reason, text) in every_kind() {
            assert_eq!(said(kind, &reason), text, "{kind:?}: {reason}");
        }
        // Saved by a version that did not know kinds.
        assert_eq!(sentence(None, "anything", HOST, "~/Downloads"), UNKNOWN);
    }

    /// The compiler can't say that a kind is missing above: the enum is open
    /// to other crates. Its source can.
    #[test]
    fn the_list_of_kinds_is_the_cores() {
        let source = include_str!("../../../../crates/allmedia-core/src/failure.rs");
        let (_, body) = source.split_once("pub enum FailureKind {").unwrap();
        let (body, _) = body.split_once("\n}").unwrap();
        let mut cores: Vec<&str> = body
            .lines()
            .filter_map(|line| line.trim().strip_suffix(','))
            .filter(|name| name.chars().all(char::is_alphanumeric))
            .collect();
        cores.sort_unstable();
        let mut ours: Vec<String> = every_kind()
            .iter()
            .map(|(kind, ..)| format!("{kind:?}"))
            .collect();
        ours.sort_unstable();
        ours.dedup();
        assert_eq!(ours, cores);
    }

    #[test]
    fn no_sentence_shows_a_query_a_login_or_the_technical_text() {
        let link = "https://bob:hunter2@media.example.com/watch?token=tok3n#frag";
        let host = crate::format::host(link);
        for (kind, reason, _) in every_kind() {
            // Even if the core let the link through whole.
            let reason = format!("{reason} {link}");
            let text = sentence(Some(kind), &reason, host.as_deref(), "~/Downloads");
            for secret in ["bob", "hunter2", "tok3n", "token", "frag", "?", "@", "://"] {
                assert!(!text.contains(secret), "{text}");
            }
            assert!(!text.contains(&reason), "{text}");
        }
    }

    #[test]
    fn every_sentence_fits_the_row_and_keeps_the_rules() {
        let host = format!("{}.cdn.example.com", "a".repeat(200));
        let folder = format!("/Volumes/{}/Downloads", "Müller ".repeat(40));
        for (kind, reason, _) in every_kind() {
            for host in [HOST, Some(host.as_str()), None] {
                let text = sentence(Some(kind), &reason, host, &folder);
                assert!(text.chars().count() <= LONGEST, "too long: {text}");
                assert!(text.ends_with('.'), "{text}");
                assert!(!text.contains('\'') && !text.contains('!'), "{text}");
                let lower = text.to_lowercase();
                for word in ["invalid", "unexpected", "went wrong", "please", "error"] {
                    assert!(!lower.contains(word), "{text}");
                }
            }
        }
        assert!(
            short(&host).ends_with(".cdn.example.com"),
            "{}",
            short(&host)
        );
    }
}
