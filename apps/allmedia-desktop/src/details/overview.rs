//! The Overview tab: the bar, and the facts under it.

use std::rc::Rc;

use gpui::{
    AnyElement, Context, Div, IntoElement, SharedString, canvas, div, prelude::*, px, relative,
};

use super::{
    Details, DetailsEvent, DetailsPane, Download, Several, State,
    parts::{link_line, nothing},
    view::FactButton,
    words::{self, NO_VALUE},
};
use crate::{
    format,
    theme::{
        BAR_TICK_H, DETAILS_BAR_H, FACT_VALUE_H, FeaturesExt, SP_2, SP_4, SP_6, SP_8, SP_12, SP_16,
        TEXT_MD, TEXT_MD_STRONG, TEXT_SM, TextExt, Theme, features_data, features_name,
    },
    ui::{
        BarFill, BarRange, IconButton, RangeTip, TooltipExt, cut_text, details_bar,
        details_working_bar, mark, path_line, whole_text,
    },
};

/// A fact: its label, and its value with what stands behind it.
type Fact = (&'static str, AnyElement);

impl DetailsPane {
    pub(super) fn render_overview(&self, t: &Theme, cx: &Context<Self>) -> AnyElement {
        let content = match &self.details {
            Details::Nothing => {
                return nothing(words::NOTHING_SELECTED, t).into_any_element();
            }
            Details::One(download) => self.overview_of(download, t, cx),
            Details::Several(several) => self.overview_of_several(several, t),
        };
        div()
            .relative()
            .size_full()
            .child(self.scrolling().child(content))
            .child(self.area_bar.clone())
            .into_any_element()
    }

    fn overview_of(&self, download: &Download, t: &Theme, cx: &Context<Self>) -> Div {
        let whole = download.whole_message.clone();
        let message = download
            .message
            .clone()
            .zip(message_mark(download.state, t))
            .map(|(message, mark)| {
                div()
                    .flex()
                    .items_start()
                    .gap(px(SP_6))
                    .mt(px(SP_4))
                    .text(TEXT_SM)
                    .text_color(t.text_secondary)
                    // On the first line of the text.
                    .child(div().flex_none().pt(px(SP_2)).child(mark))
                    .child(
                        whole_text(message.clone())
                            .id("message")
                            .flex_1()
                            .min_w_0()
                            .when_some(whole.filter(|whole| *whole != message), |line, whole| {
                                line.tip(whole)
                            }),
                    )
            });
        overview()
            .child(heading(download.name.clone(), words::summary(download), t))
            .children(message)
            .child(self.bar_of(download, t))
            .child(self.grid(self.facts_of(download, cx), t))
    }

    /// The bar of a download. Like its row, a complete one has none; while it
    /// becomes one, the bar says so. The place stays empty after that, so that
    /// the facts are where they were, and where the next download has them.
    fn bar_of(&self, download: &Download, t: &Theme) -> AnyElement {
        let state = download.state;
        if state.is_complete() {
            return if self.is_completing() {
                let id = ("completed", download.id as u64);
                bar_place(details_bar(id, BarFill::Completed, None, t))
            } else {
                bar_place(div().h(px(DETAILS_BAR_H + BAR_TICK_H)))
            };
        }
        let total = download.total.filter(|&total| total > 0);
        if state.is_looking() || (state.is_live() && total.is_none()) {
            return bar_place(details_working_bar(&self.stage, t));
        }
        let (fill, tip) = fill_of(download, total);
        bar_place(details_bar("bar", fill, tip, t))
    }

    fn overview_of_several(&self, several: &Several, t: &Theme) -> Div {
        let total = several.total.filter(|&total| total > 0);
        let bar = match total {
            None if several.live => details_working_bar(&self.stage, t).into_any_element(),
            None => details_bar("bar", BarFill::Empty, None, t),
            Some(total) => {
                let fill = BarFill::Range {
                    fraction: fraction(several.done, total),
                    live: several.live,
                    // What they come to together is written nowhere.
                    head: false,
                };
                details_bar("bar", fill, None, t)
            }
        };
        let left = several
            .total
            .map(|total| format::size(total.saturating_sub(several.done)));
        let facts = vec![
            ("Size", plain(several.total.map(format::size))),
            ("Left", plain(left)),
            ("Speed", plain(Some(format::speed(several.speed)))),
            ("Time left", plain(several.time_left.map(format::duration))),
        ];
        overview()
            .child(heading(
                words::selected(several),
                words::summary_of_several(several),
                t,
            ))
            .child(bar_place(bar))
            .child(self.grid(facts, t))
    }

    /// The facts in columns of one width. They begin where the ticks of the
    /// bar are, so the space between them is a part of each.
    fn grid(&self, facts: Vec<Fact>, t: &Theme) -> Div {
        let columns = if self.is_narrow() { 2 } else { 4 };
        let mut facts = facts.into_iter().peekable();
        let mut grid = div()
            .flex()
            .flex_col()
            .flex_none()
            .mt(px(SP_16))
            .gap(px(SP_12));
        while facts.peek().is_some() {
            let row = facts.by_ref().take(columns).map(|(label, value)| {
                div()
                    .flex_none()
                    .w(relative(1. / columns as f32))
                    .pr(px(SP_16))
                    .child(div().text(TEXT_SM).text_color(t.text_tertiary).child(label))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(FACT_VALUE_H))
                            .text(TEXT_MD)
                            .text_color(t.text_primary)
                            .debug_selector(move || format!("fact {label}"))
                            .child(value),
                    )
            });
            grid = grid.child(div().flex().children(row.collect::<Vec<_>>()));
        }
        grid
    }

    fn facts_of(&self, download: &Download, cx: &Context<Self>) -> Vec<Fact> {
        let source = match &download.host {
            Some(host) => cut_text("source", host.clone(), 1)
                .flex_1()
                .features(features_data())
                .into_any_element(),
            None => plain(None::<SharedString>),
        };
        let folder = match &download.folder {
            Some(folder) => with_button(
                div().min_w_0().child(path_line("saved to", folder)),
                IconButton::new("open folder", "folder", "Open folder")
                    .small()
                    .focus_handle(&self.folder_button.focus)
                    .on_press(cx.listener(|_, _, _, cx| cx.emit(DetailsEvent::OpenFolder))),
                &self.folder_button,
            ),
            None => plain(None::<SharedString>),
        };
        let link = if download.link.is_empty() {
            plain(None::<SharedString>)
        } else {
            with_button(
                div()
                    .min_w_0()
                    .features(features_data())
                    .child(link_line("link", download.link.clone())),
                IconButton::new("copy link", "copy", "Copy link")
                    .small()
                    .focus_handle(&self.link_button.focus)
                    .on_press(cx.listener(|_, _, _, cx| cx.emit(DetailsEvent::CopyLink))),
                &self.link_button,
            )
        };
        let added = download
            .added
            .zip(format::Day::today())
            .and_then(|(at, today)| format::when(at, today));
        let format = match &download.format {
            Some(format) => cut_text("format", format.clone(), 1)
                .flex_1()
                .into_any_element(),
            None => plain(None::<SharedString>),
        };
        vec![
            ("Source", source),
            ("Saved to", folder),
            ("Added", plain(added)),
            (
                "Average speed",
                plain(download.average_speed.map(format::speed)),
            ),
            ("Format", format),
            ("Size", plain(download.total.map(format::size))),
            ("Time left", plain(download.time_left.map(format::duration))),
            ("Link", link),
        ]
    }
}

fn overview() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .px(px(SP_16))
        .py(px(SP_12))
        .debug_selector(|| "overview".into())
}

fn heading(name: SharedString, summary: SharedString, t: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(SP_16))
        .h(px(TEXT_MD.line))
        .child(
            cut_text("name", name, 1)
                .flex_1()
                .text(TEXT_MD_STRONG)
                .features(features_name())
                .text_color(t.text_primary),
        )
        .child(
            div()
                .flex_none()
                .text(TEXT_SM)
                .text_color(t.text_secondary)
                .child(summary),
        )
}

fn bar_place(bar: impl IntoElement) -> AnyElement {
    div()
        .flex_none()
        .mt(px(SP_8))
        .debug_selector(|| "details bar".into())
        .child(bar)
        .into_any_element()
}

/// The mark of a state that has a message for the user.
fn message_mark(state: State, t: &Theme) -> Option<gpui::Svg> {
    match state {
        State::Failed => Some(mark("mark-failed", t.state_failed)),
        state if state.needs_action() => Some(mark("mark-warning", t.state_warning)),
        _ => None,
    }
}

fn fraction(done: u64, total: u64) -> f32 {
    (done as f64 / total as f64) as f32
}

/// What the bar shows of a download that is not complete.
fn fill_of(download: &Download, total: Option<u64>) -> (BarFill, Option<RangeTip>) {
    let Some(total) = total else {
        return (BarFill::Empty, None);
    };
    let live = download.state.is_live();
    if download.state == State::Finishing {
        let whole = BarFill::Range {
            fraction: 1.,
            live,
            head: false,
        };
        return (whole, None);
    }
    if download.ranges.is_empty() {
        let from_start = BarFill::Range {
            fraction: fraction(download.done, total),
            live,
            head: live && download.connections > 0,
        };
        return (from_start, None);
    }
    let ranges = download.ranges.iter().map(|range| BarRange {
        start: range.start,
        end: range.end,
        work: range.work,
    });
    let ranges = ranges.collect();
    if download.torrent.is_some() {
        let pieces = BarFill::Pieces {
            ranges,
            total,
            live,
        };
        return (pieces, None);
    }
    let on_disk = download.ranges.clone();
    let tip: RangeTip = Rc::new(move |ix| words::range(&on_disk[ix]));
    let ranges = BarFill::Ranges {
        ranges,
        total,
        live,
    };
    (ranges, Some(tip))
}

/// A value that needs no more than its text.
fn plain(value: Option<impl Into<SharedString>>) -> AnyElement {
    let value = value.map_or_else(|| NO_VALUE.into(), Into::into);
    div().whitespace_nowrap().child(value).into_any_element()
}

fn with_button(value: Div, button: IconButton, known: &FactButton) -> AnyElement {
    let place = known.place.clone();
    let place = canvas(move |bounds, _, _| place.set(bounds), |_, (), _, _| ());
    div()
        .flex()
        .min_w_0()
        .items_center()
        // Room for the ring around the button.
        .gap(px(SP_6))
        .child(value)
        .child(
            div()
                .relative()
                .flex_none()
                .child(place.absolute().inset_0())
                .child(button),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        details::{DiskRange, Torrent},
        ui::Work,
    };

    fn download(state: State) -> Download {
        Download {
            state,
            connections: 4,
            done: 250,
            total: Some(1000),
            ..Download::default()
        }
    }

    fn fill(download: &Download) -> BarFill {
        fill_of(download, download.total).0
    }

    #[test]
    fn a_download_without_ranges_is_one_from_its_start() {
        let range = |live, head| BarFill::Range {
            fraction: 0.25,
            live,
            head,
        };
        assert_eq!(fill(&download(State::Downloading)), range(true, true));
        for state in [State::Paused, State::Queued, State::Failed, State::Checking] {
            assert_eq!(fill(&download(state)), range(false, false));
        }
        let mut waiting = download(State::Downloading);
        waiting.connections = 0;
        assert_eq!(fill(&waiting), range(true, false));
    }

    #[test]
    fn finishing_is_a_full_bar_and_no_size_an_empty_one() {
        let full = BarFill::Range {
            fraction: 1.,
            live: true,
            head: false,
        };
        assert_eq!(fill(&download(State::Finishing)), full);
        let mut unknown = download(State::Paused);
        unknown.total = None;
        assert_eq!(fill(&unknown), BarFill::Empty);
    }

    #[test]
    fn the_pieces_of_a_torrent_are_not_ranges() {
        let mut some = download(State::Downloading);
        some.ranges = vec![DiskRange {
            start: 10,
            end: 260,
            until: 500,
            work: Work::Writing,
            connection: Some(1),
            speed: 5,
        }];
        let (ranges, tip) = fill_of(&some, some.total);
        assert!(matches!(&ranges, BarFill::Ranges { live: true, .. }));
        assert_eq!(tip.unwrap()(0), "Connection 1 · 250 B of 490 B · 5 B/s");
        some.torrent = Some(Torrent::default());
        let (pieces, tip) = fill_of(&some, some.total);
        assert!(matches!(&pieces, BarFill::Pieces { live: true, .. }));
        assert!(tip.is_none());
    }
}
