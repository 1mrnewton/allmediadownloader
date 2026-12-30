//! Transport streams for the tests: the fixtures, ways to change them packet
//! by packet, and what has to come out of them.
//!
//! The packets are read and written here with a few lines of their own, apart
//! from the crate and from Cutlass. What a stream holds is not read from it at
//! all: each fixture was cut from an MP4 with nothing re-encoded, and that
//! MP4 says it.

use std::{
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

use allmedia_media::{Container, MediaError, MediaOp, MediaOutput, Output, StreamDesc, VideoCodec};

use super::{Movie, ONE_FRAME, Track, aac, fixture, h264, read, run};

pub(crate) const PACKET: usize = 188;

/// The numbers of the fixtures' packets: the list of programs, the table of
/// the one they have, its picture and its sound.
pub(crate) const PAT: u16 = 0;
pub(crate) const PMT: u16 = 0x1000;
pub(crate) const PICTURE: u16 = 0x100;
pub(crate) const SOUND: u16 = 0x101;

/// Ticks of a transport stream's clock in a second, and in all.
pub(crate) const SECOND: i64 = 90_000;
pub(crate) const TURN: i64 = 1 << 33;

/// A stream as pieces, each a row of packets.
#[derive(Clone, PartialEq)]
pub(crate) struct Pieces(pub(crate) Vec<Vec<u8>>);

/// The packets of a piece.
pub(crate) fn packets_of(piece: &[u8]) -> &[[u8; PACKET]] {
    piece.as_chunks().0
}

/// The number of a packet: which stream it is of.
pub(crate) fn pid(packet: &[u8]) -> u16 {
    u16::from_be_bytes([packet[1] & 0x1F, packet[2]])
}

/// Whether a PES packet or a table starts in a packet.
pub(crate) fn starts(packet: &[u8]) -> bool {
    packet[1] & 0x40 != 0
}

/// Where the contents of a packet start.
fn contents(packet: &[u8]) -> usize {
    match packet[3] & 0x30 {
        0x10 => 4,
        0x30 => 5 + usize::from(packet[4]),
        _ => PACKET,
    }
}

fn timestamp(bytes: &[u8]) -> i64 {
    let part = |at: usize| i64::from(bytes[at]);
    ((part(0) >> 1) & 7) << 30 | part(1) << 22 | (part(2) >> 1) << 15 | part(3) << 7 | part(4) >> 1
}

fn set_timestamp(bytes: &mut [u8], time: i64) {
    let time = time.rem_euclid(TURN);
    let low = |shift: u32| u8::try_from((time >> shift) & 0xFF).expect("a byte");
    bytes[0] = (bytes[0] & 0xF1) | ((low(29)) & 0x0E);
    bytes[1] = low(22);
    bytes[2] = (low(14) & 0xFE) | 1;
    bytes[3] = low(7);
    bytes[4] = (low(0) << 1) | 1;
}

impl Pieces {
    /// The fixture of this name.
    pub(crate) fn of(name: &str) -> Self {
        Self(
            (0..3)
                .map(|number| fixture(&format!("ts/{name}-{number}.ts")))
                .map(|path| fs::read(path).expect("read a piece"))
                .collect(),
        )
    }

    /// All packets, one after the other, with the number of their piece.
    pub(crate) fn each(&mut self, mut change: impl FnMut(usize, &mut [u8])) {
        for (number, piece) in self.0.iter_mut().enumerate() {
            for packet in piece.as_chunks_mut::<PACKET>().0 {
                change(number, packet);
            }
        }
    }

    /// Leaves out the packets that `keep` does not want.
    pub(crate) fn keep(&mut self, keep: impl Fn(usize, &[u8]) -> bool) {
        for (number, piece) in self.0.iter_mut().enumerate() {
            let packets = packets_of(piece).iter();
            *piece = packets
                .filter(|p| keep(number, p.as_slice()))
                .flatten()
                .copied()
                .collect();
        }
    }

    /// Changes every time in the stream. `to` is given the number of the
    /// piece and the time.
    pub(crate) fn retime(&mut self, to: impl Fn(usize, i64) -> i64) {
        self.retime_each(|piece, _, _, time| to(piece, time));
    }

    /// Changes one bit of one time: of the PES packet with this number of
    /// this stream, the time it is shown at or the one it is decoded at.
    /// Returns whether it has that time.
    pub(crate) fn damage_time(&mut self, stream: u16, pes: usize, shown: bool, bit: u32) -> bool {
        let mut number = 0;
        let mut done = false;
        self.retime_each(|_, of, is_shown, time| {
            // The time it is shown at comes first.
            number += usize::from(of == stream && is_shown);
            let is_it = of == stream && number == pes + 1 && is_shown == shown;
            done |= is_it;
            if is_it { time ^ (1 << bit) } else { time }
        });
        done
    }

    /// Changes every time in the stream. `to` is given the number of the
    /// piece, the stream, whether it is the time to show and the time.
    fn retime_each(&mut self, mut to: impl FnMut(usize, u16, bool, i64) -> i64) {
        self.each(|number, packet| {
            if !starts(packet) || !matches!(pid(packet), PICTURE | SOUND) {
                return;
            }
            let stream = pid(packet);
            let header = contents(packet);
            let flags = packet[header + 7] >> 6;
            for (bit, at) in [(2, header + 9), (1, header + 14)] {
                if flags & bit != 0 {
                    let time = &mut packet[at..at + 5];
                    let new = to(number, stream, bit == 2, timestamp(time));
                    set_timestamp(time, new);
                }
            }
        });
    }

    /// The pictures of a fixture, over and over, shown at other times: one at
    /// each of these seconds, with its sound until `end`. The sound comes
    /// `ahead` seconds before the pictures that belong to it. A new piece
    /// starts at the first picture that is decoded after `long` seconds.
    pub(crate) fn paced(name: &str, pictures: &[f64], end: f64, ahead: f64, long: f64) -> Self {
        Self::led(name, pictures, end, ahead, long, false)
    }

    /// The same. With `early` the first picture is decoded as long before it is
    /// shown as encoders have it: by as many whole pictures as it waits for.
    pub(crate) fn led(
        name: &str,
        pictures: &[f64],
        end: f64,
        ahead: f64,
        long: f64,
        early: bool,
    ) -> Self {
        const START: f64 = 2.0;
        let whole = Self::of(name).whole();
        let tables: Vec<u8> = packets_of(&whole)
            .iter()
            .take_while(|packet| !matches!(pid(packet.as_slice()), PICTURE | SOUND))
            .flatten()
            .copied()
            .collect();
        let all = [PICTURE, SOUND].map(|stream| pes_of(&whole, stream));
        let ticks = |seconds: f64| (seconds * SECOND as f64).round() as i64;
        let stamped = |pes: &[u8], seconds: f64| {
            let mut pes = pes.to_vec();
            set_timestamp(&mut pes[9..14], ticks(START + seconds));
            pes
        };
        // Shown in the order the fixture has them in, and decoded at the times
        // of those shown so many before as the first one waits.
        let of_pictures = || all[0].iter().cycle().take(pictures.len());
        let numbered = of_pictures().enumerate();
        let orders: Vec<(usize, i64)> = numbered
            .map(|(number, pes)| (number / all[0].len(), timestamp(&pes[9..14])))
            .collect();
        let ranks: Vec<usize> = orders
            .iter()
            .map(|order| orders.iter().filter(|other| *other < order).count())
            .collect();
        let ranked = ranks.iter().enumerate();
        let depth = ranked.map(|(at, rank)| at.saturating_sub(*rank)).max();
        let depth = depth.expect("a picture");
        let waits = pictures.get(depth).map(|at| at - pictures[0]);
        let waits = waits.filter(|_| early && depth > 0);
        let decoded = |number: usize| match number.checked_sub(depth) {
            Some(number) => pictures[number],
            None if waits.is_some() => pictures[number] - waits.unwrap_or(0.0),
            None => pictures[0] - (depth - number) as f64 / 25.0,
        };
        let picture_at = |number: usize| {
            let old = &all[0][number % all[0].len()];
            let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0xC0, 10];
            pes.extend([0x31, 0, 1, 0, 1, 0x11, 0, 1, 0, 1]);
            set_timestamp(&mut pes[9..14], ticks(START + pictures[ranks[number]]));
            set_timestamp(&mut pes[14..19], ticks(START + decoded(number)));
            pes.extend(&old[9 + usize::from(old[8])..]);
            pes
        };
        let mut counts = [0, 0];
        let mut pieces = vec![tables.clone()];
        let first = decoded(0).min(0.0);
        let (mut began, mut frames, mut number) = (first, 0, 0);
        let mut sound_until = |until: f64, piece: &mut Vec<u8>, count: &mut u8| {
            loop {
                let at = f64::from(frames) * 1024.0 / 44_100.0;
                if at >= until.min(end) {
                    break;
                }
                let pes = &all[1][number % all[1].len()];
                piece.extend(packets(SOUND, &stamped(pes, at), count));
                frames += frames_in(pes);
                number += 1;
            }
        };
        for picture in 0..pictures.len() {
            let at = decoded(picture);
            let mut piece = pieces.pop().expect("a piece");
            sound_until(at + ahead, &mut piece, &mut counts[1]);
            pieces.push(piece);
            // An encoder starts a file only where all pictures before it are
            // shown before all that follow, and not among the first few.
            let is_apart = ranks[..picture].iter().all(|rank| *rank < picture) && picture > depth;
            if at - began >= long && (is_apart || !early) {
                pieces.push(tables.clone());
                began = at;
            }
            let piece = pieces.last_mut().expect("a piece");
            piece.extend(packets(PICTURE, &picture_at(picture), &mut counts[0]));
        }
        sound_until(end, pieces.last_mut().expect("a piece"), &mut counts[1]);
        Self(pieces)
    }

    /// When the first picture is decoded, in ticks, which may be before zero.
    pub(crate) fn starts(&self) -> i64 {
        let pes = &pes_of(&self.whole(), PICTURE)[0];
        let time = timestamp(&pes[if pes[7] >> 6 == 3 { 14 } else { 9 }..]);
        if time < TURN / 2 { time } else { time - TURN }
    }

    /// When every PES packet of a stream says that it is shown, in ticks from
    /// the first time that is decoded there.
    pub(crate) fn shown(&self, stream: u16) -> Vec<i64> {
        let first = |pes: &Vec<u8>| timestamp(&pes[if pes[7] >> 6 == 3 { 14 } else { 9 }..]);
        let whole = self.whole();
        let start = pes_of(&whole, PICTURE).first().map_or(0, first);
        let half = TURN / 2;
        let since = |time: i64| (time - start + half).rem_euclid(TURN) - half;
        let all = pes_of(&whole, stream);
        all.iter().map(|pes| since(timestamp(&pes[9..]))).collect()
    }

    /// How many PES packets this stream has.
    pub(crate) fn count_of(&self, stream: u16) -> usize {
        pes_of(&self.whole(), stream).len()
    }

    /// How many frames of sound there are.
    pub(crate) fn sounds(&self) -> usize {
        let frames = pes_of(&self.whole(), SOUND);
        frames.iter().map(|pes| frames_in(pes) as usize).sum()
    }

    /// Counts the packets of each stream on through all pieces, or from
    /// zero in every piece.
    pub(crate) fn recount(&mut self, through: bool) {
        let mut counts = std::collections::HashMap::new();
        let mut piece = 0;
        self.each(|number, packet| {
            if number != piece && !through {
                counts.clear();
            }
            piece = number;
            let count = counts.entry(pid(packet)).or_insert(0u8);
            packet[3] = (packet[3] & 0xF0) | *count;
            if packet[3] & 0x10 != 0 {
                *count = (*count + 1) & 0x0F;
            }
        });
    }

    /// Puts every picture into PES packets of its own of at most `size`
    /// bytes, the way some writers do with large ones. The first of them has
    /// the times. `stated` has each say how long it is.
    pub(crate) fn spread_pictures(&mut self, size: usize, stated: bool) {
        let mut count = 0;
        for piece in &mut self.0 {
            let all = packets_of(piece);
            let is_picture = |packet: &&[u8; PACKET]| pid(packet.as_slice()) == PICTURE;
            let mut out = Vec::new();
            for (number, packet) in all.iter().enumerate() {
                if !is_picture(&packet) {
                    out.extend(packet);
                    continue;
                }
                if !starts(packet) {
                    continue;
                }
                let more = all[number + 1..].iter().filter(is_picture);
                let more = more.take_while(|packet| !starts(packet.as_slice()));
                let whole = std::iter::once(packet).chain(more);
                let whole: Vec<u8> = whole
                    .flat_map(|packet| &packet[contents(packet)..])
                    .copied()
                    .collect();
                let (header, picture) = whole.split_at(9 + usize::from(whole[8]));
                for (part, bytes) in picture.chunks(size).enumerate() {
                    let plain = [0, 0, 1, 0xE0, 0, 0, 0x80, 0, 0];
                    let header = if part == 0 { header } else { &plain };
                    let mut pes = [header, bytes].concat();
                    if stated {
                        let len = u16::try_from(pes.len() - 6).expect("small");
                        pes[4..6].copy_from_slice(&len.to_be_bytes());
                    }
                    out.extend(packets(PICTURE, &pes, &mut count));
                }
            }
            *piece = out;
        }
    }

    /// Leaves out the times to decode a picture at that say what the time to
    /// show it says, as encoders do.
    pub(crate) fn drop_same_times(&mut self) {
        self.each(|_, packet| {
            let header = contents(packet);
            if !starts(packet) || pid(packet) != PICTURE || packet[header + 7] >> 6 != 3 {
                return;
            }
            let times = &mut packet[header + 9..header + 19];
            if timestamp(times) == timestamp(&times[5..]) {
                times[0] = (times[0] & 0x0F) | 0x20;
                times[5..].fill(0xFF);
                packet[header + 7] &= 0xBF;
            }
        });
    }

    /// Puts all sound of a piece into one PES packet, where the first was.
    pub(crate) fn gather_sound(&mut self) {
        self.pack_sound(usize::MAX, |_| true);
    }

    /// Puts the sound into PES packets of at most `most` frames that follow
    /// on from each other, each where its first frame was. Frames that `keep`
    /// doesn't want are left out; it is given the time of each.
    pub(crate) fn pack_sound(&mut self, most: usize, keep: impl Fn(i64) -> bool) {
        let mut count = 0;
        for piece in &mut self.0 {
            // The new packets, by the number of the old one they replace.
            let mut packed: Vec<(usize, i64, usize, Vec<u8>)> = Vec::new();
            let mut goes_on = None;
            for (number, pes) in pes_of(piece, SOUND).iter().enumerate() {
                for frame in frames_of(pes) {
                    if !keep(frame.time) {
                        continue;
                    }
                    let follows = goes_on.is_some_and(|due: i64| (due - frame.time).abs() < 200);
                    goes_on = Some(frame.time + frame.lasts);
                    match packed.last_mut() {
                        Some((_, _, frames, bytes)) if follows && *frames < most => {
                            *frames += 1;
                            bytes.extend(frame.bytes);
                        }
                        _ => packed.push((number, frame.time, 1, frame.bytes.to_vec())),
                    }
                }
            }
            let mut out = Vec::new();
            let mut number = 0;
            for packet in packets_of(piece) {
                if pid(packet) != SOUND {
                    out.extend(packet);
                } else if starts(packet) {
                    for (_, time, _, bytes) in packed.iter().filter(|new| new.0 == number) {
                        out.extend(packets(SOUND, &pes(0xC0, *time, bytes), &mut count));
                    }
                    number += 1;
                }
            }
            *piece = out;
        }
    }

    /// Has every PES packet of sound say how long it is, as most writers do.
    pub(crate) fn state_sound(&mut self) {
        for piece in &mut self.0 {
            let mut lens = pes_of(piece, SOUND).into_iter().map(|pes| pes.len() - 6);
            for packet in piece.as_chunks_mut::<PACKET>().0 {
                if pid(packet) == SOUND && starts(packet) {
                    let len = lens.next().and_then(|len| u16::try_from(len).ok());
                    let at = contents(packet) + 4;
                    packet[at..at + 2].copy_from_slice(&len.unwrap_or(0).to_be_bytes());
                }
            }
        }
    }

    /// Writes the sound in PES packets of `most` frames that say how long they
    /// are, each as soon as a picture is decoded that comes less than `ahead`
    /// seconds before it, and what is left behind the last. A new piece starts
    /// with a picture, so the sound that is due then ends the one before.
    pub(crate) fn write_sound(&mut self, most: usize, ahead: f64) {
        let ahead = (ahead * SECOND as f64) as i64;
        let old = pes_of(&self.whole(), SOUND);
        let frames: Vec<AacFrame> = old.iter().flat_map(|pes| frames_of(pes)).collect();
        let mut sound = frames.chunks(most).peekable();
        let mut count = 0;
        let mut written = |until: i64| {
            let mut out = Vec::new();
            while let Some(some) = sound.next_if(|some| some[0].time < until) {
                let bytes: Vec<&[u8]> = some.iter().map(|frame| frame.bytes).collect();
                out.extend(packets(
                    SOUND,
                    &pes(0xC0, some[0].time, &bytes.concat()),
                    &mut count,
                ));
            }
            out
        };
        let mut pieces: Vec<Vec<u8>> = Vec::new();
        for piece in &self.0 {
            let mut out = Vec::new();
            let mut is_first = true;
            for packet in packets_of(piece)
                .iter()
                .filter(|p| pid(p.as_slice()) != SOUND)
            {
                if pid(packet) == PICTURE && starts(packet) {
                    let header = &packet[contents(packet)..];
                    let at = if header[7] >> 6 == 3 { 14 } else { 9 };
                    let due = written(timestamp(&header[at..]) + ahead);
                    match pieces.last_mut().filter(|_| is_first) {
                        Some(last) => last.extend(due),
                        None => out.extend(due),
                    }
                    is_first = false;
                }
                out.extend(packet);
            }
            pieces.push(out);
        }
        pieces
            .last_mut()
            .expect("a piece")
            .extend(written(i64::MAX));
        self.0 = pieces;
        self.state_sound();
    }

    /// Writes each PES packet of sound where the next one starts, and the last
    /// of a piece at its end, as a muxer does that collects sound until a
    /// packet is full and puts what is left behind the pictures of the piece.
    pub(crate) fn hold_sound(&mut self) {
        for piece in &mut self.0 {
            let (mut out, mut held) = (Vec::new(), Vec::new());
            for packet in packets_of(piece) {
                if pid(packet) != SOUND {
                    out.extend(packet);
                    continue;
                }
                if starts(packet) {
                    out.append(&mut held);
                }
                held.extend(packet);
            }
            out.append(&mut held);
            *piece = out;
        }
    }

    /// Puts so many PES packets of sound into each piece, behind its pictures,
    /// and what is left into the last. A muxer that gets the sound later than
    /// the pictures cuts a stream like that.
    pub(crate) fn share_sound(&mut self, shares: &[usize]) {
        let mut sound: Vec<Vec<u8>> = Vec::new();
        for packet in packets_of(&self.whole()) {
            if pid(packet) != SOUND {
                continue;
            }
            if starts(packet) {
                sound.push(Vec::new());
            }
            sound.last_mut().expect("a start").extend(packet);
        }
        self.keep(|_, packet| pid(packet) != SOUND);
        let mut sound = sound.into_iter();
        let last = self.0.len() - 1;
        for (number, piece) in self.0.iter_mut().enumerate() {
            let share = match shares.get(number) {
                Some(share) if number < last => *share,
                _ => usize::MAX,
            };
            piece.extend(sound.by_ref().take(share).flatten());
        }
    }

    /// Makes the last picture so long that its last packet has so many bytes
    /// to spare, with zeros that belong to no unit.
    pub(crate) fn spare_at_the_end(&mut self, spare: usize) {
        let piece = self.0.last_mut().expect("a piece");
        let all = packets_of(piece);
        let is_picture = |packet: &[u8; PACKET]| pid(packet) == PICTURE;
        let from = all
            .iter()
            .rposition(|packet| is_picture(packet) && starts(packet))
            .expect("a picture");
        let mut count = all[from][3] & 0x0F;
        let mut last = pes_of(&piece[from * PACKET..], PICTURE).remove(0);
        let room = PACKET - 4;
        let over = (last.len() + spare) % room;
        last.resize(last.len() + (room - over) % room, 0);
        let rest = all[from..].iter().filter(|packet| !is_picture(packet));
        let rest: Vec<u8> = rest.flatten().copied().collect();
        piece.truncate(from * PACKET);
        piece.extend(packets(PICTURE, &last, &mut count));
        piece.extend(rest);
    }

    /// Repeats the tables of every piece after each so many packets.
    pub(crate) fn repeat_tables(&mut self, every: usize) {
        for piece in &mut self.0 {
            let all = packets_of(piece);
            let is_table = |packet: &&[u8; PACKET]| matches!(pid(packet.as_slice()), PAT | PMT);
            let tables: Vec<u8> = all.iter().filter(is_table).flatten().copied().collect();
            let mut out = Vec::new();
            for some in piece.chunks(every * PACKET) {
                out.extend(some);
                out.extend(&tables);
            }
            *piece = out;
        }
    }

    /// Loses one packet of a stream: this one of the PES packet with this
    /// number. Returns whether there is one.
    pub(crate) fn lose(&mut self, stream: u16, number: usize, packet: usize) -> bool {
        let mut at = (0, 0);
        let mut found = false;
        for piece in &mut self.0 {
            let kept = packets_of(piece).iter().filter(|bytes| {
                if pid(bytes.as_slice()) != stream {
                    return true;
                }
                at = match starts(bytes.as_slice()) {
                    true => (at.0 + 1, 0),
                    false => (at.0, at.1 + 1),
                };
                let is_it = at == (number + 1, packet);
                found |= is_it;
                !is_it
            });
            *piece = kept.flatten().copied().collect();
        }
        found
    }

    /// Every frame of sound: when it starts, in ticks as [`Self::shown`] has
    /// them, and its bytes without the header.
    pub(crate) fn heard(&self) -> Vec<(i64, Vec<u8>)> {
        let whole = self.whole();
        let all = pes_of(&whole, SOUND);
        let shown = self.shown(SOUND);
        let frames = all.iter().zip(shown).flat_map(|(pes, shown)| {
            let by = shown - timestamp(&pes[9..]);
            frames_of(pes).into_iter().map(move |frame| {
                let header = if frame.bytes[1] & 1 == 1 { 7 } else { 9 };
                (frame.time + by, frame.bytes[header..].to_vec())
            })
        });
        frames.collect()
    }

    /// The whole stream as one piece.
    pub(crate) fn whole(&self) -> Vec<u8> {
        self.0.concat()
    }

    /// The same packets, cut into pieces at these packets.
    pub(crate) fn cut_at(&self, cuts: &[usize]) -> Self {
        let whole = self.whole();
        let mut pieces = Vec::new();
        let mut from = 0;
        for cut in cuts {
            pieces.push(whole[from..cut * PACKET].to_vec());
            from = cut * PACKET;
        }
        pieces.push(whole[from..].to_vec());
        Self(pieces)
    }

    /// Writes the pieces into a folder.
    pub(crate) fn write(&self, dir: &Path) -> Vec<PathBuf> {
        let write = |(number, piece)| {
            let path = dir.join(format!("piece-{number}.ts"));
            fs::write(&path, piece).expect("write a piece");
            path
        };
        self.0.iter().enumerate().map(write).collect()
    }

    /// Puts packets in front of the first piece.
    pub(crate) fn begin_with(&mut self, packets: &[u8]) {
        self.0[0].splice(0..0, packets.iter().copied());
    }

    /// Joins the pictures alone, with no sound in the stream.
    pub(crate) fn join_silent(&self, dir: &Path) -> Result<MediaOutput, MediaError> {
        let silent = self.0.iter().map(|piece| {
            let packets = packets_of(piece).iter();
            let pictures = packets.filter(|packet| pid(packet.as_slice()) != SOUND);
            pictures.flatten().copied().collect()
        });
        let mut op = join(Self(silent.collect()).write(dir), dir, Container::Mp4);
        if let MediaOp::JoinSegments { streams, .. } = &mut op {
            streams.truncate(1);
        }
        run(op)
    }

    /// Joins the pieces with the picture and the sound of a fixture.
    pub(crate) fn join(&self, dir: &Path) -> Result<MediaOutput, MediaError> {
        run(join(self.write(dir), dir, Container::Mp4))
    }
}

/// The PES packets of a stream.
fn pes_of(bytes: &[u8], stream: u16) -> Vec<Vec<u8>> {
    let mut all: Vec<Vec<u8>> = Vec::new();
    for packet in packets_of(bytes) {
        if pid(packet) != stream {
            continue;
        }
        if starts(packet) {
            all.push(Vec::new());
        }
        let pes = all.last_mut().expect("the start of a PES packet");
        pes.extend(&packet[contents(packet)..]);
    }
    all
}

/// A frame of AAC in a PES packet.
struct AacFrame<'a> {
    /// When it starts and how long it lasts, in ticks.
    time: i64,
    lasts: i64,
    /// With its header.
    bytes: &'a [u8],
}

/// The frames of AAC in a PES packet.
fn frames_of(pes: &[u8]) -> Vec<AacFrame<'_>> {
    const RATES: [i64; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8000, 7350,
    ];
    let start = timestamp(&pes[9..]);
    let mut left = &pes[9 + usize::from(pes[8])..];
    let mut frames = Vec::new();
    while let [0xFF, _, kind, a, b, c, ..] = left {
        let len = usize::from(a & 3) << 11 | usize::from(*b) << 3 | usize::from(c >> 5);
        let rate = RATES[usize::from(kind >> 2 & 0x0F)];
        let at = |number: usize| (number as i64 * 1024 * SECOND + rate / 2) / rate;
        let (bytes, rest) = left.split_at(len);
        frames.push(AacFrame {
            time: start + at(frames.len()),
            lasts: at(frames.len() + 1) - at(frames.len()),
            bytes,
        });
        left = rest;
    }
    assert!(left.is_empty());
    frames
}

/// How many frames of AAC are in a PES packet.
fn frames_in(pes: &[u8]) -> u32 {
    u32::try_from(frames_of(pes).len()).expect("few")
}

/// Packets with these contents, a PES packet or a table that starts in the
/// first of them. What is left over in the last is filled up.
pub(crate) fn packets(pid: u16, contents: &[u8], count: &mut u8) -> Vec<u8> {
    let mut out = Vec::new();
    for (number, part) in contents.chunks(PACKET - 4).enumerate() {
        let start = if number == 0 { 0x40 } else { 0 };
        let [high, low] = pid.to_be_bytes();
        let spare = PACKET - 4 - part.len();
        let kind = if spare == 0 { 0x10 } else { 0x30 };
        out.extend([0x47, start | high, low, kind | *count]);
        *count = (*count + 1) & 0x0F;
        if spare > 0 {
            out.push(u8::try_from(spare - 1).expect("small"));
        }
        if spare > 1 {
            out.push(0);
            out.resize(out.len() + spare - 2, 0xFF);
        }
        out.extend(part);
    }
    out
}

/// A table with its checksum, in one packet.
fn table(pid: u16, id: u8, number: u16, body: &[u8]) -> Vec<u8> {
    let len = u16::try_from(5 + body.len() + 4).expect("small");
    let mut section = vec![id];
    section.extend((0xB000 | len).to_be_bytes());
    section.extend(number.to_be_bytes());
    section.extend([0xC1, 0, 0]);
    section.extend(body);
    let mut sum = u32::MAX;
    for byte in &section {
        sum ^= u32::from(*byte) << 24;
        for _ in 0..8 {
            sum = (sum << 1) ^ if sum >> 31 == 1 { 0x04C1_1DB7 } else { 0 };
        }
    }
    section.extend(sum.to_be_bytes());
    section.insert(0, 0);
    section.resize(PACKET - 4, 0xFF);
    packets(pid, &section, &mut 0)
}

/// The list of programs: the number of each, and where its table is.
pub(crate) fn programs(all: &[(u16, u16)]) -> Vec<u8> {
    let entry = |(number, pid): &(u16, u16)| {
        let (number, pid) = (number.to_be_bytes(), (0xE000 | pid).to_be_bytes());
        [number, pid].concat()
    };
    table(PAT, 0, 1, &all.iter().flat_map(entry).collect::<Vec<_>>())
}

/// The table of a program: the type of each stream, and its packets.
pub(crate) fn program(pid: u16, number: u16, streams: &[(u8, u16)]) -> Vec<u8> {
    let mut body = vec![0xFF, 0xFF, 0xF0, 0];
    for (kind, stream) in streams {
        body.push(*kind);
        body.extend((0xE000 | stream).to_be_bytes());
        body.extend([0xF0, 0]);
    }
    table(pid, 2, number, &body)
}

/// The types of streams in the table of a program.
pub(crate) const H264: u8 = 0x1B;
pub(crate) const HEVC: u8 = 0x24;
pub(crate) const AAC: u8 = 0x0F;
pub(crate) const ID3: u8 = 0x15;

/// A PES packet of a picture (`0xE0`) or sound (`0xC0`).
pub(crate) fn pes(stream: u8, time: i64, contents: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, 1, stream, 0, 0, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1];
    set_timestamp(&mut out[9..14], time);
    out.extend(contents);
    out
}

/// The streams of a transport stream with a picture and sound.
pub(crate) fn both(codec: VideoCodec) -> Vec<StreamDesc> {
    let ts = Container::Ts;
    vec![StreamDesc::video(codec).in_container(ts), aac(ts)]
}

/// A join of these files into `dir`. For an M4A, of the sound alone.
pub(crate) fn join(segments: Vec<PathBuf>, dir: &Path, container: Container) -> MediaOp {
    let ts = Container::Ts;
    let (name, streams) = match container {
        Container::M4a => ("out.m4a", vec![aac(ts)]),
        _ => ("out.mp4", vec![h264(ts), aac(ts)]),
    };
    MediaOp::JoinSegments {
        init: None,
        segments,
        streams,
        out: Output::new(dir.join(name), container),
    }
}

/// The MP4 a fixture was cut from.
pub(crate) fn origin(name: &str) -> Movie {
    read(&fixture(&format!("ts/{name}.mp4"))).expect("read the origin")
}

/// The units of a picture without what a transport stream adds in front of
/// it: the mark that a picture starts, and what the origin has in the
/// description of the track, which are the parameter sets and for HEVC also a
/// note of the encoder.
pub(crate) fn units(origin: &Track, sample: &[u8]) -> Vec<Vec<u8>> {
    let hevc = matches!(&origin.entry, b"hvc1" | b"hev1");
    let described = |unit: &[u8]| {
        origin
            .extradata
            .windows(unit.len())
            .any(|part| part == unit)
    };
    all_units(sample)
        .into_iter()
        .filter(|unit| match hevc {
            false => unit[0] & 0x1F != 9,
            true => unit[0] >> 1 != 35,
        })
        .filter(|unit| !described(unit))
        .collect()
}

/// All units of a sample.
pub(crate) fn all_units(mut sample: &[u8]) -> Vec<Vec<u8>> {
    let mut units = Vec::new();
    while !sample.is_empty() {
        let (len, rest) = sample.split_first_chunk().expect("a length");
        let len = usize::try_from(u32::from_be_bytes(*len)).expect("small");
        let (unit, rest) = rest.split_at(len);
        units.push(unit.to_vec());
        sample = rest;
    }
    units
}

/// Checks that these samples of a track are those of its origin: the same
/// pictures and the same sound, byte for byte.
pub(crate) fn same_samples(got: &Track, origin: &Track, which: Range<usize>, name: &str) {
    let want = &origin.samples[which];
    assert_eq!(got.samples.len(), want.len(), "{name}: how many samples");
    for (number, (sample, wanted)) in got.samples.iter().zip(want).enumerate() {
        if got.is_video() {
            assert_eq!(
                units(origin, &sample.payload),
                all_units(&wanted.payload),
                "{name}: picture {number}"
            );
        } else {
            assert_eq!(sample.payload, wanted.payload, "{name}: sound {number}");
        }
        assert_eq!(sample.keyframe, wanted.keyframe, "{name}: {number}");
    }
}

/// How much later each of these samples is shown than in the origin.
pub(crate) fn shifts(got: &Track, want: &Track, which: Range<usize>) -> Vec<f64> {
    let want = &want.shown()[which];
    let shown = got.shown();
    shown
        .iter()
        .zip(want)
        .map(|(got, want)| got - want)
        .collect()
}

/// Checks that the whole of a fixture came out, and that picture and sound
/// are shown when they were, to the rounding of the stream's clock.
pub(crate) fn is_whole(got: &Movie, name: &str) {
    let want = origin(name);
    assert_eq!(got.tracks.len(), 2, "{name}");
    let mut all = Vec::new();
    for (got, want) in [(got.video(), want.video()), (got.audio(), want.audio())] {
        let every = 0..want.samples.len();
        same_samples(got, want, every.clone(), name);
        all.extend(shifts(got, want, every));
    }
    // It starts at zero.
    let start = all[0];
    let first = got.video().shown().into_iter().fold(f64::MAX, f64::min);
    let first = got.audio().shown()[0].min(first);
    assert!(first.abs() < 0.0005, "{name}: starts at {first}");
    for shift in all {
        assert!(
            (shift - start).abs() < 0.0005,
            "{name}: {shift}, not {start}"
        );
    }
    assert!(
        (got.ends() - want.ends() - start).abs() < ONE_FRAME,
        "{name}"
    );
}

/// Checks that every sample of a track is one of the origin's, in its order
/// and at its time, and returns the numbers of those that are missing.
pub(crate) fn missing(got: &Track, origin: &Track, start: f64, name: &str) -> Vec<usize> {
    let (shown, wanted) = (got.shown(), origin.shown());
    let mut missing = Vec::new();
    let mut at = 0;
    for (sample, shown) in got.samples.iter().zip(shown) {
        let is_same = |number: usize| (wanted[number] + start - shown).abs() < 0.0005;
        while !is_same(at) {
            missing.push(at);
            at += 1;
            assert!(at < wanted.len(), "{name}: nothing is shown at {shown}");
        }
        let want = &origin.samples[at];
        if got.is_video() {
            let units = units(origin, &sample.payload);
            assert_eq!(units, all_units(&want.payload), "{name}: {at}");
        } else {
            assert_eq!(sample.payload, want.payload, "{name}: {at}");
        }
        at += 1;
    }
    missing.extend(at..wanted.len());
    missing
}
