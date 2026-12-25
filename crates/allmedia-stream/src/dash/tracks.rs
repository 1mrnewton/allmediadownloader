//! Which representations of a manifest are tracks, and what they are. No I/O.
//!
//! A track goes by its `Representation` id. A manifest may be cut into
//! periods, and only an id that is there once in every one of them names the
//! same track from start to end.

use std::{collections::HashMap, time::Duration};

use allmedia_dash::{AdaptationSet, ContentType, Manifest, Period, Protection, Representation};

use super::{DashPlan, Track, TrackKind};
use crate::{Container, Resolution, StreamError, Url, aside::Wanted, error::system_name};

const NOT_THERE: &str = "the manifest has no such track";
const MISSING: &str = "it is missing from a part of the stream";
const TWICE: &str = "the manifest has two of that name";
const KINDS: &str = "it is video in one part of the stream and sound in another";
const NO_MEDIA: &str = "it is neither video nor sound";
const KEY_FRAMES: &str = "it holds only the pictures for fast forward";
const DEPENDS: &str = "it is of no use without another track";

/// The codecs of pictures and of sound, by the first part of their names.
const PICTURES: [&str; 19] = [
    "avc1", "avc2", "avc3", "avc4", "hvc1", "hev1", "vvc1", "vvi1", "dvh1", "dvhe", "dva1", "dvav",
    "dav1", "av01", "vp08", "vp09", "vp8", "vp9", "mp4v",
];
const SOUND: [&str; 17] = [
    "mp4a", "ac-3", "ec-3", "ac-4", "opus", "vorbis", "flac", "alac", "mp3", "dtsc", "dtse",
    "dtsh", "dtsl", "dtsx", "mha1", "mhm1", "iamf",
];

/// Whether one of the codecs is in the list.
fn names_one_of(codecs: &[String], known: &[&str]) -> bool {
    codecs.iter().any(|codec| {
        let name = codec.split('.').next().unwrap_or_default();
        known.iter().any(|known| name.eq_ignore_ascii_case(known))
    })
}

/// A representation and where it stands.
#[derive(Debug, Clone, Copy)]
pub(super) struct Part<'m> {
    pub(super) period: &'m Period,
    set: &'m AdaptationSet,
    pub(super) representation: &'m Representation,
}

impl Part<'_> {
    /// Its own protection, or that of the set around it.
    fn protection(&self) -> Protection {
        if self.representation.protection.is_drm() {
            return self.representation.protection.clone();
        }
        self.set.protection()
    }

    /// Why this cannot be a part of a track, or what kind it is a part of.
    fn kind(&self) -> Result<TrackKind, &'static str> {
        if self.set.trick_mode {
            return Err(KEY_FRAMES);
        }
        if !self.representation.depends_on.is_empty() {
            return Err(DEPENDS);
        }
        let encoding = self.representation;
        let has_pictures = names_one_of(&encoding.codecs, &PICTURES)
            || encoding.width.is_some()
            || encoding.height.is_some()
            || encoding.frame_rate.is_some();
        let has_sound =
            names_one_of(&encoding.codecs, &SOUND) || encoding.audio_sampling_rate.is_some();
        match &encoding.content_type {
            Some(ContentType::Audio) => Ok(TrackKind::Audio),
            Some(ContentType::Text | ContentType::Image) => Err(NO_MEDIA),
            // Sound alone in a file of the type `video/mp4` is still sound.
            Some(ContentType::Video) if has_pictures || !has_sound => Ok(TrackKind::Video),
            // Not said, or in words of its own.
            _ if has_pictures => Ok(TrackKind::Video),
            _ if has_sound => Ok(TrackKind::Audio),
            _ => Err(NO_MEDIA),
        }
    }
}

/// Every representation with an id, with the number of its period.
fn parts(manifest: &Manifest) -> impl Iterator<Item = (usize, &str, Part<'_>)> {
    let periods = manifest.periods.iter().enumerate();
    periods.flat_map(|(number, period)| {
        period.adaptation_sets.iter().flat_map(move |set| {
            set.representations
                .iter()
                .filter_map(move |representation| {
                    let part = Part {
                        period,
                        set,
                        representation,
                    };
                    Some((number, representation.id.as_deref()?, part))
                })
        })
    })
}

/// The parts found for one id so far.
struct Found<'m> {
    parts: Vec<Part<'m>>,
    kind: TrackKind,
    last_period: usize,
    /// Why this is no track after all.
    fault: Option<&'static str>,
}

impl<'m> Found<'m> {
    fn new(period: usize, part: Part<'m>, kind: TrackKind) -> Self {
        Self {
            parts: vec![part],
            kind,
            last_period: period,
            fault: None,
        }
    }

    fn add(&mut self, period: usize, part: Part<'m>, kind: TrackKind) {
        if period == self.last_period {
            self.fault = Some(TWICE);
            return;
        }
        if kind != self.kind {
            self.fault = self.fault.or(Some(KINDS));
        }
        self.last_period = period;
        self.parts.push(part);
    }

    /// The parts, one for each of the `periods`, or why it is no track.
    fn whole(self, periods: usize) -> Result<Vec<Part<'m>>, &'static str> {
        match self.fault {
            Some(fault) => Err(fault),
            None if self.parts.len() != periods => Err(MISSING),
            None => Ok(self.parts),
        }
    }
}

/// The track `id`, one part for each period. DRM comes first, then a live
/// stream, then whether the id names a track at all.
pub(super) fn select<'m>(manifest: &'m Manifest, id: &str) -> Result<Vec<Part<'m>>, StreamError> {
    let mut found: Option<Found<'_>> = None;
    let mut fault = NOT_THERE;
    let named = || parts(manifest).filter(|(_, name, _)| *name == id);
    for (_, _, part) in named() {
        if let Protection::Drm(system) = part.protection() {
            return Err(StreamError::drm(&system));
        }
    }
    if manifest.is_live() {
        return Err(StreamError::Live);
    }
    for (period, _, part) in named() {
        match (part.kind(), &mut found) {
            (Ok(kind), Some(found)) => found.add(period, part, kind),
            (Ok(kind), None) => found = Some(Found::new(period, part, kind)),
            (Err(why), _) => fault = why,
        }
    }
    found
        .ok_or(fault)
        .and_then(|found| found.whole(manifest.periods.len()))
        .map_err(|reason| StreamError::track(id, reason))
}

/// Everything a caller can choose from.
pub(super) fn plan(
    manifest: &Manifest,
    url: Url,
    wanted: &Wanted,
) -> Result<DashPlan, StreamError> {
    // In the order the manifest lists them.
    let mut found: Vec<(&str, Found<'_>)> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    for (period, id, part) in parts(manifest) {
        let Ok(kind) = part.kind() else { continue };
        match places.get(id) {
            Some(place) => found[*place].1.add(period, part, kind),
            None => {
                places.insert(id, found.len());
                found.push((id, Found::new(period, part, kind)));
            }
        }
    }
    wanted.check()?;

    let mut tracks = Vec::new();
    let mut protected = None;
    let mut live = manifest.is_live();
    for (id, found) in found {
        let kind = found.kind;
        let Ok(parts) = found.whole(manifest.periods.len()) else {
            continue;
        };
        let drm = parts.iter().find_map(|part| match part.protection() {
            Protection::Drm(system) => Some(system_name(&system)),
            Protection::Clear => None,
        });
        if drm.is_some() {
            protected = protected.or(drm);
            continue;
        }
        live |= parts
            .iter()
            .any(|part| part.representation.addressing.segment_count().is_none());
        tracks.extend(describe(id, kind, &parts, manifest.duration));
    }
    // A manifest may be protected in a part no track was found in.
    if tracks.is_empty() {
        if let Some(system) = protected {
            return Err(StreamError::Drm { system });
        }
        if let Protection::Drm(system) = manifest.protection() {
            return Err(StreamError::drm(&system));
        }
    }
    Ok(DashPlan {
        url,
        duration: manifest.duration.or_else(|| {
            let mut periods = manifest.periods.iter();
            periods.try_fold(Duration::ZERO, |sum, period| {
                sum.checked_add(period.duration?)
            })
        }),
        live,
        tracks,
        protected,
    })
}

/// A track as its first part describes it.
fn describe(
    id: &str,
    kind: TrackKind,
    parts: &[Part<'_>],
    whole: Option<Duration>,
) -> Option<Track> {
    let first = parts.first()?;
    let encoding = first.representation;
    let alone = parts.len() == 1;
    let bytes = parts.iter().try_fold(0_u64, |sum, part| {
        let encoding = part.representation;
        let guessed = || {
            let time = part.period.duration.or(whole.filter(|_| alone))?;
            let bytes = time.as_secs_f64() * encoding.bandwidth? as f64 / 8.0;
            // Past what 64 bits count it stops at the largest number.
            Some(bytes as u64)
        };
        let bytes = encoding.content_length.or_else(guessed)?;
        Some(sum.saturating_add(bytes))
    });
    Some(Track {
        id: id.to_owned(),
        kind,
        codecs: encoding.codecs.clone(),
        resolution: encoding
            .width
            .zip(encoding.height)
            .map(|(width, height)| Resolution { width, height }),
        frame_rate: encoding.frame_rate.map(|rate| rate.as_f64()),
        bandwidth: encoding.bandwidth,
        channels: encoding.channels,
        language: first.set.language.clone(),
        container: container(encoding.mime_type.as_deref()),
        estimated_bytes: bytes,
    })
}

/// What a MIME type says about the container.
pub(super) fn container(mime_type: Option<&str>) -> Container {
    let kind = mime_type.unwrap_or_default().to_ascii_lowercase();
    let kind = kind.split(';').next().unwrap_or_default().trim();
    match kind.split_once('/').map(|(_, sub)| sub) {
        Some("mp4") => Container::FragmentedMp4,
        Some("webm") => Container::WebM,
        Some("mp2t") => Container::MpegTs,
        _ => Container::Unknown,
    }
}
