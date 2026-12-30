//! A transport stream while it is read: its packets go to the streams they
//! belong to, and the frames that come out go on in an order the copy can
//! use.
//!
//! The copy wants to be told when a file starts, with the time each track
//! starts in it, before it gets the first frame of that file, and after the
//! last of the files before. In a transport stream the end of a frame shows
//! only when the next one starts, and picture and sound do not end together:
//! the last picture of a file comes out after the first sound of the next. So
//! the frames of a file wait until each track has a frame in it, or it is
//! clear that it will have none. That is a few pictures' worth of data. When
//! it is more than [`CROWDED`], the wait is over in any case, so what is held
//! does not depend on how long a file or a stream is.
//!
//! A file may have a picture alone, one that stands for long, whose sound was
//! written into the files around it. Then nothing in it says whether the clock
//! went on or jumped, and the sound of a later file does. So such a file waits
//! for that ([`Stream::passes`]).
//!
//! Where bytes are missing from the middle of a packet, it still looks like
//! one: it is filled up with the start of the next, and only that no other
//! starts where it ends says so. So the last packet is kept back until it is
//! known what comes after it, and passed over when it is not whole.

use std::path::Path;

use allmedia_media::{MediaError, StreamKind};
use cutlass_isobmff::Packet;
use cutlass_mpegts::{
    TIMESCALE, TS_PACKET_BYTES,
    packet::{self, Header},
    psi::Elementary,
};

use super::{
    Frame, LARGEST,
    lane::{Common, Lane, Media, follows},
    packets::{Event, Packets},
    sets::Refused,
    tables::{self, Tables},
    times::{JOINED, NEAR, ROUNDING, Which},
};
use crate::{
    files::Pieces,
    heads::Head,
    input::{Samples, Step, Stop},
    job::Control,
};

/// How many bytes of frames may wait for a file to be started: half of the
/// largest picture.
const CROWDED: usize = LARGEST / 2;

/// How long after everything else a picture has to come for the clock to need
/// the word of a later file: somewhat less than the longest hole that it holds
/// without one.
const LATE: i64 = NEAR - 90_000;

pub(crate) struct Stream<'a> {
    pub(crate) pieces: Pieces<'a>,
    packets: Packets,
    tables: Tables,
    /// The number of the program that is copied.
    program: u16,
    pub(crate) lanes: Vec<Lane>,
    common: Common,
    /// The packets of tables: their number, the last count, and whether the
    /// file that is read has had one.
    counts: Vec<(u16, u8, bool)>,
    /// The last packet and the number of its file, until it is known whether
    /// it is whole.
    kept: Option<([u8; TS_PACKET_BYTES], usize)>,
    /// The number of the file that is being worked on.
    file: usize,
    /// The kinds of stream that are wanted and that no table listed yet.
    pub(crate) missing: Vec<StreamKind>,
    /// Those of them that a table lists now, and their packets.
    pub(crate) late: Vec<Elementary>,
    /// Whether one of them has contents.
    appeared: bool,
    /// The file whose frames go to the copy at present.
    entered: Option<usize>,
    /// When the last that went to the copy from that file ends, and the last
    /// sound of all, in ticks of the stream's clock.
    reached: Option<i64>,
    sounded: Option<i64>,
    /// Whether everything has been read.
    over: bool,
}

impl<'a> Stream<'a> {
    pub(crate) fn new(pieces: Pieces<'a>, counted: bool, program: u16, lanes: Vec<Lane>) -> Self {
        Self {
            pieces,
            packets: Packets::new(counted),
            tables: Tables::default(),
            program,
            lanes,
            common: Common::default(),
            counts: Vec::new(),
            kept: None,
            file: 0,
            missing: Vec::new(),
            late: Vec::new(),
            appeared: false,
            entered: None,
            reached: None,
            sounded: None,
            over: false,
        }
    }

    /// Reads one packet and has it do what it does. Returns `false` at the
    /// end of the stream.
    pub(crate) fn read(&mut self, control: &Control) -> Result<bool, Stop> {
        if control.stopped() {
            return Err(MediaError::Cancelled.into());
        }
        let done = match self.packets.next(&mut self.pieces, control)? {
            Some(Event::Packet(bytes)) => {
                let bytes = *bytes;
                let done = self.pass();
                self.kept = Some((bytes, self.packets.file()));
                done
            }
            Some(Event::Lost { damaged }) => {
                if damaged {
                    self.kept = None;
                }
                self.pass().and_then(|()| {
                    let mut lanes = self.lanes.iter_mut();
                    lanes.try_for_each(|lane| lane.lose(&mut self.common))
                })
            }
            Some(Event::Ended(_)) => self.pass().and_then(|()| {
                // A track that was not in the file does not go on in the
                // next as if it had been.
                self.common.counting.next_file();
                for (.., in_file) in &mut self.counts {
                    *in_file = false;
                }
                let mut lanes = self.lanes.iter_mut();
                lanes.try_for_each(|lane| match std::mem::replace(&mut lane.in_file, false) {
                    true => Ok(()),
                    false => lane.finish(false, &mut self.common),
                })
            }),
            None => {
                self.over = true;
                self.finish(|_| true)
            }
        };
        match done {
            Ok(()) if self.appeared => Err(Stop::LateTrack),
            Ok(()) => Ok(!self.over),
            Err(refused) => Err(self.refused(refused)),
        }
    }

    fn finish(&mut self, which: impl Fn(&Lane) -> bool) -> Result<(), Refused> {
        if self.over {
            // How long the last sound lasts says something of the last picture.
            for lane in &mut self.lanes {
                lane.flush(&mut self.common)?;
            }
        }
        let mut lanes = self.lanes.iter_mut().filter(|lane| which(lane));
        lanes.try_for_each(|lane| lane.finish(self.over, &mut self.common))
    }

    fn refused(&self, refused: Refused) -> Stop {
        let last = self.pieces.files().saturating_sub(1);
        let file = self.common.taking.unwrap_or(self.file);
        let path = self.file_path(file.min(last));
        match refused {
            Refused::Change => Stop::SetsChange,
            Refused::Protected(mark) => MediaError::protected(path, mark).into(),
            Refused::Because(reason) => MediaError::unfit(path, reason, Vec::new()).into(),
        }
    }

    fn file_path(&self, file: usize) -> &Path {
        self.pieces.path(file).unwrap_or(Path::new(""))
    }

    /// Has the packet that was kept back do what it does.
    fn pass(&mut self) -> Result<(), Refused> {
        if let Some((bytes, file)) = self.kept.take() {
            self.file = file;
            self.packet(&bytes)?;
        }
        self.file = self.packets.file();
        Ok(())
    }

    fn packet(&mut self, bytes: &[u8; TS_PACKET_BYTES]) -> Result<(), Refused> {
        // A packet that says of itself that it is damaged is missing.
        let Ok(parsed) = packet::parse(bytes) else {
            return Ok(());
        };
        let header = parsed.header;
        if header.error || !header.payload {
            return Ok(());
        }
        if let Some(lane) = self
            .lanes
            .iter_mut()
            .find(|lane| lane.pid == Some(header.pid))
        {
            return lane.packet(&parsed, bytes, self.file, &mut self.common);
        }
        if !self.tables.has(header.pid) {
            // One that is listed and stays empty is left out.
            self.appeared |= header.start && self.late.iter().any(|s| s.pid == header.pid);
            return Ok(());
        }
        self.count(header);
        let payload = bytes.get(parsed.payload_at..).unwrap_or_default();
        if self.tables.take(header.pid, payload, header.start) {
            return self.assign();
        }
        Ok(())
    }

    /// Takes note of the count in a packet of a table. The first of every
    /// file says whether the packets are counted on from the file before.
    fn count(&mut self, header: Header) {
        let known = self.counts.iter_mut().find(|(pid, ..)| *pid == header.pid);
        let Some((_, last, in_file)) = known else {
            self.counts.push((header.pid, header.continuity, true));
            return;
        };
        if !std::mem::replace(in_file, true) {
            let follows = follows(*last, header.continuity);
            self.common.counting.joins(follows);
        }
        *last = header.continuity;
    }

    /// Follows the tables: finds the packets each track is in from here on.
    fn assign(&mut self) -> Result<(), Refused> {
        let Some(table) = self.tables.program(Some(self.program)) else {
            return Ok(());
        };
        self.program = table.program;
        if table.streams.iter().any(tables::is_encrypted) {
            return Err(Refused::Protected(super::ENCRYPTED));
        }
        for lane in &mut self.lanes {
            let mut same = table.streams.iter().filter(|s| s.kind == lane.kind);
            let stays = same.clone().any(|stream| Some(stream.pid) == lane.pid);
            let to = if stays {
                lane.pid
            } else {
                same.next().map(|s| s.pid)
            };
            if to.is_none() {
                let alike = |kind| match lane.media {
                    Media::Picture(_) => tables::is_picture(kind),
                    Media::Sound(_) => tables::is_sound(kind),
                };
                if let Some(other) = table.streams.iter().find(|stream| alike(stream.kind)) {
                    return Err(Refused::Because(format!(
                        "its {} changes part-way from {} to {}, which one MP4 track can't hold",
                        lane.what(),
                        tables::name(lane.kind),
                        tables::name(other.kind)
                    )));
                }
            }
            lane.move_to(to, &mut self.common)?;
        }
        let missing = self.missing.iter();
        self.late = missing
            .filter_map(|kind| tables::first(table, *kind).cloned())
            .collect();
        Ok(())
    }

    /// The next step for the copy out of what is ready. `now` does not wait
    /// for the tracks that have nothing yet.
    fn release(&mut self, now: bool) -> Option<Step> {
        let next = self.lanes.iter().filter_map(Lane::front);
        let next = next.map(|frame| frame.file).min()?;
        let entered = *self.entered.get_or_insert(next);
        if next <= entered {
            let (track, _) = self
                .lanes
                .iter()
                .enumerate()
                .filter_map(|(track, lane)| Some((track, lane.front()?)))
                .filter(|(_, frame)| frame.file <= entered)
                .min_by(|(_, a), (_, b)| {
                    // Which is earlier, in seconds without a division.
                    let at = |time: i64, scale: u32| i128::from(time) * i128::from(scale);
                    let (a, b) = (&a.packet, &b.packet);
                    at(a.dts, b.timescale.get()).cmp(&at(b.dts, a.timescale.get()))
                })?;
            let lane = &mut self.lanes[track];
            let packet = lane.pop()?.packet;
            let end = packet.dts.saturating_add(i64::from(packet.duration));
            let end = Some(on_the_clock(end, &packet));
            self.reached = self.reached.max(end);
            if matches!(lane.media, Media::Sound(_)) {
                self.sounded = end;
            }
            return Some(Step::Sample { track, packet });
        }
        let read = self.packets.file() > next;
        let waits = |lane: &Lane| lane.front().is_none() && !(read && lane.quiet);
        if !now && !self.over && self.lanes.iter().any(waits) {
            return None;
        }
        let passes = self.passes(next);
        if !now && !self.over && passes.is_none() {
            return None;
        }
        self.entered = Some(next);
        self.reached = None;
        let heads = self.lanes.iter().map(|lane| {
            let Some(frame) = lane.front().filter(|frame| frame.file == next) else {
                let is_sound = matches!(lane.media, Media::Sound(_));
                return (is_sound && passes == Some(true)).then_some(Head::Passes);
            };
            Some(Head::Shown {
                decode: frame.packet.dts,
                show: frame.packet.pts,
            })
        });
        Some(Step::File(heads.collect()))
    }

    /// Whether a file that has pictures alone, long after all that was there
    /// before, is one the clock went on over: the sound of a later file goes on
    /// from the last, and the pictures only go forward until then. `None` when
    /// more has to come to tell.
    fn passes(&self, file: usize) -> Option<bool> {
        let [picture, sound] = self.lanes.as_slice() else {
            return Some(false);
        };
        let is_here = |frame: &&Frame| frame.file == file;
        let first = picture.front().filter(is_here);
        let Some((first, reached)) = first.zip(self.reached) else {
            return Some(false);
        };
        let starts = |frame: &Frame| on_the_clock(frame.packet.dts, &frame.packet);
        if sound.front().is_some_and(|frame| is_here(&frame)) || starts(first) - reached <= LATE {
            return Some(false);
        }
        let next = sound.front()?;
        let goes_on = |ended| (-ROUNDING..=JOINED).contains(&(starts(next) - ended));
        if !self.sounded.is_some_and(goes_on) {
            return Some(false);
        }
        let line = &self.common.line;
        let forward = line.goes_forward(Which::Picture, file as u64, next.file as u64);
        // The file of that sound may have no picture.
        forward.or((self.packets.file() > next.file).then_some(true))
    }

    /// All bytes that are held.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.lanes.iter().map(Lane::held).sum()
    }
}

/// A time of a packet, in the ticks of the stream's clock.
fn on_the_clock(time: i64, packet: &Packet) -> i64 {
    let ticks = i128::from(time) * i128::from(TIMESCALE) / i128::from(packet.timescale.get());
    i64::try_from(ticks).unwrap_or(time)
}

impl Samples for Stream<'_> {
    fn next(&mut self, control: &Control) -> Result<Option<Step>, Stop> {
        loop {
            if let Some(step) = self.release(false) {
                return Ok(Some(step));
            }
            if self.over {
                return Ok(None);
            }
            if self.lanes.iter().map(Lane::waiting).sum::<usize>() > CROWDED {
                // What the others still have on the way may belong to the
                // file before, and goes first.
                self.finish(|lane| lane.front().is_none())
                    .map_err(|refused| self.refused(refused))?;
                if let Some(step) = self.release(true) {
                    return Ok(Some(step));
                }
            }
            self.read(control)?;
        }
    }

    fn len(&self) -> u64 {
        self.pieces.len()
    }

    fn path(&self) -> &Path {
        self.file_path(self.entered.unwrap_or(0))
    }

    /// Parameter sets may have been added on the way.
    fn settings(&self) -> Vec<Option<Vec<u8>>> {
        let lanes = self.lanes.iter();
        lanes
            .map(|lane| match &lane.media {
                Media::Picture(picture) => Some(picture.description()?.record),
                Media::Sound(_) => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use cutlass_mpegts::psi::Kind;

    use super::*;
    use crate::{
        files::Watch,
        ts::{
            picture::Picture,
            sets::{Codec, Place},
            sound::Sound,
        },
    };

    /// The pieces of the fixture, `times` over.
    fn pieces(dir: &Path, times: usize) -> Vec<PathBuf> {
        (0..3 * times)
            .map(|number| dir.join(format!("h264-{}.ts", number % 3)))
            .collect()
    }

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ts")
    }

    /// Reads pieces as one stream. Returns the most that was held at a time,
    /// how many files were started and how many samples each track had.
    fn read(paths: &[PathBuf]) -> (usize, usize, [usize; 2]) {
        let control = Control::idle();
        let watch = Watch::new(&control);
        let pieces = Pieces::open(paths, &watch).expect("open");
        let picture = Picture::new(Codec::H264, Place::Description);
        let lanes = vec![
            Lane::new(Media::Picture(Box::new(picture)), Kind::H264, Some(0x100)),
            Lane::new(Media::Sound(Sound::new(None)), Kind::Adts, Some(0x101)),
        ];
        let mut stream = Stream::new(pieces, true, 1, lanes);
        let (mut most, mut files, mut samples) = (0, 0, [0, 0]);
        while let Some(step) = stream.next(&control).expect("read") {
            most = most.max(stream.held());
            match step {
                Step::File(_) => files += 1,
                Step::Sample { track, .. } => samples[track] += 1,
            }
        }
        (most, files, samples)
    }

    #[test]
    fn what_is_held_does_not_grow_with_the_stream() {
        // The first file is not announced.
        let short = read(&pieces(&fixtures(), 1));
        assert_eq!((short.1, short.2), (2, [75, 131]));
        let twice = read(&pieces(&fixtures(), 2));
        let long = read(&pieces(&fixtures(), 100));
        assert_eq!((long.1, long.2), (299, [7500, 13_100]));
        assert_eq!(long.0, twice.0);
        assert!(long.0 < 64 * 1024, "{} bytes", long.0);
    }

    #[test]
    fn a_track_that_stays_away_does_not_hold_up_the_other() {
        // Sound in the first three pieces, and none in those after.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/allmedia-media-cutlass-unit/silent");
        std::fs::create_dir_all(&dir).expect("make the folder");
        for path in pieces(&fixtures(), 1) {
            let bytes = std::fs::read(&path).expect("read");
            let packets = bytes.as_chunks::<188>().0.iter();
            let silent = packets.filter(|p| (p[1] & 0x1F, p[2]) != (1, 1));
            let silent: Vec<u8> = silent.flatten().copied().collect();
            std::fs::write(dir.join(path.file_name().expect("a name")), silent).expect("write");
        }
        let read = |times| {
            let first = pieces(&fixtures(), 1);
            read(&[first, pieces(&dir, times)].concat())
        };
        let (few, many) = (read(1), read(100));
        assert_eq!((many.1, many.2), (302, [101 * 75, 131]));
        assert_eq!(few.0, many.0);
    }
}
