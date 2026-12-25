//! The packets of a transport stream, out of the files it was cut into.
//!
//! A transport stream is a row of 188-byte packets that each start with the
//! byte 0x47. Some files put 4 bytes before every packet or 16 after it, and
//! some pieces come with something else in front, a picture's header for
//! instance. So in every file the place and the spacing of the packets are
//! found by looking for that byte at even distances, and found again when it
//! is missing where it should be.

use allmedia_media::MediaError;
use cutlass_isobmff::{Error, Source as _};
use cutlass_mpegts::{
    SYNC_BYTE, SYNC_RUN, TS_PACKET_BYTES,
    packet::{Grid, PacketSize, find_grid},
};

use crate::{fault, files::Pieces, job::Control};

/// How much is read at a time. It also bounds one search for the packets.
const CHUNK: usize = 64 * 1024;

/// The distance over which a search needs to see packets follow each other.
const RUN: usize = (SYNC_RUN - 1) * PacketSize::Fec.stride() + 1;

/// What comes next in the stream.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Event<'a> {
    Packet(&'a [u8; TS_PACKET_BYTES]),
    /// Something is missing here or is not a packet: what comes next does
    /// not follow on from what came last.
    Lost,
    /// This file is over.
    Ended(usize),
}

pub(crate) struct Packets {
    /// Whether what is read counts as progress.
    counted: bool,
    /// The file that is read, and whether anything of it was.
    file: usize,
    entered: bool,
    /// Where in the input the next packet should start.
    at: u64,
    /// The start and the end of the file.
    start: u64,
    end: u64,
    size: Option<PacketSize>,
    /// Whether the file has had a packet.
    found: bool,
    buffer: Vec<u8>,
    /// Where in the input the buffer's first byte is.
    buffered_at: u64,
}

impl Packets {
    pub(crate) fn new(counted: bool) -> Self {
        Self {
            counted,
            file: 0,
            entered: false,
            at: 0,
            start: 0,
            end: 0,
            size: None,
            found: false,
            buffer: Vec::new(),
            buffered_at: 0,
        }
    }

    /// The number of the file the last event was in.
    pub(crate) fn file(&self) -> usize {
        self.file
    }

    /// The next packet, or what else there is to say about the stream.
    /// `None` after the last file. A file with something in it but no
    /// packets is an error that names it.
    pub(crate) fn next(
        &mut self,
        pieces: &mut Pieces<'_>,
        control: &Control,
    ) -> Result<Option<Event<'_>>, MediaError> {
        if self.file >= pieces.files() {
            return Ok(None);
        }
        if !self.entered {
            let range = pieces.range(self.file);
            (self.start, self.end) = (range.start, range.end);
            self.at = self.start;
            self.entered = true;
            self.found = false;
            self.size = None;
        }
        self.step(pieces)
            .map_err(|error| fault::read_failed(pieces, control, self.file, &error))
            .and_then(|step| match step {
                Step::Packet(from) => {
                    let bytes = self.buffer[from..].first_chunk();
                    let bytes = bytes.ok_or_else(|| not_ts(pieces, self.file))?;
                    Ok(Some(Event::Packet(bytes)))
                }
                Step::Lost => Ok(Some(Event::Lost)),
                Step::Ended if self.end > self.start && !self.found => {
                    Err(not_ts(pieces, self.file))
                }
                Step::Ended => {
                    self.file += 1;
                    self.entered = false;
                    Ok(Some(Event::Ended(self.file - 1)))
                }
            })
    }

    fn step(&mut self, pieces: &mut Pieces<'_>) -> Result<Step, Error> {
        if self.at >= self.end {
            return Ok(Step::Ended);
        }
        if let Some(size) = self.size {
            self.fill(pieces, TS_PACKET_BYTES)?;
            let from = self.from();
            let there = self.buffer.len() - from;
            if there < TS_PACKET_BYTES {
                // The file stops inside a packet.
                self.at = self.end;
                return Ok(Step::Lost);
            }
            if self.buffer[from] == SYNC_BYTE {
                self.at += size.stride() as u64;
                self.found = true;
                return Ok(Step::Packet(from));
            }
        }
        // At the start of a file there is nothing yet to be lost. After it,
        // the last packet may have been short, and the next one start in it.
        let lost = match self.size.take() {
            Some(size) => {
                self.at = (self.at + 1).saturating_sub(size.stride() as u64);
                self.at = self.at.max(self.start);
                true
            }
            None => false,
        };
        self.search(pieces)?;
        Ok(match self.size {
            _ if lost => Step::Lost,
            Some(_) => return self.step(pieces),
            None => Step::Ended,
        })
    }

    /// Looks for the next packets in the file from `at` on, and sets
    /// `size` and `at` to what it finds, or `at` to the end.
    fn search(&mut self, pieces: &mut Pieces<'_>) -> Result<(), Error> {
        loop {
            self.fill(pieces, CHUNK)?;
            let from = self.from();
            let window = &self.buffer[from..];
            let last = self.buffered_at + self.buffer.len() as u64 >= self.end;
            let grid = find_grid(window, window.len(), SYNC_RUN);
            // At the end of a file fewer packets have to do, and in a file
            // that is that short they have to start with it.
            let at_start = self.at == self.start;
            if let Some(Grid { size, sync_at, run }) = grid
                && (run >= SYNC_RUN
                    || (last && (self.found || (at_start && sync_at == size.sync_offset()))))
            {
                self.size = Some(size);
                self.at += sync_at as u64;
                return Ok(());
            }
            if last {
                // A file cut off so early that it has one packet.
                let one = window.len() < 2 * PacketSize::Ts.stride();
                if at_start && one && window[0] == SYNC_BYTE && window.len() >= TS_PACKET_BYTES {
                    self.size = Some(PacketSize::Ts);
                } else {
                    self.at = self.end;
                }
                return Ok(());
            }
            self.at += (window.len() - RUN) as u64;
        }
    }

    /// Where `at` is in the buffer.
    fn from(&self) -> usize {
        usize::try_from(self.at - self.buffered_at).unwrap_or(usize::MAX)
    }

    /// Has the buffer hold `wanted` bytes from `at` on, or all that the file
    /// has left.
    fn fill(&mut self, pieces: &mut Pieces<'_>, wanted: usize) -> Result<(), Error> {
        let left = self.end - self.at;
        let needed = left.min(wanted as u64);
        let has = self.buffered_at..self.buffered_at + self.buffer.len() as u64;
        if self.at >= has.start && self.at + needed <= has.end {
            return Ok(());
        }
        let len = usize::try_from(left).unwrap_or(CHUNK).min(CHUNK);
        self.buffer.resize(len, 0);
        self.buffered_at = self.at;
        if self.counted {
            pieces.read_exact_at(self.at, &mut self.buffer)
        } else {
            pieces.peek(self.at, &mut self.buffer)
        }
    }
}

enum Step {
    /// A packet at this place in the buffer.
    Packet(usize),
    Lost,
    Ended,
}

fn not_ts(pieces: &Pieces<'_>, file: usize) -> MediaError {
    MediaError::unreadable(
        pieces.path(file).unwrap_or("".as_ref()),
        "it is not an MPEG transport stream",
    )
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use super::*;
    use crate::files::Watch;

    /// A packet that carries its number.
    fn packet(number: u8) -> [u8; TS_PACKET_BYTES] {
        let mut bytes = [number; TS_PACKET_BYTES];
        bytes[0] = SYNC_BYTE;
        bytes
    }

    fn packets(numbers: std::ops::Range<u8>) -> Vec<u8> {
        numbers.flat_map(packet).collect()
    }

    /// Packets with bytes of `before` and `after` around each.
    fn spaced(numbers: std::ops::Range<u8>, before: usize, after: usize) -> Vec<u8> {
        numbers
            .flat_map(|number| [vec![0; before], packet(number).to_vec(), vec![0; after]].concat())
            .collect()
    }

    /// What is read from files with these contents: the packets' numbers,
    /// -1 for a loss and -2 for the end of a file; or why it failed.
    fn read(name: &str, files: &[Vec<u8>]) -> Result<Vec<i32>, MediaError> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/allmedia-media-cutlass-unit")
            .join(name);
        fs::create_dir_all(&dir).expect("make the folder");
        let paths: Vec<PathBuf> = (0..files.len())
            .map(|number| dir.join(format!("{number}.ts")))
            .collect();
        for (path, bytes) in paths.iter().zip(files) {
            fs::write(path, bytes).expect("write");
        }
        let control = Control::idle();
        let watch = Watch::new(&control);
        let mut pieces = Pieces::open(&paths, &watch).expect("open");
        let mut reader = Packets::new(true);
        let mut seen = Vec::new();
        while let Some(event) = reader.next(&mut pieces, &control)? {
            seen.push(match event {
                Event::Packet(bytes) => i32::from(bytes[100]),
                Event::Lost => -1,
                Event::Ended(_) => -2,
            });
        }
        Ok(seen)
    }

    #[test]
    fn packets_are_read_file_by_file_at_every_spacing() {
        let files = [
            packets(0..6),
            vec![],
            spaced(6..12, 4, 0),
            spaced(12..18, 0, 16),
            packets(18..19),
            packets(19..21),
        ];
        let seen = read("ts-spacing", &files).expect("read");
        let want: Vec<i32> = [
            (0..6).collect(),
            vec![-2, -2],
            (6..12).collect(),
            vec![-2],
            (12..18).collect(),
            vec![-2, 18, -2, 19, 20, -2],
        ]
        .concat();
        assert_eq!(seen, want);
    }

    #[test]
    fn what_stands_in_front_of_the_packets_is_passed_over() {
        let picture = [b"\x89PNG\r\n\x1a\n".to_vec(), vec![0; 300_000]].concat();
        let file = [picture, packets(0..8)].concat();
        let seen = read("ts-in-front", &[file]).expect("read");
        assert_eq!(seen, [0, 1, 2, 3, 4, 5, 6, 7, -2]);
    }

    #[test]
    fn a_loss_is_told_and_reading_goes_on_after_it() {
        // Seventy bytes missing from packet 6, and rubbish after packet 12.
        let mut file = packets(0..12);
        file.drain(6 * 188 + 20..6 * 188 + 90);
        file.extend(vec![0x11; 5000]);
        file.extend(packets(12..20));
        let seen = read("ts-loss", &[file]).expect("read");
        let want: Vec<i32> = [
            // Nothing says yet that packet 6 is short.
            (0..7).collect(),
            vec![-1],
            (7..12).collect(),
            vec![-1],
            (12..20).collect(),
            vec![-2],
        ]
        .concat();
        assert_eq!(seen, want);
    }

    #[test]
    fn a_file_that_stops_inside_a_packet_is_a_loss() {
        let mut file = packets(0..9);
        file.truncate(8 * 188 + 100);
        let seen = read("ts-cut", &[file, packets(9..15)]).expect("read");
        assert_eq!(
            seen,
            [0, 1, 2, 3, 4, 5, 6, 7, -1, -2, 9, 10, 11, 12, 13, 14, -2]
        );
    }

    #[test]
    fn a_file_without_packets_is_named() {
        for (name, bytes) in [
            ("page", b"<html>not found</html>".to_vec()),
            ("zeros", vec![0; 200_000]),
            // Two of the bytes packets start with, as far apart as two are.
            ("chance", [vec![0; 50], packets(0..2)].concat()),
        ] {
            let error =
                read("ts-none", &[packets(0..6), bytes, packets(6..12)]).expect_err("refused");
            assert!(
                matches!(&error, MediaError::InputUnreadable { path, reason }
                    if path.ends_with("1.ts") && reason == "it is not an MPEG transport stream"),
                "{name}: {error:?}"
            );
        }
    }
}
