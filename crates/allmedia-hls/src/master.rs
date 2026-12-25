//! Master playlists: the qualities of a stream and their alternative audio,
//! video and subtitle tracks.

use url::Url;

use crate::attributes::Resolution;
use crate::key::{Key, Protection};

/// A master playlist: a list of variants (the same content at different
/// qualities) and the renditions they share.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct MasterPlaylist {
    /// `EXT-X-VERSION`, when given.
    pub version: Option<u32>,
    /// `EXT-X-INDEPENDENT-SEGMENTS` is present: every segment of every
    /// variant can be decoded on its own.
    pub independent_segments: bool,
    /// The variants, in the order written (`EXT-X-STREAM-INF`).
    pub variants: Vec<Variant>,
    /// Variants that hold only key frames, for seeking previews
    /// (`EXT-X-I-FRAME-STREAM-INF`). They are not playable streams. One
    /// without a link that resolves is left out.
    pub iframe_variants: Vec<IFrameVariant>,
    /// Alternative tracks (`EXT-X-MEDIA`), in the order written. One
    /// without `TYPE` or `GROUP-ID` belongs to no group and is left out.
    pub renditions: Vec<Rendition>,
    /// Keys announced for the whole presentation (`EXT-X-SESSION-KEY`). One
    /// that cannot be read is left out: the media playlists state their
    /// keys again.
    pub session_keys: Vec<Key>,
}

/// One quality of the stream (`EXT-X-STREAM-INF` and the link after it).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Variant {
    /// The variant's media playlist, resolved against the master playlist's
    /// URL.
    pub uri: Url,
    /// `BANDWIDTH`: peak bits per second. Every well-formed playlist has it.
    pub bandwidth: Option<u64>,
    /// `AVERAGE-BANDWIDTH`: average bits per second.
    pub average_bandwidth: Option<u64>,
    /// `RESOLUTION`: the picture size. Absent for audio-only variants.
    pub resolution: Option<Resolution>,
    /// `FRAME-RATE`: frames per second.
    pub frame_rate: Option<f64>,
    /// `CODECS`, split at its commas: `["avc1.64001f", "mp4a.40.2"]`.
    pub codecs: Vec<String>,
    /// `AUDIO`: the group of audio renditions that goes with this variant.
    pub audio: Option<String>,
    /// `VIDEO`: the group of video renditions (other camera angles).
    pub video: Option<String>,
    /// `SUBTITLES`: the group of subtitle renditions.
    pub subtitles: Option<String>,
    /// `CLOSED-CAPTIONS`: the group of closed-caption renditions. `None`
    /// also when the playlist says `NONE`.
    pub closed_captions: Option<String>,
}

/// A key-frames-only variant (`EXT-X-I-FRAME-STREAM-INF`).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct IFrameVariant {
    /// The I-frame media playlist, resolved against the master playlist's
    /// URL.
    pub uri: Url,
    /// `BANDWIDTH`: peak bits per second.
    pub bandwidth: Option<u64>,
    /// `AVERAGE-BANDWIDTH`: average bits per second.
    pub average_bandwidth: Option<u64>,
    /// `RESOLUTION`: the picture size.
    pub resolution: Option<Resolution>,
    /// `CODECS`, split at its commas.
    pub codecs: Vec<String>,
    /// `VIDEO`: the group of video renditions.
    pub video: Option<String>,
}

/// What a rendition carries (the `TYPE` of an `EXT-X-MEDIA`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MediaType {
    /// `AUDIO`
    Audio,
    /// `VIDEO`
    Video,
    /// `SUBTITLES`
    Subtitles,
    /// `CLOSED-CAPTIONS`: captions carried inside the video segments.
    ClosedCaptions,
    /// A type this crate does not know, as written.
    Other(String),
}

impl MediaType {
    pub(crate) fn from_text(text: &str) -> Self {
        match text {
            "AUDIO" => Self::Audio,
            "VIDEO" => Self::Video,
            "SUBTITLES" => Self::Subtitles,
            "CLOSED-CAPTIONS" => Self::ClosedCaptions,
            other => Self::Other(other.to_owned()),
        }
    }
}

/// An alternative track (`EXT-X-MEDIA`): a language, a commentary, a camera
/// angle, a set of subtitles.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Rendition {
    /// `TYPE`
    pub kind: MediaType,
    /// `GROUP-ID`: the group variants refer to.
    pub group_id: String,
    /// `NAME`: a description for people. Every well-formed playlist has it.
    pub name: Option<String>,
    /// `LANGUAGE`: a language tag such as `en` or `pt-BR`.
    pub language: Option<String>,
    /// `DEFAULT=YES`: play this one when the user has no preference.
    pub default: bool,
    /// `AUTOSELECT=YES`: may be chosen to match the user's language.
    pub autoselect: bool,
    /// `FORCED=YES`: subtitles that are essential to follow the content.
    pub forced: bool,
    /// `CHANNELS`, as written: `"2"`, `"6"`, `"16/JOC"`.
    pub channels: Option<String>,
    /// The rendition's media playlist, resolved. `None` means the track is
    /// part of the variant's own segments.
    pub uri: Option<Url>,
    /// `INSTREAM-ID`: which caption channel inside the video (`CC1`,
    /// `SERVICE3`).
    pub instream_id: Option<String>,
}

impl Rendition {
    /// The number of audio channels: the first part of `CHANNELS`.
    pub fn channel_count(&self) -> Option<u32> {
        let count = self.channels.as_deref()?.split('/').next()?;
        count.trim().parse().ok()
    }
}

/// The renditions that go with one variant, by kind. Made by
/// [`MasterPlaylist::renditions_for`].
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct VariantRenditions<'a> {
    /// The audio tracks of the variant's `AUDIO` group.
    pub audio: Vec<&'a Rendition>,
    /// The video tracks of the variant's `VIDEO` group.
    pub video: Vec<&'a Rendition>,
    /// The subtitle tracks of the variant's `SUBTITLES` group.
    pub subtitles: Vec<&'a Rendition>,
    /// The caption channels of the variant's `CLOSED-CAPTIONS` group.
    pub closed_captions: Vec<&'a Rendition>,
}

impl MasterPlaylist {
    /// The renditions of one kind in one group, in the order written.
    pub fn group<'a>(
        &'a self,
        kind: &MediaType,
        group_id: &str,
    ) -> impl Iterator<Item = &'a Rendition> {
        self.renditions
            .iter()
            .filter(move |rendition| rendition.kind == *kind && rendition.group_id == group_id)
    }

    /// Joins a variant with the renditions of the groups it names.
    ///
    /// A kind the variant names no group for comes back empty, and so does a
    /// group no rendition belongs to.
    pub fn renditions_for(&self, variant: &Variant) -> VariantRenditions<'_> {
        let members = |kind: MediaType, group_id: &Option<String>| -> Vec<&Rendition> {
            match group_id {
                Some(group_id) => self.group(&kind, group_id).collect(),
                None => Vec::new(),
            }
        };
        VariantRenditions {
            audio: members(MediaType::Audio, &variant.audio),
            video: members(MediaType::Video, &variant.video),
            subtitles: members(MediaType::Subtitles, &variant.subtitles),
            closed_captions: members(MediaType::ClosedCaptions, &variant.closed_captions),
        }
    }

    /// What the session keys say about the presentation: DRM if one of them
    /// belongs to a DRM system, else AES-128 if one is an ordinary key, else
    /// clear.
    ///
    /// Session keys are optional. `Clear` here means only that the master
    /// playlist announces nothing; each media playlist has the final word
    /// (see [`MediaPlaylist::protection`]).
    ///
    /// [`MediaPlaylist::protection`]: crate::MediaPlaylist::protection
    pub fn protection(&self) -> Protection {
        self.session_keys
            .iter()
            .fold(Protection::Clear, |found, key| found.or(key.protection()))
    }
}
