//! The items of the sidebar: which downloads each holds, and how many.

use allmedia_core::{
    JobId,
    settings::{Category, OTHER},
};

use super::{Downloads, Known, Row, State};

/// The filters by state. Every state is in exactly one of the four below
/// All, so a download can always be found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum Filter {
    All,
    Active,
    Paused,
    Done,
    NeedsAttention,
}

impl Filter {
    pub(in crate::view) const EVERY: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Paused,
        Self::Done,
        Self::NeedsAttention,
    ];

    pub(in crate::view) fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Active",
            Self::Paused => "Paused",
            Self::Done => "Done",
            Self::NeedsAttention => "Needs attention",
        }
    }

    pub(in crate::view) fn icon(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::NeedsAttention => "warning",
        }
    }

    /// What the list says when this filter holds nothing. All has an empty
    /// state of its own.
    pub(in crate::view) fn empty_text(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Active => Some("Nothing is downloading."),
            Self::Paused => Some("No paused downloads."),
            Self::Done => Some("No finished downloads yet."),
            Self::NeedsAttention => Some("Nothing needs attention."),
        }
    }

    pub(in crate::view) fn matches(self, state: State) -> bool {
        self == Self::All || self == Self::of(state)
    }

    /// The one filter below All that holds this state.
    pub(super) fn of(state: State) -> Self {
        match state {
            // Waiting for a slot counts as active: it will start by itself.
            // Nobody has paused a download that waits for its quality.
            State::Queued
            | State::FindingMedia
            | State::GettingDetails
            | State::ChooseQuality
            | State::ChooseFiles
            | State::Checking
            | State::Downloading
            | State::Finishing
            | State::Seeding => Self::Active,
            State::Paused | State::Scheduled => Self::Paused,
            State::Done => Self::Done,
            State::NeedsFfmpeg | State::NoNetwork | State::DiskFull | State::Failed => {
                Self::NeedsAttention
            }
        }
    }
}

/// An item of the sidebar. One of them at a time says what the list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum NavItem {
    Filter(Filter),
    /// One of the user's categories, by its place among them.
    Category(usize),
    /// What no category takes.
    Other,
    /// Every torrent. None is in a category as well.
    Torrents,
}

impl From<Filter> for NavItem {
    fn from(filter: Filter) -> Self {
        Self::Filter(filter)
    }
}

impl NavItem {
    /// The same item after the categories have changed. `places` is where each
    /// of them is now ([`Downloads::set_categories`]). `None`: it is gone.
    pub(in crate::view) fn moved(self, places: &[Option<usize>]) -> Option<Self> {
        match self {
            Self::Category(at) => places.get(at).copied().flatten().map(Self::Category),
            _ => Some(self),
        }
    }

    /// What the list says when this item holds nothing. All has an empty state
    /// of its own.
    fn empty_text(self) -> Option<&'static str> {
        match self {
            Self::Filter(filter) => filter.empty_text(),
            Self::Category(_) | Self::Other | Self::Torrents => Some("Nothing here yet."),
        }
    }
}

/// How many downloads each item holds, counted in one pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::view) struct Counts {
    pub(in crate::view) all: usize,
    pub(in crate::view) active: usize,
    pub(in crate::view) paused: usize,
    pub(in crate::view) done: usize,
    pub(in crate::view) attention: usize,
    /// How many of those that need attention have failed for good.
    pub(in crate::view) failed: usize,
    /// In the order of the categories.
    pub(in crate::view) categories: Vec<usize>,
    pub(in crate::view) other: usize,
    pub(in crate::view) torrents: usize,
}

impl Counts {
    pub(in crate::view) fn of(&self, item: impl Into<NavItem>) -> usize {
        match item.into() {
            NavItem::Filter(Filter::All) => self.all,
            NavItem::Filter(Filter::Active) => self.active,
            NavItem::Filter(Filter::Paused) => self.paused,
            NavItem::Filter(Filter::Done) => self.done,
            NavItem::Filter(Filter::NeedsAttention) => self.attention,
            NavItem::Category(at) => self.categories.get(at).copied().unwrap_or(0),
            NavItem::Other => self.other,
            NavItem::Torrents => self.torrents,
        }
    }

    /// Counts a download in this state that is of this kind.
    fn add(&mut self, state: State, kind: NavItem) {
        self.all += 1;
        match Filter::of(state) {
            Filter::All => {}
            Filter::Active => self.active += 1,
            Filter::Paused => self.paused += 1,
            Filter::Done => self.done += 1,
            Filter::NeedsAttention => self.attention += 1,
        }
        if state == State::Failed {
            self.failed += 1;
        }
        match kind {
            NavItem::Filter(_) => {}
            NavItem::Category(at) => self.categories[at] += 1,
            NavItem::Other => self.other += 1,
            NavItem::Torrents => self.torrents += 1,
        }
    }
}

/// What the list area shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum Area {
    /// The downloads the item holds.
    Rows,
    /// Nothing at all: the list has not arrived, so there is nothing true
    /// to say about it.
    Blank,
    /// That the list could not be read.
    Unreadable,
    /// That there is no download yet, under whatever item.
    NoDownloads,
    /// One line: there are downloads, and none of them under this item.
    EmptyFilter(&'static str),
}

impl Downloads {
    /// The items of the sidebar, from the top. Until the core has told its
    /// settings nobody knows the categories, and there are the filters alone.
    pub(in crate::view) fn nav(&self) -> Vec<NavItem> {
        let mut items = Filter::EVERY.map(NavItem::Filter).to_vec();
        if let Some(categories) = &self.categories {
            items.extend((0..categories.len()).map(NavItem::Category));
            items.extend([NavItem::Other, NavItem::Torrents]);
        }
        items
    }

    /// The category at this place among the user's.
    pub(in crate::view) fn category(&self, at: usize) -> Option<&Category> {
        self.categories.as_ref()?.get(at)
    }

    pub(in crate::view) fn nav_label(&self, item: NavItem) -> &str {
        match item {
            NavItem::Filter(filter) => filter.label(),
            NavItem::Category(at) => self.category(at).map_or("", |one| &one.name),
            NavItem::Other => OTHER,
            NavItem::Torrents => "Torrents",
        }
    }

    /// Takes the user's categories. Returns where each of those before is now,
    /// or `None` if nothing about them has changed.
    ///
    /// They have no number of their own, so one with a new name is known by
    /// its place: a name is changed alone. Its downloads get the new name here
    /// at once, ahead of the core, which tells it of each.
    pub(in crate::view) fn set_categories(
        &mut self,
        now: &[Category],
    ) -> Option<Vec<Option<usize>>> {
        if self.categories.as_deref() == Some(now) {
            return None;
        }
        let before = self.categories.replace(now.to_vec()).unwrap_or_default();
        let place = |list: &[Category], name: &str| list.iter().position(|one| one.name == name);
        let renamed = |at: usize| {
            let (was, is) = (&before[at], now.get(at)?);
            let is_new = place(&before, &is.name).is_none();
            (before.len() == now.len() && is_new && was.kind == is.kind).then_some(at)
        };
        let places: Vec<_> = before
            .iter()
            .enumerate()
            .map(|(at, one)| place(now, &one.name).or_else(|| renamed(at)))
            .collect();
        for row in &mut self.rows {
            if let Some(name) = &mut row.job.details.category
                && let Some(Some(to)) = place(&before, name).map(|at| places[at])
            {
                name.clone_from(&now[to].name);
            }
        }
        Some(places)
    }

    /// The one item below the filters that holds this download. What the core
    /// has in a category that is gone belongs to none until it says more.
    fn kind_of(&self, row: &Row) -> NavItem {
        if row.is_torrent() {
            return NavItem::Torrents;
        }
        let (categories, name) = (&self.categories, &row.job.details.category);
        let place = categories.as_ref().zip(name.as_ref());
        place
            .and_then(|(all, name)| all.iter().position(|one| one.name == *name))
            .map_or(NavItem::Other, NavItem::Category)
    }

    fn holds(&self, item: NavItem, row: &Row) -> bool {
        match item {
            NavItem::Filter(filter) => filter.matches(row.state()),
            kind => kind == self.kind_of(row),
        }
    }

    pub(in crate::view) fn area(&self, item: impl Into<NavItem>) -> Area {
        let item = item.into();
        match self.known {
            Known::NotYet => Area::Blank,
            Known::Unreadable => Area::Unreadable,
            Known::Yes if self.rows.iter().any(|row| self.holds(item, row)) => Area::Rows,
            Known::Yes => match item.empty_text() {
                Some(text) if !self.rows.is_empty() => Area::EmptyFilter(text),
                _ => Area::NoDownloads,
            },
        }
    }

    /// The downloads an item holds, in the order they are listed.
    pub(in crate::view) fn order(&self, item: impl Into<NavItem>) -> Vec<JobId> {
        let visible = self.visible(item);
        visible.into_iter().map(|i| self.rows[i].job.id).collect()
    }

    pub(in crate::view) fn counts(&self) -> Counts {
        let mut counts = Counts {
            categories: vec![0; self.categories.as_ref().map_or(0, Vec::len)],
            ..Counts::default()
        };
        for row in &self.rows {
            counts.add(row.state(), self.kind_of(row));
        }
        counts
    }

    /// Indices of the rows an item holds, newest first.
    pub(in crate::view) fn visible(&self, item: impl Into<NavItem>) -> Vec<usize> {
        let item = item.into();
        (0..self.rows.len())
            .rev()
            .filter(|&i| self.holds(item, &self.rows[i]))
            .collect()
    }
}
