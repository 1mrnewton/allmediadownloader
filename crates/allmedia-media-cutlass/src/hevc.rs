//! The parameter sets of an HEVC track that comes from an MP4.
//!
//! A track named `hvc1` has its parameter sets (VPS, SPS and PPS) in its
//! description and nowhere else, one named `hev1` may have them among its
//! pictures too (ISO/IEC 14496-15). Many sites serve the second, and Apple's
//! players open only the first. So:
//!
//! **The output is `hvc1`** as long as every set stays what it was. Those that
//! stand among the pictures are taken out of them, and one the description
//! does not have is added to it. The description then says that its lists are
//! complete, as this name demands.
//!
//! **The output is `hev1`** when a set comes again under its number with other
//! contents. The description can hold only one of the two, so `hvc1` would not
//! be true. The pictures then stay byte for byte as they are. Such a file plays
//! nearly everywhere, but not in Apple's players. This is known only when the
//! change comes, and the copy starts over for it.
//!
//! Zeros behind a set are filling and no part of it. Some writers leave one or
//! two in one place and not in the other. They change nothing, so sets are
//! compared and kept without them.
//!
//! It is the same for the pictures of a transport stream, see
//! [`crate::ts`].

use crate::ts::{Codec, Place, without_filling};

/// Bytes of the description before its lists, and where in them the size of a
/// unit's length stands.
const FIXED: usize = 23;
const LENGTH_SIZE: usize = 21;

/// The kinds of units that are parameter sets.
const SETS: std::ops::RangeInclusive<u8> = 32..=34;

/// Says of a list of the description that no more of its kind come later.
const COMPLETE: u8 = 0x80;

/// A set among the pictures that the description can't hold.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Changed;

/// What the description of a track says, and what its pictures add to it.
#[derive(Debug)]
pub(crate) struct Settings {
    place: Place,
    /// The contents of the `hvcC` before its lists.
    fixed: Vec<u8>,
    /// The kind of each list, with what its first byte says besides, and the
    /// units in it.
    lists: Vec<(u8, Vec<Vec<u8>>)>,
    /// Bytes of the length in front of every unit of a picture.
    length_size: usize,
    grown: bool,
}

impl Settings {
    /// Reads the contents of an `hvcC`. `None` when they are damaged.
    pub(crate) fn read(record: &[u8], place: Place) -> Option<Self> {
        let (fixed, mut rest) = record.split_at_checked(FIXED)?;
        let mut lists = Vec::new();
        for _ in 0..*fixed.last()? {
            let (head, after) = rest.split_at_checked(3)?;
            rest = after;
            let mut units = Vec::new();
            for _ in 0..u16::from_be_bytes([head[1], head[2]]) {
                let (len, after) = rest.split_at_checked(2)?;
                let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
                let (unit, after) = after.split_at_checked(len)?;
                let is_set = SETS.contains(&(head[0] & 0x3F));
                let unit = if is_set { without_filling(unit) } else { unit };
                units.push(unit.to_vec());
                rest = after;
            }
            lists.push((head[0], units));
        }
        Some(Self {
            place,
            fixed: fixed.to_vec(),
            lists,
            length_size: usize::from(fixed[LENGTH_SIZE] & 3) + 1,
            grown: false,
        })
    }

    /// Whether the pictures had a set the description was without.
    pub(crate) fn has_grown(&self) -> bool {
        self.grown
    }

    /// The contents of the `hvcC` of the output.
    pub(crate) fn record(&self) -> Vec<u8> {
        let mut out = self.fixed.clone();
        if let Some(count) = out.last_mut() {
            *count = u8::try_from(self.lists.len()).unwrap_or(u8::MAX);
        }
        for (kind, units) in &self.lists {
            let is_set = SETS.contains(&(kind & 0x3F));
            out.push(match self.place {
                Place::Description if is_set => kind | COMPLETE,
                Place::Pictures if is_set => kind & !COMPLETE,
                _ => *kind,
            });
            let count = u16::try_from(units.len()).unwrap_or(u16::MAX);
            out.extend(count.to_be_bytes());
            for unit in units {
                // None is longer: it was read from two bytes, or measured.
                let len = u16::try_from(unit.len()).unwrap_or(u16::MAX);
                out.extend(len.to_be_bytes());
                out.extend(unit);
            }
        }
        out
    }

    /// Takes the sets out of a picture, if that is where they do not belong.
    pub(crate) fn tidy(&mut self, picture: &mut Vec<u8>) -> Result<(), Changed> {
        if self.place == Place::Pictures {
            return Ok(());
        }
        let mut found = Vec::new();
        let mut at = 0;
        while at < picture.len() {
            let start = at + self.length_size;
            let Some(len) = picture.get(at..start) else {
                break;
            };
            let len = len
                .iter()
                .fold(0, |len, byte| len << 8 | usize::from(*byte));
            let end = start.saturating_add(len);
            // A picture that is damaged here goes on as it is.
            let Some(unit) = picture.get(start..end) else {
                break;
            };
            if unit
                .first()
                .is_some_and(|b| SETS.contains(&(b >> 1 & 0x3F)))
            {
                self.learn(unit)?;
                found.push(at..end);
            }
            at = end;
        }
        let len: usize = found.iter().map(|place| place.end - place.start).sum();
        if len > 0 && len == picture.len() {
            // A sample of an MP4 can't be without a picture.
            return Err(Changed);
        }
        for place in found.into_iter().rev() {
            picture.drain(place);
        }
        Ok(())
    }

    /// Sees to it that the description has a set.
    fn learn(&mut self, unit: &[u8]) -> Result<(), Changed> {
        let unit = without_filling(unit);
        let kind = unit[0] >> 1 & 0x3F;
        let list = self.lists.iter().position(|(of, _)| of & 0x3F == kind);
        let units = list.map_or(&[][..], |list| &self.lists[list].1);
        if units.iter().any(|known| known == unit) {
            return Ok(());
        }
        // One without a number that can be read, or of another layer, is not
        // known to be new.
        let number = |unit: &[u8]| Codec::Hevc.number_of(unit);
        let new = number(unit).ok_or(Changed)?;
        let is_taken = units.iter().any(|known| number(known) == Some(new));
        if is_taken || unit.len() > usize::from(u16::MAX) {
            return Err(Changed);
        }
        match list {
            Some(list) => self.lists[list].1.push(unit.to_vec()),
            None => {
                // The lists go by their kind, before any of another.
                let after = |(of, _): &(u8, _)| of & 0x3F > kind;
                let at = self.lists.iter().position(after);
                let at = at.unwrap_or(self.lists.len());
                self.lists.insert(at, (kind, vec![unit.to_vec()]));
            }
        }
        self.grown = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contents of the `hvcC` of an MP4 among the fixtures.
    fn record() -> Vec<u8> {
        let file = include_bytes!("../tests/fixtures/ts/hevc.mp4");
        let at = file.windows(4).position(|name| name == b"hvcC");
        let at = at.expect("hvcC");
        let size = u32::from_be_bytes(file[at - 4..at].try_into().expect("four"));
        file[at + 4..at - 4 + usize::try_from(size).expect("small")].to_vec()
    }

    fn sets() -> [Vec<u8>; 3] {
        let settings = Settings::read(&record(), Place::Description).expect("read");
        let [vps, sps, pps] = &settings.lists[..3] else {
            panic!("three lists")
        };
        [vps, sps, pps].map(|(_, units)| units[0].clone())
    }

    /// Units with their length in front of each, in so many bytes.
    fn measured(size: usize, units: &[&[u8]]) -> Vec<u8> {
        let one = |unit: &&[u8]| {
            let len = u32::try_from(unit.len()).expect("small").to_be_bytes();
            [&len[4 - size..], unit].concat()
        };
        units.iter().flat_map(one).collect()
    }

    const PICTURE: &[u8] = &[19 << 1, 1, 0xAF, 0x10];

    #[test]
    fn a_description_comes_out_as_its_name_demands() {
        let whole = record();
        let read = |place| Settings::read(&whole, place).expect("read").record();
        let complete = read(Place::Description);
        assert_eq!(complete[23], COMPLETE | 32);
        let open = read(Place::Pictures);
        assert_eq!(open[23], 32);
        assert_eq!(complete.len(), whole.len());
        let differ = complete.iter().zip(&open).filter(|(a, b)| a != b);
        assert_eq!(differ.count(), 3, "one byte in each list of sets");
        // From either the other can be made.
        let again = Settings::read(&open, Place::Description).expect("read");
        assert_eq!(again.record(), complete);
        for len in 0..whole.len() {
            let _ = Settings::read(&whole[..len], Place::Description);
        }
        assert!(Settings::read(&whole[..40], Place::Description).is_none());
    }

    #[test]
    fn sets_that_come_again_are_taken_out() {
        let [vps, sps, pps] = sets();
        for size in [1, 2, 4] {
            let mut record = record();
            record[LENGTH_SIZE] = record[LENGTH_SIZE] & !3 | u8::try_from(size - 1).expect("small");
            let mut settings = Settings::read(&record, Place::Description).expect("read");
            let mut picture = measured(size, &[&vps, &sps, &pps, PICTURE]);
            settings.tidy(&mut picture).expect("nothing changes");
            assert_eq!(picture, measured(size, &[PICTURE]));
            settings.tidy(&mut picture).expect("nothing changes");
            assert_eq!(picture, measured(size, &[PICTURE]));
            assert!(!settings.has_grown());
        }
    }

    #[test]
    fn sets_the_description_lacks_are_added() {
        let whole = record();
        let mut bare = whole[..FIXED].to_vec();
        bare[FIXED - 1] = 0;
        let [vps, sps, pps] = sets();
        let mut settings = Settings::read(&bare, Place::Description).expect("read");
        let mut picture = measured(4, &[&pps, &vps, &sps, PICTURE]);
        settings.tidy(&mut picture).expect("nothing changes");
        assert!(settings.has_grown());
        let mut wanted = Settings::read(&whole, Place::Description).expect("read");
        wanted.lists.truncate(3);
        assert_eq!(settings.record(), wanted.record());
    }

    #[test]
    fn zeros_behind_a_set_are_no_change() {
        let [vps, sps, pps] = sets();
        let filled = |unit: &[u8], zeros| [unit, &vec![0; zeros]].concat();
        // In the description, among the pictures, and more in one of them.
        for (described, among) in [(0, 1), (1, 0), (2, 1), (3, 3)] {
            let mut wide = Settings::read(&record(), Place::Description).expect("read");
            for (kind, units) in &mut wide.lists {
                if SETS.contains(&(*kind & 0x3F)) {
                    units[0] = filled(&units[0], described);
                }
            }
            let mut settings = Settings::read(&wide.record(), Place::Description).expect("read");
            let units = [&vps, &sps, &pps].map(|set| filled(set, among));
            let mut picture = measured(4, &[&units[0], &units[1], &units[2], PICTURE]);
            settings.tidy(&mut picture).expect("nothing changes");
            assert_eq!(picture, measured(4, &[PICTURE]));
            assert!(!settings.has_grown());
            let clean = Settings::read(&record(), Place::Description).expect("read");
            assert_eq!(settings.record(), clean.record());
        }
        // One that is added comes without them.
        let mut bare = record()[..FIXED].to_vec();
        bare[FIXED - 1] = 0;
        let mut settings = Settings::read(&bare, Place::Description).expect("read");
        let mut picture = measured(4, &[&filled(&pps, 2), PICTURE]);
        settings.tidy(&mut picture).expect("nothing changes");
        assert_eq!(settings.lists[0].1, [pps]);
    }

    #[test]
    fn a_set_that_changes_is_noticed() {
        let [_, _, pps] = sets();
        let mut other = pps.clone();
        *other.last_mut().expect("contents") ^= 0x40;
        // Of a second layer, and one that is cut short.
        let mut layer = pps.clone();
        layer[1] |= 8;
        for set in [&other[..], &layer, &pps[..2]] {
            let whole = measured(4, &[set, PICTURE]);
            let mut picture = whole.clone();
            let mut settings = Settings::read(&record(), Place::Description).expect("read");
            assert_eq!(settings.tidy(&mut picture), Err(Changed));
            // Known from the start, the pictures stay as they are.
            let mut settings = Settings::read(&record(), Place::Pictures).expect("read");
            settings.tidy(&mut picture).expect("left alone");
            assert_eq!(picture, whole);
        }
    }

    #[test]
    fn a_damaged_picture_is_left_as_it_is() {
        let [_, _, pps] = sets();
        let mut settings = Settings::read(&record(), Place::Description).expect("read");
        for bytes in [&[][..], &[0, 0], &[0, 0, 0, 9, 1], &[255; 9]] {
            let mut picture = bytes.to_vec();
            settings.tidy(&mut picture).expect("left alone");
            assert_eq!(picture, bytes);
        }
        // Nothing would be left of this one.
        let mut picture = measured(4, &[&pps]);
        assert_eq!(settings.tidy(&mut picture), Err(Changed));
    }
}
