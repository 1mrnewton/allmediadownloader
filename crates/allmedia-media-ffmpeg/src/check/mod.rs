//! A look at each input before ffmpeg gets it.
//!
//! ffmpeg is forgiving: it copies what there is of a file that was cut
//! short or has a hole in it and calls that a success, and it copies
//! encrypted samples as if they were media. So the backend looks first. It
//! asks whether the file is there, whether it is what the operation says it
//! is, whether it is whole, and whether it is protected. Protected media is
//! refused, always.
//!
//! Of the pieces of a stream each has to prove that it is one. A server's
//! "Not Found" in the middle of five hundred pieces is easily missed, and
//! ffmpeg does miss it.
//!
//! This also says which demuxer reads the file. ffmpeg is told, and left to
//! guess only among those of [`OTHERS`](crate::kind::OTHERS): a text file
//! with a playlist in it stays a damaged video.

mod asf;
mod bytes;
mod crc;
mod frames;
mod matroska;
mod mp4;
mod ogg;
mod ts;

use std::{
    cell::Cell,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use allmedia_media::{Container, MediaError, SubtitleFormat};

use bytes::{Bytes, Laid};
use frames::Frames;

use crate::{NAME, kind::Kind};

/// How much of a file's beginning is read.
const HEAD: u64 = 64 * 1024;

/// More than any subtitle file, and little enough to read whole.
const LONGEST_SUBTITLES: u64 = 64 * 1024 * 1024;

/// As much of something else as a file may have between two parts or at its
/// end, and still be whole: some program's tag, a few bytes a recorder lost.
const SCRAP: u64 = 1024;

/// What is wrong with a file.
#[derive(Debug)]
enum Fault {
    /// It ends before it says it does.
    CutShort,
    /// From this byte on it is not what it was, or never was.
    Damaged(u64),
    /// The part between these two bytes is not what it was, and whether
    /// another one starts where it should end. Everything before it is sound.
    Broken { from: u64, to: u64, goes_on: bool },
    /// Anything else, in the words for it.
    Wrong(&'static str),
    /// With the mark it was known by.
    Protected(String),
    /// Reading failed at about this byte.
    Io(u64, io::Error),
    /// Nobody waits for the answer any more.
    Stopped,
}

impl Fault {
    fn of(self, path: &Path, kind: Kind) -> MediaError {
        let reason = match self {
            Self::CutShort => "it is cut short".into(),
            Self::Damaged(0) => format!("it is not {kind}"),
            Self::Damaged(at) => format!("it is damaged from byte {at} on"),
            Self::Broken { from, .. } => return Self::Damaged(from).of(path, kind),
            Self::Wrong(reason) => reason.into(),
            Self::Protected(mark) => return MediaError::protected(path, mark),
            Self::Io(_, error) => return MediaError::input(path, &error),
            Self::Stopped => return MediaError::Cancelled,
        };
        MediaError::unreadable(path, reason)
    }

    /// The same for files laid end to end: names the one that is to blame,
    /// and counts its bytes alone. `begins` says which of them start with a
    /// part of their own.
    fn of_one(self, files: &[(&Path, u64)], begins: &[bool], kind: Kind) -> MediaError {
        let mut starts = Vec::with_capacity(files.len());
        let mut len = 0;
        for (_, size) in files {
            starts.push(len);
            len += size;
        }
        // The file that a byte is in, or the last for one behind the end.
        let holding = |at: u64| {
            starts
                .partition_point(|start| *start <= at)
                .saturating_sub(1)
        };
        let begins = |n: usize| begins.get(n) == Some(&true);
        let (n, fault) = match self {
            Self::CutShort => (files.len().saturating_sub(1), self),
            Self::Io(at, _) => (holding(at), self),
            Self::Damaged(at) => match holding(at) {
                // It is sound where it starts, and the walk came upon it in
                // the middle of something: the one before it ended too early.
                n if n > 0 && at > starts[n] && begins(n) => (n - 1, Self::CutShort),
                n => (n, Self::Damaged(at - starts.get(n).unwrap_or(&0))),
            },
            Self::Broken { from, to, goes_on } => {
                let first = holding(from);
                let last = holding(to.saturating_sub(1));
                // One that is sound where it starts, and in the middle of the
                // broken part, shows that the one before it ended too early.
                match (first + 1..=last).find(|n| begins(*n)) {
                    Some(n) => (n - 1, Self::CutShort),
                    None if first == last => {
                        let start = starts.get(first).unwrap_or(&0);
                        (first, Self::Damaged(from - start))
                    }
                    // All before the part was sound, so it is not the first
                    // one. When what comes behind is as it should be, it is
                    // the next, as far as anyone can tell.
                    None if goes_on => (first + 1, Self::Wrong("it is damaged")),
                    None => (holding(to), Self::Wrong("it is damaged")),
                }
            }
            other => (0, other),
        };
        match files.get(n) {
            Some((path, _)) => fault.of(path, kind),
            None => MediaError::backend(NAME, "there are no pieces to join"),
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
    fn found(&mut self, path: &Path, said: Option<Container>) -> Result<Kind, MediaError> {
        let said_kind = said.and_then(Kind::of);
        let found = match detect(&self.head) {
            // A tag comes first, and a cover in it can be larger than what
            // was read.
            Found::Unknown => id3_length(&self.head)
                .and_then(|len| self.read_at(len))
                .map_or(Found::Unknown, |after| audio_frames(&after)),
            found => found,
        };
        let unfit = |reason: String| Err(MediaError::unfit(path, reason, Vec::new()));
        match (found, said, said_kind) {
            (Found::Foreign(what), ..) => {
                Err(MediaError::unreadable(path, format!("it is {what}")))
            }
            (Found::Media(kind), _, None) => Ok(kind),
            (Found::Media(kind), _, Some(said)) if kind == said => Ok(kind),
            (Found::Media(kind), Some(said), _) => unfit(format!("it is {kind}, not {said}")),
            (Found::Unnamed(what), Some(said), _) => unfit(format!("it is {what}, not {said}")),
            // ffmpeg has the last word on what is not recognised here.
            (Found::Unnamed(_) | Found::Unknown, None, _) => Ok(Kind::Other),
            (_, Some(said), Some(Kind::Mp4)) if !mp4::might_start(&self.head) => {
                Err(MediaError::unreadable(path, format!("it is not {said}")))
            }
            (_, _, Some(said)) => Ok(said),
            (_, Some(_), None) => Ok(Kind::Other),
        }
    }

    fn read_at(&mut self, at: u64) -> Option<Vec<u8>> {
        let mut bytes = Bytes::new(&mut self.file, self.len, &|| false);
        Some(bytes.at(at, 16).ok()?.to_vec())
    }
}

/// Checks a media file. Returns how to read it. A long one takes a while,
/// and `stopped` is asked now and then whether to go on.
pub(crate) fn media(
    path: &Path,
    said: Option<Container>,
    stopped: &dyn Fn() -> bool,
) -> Result<Kind, MediaError> {
    let mut opened = open(path)?;
    let mut kind = opened.found(path, said)?;
    let Opened { file, len, head } = opened;
    let mut bytes = Bytes::new(file, len, stopped);
    if kind == Kind::Other && mp4::starts_late(&mut bytes).map_err(|fault| fault.of(path, kind))? {
        kind = Kind::Mp4;
    }
    match kind {
        Kind::Mp4 => mp4::file(&mut bytes),
        Kind::Matroska => matroska::look(&mut bytes, false),
        Kind::Ts => ts::look(&mut bytes, &mut ts::Stream::default(), false),
        Kind::Ogg => ogg::look(&mut bytes, id3_length(&head).unwrap_or(0), false),
        Kind::Aac => announced(&head).and_then(|()| frames::file(&mut bytes, Frames::Aac)),
        Kind::Mp3 => announced(&head).and_then(|()| frames::file(&mut bytes, Frames::Mp3)),
        Kind::Other => announced(&head).and_then(|()| asf::look(&mut bytes)),
    }
    .map_err(|fault| fault.of(path, kind))?;
    Ok(kind)
}

/// How often [`protection`] reads from a file: 32 MiB at most, and 4 KiB
/// each time when it jumps from one part to the next.
const READS: u32 = 128;

/// Looks whether a file that no backend works on is protected media, and
/// says by which mark it knows. It needs no ffmpeg.
///
/// It reads the file's description and little else, however long the file
/// is. `None` is also the answer where it can't tell: for what is no media,
/// is damaged or can't be read. It blocks while it reads.
pub fn protection(path: &Path) -> Option<String> {
    let reads = Cell::new(0);
    let enough = || {
        reads.set(reads.get() + 1);
        reads.get() > READS
    };
    match media(path, None, &enough) {
        Err(MediaError::Protected { mark, .. }) => Some(mark),
        _ => None,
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
/// laid end to end, and how many bytes they are together.
///
/// MP4, MPEG-TS and raw audio are cut where something begins, and each piece
/// is looked at for itself. The pieces of Matroska and Ogg can be any ranges
/// of one file, so those are gone through as one.
pub(crate) fn pieces(
    pieces: &[PathBuf],
    said: Option<Container>,
    stopped: &dyn Fn() -> bool,
) -> Result<(Kind, u64), MediaError> {
    let mut files: Vec<(&Path, u64)> = Vec::with_capacity(pieces.len());
    let mut stream = None;
    let mut packets = ts::Stream::default();
    let mut begins = Vec::new();
    let mut in_a_frame = false;
    for path in pieces {
        if stopped() {
            return Err(MediaError::Cancelled);
        }
        let mut opened = open(path)?;
        let unreadable = |reason: String| MediaError::unreadable(path, reason);
        let kind = match stream {
            None => opened.found(path, said)?,
            Some(kind) => match detect(&opened.head) {
                Found::Foreign(what) | Found::Unnamed(what) => {
                    return Err(unreadable(format!("it is {what}")));
                }
                // One that starts anywhere can look like anything.
                _ if in_ranges(kind) => kind,
                Found::Media(found) if found != kind => {
                    return Err(unreadable(format!(
                        "it is {found}, and the pieces before it are {kind}"
                    )));
                }
                _ => kind,
            },
        };
        let (first, last) = (files.is_empty(), files.len() + 1 == pieces.len());
        let Opened { file, len, head } = opened;
        let mut bytes = Bytes::new(file, len, stopped);
        match kind {
            Kind::Mp4 => mp4::piece(&mut bytes, first, last),
            Kind::Ts => ts::look(&mut bytes, &mut packets, true),
            Kind::Aac | Kind::Mp3 => {
                let of = if kind == Kind::Aac {
                    Frames::Aac
                } else {
                    Frames::Mp3
                };
                let found = announced(&head).and_then(|()| frames::piece(&mut bytes, of));
                // Such pieces may be cut anywhere, and then the next one goes
                // on with the rest of the frame. It has a frame of its own.
                let before = files.last().filter(|_| in_a_frame);
                if let (Ok(edges), Some((before, _))) = (&found, before)
                    && edges.begins
                {
                    return Err(Fault::CutShort.of(before, kind));
                }
                found.map(|edges| in_a_frame = !edges.ends)
            }
            Kind::Matroska | Kind::Ogg => {
                begins.push(has_a_beginning(&head));
                Ok(())
            }
            Kind::Other => {
                let reason = "pieces of this kind can't be joined";
                return Err(MediaError::unfit(path, reason, Vec::new()));
            }
        }
        .map_err(|fault| fault.of(path, kind))?;
        stream = Some(kind);
        files.push((path, len));
    }
    let Some(kind) = stream else {
        return Err(MediaError::backend(NAME, "there are no pieces to join"));
    };
    let laid = Laid::new(&files);
    let all = laid.len();
    let mut bytes = Bytes::new(laid, all, stopped);
    match kind {
        Kind::Matroska => matroska::look(&mut bytes, true),
        Kind::Ogg => ogg::look(&mut bytes, 0, true),
        _ => Ok(()),
    }
    .map_err(|fault| fault.of_one(&files, &begins, kind))?;
    Ok((kind, all))
}

/// Whether the pieces of a stream like this can be any ranges of one file.
fn in_ranges(kind: Kind) -> bool {
    matches!(kind, Kind::Matroska | Kind::Ogg)
}

/// Whether some part of Matroska or Ogg begins with these bytes.
fn has_a_beginning(head: &[u8]) -> bool {
    matroska::starts(head) || matroska::starts_with_a_cluster(head) || ogg::starts(head)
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
    // Packets of MPEG-TS are known by a letter here and there, which a text
    // has as well. They are never text themselves.
    if let Some(what) = text(head) {
        return Found::Foreign(what);
    }
    if ts::start(head).is_some() {
        return Found::Media(Kind::Ts);
    }
    if ogg::starts(head) {
        return Found::Media(Kind::Ogg);
    }
    match head {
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
    match id3_length(head) {
        Some(len) => match usize::try_from(len).ok().and_then(|len| head.get(len..)) {
            Some(after) if after.len() >= 4 => audio_frames(after),
            _ => Found::Unknown,
        },
        None => audio_frames(head),
    }
}

/// Text that downloaders are often served in place of media.
fn text(whole: &[u8]) -> Option<&'static str> {
    let head = whole.strip_prefix(b"\xef\xbb\xbf").unwrap_or(whole);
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
    } else if is_text(whole) {
        // An error message of a server's, or of the site's own.
        Some("text, not media")
    } else {
        None
    }
}

/// Whether there is nothing here but text. A few bytes can look like it by
/// chance, as those of a very short piece at the end of a stream.
fn is_text(bytes: &[u8]) -> bool {
    let text = match str::from_utf8(bytes) {
        Ok(text) => text,
        // A character that was cut in two where the reading stopped.
        Err(error) if error.error_len().is_none() => {
            str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return false,
    };
    bytes.len() >= 8
        && text
            .chars()
            .all(|c| !c.is_control() || c.is_ascii_whitespace())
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

    fn go_on() -> bool {
        false
    }

    /// The reason a check gives for a file, or "fine".
    fn verdict<T>(result: Result<T, MediaError>) -> String {
        match result {
            Ok(_) => "fine".into(),
            Err(
                MediaError::InputUnreadable { reason, .. } | MediaError::InputUnfit { reason, .. },
            ) => reason,
            Err(MediaError::Protected { mark, .. }) => format!("protected: {mark}"),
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
            (
                b"something else".to_vec(),
                Found::Foreign("text, not media"),
            ),
            (b"some\0thing else".to_vec(), Found::Unknown),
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
            verdict(media(&path, said, &go_on))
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
        assert_eq!(verdict(media(&folder, None, &go_on)), "it is not a file");
        assert!(matches!(
            media(&folder.join("none"), None, &go_on),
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
            let reason = verdict(media(&path, None, &go_on));
            assert!(reason.starts_with("protected: "), "{reason}");
            let reason = verdict(pieces(std::slice::from_ref(&path), None, &go_on));
            assert!(reason.starts_with("protected: "), "{reason}");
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
        let found = pieces(&good, Some(Container::Mp4), &go_on).expect("sound");
        assert_eq!(found, (Kind::Mp4, all));
        assert!(matches!(
            pieces(&good, None, &|| true),
            Err(MediaError::Cancelled)
        ));

        let reason = verdict(pieces(&good[1..], None, &go_on));
        assert!(reason.starts_with("it is a piece of a stream"), "{reason}");

        let page = write(&[init.clone(), piece(), b"<html>Not found</html>".to_vec()]);
        let error = pieces(&page, None, &go_on).expect_err("a web page");
        assert_eq!(error.path(), Some(page[2].as_path()));
        assert_eq!(verdict::<()>(Err(error)), "it is a web page, not media");

        let mixed = write(&[ts::tests::stream(&[0x1b]), piece()]);
        assert_eq!(
            verdict(pieces(&mixed, None, &go_on)),
            "it is MP4, and the pieces before it are MPEG-TS"
        );
        let short = write(&[init, piece()[..40].to_vec()]);
        assert_eq!(verdict(pieces(&short, None, &go_on)), "it is cut short");
        let flash = write(&[b"FLV\x01\x05".to_vec()]);
        assert_eq!(
            verdict(pieces(&flash, None, &go_on)),
            "pieces of this kind can't be joined"
        );
    }

    /// Each kind of stream, in four pieces.
    fn streams() -> Vec<(&'static str, Container, Vec<Vec<u8>>)> {
        let cut = |whole: Vec<u8>| -> Vec<Vec<u8>> {
            whole
                .chunks(whole.len() / 4 + 1)
                .map(<[u8]>::to_vec)
                .collect()
        };
        let packets = ts::tests::stream(&[0x1b]).repeat(4);
        let webm = matroska::tests::live(matroska::tests::file(&[]));
        let clusters = matroska::tests::cluster(5);
        vec![
            (
                "MP4",
                Container::Mp4,
                vec![mp4::tests::moov(&[b"avc1"]), piece(), piece(), piece()],
            ),
            ("TS", Container::Ts, vec![packets; 4]),
            (
                "AAC",
                Container::Aac,
                vec![frames::tests::aac_frames(30); 4],
            ),
            (
                "MP3",
                Container::Mp3,
                vec![frames::tests::mp3_frames(20); 4],
            ),
            (
                "WebM, cut between clusters",
                Container::WebM,
                vec![
                    webm.clone(),
                    clusters.clone(),
                    clusters.clone(),
                    clusters.clone(),
                ],
            ),
            (
                "WebM, cut anywhere",
                Container::WebM,
                cut([webm, clusters.repeat(3)].concat()),
            ),
            ("Ogg", Container::Ogg, cut(ogg::tests::pages(30))),
            (
                "Ogg, cut between pages",
                Container::Ogg,
                vec![ogg::tests::pages(8); 4],
            ),
        ]
    }

    #[test]
    fn a_piece_that_is_something_else() {
        let folder = folder("check-something-else");
        let paths: Vec<PathBuf> = (0..4).map(|n| folder.join(n.to_string())).collect();
        let noise: Vec<u8> = (0..20_000_u32)
            .map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        for (name, container, stream) in streams() {
            let write = |n: usize, bytes: &[u8]| fs::write(&paths[n], bytes).expect("write");
            for (n, piece) in stream.iter().enumerate() {
                write(n, piece);
            }
            let check = || pieces(&paths, Some(container), &go_on);
            assert_eq!(verdict(check()), "fine", "{name}");
            for n in 0..4 {
                let len = stream[n].len();
                for bad in [
                    &noise[..],
                    &noise[..len.min(noise.len())],
                    &vec![0; len],
                    b"Not Found",
                    b"Gone",
                    b"{\"error\":\"token expired\"}",
                    b"<Error><Code>AccessDenied</Code></Error>",
                ] {
                    write(n, bad);
                    let error = check().expect_err(name);
                    let what = &bad[..bad.len().min(12)];
                    assert!(
                        matches!(error, MediaError::InputUnreadable { .. }),
                        "{name}, piece {n}, {what:?}: {error}"
                    );
                    // A few bytes in the middle of a block look like part of
                    // it, so the next piece is the first that makes no sense.
                    if !(name.ends_with("anywhere") || name == "Ogg" && bad == b"Gone") {
                        assert_eq!(
                            error.path(),
                            Some(paths[n].as_path()),
                            "{name}, piece {n}, {what:?}: {error}"
                        );
                    }
                }
                write(n, &stream[n]);
            }
        }
    }

    #[test]
    fn an_error_with_a_token_is_not_mpeg_ts() {
        let folder = folder("check-token");
        let paths = ["a", "b", "c"].map(|name| folder.join(name));
        for path in &paths {
            fs::write(path, ts::tests::stream(&[0x1b])).expect("write");
        }
        // All the letters there are, so some are where packets would start.
        for len in 150..700 {
            let letters = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            for at in [0, 6, 40] {
                let mut token: Vec<u8> = (0..len).map(|n| letters[(n * 37 + at) % 64]).collect();
                token
                    .iter_mut()
                    .skip(at)
                    .step_by(188)
                    .for_each(|c| *c = b'G');
                let error = [
                    b"{\"error\":\"token expired\",\"token\":\"",
                    &token[..],
                    b"\"}",
                ];
                fs::write(&paths[1], error.concat()).expect("write");
                let error = pieces(&paths, Some(Container::Ts), &go_on).expect_err("text");
                assert_eq!(error.path(), Some(paths[1].as_path()));
                assert_eq!(verdict::<()>(Err(error)), "it is text, not media", "{len}");
            }
        }
    }

    #[test]
    fn a_piece_that_ends_early_is_the_one_to_blame() {
        let folder = folder("check-ends-early");
        let paths: Vec<PathBuf> = (0..4).map(|n| folder.join(n.to_string())).collect();
        for (name, container, stream) in streams() {
            if name == "Ogg" || name.ends_with("anywhere") {
                continue;
            }
            let len = stream[1].len();
            for (n, less) in [1, 2, 3]
                .into_iter()
                .flat_map(|n| [(n, 15), (n, len / 2 + 7)])
            {
                for (path, piece) in paths.iter().zip(&stream) {
                    fs::write(path, piece).expect("write");
                }
                let part = &stream[n][..stream[n].len() - less];
                fs::write(&paths[n], part).expect("write");
                let found = pieces(&paths, Some(container), &go_on);
                if n == 3 && ["AAC", "MP3"].contains(&name) {
                    // Nothing comes after it that would show it.
                    assert_eq!(verdict(found), "fine", "{name}");
                    continue;
                }
                let error = found.expect_err(name);
                assert_eq!(error.path(), Some(paths[n].as_path()), "{name}: {error}");
                assert_eq!(verdict::<()>(Err(error)), "it is cut short", "{name}");
            }
        }
    }

    #[test]
    fn a_piece_that_ends_inside_a_header() {
        let folder = folder("check-ends-in-a-header");
        let paths = ["a", "b", "c"].map(|name| folder.join(name));
        for (container, piece, one, header) in [
            (Container::Aac, frames::tests::aac_frames(30), 200, 7),
            (Container::Mp3, frames::tests::mp3_frames(20), 417, 4),
        ] {
            for cut in 0..=header {
                for (n, whole) in [(0, 1), (1, 2), (1, 9), (2, 9)] {
                    for path in &paths {
                        fs::write(path, &piece).expect("write");
                    }
                    fs::write(&paths[n], &piece[..whole * one + cut]).expect("write");
                    let found = pieces(&paths, Some(container), &go_on);
                    // A whole number of frames is a piece, and nothing comes
                    // after the last one that would show it.
                    if cut == 0 || n == 2 {
                        assert_eq!(verdict(found), "fine", "{container}, {cut}");
                        continue;
                    }
                    let error = found.expect_err("it is cut short");
                    assert_eq!(error.path(), Some(paths[n].as_path()), "{error}");
                    assert_eq!(verdict::<()>(Err(error)), "it is cut short");
                }
            }
        }
    }

    #[test]
    fn raw_audio_may_be_cut_anywhere() {
        let folder = folder("check-cut-anywhere");
        for (container, whole) in [
            (Container::Aac, frames::tests::aac_frames(100)),
            (Container::Mp3, frames::tests::mp3_frames(60)),
        ] {
            for size in [3000, 4001, 4170, 7777] {
                let paths: Vec<PathBuf> = whole
                    .chunks(size)
                    .enumerate()
                    .map(|(n, piece)| {
                        let path = folder.join(n.to_string());
                        fs::write(&path, piece).expect("write");
                        path
                    })
                    .collect();
                let found = pieces(&paths, Some(container), &go_on);
                assert_eq!(verdict(found), "fine", "{container}, {size}");
            }
        }
    }

    #[test]
    fn protection_is_looked_for_in_every_piece() {
        let folder = folder("check-late-protection");
        let paths = ["a", "b", "c"].map(|name| folder.join(name));
        let clear = ts::tests::stream(&[0x1b]);
        let mut scrambled = clear.clone();
        scrambled[6 * 188 + 3] |= 0xc0;
        let mark = b"PRIV\0\0\0\x40\0\0com.apple.streaming.audioDescription\0zaac";
        let aac = frames::tests::aac_frames(5);
        for (clear, bad) in [
            (&clear, scrambled),
            (&clear, ts::tests::stream(&[0xdb])),
            (&aac, id3(mark, &aac)),
            (
                &matroska::tests::live(matroska::tests::file(&[])),
                matroska::tests::live(matroska::tests::encrypted()),
            ),
        ] {
            for (path, bytes) in paths.iter().zip([clear, clear, &bad]) {
                fs::write(path, bytes).expect("write");
            }
            let reason = verdict(pieces(&paths, None, &go_on));
            assert!(reason.starts_with("protected: "), "{reason}");
        }
    }

    #[test]
    fn protection_behind_a_box_nobody_knows() {
        let folder = folder("check-odd-box");
        let path = folder.join("file");
        for name in [b"thum", b"junk", b"PICT"] {
            let mut file = mp4::tests::boxed(name, &[]);
            file.extend(mp4::tests::boxed(b"ftyp", b"isom"));
            file.extend(mp4::tests::moov(&[b"encv"]));
            file.extend(mp4::tests::boxed(b"mdat", &[7; 50]));
            fs::write(&path, &file).expect("write");
            for said in [None, Some(Container::Mp4)] {
                let reason = verdict(media(&path, said, &go_on));
                assert!(reason.starts_with("protected: "), "{reason}");
            }
        }
    }

    #[test]
    fn a_file_that_gets_shorter_on_the_way() {
        type Look = fn(&mut Bytes<'_, io::Cursor<Vec<u8>>>) -> Result<(), Fault>;
        let films: [(&str, Vec<u8>, Look); 6] = [
            ("MP4", whole_mp4(), mp4::file),
            ("fragments", piece().repeat(50), |bytes| {
                mp4::piece(bytes, false, true)
            }),
            ("WebM", matroska::tests::file(&[]), |bytes| {
                matroska::look(bytes, true)
            }),
            ("TS", ts::tests::stream(&[0x1b]).repeat(50), |bytes| {
                ts::look(bytes, &mut ts::Stream::default(), true)
            }),
            ("Ogg", ogg::tests::pages(50), |bytes| {
                ogg::look(bytes, 0, false)
            }),
            ("AAC", frames::tests::aac_frames(50), |bytes| {
                frames::piece(bytes, Frames::Aac).map(|_| ())
            }),
        ];
        for (name, file, look) in films {
            let whole = file.len() as u64;
            // As long as it was when it was opened.
            for more in [1, 100, 188, 5000, 5_000_000] {
                let file = io::Cursor::new(file.clone());
                let found = look(&mut Bytes::new(file, whole + more, &|| false));
                assert!(
                    matches!(&found, Err(Fault::Io(_, error)) if error.kind() == io::ErrorKind::UnexpectedEof),
                    "{name}, {more}: {found:?}"
                );
            }
        }
    }

    #[test]
    fn a_long_file_can_be_given_up() {
        let path = folder("check-given-up").join("file");
        fs::write(&path, ts::tests::stream(&[0x1b]).repeat(2000)).expect("write");
        assert_eq!(verdict(media(&path, None, &go_on)), "fine");
        assert!(matches!(
            media(&path, None, &|| true),
            Err(MediaError::Cancelled)
        ));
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
            verdict(pieces(&paths, Some(Container::WebM), &go_on)),
            "fine"
        );

        let file = matroska::tests::encrypted();
        fs::write(&paths[0], &file[..file.len() - 300]).expect("write");
        let reason = verdict(pieces(&paths, Some(Container::WebM), &go_on));
        assert!(reason.starts_with("protected: "), "{reason}");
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
                verdict(media(&path, Some(container), &go_on)),
                format!("it is not {container}")
            );
        }
        // Raw audio is known by eleven bits, which noise has here and there.
        // So has a stream that is still encrypted.
        let mut noise: Vec<u8> = (0..100_000_u32)
            .map(|n| n.wrapping_mul(2_654_435_761).to_be_bytes()[1])
            .collect();
        for start in [[0xa5, 0xa5], [0xff, 0xf1], [0xff, 0xfb]] {
            noise[..2].copy_from_slice(&start);
            fs::write(&path, &noise).expect("write");
            for (container, name) in [(Container::Aac, "raw AAC"), (Container::Mp3, "MP3")] {
                let reason = verdict(media(&path, Some(container), &go_on));
                let other = format!("it is MP3, not {container}");
                let another = format!("it is raw AAC, not {container}");
                assert!(
                    [format!("it is not {name}"), other, another].contains(&reason),
                    "{container}: {reason}"
                );
            }
        }
    }

    #[test]
    fn protection_is_told_from_everything_else() {
        let folder = folder("check-protection");
        let path = folder.join("file");
        let mark = |bytes: &[u8]| {
            fs::write(&path, bytes).expect("write");
            protection(&path)
        };
        let mut file = mp4::tests::boxed(b"ftyp", b"isomiso2");
        file.extend(mp4::tests::moov(&[b"avc1", b"enca"]));
        file.extend(mp4::tests::boxed(b"mdat", &[7; 500]));
        assert_eq!(mark(&file).as_deref(), Some("enca"));
        // Cut short, it is no less protected.
        assert_eq!(mark(&file[..file.len() - 100]).as_deref(), Some("enca"));
        assert_eq!(
            mark(&matroska::tests::encrypted()).as_deref(),
            Some("ContentEncryption")
        );
        for other in [&whole_mp4()[..], b"", b"not media", &[0; 5000]] {
            assert_eq!(mark(other), None);
        }
        fs::remove_file(&path).expect("remove");
        assert_eq!(protection(&path), None);
        assert_eq!(protection(&folder), None);
    }

    #[test]
    fn a_look_for_protection_ends_soon_in_any_file() {
        let folder = folder("check-protection-long");
        // More boxes than it reads, each a jump away from the last.
        let mut file = whole_mp4();
        for _ in 0..2 * READS {
            file.extend(mp4::tests::boxed(b"free", &[0; 8 * 1024]));
        }
        file.extend(mp4::tests::moov(&[b"encv"]));
        let path = folder.join("file");
        fs::write(&path, &file).expect("write");
        assert_eq!(protection(&path), None);
        assert_eq!(verdict(media(&path, None, &go_on)), "protected: encv");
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
            verdict(media(Path::new("/dev/null"), None, &go_on)),
            "it is not a file"
        );
    }
}
