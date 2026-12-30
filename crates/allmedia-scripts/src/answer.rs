//! What a script answers, checked value by value and turned into our types.

use std::collections::HashSet;

use allmedia_extract::{
    ExtractError, Extraction, Url,
    types::{
        Author, FileInfo, Format, FormatKind, Headers, MediaInfo, Playlist, PlaylistEntry,
        Protocol, Subtitle, Thumbnail,
    },
};
use allmedia_js::Value;
use tracing::debug;

use crate::{
    Failure, Fault, Limits,
    fault::cut,
    fields::{Fields, size},
    hosts::over_https,
    run::without_login,
};

/// Titles and names people read, in characters.
const TITLE: usize = 500;
const DESCRIPTION: usize = 10_000;
/// Codecs, notes and the like, in characters.
const LABEL: usize = 64;
/// Ids, in bytes.
const ID: usize = 256;
/// A script's own words on what went wrong, in characters.
const MESSAGE: usize = 200;
/// The largest whole number a script can hold for certain.
const COUNT: u64 = (1 << 53) - 1;
/// The end of the year 9999, in seconds.
const TIME: u64 = 253_402_300_799;
/// 31 days in milliseconds. No recording is longer.
const DURATION: u64 = 31 * 24 * 60 * 60 * 1000;

/// What a script wants next.
#[derive(Debug, PartialEq)]
pub(crate) enum Answer {
    /// Make this request, and hand the state back with the reply.
    Ask(Request, Value),
    Done(Extraction),
}

#[derive(Debug, PartialEq)]
pub(crate) struct Request {
    pub(crate) url: Url,
    pub(crate) headers: Headers,
    /// `Some` for a POST.
    pub(crate) body: Option<String>,
}

/// Who asks for what: this is filled in by the host and not by the script.
#[derive(Clone, Copy)]
pub(crate) struct Asked<'a> {
    pub(crate) extractor: &'static str,
    /// The link as the script was given it.
    pub(crate) link: &'a Url,
}

impl Answer {
    pub(crate) fn read(asked: Asked<'_>, answer: Value, limits: &Limits) -> Result<Self, Failure> {
        if size(&answer) > limits.answer_bytes {
            return Err(Fault::TooLarge("the script's answer", limits.answer_bytes).into());
        }
        let mut fields = Fields::answer(&answer)?;
        const KINDS: [&str; 6] = ["request", "media", "playlist", "file", "redirect", "error"];
        let mut there = KINDS.into_iter().filter(|kind| fields.has(kind));
        let (Some(kind), None) = (there.next(), there.next()) else {
            let what = format!("it has not exactly one of {}", KINDS.join(", "));
            return Err(Fault::Answer(what).into());
        };
        let answer = match kind {
            "request" => {
                let state = fields.take("state").cloned().unwrap_or(Value::Null);
                if size(&state) > limits.state_bytes {
                    return Err(Fault::TooLarge("the script's state", limits.state_bytes).into());
                }
                Self::Ask(request(fields.inner(kind)?, limits)?, state)
            }
            "media" => {
                let mut item = fields.inner(kind)?;
                // Reported, whatever else the script says about it.
                if item.flag("drm")? {
                    return Err(Failure::Site(ExtractError::Drm));
                }
                Self::Done(Extraction::Media(Box::new(media(asked, item)?)))
            }
            "playlist" => Self::Done(Extraction::Playlist(playlist(asked, fields.inner(kind)?)?)),
            "file" => Self::Done(Extraction::File(Box::new(file(
                asked,
                fields.inner(kind)?,
            )?))),
            "redirect" => {
                let link = fields.link(kind)?;
                let link = fields.need(kind, link)?;
                // It would come straight back to the script, and the user
                // would get neither the media nor the built-in extractor.
                if is_same_page(&link, asked.link) {
                    return Err(fields.wrong(kind, "a link to another page").into());
                }
                Self::Done(Extraction::Redirect(link))
            }
            _ => return Err(failure(asked, fields.inner(kind)?)?),
        };
        fields.finish()?;
        Ok(answer)
    }
}

/// Whether a script would be given the same link for both.
fn is_same_page(a: &Url, b: &Url) -> bool {
    let page = |url: &Url| {
        let mut url = over_https(&without_login(url));
        url.set_fragment(None);
        url
    };
    page(a) == page(b)
}

fn request(mut fields: Fields<'_>, limits: &Limits) -> Result<Request, Failure> {
    let post = fields.one_of("method", &[("GET", false), ("POST", true)])?;
    let link = fields.link("url")?;
    let mut url = fields.need("url", link)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(fields.wrong("url", "a link without a login").into());
    }
    url.set_fragment(None);
    let headers = fields.headers("headers")?;
    let body = fields.text("body")?;
    let body = match (post.unwrap_or(false), body) {
        (true, body) => Some(body.unwrap_or_default()),
        (false, None) => None,
        (false, Some(_)) => return Err(fields.wrong("body", "part of a GET").into()),
    };
    fields.finish()?;

    let sent = url.as_str().len()
        + headers
            .iter()
            .map(|(k, v)| k.len() + v.len())
            .sum::<usize>()
        + body.as_ref().map_or(0, String::len);
    if sent > limits.request_bytes {
        return Err(Fault::TooLarge("the script's request", limits.request_bytes).into());
    }
    Ok(Request { url, headers, body })
}

/// The script's own word on why there is nothing.
fn failure(asked: Asked<'_>, mut fields: Fields<'_>) -> Result<Failure, Fault> {
    #[derive(Debug, Clone, Copy)]
    enum Kind {
        NotFound,
        Private,
        Drm,
        Geo,
        RateLimited,
        Unsupported,
        Changed,
    }
    let kinds = [
        ("not_found", Kind::NotFound),
        ("private", Kind::Private),
        ("drm", Kind::Drm),
        ("geo", Kind::Geo),
        ("rate_limited", Kind::RateLimited),
        ("unsupported", Kind::Unsupported),
        ("changed", Kind::Changed),
    ];
    let kind = fields.one_of("kind", &kinds)?;
    let kind = fields.need("kind", kind)?;
    let message = fields.words("message", MESSAGE)?.unwrap_or_default();
    let message = cut(&message, MESSAGE);
    fields.finish()?;
    // For the log only: users read our words for it.
    debug!(
        extractor = asked.extractor,
        ?kind,
        message,
        "the script found nothing"
    );

    let error = match kind {
        Kind::Changed => return Ok(Fault::Changed(message).into()),
        Kind::NotFound => ExtractError::NotFound,
        Kind::Private => ExtractError::LoginRequired,
        Kind::Drm => ExtractError::Drm,
        Kind::Geo => ExtractError::GeoBlocked,
        Kind::RateLimited => ExtractError::RateLimited,
        Kind::Unsupported => ExtractError::Unsupported(asked.link.clone()),
    };
    Ok(Failure::Site(error))
}

fn media(asked: Asked<'_>, mut fields: Fields<'_>) -> Result<MediaInfo, Fault> {
    let drm = fields.flag("drm")?;
    let id = fields.name("id", ID)?;
    let id = fields.need("id", id)?;
    let formats = fields.list("formats", format)?;
    // Of protected media nothing is fetched, so there may be none to name.
    if formats.is_empty() && !drm {
        return Err(fields.wrong("formats", "a list with a format"));
    }
    let mut ids = HashSet::new();
    if let Some(twice) = formats.iter().find(|format| !ids.insert(&format.id)) {
        let what = format!("a list without `{}` twice", twice.id);
        return Err(fields.wrong("formats", &what));
    }
    let info = MediaInfo {
        extractor: asked.extractor.into(),
        title: fields.words("title", TITLE)?.unwrap_or_else(|| id.clone()),
        id,
        webpage_url: page(asked, &mut fields)?,
        uploader: fields.object("uploader")?.map(author).transpose()?,
        description: fields.words("description", DESCRIPTION)?,
        timestamp: fields.whole("timestamp", TIME)?.map(|time| time as i64),
        duration_ms: fields.whole("duration_ms", DURATION)?,
        thumbnails: fields.list("thumbnails", thumbnail)?,
        formats,
        subtitles: fields.list("subtitles", subtitle)?,
        http_headers: fields.headers("http_headers")?,
        drm,
        is_live: fields.flag("is_live")?,
        left_out: vec![],
    };
    fields.finish()?;
    Ok(info)
}

/// The page of the item: the user's link, unless the script knows a better one.
fn page(asked: Asked<'_>, fields: &mut Fields<'_>) -> Result<Url, Fault> {
    let page = fields.link("webpage_url")?;
    Ok(page.unwrap_or_else(|| asked.link.clone()))
}

fn author(mut fields: Fields<'_>) -> Result<Author, Fault> {
    let name = fields.words("name", TITLE)?;
    let author = Author {
        name: fields.need("name", name)?,
        id: fields.name("id", ID)?,
        url: fields.link("url")?,
    };
    fields.finish()?;
    Ok(author)
}

fn thumbnail(mut fields: Fields<'_>) -> Result<Thumbnail, Fault> {
    let url = fields.link("url")?;
    let thumbnail = Thumbnail {
        url: fields.need("url", url)?,
        width: fields.small("width")?,
        height: fields.small("height")?,
    };
    fields.finish()?;
    Ok(thumbnail)
}

fn subtitle(mut fields: Fields<'_>) -> Result<Subtitle, Fault> {
    let lang = fields.name("lang", LABEL)?;
    let url = fields.link("url")?;
    let subtitle = Subtitle {
        lang: fields.need("lang", lang)?,
        url: fields.need("url", url)?,
        ext: ext(&mut fields)?,
        auto_generated: fields.flag("auto_generated")?,
    };
    fields.finish()?;
    Ok(subtitle)
}

/// The end of a file name, so letters and digits only.
fn ext(fields: &mut Fields<'_>) -> Result<String, Fault> {
    let ext = fields.name("ext", 10)?;
    let ext = fields.need("ext", ext)?;
    match ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        true => Ok(ext.to_ascii_lowercase()),
        false => Err(fields.wrong("ext", "an extension such as mp4")),
    }
}

fn format(mut fields: Fields<'_>) -> Result<Format, Fault> {
    let id = fields.name("id", ID)?;
    let kinds = [
        ("muxed", FormatKind::Muxed),
        ("video_only", FormatKind::VideoOnly),
        ("audio_only", FormatKind::AudioOnly),
    ];
    let kind = fields.one_of("kind", &kinds)?;
    let protocols = [
        ("http", Protocol::Http),
        ("hls", Protocol::Hls),
        ("dash", Protocol::Dash),
    ];
    let url = fields.link("url")?;
    let format = Format {
        id: fields.need("id", id)?,
        kind: fields.need("kind", kind)?,
        protocol: fields
            .one_of("protocol", &protocols)?
            .unwrap_or(Protocol::Http),
        url: fields.need("url", url)?,
        track: fields.name("track", ID)?,
        ext: ext(&mut fields)?,
        vcodec: fields.words("vcodec", LABEL)?,
        acodec: fields.words("acodec", LABEL)?,
        width: fields.small("width")?,
        height: fields.small("height")?,
        fps: fields.number("fps", 0.0..=1000.0)?.map(|fps| fps as f32),
        tbr_kbps: fields.small("tbr_kbps")?,
        filesize: fields.whole("filesize", COUNT)?,
        language: fields.name("language", LABEL)?,
        note: fields.words("note", LABEL)?,
        http_headers: fields.headers("http_headers")?,
    };
    fields.finish()?;
    Ok(format)
}

fn playlist(asked: Asked<'_>, mut fields: Fields<'_>) -> Result<Playlist, Failure> {
    let id = fields.name("id", ID)?;
    let entry = |mut entry: Fields<'_>| {
        let link = entry.link("url")?;
        let read = match (link, entry.object("media")?) {
            (Some(url), None) => PlaylistEntry::link(url),
            (None, Some(item)) => PlaylistEntry::Media(Box::new(media(asked, item)?)),
            _ => return Err(entry.wrong("url", "there alone, nor is `media`")),
        };
        entry.finish()?;
        Ok(read)
    };
    let entries = fields.list("entries", entry)?;
    if entries.is_empty() {
        return Err(fields.wrong("entries", "a list with an entry").into());
    }
    let playlist = Playlist {
        extractor: asked.extractor.into(),
        id: fields.need("id", id)?,
        title: fields.words("title", TITLE)?,
        webpage_url: page(asked, &mut fields)?,
        entries,
        left_out: vec![],
    };
    fields.finish()?;
    // One protected item is marked in the list and leaves the others to the
    // user. Only when there are no others is it the answer for the link.
    let protected = |entry: &PlaylistEntry| matches!(entry, PlaylistEntry::Media(item) if item.drm);
    match playlist.entries.iter().all(protected) {
        true => Err(Failure::Site(ExtractError::Drm)),
        false => Ok(playlist),
    }
}

fn file(asked: Asked<'_>, mut fields: Fields<'_>) -> Result<FileInfo, Fault> {
    let name = fields.words("name", TITLE)?;
    let name = fields.need("name", name)?;
    let url = fields.link("url")?;
    let url = fields.need("url", url)?;
    let page = page(asked, &mut fields)?;
    let mut info = FileInfo::new(asked.extractor, name, url, page);
    info.size = fields.whole("size", COUNT)?;
    info.http_headers = fields.headers("http_headers")?;
    fields.finish()?;
    Ok(info)
}
