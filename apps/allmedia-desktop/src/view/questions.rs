//! Which downloads the user is asked about, in which order, and when a format
//! sheet may open for one (§5.10.1). Plain data: the window tells what
//! happened and what is open, and does what comes out.
//!
//! A sheet opens by itself only for links that were added while the window
//! was there to see it. Whatever waits from before, or was passed by, waits
//! in its row until somebody opens it by hand.

use std::collections::VecDeque;

use allmedia_core::JobId;

/// Links added within this of each other were added together: those of one
/// command line, or of one press in the browser. The core has no word for
/// it, so the time of adding has to tell. Nobody pastes two links this fast.
const TOGETHER_MS: u64 = 250;

/// How far a download is on its way to a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    /// Its page has not been read, and it waits its turn.
    Queued,
    /// Its page is being read.
    Reading,
    /// It has been read and waits for its quality.
    Waits,
    /// There is nothing to ask about it: it downloads, has failed, was
    /// stopped, or is gone.
    Settled,
}

/// Who opened a sheet, which decides what Cancel does with the download.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Opened {
    ByItself,
    /// From the row, the banner, a menu or a key.
    ByHand,
}

/// What is going on in the window as a sheet is about to open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Around {
    /// The window is the active one.
    pub(super) in_front: bool,
    /// A sheet, a dialog or a menu is open.
    pub(super) is_occupied: bool,
    pub(super) field_is_empty: bool,
    /// The link field holds something else than when the sheet was asked for:
    /// the user has gone on to another link.
    pub(super) field_has_changed: bool,
}

impl Opened {
    /// A sheet never opens under the user's hands.
    pub(super) fn may_open(self, around: Around) -> bool {
        let is_free = !around.is_occupied;
        match self {
            Self::ByItself => is_free && around.in_front && around.field_is_empty,
            // Asked for a moment ago. The page may take a while to answer.
            Self::ByHand => is_free && !around.field_has_changed,
        }
    }
}

/// What Cancel in the sheet does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cancelled {
    /// The user did not want this download after all.
    Remove(JobId),
    /// It goes on waiting in its row.
    KeepWaiting,
}

#[derive(Debug)]
pub(super) struct Questions {
    /// The batches of which something is still to be read.
    batches: Vec<Batch>,
    round: Option<Round>,
    /// [`TOGETHER_MS`], but for a test that can't tell how long it takes to
    /// add two links.
    together_ms: u64,
}

impl Default for Questions {
    fn default() -> Self {
        Self {
            batches: Vec::new(),
            round: None,
            together_ms: TOGETHER_MS,
        }
    }
}

/// Links that were added together, in that order.
#[derive(Debug)]
struct Batch {
    /// When the last of them was added, in Unix milliseconds.
    last_at: i64,
    links: Vec<(JobId, Stage)>,
    /// Those that wait are no secret any more: the rest will take long.
    is_told: bool,
}

impl Batch {
    fn has(&self, stage: Stage) -> bool {
        self.links.iter().any(|link| link.1 == stage)
    }

    fn holds(&self, id: JobId) -> bool {
        self.links.iter().any(|link| link.0 == id)
    }

    /// Whether some of it waits for the user, and the rest for its turn.
    fn may_be_stuck(&self) -> bool {
        !self.is_told && self.has(Stage::Waits) && !self.has(Stage::Reading)
    }
}

/// The downloads that are asked about one after another.
#[derive(Debug)]
struct Round {
    now: JobId,
    next: VecDeque<JobId>,
    opened: Opened,
}

impl Questions {
    /// From now on every link counts as added together with the one before,
    /// however long that took.
    #[cfg(test)]
    pub(super) fn take_all_together(&mut self) {
        self.together_ms = u64::MAX;
    }

    /// A link was added, at this time in Unix milliseconds.
    pub(super) fn added(&mut self, id: JobId, at: i64) {
        let link = (id, Stage::Queued);
        match self.batches.last_mut() {
            Some(batch) if at.abs_diff(batch.last_at) <= self.together_ms => {
                batch.last_at = batch.last_at.max(at);
                batch.links.push(link);
            }
            _ => self.batches.push(Batch {
                last_at: at,
                links: vec![link],
                is_told: false,
            }),
        }
    }

    /// A download is at this stage now. Returns those that a sheet may open
    /// for by itself now, if the window lets it: they come out once, when the
    /// last link of their batch has been read.
    pub(super) fn note(&mut self, id: JobId, stage: Stage) -> Vec<JobId> {
        if stage != Stage::Waits
            && let Some(round) = &mut self.round
        {
            round.next.retain(|other| *other != id);
        }
        let Some(at) = self.batches.iter().position(|batch| batch.holds(id)) else {
            return Vec::new();
        };
        let batch = &mut self.batches[at];
        for link in batch.links.iter_mut().filter(|link| link.0 == id) {
            link.1 = stage;
        }
        if batch.has(Stage::Queued) || batch.has(Stage::Reading) {
            return Vec::new();
        }
        let read = self.batches.remove(at).links.into_iter();
        read.filter(|link| link.1 == Stage::Waits)
            .map(|link| link.0)
            .collect()
    }

    /// The list was read anew, and `stage` tells where each download is now.
    /// Nothing opens by itself for what was missed.
    pub(super) fn catch_up(&mut self, stage: impl Fn(JobId) -> Stage) {
        let ids: Vec<JobId> = self
            .batches
            .iter()
            .flat_map(|batch| batch.links.iter().map(|link| link.0))
            .collect();
        for id in ids {
            self.note(id, stage(id));
        }
    }

    /// The rest of a batch can wait for its turn as long as a download takes,
    /// and what of it waits for the user is not kept from them that long.
    /// `is_blocked` tells whether something is in front of the queue that is
    /// not just being read.
    pub(super) fn tell_of_stuck(&mut self, is_blocked: impl FnOnce() -> bool) {
        if self.batches.iter().any(Batch::may_be_stuck) && is_blocked() {
            for batch in self.batches.iter_mut().filter(|batch| batch.may_be_stuck()) {
                batch.is_told = true;
            }
        }
    }

    /// Whether the download waits for others of its batch to be read, and may
    /// be asked about in a moment without anybody's doing.
    pub(super) fn is_held(&self, id: JobId) -> bool {
        let mut held = self.batches.iter().filter(|batch| !batch.is_told);
        held.any(|batch| batch.holds(id))
    }

    // ---- a round of sheets --------------------------------------------------

    /// Begins to ask about these, one after another, in place of whatever was
    /// being asked. Returns the first.
    pub(super) fn begin(&mut self, ids: Vec<JobId>, opened: Opened) -> Option<JobId> {
        let mut next = VecDeque::from(ids);
        self.round = next.pop_front().map(|now| Round { now, next, opened });
        let (id, _) = self.now()?;
        self.take_out_of_batch(id);
        Some(id)
    }

    /// Somebody has a sheet for it before the rest of its batch was read. So
    /// none opens by itself for it any more.
    fn take_out_of_batch(&mut self, id: JobId) {
        for batch in &mut self.batches {
            batch.links.retain(|link| link.0 != id);
        }
    }

    /// The download that is being asked about.
    pub(super) fn now(&self) -> Option<(JobId, Opened)> {
        self.round.as_ref().map(|round| (round.now, round.opened))
    }

    /// Goes on to the next one that still waits. Without one the round is
    /// over.
    pub(super) fn go_on(&mut self, waits: impl Fn(JobId) -> bool) -> Option<(JobId, Opened)> {
        let mut round = self.round.take()?;
        while let Some(id) = round.next.pop_front() {
            if waits(id) {
                round.now = id;
                self.round = Some(round);
                self.take_out_of_batch(id);
                return self.now();
            }
        }
        None
    }

    /// Ends the round. Those that were not asked about go on waiting.
    pub(super) fn stop(&mut self) {
        self.round = None;
    }

    /// The sheet was cancelled. One that was opened by hand was one too many,
    /// and no other follows it. One that opened by itself stood for the link,
    /// and the next link is another matter.
    pub(super) fn cancel(&mut self) -> Cancelled {
        match self.now() {
            Some((id, Opened::ByItself)) => Cancelled::Remove(id),
            _ => {
                self.stop();
                Cancelled::KeepWaiting
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids<const N: usize>() -> [JobId; N] {
        [(); N].map(|()| JobId::new())
    }

    /// Nothing is in the way of a sheet.
    const CLEAR: Around = Around {
        in_front: true,
        is_occupied: false,
        field_is_empty: true,
        field_has_changed: false,
    };

    #[test]
    fn a_link_is_asked_about_once_it_has_been_read() {
        let mut questions = Questions::default();
        let [id] = ids();
        questions.added(id, 5000);
        assert_eq!(questions.note(id, Stage::Reading), []);
        assert_eq!(questions.note(id, Stage::Waits), [id]);
        // Once: later news of it opens nothing.
        assert_eq!(questions.note(id, Stage::Waits), []);
    }

    #[test]
    fn links_added_together_are_asked_about_when_the_last_was_read() {
        let mut questions = Questions::default();
        let [first, file, second, broken] = ids();
        for (at, id) in [first, file, second, broken].into_iter().enumerate() {
            questions.added(id, 5000 + 200 * at as i64);
        }
        assert_eq!(questions.note(second, Stage::Waits), []);
        assert_eq!(questions.note(file, Stage::Settled), []);
        assert_eq!(questions.note(first, Stage::Waits), []);
        assert!(questions.is_held(first));
        // In the order they were added, whichever was read first.
        assert_eq!(questions.note(broken, Stage::Settled), [first, second]);
        assert!(!questions.is_held(first));
    }

    #[test]
    fn a_batch_that_waits_for_its_turn_is_no_secret() {
        let mut questions = Questions::default();
        let [video, file, late] = ids();
        for id in [video, file, late] {
            questions.added(id, 5000);
        }
        let tell = |questions: &mut Questions, is_blocked| {
            questions.tell_of_stuck(|| is_blocked);
            questions.is_held(video)
        };
        questions.note(video, Stage::Waits);
        // The next in the queue is about to be read, or is.
        assert!(tell(&mut questions, false));
        questions.note(file, Stage::Reading);
        assert!(tell(&mut questions, true));
        // It downloads now, and the last one waits for that.
        questions.note(file, Stage::Settled);
        assert!(tell(&mut questions, false));
        assert!(!tell(&mut questions, true));
        // What was told is not taken back.
        questions.note(late, Stage::Reading);
        assert!(!tell(&mut questions, false));
        // The sheet still comes when all of them have been read.
        assert_eq!(questions.note(late, Stage::Waits), [video, late]);
    }

    #[test]
    fn what_was_asked_about_by_hand_is_not_asked_about_by_itself() {
        let mut questions = Questions::default();
        let [first, second, late] = ids();
        for id in [first, second, late] {
            questions.added(id, 5000);
        }
        questions.note(first, Stage::Waits);
        questions.note(second, Stage::Waits);
        questions.begin(vec![first, second], Opened::ByHand);
        questions.go_on(|_| true);
        assert_eq!(questions.cancel(), Cancelled::KeepWaiting);
        assert!(!questions.is_held(first) && !questions.is_held(second));
        assert_eq!(questions.note(late, Stage::Waits), [late]);
    }

    #[test]
    fn links_added_one_after_another_do_not_wait_for_each_other() {
        let mut questions = Questions::default();
        let [first, second] = ids();
        questions.added(first, 5000);
        questions.added(second, 5251);
        assert_eq!(questions.note(second, Stage::Waits), [second]);
        assert_eq!(questions.note(first, Stage::Waits), [first]);
        // Also when the clock was set back between them.
        let [first, second] = ids();
        questions.added(first, 9000);
        questions.added(second, 2000);
        assert_eq!(questions.note(second, Stage::Waits), [second]);
    }

    #[test]
    fn a_link_that_went_away_holds_up_no_other() {
        let mut questions = Questions::default();
        let [first, second] = ids();
        questions.added(first, 5000);
        questions.added(second, 5000);
        assert_eq!(questions.note(first, Stage::Waits), []);
        assert_eq!(questions.note(second, Stage::Settled), [first]);
        // Nor is one asked about that went away after it was read.
        let [first, second] = ids();
        questions.added(first, 9000);
        questions.added(second, 9000);
        questions.note(first, Stage::Waits);
        questions.note(first, Stage::Settled);
        assert_eq!(questions.note(second, Stage::Waits), [second]);
    }

    #[test]
    fn what_waits_from_an_earlier_run_opens_nothing() {
        let mut questions = Questions::default();
        let [old] = ids();
        assert_eq!(questions.note(old, Stage::Waits), []);
        // It is the same after it was missed in the middle of things.
        let [missed] = ids();
        questions.added(missed, 5000);
        questions.catch_up(|_| Stage::Waits);
        assert_eq!(questions.note(missed, Stage::Waits), []);
    }

    #[test]
    fn a_sheet_opens_by_itself_only_when_nothing_is_in_the_way() {
        let itself = Opened::ByItself;
        assert!(itself.may_open(CLEAR));
        for around in [
            Around {
                in_front: false,
                ..CLEAR
            },
            Around {
                is_occupied: true,
                ..CLEAR
            },
            Around {
                field_is_empty: false,
                ..CLEAR
            },
        ] {
            assert!(!itself.may_open(around), "{around:?}");
        }
    }

    #[test]
    fn a_sheet_opened_by_hand_minds_only_what_came_since() {
        let hand = Opened::ByHand;
        // The next link stands in the field, and stood there before.
        assert!(hand.may_open(Around {
            field_is_empty: false,
            ..CLEAR
        }));
        assert!(hand.may_open(Around {
            in_front: false,
            ..CLEAR
        }));
        assert!(!hand.may_open(Around {
            field_has_changed: true,
            ..CLEAR
        }));
        assert!(!hand.may_open(Around {
            is_occupied: true,
            ..CLEAR
        }));
    }

    #[test]
    fn those_that_wait_are_asked_about_one_after_another() {
        let mut questions = Questions::default();
        let [first, second, third] = ids();
        let begun = questions.begin(vec![first, second, third], Opened::ByHand);
        assert_eq!(begun, Some(first));
        assert_eq!(questions.now(), Some((first, Opened::ByHand)));
        // The second has been answered elsewhere.
        let next = questions.go_on(|id| id != second);
        assert_eq!(next, Some((third, Opened::ByHand)));
        assert_eq!(questions.go_on(|_| true), None);
        assert_eq!(questions.now(), None);
        assert_eq!(questions.begin(Vec::new(), Opened::ByHand), None);
    }

    #[test]
    fn one_that_no_longer_waits_leaves_the_round() {
        let mut questions = Questions::default();
        let [first, second] = ids();
        questions.begin(vec![first, second], Opened::ByItself);
        questions.note(second, Stage::Settled);
        assert_eq!(questions.go_on(|_| true), None);
    }

    #[test]
    fn cancel_removes_what_opened_by_itself_and_nothing_else() {
        let mut questions = Questions::default();
        let [first, second] = ids();
        questions.begin(vec![first, second], Opened::ByItself);
        assert_eq!(questions.cancel(), Cancelled::Remove(first));
        // The other link has a sheet of its own.
        let next = questions.go_on(|_| true);
        assert_eq!(next, Some((second, Opened::ByItself)));

        questions.begin(vec![first, second], Opened::ByHand);
        assert_eq!(questions.cancel(), Cancelled::KeepWaiting);
        assert_eq!(questions.go_on(|_| true), None);
    }
}
