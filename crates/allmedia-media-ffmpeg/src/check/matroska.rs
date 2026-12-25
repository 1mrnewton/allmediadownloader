//! Matroska and WebM, as far as three questions need them: is the file
//! whole, is it encrypted, is something missing in the middle.
//!
//! ffmpeg looks for the next place it can read on from when it comes upon
//! something it does not know, and calls what it found a success. So the
//! whole outline is gone through here, down to the blocks that hold the
//! media. Each says how long it is, so the media itself is not read.

use std::io::{Read, Seek};

use super::{Bytes, Fault};

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const CLUSTER: u32 = 0x1F43_B675;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const CONTENT_ENCODINGS: u32 = 0x6D80;
const CONTENT_ENCODING: u32 = 0x6240;
const CONTENT_ENCRYPTION: u32 = 0x5035;

/// A checksum and filling, which may be anywhere.
const ANYWHERE: [u32; 2] = [0xBF, 0xEC];

/// What a segment holds: clusters and tracks, the list of where things are,
/// what the file is about, the index, chapters, tags and attached files.
const IN_SEGMENT: [u32; 8] = [
    CLUSTER,
    TRACKS,
    0x114D_9B74,
    0x1549_A966,
    0x1C53_BB6B,
    0x1043_A770,
    0x1254_C367,
    0x1941_A469,
];

/// What a cluster holds: its time and place, the length of the one before,
/// silent tracks, and blocks, one by one, in groups and encrypted.
const IN_CLUSTER: [u32; 7] = [0xE7, 0xA7, 0xAB, 0x5854, 0xA3, 0xA0, 0xAF];

/// The longest beginning of an element: its id and its size.
const LONGEST_HEADER: usize = 12;

/// Whether a file that starts like this is Matroska or WebM.
pub(super) fn starts(head: &[u8]) -> bool {
    head.starts_with(&EBML.to_be_bytes())
}

pub(super) fn starts_with_a_cluster(head: &[u8]) -> bool {
    head.starts_with(&CLUSTER.to_be_bytes())
}

/// Goes through a file, or through the pieces of a stream laid end to end.
/// Those may be cut anywhere, and the first may give the length of a file
/// that has parts nobody needed; `in_pieces` allows for that.
pub(super) fn look(bytes: &mut Bytes<'_, impl Read + Seek>, in_pieces: bool) -> Result<(), Fault> {
    let len = bytes.len();
    let mut walk = Walk {
        bytes,
        described: false,
        may_stop: false,
    };
    let mut at = 0;
    while at < len {
        let found = walk.element(at, len)?;
        if at == 0 {
            match &found {
                Some(element) if element.id == EBML => {}
                Some(element) if element.id == CLUSTER => {
                    return Err(Fault::Wrong(
                        "it is a piece of a stream, and the piece that describes the \
                         stream is missing",
                    ));
                }
                _ => return Err(Fault::Damaged(0)),
            }
        }
        at = match found {
            Some(element) if element.id == SEGMENT => {
                if !in_pieces && element.end.is_some_and(|end| end > len) {
                    return Err(Fault::CutShort);
                }
                walk.may_stop = !in_pieces && element.end.is_none();
                let end = element.end.unwrap_or(len).min(len);
                walk.segment(element.body, end, element.end.is_none())?
            }
            // A stream whose first piece gives the length of that piece.
            Some(element) if walk.described && IN_SEGMENT.contains(&element.id) => {
                walk.segment(at, len, true)?
            }
            Some(Element {
                id, end: Some(end), ..
            }) if id == EBML || ANYWHERE.contains(&id) => {
                if end > len {
                    return Err(Fault::CutShort);
                }
                end
            }
            // Something of another program's behind a whole file.
            _ if walk.described && !in_pieces => break,
            _ => return Err(Fault::Damaged(at)),
        };
    }
    if !walk.described {
        return Err(Fault::Wrong(
            "it is not complete: the part that describes its streams is missing",
        ));
    }
    Ok(())
}

struct Walk<'a, 'b, F> {
    bytes: &'a mut Bytes<'b, F>,
    /// Whether the tracks have been seen.
    described: bool,
    /// Whether the end may come in the middle of something. A recording of
    /// a live stream has no length, and ends wherever the recorder did.
    may_stop: bool,
}

impl<F: Read + Seek> Walk<'_, '_, F> {
    /// Goes through a segment up to `end`, and returns where it ended. One
    /// that is `open` never said how long it is: it ends where something
    /// begins that cannot be in it.
    fn segment(&mut self, mut at: u64, end: u64, open: bool) -> Result<u64, Fault> {
        while at < end {
            let Some(element) = self.element(at, end)? else {
                if self.may_stop && self.bytes.len() - at < LONGEST_HEADER as u64 {
                    return Ok(end);
                }
                return Err(Fault::Damaged(at));
            };
            if open && [EBML, SEGMENT].contains(&element.id) {
                return Ok(at);
            }
            if !self.belongs(&element, end, &IN_SEGMENT)? {
                return Err(Fault::Damaged(at));
            }
            if element.id == CLUSTER {
                at = self.cluster(at, &element, end)?;
                continue;
            }
            let next = self.end_of(at, &element, end)?;
            if element.id == TRACKS {
                let path = [TRACK_ENTRY, CONTENT_ENCODINGS, CONTENT_ENCODING];
                self.descend(element.body, next, &path)?;
                self.described = true;
            }
            at = next;
        }
        Ok(end)
    }

    fn cluster(&mut self, start: u64, cluster: &Element, end: u64) -> Result<u64, Fault> {
        let open = cluster.end.is_none();
        let stop = if open {
            end
        } else {
            self.end_of(start, cluster, end)?
        };
        let mut at = cluster.body;
        while at < stop {
            let Some(element) = self.element(at, stop)? else {
                if self.may_stop && self.bytes.len() - at < LONGEST_HEADER as u64 {
                    return Ok(stop);
                }
                return Err(Fault::Damaged(at));
            };
            if open && (IN_SEGMENT.contains(&element.id) || [EBML, SEGMENT].contains(&element.id)) {
                return Ok(at);
            }
            if !self.belongs(&element, stop, &IN_CLUSTER)? {
                return Err(Fault::Damaged(at));
            }
            at = self.end_of(at, &element, stop)?;
        }
        Ok(stop)
    }

    /// Whether an element may be here. Any reader has to go past one it does
    /// not know, so such a one is fine when it leads to one that is known.
    fn belongs(&mut self, element: &Element, end: u64, known: &[u32]) -> Result<bool, Fault> {
        let is_known = |id: u32| known.contains(&id) || ANYWHERE.contains(&id);
        if is_known(element.id) {
            return Ok(true);
        }
        Ok(match element.end {
            Some(next) if next == end => true,
            Some(next) if next < end => self
                .element(next, end)?
                .is_some_and(|next| is_known(next.id) || IN_SEGMENT.contains(&next.id)),
            _ => false,
        })
    }

    /// Where an element ends that has to end before `end`.
    fn end_of(&self, at: u64, element: &Element, end: u64) -> Result<u64, Fault> {
        match element.end {
            Some(next) if next <= end => Ok(next),
            Some(_) if end == self.bytes.len() && self.may_stop => Ok(end),
            Some(_) if end == self.bytes.len() => Err(Fault::CutShort),
            _ => Err(Fault::Damaged(at)),
        }
    }

    fn descend(&mut self, mut at: u64, end: u64, path: &[u32]) -> Result<(), Fault> {
        while let Some(element) = self.element(at, end)? {
            let inner_end = element.end.unwrap_or(end).min(end);
            match path.split_first() {
                Some((next, rest)) if element.id == *next => {
                    self.descend(element.body, inner_end, rest)?;
                }
                None if element.id == CONTENT_ENCRYPTION => {
                    return Err(Fault::Protected("ContentEncryption".into()));
                }
                _ => {}
            }
            at = inner_end;
        }
        Ok(())
    }

    /// The element at `at`, or `None` at the end and where there is none.
    fn element(&mut self, at: u64, end: u64) -> Result<Option<Element>, Fault> {
        let room = usize::try_from(end.saturating_sub(at)).unwrap_or(usize::MAX);
        let header = self.bytes.at(at, room.min(LONGEST_HEADER))?;
        Ok(element(at, header))
    }
}

struct Element {
    id: u32,
    body: u64,
    /// `None` for a size that was not known when it was written.
    end: Option<u64>,
}

/// Reads an id of up to four bytes and a size of up to eight.
fn element(at: u64, header: &[u8]) -> Option<Element> {
    let id_len = length(header).filter(|len| *len <= 4)?;
    let size_len = length(header.get(id_len..)?)?;
    let (id, size) = (
        header.get(..id_len)?,
        header.get(id_len..id_len + size_len)?,
    );
    let id = id.iter().fold(0, |id, byte| (id << 8) | u32::from(*byte));
    // The size's first set bit is its length, not part of the number.
    let all_ones = (1u64 << (7 * size_len)) - 1;
    let size = size
        .iter()
        .fold(0, |size, byte| (size << 8) | u64::from(*byte))
        & all_ones;
    let body = at + (id_len + size_len) as u64;
    Some(Element {
        id,
        body,
        end: (size != all_ones).then(|| body.saturating_add(size)),
    })
}

/// How many bytes a number takes, from its first byte.
fn length(bytes: &[u8]) -> Option<usize> {
    let zeros = bytes.first()?.leading_zeros() as usize;
    (zeros < 8).then_some(zeros + 1)
}

#[cfg(test)]
pub(super) mod tests {
    use super::{super::bytes::tests::bytes, *};

    pub(crate) fn elem(id: u32, body: &[u8]) -> Vec<u8> {
        let id = id.to_be_bytes();
        let skip = id.iter().take_while(|byte| **byte == 0).count();
        let mut out = id[skip..].to_vec();
        out.extend((0x0100_0000_0000_0000u64 | body.len() as u64).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    pub(crate) fn file(track: &[u8]) -> Vec<u8> {
        let mut segment = elem(0x114D_9B74, &[0; 20]);
        segment.extend(elem(0x1549_A966, &[0; 30]));
        let mut entries = elem(TRACK_ENTRY, &elem(0xD7, &[1]));
        entries.extend(elem(TRACK_ENTRY, track));
        segment.extend(elem(TRACKS, &entries));
        segment.extend(cluster(1));
        let mut out = elem(EBML, &[0; 10]);
        out.extend(elem(SEGMENT, &segment));
        out
    }

    /// A cluster with some blocks of 480 bytes.
    pub(crate) fn cluster(blocks: usize) -> Vec<u8> {
        let mut body = elem(0xE7, &[0]);
        for _ in 0..blocks {
            body.extend(elem(0xA3, &[5; 480]));
        }
        elem(CLUSTER, &body)
    }

    /// The same file as if it had been written live: its segment has no size.
    pub(crate) fn live(mut file: Vec<u8>) -> Vec<u8> {
        let at = elem(EBML, &[0; 10]).len() + 4;
        file[at..at + 8].copy_from_slice(&0x01ff_ffff_ffff_ffffu64.to_be_bytes());
        file
    }

    pub(crate) fn encrypted() -> Vec<u8> {
        let encryption = elem(CONTENT_ENCRYPTION, &elem(0x47E1, &[5]));
        let mut encoding = elem(0x5033, &[1]);
        encoding.extend(encryption);
        file(&elem(CONTENT_ENCODINGS, &elem(CONTENT_ENCODING, &encoding)))
    }

    fn look_at(file: &[u8]) -> Result<(), Fault> {
        look(&mut bytes(file), false)
    }

    fn in_pieces(file: &[u8]) -> Result<(), Fault> {
        look(&mut bytes(file), true)
    }

    #[test]
    fn a_whole_file() {
        let bytes = file(&elem(0xD7, &[2]));
        assert!(starts(&bytes));
        assert!(look_at(&bytes).is_ok());
    }

    #[test]
    fn a_file_that_ends_early() {
        let bytes = file(&elem(0xD7, &[2]));
        assert!(matches!(
            look_at(&bytes[..bytes.len() - 1]),
            Err(Fault::CutShort)
        ));
    }

    #[test]
    fn a_live_file_has_no_size() {
        let whole = live(file(&elem(0xD7, &[2])));
        assert!(look_at(&whole).is_ok());
        for less in [1, 100, 480, 495, 505] {
            let cut = &whole[..whole.len() - less];
            assert!(look_at(cut).is_ok(), "{less}");
            // A stream has an end, and its last piece is all there.
            assert!(in_pieces(cut).is_err(), "{less}");
        }
        let encrypted = live(encrypted());
        assert!(matches!(look_at(&encrypted), Err(Fault::Protected(_))));
    }

    #[test]
    fn holes_and_strangers() {
        let start = live(file(&elem(0xD7, &[2])));
        let strange = elem(0x4DBB, &[1; 30]);
        let blank = elem(0xEC, &[0; 3000]);
        let sound = [&start[..], &cluster(3), &strange, &blank, &cluster(20)].concat();
        assert!(look_at(&sound).is_ok());
        assert!(in_pieces(&sound).is_ok());

        // Between two clusters, and inside one.
        for (at, end) in [(start.len(), start.len() + 1500), (3500, 8000)] {
            let mut hole = [&start[..], &cluster(50)].concat();
            hole[at..end].fill(0);
            let found = look_at(&hole);
            assert!(matches!(found, Err(Fault::Damaged(_))), "{at}: {found:?}");
        }
        for junk in [
            &b"{\"error\":\"token expired\"}"[..],
            &[0; 40],
            &[0xa5; 700],
        ] {
            let file = [&start[..], junk, &cluster(3)].concat();
            let at = start.len() as u64;
            for found in [look_at(&file), in_pieces(&file)] {
                assert!(
                    matches!(found, Err(Fault::Damaged(place)) if place == at),
                    "{found:?}"
                );
            }
        }
    }

    #[test]
    fn something_behind_a_whole_file() {
        let whole = file(&[]);
        let tagged = [&whole[..], b"TAG of some other program"].concat();
        assert!(look_at(&tagged).is_ok());
        let found = in_pieces(&tagged);
        assert!(matches!(found, Err(Fault::Damaged(at)) if at == whole.len() as u64));
    }

    #[test]
    fn a_stream_in_pieces() {
        let first = file(&[]);
        // The first gives its own length, the next are clusters.
        let clusters = [&first[..], &cluster(2), &cluster(2)].concat();
        assert!(in_pieces(&clusters).is_ok());
        // Each is a file of its own.
        assert!(in_pieces(&first.repeat(3)).is_ok());
        assert!(in_pieces(&live(first.clone()).repeat(3)).is_ok());
        // The first gives the length of a file with an index nobody took.
        let mut longer = first.clone();
        let at = elem(EBML, &[0; 10]).len() + 4;
        longer[at..at + 8].copy_from_slice(&0x0100_0000_00ff_ffffu64.to_be_bytes());
        assert!(in_pieces(&longer).is_ok());
        assert!(matches!(look_at(&longer), Err(Fault::CutShort)));

        let found = in_pieces(&cluster(2));
        assert!(matches!(found, Err(Fault::Wrong(_))), "{found:?}");
    }

    #[test]
    fn an_encrypted_track() {
        assert!(matches!(look_at(&encrypted()), Err(Fault::Protected(_))));
        // Compressed headers are an encoding too, and no encryption.
        let compressed = elem(CONTENT_ENCODING, &elem(0x5034, &elem(0x4254, &[3])));
        assert!(look_at(&file(&elem(CONTENT_ENCODINGS, &compressed))).is_ok());
    }

    #[test]
    fn nonsense_ends_the_look() {
        for file in [&[][..], &[0; 40], &EBML.to_be_bytes()] {
            assert!(look_at(file).is_err(), "{file:?}");
        }
        let mut bytes = file(&[]);
        for at in 0..bytes.len().min(150) {
            let was = bytes[at];
            for value in [0, 0x40, 0xff] {
                bytes[at] = value;
                let _ = look_at(&bytes);
            }
            bytes[at] = was;
        }
    }
}
