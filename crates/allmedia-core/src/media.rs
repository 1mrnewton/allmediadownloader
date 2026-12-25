//! Finding what to download behind a link: the extractors, and the choice of
//! one format from what they offer.

use std::sync::Arc;

use allmedia_engine::{Engine, SourceRequest, UrlSource};
use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Registry, Selection, Selector,
    types::{FileInfo, Format, FormatKind, MediaInfo, Playlist, Protocol},
};
use allmedia_net::Url;

use crate::{CoreError, Failure, FailureKind, FormatPick};

/// What is behind a link, as [`crate::CoreHandle::inspect`] found it.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Inspection {
    /// A page with one video or audio.
    #[non_exhaustive]
    Media {
        info: Box<MediaInfo>,
        /// The format a download would take if nobody chose one, or the
        /// failure it would end in. [`crate::CoreHandle::inspect`] answers
        /// for the app's default selector ([`crate::CoreConfig::format`]),
        /// [`crate::CoreHandle::choices`] for the job's own if it has one.
        pick: Result<FormatPick, Failure>,
    },
    /// An ordinary file that a site shares on a page of its own.
    File(Box<FileInfo>),
    /// Several items: an album, a folder, a post with more than one video
    /// or picture.
    Playlist(Playlist),
    /// A link straight to a file, as its server describes it.
    #[non_exhaustive]
    Plain {
        /// A safe filename from the server's headers or the link.
        name: String,
        /// Size in bytes, when the server says.
        size: Option<u64>,
        /// The server honours ranges: the download can use several
        /// connections and continue after a pause.
        resumable: bool,
        /// The link after redirects.
        url: Url,
    },
}

impl Inspection {
    pub(crate) fn of_media(info: Box<MediaInfo>, selector: &Selector) -> Self {
        let pick = pick(&info, selector).map(FormatPick::of);
        Self::Media { info, pick }
    }
}

/// What the core needs to find media behind links. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Media {
    cx: ExtractCx,
    registry: Registry,
    selector: Arc<Selector>,
}

/// How a job chooses its format.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    /// The job's own selector, or the app's.
    pub(crate) selector: Arc<Selector>,
    /// The format an earlier run of the job chose. It is taken again,
    /// whatever the selector would say today.
    pub(crate) remembered: Option<FormatPick>,
}

/// What a look at a job's link found.
pub(crate) struct Looked {
    /// What the page told, whether or not something can be downloaded from
    /// it: a media that is only a stream still has a title. `None`: the
    /// link is an ordinary file (looking again would find nothing new), or
    /// the look itself failed.
    pub(crate) facts: Option<Facts>,
    /// The media on the page, with all its formats. `None` where there is
    /// nothing to choose from.
    pub(crate) media: Option<Box<MediaInfo>>,
    pub(crate) download: Result<Download, Failure>,
    /// The look itself was refused with a status that an expired link gets
    /// (401, 403, 410).
    pub(crate) refused: bool,
}

/// What to download for a job.
pub(crate) struct Download {
    /// Where the bytes are.
    pub(crate) request: SourceRequest,
    /// A filename from the media's title, or the file's own name.
    pub(crate) name: Option<String>,
}

impl From<Failure> for Looked {
    fn from(failure: Failure) -> Self {
        Self {
            facts: None,
            media: None,
            download: Err(failure),
            refused: false,
        }
    }
}

/// What an extraction told about a job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    pub(crate) title: Option<String>,
    pub(crate) site: String,
    pub(crate) thumbnail: Option<String>,
    pub(crate) duration_ms: Option<u64>,
    /// `None` for a file a site shares, where there is nothing to choose,
    /// and for a media no format of which can be downloaded.
    pub(crate) format: Option<FormatPick>,
}

impl Media {
    /// `format` is the selector from [`crate::CoreConfig::format`].
    pub(crate) fn new(cx: ExtractCx, registry: Registry, format: &str) -> Result<Self, CoreError> {
        let selector = parse_selector(format)?;
        Ok(Self {
            cx,
            registry,
            selector: Arc::new(selector),
        })
    }

    /// The app's selector, for jobs without one of their own.
    pub(crate) fn default_selector(&self) -> Arc<Selector> {
        self.selector.clone()
    }

    /// What to download for `link`: the format `plan` chooses from the
    /// media on the page, the file a site shares there, or the link itself
    /// if it is an ordinary file.
    pub(crate) async fn resolve(&self, link: &SourceRequest, plan: &Plan) -> Looked {
        let looked = match self.extract(link).await {
            Ok(Extraction::Media(info)) => return media(info, plan, link),
            Ok(Extraction::File(file)) => shared_file(*file, link),
            Ok(Extraction::Playlist(_)) => {
                return Failure::new(
                    FailureKind::Unsupported,
                    "posts with several items aren't supported yet",
                )
                .into();
            }
            // The registry follows these itself.
            Ok(Extraction::Redirect(url)) => {
                return Failure::from(ExtractError::RedirectLoop(url)).into();
            }
            Err(ExtractError::PlainFile(_)) => Looked {
                facts: None,
                media: None,
                download: Ok(Download {
                    request: link.clone(),
                    name: None,
                }),
                refused: false,
            },
            Err(e) => {
                let refused = matches!(&e, ExtractError::Net(e) if e.is_link_expired());
                return Looked {
                    refused,
                    ..Failure::from(e).into()
                };
            }
        };
        // The job started as one format of a media; a file is not that.
        match &plan.remembered {
            Some(pick) => format_gone(pick).into(),
            None => looked,
        }
    }

    /// Looks at `link` with the headers that came with it.
    async fn extract(&self, link: &SourceRequest) -> Result<Extraction, ExtractError> {
        let cx = self.cx.with_link_headers(&link.url, &link.headers);
        self.registry.extract(&cx, &link.url).await
    }

    /// What is behind `link`, without downloading it, and what `selector`
    /// would take of it.
    pub(crate) async fn inspect(
        &self,
        engine: &Engine,
        link: SourceRequest,
        selector: &Selector,
    ) -> Result<Inspection, Failure> {
        match self.extract(&link).await {
            Ok(Extraction::Media(info)) => Ok(Inspection::of_media(info, selector)),
            Ok(Extraction::File(file)) => Ok(Inspection::File(file)),
            Ok(Extraction::Playlist(list)) => Ok(Inspection::Playlist(list)),
            Ok(Extraction::Redirect(url)) => Err(ExtractError::RedirectLoop(url).into()),
            Err(ExtractError::PlainFile(_)) => {
                let probe = engine.probe(&UrlSource(link)).await?;
                Ok(Inspection::Plain {
                    name: probe.filename,
                    size: probe.total,
                    resumable: probe.ranges,
                    url: probe.url,
                })
            }
            Err(e) => Err(e.into()),
        }
    }
}

impl std::fmt::Debug for Media {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Media")
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

/// The request for a link the user gave. Of the headers that came with it,
/// those that were only about the request they are from stay out.
pub(crate) fn link_request(url: Url, headers: &[(String, String)]) -> SourceRequest {
    headers
        .iter()
        .filter(|(name, _)| ExtractCx::forwards(name))
        .fold(SourceRequest::new(url), |request, (name, value)| {
            request.header(name.trim(), value)
        })
}

/// Adds the headers that came with the user's link to the request for a file
/// that was found behind it, if the file is on the link's own origin (scheme,
/// host and port). What a user has for one site never goes to another because
/// a page pointed there. A header the extractor set stays as it set it.
fn add_link_headers(request: &mut SourceRequest, link: &SourceRequest) {
    if request.url.origin() != link.url.origin() {
        return;
    }
    let own = request.headers.len();
    for (name, value) in &link.headers {
        let set = request.headers[..own]
            .iter()
            .any(|(k, _)| k.trim().eq_ignore_ascii_case(name));
        if !set {
            request.headers.push((name.clone(), value.clone()));
        }
    }
}

/// A selector from its text, with the error an API caller gets.
pub(crate) fn parse_selector(text: &str) -> Result<Selector, CoreError> {
    Selector::parse(text).map_err(|e| CoreError::InvalidFormat(e.to_string()))
}

impl FormatPick {
    fn of(format: &Format) -> Self {
        Self {
            ids: vec![format.id.clone()],
            label: label(format),
        }
    }
}

/// A format in a few words: `1080p mp4`, `audio m4a`. The number is the
/// frame's short side, which is what people call a video's quality
/// whichever way up it is.
fn label(format: &Format) -> String {
    let ext = format.ext.trim();
    if format.kind == FormatKind::AudioOnly {
        return format!("audio {ext}").trim_end().to_owned();
    }
    let short_side = match (format.width, format.height) {
        (Some(w), Some(h)) => Some(w.min(h)),
        (_, h) => h,
    };
    let mut label = match short_side {
        Some(p) => format!("{p}p {ext}").trim_end().to_owned(),
        None if ext.is_empty() => "video".to_owned(),
        None => ext.to_owned(),
    };
    if format.kind == FormatKind::VideoOnly {
        label.push_str(", no sound");
    }
    label
}

/// A file a site shares on the page at `link`: its own link, headers and
/// name.
fn shared_file(file: FileInfo, link: &SourceRequest) -> Looked {
    let mut request = SourceRequest::new(file.url);
    request.headers = file.http_headers.into_iter().collect();
    add_link_headers(&mut request, link);
    let name = file.name.trim();
    Looked {
        facts: Some(Facts {
            site: file.extractor,
            ..Facts::default()
        }),
        media: None,
        download: Ok(Download {
            request,
            name: (!name.is_empty()).then(|| name.to_owned()),
        }),
        refused: false,
    }
}

/// The download of one format of `info`, the media at `link`, chosen by
/// `plan`.
fn media(info: Box<MediaInfo>, plan: &Plan, link: &SourceRequest) -> Looked {
    let title = info.title.trim();
    let mut facts = Facts {
        title: (!title.is_empty()).then(|| title.to_owned()),
        site: info.extractor.clone(),
        thumbnail: info.best_thumbnail().map(|t| t.url.to_string()),
        duration_ms: info.duration_ms,
        format: None,
    };
    let chosen = match &plan.remembered {
        Some(remembered) => same_format(&info, remembered),
        None => pick(&info, &plan.selector),
    };
    let download = chosen.map(|format| {
        facts.format = Some(FormatPick::of(format));
        let mut request = SourceRequest::new(format.url.clone());
        request.headers = info
            .http_headers
            .iter()
            .chain(&format.http_headers)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        add_link_headers(&mut request, link);
        // A link straight to a file: the server's filename is better than
        // one made up from the URL.
        let name = (format.url != info.webpage_url && !title.is_empty())
            .then(|| format!("{title}.{}", format.ext));
        Download { request, name }
    });
    Looked {
        facts: Some(facts),
        media: Some(info),
        download,
        refused: false,
    }
}

/// Whether there is anything to choose from: `Err` is why no format of
/// `info` can be downloaded, whichever was chosen.
pub(crate) fn can_choose(info: &MediaInfo) -> Result<(), Failure> {
    if info.drm {
        return Err(ExtractError::Drm.into());
    }
    if info.formats.is_empty() {
        return Err(ExtractError::NoMedia(info.webpage_url.clone()).into());
    }
    if info.formats.iter().all(|f| f.protocol != Protocol::Http) {
        return Err(stream_only());
    }
    Ok(())
}

/// The formats a user picked by their ids. `info` is what the page offered;
/// without it only the run can tell whether it has them.
pub(crate) fn pick_ids(
    info: Option<&MediaInfo>,
    ids: Vec<String>,
) -> Result<FormatPick, CoreError> {
    let id = match ids.as_slice() {
        [] => return Err(CoreError::InvalidFormat("no format was chosen".into())),
        [id] => id,
        _ => return Err(CoreError::Failed(needs_merging())),
    };
    if info.is_some_and(|info| info.formats.iter().all(|f| f.id != *id)) {
        let unknown = format!("this download has no format {id:?}");
        return Err(CoreError::InvalidFormat(unknown));
    }
    let picked = FormatPick {
        ids,
        label: String::new(),
    };
    match info {
        Some(info) => same_format(info, &picked)
            .map(FormatPick::of)
            .map_err(CoreError::Failed),
        None => Ok(picked),
    }
}

/// The format an earlier run chose, as the page offers it now.
fn same_format<'a>(info: &'a MediaInfo, remembered: &FormatPick) -> Result<&'a Format, Failure> {
    if info.drm {
        return Err(ExtractError::Drm.into());
    }
    let [id] = remembered.ids.as_slice() else {
        // Written by a version of the app that merges; this one cannot.
        return Err(needs_merging());
    };
    let format = info
        .formats
        .iter()
        .find(|f| f.id == *id)
        .ok_or_else(|| format_gone(remembered))?;
    if format.protocol != Protocol::Http {
        return Err(stream_only());
    }
    Ok(format)
}

/// The format `selector` downloads from `info`. The job path and
/// [`Media::inspect`] both choose here, so what a UI shows before a download
/// is what the download takes.
///
/// Only a single file can be downloaded until streams (HLS/DASH) and merging
/// are built, so the choice is made among those:
///
/// - The selector is asked first, about the files as they are.
/// - If it wants a video and a sound file merged, it is asked again without
///   the video-only files. Its limits (a resolution, a container) still
///   count; the best file that already has sound within them wins.
/// - A media with no sound anywhere (a GIF post, a silent clip) is whole in
///   each of its video files, so a selector that asks for a file with sound
///   gets the video it would have picked.
/// - A sound-only file is not taken in place of a video that exists but
///   cannot be had yet. A selector that asks for sound alone still gets it.
/// - A silent video is not taken in place of one whose sound exists but
///   cannot be had yet. A selector that asks for the picture alone (`bv`)
///   still gets it.
pub(crate) fn pick<'a>(info: &'a MediaInfo, selector: &Selector) -> Result<&'a Format, Failure> {
    can_choose(info)?;
    let files: Vec<Format> = info
        .formats
        .iter()
        .filter(|f| f.protocol == Protocol::Http)
        .cloned()
        .collect();
    let has_sound = info.formats.iter().any(|f| f.kind.has_audio());
    let has_video = info.formats.iter().any(|f| f.kind.has_video());
    let duration = info.duration_ms;
    let single = |formats: &[Format]| match selector.select(formats, duration) {
        Some(Selection::Single(f)) => Some(f.id.clone()),
        _ => None,
    };

    let mut choice = match selector.select(&files, duration) {
        Some(Selection::Single(f)) => Some(f.id.clone()),
        Some(Selection::Merge { .. }) => {
            let whole: Vec<Format> = files
                .iter()
                .filter(|f| f.kind != FormatKind::VideoOnly)
                .cloned()
                .collect();
            single(&whole)
        }
        None => None,
    };
    if choice.is_none() && !has_sound {
        choice = single(&as_whole_files(&files));
    }

    // What the selector would take if streams and merging worked.
    let ideal = || {
        let all = as_whole_files(&info.formats);
        match selector.select(&all, duration) {
            Some(Selection::Single(f)) => Some(f.kind),
            _ => None,
        }
    };
    let out_of_reach = || {
        if files.iter().any(|f| f.kind.has_video()) {
            needs_merging()
        } else {
            stream_only()
        }
    };
    let Some(format) = choice.and_then(|id| info.formats.iter().find(|f| f.id == id)) else {
        return Err(match ideal() {
            Some(_) => out_of_reach(),
            None => Failure::new(FailureKind::Other, "no format matches the chosen quality"),
        });
    };
    if format.kind == FormatKind::AudioOnly && has_video && ideal() != Some(FormatKind::AudioOnly) {
        return Err(out_of_reach());
    }
    if format.kind == FormatKind::VideoOnly && has_sound {
        // The sound may be a stream, which the selector was not shown: it
        // then settles for the silent file (`bv*+ba/b/bv`). Shown
        // everything, a selector that wants sound does not.
        let wants_silence = matches!(
            selector.select(&info.formats, duration),
            Some(Selection::Single(f)) if f.kind == FormatKind::VideoOnly
        );
        if !wants_silence {
            return Err(out_of_reach());
        }
    }
    Ok(format)
}

/// `formats` with every video-only one counted as a file with sound.
fn as_whole_files(formats: &[Format]) -> Vec<Format> {
    formats
        .iter()
        .cloned()
        .map(|mut f| {
            if f.kind == FormatKind::VideoOnly {
                f.kind = FormatKind::Muxed;
            }
            f
        })
        .collect()
}

fn stream_only() -> Failure {
    Failure::new(
        FailureKind::NeedsStreams,
        "this media is only offered as a stream (HLS/DASH), which isn't supported yet",
    )
}

fn needs_merging() -> Failure {
    Failure::new(
        FailureKind::NeedsStreams,
        "the video and its sound are separate streams, and merging them isn't available yet",
    )
}

fn format_gone(remembered: &FormatPick) -> Failure {
    let label = remembered.label.trim();
    let which = if label.is_empty() {
        String::new()
    } else {
        format!(" ({label})")
    };
    Failure::new(
        FailureKind::FormatGone,
        format!("the format this download started with{which} is no longer offered"),
    )
}

/// The failure of a job that never got as far as a file, because what the
/// user chose for it cannot be had. Trying again asks for another choice.
pub(crate) fn choice_gone(why: Failure) -> Failure {
    let words = match why.kind {
        // Nothing has started with this format, whatever `why` says.
        FailureKind::FormatGone => "the format you chose is not offered here".to_owned(),
        _ => why.message,
    };
    Failure::new(why.kind, format!("{words}; try again to choose another"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_extract::{DEFAULT_SELECTOR, Preset, types::Headers};

    use super::*;
    use crate::DEFAULT_FORMAT;

    fn format(id: &str, kind: FormatKind, protocol: Protocol, height: Option<u32>) -> Format {
        let audio = kind == FormatKind::AudioOnly;
        Format {
            id: id.into(),
            kind,
            protocol,
            url: Url::parse(&format!("https://cdn.example/{id}")).unwrap(),
            track: None,
            ext: if audio { "m4a" } else { "mp4" }.into(),
            vcodec: None,
            acodec: None,
            width: height.map(|h| h * 16 / 9),
            height,
            fps: None,
            tbr_kbps: None,
            filesize: None,
            language: None,
            note: None,
            http_headers: Headers::new(),
        }
    }

    fn file(id: &str, height: u32) -> Format {
        format(id, FormatKind::Muxed, Protocol::Http, Some(height))
    }

    fn video(id: &str, height: u32) -> Format {
        format(id, FormatKind::VideoOnly, Protocol::Http, Some(height))
    }

    fn sound(id: &str) -> Format {
        format(id, FormatKind::AudioOnly, Protocol::Http, None)
    }

    fn info(formats: Vec<Format>) -> MediaInfo {
        MediaInfo {
            extractor: "test".into(),
            id: "1".into(),
            title: "A clip".into(),
            webpage_url: Url::parse("https://site.example/watch/1").unwrap(),
            uploader: None,
            description: None,
            timestamp: None,
            duration_ms: None,
            thumbnails: vec![],
            formats,
            subtitles: vec![],
            http_headers: Headers::new(),
            drm: false,
            is_live: false,
        }
    }

    /// The id picked, or the kind of the failure.
    fn picked(info: &MediaInfo, selector: &str) -> Result<String, FailureKind> {
        let selector = Selector::parse(selector).unwrap();
        pick(info, &selector)
            .map(|f| f.id.clone())
            .map_err(|e| e.kind)
    }

    #[test]
    fn the_default_takes_the_best_file_with_sound() {
        let page = info(vec![
            file("360", 360),
            file("720", 720),
            video("v1080", 1080),
            sound("a"),
        ]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "720");
        assert_eq!(picked(&page, "b[height<=360]").unwrap(), "360");
        // Asked for by name, a part of the media is given as it is.
        assert_eq!(picked(&page, "bv").unwrap(), "v1080");
        assert_eq!(picked(&page, "ba").unwrap(), "a");
        assert_eq!(picked(&page, "ba/b").unwrap(), "a");
    }

    #[test]
    fn a_merge_falls_back_to_a_whole_file_within_the_selectors_limits() {
        let page = info(vec![
            file("360", 360),
            file("720", 720),
            video("v1080", 1080),
            video("v480", 480),
            sound("a"),
        ]);
        assert_eq!(picked(&page, DEFAULT_SELECTOR).unwrap(), "720");
        // The limit holds for the file taken in place of the merge.
        let at_most_480 = Preset::MaxHeight(480).selector();
        assert_eq!(picked(&page, &at_most_480).unwrap(), "360");
    }

    #[test]
    fn sound_in_a_separate_stream_needs_merging() {
        let page = info(vec![video("v720", 720), video("v1080", 1080), sound("a")]);
        for selector in [DEFAULT_FORMAT, DEFAULT_SELECTOR, "b", "b[height<=720]/ba"] {
            assert_eq!(
                picked(&page, selector),
                Err(FailureKind::NeedsStreams),
                "{selector}"
            );
        }
        let failure = pick(&page, &Selector::parse(DEFAULT_FORMAT).unwrap()).unwrap_err();
        assert!(failure.message.contains("merging"), "{}", failure.message);
        // Sound alone, asked for as such, is not a video arriving silent.
        assert_eq!(picked(&page, "ba").unwrap(), "a");
        assert_eq!(picked(&page, &Preset::Audio.selector()).unwrap(), "a");
    }

    #[test]
    fn a_media_without_any_sound_downloads_its_best_video() {
        let page = info(vec![video("v360", 360), video("v720", 720)]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "v720");
        assert_eq!(picked(&page, DEFAULT_SELECTOR).unwrap(), "v720");
        assert_eq!(picked(&page, "b[height<=360]").unwrap(), "v360");
        assert_eq!(picked(&page, "ba"), Err(FailureKind::Other));
    }

    #[test]
    fn audio_alone_downloads_as_audio() {
        let page = info(vec![sound("low"), sound("high")]);
        assert_eq!(picked(&page, DEFAULT_FORMAT).unwrap(), "high");
    }

    #[test]
    fn streams_are_not_a_download_yet() {
        let hls = |id: &str, kind| format(id, kind, Protocol::Hls, Some(720));
        let only_streams = info(vec![hls("hls", FormatKind::Muxed)]);
        let failure = pick(&only_streams, &Selector::parse(DEFAULT_FORMAT).unwrap()).unwrap_err();
        assert_eq!(failure.kind, FailureKind::NeedsStreams);
        assert!(failure.message.contains("stream"), "{}", failure.message);

        // The video is a stream and only the sound is a file: the sound is
        // not the media.
        let page = info(vec![hls("hls", FormatKind::Muxed), sound("a")]);
        assert_eq!(
            picked(&page, DEFAULT_FORMAT),
            Err(FailureKind::NeedsStreams)
        );
        assert_eq!(picked(&page, "ba").unwrap(), "a");
    }

    #[test]
    fn a_video_whose_sound_is_a_stream_is_not_saved_silent() {
        // The sound is left out of what the selector may take, but the
        // media has it.
        let page = info(vec![
            video("v720", 720),
            format("a", FormatKind::AudioOnly, Protocol::Hls, None),
        ]);
        for selector in [
            DEFAULT_FORMAT.to_owned(),
            DEFAULT_SELECTOR.to_owned(),
            Preset::MaxHeight(1080).selector(),
            Preset::Compatible.selector(),
        ] {
            assert_eq!(
                picked(&page, &selector),
                Err(FailureKind::NeedsStreams),
                "{selector}"
            );
        }
        // Asked for by name, the picture alone is what the user wants.
        assert_eq!(picked(&page, "bv").unwrap(), "v720");
        assert_eq!(picked(&page, "v720").unwrap(), "v720");

        // The same with the whole video as a stream beside the silent file.
        let page = info(vec![
            video("v720", 720),
            format("hls", FormatKind::Muxed, Protocol::Hls, Some(720)),
        ]);
        assert_eq!(
            picked(&page, DEFAULT_SELECTOR),
            Err(FailureKind::NeedsStreams)
        );
        assert_eq!(picked(&page, "bv").unwrap(), "v720");
    }

    #[test]
    fn what_cannot_be_chosen_says_why() {
        let mut protected = info(vec![file("720", 720)]);
        protected.drm = true;
        assert_eq!(picked(&protected, DEFAULT_FORMAT), Err(FailureKind::Drm));
        assert_eq!(
            picked(&info(vec![]), DEFAULT_FORMAT),
            Err(FailureKind::NoMedia)
        );
        let page = info(vec![file("720", 720)]);
        assert_eq!(picked(&page, "b[height<=100]"), Err(FailureKind::Other));
    }

    #[test]
    fn a_remembered_format_is_taken_again_or_reported_gone() {
        let remembered = FormatPick::of(&file("360", 360));
        let page = info(vec![file("720", 720), file("360", 360)]);
        assert_eq!(same_format(&page, &remembered).unwrap().id, "360");

        let without = info(vec![file("720", 720)]);
        let failure = same_format(&without, &remembered).unwrap_err();
        assert_eq!(failure.kind, FailureKind::FormatGone);
        assert_eq!(
            failure.message,
            "the format this download started with (360p mp4) is no longer offered"
        );
    }

    #[test]
    fn link_headers_join_a_request_to_the_links_origin() {
        let given = |list: &[(&str, &str)]| -> Vec<(String, String)> {
            list.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let link = link_request(
            Url::parse("https://site.example/watch/1").unwrap(),
            &given(&[
                ("Cookie", "a=1"),
                (" cookie", "b=2"),
                ("referer", "https://site.example/"),
                ("Host", "site.example"),
                ("Range", "bytes=5-"),
            ]),
        );
        assert_eq!(
            link.headers,
            given(&[
                ("Cookie", "a=1"),
                ("cookie", "b=2"),
                ("referer", "https://site.example/"),
            ])
        );

        let file = |url: &str| {
            let mut request = SourceRequest::new(Url::parse(url).unwrap())
                .header("Referer", "https://site.example/player");
            add_link_headers(&mut request, &link);
            request.headers
        };
        let own = ("Referer", "https://site.example/player");
        assert_eq!(
            file("https://site.example/clip.mp4"),
            given(&[own, ("Cookie", "a=1"), ("cookie", "b=2")]),
            "the extractor's own Referer stays"
        );
        for elsewhere in [
            "https://cdn.example/clip.mp4",
            "http://site.example/clip.mp4",
            "https://site.example:8443/clip.mp4",
        ] {
            assert_eq!(file(elsewhere), given(&[own]), "{elsewhere}");
        }
    }

    #[test]
    fn labels_are_short() {
        assert_eq!(label(&file("a", 1080)), "1080p mp4");
        assert_eq!(label(&video("a", 720)), "720p mp4, no sound");
        assert_eq!(label(&sound("a")), "audio m4a");
        // Portrait: the short side is the quality.
        let mut portrait = file("a", 1920);
        portrait.width = Some(1080);
        assert_eq!(label(&portrait), "1080p mp4");
        let mut unknown = file("a", 0);
        (unknown.width, unknown.height) = (None, None);
        assert_eq!(label(&unknown), "mp4");
    }
}
