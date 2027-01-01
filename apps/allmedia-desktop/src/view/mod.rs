//! The main window: a sidebar with filters and a live speed graph, a link
//! field, and the download list.

use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_core::{Conditions, CoreError, CoreEvent, CoreHandle, JobId, JobView, Settings};
use allmedia_ipc::Link;
use allmedia_log::crash::Report;
use gpui::{
    AnyView, AnyWindowHandle, AsyncApp, ClipboardItem, Context, DismissEvent, Div, Entity,
    FocusHandle, Focusable, MouseMoveEvent, ScrollHandle, SharedString, StyleRefinement,
    Subscription, Task, UniformListScrollHandle, WeakEntity, Window, div, prelude::*,
};
use tokio::sync::broadcast::{Receiver, error::RecvError};
use tracing::{error, info, warn};

use crate::{
    clipboard::{Offered, Watcher},
    cookies::Cookies,
    crash::{self, CrashDialog, CrashEvent, OpenLink},
    format::Day,
    input::{Clip, Submit, TextInput},
    instance::add_each,
    notices::{self, News},
    paths::{self, SaveFolder},
    refused::Refused,
    settings::{PickPath, system_picker},
    theme::{
        self, FeaturesExt, KeyboardNav, MS_DONE_FADE, MS_DONE_HOLD, MS_SPEED_SAMPLE, SIDEBAR_W,
        SLOT, SPEED_SAMPLES_METER, TEXT_MD, TextExt, Theme,
    },
    ui::{Motion, Pictures, Sample, Scrollbar, Stage, Toasts, keyboard_root},
};

mod background;
mod banners;
mod blocked;
mod choosing;
mod commands;
mod empty;
mod failures;
mod files;
mod fresh;
mod header;
mod history;
mod keys;
mod limits;
mod list;
mod lists;
mod logins;
mod menu;
mod menus;
mod messages;
mod meter;
mod model;
mod needs;
mod news;
mod pane;
mod pieces;
mod quality;
mod questions;
mod row;
mod sidebar;
mod status;
#[cfg(test)]
mod tests;
mod ticks;
mod toolbar;
mod words;

use keys::TabPlace;
pub(crate) use keys::{
    CloseWindow, HideApp, HideOtherApps, MinimiseWindow, OpenSettings, ShowWindow,
    ToggleFullScreen, ZoomWindow,
};
pub(crate) use messages::can_write;
use model::{Columns, Downloads, Filter, NavItem, Selection, Toggle};
pub(crate) use words::error_text;

/// The view outlives its window: the app can go on without one, and show
/// this in another later. So a new field belongs on one of the lists in
/// [`MainView::leave_window`], which does not compile without it: what goes
/// with the window is let go of there. A dialog or a sheet also counts in
/// [`MainView::has_panel`].
pub(crate) struct MainView {
    core: CoreHandle,
    /// `None` while the app goes on without it.
    window: Option<AnyWindowHandle>,
    /// The interface font's family: the bundled one, or the system's if it
    /// could not be registered.
    font: SharedString,
    settings: Arc<Settings>,
    /// What says beside the settings where files are saved.
    downloads: SaveFolder,
    /// Where they are saved now, and how that is shown.
    folder: PathBuf,
    folder_name: String,
    /// The network and the disks, as the core sees them.
    conditions: Arc<Conditions>,
    /// Whether the last look for ffmpeg found one. It is only known once it
    /// has been asked for.
    has_ffmpeg: bool,
    /// Asks the user for a folder.
    pick_path: PickPath,
    /// The picker that the banner about the folder has opened.
    picking: Option<Task<()>>,
    /// Asks them for torrent files, and that while it is open.
    pick_files: files::PickFiles,
    picking_files: Option<Task<()>>,
    /// The files that are dragged over the window, of any kind.
    dragged: Vec<PathBuf>,
    /// What a drag of a test has with it: only gpui can put files into one.
    #[cfg(test)]
    drags: Option<Vec<PathBuf>>,
    input: Entity<TextInput>,
    /// What the core refused of what was in the field, which is marked for as
    /// long as it holds exactly this.
    not_a_link: Option<NotALink>,
    /// The text of the field that the core is taking as a link. The field is
    /// as good as empty while it holds this.
    adding: Option<String>,
    /// Watches for copied links if the user wants it, and what it offers.
    copied: Entity<Watcher>,
    offered: Option<Offered>,
    list: Downloads,
    /// The item of the sidebar whose downloads the list shows.
    filter: NavItem,
    /// The item the keyboard is on, while the sidebar has it.
    nav_at: NavItem,
    nav_scroll: ScrollHandle,
    nav_scrollbar: Entity<Scrollbar>,
    selection: Selection,
    presses: row::Presses,
    /// Indices into `rows` that pass `filter`; rebuilt every render.
    visible: Vec<usize>,
    /// The columns the window has room for; set every render.
    columns: Columns,
    /// The speed of all downloads together, one sample a second, the newest
    /// last.
    speeds: VecDeque<Sample>,
    /// The question for the pieces of torrents, until it is answered.
    asking_pieces: Option<Task<()>>,
    /// The day the rows are read on, which tells how they write a date.
    today: Option<Day>,
    toasts: Entity<Toasts>,
    offers: Option<Rc<commands::Offers>>,
    /// The row menu and the dialog, while there is one.
    row_menu: Option<menu::RowMenu>,
    asking: Option<messages::Asking>,
    /// The dialog about the last crash. It comes before everything else.
    crashed: Option<Crashed>,
    /// The format sheet, and the downloads that wait for one.
    choosing: choosing::Choosing,
    /// The user's cookies, and the dialog that asks before some are taken.
    logins: logins::Logins,
    /// The dialog that takes another link for a download.
    linking: Option<fresh::Linking>,
    /// The one that takes a limit for a torrent.
    limiting: Option<limits::Limiting>,
    /// Opens a page in the browser.
    open_page: OpenLink,
    more_places: menu::MorePlaces,
    /// Those of the rows in sight.
    pictures: Entity<Pictures>,
    #[cfg(test)]
    rows_drawn: std::cell::Cell<usize>,
    /// The folders for new downloads that one could not be saved to.
    watched: Vec<blocked::Watched>,
    /// The regions of the window, which are drawn anew only when something
    /// in them changes, and what moves over them on every frame.
    content: Entity<Content>,
    stage: Stage,
    motion: Entity<Motion>,
    /// The details of what is selected, a view of its own under the list.
    pane: pane::Pane,
    /// What the menu bar was last set with.
    menus: Option<menus::Labels>,
    scroll: UniformListScrollHandle,
    scrollbar: Entity<Scrollbar>,
    /// Has the focus when nothing in the window does.
    root_focus: FocusHandle,
    nav_focus: FocusHandle,
    /// While the list has it, the arrows and the single keys are the
    /// list's. The link field has a focus of its own.
    list_focus: FocusHandle,
    _events: Task<()>,
    _sampler: Task<()>,
    /// Enter in the link field, the field's edits, copied links, and any
    /// change of this view.
    _subscriptions: [Subscription; 6],
    /// What the window that shows it tells.
    _window: [Subscription; 4],
}

/// A text in the link field that the core did not take.
struct NotALink {
    text: String,
    why: SharedString,
}

/// A download that could not write to its folder.
#[derive(Clone)]
struct Stuck {
    own: PathBuf,
    /// Where it would go if it were added now.
    wanted: PathBuf,
    /// It has begun there, and can go to no other.
    is_kept: bool,
}

/// The dialog about a crash, and what waits until it is closed.
struct Crashed {
    dialog: Entity<CrashDialog>,
    /// Downloads whose sheet wanted to open by itself.
    due: Vec<JobId>,
    _events: [Subscription; 2],
}

impl MainView {
    pub(crate) fn new(
        core: CoreHandle,
        font: &'static str,
        downloads: SaveFolder,
        cookies: Entity<Cookies>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        keys::init(cx);
        cx.set_global(KeyboardNav::default());
        let input = cx.new(|cx| {
            TextInput::new("Paste a link or magnet", cx).tab_index(TabPlace::LinkField.index())
        });
        let (nav_focus, list_focus) = (cx.focus_handle(), cx.focus_handle());
        let pictures = Pictures::new(SLOT, cx);
        let copied = cx.new(|_| Watcher::new(core.clone()));
        let subscriptions = [
            // One has come.
            cx.observe(&pictures, |_, _, cx| cx.notify()),
            cx.subscribe(&input, |this, _, _: &Submit, cx| this.add(cx)),
            // The Download button follows whether the field holds anything,
            // and a refused link is forgiven as soon as the text changes.
            cx.observe(&input, |this, input, cx| {
                let text = input.read(cx).text();
                if this.not_a_link.as_ref().is_some_and(|was| was.text != text) {
                    this.not_a_link = None;
                }
                cx.notify();
            }),
            cx.subscribe(&input, |this, _, clip: &Clip, cx| {
                this.copied.update(cx, |copied, cx| match clip {
                    Clip::Copied(text) => copied.copied_here(text, cx),
                    Clip::Pasted(text) => copied.pasted_here(text, cx),
                });
            }),
            cx.observe(&copied, |this, copied, cx| {
                this.offered = copied.read(cx).offered();
                cx.notify();
            }),
            cx.observe_self(|this, cx| {
                this.offers = None;
                this.refresh_details(cx);
            }),
        ];
        let heard = background::hear(&copied, &nav_focus, &list_focus, window, cx);
        window.focus(&input.focus_handle(cx));

        // Subscribe first, then read: a change racing the list is applied
        // twice, which is harmless, instead of being lost.
        let events = core.subscribe();
        // The window's first frame can be on screen for long: gpui draws no
        // frame while another window covers this one, and takes a moment to
        // start again after. So the list is in the first frame. The core
        // answers in well under a millisecond, on threads of its own; should
        // it be busy, the window opens without the list.
        let first = cx
            .background_executor()
            .block_with_timeout(FIRST_LIST_WAIT, read_list(core.clone()))
            .ok();
        let is_read = first.is_some();
        let events = cx.spawn({
            let core = core.clone();
            async move |this, cx| pump_events(core, events, is_read, this, cx).await
        });
        let sampler = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(MS_SPEED_SAMPLE))
                    .await;
                let told = this.update(cx, |v, cx| {
                    v.sample_speed(cx);
                    v.turn_page(cx);
                });
                if told.is_err() {
                    return;
                }
            }
        });

        let (stage, scroll) = (Stage::default(), UniformListScrollHandle::new());
        let nav_scroll = ScrollHandle::new();
        let main = cx.entity();
        let settings = Arc::<Settings>::default();
        let folder = downloads.folder(&settings).to_owned();
        let mut view = Self {
            core,
            window: Some(window.window_handle()),
            font: font.into(),
            settings,
            folder_name: paths::shown(&folder),
            downloads,
            folder,
            pick_path: system_picker(),
            picking: None,
            pick_files: files::system_picker(),
            picking_files: None,
            dragged: Vec::new(),
            #[cfg(test)]
            drags: None,
            conditions: Arc::default(),
            has_ffmpeg: false,
            input,
            not_a_link: None,
            adding: None,
            copied,
            offered: None,
            list: Downloads::default(),
            filter: Filter::All.into(),
            nav_at: Filter::All.into(),
            nav_scrollbar: cx.new(|_| Scrollbar::new(nav_scroll.clone())),
            nav_scroll,
            selection: Selection::default(),
            presses: row::Presses::default(),
            visible: Vec::new(),
            columns: Columns::default(),
            speeds: VecDeque::from(vec![Sample::default(); SPEED_SAMPLES_METER]),
            asking_pieces: None,
            today: Day::today(),
            toasts: cx.new(|cx| Toasts::new(window, cx)),
            offers: None,
            row_menu: None,
            asking: None,
            crashed: None,
            choosing: choosing::Choosing::new(cx),
            logins: logins::Logins::new(cookies, cx),
            linking: None,
            limiting: None,
            open_page: Rc::new(|page, cx| cx.open_url(page)),
            more_places: menu::MorePlaces::default(),
            pictures,
            #[cfg(test)]
            rows_drawn: std::cell::Cell::default(),
            watched: Vec::new(),
            content: cx.new(|cx| Content::new(&main, cx)),
            motion: cx.new(|_| Motion::new(stage.clone())),
            stage,
            pane: pane::Pane::new(window, cx),
            menus: None,
            scrollbar: cx.new(|_| Scrollbar::of_list(&scroll)),
            scroll,
            root_focus: cx.focus_handle(),
            nav_focus,
            list_focus,
            _events: events,
            _sampler: sampler,
            _subscriptions: subscriptions,
            _window: heard,
        };
        if let Some(read) = first {
            view.reset(read, cx);
        }
        view
    }

    /// Offers the report of the last crash. For a window that has just opened:
    /// nothing else has come up in it yet, and until the dialog is closed no
    /// sheet, menu or question does.
    pub(crate) fn offer_report(
        &mut self,
        report: Report,
        open_link: OpenLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = crash::offer(report, open_link, window, cx) else {
            return;
        };
        let events = [
            cx.subscribe(&dialog, |this, _, event, cx| match event {
                CrashEvent::Copied => this.say("Report copied.", cx),
            }),
            cx.subscribe(&dialog, |this, _, _: &DismissEvent, cx| {
                if let Some(Crashed { due, .. }) = this.crashed.take() {
                    this.look_after_sheets(due, cx);
                }
                cx.notify();
            }),
        ];
        self.crashed = Some(Crashed {
            dialog,
            due: Vec::new(),
            _events: events,
        });
        cx.notify();
    }

    // ---- core events --------------------------------------------------------

    /// Takes the core's list, or that it could not be read.
    fn reset(&mut self, read: Result<ListRead, CoreError>, cx: &mut Context<Self>) {
        let before = self.order();
        match read {
            Ok((jobs, settings, conditions)) => {
                self.conditions = conditions;
                self.list.reset(jobs);
                self.list.set_settings(&settings);
                self.follow_settings(settings, cx);
            }
            // Said in the list's own place, for as long as it is so.
            Err(e) => {
                error!("can't read the download list: {e}");
                self.list.set_unreadable();
            }
        }
        self.selection.follow(&before, &self.order());
        let list = &self.list;
        self.selection.keep(|id| list.position(id).is_some());
        if self.list.need_ffmpeg() > 0 {
            // They failed in another run, and it may have come since.
            self.look_for_ffmpeg(cx);
        }
        self.note_all_stages(cx);
        cx.notify();
    }

    fn apply(&mut self, event: CoreEvent, cx: &mut Context<Self>) {
        // The row says a failure in plain words; the technical text goes
        // to the log. The core's own line there has no name to look for.
        if let Some((name, reason)) = self.list.newly_failed(&event) {
            info!(%name, "couldn't finish: {reason}");
        }
        if let CoreEvent::Settings(settings) = &event {
            self.follow_settings(settings.clone(), cx);
        }
        if let CoreEvent::Conditions(now) = &event {
            self.conditions = now.clone();
            self.renew_space(cx);
            cx.notify();
        }
        let removed = match event {
            CoreEvent::Removed(id) => Some(id),
            _ => None,
        };
        // The one download this is about, if it is about where one is.
        let about = match &event {
            CoreEvent::Added(job) => {
                // What a list becomes was never a link of its own. It bears
                // the time of the list, and there is nothing to ask about it.
                if job.details.playlist.is_none() {
                    self.note_added(job);
                    self.copied
                        .update(cx, |copied, cx| copied.added(&job.url, cx));
                }
                Some(job.id)
            }
            CoreEvent::Changed(job) => Some(job.id),
            CoreEvent::Removed(id) => Some(*id),
            _ => None,
        };
        // Only these can put a row on the screen, or take one off it.
        let before = matches!(
            event,
            CoreEvent::Added(_) | CoreEvent::Changed(_) | CoreEvent::Removed(_)
        )
        .then(|| self.order());
        let done = self.list.newly_done(&event);
        let news = News::of(&event);
        let failed = match &event {
            CoreEvent::Changed(job) if self.list.newly_failed(&event).is_some() => Some(job.id),
            _ => None,
        };
        if self.list.apply(event) {
            cx.notify();
        }
        if let Some(news) = news {
            cx.emit(news);
        }
        if let Some(id) = failed {
            self.note_failure(id, cx);
            cx.emit(News::Failed(id));
        }
        if let Some(before) = before {
            let after = self.order();
            self.selection.follow(&before, &after);
            // At the end of a long list the rows above the gap close it, and
            // keep their place in the order.
            let all_move = after.len() < before.len() && self.is_scrolled_past(after.len());
            let before = if all_move { &[][..] } else { &before };
            self.list.note_moved(before, &after, Instant::now());
        }
        if let Some(id) = removed {
            self.selection.forget(id);
            self.logins.seen.forget(id);
        }
        if let Some(id) = done {
            self.end_completion_later(id, cx);
        }
        if let Some(id) = about {
            self.note_stage(id, cx);
            self.renew_picture(id, cx);
        }
    }

    /// What the window itself has of the settings. The list has its own.
    fn follow_settings(&mut self, now: Arc<Settings>, cx: &mut Context<Self>) {
        let before = std::mem::replace(&mut self.settings, now);
        if before.default_quality != self.settings.default_quality {
            // They offer what the default was then.
            self.choosing.forget_found();
        }
        self.copied
            .update(cx, |copied, cx| copied.follow(&self.settings, cx));
        let folder = self.downloads.folder(&self.settings);
        let is_new = self.folder != folder;
        if is_new {
            self.folder = folder.to_owned();
            self.folder_name = paths::shown(&self.folder);
        }
        self.follow_categories(cx);
        if is_new || before.categories != self.settings.categories {
            self.follow_folders(cx);
        }
        self.ask_where_it_goes(true, cx);
    }

    /// A download that has just completed shows it on its bar for the hold
    /// and the fade of the completion step. After them the row is a record.
    fn end_completion_later(&mut self, id: JobId, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(MS_DONE_HOLD + MS_DONE_FADE))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.list.end_completion(id) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn sample_speed(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        self.list.second(now, history::now());
        self.refresh_details(cx);
        self.ask_for_pieces(cx);
        let now = Sample {
            down: self.list.total_speed(),
            up: self.list.total_up_speed(),
        };
        // Skip redraws while everything is idle and the graph is flat.
        let idle = Sample::default();
        if now == idle && self.speeds.iter().all(|&sample| sample == idle) {
            return;
        }
        if self.speeds.len() == SPEED_SAMPLES_METER {
            self.speeds.pop_front();
        }
        self.speeds.push_back(now);
        cx.notify();
    }

    /// After midnight the times of today are those of yesterday, also in a
    /// window where nothing else changes.
    fn turn_page(&mut self, cx: &mut Context<Self>) {
        let today = Day::today();
        if self.today != today {
            self.today = today;
            cx.notify();
        }
    }

    // ---- user actions -------------------------------------------------------

    /// Adds what is in the link field: one link or several.
    fn add(&mut self, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).text().to_owned();
        self.add_links(&typed, true, cx);
    }

    /// Adds the links on the clipboard. The field and what is being typed in
    /// it stay as they are.
    pub(crate) fn add_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        let copied = copied.unwrap_or_default();
        // Whether a single word is a link is for the core to say.
        if model::looks_like_link(&copied) || copied.split_whitespace().count() == 1 {
            self.add_links(&copied, false, cx);
        } else {
            self.complain(words::NO_COPIED_LINK, cx);
        }
    }

    /// Puts a link that was opened outside of the app into the link field, for
    /// the user to look at and to add. There is room for one, and what is in
    /// the field already stays.
    pub(crate) fn offer_links(
        &mut self,
        links: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.user_has_more(cx);
        let is_free = self.input.read(cx).text().trim().is_empty();
        if let Some(first) = links.first().filter(|_| is_free) {
            let first = first.clone();
            self.input.update(cx, |input, cx| input.reset(first, cx));
        }
        if !self.has_panel(cx) {
            self.focus_link(window, cx);
        }
        // One that is opened twice is there already.
        let there = self.input.read(cx).text().trim();
        if links.iter().any(|link| link != there) {
            self.warn(words::FIELD_IN_USE, cx);
        }
        cx.notify();
    }

    /// Adds what the banner offers, as a link from outside.
    fn add_copied(&mut self, cx: &mut Context<Self>) {
        if let Some(links) = self.copied.update(cx, Watcher::take) {
            self.add_links(&links, false, cx);
        }
    }

    /// Adds the links in `text`, which is that of the link field if it was
    /// `typed`.
    fn add_links(&mut self, text: &str, typed: bool, cx: &mut Context<Self>) {
        let links: Vec<_> = model::links_in(text).into_iter().map(Link::new).collect();
        if links.is_empty() {
            return;
        }
        self.user_has_more(cx);
        let typed = typed.then(|| text.to_owned());
        if typed.is_some() {
            if self.adding == typed {
                // Return, twice in a row.
                return;
            }
            self.adding.clone_from(&typed);
        }
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let refused = add_each(&core, links).await;
            let _ = this.update(cx, |this, cx| {
                if this.adding == typed {
                    this.adding = None;
                }
                this.show_added(refused.as_ref(), cx);
                // What was typed since then is the next link.
                let is_there = typed.is_some_and(|typed| this.input.read(cx).text() == typed);
                match refused {
                    None if is_there => this.input.update(cx, |input, cx| input.reset("", cx)),
                    None => {}
                    Some(refused) if is_there => this.keep_refused(&refused, cx),
                    Some(refused) => this.tell_of_refused(&refused, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shows the new downloads even if the filter hides them. `refused` are
    /// those that were not added.
    fn show_added(&mut self, refused: Option<&Refused>, cx: &mut Context<Self>) {
        let is_hidden = !matches!(self.filter, NavItem::Filter(Filter::All | Filter::Active));
        if is_hidden && !refused.is_some_and(Refused::is_all) {
            self.set_filter(Filter::All, cx);
        }
    }

    /// Leaves in the link field what was not added of its links, and says why.
    fn keep_refused(&mut self, refused: &Refused, cx: &mut Context<Self>) {
        if !refused.same_torrents().is_empty() {
            // Nothing is left to do about any of them.
            self.input.update(cx, |input, cx| input.reset("", cx));
            self.tell_of_refused(refused, cx);
            return;
        }
        let left = refused.texts();
        let typed = self.input.read(cx).text();
        if !typed.split_whitespace().eq(left.iter().copied()) {
            let left = left.join(" ");
            self.input.update(cx, |input, cx| input.reset(left, cx));
        }
        match refused.in_field() {
            Some(why) => {
                let text = self.input.read(cx).text().to_owned();
                let why = why.into();
                self.not_a_link = Some(NotALink { text, why });
            }
            // Nothing is wrong with what was typed.
            None => self.complain(refused.toast(), cx),
        }
    }

    fn toggle(&mut self, id: JobId, cx: &mut Context<Self>) {
        match self.list.toggle(&[id]) {
            Some(Toggle::Pause(ids)) => self.pause_each(ids, cx),
            Some(Toggle::Resume(ids)) => self.resume_each(ids, cx),
            None => {}
        }
    }

    fn pause_each(&mut self, ids: Vec<JobId>, cx: &mut Context<Self>) {
        self.run(cx, async move |core| {
            each(ids, "paused", async |id| core.pause(id).await).await
        });
    }

    fn resume_each(&mut self, mut ids: Vec<JobId>, cx: &mut Context<Self>) {
        if !ids.is_empty() {
            self.user_has_more(cx);
        }
        // The core knows nothing of a failure that is only this window's.
        ids.retain(|&id| match self.list.let_wait_again(id) {
            Some(job) => {
                self.apply(CoreEvent::Changed(job), cx);
                false
            }
            None => true,
        });
        if ids.is_empty() {
            return;
        }
        // One whose folder can't be written to goes to where files like it are
        // saved by now, or it would fail as before.
        let stuck: HashMap<JobId, Stuck> = ids
            .iter()
            .filter_map(|id| Some((*id, self.stuck(*id)?)))
            .collect();
        let (core, background) = (self.core.clone(), cx.background_executor().clone());
        cx.spawn(async move |this, cx| {
            let staying = Cell::new(0);
            let resume = async |id| {
                if let Some(stuck) = stuck.get(&id).cloned() {
                    let can = background.spawn(async move { can_write(&stuck.own) });
                    match (can.await, stuck.is_kept) {
                        (true, _) => {}
                        (false, false) => core.set_folder(id, stuck.wanted).await?,
                        // It is tried where it is, and its row says how it went.
                        (false, true) => staying.update(|count| count + 1),
                    }
                }
                core.resume(id).await
            };
            let resumed = each(ids, "resumed", resume).await;
            let _ = this.update(cx, |this, cx| {
                if let count @ 1.. = staying.get() {
                    this.complain(words::stay_in_folder(count), cx);
                }
                if let Err(e) = resumed {
                    this.show_error(&e, cx);
                }
            });
        })
        .detach();
    }

    /// What there is to know before this download is tried again, if it could
    /// not write to its folder and files like it are saved in another one now.
    fn stuck(&self, id: JobId) -> Option<Stuck> {
        let details = &self.list.get(id)?.job.details;
        if !failures::is_about_folder(details.failure, &details.facts) {
            return None;
        }
        let mut categories = self.settings.categories.iter();
        let category = categories.find(|one| Some(&one.name) == details.category.as_ref());
        let wanted = match category {
            Some(category) => self.folder_of_category(category),
            None => self.folder.clone(),
        };
        let own = details.folder.clone().filter(|own| *own != wanted)?;
        Some(Stuck {
            own,
            wanted,
            is_kept: details.keeps_folder,
        })
    }

    /// Pauses all while anything can be paused, else resumes all.
    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        if self.list.any_can_pause() {
            self.pause_all(cx);
        } else if self.list.any_can_resume() {
            self.resume_all(cx);
        }
    }

    /// Opens a finished file with the app the system has for it.
    fn open(&mut self, id: JobId, cx: &mut Context<Self>) {
        if let Some(file) = self.file_of(id, cx) {
            cx.open_with_system(&file);
        }
    }

    fn reveal(&mut self, id: JobId, cx: &mut Context<Self>) {
        if let Some(row) = self.list.get(id)
            && let Some(file) = row.job.dest.clone()
        {
            self.show_in_folder(&file, cx);
        }
    }

    /// Shows a file in the system's file manager.
    fn show_in_folder(&mut self, file: &Path, cx: &mut Context<Self>) {
        if self.is_there(file, cx) {
            cx.reveal_path(file);
        }
    }

    /// Where a download's file is. The user may have moved it since; then
    /// the system would do nothing, so the window says so.
    pub(crate) fn file_of(&mut self, id: JobId, cx: &mut Context<Self>) -> Option<PathBuf> {
        let file = self.list.get(id)?.job.dest.clone()?;
        self.is_there(&file, cx).then_some(file)
    }

    fn is_there(&mut self, file: &Path, cx: &mut Context<Self>) -> bool {
        let is_there = file.exists();
        if !is_there {
            self.complain("The file isn’t in its folder any more.", cx);
        }
        is_there
    }

    fn copy(&mut self, text: String, said: &'static str, cx: &mut Context<Self>) {
        if !text.is_empty() {
            self.copied
                .update(cx, |copied, cx| copied.copied_here(&text, cx));
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.say(said, cx);
        }
    }

    /// Runs a core call in the background; shows its error, if any.
    fn run(
        &mut self,
        cx: &mut Context<Self>,
        f: impl AsyncFnOnce(CoreHandle) -> Result<(), CoreError> + 'static,
    ) {
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            if let Err(e) = f(core).await {
                let _ = this.update(cx, |this, cx| this.show_error(&e, cx));
            }
        })
        .detach();
    }

    // ---- selection ----------------------------------------------------------

    /// The rows on screen under the chosen item, from the top.
    fn order(&self) -> Vec<JobId> {
        self.list.order(self.filter)
    }

    /// The selected rows an action takes: those the filter shows.
    fn selected(&self) -> Vec<JobId> {
        self.selection.shown(&self.order())
    }

    /// Sets the menu bar when something in it has changed.
    fn update_menus(&mut self, window: &Window, cx: &mut Context<Self>) {
        let offers = self.offers();
        let labels = menus::Labels {
            toggle: offers.toggle,
            choose_files: offers.choose_files,
            resumes_all: !offers.can_pause_all && offers.can_resume_all,
            in_list: self.list_focus.is_focused(window),
            has_details: self.pane.is_open(),
        };
        if self.menus != Some(labels) {
            self.menus = Some(labels);
            menus::set(labels, cx);
        }
    }

    /// Shows what another item of the sidebar holds, and the item itself.
    fn set_filter(&mut self, item: impl Into<NavItem>, cx: &mut Context<Self>) {
        self.choose(item.into(), cx);
        self.reveal_nav_item(cx);
    }

    /// The keyboard goes to the item too, for the next time it comes to the
    /// sidebar.
    fn choose(&mut self, item: NavItem, cx: &mut Context<Self>) {
        self.filter = item;
        self.nav_at = item;
        self.scroll_to(0, gpui::ScrollStrategy::Top, cx);
        cx.notify();
    }
}

impl MainView {
    /// The regions of the window, without what floats over them.
    fn render_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let t = Theme::of(cx);
        self.visible = self.list.visible(self.filter);
        self.more_places.borrow_mut().clear();
        let main_column = f32::from(window.viewport_size().width) - SIDEBAR_W;
        self.columns = Columns::for_width(main_column);
        let main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_toolbar(window, cx))
            .children(self.render_banner(window, cx))
            .child(self.render_list_header(&t))
            .child(self.render_list(window, cx))
            .children(self.render_details_room(cx))
            .child(self.render_status_bar(&t));
        div()
            .size_full()
            .flex()
            // A press beside every control leaves the focus where it is.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .child(self.render_sidebar(window, cx))
            .child(main)
    }
}

impl Render for MainView {
    /// While something moves, this runs on every frame, so it is kept short:
    /// the regions come from the frame before unless they have changed.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        self.update_menus(window, cx);
        let root = self
            .window_actions(div(), cx)
            .key_context(keys::WINDOW)
            .on_mouse_move(cx.listener(|this, moved: &MouseMoveEvent, _, _| {
                this.presses.pointer_at(moved.position);
            }));
        let content = AnyView::from(self.content.clone());
        keyboard_root(root, &self.root_focus)
            .relative()
            .size_full()
            .font_family(self.font.clone())
            .features(theme::features_ui())
            .bg(t.bg_sheet)
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .child(content.cached(StyleRefinement::default().size_full()))
            .child(self.motion.clone())
            .children(self.render_details(window, cx))
            .children(self.render_link_message(&t, cx))
            .children(self.render_row_menu())
            .children(self.asking.as_ref().map(|asking| asking.dialog.clone()))
            .children(self.choosing.sheet())
            .children(self.choosing.torrent_sheet())
            .children(self.logins.importer.read(cx).dialog())
            .children(self.link_dialog())
            .children(self.limit_dialog())
            .children(self.crashed.as_ref().map(|crashed| crashed.dialog.clone()))
            .children(notices::dialog(cx))
            // Over the scrims of these. A menu is over them wherever it is.
            .child(self.toasts.clone())
    }
}

/// The regions of the window as a view of their own. gpui keeps what a view
/// has drawn until the view itself changes, so what moves over the regions
/// does not draw them again.
struct Content {
    main: WeakEntity<MainView>,
    _changes: Subscription,
    /// How often it was drawn.
    #[cfg(test)]
    drawn: usize,
}

impl Content {
    fn new(main: &Entity<MainView>, cx: &mut Context<Self>) -> Self {
        Self {
            main: main.downgrade(),
            _changes: cx.observe(main, |_, _, cx| cx.notify()),
            #[cfg(test)]
            drawn: 0,
        }
    }
}

impl Render for Content {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.drawn += 1;
        }
        // The window holds the main view for as long as it draws this one.
        self.main
            .update(cx, |main, cx| main.render_content(window, cx))
            .unwrap_or_else(|_| div())
    }
}

/// Runs one call for each download, all of them even if one fails. `done` is
/// what they are after it, for the error of several: how many are not.
async fn each(
    ids: Vec<JobId>,
    done: &'static str,
    call: impl AsyncFn(JobId) -> Result<(), CoreError>,
) -> Result<(), CoreError> {
    let (of, mut refused, mut last) = (ids.len(), 0, None);
    for id in ids {
        if let Err(e) = call(id).await {
            warn!("a download was not {done}: {e}");
            refused += 1;
            last = Some(e);
        }
    }
    match last {
        None => Ok(()),
        Some(e) if of == 1 => Err(e),
        Some(_) => Err(CoreError::SomeRefused {
            action: done,
            refused,
            of,
        }),
    }
}

/// How long the window may wait for the list before its first frame.
const FIRST_LIST_WAIT: Duration = Duration::from_millis(100);

/// What the window starts from: every download, and the settings it shows.
type ListRead = (Vec<JobView>, Arc<Settings>, Arc<Conditions>);

async fn read_list(core: CoreHandle) -> Result<ListRead, CoreError> {
    Ok((
        core.list().await?,
        core.settings().await?,
        core.conditions().await?,
    ))
}

/// Feeds core events into the view until the view or the core goes away, or
/// the list can't be read: events are changes to it and mean nothing alone.
async fn pump_events(
    core: CoreHandle,
    mut events: Receiver<CoreEvent>,
    mut is_read: bool,
    this: WeakEntity<MainView>,
    cx: &mut AsyncApp,
) {
    loop {
        if !is_read {
            let read = read_list(core.clone()).await;
            let readable = read.is_ok();
            let told = this.update(cx, |v, cx| v.reset(read, cx));
            if told.is_err() || !readable {
                return;
            }
        }
        let event = events.recv().await;
        // Too far behind to catch up: start over from the list.
        is_read = !matches!(event, Err(RecvError::Lagged(_)));
        match event {
            Ok(event) => {
                if this.update(cx, |v, cx| v.apply(event, cx)).is_err() {
                    return;
                }
            }
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return,
        }
    }
}
