//! One download: a 52 px row of two lines, the line that is alive above
//! the line that is a record.

use std::time::{Duration, Instant};

use allmedia_core::JobId;
use gpui::{
    AnyElement, ClickEvent, Context, Div, Hsla, Pixels, Point, Stateful, Window, div, prelude::*,
    px,
};

use super::{
    MainView,
    model::{Action, Bar, Columns, Row, SEPARATOR, Tone},
};
use crate::{
    theme::{
        self, BORDER, COL_ACTIONS_W, COL_RATE_W, CONTROL_MD, FileKind, KeyboardNav, MARKER,
        NAME_MIN_W, OneLine, ROW_H, Ring, SLOT, SP_2, SP_4, SP_6, SP_8, SP_12, SP_16, TEXT_MD,
        TEXT_MD_STRONG, TEXT_SM, TEXT_SM_STRONG, TextExt, Theme,
    },
    ui::{self, BarFill},
};

/// The hover group of a row: its buttons show while the pointer is on it.
const ROW: &str = "row";

/// How a row stands out from the others.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Standing {
    Plain,
    Selected,
    /// Selected in a window that is not the one in front.
    SelectedBehind,
}

impl MainView {
    pub(super) fn render_row(
        &self,
        ix: usize,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = &self.list.rows()[ix];
        let id = row.job.id;
        let columns = self.columns;
        let in_front = window.is_window_active();
        let standing = match (self.selection.contains(id), in_front) {
            (false, _) => Standing::Plain,
            (true, true) => Standing::Selected,
            (true, false) => Standing::SelectedBehind,
        };
        let has_ring = in_front
            && cx.global::<KeyboardNav>().0
            && self.list_focus.is_focused(window)
            && self.selection.cursor() == Some(id);
        let (hover, pressed, selected_hover) = (t.fill_hover, t.fill_pressed, t.bg_selected_hover);
        let base = div()
            // Known by the download, not by its place: when the list moves
            // between press and release, the click must not land on the
            // download that took the place. The parts inside need no more
            // than a name, theirs begins with the row's.
            .id(id.as_uuid())
            .group(ROW)
            .relative()
            .flex()
            .items_center()
            .w_full()
            .h(px(ROW_H))
            .px(px(SP_16))
            .map(|base| match standing {
                Standing::Plain => base
                    .hover(move |s| s.bg(hover))
                    .active(move |s| s.bg(pressed)),
                Standing::Selected => base
                    .bg(t.bg_selected)
                    .hover(move |s| s.bg(selected_hover))
                    .child(marker(t.accent)),
                Standing::SelectedBehind => base.bg(hover).child(marker(t.border_strong)),
            })
            .on_click(cx.listener(move |this, click, _, cx| this.click_row(id, click, cx)))
            // The hairline starts under the picture slot, not at the edge.
            .child(
                div()
                    .absolute()
                    .left(px(SP_16))
                    .right_0()
                    .bottom_0()
                    .h(px(BORDER))
                    .bg(t.border_hairline),
            )
            .child(slot(&row.job.name, t))
            .child(name_column(row, t));
        // Buttons show under the pointer and on a selected row.
        let shows = standing != Standing::Plain;
        let ring = has_ring.then(|| theme::focus_ring(Ring::Inside, 0., cx));

        // A failed download has nothing to show under Progress and Speed,
        // so its text takes that room and its button is always there.
        if !row.is_remove_last() {
            return base
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(SP_4))
                        .ml(px(SP_16))
                        // The second button's place is kept, so nothing
                        // moves when the pointer arrives.
                        .child(
                            on_hover_unless(shows, div().size(px(CONTROL_MD)))
                                .child(self.remove_button(id, t, cx)),
                        )
                        .child(ui::small_button("retry", "Retry", t).on_click(cx.listener(
                            move |this, click, _, cx| {
                                cx.stop_propagation();
                                this.presses.note(Press::now(id, click));
                                this.toggle(id, cx);
                            },
                        ))),
                )
                .children(ring)
                .into_any_element();
        }

        let buttons = self.row_buttons(row, t, cx);
        // The track is drawn to stand out from the row it is on.
        let on_row = Theme {
            seg_empty: match standing {
                Standing::Selected => t.seg_empty_selected,
                Standing::Plain | Standing::SelectedBehind => t.seg_empty,
            },
            ..*t
        };
        base.child(progress_column(row, columns, &on_row))
            .child(rate_column(row, t))
            .map(|base| {
                let buttons = div().flex().items_center().gap(px(SP_4)).children(buttons);
                if columns.has_actions() {
                    let column = div()
                        .flex()
                        .flex_none()
                        .justify_end()
                        .w(px(COL_ACTIONS_W))
                        .ml(px(SP_16));
                    base.child(on_hover_unless(shows, column).child(buttons))
                } else {
                    // No column for them: over the row's end, on a patch of
                    // the row's own colour.
                    let patch = div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .bottom(px(BORDER))
                        .bg(t.bg_sheet);
                    let buttons = buttons.h_full().pl(px(SP_8)).pr(px(SP_16));
                    let buttons = match standing {
                        Standing::Selected => buttons
                            .bg(t.bg_selected)
                            .group_hover(ROW, move |s| s.bg(selected_hover)),
                        Standing::Plain | Standing::SelectedBehind => buttons.bg(hover),
                    };
                    base.child(on_hover_unless(shows, patch).child(buttons))
                }
            })
            .children(ring)
            .into_any_element()
    }

    /// A click selects the row, the platform's modifier adds it or takes it
    /// out, Shift selects up to it. A second click opens a finished file.
    fn click_row(&mut self, id: JobId, click: &ClickEvent, cx: &mut Context<Self>) {
        let modifiers = click.modifiers();
        if modifiers.shift {
            let order = self.order();
            self.selection.select_to(id, &order);
        } else if modifiers.secondary() {
            let order = self.order();
            self.selection.toggle(id, &order);
        } else {
            self.selection.select(id);
            if click.click_count() == 2 && self.selected_file() == Some(id) {
                self.open(id, cx);
            }
        }
        cx.notify();
    }

    /// The row's first action, then removing it, unless the first action is
    /// that already.
    fn row_buttons(&self, row: &Row, t: &Theme, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let id = row.job.id;
        let mut buttons = Vec::new();
        if let Some(action) = row.action() {
            let button = ui::icon_button("action", action.icon(), CONTROL_MD, true, t);
            buttons.push(button.on_click(cx.listener(move |this, click, _, cx| {
                // The row under the button is not clicked.
                cx.stop_propagation();
                match action {
                    Action::Pause | Action::Resume | Action::Retry => {
                        this.presses.note(Press::now(id, click));
                        this.toggle(id, cx);
                    }
                    Action::Reveal => this.reveal(id, cx),
                    Action::Cancel => this.press_remove(id, click, cx),
                }
            })));
        }
        if row.has_remove() {
            buttons.push(self.remove_button(id, t, cx));
        }
        buttons
    }

    /// Stands where the row menu's button will be, until there is a row
    /// menu to hold Remove.
    fn remove_button(&self, id: JobId, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        ui::icon_button("remove", "close", CONTROL_MD, true, t).on_click(cx.listener(
            move |this, click, _, cx| {
                cx.stop_propagation();
                this.press_remove(id, click, cx);
            },
        ))
    }

    /// Takes the row off the list, if the press was meant for that.
    fn press_remove(&mut self, id: JobId, click: &ClickEvent, cx: &mut Context<Self>) {
        let Some(row) = self.list.get(id) else {
            return;
        };
        if self.presses.removes(row, Press::now(id, click)) {
            self.remove(id, cx);
        }
    }
}

/// Tells whether a press on Remove was meant for it.
///
/// The buttons under a resting pointer change: Retry gives way to those of a
/// running download, a failure brings it back, and a row that leaves gives
/// its place to the next. So a press that comes too soon to be about what is
/// there now takes away only what nobody can miss.
#[derive(Default)]
pub(super) struct Presses {
    last: Option<Press>,
}

/// A press of a button of a row.
#[derive(Clone, Copy)]
struct Press {
    row: JobId,
    at: Instant,
    position: Point<Pixels>,
    /// It took its row away.
    removed: bool,
}

impl Presses {
    /// A press of a button that takes nothing away.
    fn note(&mut self, press: Press) {
        self.last = Some(press);
    }

    /// A press of the button that takes this row away. Returns whether it
    /// does.
    fn removes(&mut self, row: &Row, press: Press) -> bool {
        let removed = self.is_meant(row, press);
        // One that does nothing counts as one more of the button before: a
        // hand may go on pressing Retry. Only after a removal the time runs
        // on, or a hand that clears the list would never get past this row.
        let clears = self.last.is_some_and(|last| press.follows_removal(last));
        if removed || !clears {
            self.last = Some(Press { removed, ..press });
        }
        removed
    }

    fn is_meant(&self, row: &Row, press: Press) -> bool {
        let is_new = |then: Option<Instant>| then.is_some_and(|then| press.is_soon_after(then));
        match self.last.filter(|&last| press.is_on_spot_of(last)) {
            // The row that stood here is gone and this one has its place.
            // Clearing the list goes on up to a row with something to lose.
            Some(last) if press.follows_removal(last) => {
                last.row != press.row && !row.loses_data_when_removed()
            }
            // Meant for the button that stood here: too soon after it, or
            // while the row still changes from it. A server can take its
            // time.
            Some(last)
                if press.is_soon_after(last.at) || last.row == press.row && is_new(row.changed) =>
            {
                row.is_record()
            }
            _ => row.is_record() || !is_new(row.remove_moved),
        }
    }
}

impl Press {
    /// Longer than the presses of a double click are apart, so an impatient
    /// second press counts too.
    const SOON: Duration = Duration::from_secs(1);

    /// The hand does not hold still between two presses. Going over to the
    /// next button is further than this.
    const SPOT: f32 = CONTROL_MD / 2.;

    fn now(row: JobId, click: &ClickEvent) -> Self {
        Self {
            row,
            at: Instant::now(),
            position: click.position(),
            removed: false,
        }
    }

    fn is_soon_after(self, then: Instant) -> bool {
        self.at.duration_since(then) < Self::SOON
    }

    fn follows_removal(self, last: Self) -> bool {
        last.removed && self.is_soon_after(last.at) && self.is_on_spot_of(last)
    }

    fn is_on_spot_of(self, last: Self) -> bool {
        let moved = self.position - last.position;
        let is_near = |distance: Pixels| f32::from(distance).abs() < Self::SPOT;
        is_near(moved.x) && is_near(moved.y)
    }
}

/// The bar down the left edge of a selected row.
fn marker(color: Hsla) -> Div {
    div()
        .absolute()
        .left_0()
        .top_0()
        .bottom_0()
        .w(px(MARKER))
        .bg(color)
}

/// Shown only while the pointer is on the row, unless it is there anyway.
fn on_hover_unless(shows: bool, part: Div) -> Div {
    if shows {
        part
    } else {
        part.invisible().group_hover(ROW, |s| s.visible())
    }
}

/// The picture slot. Without a picture it holds the bare type glyph at its
/// left edge and keeps its width, so names line up.
fn slot(name: &str, t: &Theme) -> Div {
    let kind = FileKind::from_name(name);
    div()
        .flex()
        .flex_none()
        .items_center()
        .w(px(SLOT.0))
        .h(px(SLOT.1))
        .mr(px(SP_12))
        .child(ui::icon(kind.icon(), kind.color(t)))
}

fn two_lines() -> Div {
    div().flex().flex_col().gap(px(SP_2))
}

fn name_column(row: &Row, t: &Theme) -> Div {
    let state = row.state();
    let color = tone_color(state.tone(), t);
    let facts = row.facts();
    let mark = if state.is_busy() {
        ui::spinner("spinner", color).into_any_element()
    } else {
        ui::mark(state.mark(), color).into_any_element()
    };
    two_lines()
        .flex_1()
        .min_w(px(NAME_MIN_W))
        .child(
            div()
                .text(TEXT_MD_STRONG)
                .text_color(t.text_primary)
                .one_line()
                .child(row.job.name.clone()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .h(px(TEXT_SM.line))
                .child(mark)
                .child(
                    div()
                        .flex_none()
                        .ml(px(SP_6))
                        .text(TEXT_SM_STRONG)
                        .text_color(color)
                        .child(state.word()),
                )
                .when(!facts.is_empty(), |line| {
                    line.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text(TEXT_SM)
                            .text_color(t.text_secondary)
                            .one_line()
                            .child(format!("{SEPARATOR}{}", facts.join(SEPARATOR))),
                    )
                }),
        )
}

fn progress_column(row: &Row, columns: Columns, t: &Theme) -> Div {
    let fill = match row.bar() {
        Bar::None => None,
        Bar::Empty => Some(BarFill::Empty),
        Bar::Indeterminate => Some(BarFill::Indeterminate),
        Bar::Completed => Some(BarFill::Completed),
        Bar::Range {
            fraction,
            moving,
            head,
        } => Some(BarFill::Range {
            fraction,
            live: moving,
            head,
        }),
    };
    let (percent, bytes) = row.progress_text();
    // Too narrow for both: the percentage stays, and a number is never cut.
    let bytes = bytes.filter(|_| columns.shows_bytes() || percent.is_none());
    two_lines()
        .flex_none()
        .w(px(columns.progress_width()))
        .ml(px(SP_16))
        .child(
            div()
                .flex()
                .items_center()
                .h(px(TEXT_MD.line))
                .children(fill.map(|fill| {
                    // The completion step never takes up the clock of the
                    // bar that crossed the track before it.
                    let id = match fill {
                        BarFill::Completed => "bar-done",
                        _ => "bar",
                    };
                    ui::segment_bar(id, fill, t)
                })),
        )
        .child(
            div()
                .flex()
                .h(px(TEXT_SM.line))
                .whitespace_nowrap()
                .child(
                    div()
                        .flex_1()
                        .text(TEXT_SM_STRONG)
                        .text_color(t.text_secondary)
                        .children(percent),
                )
                .child(
                    div()
                        .flex_none()
                        .text(TEXT_SM)
                        .text_color(t.text_tertiary)
                        .children(bytes),
                ),
        )
}

fn rate_column(row: &Row, t: &Theme) -> Div {
    let (speed, left) = row.rate_text();
    two_lines()
        .flex_none()
        .items_end()
        .w(px(COL_RATE_W))
        .ml(px(SP_16))
        .whitespace_nowrap()
        .child(
            div()
                .h(px(TEXT_MD.line))
                .text(TEXT_MD_STRONG)
                .text_color(t.text_primary)
                .children(speed),
        )
        .child(
            div()
                .h(px(TEXT_SM.line))
                .text(TEXT_SM)
                .text_color(t.text_tertiary)
                .children(left),
        )
}

fn tone_color(tone: Tone, t: &Theme) -> Hsla {
    match tone {
        Tone::Downloading => t.state_downloading,
        Tone::Paused => t.state_paused,
        Tone::Queued => t.state_queued,
        Tone::Done => t.state_done,
        Tone::Failed => t.state_failed,
    }
}

#[cfg(test)]
mod tests {
    use allmedia_core::{JobDetails, JobState, JobView};
    use gpui::point;

    use super::*;

    fn row(state: JobState, downloaded: u64) -> Row {
        Row::new(JobView {
            id: JobId::new(),
            url: "https://example.com/file.zip".to_owned(),
            name: "file.zip".to_owned(),
            dest: None,
            state,
            total: Some(1000),
            downloaded,
            created_at: 0,
            details: JobDetails::default(),
        })
    }

    /// A press at the end of a row, where Remove and Retry are.
    fn press(row: &Row, at: Instant) -> Press {
        Press {
            row: row.job.id,
            at,
            position: point(px(1085.), px(110.)),
            removed: false,
        }
    }

    #[test]
    fn a_second_press_is_soon_and_on_the_same_spot() {
        let row = row(JobState::Downloading, 250);
        let start = Instant::now();
        // Whether Remove is taken for another press of the button before.
        let is_second = |ms, x, y| {
            let mut presses = Presses::default();
            presses.note(press(&row, start));
            let second = Press {
                position: point(px(x), px(y)),
                ..press(&row, start + Duration::from_millis(ms))
            };
            !presses.removes(&row, second)
        };
        assert!(is_second(200, 1085., 110.));
        assert!(is_second(900, 1090., 106.));
        // Time to see what the first press did.
        assert!(!is_second(1000, 1085., 110.));
        // Pause, then over to the button beside it: meant as it is.
        assert!(!is_second(300, 1085. + CONTROL_MD + SP_4, 110.));
        // The row below.
        assert!(!is_second(300, 1085., 110. + ROW_H));
    }

    #[test]
    fn a_late_second_press_on_retry_never_removes_what_has_just_started() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        // Retry is pressed, and the server answers after 1.4 s.
        let mut retried = row(JobState::Downloading, 250);
        retried.remove_moved = Some(at(5));
        retried.changed = Some(at(1400));
        let removes = |ms| {
            let mut presses = Presses::default();
            presses.note(press(&retried, start));
            presses.removes(&retried, press(&retried, at(ms)))
        };
        for ms in [200, 999, 1400, 1460, 1600, 2399] {
            assert!(!removes(ms), "{ms} ms");
        }
        assert!(removes(2400));
        // Without a press before it on that spot, Remove was meant: it has
        // been in its place since the row was tried again.
        assert!(Presses::default().removes(&retried, press(&retried, at(1460))));
    }

    #[test]
    fn remove_takes_nothing_right_after_it_came_under_the_pointer() {
        let start = Instant::now();
        let after = |row: &Row, ms| {
            let press = press(row, start + Duration::from_millis(ms));
            Presses::default().removes(row, press)
        };
        // Tried again with a key while the pointer was on Retry, or failed
        // while it was on Pause.
        let reason = "gone".to_owned();
        for state in [JobState::Queued, JobState::Failed { reason }] {
            let mut row = row(state, 250);
            row.remove_moved = Some(start);
            assert!(!after(&row, 100) && !after(&row, 999));
            assert!(after(&row, 1000));
        }
        // With nothing on disk there is nothing to miss.
        let reason = "gone".to_owned();
        let mut failed = row(JobState::Failed { reason }, 0);
        failed.remove_moved = Some(start);
        assert!(after(&failed, 100));
    }

    #[test]
    fn a_steady_hand_clears_row_after_row() {
        let start = Instant::now();
        let mut presses = Presses::default();
        let mut at = start;
        // Whether the next press, 300 ms after the one before, takes the
        // row away.
        let mut next = |row: &Row| {
            at += Duration::from_millis(300);
            presses.removes(row, press(row, at))
        };
        for _ in 0..6 {
            assert!(next(&row(JobState::Paused, 0)));
        }
        // The core has yet to take a row off: it is not asked twice.
        let slow = row(JobState::Completed, 1000);
        assert!(next(&slow) && !next(&slow));
        assert!(next(&row(JobState::Queued, 0)));
        // This one has something to lose, and came under a moving hand.
        // Once it has been there for a second, a press is about it.
        let started = row(JobState::Paused, 250);
        let pressed = [(); 4].map(|()| next(&started));
        assert_eq!(pressed, [false, false, false, true]);
    }

    #[test]
    fn however_often_retry_is_pressed_nothing_is_removed() {
        let start = Instant::now();
        let mut retried = row(JobState::Downloading, 250);
        retried.remove_moved = Some(start);
        let mut presses = Presses::default();
        presses.note(press(&retried, start));
        for ms in (300..6000).step_by(300) {
            let again = press(&retried, start + Duration::from_millis(ms));
            assert!(!presses.removes(&retried, again), "{ms} ms");
        }
    }
}
