//! The frame at the start of an MP3 that says how long the file is.
//!
//! An MP3 has no other place for that. Without it a player takes the bitrate of
//! the first frame for that of all, and is wrong about the length and about
//! every place it is sent to wherever the bitrate changes. The frame has no sound
//! in it. Behind its side information it has a name, `Xing`, or `Info` where the
//! bitrate does not change, then the number of frames and of bytes, and for each
//! hundredth of the time where in the file that is, as a part of 256.

use allmedia_stream::{Container as Found, PackedFrame, mp3_side};

use super::walk::Walk;

/// That all of the numbers below are there: frames, bytes and the table.
const HAS: u32 = 1 | 2 | 4;

/// How long it is from the name to the end of the table.
const LENGTH: usize = 4 + 4 + 4 + 4 + 100;

/// The frame for the sound that was walked. `None` where it would say
/// something wrong: the sound is none that is known, or a part of it has frames
/// of another length than the first.
pub(crate) fn frame(walk: &Walk) -> Option<Vec<u8>> {
    let (_, head) = walk.first()?;
    if walk.change().is_some() {
        return None;
    }
    let side = mp3_side(&head)?;
    let (head, len) = with_room(head, 4 + side + LENGTH)?;
    let bytes = (len as u64).checked_add(walk.len())?;
    let frames = walk.frames();

    let mut out = vec![0; len];
    out[..4].copy_from_slice(&head);
    let name = if walk.is_constant() { b"Info" } else { b"Xing" };
    let numbers = [HAS, frames.try_into().ok()?, bytes.try_into().ok()?];
    let mut all = name.to_vec();
    numbers
        .iter()
        .for_each(|number| all.extend_from_slice(&number.to_be_bytes()));
    for hundredth in 0..100 {
        let place = walk.place(frames * hundredth / 100)? + len as u64;
        // Less than 256, as every frame is before the end.
        all.push(u8::try_from(place * 256 / bytes).unwrap_or(u8::MAX));
    }
    out[4 + side..][..LENGTH].copy_from_slice(&all);
    Some(out)
}

/// The header of a frame like the one of `head` that is at least `room` bytes
/// long, and how long it is: with the same bitrate if that will do.
fn with_room(head: [u8; 4], room: usize) -> Option<([u8; 4], usize)> {
    let own = head[2] >> 4;
    (own..15).find_map(|bitrate| {
        // Without a checksum, and without the byte that evens out the lengths.
        let head = [
            head[0],
            head[1] | 1,
            bitrate << 4 | head[2] & 0b1100,
            head[3],
        ];
        let len = PackedFrame::read(&with_more(head), Found::Mp3)?.len;
        (len >= room).then_some((head, len))
    })
}

/// Enough bytes for a header of any kind.
fn with_more(head: [u8; 4]) -> [u8; PackedFrame::HEADER] {
    let mut all = [0; PackedFrame::HEADER];
    all[..4].copy_from_slice(&head);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walked(sound: &[u8]) -> Walk {
        let mut walk = Walk::new(Found::Mp3);
        walk.push(sound);
        walk.end();
        walk
    }

    fn mp3(head: [u8; 4]) -> Vec<u8> {
        let len = PackedFrame::read(&head, Found::Mp3).expect("a frame").len;
        [&head[..], &vec![0x55; len - 4]].concat()
    }

    fn number(from: &[u8]) -> usize {
        u32::from_be_bytes(from[..4].try_into().expect("four")) as usize
    }

    #[test]
    fn it_counts_all_frames_and_points_at_them() {
        // Of every version, in stereo and mono. The first ones are too short
        // for the numbers.
        for (version, side) in [(0xFB, [32, 17]), (0xF3, [17, 9]), (0xE3, [17, 9])] {
            for (mode, side) in [0x00, 0xC0].into_iter().zip(side) {
                let low = mp3([0xFF, version, 0x10, mode]);
                let high = mp3([0xFF, version, 0xC0, mode]);
                let sound = [low.repeat(300), high.repeat(100)].concat();
                let frame = frame(&walked(&sound)).expect("a frame");
                let read = PackedFrame::read(&frame, Found::Mp3).expect("a frame");
                assert_eq!(read.len, frame.len());
                assert_eq!(read.is_mono, Some(mode == 0xC0));
                let words = &frame[4 + side..];
                assert_eq!((&words[..4], number(&words[4..])), (&b"Xing"[..], 7));
                assert_eq!(number(&words[8..]), 400);
                let bytes = frame.len() + sound.len();
                assert_eq!(number(&words[12..]), bytes);
                let table = &words[16..116];
                assert!(table.is_sorted());
                for (part, place) in (0..).zip(table) {
                    let at: usize = part * 4;
                    let (lows, highs) = (at.min(300), at.saturating_sub(300));
                    let right = frame.len() + lows * low.len() + highs * high.len();
                    let said = usize::from(*place) * bytes / 256;
                    assert!(said <= right && right - said <= bytes / 256 + 1);
                }
                assert!(frame[4 + side + 116..].iter().all(|byte| *byte == 0));
            }
        }
    }

    #[test]
    fn a_constant_bitrate_has_another_name() {
        // With a checksum and a byte more, which this frame has neither of.
        let sound = mp3([0xFF, 0xFA, 0x92, 0x00]).repeat(40);
        let frame = frame(&walked(&sound)).expect("a frame");
        assert_eq!(&frame[..4], [0xFF, 0xFB, 0x90, 0x00]);
        assert_eq!(&frame[36..40], b"Info");
        assert_eq!(number(&frame[44..]), 40);
    }

    #[test]
    fn there_is_none_for_what_no_single_frame_can_describe() {
        let stereo = mp3([0xFF, 0xFB, 0x90, 0x00]).repeat(9);
        let mono = mp3([0xFF, 0xFB, 0x90, 0xC0]).repeat(9);
        assert_eq!(frame(&walked(&[stereo, mono].concat())), None);
        assert_eq!(frame(&walked(b"")), None);
        assert_eq!(frame(&walked(&[7; 9000])), None);
    }
}
