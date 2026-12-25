//! Windows Media (ASF), as far as one question needs it: is it protected.
//! ffmpeg warns that such a stream is, and copies it all the same.

use std::io::{Read, Seek};

use super::{Bytes, Fault};

const HEADER: [u8; 16] = [
    0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0x00, 0xaa, 0x00, 0x62, 0xce, 0x6c,
];

/// The objects that say how to get at the key, of the first versions and of
/// later ones.
const PROTECTED: [[u8; 16]; 2] = [
    [
        0xfb, 0xb3, 0x11, 0x22, 0x23, 0xbd, 0xd2, 0x11, 0xb4, 0xb7, 0x00, 0xa0, 0xc9, 0x55, 0xfc,
        0x6e,
    ],
    [
        0x14, 0xe6, 0x8a, 0x29, 0x22, 0x26, 0x17, 0x4c, 0xb9, 0x35, 0xda, 0xe0, 0x7e, 0xe9, 0x28,
        0x9c,
    ],
];

/// Every object starts with what it is and how long it is.
const START: usize = 24;

/// What the header has before the first object in it.
const FIRST: u64 = 30;

/// Goes through the objects of the header, if this is Windows Media.
pub(super) fn look(bytes: &mut Bytes<'_, impl Read + Seek>) -> Result<(), Fault> {
    let Some((HEADER, end)) = object(bytes, 0)? else {
        return Ok(());
    };
    let mut at = FIRST;
    while at < end {
        let Some((id, next)) = object(bytes, at)? else {
            break;
        };
        if PROTECTED.contains(&id) {
            return Err(Fault::Protected("Windows Media".into()));
        }
        at = next;
    }
    Ok(())
}

/// What the object at `at` is, and where it ends.
fn object(
    bytes: &mut Bytes<'_, impl Read + Seek>,
    at: u64,
) -> Result<Option<([u8; 16], u64)>, Fault> {
    let start = bytes.at(at, START)?;
    let (Some(id), Some(size)) = (
        start.first_chunk::<16>(),
        start.get(16..).and_then(|size| size.first_chunk::<8>()),
    ) else {
        return Ok(None);
    };
    let size = u64::from_le_bytes(*size);
    Ok((size >= START as u64).then(|| (*id, at.saturating_add(size))))
}

#[cfg(test)]
mod tests {
    use super::{super::bytes::tests::bytes, *};

    fn object(id: [u8; 16], body: &[u8]) -> Vec<u8> {
        let size = (START + body.len()) as u64;
        [&id[..], &size.to_le_bytes(), body].concat()
    }

    fn file(objects: &[Vec<u8>]) -> Vec<u8> {
        let mut body = u32::try_from(objects.len())
            .expect("few")
            .to_le_bytes()
            .to_vec();
        body.extend([1, 2]);
        body.extend(objects.concat());
        let mut file = object(HEADER, &body);
        file.extend(object([9; 16], &[7; 300]));
        file
    }

    #[test]
    fn a_protected_file() {
        let about = object([1; 16], &[0; 100_000]);
        let clear = file(&[about.clone(), object([2; 16], &[0; 9])]);
        assert!(look(&mut bytes(&clear)).is_ok());
        for id in PROTECTED {
            let file = file(&[about.clone(), object(id, &[0; 40])]);
            let found = look(&mut bytes(&file));
            assert!(matches!(found, Err(Fault::Protected(_))), "{found:?}");
        }
    }

    #[test]
    fn nonsense_ends_the_look() {
        assert!(look(&mut bytes(b"")).is_ok());
        assert!(look(&mut bytes(b"FLV\x01\x05")).is_ok());
        assert!(look(&mut bytes(&HEADER)).is_ok());
        for size in [0u64, 23, u64::MAX] {
            let mut file = file(&[object([1; 16], &[0; 50])]);
            for at in [16, 46] {
                file[at..at + 8].copy_from_slice(&size.to_le_bytes());
                assert!(look(&mut bytes(&file)).is_ok(), "{size} at {at}");
            }
        }
    }
}
