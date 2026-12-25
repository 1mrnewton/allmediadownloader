//! Matroska and WebM, as far as two questions need them: is the file whole,
//! is it encrypted.

use std::io::{self, Read, Seek, SeekFrom};

use super::Fault;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const CLUSTER: u32 = 0x1F43_B675;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const CONTENT_ENCODINGS: u32 = 0x6D80;
const CONTENT_ENCODING: u32 = 0x6240;
const CONTENT_ENCRYPTION: u32 = 0x5035;

/// Whether a file that starts like this is Matroska or WebM.
pub(super) fn starts(head: &[u8]) -> bool {
    head.starts_with(&EBML.to_be_bytes())
}

/// Looks at the file's outline and its list of tracks.
pub(super) fn look(file: &mut (impl Read + Seek), len: u64) -> Result<(), Fault> {
    let mut at = 0;
    while let Some(element) = element(file, at, len)? {
        if element.id == SEGMENT {
            if element.end.is_some_and(|end| end > len) {
                return Err(Fault::CutShort);
            }
            let end = element.end.unwrap_or(len);
            return tracks(file, element.body, end);
        }
        let Some(end) = element.end else { break };
        at = end;
    }
    Ok(())
}

/// The tracks come before the first cluster in every file that can be
/// played while it downloads.
fn tracks(file: &mut (impl Read + Seek), mut at: u64, end: u64) -> Result<(), Fault> {
    while let Some(element) = element(file, at, end)? {
        match element.id {
            CLUSTER => break,
            TRACKS => {
                let path = [TRACK_ENTRY, CONTENT_ENCODINGS, CONTENT_ENCODING];
                descend(file, element.body, element.end.unwrap_or(end), &path)?;
            }
            _ => {}
        }
        let Some(end) = element.end else { break };
        at = end;
    }
    Ok(())
}

fn descend(
    file: &mut (impl Read + Seek),
    mut at: u64,
    end: u64,
    path: &[u32],
) -> Result<(), Fault> {
    while let Some(element) = element(file, at, end)? {
        let inner_end = element.end.unwrap_or(end).min(end);
        match path.split_first() {
            Some((next, rest)) if element.id == *next => {
                descend(file, element.body, inner_end, rest)?;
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

struct Element {
    id: u32,
    body: u64,
    /// `None` for a size that was not known when it was written.
    end: Option<u64>,
}

/// The element at `at`, or `None` at the end and where there is none.
fn element(file: &mut (impl Read + Seek), at: u64, limit: u64) -> io::Result<Option<Element>> {
    if at >= limit {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(at))?;
    // An id of up to four bytes and a size of up to eight.
    let mut bytes = Vec::with_capacity(12);
    file.by_ref()
        .take((limit - at).min(12))
        .read_to_end(&mut bytes)?;
    let Some(id_len) = length(&bytes).filter(|len| *len <= 4) else {
        return Ok(None);
    };
    let Some(size_len) = bytes.get(id_len..).and_then(length) else {
        return Ok(None);
    };
    let (Some(id), Some(size)) = (bytes.get(..id_len), bytes.get(id_len..id_len + size_len)) else {
        return Ok(None);
    };
    let id = id.iter().fold(0, |id, byte| (id << 8) | u32::from(*byte));
    // The size's first set bit is its length, not part of the number.
    let all_ones = (1u64 << (7 * size_len)) - 1;
    let size = size
        .iter()
        .fold(0, |size, byte| (size << 8) | u64::from(*byte))
        & all_ones;
    let body = at + (id_len + size_len) as u64;
    Ok(Some(Element {
        id,
        body,
        end: (size != all_ones).then(|| body.saturating_add(size)),
    }))
}

/// How many bytes a number takes, from its first byte.
fn length(bytes: &[u8]) -> Option<usize> {
    let zeros = bytes.first()?.leading_zeros() as usize;
    (zeros < 8).then_some(zeros + 1)
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::Cursor;

    use super::*;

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
        segment.extend(elem(CLUSTER, &[5; 500]));
        let mut out = elem(EBML, &[0; 10]);
        out.extend(elem(SEGMENT, &segment));
        out
    }

    pub(crate) fn encrypted() -> Vec<u8> {
        let encryption = elem(CONTENT_ENCRYPTION, &elem(0x47E1, &[5]));
        let mut encoding = elem(0x5033, &[1]);
        encoding.extend(encryption);
        file(&elem(CONTENT_ENCODINGS, &elem(CONTENT_ENCODING, &encoding)))
    }

    fn look_at(bytes: &[u8]) -> Result<(), Fault> {
        look(&mut Cursor::new(bytes), bytes.len() as u64)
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
        let whole = file(&elem(0xD7, &[2]));
        let at = elem(EBML, &[0; 10]).len() + 4;
        let mut live = whole.clone();
        live[at..at + 8].copy_from_slice(&0x01ff_ffff_ffff_ffffu64.to_be_bytes());
        assert!(look_at(&live).is_ok());
        assert!(look_at(&live[..live.len() - 100]).is_ok());

        let mut live = encrypted();
        live[at..at + 8].copy_from_slice(&0x01ff_ffff_ffff_ffffu64.to_be_bytes());
        assert!(matches!(look_at(&live), Err(Fault::Protected(_))));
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
        assert!(look_at(&[]).is_ok());
        assert!(look_at(&[0; 40]).is_ok());
        assert!(look_at(&EBML.to_be_bytes()).is_ok());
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
