//! Planning: what is behind a playlist link.

use allmedia_hls::{MasterPlaylist, MediaType, Playlist, Protection};
use allmedia_net::Net;
use url::Url;

use crate::{Limits, StreamError, StreamRequest, playlist, request::Sender};

/// What a playlist link leads to.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// A master playlist: the same content at several qualities. Pick a
    /// variant (and an audio track, if the audio is separate) and fetch its
    /// link.
    Master(MasterPlan),
    /// A media playlist: the link can be fetched as it is.
    Media(MediaPlan),
}

/// A master playlist as plain data.
#[derive(Debug, Clone, PartialEq)]
pub struct MasterPlan {
    /// Where the playlist came from, after redirects.
    pub url: Url,
    /// The qualities, in the order the playlist lists them.
    pub variants: Vec<Variant>,
    /// The audio tracks that are streams of their own or alternatives to
    /// choose from, in the order the playlist lists them.
    pub audio: Vec<AudioTrack>,
}

/// A media playlist, as far as a plan looks at it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaPlan {
    /// Where the playlist came from, after redirects.
    pub url: Url,
    /// The segments need an initialization section (`EXT-X-MAP`), which
    /// makes them fragmented MP4. Without one, a stream with a picture is a
    /// transport stream, and sound alone can also be bare AAC or MP3 frames.
    pub has_init: bool,
    /// The segments are named as bare sound: `.aac`, `.mp3`, `.ac3` or `.ec3`.
    /// With neither this nor an initialization section they are transport
    /// streams, as good as always.
    pub is_bare_sound: bool,
    /// The playlist still grows: a stream that is being broadcast. A fetch
    /// refuses it with [`StreamError::Live`].
    pub is_live: bool,
}

/// One quality of a stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    /// The variant's media playlist, as an absolute link.
    pub url: Url,
    /// Peak bits per second.
    pub bandwidth: Option<u64>,
    /// Average bits per second.
    pub average_bandwidth: Option<u64>,
    /// The picture size. `None` for an audio-only variant, and when the
    /// playlist does not say.
    pub resolution: Option<Resolution>,
    /// Frames per second.
    pub frame_rate: Option<f64>,
    /// The codecs, as the playlist writes them: `["avc1.64001f",
    /// "mp4a.40.2"]`.
    pub codecs: Vec<String>,
    /// The group of [`AudioTrack`]s that goes with this variant. `None`
    /// means its audio is in its own segments.
    pub audio_group: Option<String>,
}

/// A picture size in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Resolution {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// An audio track of a master playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioTrack {
    /// The group the track belongs to: see [`Variant::audio_group`].
    pub group: String,
    /// The track's media playlist, as an absolute link. `None` means the
    /// track is inside the segments of the variants that name its group.
    pub url: Option<Url>,
    /// A language tag such as `en` or `pt-BR`.
    pub language: Option<String>,
    /// The name the playlist gives the track, for people.
    pub name: Option<String>,
    /// The track to play when the user has no preference.
    pub default: bool,
    /// How many channels the track has.
    pub channels: Option<u32>,
}

/// Fetches the playlist at `request.url` and says what it is.
///
/// A master playlist comes back as its variants and audio tracks, every
/// link absolute. Relative links are resolved against the playlist's
/// address after redirects. Of a media playlist only the kind of its segments
/// is told; [`fetch`](crate::fetch) reads it again.
///
/// # Errors
///
/// [`StreamError::Drm`] when the playlist says a DRM system holds the keys,
/// [`StreamError::Expired`] when the server refuses with 401, 403 or 410,
/// and the errors of fetching and reading a playlist.
pub async fn plan(
    net: &Net,
    request: &StreamRequest,
    limits: &Limits,
) -> Result<Plan, StreamError> {
    let sender = Sender::new(net, request)?;
    let loaded = playlist::load(&sender, &request.url, limits).await?;
    if let Protection::Drm(system) = loaded.playlist.protection() {
        return Err(StreamError::drm(&system));
    }
    Ok(match loaded.playlist {
        Playlist::Master(master) => Plan::Master(master_plan(master, loaded.url)),
        Playlist::Media(media) => Plan::Media(MediaPlan {
            url: loaded.url,
            is_live: media.is_live(),
            has_init: media.segments.iter().any(|segment| segment.map.is_some()),
            is_bare_sound: (media.segments.first())
                .is_some_and(|segment| is_bare_sound(&segment.uri)),
        }),
    })
}

/// Whether a segment's name is that of sound without a container.
fn is_bare_sound(segment: &Url) -> bool {
    let name = segment.path().rsplit('/').next().unwrap_or_default();
    let ext = name.rsplit_once('.').map(|(_, ext)| ext);
    ext.is_some_and(|ext| {
        let bare = ["aac", "mp3", "ac3", "ec3"];
        bare.iter().any(|bare| ext.eq_ignore_ascii_case(bare))
    })
}

/// Takes the playlist apart instead of copying it, so its links are not in
/// memory twice.
fn master_plan(master: MasterPlaylist, url: Url) -> MasterPlan {
    let variants = master
        .variants
        .into_iter()
        .map(|variant| Variant {
            url: variant.uri,
            bandwidth: variant.bandwidth,
            average_bandwidth: variant.average_bandwidth,
            resolution: variant.resolution.map(|size| Resolution {
                width: size.width,
                height: size.height,
            }),
            frame_rate: variant.frame_rate,
            codecs: variant.codecs,
            audio_group: variant.audio,
        })
        .collect();
    let audio = master
        .renditions
        .into_iter()
        .filter(|rendition| rendition.kind == MediaType::Audio)
        .map(|rendition| AudioTrack {
            channels: rendition.channel_count(),
            group: rendition.group_id,
            url: rendition.uri,
            language: rendition.language,
            name: rendition.name,
            default: rendition.default,
        })
        .collect();
    MasterPlan {
        url,
        variants,
        audio,
    }
}
