//! What a failed row says: one sentence for each kind of failure (§8.5),
//! what happened and then what to do.
//!
//! The core gives the kind, the facts that go with it, and a technical text.
//! That text is for the log and for "Copy details", and nothing here gets to
//! see it.

use allmedia_core::{DiskProblem, FailureFacts, FailureKind, FreshLink, TorrentProblem, Url};

use super::needs::Room;
use crate::{
    format,
    refused::{SAME_TORRENT, UNREADABLE_TORRENT},
    ui::{Fitted, path_sentence},
};

/// Said when there is nothing better to say.
pub(super) const UNKNOWN: &str = "Couldn’t finish this download. Open the log for details.";

const EXPIRED_WITH_PAGE: &str =
    "This link has expired. Get a fresh link from its page, and the download goes on.";
const EXPIRED: &str =
    "This link has expired. The download can go on with another link to the file.";

/// Not a failure: the torrent goes on without its trackers.
pub(super) const TRACKERS_REFUSED: &str =
    "The trackers refused this torrent. Peers are still looked for without them.";

/// A message fits a failed row at the window's default size. One that names a
/// folder is fitted to the row that it is in.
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
    /// On its disk.
    pub(super) room: &'a Room,
}

/// What is said of a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Said {
    Text(String),
    Folder(OfFolder),
}

/// A sentence that names a folder, and one that says what to do. How much of
/// the path there is room for is known only when the line is laid out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OfFolder {
    before: &'static str,
    /// All of its path, as it is shown.
    folder: String,
    /// What follows the path: both sentences to their end, and only the first.
    ends: [&'static str; 2],
}

impl Said {
    /// As one text, for a place where it can have several lines. A path in it
    /// is shortened as everywhere in the window (§3.5).
    pub(super) fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Folder(said) => said.with(&format::middle(&said.folder)),
        }
    }

    /// The same with all of the path, however long that is: for a tooltip.
    pub(super) fn whole(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Folder(said) => said.with(&said.folder),
        }
    }
}

impl OfFolder {
    fn with(&self, folder: &str) -> String {
        format!("{}{folder}{}", self.before, self.ends[0])
    }

    /// On one line, after `start`. Where there is no room for what to do, that
    /// is in the tooltip, which is up to the caller.
    pub(super) fn line(&self, id: &'static str, start: &str) -> Fitted {
        let before = format!("{start}{}", self.before);
        path_sentence(id, before, self.folder.clone(), &self.ends).without_tip()
    }
}

/// The sentence for a failure as one text: see [`failure`].
pub(super) fn sentence(
    kind: Option<FailureKind>,
    facts: &FailureFacts,
    link: &str,
    host: Option<&str>,
    place: Place<'_>,
    fresh: Option<FreshLink>,
) -> String {
    failure(kind, facts, link, host, place, fresh).text()
}

/// What to say of a failure. `host` is the server the `link` names, and
/// `fresh` what can be done if it has expired.
pub(super) fn failure(
    kind: Option<FailureKind>,
    facts: &FailureFacts,
    link: &str,
    host: Option<&str>,
    place: Place<'_>,
    fresh: Option<FreshLink>,
) -> Said {
    use FailureKind as K;
    if let Some(sentence) = facts.torrent.and_then(of_torrent) {
        return Said::Text(sentence.to_owned());
    }
    if facts.cookies_sent && is_about_login(kind, facts) {
        return Said::Text(match needs_login(kind, facts) {
            true => login_refused(facts.status),
            false => refused_with_login(facts.status, host),
        });
    }
    let short = |host| format::ends(host, HOST_MAX);
    let who = host.map_or_else(|| "The server".to_owned(), short);
    let text = match kind {
        Some(K::Network) => {
            let who = host.map_or_else(|| "the server".to_owned(), short);
            format!("Can’t reach {who}. Check the connection, then retry.")
        }
        Some(K::Server) => return Said::Text(answered(facts.status, &who)),
        Some(K::NotFound) => "The file isn’t at this link any more.".to_owned(),
        Some(K::Refused) => {
            format!("{who} refused the download. The link may have expired or need a login.")
        }
        Some(K::LinkExpired) => match fresh {
            Some(fresh) if fresh.has_page => EXPIRED_WITH_PAGE.to_owned(),
            Some(_) => EXPIRED.to_owned(),
            // Of a supported site, or one that has nothing to go on from.
            None => {
                "This link has expired. Get a fresh link from the page and add it again.".to_owned()
            }
        },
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
        Some(K::SignInNeeded) => {
            "This post is private or needs a login. Import your cookies for this site, then retry."
                .to_owned()
        }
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
            Some(DiskProblem::Full { .. }) => place.room.sentence(),
            _ => return Said::Folder(of_folder(facts, place)),
        },
        Some(K::Internal) if facts.page_not_understood => {
            "Couldn’t read this page. The site may have changed.".to_owned()
        }
        // Also the kinds that later versions of the core add.
        _ => UNKNOWN.to_owned(),
    };
    debug_assert!(text.chars().count() <= LONGEST, "too long: {text}");
    Said::Text(text)
}

/// The folder is the reason, and not that its disk is full.
fn of_folder(facts: &FailureFacts, place: Place<'_>) -> OfFolder {
    let (before, ends) = match facts.disk {
        // There can be another one in its place.
        Some(DiskProblem::Away) => (
            "The folder ",
            [
                " is gone. Connect its disk, or remove the download to start over.",
                " is gone.",
            ],
        ),
        // The settings would change nothing for this one.
        _ if place.is_kept => (
            "The download stays in ",
            [". Make the folder writable, or add the link again.", "."],
        ),
        _ => (
            "Can’t write to ",
            [". Choose another folder in Settings.", "."],
        ),
    };
    OfFolder {
        before,
        folder: place.folder.to_owned(),
        ends,
    }
}

/// What only a torrent fails with. `None` for what has no words of its own.
fn of_torrent(problem: TorrentProblem) -> Option<&'static str> {
    Some(match problem {
        TorrentProblem::NoDetails => {
            "Couldn’t get this torrent’s details from peers. Check the magnet link, or use its \
             torrent file."
        }
        TorrentProblem::Unreadable => UNREADABLE_TORRENT,
        TorrentProblem::AlreadyInList => SAME_TORRENT,
        TorrentProblem::DataDamaged => {
            "Some data on disk didn’t pass its check. Retry downloads those pieces again."
        }
        _ => return None,
    })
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
        Some(code @ 401) => {
            format!("{who} needs a login ({code}). Import your cookies for this site, then retry.")
        }
        Some(code @ 403) => format!(
            "{who} refused the download ({code}). The link may have expired or need a login."
        ),
        Some(code) => format!("{who} couldn’t send the file ({code}). Retry later."),
        None => format!("{who} couldn’t send the file. Retry later."),
    }
}

/// The code as it follows the words, where the server answered with one.
fn code(status: Option<u16>) -> String {
    status.map(|code| format!(" ({code})")).unwrap_or_default()
}

/// The server has got the cookies that the user had imported, and still wants
/// a login.
fn login_refused(status: Option<u16>) -> String {
    let code = code(status);
    format!("Your saved login for this site no longer works{code}. Import new cookies, then retry.")
}

/// The server has got them and only says no, for which there are other reasons
/// than the login. A host that would make the message too long is not named.
fn refused_with_login(status: Option<u16>, host: Option<&str>) -> String {
    let said = format!(
        " refused the download{}, with your saved login too. Retry, or import new cookies.",
        code(status)
    );
    let room = LONGEST - said.chars().count();
    let host = host.filter(|host| host.chars().count() <= room);
    host.unwrap_or("The server").to_owned() + &said
}

/// Whether it has failed because nobody was signed in, or not any more. A
/// server that only says no (403) may mean something else, also where it had
/// got the login. A link that has expired stays so for everybody.
pub(super) fn needs_login(kind: Option<FailureKind>, facts: &FailureFacts) -> bool {
    kind == Some(FailureKind::SignInNeeded)
        || (kind != Some(FailureKind::LinkExpired) && facts.status == Some(401))
}

/// Whether it needs a login, or was refused with one: then other cookies are
/// something new to try.
pub(super) fn is_about_login(kind: Option<FailureKind>, facts: &FailureFacts) -> bool {
    needs_login(kind, facts) || (kind != Some(FailureKind::LinkExpired) && facts.cookies_sent)
}

/// The same, or it may be so: a login could be what was missing.
pub(super) fn may_need_login(kind: Option<FailureKind>, facts: &FailureFacts) -> bool {
    let is_refused = kind == Some(FailureKind::Refused)
        || (kind != Some(FailureKind::LinkExpired) && facts.status == Some(403));
    is_refused || is_about_login(kind, facts)
}

/// Whether the folder the files go to can't be written to. A full disk is
/// another matter: it has room for one file and none for the next.
pub(super) fn is_about_folder(kind: Option<FailureKind>, facts: &FailureFacts) -> bool {
    kind == Some(FailureKind::Disk) && !matches!(facts.disk, Some(DiskProblem::Full { .. }))
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    const LINK: &str = "https://example.com/watch/1";
    const HOST: Option<&str> = Some("example.com");
    /// A disk without a name that has been full.
    static ROOM: LazyLock<Room> = LazyLock::new(|| Room::told(&FailureFacts::default()));

    fn at(folder: &str, is_kept: bool) -> Place<'_> {
        Place {
            folder,
            is_kept,
            room: &ROOM,
        }
    }

    fn said(kind: FailureKind, facts: &FailureFacts) -> String {
        sentence(
            Some(kind),
            facts,
            LINK,
            HOST,
            at("~/Downloads", false),
            None,
        )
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
                "This post is private or needs a login. Import your cookies for this site, then \
                 retry.",
            ),
            (
                K::Server,
                status(401),
                "example.com needs a login (401). Import your cookies for this site, then retry.",
            ),
            (
                K::SignInNeeded,
                facts(|facts| facts.cookies_sent = true),
                "Your saved login for this site no longer works. Import new cookies, then retry.",
            ),
            (
                K::Server,
                facts(|facts| {
                    facts.status = Some(403);
                    facts.cookies_sent = true;
                }),
                "example.com refused the download (403), with your saved login too. Retry, or \
                 import new cookies.",
            ),
            (
                K::Server,
                facts(|facts| {
                    facts.status = Some(401);
                    facts.cookies_sent = true;
                }),
                "Your saved login for this site no longer works (401). Import new cookies, then \
                 retry.",
            ),
            (
                K::LinkExpired,
                facts(|facts| {
                    facts.status = Some(403);
                    facts.cookies_sent = true;
                }),
                "This link has expired. Get a fresh link from the page and add it again.",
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
                disk(DiskProblem::Away),
                "The folder ~/Downloads is gone. Connect its disk, or remove the download to \
                 start over.",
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
        assert_eq!(
            sentence(None, &none, LINK, HOST, at("~/Downloads", false), None),
            UNKNOWN
        );
    }

    #[test]
    fn an_expired_link_leads_to_what_helps() {
        let mut fresh = FreshLink::default();
        let of = |fresh| {
            let (kind, none) = (Some(FailureKind::LinkExpired), FailureFacts::default());
            sentence(kind, &none, LINK, HOST, at("~/Downloads", false), fresh)
        };
        assert_eq!(of(Some(fresh)), EXPIRED);
        fresh.has_page = true;
        assert_eq!(of(Some(fresh)), EXPIRED_WITH_PAGE);
        assert!(of(None).ends_with("add it again."));
        // The debug build would have said so if they were too long.
    }

    #[test]
    fn a_long_host_is_not_named_where_there_is_no_room_for_it() {
        let refused = facts(|facts| {
            facts.status = Some(403);
            facts.cookies_sent = true;
        });
        for (host, who) in [
            (Some("www.example.com"), "www.example.com"),
            (Some("downloads.example.com"), "The server"),
            (None, "The server"),
        ] {
            let place = at("~/Downloads", false);
            let text = sentence(Some(FailureKind::Server), &refused, LINK, host, place, None);
            assert!(
                text.starts_with(&format!("{who} refused the download (403), ")),
                "{text}"
            );
            assert!(text.chars().count() <= LONGEST, "{text}");
        }
    }

    #[test]
    fn cookies_are_offered_where_a_login_could_help() {
        use FailureKind as K;
        let sent = |code| {
            facts(|facts| {
                facts.status = code;
                facts.cookies_sent = true;
            })
        };
        let none = FailureFacts::default();
        for (kind, facts, needs, about, may) in [
            (Some(K::SignInNeeded), &none, true, true, true),
            (Some(K::SignInNeeded), &sent(None), true, true, true),
            (Some(K::Server), &status(401), true, true, true),
            (Some(K::Server), &sent(Some(401)), true, true, true),
            (Some(K::Server), &status(403), false, false, true),
            (Some(K::Server), &sent(Some(403)), false, true, true),
            (Some(K::Refused), &none, false, false, true),
            (Some(K::Server), &status(404), false, false, false),
            (Some(K::LinkExpired), &status(403), false, false, false),
            (Some(K::LinkExpired), &sent(Some(403)), false, false, false),
            (Some(K::GeoBlocked), &none, false, false, false),
            (None, &none, false, false, false),
        ] {
            assert_eq!(needs_login(kind, facts), needs, "{kind:?} {facts:?}");
            assert_eq!(is_about_login(kind, facts), about, "{kind:?} {facts:?}");
            assert_eq!(may_need_login(kind, facts), may, "{kind:?} {facts:?}");
        }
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
                sentence(
                    Some(FailureKind::Drm),
                    &none,
                    link,
                    HOST,
                    at("~/Downloads", false),
                    None,
                ),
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
    fn a_download_that_has_begun_is_not_sent_to_the_settings() {
        let place = at("~/Downloads", true);
        let facts = disk(DiskProblem::NoPermission);
        assert_eq!(
            sentence(Some(FailureKind::Disk), &facts, LINK, HOST, place, None),
            "The download stays in ~/Downloads. Make the folder writable, or add the link again."
        );
    }

    #[test]
    fn a_folder_is_shortened_as_everywhere() {
        let said = |folder, problem, is_kept| {
            let (facts, place) = (disk(problem), at(folder, is_kept));
            failure(Some(FailureKind::Disk), &facts, LINK, HOST, place, None)
        };
        let long = "/Volumes/Films of 2026/Festivals in Accra/Saved";
        for (folder, short) in [
            ("~/Downloads", "~/Downloads"),
            ("~/dev/app/target/qa9/dl2", "~/…/qa9/dl2"),
            (r"C:\Users\ama\Videos\Saved", r"C:\…\Videos\Saved"),
            (long, "/Volumes/…/Festivals in Accra/Saved"),
        ] {
            for (problem, is_kept, before, after) in [
                (
                    DiskProblem::NoPermission,
                    false,
                    "Can’t write to ",
                    ". Choose another folder in Settings.",
                ),
                (
                    DiskProblem::NoPermission,
                    true,
                    "The download stays in ",
                    ". Make the folder writable, or add the link again.",
                ),
                (
                    DiskProblem::Away,
                    true,
                    "The folder ",
                    " is gone. Connect its disk, or remove the download to start over.",
                ),
            ] {
                let said = said(folder, problem, is_kept);
                assert_eq!(said.text(), format!("{before}{short}{after}"));
                assert_eq!(said.whole(), format!("{before}{folder}{after}"));
                // Without what to do it is a sentence still.
                let Said::Folder(said) = said else {
                    panic!("it names a folder");
                };
                let [both, first] = said.ends;
                assert!(both.starts_with(first) && first.ends_with('.'), "{both}");
            }
        }
    }

    #[test]
    fn a_full_disk_is_not_the_folders_fault() {
        let is_folder = |kind, facts: FailureFacts| is_about_folder(Some(kind), &facts);
        for problem in [
            DiskProblem::NoPermission,
            DiskProblem::MissingFolder,
            DiskProblem::Away,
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
            let text = sentence(
                Some(kind),
                &facts,
                link,
                host.as_deref(),
                at("~/Downloads", false),
                None,
            );
            for secret in ["bob", "hunter2", "tok3n", "token", "frag", "?", "@", "://"] {
                assert!(!text.contains(secret), "{text}");
            }
        }
    }

    #[test]
    fn every_sentence_fits_the_row_and_keeps_the_rules() {
        let host = format!("{}.cdn.example.com", "a".repeat(200));
        for (kind, facts, _) in every_kind() {
            for (host, is_kept) in [(HOST, false), (Some(host.as_str()), true), (None, false)] {
                let place = at("~/Downloads", is_kept);
                let text = sentence(Some(kind), &facts, LINK, host, place, None);
                assert!(text.chars().count() <= LONGEST, "too long: {text}");
                assert!(text.ends_with('.'), "{text}");
                assert!(!text.contains('\'') && !text.contains('!'), "{text}");
                let lower = text.to_lowercase();
                for word in ["invalid", "unexpected", "went wrong", "please", "error"] {
                    assert!(!lower.contains(word), "{text}");
                }
            }
        }
    }
}
