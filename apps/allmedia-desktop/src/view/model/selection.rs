//! Which rows are selected, and where the keyboard is among them.

use std::collections::HashSet;

use allmedia_core::JobId;

/// Which rows are selected, by download, so an update, a filter or a new
/// row on top changes nothing about it.
///
/// Rows a filter hides stay selected and are selected again when it shows
/// them, but nothing acts on what cannot be seen: every action takes
/// [`Selection::shown`], and a new selection made by hand starts from the
/// rows on screen. `order` is always the rows on screen, from the top.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::view) struct Selection {
    ids: HashSet<JobId>,
    /// Where a range starts: the row last clicked or moved to.
    anchor: Option<JobId>,
    /// The row the keyboard is on.
    cursor: Option<JobId>,
}

/// Which way an arrow key moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::view) enum Step {
    Up,
    Down,
}

impl Selection {
    pub(in crate::view) fn contains(&self, id: JobId) -> bool {
        self.ids.contains(&id)
    }

    pub(in crate::view) fn cursor(&self) -> Option<JobId> {
        self.cursor
    }

    /// The selected rows that are on screen, from the top.
    pub(in crate::view) fn shown(&self, order: &[JobId]) -> Vec<JobId> {
        let selected = order.iter().filter(|id| self.ids.contains(id));
        selected.copied().collect()
    }

    /// A click: this row and no other.
    pub(in crate::view) fn select(&mut self, id: JobId) {
        self.ids = HashSet::from([id]);
        self.anchor = Some(id);
        self.cursor = Some(id);
    }

    /// A click with the platform's modifier: this row changes, the others
    /// on screen stay as they are.
    pub(in crate::view) fn toggle(&mut self, id: JobId, order: &[JobId]) {
        self.ids = self.shown(order).into_iter().collect();
        if !self.ids.remove(&id) {
            self.ids.insert(id);
        }
        self.anchor = Some(id);
        self.cursor = Some(id);
    }

    /// A click with Shift: every row from the one last chosen to this one.
    /// The start stays, so a second Shift-click changes the same range.
    pub(in crate::view) fn select_to(&mut self, id: JobId, order: &[JobId]) {
        let place = |id| order.iter().position(|&other| other == id);
        let start = self.anchor.and_then(place);
        let (Some(start), Some(end)) = (start, place(id)) else {
            return self.select(id);
        };
        let range = start.min(end)..=start.max(end);
        self.ids = order[range].iter().copied().collect();
        self.cursor = Some(id);
    }

    pub(in crate::view) fn select_all(&mut self, order: &[JobId]) {
        self.ids = order.iter().copied().collect();
        let on_screen = |id: &JobId| order.contains(id);
        self.anchor = self.anchor.filter(on_screen).or(order.first().copied());
        self.cursor = self.cursor.filter(on_screen).or(order.first().copied());
    }

    /// The keyboard arrives in the list: on the selected row it was on, else
    /// on the first selected row. With none selected it selects the first
    /// row. Returns the row it is on.
    pub(in crate::view) fn land(&mut self, order: &[JobId]) -> Option<JobId> {
        let shown = self.shown(order);
        let on = self.cursor.filter(|id| shown.contains(id));
        if let Some(id) = on.or(shown.first().copied()) {
            self.cursor = Some(id);
            return Some(id);
        }
        let id = order.first().copied()?;
        self.select(id);
        Some(id)
    }

    /// An arrow key: the next row that way and no other, stopping at the
    /// ends. When the row the keyboard is on is not selected (its
    /// neighbour left, or it was just taken out of the selection), the
    /// first press selects it. Returns the row it is on.
    pub(in crate::view) fn step(&mut self, step: Step, order: &[JobId]) -> Option<JobId> {
        let at = self
            .cursor
            .and_then(|id| order.iter().position(|&other| other == id));
        let Some(at) = at else {
            return self.land(order);
        };
        let to = if !self.ids.contains(&order[at]) {
            at
        } else {
            match step {
                Step::Up => at.saturating_sub(1),
                Step::Down => (at + 1).min(order.len() - 1),
            }
        };
        self.select(order[to]);
        Some(order[to])
    }

    /// The rows on screen were `before` and are `after` now: one left the
    /// list or the filter. The keyboard, and the start of a range, go from
    /// it to the row that takes its place. That one is not selected: a key
    /// pressed twice must not act on a row nobody chose.
    pub(in crate::view) fn follow(&mut self, before: &[JobId], after: &[JobId]) {
        for place in [&mut self.anchor, &mut self.cursor] {
            let Some(at) = place.and_then(|id| before.iter().position(|&other| other == id)) else {
                continue;
            };
            // The row itself, if it is still there.
            let (above, below) = before.split_at(at);
            let next = below.iter().chain(above.iter().rev());
            if let Some(&id) = next.into_iter().find(|id| after.contains(id)) {
                *place = Some(id);
            }
        }
    }

    /// A download is gone. Asked after [`Selection::follow`], so the
    /// keyboard has left it if there is another row to be on.
    pub(in crate::view) fn forget(&mut self, id: JobId) {
        self.ids.remove(&id);
        self.anchor = self.anchor.filter(|&other| other != id);
        self.cursor = self.cursor.filter(|&other| other != id);
    }

    /// The list was read again: what is no longer in it is forgotten.
    pub(in crate::view) fn keep(&mut self, exists: impl Fn(JobId) -> bool) {
        self.ids.retain(|&id| exists(id));
        self.anchor = self.anchor.filter(|&id| exists(id));
        self.cursor = self.cursor.filter(|&id| exists(id));
    }
}
