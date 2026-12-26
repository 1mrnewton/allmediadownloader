//! Fetching one track of a DASH manifest.
//!
//! A manifest lists the same content in several encodings, sound and
//! pictures apart as a rule. [`plan`] reads one and says which tracks there
//! are; [`fetch`] brings one of them to disk with the same promises as
//! [`crate::fetch`]: every piece or an error, and a later fetch into the same
//! folder asks only for what is missing.
//!
//! A track goes by the id of its `Representation`. When the manifest is cut
//! into periods, the id must be there exactly once in every one of them.
//! Otherwise nothing says that the parts belong together, and the track is
//! neither planned nor fetched.
//!
//! When a manifest names several servers (more than one `BaseURL`), only the
//! first is used.
//!
//! ```no_run
//! use std::path::Path;
//!
//! use allmedia_net::{Net, NetConfig};
//! use allmedia_stream::{FetchOptions, Limits, StreamRequest, Url, dash};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let net = Net::new(&NetConfig::default())?;
//! let link = Url::parse("https://media.example/show/manifest.mpd")?;
//! let request = StreamRequest::new(link);
//! let plan = dash::plan(&net, &request, &Limits::default()).await?;
//! for track in &plan.tracks {
//!     let folder = Path::new("show").join(format!("{:?}", track.kind));
//!     let options = FetchOptions::default();
//!     dash::fetch(&net, &request, &track.id, &folder, &options).await?;
//! }
//! # Ok(()) }
//! ```

use std::{path::Path, time::Duration};

use allmedia_dash::{DashError, Manifest, Protection};
use allmedia_net::Net;
use url::Url;

use crate::{
    Container, FetchOptions, Fetched, Limits, PieceId, Resolution, StreamError, StreamRequest,
    aside::aside,
    fetch::{download, holds_others},
    pieces::Layout,
    playlist::{self, Answer},
    request::Sender,
};

mod index;
mod layout;
mod shared;
mod tracks;

use index::Index;
use layout::Room;

/// What a manifest offers.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct DashPlan {
    /// Where the manifest came from, after redirects.
    pub url: Url,
    /// How long the stream plays, when the manifest says.
    pub duration: Option<Duration>,
    /// The stream is still running, or has no known end. [`fetch`] refuses
    /// it.
    pub live: bool,
    /// The tracks that can be fetched, in the order the manifest lists them.
    ///
    /// Left out are subtitles and pictures for a seek bar, tracks for fast
    /// forward, tracks that are of no use without another one, tracks under
    /// DRM, and every id that is not there exactly once in each period.
    pub tracks: Vec<Track>,
    /// The DRM system that protects tracks which were left out. When it
    /// protects all of them, [`plan`] ends in [`StreamError::Drm`] instead.
    pub protected: Option<String>,
}

/// One encoding of a stream's pictures or sound. What is not known is `None`
/// or empty. A stream of several periods is described as in the first.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Track {
    /// The id of the `Representation`: what [`fetch`] is given.
    pub id: String,
    /// Pictures or sound.
    pub kind: TrackKind,
    /// The codecs, as the manifest writes them: `["avc1.64001f"]`.
    pub codecs: Vec<String>,
    /// The picture size.
    pub resolution: Option<Resolution>,
    /// Frames per second.
    pub frame_rate: Option<f64>,
    /// Bits per second.
    pub bandwidth: Option<u64>,
    /// How many channels the sound has.
    pub channels: Option<u32>,
    /// A language tag such as `en` or `pt-BR`.
    pub language: Option<String>,
    /// What the manifest calls the files. [`Fetched::container`] is read
    /// from the files themselves.
    pub container: Container,
    /// About how many bytes the track has: the size the manifest gives, or
    /// its bandwidth over its duration.
    pub estimated_bytes: Option<u64>,
}

/// What a track holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackKind {
    /// Pictures, with or without sound beside them.
    Video,
    /// Sound.
    Audio,
}

/// Fetches the manifest at `request.url` and says which tracks it has.
///
/// # Errors
///
/// [`StreamError::Drm`] when everything in it is protected,
/// [`StreamError::Expired`] when the server refuses with 401, 403 or 410,
/// and the errors of fetching and reading a manifest. For these a manifest
/// counts as a playlist, and has the same limits.
pub async fn plan(
    net: &Net,
    request: &StreamRequest,
    limits: &Limits,
) -> Result<DashPlan, StreamError> {
    let sender = Sender::new(net, request)?;
    let answer = playlist::read(&sender, &request.url, limits).await?;
    let limits = limits.clone();
    aside(move |wanted| {
        let url = answer.url.clone();
        let manifest = parse(answer, &limits)?;
        wanted.check()?;
        tracks::plan(&manifest, url, wanted)
    })
    .await
}

/// Downloads every piece of the track with the id `track` into `folder` and
/// returns the files in playback order.
///
/// Folder, resuming, [`StreamRequest::identity`], limits, progress and
/// cancelling are those of [`crate::fetch`]. The identity stands for the
/// whole stream; the track is added to it, so one text serves all tracks of
/// a stream. Each needs a folder of its own.
///
/// - The pieces of several periods come one after the other, and the first
///   of each later period is in [`Fetched::discontinuities`]. Of a file that
///   several periods use, each brings only what plays in it.
/// - A file with an index in front (`SegmentBase`) is fetched in the pieces
///   the index lists, and the index itself is left out. When the index
///   cannot be used, the file is fetched whole, as one segment without an
///   initialization section. Only when the index did not come for a reason
///   that may pass, and `folder` holds pieces of the file from an earlier
///   fetch, is that an error: they would be lost.
/// - Where the manifest gives no number of segments, only a duration for
///   them, the last one may be listed and not exist. A 404 for that one, and
///   no other, is the end of the stream.
///
/// # Errors
///
/// Those of [`crate::fetch`], and:
///
/// - [`StreamError::Manifest`] when the manifest cannot be read.
/// - [`StreamError::Track`] when `track` is not one [`plan`] would offer.
///   The text says why.
/// - [`StreamError::Index`] when the index of a file did not come after all
///   retries, and the whole file is no way out: see above.
/// - [`StreamError::PieceLink`] when a segment has a link that cannot be
///   used. The whole list is looked at before the first piece is asked for.
/// - [`StreamError::Unsupported`] when the periods have different
///   initialization sections, are a complete file each, or use the same part
///   of a file in a way that does not say what each of them plays.
pub async fn fetch(
    net: &Net,
    request: &StreamRequest,
    track: &str,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Fetched, StreamError> {
    let sender = Sender::new(net, request)?;
    let layout = tokio::select! {
        biased;
        () = options.cancel.cancelled() => return Err(StreamError::Cancelled),
        layout = read_manifest(&sender, request, track, folder, options) => layout?,
    };
    download(sender, layout, folder, options).await
}

/// Fetches the manifest and lists the pieces of a track.
async fn read_manifest(
    sender: &Sender,
    request: &StreamRequest,
    track: &str,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Layout, StreamError> {
    let answer = playlist::read(sender, &request.url, &options.limits).await?;
    let (limits, id) = (options.limits.clone(), track.to_owned());
    let whole = aside(move |wanted| {
        let manifest = parse(answer, &limits)?;
        wanted.check()?;
        let parts = tracks::select(&manifest, &id)?;
        layout::sections(&parts, manifest.duration, &limits, wanted)
    })
    .await?;

    let mut sections = Vec::with_capacity(whole.len());
    let mut room = Room::new(&options.limits);
    let mut listed = 0;
    let mut unreached = None;
    for section in whole {
        let first = PieceId::Segment(listed);
        let index = match &section.file {
            Some(file) => index::read(sender, file, first, options).await?,
            None => Index::None,
        };
        let index = match index {
            Index::Read(index) => index,
            other => {
                if let Index::Unreached(error) = other {
                    unreached = unreached.or(Some(error));
                }
                listed += section.len();
                sections.push(section);
                continue;
            }
        };
        let (section, counted) = aside(move |wanted| {
            let section = layout::cut(section, &index, &mut room, wanted)?;
            Ok((section, room))
        })
        .await?;
        listed += section.len();
        sections.push(section);
        room = counted;
    }

    let (limits, id) = (options.limits.clone(), track.to_owned());
    // An empty text says nothing about the stream.
    let stream = request.identity.clone().filter(|text| !text.is_empty());
    let folder = folder.to_owned();
    aside(move |_| {
        let layout = layout::layout(sections, &limits, stream.as_deref(), &id);
        let Some(error) = unreached else {
            return layout;
        };
        match layout {
            // The files would do whole, and nothing is lost by that.
            Ok(layout) if !holds_others(&folder, &layout.pieces)? => Ok(layout),
            // Whole files cannot be joined, but their pieces could be.
            Ok(_) | Err(StreamError::Unsupported(_)) => Err(error),
            Err(other) => Err(other),
        }
    })
    .await
}

fn parse(answer: Answer, limits: &Limits) -> Result<Manifest, StreamError> {
    let url = answer.url.clone();
    let text = answer.into_manifest(limits)?;
    let parser_limits = allmedia_dash::Limits {
        max_segments: limits.max_segments,
        max_resolved_bytes: limits.max_resolved_bytes,
        ..allmedia_dash::Limits::default()
    };
    allmedia_dash::parse_or_refusal(&text, &url, &parser_limits).map_err(|refusal| {
        // DRM is told as such, also where the rest cannot be read.
        if let Protection::Drm(system) = &refusal.protection {
            return StreamError::drm(system);
        }
        match refusal.error {
            DashError::TooManySegments { limit } => StreamError::TooManySegments { limit },
            DashError::LinksTooLarge { limit } => StreamError::LinksTooLarge { limit },
            other => StreamError::Manifest(other),
        }
    })
}
