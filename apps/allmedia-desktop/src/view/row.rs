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
    model::{Action, Bar, Columns, Row, SEPARATOR, State, Tone},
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
        if row.action() == Some(Action::Retry) {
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
                                this.note_press(click);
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

    /// The row's first action, then removing it. While media is looked for
    /// there is the one button: cancelling is removing, and a download with
    /// something to lose is paused first.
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
                        this.note_press(click);
                        this.toggle(id, cx);
                    }
                    Action::Reveal => this.reveal(id, cx),
                    Action::Cancel => this.press_remove(id, click, cx),
                }
            })));
        }
        if row.state() != State::FindingMedia {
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

    /// Takes the row off the list. The buttons under a resting pointer
    /// change: Retry gives way to those of a running download, and a row
    /// that leaves gives its place to the next. So the second of two quick
    /// presses was not meant for this button, and takes away only what
    /// nobody can miss.
    fn press_remove(&mut self, id: JobId, click: &ClickEvent, cx: &mut Context<Self>) {
        let is_second = self.note_press(click);
        if !is_second || self.list.get(id).is_some_and(Row::is_record) {
            self.remove(id, cx);
        }
    }

    /// Notes a press of a row's button. Returns whether it is the second of
    /// two quick ones on one spot.
    fn note_press(&mut self, click: &ClickEvent) -> bool {
        let press = Press {
            at: Instant::now(),
            position: click.position(),
        };
        let last = self.last_press.replace(press);
        last.is_some_and(|last| press.repeats(last))
    }
}

/// When and where a button of a row was pressed.
#[derive(Clone, Copy)]
pub(super) struct Press {
    at: Instant,
    position: Point<Pixels>,
}

impl Press {
    /// Longer than the presses of a double click are apart, so an impatient
    /// second press counts too.
    const QUICK: Duration = Duration::from_secs(1);

    /// The hand does not hold still between two presses. Going over to the
    /// next button is further than this.
    const SPOT: f32 = CONTROL_MD / 2.;

    fn repeats(self, last: Self) -> bool {
        let moved = self.position - last.position;
        let is_near = |distance: Pixels| f32::from(distance).abs() < Self::SPOT;
        self.at.duration_since(last.at) < Self::QUICK && is_near(moved.x) && is_near(moved.y)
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
    use gpui::point;

    use super::*;

    #[test]
    fn a_second_press_is_quick_and_on_the_same_spot() {
        let first = Press {
            at: Instant::now(),
            position: point(px(1085.), px(110.)),
        };
        let then = |ms, x, y| {
            let press = Press {
                at: first.at + Duration::from_millis(ms),
                position: point(px(x), px(y)),
            };
            press.repeats(first)
        };
        assert!(then(200, 1085., 110.));
        assert!(then(900, 1090., 106.));
        // Time to see what the first press did.
        assert!(!then(1000, 1085., 110.));
        // Pause, then over to the button beside it: meant as it is.
        assert!(!then(300, 1085. + CONTROL_MD + SP_4, 110.));
        // The row below.
        assert!(!then(300, 1085., 110. + ROW_H));
    }
}
