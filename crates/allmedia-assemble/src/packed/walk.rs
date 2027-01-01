//! Following the frames of sound without a container while it goes by.
//!
//! Only the headers are read, which say how long a frame is and how long it
//! plays. What is kept in memory is a stretch of the sound a little longer than
//! a frame, and a table that has the same size for an hour as for a minute.

use allmedia_stream::{Container as Found, PackedFrame};

use crate::SoundChange as Change;

/// So much is taken in at a time. No frame is longer.
const BLOCK: usize = 8 * 1024;

/// The most places of frames that are kept.
const MOST_PLACES: usize = 4096;

/// How far the sound was followed.
#[derive(Debug)]
pub(crate) struct Walk {
    kind: Found,
    /// The sound from `at` on, as far as it has not been walked.
    window: Vec<u8>,
    at: u64,
    /// The last frame ended where the next one has to begin.
    in_step: bool,
    first: Option<(PackedFrame, [u8; 4])>,
    frames: u64,
    samples: u64,
    change: Option<Change>,
    /// All frames so far have the bitrate of the first.
    is_constant: bool,
    /// Where every `stride`th frame is, the first included.
    places: Vec<u64>,
    stride: u64,
}

impl Walk {
    pub(crate) fn new(kind: Found) -> Self {
        Self {
            kind,
            window: Vec::new(),
            at: 0,
            in_step: false,
            first: None,
            frames: 0,
            samples: 0,
            change: None,
            is_constant: true,
            places: Vec::new(),
            stride: 1,
        }
    }

    /// The sound goes on with `more`.
    pub(crate) fn push(&mut self, more: &[u8]) {
        for some in more.chunks(BLOCK) {
            self.window.extend_from_slice(some);
            self.walk(false);
        }
    }

    /// Nothing follows. What is left of a frame that was cut is not counted.
    pub(crate) fn end(&mut self) {
        self.walk(true);
    }

    fn walk(&mut self, is_end: bool) {
        let mut here = 0;
        while self.window.len() > here && (is_end || self.can_tell(here)) {
            let Some(frame) = self.frame(here) else {
                self.in_step = false;
                here += 1;
                continue;
            };
            self.take(frame, here);
            here += frame.len;
        }
        self.window.drain(..here);
        self.at += here as u64;
    }

    /// Whether enough of the sound is there to say if a frame is at this place
    /// in the window.
    fn can_tell(&self, here: usize) -> bool {
        let rest = &self.window[here..];
        let needed = match PackedFrame::read(rest, self.kind) {
            Some(frame) if self.in_step => frame.len,
            Some(frame) => frame.len + PackedFrame::HEADER,
            None => PackedFrame::HEADER,
        };
        rest.len() >= needed
    }

    /// The frame at this place in the window. Where the one before it did not
    /// end, a few bytes can look like the start of one, and another has to
    /// follow.
    fn frame(&self, here: usize) -> Option<PackedFrame> {
        let rest = &self.window[here..];
        let frame = PackedFrame::read(rest, self.kind)?;
        let behind = rest.get(frame.len..)?;
        let is_proven = self.in_step
            || behind.is_empty()
            || PackedFrame::read(behind, self.kind).is_some_and(|next| next.rate == frame.rate);
        is_proven.then_some(frame)
    }

    fn take(&mut self, frame: PackedFrame, here: usize) {
        let mut head = [0; 4];
        head.copy_from_slice(&self.window[here..here + 4]);
        let (first, first_head) = *self.first.get_or_insert((frame, head));
        // The four bits that stand for it.
        self.is_constant &= head[2] >> 4 == first_head[2] >> 4;
        if self.change.is_none() {
            self.change = if frame.rate != first.rate {
                Some(Change::Rate {
                    from: first.rate,
                    to: frame.rate,
                })
            } else {
                let layouts = first.is_mono.zip(frame.is_mono);
                let changed = layouts.filter(|(before, now)| before != now);
                changed.map(|(_, to_mono)| Change::Layout { to_mono })
            };
        }
        if self.frames.is_multiple_of(self.stride) {
            if self.places.len() == MOST_PLACES {
                let mut is_odd = true;
                self.places.retain(|_| {
                    is_odd = !is_odd;
                    !is_odd
                });
                self.stride *= 2;
            }
            self.places.push(self.at + here as u64);
        }
        self.in_step = true;
        self.frames += 1;
        self.samples += u64::from(frame.samples);
    }

    pub(crate) fn frames(&self) -> u64 {
        self.frames
    }

    /// The header of the first frame, and what it says.
    pub(crate) fn first(&self) -> Option<(PackedFrame, [u8; 4])> {
        self.first
    }

    pub(crate) fn change(&self) -> Option<Change> {
        self.change
    }

    pub(crate) fn is_constant(&self) -> bool {
        self.is_constant
    }

    /// For how long the frames so far play, in ticks of 90 000 a second.
    pub(crate) fn ticks(&self) -> i64 {
        let Some((first, _)) = self.first else {
            return 0;
        };
        let ticks = u128::from(self.samples) * 90_000 / u128::from(first.rate);
        i64::try_from(ticks).unwrap_or(i64::MAX)
    }

    /// How many bytes went by.
    pub(crate) fn len(&self) -> u64 {
        self.at + self.window.len() as u64
    }

    /// Where a frame is, or one not long before it.
    pub(crate) fn place(&self, frame: u64) -> Option<u64> {
        let index = usize::try_from(frame / self.stride).ok()?;
        self.places.get(index).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame of MP3 at 44.1 kHz, or 48 kHz, with this bitrate by its number.
    fn mp3(bitrate: u8, is_48: bool, is_mono: bool) -> Vec<u8> {
        let head = [
            0xFF,
            0xFB,
            bitrate << 4 | u8::from(is_48) << 2,
            u8::from(is_mono) * 0xC0,
        ];
        let len = PackedFrame::read(&head, Found::Mp3).expect("a frame").len;
        [&head[..], &vec![0x55; len - 4]].concat()
    }

    fn walked(sound: &[u8], step: usize) -> Walk {
        let mut walk = Walk::new(Found::Mp3);
        sound.chunks(step).for_each(|some| walk.push(some));
        walk.end();
        walk
    }

    #[test]
    fn frames_are_counted_however_they_come() {
        let (low, high) = (mp3(1, false, false), mp3(14, false, false));
        let sound = [low.repeat(20), high.repeat(30)].concat();
        for step in [1, 7, 4096, sound.len()] {
            let walk = walked(&sound, step);
            assert_eq!(walk.frames(), 50);
            assert_eq!(walk.ticks(), 50 * 1152 * 90_000 / 44_100);
            assert_eq!(walk.place(20), Some((20 * low.len()) as u64));
            assert!(!walk.is_constant());
            assert_eq!(walk.change(), None);
        }
        assert!(walked(&low.repeat(9), 100).is_constant());
    }

    #[test]
    fn what_was_cut_is_passed_over() {
        let frame = mp3(9, false, false);
        let all = frame.repeat(10);
        // The rest of a frame in front, a hole, and the start of one at the end.
        let sound = [
            &all[100..],
            b"some other bytes",
            &all[..frame.len() * 3 + 50],
        ]
        .concat();
        let walk = walked(&sound, 1000);
        assert_eq!(walk.frames(), 12);
        assert_eq!(walk.place(0), Some(frame.len() as u64 - 100));
        for none in [&b""[..], &[0xFF; 20_000], &[0; 20_000], &frame[..200]] {
            let walk = walked(none, 999);
            assert_eq!((walk.frames(), walk.ticks()), (0, 0));
            assert_eq!(walk.place(0), None);
        }
    }

    #[test]
    fn a_change_is_noticed() {
        let stereo = mp3(9, false, false).repeat(5);
        for (then, change) in [
            (mp3(9, false, true), Some(Change::Layout { to_mono: true })),
            (
                mp3(9, true, false),
                Some(Change::Rate {
                    from: 44_100,
                    to: 48_000,
                }),
            ),
            (mp3(5, false, false), None),
        ] {
            let walk = walked(&[&stereo[..], &then.repeat(5), &stereo].concat(), 500);
            assert_eq!(walk.change(), change);
        }
        let back = [mp3(9, false, true).repeat(5), stereo].concat();
        let change = walked(&back, 500).change();
        assert_eq!(change, Some(Change::Layout { to_mono: false }));
    }

    #[test]
    fn the_table_of_places_does_not_grow_with_the_sound() {
        let frame = mp3(1, false, false);
        let count = MOST_PLACES * 5 + 3;
        let walk = walked(&frame.repeat(count), 64 * 1024);
        assert_eq!(walk.frames(), count as u64);
        assert!(walk.places.len() <= MOST_PLACES);
        for wanted in [0, 1, 7, 8, 5000, count as u64 - 1] {
            let place = walk.place(wanted).expect("a place");
            let found = place / frame.len() as u64;
            assert_eq!(place % frame.len() as u64, 0);
            assert!(found <= wanted && wanted - found < walk.stride);
        }
    }
}
