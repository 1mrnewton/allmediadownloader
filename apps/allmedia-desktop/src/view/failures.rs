//! What a failed row says: one sentence for each kind of failure (§8.5),
//! what happened and then what to do.
//!
//! The core gives the kind, the facts that go with it, and a technical text.
//! That text is for the log and for "Copy details", and nothing here gets to
//! see it.

use allmedia_core::{DiskProblem, FailureFacts, FailureKind};

/// Said when there is nothing better to say.
pub(super) const UNKNOWN: &str = "Couldn’t finish this download. Open the log for details.";

/// A message fits a failed row at the window's default size.
const LONGEST: usize = 100;
/// The most of a host or a folder that leaves room for the sentence.
const NAME_MAX: usize = 28;

/// The sentence for a failure. `host` is the server the link names, and
/// `folder` where files are saved, as shown.
pub(super) fn sentence(
    kind: Option<FailureKind>,
    facts: &FailureFacts,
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
        Some(K::Server) => return answered(facts.status, &who),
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
        Some(K::Unsupported) if facts.list_too_long => {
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
        Some(K::Disk) => match facts.disk {
            Some(DiskProblem::Full { room }) => {
                // There can be room again: then nobody knows what to free.
                let missing = room.map(|room| room.missing()).filter(|bytes| *bytes > 0);
                let space = missing.map_or_else(|| "some space".to_owned(), at_least);
                format!("Not enough space on the disk. Free up {space}, then retry.")
            }
            _ => format!(
                "Can’t write to {}. Choose another folder in Settings.",
                short(folder)
            ),
        },
        Some(K::Internal) if facts.page_not_understood => {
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

/// Whether the folder the files go to can't be written to. A full disk is
/// another matter: it has room for one file and none for the next.
pub(super) fn is_about_folder(kind: Option<FailureKind>, facts: &FailureFacts) -> bool {
    kind == Some(FailureKind::Disk) && !matches!(facts.disk, Some(DiskProblem::Full { .. }))
}

/// A size to free: `340 MB`, `1.2 GB`. Rounded up, so that whoever frees as
/// much as it says has done enough.
fn at_least(bytes: u64) -> String {
    const MB: u64 = 1 << 20;
    const UNITS: [(u64, &str); 2] = [(1 << 40, "TB"), (1 << 30, "GB")];
    for (unit, name) in UNITS {
        // 1023.5 MB would be 1024 MB: that is 1.0 GB.
        if bytes > unit - unit / 1024 {
            let tenths = (u128::from(bytes) * 10).div_ceil(u128::from(unit));
            return format!("{}.{} {name}", tenths / 10, tenths % 10);
        }
    }
    format!("{} MB", bytes.div_ceil(MB))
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
    use allmedia_core::DiskFull;

    use super::*;

    const HOST: Option<&str> = Some("example.com");

    fn said(kind: FailureKind, facts: &FailureFacts) -> String {
        sentence(Some(kind), facts, HOST, "~/Downloads")
    }

    fn facts(learn: impl FnOnce(&mut FailureFacts)) -> FailureFacts {
        let mut facts = FailureFacts::default();
        learn(&mut facts);
        facts
    }

    fn status(code: u16) -> FailureFacts {
        facts(|facts| facts.status = Some(code))
    }

    fn disk(problem: DiskProblem) -> FailureFacts {
        facts(|facts| facts.disk = Some(problem))
    }

    /// Every kind with the facts it comes with, and its sentence.
    fn every_kind() -> Vec<(FailureKind, FailureFacts, &'static str)> {
        use FailureKind as K;
        let none = FailureFacts::default;
        let room = Some(DiskFull {
            needed: 5_000 << 20,
            free: 3_800 << 20,
        });
        vec![
            (
                K::Network,
                none(),
                "Can’t reach example.com. Check the connection, then retry.",
            ),
            (
                K::Server,
                status(404),
                "The file isn’t at this link any more (404).",
            ),
            (K::NotFound, none(), "The file isn’t at this link any more."),
            (
                K::Server,
                status(403),
                "example.com refused the download (403). The link may have expired or need a login.",
            ),
            (
                K::Refused,
                none(),
                "example.com refused the download. The link may have expired or need a login.",
            ),
            (
                K::Server,
                status(503),
                "example.com couldn’t send the file (503). Retry later.",
            ),
            (
                K::Server,
                none(),
                "example.com couldn’t send the file. Retry later.",
            ),
            (
                K::LinkExpired,
                none(),
                "This link has expired. Get a fresh link from the page and add it again.",
            ),
            (
                K::NoMedia,
                none(),
                "No video or audio was found on this page.",
            ),
            (
                K::NeedsStreams,
                none(),
                "This video comes in a form the app can’t download yet.",
            ),
            (
                K::NeedsFfmpeg,
                none(),
                "Needs ffmpeg to join the video and sound. Install ffmpeg, or pick a format \
                 marked “Video + sound”.",
            ),
            (
                K::Drm,
                none(),
                "This video is DRM-protected and can’t be downloaded.",
            ),
            (
                K::Internal,
                facts(|facts| facts.page_not_understood = true),
                "Couldn’t read this page. The site may have changed; check for an app update.",
            ),
            (
                K::SignInNeeded,
                none(),
                "This post is private or needs a login.",
            ),
            (
                K::Disk,
                disk(DiskProblem::Full { room }),
                "Not enough space on the disk. Free up 1.2 GB, then retry.",
            ),
            (
                K::Disk,
                disk(DiskProblem::Full { room: None }),
                "Not enough space on the disk. Free up some space, then retry.",
            ),
            (
                K::Disk,
                disk(DiskProblem::NoPermission),
                "Can’t write to ~/Downloads. Choose another folder in Settings.",
            ),
            (
                K::Disk,
                disk(DiskProblem::MissingFolder),
                "Can’t write to ~/Downloads. Choose another folder in Settings.",
            ),
            (
                K::Disk,
                disk(DiskProblem::Other),
                "Can’t write to ~/Downloads. Choose another folder in Settings.",
            ),
            (
                K::FileChanged,
                none(),
                "The file changed on the server. Retry downloads it again from the start.",
            ),
            (
                K::GeoBlocked,
                none(),
                "This video isn’t available in your country.",
            ),
            (
                K::Unsupported,
                none(),
                "The app can’t download from this link yet.",
            ),
            (
                K::Unsupported,
                facts(|facts| facts.list_too_long = true),
                "This list is too long to download at once. Add a shorter one, or links to \
                 single items.",
            ),
            (
                K::RateLimited,
                status(429),
                "example.com is limiting downloads at the moment. Retry later.",
            ),
            (
                K::FormatGone,
                none(),
                "The quality chosen isn’t offered any more. Add the link again.",
            ),
            (K::Internal, none(), UNKNOWN),
            (K::Other, none(), UNKNOWN),
        ]
    }

    #[test]
    fn every_kind_has_the_sentence_of_the_design() {
        for (kind, facts, text) in every_kind() {
            assert_eq!(said(kind, &facts), text, "{kind:?}: {facts:?}");
        }
        // Saved by a version that did not know kinds.
        let none = FailureFacts::default();
        assert_eq!(sentence(None, &none, HOST, "~/Downloads"), UNKNOWN);
    }

    #[test]
    fn a_full_disk_says_how_much_to_free() {
        const MB: u64 = 1 << 20;
        let said = |needed, free| {
            let room = Some(DiskFull { needed, free });
            said(FailureKind::Disk, &disk(DiskProblem::Full { room }))
        };
        for (missing, space) in [
            // To the safe side: a little more is no harm.
            (1, "1 MB"),
            (340 * MB, "340 MB"),
            (340 * MB + 1, "341 MB"),
            (1023 * MB, "1023 MB"),
            (1023 * MB + 1, "1.0 GB"),
            (1024 * MB, "1.0 GB"),
            (1024 * MB + 1, "1.1 GB"),
            (3 << 40, "3.0 TB"),
        ] {
            let text = format!("Not enough space on the disk. Free up {space}, then retry.");
            assert_eq!(said(9 * MB + missing, 9 * MB), text);
        }
    }

    #[test]
    fn a_full_disk_without_numbers_says_to_free_some() {
        let text = "Not enough space on the disk. Free up some space, then retry.";
        let none = disk(DiskProblem::Full { room: None });
        assert_eq!(said(FailureKind::Disk, &none), text);
        // Something else had filled it for a moment.
        let room = Some(DiskFull { needed: 5, free: 9 });
        let over = disk(DiskProblem::Full { room });
        assert_eq!(said(FailureKind::Disk, &over), text);
    }

    #[test]
    fn a_full_disk_is_not_the_folders_fault() {
        let is_folder = |kind, facts: FailureFacts| is_about_folder(Some(kind), &facts);
        for problem in [
            DiskProblem::NoPermission,
            DiskProblem::MissingFolder,
            DiskProblem::Other,
        ] {
            assert!(is_folder(FailureKind::Disk, disk(problem)));
        }
        // From a version that said no more.
        assert!(is_folder(FailureKind::Disk, FailureFacts::default()));
        let full = disk(DiskProblem::Full { room: None });
        assert!(!is_folder(FailureKind::Disk, full));
        assert!(!is_folder(FailureKind::Server, status(404)));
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
    fn no_sentence_shows_a_query_or_a_login() {
        let link = "https://bob:hunter2@media.example.com/watch?token=tok3n#frag";
        let host = crate::format::host(link);
        for (kind, facts, _) in every_kind() {
            let text = sentence(Some(kind), &facts, host.as_deref(), "~/Downloads");
            for secret in ["bob", "hunter2", "tok3n", "token", "frag", "?", "@", "://"] {
                assert!(!text.contains(secret), "{text}");
            }
        }
    }

    #[test]
    fn every_sentence_fits_the_row_and_keeps_the_rules() {
        let host = format!("{}.cdn.example.com", "a".repeat(200));
        let folder = format!("/Volumes/{}/Downloads", "Müller ".repeat(40));
        for (kind, facts, _) in every_kind() {
            for host in [HOST, Some(host.as_str()), None] {
                let text = sentence(Some(kind), &facts, host, &folder);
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
