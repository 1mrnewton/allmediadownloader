//! A stream manifest as a list of formats: one for each quality and each
//! sound track, so that a stream is chosen from like any other media.
//!
//! [`read`] fetches a manifest and gives back everything it offers.
//! [`hls_formats`] and [`dash_formats`] do the pure part, for a caller that
//! has the parsed manifest already.
//!
//! ```
//! use allmedia_extract::{Url, manifest::hls_formats};
//!
//! let text = "#EXTM3U\n\
//!     #EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720\n\
//!     720p/index.m3u8\n";
//! let link = Url::parse("https://media.example/show/master.m3u8")?;
//! let playlist = allmedia_hls::parse(text, &link)?;
//! let formats = hls_formats(playlist.as_master().ok_or("a media playlist")?);
//!
//! assert_eq!(formats[0].id, "hls-720p-2500");
//! assert_eq!(formats[0].url.path(), "/show/720p/index.m3u8");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # What a format says
//!
//! - **Where it is.** An HLS format's `url` is its own playlist. DASH
//!   formats share the manifest's link, and [`Format::track`] is the id of
//!   the `Representation`.
//! - **Its id** comes from what the manifest says about it and never from a
//!   link, because links are signed anew each time. HLS:
//!   `hls-<short side>p-<kbps>`, and `hls-audio-<language or name>` for a
//!   sound track. DASH: `dash-<representation id>`. Equal ids get `-2`, `-3`
//!   in the order of the manifest.
//! - **Its size** is there only when the manifest states it. Otherwise
//!   [`Format::estimated_size`] works one out from the bitrate.
//! - **`ext`** is the container that comes out as far as a manifest can tell:
//!   `mp4` for video, whatever its segments are, `m4a` for sound, `mp3` for
//!   MP3, `webm` for WebM. Whoever makes the file may know better.
//! - **Whether it is sound.** Segments that are named as sound without a
//!   container (`.aac`, `.mp3`) are taken for that where nothing else is said.
//!   Nothing is fetched of them to find out, so it is a guess, and
//!   [`is_sound_by_name`] tells it from what a playlist states.
//! - **Its note** is the name the manifest gives it. A video without sound in
//!   it says [`NO_SOUND`]; a sound track says its channels when they are
//!   stated. Sound tracks that would still look the same say what tells them
//!   apart: their codecs, or else the ids of their groups.
//!
//! Formats are listed worst to best, video before sound. Of two that are the
//! same in every way, the one the manifest names first comes last, because
//! the selector takes the last of equals.
//!
//! # What is left out
//!
//! - **Anything under DRM.** With nothing else to offer, [`read`] ends in
//!   [`ExtractError::Drm`]. So it does when every picture of a DASH manifest
//!   is protected and only its sound is not.
//! - **Subtitle and caption tracks.** They are neither video nor sound and
//!   have no place in a list of formats.
//! - Key-frame streams for seeking, other camera angles, and encodings that
//!   only add to another one.
//! - A DASH representation that cannot be told by its id: one without an id,
//!   one that shares its id with another in the same period, one that is not
//!   in every period, and one whose id is video in one period and sound in
//!   another.
//! - Everything past the best [`MAX_FORMATS`] of one manifest.
//!
//! Text from a manifest that is shown to people is cut to 64 characters and
//! has no control characters.

mod dash;
mod hls;
mod servers;
mod sound;

use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

use allmedia_hls::{MediaPlaylist, PackedAudio, Playlist};
use allmedia_net::shown;
use allmedia_types::{Format, FormatKind};
use tracing::debug;
use url::Url;

use crate::{ExtractCx, ExtractError, drm, util::new_format};

pub use dash::dash_formats;
pub use hls::hls_formats;
pub use servers::{Down, Servers};

use servers::What;

/// The most formats taken from one manifest. A real one has a few dozen at
/// most.
pub const MAX_FORMATS: usize = 200;

/// In the note of a video that has no sound in it, so that nobody takes a
/// silent file without knowing. Mostly the sound is a track of its own, in the
/// same list. The words are the same for every site.
pub const NO_SOUND: &str = "no sound";

/// [`NO_SOUND`] as the note of a format of this kind, or nothing.
pub fn no_sound(kind: FormatKind) -> Option<String> {
    (!kind.has_audio()).then(|| NO_SOUND.to_owned())
}

/// The longest a name, a language or an id made from one may be, in
/// characters.
const MAX_TEXT: usize = 64;

/// The longest a recording may be, in milliseconds: 31 days. What claims to be
/// longer is broken or hostile, and says nothing about its length.
const MAX_DURATION_MS: u64 = 31 * 24 * 60 * 60 * 1000;

/// What a manifest offers.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Offer {
    /// Never empty. Their requests need the headers the manifest was read
    /// with; the caller puts those in `MediaInfo::http_headers`.
    pub formats: Vec<Format>,
    /// How long the stream is. `None` for a live one, and for one that claims
    /// a length no recording has.
    pub duration_ms: Option<u64>,
    /// The stream is still going on.
    pub is_live: bool,
}

impl Offer {
    /// Whether `url`, which this was read from, is the link of its only
    /// quality and not of a manifest that lists it.
    pub(crate) fn is_one_quality(&self, url: &Url) -> bool {
        matches!(self.formats.as_slice(), [only] if only.url == *url && only.track.is_none())
    }
}

/// Fetches the HLS playlist or DASH manifest at `url` and lists what it
/// offers. Which of the two it is, its content decides.
///
/// Takes one request, and one more for an HLS master playlist: the playlist
/// of its first variant. A master need not announce its keys, and does not
/// say how long the stream is or whether it is live. If that second request
/// fails, the formats are offered all the same.
///
/// A link to an HLS media playlist, which has one quality, gives one format
/// with the id `hls`. It is a video with sound, unless the segments are named
/// as sound.
///
/// # Errors
///
/// - [`ExtractError::Net`] when the manifest could not be fetched;
/// - [`ExtractError::Drm`] when all it offers is protected, or every picture;
/// - [`ExtractError::NoMedia`] when what came is no manifest, or one without
///   video and sound;
/// - [`ExtractError::Parse`] when it is a broken manifest.
pub async fn read(
    cx: &ExtractCx,
    url: &Url,
    headers: &[(String, String)],
) -> Result<Offer, ExtractError> {
    read_with(cx, url, headers, &mut Servers::default()).await
}

/// [`read`] for one of the videos of a post. `servers` keeps what is known of
/// their servers from one to the next: one that fails is not asked for each of
/// them as patiently as for the first. Whether it
/// [is down](Servers::why_down) is for the caller to look at before.
pub async fn read_with(
    cx: &ExtractCx,
    url: &Url,
    headers: &[(String, String)],
    servers: &mut Servers,
) -> Result<Offer, ExtractError> {
    read_once(cx, url, headers, &mut Seen::default(), servers).await
}

/// What the playlists read for one page turned out to be, by the links they
/// were asked for under. All of them are asked for with the same headers.
#[derive(Default)]
pub(crate) struct Seen(HashMap<Url, Known>);

#[derive(Clone, Copy)]
enum Known {
    /// Under DRM.
    Protected,
    /// A media playlist, which is one quality, and the sound that its segments
    /// are if they are nothing else.
    Quality(Length, Option<PackedAudio>),
    /// Not to be had, or something that says neither.
    Nothing,
}

/// How long a stream is, and whether it is still going on.
#[derive(Debug, Clone, Copy)]
struct Length {
    duration_ms: Option<u64>,
    is_live: bool,
}

/// [`read`] for one of several manifests. A playlist in `seen` is not asked
/// for again: a page may name a master and its first variant, in any order.
pub(crate) async fn read_once(
    cx: &ExtractCx,
    url: &Url,
    headers: &[(String, String)],
    seen: &mut Seen,
    servers: &mut Servers,
) -> Result<Offer, ExtractError> {
    match seen.0.get(url) {
        Some(Known::Protected) => return Err(ExtractError::Drm),
        Some(Known::Quality(length, sound)) => return Ok(one_quality(url, *length, *sound)),
        Some(Known::Nothing) | None => {}
    }
    let offer = match servers.get_text(cx, url, headers, What::Manifest).await {
        Ok((base, text)) => {
            let reply = (&base, text.as_str());
            read_text(cx, url, reply, headers, seen, servers).await
        }
        Err(error) => Err(error),
    };
    let known = match &offer {
        Err(ExtractError::Drm) => Known::Protected,
        Ok(offer) if offer.is_one_quality(url) => {
            let length = Length {
                duration_ms: offer.duration_ms,
                is_live: offer.is_live,
            };
            Known::Quality(length, packed_in(&offer.formats[0]))
        }
        _ => Known::Nothing,
    };
    seen.0.insert(url.clone(), known);
    offer
}

/// [`read`] for a manifest that is here already: it was asked for at `url`,
/// and the reply is the link it came from after redirects, and its text.
pub(crate) async fn read_text(
    cx: &ExtractCx,
    url: &Url,
    (base, text): (&Url, &str),
    headers: &[(String, String)],
    seen: &mut Seen,
    servers: &mut Servers,
) -> Result<Offer, ExtractError> {
    let offer = if drm::is_hls(text) {
        match allmedia_hls::parse(text, base) {
            Ok(Playlist::Master(master)) => {
                master_offer(cx, &master, headers, seen, servers).await?
            }
            Ok(Playlist::Media(media)) => media_offer(url, &media)?,
            Err(error) => return Err(refused("hls", text, base, &error)),
        }
    } else if drm::is_dash(text) {
        match allmedia_dash::parse(text, base) {
            Ok(manifest) => dash_offer(url, &manifest)?,
            Err(error) => return Err(refused("dash", text, base, &error)),
        }
    } else {
        return Err(ExtractError::NoMedia(url.clone()));
    };
    if offer.formats.is_empty() {
        return Err(ExtractError::NoMedia(url.clone()));
    }
    Ok(offer)
}

/// The error for a manifest its parser refuses. It may be cut off or broken
/// and still name a DRM system, which says more.
fn refused(
    kind: &'static str,
    text: &str,
    base: &Url,
    error: &dyn std::error::Error,
) -> ExtractError {
    match drm::system_in_broken(text, base) {
        Some(system) => {
            debug!(url = %shown(base), %system, "protected stream");
            ExtractError::Drm
        }
        None => ExtractError::parse(kind, error.to_string()),
    }
}

async fn master_offer(
    cx: &ExtractCx,
    master: &allmedia_hls::MasterPlaylist,
    headers: &[(String, String)],
    seen: &mut Seen,
    servers: &mut Servers,
) -> Result<Offer, ExtractError> {
    if master.protection().is_drm() {
        return Err(ExtractError::Drm);
    }
    let mut offer = Offer {
        formats: hls_formats(master),
        duration_ms: None,
        is_live: false,
    };
    let first = master
        .variants
        .iter()
        .map(|v| &v.uri)
        .find(|uri| is_web(uri));
    let Some(first) = first else {
        return Ok(offer);
    };
    let known = match seen.0.get(first) {
        Some(known) => *known,
        None if !servers.has_variants(first) => Known::Nothing,
        None => {
            let known = match servers.get_text(cx, first, headers, What::Variant).await {
                Ok((base, text)) => variant(&base, &text),
                Err(error) => {
                    debug!(url = %shown(first), %error, "first variant not read");
                    Known::Nothing
                }
            };
            seen.0.insert(first.clone(), known);
            known
        }
    };
    match known {
        Known::Protected => return Err(ExtractError::Drm),
        Known::Quality(length, sound) => {
            offer.duration_ms = length.duration_ms;
            offer.is_live = length.is_live;
            if let Some(sound) = sound {
                are_sound(&mut offer.formats, first, sound);
            }
        }
        Known::Nothing => {}
    }
    Ok(offer)
}

/// What the playlist of a variant says that its master does not.
fn variant(base: &Url, text: &str) -> Known {
    match allmedia_hls::parse(text, base) {
        // Whatever it turns out to be: a master in a variant's place can name
        // a DRM system too.
        Ok(playlist) if playlist.protection().is_drm() => Known::Protected,
        Ok(Playlist::Media(media)) => Known::Quality(length(&media), media.packed_audio()),
        Ok(Playlist::Master(_)) => Known::Nothing,
        Err(_) if drm::system_in_broken(text, base).is_some() => Known::Protected,
        Err(error) => {
            debug!(url = %shown(base), %error, "first variant not read");
            Known::Nothing
        }
    }
}

/// The offer of a media playlist found at `url`.
fn media_offer(url: &Url, media: &MediaPlaylist) -> Result<Offer, ExtractError> {
    if media.protection().is_drm() {
        return Err(ExtractError::Drm);
    }
    Ok(one_quality(url, length(media), media.packed_audio()))
}

fn length(media: &MediaPlaylist) -> Length {
    let seconds = media.total_duration();
    let known = !media.is_live() && seconds.is_finite();
    Length {
        // The cast stops at zero and at the largest number there is.
        duration_ms: known
            .then(|| (seconds * 1000.0).round() as u64)
            .and_then(real_duration),
        is_live: media.is_live(),
    }
}

fn one_quality(url: &Url, length: Length, sound: Option<PackedAudio>) -> Offer {
    let mut format = Format {
        protocol: allmedia_types::Protocol::Hls,
        ..new_format("hls", url.clone(), "mp4")
    };
    if let Some(sound) = sound {
        is_sound(&mut format, sound);
    }
    Offer {
        formats: vec![format],
        duration_ms: length.duration_ms,
        is_live: length.is_live,
    }
}

/// The codecs of sound without a container, as a manifest would write them.
const PACKED: [(PackedAudio, &str); 4] = [
    (PackedAudio::Aac, "aac"),
    (PackedAudio::Mp3, "mp3"),
    (PackedAudio::Ac3, "ac-3"),
    (PackedAudio::Eac3, "ec-3"),
];

/// Whether only the names of its segments say that this format of an HLS stream
/// is sound alone. They can be wrong: what is in the segments counts, and that
/// may have a picture.
///
/// A playlist that states it does so with an audio rendition, or with the
/// names that codecs have there, such as `mp4a.40.2`, and not with these words.
pub fn is_sound_by_name(format: &Format) -> bool {
    format.protocol == allmedia_types::Protocol::Hls
        && format.kind == FormatKind::AudioOnly
        && packed_in(format).is_some()
}

/// Makes a format of which nothing was said one of this sound alone.
fn is_sound(format: &mut Format, sound: PackedAudio) {
    let codec = PACKED.iter().find(|(packed, _)| *packed == sound);
    format.kind = FormatKind::AudioOnly;
    format.acodec = codec.map(|(_, name)| (*name).to_owned());
    format.ext = sound_ext(format.acodec.as_deref()).to_owned();
}

/// What [`is_sound`] has made of a format, or of the only quality of a playlist.
fn packed_in(format: &Format) -> Option<PackedAudio> {
    let codec = format.acodec.as_deref()?;
    let mut all = PACKED.iter();
    all.find(|(_, name)| *name == codec)
        .map(|(sound, _)| *sound)
}

/// Puts right the formats of a master that says nothing of codecs, now that
/// the variant at `first` turned out to be this sound. The others are the same
/// at other bitrates, unless the master says of any of them that it has a
/// picture.
fn are_sound(formats: &mut [Format], first: &Url, sound: PackedAudio) {
    let has_picture = |f: &Format| f.vcodec.is_some() || f.width.or(f.height).is_some();
    let is_radio = !formats.iter().any(has_picture);
    let unsaid =
        |f: &&mut Format| f.kind == FormatKind::Muxed && !has_picture(f) && f.acodec.is_none();
    for format in formats.iter_mut().filter(unsaid) {
        if is_radio || format.url == *first {
            is_sound(format, sound);
        }
    }
    // Video before sound, as ever.
    formats.sort_by_key(|format| !format.kind.has_video());
}

/// The container that sound alone ends up in.
fn sound_ext(codec: Option<&str>) -> &'static str {
    match codec.map(sound::codec_name).as_deref() {
        Some("MP3") => "mp3",
        _ => "m4a",
    }
}

fn dash_offer(url: &Url, manifest: &allmedia_dash::Manifest) -> Result<Offer, ExtractError> {
    let formats = dash_formats(manifest, url);
    if formats.is_empty() && manifest.protection().is_drm() {
        return Err(ExtractError::Drm);
    }
    Ok(Offer {
        formats,
        duration_ms: dash::duration_ms(manifest),
        is_live: manifest.is_live(),
    })
}

/// Makes the ids in one list unique: the second format with an id gets `-2`,
/// the third `-3`. For media whose formats come from several manifests.
pub fn unique_ids(formats: &mut [Format]) {
    number_equal(formats.iter_mut());
}

fn number_equal<'a>(formats: impl Iterator<Item = &'a mut Format>) {
    let mut used = HashSet::new();
    let mut next: HashMap<String, usize> = HashMap::new();
    for format in formats {
        if used.insert(format.id.clone()) {
            continue;
        }
        let n = next.entry(format.id.clone()).or_insert(2);
        let id = loop {
            let id = format!("{}-{n}", format.id);
            *n += 1;
            if used.insert(id.clone()) {
                break id;
            }
        };
        format.id = id;
    }
}

/// A format and what ranks it among the others beyond its own fields.
struct Candidate {
    format: Format,
    /// How far the manifest recommends it: the higher, the better.
    preference: u8,
    /// The bitrate in kbit/s, or for a sound track that states none, that of
    /// the best video it goes with.
    weight: u32,
    /// The id of the HLS group a sound track is in.
    group: Option<String>,
    /// Its bitrate was read from words, and not stated by the manifest as one.
    is_read: bool,
}

impl Candidate {
    /// To compare two videos, or two sound tracks. For video the picture comes
    /// first, as in the selector; for sound, what the manifest recommends: a
    /// dub is no better for having more bits.
    fn rank(&self) -> [u32; 4] {
        let format = &self.format;
        let preference = u32::from(self.preference);
        if !format.kind.has_video() {
            return [preference, self.weight, 0, 0];
        }
        let side = short_side(format.width, format.height).unwrap_or(0);
        let fps = (format.fps.unwrap_or(0.0) * 1000.0) as u32;
        [side, fps, self.weight, preference]
    }
}

/// Finishes a list in manifest order: unique ids, then the best
/// [`MAX_FORMATS`], worst to best, video before sound.
fn finish(mut candidates: Vec<Candidate>) -> Vec<Format> {
    // Ids first, so that they do not depend on what is cut.
    number_equal(candidates.iter_mut().map(|c| &mut c.format));
    sound::tell_apart(&mut candidates);

    let (mut videos, mut sounds): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|c| c.format.kind.has_video());
    // Video needs its sound: neither crowds the other out.
    let half = MAX_FORMATS / 2;
    let most_sounds = MAX_FORMATS.saturating_sub(videos.len()).max(half);
    keep_best(&mut sounds, most_sounds);
    keep_best(&mut videos, MAX_FORMATS - sounds.len());
    videos.append(&mut sounds);
    videos.into_iter().map(|c| c.format).collect()
}

/// Keeps the best `most`, sorted worst to best. Of equals the first counts as
/// the better one.
fn keep_best(candidates: &mut Vec<Candidate>, most: usize) {
    candidates.sort_by_key(|c| Reverse(c.rank()));
    candidates.truncate(most);
    candidates.reverse();
}

/// A stated duration, unless it is nothing or longer than any recording.
pub(crate) fn real_duration(ms: u64) -> Option<u64> {
    (1..=MAX_DURATION_MS).contains(&ms).then_some(ms)
}

pub(crate) fn borrowed(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

fn is_web(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

/// A note of several parts, each once. `None` when there is nothing to say.
///
/// The parts are told apart by commas, as [`is_noted`](crate::util::is_noted)
/// reads them. So a note that is a part of another may have several itself.
pub fn joined_note<'a>(notes: impl IntoIterator<Item = Option<&'a str>>) -> Option<String> {
    let mut said: Vec<&str> = Vec::new();
    for part in notes.into_iter().flatten().flat_map(|note| note.split(',')) {
        let part = part.trim();
        if !part.is_empty() && !said.contains(&part) {
            said.push(part);
        }
    }
    (!said.is_empty()).then(|| said.join(", "))
}

/// Whole kbit/s. `None` for less than one: a bitrate of nothing says nothing.
fn kbps(bits_per_second: Option<u64>) -> Option<u32> {
    let kbps = bits_per_second?.saturating_add(500) / 1000;
    u32::try_from(kbps).ok().filter(|kbps| *kbps > 0)
}

/// A frame rate, unless it is no number of frames.
fn fps(rate: Option<f64>) -> Option<f32> {
    rate.map(|rate| rate as f32)
        .filter(|rate| rate.is_finite() && *rate > 0.0)
}

fn short_side(width: Option<u32>, height: Option<u32>) -> Option<u32> {
    match (width, height) {
        (Some(width), Some(height)) => Some(width.min(height)),
        (width, height) => height.or(width),
    }
}

/// The first video and the first sound codec of a list like
/// `avc1.64001f, mp4a.40.2`. Codecs of subtitles and unknown ones are passed
/// over.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Codecs {
    pub(crate) video: Option<String>,
    pub(crate) audio: Option<String>,
}

impl Codecs {
    pub(crate) fn of(list: &[String]) -> Self {
        let mut found = Self::default();
        for codec in list {
            let slot = match codec_kind(codec) {
                Some(FormatKind::VideoOnly) => &mut found.video,
                Some(FormatKind::AudioOnly) => &mut found.audio,
                _ => continue,
            };
            if slot.is_none() {
                *slot = clean_text(codec);
            }
        }
        found
    }
}

/// What a codec is for, from the four letters its name starts with.
pub(crate) fn codec_kind(codec: &str) -> Option<FormatKind> {
    let name = codec.split('.').next()?.trim().to_ascii_lowercase();
    match name.as_str() {
        "avc1" | "avc2" | "avc3" | "avc4" | "hvc1" | "hev1" | "vvc1" | "vvi1" | "dvh1" | "dvhe"
        | "dva1" | "dvav" | "dav1" | "av01" | "vp08" | "vp09" | "vp8" | "vp9" | "mp4v" | "h264"
        | "h265" | "hevc" | "theora" => Some(FormatKind::VideoOnly),
        "mp4a" | "aac" | "ac-3" | "ec-3" | "ac-4" | "opus" | "vorbis" | "flac" | "alac" | "mp3"
        | "speex" | "dtsc" | "dtse" | "dtsh" | "dtsl" | "dtsx" | "mha1" | "mhm1" | "iamf" => {
            Some(FormatKind::AudioOnly)
        }
        _ => None,
    }
}

/// Text from a manifest made fit to show: at most [`MAX_TEXT`] characters on
/// one line, without control characters and without the invisible ones that
/// turn the direction of the text around them. `None` if nothing is left.
fn clean_text(text: &str) -> Option<String> {
    let is_break = |c: char| {
        c.is_whitespace()
            || c.is_control()
            || matches!(
                c,
                '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
            )
            || matches!(c, '\u{2066}'..='\u{2069}' | '\u{feff}')
    };
    let mut out = String::new();
    let mut room = MAX_TEXT;
    for word in text.split(is_break).filter(|word| !word.is_empty()) {
        if !out.is_empty() {
            // A space with nothing after it is not worth the room.
            if room < 2 {
                break;
            }
            out.push(' ');
            room -= 1;
        }
        for c in word.chars().take(room) {
            out.push(c);
            room -= 1;
        }
        if room == 0 {
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A language tag to show. `und` is the tag for "not known".
fn language(tag: Option<&str>) -> Option<String> {
    clean_text(tag?).filter(|tag| !tag.eq_ignore_ascii_case("und"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formats(ids: &[&str]) -> Vec<Format> {
        let url = Url::parse("https://cdn.example/a").expect("url");
        ids.iter()
            .map(|id| new_format(*id, url.clone(), "mp4"))
            .collect()
    }

    #[test]
    fn equal_ids_are_numbered() {
        for (ids, want) in [
            (&["a", "a", "b", "a"][..], &["a", "a-2", "b", "a-3"][..]),
            (&["a", "a", "a-2"], &["a", "a-2", "a-2-2"]),
            (&["a", "a-2", "a"], &["a", "a-2", "a-3"]),
            (&["", ""], &["", "-2"]),
        ] {
            let mut list = formats(ids);
            unique_ids(&mut list);
            let got: Vec<_> = list.iter().map(|f| f.id.as_str()).collect();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn the_parts_of_a_note() {
        let note = |parts: &[Option<&str>]| joined_note(parts.iter().copied());
        assert_eq!(note(&[]), None);
        assert_eq!(note(&[None, Some("")]), None);
        assert_eq!(note(&[Some("Main"), None]), Some("Main".into()));
        assert_eq!(
            note(&[Some("Main"), Some(NO_SOUND), Some(NO_SOUND)]),
            Some("Main, no sound".into())
        );
        // Several parts at once are read as such, in either order.
        assert_eq!(
            note(&[Some("Main, no sound"), Some(NO_SOUND)]),
            Some("Main, no sound".into())
        );
        assert_eq!(
            note(&[Some(NO_SOUND), Some("Main, no sound"), Some("Main,HD")]),
            Some("no sound, Main, HD".into())
        );
    }

    #[test]
    fn shown_text_is_clean() {
        let clean = |text: &str| clean_text(text);
        assert_eq!(clean("  English\r\n(5.1)\t"), Some("English (5.1)".into()));
        assert_eq!(clean("a\u{1b}[31mb\u{0}c"), Some("a [31mb c".into()));
        assert_eq!(clean("x\u{202e}gpj"), Some("x gpj".into()));
        assert_eq!(clean("\u{7}\n \u{200b}"), None);
        assert_eq!(clean("日本語"), Some("日本語".into()));
        for long in ["é".repeat(100), "ab ".repeat(100), "é ".repeat(100)] {
            let got = clean(&long).expect("text");
            assert!((63..=64).contains(&got.chars().count()), "{got}");
            assert_eq!(got.trim(), got);
        }
        assert_eq!(language(Some("UND")), None);
        assert_eq!(language(Some("pt-BR")), Some("pt-BR".into()));
    }

    #[test]
    fn codecs_by_kind() {
        let of = |list: &[&str]| {
            let list: Vec<String> = list.iter().map(|c| (*c).to_owned()).collect();
            let codecs = Codecs::of(&list);
            (codecs.video, codecs.audio)
        };
        let some = |codec: &str| Some(codec.to_owned());
        assert_eq!(
            of(&["mp4a.40.2", "avc1.64001f", "ec-3"]),
            (some("avc1.64001f"), some("mp4a.40.2"))
        );
        assert_eq!(of(&["stpp.ttml.im1t", "fLaC"]), (None, some("fLaC")));
        assert_eq!(of(&["", "????", "."]), (None, None));
    }

    #[test]
    fn numbers_that_say_nothing() {
        assert_eq!(real_duration(0), None);
        assert_eq!(real_duration(1), Some(1));
        assert_eq!(real_duration(MAX_DURATION_MS), Some(MAX_DURATION_MS));
        assert_eq!(real_duration(MAX_DURATION_MS + 1), None);
        assert_eq!(kbps(Some(2_499_600)), Some(2500));
        assert_eq!(kbps(Some(0)), None);
        assert_eq!(kbps(Some(u64::MAX)), None);
        assert_eq!(fps(Some(f64::NAN)), None);
        assert_eq!(fps(Some(1e300)), None);
        assert_eq!(fps(Some(29.97)), Some(29.97));
    }
}
