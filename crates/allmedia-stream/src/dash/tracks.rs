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
    /// Its own protection, which takes in all that is said around it: by the
    /// set, the period and the manifest. A protected encoding beside it in
    /// the set says nothing about this one.
    fn protection(&self) -> &Protection {
        &self.representation.protection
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
        // Without a type of its own it is what the set is said to hold.
        let stated = encoding.content_type.as_ref();
        match stated.or(self.set.content_type.as_ref()) {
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

/// Everything found under one id so far, usable or not: an id that also names
/// subtitles does not name one track.
struct Found<'m> {
    parts: Vec<Part<'m>>,
    /// What the parts are, or why this is no track after all.
    kind: Result<TrackKind, &'static str>,
    last_period: usize,
}

impl<'m> Found<'m> {
    fn new(period: usize, part: Part<'m>) -> Self {
        Self {
            parts: vec![part],
            kind: part.kind(),
            last_period: period,
        }
    }

    fn add(&mut self, period: usize, part: Part<'m>) {
        if period == self.last_period {
            self.kind = Err(TWICE);
            return;
        }
        self.kind = match (self.kind, part.kind()) {
            (Ok(kind), Ok(more)) if kind != more => Err(KINDS),
            (Ok(_), more) => more,
            (fault, _) => fault,
        };
        self.last_period = period;
        self.parts.push(part);
    }

    /// What the track is and its parts, one for each of the `periods`, or
    /// why it is no track.
    fn whole(self, periods: usize) -> Result<(TrackKind, Vec<Part<'m>>), &'static str> {
        let kind = self.kind?;
        if self.parts.len() != periods {
            return Err(MISSING);
        }
        Ok((kind, self.parts))
    }
}

/// The track `id`, one part for each period. DRM comes first, then a live
/// stream, then whether the id names a track at all.
pub(super) fn select<'m>(manifest: &'m Manifest, id: &str) -> Result<Vec<Part<'m>>, StreamError> {
    let named = || parts(manifest).filter(|(_, name, _)| *name == id);
    for (_, _, part) in named() {
        if let Protection::Drm(system) = part.protection() {
            return Err(StreamError::drm(system));
        }
    }
    if manifest.is_live() {
        return Err(StreamError::Live);
    }
    let mut found: Option<Found<'_>> = None;
    for (period, _, part) in named() {
        match &mut found {
            Some(found) => found.add(period, part),
            None => found = Some(Found::new(period, part)),
        }
    }
    found
        .ok_or(NOT_THERE)
        .and_then(|found| found.whole(manifest.periods.len()))
        .map(|(_, parts)| parts)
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
        match places.get(id) {
            Some(place) => found[*place].1.add(period, part),
            None => {
                places.insert(id, found.len());
                found.push((id, Found::new(period, part)));
            }
        }
    }
    wanted.check()?;

    let mut tracks = Vec::new();
    let mut protected = None;
    let mut live = manifest.is_live();
    for (id, found) in found {
        let Ok((kind, parts)) = found.whole(manifest.periods.len()) else {
            continue;
        };
        let drm = parts.iter().find_map(|part| match part.protection() {
            Protection::Drm(system) => Some(system_name(system)),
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
        periods: manifest.periods.len(),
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
        Some("aac" | "aacp") => Container::Aac,
        Some("mpeg" | "mp3") if kind.starts_with("audio/") => Container::Mp3,
        _ => Container::Unknown,
    }
}
