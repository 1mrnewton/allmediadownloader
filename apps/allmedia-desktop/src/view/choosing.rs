//! The format sheet in the window (§5.10): when it opens, what its buttons
//! do, and which download is next. What may open and in which order is
//! decided in `questions`, what a sheet offers in `quality`.
//!
//! Every link is added so that it waits for an answer. Before anybody is
//! asked, the window looks at what the link led to, and answers by itself
//! where there is nothing to ask. A torrent has a sheet of its own, which is
//! in `torrent`.

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_core::{
    AskQuality, Change, Choice as CoreChoice, CoreError, CoreHandle, Failure, FailureKind,
    Inspection, JobId, JobView, TorrentInfo,
};
use gpui::{
    App, AsyncApp, BackgroundExecutor, Context, DismissEvent, Entity, FocusHandle, Focusable,
    FutureExt as _, Subscription, Task, Window, prelude::*,
};
use tracing::warn;

use super::{
    MainView, keys,
    model::{Row, State},
    quality::{self, Refusal, failure},
    questions::{Around, LeadsTo, NotTaken, Opened, Questions, Stage},
};
use crate::{
    settings, settings_window,
    sheet::{Choice, Contents, FormatSheet, Message, Offer, Options, Preset, SheetEvent},
    torrents::TorrentSheet,
    ui::{Toast, ToastKind},
};

mod torrent;

use torrent::OpenTorrent;

/// How long what a look found is good for a sheet. The core goes by what a
/// page told for as long, and then reads it again.
const GOOD_FOR: Duration = Duration::from_secs(5 * 60);

/// How many pages are read at once before a sheet can open. Many links may
/// wait since the app was closed.
const AT_ONCE: usize = 4;

/// How many downloads of a sheet the core is asked about at once, when it is
/// to say which of their formats can be had.
const TOLD_AT_ONCE: usize = 4;

/// How long a choice waits for the core to be done with what it was looking
/// into.
const LET_GO_IN: Duration = Duration::from_secs(2);

/// The sheet of the window and what leads to it.
pub(super) struct Choosing {
    pub(super) questions: Questions,
    /// The downloads that the window looks into or answers for. Dropped, a
    /// look is forgotten.
    looks: HashMap<JobId, Task<()>>,
    /// What the looks found, for the first sheet of each download. A server
    /// that does not answer keeps whoever asks waiting, and once is enough.
    found: Found,
    reading: Option<Reading>,
    /// One of these two is open at a time.
    open: Option<OpenSheet>,
    torrent: Option<OpenTorrent>,
    /// What had the focus when the first sheet of a round was asked for.
    back: Option<FocusHandle>,
    /// The banner's button. It is gone while a sheet is open.
    pub(super) banner_button: FocusHandle,
}

#[derive(Default)]
struct Found(HashMap<JobId, (Instant, Offered)>);

enum Offered {
    Media(Box<Offer>),
    Torrent(Box<TorrentInfo>),
}

impl Found {
    fn note(&mut self, id: JobId, offer: Offered) {
        self.0.insert(id, (Instant::now(), offer));
    }

    /// Whether it is known from a while ago at most what this one offers.
    fn is_fresh(&self, id: JobId) -> bool {
        let found = self.0.get(&id);
        found.is_some_and(|(at, _)| at.elapsed() < GOOD_FOR)
    }

    fn leads_to(&self, id: JobId) -> Option<LeadsTo> {
        let (_, offer) = self.0.get(&id)?;
        Some(match offer {
            Offered::Media(offer) if offer.is_for_several() => LeadsTo::List,
            Offered::Media(_) => LeadsTo::One,
            Offered::Torrent(_) => LeadsTo::Torrent,
        })
    }

    /// What was found for this download. Once: a second sheet for it asks the
    /// core anew.
    fn take(&mut self, id: JobId) -> Option<(JobId, Offer)> {
        match self.0.remove(&id)? {
            (_, Offered::Media(offer)) => Some((id, *offer)),
            (_, Offered::Torrent(_)) => None,
        }
    }

    /// The same if it is a torrent. Anything else stays.
    fn take_torrent(&mut self, id: JobId) -> Option<(JobId, TorrentInfo)> {
        if self.leads_to(id) != Some(LeadsTo::Torrent) {
            return None;
        }
        match self.0.remove(&id)? {
            (_, Offered::Torrent(info)) => Some((id, *info)),
            (_, Offered::Media(_)) => None,
        }
    }
}

/// The core is asked what these downloads offer: those of the next sheet, or
/// of the open one. Dropped, it is forgotten.
struct Reading {
    /// Those it has not answered for.
    left: Vec<JobId>,
    /// What the link field held when it began.
    typed: String,
    _tasks: Vec<Task<()>>,
}

struct OpenSheet {
    about: About,
    sheet: Entity<FormatSheet>,
    asking: Asking,
    /// The core says where the files go with what is chosen in the sheet.
    placing: Placing,
    /// The core's answer to what was pressed last.
    answer: Option<Task<()>>,
    /// The system's picker, open for a folder for this sheet. It stays open
    /// when the sheet closes, and then nobody waits for its answer.
    picking: Option<Task<()>>,
    /// The downloads of the sheet are being told their quality. Those that
    /// go on leave it once all have been told.
    is_sending: bool,
    _events: [Subscription; 3],
}

/// The core is asked where the downloads of the sheet go. It answers at once:
/// it goes by what it has in memory.
#[derive(Default)]
struct Placing {
    /// What it was asked last.
    asked: Vec<(JobId, CoreChoice)>,
    /// Dropped with the next question, so that no older answer comes after it.
    _task: Option<Task<()>>,
}

/// The core is asked what each quality takes and which formats can be had. It
/// may have to read playlists for that, which takes long where a server does
/// not answer. The sheet is open meanwhile, with what the pages told.
#[derive(Default)]
struct Asking {
    /// Those it has not answered for.
    left: Vec<JobId>,
    _tasks: Vec<Task<()>>,
}

/// Whose sheet it is.
enum About {
    /// A video or a sound, or all of a list.
    One(JobId),
    /// Links with a video each.
    Together(Vec<Link>),
}

struct Link {
    /// Its number in the sheet.
    item: usize,
    id: JobId,
    /// What its own page offers.
    offer: Offer,
}

impl Link {
    /// What the sheet for all of these offers.
    fn shared(links: &[Self]) -> Offer {
        let keyed = links.iter().map(|link| (link.id.to_string(), &link.offer));
        let mut offer = Offer::from_batch(keyed);
        // Some may have left the sheet. The others keep their numbers.
        if let Contents::Several(videos) = &mut offer.contents {
            for (video, link) in videos.iter_mut().zip(links) {
                video.item = Some(link.item);
            }
        }
        offer
    }
}

impl About {
    /// The next sheet, for these downloads and what each of them offers. A
    /// single one has the sheet that says the most.
    fn new(mut links: Vec<(JobId, Offer)>) -> Option<(Self, Offer)> {
        if links.len() < 2 {
            let (id, offer) = links.pop()?;
            return Some((Self::One(id), offer));
        }
        let links = links.into_iter().enumerate();
        let links = links.map(|(item, (id, offer))| Link { item, id, offer });
        let links: Vec<Link> = links.collect();
        let offer = Link::shared(&links);
        Some((Self::Together(links), offer))
    }

    fn ids(&self) -> Vec<JobId> {
        match self {
            Self::One(id) => vec![*id],
            Self::Together(links) => links.iter().map(|link| link.id).collect(),
        }
    }
}

impl OpenSheet {
    /// The downloads of the sheet, each with what it would get by what is
    /// chosen now. With no quality chosen it is `default`: the folder can be
    /// the same whatever comes.
    fn where_to(&self, default: Preset, cx: &App) -> Vec<(JobId, CoreChoice)> {
        let sheet = self.sheet.read(cx);
        let default = sheet.preset_chosen().unwrap_or(default);
        let choice = sheet.chosen().unwrap_or(Choice::Preset(default));
        match (&self.about, &choice) {
            (About::One(id), choice) => vec![(*id, quality::for_core(choice))],
            (About::Together(links), Choice::Items { items, preset }) => {
                let answer = Choice::Preset(preset.unwrap_or(default));
                let answer = quality::for_core(&answer);
                let ticked = links.iter().filter(|link| items.contains(&link.item));
                ticked.map(|link| (link.id, answer.clone())).collect()
            }
            (About::Together(links), choice) => {
                let answer = quality::for_core(choice);
                let each = links.iter().map(|link| (link.id, answer.clone()));
                each.collect()
            }
        }
    }
}

impl Choosing {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            questions: Questions::default(),
            looks: HashMap::new(),
            found: Found::default(),
            reading: None,
            open: None,
            torrent: None,
            back: None,
            banner_button: cx.focus_handle(),
        }
    }

    /// The format sheet, for the window to draw over everything else.
    pub(super) fn sheet(&self) -> Option<Entity<FormatSheet>> {
        self.open.as_ref().map(|open| open.sheet.clone())
    }

    /// The torrent sheet, in the same place.
    pub(super) fn torrent_sheet(&self) -> Option<Entity<TorrentSheet>> {
        self.torrent.as_ref().map(|open| open.sheet.clone())
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some() || self.torrent.is_some()
    }

    /// Whether the core has yet to say what can be had of the open sheet's
    /// downloads.
    #[cfg(test)]
    pub(super) fn is_asking(&self) -> bool {
        let open = self.open.as_ref();
        open.is_some_and(|open| !open.asking.left.is_empty())
    }

    pub(super) fn is_reading(&self, id: JobId) -> bool {
        self.reading
            .as_ref()
            .is_some_and(|reading| reading.left.contains(&id))
    }

    /// What was found is no longer what a sheet is to offer.
    pub(super) fn forget_found(&mut self) {
        self.found.0.clear();
    }
}

/// What the banner about waiting downloads says.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Waiting {
    pub(super) count: usize,
    /// Their pages are being read for a sheet.
    pub(super) is_busy: bool,
}

impl MainView {
    // ---- what the core tells ------------------------------------------------

    /// A link was added in this run of the app.
    pub(super) fn note_added(&mut self, job: &JobView) {
        let batch = job.details.batch;
        self.choosing.questions.added(job.id, batch);
    }

    /// A download has changed, or is gone.
    pub(super) fn note_stage(&mut self, id: JobId, cx: &mut Context<Self>) {
        if !self.list.is_unopened(id) {
            self.choosing.looks.remove(&id);
        } else if !self.choosing.looks.contains_key(&id) {
            self.look_into(id, cx);
        }
        if !self.list.waits(id) {
            self.choosing.found.0.remove(&id);
        }
        let due = self.choosing.questions.note(id, self.stage_of(id));
        self.tell_of_stuck();
        self.look_after_sheets(due, cx);
        let open = self.choosing.open.as_ref();
        if open.is_some_and(|open| open.about.ids().contains(&id)) {
            // Its folder may be another one.
            self.ask_where_it_goes(true, cx);
        }
    }

    /// The whole list was read anew.
    pub(super) fn note_all_stages(&mut self, cx: &mut Context<Self>) {
        let list = &self.list;
        self.choosing.looks.retain(|id, _| list.is_unopened(*id));
        self.choosing.found.0.retain(|id, _| list.waits(*id));
        for id in self.list.unopened() {
            if !self.choosing.looks.contains_key(&id) {
                self.look_into(id, cx);
            }
        }
        let list = &self.list;
        self.choosing.questions.catch_up(|id| stage(list.get(id)));
        self.tell_of_stuck();
        self.look_after_sheets(Vec::new(), cx);
    }

    /// What downloads can be in front of the queue for long.
    fn tell_of_stuck(&mut self) {
        let mut rows = self.list.rows().iter();
        self.choosing.questions.tell_of_stuck(|| {
            rows.any(|row| {
                matches!(
                    row.state(),
                    State::Downloading | State::Finishing | State::GettingDetails | State::Checking
                )
            })
        });
    }

    fn stage_of(&self, id: JobId) -> Stage {
        stage(self.list.get(id))
    }

    /// Opens a sheet for these downloads if one may open by itself, and takes
    /// those out of the open one that are no longer there to choose for. The
    /// core's news come without a window, so this goes and gets it.
    pub(super) fn look_after_sheets(&mut self, mut due: Vec<JobId>, cx: &mut Context<Self>) {
        if due.is_empty() && self.gone_from_sheet(cx).is_empty() {
            return;
        }
        // Without a window there is no open sheet, and none opens. The banner
        // tells of these when it is back.
        let Some(window) = self.window else {
            return;
        };
        let main = cx.weak_entity();
        keys::on_window(window, cx, move |window, cx| {
            let _ = main.update(cx, |this, cx| {
                let gone = this.gone_from_sheet(cx);
                if !gone.is_empty() {
                    this.leave_sheet(&gone, window, cx);
                }
                due.retain(|id| this.list.waits(*id));
                // They get their turn once the dialog is closed.
                if let Some(crashed) = &mut this.crashed {
                    crashed.due.append(&mut due);
                    return;
                }
                if !due.is_empty()
                    && this.choosing.reading.is_none()
                    && Opened::ByItself.may_open(this.around(None, window, cx))
                {
                    this.ask_about(due, Opened::ByItself, window, cx);
                }
            });
        });
    }

    /// `typed`: what the link field held when the sheet was asked for.
    fn around(&self, typed: Option<&str>, window: &Window, cx: &App) -> Around {
        let text = self.input.read(cx).text();
        Around {
            in_front: window.is_window_active(),
            is_occupied: self.has_panel(cx)
                || self.logins.importer.read(cx).is_working()
                || self.row_menu.is_some(),
            field_is_empty: text.is_empty() || self.adding.as_deref() == Some(text),
            field_has_changed: !text.is_empty() && typed.is_some_and(|typed| typed != text),
        }
    }

    // ---- before anybody is asked --------------------------------------------

    /// Finds out whether there is anything to ask about this download. The
    /// core has mostly just read its page, and answers from memory.
    fn look_into(&mut self, id: JobId, cx: &mut Context<Self>) {
        let core = self.core.clone();
        let look = cx.spawn(async move |this, cx| {
            let found = core.choices(id).await;
            let _ = this.update(cx, |this, cx| {
                match quality::found(found, &this.settings.default_quality) {
                    Ok(quality::Found::Sheet(offer)) => {
                        this.note_media(id, &offer, cx);
                        this.choosing.found.note(id, Offered::Media(offer));
                        this.leave_to_user(id, cx);
                    }
                    Ok(quality::Found::Torrent(info)) => {
                        this.choosing.found.note(id, Offered::Torrent(info));
                        this.leave_to_user(id, cx);
                    }
                    Ok(quality::Found::Take(answer)) => this.take(id, answer, cx),
                    Err(e) => this.cannot_ask(id, &e, cx),
                }
            });
        });
        self.choosing.looks.insert(id, look);
    }

    /// The core knows what the page calls it, and not whether it is a video or
    /// a sound.
    fn note_media(&mut self, id: JobId, offer: &Offer, cx: &mut Context<Self>) {
        self.list.note_media(id, quality::media(offer));
        cx.notify();
    }

    fn leave_to_user(&mut self, id: JobId, cx: &mut Context<Self>) {
        self.list.leave_to_user(id, true);
        cx.notify();
        self.note_stage(id, cx);
    }

    /// Answers for the user, where there is nothing to ask. Until the core
    /// has done it, the row says that it is finding the media.
    fn take(&mut self, id: JobId, answer: CoreChoice, cx: &mut Context<Self>) {
        self.list.leave_to_user(id, false);
        cx.notify();
        let core = self.core.clone();
        let taking = cx.spawn(async move |this, cx| {
            let Err(e) = core.choose(id, answer).await else {
                return;
            };
            let _ = this.update(cx, |this, cx| match e {
                // The link was a file a moment ago, and is a list now.
                CoreError::NotAllowed(why) => {
                    this.fail(id, failure(FailureKind::FormatGone, why), cx);
                }
                e => this.cannot_ask(id, &e, cx),
            });
        });
        self.choosing.looks.insert(id, taking);
        // Links that were added together with it need not wait for it.
        let due = self.choosing.questions.note(id, Stage::Settled);
        self.look_after_sheets(due, cx);
    }

    /// The core could not say what the download offers.
    fn cannot_ask(&mut self, id: JobId, error: &CoreError, cx: &mut Context<Self>) {
        match error {
            CoreError::Failed(why) => {
                self.fail(id, why.clone(), cx);
            }
            // It is gone or settled, or the app is closing. News of that is
            // on its way.
            CoreError::NoSuchJob(_) | CoreError::NotAllowed(_) | CoreError::Shutdown => {
                self.leave_to_user(id, cx);
            }
            other => self.fail(id, failure(FailureKind::Other, other.to_string()), cx),
        }
    }

    /// Has the download fail. Where the core could not read the page it has
    /// failed the download itself, for the same reason. Where there is nothing
    /// on the page to choose from it waits for an answer that nobody can give,
    /// until it is told. Until then the row says that it is finding the media.
    fn fail(&mut self, id: JobId, why: Failure, cx: &mut Context<Self>) {
        self.list.leave_to_user(id, false);
        cx.notify();
        let core = self.core.clone();
        let telling = cx.spawn(async move |this, cx| {
            if core.give_up(id, why).await.is_err() {
                // It waits for nothing any more, or the app is closing.
                let _ = this.update(cx, |this, cx| this.leave_to_user(id, cx));
            }
        });
        self.choosing.looks.insert(id, telling);
        let due = self.choosing.questions.note(id, Stage::Settled);
        self.look_after_sheets(due, cx);
    }

    // ---- opening ------------------------------------------------------------

    /// Asks for the quality of those of these downloads that wait for one:
    /// of the videos in one sheet, and of each list in its own. And so for the
    /// files of each torrent.
    pub(super) fn choose_quality(
        &mut self,
        ids: &[JobId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let waiting = self.list.waiting_of(ids);
        if !waiting.is_empty() && !self.choosing.is_open() {
            self.ask_about(waiting, Opened::ByHand, window, cx);
        }
    }

    /// The banner's button.
    pub(super) fn choose_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let waiting = self.list.waiting();
        self.choose_quality(&waiting, window, cx);
    }

    fn ask_about(
        &mut self,
        ids: Vec<JobId>,
        opened: Opened,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choosing.reading = None;
        self.choosing.back = window.focused(cx);
        self.choosing.questions.begin(ids, opened);
        self.ask_next(window, cx);
        cx.notify();
    }

    /// Opens the next sheet of the round with what the looks have just found,
    /// or else once the core has said what there is to choose from. The core
    /// mostly knows, but may have to read the pages again. Until all of them
    /// are read nobody can say which are videos and share a sheet.
    fn ask_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.choosing.questions.next().iter().copied();
        let unread = next.filter(|id| self.list.waits(*id) && !self.choosing.found.is_fresh(*id));
        let unread: Vec<JobId> = unread.collect();
        if unread.is_empty() {
            self.open_next(window, cx);
        } else {
            self.read(unread, window, cx);
        }
    }

    /// Has the core say what these offer, a few at a time.
    fn read(&mut self, ids: Vec<JobId>, window: &mut Window, cx: &mut Context<Self>) {
        let queue = Rc::new(RefCell::new(VecDeque::from(ids.clone())));
        let tasks = (0..ids.len().min(AT_ONCE)).map(|_| {
            let (core, queue) = (self.core.clone(), queue.clone());
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    let next = queue.borrow_mut().pop_front();
                    let Some(id) = next else { return };
                    let found = core.choices(id).await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.choices_read(id, found, window, cx);
                    });
                }
            })
        });
        let tasks = tasks.collect();
        self.choosing.reading = Some(Reading {
            left: ids,
            typed: self.input.read(cx).text().to_owned(),
            _tasks: tasks,
        });
    }

    fn choices_read(
        &mut self,
        id: JobId,
        found: Result<Inspection, CoreError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.notify();
        let Some(reading) = &mut self.choosing.reading else {
            return;
        };
        reading.left.retain(|other| *other != id);
        let is_last = reading.left.is_empty();
        // Somebody may have settled it in the meantime.
        if self.list.waits(id) {
            match quality::found(found, &self.settings.default_quality) {
                Ok(quality::Found::Sheet(offer)) => {
                    self.note_media(id, &offer, cx);
                    self.choosing.found.note(id, Offered::Media(offer));
                }
                Ok(quality::Found::Torrent(info)) => {
                    self.choosing.found.note(id, Offered::Torrent(info));
                }
                Ok(quality::Found::Take(answer)) => self.take(id, answer, cx),
                Err(e) => self.cannot_ask(id, &e, cx),
            }
        }
        if !is_last {
            return;
        }
        let Some(reading) = self.choosing.reading.take() else {
            return;
        };
        if self.choosing.is_open() {
            self.renew_sheet(window, cx);
            return;
        }
        let around = self.around(Some(&reading.typed), window, cx);
        match self.choosing.questions.opened() {
            Some(opened) if opened.may_open(around) => self.open_next(window, cx),
            _ => self.end_round(window, cx),
        }
    }

    /// Opens the next sheet of the round, for all that share it.
    fn open_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (list, choosing) = (&self.list, &mut self.choosing);
        let found = &mut choosing.found;
        let ids = choosing
            .questions
            .share(|id| found.leads_to(id).filter(|_| list.waits(id)));
        if let Some((id, info)) = ids.first().and_then(|id| found.take_torrent(*id)) {
            self.open_torrent(id, &info, false, window, cx);
            return;
        }
        let links = ids.into_iter().filter_map(|id| found.take(id));
        match About::new(links.collect()) {
            Some((about, offer)) => self.open_sheet(about, offer, window, cx),
            None => self.end_round(window, cx),
        }
    }

    fn open_sheet(
        &mut self,
        about: About,
        mut offer: Offer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        offer.picture = self.picture_for(&about);
        let options = Options {
            goes_to: None,
            preset: quality::preset(&self.settings.default_quality),
        };
        let sheet = cx.new(|cx| FormatSheet::new(offer, options, window, cx));
        let events = [
            // Something else may have been chosen.
            cx.observe(&sheet, |this, _, cx| this.ask_where_it_goes(false, cx)),
            cx.subscribe_in(&sheet, window, |this, from, event, window, cx| {
                if this.choosing.sheet().as_ref() == Some(from) {
                    this.on_sheet(event, window, cx);
                }
            }),
            cx.subscribe_in(
                &sheet,
                window,
                |this, gone, _: &DismissEvent, window, cx| {
                    if this.choosing.sheet().as_ref() == Some(gone) {
                        this.choosing.open = None;
                        this.next_sheet(window, cx);
                        cx.notify();
                    }
                },
            ),
        ];
        self.choosing.open = Some(OpenSheet {
            about,
            sheet,
            asking: Asking::default(),
            placing: Placing::default(),
            answer: None,
            picking: None,
            is_sending: false,
            _events: events,
        });
        self.ask_where_it_goes(true, cx);
        self.ask_what_can_be_had(cx);
    }

    /// Has the open sheet name the folder that its files go to. The core is
    /// asked for each choice, and again (`anew`) when it may know more than
    /// it did, or the rules have changed.
    pub(super) fn ask_where_it_goes(&mut self, anew: bool, cx: &mut Context<Self>) {
        let default = quality::preset(&self.settings.default_quality);
        // What it said is what is done now.
        let is_free = |open: &&mut OpenSheet| !open.is_sending && !open.sheet.read(cx).is_closing();
        let Some(open) = self.choosing.open.as_mut().filter(is_free) else {
            return;
        };
        let asked = open.where_to(default, cx);
        if asked.is_empty() || (open.placing.asked == asked && !anew) {
            return;
        }
        let (core, sheet) = (self.core.clone(), open.sheet.downgrade());
        let question = asked.clone();
        let task = cx.spawn(async move |_, cx| {
            // Without an answer one of the downloads is gone, and the sheet
            // hears of that.
            if let Ok(goes_to) = core.goes_to(question).await {
                let _ = sheet.update(cx, |sheet, cx| sheet.set_goes_to(goes_to, cx));
            }
        });
        open.placing = Placing {
            asked,
            _task: Some(task),
        };
    }

    /// Asks about all downloads of the open sheet anew.
    fn ask_what_can_be_had(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &mut self.choosing.open else {
            return;
        };
        // What the items of a list offer nobody knows before they are read.
        let is_list = matches!(open.about, About::One(_)) && open.sheet.read(cx).is_for_several();
        let ids = if is_list {
            Vec::new()
        } else {
            open.about.ids()
        };
        self.ask_about_these(ids, cx);
    }

    fn ask_about_these(&mut self, ids: Vec<JobId>, cx: &mut Context<Self>) {
        let default = self.settings.default_quality.clone();
        let queue = Rc::new(RefCell::new(VecDeque::from(ids.clone())));
        let tasks = (0..ids.len().min(TOLD_AT_ONCE)).map(|_| {
            let (core, queue, default) = (self.core.clone(), queue.clone(), default.clone());
            cx.spawn(async move |this, cx| {
                loop {
                    let next = queue.borrow_mut().pop_front();
                    let Some(id) = next else { return };
                    // Without an answer the sheet stays as it is. If the page
                    // can't be read any more the core fails the download,
                    // which closes the sheet.
                    let told = core.offers(id, quality::asked(&default)).await;
                    let offer = told.ok().and_then(|told| quality::told(&told, &default));
                    let _ = this.update(cx, |this, cx| this.was_told(id, offer, cx));
                }
            })
        });
        let tasks = tasks.collect();
        if let Some(open) = &mut self.choosing.open {
            open.asking = Asking {
                left: ids,
                _tasks: tasks,
            };
        }
    }

    /// The core has said what can be had of this download.
    fn was_told(&mut self, id: JobId, offer: Option<Offer>, cx: &mut Context<Self>) {
        let Some(open) = &mut self.choosing.open else {
            return;
        };
        open.asking.left.retain(|other| *other != id);
        let Some(mut offer) = offer else {
            return;
        };
        match &mut open.about {
            About::One(one) if *one == id => {}
            About::Together(links) => {
                let Some(link) = links.iter_mut().find(|link| link.id == id) else {
                    return;
                };
                link.offer = offer;
                offer = Link::shared(links);
            }
            // It has left the sheet.
            About::One(_) => return,
        }
        let sheet = open.sheet.clone();
        sheet.update(cx, |sheet, cx| sheet.refine(offer, cx));
        self.ask_where_it_goes(true, cx);
        self.renew_picture(id, cx);
    }

    /// Stops asking, because the user has chosen: the core judges a choice by
    /// what it knows, and while it looks into a page it takes any. Returns
    /// those that it was not done with.
    fn stop_asking(&mut self) -> Vec<JobId> {
        let open = self.choosing.open.as_mut();
        open.map_or_else(Vec::new, |open| std::mem::take(&mut open.asking).left)
    }

    /// The choice was refused, and another one is made with all that can be
    /// known.
    fn go_on_asking(&mut self, mut left: Vec<JobId>, cx: &mut Context<Self>) {
        let Some(open) = &self.choosing.open else {
            return;
        };
        let ids = open.about.ids();
        left.retain(|id| ids.contains(id));
        self.ask_about_these(left, cx);
    }

    /// The sheet for one video shows the picture that its row has.
    fn picture_for(&self, about: &About) -> Option<Arc<Path>> {
        match about {
            About::One(id) => self.list.get(*id)?.picture().map(Arc::from),
            About::Together(_) => None,
        }
    }

    /// Shows the picture of this download in its sheet, if that is open: it
    /// often comes after the sheet has.
    pub(super) fn renew_picture(&mut self, id: JobId, cx: &mut Context<Self>) {
        let open = self.choosing.open.as_ref();
        let own = |open: &&OpenSheet| matches!(open.about, About::One(one) if one == id);
        if let Some(open) = open.filter(own) {
            let file = self.picture_for(&open.about);
            open.sheet
                .update(cx, |sheet, cx| sheet.set_picture(file, cx));
        }
    }

    /// Goes on to the next sheet of the round, if there is one and nothing
    /// has come in the way.
    fn next_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let around = self.around(None, window, cx);
        match self.choosing.questions.opened() {
            Some(opened) if opened.may_open(around) => self.ask_next(window, cx),
            _ => self.end_round(window, cx),
        }
    }

    /// No sheet follows. The focus goes back to where it was, unless the user
    /// has put it somewhere else.
    fn end_round(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choosing.questions.stop();
        self.choosing.reading = None;
        cx.notify();
        let Some(back) = self.choosing.back.take() else {
            return;
        };
        let is_adrift = window
            .focused(cx)
            .is_none_or(|now| now == back || now == self.root_focus);
        if !is_adrift {
            return;
        }
        if back != self.choosing.banner_button || self.waiting_banner().is_some() {
            window.focus(&back);
        } else if self.order().is_empty() {
            // The banner has nothing left to say and took its button along.
            window.focus(&self.input.focus_handle(cx));
        } else {
            window.focus(&self.list_focus);
        }
    }

    // ---- the open sheet -----------------------------------------------------

    fn close_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choosing.reading = None;
        if let Some(sheet) = self.choosing.sheet() {
            sheet.update(cx, |sheet, cx| sheet.close(window, cx));
        }
        if let Some(sheet) = self.choosing.torrent_sheet() {
            sheet.update(cx, |sheet, cx| sheet.close(window, cx));
        }
    }

    /// Lets go of the open sheet and of those that were to follow, because
    /// the window goes. Their downloads wait on, but for those that are
    /// answered for: the core is still told of that.
    pub(super) fn leave_sheets(&mut self, cx: &mut Context<Self>) {
        self.leave_torrent(cx);
        let Choosing {
            questions,
            reading,
            open,
            back,
            // Done above.
            torrent: _,
            // The core is asked before anybody is, with or without a window.
            looks: _,
            found: _,
            // Drawn in each window that has the banner.
            banner_button: _,
        } = &mut self.choosing;
        if let Some(answer) = open.take().and_then(|open| open.answer) {
            answer.detach();
        }
        *reading = None;
        *back = None;
        questions.stop();
    }

    /// The downloads of the open sheet that are no longer there to choose
    /// for. While they are told their quality they go one after another, and
    /// the sheet waits for the last. One that fades out shows what it did.
    fn gone_from_sheet(&self, cx: &App) -> Vec<JobId> {
        if let Some(open) = &self.choosing.torrent {
            let is_over = open.is_question()
                && !open.sheet.read(cx).is_closing()
                && !self.list.waits(open.id);
            return is_over.then_some(open.id).into_iter().collect();
        }
        let open = self.choosing.open.as_ref();
        let Some(open) = open.filter(|open| !open.is_sending && !open.sheet.read(cx).is_closing())
        else {
            return Vec::new();
        };
        let mut ids = open.about.ids();
        ids.retain(|id| !self.list.waits(*id));
        ids
    }

    /// Takes these out of the open sheet, which goes on with the others. With
    /// one left it is that one's own, and with none it closes.
    fn leave_sheet(&mut self, gone: &[JobId], window: &mut Window, cx: &mut Context<Self>) {
        for id in gone {
            self.choosing.questions.leave(*id);
        }
        if let Some(open) = &self.choosing.torrent {
            if gone.contains(&open.id) {
                self.close_sheet(window, cx);
            }
            return;
        }
        let Some(open) = &mut self.choosing.open else {
            return;
        };
        match &mut open.about {
            About::Together(links) => {
                links.retain(|link| !gone.contains(&link.id));
                if links.len() > 1 {
                    let items: Vec<usize> = links.iter().map(|link| link.item).collect();
                    open.sheet.update(cx, |sheet, cx| sheet.keep(&items, cx));
                } else if let Some(last) = links.pop() {
                    open.about = About::One(last.id);
                    open.sheet
                        .update(cx, |sheet, cx| sheet.set_offer(last.offer, cx));
                } else {
                    self.close_sheet(window, cx);
                }
            }
            About::One(id) if gone.contains(id) => self.close_sheet(window, cx),
            About::One(_) => {}
        }
    }

    fn on_sheet(&mut self, event: &SheetEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SheetEvent::Download {
                choice,
                remember,
                folder,
                ..
            } => {
                let extras = Extras {
                    folder: folder.clone(),
                    remembers: *remember,
                };
                self.send_choice(choice, extras, window, cx);
            }
            SheetEvent::ReadAgain => {
                self.stop_asking();
                let open = self.choosing.open.as_ref();
                let ids = open.map_or_else(Vec::new, |open| open.about.ids());
                self.read(ids, window, cx);
            }
            SheetEvent::Cancel => {
                self.choosing.reading = None;
                let not_taken = self.choosing.questions.cancel();
                self.put_away(not_taken, cx);
            }
            SheetEvent::ChangeFolder => self.pick_for_sheet(window, cx),
            SheetEvent::OpenSettings => settings_window::open(Some(settings::Row::Ffmpeg), cx),
        }
    }

    /// Asks for a folder for the downloads of the open sheet. While the picker
    /// is open there is no second one for it.
    fn pick_for_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_free = |open: &&OpenSheet| open.picking.is_none();
        if self.choosing.open.as_ref().filter(is_free).is_none() {
            return;
        }
        // The sheet that asks holds the task, and takes it along when it goes.
        // So the open sheet is that one when the answer comes.
        let picking = self.pick_folder(
            |this, folder, cx| {
                let Some(open) = &mut this.choosing.open else {
                    return;
                };
                let (sheet, _ended) = (open.sheet.clone(), open.picking.take());
                if let Some(folder) = folder {
                    sheet.update(cx, |sheet, cx| sheet.set_folder(folder, cx));
                }
            },
            window,
            cx,
        );
        if let Some(open) = &mut self.choosing.open {
            open.picking = Some(picking);
        }
    }

    fn put_away(&mut self, not_taken: NotTaken, cx: &mut Context<Self>) {
        match not_taken {
            NotTaken::Remove(ids) => self.remove(&ids, false, cx),
            NotTaken::KeepWaiting => {}
        }
    }

    fn send_choice(
        &mut self,
        choice: &Choice,
        extras: Extras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.choosing.open else {
            return;
        };
        open.is_sending = true;
        match (&open.about, choice) {
            (
                About::Together(links),
                Choice::Items {
                    items,
                    preset: Some(preset),
                },
            ) => {
                let told = links.iter().filter(|link| items.contains(&link.item));
                let told = told.map(|link| (link.item, link.id)).collect();
                self.send_to_each(told, *preset, extras, window, cx);
            }
            (About::Together(_), _) => open.is_sending = false,
            (About::One(id), choice) => {
                let id = *id;
                self.send_to_one(id, choice.clone(), extras, window, cx);
            }
        }
    }

    fn send_to_one(
        &mut self,
        id: JobId,
        choice: Choice,
        extras: Extras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (core, answer) = (self.core.clone(), quality::for_core(&choice));
        let Extras { folder, remembers } = extras;
        let untold = self.stop_asking();
        let executor = cx.background_executor().clone();
        let is_untold = !untold.is_empty();
        self.await_answer(
            window,
            cx,
            async move || {
                if is_untold {
                    be_done_with(&core, id, &executor).await;
                }
                choose(&core, id, folder, answer).await
            },
            move |this, sheet, result, window, cx| {
                this.note_choice(id, &result, cx);
                let Err(e) = result else {
                    if remembers && let Some(preset) = preset_of(&choice) {
                        this.remember_quality(preset, sheet, cx);
                    }
                    // There may be none any more.
                    if let Some(window) = window {
                        this.close_sheet(window, cx);
                    }
                    return;
                };
                let refusal = quality::refusal(&e, &choice);
                let Some(window) = window else {
                    let text = match refusal {
                        Refusal::PickAnother(_, text) => text.to_owned(),
                        Refusal::Stay(text) | Refusal::Over(text) => text,
                        Refusal::ReadAgain => expired(sheet, cx),
                    };
                    this.complain(text, cx);
                    return;
                };
                if let Some(open) = &mut this.choosing.open {
                    open.is_sending = false;
                }
                match refusal {
                    Refusal::PickAnother(reason, text) => {
                        sheet.update(cx, |sheet, cx| sheet.refuse(&choice, reason, text, cx));
                    }
                    Refusal::Stay(text) => sheet.update(cx, |sheet, cx| {
                        sheet.set_message(Some(Message::Refused(text.into())), cx);
                    }),
                    Refusal::ReadAgain => sheet.update(cx, |sheet, cx| {
                        sheet.set_message(Some(Message::Expired), cx);
                    }),
                    Refusal::Over(text) => {
                        this.complain(text, cx);
                        this.close_sheet(window, cx);
                    }
                }
                this.go_on_asking(untold, cx);
                // It may have gone while it was told.
                this.look_after_sheets(Vec::new(), cx);
            },
        );
    }

    /// Every single video has this quality from now on, and no sheet. Said
    /// once: what is asked in this sheet after it is about the rest of its
    /// downloads. Nothing comes of it if the user has left the sheet since.
    fn remember_quality(
        &mut self,
        preset: Preset,
        sheet: &Entity<FormatSheet>,
        cx: &mut Context<Self>,
    ) {
        if sheet.read(cx).is_closing() {
            return;
        }
        sheet.update(cx, |sheet, cx| sheet.set_remembered(cx));
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let saved = async {
                let quality = Change::DefaultQuality(quality::default(preset));
                core.change_setting(quality).await?;
                core.change_setting(Change::AskQuality(AskQuality::Playlists))
                    .await
            };
            let saved = saved.await;
            let _ = this.update(cx, |this, cx| match saved {
                Ok(()) => {
                    let text = "Quality saved. Single videos now start at once.";
                    let toast = Toast::new(ToastKind::Done, text).action("Settings", |_, cx| {
                        settings_window::open(Some(settings::Row::AskQuality), cx);
                    });
                    this.toasts.update(cx, |toasts, cx| toasts.show(toast, cx));
                }
                Err(e) => this.show_error(&e, cx),
            });
        })
        .detach();
    }

    /// The core has looked for ffmpeg, and this is what came of it. Where there
    /// is one now, the banner goes, and a sheet that offers less for want
    /// of it looks again.
    pub(crate) fn ffmpeg_was_looked_for(&mut self, is_there: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.has_ffmpeg, is_there) == is_there {
            return;
        }
        cx.notify();
        self.choosing.forget_found();
        if !is_there {
            return;
        }
        let Some(open) = &self.choosing.open else {
            return;
        };
        let (ids, sheet) = (open.about.ids(), open.sheet.clone());
        // An open sheet has a window around it.
        let Some(window) = self.window.filter(|_| sheet.read(cx).wants_ffmpeg()) else {
            return;
        };
        sheet.update(cx, |sheet, cx| sheet.set_busy(true, cx));
        self.stop_asking();
        let main = cx.weak_entity();
        keys::on_window(window, cx, move |window, cx| {
            let _ = main.update(cx, |this, cx| {
                // It may have been closed, or be about others by now.
                if this.choosing.sheet() == Some(sheet) {
                    this.read(ids, window, cx);
                }
            });
        });
    }

    /// The core has taken the answer for this download, and news of what it
    /// does with it is on its way. It waits for nobody any more.
    fn note_answered(&mut self, id: JobId, cx: &mut Context<Self>) {
        self.choosing.questions.leave(id);
        self.list.leave_to_user(id, false);
        cx.notify();
    }

    /// The core has answered to the choice for this download.
    fn note_choice(&mut self, id: JobId, answer: &Result<(), CoreError>, cx: &mut Context<Self>) {
        match answer {
            Ok(()) => self.note_answered(id, cx),
            Err(e) => warn!("a quality was refused: {e}"),
        }
    }

    /// Gives each of these downloads of the open sheet the same quality. The
    /// core answers at once: it goes by what the pages told before.
    fn send_to_each(
        &mut self,
        told: Vec<(usize, JobId)>,
        preset: Preset,
        extras: Extras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Extras { folder, remembers } = extras;
        let (core, answer) = (
            self.core.clone(),
            quality::for_core(&Choice::Preset(preset)),
        );
        let untold = self.stop_asking();
        let executor = cx.background_executor().clone();
        let held = untold.clone();
        let ids: Vec<JobId> = told.iter().map(|(_, id)| *id).collect();
        self.await_answer(
            window,
            cx,
            async move || {
                let mut answers = Vec::with_capacity(told.len());
                for (item, id) in told {
                    if held.contains(&id) {
                        be_done_with(&core, id, &executor).await;
                    }
                    let told = choose(&core, id, folder.clone(), answer.clone());
                    answers.push((item, told.await));
                }
                answers
            },
            move |this, sheet, answers, window, cx| {
                // It was good enough for one of them.
                let is_used = answers.iter().any(|(_, answer)| answer.is_ok());
                if remembers && is_used {
                    this.remember_quality(preset, sheet, cx);
                }
                for (id, (_, answer)) in ids.into_iter().zip(&answers) {
                    this.note_choice(id, answer, cx);
                }
                let mut outcome = quality::outcome(preset, &answers);
                for text in std::mem::take(&mut outcome.told) {
                    this.complain(text, cx);
                }
                outcome.hold_back(sheet.read(cx).lacking(preset));
                if let Some(window) = window {
                    this.each_answered(preset, outcome, window, cx);
                    this.go_on_asking(untold, cx);
                    return;
                }
                // Those that were not ticked wait on too: without a window
                // nothing is taken out of the list.
                if outcome.is_stale {
                    this.complain(expired(sheet, cx), cx);
                }
                if !outcome.refused.is_empty() {
                    this.complain(outcome.text(), cx);
                }
            },
        );
    }

    /// Those that were refused stay in the sheet with their reasons, and the
    /// others have started.
    fn each_answered(
        &mut self,
        preset: Preset,
        mut outcome: quality::Outcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.choosing.open else {
            return;
        };
        open.is_sending = false;
        let About::Together(links) = &open.about else {
            return;
        };
        let sheet = open.sheet.clone();
        let ids: HashMap<usize, JobId> = links.iter().map(|link| (link.item, link.id)).collect();
        let of = |items: &[usize]| -> Vec<JobId> {
            let ids = items.iter().filter_map(|item| ids.get(item));
            ids.copied().collect()
        };
        let settled = of(&outcome.settled);
        let has_moved_on = sheet.read(cx).preset_chosen() != Some(preset);
        if outcome.refused.is_empty() && !outcome.is_stale {
            let not_ticked = of(&sheet.read(cx).unwanted());
            let not_taken = self.choosing.questions.not_ticked(not_ticked);
            self.put_away(not_taken, cx);
            self.close_sheet(window, cx);
            return;
        }
        if !settled.is_empty() {
            self.leave_sheet(&settled, window, cx);
        }
        let is_alone = matches!(
            self.choosing.open.as_ref().map(|open| &open.about),
            Some(About::One(_))
        );
        sheet.update(cx, |sheet, cx| {
            if outcome.is_stale {
                sheet.set_message(Some(Message::Expired), cx);
            } else if is_alone && let Some(last) = outcome.refused.pop() {
                let sent = Choice::Preset(preset);
                sheet.refuse_sent(&sent, last.reason, last.text, has_moved_on, cx);
            } else {
                let text = outcome.text();
                let refused = outcome.refused.into_iter();
                let refused = refused.map(|refused| (refused.item, refused.reason));
                sheet.refuse_some(preset, refused.collect(), text, cx);
            }
        });
        // One may have gone while they were told.
        self.look_after_sheets(Vec::new(), cx);
    }

    /// The pages of the open sheet have been read again. What can't be had
    /// any more says so in its row, and is not in the sheet.
    fn renew_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choosing = &mut self.choosing;
        let Some(open) = &choosing.open else {
            return;
        };
        let sheet = open.sheet.clone();
        let is_shared = matches!(open.about, About::Together(_));
        let mut left = Vec::new();
        for id in open.about.ids() {
            if is_shared && choosing.found.leads_to(id) == Some(LeadsTo::List) {
                choosing.questions.ask_later(id);
            } else if let Some(link) = choosing.found.take(id) {
                left.push(link);
            } else {
                choosing.questions.leave(id);
            }
        }
        if let Some((about, mut offer)) = About::new(left) {
            offer.picture = self.picture_for(&about);
            if let Some(open) = &mut self.choosing.open {
                open.about = about;
            }
            sheet.update(cx, |sheet, cx| sheet.set_offer(offer, cx));
            self.ask_where_it_goes(true, cx);
            self.ask_what_can_be_had(cx);
        } else {
            // Another sheet would hide why there is none for this.
            choosing.questions.stop();
            self.close_sheet(window, cx);
        }
    }

    /// Tells the core what was chosen in the open sheet. A sheet that is
    /// closed takes its answer along. If it goes with its window, the choice
    /// counts all the same: `then` hears the answer without a window, and with
    /// a sheet that nobody sees.
    fn await_answer<T: 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        ask: impl AsyncFnOnce() -> T + 'static,
        then: impl FnOnce(&mut Self, &Entity<FormatSheet>, T, Option<&mut Window>, &mut Context<Self>)
        + 'static,
    ) {
        let Some(open) = &mut self.choosing.open else {
            return;
        };
        let sheet = open.sheet.clone();
        open.answer = Some(cx.spawn_in(window, async move |this, cx| {
            let mut left = Some((ask().await, then));
            let _ = this.update_in(cx, |this, window, cx| {
                if this.choosing.sheet().as_ref() == Some(&sheet)
                    && let Some((answer, then)) = left.take()
                {
                    then(this, &sheet, answer, Some(window), cx);
                }
            });
            if let Some((answer, then)) = left {
                // What goes through `cx` itself needs the window.
                let app: &mut AsyncApp = cx;
                let _ = this.update(app, |this, cx| then(this, &sheet, answer, None, cx));
            }
        }));
    }

    // ---- the banner ---------------------------------------------------------

    /// What the banner says about the downloads that wait. Nothing while a
    /// sheet asks about them, or the pages of the links that were added with
    /// them are being read.
    pub(super) fn waiting_banner(&self) -> Option<Waiting> {
        let choosing = &self.choosing;
        if choosing.is_open() {
            return None;
        }
        let mut waiting = self.list.waiting();
        waiting.retain(|id| !choosing.questions.is_held(*id));
        (!waiting.is_empty()).then(|| Waiting {
            count: waiting.len(),
            is_busy: choosing.reading.is_some(),
        })
    }
}

/// What is asked for in a sheet beside the quality.
struct Extras {
    /// The folder that the user picked, if they did.
    folder: Option<PathBuf>,
    /// The quality is to be the default.
    remembers: bool,
}

/// Waits until the core has let go of what it was looking into for this
/// download, which was called off. It has the answer to this in its memory,
/// unless a server is slow. Then it takes any choice, and the row of the
/// download says so if it can't be had.
async fn be_done_with(core: &CoreHandle, id: JobId, executor: &BackgroundExecutor) {
    let answer = core.choices(id).with_timeout(LET_GO_IN, executor);
    // What comes of it shows in the choice.
    let _ = answer.await;
}

/// Tells the core where a download goes, if the user has said so, and what of
/// it is wanted.
async fn choose(
    core: &CoreHandle,
    id: JobId,
    folder: Option<PathBuf>,
    answer: CoreChoice,
) -> Result<(), CoreError> {
    if let Some(folder) = folder {
        core.set_folder(id, folder).await?;
    }
    core.choose(id, answer).await
}

/// What this sheet says when the pages have to be read again.
fn expired(sheet: &Entity<FormatSheet>, cx: &mut App) -> String {
    sheet.update(cx, |sheet, cx| {
        sheet.set_message(Some(Message::Expired), cx);
        sheet.message_text().unwrap_or_default()
    })
}

/// The preset of a choice, which can become the default.
fn preset_of(choice: &Choice) -> Option<Preset> {
    match choice {
        Choice::Preset(preset) => Some(*preset),
        Choice::Items { preset, .. } => *preset,
        Choice::Format(_) => None,
    }
}

/// How far a download is, by the state of its row. `None`: it has none.
fn stage(row: Option<&Row>) -> Stage {
    if row.is_some_and(Row::is_unopened) {
        // The core mostly has the answer already.
        return Stage::Reading;
    }
    match row.map(Row::state) {
        Some(State::Queued) => Stage::Queued,
        Some(State::FindingMedia) => Stage::Reading,
        Some(State::GettingDetails) => Stage::AskingPeers,
        Some(State::ChooseQuality | State::ChooseFiles) => Stage::Waits,
        _ => Stage::Settled,
    }
}
