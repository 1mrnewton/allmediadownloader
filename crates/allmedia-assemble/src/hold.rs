//! Holding back what is in an MP4: nothing of it plays for a while, and then
//! all of it does.
//!
//! The edit list of a track can say so with an empty entry at its start, and a
//! media backend keeps to that in a merge. The samples stay where they are. The
//! description of the file, with the new entry in it, is written anew behind
//! them, and the old one is made a box that means nothing.

use std::{
    fs::File,
    io::{self, Read as _, Seek as _, SeekFrom, Write as _},
    path::Path,
};

use crate::{
    start::{Edit, edits},
    timeline::{Inner, MOST_HEAD, after_dates, boxes, damaged, header, number},
};

/// A speed of one.
const NORMAL: u32 = 0x0001_0000;

/// Holds back everything in the MP4 file at `path` by so many ticks of 90 000 a
/// second. Blocks.
///
/// # Errors
///
/// Those of reading and writing, and [`io::ErrorKind::InvalidData`] for a file
/// whose boxes make no sense.
pub(crate) fn hold_back(path: &Path, ticks: i64) -> io::Result<()> {
    let mut file = File::options().read(true).write(true).open(path)?;
    let end = file.metadata()?.len();
    let (mut at, mut found) = (0, None);
    while at < end {
        let mut head = Vec::new();
        file.seek(SeekFrom::Start(at))?;
        (&mut file).take(16).read_to_end(&mut head)?;
        let (kind, skip, length) = header(&head, end - at).ok_or_else(damaged)?;
        // One that goes on to the end of the file leaves no room behind it.
        if number(&head, 0, false) == Some(0) {
            return Err(damaged());
        }
        if kind == *b"moov" {
            found = Some((at, skip, length));
        }
        at += length;
    }
    let (at, skip, length) = found.ok_or_else(damaged)?;
    if length > MOST_HEAD {
        return Err(damaged());
    }
    let mut moov = Vec::new();
    file.seek(SeekFrom::Start(at + skip))?;
    (&mut file).take(length - skip).read_to_end(&mut moov)?;
    let held = held(&moov, ticks)?;
    // The new one first: a file with two of them is no worse than one with none.
    file.seek(SeekFrom::Start(end))?;
    file.write_all(&held)?;
    file.seek(SeekFrom::Start(at + 4))?;
    file.write_all(b"free")?;
    file.flush()
}

/// The `moov` with this content as a whole box, all tracks in it held back.
fn held(moov: &[u8], ticks: i64) -> io::Result<Vec<u8>> {
    let all = boxes(moov)?;
    let movie = all.iter().find(|inner| inner.kind == *b"mvhd");
    let scale = movie.and_then(|movie| after_dates(movie.content));
    let scale = scale.filter(|scale| *scale > 0).ok_or_else(damaged)?;
    let wait = i128::from(ticks) * i128::from(scale) + 45_000;
    let wait = u64::try_from(wait / 90_000).map_err(|_| damaged())?;
    let mut out = Vec::with_capacity(moov.len() + 256);
    for Inner { kind, content, .. } in all {
        if kind == *b"trak" {
            out.extend(whole(b"trak", &held_track(content, wait)?)?);
        } else {
            out.extend(whole(&kind, content)?);
        }
    }
    whole(b"moov", &out)
}

/// The content of a `trak` with an empty entry of this length in front of its
/// edit list.
fn held_track(trak: &[u8], wait: u64) -> io::Result<Vec<u8>> {
    let mut list = Vec::new();
    let mut lasts = None;
    for Inner { kind, content, .. } in boxes(trak)? {
        match &kind {
            b"tkhd" => {
                let is_wide = content.first() == Some(&1);
                let place = if is_wide { 28 } else { 20 };
                lasts = number(content, place, is_wide);
            }
            b"edts" => {
                let lists = boxes(content)?;
                let of_list = lists.iter().find(|inner| inner.kind == *b"elst");
                list = of_list.map_or_else(Vec::new, |elst| edits(elst.content));
            }
            _ => {}
        }
    }
    if list.is_empty() {
        // All of it, as without a list.
        list.push(Edit {
            lasts: lasts.ok_or_else(damaged)?,
            from: 0,
            rate: NORMAL,
        });
    }
    let empty = Edit {
        lasts: wait,
        from: -1,
        rate: NORMAL,
    };
    list.insert(0, empty);

    let count = u32::try_from(list.len()).map_err(|_| damaged())?;
    let mut elst = vec![1, 0, 0, 0];
    elst.extend(count.to_be_bytes());
    for Edit { lasts, from, rate } in list {
        elst.extend(lasts.to_be_bytes());
        elst.extend(from.to_be_bytes());
        elst.extend(rate.to_be_bytes());
    }
    let edts = whole(b"edts", &whole(b"elst", &elst)?)?;

    let mut out = Vec::with_capacity(trak.len() + edts.len());
    for Inner { kind, content, .. } in boxes(trak)? {
        if kind == *b"edts" {
            continue;
        }
        out.extend(whole(&kind, content)?);
        if kind == *b"tkhd" {
            out.extend(&edts);
        }
    }
    Ok(out)
}

/// A box with its head.
fn whole(kind: &[u8; 4], content: &[u8]) -> io::Result<Vec<u8>> {
    let size = u32::try_from(content.len() + 8).map_err(|_| damaged())?;
    Ok([&size.to_be_bytes()[..], kind, content].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        whole(kind, content).expect("a box")
    }

    /// A description with one track that lasts 500 of 1000 ticks a second.
    fn moov(edts: &[u8]) -> Vec<u8> {
        let mut movie = vec![0; 100];
        movie[12..16].copy_from_slice(&1000_u32.to_be_bytes());
        let mut track = vec![0; 84];
        track[20..24].copy_from_slice(&500_u32.to_be_bytes());
        let trak = [part(b"tkhd", &track), edts.to_vec(), part(b"mdia", b"")].concat();
        let all = [part(b"mvhd", &movie), part(b"trak", &trak)].concat();
        part(b"moov", &all)
    }

    fn list_in(file: &[u8]) -> Vec<Edit> {
        let inside = |data: &[u8], kind: &[u8; 4]| {
            let all = boxes(data).expect("boxes");
            let mut all = all.iter().filter(|inner| inner.kind == *kind);
            let found = all.next().expect("one").content.to_vec();
            assert!(all.next().is_none(), "two of a kind");
            found
        };
        let trak = inside(&inside(file, b"moov"), b"trak");
        edits(&inside(&inside(&trak, b"edts"), b"elst"))
    }

    #[test]
    fn a_track_is_held_back_by_an_empty_entry() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-assemble-tests")
            .join(format!("unit-hold-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let path = folder.join("a.mp4");
        let edit = |lasts, from| Edit {
            lasts,
            from,
            rate: NORMAL,
        };
        // One entry, with 32 bits: 400 ticks from the 1024th sample on.
        let old = [0, 1, 400, 1024, NORMAL].map(u32::to_be_bytes).concat();
        let edts = part(b"edts", &part(b"elst", &old));
        for (edts, before) in [(vec![], edit(500, 0)), (edts, edit(400, 1024))] {
            let samples = part(b"mdat", b"samples");
            let file = [part(b"ftyp", b"isom"), moov(&edts), samples].concat();
            std::fs::write(&path, &file).expect("written");
            hold_back(&path, 45_000).expect("held back");
            let now = std::fs::read(&path).expect("read");
            assert_eq!(list_in(&now), [edit(500, -1), before]);
            // Every byte of the samples is where it was.
            assert!(now.len() > file.len());
            let rest = now.iter().zip(&file).filter(|(now, old)| now != old);
            assert_eq!(rest.count(), 4);
            // And again.
            hold_back(&path, 90).expect("held back");
            let now = std::fs::read(&path).expect("read");
            assert_eq!(list_in(&now), [edit(1, -1), edit(500, -1), before]);
        }
        for odd in [
            b"".to_vec(),
            b"not an MP4 file".to_vec(),
            part(b"mdat", b"no description"),
            part(b"moov", b"\0\0\0\x08trak"),
            [&moov(b"")[..], b"\0\0\0\0mdat"].concat(),
        ] {
            std::fs::write(&path, &odd).expect("written");
            let error = hold_back(&path, 90).expect_err("no MP4");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(std::fs::read(&path).expect("read"), odd, "changed");
        }
        std::fs::remove_dir_all(folder).expect("clean up");
    }
}
