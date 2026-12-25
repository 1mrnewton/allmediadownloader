//! One download in the list.

use allmedia_core::JobState;
use gpui::{ClickEvent, Context, Div, FontWeight, Rgba, div, prelude::*, px};

use super::{MainView, ROW_HEIGHT, model::Row};
use crate::{
    format,
    theme::{self, FileKind, OneLine},
};

impl MainView {
    pub(super) fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = &self.list.rows()[ix];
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
