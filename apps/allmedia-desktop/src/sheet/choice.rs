//! What is chosen in the sheet, and how the keys and the mouse move it. No
//! drawing here.

use std::collections::{HashMap, VecDeque};

use super::offer::{Offer, Preset, Reason, Size};
use crate::ui::Check;

/// What to download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Preset(Preset),
    /// One format of the table, by its id.
    Format(String),
    /// Some of several videos, by their places in the offer, each in the
    /// best quality that fits the preset.
    Items {
        items: Vec<usize>,
        preset: Preset,
    },
}

/// A row of the one radio group: the presets, then the formats table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Row {
    Preset(usize),
    Format(usize),
}

/// The state of the sheet's choices. Nothing in it can be a row that is not
/// available.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Choosing {
    row: Option<Row>,
    table_open: bool,
    /// One for each of several videos.
    ticked: Vec<bool>,
}

impl Choosing {
    /// The default preset, or the next best thing that is there, and every
    /// video.
    pub(super) fn new(offer: &Offer, default: Preset) -> Self {
        let row = first_row(offer, default);
        Self {
            row,
            table_open: matches!(row, Some(Row::Format(_))),
            ticked: offer.videos().iter().map(|v| v.reason.is_none()).collect(),
        }
    }

    /// The same choice in a fresh offer. What is not there any more falls
    /// back to the default.
    pub(super) fn renewed(&self, old: &Offer, new: &Offer, default: Preset) -> Self {
        let mut fresh = Self::new(new, default);
        let same = match self.row {
            Some(Row::Preset(ix)) => {
                let preset = old.presets[ix].preset;
                let at = new.presets.iter().position(|p| p.preset == preset);
                at.map(Row::Preset)
            }
            Some(Row::Format(ix)) => {
                let id = &old.formats()[ix].id;
                let at = new.formats().iter().position(|f| f.id == *id);
                at.map(Row::Format)
            }
            None => None,
        };
        fresh.table_open |= self.table_open && !new.formats().is_empty();
        if let Some(row) = same {
            fresh.choose(new, row);
        }

        // A list can hold one video twice: they are matched in their order.
        let mut before: HashMap<&str, VecDeque<bool>> = HashMap::new();
        for (video, ticked) in old.videos().iter().zip(&self.ticked) {
            // What could not be ticked says nothing about what is wanted.
            if video.reason.is_none() {
                before.entry(&video.key).or_default().push_back(*ticked);
            }
        }
        for (video, ticked) in new.videos().iter().zip(&mut fresh.ticked) {
            let was = before.get_mut(&*video.key).and_then(VecDeque::pop_front);
            *ticked &= was.unwrap_or(true);
        }
        fresh
    }

    pub(super) fn row(&self) -> Option<Row> {
        self.row
    }

    pub(super) fn table_open(&self) -> bool {
        self.table_open
    }

    /// Takes a row, if it is there to be taken.
    pub(super) fn choose(&mut self, offer: &Offer, row: Row) {
        if !is_available(offer, row) {
            return;
        }
        self.row = Some(row);
        self.table_open |= matches!(row, Row::Format(_));
    }

    /// `row` has turned out not to be available, as `offer` says by now.
    /// Nothing takes its place: that would be a choice nobody made.
    pub(super) fn bar(&mut self, row: Row) {
        if self.row == Some(row) {
            self.row = None;
        }
    }

    /// The rows in sight that can be chosen: those of the table count while
    /// it is open.
    fn rows(&self, offer: &Offer) -> impl Iterator<Item = Row> {
        let table = if self.table_open {
            offer.formats().len()
        } else {
            0
        };
        (0..offer.presets.len())
            .map(Row::Preset)
            .chain((0..table).map(Row::Format))
            .filter(|row| is_available(offer, *row))
    }

    /// Whether the keys have a row to go to.
    pub(super) fn has_rows(&self, offer: &Offer) -> bool {
        self.rows(offer).next().is_some()
    }

    /// Goes to the next row that can be chosen, or the one before. It stops
    /// at the ends: going round would throw the sheet from its last row to
    /// its first.
    pub(super) fn step(&mut self, offer: &Offer, forward: bool) {
        let rows: Vec<Row> = self.rows(offer).collect();
        let at = self.row.and_then(|row| rows.iter().position(|r| *r == row));
        let next = match (at, forward) {
            (None, true) => 0,
            (None, false) => rows.len().saturating_sub(1),
            (Some(at), true) => at + 1,
            (Some(0), false) => return,
            (Some(at), false) => at - 1,
        };
        if let Some(row) = rows.get(next) {
            self.row = Some(*row);
        }
    }

    /// Opens or closes the formats table. A choice that would go out of
    /// sight with it goes back to a preset: what is downloaded is always
    /// something the sheet shows. Without a preset to go back to nothing is
    /// chosen, until the table opens again.
    pub(super) fn toggle_table(&mut self, offer: &Offer, default: Preset) {
        self.table_open = !self.table_open;
        if self.table_open {
            self.row = self.row.or_else(|| first_row(offer, default));
        } else if matches!(self.row, Some(Row::Format(_))) {
            self.row = first_row(offer, default).filter(|row| matches!(row, Row::Preset(_)));
        }
    }

    pub(super) fn is_ticked(&self, video: usize) -> bool {
        self.ticked.get(video).copied().unwrap_or_default()
    }

    pub(super) fn ticked(&self) -> usize {
        self.ticked.iter().filter(|ticked| **ticked).count()
    }

    pub(super) fn tick(&mut self, offer: &Offer, video: usize) {
        if offer
            .videos()
            .get(video)
            .is_some_and(|v| v.reason.is_none())
        {
            self.ticked[video] = !self.ticked[video];
        }
    }

    /// What the box over the list shows. Videos that can't be ticked don't
    /// count.
    pub(super) fn all(&self, offer: &Offer) -> Check {
        let available = offer.videos().iter().filter(|v| v.reason.is_none());
        match self.ticked() {
            0 => Check::Off,
            ticked if ticked == available.count() => Check::On,
            _ => Check::Mixed,
        }
    }

    /// A press on that box: all of them, or none when all are ticked.
    pub(super) fn tick_all(&mut self, offer: &Offer) {
        let on = self.all(offer) != Check::On;
        for (video, ticked) in offer.videos().iter().zip(&mut self.ticked) {
            *ticked = on && video.reason.is_none();
        }
    }

    /// The answer, or `None` while there is nothing to download.
    pub(super) fn choice(&self, offer: &Offer) -> Option<Choice> {
        let row = self.row?;
        let preset = match row {
            Row::Format(ix) => return Some(Choice::Format(offer.formats()[ix].id.clone())),
            Row::Preset(ix) => offer.presets[ix].preset,
        };
        if !offer.is_several() {
            return Some(Choice::Preset(preset));
        }
        let items: Vec<usize> = (0..self.ticked.len())
            .filter(|ix| self.ticked[*ix])
            .collect();
        (!items.is_empty()).then_some(Choice::Items { items, preset })
    }

    /// How large the download would be.
    pub(super) fn size(&self, offer: &Offer) -> Size {
        match self.row {
            None => Size::Unknown,
            Some(Row::Format(ix)) => offer.formats()[ix].size,
            Some(Row::Preset(ix)) if offer.is_several() => self.total(offer, ix),
            Some(Row::Preset(ix)) => offer.presets[ix].size,
        }
    }

    /// What the download takes at the least: the part of its size that is
    /// known.
    pub(super) fn known_bytes(&self, offer: &Offer) -> u64 {
        match self.row {
            Some(Row::Preset(ix)) if offer.is_several() => self
                .ticked_sizes(offer, ix)
                .filter_map(Size::bytes)
                .fold(0, u64::saturating_add),
            _ => self.size(offer).bytes().unwrap_or(0),
        }
    }

    /// What the ticked videos take with the preset in this row. One unknown
    /// size makes the total unknown: a sum of the others would be too low.
    pub(super) fn total(&self, offer: &Offer, preset: usize) -> Size {
        self.ticked_sizes(offer, preset)
            .reduce(Size::plus)
            .unwrap_or(Size::Unknown)
    }

    fn ticked_sizes(&self, offer: &Offer, preset: usize) -> impl Iterator<Item = Size> {
        offer
            .videos()
            .iter()
            .zip(&self.ticked)
            .filter(|(_, ticked)| **ticked)
            .map(move |(video, _)| video.sizes.get(preset).copied().unwrap_or(Size::Unknown))
    }
}

/// The preset that is chosen when the sheet opens. When it can't be had,
/// the first that can; without any, the first format.
fn first_row(offer: &Offer, default: Preset) -> Option<Row> {
    let presets = || (0..offer.presets.len()).filter(|ix| offer.presets[*ix].reason.is_none());
    presets()
        .find(|ix| offer.presets[*ix].preset == default)
        .or_else(|| presets().next())
        .map(Row::Preset)
        .or_else(|| {
            let format = offer.formats().iter().position(|f| f.reason.is_none());
            format.map(Row::Format)
        })
}

fn is_available(offer: &Offer, row: Row) -> bool {
    let reason: Option<&Option<Reason>> = match row {
        Row::Preset(ix) => offer.presets.get(ix).map(|preset| &preset.reason),
        Row::Format(ix) => offer.formats().get(ix).map(|format| &format.reason),
    };
    matches!(reason, Some(None))
}
