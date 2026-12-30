//! One stream of the program that is copied, from its packets to the frames
//! that go into the output.

use std::collections::VecDeque;

use cutlass_mpegts::{
    TS_PACKET_BYTES,
    es::Pes,
    packet::Parsed,
    pes::{Assembler, RawPes, pes_times},
    psi::Kind,
};

use super::{
    Frame, LARGEST,
    picture::Picture,
    sets::Refused,
    sound::Sound,
    tables,
    times::{Line, Part, Times, USUAL, Which, is_moving},
};

/// So many scrambled packets are protection and no damage.
const SCRAMBLED: u32 = 4;

/// So many clear packets weigh as much as a scrambled one. Protection may
/// leave most packets clear; damage that hits the two bits is far more rare.
const CLEAR: u32 = 64;

/// What the protection of packets is known by.
const SCRAMBLING: &str = "scrambled";

/// What is made of the stream.
pub(crate) enum Media {
    Picture(Box<Picture>),
    Sound(Sound),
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
    /// What the packets say that were the first of their streams in this file.
    here: Firsts,
}

/// The first packets of the streams and tables in one file, so far.
#[derive(Default)]
struct Firsts {
    /// Whether one of a table does not follow on from the last.
    table_broke: bool,
    /// Whether one has another count than zero.
    counted: bool,
}

impl Counting {
    /// The number of streams or files that have to agree. That one follows
    /// on by chance is not rare: the counts go to 16.
    const PROOF: u32 = 2;

    /// Takes the count of the first packet that one of the streams has in a
    /// file, and that of its last before.
    pub(crate) fn joins(&mut self, last: u8, count: u8) {
        let follows = follows(last, count);
        self.on += u32::from(follows);
        self.broke |= !follows;
        self.here.counted |= count != 0;
    }

    /// The same for the packets of a table.
    pub(crate) fn table_joins(&mut self, last: u8, count: u8) {
        self.joins(last, count);
        self.here.table_broke |= !follows(last, count);
    }

    /// The file ends here. Returns whether it had a count of its own.
    fn next_file(&mut self) -> bool {
        let broke = std::mem::take(&mut self.broke);
        if broke {
            self.on = 0;
        }
        self.known = self.on >= Self::PROOF;
        self.here = Firsts::default();
        broke
    }

    /// Whether a new clip starts with this file, which has a count of its own.
    /// `count` is that of the first packet of a stream that does not follow
    /// on, and `is_elsewhere` that its clock is at another place.
    ///
    /// The end of the last file may be missing with a table in it, and then
    /// neither count goes on. Nor does it say anything that one goes on, which
    /// it may do by chance. So it takes two signs of three.
    fn starts_anew(&self, count: u8, is_elsewhere: bool) -> bool {
        let is_zero = count == 0 && !self.here.counted;
        let signs = [self.here.table_broke, is_zero, is_elsewhere];
        signs.iter().filter(|sign| **sign).count() >= 2
    }

    /// Whether a packet that does not follow on at the start of this file
    /// has others missing before it.
    fn goes_on(&self) -> bool {
        self.known || (self.on >= Self::PROOF && !self.broke)
    }
}

/// Whether a packet with this count comes next after one with that.
fn follows(last: u8, count: u8) -> bool {
    (last + 1) & 0x0F == count
}

/// Whether the files of a clip end with a picture and no sound after it. A
/// clip is what is counted on.
#[derive(Default)]
struct Ends {
    /// The last file that has a picture.
    last: Option<bool>,
    /// Any before that.
    before: Option<bool>,
}

impl Ends {
    fn add(&mut self, with_picture: bool) {
        if let Some(last) = self.last.replace(with_picture) {
            self.before = Some(last || self.before == Some(true));
        }
    }
}

/// How far the sound that was written reached beyond each picture of a clip when
/// that started. A writer keeps to its way through a clip, so the least of that
/// hardly changes, until there is no sound left to write.
#[derive(Default)]
struct Leads {
    /// The file the clip starts in.
    from: usize,
    /// That of the last picture, as far as it is known.
    last: Option<i64>,
    /// The least of all before the last, and how many those are.
    least: Option<i64>,
    count: u32,
}

impl Leads {
    /// The number of pictures that show what the least is. It depends on where
    /// the PES packets of sound end, and those may have a third of a second.
    const ENOUGH: u32 = 32;

    /// A clip starts in this file. Those before it say nothing of it.
    fn start(&mut self, file: usize) {
        if self.from != file {
            *self = Self {
                from: file,
                ..Self::default()
            };
        }
    }

    fn add(&mut self, lead: Option<i64>) {
        if let Some(last) = std::mem::replace(&mut self.last, lead) {
            self.least = Some(self.least.map_or(last, |least| least.min(last)));
            self.count = self.count.saturating_add(1);
        }
    }

    /// Whether the last is less than any before by a good part of a picture,
    /// which lasts so long: the sound was over by then.
    fn is_running_out(&self, lasts: i64) -> bool {
        let both = self.last.zip(self.least);
        self.count >= Self::ENOUGH && both.is_some_and(|(last, least)| last < least - lasts / 2)
    }
}

/// What the streams of a program share.
#[derive(Default)]
pub(crate) struct Common {
    pub(crate) line: Line,
    /// The file each stream had its last packet in, and whether one of the
    /// other came after that in the same file.
    ended: [Option<(usize, bool)>; 2],
    pub(crate) counting: Counting,
    ends: Ends,
    leads: Leads,
    /// The number of the file that has what is being taken in, which may have
    /// waited until a later one was read. It stays when that is refused.
    pub(crate) taking: Option<usize>,
}

impl Common {
    /// Takes note of a packet of one of the streams.
    fn hears(&mut self, which: Which, file: usize) {
        for (number, ended) in self.ended.iter_mut().enumerate() {
            match ended {
                _ if number == which as usize => *ended = Some((file, false)),
                Some((last, is_followed)) => *is_followed |= *last == file,
                None => {}
            }
        }
    }

    /// The file with this number ends here.
    pub(crate) fn next_file(&mut self, file: usize) {
        if self.counting.next_file() {
            self.ends = Ends::default();
            self.leads.start(file);
        }
        if let Some((last, is_followed)) = self.ended[Which::Picture as usize]
            && last == file
        {
            self.ends.add(!is_followed);
        }
    }

    /// Takes note of a picture with this time, which starts here.
    fn starts_picture(&mut self, time: u64, file: usize) {
        // In front of a clip with a count of its own is the sound of another.
        let is_new = self.counting.broke;
        if is_new {
            self.leads.start(file);
        }
        let here = is_new.then_some(file as u64);
        self.leads.add(self.line.lead(time, here));
    }

    /// Whether the picture that a file ended with is whole, as far as that
    /// shows in the sound of the file. It is when some of that comes after it.
    ///
    /// Otherwise the sound has to be over with the picture. That it ends beside
    /// one that moves may be chance, so something has to show that it ran out:
    /// it is less ahead than it ever was, or its last PES packet is a short one.
    /// Many writers put such a rest at the end of every file, though. Where all
    /// files before this one end with sound, the picture is cut. And no picture
    /// may be missing that is shown before it.
    fn is_last_picture_whole(&self, lasts: Option<i64>) -> bool {
        let Some((file, is_followed)) = self.ended[Which::Picture as usize] else {
            return true;
        };
        let file = file as u64;
        let stands = lasts.unwrap_or(USUAL);
        let may_end_so = self.ends.before != Some(false);
        let line = &self.line;
        let is_over = || match is_moving(stands) {
            true => {
                line.end_together(file, stands)
                    && (self.leads.is_running_out(stands)
                        || may_end_so && line.ends_with_a_rest(file))
            }
            false => may_end_so && line.may_end_with_a_slide(file, stands),
        };
        is_followed || is_over() && !line.ends_early(file, lasts)
    }
}

pub(crate) struct Lane {
    pub(crate) media: Media,
    pub(crate) kind: Kind,
    /// The number its packets have at present, if the program has it now.
    pub(crate) pid: Option<u16>,
    assembler: Assembler,
    times: Times,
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
    pub(crate) fn new(media: Media, kind: Kind, pid: Option<u16>) -> Self {
        Self {
            kind,
            pid,
            assembler: Assembler::default(),
            times: Times::new(which(&media)),
            media,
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

    fn which(&self) -> Which {
        which(&self.media)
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

    /// The protection for which there is nothing of it, if there is any.
    pub(crate) fn protection(&self) -> Option<&'static str> {
        (self.scrambled > 0).then_some(SCRAMBLING)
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
        self.ready_bytes + self.assembler.buffered() + self.times.waiting() + media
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
                return Err(Refused::Protected(SCRAMBLING));
            }
            // It is missing, which the next one's number tells.
            return Ok(());
        }
        self.scrambled = self.scrambled.saturating_sub(1);

        let payload = bytes.get(parsed.payload_at..).unwrap_or_default();
        // The time that a PES packet which starts here has, and when that is
        // shown.
        let started = header.start.then(|| pes_times(payload));
        let started = started.and_then(|(shown, decoded)| Some((decoded.or(shown)?, shown)));
        let which = self.which();
        let first_in_file = !std::mem::replace(&mut self.in_file, true);
        if let Some((number, last)) = &self.last {
            // A packet may be sent twice.
            if !first_in_file && *number == header.continuity && last == bytes {
                return Ok(());
            }
            let follows = follows(*number, header.continuity);
            // Many writers count from zero in every file, or start a new
            // count on purpose. Then this has to be a new PES packet.
            let is_new_clip = || {
                let is_elsewhere =
                    started.is_some_and(|(time, _)| common.line.is_elsewhere(which, time));
                common.counting.starts_anew(header.continuity, is_elsewhere)
                    && (which == Which::Sound || common.is_last_picture_whole(self.times.apart()))
            };
            let may_break = first_in_file && (!common.counting.goes_on() || is_new_clip());
            let anew = header.start && (may_break || parsed.adaptation.discontinuity);
            if first_in_file {
                common.counting.joins(*number, header.continuity);
            }
            // What was over at the end of the last file does not go on, even
            // if the number happens to be the next.
            let is_over = first_in_file && self.filled && !header.start;
            if (!follows && !anew) || is_over {
                self.lose(common)?;
            }
        }
        common.hears(which, file);
        self.last = Some((header.continuity, *bytes));
        self.filled = is_filled(bytes);
        self.quiet = false;

        if let Some((time, shown)) = started {
            if which == Which::Picture {
                common.starts_picture(time, file);
            }
            self.times
                .starts(time, shown, file as u64, &mut common.line);
        }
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
        let short = pes.short;
        self.part(Part::Pes { pes, short }, common)
    }

    /// Takes the next part of the stream. It goes on from here when its time
    /// is known for certain.
    fn part(&mut self, part: Part<RawPes>, common: &mut Common) -> Result<(), Refused> {
        let lasts = match (&self.media, &part) {
            (Media::Sound(sound), Part::Pes { pes, .. }) => sound.lasts(&pes.payload),
            _ => None,
        };
        let mut timed = Vec::new();
        let done = self.times.take(part, lasts, &mut common.line, &mut timed);
        self.timed(timed, common)?;
        done.map_err(Refused::Because)
    }

    fn timed(&mut self, parts: Vec<Part<Pes>>, common: &mut Common) -> Result<(), Refused> {
        let out = &mut self.out;
        let done = parts.into_iter().try_for_each(|part| {
            if let Part::Pes { pes, .. } = &part {
                common.taking = usize::try_from(pes.position).ok();
            }
            match (&mut self.media, part) {
                (Media::Picture(picture), Part::Pes { pes, short: false }) => {
                    if let Some((file, decode)) = picture.last() {
                        let sound = common.line.ends(Which::Sound, file as u64, decode);
                        picture.sound_ends(sound);
                    }
                    picture.push(pes, out)?;
                }
                (Media::Picture(picture), Part::Pes { pes, .. }) => {
                    picture.break_off(Some(pes), out)?;
                }
                (Media::Picture(picture), Part::Break) => picture.break_off(None, out)?,
                (Media::Sound(sound), Part::Pes { pes, short }) => {
                    sound.push(pes, out).map_err(Refused::Because)?;
                    if short {
                        sound.cut();
                    }
                }
                (Media::Sound(sound), Part::Break) => sound.cut(),
            }
            Ok(())
        });
        self.keep();
        if done.is_ok() {
            common.taking = None;
        }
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
    pub(crate) fn lose(&mut self, common: &mut Common) -> Result<(), Refused> {
        if self.filled {
            // The PES packet was over, and what is missing came after it.
            self.flush(common)?;
        }
        let mut part = None;
        self.assembler.flush(&mut |pes| part = pes.ok());
        match part {
            Some(pes) => self.contents(RawPes { short: true, ..pes }, common),
            None => self.part(Part::Break, common),
        }
    }

    /// The PES packet that is on its way is over.
    pub(crate) fn flush(&mut self, common: &mut Common) -> Result<(), Refused> {
        let mut whole = Vec::new();
        self.assembler.flush(&mut |pes| whole.extend(pes));
        whole
            .into_iter()
            .try_for_each(|pes| self.contents(pes, common))
    }

    /// The stream ends here, or stays away for a while: everything that is
    /// on its way becomes ready.
    pub(crate) fn finish(&mut self, over: bool, common: &mut Common) -> Result<(), Refused> {
        self.flush(common)?;
        let mut timed = Vec::new();
        let done = self.times.settle(None, &mut common.line, &mut timed);
        self.timed(timed, common)?;
        done.map_err(Refused::Because)?;
        match &mut self.media {
            Media::Picture(picture) => {
                let end = over.then(|| common.line.reached(Which::Sound));
                picture.finish(end, &mut self.out)?;
            }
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

fn which(media: &Media) -> Which {
    match media {
        Media::Picture(_) => Which::Picture,
        Media::Sound(_) => Which::Sound,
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

#[cfg(test)]
mod tests {
    use super::*;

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
        counting.joins(3, 4);
        assert!(!counting.goes_on());
        assert!(!counting.next_file());
        counting.joins(15, 0);
        assert!(counting.goes_on());
        counting.next_file();
        // It is known from the files before, and not from this one on.
        counting.joins(3, 5);
        assert!(counting.goes_on());
        assert!(counting.next_file());
        assert!(!counting.goes_on());
        counting.joins(3, 5);
        counting.joins(3, 4);
        counting.joins(3, 4);
        assert!(!counting.goes_on());
    }

    #[test]
    fn sound_runs_out_when_it_is_less_ahead_than_ever() {
        let picture = 3600;
        let leads = |before: u32, last: Option<i64>| {
            let mut leads = Leads::default();
            leads.start(3);
            // Ahead by 0.1 s, and by what is left of a PES packet.
            for number in 0..before {
                leads.add(Some(9000 + i64::from(number * picture as u32 % 6269)));
            }
            leads.add(last);
            leads
        };
        assert!(leads(40, Some(4000)).is_running_out(picture));
        assert!(!leads(40, Some(9000)).is_running_out(picture));
        assert!(!leads(40, Some(8000)).is_running_out(picture));
        assert!(!leads(40, None).is_running_out(picture));
        assert!(!leads(20, Some(4000)).is_running_out(picture));
        // Another clip is written in another way.
        let mut next = leads(40, Some(9000));
        next.start(3);
        next.add(Some(4000));
        assert!(next.is_running_out(picture));
        next.start(4);
        next.add(Some(100));
        assert!(!next.is_running_out(picture));
    }

    #[test]
    fn a_clip_with_a_count_of_its_own_is_told_from_a_loss() {
        // The last and the first count of a table, and of the other stream if
        // that comes first, then the first count of this one.
        let is_new = |table: (u8, u8), other: Option<(u8, u8)>, count, is_elsewhere| {
            let mut counting = Counting::default();
            counting.table_joins(table.0, table.1);
            if let Some((last, count)) = other {
                counting.joins(last, count);
            }
            counting.starts_anew(count, is_elsewhere)
        };
        // Everything counts from zero, or the clock is at another place.
        assert!(is_new((3, 0), None, 0, false));
        assert!(is_new((3, 0), Some((9, 0)), 0, false));
        assert!(is_new((3, 7), Some((9, 4)), 5, true));
        // The end of a file is missing, with a table or without.
        assert!(!is_new((3, 7), Some((9, 4)), 5, false));
        assert!(!is_new((3, 0), Some((9, 4)), 0, false));
        assert!(!is_new((3, 4), None, 5, true));
        // A table or a stream may follow on by chance.
        assert!(!is_new((15, 0), None, 0, false));
        assert!(is_new((15, 0), None, 0, true));
        assert!(is_new((3, 0), Some((15, 0)), 0, false));
        assert!(is_new((3, 7), Some((9, 10)), 5, true));
    }
}
