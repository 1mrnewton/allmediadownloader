//! Raw AAC and MP3: a piece of such a stream is one frame after another.
//!
//! ffmpeg passes over whatever is between two frames. That is right for a
//! file, where any program may have left a tag, so a file only has to show
//! that it has frames at all. In a stream it means that a whole piece can be
//! something else and nobody hears of it.

use std::io::{Read, Seek};

use super::{Bytes, Fault, id3_length};

/// Which of the two it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Frames {
    Aac,
    Mp3,
}

/// More than any frame is long: 13 bits say how long one of AAC is. So
/// wherever a piece was cut, the next frame starts before this.
const LONGEST: usize = 8 * 1024;

/// How far behind the tags at the start of a file its first frame may be.
/// ffmpeg looks no further for the first one of MP3.
const FARTHEST: usize = 64 * 1024;

/// The most that may be lost in the middle of a piece, up to the next frame
/// that is whole: as much as the longest frame of stereo. More is a hole.
const SCRAP: usize = 1536;

/// How many frames in a row prove that they are frames.
const PROOF: usize = 3;

/// The longest beginning of a frame that is looked at.
const HEADER: usize = 6;

/// Whether there are frames at the start of a file, behind its tags. What
/// comes after them is not looked at.
pub(super) fn file(bytes: &mut Bytes<'_, impl Read + Seek>, kind: Frames) -> Result<(), Fault> {
    let mut at = 0u64;
    while let Some(tag) = id3_length(bytes.at(at, 10)?) {
        at = at.saturating_add(tag);
    }
    let rest = usize::try_from(bytes.len().saturating_sub(at)).unwrap_or(usize::MAX);
    let near = bytes.at(at, FARTHEST + PROOF * LONGEST)?;
    if (0..near.len().min(FARTHEST)).any(|from| kind.is_proven(near, from, rest)) {
        Ok(())
    } else {
        Err(Fault::Damaged(0))
    }
}

/// How a piece of a stream begins and ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Edges {
    /// Whether it begins with a frame, or with a tag before one.
    pub(super) begins: bool,
    /// Whether its last frame is all there.
    pub(super) ends: bool,
}

/// Goes through a piece of a stream, which has a tag with the time before
/// its first frame, or none.
pub(super) fn piece(bytes: &mut Bytes<'_, impl Read + Seek>, kind: Frames) -> Result<Edges, Fault> {
    let len = bytes.len();
    let (mut at, mut found, mut begins) = (0, false, true);
    while at < len {
        let header = bytes.at(at, 10)?;
        if let Some(tag) = id3_length(header) {
            at = at.saturating_add(tag);
            continue;
        }
        if found && let Some(frame) = kind.length(header) {
            at += frame as u64;
            continue;
        }
        let near = bytes.at(at, LONGEST + PROOF * LONGEST)?;
        let rest = usize::try_from(len - at).unwrap_or(usize::MAX);
        let farthest = if found { SCRAP } else { LONGEST };
        let next = (0..near.len().min(farthest)).find(|from| kind.is_proven(near, *from, rest));
        match next {
            Some(skip) => {
                begins &= found || skip == 0;
                (at, found) = (at + skip as u64, true);
            }
            // A tag at the end, unless it is the first bytes of a frame.
            None if found && rest <= SCRAP => {
                if !kind.is_cut_header(near) {
                    at = len;
                }
                break;
            }
            None => return Err(Fault::Damaged(at)),
        }
    }
    if found {
        Ok(Edges {
            begins,
            ends: at == len,
        })
    } else {
        Err(Fault::Wrong("there is no sound in it"))
    }
}

impl Frames {
    /// How long the frame is that starts with these bytes, if one does.
    pub(super) fn length(self, header: &[u8]) -> Option<usize> {
        match self {
            Self::Aac => aac(header),
            Self::Mp3 => mp3(header),
        }
    }

    /// Whether frames start at `at`: some in a row, or fewer up to exactly
    /// the end of the piece, `rest` bytes from the start of `near`.
    fn is_proven(self, near: &[u8], mut at: usize, rest: usize) -> bool {
        for count in 0..PROOF {
            if at == rest {
                return count > 0;
            }
            if at > rest {
                return count > 1;
            }
            let header = near.get(at..).unwrap_or_default();
            let Some(length) = self.length(header) else {
                return count > 0 && self.is_cut_header(header);
            };
            at += length;
        }
        true
    }

    /// Whether these last bytes are too few for a header, and a header could
    /// begin with them.
    fn is_cut_header(self, end: &[u8]) -> bool {
        // Where one is cut off, it goes on as these do.
        let sound: &[u8] = match self {
            Self::Aac => &[0xff, 0xf1, 0x50, 0x80, 0x19, 0x1f],
            Self::Mp3 => &[0xff, 0xfb, 0x90, 0x64],
        };
        !end.is_empty()
            && sound
                .get(end.len()..)
                .is_some_and(|missing| self.length(&[end, missing].concat()).is_some())
    }
}

/// An ADTS header: twelve set bits, a layer that is always 0, a sample rate
/// out of thirteen, and the length of the frame with its header.
fn aac(header: &[u8]) -> Option<usize> {
    let [a, b, c, d, e, f] = *header.first_chunk::<HEADER>()?;
    if a != 0xff || b & 0xf6 != 0xf0 || (c >> 2) & 0xf > 12 {
        return None;
    }
    let length = usize::from(d & 3) << 11 | usize::from(e) << 3 | usize::from(f) >> 5;
    (length > 7).then_some(length)
}

/// An MPEG audio header, of any of its three layers.
fn mp3(header: &[u8]) -> Option<usize> {
    /// In kbit/s, for each layer of MPEG-1, then for MPEG-2, where the last
    /// two are the same.
    const RATES: [[usize; 14]; 5] = [
        [
            32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        [
            32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        [
            32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    let [a, b, c, _] = *header.first_chunk::<4>()?;
    if a != 0xff || b & 0xe0 != 0xe0 {
        return None;
    }
    // How often the sample rates of MPEG-1 are halved.
    let halved = match (b >> 3) & 3 {
        3 => 0,
        2 => 1,
        0 => 2,
        _ => return None,
    };
    let layer = match (b >> 1) & 3 {
        3 => 1,
        2 => 2,
        1 => 3,
        _ => return None,
    };
    let row = match (halved, layer) {
        (0, layer) => layer - 1,
        (_, 1) => 3,
        _ => 4,
    };
    // 0 leaves the rate open, and 15 is none.
    let rate = usize::from(c >> 4).checked_sub(1)?;
    let bits = RATES[row].get(rate)? * 1000;
    let samples_a_second = [44100, 48000, 32000].get(usize::from((c >> 2) & 3))? >> halved;
    let padding = usize::from((c >> 1) & 1);
    Some(match (layer, halved) {
        (1, _) => (12 * bits / samples_a_second + padding) * 4,
        (3, 1 | 2) => 72 * bits / samples_a_second + padding,
        _ => 144 * bits / samples_a_second + padding,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::{super::bytes::tests::bytes, *};

    /// Frames of 200 bytes.
    pub(crate) fn aac_frames(count: usize) -> Vec<u8> {
        let mut one = vec![0xff, 0xf1, 0x50, 0x80, 200 >> 3, 0x1f, 0xfc];
        one.resize(200, 0x21);
        one.repeat(count)
    }

    /// Frames of 128 kbit/s at 44.1 kHz, 417 bytes each.
    pub(crate) fn mp3_frames(count: usize) -> Vec<u8> {
        let mut one = vec![0xff, 0xfb, 0x90, 0x64];
        one.resize(417, 0x55);
        one.repeat(count)
    }

    #[test]
    fn lengths_of_frames() {
        assert_eq!(aac(&aac_frames(1)), Some(200));
        for (header, length) in [
            // MPEG-1 layer 3: 128 kbit/s at 44.1 kHz, without and with
            // padding, and 320 at 48.
            ([0xff, 0xfb, 0x90, 0x64], Some(417)),
            ([0xff, 0xfb, 0x92, 0x64], Some(418)),
            ([0xff, 0xfb, 0xe4, 0x64], Some(960)),
            // MPEG-2 at 22.05 kHz and MPEG-2.5 at 8 kHz.
            ([0xff, 0xf3, 0x80, 0xc4], Some(208)),
            ([0xff, 0xe3, 0x48, 0xc4], Some(288)),
            // Layer 2: 192 kbit/s at 48 kHz. Layer 1: 384 at 44.1.
            ([0xff, 0xfd, 0xa4, 0], Some(576)),
            ([0xff, 0xff, 0xc0, 0], Some(416)),
            // No such rate, no such sample rate, no such layer or version.
            ([0xff, 0xfb, 0xf0, 0x64], None),
            ([0xff, 0xfb, 0x00, 0x64], None),
            ([0xff, 0xfb, 0x9c, 0x64], None),
            ([0xff, 0xf9, 0x90, 0x64], None),
            ([0xff, 0xeb, 0x90, 0x64], None),
            ([0xfe, 0xfb, 0x90, 0x64], None),
        ] {
            assert_eq!(mp3(&header), length, "{header:x?}");
        }
        assert_eq!(aac(&[0xff, 0xf1, 0x50]), None);
        assert_eq!(mp3(&[0xff]), None);
    }

    #[test]
    fn frames_with_a_tag_before_them_or_cut_anywhere() {
        for (kind, frames) in [(Frames::Aac, aac_frames(40)), (Frames::Mp3, mp3_frames(40))] {
            let tag = b"ID3\x04\0\0\0\0\0\x0aPRIV\0\0\0\0\0\0";
            let check = |piece: &[u8]| super::piece(&mut bytes(piece), kind);
            assert!(check(&frames).is_ok());
            assert!(check(&[tag, &frames[..]].concat()).is_ok());
            assert!(check(&[tag, &frames[..], tag, &frames[..]].concat()).is_ok());
            assert!(check(&frames[100..frames.len() - 30]).is_ok());
            // One frame is a piece as well.
            let one = frames.len() / 40;
            assert!(check(&frames[..one]).is_ok());
            assert!(check(&[tag, &frames[..one]].concat()).is_ok());
            assert!(check(tag).is_err());
            // A frame or two lost are a trifle, and more is a hole.
            for (lost, is_sound) in [(200, true), (1000, true), (2500, false), (5000, false)] {
                let mut hole = frames.clone();
                hole[7 * one..7 * one + lost].fill(0);
                assert_eq!(check(&hole).is_ok(), is_sound, "{kind:?}, {lost}");
            }
        }
    }

    #[test]
    fn where_a_piece_begins_and_ends() {
        let tag = b"ID3\x04\0\0\0\0\0\x0aPRIV\0\0\0\0\0\0";
        for (kind, frames) in [(Frames::Aac, aac_frames(40)), (Frames::Mp3, mp3_frames(40))] {
            let edges = |piece: &[u8]| {
                let edges = super::piece(&mut bytes(piece), kind).expect("frames");
                (edges.begins, edges.ends)
            };
            let len = frames.len();
            assert_eq!(edges(&frames), (true, true));
            assert_eq!(edges(&[tag, &frames[..]].concat()), (true, true));
            assert_eq!(edges(&[&frames[..], &[b'T'; 128]].concat()), (true, true));
            assert_eq!(edges(&frames[..len - 50]), (true, false));
            assert_eq!(edges(&[tag, &frames[..len - 50]].concat()), (true, false));
            assert_eq!(edges(&frames[50..]), (false, true));
            assert_eq!(edges(&frames[50..len - 50]), (false, false));
        }
    }

    #[test]
    fn a_cut_at_every_byte_of_a_header() {
        // Other headers than those a cut one is filled up with.
        let mut low_aac = vec![0xff, 0xf9, 0x6c, 0x40, 0x0d, 0x7f, 0xfc];
        low_aac.resize(107, 0x21);
        let mut low_mp3 = vec![0xff, 0xf3, 0x80, 0xc4];
        low_mp3.resize(208, 0x55);
        for (kind, frames, one, header) in [
            (Frames::Aac, aac_frames(40), 200, 7),
            (Frames::Aac, low_aac.repeat(40), 107, 7),
            (Frames::Mp3, mp3_frames(40), 417, 4),
            (Frames::Mp3, low_mp3.repeat(40), 208, 4),
        ] {
            let edges = |piece: &[u8]| {
                super::piece(&mut bytes(piece), kind).unwrap_or_else(|fault| panic!("{fault:?}"))
            };
            for whole in [1, 2, 3, 20, 39] {
                // Between two frames there is nothing to notice.
                assert!(edges(&frames[..whole * one]).ends);
                for cut in 1..=header {
                    let found = edges(&frames[..whole * one + cut]);
                    let expected = Edges {
                        begins: true,
                        ends: false,
                    };
                    assert_eq!(found, expected, "{kind:?}, {whole} frames and {cut} bytes");
                }
            }
            // What no header begins with is somebody's tag.
            for end in [&b"T"[..], b"TAG", &[0xff, 0x00], &[0, 0xff], &[0xff, 0xef]] {
                assert!(
                    edges(&[&frames[..], end].concat()).ends,
                    "{kind:?}, {end:x?}"
                );
            }
        }
    }

    #[test]
    fn a_file_shows_that_it_has_frames() {
        for (kind, frames) in [(Frames::Aac, aac_frames(40)), (Frames::Mp3, mp3_frames(40))] {
            let tag = b"ID3\x04\0\0\0\0\0\x0aPRIV\0\0\0\0\0\0";
            let check = |file: &[u8]| super::file(&mut bytes(file), kind);
            for before in [&b""[..], tag, &tag.repeat(3), &[0; 60_000], &[0xff; 3000]] {
                let file = [before, &frames].concat();
                assert!(check(&file).is_ok(), "{kind:?} after {}", before.len());
                // Whatever happened to the rest of it.
                assert!(check(&[&file[..], &[0; 9000], &frames].concat()).is_ok());
                assert!(check(&file[..file.len() - 100]).is_ok());
            }
            let one = frames.len() / 40;
            assert!(check(&frames[..one]).is_ok());
            for file in [&[][..], tag, &[0; 70_000], &noise(200_000), &[0xff; 9000]] {
                let found = check(file);
                assert!(matches!(found, Err(Fault::Damaged(0))), "{found:?}");
            }
            assert!(check(&[&[0; 70_000][..], &frames].concat()).is_err());
        }
        // Each is not the other.
        assert!(super::file(&mut bytes(&aac_frames(40)), Frames::Mp3).is_err());
        assert!(super::file(&mut bytes(&mp3_frames(40)), Frames::Aac).is_err());
    }

    fn noise(len: u32) -> Vec<u8> {
        (0..len)
            .map(|n| n.wrapping_mul(2_654_435_761).to_be_bytes()[1])
            .collect()
    }

    #[test]
    fn what_is_no_frames_at_all() {
        let noise = noise(50_000);
        for kind in [Frames::Aac, Frames::Mp3] {
            for piece in [
                &noise[..],
                b"Not Found",
                b"{\"error\":\"token expired\"}",
                &[0; 5000],
                &[0xff; 5000],
            ] {
                let found = super::piece(&mut bytes(piece), kind);
                assert!(matches!(found, Err(Fault::Damaged(0))), "{found:?}");
            }
            let mut hole = match kind {
                Frames::Aac => aac_frames(200),
                Frames::Mp3 => mp3_frames(100),
            };
            hole[10_000..30_000].fill(0);
            let found = super::piece(&mut bytes(&hole), kind);
            assert!(matches!(found, Err(Fault::Damaged(_))), "{found:?}");
        }
    }
}
