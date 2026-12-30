//! What an encoder puts before and after its sound, where Apple's says so: in
//! a note.
//!
//! An AAC encoder starts with some 2000 samples that are no part of the sound,
//! and fills up its last frame. An MP4 has an edit list to say what is played.
//! Apple's encoder writes none, but text among the tags of the file, under the
//! name `iTunSMPB`. Cutlass reads it, for the only sound of a file, and writes
//! an edit in its place.
//!
//! **Sound on its own in an M4A gets the same note again**, and no edit. Then
//! every player does with the copy what it does with the original.
//!
//! **In an MP4 it is an edit**, alone or beside a picture. Apple's reader takes
//! from a note in an MP4 where the sound starts and not where it ends, and plays
//! the filling. And players that know the note go by it to leave out samples,
//! and not all of them then move the rest up to where a picture starts.
//!
//! **An edit alone is not enough** for Apple's reader, wherever it comes from: it
//! leaves out 2112 samples by itself, whatever the edit says, and plays the
//! filling. It goes by the edit where the track says of its samples that each
//! needs the one before it to be decoded, in a group of the kind `roll`. So sound
//! whose edit leaves out its start always has one ([`roll`]).

use cutlass_isobmff::Gapless;

use crate::timing::{Cut, NORMAL_RATE};

/// The part of a track that is played, as an edit that is counted in the
/// track's own ticks. `None` for a note by which nothing is.
pub(crate) fn cut(note: Gapless) -> Option<Cut> {
    let start = i64::try_from(note.priming).ok()?;
    (note.valid > 0).then_some(Cut {
        duration: note.valid,
        media_time: Some(start),
        rate: NORMAL_RATE,
    })
}

/// The note, as the `udta` of a movie and laid out as Apple does.
pub(crate) fn note(note: Gapless) -> Vec<u8> {
    let Gapless {
        priming,
        remainder,
        valid,
    } = note;
    let rest = " 00000000".repeat(8);
    let text = format!(" 00000000 {priming:08X} {remainder:08X} {valid:016X}{rest}");
    let item = [
        boxed(b"mean", b"\0\0\0\0com.apple.iTunes"),
        boxed(b"name", b"\0\0\0\0iTunSMPB"),
        // Text, in no language.
        boxed(b"data", &[b"\0\0\0\x01\0\0\0\0", text.as_bytes()].concat()),
    ];
    let list = boxed(b"ilst", &boxed(b"----", &item.concat()));
    // Tags, as they are read by Apple.
    let kind = b"\0\0\0\0\0\0\0\0mdirappl\0\0\0\0\0\0\0\0\0\0";
    let meta = [&[0; 4][..], &boxed(b"hdlr", kind), &list].concat();
    boxed(b"udta", &boxed(b"meta", &meta))
}

/// Boxes for the table of a track with so many samples that say of each that
/// it needs the one before it.
pub(crate) fn roll(samples: u32) -> Vec<u8> {
    // Version 1, the kind, two bytes to an entry, one entry: one back.
    let group = boxed(b"sgpd", b"\x01\0\0\0roll\0\0\0\x02\0\0\0\x01\xFF\xFF");
    // The kind, one run: all samples are in the first group.
    let run = [
        b"\0\0\0\0roll\0\0\0\x01",
        &samples.to_be_bytes()[..],
        &[0, 0, 0, 1],
    ];
    [group, boxed(b"sbgp", &run.concat())].concat()
}

/// All of these are small.
fn boxed(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
    let size = u32::try_from(contents.len() + 8).unwrap_or(u32::MAX);
    [&size.to_be_bytes(), &kind[..], contents].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOTE: Gapless = Gapless {
        priming: 2112,
        remainder: 346,
        valid: 66_150,
    };

    #[test]
    fn a_note_is_what_apples_encoder_writes() {
        let written = note(NOTE);
        let text = b" 00000000 00000840 0000015A 0000000000010266 00000000 00000000 \
                     00000000 00000000 00000000 00000000 00000000 00000000";
        assert!(written.ends_with(text));
        // As long as that of `afconvert`.
        assert_eq!(written.len(), 250);
        assert_eq!(written[..8], *b"\0\0\0\xFAudta");
    }

    #[test]
    fn a_note_is_an_edit_unless_nothing_is_played() {
        let edit = Cut {
            duration: 66_150,
            media_time: Some(2112),
            rate: NORMAL_RATE,
        };
        assert_eq!(cut(NOTE), Some(edit));
        assert_eq!(cut(Gapless { valid: 0, ..NOTE }), None);
    }
}
