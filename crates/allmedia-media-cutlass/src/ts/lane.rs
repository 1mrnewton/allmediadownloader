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

pub(crate) struct Lane {
    pub(crate) media: Media,
    pub(crate) kind: Kind,
    /// The number its packets have at present, if the program has it now.
    pub(crate) pid: Option<u16>,
    assembler: Assembler,
    /// The last packet and the number in it that counts them.
    last: Option<(u8, [u8; TS_PACKET_BYTES])>,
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
        line: &mut Line,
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
            let follows = (number + 1) & 0x0F == header.continuity;
            // Many writers count from zero in every file, or start a new
            // count on purpose. Then this has to be a new PES packet.
            let anew = header.start && (first_in_file || parsed.adaptation.discontinuity);
            if !follows && !anew {
                self.lose(line)?;
            }
        }
        self.last = Some((header.continuity, *bytes));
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
            .try_for_each(|pes| self.contents(pes, line))
    }

    fn contents(&mut self, pes: RawPes, line: &mut Line) -> Result<(), Refused> {
        self.heard = true;
        let is_short = pes.short;
        let pes = timed(pes, line);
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
    /// came are whole.
    pub(crate) fn lose(&mut self, line: &mut Line) -> Result<(), Refused> {
        let mut part = None;
        self.assembler.flush(&mut |pes| part = pes.ok());
        if let Some(pes) = &mut part {
            pes.short = true;
        }
        match (part, &mut self.media) {
            (Some(pes), _) => return self.contents(pes, line),
            (None, Media::Picture(picture)) => picture.break_off(None, &mut self.out)?,
            (None, Media::Sound(sound)) => sound.cut(),
        }
        self.keep();
        Ok(())
    }

    /// The PES packet that is on its way is over.
    fn flush(&mut self, line: &mut Line) -> Result<(), Refused> {
        let mut whole = Vec::new();
        self.assembler.flush(&mut |pes| whole.extend(pes));
        whole
            .into_iter()
            .try_for_each(|pes| self.contents(pes, line))
    }

    /// The stream ends here, or stays away for a while: everything that is
    /// on its way becomes ready.
    pub(crate) fn finish(&mut self, line: &mut Line) -> Result<(), Refused> {
        self.flush(line)?;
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
    pub(crate) fn move_to(&mut self, pid: Option<u16>, line: &mut Line) -> Result<(), Refused> {
        if pid == self.pid {
            return Ok(());
        }
        self.pid = pid;
        self.last = None;
        self.flush(line)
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
