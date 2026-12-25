//! The main window: a sidebar with filters and a live speed graph, a link
//! field, and the download list.

use std::{collections::VecDeque, time::Duration};

use allmedia_core::{AddRequest, CoreEvent, CoreHandle, JobId, JobProgress, JobState, JobView};
use gpui::{
    AnyElement, AsyncApp, ClickEvent, Context, Div, Entity, FocusHandle, Focusable, FontWeight,
    Rgba, SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity, Window, div,
    prelude::*, px, relative, uniform_list,
};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    format,
    input::{Submit, TextInput},
    theme::{self, FeaturesExt, FileKind, OneLine},
};

/// Height of one list item, including the gap below it.
const ROW_HEIGHT: f32 = 72.;
const SIDEBAR_WIDTH: f32 = 236.;
/// Seconds of history in the sidebar's speed graph.
const SPEED_SAMPLES: usize = 40;
/// How long an error message stays up.
const TOAST_SECS: u64 = 6;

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

    fn fraction(&self) -> Option<f32> {
        match self.job.total {
            Some(0) => Some(1.0),
            Some(t) => Some(self.job.downloaded as f32 / t as f32),
            None => None,
        }
    }
}

/// The sidebar's sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    Active,
    Paused,
    Completed,
    Failed,
}

impl Filter {
    const EVERY: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Paused,
        Self::Completed,
        Self::Failed,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All downloads",
            Self::Active => "Downloading",
            Self::Paused => "Paused",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "done",
            Self::Failed => "failed",
        }
    }

    fn matches(self, state: &JobState) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(
                state,
                JobState::Queued | JobState::Probing | JobState::Downloading | JobState::Finalizing
            ),
            Self::Paused => *state == JobState::Paused,
            Self::Completed => *state == JobState::Completed,
            Self::Failed => matches!(state, JobState::Failed { .. }),
        }
    }
}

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
    rows: Vec<Row>,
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
            rows: Vec::new(),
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

    fn total_speed(&self) -> u64 {
        self.rows.iter().map(|r| r.speed).sum()
    }

    fn sample_speed(&mut self, cx: &mut Context<Self>) {
        let speed = self.total_speed();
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

    // ---- sidebar ------------------------------------------------------------

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Room for the macOS window buttons, which sit over the sidebar.
        let top = if cfg!(target_os = "macos") { 52. } else { 20. };
        div()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .px_3()
            .pb_3()
            .bg(theme::sidebar())
            .child(div().h(px(top)).flex_none())
            .child(brand())
            .child(
                div()
                    .px_2()
                    .pt_6()
                    .pb_2()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_tertiary())
                    .child("LIBRARY"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .children(Filter::EVERY.map(|f| self.render_nav_item(f, cx))),
            )
            .child(div().flex_1())
            .child(self.render_speed_card())
    }

    fn render_nav_item(&self, filter: Filter, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = self
            .rows
            .iter()
            .filter(|r| filter.matches(&r.job.state))
            .count();
        let selected = self.filter == filter;
        let label = match filter {
            Filter::All => "All",
            other => other.label(),
        };
        let attention = filter == Filter::Failed && count > 0;
        div()
            .id(SharedString::from(label))
            .flex()
            .items_center()
            .gap_2p5()
            .h(px(34.))
            .px_2p5()
            .rounded_lg()
            .cursor_pointer()
            .text_sm()
            .when(selected, |d| {
                d.bg(theme::alpha(gpui::white().into(), 0.07))
                    .text_color(theme::text())
                    .font_weight(FontWeight::MEDIUM)
            })
            .when(!selected, |d| {
                d.text_color(theme::text_secondary())
                    .hover(|s| s.bg(theme::alpha(gpui::white().into(), 0.04)))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
            .child(theme::icon(
                filter.icon(),
                16.,
                if selected {
                    theme::accent()
                } else {
                    theme::text_tertiary()
                },
            ))
            .child(div().flex_1().child(label))
            .when(count > 0, |d| {
                d.child(
                    div()
                        .px_1p5()
                        .min_w(px(20.))
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_md()
                        .text_xs()
                        .when(attention, |d| {
                            d.bg(theme::alpha(theme::danger(), 0.15))
                                .text_color(theme::danger())
                        })
                        .when(!attention, |d| {
                            d.bg(theme::alpha(gpui::white().into(), 0.06))
                                .text_color(theme::text_secondary())
                        })
                        .child(count.to_string()),
                )
            })
    }

    fn render_speed_card(&self) -> impl IntoElement {
        let speed = self.total_speed();
        let active = self.rows.iter().filter(|r| r.job.state.is_active()).count();
        let peak = self.speeds.iter().copied().max().unwrap_or(0).max(1);
        let n = self.speeds.len();
        let bars = self.speeds.iter().enumerate().map(move |(i, &s)| {
            let h = if s == 0 {
                0.06
            } else {
                (s as f32 / peak as f32).max(0.1)
            };
            // Older samples fade out to the left.
            let age = (i + 1) as f32 / n as f32;
            div()
                .flex_1()
                .h(relative(h))
                .rounded_t(px(2.))
                .bg(theme::alpha(theme::accent(), 0.2 + 0.8 * age))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_xl()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(theme::text_tertiary())
                    .child("Speed")
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when(active > 0, |d| d.child(theme::dot(theme::success())))
                            .child(if active == 1 {
                                "1 active".to_owned()
                            } else {
                                format!("{active} active")
                            }),
                    ),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(format::speed(speed)),
            )
            .child(
                div()
                    .h(px(34.))
                    .flex()
                    .items_end()
                    .gap(px(2.))
                    .children(bars),
            )
    }

    // ---- main column ----------------------------------------------------------

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.rows.iter().filter(|r| r.job.state.is_active()).count();
        let shown = self.visible.len();
        let mut subtitle = if shown == 1 {
            "1 item".to_owned()
        } else {
            format!("{shown} items")
        };
        if active > 0 && self.filter == Filter::All {
            subtitle.push_str(&format!(" · {active} active"));
        }
        div()
            .flex()
            .items_end()
            .justify_between()
            .gap_4()
            .px_8()
            .pt(px(30.))
            .pb_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(self.filter.label()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::text_tertiary())
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        theme::ghost_button("pause-all", "pause", "Pause all").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.run(cx, async |core| core.pause_all().await);
                            }),
                        ),
                    )
                    .child(
                        theme::ghost_button("resume-all", "play", "Resume all").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.run(cx, async |core| core.resume_all().await);
                            }),
                        ),
                    ),
            )
    }

    fn render_add_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.input.focus_handle(cx).is_focused(window);
        let input_focus = self.input.focus_handle(cx);
        div()
            .flex()
            .gap_3()
            .px_8()
            .pb_6()
            .child(
                div()
                    .id("link-field")
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_3()
                    .h(px(44.))
                    .px_4()
                    .rounded_xl()
                    .bg(theme::surface())
                    .border_1()
                    .when(focused, |d| {
                        d.border_color(theme::alpha(theme::accent(), 0.7))
                            .shadow(vec![gpui::BoxShadow {
                                color: theme::alpha(theme::accent(), 0.22),
                                offset: gpui::point(px(0.), px(0.)),
                                blur_radius: px(0.),
                                spread_radius: px(3.),
                            }])
                    })
                    .when(!focused, |d| {
                        d.border_color(theme::border())
                            .hover(|s| s.border_color(theme::border_strong()))
                    })
                    .on_click(move |_, window, _| window.focus(&input_focus))
                    .child(theme::icon(
                        "link",
                        16.,
                        if focused {
                            theme::accent()
                        } else {
                            theme::text_tertiary()
                        },
                    ))
                    .child(self.input.clone()),
            )
            .child(
                theme::primary_button("add", "download", "Download")
                    .on_click(cx.listener(|this, _, _, cx| this.add(cx))),
            )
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

    fn render_empty(&self) -> impl IntoElement {
        let (title, body, icon_name) = if self.rows.is_empty() {
            (
                "No downloads yet",
                "Paste a link to a file, or to a page with a video or song. Downloads are saved to your Downloads folder.",
                "download",
            )
        } else {
            (
                "Nothing here",
                "Downloads in this section will show up here.",
                self.filter.icon(),
            )
        };
        let first = self.rows.is_empty();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .pb_16()
            .child(
                div()
                    .size(px(64.))
                    .mb_2()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_2xl()
                    .when(first, |d| {
                        d.bg(theme::accent_gradient())
                            .shadow(theme::glow(theme::accent(), 0.6))
                    })
                    .when(!first, |d| {
                        d.bg(theme::surface())
                            .border_1()
                            .border_color(theme::border())
                    })
                    .child(theme::icon(
                        icon_name,
                        28.,
                        if first {
                            gpui::white().into()
                        } else {
                            theme::text_tertiary()
                        },
                    )),
            )
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(title),
            )
            .child(
                div()
                    .max_w(px(340.))
                    .text_sm()
                    .text_center()
                    .text_color(theme::text_tertiary())
                    .child(body),
            )
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = &self.rows[ix];
        let job = &row.job;
        let id = job.id;
        let fraction = row.fraction();
        let status = Status::of(row);
        let done = job.state == JobState::Completed;
        let show_bar = !done && !matches!(job.state, JobState::Failed { .. });

        // "45%  ·  120 MB of 270 MB  ·  8 connections"
        let mut meta: Vec<String> = Vec::new();
        match (&job.state, job.total) {
            (JobState::Completed, Some(total)) => meta.push(format::bytes(total)),
            (JobState::Failed { reason }, _) => meta.push(reason.clone()),
            (_, Some(total)) => {
                if let Some(f) = fraction {
                    meta.push(format!("{:.0}%", f * 100.0));
                }
                meta.push(format!(
                    "{} of {}",
                    format::bytes(job.downloaded),
                    format::bytes(total)
                ));
            }
            (_, None) if job.downloaded > 0 => meta.push(format::bytes(job.downloaded)),
            _ => {}
        }
        if row.connections > 1 && job.state == JobState::Downloading {
            meta.push(format!("{} connections", row.connections));
        }

        let toggle = match &job.state {
            s if s.can_pause() => Some("pause"),
            JobState::Failed { .. } => Some("retry"),
            s if s.can_resume() => Some("play"),
            _ => None,
        };

        div()
            .id(("row", ix))
            .w_full()
            .h(px(ROW_HEIGHT))
            .pb_1p5()
            .child(
                div()
                    .group("row")
                    .size_full()
                    .flex()
                    .items_center()
                    .gap_4()
                    .px_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .hover(|s| s.bg(theme::surface()).border_color(theme::border()))
                    .child(theme::file_tile(FileKind::from_name(&job.name)))
                    .child(
                        div()
                            .flex_1()
                            .flex_basis(px(0.))
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .w_full()
                                    .one_line()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .child(job.name.clone()),
                            )
                            .when(show_bar, |d| {
                                d.child(theme::progress_bar(fraction, status.bar))
                            })
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_xs()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_none()
                                            .items_center()
                                            .gap_1p5()
                                            .text_color(status.color)
                                            .child(theme::dot(status.color))
                                            .child(status.label),
                                    )
                                    .children({
                                        let last = meta.len().saturating_sub(1);
                                        meta.into_iter()
                                            .enumerate()
                                            .flat_map(move |(i, m)| meta_item(m, i == last))
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w(px(96.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .items_end()
                            .gap_1()
                            .when(row.speed > 0, |d| {
                                d.child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::text())
                                        .child(format::speed(row.speed)),
                                )
                            })
                            .when_some(
                                row.eta.filter(|_| job.state == JobState::Downloading),
                                |d, eta| {
                                    d.child(
                                        div()
                                            .text_xs()
                                            .text_color(theme::text_tertiary())
                                            .child(format!("{} left", format::eta(eta))),
                                    )
                                },
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap_0p5()
                            .opacity(0.55)
                            .group_hover("row", |s| s.opacity(1.))
                            .when_some(toggle, |d, icon_name| {
                                d.child(
                                    theme::icon_button(
                                        ("toggle", ix),
                                        icon_name,
                                        theme::text_secondary(),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, _, cx| this.toggle(id, cx),
                                    )),
                                )
                            })
                            .when(done, |d| {
                                d.child(
                                    theme::icon_button(
                                        ("reveal", ix),
                                        "folder",
                                        theme::text_secondary(),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, _, cx| this.reveal(id, cx),
                                    )),
                                )
                            })
                            .child(
                                theme::icon_button(
                                    ("remove", ix),
                                    "close",
                                    theme::text_secondary(),
                                )
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| this.remove(id, cx),
                                )),
                            ),
                    ),
            )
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

/// The tiny brand mark at the top of the sidebar.
fn brand() -> Div {
    div()
        .flex()
        .items_center()
        .gap_2p5()
        .px_2()
        .child(
            div()
                .size(px(30.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded_lg()
                .bg(theme::accent_gradient())
                .shadow(theme::glow(theme::accent(), 0.5))
                .child(theme::icon("download", 16., gpui::white())),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child("All Media"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_tertiary())
                        .child("Downloader"),
                ),
        )
}

/// One "· value" item in a row's details line. The last item takes the
/// remaining width, so a long value (an error, say) ends in "…"; gpui only
/// truncates text whose width is definite.
fn meta_item(text: String, last: bool) -> [Div; 2] {
    let value = div().text_color(theme::text_tertiary());
    [
        div()
            .flex_none()
            .text_color(theme::text_tertiary())
            .child("·"),
        if last {
            div()
                .flex_1()
                .min_w_0()
                .child(value.w_full().one_line().child(text))
        } else {
            value.flex_none().whitespace_nowrap().child(text)
        },
    ]
}

/// How a row's state looks: the label, its colour and the bar's fill.
struct Status {
    label: &'static str,
    color: Rgba,
    /// `None` = the accent gradient.
    bar: Option<Rgba>,
}

impl Status {
    fn of(row: &Row) -> Self {
        let (label, color, bar) = match &row.job.state {
            JobState::Queued => (
                "Queued",
                theme::text_tertiary(),
                Some(theme::text_tertiary()),
            ),
            JobState::Probing => ("Finding media", theme::accent(), None),
            JobState::Downloading => ("Downloading", theme::accent(), None),
            JobState::Paused => ("Paused", theme::warning(), Some(theme::warning())),
            JobState::Finalizing => ("Finishing", theme::accent(), None),
            JobState::Completed => ("Completed", theme::success(), Some(theme::success())),
            JobState::Failed { .. } => ("Failed", theme::danger(), Some(theme::danger())),
        };
        Self { label, color, bar }
    }
}

impl Focusable for MainView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let filter = self.filter;
        self.visible = (0..self.rows.len())
            .filter(|&i| filter.matches(&self.rows[i].job.state))
            .collect();
        // Newest first.
        self.visible.reverse();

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
