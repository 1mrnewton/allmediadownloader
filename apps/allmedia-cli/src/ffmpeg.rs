//! What to do about a download that needs ffmpeg when there is none: how to
//! get it, and which of the formats on the page can be had without.
//!
//! The core tells at the first look at a page, before anything is downloaded.
//! Only then does this look at it again, with a core of its own that leaves
//! nothing behind.

use std::time::Duration;

use allmedia_core::{
    AddRequest, Ask, Core, CoreHandle, Ffmpeg, Format, FormatKind, FormatOffer, FormatPick,
    JobState, MediaInfo, Offers,
};
use allmedia_extract::{Selection, Selector};
use tokio::{sync::broadcast::error::RecvError, time::timeout};

use crate::{info, paths};

/// What is wrong.
pub(crate) const NEEDED: &str =
    "this format needs ffmpeg to become one file, and there is none here that can be used";

/// How to get it. This tool installs nothing.
pub(crate) const HOW: &str = if cfg!(target_os = "macos") {
    "Install it with `brew install ffmpeg`, say, or from https://ffmpeg.org/download.html, \
     and run the same command again."
} else if cfg!(windows) {
    "Install it with `winget install ffmpeg`, say, or from https://ffmpeg.org/download.html, \
     and run the same command again."
} else {
    "Install it with `sudo apt install ffmpeg` or as your system does it, and run the same \
     command again."
};

/// How long to look for another format. The advice is good without one.
const WAIT: Duration = Duration::from_secs(15);

/// What to do now. `asked` is the format that the user asked for, if any.
pub(crate) async fn advice(link: AddRequest, asked: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Ok(core) = Core::spawn(info::config()).await {
        parts.extend(core.ffmpeg(false).await.ok().and_then(|it| of_no_use(&it)));
        parts.push(HOW.to_owned());
        let way = timeout(WAIT, way_around(&core, link, asked)).await;
        parts.extend(way.ok().flatten());
        // An error means it has stopped already.
        let _ = core.shutdown().await;
    } else {
        parts.push(HOW.to_owned());
    }
    parts.join(" ")
}

/// Why the one that is there is not used. Who has one would not look for the
/// fault there.
fn of_no_use(ffmpeg: &Ffmpeg) -> Option<String> {
    let passed = ffmpeg.passed_over.first()?;
    let program = passed.program.display();
    Some(format!("{program} can't be used: {}.", passed.reason))
}

/// Looks at the page for a format that can be had.
async fn way_around(core: &CoreHandle, link: AddRequest, asked: Option<&str>) -> Option<String> {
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
        Offers::Media { info, formats, .. } => instead(&info, &formats, asked),
        _ => None,
    }
}

/// The best of what can be had of `info`, and the `-f` that picks it.
/// `offers` says of each format whether it can.
fn instead(info: &MediaInfo, offers: &[FormatOffer], asked: Option<&str>) -> Option<String> {
    let formats = || info.formats.iter().zip(offers);
    // With its sound, if there is one.
    let whole = formats().filter_map(|(format, offer)| {
        let pick = offer.with_sound.as_ref().unwrap_or(&offer.alone);
        Some((format, pick.as_ref().ok()?)).filter(|(format, _)| format.kind.has_video())
    });
    let alone = |kind| {
        let of_kind = formats().filter(move |(format, _)| format.kind == kind);
        of_kind.filter_map(|(format, offer)| Some((format, offer.alone.as_ref().ok()?)))
    };
    let whole = best(info, "bv*", whole.collect());
    let sound = best(info, "ba", alone(FormatKind::AudioOnly).collect());
    let picture = best(info, "bv", alone(FormatKind::VideoOnly).collect());

    let works = |way| format!("Without ffmpeg, {way} works.");
    let gets = |part| move |way| format!("Without ffmpeg, {way} gets the {part} alone.");
    let has_picture = info.formats.iter().any(|f| f.kind.has_video());
    if !has_picture || asked.is_some_and(|asked| is_for_sound(info, asked)) {
        // Nobody misses the picture, and one without its sound is no help.
        return sound.map(works);
    }
    let part = || sound.map(gets("sound")).or(picture.map(gets("picture")));
    whole.map(works).or_else(part)
}

/// Whether `-f` with this text takes sound alone.
fn is_for_sound(info: &MediaInfo, asked: &str) -> bool {
    let Ok(selector) = Selector::parse(asked) else {
        return false;
    };
    let taken = selector.select(&info.formats, info.duration_ms);
    matches!(taken, Some(Selection::Single(format)) if format.kind == FormatKind::AudioOnly)
}

/// The best of `formats`, by what the selector `best_of` says of them, as an
/// option that can be typed.
fn best(info: &MediaInfo, best_of: &str, formats: Vec<(&Format, &FormatPick)>) -> Option<String> {
    let all: Vec<Format> = formats
        .iter()
        .map(|(format, _)| (*format).clone())
        .collect();
    let selector = Selector::parse(best_of).ok()?;
    let id = match selector.select(&all, info.duration_ms)? {
        Selection::Single(format) => &format.id,
        Selection::Merge { video, .. } => &video.id,
    };
    let (_, pick) = formats.iter().find(|(format, _)| format.id == *id)?;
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
