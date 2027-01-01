//! What is said about a file beside its media: its title, who made it, and a
//! picture for its cover.
//!
//! Cutlass's readers pass over all of it, and of its writers the one for
//! Matroska can put a cover into a file and none a title. So it is read and
//! written here, for each kind of file in its own way:
//!
//! - MP4 and M4A, and QuickTime's MOV: a list of items in the description of
//!   the movie ([`list`]), which is changed in a file that is finished
//!   ([`edit`]).
//! - MP3: a tag in front of the sound ([`id3`]), in a finished file and in one
//!   that is made from AAC.
//! - WebM and Matroska: a list of elements before the media ([`elements`]),
//!   which a copy gets and a finished file does not.
//!
//! **What an input says may come from anybody.** It is a few words that are
//! nice to have, so nothing of it can cost the file: what is broken, too long or
//! too much is left out without a word, and the copy goes on.

pub(crate) mod edit;
pub(crate) mod elements;
pub(crate) mod id3;
pub(crate) mod list;

use std::{
    fs::File,
    io::{BufWriter, Read as _},
    path::{Path, PathBuf},
};

use allmedia_media::{Container, MediaError, MediaOutput, Output, Progress, StreamDesc, Tags};

use crate::{
    audio,
    files::{Pieces, Scratch, Watch},
    job::Control,
};

/// The longest text of one field, in bytes. Descriptions of videos have a few
/// thousand.
pub(crate) const LONGEST_TEXT: usize = 256 * 1024;

/// The largest cover, in bytes. Players read all of it before the first
/// second, and the largest that sites give have some two megabytes.
pub(crate) const LARGEST_COVER: usize = 16 << 20;

/// New words for a file, and where the file with them goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Job {
    pub(crate) input: PathBuf,
    /// What the operation says the input holds.
    pub(crate) streams: Vec<StreamDesc>,
    pub(crate) out: Output,
    pub(crate) text: Tags,
    /// The file with the picture.
    pub(crate) cover: Option<PathBuf>,
}

/// Does the job on the calling thread. The file is copied with the new words
/// in it, and takes its name when it is whole, which may be that of the input.
pub(crate) fn run(job: &Job, control: &Control) -> Result<MediaOutput, MediaError> {
    let said = Said {
        text: job.text.clone(),
        cover: job.cover.as_deref().map(Cover::read).transpose()?,
    }
    .tidied();
    let watch = Watch::new(control);
    let mut pieces = Pieces::open(std::slice::from_ref(&job.input), &watch)?;
    let layout = if job.out.container == Container::Mp3 {
        // It is read twice: what is no MP3 gets no tag.
        watch.expect(pieces.len().saturating_mul(2));
        pieces = audio::mp3::check(pieces, control)?;
        let change = id3::plan(&mut pieces, &said)?;
        pieces.end_at(change.media.end);
        edit::Layout::of_mp3(change)
    } else {
        watch.expect(pieces.len());
        edit::plan(&mut pieces, control, &said)?
    };

    let (scratch, file) = Scratch::beside(&job.out.path)?;
    let mut copy = edit::Copy {
        pieces: &mut pieces,
        control,
        name: &job.out.path,
        out: BufWriter::new(file),
    };
    copy.write(&layout)?;
    let file = copy.out.into_inner();
    drop(file.map_err(|error| MediaError::io(&job.out.path, error.into_error()))?);
    // The input is closed before the output takes its name.
    drop(pieces);
    if control.stopped() {
        return Err(MediaError::Cancelled);
    }
    scratch.rename_onto(&job.out.path)?;
    control.report(Progress::Fraction(1.0));
    let streams = job.streams.iter().cloned();
    let streams = streams.map(|stream| stream.in_container(job.out.container));
    Ok(MediaOutput::of(&job.out, streams.collect()))
}

/// What a file says about itself, as far as it is known here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Said {
    pub(crate) text: Tags,
    pub(crate) cover: Option<Cover>,
}

/// A picture that every player shows.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Cover {
    pub(crate) picture: Picture,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Picture {
    Jpeg,
    Png,
}

impl std::fmt::Debug for Cover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cover({:?}, {} bytes)", self.picture, self.bytes.len())
    }
}

impl Cover {
    /// Reads the picture in a file that the caller wants as a cover.
    pub(crate) fn read(path: &Path) -> Result<Self, MediaError> {
        let most = u64::try_from(LARGEST_COVER).unwrap_or(u64::MAX);
        let mut bytes = Vec::new();
        // One that says it is too large is not read at all.
        let is_too_large = File::open(path)
            .and_then(|file| {
                let said = file.metadata()?.len();
                Ok(said > most || file.take(most + 1).read_to_end(&mut bytes)? > LARGEST_COVER)
            })
            .map_err(|error| MediaError::input(path, &error))?;
        if is_too_large {
            return Err(MediaError::unreadable(
                path,
                "it is larger than the 16 MB a cover may have",
            ));
        }
        Self::of(&bytes)
            .ok_or_else(|| MediaError::unreadable(path, "it is not a JPEG or PNG picture"))
    }

    /// The picture in these bytes. By its first ones: what a file calls a
    /// picture is often wrong.
    pub(crate) fn of(bytes: &[u8]) -> Option<Self> {
        let picture = if bytes.starts_with(b"\xFF\xD8\xFF") {
            Picture::Jpeg
        } else if bytes.starts_with(b"\x89PNG\r\n\x1A\n") {
            Picture::Png
        } else {
            return None;
        };
        (bytes.len() <= LARGEST_COVER).then(|| Self {
            picture,
            bytes: bytes.to_vec(),
        })
    }
}

impl Said {
    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty() && self.cover.is_none()
    }

    /// The same as it is written: every text by the rules of [`tidy`]. One
    /// that is empty then stays, and takes away what a file had.
    pub(crate) fn tidied(mut self) -> Self {
        for text in fields_mut(&mut self.text).into_iter().flatten() {
            *text = tidy(text);
        }
        self
    }

    /// What a copy has to say: what the first of these says that has a title,
    /// or if none has one, the first that says anything.
    pub(crate) fn pick(inputs: impl IntoIterator<Item = Self>) -> Self {
        let mut first = Self::default();
        for said in inputs {
            if said.text.title.is_some() {
                return said;
            }
            if first.is_empty() {
                first = said;
            }
        }
        first
    }
}

/// The fields of these in the order they are always gone through: title,
/// artist, album, date, comment.
pub(crate) fn fields(tags: &Tags) -> [Option<&str>; 5] {
    [
        &tags.title,
        &tags.artist,
        &tags.album,
        &tags.date,
        &tags.comment,
    ]
    .map(Option::as_deref)
}

/// The same to change.
pub(crate) fn fields_mut(tags: &mut Tags) -> [&mut Option<String>; 5] {
    [
        &mut tags.title,
        &mut tags.artist,
        &mut tags.album,
        &mut tags.date,
        &mut tags.comment,
    ]
}

/// Text as it goes into a file: every line ends in the same way, no zero ends
/// it early, and what goes beyond [`LONGEST_TEXT`] is cut off.
pub(crate) fn tidy(text: &str) -> String {
    let mut text = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\0', "");
    text.truncate(text.floor_char_boundary(LONGEST_TEXT));
    text
}

/// Text that was found in a file, if it says anything.
pub(crate) fn found(text: &[u8]) -> Option<String> {
    if text.len() > LONGEST_TEXT {
        return None;
    }
    let text = tidy(std::str::from_utf8(text).ok()?);
    (!text.is_empty()).then_some(text)
}

/// The same in UTF-16, with the byte that counts most in front.
pub(crate) fn found_wide(text: &[u8]) -> Option<String> {
    if text.len() > LONGEST_TEXT {
        return None;
    }
    let units = text.as_chunks().0.iter();
    let units: Vec<u16> = units.map(|two| u16::from_be_bytes(*two)).collect();
    found(String::from_utf16(&units).ok()?.as_bytes())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn titled(title: &str) -> Said {
        let mut said = Said::default();
        said.text.title = Some(title.into());
        said
    }

    #[test]
    fn the_first_title_counts_and_then_the_first_word() {
        let mut dated = Said::default();
        dated.text.date = Some("2024".into());
        let none = Said::default();
        let pick = |all: &[&Said]| Said::pick(all.iter().copied().cloned());
        let (a, b) = (titled("a"), titled("b"));
        assert_eq!(pick(&[&none, &dated, &a, &b]), a);
        assert_eq!(pick(&[&none, &dated, &none]), dated);
        assert_eq!(pick(&[&none, &none]), none);
        assert_eq!(pick(&[]), none);
    }

    #[test]
    fn text_is_tidied_and_never_cut_inside_a_letter() {
        assert_eq!(tidy("a\r\nb\rc\nd\0e"), "a\nb\nc\nde");
        let long = "é".repeat(LONGEST_TEXT);
        let cut = tidy(&format!("x{long}"));
        assert_eq!(cut.len(), LONGEST_TEXT - 1);
        assert!(cut.ends_with('é'));
    }

    #[test]
    fn text_in_a_file_is_taken_when_it_is_text() {
        assert_eq!(found("Zoë 東京".as_bytes()).as_deref(), Some("Zoë 東京"));
        assert_eq!(found(b"caf\xE9"), None);
        assert_eq!(found(b""), None);
        assert_eq!(found(b"\0"), None);
        assert_eq!(found(&vec![b'a'; LONGEST_TEXT + 1]), None);
        assert_eq!(found_wide(&[0x67, 0x71, 0, b'a']).as_deref(), Some("東a"));
        // Half of a pair.
        assert_eq!(found_wide(&[0xD8, 0]), None);
    }

    #[test]
    fn a_cover_is_a_jpeg_or_a_png_of_a_size_that_makes_sense() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/allmedia-media-cutlass-unit/cover");
        fs::create_dir_all(&dir).expect("make the folder");
        let path = dir.join("cover");
        let read = |bytes: &[u8]| {
            fs::write(&path, bytes).expect("write");
            Cover::read(&path).map_err(|error| match error {
                MediaError::InputUnreadable {
                    path: named,
                    reason,
                } => {
                    assert_eq!(named, path);
                    reason
                }
                other => panic!("{other:?}"),
            })
        };
        let jpeg = b"\xFF\xD8\xFF\xE0 and so on";
        assert_eq!(read(jpeg).expect("a picture").picture, Picture::Jpeg);
        let png = b"\x89PNG\r\n\x1A\n and so on";
        assert_eq!(read(png).expect("a picture").picture, Picture::Png);
        for other in [&b""[..], b"RIFF\0\0\0\0WEBPVP8 ", b"<html>"] {
            let reason = read(other).expect_err("no picture");
            assert_eq!(reason, "it is not a JPEG or PNG picture");
        }
        // A hundred megabytes, of which hardly any are read.
        let file = File::options().write(true).open(&path).expect("open");
        file.set_len(100 << 20).expect("grow");
        let reason = Cover::read(&path).expect_err("too large").to_string();
        assert!(reason.contains("larger than the 16 MB"), "{reason}");
        fs::remove_file(&path).expect("remove");
        assert!(matches!(
            Cover::read(&path),
            Err(MediaError::InputMissing { .. })
        ));
    }
}
