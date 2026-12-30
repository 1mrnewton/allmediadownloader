//! What a failed row says: one sentence for each kind of failure (§8.5),
//! what happened and then what to do.
//!
//! The core gives the kind, the facts that go with it, and a technical text.
//! That text is for the log and for "Copy details", and nothing here gets to
//! see it.

use allmedia_core::{DiskProblem, FailureFacts, FailureKind, Url};

use crate::ui::short_path;

/// Said when there is nothing better to say.
pub(super) const UNKNOWN: &str = "Couldn’t finish this download. Open the log for details.";

/// A message fits a failed row at the window's default size.
const LONGEST: usize = 100;
/// The most of a host that leaves room for the sentence.
const HOST_MAX: usize = 28;

/// The folder that the file of a failed download was to go to.
#[derive(Clone, Copy)]
pub(super) struct Place<'a> {
    /// As it is shown.
    pub(super) folder: &'a str,
    /// The download has begun there, and can go to no other.
    pub(super) is_kept: bool,
}

/// The sentence for a failure. `host` is the server the `link` names.
pub(super) fn sentence(
    kind: Option<FailureKind>,
    facts: &FailureFacts,
    link: &str,
    host: Option<&str>,
    place: Place<'_>,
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
        Some(K::Drm) => format!("{} DRM-protected and can’t be downloaded.", protected(link)),
        Some(K::SignInNeeded) => "This post is private or needs a login.".to_owned(),
        Some(K::GeoBlocked) => "This video isn’t available in your country.".to_owned(),
        Some(K::Unsupported) if facts.list_too_long => {
            "This list is too long to download at once. Add a shorter one, or links to single \
             items."
                .to_owned()
        }
        Some(K::Unsupported) => match &facts.not_handled {
            Some(name) => not_handled(name, facts.instead.as_deref()),
            None => "The app can’t download from this link yet.".to_owned(),
        },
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
            // The settings would change nothing for this one.
            _ if place.is_kept => about_folder(
                "The download stays in ",
                place.folder,
                ". Make the folder writable, or add the link again.",
            ),
            _ => about_folder(
                "Can’t write to ",
                place.folder,
                ". Choose another folder in Settings.",
            ),
        },
        Some(K::Internal) if facts.page_not_understood => {
            "Couldn’t read this page. The site may have changed.".to_owned()
        }
        // Also the kinds that later versions of the core add.
        _ => UNKNOWN.to_owned(),
    };
    debug_assert!(text.chars().count() <= LONGEST, "too long: {text}");
    text
}

/// What a link leads to that is protected. The core has one kind for all of
/// it; the services that have songs can be told by their address.
fn protected(link: &str) -> &'static str {
    let link = Url::parse(link).ok();
    let host = link.as_ref().and_then(Url::host_str).unwrap_or_default();
    let is_music = |part| matches!(part, "music" | "spotify" | "tidal" | "deezer");
    if !host.split('.').any(is_music) {
        return "This video is";
    }
    let mut path = link.iter().filter_map(Url::path_segments).flatten();
    let is_list = path.any(|part| {
        let kind = part.trim_end_matches('s');
        matches!(
            kind,
            "album" | "playlist" | "user-playlist" | "artist" | "mix"
        )
    });
    // A song of Apple Music is one in its album: `/album/name/1?i=2`.
    let is_one_of_them = link
        .iter()
        .any(|link| link.query_pairs().any(|(key, _)| key == "i"));
    if is_list && !is_one_of_them {
        "These songs are"
    } else {
        "This song is"
    }
}

/// A page of a kind that the app knows and doesn't handle, in the core's
/// words: what it is, and what to do instead if there is room for it.
fn not_handled(name: &str, instead: Option<&str>) -> String {
    let what = format!("{} can’t be downloaded yet.", capital(name));
    let whole = instead.map(|instead| format!("{what} {}.", capital(instead)));
    [whole, Some(what)]
        .into_iter()
        .flatten()
        .find(|text| text.chars().count() <= LONGEST)
        .unwrap_or_else(|| "The app can’t download from this link yet.".to_owned())
}

/// The words of the core as a sentence of the window begins with them.
fn capital(words: &str) -> String {
    let words = words.replace('\'', "’");
    let mut rest = words.chars();
    let first = rest.next().into_iter().flat_map(char::to_uppercase);
    first.chain(rest).collect()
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

/// A sentence with a folder in it, which is shortened as everywhere in the
/// window (§3.5).
fn about_folder(before: &str, folder: &str, after: &str) -> String {
    let room = LONGEST - before.chars().count() - after.chars().count();
    let folder = short_path(folder, |text| text.chars().count() <= room);
    format!("{before}{folder}{after}")
}

/// A host, with its middle left out when it is long. Its end is the part that
/// says whose it is.
fn short(host: &str) -> String {
    let count = host.chars().count();
    if count <= HOST_MAX {
        return host.to_owned();
    }
    let head = HOST_MAX / 3;
    let tail = HOST_MAX - head - 1;
    let start: String = host.chars().take(head).collect();
    let end: String = host.chars().skip(count - tail).collect();
    format!("{start}…{end}")
}

#[cfg(test)]
mod tests {
    use allmedia_core::DiskFull;

    use super::*;

    const LINK: &str = "https://example.com/watch/1";
    const HOST: Option<&str> = Some("example.com");
    const PLACE: Place<'_> = Place {
        folder: "~/Downloads",
        is_kept: false,
    };

    fn said(kind: FailureKind, facts: &FailureFacts) -> String {
        sentence(Some(kind), facts, LINK, HOST, PLACE)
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
                "Couldn’t read this page. The site may have changed.",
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
                facts(|facts| facts.not_handled = Some("folders this large".to_owned())),
                "Folders this large can’t be downloaded yet.",
            ),
            (
                K::Unsupported,
                facts(|facts| {
                    facts.not_handled = Some("GitHub repositories".to_owned());
                    facts.instead = Some("open a release and copy the link of a file".to_owned());
                }),
                "GitHub repositories can’t be downloaded yet. Open a release and copy the link of \
                 a file.",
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
        assert_eq!(sentence(None, &none, LINK, HOST, PLACE), UNKNOWN);
    }

    #[test]
    fn a_song_is_no_video() {
        for (link, what) in [
            ("https://www.netflix.com/title/1", "This video is"),
            ("https://tv.apple.com/us/movie/a/1", "This video is"),
            ("https://open.spotify.com/track/1", "This song is"),
            ("https://open.spotify.com/album/1?si=2", "These songs are"),
            (
                "https://open.spotify.com/user/a/playlist/1",
                "These songs are",
            ),
            ("https://music.apple.com/us/song/a/1", "This song is"),
            ("https://music.apple.com/us/album/a/1", "These songs are"),
            ("https://music.apple.com/us/album/a/1?i=2", "This song is"),
            ("https://tidal.com/browse/mix/1", "These songs are"),
            ("https://www.deezer.com/en/track/1", "This song is"),
            ("https://music.amazon.de/artists/1", "These songs are"),
            ("https://music.amazon.de/tracks/1", "This song is"),
            ("no link", "This video is"),
        ] {
            let none = FailureFacts::default();
            assert_eq!(
                sentence(Some(FailureKind::Drm), &none, link, HOST, PLACE),
                format!("{what} DRM-protected and can’t be downloaded."),
                "{link}"
            );
        }
    }

    #[test]
    fn a_hint_that_is_too_long_is_left_out() {
        let what = "Lists of all kinds can’t be downloaded yet.";
        let hint = "open one and copy the link of a file that is in it";
        assert_eq!(
            not_handled("lists of all kinds", Some(hint)),
            format!("{what} Open one and copy the link of a file that is in it.")
        );
        let long = hint.repeat(2);
        assert_eq!(not_handled("lists of all kinds", Some(&long)), what);
        assert_eq!(
            not_handled(&long, None),
            "The app can’t download from this link yet."
        );
        assert_eq!(
            not_handled("pages", Some("copy the file's link")),
            "Pages can’t be downloaded yet. Copy the file’s link."
        );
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
    fn a_download_that_has_begun_is_not_sent_to_the_settings() {
        let place = Place {
            is_kept: true,
            ..PLACE
        };
        let facts = disk(DiskProblem::NoPermission);
        assert_eq!(
            sentence(Some(FailureKind::Disk), &facts, LINK, HOST, place),
            "The download stays in ~/Downloads. Make the folder writable, or add the link again."
        );
    }

    #[test]
    fn a_folder_is_shortened_as_everywhere() {
        let facts = disk(DiskProblem::NoPermission);
        let said = |folder, is_kept| {
            let place = Place { folder, is_kept };
            sentence(Some(FailureKind::Disk), &facts, LINK, HOST, place)
        };
        let long = "a name of a folder that goes on and on";
        let [in_long, is_long] = [
            format!("/Volumes/a/{long}/Saved"),
            format!("/Volumes/a/b/{long}"),
        ];
        for (folder, short) in [
            ("~/Downloads", "~/Downloads"),
            ("~/dev/app/target/qa9/dl2", "~/…/qa9/dl2"),
            (r"C:\Users\ama\Videos\Saved", r"C:\…\Videos\Saved"),
            // Too long even so.
            (&in_long, "…/Saved"),
            (&is_long, "a name of a folder that goe…"),
        ] {
            let text = said(folder, true);
            let rest = "Make the folder writable, or add the link again.";
            assert_eq!(text, format!("The download stays in {short}. {rest}"));
        }
        // There is more room in the shorter sentence.
        assert_eq!(
            said("/Volumes/Films of 2026/Festivals in Accra/Saved", false),
            "Can’t write to /Volumes/…/Festivals in Accra/Saved. Choose another folder in Settings."
        );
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
            let text = sentence(Some(kind), &facts, link, host.as_deref(), PLACE);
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
            for (host, is_kept) in [(HOST, false), (Some(host.as_str()), true), (None, false)] {
                let folder = &folder;
                let place = Place { folder, is_kept };
                let text = sentence(Some(kind), &facts, LINK, host, place);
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
