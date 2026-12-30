//! Which downloads the user is asked about, in which order, which of them
//! share a format sheet, and when one may open (§5.10.1). Plain data: the
//! window tells what happened and what is open, and does what comes out.
//!
//! A sheet opens by itself only for links that were added while the window
//! was there to see it. Whatever waits from before, or was passed by, waits
//! in its row until somebody opens it by hand.

use allmedia_core::JobId;

/// How far a download is on its way to a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    /// Its page has not been read, and it waits its turn.
    Queued,
    /// Its page is being read.
    Reading,
    /// Others are asked what is in a torrent, which can take long and may
    /// never come to anything. What was added with it does not wait for that.
    AskingPeers,
    /// It has been read and waits for its quality.
    Waits,
    /// There is nothing to ask about it: it downloads, has failed, was
    /// stopped, or is gone.
    Settled,
}

/// What the link of a download that waits has led to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LeadsTo {
    /// A video or a sound.
    One,
    /// A playlist, or a page with several videos.
    List,
    Torrent,
}

/// Which of these share the next sheet, and which are asked about after it
/// (§5.10.2). A list has a sheet to itself, and so has a torrent. The others
/// are asked about together, wherever in the round the first of them is.
fn share_out(asked: &[(JobId, LeadsTo)]) -> (Vec<JobId>, Vec<JobId>) {
    let first = asked.first();
    let shares = |link: &&(JobId, LeadsTo)| match first {
        Some((_, LeadsTo::One)) => link.1 == LeadsTo::One,
        first => first == Some(*link),
    };
    let (now, next): (Vec<_>, Vec<_>) = asked.iter().partition(shares);
    let ids = |links: Vec<(JobId, LeadsTo)>| links.into_iter().map(|link| link.0).collect();
    (ids(now), ids(next))
}

/// Who opened a sheet, which decides what Cancel does with its downloads.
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

/// What becomes of downloads that were in a sheet and not taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NotTaken {
    /// The user did not want these after all.
    Remove(Vec<JobId>),
    /// They go on waiting in their rows.
    KeepWaiting,
}

#[derive(Debug, Default)]
pub(super) struct Questions {
    /// The batches of which something is still to be read.
    batches: Vec<Batch>,
    round: Option<Round>,
}

/// Links that were added together, in that order: those of one command line,
/// of one press in the browser, or pasted in one go.
#[derive(Debug)]
struct Batch {
    /// The number the core has given them. `None` for a link that was added
    /// alone.
    number: Option<u64>,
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

/// The downloads that are asked about, in a sheet after the other.
#[derive(Debug)]
struct Round {
    /// Those in the open sheet.
    now: Vec<JobId>,
    next: Vec<JobId>,
    opened: Opened,
}

impl Round {
    fn not_taken(&self, ids: Vec<JobId>) -> NotTaken {
        match self.opened {
            Opened::ByItself => NotTaken::Remove(ids),
            Opened::ByHand => NotTaken::KeepWaiting,
        }
    }
}

impl Questions {
    /// A link was added, alone or with the others of its batch.
    pub(super) fn added(&mut self, id: JobId, number: Option<u64>) {
        let link = (id, Stage::Queued);
        let mut batches = self.batches.iter_mut();
        match batches.find(|batch| number.is_some() && batch.number == number) {
            Some(batch) => batch.links.push(link),
            None => self.batches.push(Batch {
                number,
                links: vec![link],
                is_told: false,
            }),
        }
    }

    /// A download is at this stage now. Returns those that a sheet may open
    /// for by itself now, if the window lets it: they come out once, when the
    /// last link of their batch has been read.
    pub(super) fn note(&mut self, id: JobId, stage: Stage) -> Vec<JobId> {
        if stage != Stage::Waits {
            self.leave(id);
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
        let links = std::mem::take(&mut batch.links).into_iter();
        let (asking, read): (Vec<_>, Vec<_>) = links.partition(|link| link.1 == Stage::AskingPeers);
        if asking.is_empty() {
            self.batches.remove(at);
        } else {
            // Each comes out by itself when its time has come.
            batch.links = asking;
        }
        read.into_iter()
            .filter(|link| link.1 == Stage::Waits)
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

    /// Begins to ask about these, in place of whatever was being asked.
    pub(super) fn begin(&mut self, ids: Vec<JobId>, opened: Opened) {
        // Somebody asks about them before the rest of their batches was read.
        // So no sheet opens by itself for them any more.
        for batch in &mut self.batches {
            batch.links.retain(|link| !ids.contains(&link.0));
        }
        self.round = Some(Round {
            now: Vec::new(),
            next: ids,
            opened,
        });
    }

    /// Who opened the sheets of this round, while it lasts.
    pub(super) fn opened(&self) -> Option<Opened> {
        self.round.as_ref().map(|round| round.opened)
    }

    /// Those that have not been asked about yet.
    pub(super) fn next(&self) -> &[JobId] {
        self.round.as_ref().map_or(&[], |round| &round.next)
    }

    /// Goes on to the next sheet, and returns the downloads that share it.
    /// `leads_to` is `None` for one that there is nothing to ask about: it
    /// leaves the round. When nothing is left the round is over.
    pub(super) fn share(&mut self, leads_to: impl Fn(JobId) -> Option<LeadsTo>) -> Vec<JobId> {
        let Some(round) = &mut self.round else {
            return Vec::new();
        };
        let asked = round
            .next
            .iter()
            .filter_map(|id| Some((*id, leads_to(*id)?)));
        let (now, next) = share_out(&asked.collect::<Vec<_>>());
        (round.now, round.next) = (now.clone(), next);
        if now.is_empty() {
            self.stop();
        }
        now
    }

    /// One of the open sheet has turned out to be something else, and gets
    /// its own.
    pub(super) fn ask_later(&mut self, id: JobId) {
        self.leave(id);
        if let Some(round) = &mut self.round {
            round.next.push(id);
        }
    }

    /// There is nothing more to ask about this one: it has its answer, or is
    /// gone.
    pub(super) fn leave(&mut self, id: JobId) {
        if let Some(round) = &mut self.round {
            round.now.retain(|other| *other != id);
            round.next.retain(|other| *other != id);
        }
    }

    /// Ends the round. Those that were not asked about go on waiting.
    pub(super) fn stop(&mut self) {
        self.round = None;
    }

    /// The sheet was cancelled. One that was opened by hand was one too many,
    /// and no other follows it. One that opened by itself stood for its
    /// links, and the next is another matter.
    pub(super) fn cancel(&mut self) -> NotTaken {
        let Some(round) = &mut self.round else {
            return NotTaken::KeepWaiting;
        };
        let now = std::mem::take(&mut round.now);
        let not_taken = round.not_taken(now);
        if not_taken == NotTaken::KeepWaiting {
            self.stop();
        }
        not_taken
    }

    /// The others of the sheet have gone on, and these were not ticked. That
    /// is no other than to cancel them alone.
    pub(super) fn not_ticked(&mut self, ids: Vec<JobId>) -> NotTaken {
        let round = self.round.as_ref().filter(|_| !ids.is_empty());
        round.map_or(NotTaken::KeepWaiting, |round| round.not_taken(ids))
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
        questions.added(id, Some(7));
        assert_eq!(questions.note(id, Stage::Reading), []);
        assert_eq!(questions.note(id, Stage::Waits), [id]);
        // Once: later news of it opens nothing.
        assert_eq!(questions.note(id, Stage::Waits), []);
    }

    #[test]
    fn links_added_together_are_asked_about_when_the_last_was_read() {
        let mut questions = Questions::default();
        let [first, file, second, broken] = ids();
        for id in [first, file, second, broken] {
            questions.added(id, Some(7));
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
    fn links_do_not_wait_for_a_magnet_that_asks_its_peers() {
        let mut questions = Questions::default();
        let [magnet, video, file] = ids();
        for id in [magnet, video, file] {
            questions.added(id, Some(7));
        }
        assert_eq!(questions.note(video, Stage::Waits), []);
        assert_eq!(questions.note(magnet, Stage::AskingPeers), []);
        assert_eq!(questions.note(file, Stage::Settled), [video]);
        // It has its turn when they have answered.
        assert_eq!(questions.note(magnet, Stage::Waits), [magnet]);
    }

    #[test]
    fn each_torrent_has_a_sheet_of_its_own() {
        let mut questions = Questions::default();
        let [first, second, video, other] = ids();
        questions.begin(vec![first, second, video, other], Opened::ByHand);
        let leads_to = |id| match [first, second].contains(&id) {
            true => Some(LeadsTo::Torrent),
            false => Some(LeadsTo::One),
        };
        assert_eq!(questions.share(leads_to), [first]);
        questions.leave(first);
        assert_eq!(questions.share(leads_to), [second]);
        questions.leave(second);
        assert_eq!(questions.share(leads_to), [video, other]);
    }

    #[test]
    fn a_batch_that_waits_for_its_turn_is_no_secret() {
        let mut questions = Questions::default();
        let [video, file, late] = ids();
        for id in [video, file, late] {
            questions.added(id, Some(7));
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
            questions.added(id, Some(7));
        }
        questions.note(first, Stage::Waits);
        questions.note(second, Stage::Waits);
        questions.begin(vec![first, second], Opened::ByHand);
        questions.share(|_| Some(LeadsTo::One));
        assert_eq!(questions.cancel(), NotTaken::KeepWaiting);
        assert!(!questions.is_held(first) && !questions.is_held(second));
        assert_eq!(questions.note(late, Stage::Waits), [late]);
    }

    #[test]
    fn links_added_one_after_another_do_not_wait_for_each_other() {
        let mut questions = Questions::default();
        let [first, second] = ids();
        questions.added(first, None);
        questions.added(second, None);
        assert_eq!(questions.note(second, Stage::Waits), [second]);
        assert_eq!(questions.note(first, Stage::Waits), [first]);
        // Nor do two batches, whatever comes between their links.
        let [first, second, third, alone] = ids();
        questions.added(first, Some(1));
        questions.added(second, Some(2));
        questions.added(alone, None);
        questions.added(third, Some(1));
        assert_eq!(questions.note(second, Stage::Waits), [second]);
        assert_eq!(questions.note(alone, Stage::Waits), [alone]);
        assert_eq!(questions.note(third, Stage::Waits), []);
        assert_eq!(questions.note(first, Stage::Waits), [first, third]);
    }

    #[test]
    fn a_link_that_went_away_holds_up_no_other() {
        let mut questions = Questions::default();
        let [first, second] = ids();
        questions.added(first, Some(7));
        questions.added(second, Some(7));
        assert_eq!(questions.note(first, Stage::Waits), []);
        assert_eq!(questions.note(second, Stage::Settled), [first]);
        // Nor is one asked about that went away after it was read.
        let [first, second] = ids();
        questions.added(first, Some(9));
        questions.added(second, Some(9));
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
        questions.added(missed, Some(7));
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
    fn videos_share_a_sheet_and_a_list_has_its_own() {
        use LeadsTo::{List, One};
        let [a, b, c, d] = ids();
        let shared = |kinds: [LeadsTo; 4]| {
            let asked: Vec<_> = [a, b, c, d].into_iter().zip(kinds).collect();
            share_out(&asked)
        };
        assert_eq!(shared([One; 4]), (vec![a, b, c, d], vec![]));
        assert_eq!(shared([List; 4]), (vec![a], vec![b, c, d]));
        assert_eq!(shared([One, List, One, List]), (vec![a, c], vec![b, d]));
        assert_eq!(shared([List, One, List, One]), (vec![a], vec![b, c, d]));
        assert_eq!(share_out(&[]), (vec![], vec![]));
    }

    /// All of them are videos.
    fn one(_: JobId) -> Option<LeadsTo> {
        Some(LeadsTo::One)
    }

    #[test]
    fn a_round_goes_from_sheet_to_sheet() {
        let mut questions = Questions::default();
        let [first, list, answered, second] = ids();
        questions.begin(vec![first, list, answered, second], Opened::ByHand);
        assert_eq!(questions.next(), [first, list, answered, second]);
        let leads_to = |id| match id {
            id if id == list => Some(LeadsTo::List),
            // Somebody has settled it elsewhere.
            id if id == answered => None,
            _ => Some(LeadsTo::One),
        };
        assert_eq!(questions.share(leads_to), [first, second]);
        assert_eq!(questions.opened(), Some(Opened::ByHand));
        assert_eq!(questions.next(), [list]);
        assert_eq!(questions.share(leads_to), [list]);
        assert_eq!(questions.share(leads_to), []);
        assert_eq!(questions.opened(), None);
        questions.begin(Vec::new(), Opened::ByHand);
        assert_eq!(questions.share(one), []);
        assert_eq!(questions.opened(), None);
    }

    #[test]
    fn one_that_no_longer_waits_leaves_the_round() {
        let mut questions = Questions::default();
        let [first, second, third] = ids();
        questions.begin(vec![first, second, third], Opened::ByItself);
        questions.note(second, Stage::Settled);
        assert_eq!(questions.share(one), [first, third]);
        // It has started, whatever Cancel says of the other.
        questions.note(first, Stage::Settled);
        assert_eq!(questions.cancel(), NotTaken::Remove(vec![third]));
        assert_eq!(questions.share(one), []);
    }

    #[test]
    fn a_video_that_became_a_list_is_asked_about_afterwards() {
        let mut questions = Questions::default();
        let [first, second] = ids();
        questions.begin(vec![first, second], Opened::ByItself);
        questions.share(one);
        questions.ask_later(first);
        assert_eq!(questions.cancel(), NotTaken::Remove(vec![second]));
        assert_eq!(questions.share(|_| Some(LeadsTo::List)), [first]);
    }

    #[test]
    fn cancel_removes_what_opened_by_itself_and_nothing_else() {
        let mut questions = Questions::default();
        let [first, second, list] = ids();
        let leads_to = |id| match id == list {
            true => Some(LeadsTo::List),
            false => Some(LeadsTo::One),
        };
        questions.begin(vec![first, second, list], Opened::ByItself);
        questions.share(leads_to);
        assert_eq!(questions.cancel(), NotTaken::Remove(vec![first, second]));
        // The list has a sheet of its own.
        assert_eq!(questions.share(leads_to), [list]);

        questions.begin(vec![first, second, list], Opened::ByHand);
        questions.share(leads_to);
        assert_eq!(questions.cancel(), NotTaken::KeepWaiting);
        assert_eq!(questions.share(leads_to), []);
    }

    #[test]
    fn what_was_not_ticked_goes_as_with_cancel() {
        let mut questions = Questions::default();
        let [taken, not_ticked, list] = ids();
        for (opened, expected) in [
            (Opened::ByItself, NotTaken::Remove(vec![not_ticked])),
            (Opened::ByHand, NotTaken::KeepWaiting),
        ] {
            questions.begin(vec![taken, not_ticked, list], opened);
            questions.share(|id| match id == list {
                true => Some(LeadsTo::List),
                false => Some(LeadsTo::One),
            });
            questions.leave(taken);
            assert_eq!(questions.not_ticked(vec![not_ticked]), expected);
            assert_eq!(questions.not_ticked(vec![]), NotTaken::KeepWaiting);
            // The round goes on either way.
            assert_eq!(questions.share(|_| Some(LeadsTo::List)), [list]);
        }
    }
}
