//! Sound without a container: frames of AAC or MP3, one after the other, with
//! a tag in front of each segment.

use std::{
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
};

use crate::container::{Container, HEAD_BYTES, sniff};

/// More than any frame is long: 13 bits say how long one of AAC is. Wherever a
/// segment was cut, its next frame begins before this.
const LONGEST: usize = 8 * 1024;

/// How many frames in a row prove that they are frames, where the first of them
/// is not at the start.
const PROOF: usize = 3;

/// The longest beginning of a frame that is looked at.
const HEADER: usize = 7;

/// Apple's name for the tag that comes with the encrypted samples of sound.
const ENCRYPTED: &[u8] = b"com.apple.streaming.audioDescription";

/// Apple's name for the tag that says when the first frame of a segment plays.
const TIMESTAMP: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";

/// How much of the tags is looked through for these two.
const LONGEST_MARK: u64 = 64 * 1024;

/// How many tags are passed over in front of the first frame. One is what a
/// segment has.
const MOST_TAGS: usize = 8;

/// The length of the tag that MP3 files of old have at their end.
const OLD_TAG: u64 = 128;

/// The beginning of what is behind the tags in front of a piece, and where that
/// is. A tag says nothing about what the piece is. Blocks.
pub(crate) fn behind_tags(piece: &mut (impl Read + Seek)) -> io::Result<(u64, Vec<u8>)> {
    let (mut start, mut head) = (0, Vec::new());
    for _ in 0..=MOST_TAGS {
        read_at(piece, start, HEAD_BYTES as u64, &mut head)?;
        let Some(len) = tag(&head) else { break };
        start += len;
    }
    Ok((start, head))
}

/// How long the ID3 tag is that `head` begins with. `None` when it begins with
/// something else.
fn tag(head: &[u8]) -> Option<u64> {
    let [b'I', b'D', b'3', _, _, flags, size @ ..] = head else {
        return None;
    };
    // Seven bits a byte. A tag may have a foot as long as its head.
    let size =
        (size.first_chunk::<4>()?.iter()).fold(0, |sum, byte| sum << 7 | u64::from(byte & 0x7F));
    let foot = if flags & 0x10 == 0 { 0 } else { 10 };
    Some(size + 10 + foot)
}

/// What a frame of sound without a container says of itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PackedFrame {
    /// Its length in bytes, with its header.
    pub len: usize,
    /// How many samples of each channel it holds.
    pub samples: u32,
    /// How many of these play in a second.
    pub rate: u32,
    /// Whether it has one channel. `None`: it doesn't say how many there are.
    pub is_mono: Option<bool>,
}

impl PackedFrame {
    /// How many bytes [`PackedFrame::read`] wants to see.
    pub const HEADER: usize = HEADER;

    /// The frame that `head` begins with, of sound that is `kind`. `None` when
    /// none begins there, and for every kind but AAC and MP3.
    pub fn read(head: &[u8], kind: Container) -> Option<Self> {
        match kind {
            Container::Aac => aac_header(head),
            Container::Mp3 => mp3_header(head),
            _ => None,
        }
    }
}

/// How long the frame of AAC is that `head` begins with, its header included.
pub(crate) fn aac_frame(head: &[u8]) -> Option<usize> {
    aac_header(head).map(|frame| frame.len)
}

/// How long the frame of MP3 is that `head` begins with.
pub(crate) fn mp3_frame(head: &[u8]) -> Option<usize> {
    mp3_header(head).map(|frame| frame.len)
}

fn aac_header(head: &[u8]) -> Option<PackedFrame> {
    /// After the 13th they are not in use.
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    let head = head.first_chunk::<HEADER>()?;
    let is_start = head[0] == 0xFF && head[1] & 0xF6 == 0xF0;
    let rate = *RATES.get(usize::from((head[2] >> 2) & 0xF))?;
    let [high, middle, low] = [head[3] & 3, head[4], head[5] >> 5].map(usize::from);
    let len = high << 11 | middle << 3 | low;
    let channels = (head[2] & 1) << 2 | head[3] >> 6;
    (is_start && len > head.len()).then_some(PackedFrame {
        len,
        samples: 1024 * (u32::from(head[6] & 3) + 1),
        rate,
        is_mono: (channels > 0).then_some(channels == 1),
    })
}

fn mp3_header(head: &[u8]) -> Option<PackedFrame> {
    /// In kbit/s, for MPEG-1 and for the lower sampling rates.
    const RATES: [[usize; 15]; 2] = [
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    let head = head.first_chunk::<4>()?;
    let is_layer_3 = (head[1] >> 1) & 3 == 1;
    if head[0] != 0xFF || head[1] & 0xE0 != 0xE0 || !is_layer_3 {
        return None;
    }
    // How much lower the sampling rate is than with MPEG-1.
    let (low, lower) = match (head[1] >> 3) & 3 {
        3 => (0, 1),
        2 => (1, 2),
        0 => (1, 4),
        _ => return None,
    };
    let hertz = [44_100, 48_000, 32_000].get(usize::from((head[2] >> 2) & 3))? / lower;
    // A bitrate of its own says nothing about the length.
    let kbps = RATES[low]
        .get(usize::from(head[2] >> 4))
        .filter(|kbps| **kbps > 0)?;
    let padding = usize::from((head[2] >> 1) & 1);
    Some(PackedFrame {
        len: [144_000, 72_000][low] * kbps / hertz + padding,
        samples: [1152, 576][low],
        rate: hertz as u32,
        is_mono: Some(head[3] >> 6 == 3),
    })
}

/// Whether the frame of MP3 that `head` begins with has no sound in it, but
/// the number of the frames that follow.
fn is_index(head: &[u8]) -> bool {
    let Some(side) = mp3_side(head) else {
        return false;
    };
    let has = |at: usize, name: &[u8]| head.get(at..at + 4) == Some(name);
    // Some have a checksum behind the header, which not every writer counts.
    let is_there = |name: &[u8]| has(4 + side, name) || has(6 + side, name);
    is_there(b"Xing") || is_there(b"Info") || has(36, b"VBRI")
}

/// How long the side information of the MP3 frame is that `head` begins with.
/// The number of all frames is written behind it, where a file has one.
pub fn mp3_side(head: &[u8]) -> Option<usize> {
    let head = head.first_chunk::<4>()?;
    Some(match ((head[1] >> 3) & 3 == 3, head[3] >> 6 == 3) {
        (true, false) => 32,
        (true, true) | (false, false) => 17,
        (false, true) => 9,
    })
}

/// A segment of a stream whose sound is in no container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackedSegment {
    /// What is in it behind its tags.
    pub holds: Holds,
    /// The bytes that are sound: those of all segments, put end to end, are one
    /// file. Left out are the tags, which say when a segment plays, and the
    /// frame in which an MP3 says how long it is, as it would speak for one
    /// segment only.
    pub sound: Range<u64>,
    /// When the first frame plays, if a tag says so: in ticks of 90 000 a
    /// second on the clock of a transport stream, which starts anew after 33
    /// bits. Pictures that go with the sound are on the same clock.
    pub time: Option<u64>,
}

/// What a segment turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Holds {
    /// It is empty, or has nothing but tags.
    Nothing,
    /// Frames of AAC or MP3, or media in a container.
    Media(Container),
    /// Something that servers send in place of media, in words that go behind
    /// "it is".
    Foreign(&'static str),
    /// It ends inside a tag in front of it: it is cut short, or the tag says a
    /// length that is wrong. Nobody knows where its sound would begin.
    CutInTag,
    /// Sound whose samples are encrypted, as HLS has it with a DRM system.
    Protected,
    Unknown,
}

impl PackedSegment {
    /// Looks at the start of a segment, and at its tags. What comes after the
    /// first frames is not checked. Blocks.
    ///
    /// # Errors
    ///
    /// Those of reading.
    pub fn read(segment: &mut (impl Read + Seek)) -> io::Result<Self> {
        let mut end = segment.seek(SeekFrom::End(0))?;
        let (start, mut head) = behind_tags(segment)?;
        let is_cut = start > end;
        let mut start = start.min(end);
        let mut tags = Vec::new();
        read_at(segment, 0, start.min(LONGEST_MARK), &mut tags)?;
        let holds = if place_of(ENCRYPTED, &tags).is_some() {
            Holds::Protected
        } else if is_cut {
            Holds::CutInTag
        } else {
            found(segment, start, end, &head)?
        };
        if let Some(len) = mp3_frame(&head).filter(|_| is_index(&head)) {
            start = (start + len as u64).min(end);
        }
        if end - start >= OLD_TAG {
            read_at(segment, end - OLD_TAG, 3, &mut head)?;
            if head == b"TAG" {
                end -= OLD_TAG;
            }
        }
        Ok(Self {
            holds,
            sound: start..end,
            time: time(&tags),
        })
    }
}

/// Where what follows `name` is in `tags`.
fn place_of(name: &[u8], tags: &[u8]) -> Option<usize> {
    let mut all = tags.windows(name.len());
    all.position(|here| here == name).map(|at| at + name.len())
}

/// See [`PackedSegment::time`].
fn time(tags: &[u8]) -> Option<u64> {
    let said = tags.get(place_of(TIMESTAMP, tags)?..)?;
    let ticks = u64::from_be_bytes(*said.first_chunk()?);
    // The clock has no more.
    (ticks < 1 << 33).then_some(ticks)
}

/// What is between `start` and `end`, where `head` is the beginning of it.
fn found(segment: &mut (impl Read + Seek), start: u64, end: u64, head: &[u8]) -> io::Result<Holds> {
    if head.is_empty() || head.starts_with(b"TAG") && end - start == OLD_TAG {
        return Ok(Holds::Nothing);
    }
    // Before the containers: some are known by a letter here and there.
    if let Some(what) = text(head) {
        return Ok(Holds::Foreign(what));
    }
    match sniff(head) {
        Container::Unknown => {}
        container => return Ok(Holds::Media(container)),
    }
    // Some are cut anywhere, and begin with the rest of a frame.
    let mut near = Vec::new();
    read_at(segment, start, ((PROOF + 1) * LONGEST) as u64, &mut near)?;
    let rest = usize::try_from(end - start).unwrap_or(usize::MAX);
    let kinds: [(Container, Frame); 2] = [(Container::Aac, aac_frame), (Container::Mp3, mp3_frame)];
    let starts = 1..near.len().min(LONGEST);
    let first = starts.into_iter().find_map(|at| {
        let mut kinds = kinds.iter();
        kinds.find(|(_, frame)| is_proven(&near, at, rest, *frame))
    });
    Ok(first.map_or(Holds::Unknown, |(kind, _)| Holds::Media(*kind)))
}

/// Tells how long the frame is that some bytes begin with.
type Frame = fn(&[u8]) -> Option<usize>;

/// Whether frames start at `at`: some in a row, or fewer up to the end of the
/// segment, `rest` bytes from the start of `near`.
fn is_proven(near: &[u8], mut at: usize, rest: usize, frame: Frame) -> bool {
    for count in 0..PROOF {
        if at + HEADER > rest {
            return count > 1 || count == 1 && at == rest;
        }
        let Some(len) = near.get(at..).and_then(frame) else {
            return false;
        };
        at += len;
    }
    true
}

/// What a text is that came in place of media. `None` for anything else.
fn text(head: &[u8]) -> Option<&'static str> {
    let whole = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let start = whole.trim_ascii_start();
    let begins = |with: &str| {
        let start = start.get(..with.len());
        start.is_some_and(|start| start.eq_ignore_ascii_case(with.as_bytes()))
    };
    if begins("<!doctype html") || begins("<html") {
        return Some("a web page, not media");
    }
    if begins("<?xml") {
        return Some("an XML file, not media");
    }
    let text = match str::from_utf8(head) {
        Ok(text) => text,
        // A character that was cut in two where the reading stopped.
        Err(error) if error.error_len().is_none() => {
            str::from_utf8(&head[..error.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return None,
    };
    // A few bytes can look like it by chance.
    let is_text =
        text.len() >= 8 && (text.chars()).all(|c| !c.is_control() || c.is_ascii_whitespace());
    is_text.then_some("text, not media")
}

fn read_at(from: &mut (impl Read + Seek), at: u64, len: u64, into: &mut Vec<u8>) -> io::Result<()> {
    into.clear();
    from.seek(SeekFrom::Start(at))?;
    from.take(len).read_to_end(into).map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// An ID3 tag that holds `len` bytes.
    fn id3(len: u8) -> Vec<u8> {
        let head = [b'I', b'D', b'3', 4, 0, 0, 0, 0, len >> 7, len & 0x7F];
        [&head[..], &vec![0xFF; usize::from(len)]].concat()
    }

    fn mp3(content: &[u8]) -> Vec<u8> {
        let mut frame = [&[0xFF, 0xFB, 0x90, 0x00][..], &[0; 413]].concat();
        frame[36..36 + content.len()].copy_from_slice(content);
        frame
    }

    #[test]
    fn lengths_of_frames() {
        for (head, len) in [
            // 128 kbit/s at 44.1 kHz, and with a byte more.
            ([0xFF, 0xFB, 0x90, 0x00], Some(417)),
            ([0xFF, 0xFB, 0x92, 0x00], Some(418)),
            // 320 kbit/s at 48 kHz.
            ([0xFF, 0xFB, 0xE4, 0x00], Some(960)),
            // MPEG-2: 64 kbit/s at 22.05 kHz. MPEG-2.5: 8 kbit/s at 8 kHz.
            ([0xFF, 0xF3, 0x80, 0x00], Some(208)),
            ([0xFF, 0xE3, 0x18, 0x00], Some(72)),
            // No bitrate, one that is not in use, no sampling rate, no
            // version, and another layer.
            ([0xFF, 0xFB, 0x00, 0x00], None),
            ([0xFF, 0xFB, 0xF0, 0x00], None),
            ([0xFF, 0xFB, 0x9C, 0x00], None),
            ([0xFF, 0xEB, 0x90, 0x00], None),
            ([0xFF, 0xFD, 0x90, 0x00], None),
        ] {
            assert_eq!(mp3_frame(&head), len, "{head:x?}");
        }
        assert_eq!(
            aac_frame(&[0xFF, 0xF1, 0x50, 0x80, 0x19, 0x1F, 0xFC]),
            Some(200)
        );
        assert_eq!(aac_frame(&[0xFF, 0xF1, 0x7C, 0x80, 0x19, 0x1F, 0xFC]), None);
        assert_eq!(aac_frame(&[0xFF, 0xF1, 0x50]), None);
    }

    /// A cover, and then the time at which the piece plays.
    #[test]
    fn a_piece_is_known_behind_all_its_tags() {
        let cover = [&b"ID3\x04\0\0\0\0\x40\0"[..], &vec![0xFF; 64 << 7]].concat();
        for tags in [vec![], id3(63), cover.clone(), [cover, id3(63)].concat()] {
            let piece = [&tags[..], &mp3(b"").repeat(2)].concat();
            let (start, head) = behind_tags(&mut Cursor::new(piece)).expect("read");
            assert_eq!(start, tags.len() as u64);
            assert_eq!(sniff(&head), Container::Mp3);
        }
    }

    #[test]
    fn a_frame_says_how_long_it_plays() {
        let frame = |len, samples, rate, is_mono| {
            Some(PackedFrame {
                len,
                samples,
                rate,
                is_mono,
            })
        };
        for (head, is) in [
            (
                [0xFF, 0xFB, 0x90, 0x00],
                frame(417, 1152, 44_100, Some(false)),
            ),
            (
                [0xFF, 0xFB, 0x90, 0xC0],
                frame(417, 1152, 44_100, Some(true)),
            ),
            (
                [0xFF, 0xF3, 0x80, 0x00],
                frame(208, 576, 22_050, Some(false)),
            ),
            ([0xFF, 0xE3, 0x18, 0xC0], frame(72, 576, 8_000, Some(true))),
        ] {
            assert_eq!(PackedFrame::read(&head, Container::Mp3), is);
        }
        for (head, is) in [
            (
                [0xFF, 0xF1, 0x50, 0x80, 0x19, 0x1F, 0xFC],
                frame(200, 1024, 44_100, Some(false)),
            ),
            // Mono, and two blocks. Then channels that are described inside.
            (
                [0xFF, 0xF1, 0x4C, 0x40, 0x19, 0x1F, 0xFD],
                frame(200, 2048, 48_000, Some(true)),
            ),
            (
                [0xFF, 0xF1, 0x50, 0x00, 0x19, 0x1F, 0xFC],
                frame(200, 1024, 44_100, None),
            ),
        ] {
            assert_eq!(PackedFrame::read(&head, Container::Aac), is);
            assert_eq!(PackedFrame::read(&head, Container::MpegTs), None);
        }
    }

    /// The tag of HLS that says when a segment plays.
    fn timed(ticks: u64) -> Vec<u8> {
        let said = [TIMESTAMP, &ticks.to_be_bytes()].concat();
        let mut tag = id3(63);
        tag[10..20].copy_from_slice(b"PRIV\0\0\0\x35\0\0");
        tag[20..73].copy_from_slice(&said);
        tag
    }

    #[test]
    fn a_tag_says_when_a_segment_plays() {
        let sound = mp3(b"").repeat(2);
        let last = (1 << 33) - 1;
        for (tags, time) in [
            (vec![], None),
            (id3(63), None),
            (timed(0), Some(0)),
            (timed(900_000), Some(900_000)),
            (timed(last), Some(last)),
            // More than the clock has.
            (timed(last + 1), None),
            (timed(u64::MAX), None),
            ([id3(200), timed(5)].concat(), Some(5)),
        ] {
            let found = read(&[&tags[..], &sound].concat());
            assert_eq!(found.time, time);
            assert_eq!(found.holds, Holds::Media(Container::Mp3));
        }
        // Cut in the middle of the number, and a size that no tag has.
        assert_eq!(read(&timed(5)[..70]).time, None);
        let mut huge = [timed(5), sound].concat();
        huge[6..10].fill(0x7F);
        let found = read(&huge);
        assert_eq!((found.time, found.holds), (Some(5), Holds::CutInTag));
        assert!(found.sound.is_empty());
    }

    fn read(all: &[u8]) -> PackedSegment {
        PackedSegment::read(&mut Cursor::new(all)).expect("read")
    }

    #[test]
    fn only_the_sound_of_a_segment_is_taken() {
        let sound = mp3(b"").repeat(2);
        let old = [&b"TAG"[..], &[b' '; 125]].concat();
        for (before, after) in [
            (vec![], vec![]),
            (id3(63), vec![]),
            ([id3(200), id3(5)].concat(), vec![]),
            (
                [id3(63), mp3(b"Info\0\0\0\x01\0\0\0\x02")].concat(),
                old.clone(),
            ),
            (mp3(b"Xing"), vec![]),
            (mp3(b"\0\0Xing"), vec![]),
            (mp3(b"VBRI"), vec![]),
        ] {
            let found = read(&[&before[..], &sound, &after].concat());
            let end = before.len() + sound.len();
            assert_eq!(found.sound, before.len() as u64..end as u64);
            assert_eq!(found.holds, Holds::Media(Container::Mp3));
        }
        // Nothing but a tag, and one that is cut short.
        for (empty, holds) in [
            (&b""[..], Holds::Nothing),
            (&id3(63), Holds::Nothing),
            (&id3(63)[..40], Holds::CutInTag),
            (&old, Holds::Nothing),
        ] {
            let found = read(empty);
            assert!(found.sound.is_empty(), "{found:?}");
            assert_eq!(found.holds, holds);
        }
    }

    #[test]
    fn a_segment_says_what_it_is() {
        let aac = [
            &[0xFF, 0xF1, 0x50, 0x80, 0x19, 0x1F, 0xFC][..],
            &[0x21; 193],
        ]
        .concat();
        let mp3 = mp3(b"");
        let ts = [&[0x47][..], &[0xAA; 187]].concat().repeat(4);
        let page = b"\n<!DOCTYPE html><p>Your link has expired</p>".to_vec();
        let denied = b"<?xml version=\"1.0\"?><Error/>".to_vec();
        let (aac_holds, mp3_holds) = (Container::Aac, Container::Mp3);
        for (piece, holds) in [
            (aac.repeat(4), Holds::Media(aac_holds)),
            (mp3.repeat(4), Holds::Media(mp3_holds)),
            // Cut anywhere, at both ends.
            (aac.repeat(5)[150..950].to_vec(), Holds::Media(aac_holds)),
            (mp3.repeat(5)[9..2000].to_vec(), Holds::Media(mp3_holds)),
            (mp3.repeat(2)[9..].to_vec(), Holds::Media(mp3_holds)),
            // Not one whole frame.
            (mp3[9..].to_vec(), Holds::Unknown),
            (ts, Holds::Media(Container::MpegTs)),
            (page, Holds::Foreign("a web page, not media")),
            (denied, Holds::Foreign("an XML file, not media")),
            (b"Forbidden".to_vec(), Holds::Foreign("text, not media")),
            (vec![0; 5000], Holds::Unknown),
        ] {
            assert_eq!(read(&piece).holds, holds, "{:?}", &piece[..8]);
            assert_eq!(read(&[id3(63), piece].concat()).holds, holds);
        }
        let mut tag = id3(63);
        tag[20..56].copy_from_slice(ENCRYPTED);
        assert_eq!(read(&[tag, aac].concat()).holds, Holds::Protected);
    }
}
