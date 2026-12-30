//! The parameter sets of a picture track, and the form its pictures have in
//! an MP4.
//!
//! A transport stream marks where the units of a picture start and repeats
//! the parameter sets (SPS and PPS, and VPS for HEVC) among them, often in
//! front of every key picture. An MP4 puts the length in front of every unit,
//! and the sets once into the description of the track, `avcC` or `hvcC`.
//!
//! # Where the sets go
//!
//! **Into the description only,** as long as no set comes again under the
//! same number with other contents. One with a number that was not there
//! before is added to the description.
//!
//! **Among the pictures as well,** when one does. The description can't hold
//! both, so the pictures bring their own. Every key picture then has all of
//! them, so that a player can start there, or go back. This is known only
//! when the change comes, and the copy starts over for it
//! ([`Refused::Change`]).
//!
//! An HEVC track is `hvc1` in the first case and `hev1` in the second: the
//! first name says that no sets are among the pictures. It is the same for HEVC
//! that comes from an MP4 ([`crate::hevc`]). Apple's players don't open a file
//! with the second name. An H.264 track is `avc1` in both cases, although the
//! second has a name of its own there too, `avc3`.
//!
//! What neither way can hold is a picture that changes its size, its colour
//! format or its bit depth: those belong to the track.

use cutlass_codec::nal::{AvcConfig, write_avc_config, write_hevc_config};
use cutlass_mpegts::{
    es::{
        Facts, Framer, Pes,
        bits::{Bits, find_start_code, unescape},
    },
    psi::Kind,
};

/// The longest parameter set that is taken for one.
const LONGEST: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Codec {
    H264,
    Hevc,
}

/// Where the parameter sets go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    /// Into the description of the track.
    Description,
    /// Among the pictures, and all of them at every key picture. The
    /// description has the first ones.
    Pictures,
}

/// Why a picture could not be taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The sets change, and have to go among the pictures.
    Change,
    /// The media is protected, by a scheme of this name.
    Protected(&'static str),
    Because(String),
}

/// What a unit is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    /// Marks the start of a picture.
    Start,
    Vps,
    Sps,
    Pps,
    Other,
}

/// What a unit says about where a picture starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opening {
    /// It stands in front of a picture.
    Leads,
    /// It is the first part of a picture.
    Starts,
    /// It is a later part of one.
    GoesOn,
    Other,
}

struct Set {
    role: Role,
    number: u32,
    unit: Vec<u8>,
}

/// What has to be the same for all pictures of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shape {
    width: u32,
    height: u32,
    /// `chroma_format_idc`: 1 is 4:2:0.
    chroma: u8,
    /// Bits of a sample above eight, of light and of colour.
    depths: [u8; 2],
}

/// How the track is described.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Description {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) record: Vec<u8>,
}

pub(crate) struct Sets {
    codec: Codec,
    place: Place,
    /// The first contents of every set, in the order they came.
    first: Vec<Set>,
    /// Those that came later under the number of another.
    newer: Vec<Set>,
    shape: Option<Shape>,
}

impl Sets {
    pub(crate) fn new(codec: Codec, place: Place) -> Self {
        Self {
            codec,
            place,
            first: Vec::new(),
            newer: Vec::new(),
            shape: None,
        }
    }

    /// Puts a picture into the form an MP4 has it in, and takes note of the
    /// parameter sets that come with it.
    pub(crate) fn convert(&mut self, picture: &[u8], key: bool) -> Result<Vec<u8>, Refused> {
        let mut out = Vec::with_capacity(picture.len() + 16);
        // The sets that come with it, and where those it lacks would go.
        let mut has = Vec::new();
        let mut gap = 0;
        for unit in units(picture) {
            let role = self.codec.role(unit);
            if matches!(role, Role::Vps | Role::Sps | Role::Pps) {
                let Some(number) = self
                    .codec
                    .number(role, unit)
                    .filter(|_| unit.len() <= LONGEST)
                else {
                    // Damaged. The next one will do.
                    continue;
                };
                self.note(role, number, unit)?;
                if self.place == Place::Description {
                    continue;
                }
                has.push((role, number));
            }
            append(&mut out, unit);
            if role == Role::Start && gap == 0 {
                gap = out.len();
            }
        }
        if self.place == Place::Pictures && key {
            let mut lacking = Vec::new();
            for role in [Role::Vps, Role::Sps, Role::Pps] {
                for set in self.first.iter().filter(|set| set.role == role) {
                    if !has.contains(&(role, set.number)) {
                        append(&mut lacking, self.current(set));
                    }
                }
            }
            out.splice(gap..gap, lacking);
        }
        Ok(out)
    }

    /// The contents that are in force of a set, given its first ones.
    fn current<'a>(&'a self, first: &'a Set) -> &'a [u8] {
        let newer = self.newer.iter().find(|set| same(set, first));
        &newer.unwrap_or(first).unit
    }

    fn note(&mut self, role: Role, number: u32, unit: &[u8]) -> Result<(), Refused> {
        if role == Role::Sps {
            self.compare(unit)?;
        }
        let set = Set {
            role,
            number,
            unit: unit.to_vec(),
        };
        let Some(first) = self.first.iter().find(|first| same(first, &set)) else {
            self.first.push(set);
            return Ok(());
        };
        if self.current(first) == unit {
            return Ok(());
        }
        if self.place == Place::Description {
            return Err(Refused::Change);
        }
        self.newer.retain(|newer| !same(newer, &set));
        self.newer.push(set);
        Ok(())
    }

    /// Checks that the pictures an SPS describes fit those before.
    fn compare(&mut self, sps: &[u8]) -> Result<(), Refused> {
        let Some(new) = self.codec.shape(sps) else {
            return Ok(());
        };
        let old = *self.shape.get_or_insert(new);
        if (new.width, new.height) != (old.width, old.height) {
            return Err(Refused::Because(format!(
                "its picture changes part-way from {}x{} to {}x{}, which one MP4 track can't hold",
                old.width, old.height, new.width, new.height
            )));
        }
        if new != old {
            return Err(Refused::Because(
                "its picture changes part-way to another colour format or bit depth, which one MP4 track can't hold"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Whether everything is here that a player needs.
    pub(crate) fn is_complete(&self) -> bool {
        let has = |role| self.first.iter().any(|set| set.role == role);
        self.shape.is_some() && has(Role::Pps) && (self.codec == Codec::H264 || has(Role::Vps))
    }

    /// The description of the track with the sets as known so far. `None`
    /// while it lacks something, and when it can't be written.
    pub(crate) fn description(&self) -> Option<Description> {
        let shape = self.shape.filter(|_| self.is_complete())?;
        let record = match self.codec {
            Codec::H264 => self.avc_record(shape)?,
            Codec::Hevc => self.hevc_record(shape)?,
        };
        Some(Description {
            width: shape.width,
            height: shape.height,
            record,
        })
    }

    fn units_of(&self, role: Role) -> Vec<Vec<u8>> {
        let sets = self.first.iter().filter(|set| set.role == role);
        sets.map(|set| set.unit.clone()).collect()
    }

    fn avc_record(&self, shape: Shape) -> Option<Vec<u8>> {
        let sps = self.units_of(Role::Sps);
        let [_, profile, compatibility, level, ..] = *sps.first()?.as_slice() else {
            return None;
        };
        let highest = sps.iter().filter_map(|sps| sps.get(3)).max();
        let mut record = write_avc_config(&AvcConfig {
            length_size: 4,
            profile,
            compatibility,
            level: *highest.unwrap_or(&level),
            sps,
            pps: self.units_of(Role::Pps),
        })
        .ok()?;
        // Cutlass leaves out what ISO/IEC 14496-15 adds for the profiles
        // that can have other colour formats and depths.
        if has_colour_format(profile) {
            record.extend([
                0xFC | shape.chroma,
                0xF8 | shape.depths[0],
                0xF8 | shape.depths[1],
                0,
            ]);
        }
        Some(record)
    }

    fn hevc_record(&self, shape: Shape) -> Option<Vec<u8>> {
        let sets = [Role::Vps, Role::Sps, Role::Pps].map(|role| self.units_of(role));
        let mut record = write_hevc_config(&sets.concat()).ok()?;
        // Cutlass goes by the profile here and does not read these.
        let colours = [
            0xFC | shape.chroma,
            0xF8 | shape.depths[0],
            0xF8 | shape.depths[1],
        ];
        record.get_mut(16..19)?.copy_from_slice(&colours);
        if self.place == Place::Pictures {
            // The first bit of every list says that it is complete.
            let mut at = 23;
            for sets in sets {
                *record.get_mut(at)? &= 0x7F;
                at += 3 + sets.iter().map(|set| 2 + set.len()).sum::<usize>();
            }
        }
        Some(record)
    }
}

fn same(a: &Set, b: &Set) -> bool {
    (a.role, a.number) == (b.role, b.number)
}

impl Codec {
    pub(crate) fn kind(self) -> Kind {
        match self {
            Self::H264 => Kind::H264,
            Self::Hevc => Kind::Hevc,
        }
    }

    /// The name of the kind of track.
    pub(crate) fn entry(self, place: Place) -> [u8; 4] {
        match (self, place) {
            (Self::H264, _) => *b"avc1",
            (Self::Hevc, Place::Description) => *b"hvc1",
            (Self::Hevc, Place::Pictures) => *b"hev1",
        }
    }

    /// The number of a unit that is a parameter set. `None` for any other
    /// unit, and for a set that can't be read.
    pub(crate) fn number_of(self, unit: &[u8]) -> Option<u32> {
        let role = self.role(unit);
        let is_set = matches!(role, Role::Vps | Role::Sps | Role::Pps);
        is_set.then(|| self.number(role, unit))?
    }

    fn role(self, unit: &[u8]) -> Role {
        match (self, unit) {
            (Self::H264, [first, ..]) => match first & 0x1F {
                7 => Role::Sps,
                8 => Role::Pps,
                9 => Role::Start,
                _ => Role::Other,
            },
            // Units of another layer are left to the pictures.
            (Self::Hevc, [first, second, ..]) if first & 1 == 0 && second >> 3 == 0 => {
                match first >> 1 {
                    32 => Role::Vps,
                    33 => Role::Sps,
                    34 => Role::Pps,
                    35 => Role::Start,
                    _ => Role::Other,
                }
            }
            _ => Role::Other,
        }
    }

    /// What a unit that may be cut short says about where a picture starts.
    pub(crate) fn opening(self, unit: &[u8]) -> Opening {
        // The first bit of a slice says that it is the first of its picture.
        let slice = |bits: &u8| match bits & 0x80 {
            0 => Opening::GoesOn,
            _ => Opening::Starts,
        };
        match (self, unit) {
            (Self::H264, [first, rest @ ..]) => match first & 0x1F {
                1 | 2 | 5 => rest.first().map_or(Opening::Other, slice),
                6..=9 | 13..=18 => Opening::Leads,
                _ => Opening::Other,
            },
            (Self::Hevc, [first, second, rest @ ..]) if first & 1 == 0 && second >> 3 == 0 => {
                match first >> 1 {
                    0..=21 => rest.first().map_or(Opening::Other, slice),
                    32..=35 | 39 | 41..=44 | 48..=55 => Opening::Leads,
                    _ => Opening::Other,
                }
            }
            _ => Opening::Other,
        }
    }

    /// The number a parameter set has. `None` for one that can't be read.
    fn number(self, role: Role, unit: &[u8]) -> Option<u32> {
        let (number, most) = match (self, role) {
            (Self::H264, Role::Sps) => {
                self.shape(unit)?;
                (Bits::new(&plain(unit, 4)).ue()?, 31)
            }
            (Self::H264, _) => (Bits::new(&plain(unit, 1)).ue()?, 255),
            (Self::Hevc, Role::Vps) => (Bits::new(&plain(unit, 2)).bits(4)?, 15),
            (Self::Hevc, Role::Sps) => {
                self.shape(unit)?;
                let body = plain(unit, 2);
                (hevc_sps(&mut Bits::new(&body))?, 15)
            }
            (Self::Hevc, _) => (Bits::new(&plain(unit, 2)).ue()?, 63),
        };
        (number <= most).then_some(number)
    }

    fn shape(self, sps: &[u8]) -> Option<Shape> {
        // Cutlass's own reader has the size. It gives it only for a stream.
        let mut framer = Framer::new(self.kind(), None, 2 * LONGEST);
        let payload = [&[0, 0, 1], sps].concat();
        let pes = Pes {
            payload,
            ..Pes::default()
        };
        framer.push(pes, &mut Vec::new()).ok()?;
        framer.flush(&mut Vec::new());
        let Some(Facts::Video { width, height, .. }) = framer.facts() else {
            return None;
        };
        let (chroma, depths) = match self {
            Self::H264 => {
                let body = plain(sps, 4);
                let mut bits = Bits::new(&body);
                bits.ue()?;
                if has_colour_format(*sps.get(1)?) {
                    colours(&mut bits, |_| Some(()))?
                } else {
                    (1, [0, 0])
                }
            }
            Self::Hevc => {
                let body = plain(sps, 2);
                let mut bits = Bits::new(&body);
                hevc_sps(&mut bits)?;
                colours(&mut bits, |bits| {
                    // The size, and what is cut off its edges.
                    bits.ue()?;
                    bits.ue()?;
                    if bits.bit()? {
                        for _ in 0..4 {
                            bits.ue()?;
                        }
                    }
                    Some(())
                })?
            }
        };
        Some(Shape {
            width,
            height,
            chroma,
            depths,
        })
    }
}

/// Profiles of H.264 whose SPS says which colour format and depth it has.
fn has_colour_format(profile: u8) -> bool {
    matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    )
}

/// The colour format and the depths, with what a codec has between them.
fn colours(
    bits: &mut Bits<'_>,
    between: impl Fn(&mut Bits<'_>) -> Option<()>,
) -> Option<(u8, [u8; 2])> {
    let chroma = u8::try_from(bits.ue()?)
        .ok()
        .filter(|chroma| *chroma <= 3)?;
    if chroma == 3 {
        bits.bit()?;
    }
    between(bits)?;
    // Three bits hold a depth in the description.
    let mut depth = || u8::try_from(bits.ue()?).ok().filter(|depth| *depth < 8);
    Some((chroma, [depth()?, depth()?]))
}

/// Reads an HEVC SPS as far as its number, and returns that.
fn hevc_sps(bits: &mut Bits<'_>) -> Option<u32> {
    bits.skip(4)?;
    let layers = usize::try_from(bits.bits(3)?).ok()?;
    // Whether the layers are nested, and the profile and level of all.
    bits.skip(1 + 96)?;
    let mut has = [(false, false); 8];
    for layer in has.iter_mut().take(layers) {
        *layer = (bits.bit()?, bits.bit()?);
    }
    if layers > 0 {
        bits.skip(2 * (8 - layers))?;
    }
    for (profile, level) in has {
        bits.skip(if profile { 88 } else { 0 } + if level { 8 } else { 0 })?;
    }
    bits.ue()
}

/// The contents of a unit after so many bytes, without the bytes that are
/// there only so that nothing in it looks like the start of another.
fn plain(unit: &[u8], after: usize) -> Vec<u8> {
    let mut out = Vec::new();
    unescape(unit, LONGEST, &mut out);
    out.drain(..after.min(out.len()));
    out
}

fn append(out: &mut Vec<u8>, unit: &[u8]) {
    let len = u32::try_from(unit.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(unit);
}

/// The units of a picture. Zeros at the end of one belong to the mark in
/// front of the next, or are padding.
pub(crate) fn units(picture: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut start = find_start_code(picture, 0);
    std::iter::from_fn(move || {
        let body = start? + 3;
        start = find_start_code(picture, body);
        Some(without_filling(
            &picture[body..start.unwrap_or(picture.len())],
        ))
    })
    .filter(|unit| !unit.is_empty())
}

/// A unit without the zeros behind it. None ends in one of its own: the last
/// byte of its contents has the bit that ends them.
pub(crate) fn without_filling(unit: &[u8]) -> &[u8] {
    let end = unit.iter().rposition(|byte| *byte != 0);
    &unit[..end.map_or(0, |last| last + 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sets of an MP4 among the fixtures, from its `hvcC`: VPS, SPS, PPS.
    fn hevc_sets() -> [Vec<u8>; 3] {
        let file = include_bytes!("../../tests/fixtures/ts/hevc.mp4");
        let at = file.windows(4).position(|name| name == b"hvcC");
        let mut lists = &file[at.expect("hvcC") + 4 + 23..];
        [32, 33, 34].map(|kind| {
            assert_eq!(lists[..3], [0x80 | kind, 0, 1]);
            let len = usize::from(u16::from_be_bytes([lists[3], lists[4]]));
            let (set, rest) = lists[5..].split_at(len);
            lists = rest;
            set.to_vec()
        })
    }

    /// Units with a mark in front of each.
    fn marked(units: &[&[u8]]) -> Vec<u8> {
        units
            .iter()
            .flat_map(|unit| [&[0, 0, 0, 1], *unit].concat())
            .collect()
    }

    /// Units with their length in front of each.
    fn measured(units: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        units.iter().for_each(|unit| append(&mut out, unit));
        out
    }

    const MARK: &[u8] = &[35 << 1, 1, 0x50];
    const PICTURE: &[u8] = &[19 << 1, 1, 0xAF, 0x10];

    #[test]
    fn units_are_found_and_padding_is_not_one() {
        let bytes = [0, 0, 1, 7, 8, 0, 0, 0, 1, 0, 0, 1, 9, 0, 0, 0, 0];
        let found: Vec<&[u8]> = units(&bytes).collect();
        assert_eq!(found, [&[7, 8][..], &[9]]);
        assert_eq!(units(&[]).count(), 0);
        assert_eq!(units(&[1, 2, 3]).count(), 0);
        assert_eq!(units(&[0, 0, 1]).count(), 0);
    }

    #[test]
    fn sets_go_into_the_description_and_out_of_the_pictures() {
        let [vps, sps, pps] = hevc_sets();
        let mut sets = Sets::new(Codec::Hevc, Place::Description);
        let first = marked(&[MARK, &vps, &sps, PICTURE]);
        let out = sets.convert(&first, true).expect("converted");
        assert_eq!(out, measured(&[MARK, PICTURE]));
        assert!(!sets.is_complete() && sets.description().is_none());

        let next = marked(&[MARK, &vps, &sps, &pps, PICTURE]);
        sets.convert(&next, true).expect("converted");
        let description = sets.description().expect("complete");
        assert_eq!((description.width, description.height), (64, 48));
        // Every list of sets is complete.
        assert_eq!(description.record[23], 0x80 | 32);
    }

    #[test]
    fn a_change_has_the_sets_put_among_the_pictures() {
        let [vps, sps, pps] = hevc_sets();
        let mut other = pps.clone();
        *other.last_mut().expect("contents") ^= 0x40;
        let first = marked(&[MARK, &vps, &sps, &pps, PICTURE]);
        let changed = marked(&[MARK, &other, PICTURE]);
        let bare = marked(&[MARK, PICTURE]);

        let mut sets = Sets::new(Codec::Hevc, Place::Description);
        sets.convert(&first, true).expect("converted");
        assert_eq!(sets.convert(&changed, true), Err(Refused::Change));

        let mut sets = Sets::new(Codec::Hevc, Place::Pictures);
        sets.convert(&first, true).expect("converted");
        // A key picture has all sets, those that came with it and those in
        // force, in front of the picture and behind the mark.
        let out = sets.convert(&changed, true).expect("converted");
        assert_eq!(out, measured(&[MARK, &vps, &sps, &other, PICTURE]));
        let out = sets.convert(&bare, true).expect("converted");
        assert_eq!(out, measured(&[MARK, &vps, &sps, &other, PICTURE]));
        // Another has only its own.
        let out = sets.convert(&bare, false).expect("converted");
        assert_eq!(out, measured(&[MARK, PICTURE]));
        // The lists in the description say that there may be more.
        let record = sets.description().expect("complete").record;
        assert_eq!(record[23], 32);
        let second = 23 + 3 + 2 + vps.len();
        assert_eq!(record[second], 33);
        assert_eq!(record[second + 3 + 2 + sps.len()], 34);
    }

    #[test]
    fn a_damaged_set_is_passed_over() {
        let [vps, sps, pps] = hevc_sets();
        let mut sets = Sets::new(Codec::Hevc, Place::Description);
        for len in 0..sps.len() {
            let _ = sets.convert(&marked(&[&sps[..len]]), true);
        }
        for codec in [Codec::H264, Codec::Hevc] {
            for set in [&vps, &sps, &pps] {
                for at in 0..set.len() * 8 {
                    let mut set = set.clone();
                    set[at / 8] ^= 1 << (at % 8);
                    // Taken or not, but never a crash.
                    let mut sets = Sets::new(codec, Place::Pictures);
                    let _ = sets.convert(&marked(&[&set, PICTURE]), true);
                    let _ = sets.description();
                }
            }
        }
    }
}
