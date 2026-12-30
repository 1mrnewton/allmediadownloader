//! What is chosen in the sheet, and how the keys and the mouse move it. No
//! drawing here.

use std::collections::{HashMap, VecDeque};

use super::offer::{Offer, Preset, Reason, Size, VideoOffer};
use crate::ui::Check;

/// What to download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    Preset(Preset),
    /// One format of the table, by its id.
    Format(String),
    /// Some of several videos, by their [items](super::VideoOffer::item),
    /// each in the best quality that fits the preset. Files have no
    /// qualities, so of those there is none.
    Items {
        items: Vec<usize>,
        preset: Option<Preset>,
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
    /// The user has chosen the row, or what they chose has turned out not to
    /// be there. Otherwise it is the default, or the next best thing.
    is_own: bool,
    table_open: bool,
    /// One for each of several videos: whether it is wanted. One that can't
    /// be had with the preset is not ticked for as long.
    ticked: Vec<bool>,
}

impl Choosing {
    /// The default preset, or the next best thing that is there, and every
    /// video.
    pub(super) fn new(offer: &Offer, default: Preset) -> Self {
        let row = first_row(offer, default);
        Self {
            row,
            is_own: false,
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
        fresh.is_own = self.is_own;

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

    /// The same choice, now that more is known of the same offer. Where the
    /// default can't be had after all, the next best thing is chosen. Nothing
    /// takes the place of what the user has chosen.
    pub(super) fn refined(&self, old: &Offer, new: &Offer, default: Preset) -> Self {
        let mut fresh = self.renewed(old, new, default);
        if !self.is_own {
            fresh.row = first_row(new, default);
        } else if fresh.named(new) != self.named(old) {
            fresh.row = None;
        }
        fresh
    }

    /// The chosen row by what it stands for.
    fn named(&self, offer: &Offer) -> Option<Choice> {
        Some(match self.row? {
            Row::Preset(ix) => Choice::Preset(offer.presets[ix].preset),
            Row::Format(ix) => Choice::Format(offer.formats()[ix].id.clone()),
        })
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
        self.is_own = true;
        self.table_open |= matches!(row, Row::Format(_));
    }

    /// The chosen row has turned out not to be available. Nothing takes its
    /// place: that would be a choice nobody made.
    pub(super) fn choose_nothing(&mut self) {
        self.row = None;
        self.is_own = true;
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
            self.is_own = true;
        }
    }

    /// Opens or closes the formats table. A choice that would go out of
    /// sight with it goes back to a preset: what is downloaded is always
    /// something the sheet shows. Without a preset to go back to nothing is
    /// chosen, until the table opens again.
    pub(super) fn toggle_table(&mut self, offer: &Offer, default: Preset) {
        self.table_open = !self.table_open;
        if self.table_open && self.row.is_none() {
            self.row = first_row(offer, default);
            self.is_own = false;
        } else if !self.table_open && matches!(self.row, Some(Row::Format(_))) {
            self.row = first_row(offer, default).filter(|row| matches!(row, Row::Preset(_)));
            self.is_own = false;
        }
    }

    /// The preset that is chosen, by its place in the offer.
    pub(super) fn preset(&self) -> Option<usize> {
        match self.row? {
            Row::Preset(ix) => Some(ix),
            Row::Format(_) => None,
        }
    }

    /// Why this one of several videos can't be ticked now, if it can't.
    pub(super) fn why_not<'a>(&self, offer: &'a Offer, video: usize) -> Option<&'a Reason> {
        offer.videos().get(video)?.why_not(self.preset())
    }

    /// Whether any of the videos can be ticked now.
    pub(super) fn has_videos(&self, offer: &Offer) -> bool {
        let preset = self.preset();
        let mut videos = offer.videos().iter();
        videos.any(|video| video.why_not(preset).is_none())
    }

    /// The videos that are ticked: wanted, and there to be had.
    fn taken<'a>(&'a self, offer: &'a Offer) -> impl Iterator<Item = &'a VideoOffer> {
        self.taken_with(offer, self.preset())
    }

    /// Those that would be ticked if this preset were chosen.
    fn taken_with<'a>(
        &'a self,
        offer: &'a Offer,
        preset: Option<usize>,
    ) -> impl Iterator<Item = &'a VideoOffer> {
        let videos = offer.videos().iter().zip(&self.ticked);
        videos
            .filter(move |(video, ticked)| **ticked && video.why_not(preset).is_none())
            .map(|(video, _)| video)
    }

    /// The items of those that can be had with one preset or another, and
    /// that nobody wants.
    pub(super) fn unwanted(&self, offer: &Offer) -> Vec<usize> {
        let videos = offer.videos().iter().zip(&self.ticked);
        videos
            .filter(|(video, ticked)| !**ticked && video.reason.is_none())
            .filter_map(|(video, _)| video.item)
            .collect()
    }

    /// Those that are wanted, and can be had with another preset but not with
    /// this one: their items, and why.
    pub(super) fn lacking(&self, offer: &Offer, preset: Preset) -> Vec<(usize, Reason)> {
        let Some(at) = offer.presets.iter().position(|p| p.preset == preset) else {
            return Vec::new();
        };
        let videos = offer.videos().iter().zip(&self.ticked);
        videos
            .filter(|(video, ticked)| **ticked && video.reason.is_none())
            .filter_map(|(video, _)| {
                let reason = video.fits.get(at)?.reason.clone()?;
                Some((video.item?, reason))
            })
            .collect()
    }

    pub(super) fn is_ticked(&self, offer: &Offer, video: usize) -> bool {
        self.ticked.get(video) == Some(&true) && self.why_not(offer, video).is_none()
    }

    pub(super) fn ticked(&self, offer: &Offer) -> usize {
        self.taken(offer).count()
    }

    pub(super) fn tick(&mut self, offer: &Offer, video: usize) {
        if self.why_not(offer, video).is_none()
            && let Some(ticked) = self.ticked.get_mut(video)
        {
            *ticked = !*ticked;
        }
    }

    /// What the box over the list shows. Videos that can't be ticked don't
    /// count.
    pub(super) fn all(&self, offer: &Offer) -> Check {
        let preset = self.preset();
        let videos = offer.videos().iter();
        let available = videos.filter(|video| video.why_not(preset).is_none());
        match self.ticked(offer) {
            0 => Check::Off,
            ticked if ticked == available.count() => Check::On,
            _ => Check::Mixed,
        }
    }

    /// A press on that box: all of them, or none when all are ticked. It is a
    /// word about every video, also about those that can't be had with this
    /// quality: they come back with another one, and then as it was said here.
    pub(super) fn tick_all(&mut self, offer: &Offer) {
        let on = self.all(offer) != Check::On;
        for (video, ticked) in offer.videos().iter().zip(&mut self.ticked) {
            *ticked = on && video.reason.is_none();
        }
    }

    /// The answer, or `None` while there is nothing to download.
    pub(super) fn choice(&self, offer: &Offer) -> Option<Choice> {
        let preset = match self.row {
            Some(Row::Format(ix)) => {
                return Some(Choice::Format(offer.formats()[ix].id.clone()));
            }
            Some(Row::Preset(ix)) => Some(offer.presets[ix].preset),
            None if offer.is_of_files() => None,
            None => return None,
        };
        if !offer.is_several() {
            return preset.map(Choice::Preset);
        }
        let items: Vec<usize> = self.taken(offer).filter_map(|video| video.item).collect();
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

    /// What the videos take with the preset in this row, whichever is chosen
    /// now: those that would be ticked with it. One unknown size makes the
    /// total unknown: a sum of the others would be too low.
    pub(super) fn total(&self, offer: &Offer, preset: usize) -> Size {
        self.ticked_sizes(offer, preset)
            .reduce(Size::plus)
            .unwrap_or(Size::Unknown)
    }

    fn ticked_sizes<'a>(
        &'a self,
        offer: &'a Offer,
        preset: usize,
    ) -> impl Iterator<Item = Size> + 'a {
        self.taken_with(offer, Some(preset))
            .map(move |video| video.fits.get(preset).map_or(Size::Unknown, |fit| fit.size))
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
