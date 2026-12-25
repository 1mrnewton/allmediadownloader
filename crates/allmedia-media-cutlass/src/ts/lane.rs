//! One stream of the program that is copied, from its packets to the frames
//! that go into the output.

use std::collections::VecDeque;

use cutlass_mpegts::{
    TS_PACKET_BYTES,
    es::Pes,
    packet::Parsed,
    pes::{Assembler, RawPes},
    psi::Kind,
    time,
};

use super::{Frame, LARGEST, picture::Picture, sets::Refused, sound::Sound, tables};

/// So many scrambled packets are protection and no damage.
const SCRAMBLED: u32 = 4;

/// So many clear packets weigh as much as a scrambled one. Protection may
/// leave most packets clear; damage that hits the two bits is far more rare.
const CLEAR: u32 = 64;

const PROTECTED: &str =
    "it is protected (its packets are scrambled), and protected media can't be copied";

/// How far two times that follow each other may be apart to belong
/// together: ten seconds.
const NEAR: i64 = 900_000;

/// What is made of the stream.
pub(crate) enum Media {
    Picture(Box<Picture>),
    Sound(Sound),
}

/// The clock of a transport stream, which has 33 bits and starts again from
/// zero after 26.5 hours. All times are put on one line that goes on.
#[derive(Default)]
pub(crate) struct Line {
    /// Where the stream is on the line.
    at: Option<i64>,
    /// A time far from there. It is where the stream went if the next one
    /// is near it, and damage if not.
    far: Option<i64>,
}

impl Line {
    /// Puts a time on the line, at the place that is nearest to the last.
    fn place(&mut self, raw: u64) -> i64 {
        // The line starts one turn in, so that what comes a little before
        // the first time is not below zero.
        let first = time::WRAP.saturating_add(i64::try_from(raw).unwrap_or(0));
        let from = *self.at.get_or_insert(first);
        let is_near = |a: i64, b: i64| (a - b).abs() <= NEAR;
        if let Some(far) = self.far.take() {
            let at = time::unwrap(raw, far);
            if is_near(at, far) {
                self.at = Some(at);
                return at;
            }
        }
        let at = time::unwrap(raw, from);
        if is_near(at, from) {
            self.at = Some(at);
        } else {
            self.far = Some(at);
        }
        at
    }
}

/// Whether the packets of the stream are counted on from one file to the
/// next. Many writers do that, and then the count shows what is missing where
/// one file ends and the next starts. Others start anew in every file.
#[derive(Default)]
pub(crate) struct Counting {
    /// In how many places it went on, since the last where it did not.
    on: u32,
    /// Whether it did not at the start of this file.
    broke: bool,
    /// Whether it was known before this file.
    known: bool,
}

impl Counting {
    /// The number of streams or files that have to agree. That one follows
    /// on by chance is not rare: the counts go to 16.
    const PROOF: u32 = 2;

    /// Takes the first packet that one of the streams has in a file.
    pub(crate) fn joins(&mut self, follows: bool) {
        self.on += u32::from(follows);
        self.broke |= !follows;
    }

    pub(crate) fn next_file(&mut self) {
        if std::mem::take(&mut self.broke) {
            self.on = 0;
        }
        self.known = self.on >= Self::PROOF;
    }

    /// Whether a packet that does not follow on at the start of this file
    /// has others missing before it.
    fn goes_on(&self) -> bool {
        self.known || (self.on >= Self::PROOF && !self.broke)
    }
}

/// Whether a packet with this count comes next after one with that.
pub(crate) fn follows(last: u8, count: u8) -> bool {
    (last + 1) & 0x0F == count
}

/// What the streams of a program share.
#[derive(Default)]
pub(crate) struct Common {
    line: Line,
    pub(crate) counting: Counting,
}

pub(crate) struct Lane {
    pub(crate) media: Media,
    pub(crate) kind: Kind,
    /// The number its packets have at present, if the program has it now.
    pub(crate) pid: Option<u16>,
    assembler: Assembler,
    /// The last packet and the number in it that counts them.
    last: Option<(u8, [u8; TS_PACKET_BYTES])>,
    /// Whether the last packet had filling in it.
    filled: bool,
    /// Goes up by [`CLEAR`] with every scrambled packet, and down by one with
    /// every clear one.
    scrambled: u32,
    /// Whether the file that is read has had a packet of it.
    pub(crate) in_file: bool,
    /// Whether nothing of it is on the way that is not in `ready`.
    pub(crate) quiet: bool,
    /// Whether it ever had contents.
    pub(crate) heard: bool,
    /// The frames that are complete, and their size.
    ready: VecDeque<Frame>,
    ready_bytes: usize,
    /// Room for what the parts give.
    out: Vec<Frame>,
}

impl Lane {
    pub(crate) fn new(media: Media, kind: Kind, pid: u16) -> Self {
        Self {
            media,
            kind,
            pid: Some(pid),
            assembler: Assembler::default(),
            last: None,
            filled: false,
            scrambled: 0,
            in_file: false,
            quiet: true,
            heard: false,
            ready: VecDeque::new(),
            ready_bytes: 0,
            out: Vec::new(),
        }
    }

    pub(crate) fn front(&self) -> Option<&Frame> {
        self.ready.front()
    }

    pub(crate) fn pop(&mut self) -> Option<Frame> {
        let frame = self.ready.pop_front()?;
        self.ready_bytes -= frame.packet.payload.len();
        Some(frame)
    }

    pub(crate) fn clear(&mut self) {
        self.ready.clear();
        self.ready_bytes = 0;
    }

    /// Why there is nothing of it, if that is for a reason.
    pub(crate) fn why_silent(&self) -> Option<&'static str> {
        (self.scrambled > 0).then_some(PROTECTED)
    }

    /// The bytes of the frames that are complete.
    pub(crate) fn waiting(&self) -> usize {
        self.ready_bytes
    }

    /// All bytes that are held.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        let media = match &self.media {
            Media::Picture(picture) => picture.held(),
            Media::Sound(sound) => sound.held(),
        };
        self.ready_bytes + self.assembler.buffered() + media
    }

    /// Takes a packet of the stream that has contents.
    pub(crate) fn packet(
        &mut self,
        parsed: &Parsed,
        bytes: &[u8; TS_PACKET_BYTES],
        file: usize,
        common: &mut Common,
    ) -> Result<(), Refused> {
        let header = parsed.header;
        if header.scrambling != 0 {
            self.scrambled += CLEAR;
            if self.scrambled > (SCRAMBLED - 1) * CLEAR {
                return Err(Refused::Because(PROTECTED.into()));
            }
            // It is missing, which the next one's number tells.
            return Ok(());
        }
        self.scrambled = self.scrambled.saturating_sub(1);

        let first_in_file = !std::mem::replace(&mut self.in_file, true);
        if let Some((number, last)) = &self.last {
            // A packet may be sent twice.
            if !first_in_file && *number == header.continuity && last == bytes {
                return Ok(());
            }
            let follows = follows(*number, header.continuity);
            // Many writers count from zero in every file, or start a new
            // count on purpose. Then this has to be a new PES packet.
            let may_break = first_in_file && !common.counting.goes_on();
            let anew = header.start && (may_break || parsed.adaptation.discontinuity);
            if first_in_file {
                common.counting.joins(follows);
            }
            if !follows && !anew {
                self.lose(false, common)?;
            }
        }
        self.last = Some((header.continuity, *bytes));
        self.filled = is_filled(bytes);
        self.quiet = false;

        let payload = bytes.get(parsed.payload_at..).unwrap_or_default();
        let mut whole = Vec::new();
        self.assembler
            .push(payload, header.start, file as u64, LARGEST, &mut |pes| {
                // One without its start or its header is no loss that
                // could be mended.
                whole.extend(pes);
            });
        whole
            .into_iter()
            .try_for_each(|pes| self.contents(pes, common))
    }

    fn contents(&mut self, pes: RawPes, common: &mut Common) -> Result<(), Refused> {
        self.heard = true;
        let is_short = pes.short;
        let pes = timed(pes, &mut common.line);
        let done = match &mut self.media {
            Media::Picture(picture) if is_short => picture.break_off(Some(pes), &mut self.out),
            Media::Picture(picture) => picture.push(pes, &mut self.out),
            Media::Sound(sound) => {
                let done = sound.push(pes, &mut self.out);
                if is_short {
                    sound.cut();
                }
                done.map_err(Refused::Because)
            }
        };
        self.keep();
        done
    }

    /// Makes the frames that came out ready.
    fn keep(&mut self) {
        for frame in self.out.drain(..) {
            self.ready_bytes += frame.packet.payload.len();
            self.ready.push_back(frame);
        }
    }

    /// Something of the stream is missing here. A picture that is not whole
    /// is left out. A PES packet of sound has many frames, and those that
    /// came are whole. `damaged` says that the last packet may be so too.
    pub(crate) fn lose(&mut self, damaged: bool, common: &mut Common) -> Result<(), Refused> {
        if self.filled && !damaged {
            // The PES packet was over, and what is missing came after it.
            self.flush(common)?;
        }
        let mut part = None;
        self.assembler.flush(&mut |pes| part = pes.ok());
        if let Some(pes) = &mut part {
            pes.short = true;
        }
        match (part, &mut self.media) {
            (Some(pes), _) => return self.contents(pes, common),
            (None, Media::Picture(picture)) => picture.break_off(None, &mut self.out)?,
            (None, Media::Sound(sound)) => sound.cut(),
        }
        self.keep();
        Ok(())
    }

    /// The PES packet that is on its way is over.
    fn flush(&mut self, common: &mut Common) -> Result<(), Refused> {
        let mut whole = Vec::new();
        self.assembler.flush(&mut |pes| whole.extend(pes));
        whole
            .into_iter()
            .try_for_each(|pes| self.contents(pes, common))
    }

    /// The stream ends here, or stays away for a while: everything that is
    /// on its way becomes ready.
    pub(crate) fn finish(&mut self, common: &mut Common) -> Result<(), Refused> {
        self.flush(common)?;
        match &mut self.media {
            Media::Picture(picture) => picture.finish(&mut self.out)?,
            Media::Sound(sound) => sound.cut(),
        }
        self.keep();
        self.last = None;
        self.quiet = true;
        Ok(())
    }

    /// The stream goes on in packets with another number, or in none.
    pub(crate) fn move_to(&mut self, pid: Option<u16>, common: &mut Common) -> Result<(), Refused> {
        if pid == self.pid {
            return Ok(());
        }
        self.pid = pid;
        self.last = None;
        self.flush(common)
    }

    /// What this kind of stream is called.
    pub(crate) fn what(&self) -> &'static str {
        if tables::is_picture(self.kind) {
            "video"
        } else {
            "audio"
        }
    }
}

/// Whether a packet has filling in it. A packet has to be full, and what
/// comes after a PES packet starts in a new one, so its last has some unless
/// it fits by chance. None of the others needs any.
fn is_filled(packet: &[u8; TS_PACKET_BYTES]) -> bool {
    let [_, _, _, control, length, flags, ..] = *packet;
    if control & 0x20 == 0 {
        return false;
    }
    // The flags, two clocks and a countdown. What else there may be says
    // itself how long it is, and is left alone.
    let has = |bit: u8| usize::from(flags & bit != 0);
    let used = 1 + 6 * has(0x10) + 6 * has(0x08) + has(0x04);
    length == 0 || (flags & 0x03 == 0 && usize::from(length) > used)
}

/// A PES packet with its times on the line.
fn timed(pes: RawPes, line: &mut Line) -> Pes {
    let pts = pes.pts.map(|raw| line.place(raw));
    let dts = pes.dts.map(|raw| line.place(raw)).or(pts);
    Pes {
        payload: pes.payload,
        pts,
        dts,
        position: pes.position,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: i64 = time::WRAP;

    #[test]
    fn filling_is_told_from_the_fields_of_a_packet() {
        let packet = |head: &[u8]| {
            let mut bytes = [0xFF; TS_PACKET_BYTES];
            bytes[..3].copy_from_slice(&[0x47, 0, 0x50]);
            bytes[3..3 + head.len()].copy_from_slice(head);
            is_filled(&bytes)
        };
        // No room for any, a byte, two bytes, and many.
        assert!(!packet(&[0x10]));
        assert!(packet(&[0x30, 0]));
        assert!(packet(&[0x30, 2, 0]));
        assert!(packet(&[0x30, 90, 0x40]));
        // A key picture's mark, and that with a clock, alone and filled up.
        assert!(!packet(&[0x30, 1, 0x40]));
        assert!(!packet(&[0x30, 7, 0x50]));
        assert!(packet(&[0x30, 8, 0x50]));
        // Data of the writer's own.
        assert!(!packet(&[0x30, 20, 0x02]));
    }

    #[test]
    fn counting_on_is_known_when_two_agree_and_none_does_not() {
        let mut counting = Counting::default();
        counting.joins(true);
        assert!(!counting.goes_on());
        counting.next_file();
        counting.joins(true);
        assert!(counting.goes_on());
        counting.next_file();
        // It is known from the files before, and not from this one on.
        counting.joins(false);
        assert!(counting.goes_on());
        counting.next_file();
        assert!(!counting.goes_on());
        counting.joins(false);
        counting.joins(true);
        counting.joins(true);
        assert!(!counting.goes_on());
    }

    #[test]
    fn times_go_on_over_the_turn_of_the_clock() {
        let mut line = Line::default();
        let turn = time::WRAP as u64;
        let placed = [turn - 6000, turn - 3000, 0, 3000].map(|raw| line.place(raw));
        assert_eq!(placed, [-6000, -3000, 0, 3000].map(|at| 2 * START + at));
        // And back, for what is stored a little out of order.
        assert_eq!(line.place(turn - 3000), 2 * START - 3000);
    }

    #[test]
    fn one_wrong_time_does_not_move_those_after_it() {
        let mut line = Line::default();
        line.place(3000);
        // A little less than half a turn ahead.
        line.place(4_200_000_000);
        assert_eq!(line.place(6000), START + 6000);
        assert_eq!(line.place(9000), START + 9000);
    }

    #[test]
    fn a_jump_that_stays_is_followed() {
        let mut line = Line::default();
        line.place(3000);
        for raw in [4_200_000_000, 4_200_003_000, 8_400_000_000, 8_400_003_000] {
            assert_eq!(line.place(raw), START + raw as i64);
        }
        // Further than half a turn from the first time by now, and still on
        // the same line.
        assert_eq!(line.place(8_400_006_000), START + 8_400_006_000);
    }
}
