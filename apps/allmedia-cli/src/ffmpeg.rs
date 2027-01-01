//! What to do about a download that needs ffmpeg when there is none: how to
//! get it, and which of the formats on the page can be had without.
//!
//! The core tells at the first look at a page, before anything is downloaded.
//! Only then does this look at it again, with a core of its own that leaves
//! nothing behind.

use allmedia_core::{
    AddRequest, Core, CoreHandle, Ffmpeg, Format, FormatKind, FormatPick, MediaInfo, Offers,
    Protocol, Quality,
};
use tokio::time::timeout;

use crate::{
    formats::{Page, WAIT, best, best_at, is_for_sound},
    info,
};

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

/// How many pairs of a picture and a sound the core is asked about. It answers
/// from what it has read by then.
const MOST_PAIRS: usize = 100;

/// What to do now. `asked` is the format that the user asked for, if any, and
/// `failed` are the ids of the one that was begun with, if it came to that.
pub(crate) async fn advice(link: AddRequest, asked: Option<&str>, failed: &[String]) -> String {
    let mut parts = Vec::new();
    if let Ok(core) = Core::spawn(info::config()).await {
        parts.extend(core.ffmpeg(false).await.ok().and_then(|it| of_no_use(&it)));
        let way = timeout(WAIT, way_around(&core, link, asked, failed)).await;
        let way = way.ok().flatten();
        // Whoever can have it all without needs no advice to install anything.
        if !way.as_ref().is_some_and(|way| way.is_enough) {
            parts.push(HOW.to_owned());
        }
        parts.extend(way.map(|way| way.words));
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

/// A format that can be had as it is.
struct Way {
    words: String,
    /// It is all that was asked for, in another quality at most, and it is
    /// known what the one that was asked for lacks.
    is_enough: bool,
}

/// Looks at the page for a format that can be had.
async fn way_around(
    core: &CoreHandle,
    link: AddRequest,
    asked: Option<&str>,
    failed: &[String],
) -> Option<Way> {
    let page = Page::look(core, link).await?;
    let mut pairs = Vec::new();
    if !page
        .whole()
        .any(|(_, pick)| is_sure_to_work(&page, pick, failed))
    {
        let asked = sure_pairs(&page, failed).map(Quality::Selector).collect();
        if let Ok(Offers::Media { qualities, .. }) = core.offers(page.id, asked).await {
            pairs.extend(qualities.into_iter().flatten());
        }
    }
    instead(&page, &pairs, asked, failed)
}

/// Each picture with each sound that the page tells enough of. The core names
/// one sound for a picture, and that can be one that nobody knows much about.
fn sure_pairs(page: &Page, failed: &[String]) -> impl Iterator<Item = String> {
    let sure = |kind| {
        let of_kind = page.alone(kind);
        of_kind.filter(|(_, pick)| is_sure_to_work(page, pick, failed))
    };
    let sounds: Vec<_> = sure(FormatKind::AudioOnly).map(|(f, _)| &f.id).collect();
    let pictures: Vec<_> = sure(FormatKind::VideoOnly).map(|(f, _)| &f.id).collect();
    let pairs = pictures.into_iter().flat_map(move |picture| {
        let pair = move |sound| format!("{picture}+{sound}");
        sounds.clone().into_iter().map(pair)
    });
    pairs.take(MOST_PAIRS)
}

/// The best of what can be had of the page, and the `-f` that picks it.
/// `pairs` are some that the offers of the page don't name.
fn instead(
    page: &Page,
    pairs: &[FormatPick],
    asked: Option<&str>,
    failed: &[String],
) -> Option<Way> {
    let info = &page.info;
    let is_sure = |(_, pick): &(&Format, &FormatPick)| is_sure_to_work(page, pick, failed);
    let whole: Vec<_> = page.whole().filter(is_sure).collect();
    let alone = |kind| page.alone(kind).filter(is_sure).collect::<Vec<_>>();
    let whole = best(info, "bv*", &whole).or_else(|| best_pair(info, pairs));
    let sound = best(info, "ba", &alone(FormatKind::AudioOnly));
    let picture = best(info, "bv", &alone(FormatKind::VideoOnly));

    let mut failed = info.formats.iter().filter(|f| failed.contains(&f.id));
    let is_known = failed.all(tells);
    let works = |way| Way {
        words: format!("Without ffmpeg, {way} works."),
        is_enough: is_known,
    };
    let gets = |part| {
        move |way| Way {
            words: format!("Without ffmpeg, {way} gets the {part} alone."),
            is_enough: false,
        }
    };
    let has_picture = info.formats.iter().any(|f| f.kind.has_video());
    if !has_picture || asked.is_some_and(|asked| is_for_sound(info, asked)) {
        // Nobody misses the picture, and one without its sound is no help.
        return sound.map(works);
    }
    let part = || sound.map(gets("sound")).or(picture.map(gets("picture")));
    whole.map(works).or_else(part)
}

/// The best picture of `pairs` with the best of the sounds that go with it.
fn best_pair(info: &MediaInfo, pairs: &[FormatPick]) -> Option<String> {
    // Each pair once as its picture, and once as its sound.
    let parts = |at: usize| {
        let part = move |pair: &'_ FormatPick| {
            let id = pair.ids.get(at)?;
            info.formats.iter().find(|format| format.id == *id)
        };
        pairs
            .iter()
            .filter_map(move |pair| Some((part(pair)?, pair)))
    };
    let pictures: Vec<_> = parts(0).collect();
    let (picture, _) = pictures[best_at(info, "bv", &pictures)?];
    let sounds = parts(1).filter(|(_, pair)| pair.ids[0] == picture.id);
    best(info, "ba", &sounds.collect::<Vec<_>>())
}

/// Whether `pick`, which the page's offers say can be had, is worth a promise. An
/// offer goes by what the page says is in a format, and by a guess if it
/// doesn't say.
fn is_sure_to_work(page: &Page, pick: &FormatPick, failed: &[String]) -> bool {
    let formats = &page.info.formats;
    let has_failed = |format: &Format| failed.contains(&format.id);
    // If nothing on the page explains the failure, the pieces have told of it,
    // and it can be any of the parts.
    let is_expected = page
        .formats()
        .any(|(f, offer)| has_failed(f) && offer.alone.is_err());
    if !failed.is_empty() && !is_expected {
        let mut parts = formats.iter().filter(|f| has_failed(f));
        // If the page did say what is in them, that is wrong, and what it says
        // of the others is worth no more.
        if parts.all(tells) || pick.ids.iter().any(|id| failed.contains(id)) {
            return false;
        }
    }
    let mut parts = formats.iter().filter(|f| pick.ids.contains(&f.id));
    // One file is saved as it is, whatever is in it.
    let is_file = |format: &Format| pick.ids.len() == 1 && format.protocol == Protocol::Http;
    pick.ids != failed && parts.all(|format| is_file(format) || tells(format))
}

/// Whether the page says what the picture and the sound of this format are.
fn tells(format: &Format) -> bool {
    let is_said = |codec: &Option<String>| codec.as_deref().is_some_and(|c| !c.trim().is_empty());
    (!format.kind.has_video() || is_said(&format.vcodec))
        && (!format.kind.has_audio() || is_said(&format.acodec))
}
