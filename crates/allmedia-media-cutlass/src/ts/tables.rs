//! The tables of a transport stream: which programs it has, and which
//! packets carry the picture and the sound of the one that is copied.
//!
//! The first table (PAT) lists the programs and where the table of each is,
//! and that one (PMT) lists the program's streams. Both are repeated all the
//! time, and every piece of an HLS stream starts with them. A later one may
//! say something else than the one before, so all of them are read.

use allmedia_media::StreamKind;
use cutlass_mpegts::{
    packet::PAT_PID,
    psi::{self, Elementary, Kind, PatEntry, Pmt},
    section::SectionBuffer,
};

/// The stream types of picture and sound that are encrypted sample by sample
/// (SAMPLE-AES): H.264, AAC, AC-3 and E-AC-3. They are Apple's own, from
/// "MPEG-2 Stream Encryption Format for HTTP Live Streaming".
const ENCRYPTED_TYPES: [u8; 4] = [0xDB, 0xCF, 0xC1, 0xC2];

/// The table of one program, as it is put together.
struct Program {
    entry: PatEntry,
    section: SectionBuffer,
    table: Option<Pmt>,
}

#[derive(Default)]
pub(crate) struct Tables {
    list: SectionBuffer,
    programs: Vec<Program>,
}

impl Tables {
    /// Whether packets with this number carry a table.
    pub(crate) fn has(&self, pid: u16) -> bool {
        pid == PAT_PID || self.programs.iter().any(|p| p.entry.pmt_pid == pid)
    }

    /// Takes the contents of a packet that carries a table. Returns whether
    /// a table was completed by it. One that is damaged is passed over: its
    /// checksum tells.
    pub(crate) fn take(&mut self, pid: u16, payload: &[u8], start: bool) -> bool {
        let mut complete = false;
        if pid == PAT_PID {
            let mut lists = Vec::new();
            // What the buffer gives up on is a table that will come again.
            let _ = self.list.push(payload, start, &mut |section| {
                lists.extend(psi::parse_pat(section));
            });
            for list in lists {
                self.list(list.section, list.programs);
                complete = true;
            }
            return complete;
        }
        for program in &mut self.programs {
            if program.entry.pmt_pid != pid {
                continue;
            }
            let number = program.entry.program;
            let table = &mut program.table;
            let _ = program.section.push(payload, start, &mut |section| {
                // Several programs may have their tables in one place.
                if let Ok(new) = psi::parse_pmt(section)
                    && new.program == number
                {
                    *table = Some(new);
                    complete = true;
                }
            });
        }
        complete
    }

    /// Takes a list of programs. A long list comes in several sections, and
    /// the first of them starts it anew.
    fn list(&mut self, section: u8, entries: Vec<PatEntry>) {
        if section == 0 {
            let old = std::mem::take(&mut self.programs);
            self.programs = old
                .into_iter()
                .filter(|program| entries.contains(&program.entry))
                .collect();
        }
        for entry in entries {
            if !self.programs.iter().any(|program| program.entry == entry)
                && self.programs.len() < cutlass_mpegts::MAX_PROGRAMS
            {
                self.programs.push(Program {
                    entry,
                    section: SectionBuffer::default(),
                    table: None,
                });
            }
        }
    }

    /// The table of the program to copy: the one with this number, or when
    /// there is none in the list, the first that has a picture or sound.
    /// `None` while it is not here yet.
    pub(crate) fn program(&self, number: Option<u16>) -> Option<&Pmt> {
        let mut programs = self.programs.iter();
        if let Some(same) = programs.find(|p| Some(p.entry.program) == number) {
            return same.table.as_ref();
        }
        let mut tables = self.programs.iter().filter_map(|p| p.table.as_ref());
        tables.find(|table| has_media(table))
    }

    /// The first program that has a picture or sound of which `alive` finds
    /// a packet. `None` also while one that is listed before it may still
    /// turn out to be that program, unless nothing more is to come.
    pub(crate) fn first_alive(&self, alive: impl Fn(u16) -> bool, over: bool) -> Option<&Pmt> {
        for program in &self.programs {
            let Some(table) = &program.table else {
                if over {
                    continue;
                }
                return None;
            };
            let mut media = table.streams.iter().filter(|stream| is_media(stream));
            if media.any(|stream| alive(stream.pid)) {
                return Some(table);
            }
            if has_media(table) && !over {
                return None;
            }
        }
        None
    }
}

fn has_media(table: &Pmt) -> bool {
    table.streams.iter().any(is_media)
}

fn is_media(stream: &Elementary) -> bool {
    is_encrypted(stream) || is_picture(stream.kind) || is_sound(stream.kind)
}

pub(crate) fn is_encrypted(stream: &Elementary) -> bool {
    ENCRYPTED_TYPES.contains(&stream.stream_type)
}

pub(crate) fn is_picture(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::H264 | Kind::Hevc | Kind::Mpeg2Video | Kind::Mpeg4Video
    )
}

pub(crate) fn is_sound(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Adts | Kind::Latm | Kind::Ac3 | Kind::Eac3 | Kind::MpegAudio | Kind::Opus
    )
}

/// The first stream of a program that has pictures, or sound. One that can be
/// copied goes before one that can't.
pub(crate) fn first(program: &Pmt, kind: StreamKind) -> Option<&Elementary> {
    let fits = match kind {
        StreamKind::Video => is_picture,
        _ => is_sound,
    };
    let mut all = program.streams.iter().filter(|stream| fits(stream.kind));
    let copied = all.clone().find(|stream| is_copied(stream.kind));
    copied.or_else(|| all.next())
}

/// Whether a stream of this kind can be copied into an MP4.
pub(crate) fn is_copied(kind: Kind) -> bool {
    matches!(kind, Kind::H264 | Kind::Hevc | Kind::Adts)
}

/// What a stream of this kind is called.
pub(crate) fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::H264 => "H.264",
        Kind::Hevc => "HEVC",
        Kind::Mpeg2Video => "MPEG-2 video",
        Kind::Mpeg4Video => "MPEG-4 video",
        Kind::Adts => "AAC",
        Kind::Latm => "AAC in LATM frames",
        Kind::Ac3 => "AC-3",
        Kind::Eac3 => "E-AC-3",
        Kind::MpegAudio => "MPEG audio (MP3 or MP2)",
        Kind::Opus => "Opus",
        Kind::Other => "of a kind that is not known",
    }
}

#[cfg(test)]
mod tests {
    use cutlass_mpegts::crc::crc32;

    use super::*;

    /// A table as a packet carries it: a section with its checksum, behind
    /// the byte that says it starts at once.
    fn section(id: u8, number: u16, part: u8, body: &[u8]) -> Vec<u8> {
        let length = u16::try_from(body.len() + 9).expect("short");
        let [high, low] = length.to_be_bytes();
        let [a, b] = number.to_be_bytes();
        let mut bytes = vec![id, 0xB0 | high, low, a, b, 0xC1, part, part];
        bytes.extend_from_slice(body);
        let sum = crc32(&bytes);
        bytes.extend_from_slice(&sum.to_be_bytes());
        bytes.insert(0, 0);
        bytes
    }

    fn list(part: u8, programs: &[(u16, u16)]) -> Vec<u8> {
        let body: Vec<u8> = programs
            .iter()
            .flat_map(|(program, pid)| [program.to_be_bytes(), pid.to_be_bytes()].concat())
            .collect();
        section(0x00, 1, part, &body)
    }

    /// A program's table with streams of these types on these packets.
    fn table(program: u16, streams: &[(u8, u16)]) -> Vec<u8> {
        let mut body = vec![0xE1, 0x00, 0xF0, 0x00];
        for (kind, pid) in streams {
            let [high, low] = pid.to_be_bytes();
            body.extend([*kind, 0xE0 | high, low, 0xF0, 0x00]);
        }
        section(0x02, program, 0, &body)
    }

    fn pids(table: Option<&Pmt>) -> Vec<u16> {
        table.map_or(vec![], |table| {
            table.streams.iter().map(|s| s.pid).collect()
        })
    }

    #[test]
    fn the_first_program_with_media_is_the_one() {
        let mut tables = Tables::default();
        assert!(tables.has(0) && !tables.has(0x20));
        assert!(tables.take(
            0,
            &list(0, &[(0, 0x10), (3, 0x20), (4, 0x21), (5, 0x22)]),
            true
        ));
        assert!(tables.has(0x20) && tables.has(0x21) && !tables.has(0x10));
        // Program 5 comes first, but 3 and 4 are listed before it.
        assert!(tables.take(0x22, &table(5, &[(0x1B, 0x50)]), true));
        assert_eq!(pids(tables.first_alive(|_| true, false)), []);
        assert_eq!(pids(tables.first_alive(|_| true, true)), [0x50]);
        // Program 3 has only timed metadata.
        assert!(tables.take(0x20, &table(3, &[(0x15, 0x30)]), true));
        assert!(tables.take(0x21, &table(4, &[(0x1B, 0x40), (0x0F, 0x41)]), true));
        assert_eq!(pids(tables.first_alive(|_| true, false)), [0x40, 0x41]);
        assert_eq!(pids(tables.program(None)), [0x40, 0x41]);
        assert_eq!(pids(tables.program(Some(5))), [0x50]);
        // Nothing of program 4 is ever there.
        assert_eq!(pids(tables.first_alive(|pid| pid == 0x50, false)), []);
        assert_eq!(pids(tables.first_alive(|pid| pid == 0x50, true)), [0x50]);
    }

    #[test]
    fn a_long_list_comes_in_parts_and_a_new_one_replaces_it() {
        let mut tables = Tables::default();
        tables.take(0, &list(0, &[(1, 0x20)]), true);
        tables.take(0, &list(1, &[(2, 0x21)]), true);
        tables.take(0x20, &table(1, &[(0x1B, 0x40)]), true);
        assert!(tables.has(0x20) && tables.has(0x21));
        // The same again changes nothing, another one does.
        tables.take(0, &list(0, &[(1, 0x20)]), true);
        assert_eq!(pids(tables.program(None)), [0x40]);
        tables.take(0, &list(0, &[(7, 0x20)]), true);
        assert_eq!(pids(tables.program(None)), []);
        assert!(!tables.has(0x21));
    }

    #[test]
    fn a_damaged_table_is_passed_over() {
        let mut tables = Tables::default();
        tables.take(0, &list(0, &[(1, 0x20)]), true);
        tables.take(0x20, &table(1, &[(0x1B, 0x40)]), true);
        let mut bad = table(1, &[(0x1B, 0x44)]);
        bad[12] ^= 1;
        assert!(!tables.take(0x20, &bad, true));
        assert!(!tables.take(0x20, &[0xFF; 184], true));
        assert_eq!(pids(tables.program(None)), [0x40]);
    }

    #[test]
    fn encrypted_streams_are_known_by_their_type() {
        let mut tables = Tables::default();
        tables.take(0, &list(0, &[(1, 0x20)]), true);
        tables.take(
            0x20,
            &table(1, &[(0xDB, 0x40), (0xCF, 0x41), (0x0F, 0x42)]),
            true,
        );
        let table = tables.program(None).expect("it has media");
        let encrypted: Vec<bool> = table.streams.iter().map(is_encrypted).collect();
        assert_eq!(encrypted, [true, true, false]);
    }
}
