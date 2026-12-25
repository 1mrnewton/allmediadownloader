//! The pictures of a transport stream, H.264 or HEVC.
//!
//! Cutlass finds where one picture ends and the next starts. Here each gets
//! the form it has in an MP4 ([`super::sets`]), its times and its length.
//!
//! # Times
//!
//! A picture has a time to be decoded at and one to be shown at, in ticks of
//! 90 000 a second, and the track counts in the same. The distance between
//! the two differs from picture to picture when some are shown in another
//! order than they are decoded in. A picture lasts until the next one is
//! decoded; the last of a file is given the length of the one before it,
//! because the next file may have a clock of its own.
//!
//! What comes before the first key picture of the whole stream can't be
//! decoded and is left out. After that nothing is: a later file that does not
//! start with a key picture is copied as it is, and players show what they
//! can make of it, which is mostly all of it.

use cutlass_isobmff::{Packet, Timescale};
use cutlass_mpegts::{
    TIMESCALE,
    es::{Framer, Pes, Unit},
};

use super::{
    Frame, LARGEST,
    sets::{Codec, Description, Place, Refused, Sets},
};

/// The length of a picture when nothing says how long it is: a thirtieth
/// of a second.
const USUAL: i64 = 3000;

/// The longest a picture may last to be the measure for the next, and the
/// longest it may be decoded ahead of being shown: ten seconds.
const LONGEST: i64 = 900_000;

pub(crate) struct Picture {
    framer: Framer,
    sets: Sets,
    /// Room for what the framer gives.
    units: Vec<Unit>,
    /// Whether the first key picture was there.
    started: bool,
    /// The last picture, kept back until the next says how long it lasts.
    last: Option<Frame>,
    /// How long the one before it lasted.
    step: i64,
    /// How long the pictures are shown after they are decoded, while that
    /// is the same for all.
    delay: Option<i64>,
    reordered: bool,
}

impl Picture {
    pub(crate) fn new(codec: Codec, place: Place) -> Self {
        Self {
            framer: Framer::new(codec.kind(), None, LARGEST),
            sets: Sets::new(codec, place),
            units: Vec::new(),
            started: false,
            last: None,
            step: USUAL,
            delay: None,
            reordered: false,
        }
    }

    /// Whether a key picture was there with all a player needs for it.
    pub(crate) fn has_started(&self) -> bool {
        self.started
    }

    pub(crate) fn description(&self) -> Option<Description> {
        self.sets.description()
    }

    /// The bytes that are held.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        let last = self.last.as_ref();
        self.framer.buffered() + last.map_or(0, |frame| frame.packet.payload.len())
    }

    /// Takes the contents of the next PES packet, whose `position` is the
    /// number of its file, and adds the pictures that are complete to `out`.
    pub(crate) fn push(&mut self, pes: Pes, out: &mut Vec<Frame>) -> Result<(), Refused> {
        // A picture that is larger than any is damaged, and is dropped.
        let _ = self.framer.push(pes, &mut self.units);
        self.collect(out)
    }

    /// Something of the stream is missing here: the picture that was being
    /// put together ends, and the next starts anew.
    pub(crate) fn cut(&mut self, out: &mut Vec<Frame>) -> Result<(), Refused> {
        self.framer.flush(&mut self.units);
        self.collect(out)
    }

    /// The track ends, or stays away for a while.
    pub(crate) fn finish(&mut self, out: &mut Vec<Frame>) -> Result<(), Refused> {
        self.cut(out)?;
        out.extend(self.last.take());
        Ok(())
    }

    fn collect(&mut self, out: &mut Vec<Frame>) -> Result<(), Refused> {
        for unit in std::mem::take(&mut self.units) {
            self.take(unit, out)?;
        }
        Ok(())
    }

    fn take(&mut self, unit: Unit, out: &mut Vec<Frame>) -> Result<(), Refused> {
        let payload = self.sets.convert(&unit.bytes, unit.keyframe)?;
        self.started |= unit.keyframe && self.sets.is_complete();
        if !self.started || payload.is_empty() {
            return Ok(());
        }
        let file = usize::try_from(unit.position).unwrap_or(usize::MAX);
        let Some((decode, show)) = self.times(&unit)? else {
            return Ok(());
        };
        if let Some(mut last) = self.last.take() {
            let step = decode.saturating_sub(last.packet.dts);
            if last.file == file && (1..=LONGEST).contains(&step) {
                self.step = step;
            }
            last.packet.duration = u32::try_from(self.step).unwrap_or(1);
            out.push(last);
        }
        self.last = Some(Frame {
            file,
            packet: Packet {
                track_id: 0,
                payload,
                dts: decode,
                pts: show,
                duration: u32::try_from(self.step).unwrap_or(1),
                timescale: Timescale(TIMESCALE),
                keyframe: unit.keyframe,
            },
        });
        Ok(())
    }

    /// When a picture is decoded and shown. `None` when nothing has said yet
    /// what time it is.
    fn times(&mut self, unit: &Unit) -> Result<Option<(i64, i64)>, Refused> {
        if let (Some(decode), Some(show)) = (unit.dts, unit.pts) {
            // So far apart they are not both right.
            let delay = show.saturating_sub(decode);
            let delay = if delay.abs() > LONGEST { 0 } else { delay };
            self.reordered |= *self.delay.get_or_insert(delay) != delay;
            return Ok(Some((decode, decode.saturating_add(delay))));
        }
        // It follows the one before. When it is shown can only be told
        // when all are shown in the order they are decoded in.
        let Some(last) = &self.last else {
            return Ok(None);
        };
        if self.reordered {
            return Err(Refused::Because(
                "it does not say for every picture when it is shown, and they are not stored in the order they are shown in"
                    .into(),
            ));
        }
        let decode = last.packet.dts.saturating_add(self.step);
        let delay = self.delay.unwrap_or(0);
        Ok(Some((decode, decode.saturating_add(delay))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Units of an H.264 stream from the `avcC` of a fixture: SPS and PPS.
    fn sets() -> [Vec<u8>; 2] {
        let file = include_bytes!("../../tests/fixtures/ts/plain.mp4");
        let at = file.windows(4).position(|name| name == b"avcC");
        let record = &file[at.expect("avcC") + 4 + 6..];
        let len = usize::from(u16::from_be_bytes([record[0], record[1]]));
        let (sps, rest) = record[2..].split_at(len);
        let len = usize::from(u16::from_be_bytes([rest[1], rest[2]]));
        [sps.to_vec(), rest[3..3 + len].to_vec()]
    }

    /// A picture as a PES packet brings it.
    fn picture(key: bool, times: Option<(i64, i64)>) -> Pes {
        let [sps, pps] = sets();
        let mut units: Vec<&[u8]> = vec![&[9, 0xF0]];
        if key {
            units.extend([&sps[..], &pps[..]]);
        }
        // The first bit of a slice says that it starts a picture.
        units.push(if key {
            &[0x65, 0x88, 0x80]
        } else {
            &[0x41, 0x9A, 0x80]
        });
        Pes {
            payload: units
                .iter()
                .flat_map(|unit| [&[0, 0, 0, 1], *unit].concat())
                .collect(),
            pts: times.map(|(show, _)| show),
            dts: times.map(|(_, decode)| decode),
            position: 0,
        }
    }

    /// The decode time, show time and length of every picture that comes out.
    fn read(pictures: Vec<Pes>) -> Result<Vec<(i64, i64, u32)>, Refused> {
        let mut out = Vec::new();
        let mut track = Picture::new(Codec::H264, Place::Description);
        for picture in pictures {
            track.push(picture, &mut out)?;
        }
        track.finish(&mut out)?;
        let packets = out.iter().map(|frame| &frame.packet);
        Ok(packets.map(|p| (p.dts, p.pts, p.duration)).collect())
    }

    #[test]
    fn a_picture_lasts_until_the_next_is_decoded() {
        let got = read(vec![
            picture(true, Some((7200, 0))),
            picture(false, Some((14400, 3600))),
            picture(false, Some((10800, 9000))),
        ]);
        let want = [(0, 7200, 3600), (3600, 14400, 5400), (9000, 10800, 5400)];
        assert_eq!(got.expect("read"), want);
    }

    #[test]
    fn a_picture_without_a_time_follows_the_one_before() {
        let got = read(vec![
            picture(true, Some((0, 0))),
            picture(false, Some((3600, 3600))),
            picture(false, None),
            picture(false, None),
        ]);
        let want = [0, 3600, 7200, 10800].map(|at| (at, at, 3600));
        assert_eq!(got.expect("read"), want);

        // When it is shown can't be told when others are shown out of order.
        let got = read(vec![
            picture(true, Some((7200, 0))),
            picture(false, Some((14400, 3600))),
            picture(false, None),
        ]);
        assert!(
            matches!(got, Err(Refused::Because(reason)) if reason.contains("when it is shown"))
        );
    }

    #[test]
    fn a_picture_is_not_shown_long_after_it_is_decoded() {
        let got = read(vec![picture(true, Some((5_000_000, 3600)))]);
        assert_eq!(got.expect("read"), [(3600, 3600, 3000)]);
    }

    #[test]
    fn nothing_comes_out_before_the_first_key_picture() {
        let got = read(vec![
            picture(false, Some((0, 0))),
            picture(true, Some((3600, 3600))),
            picture(false, Some((7200, 7200))),
        ]);
        let want = [(3600, 3600, 3600), (7200, 7200, 3600)];
        assert_eq!(got.expect("read"), want);
        assert_eq!(read(vec![picture(false, Some((0, 0)))]), Ok(vec![]));
    }
}
