//! The formats of a DASH manifest.

use std::{collections::HashMap, time::Duration};

use allmedia_dash::{AdaptationSet, ContentType, Manifest, Period, Representation};
use allmedia_types::{Format, FormatKind, Protocol};
use url::Url;

use super::{
    Candidate, Codecs, MAX_TEXT, NO_SOUND, clean_text, finish, fps, joined_note, kbps, language,
    real_duration, sound, sound_ext,
};
use crate::util::new_format;

/// The longest representation id taken, in bytes. It is kept as written,
/// because the download finds the representation by it.
const MAX_TRACK: usize = 512;

/// The formats of a manifest that was fetched from `manifest_url`: one for
/// each representation that holds video or sound and is not protected.
///
/// They all have the manifest's link; [`Format::track`] tells them apart. So
/// a representation is offered only when its id names it alone: exactly once
/// in every period, and always for the same kind of thing. The details are
/// those of the first period.
///
/// A video that names no codecs is taken to be silent when the manifest has
/// sound beside it.
///
/// Where no picture is left because of protection, there is nothing at all:
/// the sound of a protected video on its own is not what the link stands for.
///
/// See the [module](super) for ids, order and limits.
pub fn dash_formats(manifest: &Manifest, manifest_url: &Url) -> Vec<Format> {
    let Some((first, others)) = manifest.periods.split_first() else {
        return Vec::new();
    };
    let ids = offered_ids(first);
    let others: Vec<_> = others.iter().map(offered_ids).collect();
    let is_sound = |(set, representation): &Found<'_>| {
        kind(set, representation, false) == Some(FormatKind::AudioOnly)
    };
    let has_sound = representations(first).any(|found| is_sound(&found));

    let mut candidates = Vec::new();
    for (set, representation) in representations(first) {
        let Some(id) = representation.id.as_deref() else {
            continue;
        };
        let Some(kind) = kind(set, representation, has_sound) else {
            continue;
        };
        // One track is made of all the periods, so they must agree on it.
        let same = |ids: &HashMap<_, _>| ids.get(id).is_some_and(|found| may_be(*found, kind));
        if !ids.contains_key(id) || !others.iter().all(same) {
            continue;
        }
        let mut codecs = Codecs::of(&representation.codecs);
        if kind == FormatKind::AudioOnly && codecs.audio.is_none() {
            codecs.audio = packed_codec(representation).map(str::to_owned);
        }
        let ext = ext(kind, representation, codecs.audio.as_deref());
        let side = |side: Option<u32>| side.filter(|side| *side > 0 && kind.has_video());
        let tbr_kbps = kbps(representation.bandwidth);
        candidates.push(Candidate {
            preference: u8::from(is_main(set)),
            weight: tbr_kbps.unwrap_or(0),
            // The format's id shows this one's own.
            group: None,
            is_read: false,
            format: Format {
                kind,
                protocol: Protocol::Dash,
                track: Some(id.to_owned()),
                vcodec: codecs.video.filter(|_| kind.has_video()),
                acodec: codecs.audio.filter(|_| kind.has_audio()),
                width: side(representation.width),
                height: side(representation.height),
                fps: fps(representation.frame_rate.map(|rate| rate.as_f64()))
                    .filter(|_| kind.has_video()),
                tbr_kbps,
                // The size of the file in one period is not that of the media.
                filesize: representation
                    .content_length
                    .filter(|bytes| *bytes > 0 && others.is_empty()),
                language: language(set.language.as_deref()),
                note: note(kind, set, representation),
                ..new_format(format_id(id), manifest_url.clone(), ext)
            },
        });
    }
    let formats = finish(candidates);
    let has_picture = formats.iter().any(|format| format.kind.has_video());
    if !has_picture && manifest.periods.iter().any(hides_a_picture) {
        return Vec::new();
    }
    formats
}

/// Whether a period has a picture for playing that is protected.
fn hides_a_picture(period: &Period) -> bool {
    representations(period).any(|(set, representation)| {
        !set.trick_mode
            && representation.protection.is_drm()
            && kind(set, representation, false).is_some_and(FormatKind::has_video)
    })
}

/// How long a finished presentation is: as the manifest says, or all its
/// periods together.
pub(super) fn duration_ms(manifest: &Manifest) -> Option<u64> {
    if manifest.is_live() {
        return None;
    }
    let whole = manifest.duration.or_else(|| {
        let mut lengths = manifest.periods.iter().map(|period| period.duration);
        lengths.try_fold(Duration::ZERO, |sum, length| sum.checked_add(length?))
    });
    real_duration(u64::try_from(whole?.as_millis()).ok()?)
}

fn representations(period: &Period) -> impl Iterator<Item = Found<'_>> {
    let sets = period.adaptation_sets.iter();
    sets.flat_map(|set| set.representations.iter().map(move |one| (set, one)))
}

/// A representation and the set it is in.
type Found<'a> = (&'a AdaptationSet, &'a Representation);

/// The ids in a period that stand for one representation alone, and one we can
/// offer.
fn offered_ids(period: &Period) -> HashMap<&str, Found<'_>> {
    let mut ids: HashMap<&str, Option<Found<'_>>> = HashMap::new();
    for (set, representation) in representations(period) {
        let Some(id) = representation.id.as_deref() else {
            continue;
        };
        let usable = is_usable(set, representation) && !id.is_empty() && id.len() <= MAX_TRACK;
        ids.entry(id)
            .and_modify(|offered| *offered = None)
            .or_insert(usable.then_some((set, representation)));
    }
    let ids = ids.into_iter();
    ids.filter_map(|(id, found)| Some((id, found?))).collect()
}

/// Whether a representation is of this kind, or does not say enough to tell
/// that it is not.
fn may_be((set, representation): Found<'_>, wanted: FormatKind) -> bool {
    [false, true]
        .map(|sound_beside| kind(set, representation, sound_beside))
        .contains(&Some(wanted))
}

/// Whether a representation can be played on its own, and by us.
fn is_usable(set: &AdaptationSet, representation: &Representation) -> bool {
    !set.trick_mode
        && representation.depends_on.is_empty()
        && !representation.protection.is_drm()
        && kind(set, representation, false).is_some()
}

/// What a representation holds, or `None` if it is neither video nor sound.
/// `sound_beside`: the manifest has sound of its own, so a video that does
/// not say what is in it has none.
fn kind(
    set: &AdaptationSet,
    representation: &Representation,
    sound_beside: bool,
) -> Option<FormatKind> {
    let codecs = Codecs::of(&representation.codecs);
    let has_size = representation.width.is_some() || representation.height.is_some();
    let stated = representation.content_type.as_ref();
    let pictures = match stated.or(set.content_type.as_ref()) {
        Some(ContentType::Audio) => false,
        Some(ContentType::Text | ContentType::Image) => return None,
        Some(ContentType::Video) => codecs.video.is_some() || codecs.audio.is_none() || has_size,
        // Not said, or in words of its own.
        _ if codecs.video.is_some() || has_size => true,
        _ if codecs.audio.is_some() => false,
        _ => return None,
    };
    Some(match (pictures, codecs.video, codecs.audio) {
        (false, ..) => FormatKind::AudioOnly,
        (true, _, Some(_)) => FormatKind::Muxed,
        (true, Some(_), None) => FormatKind::VideoOnly,
        (true, None, None) if sound_beside => FormatKind::VideoOnly,
        (true, None, None) => FormatKind::Muxed,
    })
}

/// The codec that a representation's type says by itself: sound without a
/// container.
fn packed_codec(representation: &Representation) -> Option<&'static str> {
    let mime = representation.mime_type.as_deref()?.to_ascii_lowercase();
    Some(match mime.split(';').next()?.trim() {
        "audio/aac" | "audio/aacp" => "aac",
        "audio/mpeg" | "audio/mp3" => "mp3",
        _ => return None,
    })
}

fn ext(kind: FormatKind, representation: &Representation, sound: Option<&str>) -> &'static str {
    let mime = representation.mime_type.as_deref().unwrap_or("");
    if mime.to_ascii_lowercase().ends_with("/webm") {
        "webm"
    } else if kind.has_video() {
        "mp4"
    } else {
        sound_ext(sound)
    }
}

fn is_main(set: &AdaptationSet) -> bool {
    set.roles.iter().any(|role| role == "main")
}

/// The set's own name, or what it is for when that is not the obvious. Then
/// that a video has no sound, or how many channels a sound track has.
fn note(kind: FormatKind, set: &AdaptationSet, representation: &Representation) -> Option<String> {
    let role = || set.roles.iter().find(|role| *role != "main");
    let label = set.label.as_deref().and_then(clean_text);
    let name = label.or_else(|| clean_text(role()?));
    match kind {
        FormatKind::VideoOnly => joined_note([name.as_deref(), Some(NO_SOUND)]),
        FormatKind::AudioOnly => sound::note(name.as_deref(), representation.channels),
        FormatKind::Muxed => name,
    }
}

/// `dash-` and the representation's id, in characters that need no quoting
/// anywhere.
fn format_id(id: &str) -> String {
    let clean = id.chars().take(MAX_TEXT).map(|c| match c {
        c if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') => c,
        _ => '-',
    });
    "dash-".chars().chain(clean).collect()
}
