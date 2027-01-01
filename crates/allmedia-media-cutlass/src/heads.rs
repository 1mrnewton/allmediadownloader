//! When each track starts in one file of an input.
//!
//! What happened to a stream's clock between two of its pieces shows in the
//! first samples of all tracks in the new piece, and it has to be known
//! before the first of them is copied. The demuxer gives samples one after
//! the other, with their bytes, so the times are read here, ahead of it. Only
//! the headers of boxes and the descriptions of fragments (`moof`) are read,
//! never the media.
//!
//! The demuxer reads the files of an input as if they were one, and says
//! nothing when it stops before the last of them. This looks at them one by
//! one, so it is also where a file is noticed that does not end where its last
//! box does, or whose own media or that of the files after it the demuxer
//! would pass over. The copy has every file looked at before it calls an
//! input finished.

use std::ops::Range;

use allmedia_media::MediaError;
use cutlass_isobmff::{Error, MAX_METADATA_BYTES};

use crate::{fault, files::Pieces, job::Control};

/// When a track's first sample in a file is decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Head {
    /// The time the file states, in the track's ticks.
    At(i64),
    /// That, and when the sample is shown.
    Shown { decode: i64, show: i64 },
    /// None is stated: it follows on from the track's last sample.
    FollowsOn,
    /// It has none in the file, and a later one shows that the clock went on
    /// over this file: there the track goes on from its last sample.
    Passes,
}

/// Why a file cannot be used.
enum Trouble {
    Read(Error),
    Bad(&'static str),
    /// Nothing is wrong with it, but the demuxer would pass over a part.
    Unfit(&'static str),
}

const DAMAGED: Trouble = Trouble::Bad("it is damaged: the description of its media does not fit");

const HIDDEN: Trouble = Trouble::Unfit(
    "it has an index of its own (\"mfra\") before the end of the media, and what follows one can't be read yet",
);

/// Reads when the tracks with these ids start in file number `file`. `None`
/// for a track that has no sample in it.
pub(crate) fn read(
    pieces: &mut Pieces<'_>,
    control: &Control,
    file: usize,
    tracks: &[u32],
) -> Result<Vec<Option<Head>>, MediaError> {
    walk(pieces, file, tracks).map_err(|trouble| told(trouble, pieces, control, file))
}

/// The trouble with a file as the run returns it.
fn told(trouble: Trouble, pieces: &mut Pieces<'_>, control: &Control, file: usize) -> MediaError {
    let path = pieces.path(file).unwrap_or("".as_ref());
    match trouble {
        Trouble::Bad(reason) => MediaError::unreadable(path, reason),
        Trouble::Unfit(reason) => MediaError::unfit(path, reason, Vec::new()),
        Trouble::Read(error) => fault::read_failed(pieces, control, file, &error),
    }
}

/// The kind of the box at `at` of an input that is one file, and where its
/// contents lie.
pub(crate) fn top(
    pieces: &mut Pieces<'_>,
    control: &Control,
    at: u64,
) -> Result<([u8; 4], Range<u64>), MediaError> {
    let end = pieces.len();
    header(pieces, at, end).map_err(|trouble| told(trouble, pieces, control, 0))
}

/// Whether a file that is an MP4 may start with a box of this kind.
pub(crate) fn is_known(kind: &[u8; 4]) -> bool {
    BOXES.contains(&kind) || matches!(kind, b"free" | b"skip" | b"wide" | b"pnot")
}

/// Reads the contents of the first `moov`, the description the demuxer goes
/// by. An input it has opened has one.
pub(crate) fn movie(pieces: &mut Pieces<'_>, control: &Control) -> Result<Vec<u8>, MediaError> {
    find_movie(pieces).map_err(|trouble| {
        let file = pieces.reading().unwrap_or(0);
        told(trouble, pieces, control, file)
    })
}

fn find_movie(pieces: &mut Pieces<'_>) -> Result<Vec<u8>, Trouble> {
    let (mut at, end) = (0, pieces.len());
    while at < end {
        let (kind, body) = header(pieces, at, end)?;
        if &kind == b"moov" {
            let mut movie = vec![0; loadable(&body)?];
            pieces.peek(body.start, &mut movie).map_err(Trouble::Read)?;
            return Ok(movie);
        }
        at = body.end;
    }
    Err(DAMAGED)
}

fn walk(
    pieces: &mut Pieces<'_>,
    file: usize,
    tracks: &[u32],
) -> Result<Vec<Option<Head>>, Trouble> {
    let mut heads = vec![None; tracks.len()];
    let whole = pieces.range(file);
    let last = file + 1 >= pieces.files();
    // What the file has: a description of the stream, media, fragments, and
    // an index of them.
    let (mut described, mut media, mut fragments, mut indexed) = (false, false, false, false);
    let mut at = whole.start;
    while at < whole.end {
        let (kind, body) = header(pieces, at, whole.end)?;
        match &kind {
            b"moof" => {
                if indexed {
                    return Err(HIDDEN);
                }
                fragments = true;
                // Nothing after the first sample of every track matters.
                if heads.contains(&None) {
                    let mut moof = vec![0; loadable(&body)?];
                    pieces.peek(body.start, &mut moof).map_err(Trouble::Read)?;
                    fragment(&moof, tracks, &mut heads).ok_or(DAMAGED)?;
                }
            }
            // The demuxer takes it for the end of the input.
            b"mfra" if !last => return Err(HIDDEN),
            b"mfra" => indexed = true,
            b"moov" => described = true,
            b"mdat" => media |= !body.is_empty(),
            _ => {}
        }
        at = body.end;
    }
    // The demuxer reads one description and what belongs to it.
    if described && media && !fragments && pieces.files() > 1 {
        return Err(Trouble::Unfit(
            "it is a whole file that is not in fragments, and can't be joined to others yet",
        ));
    }
    Ok(heads)
}

/// The kind of the box at `at` and where its contents lie. A box that does
/// not end inside the file would take up the start of the next one.
fn header(
    pieces: &mut Pieces<'_>,
    at: u64,
    file_end: u64,
) -> Result<([u8; 4], Range<u64>), Trouble> {
    const TOO_LONG: Trouble =
        Trouble::Bad("it is cut short or damaged: its last part does not end where the file does");
    let mut word = [0; 8];
    if file_end - at < 8 {
        return Err(TOO_LONG);
    }
    pieces.peek(at, &mut word).map_err(Trouble::Read)?;
    let [a, b, c, d, kind @ ..] = word;
    let mut start = at + 8;
    let size = match u32::from_be_bytes([a, b, c, d]) {
        // Up to the end, which is that of the whole input to the demuxer.
        0 => pieces.len() - at,
        1 => {
            if file_end - start < 8 {
                return Err(TOO_LONG);
            }
            pieces.peek(start, &mut word).map_err(Trouble::Read)?;
            start += 8;
            u64::from_be_bytes(word)
        }
        size => u64::from(size),
    };
    match at.checked_add(size) {
        Some(end) if end < start => Err(DAMAGED),
        Some(end) if end <= file_end => Ok((kind, start..end)),
        _ => Err(TOO_LONG),
    }
}

/// The most that may come after the last box of a file in fragments. More
/// could be fragments behind something that is no box.
const SCRAP: u64 = 1024;

/// Boxes at the top of a file that lose something when they are cut off.
const BOXES: &[&[u8; 4]] = &[
    b"ftyp", b"styp", b"moov", b"moof", b"mdat", b"mfra", b"sidx", b"ssix", b"emsg", b"prft",
    b"pssh", b"uuid", b"meta",
];

/// Leaves out what comes after the last box of an input that is whole
/// without it.
///
/// Some servers and programs leave a few bytes there: zeros, a tag, a line of
/// text. Players never get to them, and a demuxer that wants a box there
/// would call a sound file cut short. What may be the start of a box that
/// was cut off is left for the demuxer to complain about.
pub(crate) fn pass_over_scrap(pieces: &mut Pieces<'_>) {
    let Some(last) = pieces.files().checked_sub(1) else {
        return;
    };
    match scrap(pieces, pieces.range(last), last == 0) {
        Ok(Some(at)) => pieces.end_at(at),
        Ok(None) => {}
        // The demuxer will have the same trouble, and say so.
        Err(_) => drop(pieces.take_fault()),
    }
}

/// Where the scrap at the end of this file starts, if there is any. `whole`
/// is for a file that is all of an input.
fn scrap(pieces: &mut Pieces<'_>, file: Range<u64>, whole: bool) -> Result<Option<u64>, Error> {
    let (mut described, mut media, mut fragments) = (false, false, false);
    let mut at = file.start;
    // What a fragment describes comes right after it.
    let mut awaited = false;
    while at < file.end {
        match header(pieces, at, file.end) {
            Ok((kind, body)) => {
                described |= &kind == b"moov";
                fragments |= &kind == b"moof";
                media |= &kind == b"mdat";
                awaited = &kind == b"moof";
                at = body.end;
            }
            Err(Trouble::Read(error)) => return Err(error),
            Err(_) => break,
        }
    }
    let rest = file.end - at;
    if rest == 0 {
        return Ok(None);
    }
    let mut start = vec![0; usize::try_from(rest.min(8)).unwrap_or(8)];
    pieces.peek(at, &mut start)?;
    let is_scrap = if whole {
        let name = start.get(4..).unwrap_or_default();
        let is_box = !name.is_empty() && BOXES.iter().any(|known| known.starts_with(name));
        // With one description of the whole file, nothing in it is looked for
        // behind the last box.
        described && media && !awaited && !is_box && (!fragments || rest <= SCRAP)
    } else {
        // Nobody else checks that the last piece of a stream came whole.
        rest < 8 && start.iter().all(|byte| *byte == 0)
    };
    Ok(is_scrap.then_some(at))
}

fn loadable(body: &Range<u64>) -> Result<usize, Trouble> {
    let len = body.end - body.start;
    if len > MAX_METADATA_BYTES {
        return Err(DAMAGED);
    }
    usize::try_from(len).map_err(|_| DAMAGED)
}

/// Fills in the tracks that have their first sample in this fragment. `None`
/// when it is not well formed.
fn fragment(moof: &[u8], tracks: &[u32], heads: &mut [Option<Head>]) -> Option<()> {
    for (_, traf) in children(moof)?.iter().filter(|(kind, _)| kind == b"traf") {
        let parts = children(traf)?;
        let find = |wanted: &[u8; 4]| parts.iter().find(|(kind, _)| kind == wanted);
        // Both boxes start with a version and three bytes of flags.
        let (_, header) = find(b"tfhd")?;
        let id = u32::from_be_bytes(number(header, 4)?);
        let Some(track) = tracks.iter().position(|track| *track == id) else {
            continue;
        };
        let mut samples = false;
        for (_, run) in parts.iter().filter(|(kind, _)| kind == b"trun") {
            samples |= u32::from_be_bytes(number(run, 4)?) > 0;
        }
        if !samples || heads[track].is_some() {
            continue;
        }
        heads[track] = Some(match find(b"tfdt") {
            None => Head::FollowsOn,
            Some((_, time)) => {
                let time = match time.first()? {
                    0 => u64::from(u32::from_be_bytes(number(time, 4)?)),
                    _ => u64::from_be_bytes(number(time, 4)?),
                };
                Head::At(i64::try_from(time).ok()?)
            }
        });
    }
    Some(())
}

/// The `N` bytes at `at`.
pub(crate) fn number<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

/// The boxes in the contents of another, each with its kind and contents.
pub(crate) fn children(mut bytes: &[u8]) -> Option<Vec<([u8; 4], &[u8])>> {
    let mut found = Vec::new();
    // A rest that is too short for a header is padding.
    while bytes.len() >= 8 {
        let kind = number(bytes, 4)?;
        let (start, size) = match u32::from_be_bytes(number(bytes, 0)?) {
            0 => (8, bytes.len()),
            1 => (
                16,
                usize::try_from(u64::from_be_bytes(number(bytes, 8)?)).ok()?,
            ),
            size => (8, usize::try_from(size).ok()?),
        };
        found.push((kind, bytes.get(start..size)?));
        bytes = &bytes[size..];
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use super::*;
    use crate::files::Watch;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let size = u32::try_from(body.len() + 8).expect("small");
        [&size.to_be_bytes(), &kind[..], body].concat()
    }

    /// A track's part of a fragment: its id, the box that states its time,
    /// and how many samples it has.
    fn traf(id: u32, time: &[u8], samples: u32) -> Vec<u8> {
        let numbered = |number: u32| [[0; 4], number.to_be_bytes()].concat();
        let parts = [
            boxed(b"tfhd", &numbered(id)),
            time.to_vec(),
            boxed(b"trun", &numbered(samples)),
        ];
        boxed(b"traf", &parts.concat())
    }

    fn short(time: u32) -> Vec<u8> {
        boxed(b"tfdt", &[[0; 4], time.to_be_bytes()].concat())
    }

    fn long(time: u64) -> Vec<u8> {
        boxed(b"tfdt", &[&[1, 0, 0, 0][..], &time.to_be_bytes()].concat())
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/allmedia-media-cutlass-unit")
            .join(name);
        fs::create_dir_all(&dir).expect("make the folder");
        dir
    }

    /// Writes these files, and reads the heads of tracks 1 and 2 in the
    /// second.
    fn second(name: &str, files: [&[u8]; 3]) -> Result<Vec<Option<Head>>, String> {
        let dir = scratch(name);
        let paths = ["a", "b", "c"].map(|name| dir.join(name));
        for (path, bytes) in paths.iter().zip(files) {
            fs::write(path, bytes).expect("write");
        }
        let control = Control::idle();
        let watch = Watch::new(&control);
        let mut pieces = Pieces::open(&paths, &watch).expect("open");
        let heads = read(&mut pieces, &control, 1, &[1, 2]);
        assert_eq!(pieces.passed_fragment(), None, "it is not noticed");
        heads.map_err(|error| match error {
            MediaError::InputUnreadable { path, reason }
            | MediaError::InputUnfit { path, reason, .. } => {
                assert_eq!(path, paths[1]);
                reason
            }
            other => panic!("{other:?}"),
        })
    }

    #[test]
    fn the_first_sample_of_each_track_counts() {
        let mdat = boxed(b"mdat", b"moof and other bytes");
        let first = [traf(2, &long(1 << 40), 3), traf(7, &short(1), 1)].concat();
        let next = [traf(2, &short(5), 3), traf(1, &short(90), 0)].concat();
        let last = traf(1, &short(100), 1);
        let file = [
            boxed(b"styp", b"msdh"),
            boxed(b"moof", &first),
            mdat.clone(),
            boxed(b"moof", &next),
            // The same box with its size in eight bytes.
            [&[0, 0, 0, 1][..], b"mdat", &20u64.to_be_bytes(), &[0; 4]].concat(),
            boxed(b"moof", &last),
            mdat,
        ]
        .concat();
        let other = boxed(b"moof", &traf(1, &short(1), 1));
        assert_eq!(
            second("heads", [&other, &file, &other]),
            Ok(vec![Some(Head::At(100)), Some(Head::At(1 << 40))])
        );
    }

    #[test]
    fn a_track_may_be_away_or_state_no_time() {
        let file = boxed(b"moof", &traf(2, &[], 4));
        assert_eq!(
            second("heads-none", [&[], &file, &[]]),
            Ok(vec![None, Some(Head::FollowsOn)])
        );
        assert_eq!(
            second("heads-empty", [&file, &[], &file]),
            Ok(vec![None; 2])
        );
    }

    #[test]
    fn a_file_that_does_not_end_with_a_box_is_refused() {
        let whole = boxed(b"mdat", &[0; 20]);
        let open_ended = [&[0; 4][..], b"mdat", &[0; 20]].concat();
        for file in [&whole[..20], &whole[..5], &open_ended] {
            let reason = second("heads-border", [&whole, file, &whole]).expect_err("refused");
            assert!(
                reason.contains("does not end where the file does"),
                "{reason}"
            );
        }
        // In the last file "up to the end" is the end of the file.
        assert_eq!(
            second("heads-open", [&whole, &open_ended, &[]]),
            Ok(vec![None; 2])
        );
    }

    #[test]
    fn an_index_in_the_middle_of_the_input_is_refused() {
        let file = boxed(b"mfra", &[]);
        let reason = second("heads-mfra", [&[], &file, &file]).expect_err("refused");
        assert!(reason.contains("mfra"), "{reason}");
    }

    #[test]
    fn an_index_at_the_end_of_the_input_hides_nothing() {
        let index = boxed(b"mfra", &[]);
        let moof = boxed(b"moof", &traf(1, &short(1), 1));
        // The file that is looked at is followed by nothing here.
        let last = |name: &str, file: &[u8]| {
            let (path, control) = (scratch(name).join("a"), Control::idle());
            fs::write(&path, file).expect("write");
            let watch = Watch::new(&control);
            let mut pieces = Pieces::open(&[path], &watch).expect("open");
            read(&mut pieces, &control, 0, &[1]).map_err(|error| error.to_string())
        };
        let ended = [&moof[..], &index].concat();
        assert_eq!(last("heads-ended", &ended), Ok(vec![Some(Head::At(1))]));
        let goes_on = [&moof[..], &index, &moof].concat();
        let error = last("heads-goes-on", &goes_on).expect_err("refused");
        assert!(error.contains("mfra"), "{error}");
    }

    #[test]
    fn a_whole_file_that_is_not_in_fragments_is_refused_among_others() {
        let (moov, media) = (boxed(b"moov", &[0; 8]), boxed(b"mdat", &[0; 8]));
        let moof = boxed(b"moof", &traf(1, &short(1), 1));
        let whole = [&moov[..], &media].concat();
        let reason = second("heads-whole", [&[], &whole, &[]]).expect_err("refused");
        assert!(reason.contains("not in fragments"), "{reason}");
        // Only a description, only media, and a whole file in fragments.
        for file in [&moov, &media, &[&moov[..], &moof, &media].concat()] {
            second("heads-parts", [&[], file, &[]]).expect("taken");
        }
    }

    #[test]
    fn a_fragment_that_is_not_well_formed_is_refused() {
        let whole = traf(1, &short(1), 1);
        let bodies = [
            // A box that is longer than the one it is in.
            whole[..whole.len() - 1].to_vec(),
            // No track, no time after the flags, and a time past the most.
            boxed(b"traf", &short(1)),
            traf(1, &boxed(b"tfdt", &[0; 4]), 1),
            traf(1, &long(u64::MAX), 1),
        ];
        for body in bodies {
            let file = boxed(b"moof", &body);
            let reason = second("heads-damaged", [&[], &file, &[]]).expect_err("refused");
            assert!(reason.starts_with("it is damaged"), "{reason}");
        }
    }
}
