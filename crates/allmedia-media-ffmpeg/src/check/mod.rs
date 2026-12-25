//! A look at each input before ffmpeg gets it.
//!
//! ffmpeg is forgiving: it copies what there is of a file that was cut
//! short and calls that a success, and it copies encrypted samples as if
//! they were media. So the backend looks first. It asks whether the file is
//! there, whether it is what the operation says it is, whether it is whole,
//! and whether it is protected. Protected media is refused, always.
//!
//! This also says which demuxer reads the file. ffmpeg is told, and never
//! left to guess: a text file with a playlist in it stays a damaged video.

mod matroska;
mod mp4;
mod ts;

use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use allmedia_media::{Container, MediaError, SubtitleFormat};

use crate::kind::Kind;

/// How much of a file's beginning is read.
const HEAD: u64 = 64 * 1024;

/// More than any subtitle file, and little enough to read whole.
const LONGEST_SUBTITLES: u64 = 64 * 1024 * 1024;

/// What is wrong with a file.
#[derive(Debug)]
enum Fault {
    CutShort,
    /// With the mark it was known by.
    Protected(String),
    Io(io::Error),
}

impl From<io::Error> for Fault {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl Fault {
    fn of(self, path: &Path) -> MediaError {
        match self {
            Self::CutShort => MediaError::unreadable(path, "it is cut short"),
            Self::Protected(mark) => MediaError::unreadable(
                path,
                format!("it is protected (DRM, \"{mark}\"), and protected media can't be copied"),
            ),
            Self::Io(error) => MediaError::input(path, &error),
        }
    }
}

/// An open input and its beginning.
struct Opened {
    file: File,
    len: u64,
    head: Vec<u8>,
}

fn open(path: &Path) -> Result<Opened, MediaError> {
    let failed = |error: io::Error| MediaError::input(path, &error);
    // Asked before opening: opening a pipe would wait for its other end.
    let meta = path.metadata().map_err(failed)?;
    if !meta.is_file() {
        return Err(MediaError::unreadable(path, "it is not a file"));
    }
    if meta.len() == 0 {
        return Err(MediaError::unreadable(path, "it is empty"));
    }
    let mut file = File::open(path).map_err(failed)?;
    let mut head = Vec::new();
    file.by_ref()
        .take(HEAD)
        .read_to_end(&mut head)
        .map_err(failed)?;
    Ok(Opened {
        file,
        len: meta.len(),
        head,
    })
}

/// What a file's beginning says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Media(Kind),
    /// Media in a container the pipeline has no name for.
    Unnamed(&'static str),
    /// No media at all.
    Foreign(&'static str),
    Unknown,
}

impl Opened {
    /// Checks a file of media and says how to read it. `said` is what the
    /// operation says it is.
    fn found(&mut self, said: Option<Container>) -> Result<Kind, String> {
        let said_kind = said.and_then(Kind::of);
        let found = match detect(&self.head) {
            // A tag comes first, and a cover in it can be larger than what
            // was read.
            Found::Unknown => id3_length(&self.head)
                .and_then(|len| self.read_at(len))
                .map_or(Found::Unknown, |after| audio_frames(&after)),
            found => found,
        };
        match (found, said, said_kind) {
            (Found::Foreign(what), ..) => Err(format!("it is {what}")),
            (Found::Media(kind), _, None) => Ok(kind),
            (Found::Media(kind), _, Some(said)) if kind == said => Ok(kind),
            (Found::Media(kind), Some(said), _) => Err(format!("it is {kind}, not {said}")),
            (Found::Unnamed(what), Some(said), _) => Err(format!("it is {what}, not {said}")),
            // ffmpeg has the last word on what is not recognised here.
            (Found::Unnamed(_) | Found::Unknown, None, _) => Ok(Kind::Other),
            (_, Some(said), Some(Kind::Mp4)) if !mp4::might_start(&self.head) => {
                Err(format!("it is not {said}"))
            }
            (_, _, Some(said)) => Ok(said),
            (_, Some(_), None) => Ok(Kind::Other),
        }
    }

    fn read_at(&mut self, at: u64) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        self.file.seek(SeekFrom::Start(at)).ok()?;
        self.file.by_ref().take(16).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    }
}

/// Checks a media file. Returns how to read it.
pub(crate) fn media(path: &Path, said: Option<Container>) -> Result<Kind, MediaError> {
    let mut opened = open(path)?;
    let kind = opened
        .found(said)
        .map_err(|reason| MediaError::unreadable(path, reason))?;
    let len = opened.len;
    let fault = |fault: Fault| fault.of(path);
    match kind {
        Kind::Mp4 => {
            let boxes = mp4::look(&mut opened.file, len).map_err(fault)?;
            if !boxes.describes_streams {
                return Err(MediaError::unreadable(path, no_description(&boxes)));
            }
        }
        Kind::Matroska => matroska::look(&mut opened.file, len).map_err(fault)?,
        Kind::Ts => scrambled(&opened.head).map_err(fault)?,
        Kind::Aac | Kind::Mp3 => announced(&opened.head).map_err(fault)?,
        Kind::Ogg | Kind::Other => {}
    }
    Ok(kind)
}

fn no_description(boxes: &mp4::Boxes) -> &'static str {
    if boxes.fragments {
        "it is a piece of a stream, and the piece that describes the stream is missing"
    } else {
        "it is not complete: the part that describes its streams is missing"
    }
}

fn scrambled(head: &[u8]) -> Result<(), Fault> {
    match ts::protection(head) {
        Some(mark) => Err(Fault::Protected(mark.into())),
        None => Ok(()),
    }
}

/// HLS sample encryption of raw audio says so in the tag before the audio.
fn announced(head: &[u8]) -> Result<(), Fault> {
    let mark = b"com.apple.streaming.audioDescription";
    if id3_length(head).is_some() && head.windows(mark.len()).any(|bytes| bytes == mark) {
        return Err(Fault::Protected("SAMPLE-AES".into()));
    }
    Ok(())
}

/// Checks the pieces of a stream. Returns how to read them once they are
/// laid end to end, and how many bytes they are together. `None` when
/// `stopped` said to stop.
pub(crate) fn pieces(
    pieces: &[PathBuf],
    said: Option<Container>,
    stopped: impl Fn() -> bool,
) -> Result<Option<(Kind, u64)>, MediaError> {
    let mut all = 0;
    let mut stream = None;
    for path in pieces {
        if stopped() {
            return Ok(None);
        }
        let mut opened = open(path)?;
        let unreadable = |reason: String| MediaError::unreadable(path, reason);
        let first = stream.is_none();
        let kind = match stream {
            None => opened.found(said).map_err(unreadable)?,
            // Pieces after the first can start in the middle of things, so
            // only what is clearly something else is turned away.
            Some(kind) => match detect(&opened.head) {
                Found::Foreign(what) | Found::Unnamed(what) => {
                    return Err(unreadable(format!("it is {what}")));
                }
                Found::Media(found) if found != kind => {
                    return Err(unreadable(format!(
                        "it is {found}, and the pieces before it are {kind}"
                    )));
                }
                _ => kind,
            },
        };
        let len = opened.len;
        let checked = match kind {
            Kind::Mp4 => mp4::look(&mut opened.file, len)
                .map(|boxes| (first && !boxes.describes_streams).then(|| no_description(&boxes))),
            // The first piece carries the length of the whole stream when
            // the pieces are ranges of one file, so "too short" says
            // nothing here.
            Kind::Matroska => match matroska::look(&mut opened.file, len) {
                Err(Fault::CutShort) => matroska::look(&mut opened.file, u64::MAX),
                other => other,
            }
            .map(|()| None),
            Kind::Ts => scrambled(&opened.head).map(|()| None),
            Kind::Aac | Kind::Mp3 => announced(&opened.head).map(|()| None),
            Kind::Ogg => Ok(None),
            Kind::Other => Ok(Some("pieces of this kind can't be joined")),
        };
        if let Some(reason) = checked.map_err(|fault| fault.of(path))? {
            return Err(unreadable(reason.into()));
        }
        stream = Some(kind);
        all += len;
    }
    match stream {
        Some(kind) => Ok(Some((kind, all))),
        None => Ok(None),
    }
}

/// Checks a subtitle file.
///
/// ffmpeg copies a file in some old encoding into Matroska as it is, and
/// gives up on the whole output when MP4 is asked for. Neither is any good,
/// so such a file is turned away here.
pub(crate) fn subtitles(path: &Path, format: SubtitleFormat) -> Result<(), MediaError> {
    let mut opened = open(path)?;
    let unreadable = |reason: &str| Err(MediaError::unreadable(path, reason));
    if opened.len > LONGEST_SUBTITLES {
        return unreadable("it is too long to be subtitles");
    }
    if opened.head.starts_with(&[0xff, 0xfe]) || opened.head.starts_with(&[0xfe, 0xff]) {
        // UTF-16, and marked as such: ffmpeg reads it.
        return Ok(());
    }
    let mut bytes = std::mem::take(&mut opened.head);
    opened
        .file
        .read_to_end(&mut bytes)
        .map_err(|error| MediaError::input(path, &error))?;
    let Ok(text) = String::from_utf8(bytes) else {
        return unreadable("its text is not UTF-8");
    };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    let (sound, name) = match format {
        SubtitleFormat::WebVtt => (text.starts_with("WEBVTT"), "WebVTT"),
        SubtitleFormat::Ass => (text.contains("[Script Info]"), "ASS"),
        _ => (
            text.contains("-->") && !text.starts_with("WEBVTT"),
            "SubRip",
        ),
    };
    if !sound {
        return Err(MediaError::unreadable(
            path,
            format!("it is not {name} subtitles"),
        ));
    }
    Ok(())
}

/// A cover's format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Picture {
    Jpeg,
    Png,
}

/// Checks a cover.
pub(crate) fn cover(path: &Path) -> Result<Picture, MediaError> {
    let opened = open(path)?;
    if opened.head.starts_with(b"\xff\xd8\xff") {
        Ok(Picture::Jpeg)
    } else if opened.head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok(Picture::Png)
    } else {
        Err(MediaError::unreadable(
            path,
            "it is not a JPEG or PNG picture",
        ))
    }
}

fn detect(head: &[u8]) -> Found {
    if mp4::starts(head) {
        return Found::Media(Kind::Mp4);
    }
    if matroska::starts(head) {
        return Found::Media(Kind::Matroska);
    }
    if ts::start(head).is_some() {
        return Found::Media(Kind::Ts);
    }
    match head {
        [b'O', b'g', b'g', b'S', ..] => return Found::Media(Kind::Ogg),
        [b'F', b'L', b'V', ..] => return Found::Unnamed("Flash video (FLV)"),
        [b'f', b'L', b'a', b'C', ..] => return Found::Unnamed("a FLAC file"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'A',
            b'V',
            b'E',
            ..,
        ] => {
            return Found::Unnamed("a WAV file");
        }
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'A',
            b'V',
            b'I',
            b' ',
            ..,
        ] => {
            return Found::Unnamed("an AVI file");
        }
        [0xff, 0xd8, 0xff, ..] | [0x89, b'P', b'N', b'G', ..] | [b'G', b'I', b'F', b'8', ..] => {
            return Found::Foreign("a picture");
        }
        [b'%', b'P', b'D', b'F', ..] => return Found::Foreign("a document"),
        _ => {}
    }
    if let Some(what) = text(head) {
        return Found::Foreign(what);
    }
    match id3_length(head) {
        Some(len) => match usize::try_from(len).ok().and_then(|len| head.get(len..)) {
            Some(after) if after.len() >= 4 => audio_frames(after),
            _ => Found::Unknown,
        },
        None => audio_frames(head),
    }
}

/// Text that downloaders are often served in place of media.
fn text(head: &[u8]) -> Option<&'static str> {
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let head = head.trim_ascii_start();
    let begins = |with: &str| {
        head.get(..with.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(with.as_bytes()))
    };
    if begins("#EXTM3U") {
        Some("a playlist, not media")
    } else if begins("<!doctype html") || begins("<html") {
        Some("a web page, not media")
    } else if begins("<?xml") || begins("<MPD") {
        Some("an XML file, not media")
    } else if begins("ffconcat version") {
        Some("a list of files, not media")
    } else {
        None
    }
}

/// How long the ID3 tag at the start is, when there is one.
fn id3_length(head: &[u8]) -> Option<u64> {
    let [b'I', b'D', b'3', _, _, flags, size @ ..] = head else {
        return None;
    };
    let size = size
        .first_chunk::<4>()?
        .iter()
        .fold(0, |size, byte| (size << 7) | u64::from(byte & 0x7f));
    let footer = if flags & 0x10 != 0 { 10 } else { 0 };
    Some(10 + size + footer)
}

/// Raw AAC and MP3 both start every frame with eleven set bits.
fn audio_frames(bytes: &[u8]) -> Found {
    match bytes {
        [0xff, second, ..] if second & 0xf6 == 0xf0 => Found::Media(Kind::Aac),
        [0xff, second, third, ..]
            if second & 0xe0 == 0xe0
                && second & 0x18 != 0x08
                && second & 0x06 != 0
                && third & 0xf0 != 0xf0
                && third & 0x0c != 0x0c =>
        {
            Found::Media(Kind::Mp3)
        }
        _ => Found::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::scratch::tests::folder;

    /// The reason a check gives for a file, or "fine".
    fn verdict<T>(result: Result<T, MediaError>) -> String {
        match result {
            Ok(_) => "fine".into(),
            Err(MediaError::InputUnreadable { reason, .. }) => reason,
            Err(other) => other.to_string(),
        }
    }

    fn whole_mp4() -> Vec<u8> {
        let mut file = mp4::tests::boxed(b"ftyp", b"isomiso2");
        file.extend(mp4::tests::moov(&[b"avc1", b"mp4a"]));
        file.extend(mp4::tests::boxed(b"mdat", &[7; 500]));
        file
    }

    fn piece() -> Vec<u8> {
        let mut piece = mp4::tests::boxed(b"moof", &[0; 20]);
        piece.extend(mp4::tests::boxed(b"mdat", &[0; 20]));
        piece
    }

    fn id3(body: &[u8], then: &[u8]) -> Vec<u8> {
        let len = body.len();
        let size = [21, 14, 7, 0].map(|shift| u8::try_from((len >> shift) & 0x7f).expect("7 bits"));
        let mut out = b"ID3\x04\0\0".to_vec();
        out.extend(size);
        out.extend(body);
        out.extend(then);
        out
    }

    const ADTS: &[u8] = &[0xff, 0xf1, 0x50, 0x80, 0x02, 0x1f, 0xfc, 0, 0, 0];
    const MP3: &[u8] = &[0xff, 0xfb, 0x90, 0x64, 0, 0, 0, 0, 0, 0];

    #[test]
    fn each_kind_is_known_by_its_beginning() {
        for (bytes, expected) in [
            (whole_mp4(), Found::Media(Kind::Mp4)),
            (matroska::tests::file(&[]), Found::Media(Kind::Matroska)),
            (ts::tests::stream(&[0x1b]), Found::Media(Kind::Ts)),
            (b"OggS\0\x02".to_vec(), Found::Media(Kind::Ogg)),
            (ADTS.to_vec(), Found::Media(Kind::Aac)),
            (MP3.to_vec(), Found::Media(Kind::Mp3)),
            (id3(&[0; 300], ADTS), Found::Media(Kind::Aac)),
            (id3(&[0; 300], MP3), Found::Media(Kind::Mp3)),
            (
                b"FLV\x01\x05\0\0\0\x09".to_vec(),
                Found::Unnamed("Flash video (FLV)"),
            ),
            (
                b"RIFF\0\0\0\0WAVEfmt ".to_vec(),
                Found::Unnamed("a WAV file"),
            ),
            (
                b"\n<!DOCTYPE HTML><html>".to_vec(),
                Found::Foreign("a web page, not media"),
            ),
            (
                b"\xef\xbb\xbf#EXTM3U\n".to_vec(),
                Found::Foreign("a playlist, not media"),
            ),
            (b"\xff\xd8\xff\xe0".to_vec(), Found::Foreign("a picture")),
            (b"something else".to_vec(), Found::Unknown),
            (vec![0xff; 20], Found::Unknown),
            (vec![], Found::Unknown),
        ] {
            let start = &bytes[..bytes.len().min(12)];
            assert_eq!(detect(&bytes), expected, "{start:?}");
        }
    }

    #[test]
    fn a_media_file_is_what_the_operation_says() {
        let folder = folder("check-media");
        let check = |bytes: &[u8], said| {
            let path = folder.join("file");
            fs::write(&path, bytes).expect("write");
            verdict(media(&path, said))
        };
        let mp4 = whole_mp4();
        assert_eq!(check(&mp4, Some(Container::Mp4)), "fine");
        assert_eq!(check(&mp4, Some(Container::M4a)), "fine");
        assert_eq!(check(&mp4, None), "fine");
        assert_eq!(check(&mp4, Some(Container::WebM)), "it is MP4, not WebM");
        assert_eq!(check(&mp4[..mp4.len() - 1], None), "it is cut short");
        assert_eq!(check(b"", None), "it is empty");
        assert_eq!(
            check(b"#EXTM3U\nhttp://127.0.0.1/a.ts\n", Some(Container::Ts)),
            "it is a playlist, not media"
        );
        assert_eq!(
            check(b"FLV\x01\x05", Some(Container::Mp4)),
            "it is Flash video (FLV), not MP4"
        );
        assert_eq!(check(b"FLV\x01\x05", None), "fine");
        assert!(check(&piece(), Some(Container::Mp4)).starts_with("it is a piece of a stream"));
        assert!(
            check(&mp4::tests::boxed(b"ftyp", b"isom"), None).starts_with("it is not complete")
        );
        // The tag is longer than what is read of the beginning.
        assert_eq!(
            check(&id3(&vec![0; 200_000], MP3), Some(Container::Aac)),
            "it is MP3, not AAC"
        );
        assert_eq!(verdict(media(&folder, None)), "it is not a file");
        assert!(matches!(
            media(&folder.join("none"), None),
            Err(MediaError::InputMissing { .. })
        ));
    }

    #[test]
    fn protected_files_are_refused() {
        let folder = folder("check-protected");
        let mark = b"PRIV\0\0\0\x40\0\0com.apple.streaming.audioDescription\0zaac";
        for bytes in [
            mp4::tests::moov(&[b"encv"]),
            matroska::tests::encrypted(),
            ts::tests::stream(&[0xdb, 0x0f]),
            id3(mark, ADTS),
        ] {
            let path = folder.join("file");
            fs::write(&path, bytes).expect("write");
            let reason = verdict(media(&path, None));
            assert!(reason.starts_with("it is protected (DRM, "), "{reason}");
            let reason = verdict(pieces(std::slice::from_ref(&path), None, || false));
            assert!(reason.starts_with("it is protected (DRM, "), "{reason}");
        }
    }

    #[test]
    fn pieces_of_a_stream() {
        let folder = folder("check-pieces");
        let write = |files: &[Vec<u8>]| -> Vec<PathBuf> {
            files
                .iter()
                .enumerate()
                .map(|(n, bytes)| {
                    let path = folder.join(n.to_string());
                    fs::write(&path, bytes).expect("write");
                    path
                })
                .collect()
        };
        let init = mp4::tests::moov(&[b"avc1"]);
        let all = (init.len() + 2 * piece().len()) as u64;
        let good = write(&[init.clone(), piece(), piece()]);
        let found = pieces(&good, Some(Container::Mp4), || false).expect("sound");
        assert_eq!(found, Some((Kind::Mp4, all)));
        assert_eq!(pieces(&good, None, || true).expect("sound"), None);

        let reason = verdict(pieces(&good[1..], None, || false));
        assert!(reason.starts_with("it is a piece of a stream"), "{reason}");

        let page = write(&[init.clone(), piece(), b"<html>Not found</html>".to_vec()]);
        let error = pieces(&page, None, || false).expect_err("a web page");
        assert_eq!(error.path(), Some(page[2].as_path()));
        assert_eq!(verdict::<()>(Err(error)), "it is a web page, not media");

        let mixed = write(&[ts::tests::stream(&[0x1b]), piece()]);
        assert_eq!(
            verdict(pieces(&mixed, None, || false)),
            "it is MP4, and the pieces before it are MPEG-TS"
        );
        let short = write(&[init, piece()[..40].to_vec()]);
        assert_eq!(verdict(pieces(&short, None, || false)), "it is cut short");
        let flash = write(&[b"FLV\x01\x05".to_vec()]);
        assert_eq!(
            verdict(pieces(&flash, None, || false)),
            "pieces of this kind can't be joined"
        );
    }

    #[test]
    fn a_webm_stream_in_ranges_states_the_length_of_all_of_it() {
        let folder = folder("check-ranges");
        let file = matroska::tests::file(&[]);
        let (first, rest) = file.split_at(file.len() - 300);
        let paths = [folder.join("a"), folder.join("b")];
        fs::write(&paths[0], first).expect("write");
        fs::write(&paths[1], rest).expect("write");
        assert_eq!(
            verdict(pieces(&paths, Some(Container::WebM), || false)),
            "fine"
        );

        let file = matroska::tests::encrypted();
        fs::write(&paths[0], &file[..file.len() - 300]).expect("write");
        let reason = verdict(pieces(&paths, Some(Container::WebM), || false));
        assert!(reason.starts_with("it is protected"), "{reason}");
    }

    #[test]
    fn subtitle_files() {
        use SubtitleFormat::{Ass, Srt, WebVtt};
        let folder = folder("check-subtitles");
        let check = |bytes: &[u8], format| {
            let path = folder.join("file");
            fs::write(&path, bytes).expect("write");
            verdict(subtitles(&path, format))
        };
        let srt = b"1\n00:00:00,000 --> 00:00:01,000\nHello\n";
        assert_eq!(check(b"WEBVTT\n\n", WebVtt), "fine");
        assert_eq!(check(b"\xef\xbb\xbfWEBVTT\n", WebVtt), "fine");
        assert_eq!(check(srt, Srt), "fine");
        assert_eq!(check(b"[Script Info]\n[Events]\n", Ass), "fine");
        assert_eq!(check(b"\xff\xfeW\0E\0", WebVtt), "fine");
        assert_eq!(check(srt, WebVtt), "it is not WebVTT subtitles");
        assert_eq!(check(srt, Ass), "it is not ASS subtitles");
        assert_eq!(
            check(b"WEBVTT\n\n00:00.000 --> 00:01.000\nx\n", Srt),
            "it is not SubRip subtitles"
        );
        assert_eq!(
            check(b"WEBVTT\n\ncaf\xe9\n", WebVtt),
            "its text is not UTF-8"
        );
        assert_eq!(check(b"", Srt), "it is empty");
    }

    #[test]
    fn noise_is_not_media() {
        let path = folder("check-noise").join("noise");
        fs::write(&path, [0xa5; 5000]).expect("write");
        for container in [Container::Mp4, Container::M4a] {
            assert_eq!(
                verdict(media(&path, Some(container))),
                format!("it is not {container}")
            );
        }
    }

    #[test]
    fn covers() {
        let folder = folder("check-covers");
        let check = |bytes: &[u8]| {
            let path = folder.join("file");
            fs::write(&path, bytes).expect("write");
            cover(&path).map_err(|error| verdict::<()>(Err(error)))
        };
        assert_eq!(check(b"\xff\xd8\xff\xe0rest"), Ok(Picture::Jpeg));
        assert_eq!(check(b"\x89PNG\r\n\x1a\nrest"), Ok(Picture::Png));
        assert_eq!(
            check(b"RIFF\0\0\0\0WEBPVP8 "),
            Err("it is not a JPEG or PNG picture".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_device_is_not_a_file() {
        assert_eq!(
            verdict(media(Path::new("/dev/null"), None)),
            "it is not a file"
        );
    }
}
