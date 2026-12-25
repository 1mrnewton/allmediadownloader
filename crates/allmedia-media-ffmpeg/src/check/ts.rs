//! MPEG-TS packets, as far as three questions need them: is this MPEG-TS, is
//! it encrypted, is something missing in the middle.
//!
//! ffmpeg drops what it cannot read, scrambled packets and holes alike, and
//! goes on after it without a word. So every packet's header is looked at,
//! not only the first few.

use std::{
    collections::BTreeMap,
    io::{Read, Seek},
};

use super::{Bytes, Fault, SCRAP, crc::crc};

const PACKET: usize = 188;
const SYNC: u8 = 0x47;

/// How far apart packets are: as they are, with a time before each as on
/// Blu-ray discs, and with check bytes after each.
const STEPS: [usize; 3] = [PACKET, 192, 204];

/// How many packets in a row prove that they are packets.
const PROOF: usize = 5;

/// Where the packets start, or `None` when this is not MPEG-TS. A few bytes
/// of something else may come first.
pub(super) fn start(head: &[u8]) -> Option<usize> {
    find(head, PACKET).map(|(at, _)| at)
}

/// Where packets start among the first `within` bytes, and how far apart
/// they are.
fn find(bytes: &[u8], within: usize) -> Option<(usize, usize)> {
    let all = |at: usize, step: usize| {
        let packets = bytes[at..].chunks(step);
        // A short piece may hold no more than two, and any text can have the
        // same letter in two places. There the last one has to be whole.
        let left = (bytes.len() - at) % step;
        let proven = packets.len() >= PROOF || packets.len() >= 2 && [0, PACKET].contains(&left);
        proven && packets.take(PROOF).all(|packet| packet[0] == SYNC)
    };
    (0..bytes.len().min(within))
        .filter(|at| bytes[*at] == SYNC)
        .find_map(|at| {
            let step = STEPS.into_iter().find(|step| all(at, *step))?;
            Some((at, step))
        })
}

/// What the packets so far have said. The pieces of a stream share one: not
/// every piece says again which streams there are.
#[derive(Debug, Default)]
pub(super) struct Stream {
    /// The tables that say what is in the stream, by the number their
    /// packets have: the list of programmes, and each programme's own.
    tables: BTreeMap<u16, Table>,
}

/// A table as it arrives. One with many tracks, or with much to say about
/// them, takes more than a packet.
#[derive(Debug, Default)]
struct Table {
    /// What there is of it.
    bytes: Vec<u8>,
    /// The number of the last packet, which goes round from 0 to 15.
    count: Option<u8>,
    /// Whether some of it may be missing or wrong. Then its checksum says
    /// whether it counts.
    doubtful: bool,
}

/// Goes through a file, or a piece of a stream, packet by packet.
///
/// A recording ends wherever the recorder did, in the middle of a packet as
/// well. A `piece` is whole packets.
pub(super) fn look(
    bytes: &mut Bytes<'_, impl Read + Seek>,
    stream: &mut Stream,
    piece: bool,
) -> Result<(), Fault> {
    let scrap = usize::try_from(SCRAP).unwrap_or(usize::MAX);
    let (mut at, mut step) = (0, 0);
    while at < bytes.len() {
        let packet = bytes.at(at, PACKET)?;
        if step > 0 && packet.first() == Some(&SYNC) {
            match packet.first_chunk() {
                Some(packet) => {
                    if let Some(mark) = stream.protection(packet) {
                        return Err(Fault::Protected(mark.into()));
                    }
                }
                None if piece => return Err(Fault::CutShort),
                None => {}
            }
            at += step as u64;
            continue;
        }
        // A recording may have lost some bytes somewhere, or have a few too
        // many at its end. More than that is a hole.
        let Some((skip, found)) = find(bytes.at(at, scrap + PROOF * STEPS[2])?, scrap) else {
            if step > 0 && bytes.len() - at <= SCRAP {
                break;
            }
            return Err(Fault::Damaged(at));
        };
        at += skip as u64;
        step = found;
    }
    Ok(())
}

impl Stream {
    /// How a packet says that the stream is encrypted, if it does.
    ///
    /// Broadcast scrambling is marked in every packet. HLS sample encryption
    /// leaves the packets alone and has stream types of its own.
    fn protection(&mut self, packet: &[u8; PACKET]) -> Option<&'static str> {
        let pid = u16::from_be_bytes([packet[1] & 0x1f, packet[2]]);
        // Unless whoever received it marked it as damaged.
        if pid != 0x1fff && packet[3] & 0xc0 != 0 && !is_damaged(packet) {
            return Some("scrambled");
        }
        let table = match pid {
            0 => self.tables.entry(0).or_default(),
            _ => self.tables.get_mut(&pid)?,
        };
        let mut encrypted = false;
        let mut programmes = Vec::new();
        table.push(packet, |section| match section.first() {
            Some(&PROGRAMMES) if pid == 0 => programmes.extend(tables_of(section)),
            Some(&PROGRAMME) if pid != 0 => {
                encrypted |= stream_types(section).any(is_encrypted);
            }
            _ => {}
        });
        for pid in programmes {
            self.tables.entry(pid).or_default();
        }
        encrypted.then_some("SAMPLE-AES")
    }
}

/// What the list of programmes and a programme's own table begin with.
const PROGRAMMES: u8 = 0;
const PROGRAMME: u8 = 2;

/// Fills the rest of a packet behind a table.
const FILLING: u8 = 0xff;

impl Table {
    /// Takes the next packet and hands over each table that is complete with
    /// it. ffmpeg puts them together by the same rules, and one that it can
    /// read has to be read here.
    fn push(&mut self, packet: &[u8; PACKET], mut each: impl FnMut(&[u8])) {
        let (has_extra, has_payload) = (packet[3] & 0x20 != 0, packet[3] & 0x10 != 0);
        if !has_extra && !has_payload {
            return;
        }
        let count = packet[3] & 0x0f;
        let before = self.count.replace(count);
        if !has_payload {
            return;
        }
        let extra = has_extra.then_some(usize::from(packet[4]));
        let starts_over = extra.is_some_and(|len| len > 0 && packet[5] & 0x80 != 0);
        let follows = starts_over || before.is_none_or(|before| (before + 1) & 0x0f == count);
        let payload = packet
            .get(extra.map_or(4, |len| 5 + len)..)
            .unwrap_or_default();

        let (rest, start) = if packet[1] & 0x40 != 0 {
            // The first byte says how much of the table before this one is
            // still to come.
            let Some((&rest, payload)) = payload.split_first() else {
                return;
            };
            let Some((rest, start)) = payload.split_at_checked(rest.into()) else {
                return;
            };
            (rest, Some(start))
        } else {
            (payload, None)
        };
        // A packet may be sent twice. One that is out of order for any other
        // reason leaves a gap.
        if follows && !self.bytes.is_empty() {
            self.doubtful |= is_damaged(packet);
            self.bytes.extend_from_slice(rest);
            self.hand_over(&mut each);
        } else if before != Some(count) {
            self.doubtful = true;
        }
        if let Some(start) = start.filter(|start| !start.is_empty()) {
            self.bytes.clear();
            self.bytes.extend_from_slice(start);
            self.doubtful = is_damaged(packet);
            self.hand_over(&mut each);
        }
    }

    fn hand_over(&mut self, each: &mut impl FnMut(&[u8])) {
        while let Some(len) = section_length(&self.bytes) {
            let Some(section) = self.bytes.get(..len) else {
                return;
            };
            if !self.doubtful || crc(u32::MAX, section) == 0 {
                each(section);
            }
            self.bytes.drain(..len);
        }
        if self.bytes.first() == Some(&FILLING) {
            self.bytes.clear();
        }
    }
}

fn is_damaged(packet: &[u8; PACKET]) -> bool {
    packet[1] & 0x80 != 0
}

fn is_encrypted(stream_type: u8) -> bool {
    // H.264, AAC, AC-3 and E-AC-3 with encrypted samples.
    matches!(stream_type, 0xdb | 0xcf | 0xc1 | 0xc2)
}

/// How long the table is that starts here, when there is one and enough of
/// it to tell.
fn section_length(bytes: &[u8]) -> Option<usize> {
    let [id, high, low, ..] = *bytes else {
        return None;
    };
    (id != FILLING).then(|| 3 + usize::from(u16::from_be_bytes([high & 0x0f, low])))
}

/// A table's bytes after its fixed header and before its checksum.
fn body(section: &[u8], header: usize) -> &[u8] {
    let end = section.len().saturating_sub(4);
    section.get(header..end).unwrap_or(&[])
}

/// Where the list of programmes says each programme's own table is.
fn tables_of(section: &[u8]) -> impl Iterator<Item = u16> {
    let (entries, _) = body(section, 8).as_chunks::<4>();
    entries
        .iter()
        .filter(|entry| entry[..2] != [0, 0])
        .map(|entry| u16::from_be_bytes([entry[2] & 0x1f, entry[3]]))
}

/// The stream types in a programme's table.
fn stream_types(section: &[u8]) -> impl Iterator<Item = u8> {
    let entries = body(section, 10);
    let skip = section.get(10..12).map_or(0, |bytes| {
        usize::from(u16::from_be_bytes([bytes[0] & 0x0f, bytes[1]]))
    });
    let mut rest = entries.get(2 + skip..).unwrap_or(&[]);
    std::iter::from_fn(move || {
        let entry = rest.get(..5)?;
        let info = usize::from(u16::from_be_bytes([entry[3] & 0x0f, entry[4]]));
        rest = rest.get(5 + info..).unwrap_or(&[]);
        Some(entry[0])
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::{super::bytes::tests::bytes, *};

    fn packet(pid: u16, first: bool, payload: &[u8]) -> Vec<u8> {
        let [high, low] = pid.to_be_bytes();
        let mut out = vec![SYNC, high | if first { 0x40 } else { 0 }, low, 0x10];
        out.extend_from_slice(payload);
        out.resize(PACKET, 0xff);
        out
    }

    fn table(id: u8, header: &[u8], entries: &[u8]) -> Vec<u8> {
        let len = u16::try_from(header.len() + entries.len() + 4).expect("small");
        let [high, low] = len.to_be_bytes();
        let mut out = vec![0, id, 0xb0 | high, low];
        out.extend_from_slice(header);
        out.extend_from_slice(entries);
        out.extend(crc(u32::MAX, &out[1..]).to_be_bytes());
        out
    }

    /// A stream with one programme of these stream types.
    pub(crate) fn stream(types: &[u8]) -> Vec<u8> {
        let mut out = packet(0, true, &table(0, &[0, 1, 0xc1, 0, 0], &[0, 1, 0xe1, 0]));
        let entries: Vec<u8> = types
            .iter()
            .flat_map(|t| [*t, 0xe1, 1, 0xf0, 2, 9, 9])
            .collect();
        let header = [0, 1, 0xc1, 0, 0, 0xe1, 1, 0xf0, 3, 7, 7, 7];
        out.extend(packet(0x100, true, &table(2, &header, &entries)));
        for _ in 0..6 {
            out.extend(packet(0x101, false, &[1; 184]));
        }
        out
    }

    /// A programme's table with this much said about the programme before
    /// its streams are listed, in as many packets as that takes.
    fn long_table(types: &[u8], about: usize) -> Vec<Vec<u8>> {
        let entries: Vec<u8> = types.iter().flat_map(|t| [*t, 0xe1, 1, 0xf0, 0]).collect();
        let [high, low] = u16::try_from(about).expect("small").to_be_bytes();
        let mut header = vec![0, 1, 0xc1, 0, 0, 0xe1, 1, 0xf0 | high, low];
        header.resize(header.len() + about, 7);
        table(PROGRAMME, &header, &entries)
            .chunks(PACKET - 4)
            .enumerate()
            .map(|(n, part)| {
                let mut packet = packet(0x100, n == 0, part);
                packet[3] |= u8::try_from(n % 16).expect("small");
                packet
            })
            .collect()
    }

    /// The list of programmes, and then these packets.
    fn with(packets: &[Vec<u8>]) -> Vec<u8> {
        [&stream(&[])[..PACKET], &packets.concat()].concat()
    }

    #[test]
    fn a_table_longer_than_a_packet() {
        for about in (100..400).chain([1000]) {
            assert!(look_at(&with(&long_table(&[0x1b, 0x0f], about))).is_ok());
            for types in [[0xdb, 0xcf], [0x1b, 0xcf]] {
                let packets = long_table(&types, about);
                assert_eq!(packets.len(), (27 + about).div_ceil(184), "{about}");
                protected(&with(&packets), "SAMPLE-AES");
                // Each of them sent twice.
                let twice: Vec<Vec<u8>> = packets
                    .iter()
                    .flat_map(|packet| [packet.clone(), packet.clone()])
                    .collect();
                protected(&with(&twice), "SAMPLE-AES");
            }
        }
    }

    #[test]
    fn a_table_over_two_pieces() {
        let packets = long_table(&[0xdb], 300);
        let mut seen = Stream::default();
        let first = with(&packets[..1]);
        look(&mut bytes(&first), &mut seen, true).expect("nothing yet");
        let found = look(&mut bytes(&packets[1]), &mut seen, true);
        assert!(
            matches!(found, Err(Fault::Damaged(0))),
            "one packet proves nothing"
        );
        let rest = [&packets[1][..], &stream(&[])[..PACKET]].concat();
        let found = look(&mut bytes(&rest), &mut seen, true);
        assert!(matches!(found, Err(Fault::Protected(_))), "{found:?}");
    }

    #[test]
    fn one_table_right_behind_another() {
        // Something else first, and the programme's table in the middle of
        // what is left of the second packet.
        let other = table(0x40, &[9; 200], &[]);
        let ours = table(
            PROGRAMME,
            &[0, 1, 0xc1, 0, 0, 0xe1, 1, 0xf0, 0],
            &[0xdb, 0xe1, 1, 0xf0, 0],
        );
        let both = [&other[..], &ours[1..]].concat();
        let (first, second) = both.split_at(PACKET - 4);
        let mut second = packet(0x100, false, second);
        second[3] |= 1;
        protected(
            &with(&[packet(0x100, true, first), second.clone()]),
            "SAMPLE-AES",
        );
        // The same, with the place where it starts given.
        let left = other.len() - (PACKET - 4);
        let rest = u8::try_from(left).expect("small");
        let pointed = [&[rest][..], &both[PACKET - 4..]].concat();
        let mut second = packet(0x100, true, &pointed);
        second[3] |= 1;
        protected(&with(&[packet(0x100, true, first), second]), "SAMPLE-AES");
    }

    #[test]
    fn a_table_with_a_gap_says_nothing() {
        // Behind the gap, what was said about the programme can look like
        // the type of a stream.
        let mut packets = long_table(&[0x1b; 80], 100);
        assert_eq!(packets.len(), 3);
        packets[2][4..].fill(0xdb);
        packets.remove(1);
        assert!(look_at(&with(&packets)).is_ok());

        // Something that is not part of it between two parts is no gap, and
        // neither is a packet that is marked as damaged and is not.
        let mut packets = long_table(&[0xdb], 300);
        let mut stray = packet(0x100, false, &[1; 184]);
        stray[3] |= 9;
        packets[1][3] = 0x10 | 10;
        packets[1][1] |= 0x80;
        packets.insert(1, stray);
        protected(&with(&packets), "SAMPLE-AES");
        packets[2][100] ^= 1;
        assert!(look_at(&with(&packets)).is_ok());
    }

    #[test]
    fn packets_are_found() {
        let clear = stream(&[0x1b, 0x0f]);
        assert_eq!(start(&clear), Some(0));
        assert_eq!(start(&clear[..PACKET * 2]), Some(0));
        let mut late = b"junk".to_vec();
        late.extend(&clear);
        assert_eq!(start(&late), Some(4));
        assert_eq!(start(&[0; 1000]), None);
        assert_eq!(start(&[SYNC]), None);
        assert_eq!(start(b""), None);
        assert_eq!(start(b"GIF89a, which begins with the same letter"), None);
        // Two letters at the distance of two packets.
        for len in [200, 376, 385, 600] {
            let mut text = vec![b'a'; len];
            (text[10], text[198]) = (SYNC, SYNC);
            assert_eq!(start(&text), None, "{len}");
        }
    }

    fn look_at(file: &[u8]) -> Result<(), Fault> {
        look(&mut bytes(file), &mut Stream::default(), false)
    }

    #[track_caller]
    fn protected(file: &[u8], by: &str) {
        match look_at(file) {
            Err(Fault::Protected(mark)) => assert_eq!(mark, by),
            other => panic!("not protected: {other:?}"),
        }
    }

    /// Packets with something before or after each.
    fn spread(packets: &[u8], before: usize, after: usize) -> Vec<u8> {
        packets
            .chunks(PACKET)
            .flat_map(|packet| [&vec![9; before][..], packet, &vec![9; after]].concat())
            .collect()
    }

    #[test]
    fn a_clear_stream_is_clear() {
        assert!(look_at(&stream(&[0x1b, 0x0f, 0x15])).is_ok());
        assert!(look_at(&stream(&[])).is_ok());
        assert!(look_at(b"").is_ok());
    }

    #[test]
    fn encrypted_streams_are_noticed() {
        protected(&stream(&[0x1b, 0xcf]), "SAMPLE-AES");
        protected(&stream(&[0xdb]), "SAMPLE-AES");
        let mut scrambled = stream(&[0x1b]);
        scrambled[4 * PACKET + 3] |= 0x80;
        protected(&scrambled, "scrambled");
        // A packet that arrived damaged says nothing about the stream.
        scrambled[4 * PACKET + 1] |= 0x80;
        assert!(look_at(&scrambled).is_ok());
    }

    #[test]
    fn protection_that_starts_late_is_noticed() {
        let mut long = stream(&[0x1b]);
        for _ in 0..4000 {
            long.extend(packet(0x101, false, &[1; 184]));
        }
        assert!(look_at(&long).is_ok());
        let mut scrambled = long.clone();
        scrambled[3900 * PACKET + 3] |= 0xc0;
        protected(&scrambled, "scrambled");
        long.extend(stream(&[0xdb]));
        protected(&long, "SAMPLE-AES");
    }

    #[test]
    fn a_later_piece_need_not_say_which_streams_there_are() {
        let mut seen = Stream::default();
        look(&mut bytes(&stream(&[0x1b])), &mut seen, true).expect("clear");
        // The programme's own table, and not the list of programmes.
        let later = &stream(&[0xdb])[PACKET..];
        assert!(look_at(later).is_ok(), "nothing says what that packet is");
        assert!(matches!(
            look(&mut bytes(later), &mut seen, true),
            Err(Fault::Protected(_))
        ));
    }

    #[test]
    fn packets_with_something_between_them() {
        for (before, after) in [(4, 0), (0, 16)] {
            let clear = spread(&stream(&[0x1b]), before, after);
            assert_eq!(start(&clear), Some(before));
            assert!(look_at(&clear).is_ok());
            let encrypted = spread(&stream(&[0xdb]), before, after);
            protected(&encrypted, "SAMPLE-AES");
        }
    }

    #[test]
    fn holes_and_scraps() {
        let mut long = Vec::new();
        for _ in 0..100 {
            long.extend(stream(&[0x1b]));
        }
        // Some bytes lost, some too many, a packet that is cut off.
        let lost = [&long[..5000], &long[5100..]].concat();
        assert!(look_at(&lost).is_ok());
        let more = [&long[..5000], &[0; 700][..], &long[5000..]].concat();
        assert!(look_at(&more).is_ok());
        assert!(look_at(&long[..long.len() - 50]).is_ok());
        let tail = [&long[..], &[7; 128]].concat();
        assert!(look_at(&tail).is_ok());

        let whole = 188 * 200;
        let mut hole = long.clone();
        hole[whole..whole + 20_000].fill(0);
        let blank_end = [&long[..], &[0; 5000]].concat();
        for (file, at) in [(&hole, whole), (&blank_end, long.len())] {
            match look_at(file) {
                Err(Fault::Damaged(found)) => assert_eq!(found, at as u64),
                other => panic!("not noticed: {other:?}"),
            }
        }
    }

    #[test]
    fn a_piece_is_whole_packets() {
        let whole = stream(&[0x1b]).repeat(4);
        let piece = |piece: &[u8]| look(&mut bytes(piece), &mut Stream::default(), true);
        for cut in 0..2 * PACKET {
            let part = &whole[..whole.len() - cut];
            let found = piece(part);
            match cut % PACKET {
                0 => assert!(found.is_ok(), "{cut}: {found:?}"),
                _ => assert!(matches!(found, Err(Fault::CutShort)), "{cut}: {found:?}"),
            }
            assert!(look_at(part).is_ok(), "{cut}");
        }
        assert!(piece(&[&whole[..], &[7; 128]].concat()).is_ok());
        for (before, after) in [(4, 0), (0, 16)] {
            assert!(piece(&spread(&whole, before, after)).is_ok());
        }
    }

    #[test]
    fn what_is_no_packets_at_all() {
        let noise: Vec<u8> = (0..50_000_u32).map(|n| ((n * n) >> 7) as u8).collect();
        for file in [
            &noise[..],
            b"Not Found",
            b"{\"error\":\"token expired\"}",
            &[0; 5000],
            &[SYNC],
        ] {
            assert!(matches!(look_at(file), Err(Fault::Damaged(0))), "{file:?}");
        }
    }

    #[test]
    fn nonsense_does_no_harm() {
        let mut file = stream(&[0x1b, 0x0f]);
        for at in 0..2 * PACKET {
            let was = file[at];
            for value in [0, 0x30, 0x7f, 0xff] {
                file[at] = value;
                let _ = look_at(&file);
            }
            file[at] = was;
        }
    }
}
