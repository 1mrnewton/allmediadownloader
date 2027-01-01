//! The details pane in the window (§5.11): when it is open, what it is given,
//! and what becomes of what the user does in it.
//!
//! The pane is a view beside the regions of the window and not inside them.
//! They leave it its room, and it is drawn over that. So a second more in its
//! graph does not have the list drawn again, and a list that goes on does not
//! have the pane drawn again as long as it is about another download.

use std::time::{Duration, Instant};

use allmedia_core::JobId;
use gpui::{
    AnyView, Context, Div, Entity, FocusHandle, ScrollStrategy, StyleRefinement, Subscription,
    Window, div, prelude::*, px, size,
};

use super::{
    MainView,
    commands::Command,
    keys::{self, LeaveDetails, TabPlace, TabPlaceExt},
    lists::Lists,
    model::{Row, State},
    needs::Surroundings,
    row::bar_range,
};
use crate::{
    details::{Details, DetailsEvent, DetailsPane, DiskRange, Download, Several, State as Shown},
    format,
    theme::{SIDEBAR_W, STATUS_BAR_H},
};

/// Of a running download the core says how far it is several times a second.
/// This soon after it did, a second more in the graph waits for the next time
/// and has the pane not drawn once more.
const SOON: Duration = Duration::from_millis(500);

pub(super) struct Pane {
    /// It keeps its tab and its height by itself, also while it is closed.
    pub(super) view: Entity<DetailsPane>,
    is_open: bool,
    /// When it was last given something else to show.
    given: Option<Instant>,
    /// What a torrent has to show there.
    pub(super) lists: Lists,
    /// The height that the regions have left it.
    pub(super) left: f32,
    /// Around all of its controls.
    pub(super) focus: FocusHandle,
    /// While its edge is dragged the list has what it leaves.
    _changed: Subscription,
    /// What it asks of the window it is in.
    _heard: Subscription,
}

impl Pane {
    pub(super) fn new(window: &mut Window, cx: &mut Context<MainView>) -> Self {
        let view = cx.new(|cx| DetailsPane::new(window, cx));
        let changed = cx.observe(&view, |this, view, cx| {
            if this.pane.is_open && this.pane.left != view.read(cx).height() {
                this.content.update(cx, |_, cx| cx.notify());
            }
        });
        Self {
            _heard: Self::hear(&view, window, cx),
            view,
            is_open: false,
            given: None,
            lists: Lists::default(),
            left: 0.,
            focus: cx.focus_handle(),
            _changed: changed,
        }
    }

    fn hear(
        view: &Entity<DetailsPane>,
        window: &mut Window,
        cx: &mut Context<MainView>,
    ) -> Subscription {
        cx.subscribe_in(view, window, |this, _, event, window, cx| {
            this.hear_details(*event, window, cx);
        })
    }

    /// It is in this window from now on.
    pub(super) fn enter(&mut self, window: &mut Window, cx: &mut Context<MainView>) {
        self._heard = Self::hear(&self.view, window, cx);
        self.view.update(cx, |view, cx| view.enter(window, cx));
    }

    pub(super) fn is_open(&self) -> bool {
        self.is_open
    }
}

impl MainView {
    pub(super) fn toggle_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.is_open {
            self.close_details(window, cx);
        } else {
            self.open_details(cx);
        }
    }

    pub(super) fn open_details(&mut self, cx: &mut Context<Self>) {
        if self.pane.is_open {
            return;
        }
        self.pane.is_open = true;
        self.refresh_details(cx);
        // The list has less room now. What the pane is about stays in sight.
        if let [id] = self.selected()[..]
            && let Some(at) = self.order().iter().position(|&other| other == id)
        {
            self.scroll_to(at, ScrollStrategy::Bottom, cx);
        }
        cx.notify();
    }

    fn close_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.focus.contains_focused(window, cx) {
            // The keyboard goes on from the list, which is there if it has a
            // row.
            if self.order().is_empty() {
                self.focus_link(window, cx);
            } else {
                window.focus(&self.list_focus);
            }
        }
        self.pane.is_open = false;
        // What it showed is old by the time it opens again. A download that
        // is done by then has not just completed.
        let view = &self.pane.view;
        view.update(cx, |pane, cx| pane.set(Details::Nothing, cx));
        self.follow_lists(cx);
        cx.notify();
    }

    /// Gives the pane what there is to say now. It is drawn again only if
    /// that is not what it says already. While it is closed, or there is no
    /// window, this is nothing.
    pub(super) fn refresh_details(&mut self, cx: &mut Context<Self>) {
        if !self.pane.is_open || self.window.is_none() {
            return self.follow_lists(cx);
        }
        let details = self.details();
        let now = cx.background_executor().now();
        let given = self.pane.given;
        let is_soon = given.is_some_and(|given| now.saturating_duration_since(given) < SOON);
        self.pane.view.update(cx, |pane, cx| {
            let shown = pane.shown();
            if *shown != details && !(is_soon && details.is_a_second_after(shown)) {
                pane.set(details, cx);
                self.pane.given = Some(now);
            }
        });
        // By now the pane knows whether the tab is there.
        self.follow_lists(cx);
    }

    /// The room for the pane under the list.
    pub(super) fn render_details_room(&mut self, cx: &Context<Self>) -> Option<Div> {
        self.pane.is_open.then(|| {
            self.pane.left = self.pane.view.read(cx).height();
            div().flex_none().w_full().h(px(self.pane.left))
        })
    }

    /// The pane in that room, with what moves in it.
    pub(super) fn render_details(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        if !self.pane.is_open {
            return None;
        }
        let window_size = window.viewport_size();
        let column = size(
            window_size.width - px(SIDEBAR_W),
            window_size.height - px(STATUS_BAR_H),
        );
        let (height, motion) = self.pane.view.update(cx, |pane, cx| {
            pane.set_room(column, cx);
            (pane.height(), pane.motion())
        });
        let pane = AnyView::from(self.pane.view.clone());
        let place = div()
            .absolute()
            .left(px(SIDEBAR_W))
            .right_0()
            .bottom(px(STATUS_BAR_H))
            .h(px(height))
            .key_context(keys::DETAILS)
            .tab_place(TabPlace::Details)
            .track_focus(&self.pane.focus)
            .on_action(cx.listener(|this, _: &LeaveDetails, window, cx| {
                if this.order().is_empty() {
                    this.focus_link(window, cx);
                } else {
                    this.focus_list(window, cx);
                }
            }))
            .child(
                div()
                    .size_full()
                    // A press beside every control leaves the focus where it
                    // is.
                    .on_any_mouse_down(|_, window, _| window.prevent_default())
                    .child(pane.cached(StyleRefinement::default().size_full())),
            );
        Some(div().absolute().inset_0().child(place).child(motion))
    }

    fn hear_details(&mut self, event: DetailsEvent, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.selected();
        match event {
            DetailsEvent::Close => self.close_details(window, cx),
            DetailsEvent::CopyLink => self.perform(Command::CopyLink, &selected, window, cx),
            DetailsEvent::OpenFolder => self.open_folder(&selected, cx),
            DetailsEvent::CopyLog => self.copy_log(&selected, cx),
            DetailsEvent::TabChanged(_) => self.follow_lists(cx),
            // The pane keeps it.
            DetailsEvent::HeightChanged(_) => {}
            DetailsEvent::TickFile { file, on } => self.tick_file(file, on, cx),
        }
    }

    /// Opens the folder the download is saved to, as the system shows it.
    fn open_folder(&mut self, ids: &[JobId], cx: &mut Context<Self>) {
        let row = ids.first().and_then(|&id| self.list.get(id));
        let Some(folder) = row.and_then(Row::folder) else {
            return;
        };
        if folder.is_dir() {
            cx.open_with_system(folder);
        } else {
            // It is made when the first byte comes.
            self.complain("The folder isn’t there.", cx);
        }
    }

    fn copy_log(&mut self, ids: &[JobId], cx: &mut Context<Self>) {
        let Some(row) = ids.first().and_then(|&id| self.list.get(id)) else {
            return;
        };
        let lines = row
            .history
            .log()
            .map(|line| match line.at.and_then(format::clock) {
                Some(time) => format!("{time} {}", line.text),
                None => line.text.to_string(),
            });
        let log = lines.collect::<Vec<_>>().join("\n");
        self.copy(log, "Log copied.", cx);
    }

    /// Everything there is to say of what is selected.
    fn details(&self) -> Details {
        let rows = self.list.those(&self.selected(), |_| true);
        match rows[..] {
            [] => Details::Nothing,
            [row] => {
                let mut download = download_of(row, &self.surroundings());
                download.speeds.limit = self.list.speed_limit();
                let finds_peers = self.settings.find_peers;
                self.pane.lists.fill(row, finds_peers, &mut download);
                Details::One(Box::new(download))
            }
            _ => Details::Several(several_of(&rows)),
        }
    }
}

/// What the window knows of any download. The core says nothing of the files
/// of a list: each is a download of its own.
fn download_of(row: &Row, around: &Surroundings) -> Download {
    let (job, details) = (&row.job, &row.job.details);
    let failure = row.failure(around);
    let ranges = row.ranges().map(|(ranges, _)| {
        let on_disk = ranges.iter().map(bar_range).map(|range| DiskRange {
            start: range.start,
            end: range.end,
            work: range.work,
            // The core does not say which connection it is, how fast that one
            // is nor how far it is to go.
            until: range.end,
            connection: None,
            speed: 0,
        });
        on_disk.collect()
    });
    Download {
        id: job.id.as_uuid().as_u128(),
        name: row.name().into_owned().into(),
        state: shown(row.state()),
        message: failure.as_ref().map(|said| said.text().into()),
        whole_message: failure.map(|said| said.whole().into()),
        connections: row.connections.into(),
        done: job.downloaded,
        total: job.total,
        host: row.host().map(Into::into),
        folder: row.folder().map(Into::into),
        added: Some(job.created_at),
        average_speed: row.history.average_speed(),
        format: details
            .format
            .as_deref()
            .map(format::chosen_format)
            .map(Into::into),
        time_left: row.eta,
        // What comes after the path may be a key, and not for everybody's
        // eyes. The button beside it copies the whole link.
        link: allmedia_log::bare_link(&job.url).into(),
        ranges: ranges.unwrap_or_default(),
        speeds: row.history.speeds().clone(),
        log: row.history.log().cloned().collect(),
        // What a torrent has besides is asked for: see `lists.rs`.
        ..Download::default()
    }
}

fn shown(state: State) -> Shown {
    match state {
        State::Queued => Shown::Queued,
        State::FindingMedia => Shown::FindingMedia,
        State::GettingDetails => Shown::GettingDetails,
        State::ChooseQuality | State::ChooseFiles => Shown::Choosing,
        State::Checking => Shown::Checking,
        State::Seeding => Shown::Seeding,
        State::Downloading => Shown::Downloading,
        State::Paused => Shown::Paused,
        State::Finishing => Shown::Finishing,
        State::Done => Shown::Done,
        State::Failed => Shown::Failed,
        State::Scheduled => Shown::Scheduled,
        State::NeedsFfmpeg => Shown::NeedsFfmpeg,
        State::NoNetwork => Shown::NoNetwork,
        State::DiskFull => Shown::DiskFull,
    }
}

fn several_of(rows: &[&Row]) -> Several {
    let running = |row: &&&Row| row.state() == State::Downloading;
    let live = |row: &&Row| matches!(row.state(), State::Downloading | State::Finishing);
    // One that is done is as large as what is on disk.
    let size = |row: &&Row| {
        let known = row.job.total;
        known.or_else(|| row.is_done().then_some(row.job.downloaded))
    };
    // They run side by side, so the last one ends them all. While one of them
    // has no end in sight, neither do all of them.
    let left: Option<Vec<u64>> = rows
        .iter()
        .filter(|row| !row.is_done())
        .map(|row| row.eta)
        .collect();
    Several {
        count: rows.len(),
        live: rows.iter().any(live),
        connections: rows.iter().map(|row| usize::from(row.connections)).sum(),
        done: rows.iter().map(|row| row.job.downloaded).sum(),
        total: rows.iter().map(size).sum(),
        speed: rows.iter().filter(running).map(|row| row.speed).sum(),
        time_left: left.and_then(|left| left.into_iter().max()),
    }
}
