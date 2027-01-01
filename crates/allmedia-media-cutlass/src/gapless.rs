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
//! needs the one before it to be decoded, in a group of the kind `roll`. So AAC
//! with an edit always has one ([`roll`]), if it is of a kind that was seen to be
//! played right with it ([`goes_by_roll`]).
//!
//! **No edit is not enough either** beside a picture. The reader leaves out the
//! 2112 samples there as well, and then the sound is early. Nothing in a
//! transport stream says what of its sound is played, nor in many fragmented
//! files, so there an edit says that it is all of it.

use cutlass_isobmff::Gapless;

use crate::{
    boxes::boxed,
    timing::{Cut, NORMAL_RATE},
};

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

/// Whether Apple's reader plays sound with these settings by its edit, once it
/// is marked with a [`roll`] of one sample.
///
/// That was measured for each kind here, with a click at a known place: AAC-LC
/// with one to eight channels, HE-AAC with and without parametric stereo, LD and
/// ELD. Not for xHE-AAC, which says in its own way what it needs, nor for Main,
/// LTP and the other rare ones.
pub(crate) fn goes_by_roll(settings: &[u8]) -> bool {
    match settings {
        // The kind is in the first five bits, and all of them set say that it
        // comes in the next six, less 32.
        [0xF8, next, ..] => next >> 5 == 39 - 32,
        [first, ..] => matches!(first >> 3, 2 | 5 | 23 | 29),
        [] => false,
    }
}

/// Boxes for the table of a track with so many samples that say of each that
/// it needs so many before it.
pub(crate) fn roll(samples: u32, before: u16) -> Vec<u8> {
    let back = 0i16.saturating_sub_unsigned(before).to_be_bytes();
    // Version 1, the kind, two bytes to an entry, one entry: so far back.
    let group = b"\x01\0\0\0roll\0\0\0\x02\0\0\0\x01";
    let group = boxed(b"sgpd", &[&group[..], &back].concat());
    // The kind, one run: all samples are in the first group.
    let run = [
        b"\0\0\0\0roll\0\0\0\x01",
        &samples.to_be_bytes()[..],
        &[0, 0, 0, 1],
    ];
    [group, boxed(b"sbgp", &run.concat())].concat()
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
    fn the_kinds_that_were_measured_are_marked() {
        // LC with two channels, HE-AAC, the same with parametric stereo, LD, ELD.
        let measured: [&[u8]; 5] = [
            &[0x12, 0x10],
            &[0x2B, 0x92, 0x08, 0x00],
            &[0xEB, 0x92, 0x08, 0x00],
            &[0xBA, 0x10, 0x00],
            &[0xF8, 0xE8, 0x50, 0x00],
        ];
        for settings in measured {
            assert!(goes_by_roll(settings), "{settings:02X?}");
        }
        // Main, LTP, xHE-AAC, and settings that end too soon.
        let others: [&[u8]; 5] = [&[0x0A, 0x10], &[0x22, 0x10], &[0xF9, 0x48], &[0xF8], &[]];
        for settings in others {
            assert!(!goes_by_roll(settings), "{settings:02X?}");
        }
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
