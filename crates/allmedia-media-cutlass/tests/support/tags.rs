//! The words in an MP4: read back by going through its boxes, and put into a
//! fixture to start from. Written apart from the backend's own.

use std::{fs, path::Path};

/// A box with these contents.
pub(crate) fn boxed(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
    let size = u32::try_from(contents.len() + 8).expect("small");
    [&size.to_be_bytes(), &kind[..], contents].concat()
}

/// The boxes in these bytes: the kind of each, and its contents.
pub(crate) fn boxes(mut bytes: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut found = Vec::new();
    while !bytes.is_empty() {
        let size = u32::from_be_bytes(bytes[..4].try_into().expect("four bytes"));
        let (start, size) = match size {
            1 => {
                let size = bytes[8..16].try_into().expect("eight bytes");
                (16, usize::try_from(u64::from_be_bytes(size)))
            }
            size => (8, usize::try_from(size)),
        };
        let size = size.expect("small");
        assert!(size >= start, "a size of {size}");
        let kind = bytes[4..8].try_into().expect("four bytes");
        found.push((kind, &bytes[start..size]));
        bytes = &bytes[size..];
    }
    found
}

/// The contents of the only box with this name, by all names on the way.
fn inside<'a>(mut bytes: &'a [u8], way: &[&[u8; 4]]) -> Option<&'a [u8]> {
    for kind in way {
        if **kind == *b"ilst" {
            // The version of a `meta`.
            bytes = &bytes[4..];
        }
        let all = boxes(bytes);
        let mut all = all.iter().filter(|(other, _)| other == *kind);
        bytes = all.next()?.1;
        assert!(all.next().is_none(), "more than one {kind:?}");
    }
    Some(bytes)
}

/// The items of a file's list: the name of each, the kind of its value, and
/// that. An item with a name of its own goes by that.
pub(crate) fn items(path: &Path) -> Vec<(String, u32, Vec<u8>)> {
    let bytes = fs::read(path).expect("read the file");
    let Some(list) = inside(&bytes, &[b"moov", b"udta", b"meta", b"ilst"]) else {
        return Vec::new();
    };
    let items = boxes(list).into_iter().map(|(kind, contents)| {
        let mut name: String = kind.iter().map(|byte| char::from(*byte)).collect();
        let mut value = None;
        for (part, contents) in boxes(contents) {
            match &part {
                b"name" => name = String::from_utf8_lossy(&contents[4..]).into_owned(),
                b"data" => value = Some(contents),
                _ => {}
            }
        }
        let value = value.expect("a value");
        assert_eq!(value[4..8], [0; 4], "in no language");
        let kind = u32::from_be_bytes(value[..4].try_into().expect("four bytes"));
        (name, kind, value[8..].to_vec())
    });
    items.collect()
}

/// The text of the item with this name.
pub(crate) fn text(path: &Path, name: &str) -> Option<String> {
    let mut items = items(path).into_iter().filter(|(other, ..)| other == name);
    let (_, kind, value) = items.next()?;
    assert!(items.next().is_none(), "{name} is there twice");
    assert_eq!(kind, 1, "{name} is text");
    Some(String::from_utf8(value).expect("text"))
}

/// The frames of the only tag in front of an MP3: the name of each, and what is
/// in it. Free space at the end is passed over.
pub(crate) fn id3(path: &Path) -> Vec<(String, Vec<u8>)> {
    let bytes = fs::read(path).expect("read the file");
    if !bytes.starts_with(b"ID3") {
        return Vec::new();
    }
    let size = |bytes: &[u8], bits: u32| {
        let add = |sum: usize, byte: &u8| (sum << bits) + usize::from(*byte);
        bytes.iter().fold(0, add)
    };
    let (version, end) = (bytes[3], 10 + size(&bytes[6..10], 7));
    assert_eq!(bytes[5], 0, "no flags");
    assert_eq!(bytes[end], 0xFF, "the sound comes right after it");
    let (mut at, mut found) = (10, Vec::new());
    while at < end && bytes[at] != 0 {
        let name = String::from_utf8_lossy(&bytes[at..at + 4]).into_owned();
        let long = size(&bytes[at + 4..at + 8], if version == 4 { 7 } else { 8 });
        found.push((name, bytes[at + 10..at + 10 + long].to_vec()));
        at += 10 + long;
    }
    assert!(bytes[at.min(end)..end].iter().all(|byte| *byte == 0));
    found
}

/// An item of text.
pub(crate) fn item(name: &[u8; 4], text: &str) -> Vec<u8> {
    let value = [b"\0\0\0\x01\0\0\0\0", text.as_bytes()].concat();
    boxed(name, &boxed(b"data", &value))
}

/// A `udta` with a list of these items.
pub(crate) fn listed(items: &[u8]) -> Vec<u8> {
    let kind = b"\0\0\0\0\0\0\0\0mdirappl\0\0\0\0\0\0\0\0\0\0";
    let meta = [&[0; 4][..], &boxed(b"hdlr", kind), &boxed(b"ilst", items)].concat();
    boxed(b"udta", &boxed(b"meta", &meta))
}

/// A file whose description is its last box, with this in place of the words
/// it has.
pub(crate) fn with(bytes: &[u8], more: &[u8]) -> Vec<u8> {
    let (last, contents) = *boxes(bytes).last().expect("boxes");
    assert_eq!(&last, b"moov");
    let media = &bytes[..bytes.len() - contents.len() - 8];
    let parts = boxes(contents).into_iter();
    let parts = parts.filter(|(kind, _)| kind != b"udta");
    let mut movie: Vec<u8> = parts
        .flat_map(|(kind, inside)| boxed(&kind, inside))
        .collect();
    movie.extend(more);
    [media, &boxed(b"moov", &movie)].concat()
}

/// The same file with its description in front of its media and `free` bytes
/// of space between the two, if any. Its tables of places are found by name.
pub(crate) fn front(bytes: &[u8], free: Option<usize>, wide: bool) -> Vec<u8> {
    let space = free.map_or(Vec::new(), |free| boxed(b"free", &vec![0; free]));
    let (before, media) = apart(bytes, space.len(), wide);
    [before, space, media].concat()
}

/// The same in two halves, for so many bytes between the two.
pub(crate) fn apart(bytes: &[u8], space: usize, wide: bool) -> (Vec<u8>, Vec<u8>) {
    let all = boxes(bytes);
    let (_, start) = all[0];
    let (_, contents) = *all.last().expect("boxes");
    let media = &bytes[start.len() + 8..bytes.len() - contents.len() - 8];
    let was = start.len() + 8;
    // How long the new one is does not depend on what is in it.
    let long = placed(contents, 0, wide).len() + 8;
    let by = u32::try_from(long + space).expect("small");
    let movie = boxed(b"moov", &placed(contents, by, wide));
    assert_eq!(movie.len(), long);
    ([&bytes[..was], &movie].concat(), media.to_vec())
}

/// The contents of a box with every place in its tables so much further, in
/// 64 bits each if `wide`.
fn placed(contents: &[u8], by: u32, wide: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for (kind, contents) in boxes(contents) {
        out.extend(match &kind {
            b"trak" | b"mdia" | b"minf" | b"stbl" => boxed(&kind, &placed(contents, by, wide)),
            b"stco" => {
                let places = contents[8..].chunks(4).map(|place| {
                    let place = u32::from_be_bytes(place.try_into().expect("four bytes"));
                    place + by
                });
                let places: Vec<u8> = if wide {
                    places.flat_map(|at| u64::from(at).to_be_bytes()).collect()
                } else {
                    places.flat_map(u32::to_be_bytes).collect()
                };
                let kind = if wide { b"co64" } else { b"stco" };
                boxed(kind, &[&contents[..8], &places].concat())
            }
            _ => boxed(&kind, contents),
        });
    }
    out
}
