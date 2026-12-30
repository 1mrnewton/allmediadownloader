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
//! A time to show a picture at that is far from the time it is decoded at is
//! wrong, or the picture before it stands for long. Then one of the next to be
//! decoded is that late too: a picture waits for no more than [`DEPTH`] others
//! to be decoded before it is shown. So the picture is held until one of them
//! says so ([`Held`]).
//!
//! When none can say so any longer, because the stream is over or its clock
//! starts anew, further back or far ahead, the sound does: a picture is shown
//! when it says if the sound went on until then. If the sound was over before,
//! it still is, unless one wrong bit explains that it would wait so long, or it
//! would wait for longer than any does. As with the other times
//! ([`super::times`]), the bit is then put right.
//!
//! What comes before the first key picture of the whole stream can't be
//! decoded and is left out. After that nothing is: a later file that does not
//! start with a key picture is copied as it is, and players show what they
//! can make of it, which is mostly all of it.
//!
//! # Where something is missing
//!
//! A picture may lie in one PES packet or in several, and only the start of
//! the next one says that it is whole. So where the stream breaks off, what
//! the finder of pictures still holds is given up, unless something shows that
//! it is whole: the next picture has started, or no picture of this stream has
//! ever gone on in a second PES packet. Then everything is passed over until a
//! picture starts that has a time.

use std::collections::VecDeque;

use cutlass_isobmff::{Packet, Timescale};
use cutlass_mpegts::{
    TIMESCALE,
    es::{Framer, Pes, Unit, bits::find_start_code},
    time,
};

use super::{
    Frame, LARGEST,
    sets::{Codec, Description, Opening, Place, Refused, Sets},
    times::{AHEAD, SHARE},
};

/// The length of a picture when nothing says how long it is: a thirtieth
/// of a second.
const USUAL: i64 = 3000;

/// The longest a picture may last to be the measure for the next, and the
/// longest it may be decoded ahead of being shown: ten seconds.
const LONGEST: i64 = 900_000;

const SECOND: i64 = 90_000;

/// How long a picture may wait to be shown when it stays open whether the
/// pictures before it stand that long.
const MINUTE: i64 = 60 * SECOND;

/// Times that agree but for their rounding: 50 ms.
const ROUNDING: i64 = 4500;

/// The most pictures that are decoded between one and the moment it is shown,
/// in both codecs.
const DEPTH: u32 = 16;

/// How many bytes of pictures are held to be sure of when one is shown.
const HELD: usize = LARGEST / 2;

pub(crate) struct Picture {
    codec: Codec,
    framer: Framer,
    sets: Sets,
    /// Room for what the framer gives.
    units: Vec<Unit>,
    /// A PES packet with no more than what stands in front of a picture. It
    /// is kept back, because it shows that the picture before is whole.
    lead: Option<Pes>,
    /// Whether nothing is of use until a picture starts.
    adrift: bool,
    /// Whether a picture has gone on in a PES packet after its first.
    spread: bool,
    /// Whether the first key picture was there.
    started: bool,
    /// The last picture, kept back until the next says how long it lasts.
    last: Option<Held>,
    /// Those before it, from the first on that may be shown at a wrong time.
    held: VecDeque<Held>,
    /// How long the one before it lasted.
    step: i64,
    /// How long the pictures are shown after they are decoded, while that
    /// is the same for all.
    delay: Option<i64>,
    reordered: bool,
    /// The latest time that is right and that a picture is shown at, since
    /// the clock last started anew.
    shown: Option<i64>,
    /// When the last key picture is shown, as far as is known by now, since the
    /// clock last started anew.
    opened: Option<i64>,
    /// When the sound ends that goes with the last picture, as far as it is
    /// here.
    sound: Option<i64>,
}

impl Picture {
    pub(crate) fn new(codec: Codec, place: Place) -> Self {
        Self {
            codec,
            framer: Framer::new(codec.kind(), None, LARGEST),
            sets: Sets::new(codec, place),
            units: Vec::new(),
            lead: None,
            adrift: true,
            spread: false,
            started: false,
            last: None,
            held: VecDeque::new(),
            step: USUAL,
            delay: None,
            reordered: false,
            shown: None,
            opened: None,
            sound: None,
        }
    }

    /// The file of the last picture, and when it is decoded.
    pub(crate) fn last(&self) -> Option<(usize, i64)> {
        let last = self.last.as_ref()?;
        Some((last.frame.file, last.frame.packet.dts))
    }

    /// Says when the sound ends that goes with that one.
    pub(crate) fn sound_ends(&mut self, at: Option<i64>) {
        self.sound = at;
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
        let last = self.last.iter().map(Held::len).sum::<usize>();
        let lead = self.lead.as_ref().map_or(0, |pes| pes.payload.len());
        self.framer.buffered() + lead + last + self.held_bytes()
    }

    fn held_bytes(&self) -> usize {
        self.held.iter().map(Held::len).sum()
    }

    /// Takes the contents of the next PES packet, whose `position` is the
    /// number of its file, and adds the pictures that are complete to `out`.
    pub(crate) fn push(&mut self, pes: Pes, out: &mut Vec<Frame>) -> Result<(), Refused> {
        if let Some((pes, start)) = self.fitting(pes) {
            self.adrift = false;
            let lead = match start {
                Some(Start { at: 0, seen: false }) => self.lead.replace(pes),
                _ => {
                    let lead = self.lead.take();
                    self.frame(lead);
                    Some(pes)
                }
            };
            self.frame(lead);
        }
        self.collect(out)
    }

    /// Hands a PES packet to the finder of pictures. A picture that is
    /// larger than any is damaged, and is dropped.
    fn frame(&mut self, pes: Option<Pes>) {
        if let Some(pes) = pes {
            self.adrift |= self.framer.push(pes, &mut self.units).is_err();
        }
    }

    /// The stream breaks off after what came so far, or inside `part`, a PES
    /// packet of which that much is here. Pictures that are not whole are
    /// given up.
    pub(crate) fn break_off(
        &mut self,
        part: Option<Pes>,
        out: &mut Vec<Frame>,
    ) -> Result<(), Refused> {
        let part = part.filter(|pes| !pes.payload.is_empty());
        let part = part.and_then(|pes| self.fitting(pes));
        match part {
            // The next picture has started, with nothing in it yet.
            _ if self.lead.take().is_some() => self.framer.flush(&mut self.units),
            Some((_, Some(Start { at: 0, seen: false }))) => self.framer.flush(&mut self.units),
            Some((pes, _)) => {
                self.frame(Some(pes));
                self.framer.reset();
            }
            None if self.spread => self.framer.reset(),
            None => self.framer.flush(&mut self.units),
        }
        self.adrift = true;
        self.collect(out)
    }

    /// The track stays away for a while, or ends. `end` is for its end, with
    /// the last time the sound had.
    pub(crate) fn finish(
        &mut self,
        end: Option<Option<i64>>,
        out: &mut Vec<Frame>,
    ) -> Result<(), Refused> {
        let lead = self.lead.take();
        self.frame(lead);
        self.framer.flush(&mut self.units);
        self.adrift = true;
        self.collect(out)?;
        self.held.extend(self.last.take());
        self.close(end.flatten());
        out.extend(self.held.drain(..).map(|held| held.frame));
        Ok(())
    }

    /// Decides for all pictures that wait when no other comes that could say
    /// it: the stream is over, or its clock starts anew. `sound` is the last
    /// time the sound had, where that is known.
    fn close(&mut self, sound: Option<i64>) {
        let held = self.held.iter().enumerate();
        let mut waiting: Vec<(i64, usize)> = held
            .filter(|(_, held)| held.passed.is_some())
            .map(|(at, held)| (held.frame.packet.pts, at))
            .collect();
        waiting.sort_unstable();
        // The sound went on until these are shown.
        let is_heard = |show: i64| sound.is_some_and(|sound| show <= sound.saturating_add(SECOND));
        let silent = waiting.iter().filter(|(show, _)| !is_heard(*show)).count();
        for (show, at) in waiting {
            let decode = self.held[at].frame.packet.dts;
            let before = self.shown.map_or(decode, |shown| shown.max(decode));
            // Damage hits one of them. It is no sign of any when the sound had
            // gone on without a picture before, or was over long ago.
            let is_told = |sound: i64| silent > 1 || (sound - before).abs() > SECOND;
            let in_order = show <= before
                || (show - before <= MINUTE && !self.is_in_step() && sound.is_none_or(is_told));
            let is_right = is_heard(show) || in_order || !self.is_flipped(at);
            self.decide(at, is_right);
        }
    }

    /// Whether one wrong bit explains that a picture waits so long to be shown,
    /// or it says that it does so for longer than any may.
    fn is_flipped(&self, at: usize) -> bool {
        let Packet { dts, pts, .. } = self.held[at].frame.packet;
        let wait = pts.saturating_sub(dts);
        let usual = dts.saturating_add(self.delay.unwrap_or(0));
        let is_there = |(worth, show): (i64, i64)| {
            // Others may be shown before it that are decoded later.
            (show - usual).abs() <= ROUNDING.max(worth / SHARE)
        };
        // Those that are decoded after it are shown at about the pace they are
        // decoded at. When none of that takes so long, any place among them
        // will do.
        let decodes = self.held.iter().map(|held| held.frame.packet.dts);
        let steps = decodes.clone().skip(1).zip(decodes.clone());
        let step = steps.map(|(next, decode)| next - decode).max();
        let step = step.unwrap_or(0).max(self.step);
        let end = decodes.max().unwrap_or(dts);
        let end = end.saturating_add(step.saturating_mul(3)).max(usual) + SECOND;
        let is_among = |(_, show)| (dts..=end).contains(&show);
        wait > AHEAD
            || one_bit_off(pts).any(is_there)
            || (wait > MINUTE && pts > end && one_bit_off(pts).any(is_among))
    }

    /// Whether a picture that waits would be shown after this time.
    fn is_waiting_beyond(&self, show: i64) -> bool {
        let mut waiting = self.held.iter().filter(|held| held.passed.is_some());
        waiting.any(|held| held.frame.packet.pts > show)
    }

    /// Whether every picture so far was shown when it was decoded. Then none
    /// waits for others.
    fn is_in_step(&self) -> bool {
        self.delay == Some(0) && !self.reordered
    }

    /// Decides for all pictures that wait, by `is_right`.
    fn release(&mut self, is_right: impl Fn(&Packet) -> bool) {
        for at in 0..self.held.len() {
            let right = is_right(&self.held[at].frame.packet);
            self.decide(at, right);
        }
    }

    /// Says of a picture that waits, by its place among them, whether the time
    /// it is shown at is right.
    fn decide(&mut self, at: usize, is_right: bool) {
        let Some(held) = self.held.get_mut(at) else {
            return;
        };
        if held.passed.take().is_none() {
            return;
        }
        let packet = &held.frame.packet;
        let (decode, show, is_key) = (packet.dts, packet.pts, packet.keyframe);
        let show = if is_right {
            let delay = show.saturating_sub(decode);
            self.reordered |= *self.delay.get_or_insert(delay) != delay;
            self.shown = self.shown.max(Some(show));
            show
        } else {
            self.right_show(decode, show, is_key)
        };
        self.held[at].frame.packet.pts = show;
        if is_key {
            self.opened = Some(show);
        }
    }

    /// When a picture is shown whose time for that is wrong. That is the time
    /// without the one bit that makes it wrong, where there is such a bit.
    /// Otherwise it is as long after it is decoded as the first was, which
    /// holds for all as long as they are stored in the order they are shown in.
    /// It is not before the last key picture, which it needs, unless a bit says
    /// so.
    fn right_show(&self, decode: i64, wrong: i64, is_key: bool) -> i64 {
        let usual = decode.saturating_add(self.delay.unwrap_or(0));
        let after = self.opened.filter(|_| !is_key);
        let usual = usual.max(after.map_or(usual, |opened| opened.saturating_add(USUAL)));
        // Just before it is decoded, that may be the time that is wrong.
        if !self.reordered || (0..=SECOND).contains(&(decode - wrong)) {
            return usual;
        }
        let most = usual.saturating_add(longest_wait(self.delay));
        let right = one_bit_off(wrong).map(|(_, show)| show);
        let right = right.filter(|show| (decode..=most).contains(show));
        // A few that are decoded after a key picture are shown before it, and
        // need the one before that. So it may, when no bit leads elsewhere.
        let is_before = |show: i64| after.is_some_and(|opened| show < opened);
        right
            .min_by_key(|show| (is_before(*show), (show - usual).abs()))
            .unwrap_or(usual)
    }

    /// Has a picture that is decoded at this time, and is in this file, say what
    /// it can of those that wait, and gives out the ones that don't any longer.
    fn pass(&mut self, decode: i64, file: usize, out: &mut Vec<Frame>) {
        let near = self.delay.unwrap_or(0).saturating_add(ROUNDING);
        for at in 0..self.held.len() {
            let held = &mut self.held[at];
            let Some(passed) = held.passed.as_mut() else {
                continue;
            };
            *passed += 1;
            let is_reached = held.frame.packet.pts.saturating_sub(near) <= decode;
            if is_reached || *passed >= DEPTH {
                // In another file the clock may have started anew without a step
                // that shows it. Unless the pictures went on at their pace, and one
                // bit has it shown by now.
                let packet = &held.frame.packet;
                let by_now = packet.dts..=decode.saturating_add(near);
                let is_due = |(_, show)| by_now.contains(&show);
                let may_be_right = held.frame.file != file
                    && (held.is_apart || !one_bit_off(packet.pts).any(is_due))
                    && !self.is_flipped(at);
                self.decide(at, is_reached || may_be_right);
            }
        }
        if self.held_bytes() > HELD {
            self.release(is_short);
        }
        let waits = self.held.iter().position(|held| held.passed.is_some());
        let ready = self.held.drain(..waits.unwrap_or(self.held.len()));
        out.extend(ready.map(|held| held.frame));
    }

    /// What of a PES packet goes on from what the framer has, and where a
    /// picture starts in it.
    fn fitting(&mut self, mut pes: Pes) -> Option<(Pes, Option<Start>)> {
        let mut start = start(self.codec, &pes.payload);
        if self.adrift {
            // The time in it is that of the first picture that starts in it.
            // Without one nothing says how much is missing before it.
            pes.dts?;
            let first = start.as_mut()?;
            pes.payload.drain(..std::mem::take(&mut first.at));
        } else {
            self.spread |= start.is_none_or(|start| start.at > 0);
        }
        Some((pes, start))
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
            let step = decode.saturating_sub(last.frame.packet.dts);
            let is_new = last.frame.file != file;
            let pace = self.step;
            let is_due = (step - pace).abs() <= pace.max(ROUNDING);
            if last.frame.file == file && (1..=LONGEST).contains(&step) {
                self.step = step;
            }
            last.frame.packet.duration = u32::try_from(self.step).unwrap_or(1);
            self.held.push_back(last);
            // A key picture is shown after all that are decoded before it.
            let is_before = unit.keyframe && self.is_waiting_beyond(show.at());
            // The same goes for a clock that jumps far ahead: by its times a
            // picture of the last clip might be shown at any time in between.
            let is_far = step > MINUTE;
            if step < -ROUNDING || (is_new && !is_due && (is_before || is_far)) {
                // The clock starts anew, and this one says nothing of those
                // before it.
                self.close(self.sound);
                self.shown = None;
                self.opened = None;
            }
            if is_new && (step - pace).abs() > ROUNDING {
                self.held.iter_mut().for_each(|held| held.is_apart = true);
            }
            self.pass(decode, file, out);
        }
        let (show, passed) = match show {
            Show::At(show) => {
                self.shown = self.shown.max(Some(show));
                (show, None)
            }
            Show::Perhaps(show) => (show, Some(0)),
        };
        if unit.keyframe {
            self.opened = Some(show);
        }
        let frame = Frame {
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
        };
        self.last = Some(Held {
            frame,
            passed,
            is_apart: false,
        });
        Ok(())
    }

    /// When a picture is decoded and shown. `None` when nothing has said yet
    /// what time it is.
    fn times(&mut self, unit: &Unit) -> Result<Option<(i64, Show)>, Refused> {
        if let (Some(decode), Some(show)) = (unit.dts, unit.pts) {
            let delay = show.saturating_sub(decode);
            // Further apart, the others have to say whether they are right.
            if delay > longest_wait(self.delay) {
                return Ok(Some((decode, Show::Perhaps(show))));
            }
            let delay = if delay >= 0 {
                self.reordered |= *self.delay.get_or_insert(delay) != delay;
                delay
            } else {
                // The wrong way round, they are not both right. Then it is
                // shown as long after it as the first picture was.
                self.right_show(decode, show, unit.keyframe) - decode
            };
            return Ok(Some((decode, Show::At(decode.saturating_add(delay)))));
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
        let decode = last.frame.packet.dts.saturating_add(self.step);
        let delay = self.delay.unwrap_or(0);
        Ok(Some((decode, Show::At(decode.saturating_add(delay)))))
    }
}

/// How long a picture may wait to be shown for its time to need no proof.
fn longest_wait(first: Option<i64>) -> i64 {
    first.map_or(SECOND, |first| {
        let most = first.saturating_mul(4).saturating_add(SECOND);
        most.min(LONGEST.max(first))
    })
}

/// The times that differ from one in a single bit of the 33 that a stream has,
/// each with what the bit is worth.
fn one_bit_off(time: i64) -> impl Iterator<Item = (i64, i64)> {
    // Both are on a line that goes on, where a bit may have led over a turn.
    let turns = [-time::WRAP, 0, time::WRAP];
    let worth = (0..33).map(|bit| 1_i64 << bit);
    worth.flat_map(move |worth| turns.map(|turn| (worth, (time ^ worth).saturating_add(turn))))
}

/// When a picture is shown.
enum Show {
    At(i64),
    /// At this time, or it is wrong.
    Perhaps(i64),
}

impl Show {
    fn at(&self) -> i64 {
        match self {
            Self::At(at) | Self::Perhaps(at) => *at,
        }
    }
}

/// A picture that is complete and waits.
struct Held {
    frame: Frame,
    /// How many pictures were decoded after it, while they have to say
    /// whether the time it is shown at is right.
    passed: Option<u32>,
    /// Whether the next file did not go on at the pace of the pictures.
    is_apart: bool,
}

impl Held {
    fn len(&self) -> usize {
        self.frame.packet.payload.len()
    }
}

/// Whether a picture does not wait very long to be shown.
fn is_short(packet: &Packet) -> bool {
    packet.pts.saturating_sub(packet.dts) <= MINUTE
}

/// Where the first picture that starts in a PES packet does so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Start {
    at: usize,
    /// Whether some of the picture itself is there, and not only what
    /// stands in front of it.
    seen: bool,
}

fn start(codec: Codec, payload: &[u8]) -> Option<Start> {
    // Zeros in front of the mark of a unit belong to it.
    let zeros = |at: usize| {
        let before = payload[..at].iter().rev();
        at - before.take_while(|byte| **byte == 0).count()
    };
    let mut leads = None;
    let mut next = find_start_code(payload, 0);
    while let Some(at) = next {
        let unit = &payload[at + 3..];
        match codec.opening(unit) {
            Opening::Leads => leads = leads.or(Some(at)),
            Opening::Starts => {
                let at = zeros(leads.unwrap_or(at));
                return Some(Start { at, seen: true });
            }
            // What stood in front of it was not in front of a picture.
            Opening::GoesOn => leads = None,
            Opening::Other => {}
        }
        next = find_start_code(payload, at + 3);
    }
    leads.map(|at| Start {
        at: zeros(at),
        seen: false,
    })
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
        track.finish(Some(None), &mut out)?;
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
        let got = read(vec![picture(true, Some((3600 ^ (1 << 23), 3600)))]);
        assert_eq!(got.expect("read"), [(3600, 3600, 3000)]);
        // Unless no single wrong bit explains it.
        let got = read(vec![picture(true, Some((9_000_000, 3600)))]);
        assert_eq!(got.expect("read"), [(3600, 9_000_000, 3000)]);

        // One that differs from all others is wrong, and no sign that the
        // pictures are stored in another order.
        let got = read(vec![
            picture(true, Some((0, 0))),
            picture(false, Some((3600 ^ (1 << 19), 3600))),
            picture(false, Some((3600, 7200))),
            picture(false, None),
        ]);
        let want = [0, 3600, 7200, 10800].map(|at| (at, at, 3600));
        assert_eq!(got.expect("read"), want);
    }

    /// The times pictures come out with, in an order of their own and with
    /// the sound going on until `sound` at the end.
    fn shown(times: &[(i64, i64)], sound: Option<i64>) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        let mut track = Picture::new(Codec::H264, Place::Description);
        for (number, (show, decode)) in times.iter().enumerate() {
            let picture = picture(number == 0, Some((*show, *decode)));
            track.push(picture, &mut out).expect("read");
        }
        track.finish(Some(sound), &mut out).expect("read");
        let packets = out.iter().map(|frame| &frame.packet);
        packets.map(|p| (p.pts, p.dts)).collect()
    }

    #[test]
    fn a_picture_that_waits_for_one_that_stands_long_is_shown_when_it_says() {
        // As an encoder has them that puts two pictures between others. The
        // time to decode is that of the picture shown two before.
        let far = 1_080_000;
        let stands = [
            (7200, 0),
            (18_000, 3600),
            (10_800, 7200),
            (far, 10_800),
            (2 * far, 18_000),
            (2 * far + 3600, far),
            (2 * far + 7200, 2 * far),
        ];
        assert_eq!(shown(&stands, None), stands);
        // Every one of them stands long, the first included.
        let slow = [0, 3, 1, 2, 5, 4].map(|at| (at + 2) * far);
        let slow: Vec<_> = slow.into_iter().zip((0..).map(|at| at * far)).collect();
        assert_eq!(shown(&slow, None), slow);

        // At the end the sound says it.
        let end = &stands[..5];
        assert_eq!(shown(end, Some(2 * far)), end);
        // Without it, or when it is over long before, they are trusted, as
        // more than one of them says the same.
        assert_eq!(shown(end, None), end);
        assert_eq!(shown(end, Some(30_000)), end);
        // One alone is taken for damaged when the sound ends with the
        // pictures before it, and not when it was over earlier or goes on.
        let end = &stands[..4];
        // But only when one bit explains it.
        let mut early = end.to_vec();
        early[3].0 = far ^ (1 << 20);
        assert_eq!(shown(end, Some(30_000)), early);
        let mut unusual = end.to_vec();
        unusual[3].0 = far + 90_000;
        assert_eq!(shown(&unusual, Some(30_000)), unusual);
        for sound in [None, Some(-100_000), Some(200_000), Some(far)] {
            assert_eq!(shown(end, sound), end, "{sound:?}");
        }
    }

    #[test]
    fn pictures_that_wait_are_not_judged_by_a_clock_that_starts_anew() {
        // The last of the first file is shown after one that stands for long.
        let far = 1_080_000;
        let first = [(7200, 0), (18_000, 3600), (10_800, 7200), (far, 10_800)];
        for start in [0, 5000, 100_000] {
            let mut track = Picture::new(Codec::H264, Place::Description);
            let mut out = Vec::new();
            for (number, (show, decode)) in first.into_iter().enumerate() {
                let pes = picture(number == 0, Some((show, decode)));
                track.push(pes, &mut out).expect("read");
            }
            for number in 0..40 {
                let decode = start + number * 3600;
                let pes = picture(number == 0, Some((decode + 7200, decode)));
                let pes = Pes { position: 1, ..pes };
                track.push(pes, &mut out).expect("read");
            }
            track.finish(Some(None), &mut out).expect("read");
            let shown: Vec<i64> = out.iter().map(|frame| frame.packet.pts).collect();
            assert_eq!(shown[..4], [7200, 18_000, 10_800, far], "{start}");
            let later = (0..40).map(|number| start + number * 3600 + 7200);
            assert!(shown[4..].iter().copied().eq(later), "{start}");
        }
    }

    #[test]
    fn a_picture_shown_at_a_wrong_time_among_many_waits_for_few() {
        let right: Vec<(i64, i64)> = (0..40).map(|at| (at * 3600 + 7200, at * 3600)).collect();
        for bit in 20..33 {
            let mut times = right.clone();
            times[5].0 ^= 1 << bit;
            assert_eq!(shown(&times, Some(150_000)), right, "{bit}");
        }
        // However many are wrong, what is held is bounded.
        let mut out = Vec::new();
        let mut track = Picture::new(Codec::H264, Place::Description);
        for at in 0..200 {
            let mut pes = picture(at == 0, Some((at * 3600 + 5_000_000, at * 3600)));
            pes.payload.extend(vec![0x55; LARGEST / 8]);
            track.push(pes, &mut out).expect("read");
            assert!(track.held() < LARGEST);
            out.clear();
        }
    }

    /// The units of a payload, with the mark in front of each.
    fn payload(units: &[&[u8]]) -> Vec<u8> {
        let marked = units.iter().map(|unit| [&[0, 0, 0, 1], *unit].concat());
        marked.collect::<Vec<_>>().concat()
    }

    #[test]
    fn the_start_of_a_picture_is_found() {
        let (mark, first, later): (&[u8], &[u8], &[u8]) =
            (&[9, 0xF0], &[0x41, 0x9A, 0x80], &[0x41, 0x4A, 0x80]);
        let at = |units: &[&[u8]]| start(Codec::H264, &payload(units)).map(|s| (s.at, s.seen));
        assert_eq!(at(&[mark, first, later]), Some((0, true)));
        assert_eq!(at(&[mark, &[7, 1]]), Some((0, false)));
        assert_eq!(at(&[later, later]), None);
        assert_eq!(at(&[later, mark, first]), Some((7, true)));
        // A note between two parts of a picture starts none.
        assert_eq!(at(&[&[6, 1], later, first]), Some((13, true)));
        assert_eq!(start(Codec::H264, &[1, 2, 3, 4]), None);

        let (mark, first, later): (&[u8], &[u8], &[u8]) =
            (&[70, 1, 0x50], &[2, 1, 0xD0], &[2, 1, 0x50]);
        let at = |units: &[&[u8]]| start(Codec::Hevc, &payload(units)).map(|s| (s.at, s.seen));
        assert_eq!(at(&[mark, first, later]), Some((0, true)));
        assert_eq!(at(&[later, mark, first]), Some((7, true)));
        // A picture of another layer belongs to the one before.
        assert_eq!(at(&[&[2, 9, 0xD0]]), None);
    }

    /// Reads pictures up to a break, and one more after it.
    fn broken(before: Vec<Pes>, part: Option<Pes>, after: Vec<Pes>) -> Vec<i64> {
        let mut out = Vec::new();
        let mut track = Picture::new(Codec::H264, Place::Description);
        for pes in before {
            track.push(pes, &mut out).expect("read");
        }
        track.break_off(part, &mut out).expect("read");
        for pes in after {
            track.push(pes, &mut out).expect("read");
        }
        track.finish(Some(None), &mut out).expect("read");
        out.iter().map(|frame| frame.packet.dts).collect()
    }

    #[test]
    fn a_picture_that_is_not_whole_is_given_up_and_the_one_before_is_not() {
        let at = |number: i64| Some((number * 3600, number * 3600));
        let whole = || vec![picture(true, at(0)), picture(false, at(1))];
        let after = || vec![picture(false, at(3))];
        // More of a picture, without a time of its own.
        let more = |units: &[&[u8]]| Pes {
            payload: payload(units),
            ..Pes::default()
        };
        // Inside the next picture, however much of it is there.
        let part = Some(picture(false, at(2)));
        assert_eq!(broken(whole(), part, after()), [0, 3600, 10800]);
        let mut part = more(&[&[9, 0xF0]]);
        assert_eq!(
            broken(whole(), Some(part.clone()), after()),
            [0, 3600, 10800]
        );
        part.payload.clear();
        assert_eq!(broken(whole(), Some(part), after()), [0, 3600, 10800]);
        // Between two, when pictures have one PES packet each.
        assert_eq!(broken(whole(), None, after()), [0, 3600, 10800]);

        // Inside the second PES packet of a picture. The rest of it comes.
        let later: &[u8] = &[0x41, 0x4A, 0x80];
        let rest = || [vec![more(&[later])], after()].concat();
        let part = more(&[later]);
        assert_eq!(broken(whole(), Some(part), rest()), [0, 10800]);
        // After what stands in front of the next one.
        let ahead = Pes {
            payload: payload(&[&[9, 0xF0]]),
            ..picture(false, at(2))
        };
        let led = [whole(), vec![ahead.clone()]].concat();
        for part in [None, Some(more(&[later])), Some(more(&[&[0x41, 0x9A]]))] {
            assert_eq!(broken(led.clone(), part, rest()), [0, 3600, 10800]);
        }
        // Between two of them, when that is how they come.
        let spread = [whole(), vec![more(&[later]), picture(false, at(2))]].concat();
        assert_eq!(broken(spread, None, rest()), [0, 3600, 10800]);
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
