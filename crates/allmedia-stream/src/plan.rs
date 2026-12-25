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
/// address after redirects. A media playlist comes back as just that; it is
/// not looked at further, and [`fetch`](crate::fetch) reads it again.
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
        return Err(StreamError::Drm {
            system: system.to_string(),
        });
    }
    Ok(match loaded.playlist {
        Playlist::Master(master) => Plan::Master(master_plan(&master, loaded.url)),
        Playlist::Media(_) => Plan::Media(MediaPlan { url: loaded.url }),
    })
}

fn master_plan(master: &MasterPlaylist, url: Url) -> MasterPlan {
    let variants = master
        .variants
        .iter()
        .map(|variant| Variant {
            url: variant.uri.clone(),
            bandwidth: variant.bandwidth,
            average_bandwidth: variant.average_bandwidth,
            resolution: variant.resolution.map(|size| Resolution {
                width: size.width,
                height: size.height,
            }),
            frame_rate: variant.frame_rate,
            codecs: variant.codecs.clone(),
            audio_group: variant.audio.clone(),
        })
        .collect();
    let audio = master
        .renditions
        .iter()
        .filter(|rendition| rendition.kind == MediaType::Audio)
        .map(|rendition| AudioTrack {
            group: rendition.group_id.clone(),
            url: rendition.uri.clone(),
            language: rendition.language.clone(),
            name: rendition.name.clone(),
            default: rendition.default,
            channels: rendition.channel_count(),
        })
        .collect();
    MasterPlan {
        url,
        variants,
        audio,
    }
}
