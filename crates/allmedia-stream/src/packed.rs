//! Sound without a container: frames of AAC or MP3, one after the other, with
//! a tag in front of each segment.

use std::{
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
};

use crate::container::HEAD_BYTES;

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

/// How long the frame of AAC is that `head` begins with, its header included.
pub(crate) fn aac_frame(head: &[u8]) -> Option<usize> {
    let head = head.first_chunk::<7>()?;
    let is_start = head[0] == 0xFF && head[1] & 0xF6 == 0xF0;
    // The sampling rates after the 13th are not in use.
    let has_rate = (head[2] >> 2) & 0xF < 13;
    let [high, middle, low] = [head[3] & 3, head[4], head[5] >> 5].map(usize::from);
    let len = high << 11 | middle << 3 | low;
    (is_start && has_rate && len > head.len()).then_some(len)
}

/// How long the frame of MP3 is that `head` begins with.
pub(crate) fn mp3_frame(head: &[u8]) -> Option<usize> {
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
    Some([144_000, 72_000][low] * kbps / hertz + padding)
}

/// Whether the frame of MP3 that `head` begins with has no sound in it, but
/// the number of the frames that follow.
fn is_index(head: &[u8]) -> bool {
    let is_first = head.get(1).is_some_and(|byte| (byte >> 3) & 3 == 3);
    let is_mono = head.get(3).is_some_and(|byte| byte >> 6 == 3);
    let side = match (is_first, is_mono) {
        (true, false) => 32,
        (true, true) | (false, false) => 17,
        (false, true) => 9,
    };
    let has = |at: usize, name: &[u8]| head.get(at..at + 4) == Some(name);
    has(4 + side, b"Xing") || has(4 + side, b"Info") || has(36, b"VBRI")
}

/// The part of a segment that is sound, when the sound is in no container:
/// these bytes of all segments, put end to end, are one file. Left out are the
/// tags, which say when a segment plays, and the frame in which an MP3 says
/// how long it is, as it would speak for one segment only.
///
/// A segment that begins with something else is sound from there on. Blocks.
///
/// # Errors
///
/// Those of reading.
pub fn sound_in(segment: &mut (impl Read + Seek)) -> io::Result<Range<u64>> {
    let mut end = segment.seek(SeekFrom::End(0))?;
    let (start, mut head) = behind_tags(segment)?;
    // One that is cut short ends before its tag does.
    let mut start = start.min(end);
    if let Some(len) = mp3_frame(&head).filter(|_| is_index(&head)) {
        start = (start + len as u64).min(end);
    }
    if end - start >= OLD_TAG {
        read_at(segment, end - OLD_TAG, 3, &mut head)?;
        if head == b"TAG" {
            end -= OLD_TAG;
        }
    }
    Ok(start..end)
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
    use crate::container::{Container, sniff};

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
            (mp3(b"VBRI"), vec![]),
        ] {
            let all = [&before[..], &sound, &after].concat();
            let found = sound_in(&mut Cursor::new(&all)).expect("read");
            let end = before.len() + sound.len();
            assert_eq!(found, before.len() as u64..end as u64);
        }
        // Nothing but a tag, and one that is cut short.
        let empty = |all: &[u8]| sound_in(&mut Cursor::new(all)).expect("read").is_empty();
        assert!(empty(b"") && empty(&id3(63)) && empty(&id3(63)[..40]));
    }
}
