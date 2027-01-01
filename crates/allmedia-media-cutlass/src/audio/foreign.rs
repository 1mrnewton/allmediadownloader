//! Telling sound that is not taken from sound that is damaged.
//!
//! A damaged frame of AAC-LC reads like anything. Of frames filled with noise
//! two in five seem to hold something the decoder doesn't know: another
//! channel to mix in, a layout of channels, or the upper half of HE-AAC. So one
//! frame that says so proves nothing. Sound that is of such a kind says the
//! same in one frame after the other.
//!
//! So do frames that were overwritten with one byte over and over, if that
//! happens to read as something: 0x55 as a channel to mix in, 0xAA as a layout.
//! Of all bytes, the odd ones from 0xC3 to 0xDF read as HE-AAC that way,
//! and a longer stretch of those is still taken for it.

/// The upper half of HE-AAC, in the decoder's word. It may start anywhere in
/// sound that says it is AAC-LC, and all that follows has it.
const SBR: &str = "sbr";

/// So many frames in a row that have it are no damage. The likeliest thing comes
/// up in one of six frames of noise, so in eight in a row about once in a
/// million. Of anything else a row proves nothing: the settings say how the
/// channels are laid out, and there the share of all frames decides.
const IN_A_ROW: u32 = 8;

/// Nor is it damage when more than one in so many of all frames asks for the
/// same, even with others between them.
const ONE_IN: u64 = 8;

/// But of a short file it takes this many.
const FEWEST: u64 = 3;

/// What the frames so far asked for that the decoder does not do, in its words.
#[derive(Debug, Default)]
pub(super) struct Foreign {
    frames: u64,
    /// How many asked for each. The decoder knows a handful.
    asked: Vec<(&'static str, u64)>,
    /// What the last frame asked for, and how many in a row have.
    last: Option<&'static str>,
    row: u32,
}

impl Foreign {
    /// Takes note of a frame, and of what it asked for if it did.
    pub(super) fn saw(&mut self, what: Option<&'static str>) {
        self.frames += 1;
        self.row = match what {
            Some(_) if what == self.last => self.row + 1,
            Some(_) => 1,
            None => 0,
        };
        self.last = what;
        let Some(what) = what else {
            return;
        };
        match self.asked.iter_mut().find(|(known, _)| *known == what) {
            Some((_, times)) => *times += 1,
            None => self.asked.push((what, 1)),
        }
    }

    /// What the last frames asked for, when they were too many to be damaged.
    pub(super) fn in_a_row(&self) -> Option<&'static str> {
        self.last
            .filter(|what| *what == SBR && self.row >= IN_A_ROW)
    }

    /// What more than half of the frames asked for. That is for a look at the
    /// first few, which may be all there are.
    pub(super) fn mostly(&self) -> Option<&'static str> {
        let (what, times) = self.most()?;
        (times * 2 > self.frames).then_some(what)
    }

    /// What so many of all frames asked for that they are not damaged. That is
    /// for the end.
    pub(super) fn often(&self) -> Option<&'static str> {
        let (what, times) = self.most()?;
        (times >= FEWEST && times * ONE_IN > self.frames).then_some(what)
    }

    fn most(&self) -> Option<(&'static str, u64)> {
        self.asked.iter().copied().max_by_key(|(_, times)| *times)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saw(frames: &[Option<&'static str>]) -> Foreign {
        let mut foreign = Foreign::default();
        for frame in frames {
            foreign.saw(*frame);
        }
        foreign
    }

    #[test]
    fn eight_frames_of_he_aac_in_a_row_are_believed() {
        let (sbr, other) = (Some("sbr"), Some("coupling"));
        assert_eq!(saw(&[sbr; 7]).in_a_row(), None);
        assert_eq!(saw(&[sbr; 8]).in_a_row(), sbr);
        for between in [None, other] {
            let frames = [&[sbr; 7][..], &[between], &[sbr; 7]].concat();
            assert_eq!(saw(&frames).in_a_row(), None);
        }
        let later = [&[None; 100][..], &[other], &[sbr; 8]].concat();
        assert_eq!(saw(&later).in_a_row(), sbr);
        // One byte over and over may read as this.
        assert_eq!(saw(&[other; 40]).in_a_row(), None);
    }

    #[test]
    fn most_of_a_few_is_more_than_half() {
        let sbr = Some("sbr");
        assert_eq!(saw(&[]).mostly(), None);
        assert_eq!(saw(&[sbr]).mostly(), sbr);
        assert_eq!(saw(&[sbr, None]).mostly(), None);
        assert_eq!(saw(&[sbr, None, sbr]).mostly(), sbr);
        assert_eq!(saw(&[sbr, Some("coupling")]).mostly(), None);
    }

    #[test]
    fn what_comes_up_all_the_time_is_believed_in_the_end() {
        let sbr = Some("sbr");
        assert_eq!(saw(&[sbr, None, sbr]).often(), None);
        assert_eq!(saw(&[None, None, sbr].repeat(3)).often(), sbr);
        let one_in = |all: usize| [&vec![None; all - 1][..], &[sbr]].concat().repeat(10);
        assert_eq!(saw(&one_in(7)).often(), sbr);
        assert_eq!(saw(&one_in(8)).often(), None);
    }
}
