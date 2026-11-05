//! The main window: add bar, live download list, status line.

use allmedia_core::{AddRequest, CoreEvent, CoreHandle, JobId, JobProgress, JobState, JobView};
use gpui::{
    AsyncApp, Context, Entity, FocusHandle, Focusable, FontWeight, Rgba, SharedString,
    Subscription, Task, UniformListScrollHandle, WeakEntity, Window, div, prelude::*, px,
    uniform_list,
};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    format,
    input::{Submit, TextInput},
    theme,
};

const ROW_HEIGHT: f32 = 48.;

/// One line in the list.
struct Row {
    job: JobView,
    speed: u64,
    eta: Option<u64>,
    connections: u16,
}

impl Row {
    fn new(job: JobView) -> Self {
        Self {
            job,
            speed: 0,
            eta: None,
            connections: 0,
        }
    }
}

/// A message under the list (errors from the last action).
struct Notice {
    text: SharedString,
    error: bool,
}

pub(crate) struct MainView {
    core: CoreHandle,
    input: Entity<TextInput>,
    rows: Vec<Row>,
    notice: Option<Notice>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _events: Task<()>,
    _submit: Subscription,
}

impl MainView {
    pub(crate) fn new(core: CoreHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("Paste a link and press Enter", cx));
        let submit = cx.subscribe(&input, |this, _, _: &Submit, cx| this.add(cx));
        window.focus(&input.focus_handle(cx));

        let events = cx.spawn({
            let core = core.clone();
            async move |this, cx| pump_events(core, this, cx).await
        });

        Self {
            core,
            input,
            rows: Vec::new(),
            notice: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _events: events,
            _submit: submit,
        }
    }

    // ---- core events --------------------------------------------------------

    fn reset(&mut self, jobs: Vec<JobView>, cx: &mut Context<Self>) {
        self.rows = jobs.into_iter().map(Row::new).collect();
        cx.notify();
    }

    fn apply(&mut self, event: CoreEvent, cx: &mut Context<Self>) {
        match event {
            CoreEvent::Added(job) => match self.position(job.id) {
                Some(i) => self.rows[i].job = job,
                None => self.rows.push(Row::new(job)),
            },
            CoreEvent::Changed(job) => {
                if let Some(i) = self.position(job.id) {
                    let row = &mut self.rows[i];
                    // Saved progress lags the live numbers; don't jump back.
                    let downloaded = if job.state.is_active() {
                        row.job.downloaded.max(job.downloaded)
                    } else {
                        job.downloaded
                    };
                    if !job.state.is_active() {
                        row.speed = 0;
                        row.eta = None;
                        row.connections = 0;
                    }
                    row.job = JobView { downloaded, ..job };
                }
            }
            CoreEvent::Removed(id) => self.rows.retain(|r| r.job.id != id),
            CoreEvent::Progress(batch) => {
                for p in batch {
                    self.progress(&p);
                }
            }
            CoreEvent::Settings(_) => return,
        }
        cx.notify();
    }

    fn progress(&mut self, p: &JobProgress) {
        let Some(i) = self.position(p.id) else {
            return;
        };
        let row = &mut self.rows[i];
        row.job.downloaded = p.downloaded;
        if p.total.is_some() {
            row.job.total = p.total;
        }
        row.speed = p.speed;
        row.eta = p.eta_secs;
        row.connections = p.connections;
    }

    fn position(&self, id: JobId) -> Option<usize> {
        self.rows.iter().position(|r| r.job.id == id)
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
                    this.notice = None;
                    cx.notify();
                }
                Err(e) => this.show_error(e.to_string(), cx),
            });
        })
        .detach();
    }

    fn toggle(&mut self, id: JobId, cx: &mut Context<Self>) {
        let Some(i) = self.position(id) else {
            return;
        };
        let state = self.rows[i].job.state.clone();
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
        let Some(i) = self.position(id) else {
            return;
        };
        if let Some(dest) = &self.rows[i].job.dest {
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
        self.notice = Some(Notice {
            text: text.into(),
            error: true,
        });
        cx.notify();
    }

    // ---- rendering ----------------------------------------------------------

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .gap_2()
            .items_center()
            .px_4()
            .py_3()
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(self.input.clone())
            .child(
                theme::primary_button("add", "Download")
                    .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
            )
            .child(
                theme::button("pause-all", "Pause all").on_click(cx.listener(|this, _, _, cx| {
                    this.run(cx, async |core| core.pause_all().await);
                })),
            )
            .child(
                theme::button("resume-all", "Resume all").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.run(cx, async |core| core.resume_all().await);
                    },
                )),
            )
    }

    fn render_header(&self) -> impl IntoElement {
        let col = |label: &'static str| div().text_color(theme::muted()).child(label);
        div()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .h(px(28.))
            .text_xs()
            .border_b_1()
            .border_color(theme::border())
            .child(col("Name").flex_1().flex_basis(px(0.)))
            .child(col("Size").w(px(150.)).flex_none())
            .child(col("Progress").w(px(170.)).flex_none())
            .child(col("Speed").w(px(90.)).flex_none())
            .child(col("Status").w(px(110.)).flex_none())
            .child(div().w(px(84.)).flex_none())
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = &self.rows[ix];
        let job = &row.job;
        let id = job.id;
        let fraction = match job.total {
            Some(0) => Some(1.0),
            Some(t) => Some(job.downloaded as f32 / t as f32),
            None => None,
        };
        let size = match job.total {
            Some(total) if job.state != JobState::Completed => {
                format!(
                    "{} / {}",
                    format::bytes(job.downloaded),
                    format::bytes(total)
                )
            }
            Some(total) => format::bytes(total),
            None if job.downloaded > 0 => format::bytes(job.downloaded),
            None => "–".into(),
        };
        let (status, color) = status(row);
        let speed = if row.speed > 0 {
            format::speed(row.speed)
        } else {
            String::new()
        };
        let pct = fraction
            .map(|f| format!("{:.0}%", f * 100.0))
            .unwrap_or_default();

        let toggle = match &job.state {
            s if s.can_pause() => Some("⏸"),
            s if s.can_resume() => Some("▶"),
            _ => None,
        };

        div()
            .id(("row", ix))
            .w_full()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .h(px(ROW_HEIGHT))
            .border_b_1()
            .border_color(theme::panel())
            .hover(|s| s.bg(theme::panel()))
            .child(
                div()
                    .flex_1()
                    .flex_basis(px(0.))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_color(theme::text())
                            .child(job.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(job.url.clone()),
                    ),
            )
            .child(
                div()
                    .w(px(150.))
                    .flex_none()
                    .text_sm()
                    .text_color(theme::muted())
                    .child(size),
            )
            .child(
                div()
                    .w(px(170.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(theme::progress_bar(fraction, color))
                    .child(
                        div()
                            .w(px(36.))
                            .flex_none()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(pct),
                    ),
            )
            .child(
                div()
                    .w(px(90.))
                    .flex_none()
                    .text_sm()
                    .text_color(theme::text())
                    .child(speed),
            )
            .child(
                div()
                    .w(px(110.))
                    .flex_none()
                    .text_sm()
                    .truncate()
                    .text_color(color)
                    .child(status),
            )
            .child(
                div()
                    .w(px(84.))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .gap_1()
                    .when_some(toggle, |d, label| {
                        d.child(
                            theme::row_button(("toggle", ix), label)
                                .on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx))),
                        )
                    })
                    .when(job.state == JobState::Completed, |d| {
                        d.child(
                            theme::row_button(("reveal", ix), "⌕")
                                .on_click(cx.listener(move |this, _, _, cx| this.reveal(id, cx))),
                        )
                    })
                    .child(
                        theme::row_button(("remove", ix), "✕")
                            .on_click(cx.listener(move |this, _, _, cx| this.remove(id, cx))),
                    ),
            )
    }

    fn render_footer(&self) -> impl IntoElement {
        let active = self.rows.iter().filter(|r| r.job.state.is_active()).count();
        let speed: u64 = self.rows.iter().map(|r| r.speed).sum();
        let summary = format!(
            "{} downloads · {active} active{}",
            self.rows.len(),
            if speed > 0 {
                format!(" · {}", format::speed(speed))
            } else {
                String::new()
            }
        );
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .px_4()
            .h(px(30.))
            .text_xs()
            .bg(theme::panel())
            .border_t_1()
            .border_color(theme::border())
            .child(div().text_color(theme::muted()).child(summary))
            .when_some(self.notice.as_ref(), |d, n| {
                d.child(
                    div()
                        .truncate()
                        .text_color(if n.error {
                            theme::red()
                        } else {
                            theme::muted()
                        })
                        .child(n.text.clone()),
                )
            })
    }
}

fn status(row: &Row) -> (String, Rgba) {
    match &row.job.state {
        JobState::Queued => ("Queued".into(), theme::muted()),
        JobState::Probing => ("Connecting…".into(), theme::accent()),
        JobState::Downloading => (
            match row.eta {
                Some(eta) => format!("{} left", format::eta(eta)),
                None => "Downloading".into(),
            },
            theme::accent(),
        ),
        JobState::Paused => ("Paused".into(), theme::yellow()),
        JobState::Finalizing => ("Finishing…".into(), theme::accent()),
        JobState::Completed => ("Done".into(), theme::green()),
        JobState::Failed { reason } => (format!("Failed: {reason}"), theme::red()),
    }
}

impl Focusable for MainView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MainView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = if self.rows.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::muted())
                .child("No downloads yet. Paste a link above to start one.")
                .into_any_element()
        } else {
            uniform_list(
                "downloads",
                self.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                    range.map(|ix| this.render_row(ix, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(self.scroll.clone())
            .flex_1()
            .into_any_element()
        };

        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg())
            .text_color(theme::text())
            .text_sm()
            .font_weight(FontWeight::NORMAL)
            .child(self.render_toolbar(cx))
            .child(self.render_header())
            .child(list)
            .child(self.render_footer())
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
