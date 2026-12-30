//! Between the format sheet and the core: what the core found becomes what
//! the sheet offers, the choice becomes the core's, and a refusal becomes
//! what the sheet does next. Plain data, no drawing.
//!
//! The core alone decides what can be downloaded. What its page told is there
//! at once ([`found`]), and with it what the best quality takes. What the
//! other qualities take, and which formats can be had, it finds out while the
//! sheet is open ([`told`]). Until then, and for the items of a list, a preset
//! says what it gives only where that is sure, and else nothing.

use std::borrow::Cow;

use allmedia_core::{
    Choice as CoreChoice, CoreError, DEFAULT_FORMAT, DiskProblem, Failure, FailureFacts,
    FailureKind, Format, FormatKind, FormatPick, Inspection, LeftOutReason, MediaInfo, Offers,
    Playlist, PlaylistEntry, Protocol, Quality, Selection, Selector, TorrentInfo, selector_for,
};

use super::{failures, needs::Room, words};
use crate::{
    format,
    sheet::{Answers, Choice, Contents, Offer, Preset, Reason, Take},
    theme::FileKind,
};

/// The presets, in the order of their rows. The height is the one that the
/// user has set as the default, if that is a height.
fn presets(default: &Quality) -> [Preset; 4] {
    let height = match preset(default) {
        up_to @ Preset::UpTo(_) => up_to,
        _ => Preset::UpTo(720),
    };
    [Preset::Best, height, Preset::Compatible, Preset::Audio]
}

/// The preset that a sheet begins with where this is the default.
pub(super) fn preset(default: &Quality) -> Preset {
    match default {
        // One in the core's own language has no row.
        Quality::Best | Quality::Selector(_) => Preset::Best,
        Quality::UpTo(lines) => Preset::UpTo(*lines),
        Quality::Compatible => Preset::Compatible,
        Quality::Audio => Preset::Audio,
    }
}

/// The default that this preset becomes.
pub(super) fn default(preset: Preset) -> Quality {
    match preset {
        Preset::Best => Quality::Best,
        Preset::UpTo(lines) => Quality::UpTo(lines),
        Preset::Compatible => Quality::Compatible,
        Preset::Audio => Quality::Audio,
    }
}

/// What becomes of a download that waits for an answer.
#[derive(Debug)]
pub(super) enum Found {
    /// It is a video or a sound, or a list of them, and a sheet asks for the
    /// quality.
    Sheet(Box<Offer>),
    /// It is a torrent, and a sheet asks for the files.
    Torrent(Box<TorrentInfo>),
    /// There is nothing to ask, and this is the answer.
    Take(CoreChoice),
}

/// What to do about what the core found. An error is why there is nothing to
/// be done: no sheet opens for something that can't be downloaded at all.
pub(super) fn found(
    found: Result<Inspection, CoreError>,
    default: &Quality,
) -> Result<Found, CoreError> {
    Ok(match found? {
        Inspection::Media {
            info,
            pick: Err(why),
            ..
        } if is_out_of_reach(&info, why.kind) => return Err(CoreError::Failed(why)),
        Inspection::Playlist(list) => Found::Sheet(Box::new(offer_of_list(&list, default)?)),
        Inspection::Torrent(info) => Found::Torrent(info),
        // A file is what it is. It only gets here if the link led to
        // something else before.
        found => match offer(&found, default) {
            Some(offer) => Found::Sheet(Box::new(offer)),
            None => Found::Take(CoreChoice::Selector(DEFAULT_FORMAT.to_owned())),
        },
    })
}

/// Whether nothing at all can be had where the core could not pick by itself,
/// for this reason. When that is not certain a sheet opens: a choice too many
/// is refused in it, but a video that is said to have failed can't be chosen.
fn is_out_of_reach(info: &MediaInfo, why: FailureKind) -> bool {
    if info.drm {
        return true;
    }
    let left = || {
        info.formats
            .iter()
            .filter(|format| !is_whole_manifest(format))
    };
    if left().any(|format| format.protocol == Protocol::Http) {
        // A file can be had, whatever became of the streams beside it.
        return false;
    }
    if info.is_live {
        return true;
    }
    if is_for_now(why) {
        // The core went no further than the first stream whose server did not
        // answer. It has not asked for the others. The tracks of a manifest
        // are one stream: they share its link.
        return are_all_one(left().map(|format| &format.url));
    }
    // It has tried every stream that is whole, and every one there is where all
    // are pictures or all are sounds. A picture and a sound can still be taken
    // without each other.
    left().all(|format| format.kind == FormatKind::Muxed)
        || are_all_one(info.formats.iter().map(|format| format.kind))
}

/// Whether it can be otherwise in a minute.
fn is_for_now(why: FailureKind) -> bool {
    matches!(
        why,
        FailureKind::Network | FailureKind::Server | FailureKind::RateLimited
    )
}

/// Whether these are the same, however many there are.
fn are_all_one<T: PartialEq>(mut items: impl Iterator<Item = T>) -> bool {
    let first = items.next();
    items.all(|item| Some(item) == first)
}

/// A DASH manifest that nobody has taken apart into its tracks. The core
/// can't take it: nobody knows what is in it.
fn is_whole_manifest(format: &Format) -> bool {
    format.protocol == Protocol::Dash && format.track.is_none()
}

/// What there is on the page.
pub(super) fn media(offer: &Offer) -> FileKind {
    if offer.is_of_files() {
        // There may be several kinds of them.
        return FileKind::Other;
    }
    let has_picture = match &offer.contents {
        Contents::One { formats, .. } => formats.iter().any(|format| format.kind.has_video()),
        Contents::Several(_) => true,
    };
    if has_picture {
        FileKind::Video
    } else {
        FileKind::Audio
    }
}

/// What the core is to be asked about a video whose sheet is open: the
/// presets, in the order of their rows.
pub(super) fn asked(default: &Quality) -> Vec<Quality> {
    presets(default).map(quality).to_vec()
}

/// What the sheet offers for one video or sound by the core's word about each
/// quality that it was [`asked`] about, and each format. The core judges a
/// choice by the same. `None` if the page has become something else: whoever
/// chooses is told so then.
pub(super) fn told(found: &Offers, default: &Quality) -> Option<Offer> {
    let Offers::Media {
        info,
        qualities,
        formats,
        ..
    } = found
    else {
        return None;
    };
    let presets = presets(default);
    let of_preset = |preset| {
        let at = presets.iter().position(|other| *other == preset)?;
        qualities.get(at)
    };
    let of_format = |format: &Format| {
        let mut ids = info.formats.iter().map(|format| &format.id);
        formats.get(ids.position(|id| *id == format.id)?)
    };
    let answers = Answers {
        presets: &presets,
        takes: &|_, preset| match of_preset(preset) {
            Some(Ok(pick)) => Picked::of(pick).take(),
            Some(Err(why)) => Take::Nothing(reason(why.kind)),
            None => Take::Untold,
        },
        reason: &|format| {
            let why = of_format(format)?.alone.as_ref().err()?;
            Some(reason(why.kind))
        },
    };
    Some(without_languages(Offer::from_media(info, &answers), info))
}

/// What the sheet offers for one video or sound by what its page told. `None`
/// for a file.
fn offer(found: &Inspection, default: &Quality) -> Option<Offer> {
    let Inspection::Media { info, pick, .. } = found else {
        return None;
    };
    let asked = Asked::new(presets(default));
    let answers = Answers {
        presets: &asked.presets,
        takes: &|info, preset| match (preset, pick) {
            (Preset::Best, Ok(pick)) => Picked::of(pick).take(),
            (Preset::Best, Err(why)) => Take::Nothing(reason(why.kind)),
            (_, pick) => foretold(info, &asked, preset, pick.as_ref().ok().map(Picked::of)),
        },
        // It has not said that of a single format yet.
        reason: &|_| None,
    };
    let offer = Offer::from_inspection(found, &answers)?;
    Some(without_languages(offer, info))
}

/// A choice of the core has no place for a language yet.
fn without_languages(mut offer: Offer, info: &MediaInfo) -> Offer {
    if let Contents::One {
        sounds, subtitles, ..
    } = &mut offer.contents
        && !info.drm
    {
        sounds.clear();
        subtitles.clear();
    }
    offer
}

/// What the sheet offers for a list. An error when nothing in it can be had,
/// as far as the list tells.
fn offer_of_list(list: &Playlist, default: &Quality) -> Result<Offer, CoreError> {
    let asked = Asked::new(presets(default));
    let answers = Answers {
        presets: if is_of_files(list) {
            &[]
        } else {
            &asked.presets
        },
        // The core has picked nothing for its entries.
        takes: &|info, preset| match is_only_live(info) {
            true => Take::Nothing(reason(FailureKind::Unsupported)),
            false => foretold(info, &asked, preset, None),
        },
        reason: &|_| None,
    };
    let offer = Offer::from_playlist(list, &answers);
    if offer.has_some() {
        Ok(offer)
    } else {
        Err(CoreError::Failed(why_nothing(list)))
    }
}

/// Whether these are links to plain files: a shared folder, a release, a post
/// of pictures. They have no qualities, so the sheet asks for none (§5.10.2).
fn is_of_files(list: &Playlist) -> bool {
    /// The sites whose lists have links to nothing else, which their links
    /// don't all show.
    const SITES: [&str; 6] = [
        "bluesky",
        "gdrive",
        "github",
        "gitlab",
        "mediafire",
        "onedrive",
    ];
    let knows_site = SITES.contains(&&*list.extractor);
    let mut entries = list.entries.iter();
    !list.entries.is_empty()
        && entries.all(|entry| match entry {
            PlaylistEntry::Media(_) => false,
            PlaylistEntry::Url { url, .. } => {
                knows_site || FileKind::from_name(url.path()) != FileKind::Other
            }
        })
}

/// Whether this is a live page with nothing but its streams, of which the core
/// takes none.
fn is_only_live(info: &MediaInfo) -> bool {
    let mut formats = info.formats.iter();
    info.is_live && !formats.any(|format| format.protocol == Protocol::Http)
}

/// Why nothing in this list can be had. Its row has room for one reason: one
/// that may be over in a minute, because then it is worth another try, and
/// otherwise the one that most of the items have.
fn why_nothing(list: &Playlist) -> Failure {
    let entries = list.entries.iter().filter_map(|entry| match entry {
        PlaylistEntry::Media(info) => why_never(info),
        // What is behind it shows when it is followed.
        PlaylistEntry::Url { .. } => None,
    });
    let left_out = list.left_out.iter();
    let left_out = left_out.map(|gone| (kind_of(gone.reason), gone.message.as_str()));
    let mut whys: Vec<(FailureKind, &str, usize)> = Vec::new();
    for (kind, words) in entries.chain(left_out) {
        match whys.iter_mut().find(|why| why.0 == kind) {
            Some((.., count)) => *count += 1,
            None => whys.push((kind, words, 1)),
        }
    }
    let for_now = whys.iter().find(|why| is_for_now(why.0));
    // The first of those that as many have.
    let most = || whys.iter().rev().max_by_key(|why| why.2);
    match for_now.or_else(most) {
        Some((kind, words, _)) => failure(
            *kind,
            format!("nothing in this list can be downloaded: {words}"),
        ),
        None => failure(FailureKind::NoMedia, "there is nothing in this list"),
    }
}

/// Why this item of a list can't be had in any quality, if it can't.
fn why_never(info: &MediaInfo) -> Option<(FailureKind, &'static str)> {
    if info.drm {
        Some((FailureKind::Drm, "it is DRM-protected"))
    } else if info.formats.is_empty() {
        Some((FailureKind::NoMedia, "it has no video or audio"))
    } else if is_only_live(info) {
        Some((FailureKind::Unsupported, "it is a live stream"))
    } else if info.formats.iter().all(is_whole_manifest) {
        Some((FailureKind::NeedsStreams, "its manifest could not be read"))
    } else {
        None
    }
}

/// What the download of an item would have failed with that is not in its
/// list for this reason.
fn kind_of(why: LeftOutReason) -> FailureKind {
    match why {
        LeftOutReason::Protected => FailureKind::Drm,
        LeftOutReason::NoAnswer => FailureKind::Network,
        LeftOutReason::ServerError => FailureKind::Server,
        LeftOutReason::Refused => FailureKind::Refused,
        LeftOutReason::Gone => FailureKind::NotFound,
        _ => FailureKind::Other,
    }
}

/// A failure of this window's own.
pub(super) fn failure(kind: FailureKind, message: impl Into<String>) -> Failure {
    Failure {
        kind,
        message: message.into(),
        facts: FailureFacts::default(),
    }
}

/// The choice in the core's terms, for one download.
pub(super) fn for_core(choice: &Choice) -> CoreChoice {
    match choice {
        Choice::Preset(preset) => CoreChoice::Selector(selector(*preset)),
        Choice::Format(id) => CoreChoice::Formats(vec![id.clone()]),
        Choice::Items { items, preset } => CoreChoice::Items {
            items: items.clone(),
            selector: preset.map(selector),
        },
    }
}

fn selector(preset: Preset) -> String {
    selector_for(&quality(preset))
}

/// What this preset asks for.
fn quality(preset: Preset) -> Quality {
    match preset {
        // The core's own takes a whole video where there is no sound on its
        // own. Nobody who asked for sound alone wants that.
        Preset::Audio => Quality::Selector("ba".to_owned()),
        preset => default(preset),
    }
}

/// The presets of a sheet with their selectors, read once for all videos of a
/// list.
struct Asked {
    presets: [Preset; 4],
    selectors: [Option<Selector>; 4],
}

impl Asked {
    fn new(presets: [Preset; 4]) -> Self {
        Self {
            presets,
            selectors: presets.map(|preset| Selector::parse(&selector(preset)).ok()),
        }
    }

    fn selector(&self, preset: Preset) -> Option<&Selector> {
        let at = self.presets.iter().position(|other| *other == preset)?;
        self.selectors[at].as_ref()
    }
}

/// What the core takes when nobody chooses: the ids of the formats, and its
/// words for them.
#[derive(Clone, Copy)]
struct Picked<'a> {
    ids: &'a [String],
    label: &'a str,
}

impl<'a> Picked<'a> {
    fn of(pick: &'a FormatPick) -> Self {
        Self {
            ids: &pick.ids,
            label: &pick.label,
        }
    }

    fn take(self) -> Take {
        Take::Formats {
            ids: self.ids.to_vec(),
            container: self.container(),
        }
    }

    /// The file's extension, which the core writes at the end of its label:
    /// "1080p mp4", "audio m4a", "720p mp4, no sound".
    fn container(self) -> Option<String> {
        let label = self.label.split(',').next()?;
        let last = label.split_whitespace().last()?;
        let is_quality = last.ends_with('p') && last.starts_with(|c: char| c.is_ascii_digit());
        let names_none = is_quality || matches!(last, "video" | "audio");
        (!names_none).then(|| last.to_owned())
    }

    /// Whether these formats are to the tools what this pick is. One DASH
    /// manifest says nothing about the tracks of another.
    fn is_like(self, info: &MediaInfo, ids: &[String]) -> bool {
        fn family(codec: &Option<String>) -> Option<String> {
            let name = codec.as_deref()?.split('.').next()?;
            Some(name.to_ascii_lowercase())
        }
        let kind = |id: &String| {
            let format = info.formats.iter().find(|format| format.id == *id)?;
            let codecs = (family(&format.vcodec), family(&format.acodec));
            let manifest = (format.protocol == Protocol::Dash).then_some(&format.url);
            Some((format.kind, format.protocol, &format.ext, codecs, manifest))
        };
        self.ids.len() == ids.len()
            && self.ids.iter().zip(ids).all(|(a, b)| {
                let (a, b) = (kind(a), kind(b));
                a.is_some() && a == b
            })
    }
}

/// What a preset takes, as far as that is sure before it is chosen.
///
/// The core asks the preset's selector about everything but manifests that
/// nobody took apart, and takes what it says if that can be had. A single file
/// always can; a stream, or a picture with its sound, only as the tools here
/// allow. It has said so for what it picked itself, and the same goes for
/// formats of the same kind.
fn foretold(info: &MediaInfo, asked: &Asked, preset: Preset, picked: Option<Picked>) -> Take {
    // A list asks this of thousands of videos, and copies take their time.
    let mut formats = Cow::Borrowed(&info.formats[..]);
    if formats.iter().any(is_whole_manifest) {
        formats.to_mut().retain(|format| !is_whole_manifest(format));
    }
    // The best of what there is may be sound alone. The others are chosen for
    // the picture, or for not having one.
    let is_wanted = |kind: FormatKind| match preset {
        Preset::Best => true,
        Preset::Audio => kind == FormatKind::AudioOnly,
        Preset::UpTo(_) | Preset::Compatible => kind.has_video(),
    };
    let has_wanted = |formats: &[Format]| formats.iter().any(|format| is_wanted(format.kind));
    if !has_wanted(&info.formats) {
        return Take::Nothing(Reason::not_offered());
    }
    if !has_wanted(&formats) {
        return Take::Nothing(reason(FailureKind::NeedsStreams));
    }
    if !info.formats.iter().any(|format| format.kind.has_audio()) {
        // The whole of a video that has none.
        for format in formats.to_mut() {
            format.kind = FormatKind::Muxed;
        }
    }
    let Some(selector) = asked.selector(preset) else {
        return Take::Untold;
    };
    let taken = match selector.select(&formats, info.duration_ms) {
        Some(Selection::Single(format)) => vec![format],
        Some(Selection::Merge { video, audio }) => vec![video, audio],
        None => return Take::Untold,
    };
    let ids: Vec<String> = taken.iter().map(|format| format.id.clone()).collect();
    let container = match taken.as_slice() {
        [one] if one.kind == FormatKind::VideoOnly => return Take::Untold,
        // Sound in place of a video is a refusal, or something else.
        [one] if one.kind == FormatKind::AudioOnly && preset != Preset::Audio => {
            return Take::Untold;
        }
        [one] if one.protocol == Protocol::Http => None,
        _ => match picked.filter(|pick| pick.is_like(info, &ids)) {
            Some(pick) => pick.container(),
            None => return Take::Untold,
        },
    };
    Take::Formats { ids, container }
}

/// What a row says about why it can't be chosen.
fn reason(kind: FailureKind) -> Reason {
    match kind {
        FailureKind::NeedsFfmpeg => Reason::NeedsFfmpeg,
        FailureKind::Drm => Reason::Protected,
        FailureKind::NeedsStreams => Reason::Other("Not supported yet".into()),
        FailureKind::Other => Reason::not_offered(),
        kind if is_for_now(kind) => Reason::not_reached(),
        _ => Reason::cannot(),
    }
}

/// What becomes of the sheet when the core does not take its choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The choice can't be had, and another may be. The first is for its
    /// row, the second for the top of the sheet.
    PickAnother(Reason, &'static str),
    /// It is not the quality that is in the way. The sheet stays as it is,
    /// with these words at its top, and can be answered again.
    Stay(String),
    /// What the sheet shows is not what the page offers by now.
    ReadAgain,
    /// There is nothing left to choose for, for this reason.
    Over(String),
}

/// What to do after the core refused this choice.
pub(super) fn refusal(error: &CoreError, choice: &Choice) -> Refusal {
    match error {
        // The core looks at no quality before it has made downloads of the
        // items, so that is never what it refuses a list for.
        CoreError::Failed(why) if matches!(choice, Choice::Items { .. }) => {
            Refusal::Stay(not_made(why))
        }
        CoreError::Failed(why) => match why.kind {
            FailureKind::LinkExpired | FailureKind::FormatGone => Refusal::ReadAgain,
            kind if is_about_a_format(kind) => {
                let reason = reason(kind);
                let text = pick_another(&reason);
                Refusal::PickAnother(reason, text)
            }
            _ => Refusal::Stay(in_words(why, "")),
        },
        CoreError::InvalidFormat(_) | CoreError::InvalidItems(_) => Refusal::ReadAgain,
        CoreError::TooManyItems { max } => Refusal::Stay(format!(
            "One link can become {} downloads at most. Untick some of these.",
            format::count(*max)
        )),
        CoreError::NotAllowed(_) => {
            Refusal::Over("This download doesn’t wait for a quality any more.".to_owned())
        }
        other => Refusal::Over(words::error_text(other)),
    }
}

/// Whether a download that failed so may do with another format.
fn is_about_a_format(kind: FailureKind) -> bool {
    is_for_now(kind)
        || matches!(
            kind,
            FailureKind::NeedsFfmpeg
                | FailureKind::NeedsStreams
                | FailureKind::Drm
                | FailureKind::NoMedia
                | FailureKind::Unsupported
                | FailureKind::Other
        )
}

/// Why no downloads were made of the items of a list.
fn not_made(why: &Failure) -> String {
    let is_full = matches!(why.facts.disk, Some(DiskProblem::Full { .. }));
    if why.facts.list_too_long {
        "This list is too long to download at once. Untick some of these.".to_owned()
    } else if why.kind == FailureKind::Disk && !is_full {
        // They go into the app's own list. The folder has nothing to do
        // with it yet.
        words::NOT_SAVED.to_owned()
    } else {
        in_words(why, "")
    }
}

/// What the row of a download with this link would say if it failed so.
pub(super) fn in_words(why: &Failure, link: &str) -> String {
    let place = failures::Place {
        folder: "the download folder",
        is_kept: false,
        room: &Room::told(&why.facts),
    };
    let host = format::host(link);
    failures::sentence(
        Some(why.kind),
        &why.facts,
        link,
        host.as_deref(),
        place,
        None,
    )
}

fn pick_another(why: &Reason) -> &'static str {
    match why {
        Reason::NeedsFfmpeg => {
            "This quality needs ffmpeg, and it isn’t installed. Pick another one."
        }
        Reason::Protected => {
            "This quality is DRM-protected and can’t be downloaded. Pick another one."
        }
        why if *why == Reason::not_offered() => {
            "This quality isn’t offered for this video. Pick another one."
        }
        why if *why == Reason::not_reached() => {
            "This quality can’t be reached right now. Pick another one."
        }
        why if *why == reason(FailureKind::NeedsStreams) => {
            "The app can’t download this quality yet. Pick another one."
        }
        Reason::Other(_) => "The app can’t download this quality. Pick another one.",
    }
}

/// What the core said to several downloads of one sheet that were all given
/// the same quality (§5.10.2).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Outcome {
    /// Those that have gone on, or that another quality would not help. They
    /// leave the sheet.
    pub(super) settled: Vec<usize>,
    /// Those that can't be had in this quality. They stay in the sheet and
    /// say why.
    pub(super) refused: Vec<Refused>,
    /// The pages of some have to be read again.
    pub(super) is_stale: bool,
    /// What the user is told beside the sheet, each sentence once.
    pub(super) told: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refused {
    /// Its number in the sheet.
    pub(super) item: usize,
    pub(super) reason: Reason,
    /// For the top of the sheet, when it is the only one left in it.
    pub(super) text: &'static str,
}

/// Whoever is refused this quality stays in the sheet, and the others go on
/// without it.
pub(super) fn outcome(preset: Preset, answers: &[(usize, Result<(), CoreError>)]) -> Outcome {
    let choice = Choice::Preset(preset);
    let mut outcome = Outcome::default();
    for (item, answer) in answers {
        let item = *item;
        match answer.as_ref().map_err(|e| refusal(e, &choice)) {
            Ok(()) => outcome.settled.push(item),
            Err(Refusal::PickAnother(reason, text)) => {
                outcome.refused.push(Refused { item, reason, text });
            }
            Err(Refusal::ReadAgain) => outcome.is_stale = true,
            Err(Refusal::Over(text) | Refusal::Stay(text)) => {
                outcome.settled.push(item);
                if !outcome.told.contains(&text) {
                    outcome.told.push(text);
                }
            }
        }
    }
    outcome
}

impl Outcome {
    /// These were wanted too, and were not asked for: it was known that they
    /// can't be had in this quality. They stay as if they had been refused.
    pub(super) fn hold_back(&mut self, lacking: Vec<(usize, Reason)>) {
        let refused = lacking.into_iter().map(|(item, reason)| Refused {
            item,
            text: pick_another(&reason),
            reason,
        });
        self.refused.extend(refused);
    }

    /// What the top of a sheet for several says about those that were
    /// refused.
    pub(super) fn text(&self) -> String {
        let count = match self.refused.len() {
            1 => "1 video".to_owned(),
            count => format!("{} videos", format::count(count)),
        };
        let mut whys = self.refused.iter().map(|refused| &refused.reason);
        let first = whys.next();
        let what = match first.filter(|first| whys.all(|why| why == *first)) {
            Some(Reason::NeedsFfmpeg) if self.refused.len() == 1 => {
                "needs ffmpeg for this quality, and it isn’t installed."
            }
            Some(Reason::NeedsFfmpeg) => "need ffmpeg for this quality, and it isn’t installed.",
            Some(why) if *why == Reason::not_reached() => {
                "can’t be reached in this quality right now."
            }
            _ => "can’t be downloaded in this quality.",
        };
        let others = match self.settled.is_empty() {
            true => "",
            false => " The others have started.",
        };
        format!("{count} {what}{others} Pick another quality.")
    }
}

#[cfg(test)]
mod tests {
    use allmedia_core::{Headers, JobId, LeftOut, Url};

    use super::*;

    fn found(found: Result<Inspection, CoreError>) -> Result<Found, CoreError> {
        super::found(found, &Quality::Best)
    }

    fn foretold(info: &MediaInfo, preset: Preset, picked: Option<Picked>) -> Take {
        super::foretold(info, &Asked::new(presets(&Quality::Best)), preset, picked)
    }

    fn link(path: &str) -> Url {
        Url::parse("https://videos.example/")
            .unwrap()
            .join(path)
            .unwrap()
    }

    fn format(id: &str, kind: FormatKind, height: Option<u32>) -> Format {
        Format {
            id: id.into(),
            kind,
            protocol: Protocol::Http,
            url: link(id),
            track: None,
            ext: match kind {
                FormatKind::AudioOnly => "m4a",
                _ => "mp4",
            }
            .into(),
            vcodec: kind.has_video().then(|| "avc1.640028".into()),
            acodec: kind.has_audio().then(|| "mp4a.40.2".into()),
            width: None,
            height,
            fps: None,
            tbr_kbps: None,
            filesize: Some(1000),
            language: None,
            note: None,
            http_headers: Headers::default(),
        }
    }

    fn muxed(id: &str, height: u32) -> Format {
        format(id, FormatKind::Muxed, Some(height))
    }

    fn media(formats: Vec<Format>) -> MediaInfo {
        MediaInfo {
            extractor: "test".into(),
            id: "1".into(),
            title: "A talk".into(),
            webpage_url: link("watch/1"),
            uploader: None,
            description: None,
            timestamp: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            formats,
            subtitles: Vec::new(),
            http_headers: Headers::default(),
            drm: false,
            is_live: false,
            left_out: vec![],
        }
    }

    /// A track of the manifest at this link.
    fn track(manifest: &str, kind: FormatKind, height: Option<u32>) -> Format {
        let id = format!("{manifest} {kind:?} {height:?}");
        Format {
            protocol: Protocol::Dash,
            url: link(manifest),
            track: Some(id.clone()),
            ..format(&id, kind, height)
        }
    }

    /// Formats of these kinds, one of each.
    fn media_of(formats: &[(Protocol, FormatKind)]) -> MediaInfo {
        let of = |(at, &(protocol, kind)): (usize, &(Protocol, FormatKind))| Format {
            protocol,
            ..format(&at.to_string(), kind, None)
        };
        media(formats.iter().enumerate().map(of).collect())
    }

    #[test]
    fn nothing_can_be_had_where_no_whole_stream_can() {
        // Streams that only ffmpeg can put together, or that are protected:
        // the core has tried each.
        let streams = media_of(&[
            (Protocol::Hls, FormatKind::Muxed),
            (Protocol::Hls, FormatKind::Muxed),
            (Protocol::Dash, FormatKind::VideoOnly),
        ]);
        assert!(is_out_of_reach(&streams, FailureKind::NeedsFfmpeg));
        assert!(is_out_of_reach(&media(Vec::new()), FailureKind::NoMedia));
        // Or that have no sound at all, or no picture.
        for kind in [FormatKind::VideoOnly, FormatKind::AudioOnly] {
            let alike = media_of(&[(Protocol::Hls, kind); 2]);
            assert!(is_out_of_reach(&alike, FailureKind::NeedsFfmpeg));
            // It does not take these in place of what it can't read. So
            // nobody has asked whether they can be had.
            let other = match kind {
                FormatKind::VideoOnly => FormatKind::AudioOnly,
                _ => FormatKind::VideoOnly,
            };
            let beside = media_of(&[(Protocol::Hls, kind), (Protocol::Dash, other)]);
            assert!(!is_out_of_reach(&beside, FailureKind::NeedsStreams));
        }
        // It can't join these, but may take one of them.
        let parts = media_of(&[
            (Protocol::Hls, FormatKind::VideoOnly),
            (Protocol::Hls, FormatKind::AudioOnly),
        ]);
        assert!(!is_out_of_reach(&parts, FailureKind::NeedsFfmpeg));
        // Of a live page it takes no stream, whatever is in it.
        let live = MediaInfo {
            is_live: true,
            ..parts
        };
        assert!(is_out_of_reach(&live, FailureKind::Unsupported));
    }

    #[test]
    fn a_file_can_be_had_whatever_became_of_the_streams() {
        let mut info = media_of(&[
            (Protocol::Hls, FormatKind::Muxed),
            (Protocol::Http, FormatKind::Muxed),
        ]);
        for why in [
            FailureKind::Network,
            FailureKind::Server,
            FailureKind::RateLimited,
            FailureKind::Drm,
            FailureKind::Other,
        ] {
            assert!(!is_out_of_reach(&info, why), "{why:?}");
        }
        info.is_live = true;
        assert!(!is_out_of_reach(&info, FailureKind::Unsupported));
        // Under protection there is nothing, whatever it is.
        info.drm = true;
        assert!(is_out_of_reach(&info, FailureKind::Drm));
    }

    #[test]
    fn a_server_that_does_not_answer_says_nothing_of_the_other_streams() {
        const STREAM: (Protocol, FormatKind) = (Protocol::Hls, FormatKind::Muxed);
        for why in [
            FailureKind::Network,
            FailureKind::Server,
            FailureKind::RateLimited,
        ] {
            assert!(!is_out_of_reach(&media_of(&[STREAM; 2]), why), "{why:?}");
            assert!(is_out_of_reach(&media_of(&[STREAM]), why), "{why:?}");
            // The app can't take the other one at all.
            let dash = (Protocol::Dash, FormatKind::VideoOnly);
            assert!(is_out_of_reach(&media_of(&[STREAM, dash]), why), "{why:?}");

            // Of a manifest the server was asked once, for all its tracks.
            let film = |at| {
                [
                    track(at, FormatKind::VideoOnly, Some(720)),
                    track(at, FormatKind::AudioOnly, None),
                ]
            };
            let one = media(film("film.mpd").to_vec());
            assert!(is_out_of_reach(&one, why), "{why:?}");
            let two = media([film("film.mpd"), film("other.mpd")].concat());
            assert!(!is_out_of_reach(&two, why), "{why:?}");
            let mut beside = media_of(&[STREAM]);
            beside.formats.extend(film("film.mpd"));
            assert!(!is_out_of_reach(&beside, why), "{why:?}");
        }
    }

    /// The ids a preset is sure to take.
    fn told(info: &MediaInfo, preset: Preset, pick: Option<Picked>) -> Option<Vec<String>> {
        match foretold(info, preset, pick) {
            Take::Formats { ids, .. } => Some(ids),
            _ => None,
        }
    }

    #[test]
    fn whole_files_are_told_for_every_preset() {
        let info = media(vec![
            muxed("low", 360),
            muxed("mid", 720),
            muxed("high", 1080),
        ]);
        assert_eq!(told(&info, Preset::UpTo(720), None).unwrap(), ["mid"]);
        assert_eq!(told(&info, Preset::Compatible, None).unwrap(), ["high"]);
    }

    #[test]
    fn a_video_never_passes_for_audio_only() {
        let nothing = |info: &MediaInfo| match foretold(info, Preset::Audio, None) {
            Take::Nothing(reason) => reason,
            other => panic!("{other:?}"),
        };
        let mut info = media(vec![muxed("low", 360), muxed("high", 1080)]);
        assert_eq!(nothing(&info), Reason::not_offered());
        // There is one, in a manifest that nobody could take apart.
        let mut whole = format("whole", FormatKind::AudioOnly, None);
        whole.protocol = Protocol::Dash;
        info.formats.push(whole);
        assert_eq!(nothing(&info), reason(FailureKind::NeedsStreams));
        let sound = format("sound", FormatKind::AudioOnly, None);
        info.formats.push(sound);
        assert_eq!(told(&info, Preset::Audio, None).unwrap(), ["sound"]);

        // Nor when the core is asked: it looks for sound alone.
        let selector = Selector::parse(&selector(Preset::Audio)).unwrap();
        assert!(selector.select(&info.formats[..2], None).is_none());
    }

    #[test]
    fn a_page_of_sound_alone_offers_no_picture() {
        let sound = |id| format(id, FormatKind::AudioOnly, None);
        let mut info = media(vec![sound("low"), sound("high")]);
        let of = |info: &MediaInfo, preset| foretold(info, preset, None);
        for preset in [Preset::UpTo(720), Preset::Compatible] {
            assert_eq!(of(&info, preset), Take::Nothing(Reason::not_offered()));
        }
        assert!(told(&info, Preset::Audio, None).is_some());
        // There is a picture, in a manifest that nobody could take apart.
        let mut whole = format("whole", FormatKind::VideoOnly, Some(720));
        whole.protocol = Protocol::Dash;
        info.formats.push(whole);
        let later = Take::Nothing(reason(FailureKind::NeedsStreams));
        for preset in [Preset::UpTo(720), Preset::Compatible] {
            assert_eq!(of(&info, preset), later);
        }
        assert!(told(&info, Preset::Audio, None).is_some());
    }

    #[test]
    fn what_has_to_be_joined_is_told_only_as_the_core_joins_it() {
        let video = |id, height| format(id, FormatKind::VideoOnly, Some(height));
        let sound = format("sound", FormatKind::AudioOnly, None);
        let info = media(vec![video("low", 720), video("high", 1080), sound]);
        // Nobody has said that anything can join them.
        assert_eq!(
            foretold(&info, Preset::UpTo(720), None),
            Take::Untold,
            "no ffmpeg, no word"
        );
        let pick = ["high".to_owned(), "sound".to_owned()];
        let pick = Picked {
            ids: &pick,
            label: "1080p mp4",
        };
        assert_eq!(
            foretold(&info, Preset::UpTo(720), Some(pick)),
            Take::Formats {
                ids: vec!["low".into(), "sound".into()],
                container: Some("mp4".into())
            }
        );
        // Sound alone is a file and needs nobody.
        assert_eq!(told(&info, Preset::Audio, None).unwrap(), ["sound"]);

        // Another codec is another matter.
        let mut info = info;
        info.formats[0].vcodec = Some("vp09.00".into());
        assert_eq!(foretold(&info, Preset::UpTo(720), Some(pick)), Take::Untold);
    }

    #[test]
    fn a_stream_is_told_only_when_the_core_took_one_like_it() {
        let mut formats = vec![muxed("low", 720), muxed("high", 1080)];
        for format in &mut formats {
            format.protocol = Protocol::Hls;
        }
        let info = media(formats);
        assert_eq!(told(&info, Preset::UpTo(720), None), None);
        let pick = Picked {
            ids: &["high".to_owned()],
            label: "1080p mp4",
        };
        assert_eq!(told(&info, Preset::UpTo(720), Some(pick)).unwrap(), ["low"]);
    }

    #[test]
    fn the_tracks_of_a_manifest_count_like_other_streams() {
        let (picture, voice) = (FormatKind::VideoOnly, FormatKind::AudioOnly);
        let [high, low, sound] = [
            track("film.mpd", picture, Some(1080)),
            track("film.mpd", picture, Some(720)),
            track("film.mpd", voice, None),
        ];
        let ids = |formats: [&Format; 2]| formats.map(|format| format.id.clone());
        let page = |formats: &[&Format]| media(formats.iter().copied().cloned().collect());
        let info = page(&[&high, &low, &sound]);
        // Each can be chosen. What it takes is sure when the core took its
        // like, and that is not so for sound alone.
        for preset in [Preset::UpTo(720), Preset::Compatible, Preset::Audio] {
            assert_eq!(foretold(&info, preset, None), Take::Untold, "{preset:?}");
        }
        let pick = ids([&high, &sound]);
        let pick = Some(Picked {
            ids: &pick,
            label: "1080p mp4",
        });
        let lower = ids([&low, &sound]);
        assert_eq!(told(&info, Preset::UpTo(720), pick).unwrap(), lower);
        assert_eq!(foretold(&info, Preset::Audio, pick), Take::Untold);

        // Another manifest is another matter.
        let other = track("other.mpd", picture, Some(720));
        let info = page(&[&high, &other, &sound]);
        assert_eq!(foretold(&info, Preset::UpTo(720), pick), Take::Untold);
    }

    #[test]
    fn what_the_core_leaves_out_is_not_told() {
        let mut dash = muxed("dash", 720);
        dash.protocol = Protocol::Dash;
        let info = media(vec![dash, muxed("file", 360)]);
        assert_eq!(told(&info, Preset::UpTo(720), None).unwrap(), ["file"]);
        // A silent picture where there is sound is a refusal of the core.
        let mut whole = format("sound", FormatKind::AudioOnly, None);
        whole.protocol = Protocol::Dash;
        let silent = format("silent", FormatKind::VideoOnly, Some(720));
        let info = media(vec![silent.clone(), whole]);
        assert_eq!(foretold(&info, Preset::UpTo(720), None), Take::Untold);
        // Where there is none it is the whole video.
        let info = media(vec![silent]);
        assert_eq!(told(&info, Preset::UpTo(720), None).unwrap(), ["silent"]);
        assert_eq!(
            foretold(&info, Preset::Audio, None),
            Take::Nothing(Reason::not_offered())
        );
    }

    #[test]
    fn the_file_type_is_read_from_the_label() {
        for (label, ext) in [
            ("1080p mp4", Some("mp4")),
            ("audio m4a", Some("m4a")),
            ("720p mp4, no sound", Some("mp4")),
            ("webm", Some("webm")),
            ("1080p", None),
            ("video", None),
            ("audio", None),
            ("", None),
        ] {
            let pick = Picked { ids: &[], label };
            assert_eq!(pick.container().as_deref(), ext, "{label}");
        }
    }

    #[test]
    fn a_sheet_begins_with_the_default_and_a_preset_can_become_it() {
        for height in [2160, 1080, 720, 480] {
            let default = Quality::UpTo(height);
            assert!(presets(&default).contains(&Preset::UpTo(height)));
        }
        for preset in presets(&Quality::Best) {
            let own = super::default(preset);
            assert_eq!(super::preset(&own), preset);
            assert!(presets(&own).contains(&preset));
        }
        // It has no row, and the best is what it is most likely near.
        let own = Quality::Selector("22".into());
        assert_eq!(super::preset(&own), Preset::Best);
    }

    #[test]
    fn every_preset_is_a_selector_the_core_reads() {
        for preset in presets(&Quality::Best) {
            let CoreChoice::Selector(text) = for_core(&Choice::Preset(preset)) else {
                panic!("{preset:?}");
            };
            assert!(Selector::parse(&text).is_ok(), "{text}");
        }
        assert_eq!(
            for_core(&Choice::Format("18".into())),
            CoreChoice::Formats(vec!["18".into()])
        );
        let several = Choice::Items {
            items: vec![0, 3],
            preset: Some(Preset::Audio),
        };
        let selector = Some("ba".to_owned());
        let items = vec![0, 3];
        assert_eq!(for_core(&several), CoreChoice::Items { items, selector });
        // Of files nobody was asked for a quality.
        let files = Choice::Items {
            items: vec![1],
            preset: None,
        };
        let (items, selector) = (vec![1], None);
        assert_eq!(for_core(&files), CoreChoice::Items { items, selector });
    }

    fn list(entries: Vec<MediaInfo>) -> Playlist {
        let entry = |info| PlaylistEntry::Media(Box::new(info));
        Playlist {
            extractor: "test".into(),
            id: "list".into(),
            title: Some("A list".into()),
            webpage_url: link("list"),
            entries: entries.into_iter().map(entry).collect(),
            left_out: Vec::new(),
        }
    }

    #[test]
    fn the_videos_of_a_list_say_what_each_quality_gives() {
        let whole = media(vec![muxed("low", 360), muxed("high", 1080)]);
        let sound = media(vec![format("sound", FormatKind::AudioOnly, None)]);
        let mut live = media(vec![muxed("live", 720)]);
        live.formats[0].protocol = Protocol::Hls;
        live.is_live = true;
        let Ok(Found::Sheet(offer)) =
            found(Ok(Inspection::Playlist(list(vec![whole, sound, live]))))
        else {
            panic!("a sheet");
        };
        let whys = |at: usize| {
            let fits = offer.videos()[at].fits.iter();
            fits.map(|fit| fit.reason.clone()).collect::<Vec<_>>()
        };
        let no = Some(Reason::not_offered());
        assert_eq!(whys(0), [None, None, None, no.clone()]);
        assert_eq!(whys(1), [None, no.clone(), no, None]);
        assert_eq!(whys(2), [(); 4].map(|()| Some(Reason::cannot())));
        assert!(offer.presets.iter().all(|preset| preset.reason.is_none()));
    }

    /// Why no sheet opens for this list.
    fn why_not(list: Playlist) -> Failure {
        match found(Ok(Inspection::Playlist(list))) {
            Err(CoreError::Failed(why)) => why,
            other => panic!("{other:?}"),
        }
    }

    fn protected() -> MediaInfo {
        MediaInfo {
            drm: true,
            ..media(vec![muxed("film", 1080)])
        }
    }

    #[test]
    fn a_list_of_which_nothing_can_be_had_opens_no_sheet() {
        let why = |entries| why_not(list(entries)).kind;
        assert_eq!(why(vec![protected(), protected()]), FailureKind::Drm);
        assert_eq!(why(vec![media(Vec::new())]), FailureKind::NoMedia);
        assert_eq!(why(Vec::new()), FailureKind::NoMedia);
        // One is enough.
        let some = list(vec![protected(), media(vec![muxed("film", 1080)])]);
        assert!(found(Ok(Inspection::Playlist(some))).is_ok());
    }

    #[test]
    fn a_list_of_files_has_no_qualities() {
        let of = |extractor: &str, links: &[&str]| {
            let url = |link: &&str| Url::parse(link).unwrap();
            let entries = links.iter().map(|link| PlaylistEntry::link(url(link)));
            Playlist {
                extractor: extractor.into(),
                entries: entries.collect(),
                ..list(Vec::new())
            }
        };
        let presets = |list: Playlist| {
            let found = found(Ok(Inspection::Playlist(list)));
            let Ok(Found::Sheet(offer)) = found else {
                panic!("a sheet");
            };
            (offer.presets.len(), super::media(&offer))
        };
        let files = (0, FileKind::Other);
        for (extractor, links) in [
            // The site is known for it.
            (
                "gdrive",
                ["https://drive.google.com/file/d/1Sample01/view"; 2],
            ),
            (
                "mediafire",
                ["https://mediafire.com/file/a1/data.bin/file"; 2],
            ),
            // Or each of the links says so: a post of pictures.
            (
                "x",
                [
                    "https://pbs.twimg.com/media/one.jpg?name=orig",
                    "https://pbs.twimg.com/media/two.png",
                ],
            ),
        ] {
            assert_eq!(presets(of(extractor, &links)), files, "{extractor}");
        }
        let videos = (4, FileKind::Video);
        let embeds = [
            "https://www.youtube.com/embed/jNQXAC9IVRw",
            "https://cdn.example/two.jpg",
        ];
        assert_eq!(presets(of("generic", &embeds)), videos);
        // A picture beside a video.
        let mut mixed = of("x", &embeds[1..]);
        let film = media(vec![muxed("film", 1080)]);
        mixed.entries.push(PlaylistEntry::Media(Box::new(film)));
        assert_eq!(presets(mixed), videos);
        // Of a folder with nothing left in it no sheet opens.
        let mut empty = of("gdrive", &[]);
        let gone = LeftOut::new("gone", 0, LeftOutReason::Gone, "gone");
        empty.left_out = vec![gone];
        assert_eq!(why_not(empty).kind, FailureKind::NotFound);
    }

    #[test]
    fn a_list_fails_with_the_reason_its_items_have() {
        let live = MediaInfo {
            is_live: true,
            ..media_of(&[(Protocol::Hls, FormatKind::Muxed)])
        };
        let unread = media_of(&[(Protocol::Dash, FormatKind::Muxed)]);
        let of = |entries: &[&MediaInfo], left_out: &[LeftOutReason]| {
            let mut list = list(entries.iter().copied().cloned().collect());
            let gone = left_out.iter().enumerate();
            let gone = gone.map(|(at, why)| LeftOut::new("gone", at, *why, format!("{why:?}")));
            list.left_out = gone.collect();
            why_not(list)
        };
        use {FailureKind as Kind, LeftOutReason as Gone};
        // As a page with one of them does.
        assert_eq!(of(&[&live, &live], &[]).kind, Kind::Unsupported);
        assert_eq!(of(&[&unread, &unread], &[]).kind, Kind::NeedsStreams);
        for (left_out, kind) in [
            (Gone::Protected, Kind::Drm),
            (Gone::NoAnswer, Kind::Network),
            (Gone::ServerError, Kind::Server),
            (Gone::Refused, Kind::Refused),
            (Gone::Gone, Kind::NotFound),
            (Gone::Other, Kind::Other),
        ] {
            let why = of(&[], &[left_out, left_out]);
            assert_eq!(why.kind, kind);
            // What was said of it is for the log.
            let words = format!("{left_out:?}");
            assert!(why.message.ends_with(&words), "{}", why.message);
        }

        // Where they have several, the one of the most.
        let film = protected();
        assert_eq!(of(&[&film, &film], &[Gone::Gone]).kind, Kind::Drm);
        assert_eq!(of(&[&film], &[Gone::Gone; 2]).kind, Kind::NotFound);
        assert_eq!(of(&[&film, &live], &[]).kind, Kind::Drm, "the first");
        // But not where another try may help.
        let why = of(&[&film, &film], &[Gone::Gone, Gone::ServerError]);
        assert_eq!(why.kind, Kind::Server);
    }

    fn failed(kind: FailureKind) -> Result<(), CoreError> {
        Err(CoreError::Failed(failure(kind, "no")))
    }

    #[test]
    fn those_that_are_refused_stay_and_the_others_go() {
        let of = |answers: Vec<Result<(), CoreError>>| {
            outcome(
                Preset::Best,
                &answers.into_iter().enumerate().collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            of(vec![Ok(()), Ok(())]),
            Outcome {
                settled: vec![0, 1],
                ..Outcome::default()
            }
        );
        let gone = || Err(CoreError::NoSuchJob(JobId::new()));
        let mixed = of(vec![
            Ok(()),
            failed(FailureKind::NeedsFfmpeg),
            gone(),
            failed(FailureKind::Network),
            gone(),
        ]);
        assert_eq!(mixed.settled, [0, 2, 4]);
        let refused: Vec<_> = mixed.refused.iter().map(|r| (r.item, &r.reason)).collect();
        let whys = [Reason::NeedsFfmpeg, Reason::not_reached()];
        assert_eq!(refused, [(1, &whys[0]), (3, &whys[1])]);
        assert_eq!(mixed.told.len(), 1, "once");
        assert!(!mixed.is_stale);
        let expired = of(vec![Ok(()), failed(FailureKind::LinkExpired)]);
        assert!(expired.is_stale && expired.refused.is_empty());
        assert_eq!(expired.settled, [0]);
    }

    #[test]
    fn the_words_for_several_count_those_that_were_refused() {
        use FailureKind::{Drm, NeedsFfmpeg, Network};
        let text = |kinds: &[FailureKind], started: usize| {
            let refused = kinds.iter().map(|kind| failed(*kind));
            let answers = refused.chain((0..started).map(|_| Ok(())));
            outcome(Preset::Best, &answers.enumerate().collect::<Vec<_>>()).text()
        };
        assert_eq!(
            text(&[Drm], 2),
            "1 video can’t be downloaded in this quality. The others have started. Pick another \
             quality."
        );
        assert_eq!(
            text(&[NeedsFfmpeg], 0),
            "1 video needs ffmpeg for this quality, and it isn’t installed. Pick another quality."
        );
        assert_eq!(
            text(&[NeedsFfmpeg; 12], 0),
            "12 videos need ffmpeg for this quality, and it isn’t installed. Pick another quality."
        );
        assert_eq!(
            text(&[Network, Network], 0),
            "2 videos can’t be reached in this quality right now. Pick another quality."
        );
        assert_eq!(
            text(&[Network, NeedsFfmpeg], 0),
            "2 videos can’t be downloaded in this quality. Pick another quality."
        );
        // There is room for two lines.
        for kind in [NeedsFfmpeg, Network, Drm] {
            assert!(text(&[kind; 2000], 1).chars().count() <= 120, "{kind:?}");
        }
    }

    #[test]
    fn a_refusal_says_what_to_do_next() {
        let refusal = |e: &CoreError| refusal(e, &Choice::Preset(Preset::Best));
        let not_waiting = refusal(&CoreError::NotAllowed("it isn't waiting"));
        assert!(matches!(not_waiting, Refusal::Over(_)));
        let gone = refusal(&CoreError::NoSuchJob(JobId::new()));
        assert!(matches!(gone, Refusal::Over(_)));
        let unknown = refusal(&CoreError::InvalidFormat("no format \"22\"".into()));
        assert_eq!(unknown, Refusal::ReadAgain);
        let shorter = refusal(&CoreError::InvalidItems("no item 9".into()));
        assert_eq!(shorter, Refusal::ReadAgain);
        let too_many = refusal(&CoreError::TooManyItems { max: 10_000 });
        let text = "One link can become 10,000 downloads at most. Untick some of these.";
        assert_eq!(too_many, Refusal::Stay(text.into()));
        for kind in [
            FailureKind::NeedsFfmpeg,
            FailureKind::NeedsStreams,
            FailureKind::Drm,
            FailureKind::Other,
            FailureKind::NoMedia,
            FailureKind::Network,
        ] {
            let Refusal::PickAnother(why, text) = refusal(&failed(kind).unwrap_err()) else {
                panic!("{kind:?} is about a format");
            };
            assert_eq!(why, reason(kind));
            assert!(text.ends_with("Pick another one."), "{text}");
            assert!(
                !text.contains('\'') && text.chars().count() <= 100,
                "{text}"
            );
        }
        assert_eq!(reason(FailureKind::NeedsFfmpeg), Reason::NeedsFfmpeg);
        assert_eq!(reason(FailureKind::Drm), Reason::Protected);
    }

    #[test]
    fn what_no_other_quality_would_help_is_said_as_it_is() {
        let of = |choice: &Choice, kind, facts| {
            let why = Failure {
                kind,
                message: "the core's words, which go to the log".into(),
                facts,
            };
            match refusal(&CoreError::Failed(why), choice) {
                Refusal::Stay(text) => text,
                other => panic!("{other:?}"),
            }
        };
        let list = Choice::Items {
            items: vec![0, 1],
            preset: Some(Preset::Best),
        };
        // What the core says of a list whose items it could not save.
        let disk = |problem| {
            let mut facts = FailureFacts::default();
            facts.disk = Some(problem);
            facts
        };
        assert_eq!(
            of(&list, FailureKind::Disk, disk(DiskProblem::Other)),
            "Couldn’t save the download list. Open the log for details."
        );
        assert_eq!(
            of(
                &list,
                FailureKind::Disk,
                disk(DiskProblem::Full { room: None })
            ),
            "Not enough space on the disk. Free up some space, then retry."
        );
        let mut too_long = FailureFacts::default();
        too_long.list_too_long = true;
        assert_eq!(
            of(&list, FailureKind::Unsupported, too_long),
            "This list is too long to download at once. Untick some of these."
        );
        // One that is in itself, or too deep in others.
        assert_eq!(
            of(&list, FailureKind::Unsupported, FailureFacts::default()),
            "The app can’t download from this link yet."
        );
        // Of a single video nearly everything is about its format, but not
        // all of it.
        let one = Choice::Preset(Preset::Best);
        for choice in [&one, &list] {
            for kind in [
                FailureKind::Disk,
                FailureKind::Internal,
                FailureKind::Refused,
            ] {
                let text = of(choice, kind, FailureFacts::default());
                assert!(!text.contains("quality"), "{text}");
                assert!(!text.contains("the core's words"), "{text}");
            }
        }
    }
}
