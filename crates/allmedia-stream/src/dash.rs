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

use std::{fmt, path::Path, sync::Arc, time::Duration};

use allmedia_dash::{DashError, Manifest, Protection};
use allmedia_net::Net;
use url::Url;

use crate::{
    Container, FetchOptions, Fetched, Held, Limits, PieceId, Resolution, StreamError,
    StreamRequest,
    aside::aside,
    fetch::{download, holds_others},
    pieces::Layout,
    playlist::{self, Answer},
    request::Sender,
    same::compare,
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
    /// How many periods the stream is cut into.
    pub periods: usize,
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

/// A manifest that has been read.
///
/// Pictures and sound are tracks of one manifest. When both are fetched with
/// the same copy of it ([`fetch_from`]), it is asked for once, and the two
/// cannot disagree about what the stream is: a server may put other adverts
/// into every answer. Clones share the copy.
#[derive(Clone)]
pub struct DashManifest {
    url: Url,
    manifest: Arc<Manifest>,
    bytes: u64,
}

impl DashManifest {
    /// Fetches and reads the manifest at `request.url`.
    ///
    /// # Errors
    ///
    /// [`StreamError::Expired`] when the server refuses with 401, 403 or 410,
    /// and the errors of fetching and reading a manifest.
    pub async fn read(
        net: &Net,
        request: &StreamRequest,
        limits: &Limits,
    ) -> Result<Self, StreamError> {
        Self::read_from(&Sender::new(net, request)?, request, limits).await
    }

    /// The same as [`DashManifest::read`] as a part of a download: with the
    /// limits, the connections and the speed limit of `options`.
    ///
    /// # Errors
    ///
    /// Those of [`DashManifest::read`].
    pub async fn read_with(
        net: &Net,
        request: &StreamRequest,
        options: &FetchOptions,
    ) -> Result<Self, StreamError> {
        let sender = Sender::new(net, request)?;
        Self::read_metered(&sender, request, options).await
    }

    async fn read_metered(
        sender: &Sender,
        request: &StreamRequest,
        options: &FetchOptions,
    ) -> Result<Self, StreamError> {
        let read = Self::read_from(sender, request, &options.limits);
        options.metered(read, |manifest| manifest.bytes).await
    }

    async fn read_from(
        sender: &Sender,
        request: &StreamRequest,
        limits: &Limits,
    ) -> Result<Self, StreamError> {
        let answer = playlist::read(sender, &request.url, limits).await?;
        let limits = limits.clone();
        aside(move |_| {
            let (url, bytes) = (answer.url.clone(), answer.bytes());
            let manifest = Arc::new(parse(answer, &limits)?);
            Ok(Self {
                url,
                manifest,
                bytes,
            })
        })
        .await
    }

    /// Says which tracks it has. See [`plan`].
    ///
    /// # Errors
    ///
    /// [`StreamError::Drm`] when everything in it is protected.
    pub async fn plan(&self) -> Result<DashPlan, StreamError> {
        let Self { url, manifest, .. } = self.clone();
        aside(move |wanted| tracks::plan(&manifest, url, wanted)).await
    }

    /// Whether [`fetch_from`] would take the track with the id `track`, as
    /// far as the manifest alone tells.
    ///
    /// # Errors
    ///
    /// Why it would not: [`StreamError::Drm`], [`StreamError::Live`] or
    /// [`StreamError::Track`].
    pub fn check(&self, track: &str) -> Result<(), StreamError> {
        tracks::select(&self.manifest, track).map(drop)
    }
}

/// Leaves out the links, which can be secrets.
impl fmt::Debug for DashManifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DashManifest")
            .field("periods", &self.manifest.periods.len())
            .finish_non_exhaustive()
    }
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
    let manifest = DashManifest::read(net, request, limits).await?;
    manifest.plan().await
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
///   [`Fetched::periods`] says when each period plays, so that the times in
///   the pieces of two tracks can be told to belong together.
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
    let manifest = tokio::select! {
        biased;
        () = options.cancel.cancelled() => return Err(StreamError::Cancelled),
        read = DashManifest::read_metered(&sender, request, options) => read?,
    };
    fetch_with(sender, request, &manifest, track, folder, options).await
}

/// The same as [`fetch`], from a manifest that has been read already.
///
/// `request` is the one the manifest was read with, or one with the same link
/// and headers. Its headers go where [`StreamRequest`] says. The
/// links of the pieces are those in the manifest: after
/// [`StreamError::Expired`] it has to be read again.
///
/// # Errors
///
/// Those of [`fetch`], but for the ones about getting the manifest.
pub async fn fetch_from(
    net: &Net,
    request: &StreamRequest,
    manifest: &DashManifest,
    track: &str,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Fetched, StreamError> {
    let sender = Sender::new(net, request)?;
    fetch_with(sender, request, manifest, track, folder, options).await
}

/// Looks whether the pieces that an earlier fetch of a track left in `folder`
/// are pieces of the track with the id `track` in `manifest`: what
/// [`crate::holds`] does for a playlist. `request` is the one the manifest was
/// read with, and has the [`identity`](StreamRequest::identity) of that fetch.
///
/// # Errors
///
/// Those of [`fetch_from`]. Of the pieces nothing is tried again.
pub async fn holds(
    net: &Net,
    request: &StreamRequest,
    manifest: &DashManifest,
    track: &str,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Held, StreamError> {
    let sender = Sender::new(net, request)?;
    let layout = list_pieces(&sender, request, manifest, track, folder, options).await?;
    compare(&sender, layout, folder, options).await
}

async fn fetch_with(
    sender: Sender,
    request: &StreamRequest,
    manifest: &DashManifest,
    track: &str,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Fetched, StreamError> {
    let layout = tokio::select! {
        biased;
        () = options.cancel.cancelled() => return Err(StreamError::Cancelled),
        layout = list_pieces(&sender, request, manifest, track, folder, options) => layout?,
    };
    download(sender, layout, folder, options).await
}

/// Lists the pieces of a track.
async fn list_pieces(
    sender: &Sender,
    request: &StreamRequest,
    manifest: &DashManifest,
    track: &str,
    folder: &Path,
    options: &FetchOptions,
) -> Result<Layout, StreamError> {
    let (limits, id) = (options.limits.clone(), track.to_owned());
    let manifest = Arc::clone(&manifest.manifest);
    let (whole, bandwidth) = aside(move |wanted| {
        let parts = tracks::select(&manifest, &id)?;
        // The track is one encoding, but nothing keeps its periods from having
        // a rate each.
        let rates = parts.iter().map(|part| part.representation.bandwidth);
        let bandwidth = rates.max().flatten();
        let sections = layout::sections(&parts, manifest.duration, &limits, wanted)?;
        Ok((sections, bandwidth))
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
        let layout = layout.map(|layout| Layout {
            bandwidth,
            ..layout
        });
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
