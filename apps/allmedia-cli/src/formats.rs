//! Another look at a page whose formats did not give what was asked for: what
//! there is instead, and the `-f` that takes it.

use std::time::Duration;

use allmedia_core::{
    AddRequest, Ask, Core, CoreHandle, Format, FormatKind, FormatOffer, FormatPick, JobId,
    JobState, MediaInfo, Offers,
};
use allmedia_extract::{Selection, Selector};
use tokio::{sync::broadcast::error::RecvError, time::timeout};

use crate::{info, paths};

/// How long to look for another format. The advice is good without one.
pub(crate) const WAIT: Duration = Duration::from_secs(15);

/// How many formats are named. `amd info` lists them all.
const NAMED: usize = 3;

/// What the core says when the page has nothing that the user's `-f` takes.
/// Only its words tell.
const NO_MATCH: [&str; 2] = [
    "no format matches the chosen quality",
    "the video and its sound are separate here, and the chosen quality asks for one file with both",
];

/// Where the formats are, for when a look tells no more.
pub(crate) const LISTED: &str = "`amd info <link>` lists the formats there are.";

/// The same for an item of a list, which has formats of its own.
pub(crate) const OF_ITEMS: &str =
    "Without -f, each item is downloaded in the best quality that it has.";

/// Whether a download failed for the format that was asked for alone.
pub(crate) fn is_no_match(reason: &str) -> bool {
    NO_MATCH.contains(&reason)
}

/// The formats of a page, and of each whether it can be had here.
pub(crate) struct Page {
    /// The job that holds them. It waits for a choice that never comes.
    pub(crate) id: JobId,
    pub(crate) info: Box<MediaInfo>,
    pub(crate) offers: Vec<FormatOffer>,
}

impl Page {
    /// Looks at the page. `core` is one that leaves nothing behind.
    pub(crate) async fn look(core: &CoreHandle, link: AddRequest) -> Option<Self> {
        let mut events = core.subscribe();
        let mut request = AddRequest::new(link.url);
        request.headers = link.headers;
        request.ask = Ask::Always;
        // If the link should lead to something else by now, that is not begun in
        // a folder of the user's.
        request.dir = Some(paths::records());
        (request.expand, request.open_torrent) = (false, false);
        let id = core.add(request).await.ok()?;
        loop {
            let jobs = core.list().await.ok()?;
            let job = jobs.into_iter().find(|job| job.id == id)?;
            if job.details.awaiting_choice {
                break;
            }
            if !matches!(job.state, JobState::Queued | JobState::Probing) {
                let _ = core.remove(id, true).await;
                return None;
            }
            if let Err(RecvError::Closed) = events.recv().await {
                return None;
            }
        }
        match core.offers(id, Vec::new()).await.ok()? {
            Offers::Media { info, formats, .. } => Some(Self {
                id,
                info,
                offers: formats,
            }),
            _ => None,
        }
    }

    pub(crate) fn formats(&self) -> impl Iterator<Item = (&Format, &FormatOffer)> {
        self.info.formats.iter().zip(&self.offers)
    }

    /// The pictures that can be had, each with its sound if there is one.
    pub(crate) fn whole(&self) -> impl Iterator<Item = (&Format, &FormatPick)> {
        let pictures = self.formats().filter(|(format, _)| format.kind.has_video());
        pictures.filter_map(|(format, offer)| {
            let pick = offer.with_sound.as_ref().unwrap_or(&offer.alone);
            Some((format, pick.as_ref().ok()?))
        })
    }

    /// What can be had of this kind by itself.
    pub(crate) fn alone(&self, kind: FormatKind) -> impl Iterator<Item = (&Format, &FormatPick)> {
        let of_kind = self
            .formats()
            .filter(move |(format, _)| format.kind == kind);
        of_kind.filter_map(|(format, offer)| Some((format, offer.alone.as_ref().ok()?)))
    }
}

/// What to do about an `asked` format that the page doesn't have: the best of
/// those that it has.
pub(crate) async fn advice(link: AddRequest, asked: &str) -> String {
    let Ok(core) = Core::spawn(info::config()).await else {
        return LISTED.to_owned();
    };
    let page = timeout(WAIT, Page::look(&core, link)).await;
    // An error means it has stopped already.
    let _ = core.shutdown().await;
    let offered = page.ok().flatten().and_then(|page| offered(&page, asked));
    offered.unwrap_or_else(|| LISTED.to_owned())
}

/// Names the best of what can be had. `None`: nothing can, or not by a `-f`.
fn offered(page: &Page, asked: &str) -> Option<String> {
    let info = &page.info;
    let whole: Vec<_> = page.whole().collect();
    let sounds: Vec<_> = page.alone(FormatKind::AudioOnly).collect();
    let has_sounds = info.formats.iter().any(|f| f.kind == FormatKind::AudioOnly);
    let wants_sound = wants_sound(info, asked);
    let named = match whole.is_empty() || (wants_sound && !sounds.is_empty()) {
        true => best_few(info, "ba", sounds),
        false => best_few(info, "bv*", whole),
    };
    if named.is_empty() {
        return None;
    }
    let none = match wants_sound && !has_sounds {
        true => "It has no sound on its own. ",
        false => "",
    };
    Some(format!(
        "{none}The best that this link offers: {}. `amd info <link>` lists them all.",
        named.join(", ")
    ))
}

/// Whether `asked` is about sound alone, whether or not there is any: then it
/// would take one of these formats if they were nothing else.
fn wants_sound(info: &MediaInfo, asked: &str) -> bool {
    let as_sound = |format: &Format| {
        let mut sound = format.clone();
        sound.kind = FormatKind::AudioOnly;
        sound
    };
    let sounds: Vec<Format> = info.formats.iter().map(as_sound).collect();
    let limits = asked.find('[').unwrap_or(asked.len());
    // Whatever it says of the bitrate, say, it is sound that it is about.
    let Ok(selector) = Selector::parse(&asked[..limits]) else {
        return false;
    };
    let is_id = info.formats.iter().any(|f| f.id == asked);
    !is_id && selector.select(&sounds, info.duration_ms).is_some()
}

/// The best few of `formats`, each as [`best`] has it.
fn best_few(
    info: &MediaInfo,
    best_of: &str,
    mut formats: Vec<(&Format, &FormatPick)>,
) -> Vec<String> {
    let mut named = Vec::new();
    while named.len() < NAMED
        && let Some(at) = best_at(info, best_of, &formats)
    {
        let (_, pick) = formats.remove(at);
        named.extend(option(info, pick));
    }
    named
}

/// Whether `-f` with this text takes sound alone.
pub(crate) fn is_for_sound(info: &MediaInfo, asked: &str) -> bool {
    let Ok(selector) = Selector::parse(asked) else {
        return false;
    };
    let taken = selector.select(&info.formats, info.duration_ms);
    matches!(taken, Some(Selection::Single(format)) if format.kind == FormatKind::AudioOnly)
}

/// The best of `formats`, by what the selector `best_of` says of them, as an
/// option that can be typed.
pub(crate) fn best(
    info: &MediaInfo,
    best_of: &str,
    formats: &[(&Format, &FormatPick)],
) -> Option<String> {
    let (_, pick) = formats[best_at(info, best_of, formats)?];
    option(info, pick)
}

/// Where the best of `formats` is.
pub(crate) fn best_at(
    info: &MediaInfo,
    best_of: &str,
    formats: &[(&Format, &FormatPick)],
) -> Option<usize> {
    let all: Vec<Format> = formats
        .iter()
        .map(|(format, _)| (*format).clone())
        .collect();
    let selector = Selector::parse(best_of).ok()?;
    let id = match selector.select(&all, info.duration_ms)? {
        Selection::Single(format) => &format.id,
        Selection::Merge { video, .. } => &video.id,
    };
    formats.iter().position(|(format, _)| format.id == *id)
}

/// The `-f` that takes `pick`, and what that is in a few words.
fn option(info: &MediaInfo, pick: &FormatPick) -> Option<String> {
    let text = pick.ids.join("+");
    if !picks(info, &text, &pick.ids) {
        return None;
    }
    let label = match pick.label.as_str() {
        "" => String::new(),
        label => format!(" ({label})"),
    };
    Some(format!("-f {}{label}", typed(&text)?))
}

/// Whether `-f` with this text takes these formats. An id can hold what means
/// something else there.
fn picks(info: &MediaInfo, text: &str, ids: &[String]) -> bool {
    let Ok(selector) = Selector::parse(text) else {
        return false;
    };
    let taken = match selector.select(&info.formats, info.duration_ms) {
        Some(Selection::Single(format)) => vec![&format.id],
        Some(Selection::Merge { video, audio }) => vec![&video.id, &audio.id],
        None => return false,
    };
    taken.len() == ids.len() && ids.iter().all(|id| taken.contains(&id))
}

/// The same as it is typed in a shell. `None` if that is not clear.
fn typed(text: &str) -> Option<String> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "+-_.,:@%".contains(c);
    if text.chars().all(is_plain) {
        return Some(text.to_owned());
    }
    let is_clear = |c: char| c != '\'' && !c.is_control();
    text.chars().all(is_clear).then(|| format!("'{text}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_format_is_named_as_it_can_be_typed() {
        for (text, shown) in [
            ("dash-1+dash-2", Some("dash-1+dash-2")),
            ("hls-64p-90", Some("hls-64p-90")),
            ("a b+c", Some("'a b+c'")),
            ("$(x)", Some("'$(x)'")),
            ("it's", None),
            ("a\nb", None),
        ] {
            assert_eq!(typed(text).as_deref(), shown, "{text:?}");
        }
    }
}
