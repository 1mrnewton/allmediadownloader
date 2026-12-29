//! The table of times (§5.13, Schedule).

use allmedia_core::settings::{Change, Days, Slot, Time, clash};
use gpui::{
    App, Context, Div, Entity, FocusHandle, Focusable, IntoElement, SharedString, Window, div,
    prelude::*, px,
};

use super::{
    parts::{column_gap, note},
    pick::{Line, Pick, Picked},
    values::Row,
    view::SettingsView,
    words::{TIME_LIMITS, time_limit},
};
use crate::{
    theme::{
        CONTROL_SM, PRESET_ROW_H, SCHED_COL_DAYS, SCHED_COL_LIMIT, SETTINGS_HELP_W, SP_8, SP_12,
        TABLE_HEADER_H, TEXT_MD, TEXT_SM, TIME_FIELD_W, TextExt, Theme,
    },
    ui::{Button, Field, FieldEvent, FieldLook, IconButton},
};

const HELP: &str = "Outside these times downloads wait as Scheduled. “Start now” on a row starts \
                    it anyway.";
const NO_TIMES: &str = "No times set. Nothing will download until you add one.";
const NOT_A_TIME: &str = "Enter a time from 00:00 to 23:59.";

/// The menu of the days: the presets, a line, then the days one by one.
const PRESETS: [(&str, Days); 3] = [
    ("Every day", Days::EVERY),
    ("Weekdays", Days::WEEKDAYS),
    ("Weekends", Days::WEEKENDS),
];
const DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

fn day_lines(days: Days) -> Vec<Line> {
    let presets = PRESETS.map(|(label, preset)| Line::Item {
        label: label.into(),
        ticked: days == preset,
        stays: false,
    });
    let single = DAYS.iter().enumerate().map(|(day, label)| Line::Item {
        label: (*label).into(),
        ticked: days.has(day),
        stays: true,
    });
    presets
        .into_iter()
        .chain([Line::Separator])
        .chain(single)
        .collect()
}

/// The days after the line at `ix` was chosen.
fn choose_days(days: Days, ix: usize) -> Days {
    match PRESETS.get(ix) {
        Some((_, preset)) => *preset,
        None => days.toggled(ix - PRESETS.len() - 1),
    }
}

fn limit_lines(limit: Option<u32>) -> Vec<Line> {
    TIME_LIMITS
        .iter()
        .map(|one| Line::Item {
            label: time_limit(*one),
            ticked: *one == limit,
            stays: false,
        })
        .collect()
}

/// The controls of one row.
struct TimeRow {
    days: Entity<Pick>,
    start: Entity<Field>,
    stop: Entity<Field>,
    limit: Entity<Pick>,
    remove: FocusHandle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Start,
    Stop,
}

impl TimeRow {
    fn field(&self, end: End) -> &Entity<Field> {
        match end {
            End::Start => &self.start,
            End::Stop => &self.stop,
        }
    }
}

pub(super) struct Schedule {
    /// One for each time, in the same order.
    rows: Vec<TimeRow>,
    add: FocusHandle,
}

impl Schedule {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            rows: Vec::new(),
            add: cx.focus_handle(),
        }
    }
}

impl SettingsView {
    fn make_time_row(ix: usize, window: &mut Window, cx: &mut Context<Self>) -> TimeRow {
        let mut field = |name, end| {
            let look = FieldLook {
                width: Some(TIME_FIELD_W),
                ..FieldLook::default()
            };
            let field = cx.new(|cx| Field::new(name, look, "", "", window, cx));
            cx.subscribe_in(
                &field,
                window,
                move |view, _, event, window, cx| match event {
                    FieldEvent::Left | FieldEvent::Entered => {
                        view.read_time(ix, end, window, cx);
                    }
                    FieldEvent::Step { .. } => {}
                },
            )
            .detach();
            field
        };
        let (start, stop) = (field("start", End::Start), field("stop", End::Stop));
        let days = cx.new(|cx| Pick::new(format!("days {ix}"), cx));
        cx.subscribe_in(&days, window, move |view, _, picked: &Picked, _, cx| {
            let line = picked.0;
            view.change_time(ix, cx, |slot| {
                slot.days = choose_days(slot.days, line);
            });
        })
        .detach();
        let limit = cx.new(|cx| Pick::new(format!("limit {ix}"), cx));
        cx.subscribe_in(&limit, window, move |view, _, picked: &Picked, _, cx| {
            if let Some(limit) = TIME_LIMITS.get(picked.0) {
                view.change_time(ix, cx, |slot| slot.limit = *limit);
            }
        })
        .detach();
        TimeRow {
            days,
            start,
            stop,
            limit,
            remove: cx.focus_handle(),
        }
    }

    /// Makes the table show the times that are in force. What is being typed
    /// in a field whose own value is still the same stays there, unless the
    /// table is off: nobody can put it right then.
    pub(super) fn sync_times(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let disabled = !self.values.scheduled;
        self.schedule.rows.truncate(self.values.times.len());
        for (ix, slot) in self.values.times.iter().enumerate() {
            if ix == self.schedule.rows.len() {
                self.schedule.rows.push(Self::make_time_row(ix, window, cx));
            }
            let row = &self.schedule.rows[ix];
            row.days.update(cx, |days, cx| {
                days.set(slot.days.summary().into(), day_lines(slot.days), cx);
                days.set_disabled(disabled, cx);
            });
            row.limit.update(cx, |limit, cx| {
                limit.set(time_limit(slot.limit), limit_lines(slot.limit), cx);
                limit.set_disabled(disabled, cx);
            });
            for (field, time) in [(&row.start, slot.start), (&row.stop, slot.stop)] {
                field.update(cx, |field, cx| {
                    let text = time.to_string();
                    if disabled || field.settled() != text {
                        field.set_text(&text, window, cx);
                    }
                    field.set_disabled(disabled, cx);
                });
            }
        }
    }

    /// Before [`Self::sync_times`]: a time that is being typed stays, though
    /// the one in force is another now.
    pub(super) fn settle_times_behind(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Rows have come or gone. The field may be that of another time.
        if self.schedule.rows.len() != self.values.times.len() {
            return;
        }
        for (row, slot) in self.schedule.rows.iter().zip(&self.values.times) {
            for (field, time) in [(&row.start, slot.start), (&row.stop, slot.stop)] {
                field.update(cx, |field, cx| {
                    field.settle_behind(&time.to_string(), window, cx)
                });
            }
        }
    }

    /// Drops what was typed and is wrong.
    pub(super) fn reset_times(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (row, slot) in self.schedule.rows.iter().zip(&self.values.times) {
            for (field, time) in [(&row.start, slot.start), (&row.stop, slot.stop)] {
                field.update(cx, |field, cx| {
                    field.set_text(&time.to_string(), window, cx);
                });
            }
        }
    }

    /// Reads every time that was typed and not yet looked at.
    pub(super) fn settle_times(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for ix in 0..self.schedule.rows.len() {
            self.read_time(ix, End::Start, window, cx);
            self.read_time(ix, End::Stop, window, cx);
        }
    }

    fn read_time(&mut self, ix: usize, end: End, window: &mut Window, cx: &mut Context<Self>) {
        // A field may be left because its row is gone.
        let Some(row) = self.schedule.rows.get(ix) else {
            return;
        };
        let field = row.field(end).clone();
        if !field.read(cx).is_edited(cx) {
            return;
        }
        let Some(time) = Time::parse(field.read(cx).text(cx)) else {
            field.update(cx, |field, cx| field.set_error(NOT_A_TIME, cx));
            return;
        };
        // As the app writes it: "7" is "07:00".
        field.update(cx, |field, cx| {
            field.set_text(&time.to_string(), window, cx)
        });
        self.change_time(ix, cx, |slot| match end {
            End::Start => slot.start = time,
            End::Stop => slot.stop = time,
        });
    }

    fn change_time(&mut self, ix: usize, cx: &mut Context<Self>, change: impl FnOnce(&mut Slot)) {
        let mut times = self.wanted().times.clone();
        if let Some(slot) = times.get_mut(ix) {
            change(slot);
            self.change(Change::Times(times), cx);
        }
    }

    fn add_time(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_times(window, cx);
        let mut times = self.wanted().times.clone();
        times.push(Slot::NEW);
        // On with the new row, which is where Tab would have to go back to.
        let to_row = |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if let Some(row) = view.schedule.rows.last() {
                window.focus(&row.days.focus_handle(cx));
            }
        };
        self.change_then(Change::Times(times), to_row, cx);
    }

    fn remove_time(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.settle_times(window, cx);
        let mut times = self.wanted().times.clone();
        if ix >= times.len() {
            return;
        }
        times.remove(ix);
        let to_next = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            view.reset_times(window, cx);
            // The button that was pressed belongs to the next row now, or is
            // gone.
            let rows = &view.schedule.rows;
            let next = rows.get(ix).or(rows.last()).map(|row| &row.remove);
            window.focus(next.unwrap_or(&view.schedule.add));
        };
        self.change_then(Change::Times(times), to_next, cx);
    }

    // ---- drawing ----------------------------------------------------------------

    pub(super) fn times_table(
        &mut self,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let on = self.values.scheduled;
        let gap = column_gap(window);
        let mut lines = Vec::new();
        if !self.schedule.rows.is_empty() {
            lines.push(header(gap, on, t).into_any_element());
        } else if on {
            lines.push(
                div()
                    .debug_selector(|| "no times".into())
                    .text(TEXT_MD)
                    .text_color(t.text_tertiary)
                    .child(NO_TIMES)
                    .into_any_element(),
            );
        }
        for ix in 0..self.schedule.rows.len() {
            let row = self.time_row(ix, gap, t, cx);
            let row = self.reveal.part((Row::Times, ix), row, window, cx);
            lines.push(row.into_any_element());
        }
        let refusal = self.refusal(Row::Times);
        let add = div().flex().child(
            Button::new("add time", "Add time")
                .disabled(!on)
                .focus_handle(&self.schedule.add)
                .on_press(cx.listener(|view, _, window, cx| view.add_time(window, cx))),
        );
        let add = self
            .reveal
            .part((Row::Times, usize::MAX), add, window, cx)
            .debug_selector(|| "add time".into());
        div()
            .flex()
            .flex_col()
            .children(lines)
            .children(refusal.map(|text| note(text, t.state_failed)))
            .children(self.clash_note().map(|text| note(text, t.text_secondary)))
            .child(add.mt(px(SP_12)))
            .child(
                div()
                    .mt(px(SP_12))
                    .max_w(px(SETTINGS_HELP_W))
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .child(HELP),
            )
    }

    /// What there is to know when two rows want different things at the same
    /// time. It is no mistake: a rule for the evenings can have an exception
    /// above it.
    pub(super) fn clash_note(&self) -> Option<SharedString> {
        let (a, b) = clash(&self.values.times).filter(|_| self.values.scheduled)?;
        let (a, b) = (a + 1, b + 1);
        Some(format!("Rows {a} and {b} overlap. Where they do, row {a} counts.").into())
    }

    #[cfg(test)]
    pub(super) fn has_open_days(&self, ix: usize, cx: &App) -> bool {
        self.schedule.rows[ix].days.read(cx).is_open()
    }

    #[cfg(test)]
    pub(super) fn time_errors(&self, cx: &App) -> Vec<SharedString> {
        let fields = self
            .schedule
            .rows
            .iter()
            .flat_map(|row| [&row.start, &row.stop]);
        let errors = fields.filter_map(|field| field.read(cx).error().cloned());
        errors.collect()
    }

    #[cfg(test)]
    pub(super) fn start_field(&self, ix: usize) -> &Entity<Field> {
        &self.schedule.rows[ix].start
    }

    /// The controls of one time, and under them what is wrong with it.
    fn time_row(&self, ix: usize, gap: f32, t: &Theme, cx: &mut Context<Self>) -> Div {
        let on = self.values.scheduled;
        let row = &self.schedule.rows[ix];
        let error = [&row.start, &row.stop]
            .into_iter()
            .find_map(|field| field.read(cx).error().cloned());
        let controls = columns(
            gap,
            row.days.clone(),
            row.start.clone(),
            row.stop.clone(),
            row.limit.clone(),
        )
        .h(px(PRESET_ROW_H))
        .child(
            div()
                .debug_selector(move || format!("remove {ix}"))
                .flex_none()
                .child(
                    IconButton::new(("remove", ix), "close", "Remove")
                        .small()
                        .disabled(!on)
                        .focus_handle(&row.remove)
                        .on_press(cx.listener(move |view, _, window, cx| {
                            view.remove_time(ix, window, cx);
                        })),
                ),
        );
        div()
            .flex()
            .flex_col()
            .child(controls)
            .children(error.map(|error| {
                note(error, t.state_failed)
                    // Under the time it is about, and level with the first.
                    .mt_0()
                    .pb(px(SP_8))
                    .pl(px(SCHED_COL_DAYS + gap))
            }))
    }
}

/// The columns of the table, for its header and its rows. Where there is less
/// room than they take, the speed limit gives it: it has some to spare.
fn columns(
    gap: f32,
    days: impl IntoElement,
    start: impl IntoElement,
    stop: impl IntoElement,
    limit: impl IntoElement,
) -> Div {
    let column = |width: f32| div().flex_none().w(px(width));
    div()
        .flex()
        .items_center()
        .gap(px(gap))
        .child(column(SCHED_COL_DAYS).child(days))
        .child(column(TIME_FIELD_W).child(start))
        .child(column(TIME_FIELD_W).child(stop))
        .child(div().w(px(SCHED_COL_LIMIT)).min_w_0().child(limit))
}

fn header(gap: f32, on: bool, t: &Theme) -> Div {
    let ink = if on { t.text_tertiary } else { t.text_disabled };
    columns(gap, "Days", "Start", "Stop", "Speed limit")
        .h(px(TABLE_HEADER_H))
        .text(TEXT_SM)
        .text_color(ink)
        // In place of the button at the end of each row.
        .child(div().flex_none().size(px(CONTROL_SM)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_of_the_days_sets_and_ticks_them() {
        // Every day, Weekdays, Weekends, the line, Monday, Tuesday, ...
        let after = |days, ix| choose_days(days, ix).summary();
        assert_eq!(after(Days::of([2]), 1), "Mon–Fri");
        assert_eq!(after(Days::WEEKDAYS, 4), "Tue–Fri");
        assert_eq!(after(Days::WEEKENDS, 10), "Sat");
        assert_eq!(after(Days::WEEKENDS, 0), "Every day");
        let lines = day_lines(Days::WEEKENDS);
        assert_eq!(lines.len(), 11);
        let ticked: Vec<_> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| matches!(line, Line::Item { ticked: true, .. }))
            .map(|(ix, _)| ix)
            .collect();
        assert_eq!(ticked, [2, 9, 10]);
    }
}
