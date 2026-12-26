//! The format sheet in the window (§5.10): when it opens, what its buttons
//! do, and which download is next. What may open and in which order is
//! decided in `questions`, what a sheet offers in `quality`.
//!
//! Every link is added so that it waits for an answer. Before anybody is
//! asked, the window looks at what the link led to, and answers by itself
//! where there is nothing to ask.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use allmedia_core::{
    AskQuality, Change, Choice as CoreChoice, CoreError, CoreEvent, Failure, FailureFacts,
    FailureKind, Inspection, JobId, JobState,
};
use gpui::{
    App, Context, DismissEvent, Entity, FocusHandle, Focusable, Subscription, Task, Window,
    prelude::*,
};
use tokio::sync::oneshot;
use tracing::warn;

use super::{
    MainView, keys,
    model::{Row, State},
    quality::{self, Found, Refusal},
    questions::{Around, Cancelled, Opened, Questions, Stage},
};
use crate::{
    settings, settings_window,
    sheet::{Choice, FormatSheet, Message, Offer, Options, Preset, SheetEvent},
    ui::{Toast, ToastKind},
};

/// How long what a look found is good for a sheet. The core goes by what a
/// page told for as long, and then reads it again.
const GOOD_FOR: Duration = Duration::from_secs(5 * 60);

/// One sheet follows the other, and nothing shows in between. Unless the core
/// takes longer than this to say what the next one offers.
pub(super) const A_MOMENT: Duration = Duration::from_millis(300);

/// The sheet of the window and what leads to it.
pub(super) struct Choosing {
    pub(super) questions: Questions,
    /// The downloads that the window looks into or answers for. Dropped, a
    /// look is forgotten.
    looks: HashMap<JobId, Task<()>>,
    /// What the looks found, for the first sheet of each download. A server
    /// that does not answer keeps whoever asks waiting, and once is enough.
    found: HashMap<JobId, (Instant, Box<Offer>)>,
    reading: Option<Reading>,
    open: Option<OpenSheet>,
    /// What had the focus when the first sheet of a round was asked for.
    back: Option<FocusHandle>,
    /// The banner's button. It is gone while a sheet is open.
    pub(super) banner_button: FocusHandle,
}

/// The core is asked what a download offers. Dropped, it is forgotten.
struct Reading {
    id: JobId,
    /// What the link field held when it began.
    typed: String,
    /// The banner says that the app is at it: somebody asked for it just now,
    /// or it takes longer than a moment.
    is_told: bool,
    _task: Task<()>,
    _moment: Option<Task<()>>,
}

struct OpenSheet {
    id: JobId,
    sheet: Entity<FormatSheet>,
    /// The core's answer to what was pressed last.
    answer: Option<Task<()>>,
    /// The system's picker, open for a folder for this download. It stays
    /// open when the sheet closes, and then nobody waits for its answer.
    picking: Option<Task<()>>,
    _events: [Subscription; 2],
}

impl Choosing {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            questions: Questions::default(),
            looks: HashMap::new(),
            found: HashMap::new(),
            reading: None,
            open: None,
            back: None,
            banner_button: cx.focus_handle(),
        }
    }

    /// The sheet, for the window to draw over everything else.
    pub(super) fn sheet(&self) -> Option<Entity<FormatSheet>> {
        self.open.as_ref().map(|open| open.sheet.clone())
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn is_reading(&self, id: JobId) -> bool {
        self.reading
            .as_ref()
            .is_some_and(|reading| reading.id == id)
    }

    /// What was found is no longer what a sheet is to offer.
    pub(super) fn forget_found(&mut self) {
        self.found.clear();
    }

    /// What the look into this download has found a while ago at most. Once:
    /// a second sheet for it asks the core anew.
    fn just_found(&mut self, id: JobId) -> Option<Offer> {
        let (at, offer) = self.found.remove(&id)?;
        (at.elapsed() < GOOD_FOR).then_some(*offer)
    }
}

/// What the banner about waiting downloads says.
pub(super) struct Waiting {
    pub(super) count: usize,
    /// The page of the first one is being read.
    pub(super) is_busy: bool,
}

impl MainView {
    // ---- what the core tells ------------------------------------------------

    /// A link was added in this run of the app.
    pub(super) fn note_added(&mut self, id: JobId, at: i64) {
        self.choosing.questions.added(id, at);
    }

    /// A download has changed, or is gone.
    pub(super) fn note_stage(&mut self, id: JobId, cx: &mut Context<Self>) {
        if !self.list.is_unopened(id) {
            self.choosing.looks.remove(&id);
        } else if !self.choosing.looks.contains_key(&id) {
            self.look_into(id, cx);
        }
        if !self.list.waits(id) {
            self.choosing.found.remove(&id);
        }
        let due = self.choosing.questions.note(id, self.stage_of(id));
        self.tell_of_stuck();
        self.look_after_sheets(due, cx);
    }

    /// The whole list was read anew.
    pub(super) fn note_all_stages(&mut self, cx: &mut Context<Self>) {
        let list = &self.list;
        self.choosing.looks.retain(|id, _| list.is_unopened(*id));
        self.choosing.found.retain(|id, _| list.waits(*id));
        for id in self.list.unopened() {
            if !self.choosing.looks.contains_key(&id) {
                self.look_into(id, cx);
            }
        }
        let list = &self.list;
        self.choosing
            .questions
            .catch_up(|id| stage(list.get(id).map(|row| row.state())));
        self.tell_of_stuck();
        self.look_after_sheets(Vec::new(), cx);
    }

    /// What downloads can be in front of the queue for long.
    fn tell_of_stuck(&mut self) {
        let mut rows = self.list.rows().iter();
        self.choosing.questions.tell_of_stuck(|| {
            rows.any(|row| matches!(row.state(), State::Downloading | State::Finishing))
        });
    }

    fn stage_of(&self, id: JobId) -> Stage {
        stage(self.list.get(id).map(|row| row.state()))
    }

    /// Opens a sheet for these downloads if one may open by itself, and takes
    /// away one whose download is no longer there to choose for. The core's
    /// news come without a window, so this goes and gets it.
    pub(super) fn look_after_sheets(&mut self, mut due: Vec<JobId>, cx: &mut Context<Self>) {
        let is_stale = |this: &Self| {
            let open = this.choosing.open.as_ref();
            open.is_some_and(|open| !this.list.waits(open.id))
        };
        if due.is_empty() && !is_stale(self) {
            return;
        }
        let main = cx.weak_entity();
        keys::on_window(self.window, cx, move |window, cx| {
            let _ = main.update(cx, |this, cx| {
                if is_stale(this) {
                    this.close_sheet(window, cx);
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
            is_occupied: self.choosing.is_open()
                || self.asking.is_some()
                || self.crashed.is_some()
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
                    Ok(Found::Sheet(offer)) => {
                        this.note_media(id, &offer, cx);
                        this.choosing.found.insert(id, (Instant::now(), offer));
                        this.leave_to_user(id, cx);
                    }
                    Ok(Found::Take(answer)) => this.take(id, answer, cx),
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
    /// has done it, the row says that it is finding the media: a long list
    /// takes a moment.
    fn take(&mut self, id: JobId, answer: CoreChoice, cx: &mut Context<Self>) {
        self.list.leave_to_user(id, false);
        cx.notify();
        let core = self.core.clone();
        let taking = cx.spawn(async move |this, cx| {
            let Err(e) = core.choose(id, answer).await else {
                return;
            };
            let _ = this.update(cx, |this, cx| match e {
                // The link was a list when it was added, and is a file now.
                CoreError::NotAllowed(why) => {
                    this.fail(id, failure(FailureKind::FormatGone, why.to_owned()), cx);
                }
                e => this.cannot_ask(id, &e, cx),
            });
        });
        self.choosing.looks.insert(id, taking);
        // Links that were added together with it need not wait for it.
        let due = self.choosing.questions.note(id, Stage::Settled);
        self.look_after_sheets(due, cx);
    }

    /// The core could not say what the download offers, or not take all of a
    /// list.
    fn cannot_ask(&mut self, id: JobId, error: &CoreError, cx: &mut Context<Self>) {
        match error {
            CoreError::Failed(why) => {
                self.fail(id, why.clone(), cx);
            }
            CoreError::TooManyItems { .. } => {
                let mut why = failure(FailureKind::Unsupported, error.to_string());
                why.facts.list_too_long = true;
                self.fail(id, why, cx);
            }
            // It is gone or settled, or the app is closing. News of that is
            // on its way.
            CoreError::NoSuchJob(_) | CoreError::NotAllowed(_) | CoreError::Shutdown => {
                self.leave_to_user(id, cx);
            }
            other => self.fail(id, failure(FailureKind::Other, other.to_string()), cx),
        }
    }

    /// Has the row say that the download failed. The core goes on waiting for
    /// an answer that nobody can give, and has no failure for that.
    fn fail(&mut self, id: JobId, why: Failure, cx: &mut Context<Self>) {
        let row = self.list.get(id);
        let Some(row) = row.filter(|row| row.job.details.awaiting_choice) else {
            return;
        };
        let mut job = row.job.clone();
        job.state = JobState::Failed {
            reason: why.message,
        };
        job.details.failure = Some(why.kind);
        job.details.facts = why.facts;
        self.apply(CoreEvent::Changed(job), cx);
    }

    // ---- opening ------------------------------------------------------------

    /// Asks for the quality of those of these downloads that wait for one, in
    /// a sheet after the other.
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
        if let Some(id) = self.choosing.questions.begin(ids, opened) {
            self.ask_for(id, opened == Opened::ByHand, window, cx);
        }
        cx.notify();
    }

    /// Opens the sheet of this download with what a look has just found, or
    /// else once the core has said what there is to choose from. The core
    /// mostly knows, but may have to read the page again.
    fn ask_for(&mut self, id: JobId, is_told: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(offer) = self.choosing.just_found(id) {
            self.open_sheet(id, offer, window, cx);
            return;
        }
        let core = self.core.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let found = core.choices(id).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.choices_read(id, found, window, cx);
            });
        });
        let moment = (!is_told).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(A_MOMENT).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(reading) = &mut this.choosing.reading {
                        reading.is_told = true;
                        cx.notify();
                    }
                });
            })
        });
        self.choosing.reading = Some(Reading {
            id,
            typed: self.input.read(cx).text().to_owned(),
            is_told,
            _task: task,
            _moment: moment,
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
        let Some(reading) = self.choosing.reading.take() else {
            return;
        };
        let Some((_, opened)) = self.choosing.questions.now() else {
            return;
        };
        // Somebody has settled it in the meantime.
        if !self.list.waits(id) {
            self.next_sheet(window, cx);
            return;
        }
        let offer = match quality::found(found, &self.settings.default_quality) {
            Ok(Found::Sheet(offer)) => {
                self.note_media(id, &offer, cx);
                *offer
            }
            Ok(Found::Take(answer)) => {
                self.take(id, answer, cx);
                self.next_sheet(window, cx);
                return;
            }
            Err(e) => {
                self.cannot_ask(id, &e, cx);
                self.end_round(window, cx);
                return;
            }
        };
        if !opened.may_open(self.around(Some(&reading.typed), window, cx)) {
            self.end_round(window, cx);
            return;
        }
        self.open_sheet(id, offer, window, cx);
    }

    fn open_sheet(&mut self, id: JobId, offer: Offer, window: &mut Window, cx: &mut Context<Self>) {
        let options = Options {
            folder: self.folder_of(id),
            preset: quality::preset(&self.settings.default_quality),
        };
        let sheet = cx.new(|cx| FormatSheet::new(offer, options, window, cx));
        let events = [
            cx.subscribe_in(&sheet, window, move |this, _, event, window, cx| {
                this.on_sheet(id, event, window, cx);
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
            id,
            sheet,
            answer: None,
            picking: None,
            _events: events,
        });
    }

    /// The folder that the file of this download goes to.
    fn folder_of(&self, id: JobId) -> PathBuf {
        let own = |row: &Row| row.job.details.folder.clone();
        let own = self.list.get(id).and_then(own);
        own.unwrap_or_else(|| self.folder.clone())
    }

    /// Goes on to the next download of the round, if there is one and nothing
    /// has come in the way.
    fn next_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = &self.list;
        let next = self.choosing.questions.go_on(|id| list.waits(id));
        match next {
            Some((id, opened)) if opened.may_open(self.around(None, window, cx)) => {
                self.ask_for(id, false, window, cx);
            }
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
        if let Some(sheet) = self.choosing.sheet() {
            sheet.update(cx, |sheet, cx| sheet.close(window, cx));
        }
    }

    fn on_sheet(
        &mut self,
        id: JobId,
        event: &SheetEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SheetEvent::Download {
                choice,
                remember,
                folder,
                ..
            } => self.send_choice(id, choice, *remember, folder, window, cx),
            SheetEvent::ReadAgain => self.read_again(id, window, cx),
            SheetEvent::Cancel => match self.choosing.questions.cancel() {
                Cancelled::Remove(id) => self.remove(&[id], false, cx),
                Cancelled::KeepWaiting => {}
            },
            SheetEvent::ChangeFolder => self.pick_for_sheet(window, cx),
            SheetEvent::OpenSettings => settings_window::open(Some(settings::Row::Ffmpeg), cx),
        }
    }

    /// Asks for a folder for the download of the open sheet. While the picker
    /// is open there is no second one for it.
    fn pick_for_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_free = |open: &&OpenSheet| open.picking.is_none();
        if self.choosing.open.as_ref().filter(is_free).is_none() {
            return;
        }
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

    fn send_choice(
        &mut self,
        id: JobId,
        choice: &Choice,
        remember: bool,
        folder: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(answer) = quality::for_core(choice) else {
            return;
        };
        let (core, choice) = (self.core.clone(), choice.clone());
        let elsewhere = (folder != self.folder_of(id)).then(|| folder.to_owned());
        let default = match choice {
            Choice::Preset(preset) if remember => Some(preset),
            _ => None,
        };
        // The download may be on its way before the answer is here, and the
        // sheet is closed then. All of this is done nevertheless.
        let (answered, chosen) = oneshot::channel();
        cx.spawn(async move |this, cx| {
            let chosen = async {
                if let Some(folder) = elsewhere {
                    core.set_folder(id, folder).await?;
                }
                core.choose(id, answer).await
            };
            let chosen = chosen.await;
            if let (Ok(()), Some(preset)) = (&chosen, default) {
                let _ = this.update(cx, |this, cx| this.remember_quality(preset, cx));
            }
            // Nobody listens once the sheet is closed.
            let _ = answered.send(chosen);
        })
        .detach();
        self.await_answer(
            window,
            cx,
            async move || chosen.await.unwrap_or(Err(CoreError::Shutdown)),
            move |this, sheet, result, window, cx| match result.as_ref().map_err(quality::refusal) {
                Ok(()) => sheet.update(cx, |sheet, cx| sheet.close(window, cx)),
                Err(refusal) => {
                    if let Err(e) = &result {
                        warn!("a quality was refused: {e}");
                    }
                    match refusal {
                        Refusal::PickAnother(reason, text) => {
                            sheet.update(cx, |sheet, cx| sheet.refuse(&choice, reason, text, cx));
                        }
                        Refusal::ReadAgain => sheet.update(cx, |sheet, cx| {
                            sheet.set_message(Some(Message::Expired), cx);
                        }),
                        Refusal::Over(text) => {
                            this.complain(text, cx);
                            sheet.update(cx, |sheet, cx| sheet.close(window, cx));
                        }
                    }
                }
            },
        );
    }

    /// Every single video has this quality from now on, and no sheet.
    fn remember_quality(&mut self, preset: Preset, cx: &mut Context<Self>) {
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
    pub(crate) fn ffmpeg_was_looked_for(
        &mut self,
        is_there: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::replace(&mut self.has_ffmpeg, is_there) == is_there {
            return;
        }
        cx.notify();
        self.choosing.forget_found();
        if !is_there {
            return;
        }
        let open = self.choosing.open.as_ref();
        if let Some((id, sheet)) = open.map(|open| (open.id, open.sheet.clone()))
            && sheet.read(cx).wants_ffmpeg()
        {
            sheet.update(cx, |sheet, cx| sheet.set_busy(true, cx));
            self.read_again(id, window, cx);
        }
    }

    fn read_again(&mut self, id: JobId, window: &mut Window, cx: &mut Context<Self>) {
        let core = self.core.clone();
        self.await_answer(
            window,
            cx,
            async move || core.choices(id).await,
            move |this, sheet, found, window, cx| {
                match quality::found(found, &this.settings.default_quality) {
                    Ok(Found::Sheet(offer)) => {
                        sheet.update(cx, |sheet, cx| sheet.set_offer(*offer, cx));
                        return;
                    }
                    Ok(Found::Take(answer)) => this.take(id, answer, cx),
                    Err(e) => {
                        this.cannot_ask(id, &e, cx);
                        this.choosing.questions.stop();
                    }
                }
                sheet.update(cx, |sheet, cx| sheet.close(window, cx));
            },
        );
    }

    /// Asks the core something for the open sheet. The answer counts only
    /// while that sheet is there.
    fn await_answer<T: 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        ask: impl AsyncFnOnce() -> T + 'static,
        then: impl FnOnce(&mut Self, &Entity<FormatSheet>, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let task = cx.spawn_in(window, async move |this, cx| {
            let answer = ask().await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Some(sheet) = this.choosing.sheet() {
                    then(this, &sheet, answer, window, cx);
                }
            });
        });
        if let Some(open) = &mut self.choosing.open {
            open.answer = Some(task);
        }
    }

    // ---- the banner ---------------------------------------------------------

    /// What the banner says about the downloads that wait. Nothing while a
    /// sheet asks about them, or is about to in a moment, or the pages of the
    /// links that were added with them are being read.
    pub(super) fn waiting_banner(&self) -> Option<Waiting> {
        let choosing = &self.choosing;
        let reading = choosing.reading.as_ref();
        if choosing.is_open() || reading.is_some_and(|reading| !reading.is_told) {
            return None;
        }
        let mut waiting = self.list.waiting();
        waiting.retain(|id| !choosing.questions.is_held(*id));
        (!waiting.is_empty()).then(|| Waiting {
            count: waiting.len(),
            is_busy: reading.is_some(),
        })
    }
}

/// How far a download is, by the state of its row. `None`: it has none.
fn stage(state: Option<State>) -> Stage {
    match state {
        Some(State::Queued) => Stage::Queued,
        Some(State::FindingMedia) => Stage::Reading,
        Some(State::ChooseQuality) => Stage::Waits,
        _ => Stage::Settled,
    }
}

/// A failure of this window's own.
fn failure(kind: FailureKind, message: String) -> Failure {
    Failure {
        kind,
        message,
        facts: FailureFacts::default(),
    }
}
