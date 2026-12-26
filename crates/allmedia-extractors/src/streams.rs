//! Not a site: turns the streams a site lists into the qualities inside them.
//!
//! A site's own code reads what the site says and does no more requests: it
//! lists a stream as one format whose link is the manifest. [`open`] and
//! [`open_video`] then read the manifest and put its qualities in the place
//! of that format, beside the plain files the site offers.
//!
//! - **One manifest per video.** Where a site has several (HLS and DASH, or
//!   two names for a stream), they hold the same video, so the first is
//!   enough. The next is asked for only if that one can't be read. A site
//!   lists the one to use first.
//! - **A plain file goes before a stream of the same size.** It is one file,
//!   and its download can be split and resumed. The selector would take the
//!   stream if that states a frame rate or a higher bitrate, so a quality
//!   that a file has as well is left out.
//! - **The best file has a size.** Without one it would never be taken, and
//!   nobody could tell which quality it stands for. Where the site doesn't
//!   say, the file itself is asked. A file that doesn't tell either stands for
//!   no quality, and the best of the stream is taken.
//! - **Files do without the stream.** If it can't be read or is protected,
//!   the files are offered and the log says why. When the stream is all there
//!   is, that is the error.

use allmedia_extract::{
    ExtractCx, ExtractError, Extraction,
    manifest::{self, Offer},
    types::{Format, FormatKind, MediaInfo, PlaylistEntry, Protocol},
};
use tracing::{debug, warn};

use crate::frame;

/// Opens the streams of every video in `found`.
///
/// A video in a playlist that turns out to have nothing to download, or whose
/// server fails, is left out, and the title says so. If nothing else is in it,
/// that is the error. Asked to wait, we ask for none of the others either: the
/// whole list is there later.
pub(crate) async fn open(
    cx: &ExtractCx,
    mut found: Extraction,
) -> Result<Extraction, ExtractError> {
    match &mut found {
        Extraction::Media(info) => open_video(cx, info).await?,
        Extraction::Playlist(list) => {
            let (mut refusal, mut failure) = (None, None);
            let (mut protected, mut closed) = (0, 0);
            let mut entries = Vec::with_capacity(list.entries.len());
            for mut entry in std::mem::take(&mut list.entries) {
                if let PlaylistEntry::Media(info) = &mut entry
                    && let Err(error) = open_video(cx, info).await
                {
                    if matches!(error, ExtractError::RateLimited) {
                        return Err(error);
                    }
                    warn!(extractor = %info.extractor, id = %info.id, %error, "video left out");
                    match error {
                        ExtractError::Drm => protected += 1,
                        _ => closed += 1,
                    }
                    if is_final(&error) {
                        keep_worse(&mut refusal, error);
                    } else {
                        failure.get_or_insert(error);
                    }
                    continue;
                }
                entries.push(entry);
            }
            // What may be over later goes before what stays.
            if let (true, Some(error)) = (entries.is_empty(), failure.or(refusal)) {
                return Err(error);
            }
            list.entries = entries;
            if let Some(left_out) = left_out(protected, closed) {
                let title = list.title.as_deref().unwrap_or(&list.id);
                list.title = Some(format!("{title} ({left_out})"));
            }
        }
        _ => {}
    }
    Ok(found)
}

/// Says in words for the title which videos are missing: those under DRM, and
/// those the site didn't give for another reason.
fn left_out(protected: usize, closed: usize) -> Option<String> {
    let videos = |n: usize| if n == 1 { "video" } else { "videos" };
    let mut parts = Vec::new();
    if protected > 0 {
        parts.push(format!("{protected} protected {}", videos(protected)));
    }
    if closed > 0 {
        let doesnt = if closed == 1 { "doesn't" } else { "don't" };
        parts.push(format!("{closed} {} that {doesnt} open", videos(closed)));
    }
    (!parts.is_empty()).then(|| format!("without {}", parts.join(" and ")))
}

/// Puts the qualities inside the streams of `info` in the place of the
/// streams. Every format that is no plain file is taken for a manifest of the
/// whole video. What the site says of it counts for its qualities too: that
/// the video has no sound, and the note.
pub(crate) async fn open_video(cx: &ExtractCx, info: &mut MediaInfo) -> Result<(), ExtractError> {
    open_video_until(cx, info, |_| false).await
}

/// [`open_video`], where after some errors the next manifest is not asked for:
/// those for which `is_enough` holds.
pub(crate) async fn open_video_until(
    cx: &ExtractCx,
    info: &mut MediaInfo,
    is_enough: fn(&ExtractError) -> bool,
) -> Result<(), ExtractError> {
    let (files, streams): (Vec<Format>, Vec<Format>) = std::mem::take(&mut info.formats)
        .into_iter()
        .partition(|f| f.protocol == Protocol::Http);
    if streams.is_empty() {
        info.formats = files;
        return Ok(());
    }
    let headers: Vec<(String, String)> = info.http_headers.clone().into_iter().collect();
    let mut refusal = None;
    for stream in &streams {
        match manifest::read(cx, &stream.url, &headers).await {
            Ok(offer) => {
                info.duration_ms = info.duration_ms.or(offer.duration_ms);
                info.is_live = offer.is_live;
                info.formats = beside(cx, files, stream, offer, &headers).await;
                return Ok(());
            }
            Err(error) => {
                debug!(extractor = %info.extractor, url = %stream.url, %error, "stream not read");
                let error = match error.http_status() {
                    Some(429) => ExtractError::RateLimited,
                    _ => error,
                };
                // Asked to wait, or told that the video is protected, we don't
                // try another way to it.
                let is_last = matches!(error, ExtractError::RateLimited | ExtractError::Drm)
                    || is_enough(&error);
                keep_worse(&mut refusal, error);
                if is_last {
                    break;
                }
            }
        }
    }
    match refusal {
        Some(error) if files.is_empty() => Err(error),
        error => {
            if let Some(error) = error {
                warn!(
                    extractor = %info.extractor, id = %info.id, %error,
                    "only the files are offered, not the stream"
                );
            }
            info.formats = files;
            Ok(())
        }
    }
}

/// The qualities of a stream that no file has, and then the files.
async fn beside(
    cx: &ExtractCx,
    mut files: Vec<Format>,
    stream: &Format,
    offer: Offer,
    headers: &[(String, String)],
) -> Vec<Format> {
    let mut formats = offer.formats;
    let silent = !stream.kind.has_audio();
    for format in formats.iter_mut().filter(|f| f.kind.has_video()) {
        // A playlist that names no codecs doesn't say that there is no sound.
        if silent && format.acodec.is_none() {
            format.kind = FormatKind::VideoOnly;
        }
        if stream.note.is_some() {
            format.note.clone_from(&stream.note);
        }
    }
    let has_sound = formats.iter().any(|f| f.kind.has_audio());
    // Sites list the best file last.
    if let Some(best) = files.iter_mut().rfind(|f| is_whole(f, has_sound))
        && size(best).is_none()
        && let Some((width, height)) = frame::of_file(cx, &best.url, headers).await
    {
        best.width = Some(width);
        best.height = Some(height);
    }
    formats.retain(|f| !files.iter().any(|file| replaces(file, f, has_sound)));
    formats.extend(files);
    manifest::unique_ids(&mut formats);
    formats
}

/// Whether `file` is a video with all the stream has. `has_sound` is whether
/// that has any, in a quality or apart: a silent file does not replace it.
fn is_whole(file: &Format, has_sound: bool) -> bool {
    file.kind.has_video() && (file.kind.has_audio() || !has_sound)
}

/// Whether `file` makes a quality of the stream needless.
fn replaces(file: &Format, quality: &Format, has_sound: bool) -> bool {
    is_whole(file, has_sound)
        && quality.kind.has_video()
        && matches!((size(file), size(quality)), (Some(a), Some(b)) if is_same_size(a, b))
}

fn size(format: &Format) -> Option<(u32, u32)> {
    format.width.zip(format.height)
}

/// Whether two frames are one size of a video. Encoders round a side to a
/// multiple of 2 or more, each in its own way: 480 by 852 and 480 by 854.
fn is_same_size(a: (u32, u32), b: (u32, u32)) -> bool {
    let near = |a: u32, b: u32| u64::from(a.abs_diff(b)) * 50 <= u64::from(a.max(b));
    near(a.0, b.0) && near(a.1, b.1)
}

/// Asking again would bring the same answer.
fn is_final(error: &ExtractError) -> bool {
    match error {
        ExtractError::RateLimited => false,
        ExtractError::Net(_) => error.http_status().is_some_and(|s| (400..500).contains(&s)),
        _ => true,
    }
}

/// Of two reasons why there is nothing to download, the one to tell: DRM, or
/// else the first.
fn keep_worse(kept: &mut Option<ExtractError>, error: ExtractError) {
    if kept.is_none() || matches!(error, ExtractError::Drm) {
        *kept = Some(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::{Url, util::new_format};

    fn format(kind: FormatKind, size: Option<(u32, u32)>) -> Format {
        let url = Url::parse("https://cdn.example/a").expect("url");
        Format {
            kind,
            width: size.map(|s| s.0),
            height: size.map(|s| s.1),
            ..new_format("a", url, "mp4")
        }
    }

    #[test]
    fn what_a_title_says_is_missing() {
        for (protected, closed, want) in [
            (0, 0, None),
            (1, 0, Some("without 1 protected video")),
            (0, 1, Some("without 1 video that doesn't open")),
            (
                3,
                2,
                Some("without 3 protected videos and 2 videos that don't open"),
            ),
        ] {
            assert_eq!(left_out(protected, closed).as_deref(), want);
        }
    }

    #[test]
    fn which_files_replace_a_quality() {
        use FormatKind::{AudioOnly, Muxed, VideoOnly};
        let quality = format(VideoOnly, Some((720, 1280)));
        for (file, size, has_sound, want) in [
            (Muxed, Some((720, 1280)), true, true),
            (Muxed, Some((720, 1278)), true, true),
            (Muxed, Some((640, 1138)), true, false),
            (Muxed, Some((1080, 1920)), true, false),
            // Another shape: some other cut of the video.
            (Muxed, Some((720, 720)), true, false),
            // It may be any.
            (Muxed, None, true, false),
            (VideoOnly, Some((720, 1280)), true, false),
            (VideoOnly, None, true, false),
            (VideoOnly, Some((720, 1280)), false, true),
            (AudioOnly, None, true, false),
        ] {
            let got = replaces(&format(file, size), &quality, has_sound);
            assert_eq!(got, want, "{file:?} {size:?} {has_sound}");
        }
        // The sound of a stream has no file to replace it, and a quality of
        // unknown size may be any too.
        let sound = format(AudioOnly, None);
        assert!(!replaces(&format(Muxed, None), &sound, true));
        let unknown = format(Muxed, None);
        assert!(!replaces(&format(Muxed, Some((720, 1280))), &unknown, true));
    }

    #[test]
    fn sizes_that_are_rounded_differently() {
        assert!(is_same_size((480, 852), (480, 854)));
        assert!(is_same_size((720, 1042), (720, 1042)));
        assert!(!is_same_size((264, 480), (238, 432)));
        assert!(!is_same_size((720, 1280), (736, 1308)));
        assert!(is_same_size((u32::MAX, 1), (u32::MAX, 1)));
    }
}
