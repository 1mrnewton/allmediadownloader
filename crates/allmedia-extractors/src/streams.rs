//! Not a site: turns the streams a site lists into the qualities inside them.
//!
//! A site's own code reads what the site says and does no more requests: it
//! lists a stream as one format whose link is the manifest. [`open`] and
//! [`open_video`] then read the manifest and put its qualities in the place
//! of that format, beside the plain files the site offers.
//!
//! - **One manifest per video.** Where a site has several (HLS and DASH, or
//!   two names for a stream), they hold the same video, so the first is
//!   enough. The next is asked for only if that one can't be read. A site
//!   lists the one to use first.
//! - **A plain file goes before a stream of the same size.** It is one file,
//!   and its download can be split and resumed. The selector would take the
//!   stream if that states a frame rate or a higher bitrate, so a quality
//!   that a file has as well is left out.
//! - **The best file has a size.** Without one it would never be taken, and
//!   nobody could tell which quality it stands for. Where the site doesn't
//!   say, the file itself is asked. A file that doesn't tell either stands for
//!   no quality, and the best of the stream is taken.
//! - **Files do without the stream.** If it can't be read or is protected,
//!   the files are offered and the log says why. When the stream is all there
//!   is, that is the error.
//! - **A server that is down costs its time once.** The videos of a post are
//!   mostly on one server. When that fails for the first, it is asked for the
//!   second without repeats, and after that for none ([`Servers`]).
//! - **What is left out is told.** The list has the ids of those videos and
//!   the reasons, so that nobody takes them for gone.

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction,
    manifest::{self, Down, NO_SOUND, Offer, Servers, joined_note},
    types::{
        Format, FormatKind, LeftOut, LeftOutReason, MediaInfo, Playlist, PlaylistEntry, Protocol,
    },
};
use tracing::{debug, warn};

use crate::frame::Looks;

/// What the videos of one post share while they are opened.
#[derive(Default)]
struct Post {
    servers: Servers,
    looks: Looks,
}

/// Why a video could not be opened.
enum Closed {
    Because(ExtractError),
    /// It was not asked for, because its server is down.
    NotAsked(Down),
}

/// Opens the streams of every video in `found`.
///
/// A video in a playlist that turns out to have nothing to download, or whose
/// server fails, is left out, and the title and the list say so. If nothing
/// else is in it, that is the error. Asked to wait, we ask for none of the
/// others either: the whole list is there later.
pub(crate) async fn open(
    cx: &ExtractCx,
    mut found: Extraction,
) -> Result<Extraction, ExtractError> {
    match &mut found {
        Extraction::Media(info) => open_video(cx, info).await?,
        Extraction::Playlist(list) => open_list(cx, list).await?,
        _ => {}
    }
    Ok(found)
}

async fn open_list(cx: &ExtractCx, list: &mut Playlist) -> Result<(), ExtractError> {
    let mut post = Post::default();
    let (mut refusal, mut failure) = (None, None);
    let mut entries = Vec::with_capacity(list.entries.len());
    for (index, mut entry) in std::mem::take(&mut list.entries).into_iter().enumerate() {
        if let PlaylistEntry::Media(info) = &mut entry {
            post.servers.next_video();
            let (reason, message) = match open_in(cx, info, |_| false, &mut post).await {
                Ok(()) => {
                    entries.push(entry);
                    continue;
                }
                Err(Closed::Because(ExtractError::RateLimited)) => {
                    return Err(ExtractError::RateLimited);
                }
                Err(Closed::Because(error)) => {
                    let why = (LeftOutReason::from(&error), error.to_string());
                    if is_final(&error) {
                        keep_worse(&mut refusal, error);
                    } else {
                        failure.get_or_insert(error);
                    }
                    why
                }
                Err(Closed::NotAsked(down)) => (down.reason, down.message),
            };
            warn!(extractor = %info.extractor, id = %info.id, error = message, "video left out");
            let left_out = LeftOut::new(&info.id, index, reason, message);
            list.left_out.push(left_out);
            continue;
        }
        entries.push(entry);
    }
    // What may be over later goes before what stays.
    if let (true, Some(error)) = (entries.is_empty(), failure.or(refusal)) {
        return Err(error);
    }
    list.entries = entries;
    if let Some(left_out) = in_words(&list.left_out) {
        let title = list.title.as_deref().unwrap_or(&list.id);
        list.title = Some(format!("{title} ({left_out})"));
    }
    Ok(())
}

/// Says for the title which videos are missing: those under DRM, and those the
/// site didn't give for another reason.
fn in_words(left_out: &[LeftOut]) -> Option<String> {
    let is_protected = |item: &&LeftOut| item.reason == LeftOutReason::Protected;
    let protected = left_out.iter().filter(is_protected).count();
    let closed = left_out.len() - protected;
    let videos = |n: usize| if n == 1 { "video" } else { "videos" };
    let mut parts = Vec::new();
    if protected > 0 {
        parts.push(format!("{protected} protected {}", videos(protected)));
    }
    if closed > 0 {
        let doesnt = if closed == 1 { "doesn't" } else { "don't" };
        parts.push(format!("{closed} {} that {doesnt} open", videos(closed)));
    }
    (!parts.is_empty()).then(|| format!("without {}", parts.join(" and ")))
}

/// Puts the qualities inside the streams of `info` in the place of the
/// streams. Every format that is no plain file is taken for a manifest of the
/// whole video. What the site says of it counts for its qualities too: that
/// the video has no sound, and the note.
pub(crate) async fn open_video(cx: &ExtractCx, info: &mut MediaInfo) -> Result<(), ExtractError> {
    open_video_until(cx, info, |_| false).await
}

/// [`open_video`], where after some errors the next manifest is not asked for:
/// those for which `is_enough` holds.
pub(crate) async fn open_video_until(
    cx: &ExtractCx,
    info: &mut MediaInfo,
    is_enough: fn(&ExtractError) -> bool,
) -> Result<(), ExtractError> {
    let opened = open_in(cx, info, is_enough, &mut Post::default()).await;
    opened.map_err(|closed| match closed {
        Closed::Because(error) => error,
        // A server is not down before a second video.
        Closed::NotAsked(down) => ExtractError::Refused(down.message),
    })
}

/// [`open_video_until`] for one of the videos of a post.
async fn open_in(
    cx: &ExtractCx,
    info: &mut MediaInfo,
    is_enough: fn(&ExtractError) -> bool,
    post: &mut Post,
) -> Result<(), Closed> {
    let (files, streams): (Vec<Format>, Vec<Format>) = std::mem::take(&mut info.formats)
        .into_iter()
        .partition(|f| f.protocol == Protocol::Http);
    if streams.is_empty() {
        info.formats = files;
        return Ok(());
    }
    let headers: Vec<(String, String)> = info.http_headers.clone().into_iter().collect();
    let (mut refusal, mut not_asked) = (None, None);
    for stream in &streams {
        if let Some(down) = post.servers.why_down(&stream.url) {
            not_asked = Some(down.clone());
            continue;
        }
        match manifest::read_with(cx, &stream.url, &headers, &mut post.servers).await {
            Ok(offer) => {
                info.duration_ms = info.duration_ms.or(offer.duration_ms);
                info.is_live = offer.is_live;
                info.formats = beside(cx, files, stream, offer, &headers, &mut post.looks).await;
                return Ok(());
            }
            Err(error) => {
                debug!(extractor = %info.extractor, url = %stream.url, %error, "stream not read");
                let error = match error.http_status() {
                    Some(429) => ExtractError::RateLimited,
                    _ => error,
                };
                // Asked to wait, or told that the video is protected, we don't
                // try another way to it.
                let is_last = matches!(error, ExtractError::RateLimited | ExtractError::Drm)
                    || is_enough(&error);
                keep_worse(&mut refusal, error);
                if is_last {
                    break;
                }
            }
        }
    }
    let closed = refusal.map(Closed::Because);
    let closed = closed.or(not_asked.map(Closed::NotAsked));
    if files.is_empty()
        && let Some(closed) = closed
    {
        return Err(closed);
    }
    if let Some(closed) = closed {
        let error = match closed {
            Closed::Because(error) => error.to_string(),
            Closed::NotAsked(down) => down.message,
        };
        warn!(
            extractor = %info.extractor, id = %info.id, error,
            "only the files are offered, not the stream"
        );
    }
    info.formats = files;
    Ok(())
}

/// The qualities of a stream that no file has, and then the files.
async fn beside(
    cx: &ExtractCx,
    mut files: Vec<Format>,
    stream: &Format,
    offer: Offer,
    headers: &[(String, String)],
    looks: &mut Looks,
) -> Vec<Format> {
    let mut formats = offer.formats;
    let silent = !stream.kind.has_audio();
    for format in formats.iter_mut().filter(|f| f.kind.has_video()) {
        // A playlist that names no codecs doesn't say that there is no sound.
        if silent && format.acodec.is_none() {
            format.kind = FormatKind::VideoOnly;
        }
        let no_sound = (format.kind == FormatKind::VideoOnly).then_some(NO_SOUND);
        format.note = joined_note([no_sound, format.note.as_deref(), stream.note.as_deref()]);
    }
    let has_sound = formats.iter().any(|f| f.kind.has_audio());
    // Sites list the best file last.
    if let Some(best) = files.iter_mut().rfind(|f| is_whole(f, has_sound))
        && size(best).is_none()
        && let Some((width, height)) = looks.size_of(cx, &best.url, headers).await
    {
        best.width = Some(width);
        best.height = Some(height);
    }
    formats.retain(|f| !files.iter().any(|file| replaces(file, f, has_sound)));
    formats.extend(files);
    manifest::unique_ids(&mut formats);
    formats
}

/// Whether `file` is a video with all the stream has. `has_sound` is whether
/// that has any, in a quality or apart: a silent file does not replace it.
fn is_whole(file: &Format, has_sound: bool) -> bool {
    file.kind.has_video() && (file.kind.has_audio() || !has_sound)
}

/// Whether `file` makes a quality of the stream needless.
fn replaces(file: &Format, quality: &Format, has_sound: bool) -> bool {
    is_whole(file, has_sound)
        && quality.kind.has_video()
        && matches!((size(file), size(quality)), (Some(a), Some(b)) if is_same_size(a, b))
}

fn size(format: &Format) -> Option<(u32, u32)> {
    format.width.zip(format.height)
}

/// Whether two frames are one size of a video. Encoders round a side to a
/// multiple of 2 or more, each in its own way: 480 by 852 and 480 by 854.
fn is_same_size(a: (u32, u32), b: (u32, u32)) -> bool {
    let near = |a: u32, b: u32| u64::from(a.abs_diff(b)) * 50 <= u64::from(a.max(b));
    near(a.0, b.0) && near(a.1, b.1)
}

/// Asking again would bring the same answer.
fn is_final(error: &ExtractError) -> bool {
    match error {
        ExtractError::RateLimited => false,
        ExtractError::Net(_) => error.http_status().is_some_and(|s| (400..500).contains(&s)),
        _ => true,
    }
}

/// Of two reasons why there is nothing to download, the one to tell: DRM, or
/// else the first.
fn keep_worse(kept: &mut Option<ExtractError>, error: ExtractError) {
    if kept.is_none() || matches!(error, ExtractError::Drm) {
        *kept = Some(error);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use allmedia_extract::{
        Url,
        util::{new_format, new_media},
    };
    use allmedia_net::{Net, NetConfig, RetryPolicy};
    use allmedia_testkit::{Page, PageServer, serve_pages_logged};

    fn format(kind: FormatKind, size: Option<(u32, u32)>) -> Format {
        let url = Url::parse("https://cdn.example/a").expect("url");
        Format {
            kind,
            width: size.map(|s| s.0),
            height: size.map(|s| s.1),
            ..new_format("a", url, "mp4")
        }
    }

    /// Repeats as the app does, without the waits.
    fn cx() -> ExtractCx {
        let mut config = NetConfig::default();
        config.retry = RetryPolicy {
            base_delay: std::time::Duration::ZERO,
            ..config.retry
        };
        ExtractCx::new(Net::new(&config).expect("net"))
    }

    /// The streams of a video: at `/hls/<name>`, or else at `/dash/<name>`.
    async fn server(answers: &[(&str, u16)]) -> PageServer {
        let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\na.ts\n#EXT-X-ENDLIST\n";
        let pages = answers.iter().flat_map(|(name, status)| {
            ["hls", "dash"].map(|kind| {
                let body = if *status == 200 { playlist } else { "" };
                let kind_of = "application/vnd.apple.mpegurl";
                Page::new(&format!("/{kind}/{name}"), kind_of, body).with_status(*status)
            })
        });
        serve_pages_logged(pages.collect()).await
    }

    /// A post of these videos on the server at `base`, with a picture after the first.
    fn post(base: &str, names: &[&str], streams: &[&str]) -> Extraction {
        let page = Url::parse("https://site.example/post").expect("url");
        let link = |path: String| page.join(&format!("{base}{path}")).expect("url");
        let video = |name: &&str| {
            let formats = streams.iter().map(|kind| Format {
                protocol: Protocol::Hls,
                ..new_format(*kind, link(format!("/{kind}/{name}")), "mp4")
            });
            let info = new_media("site", *name, "Video", page.clone(), formats.collect());
            PlaylistEntry::Media(Box::new(info))
        };
        let mut entries: Vec<_> = names.iter().map(video).collect();
        entries.insert(
            1,
            PlaylistEntry::Url {
                url: link("/picture.jpg".into()),
            },
        );
        Extraction::Playlist(Playlist {
            extractor: "site".into(),
            id: "post".into(),
            title: Some("Post".into()),
            webpage_url: page,
            entries,
            left_out: vec![],
        })
    }

    async fn opened(found: Extraction) -> Playlist {
        match open(&cx(), found).await {
            Ok(Extraction::Playlist(list)) => list,
            other => panic!("expected a list, got {other:?}"),
        }
    }

    /// The id, the place and the reason of each video that was left out.
    fn missing(list: &Playlist) -> Vec<(&str, usize, LeftOutReason)> {
        let left_out = list.left_out.iter();
        left_out
            .map(|item| (item.id.as_str(), item.index, item.reason))
            .collect()
    }

    #[tokio::test]
    async fn a_post_whose_server_is_down() {
        let names = ["1", "2", "3", "4", "5"];
        for streams in [&["hls"][..], &["hls", "dash"]] {
            let server = server(&names.map(|name| (name, 503))).await;
            let list = opened(post(&server.base, &names, streams)).await;
            let asked = |path: &str| server.requests_to(path).len();
            // As patiently as ever for the first video, once for the second,
            // and that is that.
            assert_eq!((asked("/hls/1"), asked("/hls/2")), (4, 1));
            assert_eq!(asked("/dash/1"), streams.len() - 1);
            let all = server.request_log.lock().expect("log").len();
            assert_eq!(all, 4 + streams.len(), "{streams:?}");
            assert!(all <= 8);

            // The picture is all that is left, and the videos are not gone.
            assert_eq!(list.entries.len(), 1);
            let title = "Post (without 5 videos that don't open)";
            assert_eq!(list.title.as_deref(), Some(title));
            let why = LeftOutReason::ServerError;
            assert_eq!(
                missing(&list),
                [
                    ("1", 0, why),
                    ("2", 2, why),
                    ("3", 3, why),
                    ("4", 4, why),
                    ("5", 5, why)
                ]
            );
            for item in &list.left_out {
                assert!(item.message.contains("503"), "{}", item.message);
            }
        }
    }

    #[tokio::test]
    async fn a_server_that_gives_no_answer() {
        // It hangs up on everybody.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let listener = listener.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                counted.fetch_add(1, Ordering::SeqCst);
            }
        });
        let list = opened(post(&base, &["1", "2", "3"], &["hls"])).await;
        let why = LeftOutReason::NoAnswer;
        assert_eq!(
            missing(&list),
            [("1", 0, why), ("2", 2, why), ("3", 3, why)]
        );
        assert_eq!(calls.load(Ordering::SeqCst), 5);
    }

    /// One video fails, and nothing is wrong with the server.
    #[tokio::test]
    async fn videos_that_fail_beside_others() {
        let answers = [
            ("1", 500),
            ("2", 200),
            ("3", 500),
            ("4", 404),
            ("5", 403),
            ("6", 200),
        ];
        let server = server(&answers).await;
        let names = answers.map(|(name, _)| name);
        let list = opened(post(&server.base, &names, &["hls"])).await;
        let ids = list.entries.iter().filter_map(|entry| match entry {
            PlaylistEntry::Media(info) => Some(info.id.as_str()),
            PlaylistEntry::Url { .. } => None,
        });
        assert_eq!(ids.collect::<Vec<_>>(), ["2", "6"]);
        assert_eq!(
            missing(&list),
            [
                ("1", 0, LeftOutReason::ServerError),
                ("3", 3, LeftOutReason::ServerError),
                ("4", 4, LeftOutReason::Gone),
                ("5", 5, LeftOutReason::Refused),
            ]
        );
        // Repeated for the first, and for no other after it.
        let asked = names.map(|name| server.requests_to(&format!("/hls/{name}")).len());
        assert_eq!(asked, [4, 1, 1, 1, 1, 1]);
    }

    /// The files of a post are there when its streams are not, also where the
    /// stream was not asked for.
    #[tokio::test]
    async fn files_do_without_a_server_that_is_down() {
        let names = ["1", "2", "3"];
        let server = server(&names.map(|name| (name, 502))).await;
        let mut found = post(&server.base, &names, &["hls"]);
        let Extraction::Playlist(list) = &mut found else {
            panic!("a list");
        };
        for entry in &mut list.entries {
            if let PlaylistEntry::Media(info) = entry {
                info.formats.push(format(FormatKind::Muxed, None));
            }
        }
        let list = opened(found).await;
        assert_eq!((list.entries.len(), list.left_out.len()), (4, 0));
        assert_eq!(list.title.as_deref(), Some("Post"));
        assert_eq!(server.request_log.lock().expect("log").len(), 5);
    }

    #[test]
    fn what_a_title_says_is_missing() {
        let one = |reason| LeftOut::new("1", 0, reason, "it is so");
        for (protected, closed, want) in [
            (0, 0, None),
            (1, 0, Some("without 1 protected video")),
            (0, 1, Some("without 1 video that doesn't open")),
            (
                3,
                2,
                Some("without 3 protected videos and 2 videos that don't open"),
            ),
        ] {
            let mut left_out = vec![one(LeftOutReason::NoAnswer); closed];
            left_out.extend(vec![one(LeftOutReason::Protected); protected]);
            assert_eq!(in_words(&left_out).as_deref(), want);
        }
    }

    #[test]
    fn which_files_replace_a_quality() {
        use FormatKind::{AudioOnly, Muxed, VideoOnly};
        let quality = format(VideoOnly, Some((720, 1280)));
        for (file, size, has_sound, want) in [
            (Muxed, Some((720, 1280)), true, true),
            (Muxed, Some((720, 1278)), true, true),
            (Muxed, Some((640, 1138)), true, false),
            (Muxed, Some((1080, 1920)), true, false),
            // Another shape: some other cut of the video.
            (Muxed, Some((720, 720)), true, false),
            // It may be any.
            (Muxed, None, true, false),
            (VideoOnly, Some((720, 1280)), true, false),
            (VideoOnly, None, true, false),
            (VideoOnly, Some((720, 1280)), false, true),
            (AudioOnly, None, true, false),
        ] {
            let got = replaces(&format(file, size), &quality, has_sound);
            assert_eq!(got, want, "{file:?} {size:?} {has_sound}");
        }
        // The sound of a stream has no file to replace it, and a quality of
        // unknown size may be any too.
        let sound = format(AudioOnly, None);
        assert!(!replaces(&format(Muxed, None), &sound, true));
        let unknown = format(Muxed, None);
        assert!(!replaces(&format(Muxed, Some((720, 1280))), &unknown, true));
    }

    #[test]
    fn sizes_that_are_rounded_differently() {
        assert!(is_same_size((480, 852), (480, 854)));
        assert!(is_same_size((720, 1042), (720, 1042)));
        assert!(!is_same_size((264, 480), (238, 432)));
        assert!(!is_same_size((720, 1280), (736, 1308)));
        assert!(is_same_size((u32::MAX, 1), (u32::MAX, 1)));
    }
}
