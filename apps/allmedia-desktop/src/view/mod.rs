//! The main window: a sidebar with filters and a live speed graph, a link
//! field, and the download list.

use std::{collections::VecDeque, time::Duration};

use allmedia_core::{AddRequest, CoreError, CoreEvent, CoreHandle, JobId, JobView};
use gpui::{
    AsyncApp, Context, Entity, FocusHandle, Focusable, SharedString, Subscription, Task,
    UniformListScrollHandle, WeakEntity, Window, div, prelude::*,
};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    input::{Submit, TextInput},
    theme::{
        self, FeaturesExt, MS_DONE_FADE, MS_DONE_HOLD, MS_SPEED_SAMPLE, MS_TOAST, SIDEBAR_W,
        SPEED_SAMPLES_METER, TEXT_MD, TextExt, Theme,
    },
};

mod empty;
mod header;
mod list;
mod meter;
mod model;
mod row;
mod sidebar;
mod status;
mod toast;
mod toolbar;

use model::{Columns, Downloads, Filter};
use toast::Toast;

pub(crate) struct MainView {
    core: CoreHandle,
    /// The interface font's family: the bundled one, or the system's if it
    /// could not be registered.
    font: SharedString,
    /// Where files are saved, as it is shown.
    folder: String,
    input: Entity<TextInput>,
    /// The text the core refused as a link. The field is marked for as long
    /// as it still holds exactly this.
    not_a_link: Option<String>,
    list: Downloads,
    filter: Filter,
    /// Indices into `rows` that pass `filter`; rebuilt every render.
    visible: Vec<usize>,
    /// The columns the window has room for; set every render.
    columns: Columns,
    /// Total speed, one sample per second, newest last.
    speeds: VecDeque<u64>,
    toast: Option<Toast>,
    next_toast: u64,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _events: Task<()>,
    _sampler: Task<()>,
    /// Enter in the link field, the field's edits, and the window coming to
    /// the front or leaving it.
    _subscriptions: [Subscription; 3],
}

impl MainView {
    pub(crate) fn new(
        core: CoreHandle,
        font: &'static str,
        folder: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new("Paste a link", cx));
        let subscriptions = [
            cx.subscribe(&input, |this, _, _: &Submit, cx| this.add(cx)),
            // The Download button follows whether the field holds anything,
            // and a refused link is forgiven as soon as the text changes.
            cx.observe(&input, |this, input, cx| {
                let text = input.read(cx).text();
                if this.not_a_link.as_deref().is_some_and(|was| was != text) {
                    this.not_a_link = None;
                }
                cx.notify();
            }),
            // The selection marker is neutral while another window is in front.
            cx.observe_window_activation(window, |_, _, cx| cx.notify()),
        ];
        window.focus(&input.focus_handle(cx));

        let events = cx.spawn({
            let core = core.clone();
            async move |this, cx| pump_events(core, this, cx).await
        });
        let sampler = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(MS_SPEED_SAMPLE))
                    .await;
                if this.update(cx, |v, cx| v.sample_speed(cx)).is_err() {
                    return;
                }
            }
        });

        Self {
            core,
            font: font.into(),
            folder,
            input,
            not_a_link: None,
            list: Downloads::default(),
            filter: Filter::All,
            visible: Vec::new(),
            columns: Columns::default(),
            speeds: VecDeque::from(vec![0; SPEED_SAMPLES_METER]),
            toast: None,
            next_toast: 0,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _events: events,
            _sampler: sampler,
            _subscriptions: subscriptions,
        }
    }

    // ---- core events --------------------------------------------------------

    fn reset(&mut self, jobs: Vec<JobView>, cx: &mut Context<Self>) {
        self.list.reset(jobs);
        cx.notify();
    }

    fn apply(&mut self, event: CoreEvent, cx: &mut Context<Self>) {
        // The row says a failure in plain words; the technical text goes
        // to the log.
        if let Some((name, reason)) = self.list.newly_failed(&event) {
            eprintln!("{name}: failed: {reason}");
        }
        let done = self.list.newly_done(&event);
        if self.list.apply(event) {
            cx.notify();
        }
        if let Some(id) = done {
            self.end_completion_later(id, cx);
        }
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
        let speed = self.list.total_speed();
        // Skip redraws while everything is idle and the graph is flat.
        if speed == 0 && self.speeds.iter().all(|&s| s == 0) {
            return;
        }
        if self.speeds.len() == SPEED_SAMPLES_METER {
            self.speeds.pop_front();
        }
        self.speeds.push_back(speed);
        cx.notify();
    }

    // ---- user actions -------------------------------------------------------

    fn add(&mut self, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).text().to_owned();
        let url = typed.trim().to_owned();
        if url.is_empty() {
            return;
        }
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let result = core.add(AddRequest::new(url)).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(_) => {
                    this.input.update(cx, |input, cx| input.clear(cx));
                    this.not_a_link = None;
                    this.toast = None;
                    // Show the new download even if a filter hides it.
                    if this.filter != Filter::All && this.filter != Filter::Active {
                        this.filter = Filter::All;
                    }
                    cx.notify();
                }
                // What was typed is wrong: the field says so, under itself,
                // in its own words. The core's text goes to the log.
                Err(CoreError::InvalidUrl(detail)) => {
                    eprintln!("not a link: {typed:?}: {detail}");
                    this.not_a_link = Some(typed);
                    this.toast = None;
                    cx.notify();
                }
                Err(e) => this.show_error(e.to_string(), cx),
            });
        })
        .detach();
    }

    fn toggle(&mut self, id: JobId, cx: &mut Context<Self>) {
        let Some(i) = self.list.position(id) else {
            return;
        };
        let state = self.list.rows()[i].job.state.clone();
        self.run(cx, async move |core| {
            if state.can_pause() {
                core.pause(id).await
            } else {
                core.resume(id).await
            }
        });
    }

    fn remove(&mut self, id: JobId, cx: &mut Context<Self>) {
        self.run(cx, async move |core| core.remove(id, false).await);
    }

    fn reveal(&mut self, id: JobId, cx: &mut Context<Self>) {
        let Some(i) = self.list.position(id) else {
            return;
        };
        if let Some(dest) = &self.list.rows()[i].job.dest {
            cx.reveal_path(dest);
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
                let _ = this.update(cx, |this, cx| this.show_error(e.to_string(), cx));
            }
        })
        .detach();
    }

    fn show_error(&mut self, text: String, cx: &mut Context<Self>) {
        let id = self.next_toast;
        self.next_toast += 1;
        self.toast = Some(Toast {
            text: text.into(),
            id,
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(MS_TOAST))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.toast.as_ref().is_some_and(|t| t.id == id) {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    }
}

impl Focusable for MainView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        self.visible = self.list.visible(self.filter);
        let main_column = f32::from(window.viewport_size().width) - SIDEBAR_W;
        self.columns = Columns::for_width(main_column);

        let main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_toolbar(window, cx))
            .child(self.render_list_header(&t))
            .child(self.render_list(window, cx))
            .child(self.render_status_bar(&t));

        div()
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .font_family(self.font.clone())
            .features(theme::features_ui())
            .bg(t.bg_sheet)
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .child(self.render_sidebar(window, cx))
            .child(main)
            .children(self.render_link_message(&t, cx))
            .children(self.render_toast(&t, cx))
    }
}

/// Feeds core events into the view until the view or the core goes away.
async fn pump_events(core: CoreHandle, this: WeakEntity<MainView>, cx: &mut AsyncApp) {
    // Subscribe first, then list: an event racing the list is applied twice,
    // which is harmless, instead of being lost.
    let mut events = core.subscribe();
    let Ok(jobs) = core.list().await else {
        return;
    };
    if this.update(cx, |v, cx| v.reset(jobs, cx)).is_err() {
        return;
    }
    // Later changes arrive as events.
    if let Ok(settings) = core.settings().await {
        let _ = this.update(cx, |v, cx| {
            if v.list.set_settings(settings) {
                cx.notify();
            }
        });
    }
    loop {
        let alive = match events.recv().await {
            Ok(event) => this.update(cx, |v, cx| v.apply(event, cx)).is_ok(),
            Err(RecvError::Lagged(_)) => match core.list().await {
                Ok(jobs) => this.update(cx, |v, cx| v.reset(jobs, cx)).is_ok(),
                Err(_) => false,
            },
            Err(RecvError::Closed) => false,
        };
        if !alive {
            return;
        }
    }
}
