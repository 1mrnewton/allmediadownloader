//! The main window: a sidebar with filters and a live speed graph, a link
//! field, and the download list.

use std::{collections::VecDeque, time::Duration};

use allmedia_core::{AddRequest, CoreEvent, CoreHandle, JobId, JobView};
use gpui::{
    AnyElement, AsyncApp, Context, Entity, FocusHandle, Focusable, SharedString, Subscription,
    Task, UniformListScrollHandle, WeakEntity, Window, div, prelude::*, px, uniform_list,
};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    input::{Submit, TextInput},
    theme::{self, FeaturesExt},
};

mod empty;
mod model;
mod row;
mod sidebar;
mod toolbar;

use model::{Downloads, Filter};

/// Height of one list item, including the gap below it.
const ROW_HEIGHT: f32 = 72.;
const SIDEBAR_WIDTH: f32 = 236.;
/// Seconds of history in the sidebar's speed graph.
const SPEED_SAMPLES: usize = 40;
/// How long an error message stays up.
const TOAST_SECS: u64 = 6;

/// An error from the last action, shown in the corner for a few seconds.
struct Toast {
    text: SharedString,
    id: u64,
}

pub(crate) struct MainView {
    core: CoreHandle,
    /// The interface font's family: the bundled one, or the system's if it
    /// could not be registered.
    font: SharedString,
    input: Entity<TextInput>,
    list: Downloads,
    filter: Filter,
    /// Indices into `rows` that pass `filter`; rebuilt every render.
    visible: Vec<usize>,
    /// Total speed, one sample per second, newest last.
    speeds: VecDeque<u64>,
    toast: Option<Toast>,
    next_toast: u64,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _events: Task<()>,
    _sampler: Task<()>,
    _submit: Subscription,
}

impl MainView {
    pub(crate) fn new(
        core: CoreHandle,
        font: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new("Paste a link to a video, song or file", cx));
        let submit = cx.subscribe(&input, |this, _, _: &Submit, cx| this.add(cx));
        window.focus(&input.focus_handle(cx));

        let events = cx.spawn({
            let core = core.clone();
            async move |this, cx| pump_events(core, this, cx).await
        });
        let sampler = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |v, cx| v.sample_speed(cx)).is_err() {
                    return;
                }
            }
        });

        Self {
            core,
            font: font.into(),
            input,
            list: Downloads::default(),
            filter: Filter::All,
            visible: Vec::new(),
            speeds: VecDeque::from(vec![0; SPEED_SAMPLES]),
            toast: None,
            next_toast: 0,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _events: events,
            _sampler: sampler,
            _submit: submit,
        }
    }

    // ---- core events --------------------------------------------------------

    fn reset(&mut self, jobs: Vec<JobView>, cx: &mut Context<Self>) {
        self.list.reset(jobs);
        cx.notify();
    }

    fn apply(&mut self, event: CoreEvent, cx: &mut Context<Self>) {
        if self.list.apply(event) {
            cx.notify();
        }
    }

    fn sample_speed(&mut self, cx: &mut Context<Self>) {
        let speed = self.list.total_speed();
        // Skip redraws while everything is idle and the graph is flat.
        if speed == 0 && self.speeds.iter().all(|&s| s == 0) {
            return;
        }
        if self.speeds.len() == SPEED_SAMPLES {
            self.speeds.pop_front();
        }
        self.speeds.push_back(speed);
        cx.notify();
    }

    // ---- user actions -------------------------------------------------------

    fn add(&mut self, cx: &mut Context<Self>) {
        let url = self.input.read(cx).text().trim().to_owned();
        if url.is_empty() {
            return;
        }
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let result = core.add(AddRequest::new(url)).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(_) => {
                    this.input.update(cx, |input, cx| input.clear(cx));
                    this.toast = None;
                    // Show the new download even if a filter hides it.
                    if this.filter != Filter::All && this.filter != Filter::Active {
                        this.filter = Filter::All;
                    }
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
        f: impl AsyncFnOnce(CoreHandle) -> Result<(), allmedia_core::CoreError> + 'static,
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
                .timer(Duration::from_secs(TOAST_SECS))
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

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.visible.is_empty() {
            return self.render_empty().into_any_element();
        }
        uniform_list(
            "downloads",
            self.visible.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                range
                    .filter_map(|ix| this.visible.get(ix).copied())
                    .map(|row| this.render_row(row, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.scroll.clone())
        .flex_1()
        .px_6()
        .pb_4()
        .into_any_element()
    }

    fn render_toast(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let toast = self.toast.as_ref()?;
        Some(
            div()
                .absolute()
                .bottom_6()
                .right_6()
                .max_w(px(440.))
                .flex()
                .items_center()
                .gap_3()
                .pl_4()
                .pr_2()
                .py_2()
                .rounded_xl()
                .bg(theme::surface_hover())
                .border_1()
                .border_color(theme::border_strong())
                .shadow_lg()
                .child(theme::icon("failed", 16., theme::danger()))
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .text_color(theme::text())
                        .child(toast.text.clone()),
                )
                .child(
                    theme::icon_button("dismiss", "close", theme::text_tertiary()).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.toast = None;
                            cx.notify();
                        }),
                    ),
                ),
        )
    }
}

impl Focusable for MainView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.visible = self.list.visible(self.filter);

        let main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::bg())
            .border_l_1()
            .border_color(theme::border())
            .child(self.render_header(cx))
            .child(self.render_add_bar(window, cx))
            .child(self.render_list(cx));

        div()
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .font_family(self.font.clone())
            .features(theme::features_ui())
            .when(!cfg!(target_os = "macos"), |d| d.bg(theme::sidebar()))
            .text_color(theme::text())
            .text_sm()
            .child(self.render_sidebar(cx))
            .child(main)
            .children(self.render_toast(cx))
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
