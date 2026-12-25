//! One download: a 52 px row of two lines, the line that is alive above
//! the line that is a record.

use allmedia_core::JobId;
use gpui::{AnyElement, Context, Div, Hsla, Stateful, div, prelude::*, px};

use super::{
    MainView,
    model::{Action, Bar, Columns, Row, SEPARATOR, Tone},
};
use crate::{
    theme::{
        BORDER, COL_ACTIONS_W, COL_RATE_W, CONTROL_MD, FileKind, NAME_MIN_W, OneLine, ROW_H, SLOT,
        SP_2, SP_4, SP_6, SP_8, SP_12, SP_16, TEXT_MD, TEXT_MD_STRONG, TEXT_SM, TEXT_SM_STRONG,
        TextExt, Theme,
    },
    ui::{self, BarFill},
};

/// The hover group of a row: its buttons show while the pointer is on it.
const ROW: &str = "row";

impl MainView {
    pub(super) fn render_row(&self, ix: usize, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.list.rows()[ix];
        let columns = self.columns;
        let (hover, pressed) = (t.fill_hover, t.fill_pressed);
        let base = div()
            .id(("row", ix))
            .group(ROW)
            .relative()
            .flex()
            .items_center()
            .w_full()
            .h(px(ROW_H))
            .px(px(SP_16))
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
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
            .child(name_column(row, ix, t));

        // A failed download has nothing to show under Progress and Speed,
        // so its text takes that room and its button is always there.
        if row.action() == Some(Action::Retry) {
            let id = row.job.id;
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
                            div()
                                .size(px(CONTROL_MD))
                                .invisible()
                                .group_hover(ROW, |s| s.visible())
                                .child(self.remove_button(id, ix, t, cx)),
                        )
                        .child(
                            ui::small_button(("retry", ix), "Retry", t)
                                .on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx))),
                        ),
                )
                .into_any_element();
        }

        let buttons = self.row_buttons(row, ix, t, cx);
        base.child(progress_column(row, ix, columns, t))
            .child(rate_column(row, t))
            .map(|base| {
                let buttons = div().flex().items_center().gap(px(SP_4)).children(buttons);
                if columns.has_actions() {
                    base.child(
                        div()
                            .flex()
                            .flex_none()
                            .justify_end()
                            .w(px(COL_ACTIONS_W))
                            .ml(px(SP_16))
                            .invisible()
                            .group_hover(ROW, |s| s.visible())
                            .child(buttons),
                    )
                } else {
                    // No column for them: over the row's end, on a patch of
                    // the row's own colour.
                    base.child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .bottom(px(BORDER))
                            .bg(t.bg_sheet)
                            .invisible()
                            .group_hover(ROW, |s| s.visible())
                            .child(buttons.h_full().pl(px(SP_8)).pr(px(SP_16)).bg(t.fill_hover)),
                    )
                }
            })
            .into_any_element()
    }

    /// The row's first action, then removing it.
    fn row_buttons(
        &self,
        row: &Row,
        ix: usize,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<Div>> {
        let id = row.job.id;
        let mut buttons = Vec::new();
        if let Some(action) = row.action() {
            let button = ui::icon_button(("action", ix), action.icon(), CONTROL_MD, true, t);
            buttons.push(match action {
                Action::Pause | Action::Resume | Action::Retry => {
                    button.on_click(cx.listener(move |this, _, _, cx| this.toggle(id, cx)))
                }
                Action::Reveal => {
                    button.on_click(cx.listener(move |this, _, _, cx| this.reveal(id, cx)))
                }
                // Cancelling is removing: one button does it.
                Action::Cancel => {
                    return vec![
                        button.on_click(cx.listener(move |this, _, _, cx| this.remove(id, cx))),
                    ];
                }
            });
        }
        buttons.push(self.remove_button(id, ix, t, cx));
        buttons
    }

    /// Stands where the row menu's button will be, until there is a row
    /// menu to hold Remove.
    fn remove_button(
        &self,
        id: JobId,
        ix: usize,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        ui::icon_button(("remove", ix), "close", CONTROL_MD, true, t)
            .on_click(cx.listener(move |this, _, _, cx| this.remove(id, cx)))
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

fn name_column(row: &Row, ix: usize, t: &Theme) -> Div {
    let state = row.state();
    let color = tone_color(state.tone(), t);
    let facts = row.facts();
    let mark = if state.is_busy() {
        ui::spinner(("spinner", ix), color).into_any_element()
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

fn progress_column(row: &Row, ix: usize, columns: Columns, t: &Theme) -> Div {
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
                        BarFill::Completed => ("bar-done", ix),
                        _ => ("bar", ix),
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
