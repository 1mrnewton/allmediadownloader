//! Fetching DASH tracks from a local server: every way a manifest says where
//! the pieces are, resuming, periods, and what is refused.

#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU16, Ordering},
    },
    time::Duration,
};

use allmedia_stream::{
    Cancel, Container, FetchOptions, Fetched, Held, Limits, PieceError, PieceId, Progress,
    ProgressFn, Resolution, StreamError, StreamRequest,
    dash::{self, TrackKind},
};
use support::{Reply, Request, Server, folder, mp4_box, net};

const MANIFEST: &str = "/v/manifest.mpd";

/// Files by path, and everything else a 404.
type Files = HashMap<String, Vec<u8>>;

async fn serve(manifest: &str, files: Files) -> Server {
    let manifest = manifest.to_owned();
    Server::start(move |request| reply(request, &manifest, &files)).await
}

fn reply(request: &Request, manifest: &str, files: &Files) -> Reply {
    if request.path() == MANIFEST {
        return Reply::ok(manifest).header("Content-Type", "application/dash+xml");
    }
    match files.get(request.path()) {
        Some(file) => Reply::file(request, file).header("Content-Type", "video/mp4"),
        None => Reply::status(404),
    }
}

/// Fast enough for a test that lets pieces fail.
fn options() -> FetchOptions {
    FetchOptions {
        piece_retries: 1,
        retry_delay: Duration::from_millis(5),
        ..FetchOptions::default()
    }
}

async fn fetch(server: &Server, track: &str, folder: &Path) -> Result<Fetched, StreamError> {
    let request = StreamRequest::new(server.url(MANIFEST));
    dash::fetch(&net(), &request, track, folder, &options()).await
}

async fn plan(server: &Server) -> Result<dash::DashPlan, StreamError> {
    let request = StreamRequest::new(server.url(MANIFEST));
    dash::plan(&net(), &request, &Limits::default()).await
}

fn on_demand(seconds: u32, periods: &str) -> String {
    format!("<MPD type='static' mediaPresentationDuration='PT{seconds}S'>{periods}</MPD>")
}

/// A manifest of `seconds` with the one track `v`.
fn one(seconds: u32, description: &str) -> String {
    on_demand(
        seconds,
        &format!("<Period>{}</Period>", video("v", description)),
    )
}

fn video(id: &str, description: &str) -> String {
    format!(
        "<AdaptationSet mimeType='video/mp4'><Representation id='{id}' bandwidth='8000' \
         codecs='avc1.64001f' width='640' height='360'>{description}</Representation></AdaptationSet>"
    )
}

/// Made-up fragmented MP4: an initialization section and `count` segments.
fn media(seed: usize, count: usize) -> (Vec<u8>, Vec<Vec<u8>>) {
    let init = [mp4_box(b"ftyp", seed, 24), mp4_box(b"moov", seed, 300)].concat();
    let segment = |index: usize| {
        let seed = seed + index;
        [
            mp4_box(b"moof", seed, 100 + index),
            mp4_box(b"mdat", seed, 900 + 170 * index),
        ]
        .concat()
    };
    (init, (0..count).map(segment).collect())
}

/// An index of segments of four seconds with these sizes.
fn sidx(sizes: &[usize]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend((32 + 12 * sizes.len() as u32).to_be_bytes());
    data.extend(b"sidx");
    data.extend([0; 4]);
    data.extend(1_u32.to_be_bytes());
    data.extend(1000_u32.to_be_bytes());
    data.extend([0; 8]);
    data.extend((sizes.len() as u32).to_be_bytes());
    for size in sizes {
        data.extend((*size as u32).to_be_bytes());
        data.extend(4000_u32.to_be_bytes());
        data.extend([0; 4]);
    }
    data
}

/// The files `init.mp4` and `s-1.m4s`, `s-2.m4s`, ... below `folder`.
fn numbered(folder: &str, init: &[u8], segments: &[Vec<u8>]) -> Files {
    let segments = segments.iter().zip(1..);
    let mut files: Files = segments
        .map(|(segment, number)| (format!("{folder}s-{number}.m4s"), segment.clone()))
        .collect();
    files.insert(format!("{folder}init.mp4"), init.to_vec());
    files
}

/// The files of a fetch put end to end, as a muxer would read them.
fn joined(fetched: &Fetched) -> Vec<u8> {
    let files = fetched.init.iter().chain(&fetched.segments);
    let joined: Vec<u8> = files
        .flat_map(|path| std::fs::read(path).unwrap())
        .collect();
    assert_eq!(fetched.bytes, joined.len() as u64);
    joined
}

fn names(paths: &[PathBuf]) -> Vec<&str> {
    let name = |path: &'_ PathBuf| path.file_name().unwrap().to_str().unwrap().to_owned();
    let names: Vec<String> = paths.iter().map(name).collect();
    names.into_iter().map(|name| &*name.leak()).collect()
}

const BY_NUMBER: &str =
    "<SegmentTemplate initialization='init.mp4' media='s-$Number$.m4s' duration='4'/>";

// The ways a manifest says where the pieces are

#[tokio::test]
async fn a_template_with_numbers() {
    let (init, segments) = media(1, 5);
    let server = serve(&one(18, BY_NUMBER), numbered("/v/", &init, &segments)).await;
    let folder = folder("dash-number");
    let fetched = fetch(&server, "v", &folder).await.unwrap();

    assert_eq!(joined(&fetched), [init, segments.concat()].concat());
    assert_eq!(fetched.init, Some(folder.join("init.mp4")));
    assert_eq!(names(&fetched.segments)[4], "seg-000004.m4s");
    assert_eq!(fetched.container, Container::FragmentedMp4);
    assert_eq!(fetched.duration, Duration::from_secs(18));
    assert_eq!(fetched.discontinuities, [0; 0]);
    // The manifest once and every piece once.
    assert_eq!(server.requests().len(), 7);
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_manifest_in_the_encoding_that_only_it_names() {
    let (init, segments) = media(1, 2);
    let template = "<SegmentTemplate initialization='init.mp4' \
                    media='\u{e9}t\u{e9}-$Number$.m4s' duration='4'/>";
    let written = format!(
        "<?xml version='1.0' encoding='ISO-8859-1'?>\n{}",
        one(8, template)
    );
    // In this encoding a character is the byte of the same number.
    let latin: Vec<u8> = written.chars().map(|c| u8::try_from(c).unwrap()).collect();
    assert!(std::str::from_utf8(&latin).is_err());

    let files: Files = [
        ("/v/init.mp4", &init),
        ("/v/%C3%A9t%C3%A9-1.m4s", &segments[0]),
        ("/v/%C3%A9t%C3%A9-2.m4s", &segments[1]),
    ]
    .map(|(path, file)| (path.to_owned(), file.clone()))
    .into();
    let server = Server::start(move |request| match request.path() {
        MANIFEST => Reply::ok(latin.as_slice()).header("Content-Type", "application/dash+xml"),
        _ => reply(request, "", &files),
    })
    .await;
    let folder = folder("dash-latin");
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(joined(&fetched), [init, segments.concat()].concat());
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_template_with_a_timeline() {
    let (init, segments) = media(2, 4);
    let mut files: Files = [0, 4000, 8000, 10_000]
        .iter()
        .zip(&segments)
        .map(|(time, segment)| (format!("/v/640/{time}.m4s"), segment.clone()))
        .collect();
    files.insert("/v/640/init.mp4".to_owned(), init.clone());
    let timeline = "<BaseURL>640/</BaseURL>\
        <SegmentTemplate initialization='init.mp4' media='$Time$.m4s' timescale='1000'>\
        <SegmentTimeline><S t='0' d='4000' r='1'/><S d='2000'/><S d='3500'/></SegmentTimeline>\
        </SegmentTemplate>";
    let server = serve(&one(14, timeline), files).await;
    let folder = folder("dash-timeline");
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(joined(&fetched), [init, segments.concat()].concat());
    assert_eq!(fetched.duration, Duration::from_millis(13_500));
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_list_of_files_and_a_list_of_parts() {
    let (init, segments) = media(3, 3);
    let files = numbered("/v/", &init, &segments);
    let whole = [init, segments.concat()].concat();
    let list = "<SegmentList duration='4'><Initialization sourceURL='init.mp4'/>\
        <SegmentURL media='s-1.m4s'/><SegmentURL media='s-2.m4s'/><SegmentURL media='s-3.m4s'/>\
        </SegmentList>";
    let server = serve(&one(12, list), files).await;
    let place = folder("dash-list");
    let fetched = fetch(&server, "v", &place).await.unwrap();
    assert_eq!(joined(&fetched), whole);
    std::fs::remove_dir_all(place).unwrap();

    let mut offset = 324;
    let mut entries = String::new();
    for segment in &segments {
        let end = offset + segment.len();
        entries += &format!("<SegmentURL mediaRange='{offset}-{}'/>", end - 1);
        offset = end;
    }
    let list = format!(
        "<BaseURL>all.mp4</BaseURL><SegmentList duration='4'>\
         <Initialization range='0-323'/>{entries}</SegmentList>"
    );
    let files = Files::from([("/v/all.mp4".to_owned(), whole.clone())]);
    let server = serve(&one(12, &list), files).await;
    let place = folder("dash-parts");
    let fetched = fetch(&server, "v", &place).await.unwrap();
    assert_eq!(fetched.segments.len(), 3);
    assert_eq!(joined(&fetched), whole);
    std::fs::remove_dir_all(place).unwrap();
}

/// A file with an index between its initialization section and its media.
struct Indexed {
    init: Vec<u8>,
    index: Vec<u8>,
    segments: Vec<Vec<u8>>,
}

impl Indexed {
    fn new(seed: usize, count: usize) -> Self {
        let (init, segments) = media(seed, count);
        let sizes: Vec<usize> = segments.iter().map(Vec::len).collect();
        Self {
            init,
            index: sidx(&sizes),
            segments,
        }
    }

    fn file(&self) -> Vec<u8> {
        [&self.init[..], &self.index, &self.segments.concat()].concat()
    }

    fn description(&self) -> String {
        let start = self.init.len();
        format!(
            "<BaseURL>all.mp4</BaseURL><SegmentBase indexRange='{start}-{}'>\
             <Initialization range='0-{}'/></SegmentBase>",
            start + self.index.len() - 1,
            start - 1
        )
    }

    async fn serve(&self, file: Vec<u8>) -> Server {
        let files = Files::from([("/v/all.mp4".to_owned(), file)]);
        serve(&one(12, &self.description()), files).await
    }
}

#[tokio::test]
async fn a_file_with_an_index_comes_in_the_pieces_the_index_lists() {
    let media = Indexed::new(4, 3);
    let server = media.serve(media.file()).await;
    let folder = folder("dash-sidx");
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    // Everything but the index, which means nothing outside the file.
    assert_eq!(
        std::fs::read(fetched.init.as_ref().unwrap()).unwrap(),
        media.init
    );
    assert_eq!(fetched.segments.len(), 3);
    assert_eq!(
        joined(&fetched),
        [&media.init[..], &media.segments.concat()].concat()
    );
    assert_eq!(fetched.duration, Duration::from_secs(12));
    // The manifest, the index, the section, three segments: never the file.
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    assert!(
        requests[1..]
            .iter()
            .all(|request| request.range().is_some())
    );
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn an_index_of_no_use_leads_to_the_whole_file() {
    let media = Indexed::new(5, 3);
    let good = media.file();
    let at = media.init.len();
    let change = |place: usize, byte: u8| {
        let mut file = good.clone();
        file[at + place] = byte;
        file
    };
    for (name, file) in [
        ("not a sidx", change(4, b'x')),
        ("cut short", change(2, 1)),
        ("no timescale", {
            let mut file = good.clone();
            file[at + 16..at + 20].fill(0);
            file
        }),
        ("lists an index", change(32, 0x80)),
        // Read without a mistake, and yet about another file.
        (
            "ends too early",
            change(35, media.index[35].wrapping_sub(1)),
        ),
        ("ends too late", [&good[..], b"more"].concat()),
    ] {
        let server = media.serve(file.clone()).await;
        let folder = folder("dash-damaged");
        let fetched = fetch(&server, "v", &folder).await.unwrap();
        assert_eq!(fetched.init, None, "{name}");
        assert_eq!(names(&fetched.segments), ["seg-000000.mp4"], "{name}");
        assert_eq!(joined(&fetched), file, "{name}");
        assert_eq!(fetched.container, Container::FragmentedMp4);
        assert_eq!(fetched.duration, Duration::from_secs(12));
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn a_server_without_ranges_still_gives_the_whole_file() {
    let media = Indexed::new(6, 3);
    let (manifest, file) = (one(12, &media.description()), media.file());
    let server = Server::start({
        let file = file.clone();
        move |request| match request.path() {
            MANIFEST => Reply::ok(manifest.as_str()),
            _ => Reply::ok(file.clone()),
        }
    })
    .await;
    let folder = folder("dash-no-ranges");
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(joined(&fetched), file);
    std::fs::remove_dir_all(folder).unwrap();
}

/// A server that answers every range with `status` while that is not 0.
async fn moody(manifest: String, file: Vec<u8>, status: &Arc<AtomicU16>) -> Server {
    let status = Arc::clone(status);
    Server::start(move |request| {
        let status = status.load(Ordering::SeqCst);
        match request.path() {
            MANIFEST => Reply::ok(manifest.as_str()),
            _ if status != 0 && request.range().is_some() => Reply::status(status),
            _ => Reply::file(request, &file),
        }
    })
    .await
}

#[tokio::test]
async fn an_index_that_does_not_come_leads_to_the_whole_file() {
    let media = Indexed::new(7, 3);
    // How often the index is asked for: 501 is not worth another try.
    for (refusal, tries) in [(500, 2), (503, 2), (429, 2), (501, 1), (404, 1)] {
        let status = Arc::new(AtomicU16::new(refusal));
        let manifest = one(12, &media.description());
        let server = moody(manifest, media.file(), &status).await;
        let folder = folder("dash-index-status");
        // The second time that file is all there is, and is there already.
        for asked in [1 + tries + 1, 1 + tries] {
            server.forget();
            let fetched = fetch(&server, "v", &folder).await.unwrap();
            assert_eq!(joined(&fetched), media.file(), "{refusal}");
            assert_eq!(fetched.init, None);
            assert_eq!(server.requests().len(), asked, "{refusal}");
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}

/// Giving up on the index for a moment's trouble would throw away the
/// pieces an earlier fetch left.
#[tokio::test]
async fn an_index_that_does_not_come_is_an_error_where_pieces_would_be_lost() {
    let media = Indexed::new(7, 3);
    let status = Arc::new(AtomicU16::new(0));
    let server = moody(one(12, &media.description()), media.file(), &status).await;
    let request = StreamRequest::new(server.url(MANIFEST));
    let folder = folder("dash-index-500");
    let stopped = dash::fetch(&net(), &request, "v", &folder, &stop_after(2)).await;
    assert!(matches!(stopped, Err(StreamError::Cancelled)));

    server.forget();
    status.store(500, Ordering::SeqCst);
    let error = fetch(&server, "v", &folder).await.unwrap_err();
    assert!(matches!(error, StreamError::Index { tries: 2, .. }));
    assert_eq!(
        error.to_string(),
        "the segment index could not be downloaded after 2 tries: the server answered 500"
    );
    assert_eq!(server.requests().len(), 3);

    status.store(403, Ordering::SeqCst);
    let error = fetch(&server, "v", &folder).await.unwrap_err();
    assert!(matches!(
        error,
        StreamError::Expired {
            piece: Some(PieceId::Segment(0)),
            status: 403,
            ..
        }
    ));

    // The server is well again, and what was there is not asked for.
    server.forget();
    status.store(0, Ordering::SeqCst);
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(
        joined(&fetched),
        [&media.init[..], &media.segments.concat()].concat()
    );
    assert_eq!(server.requests().len(), 4);
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_single_file() {
    let (init, segments) = media(8, 3);
    let file = [init, segments.concat()].concat();
    let files = Files::from([("/v/all.mp4".to_owned(), file.clone())]);
    let server = serve(&one(12, "<BaseURL>all.mp4</BaseURL>"), files).await;
    let folder = folder("dash-single");
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(fetched.init, None);
    assert_eq!(joined(&fetched), file);
    assert_eq!(fetched.duration, Duration::from_secs(12));
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_web_page_is_no_media_file() {
    for description in [
        "<BaseURL>files/</BaseURL>",
        "<BaseURL>files/</BaseURL><SegmentBase indexRange='100-199'/>",
        "<BaseURL>files/</BaseURL><SegmentList><SegmentURL/></SegmentList>",
    ] {
        let manifest = one(12, description);
        let server = Server::start(move |request| match request.path() {
            MANIFEST => Reply::ok(manifest.as_str()),
            _ => Reply::ok("<html>Index of /v/files</html>")
                .header("Content-Type", "text/html; charset=utf-8"),
        })
        .await;
        let folder = folder("dash-page");
        let error = fetch(&server, "v", &folder).await.unwrap_err();
        assert!(
            matches!(
                error,
                StreamError::Piece {
                    piece: PieceId::Segment(0),
                    tries: 1,
                    cause: PieceError::WebPage
                }
            ),
            "{description}: {error:?}"
        );
        assert!(!folder.join("seg-000000.bin").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }
}

// Resuming

/// Cancels a fetch as soon as `pieces` are complete.
fn stop_after(pieces: usize) -> FetchOptions {
    let cancel = Cancel::new();
    FetchOptions {
        parallel: 1,
        cancel: cancel.clone(),
        progress: Some(ProgressFn::new(move |progress: Progress| {
            if progress.pieces_done >= pieces {
                cancel.cancel();
            }
        })),
        ..options()
    }
}

#[tokio::test]
async fn a_fetch_that_was_stopped_carries_on_also_with_new_links() {
    let (init, segments) = media(9, 8);
    let files = numbered("/v/", &init, &segments);
    // Every visit gets links of its own, in the path and in the query.
    let server = Server::start(move |request| {
        let sign = request.nth;
        if request.path() == MANIFEST {
            return Reply::ok(one(
                32,
                &format!(
                    "<BaseURL>/token-{sign}/</BaseURL><SegmentTemplate duration='4' \
                     initialization='init.mp4?sig={sign}' media='s-$Number$.m4s?sig={sign}'/>"
                ),
            ));
        }
        let name = request.path().rsplit('/').next().unwrap();
        match files.get(&format!("/v/{name}")) {
            Some(file) => Reply::file(request, file),
            None => Reply::status(404),
        }
    })
    .await;
    let whole = [init, segments.concat()].concat();
    let request = StreamRequest::new(server.url(MANIFEST));
    for (name, request, again) in [
        // One more can be complete before the fetch hears that it is to stop.
        (
            "dash-resume-signed",
            request.clone().identity("job 7"),
            3..=4,
        ),
        // Without a word on what the stream is, other links are other pieces.
        ("dash-resume-plain", request, 9..=9),
    ] {
        let folder = folder(name);
        let stopped = dash::fetch(&net(), &request, "v", &folder, &stop_after(5)).await;
        assert!(matches!(stopped, Err(StreamError::Cancelled)));
        server.forget();

        let fetched = dash::fetch(&net(), &request, "v", &folder, &options()).await;
        assert_eq!(joined(&fetched.unwrap()), whole);
        let asked = server.targets();
        // The manifest, and the pieces.
        assert!(again.contains(&(asked.len() - 1)), "{asked:?}");
        if again.end() == &4 {
            assert!(!asked.iter().any(|target| target.contains("init.mp4")
                || target.contains("s-1.m4s")
                || target.contains("s-4.m4s")));
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn a_stopped_fetch_with_the_same_links_carries_on_without_an_identity() {
    let media = Indexed::new(10, 6);
    let server = media.serve(media.file()).await;
    let request = StreamRequest::new(server.url(MANIFEST));
    let folder = folder("dash-resume-sidx");
    let stopped = dash::fetch(&net(), &request, "v", &folder, &stop_after(4)).await;
    assert!(matches!(stopped, Err(StreamError::Cancelled)));
    server.forget();
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(
        joined(&fetched),
        [&media.init[..], &media.segments.concat()].concat()
    );
    // The manifest, the index, and the three segments that were missing. One
    // more can be complete before the fetch hears that it is to stop.
    let asked = server.requests().len();
    assert!((4..=5).contains(&asked), "{asked} requests");
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn another_film_with_the_same_names_is_told_by_its_bytes() {
    let (init, segments) = media(9, 5);
    let (_, mut others) = media(60, 5);
    // It begins like the first one.
    others[..2].clone_from_slice(&segments[..2]);
    let mut files = numbered("/v/", &init, &segments);
    files.extend(numbered("/moved/", &init, &segments));
    files.extend(numbered("/other/", &init, &others));
    let server = Server::start(move |request| {
        let manifest = one(20, BY_NUMBER);
        match files.get(request.path()) {
            Some(file) => Reply::file(request, file),
            None => Reply::ok(manifest).header("Content-Type", "application/dash+xml"),
        }
    })
    .await;
    let folder = folder("dash-holds");
    let request = |place: &str| {
        let link = server.url(&format!("/{place}/manifest.mpd"));
        StreamRequest::new(link).identity("job 7")
    };
    let options = options();
    let fetched = dash::fetch(&net(), &request("v"), "v", &folder, &options).await;
    let segments_there = fetched.unwrap().segments;
    assert_eq!(segments_there.len(), 5);
    for (place, held) in [
        ("moved", Held::Same { pieces: 6 }),
        ("other", Held::Another),
    ] {
        let (net, request) = (net(), request(place));
        let read = dash::DashManifest::read(&net, &request, &options.limits).await;
        let found = dash::holds(&net, &request, &read.unwrap(), "v", &folder, &options).await;
        assert_eq!(found.unwrap(), held, "{place}");
    }

    // What both films begin with is not a film.
    for segment in &segments_there {
        std::fs::remove_file(segment).unwrap();
    }
    let (net, other) = (net(), request("other"));
    let read = dash::DashManifest::read(&net, &other, &options.limits).await;
    let found = dash::holds(&net, &other, &read.unwrap(), "v", &folder, &options).await;
    assert_eq!(found.unwrap(), Held::Nothing);
    std::fs::remove_dir_all(folder).unwrap();
}

/// Two tracks of one stream may name their files alike, and the caller's
/// text is about the stream.
#[tokio::test]
async fn one_identity_serves_all_tracks() {
    let (init, segments) = media(11, 2);
    let (other_init, other) = media(50, 2);
    let mut files = numbered("/v/a/", &init, &segments);
    files.extend(numbered("/v/b/", &other_init, &other));
    let track = |id: &str| video(id, &format!("<BaseURL>{id}/</BaseURL>{BY_NUMBER}"));
    let manifest = on_demand(8, &format!("<Period>{}{}</Period>", track("a"), track("b")));
    let server = serve(&manifest, files).await;
    let request = StreamRequest::new(server.url(MANIFEST)).identity("job 8");
    let folder = folder("dash-two-tracks");
    for (id, bytes) in [
        ("a", [init, segments.concat()].concat()),
        ("b", [other_init, other.concat()].concat()),
    ] {
        let fetched = dash::fetch(&net(), &request, id, &folder, &options()).await;
        assert_eq!(joined(&fetched.unwrap()), bytes, "{id}");
    }
    std::fs::remove_dir_all(folder).unwrap();
}

// Periods

/// A period of eight seconds: two segments of the track `v` below `folder`,
/// and whatever else is in it.
fn period(folder: &str, more: &str) -> String {
    let track = video("v", &format!("<BaseURL>{folder}/</BaseURL>{BY_NUMBER}"));
    format!("<Period duration='PT8S'>{track}{more}</Period>")
}

#[tokio::test]
async fn periods_are_joined_in_order() {
    let (init, segments) = media(12, 6);
    let mut files = Files::new();
    for (folder, segments) in ["/v/a/", "/v/b/", "/v/c/"].iter().zip(segments.chunks(2)) {
        // The same section under three addresses.
        files.extend(numbered(folder, &init, segments));
    }
    let only_here = video("w", BY_NUMBER);
    let periods = [period("a", ""), period("b", &only_here), period("c", "")].concat();
    let server = serve(&on_demand(24, &periods), files).await;

    let plan = plan(&server).await.unwrap();
    let ids: Vec<&str> = plan.tracks.iter().map(|track| &*track.id).collect();
    assert_eq!(ids, ["v"]);
    assert_eq!(plan.tracks[0].estimated_bytes, Some(24_000));

    let folder = folder("dash-periods");
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(joined(&fetched), [init, segments.concat()].concat());
    assert_eq!(fetched.discontinuities, [2, 4]);
    assert_eq!(fetched.duration, Duration::from_secs(24));
    assert_eq!(names(&fetched.segments)[5], "seg-000005.m4s");

    // All of it is there already, the sections to compare as well.
    server.forget();
    fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(server.requests().len(), 1);

    server.forget();
    let error = fetch(&server, "w", &folder).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "track \"w\" cannot be downloaded: it is missing from a part of the stream"
    );
    assert_eq!(server.requests().len(), 1);
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_section_all_periods_share_is_fetched_once() {
    let (init, segments) = media(20, 4);
    let period = |first: usize| {
        let numbers = BY_NUMBER.replace("duration", &format!("startNumber='{first}' duration"));
        format!("<Period duration='PT8S'>{}</Period>", video("v", &numbers))
    };
    let manifest = on_demand(16, &[period(1), period(3)].concat());
    let server = serve(&manifest, numbered("/v/", &init, &segments)).await;
    let folder = folder("dash-shared-init");
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(joined(&fetched), [init, segments.concat()].concat());
    assert_eq!(fetched.discontinuities, [2]);
    assert_eq!(server.hits("/v/init.mp4"), 1);
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn one_reading_of_a_manifest_serves_the_fetches_of_all_its_tracks() {
    let (init, segments) = media(41, 4);
    let mut files = numbered("/v/", &init, &segments);
    files.extend(numbered("/v/w/", &init, &segments));
    let second = video("w", &format!("<BaseURL>w/</BaseURL>{BY_NUMBER}"));
    let manifest = on_demand(
        16,
        &format!("<Period>{}{second}</Period>", video("v", BY_NUMBER)),
    );
    let server = serve(&manifest, files).await;
    let request = StreamRequest::new(server.url(MANIFEST)).identity("a job");
    let read = dash::DashManifest::read(&net(), &request, &Limits::default())
        .await
        .unwrap();
    assert_eq!(read.plan().await.unwrap(), plan(&server).await.unwrap());
    assert!(read.check("v").is_ok());
    let missing = read.check("x").unwrap_err();
    assert!(matches!(missing, StreamError::Track { .. }), "{missing}");
    let shown = format!("{read:?}");
    assert!(!shown.contains("127.0.0.1"), "no links: {shown}");

    server.forget();
    let places = [folder("dash-shared-v"), folder("dash-shared-w")];
    for (track, place) in ["v", "w"].iter().zip(&places) {
        let fetched = dash::fetch_from(&net(), &request, &read, track, place, &options())
            .await
            .unwrap();
        assert_eq!(joined(&fetched), [&init[..], &segments.concat()].concat());
    }
    assert_eq!(server.hits(MANIFEST), 0);

    // What one way to fetch left, the other goes on from.
    server.forget();
    dash::fetch(&net(), &request, "v", &places[0], &options())
        .await
        .unwrap();
    assert_eq!(server.requests().len(), 1);
    for place in places {
        std::fs::remove_dir_all(place).unwrap();
    }
}

#[tokio::test]
async fn every_period_says_when_its_segments_play() {
    let (init, segments) = media(42, 5);
    let server = serve(
        &on_demand(24, &{
            let of = |first: usize, offset: u32, attributes: &str| {
                let numbers = BY_NUMBER.replace(
                    "duration='4'",
                    &format!(
                        "startNumber='{first}' timescale='10' duration='40' \
                         presentationTimeOffset='{offset}'"
                    ),
                );
                format!("<Period {attributes}>{}</Period>", video("v", &numbers))
            };
            [
                of(1, 1005, "duration='PT8S'"),
                of(3, 0, "duration='PT8S'"),
                of(5, 55, "start='PT20S' duration='PT4S'"),
            ]
            .concat()
        }),
        numbered("/v/", &init, &segments),
    )
    .await;
    let folder = folder("dash-shifts");
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    let periods: Vec<_> = fetched
        .periods
        .iter()
        .map(|period| (period.first, period.start, period.shift, period.end))
        .collect();
    assert_eq!(
        periods,
        [
            (0, Some(0.0), Some(-100.5), Some(8.0)),
            (2, Some(8.0), Some(8.0), Some(16.0)),
            (4, Some(20.0), Some(14.5), Some(24.0))
        ]
    );
    std::fs::remove_dir_all(folder).unwrap();
}

/// Ten seconds in two periods, and a list that goes on for one second more.
#[tokio::test]
async fn what_is_listed_past_the_end_takes_no_time() {
    let template = |start: u32, count: u32| {
        format!(
            "<SegmentTemplate initialization='init.mp4' media='s-$Number$.m4s' \
             startNumber='{}' presentationTimeOffset='{start}'><SegmentTimeline>\
             <S t='{start}' d='1' r='{}'/></SegmentTimeline></SegmentTemplate>",
            start + 1,
            count - 1
        )
    };
    let period = |start, count, seconds| {
        let period = video("v", &template(start, count));
        format!("<Period duration='PT{seconds}S'>{period}</Period>")
    };
    let files = || {
        let (init, segments) = media(60, 11);
        numbered("/v/", &init, &segments)
    };
    for (name, periods) in [
        ("one", period(0, 11, 10)),
        ("two", [period(0, 4, 4), period(4, 7, 6)].concat()),
    ] {
        let server = serve(&on_demand(10, &periods), files()).await;
        let folder = folder(&format!("dash-past-{name}"));
        let fetched = fetch(&server, "v", &folder).await.unwrap();
        assert_eq!(fetched.duration, Duration::from_secs(10), "{name}");
        assert_eq!(fetched.periods.last().unwrap().end, Some(10.0), "{name}");
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn periods_that_start_differently_are_refused() {
    let (init, segments) = media(13, 4);
    // The same length, and another byte at the end.
    let mut other = init.clone();
    *other.last_mut().unwrap() ^= 1;
    for other in [other, [&init[..], b"more"].concat()] {
        let mut files = numbered("/v/a/", &init, &segments[..2]);
        files.extend(numbered("/v/b/", &other, &segments[2..]));
        let manifest = on_demand(16, &[period("a", ""), period("b", "")].concat());
        let server = serve(&manifest, files).await;
        let folder = folder("dash-inits");
        // Told again when both sections are on disk from the start.
        for _ in 0..2 {
            let error = fetch(&server, "v", &folder).await.unwrap_err();
            assert_eq!(
                error.to_string(),
                "not supported yet: a stream whose initialization section changes part way through"
            );
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn periods_that_cannot_be_joined_are_refused_before_a_piece() {
    let wrap = |track: &str| format!("<Period duration='PT8S'>{}</Period>", video("v", track));
    for (second, reason) in [
        ("<BaseURL>b.mp4</BaseURL>", "several complete files"),
        (BY_NUMBER, "initialization section changes"),
    ] {
        let periods = [wrap("<BaseURL>a.mp4</BaseURL>"), wrap(second)].concat();
        let server = serve(&on_demand(16, &periods), Files::new()).await;
        let folder = folder("dash-files");
        let error = fetch(&server, "v", &folder).await.unwrap_err();
        assert!(matches!(error, StreamError::Unsupported(_)));
        assert!(error.to_string().contains(reason), "{error}");
        assert_eq!(server.requests().len(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }
}

/// Periods of the track `v` as (milliseconds, where they begin in the media,
/// description).
fn cut_into(periods: &[(u32, u32, &str)]) -> String {
    let period = |(length, start, description): &(u32, u32, &str)| {
        let offset = format!(" timescale='1000' presentationTimeOffset='{start}' ");
        let description = description
            .replace("<SegmentBase ", &format!("<SegmentBase{offset}"))
            .replace("<SegmentList ", &format!("<SegmentList{offset}"))
            .replace("<SegmentTemplate ", &format!("<SegmentTemplate{offset}"));
        let seconds = f64::from(*length) / 1000.0;
        let track = video("v", &description);
        format!("<Period duration='PT{seconds}S'>{track}</Period>")
    };
    let all: String = periods.iter().map(period).collect();
    format!("<MPD type='static'>{all}</MPD>")
}

/// Two files with an index, `all.mp4` of sixteen seconds and `ad.mp4` of
/// eight, that start alike.
fn film_and_advert() -> (Indexed, Indexed, Files) {
    let film = Indexed::new(30, 4);
    let mut advert = Indexed::new(40, 2);
    advert.init = film.init.clone();
    let files = Files::from([
        ("/v/all.mp4".to_owned(), film.file()),
        ("/v/ad.mp4".to_owned(), advert.file()),
    ]);
    (film, advert, files)
}

#[tokio::test]
async fn a_file_cut_into_periods_by_time_is_fetched_once() {
    let (film, advert, files) = film_and_advert();
    let all = film.description();
    let ad = advert.description().replace("all.mp4", "ad.mp4");
    let [a, b, c, d] = &film.segments[..] else {
        panic!("four segments");
    };
    let shown = advert.segments.concat();
    for (periods, segments, seams, seconds) in [
        (
            vec![(8000, 0, &*all), (8000, 8000, &all)],
            film.segments.concat(),
            vec![2],
            16.0,
        ),
        // Lengths that were rounded.
        (
            vec![(8040, 0, &all), (7960, 7990, &all)],
            film.segments.concat(),
            vec![2],
            16.0,
        ),
        // The second segment plays in both, and goes to the first.
        (
            vec![(6000, 0, &all), (10_000, 6000, &all)],
            film.segments.concat(),
            vec![2],
            16.0,
        ),
        // Something else in between, and a part nobody plays.
        (
            vec![(4000, 0, &all), (8000, 0, &ad), (8000, 8000, &all)],
            [&a[..], &shown, c, d].concat(),
            vec![1, 3],
            20.0,
        ),
        // Shown twice, all of it.
        (
            vec![(8000, 0, &ad), (16_000, 0, &all), (8000, 0, &ad)],
            [&shown[..], &film.segments.concat(), &shown].concat(),
            vec![2, 6],
            32.0,
        ),
        // The index is a little longer than the period, both times.
        (
            vec![(7800, 0, &ad), (7800, 0, &ad)],
            [&shown[..], &shown].concat(),
            vec![2],
            15.6,
        ),
        // Shown twice up to the middle of a segment, and then on from there.
        (
            vec![(6000, 0, &all), (6000, 0, &all), (10_000, 6000, &all)],
            [&a[..], b, &film.segments.concat()].concat(),
            vec![2, 4],
            22.0,
        ),
    ] {
        let server = serve(&cut_into(&periods), files.clone()).await;
        let request = StreamRequest::new(server.url(MANIFEST));
        // What is not played takes nothing of the limit. One segment more is
        // looked at when it plays in two periods.
        let options = FetchOptions {
            limits: Limits {
                max_segments: if periods.len() == 2 { 5 } else { 8 },
                ..Limits::default()
            },
            ..options()
        };
        let folder = folder("dash-cut");
        let fetched = dash::fetch(&net(), &request, "v", &folder, &options).await;
        let fetched = fetched.unwrap();
        let want = [&film.init[..], &segments].concat();
        assert!(joined(&fetched) == want, "{periods:?}");
        assert_eq!(fetched.discontinuities, seams, "{periods:?}");
        let off = fetched.duration.as_secs_f64() - seconds;
        assert!(off.abs() < 0.1, "{periods:?}: {:?}", fetched.duration);
        std::fs::remove_dir_all(folder).unwrap();
    }
}

/// All segments have one duration, so the last one of the advert ends after
/// its period by the manifest, every time it is shown.
#[tokio::test]
async fn an_advert_shown_twice_may_end_within_a_segment() {
    let (init, segments) = media(50, 5);
    let (shown, film) = segments.split_at(3);
    let mut files = numbered("/v/ad/", &init, shown);
    files.extend(numbered("/v/film/", &init, film));
    let period = |seconds: u32, folder: &str| {
        let track = video("v", &format!("<BaseURL>{folder}/</BaseURL>{BY_NUMBER}"));
        format!("<Period duration='PT{seconds}S'>{track}</Period>")
    };
    let (shown, film) = (shown.concat(), film.concat());
    for (periods, segments, seams, seconds) in [
        (
            [period(10, "ad"), period(8, "film"), period(10, "ad")].concat(),
            [&shown[..], &film, &shown].concat(),
            vec![3, 5],
            28,
        ),
        (
            [period(10, "ad"), period(10, "ad")].concat(),
            [&shown[..], &shown].concat(),
            vec![3],
            20,
        ),
    ] {
        let server = serve(&on_demand(seconds, &periods), files.clone()).await;
        let folder = folder("dash-advert-twice");
        let fetched = fetch(&server, "v", &folder).await.unwrap();
        assert!(joined(&fetched) == [&init[..], &segments].concat());
        assert_eq!(fetched.discontinuities, seams);
        assert_eq!(fetched.duration, Duration::from_secs(seconds.into()));
        std::fs::remove_dir_all(folder).unwrap();
    }

    // Shown again, but not as far: that is another part of the segment.
    let periods = [period(10, "ad"), period(9, "ad")].concat();
    let server = serve(&on_demand(19, &periods), files).await;
    let folder = folder("dash-advert-shorter");
    let error = fetch(&server, "v", &folder).await.unwrap_err();
    assert!(matches!(error, StreamError::Unsupported(_)), "{error}");
    assert_eq!(server.requests().len(), 1);
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_file_that_is_not_cut_between_its_segments_is_refused() {
    let (film, advert, files) = film_and_advert();
    let all = film.description();
    let ad = advert.description().replace("all.mp4", "ad.mp4");
    for periods in [
        // The advert comes in the middle of a segment.
        vec![(6000, 0, &*all), (8000, 0, &ad), (10_000, 6000, &all)],
        // Six seconds play twice, and not all of a segment.
        vec![(8000, 0, &all), (14_000, 2000, &all)],
        // The second begins where the file has ended.
        vec![(8000, 0, &all), (8000, 60_000, &all)],
    ] {
        let server = serve(&cut_into(&periods), files.clone()).await;
        let folder = folder("dash-badly-cut");
        let error = fetch(&server, "v", &folder).await.unwrap_err();
        assert!(matches!(error, StreamError::Unsupported(_)), "{error}");
        // The manifest, and the index for each period.
        assert_eq!(server.requests().len(), 1 + periods.len());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn periods_that_list_the_same_parts_or_links_fetch_them_once() {
    let (init, segments) = media(33, 4);
    let whole = [&init[..], &segments.concat()].concat();
    let mut files = numbered("/v/", &init, &segments);
    files.insert("/v/all.mp4".to_owned(), whole.clone());

    let mut offset = init.len();
    let mut parts = String::new();
    for segment in &segments {
        let end = offset + segment.len();
        parts += &format!("<SegmentURL mediaRange='{offset}-{}'/>", end - 1);
        offset = end;
    }
    let timeline = "<SegmentTimeline><S t='0' d='4000' r='3'/></SegmentTimeline>";
    let parts = format!(
        "<BaseURL>all.mp4</BaseURL><SegmentList >\
         <Initialization range='0-{}'/>{timeline}{parts}</SegmentList>",
        init.len() - 1
    );
    let links = format!(
        "<SegmentTemplate initialization='init.mp4' media='s-$Number$.m4s'>{timeline}\
         </SegmentTemplate>"
    );
    for description in [&*parts, &links] {
        // Between two segments, and in the middle of one.
        for (first, second) in [(8000, 8000), (6000, 10_000)] {
            let periods = [(first, 0, description), (second, first, description)];
            let server = serve(&cut_into(&periods), files.clone()).await;
            let folder = folder("dash-cut-list");
            let fetched = fetch(&server, "v", &folder).await.unwrap();
            assert!(joined(&fetched) == whole, "{description}");
            assert_eq!(fetched.discontinuities, [2]);
            assert_eq!(fetched.duration, Duration::from_secs(16));
            assert_eq!(server.requests().len(), 6);
            std::fs::remove_dir_all(folder).unwrap();
        }
    }

    // All segments have one length and count from the start of the period,
    // so by the manifest each period plays the first two. By their place in
    // the media they are not the same.
    let parts = parts
        .replace(timeline, "")
        .replace("<SegmentList ", "<SegmentList duration='4000' ");
    let periods = [(8000, 0, &*parts), (8000, 8000, &parts)];
    let server = serve(&cut_into(&periods), files).await;
    let folder = folder("dash-cut-unclear");
    let error = fetch(&server, "v", &folder).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "not supported yet: a stream with two periods that use the same part of a file"
    );
    assert_eq!(server.requests().len(), 1);
    std::fs::remove_dir_all(folder).unwrap();
}

/// Whole, the file cannot be joined to itself, and that is not what is wrong.
#[tokio::test]
async fn an_index_that_does_not_come_for_a_file_of_several_periods() {
    let film = Indexed::new(30, 4);
    let all = film.description();
    let status = Arc::new(AtomicU16::new(503));
    let manifest = cut_into(&[(8000, 0, &all), (8000, 8000, &all)]);
    let server = moody(manifest, film.file(), &status).await;
    let folder = folder("dash-cut-503");
    let error = fetch(&server, "v", &folder).await.unwrap_err();
    assert!(matches!(error, StreamError::Index { tries: 2, .. }));
    std::fs::remove_dir_all(folder).unwrap();
}

// What is refused

const WIDEVINE: &str =
    "<ContentProtection schemeIdUri='urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed'/>";

#[tokio::test]
async fn a_track_under_drm_is_never_asked_for() {
    let (init, segments) = media(14, 2);
    let inside = format!("{WIDEVINE}{BY_NUMBER}");
    let on_the_set =
        one(8, BY_NUMBER).replace("<Representation", &format!("{WIDEVINE}<Representation"));
    let live = one(8, &inside).replace("static", "dynamic");
    // The rest of it cannot be read.
    let broken = one(
        8,
        &format!("{WIDEVINE}<SegmentTemplate media='$Nothing$'/>"),
    );
    for manifest in [one(8, &inside), on_the_set, live, broken] {
        let server = serve(&manifest, numbered("/v/", &init, &segments)).await;
        let folder = folder("dash-drm");
        for result in [
            fetch(&server, "v", &folder).await.map(|_| ()),
            plan(&server).await.map(|_| ()),
        ] {
            match result {
                Err(StreamError::Drm { system }) => assert_eq!(system, "Widevine"),
                other => panic!("expected a DRM error, got {other:?}"),
            }
        }
        assert_eq!(server.targets(), [MANIFEST, MANIFEST]);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn a_clear_track_beside_a_protected_one_can_be_fetched() {
    let (init, segments) = media(15, 2);
    let locked = video("hd", &format!("{WIDEVINE}{BY_NUMBER}"));
    let two_sets = format!("{locked}{}", video("v", BY_NUMBER));
    let one_set = two_sets.replace("</AdaptationSet><AdaptationSet mimeType='video/mp4'>", "");
    assert_eq!(one_set.matches("<AdaptationSet").count(), 1);
    for sets in [two_sets, one_set] {
        let manifest = on_demand(8, &format!("<Period>{sets}</Period>"));
        let server = serve(&manifest, numbered("/v/", &init, &segments)).await;
        let plan = plan(&server).await.unwrap();
        let ids: Vec<&str> = plan.tracks.iter().map(|track| &*track.id).collect();
        assert_eq!(ids, ["v"]);
        assert_eq!(plan.protected.as_deref(), Some("Widevine"));

        let folder = folder("dash-half-drm");
        let locked = fetch(&server, "hd", &folder).await;
        assert!(matches!(locked, Err(StreamError::Drm { .. })));
        // The manifest for the plan and for the fetch, and nothing else.
        assert_eq!(server.targets(), [MANIFEST, MANIFEST]);
        assert!(fetch(&server, "v", &folder).await.is_ok());
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn a_live_manifest_is_refused() {
    let live = one(8, BY_NUMBER).replace("static", "dynamic");
    let endless = one(8, BY_NUMBER).replace("mediaPresentationDuration='PT8S'", "");
    for manifest in [live, endless] {
        let server = serve(&manifest, Files::new()).await;
        assert!(plan(&server).await.unwrap().live);
        let folder = folder("dash-live");
        let error = fetch(&server, "v", &folder).await.unwrap_err();
        assert!(matches!(error, StreamError::Live), "{error}");
        assert_eq!(server.targets(), [MANIFEST, MANIFEST]);
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn only_the_last_numbered_segment_may_be_missing() {
    let (init, segments) = media(16, 4);
    let all = numbered("/v/", &init, &segments);
    // Five are announced, for a length that was rounded up.
    let server = serve(&one(17, BY_NUMBER), all.clone()).await;
    let place = folder("dash-last");
    let last = Arc::new(Mutex::new(None));
    let options = FetchOptions {
        progress: Some(ProgressFn::new({
            let last = Arc::clone(&last);
            move |progress| *last.lock().unwrap() = Some(progress)
        })),
        ..options()
    };
    let request = StreamRequest::new(server.url(MANIFEST));
    let fetched = dash::fetch(&net(), &request, "v", &place, &options).await;
    let fetched = fetched.unwrap();
    assert_eq!(joined(&fetched), [init.clone(), segments.concat()].concat());
    assert_eq!(fetched.duration, Duration::from_secs(16));
    let last = last.lock().unwrap().unwrap();
    assert_eq!((last.pieces_done, last.pieces_total), (5, 5));
    std::fs::remove_dir_all(place).unwrap();

    let missing = |number: usize| {
        let mut files = all.clone();
        files.remove(&format!("/v/s-{number}.m4s"));
        files
    };
    let exact = BY_NUMBER.replace("duration", "endNumber='5' duration");
    let list = "<SegmentList duration='4'><Initialization sourceURL='init.mp4'/>\
        <SegmentURL media='s-1.m4s'/><SegmentURL media='s-5.m4s'/></SegmentList>";
    for (description, files, segment) in [
        // In the middle, and next to the end.
        (BY_NUMBER, missing(2), 1),
        (BY_NUMBER, missing(4), 3),
        // Here the manifest says itself how many there are.
        (&exact, all.clone(), 4),
        (list, all.clone(), 1),
    ] {
        let server = serve(&one(17, description), files).await;
        let folder = folder("dash-middle");
        let error = fetch(&server, "v", &folder).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "segment {segment} could not be downloaded after 2 tries: the server answered 404"
            )
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    // Another failure of the last one is no end.
    let manifest = one(17, BY_NUMBER);
    let server = Server::start(move |request| match request.path() {
        "/v/s-5.m4s" => Reply::status(500),
        _ => reply(request, &manifest, &all),
    })
    .await;
    let folder = folder("dash-last-500");
    let error = fetch(&server, "v", &folder).await.unwrap_err();
    assert_eq!(error.piece(), Some(PieceId::Segment(4)));
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_segment_with_a_bad_link_is_named_before_anything_is_asked_for() {
    let list = |link: &str| {
        // Only together with the folder is the long link too long.
        let folder = "d".repeat(if link.len() > 1000 { 5000 } else { 1 });
        format!(
            "<BaseURL>{folder}/</BaseURL>\
             <SegmentList duration='4'><Initialization sourceURL='init.mp4'/>\
             <SegmentURL media='s-1.m4s'/><SegmentURL media='{link}'/></SegmentList>"
        )
    };
    for (link, message) in [
        (
            "https://[::1/x",
            "the link of segment 1 cannot be used: line 1: the link cannot be resolved",
        ),
        (
            "../manifest.mpd",
            "the link of segment 1 cannot be used: line 1: SegmentURL: the link leads back to \
             the manifest itself",
        ),
        (
            &"x".repeat(5000),
            "the link of segment 1 or of its key is longer than 8192 bytes",
        ),
        (
            "ftp://media.example/s-2.m4s",
            "the link of segment 1 is not http or https",
        ),
    ] {
        let server = serve(&one(8, &list(link)), Files::new()).await;
        let folder = folder("dash-link");
        let error = fetch(&server, "v", &folder).await.unwrap_err();
        assert_eq!(error.to_string(), message);
        assert_eq!(error.piece(), Some(PieceId::Segment(1)));
        assert_eq!(server.requests().len(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }
}

#[tokio::test]
async fn the_limits_hold_for_a_track_as_a_whole() {
    let periods = [period("a", ""), period("b", "")].concat();
    let server = serve(&on_demand(16, &periods), Files::new()).await;
    let request = StreamRequest::new(server.url(MANIFEST));
    let folder = folder("dash-limits");
    let fetch = async |limits: Limits| {
        let options = FetchOptions {
            limits,
            ..options()
        };
        dash::fetch(&net(), &request, "v", &folder, &options)
            .await
            .unwrap_err()
    };
    // Two periods of two segments each.
    let limits = Limits {
        max_segments: 3,
        ..Limits::default()
    };
    assert!(matches!(
        fetch(limits).await,
        StreamError::TooManySegments { limit: 3 }
    ));
    let limits = Limits {
        max_playlist_bytes: 100,
        ..Limits::default()
    };
    assert!(matches!(
        fetch(limits).await,
        StreamError::PlaylistTooLarge { limit: 100 }
    ));
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn the_links_of_a_track_are_counted_when_they_are_written_out() {
    // A short manifest, and a thousand links of about forty bytes.
    let template = "<SegmentTemplate media='s-$Number$.m4s' duration='1'/>";
    let server = serve(&one(1_000, template), Files::new()).await;
    let request = StreamRequest::new(server.url(MANIFEST));
    let folder = folder("dash-links");
    let options = FetchOptions {
        limits: Limits {
            max_resolved_bytes: 20_000,
            ..Limits::default()
        },
        ..options()
    };
    let planned = dash::plan(&net(), &request, &options.limits).await;
    assert_eq!(planned.unwrap().tracks.len(), 1);
    let ended = dash::fetch(&net(), &request, "v", &folder, &options).await;
    assert!(
        matches!(ended, Err(StreamError::LinksTooLarge { limit: 20_000 })),
        "{ended:?}"
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

#[tokio::test]
async fn an_index_with_more_segments_than_the_limit_is_refused() {
    let media = Indexed::new(17, 5);
    let server = media.serve(media.file()).await;
    let request = StreamRequest::new(server.url(MANIFEST));
    let folder = folder("dash-index-limit");
    for (max_segments, fits) in [(5, true), (4, false)] {
        let options = FetchOptions {
            limits: Limits {
                max_segments,
                ..Limits::default()
            },
            ..options()
        };
        let result = dash::fetch(&net(), &request, "v", &folder, &options).await;
        assert_eq!(result.is_ok(), fits, "{result:?}");
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

// Planning

#[tokio::test]
async fn a_plan_lists_what_can_be_fetched_and_says_what_it_is() {
    let manifest = "<MPD type='static' mediaPresentationDuration='PT10S'><Period>\
        <AdaptationSet mimeType='video/mp4' frameRate='30000/1001'>\
          <SegmentTemplate media='$RepresentationID$-$Number$' duration='4'/>\
          <Representation id='hd' bandwidth='4000000' codecs='avc1.640028' width='1920' height='1080'/>\
          <Representation id='sd' bandwidth='800000' codecs='avc1.4d401e' width='640' height='360'/>\
          <Representation id='extra' bandwidth='1' dependencyId='sd'/>\
          <Representation id='twin' bandwidth='1'/><Representation id='twin' bandwidth='2'/>\
        </AdaptationSet>\
        <AdaptationSet mimeType='video/mp4'>\
          <EssentialProperty schemeIdUri='http://dashif.org/guidelines/trickmode' value='1'/>\
          <SegmentTemplate media='t-$Number$' duration='4'/><Representation id='trick'/>\
        </AdaptationSet>\
        <AdaptationSet lang='pt-BR'>\
          <SegmentTemplate media='a-$Number$' duration='4'/>\
          <AudioChannelConfiguration schemeIdUri='urn:mpeg:dash:23003:3:audio_channel_configuration:2011' value='2'/>\
          <Representation id='sound' bandwidth='128000' mimeType='audio/webm' codecs='opus'/>\
        </AdaptationSet>\
        <AdaptationSet mimeType='video/mp4'><Representation><BaseURL>v</BaseURL></Representation>\
        </AdaptationSet>\
        <AdaptationSet mimeType='text/vtt'>\
          <Representation id='words'><BaseURL>w.vtt</BaseURL></Representation>\
        </AdaptationSet>\
        </Period></MPD>";
    let server = serve(manifest, Files::new()).await;
    let plan = plan(&server).await.unwrap();
    assert_eq!(plan.url, server.url(MANIFEST));
    assert_eq!(plan.duration, Some(Duration::from_secs(10)));
    assert!(!plan.live);
    assert_eq!(plan.protected, None);
    let ids: Vec<&str> = plan.tracks.iter().map(|track| &*track.id).collect();
    assert_eq!(ids, ["hd", "sd", "sound"]);

    let best = &plan.tracks[0];
    assert_eq!(best.kind, TrackKind::Video);
    assert_eq!(best.codecs, ["avc1.640028"]);
    assert_eq!(
        best.resolution,
        Some(Resolution {
            width: 1920,
            height: 1080
        })
    );
    assert!((best.frame_rate.unwrap() - 29.97).abs() < 0.001);
    assert_eq!(best.bandwidth, Some(4_000_000));
    assert_eq!(best.container, Container::FragmentedMp4);
    assert_eq!(best.estimated_bytes, Some(5_000_000));

    let sound = &plan.tracks[2];
    assert_eq!(sound.kind, TrackKind::Audio);
    assert_eq!(sound.language.as_deref(), Some("pt-BR"));
    assert_eq!(sound.container, Container::WebM);
    assert_eq!(sound.channels, Some(2));
    assert_eq!(sound.resolution, None);

    // What is not in the plan is not fetched either, and the reason is told.
    let folder = folder("dash-not-offered");
    for (id, reason) in [
        ("extra", "it is of no use without another track"),
        ("twin", "the manifest has two of that name"),
        ("trick", "it holds only the pictures for fast forward"),
        ("words", "it is neither video nor sound"),
        ("none\u{1b}", "the manifest has no such track"),
    ] {
        match fetch(&server, id, &folder).await {
            Err(StreamError::Track { track, reason: why }) => {
                assert_eq!((&*track, why), (id.trim_end_matches('\u{1b}'), reason));
            }
            other => panic!("{id}: {other:?}"),
        }
    }
    std::fs::remove_dir_all(folder).unwrap();
}

/// Also when only one of the two could be fetched: the id does not say which
/// of them is meant.
#[tokio::test]
async fn an_id_that_is_there_twice_names_no_track() {
    let twin = |set: &str, inside: &str, encoding: &str| {
        format!(
            "<AdaptationSet {set}>{inside}<Representation id='v' {encoding}>\
             <BaseURL>other</BaseURL></Representation></AdaptationSet>"
        )
    };
    let trick =
        "<EssentialProperty schemeIdUri='http://dashif.org/guidelines/trickmode' value='1'/>";
    let good = video("v", BY_NUMBER);
    for other in [
        twin("mimeType='video/mp4'", trick, ""),
        twin("mimeType='text/vtt'", "", ""),
        twin("mimeType='video/mp4'", "", "dependencyId='x'"),
        twin("mimeType='video/mp4'", "", ""),
    ] {
        let both = |first: &str, second: &str| format!("<Period>{first}{second}</Period>");
        for period in [both(&good, &other), both(&other, &good)] {
            let server = serve(&on_demand(8, &period), Files::new()).await;
            assert_eq!(plan(&server).await.unwrap().tracks, []);
            let folder = folder("dash-twins");
            let error = fetch(&server, "v", &folder).await.unwrap_err();
            assert_eq!(
                error.to_string(),
                "track \"v\" cannot be downloaded: the manifest has two of that name",
                "{period}"
            );
            assert_eq!(server.targets(), [MANIFEST, MANIFEST]);
            std::fs::remove_dir_all(folder).unwrap();
        }
    }
}

#[tokio::test]
async fn pictures_and_sound_are_told_apart_by_what_the_manifest_does_say() {
    for (set, encoding, kind) in [
        ("", "codecs='avc1.64001f'", Some(TrackKind::Video)),
        ("", "codecs='avc1.64001f,mp4a.40.2'", Some(TrackKind::Video)),
        ("", "width='640'", Some(TrackKind::Video)),
        ("", "codecs='mp4a.40.2'", Some(TrackKind::Audio)),
        ("", "audioSamplingRate='48000'", Some(TrackKind::Audio)),
        ("contentType='audio'", "", Some(TrackKind::Audio)),
        ("mimeType='video/mp4'", "", Some(TrackKind::Video)),
        (
            "mimeType='video/mp4'",
            "codecs='mp4a.40.2'",
            Some(TrackKind::Audio),
        ),
        ("", "codecs='wvtt'", None),
        ("", "", None),
    ] {
        let manifest = on_demand(
            8,
            &format!(
                "<Period><AdaptationSet {set}><Representation id='v' {encoding}>\
                 <BaseURL>v</BaseURL></Representation></AdaptationSet></Period>"
            ),
        );
        let server = serve(&manifest, Files::new()).await;
        let plan = plan(&server).await.unwrap();
        let found = plan.tracks.first().map(|track| track.kind);
        assert_eq!(found, kind, "{set} {encoding}");
    }
}

#[tokio::test]
async fn an_encoding_that_says_nothing_of_itself_is_what_its_set_holds() {
    for (mime_type, kind) in [
        ("video/mp4", Some(TrackKind::Video)),
        ("audio/mp4", Some(TrackKind::Audio)),
        ("text/vtt", None),
    ] {
        let manifest = on_demand(
            8,
            &format!(
                "<Period><AdaptationSet><Representation id='a' mimeType='{mime_type}'>\
                 <BaseURL>a</BaseURL></Representation><Representation id='b'>\
                 <BaseURL>b</BaseURL></Representation></AdaptationSet></Period>"
            ),
        );
        let server = serve(&manifest, Files::new()).await;
        let plan = plan(&server).await.unwrap();
        let kinds: Vec<_> = plan.tracks.iter().map(|track| Some(track.kind)).collect();
        let want = if kind.is_some() {
            vec![kind; 2]
        } else {
            vec![]
        };
        assert_eq!(kinds, want, "{mime_type}");
    }
}

#[tokio::test]
async fn what_is_no_manifest_is_told_as_such() {
    let server = serve("<html><body>Not here</body></html>", Files::new()).await;
    let error = plan(&server).await.unwrap_err();
    assert!(matches!(error, StreamError::Manifest(_)), "{error:?}");
    assert_eq!(
        error.to_string(),
        "the manifest cannot be read: not a DASH manifest: it has no MPD element"
    );
}

#[tokio::test]
async fn of_several_servers_the_first_is_used() {
    let (init, segments) = media(18, 2);
    let two = format!("<BaseURL>one/</BaseURL><BaseURL>two/</BaseURL>{BY_NUMBER}");
    let server = serve(&one(8, &two), numbered("/v/one/", &init, &segments)).await;
    let folder = folder("dash-mirrors");
    let fetched = fetch(&server, "v", &folder).await.unwrap();
    assert_eq!(joined(&fetched), [init, segments.concat()].concat());
    assert!(!server.targets().iter().any(|target| target.contains("two")));
    std::fs::remove_dir_all(folder).unwrap();
}

#[tokio::test]
async fn a_speed_limit_holds_for_the_manifest_and_the_index_too() {
    let media = Indexed::new(19, 2);
    let server = media.serve(media.file()).await;
    #[derive(Debug, Default)]
    struct Counter(Mutex<u64>);
    impl allmedia_stream::Throttle for Counter {
        fn consume(&self, bytes: u64) -> allmedia_stream::BoxFuture<'_, ()> {
            *self.0.lock().unwrap() += bytes;
            Box::pin(std::future::ready(()))
        }
    }
    let counter = Arc::new(Counter::default());
    let options = FetchOptions {
        throttle: Some(Arc::clone(&counter) as Arc<dyn allmedia_stream::Throttle>),
        ..options()
    };
    let request = StreamRequest::new(server.url(MANIFEST));
    let folder = folder("dash-throttle");
    let fetched = dash::fetch(&net(), &request, "v", &folder, &options).await;
    fetched.unwrap();
    let manifest = one(12, &media.description());
    let all = manifest.len() + media.file().len();
    assert_eq!(*counter.0.lock().unwrap(), all as u64);
    std::fs::remove_dir_all(folder).unwrap();
}
