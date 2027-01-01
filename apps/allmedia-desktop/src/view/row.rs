//! One download: a 52 px row of two lines, the line that is alive above
//! the line that is a record.

use std::time::{Duration, Instant};

use allmedia_core::{JobId, JobRange};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Hsla, Modifiers, MouseButton, MouseDownEvent,
    Pixels, Point, Stateful, Window, canvas, div, prelude::*, px,
};

use super::{
    MainView,
    failures::Said,
    keys,
    model::{Action, Bar, Columns, Row, SEPARATOR, Tone},
    words::key,
};
use crate::{
    format::Day,
    settings, settings_window,
    sheet::left_out,
    theme::{
        self, BORDER, COL_ACTIONS_W, COL_RATE_W, CONTROL_MD, FeaturesExt, KeyboardNav, MARKER,
        NAME_MIN_W, OneLine, ROW_H, Ring, SLOT, SP_2, SP_4, SP_6, SP_8, SP_12, SP_16, TEXT_MD,
        TEXT_MD_STRONG, TEXT_SM, TEXT_SM_STRONG, TextExt, Theme,
    },
    ui::{self, BarFill, BarRange, Button, ButtonSize, IconButton, Stage, TooltipExt, Work},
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
        #[cfg(test)]
        self.rows_drawn.set(self.rows_drawn.get() + 1);
        let row = &self.list.rows()[ix];
        let id = row.job.id;
        let columns = self.columns;
        let in_front = window.is_window_active();
        let standing = match (self.selection.contains(id), in_front) {
            (false, _) => Standing::Plain,
            (true, true) => Standing::Selected,
            (true, false) => Standing::SelectedBehind,
        };
        // The keyboard is on this row, or on a button of it.
        let has_keys =
            self.selection.cursor() == Some(id) && self.list_focus.contains_focused(window, cx);
        let has_ring = in_front
            && has_keys
            && cx.global::<KeyboardNav>().0
            && self.list_focus.is_focused(window);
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
            .on_click(cx.listener(move |this, click, window, cx| {
                this.click_row(id, click, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, press: &MouseDownEvent, window, cx| {
                    this.open_menu_at(id, press.position, window, cx);
                }),
            )
            // The other way to ask for a menu on a Mac. Nothing under the
            // pointer is pressed by it.
            .capture_any_mouse_down(
                cx.listener(move |this, press: &MouseDownEvent, window, cx| {
                    if press.button == MouseButton::Left && asks_for_menu(press.modifiers) {
                        cx.stop_propagation();
                        this.open_menu_at(id, press.position, window, cx);
                    }
                }),
            )
            .debug_selector(|| format!("row {}", row.job.name))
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
            .child(self.slot(row, t, cx))
            .child(self.name_column(row, t));
        // Buttons show under the pointer, on a selected row and with the
        // keyboard.
        let shows = standing != Standing::Plain || has_keys;
        // A press leaves the focus with the list, whose keys do the same.
        let buttons = || {
            div()
                .key_context(keys::ROW_BUTTONS)
                .capture_any_mouse_down(cx.listener(|this, _, window, _| {
                    window.focus(&this.list_focus);
                    window.prevent_default();
                }))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(SP_4))
        };
        let ring = has_ring.then(|| {
            theme::focus_ring(Ring::Inside, 0., cx)
                .debug_selector(|| format!("ring {}", row.job.name))
        });

        // The track is drawn to stand out from the row it is on.
        let on_row = Theme {
            seg_empty: match standing {
                Standing::Selected => t.seg_empty_selected,
                Standing::Plain | Standing::SelectedBehind => t.seg_empty,
            },
            ..*t
        };
        // One that waits for a disk, the network or ffmpeg has no speed. So
        // its button, which is always there, takes that room.
        if row.state().needs_action() {
            let group = buttons();
            let more = self.more_button(row, has_keys, cx);
            let more = if columns.has_actions() {
                on_hover_unless(shows, div().size(px(CONTROL_MD))).child(more)
            } else {
                // Over the end of the bar, on a patch of the row's colour.
                let patch = div().absolute().right_full().top_0().bottom_0();
                let beside = div().flex().items_center().size_full().px(px(SP_4));
                on_hover_unless(shows, patch.bg(t.bg_sheet))
                    .child(on_patch(beside, standing, t).child(more))
            };
            let buttons = group
                .relative()
                .child(more)
                .child(self.last_button(row, has_keys, cx));
            let place = div()
                .flex()
                .flex_none()
                .justify_end()
                .w(px(columns.rate_and_actions_width()))
                .ml(px(SP_16))
                .child(buttons);
            return base
                .child(progress_column(row, columns, &self.stage, &on_row))
                .child(place)
                .children(ring)
                .into_any_element();
        }

        // A download that failed, or waits for its quality, has nothing to
        // show under Progress and Speed. So its text takes that room, and its
        // button is always there.
        if !row.is_more_last() {
            let buttons = buttons()
                .ml(px(SP_16))
                // More's place is kept, so nothing moves when the pointer
                // arrives.
                .child(
                    on_hover_unless(shows, div().size(px(CONTROL_MD)))
                        .child(self.more_button(row, has_keys, cx)),
                )
                .child(self.last_button(row, has_keys, cx));
            return base.child(buttons).children(ring).into_any_element();
        }

        let buttons = buttons()
            .children(row.action().map(|action| action_button(id, action, cx)))
            .child(self.more_button(row, has_keys, cx));
        base.child(progress_column(row, columns, &self.stage, &on_row))
            .child(rate_column(row, self.today, t))
            .map(|base| {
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
                    // the row's own colour. It covers the whole last column:
                    // a time that is half behind it reads as another time.
                    let patch = div()
                        .debug_selector(|| format!("patch {}", row.job.name))
                        .absolute()
                        .top_0()
                        .right_0()
                        .bottom(px(BORDER))
                        .w(px(SP_8 + COL_RATE_W + SP_16))
                        .bg(t.bg_sheet);
                    let buttons = buttons.size_full().justify_end().pr(px(SP_16));
                    let buttons = on_patch(buttons, standing, t);
                    base.child(on_hover_unless(shows, patch).child(buttons))
                }
            })
            .children(ring)
            .into_any_element()
    }

    /// A click selects the row, the platform's modifier adds it or takes it
    /// out, Shift selects up to it. A second click opens a finished file, or
    /// the sheet of a download that waits for its quality. Of any other it
    /// shows the details, or hides them.
    fn click_row(
        &mut self,
        id: JobId,
        click: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = click.modifiers();
        if modifiers.shift {
            let order = self.order();
            self.selection.select_to(id, &order);
        } else if modifiers.secondary() {
            let order = self.order();
            self.selection.toggle(id, &order);
        } else {
            self.selection.select(id);
            if click.click_count() == 2 {
                if !self.list.with_file(&[id]).is_empty() {
                    self.open(id, cx);
                } else if self.list.waits(id) {
                    self.choose_quality(&[id], window, cx);
                } else {
                    self.toggle_details(window, cx);
                }
            }
        }
        cx.notify();
    }

    /// Retry, "Settings…" while the download needs ffmpeg and there is none,
    /// "Import cookies…" while it needs a login and there is no new one, "Get
    /// a fresh link" while its page can be opened for one,
    /// "Choose…" while it waits for its quality or its files, or "Show it" if
    /// its torrent is in another row.
    fn last_button(&self, row: &Row, has_keys: bool, cx: &mut Context<Self>) -> Div {
        let id = row.job.id;
        let same = row.job.details.same_as;
        let same = same.filter(|_| row.has_failed());
        let same = same.filter(|same| self.list.get(*same).is_some());
        let (name, button) = match row.action() {
            _ if same.is_some() => ("show", Button::new("show", "Show it")),
            Some(Action::Choose) => {
                let button = Button::new("choose", "Choose…");
                ("choose", button.busy(self.choosing.is_reading(id)))
            }
            Some(Action::Settings) if !self.has_ffmpeg => {
                let settings = Button::new("needs-ffmpeg", "Settings…");
                ("settings", settings)
            }
            Some(Action::ImportCookies) if !row.has_new_login(&self.surroundings()) => {
                ("cookies", Button::new("cookies", "Import cookies…"))
            }
            Some(Action::FreshLink) => ("link", Button::new("link", "Get a fresh link")),
            _ => ("retry", Button::new("retry", "Retry")),
        };
        let button = button
            .size(ButtonSize::Small)
            .tab_stop(has_keys)
            .on_press(cx.listener(move |this, click: &ClickEvent, window, cx| {
                cx.stop_propagation();
                if click.is_keyboard() {
                    window.focus(&this.list_focus);
                }
                if let Some(same) = same {
                    return this.show_row(same, window, cx);
                }
                match name {
                    "choose" => return this.choose_quality(&[id], window, cx),
                    "cookies" => return this.import_cookies(&[id], window, cx),
                    // One page for a double click.
                    "link" if click.click_count() < 2 => return this.get_fresh_link(&[id], cx),
                    "link" => return,
                    "settings" => {
                        return settings_window::open(Some(settings::Row::Ffmpeg), cx);
                    }
                    _ => {}
                }
                if !click.is_keyboard() {
                    this.presses.note_retry(Press::now(id, click));
                }
                this.toggle(id, cx);
            }));
        div()
            .debug_selector(|| format!("{name} {}", row.job.name))
            .child(button)
    }

    /// Opens the row menu. Tab stops at it on the row the keyboard is on.
    fn more_button(&self, row: &Row, has_keys: bool, cx: &mut Context<Self>) -> Div {
        let (id, places) = (row.job.id, self.more_places.clone());
        div()
            .relative()
            .debug_selector(|| format!("more {}", row.job.name))
            .child(
                canvas(
                    move |bounds, _, _| {
                        places.borrow_mut().insert(id, bounds);
                    },
                    |_, (), _, _| (),
                )
                .absolute()
                .inset_0(),
            )
            .child(
                IconButton::new("more", "more", "More")
                    .shortcut(key::ROW_MENU)
                    .tab_stop(has_keys)
                    .on_press(cx.listener(move |this, click: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.press_more(id, click, window, cx);
                    })),
            )
    }

    /// Opens the row menu, unless the press was one more of Retry: the row's
    /// last button is More as soon as the row is tried again.
    fn press_more(
        &mut self,
        id: JobId,
        click: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.list.get(id) else {
            return;
        };
        if click.is_keyboard() || self.presses.opens(row, Press::now(id, click)) {
            self.open_menu_of(id, window, cx);
        }
    }

    /// Pauses the download, unless the press was one more of Retry.
    fn press_pause(&mut self, id: JobId, click: &ClickEvent, cx: &mut Context<Self>) {
        let Some(row) = self.list.get(id) else {
            return;
        };
        if self.presses.pauses(row, Press::now(id, click)) {
            self.toggle(id, cx);
        }
    }

    /// Takes the row off the list, if the press was meant for that.
    fn press_remove(
        &mut self,
        id: JobId,
        click: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.list.get(id) else {
            return;
        };
        if self.presses.removes(row, Press::now(id, click)) {
            self.ask_to_remove(&[id], window, cx);
        }
    }

    /// The picture slot. Without a picture it holds the bare type glyph at
    /// its left edge and keeps its width, so names line up.
    fn slot(&self, row: &Row, t: &Theme, cx: &App) -> Div {
        let file = row.picture();
        let image = file.and_then(|file| self.pictures.read(cx).get(file));
        let part = match image {
            Some(image) => ui::picture(image, SLOT).into_any_element(),
            None => {
                let kind = row.kind();
                ui::icon(kind.icon(), kind.color(t)).into_any_element()
            }
        };
        let name = if image.is_some() { "picture" } else { "glyph" };
        div()
            .debug_selector(|| format!("{name} {}", row.job.name))
            .flex()
            .flex_none()
            .items_center()
            .w(px(SLOT.0))
            .h(px(SLOT.1))
            .mr(px(SP_12))
            .child(part)
    }

    fn name_column(&self, row: &Row, t: &Theme) -> Div {
        let state = row.state();
        let color = tone_color(state.tone(), t);
        let mark = if state.is_busy() {
            self.stage.spinner(color).into_any_element()
        } else {
            ui::mark(state.mark(), color).into_any_element()
        };
        let around = self.surroundings();
        let failure = row.failure(&around);
        let whole = failure.as_ref().map(Said::whole);
        // The facts have a tooltip when they are cut. A failure always has
        // one, on all of the line: also where only a hint of it stands there.
        let facts = match row.hint(&around).map(Said::Text).or(failure) {
            Some(said) => Some(said_line(said)),
            None => facts_line(row),
        };
        let facts = facts.map(|facts| {
            facts
                .flex_1()
                .min_w_0()
                .text(TEXT_SM)
                .text_color(t.text_secondary)
        });
        two_lines()
            .flex_1()
            .min_w(px(NAME_MIN_W))
            .child(
                ui::cut_text("name", row.name().into_owned(), 1)
                    .text(TEXT_MD_STRONG)
                    .features(theme::features_name())
                    .text_color(t.text_primary),
            )
            .child(
                div()
                    .id("state")
                    .flex()
                    .items_center()
                    .h(px(TEXT_SM.line))
                    .child(mark)
                    .child(
                        div()
                            .debug_selector(|| format!("word {}", row.job.name))
                            .flex_none()
                            .ml(px(SP_6))
                            .text(TEXT_SM_STRONG)
                            .text_color(color)
                            .child(state.word()),
                    )
                    .children(facts)
                    .when_some(whole, |line, whole| {
                        line.tip_in(theme::features_name(), whole)
                    }),
            )
    }
}

/// What is known of a download that has not failed, after the state. Nothing
/// if there is nothing to say.
fn facts_line(row: &Row) -> Option<Stateful<Div>> {
    let facts = all_facts(row);
    let whole = format!("{SEPARATOR}{}", facts.join(SEPARATOR));
    let left_out = facts.last()?.clone();
    let name = || format!("facts {}", row.job.name);
    if row.job.details.left_out.is_empty() {
        return Some(ui::cut_text("facts", whole, 1).debug_selector(name));
    }
    let line = ui::fitted_line("facts", whole.clone(), whole.clone(), move |fits| {
        facts_that_fit(&whole, &left_out, fits)
    });
    let line = div().id("facts").debug_selector(name).child(line);
    // The hyphen of "DRM-protected" (§3.2) is there for good. The one figure
    // that changes in this line, how many connections there are, seldom does.
    Some(line.features(theme::features_name()))
}

/// The facts in order. Last, what else the page had that could not be had.
pub(super) fn all_facts(row: &Row) -> Vec<String> {
    let left_out = left_out(&row.job.details.left_out);
    row.facts().into_iter().chain(left_out).collect()
}

/// All of the facts, or where there is no room for them what was left out
/// alone: that this is not all of the page matters more than its host.
fn facts_that_fit(whole: &str, left_out: &str, fits: impl Fn(&str) -> bool) -> String {
    let ends = left_out.char_indices().map(|(at, _)| at).rev();
    let cut = ends.map(|end| format!("{SEPARATOR}{}…", left_out[..end].trim_end()));
    [whole.to_owned(), format!("{SEPARATOR}{left_out}")]
        .into_iter()
        .chain(cut)
        .find(|line| fits(line))
        .unwrap_or_else(|| "…".to_owned())
}

/// What is said of a failure, after the state. It can name a file or a folder,
/// and "DRM-protected" has a hyphen as well (§3.2).
fn said_line(said: Said) -> Stateful<Div> {
    let line = div().id("failure").features(theme::features_name());
    match said {
        Said::Text(text) => line
            .debug_selector(|| format!("hint {text}"))
            .one_line()
            .child(format!("{SEPARATOR}{text}")),
        Said::Folder(said) => line.child(said.line("hint", SEPARATOR)),
    }
}

/// The row's first button. It is no stop of Tab: Space and the other keys of
/// the list do what it does.
fn action_button(id: JobId, action: Action, cx: &mut Context<MainView>) -> IconButton {
    let button = IconButton::new("action", action.icon(), action.name()).tab_stop(false);
    let button = match action {
        Action::Pause | Action::Resume => button.shortcut(key::TOGGLE),
        Action::Reveal => button.shortcut(key::REVEAL),
        Action::StartNow
        | Action::Retry
        | Action::Settings
        | Action::ImportCookies
        | Action::FreshLink
        | Action::Choose
        | Action::Cancel => button,
    };
    button.on_press(
        cx.listener(move |this: &mut MainView, click: &ClickEvent, window, cx| {
            // The row under the button is not clicked.
            cx.stop_propagation();
            match action {
                Action::Pause => this.press_pause(id, click, cx),
                Action::Resume | Action::Retry | Action::Settings => {
                    this.presses.note(Press::now(id, click));
                    this.toggle(id, cx);
                }
                Action::StartNow => {
                    this.presses.note(Press::now(id, click));
                    this.start_now(vec![id], cx);
                }
                Action::Reveal => this.reveal(id, cx),
                Action::Choose => this.choose_quality(&[id], window, cx),
                Action::ImportCookies => this.import_cookies(&[id], window, cx),
                Action::FreshLink => this.get_fresh_link(&[id], cx),
                Action::Cancel => this.press_remove(id, click, window, cx),
            }
        }),
    )
}

/// A press with Control asks for the menu on a Mac, where a mouse may have
/// one button.
fn asks_for_menu(modifiers: Modifiers) -> bool {
    cfg!(target_os = "macos") && modifiers.control
}

/// Tells whether a press on Remove or Pause was meant for it.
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
    /// It was Retry, or came after it on its spot, and the pointer has not
    /// left that spot since.
    retried: bool,
}

impl Presses {
    /// A press of a button that takes nothing away.
    fn note(&mut self, press: Press) {
        self.last = Some(press);
    }

    /// A press of Retry. Where it stands, Remove stands next.
    fn note_retry(&mut self, press: Press) {
        self.note(Press {
            retried: true,
            ..press
        });
    }

    /// The pointer is here now. Once it has left the spot of Retry, a press
    /// on that spot is one somebody came back for.
    pub(super) fn pointer_at(&mut self, position: Point<Pixels>) {
        if let Some(last) = &mut self.last {
            last.retried &= last.is_on_spot(position);
        }
    }

    /// A press of Pause. Returns whether it pauses.
    fn pauses(&mut self, row: &Row, press: Press) -> bool {
        let press = self.after_retry(press);
        self.note(press);
        !press.is_one_more_retry(row)
    }

    /// A press of More. Returns whether it opens the menu.
    fn opens(&mut self, row: &Row, press: Press) -> bool {
        self.pauses(row, press)
    }

    /// The press, with whether it comes after Retry on its spot.
    fn after_retry(&self, press: Press) -> Press {
        Press {
            retried: self.last.is_some_and(|last| press.follows_retry(last)),
            ..press
        }
    }

    /// A press of the button that takes this row away. Returns whether it
    /// was meant to.
    fn removes(&mut self, row: &Row, press: Press) -> bool {
        let press = self.after_retry(press);
        let is_meant = self.is_meant(row, press);
        // One that does nothing counts as one more of the button before: a
        // hand may go on pressing Retry.
        self.note(press);
        is_meant
    }

    fn is_meant(&self, row: &Row, press: Press) -> bool {
        if press.is_one_more_retry(row) {
            return false;
        }
        let is_new = |then: Option<Instant>| then.is_some_and(|then| press.is_soon_after(then));
        match self.last.filter(|&last| press.is_on_spot_of(last)) {
            // Meant for the button that stood here: too soon after it, or
            // while the row still changes from it. A server can take its
            // time.
            Some(last)
                if press.is_soon_after(last.at) || last.row == press.row && is_new(row.changed) =>
            {
                row.is_done()
            }
            _ => row.is_done() || !is_new(row.remove_moved),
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
            retried: false,
        }
    }

    fn is_soon_after(self, then: Instant) -> bool {
        self.at.duration_since(then) < Self::SOON
    }

    fn follows_retry(self, last: Self) -> bool {
        last.retried && last.row == self.row && self.is_on_spot_of(last)
    }

    /// Whether a hand on the spot of Retry is still pressing Retry: there
    /// is no answer yet, however long that takes, or it has only just come.
    fn is_one_more_retry(self, row: &Row) -> bool {
        let is_new = row.changed.is_some_and(|then| self.is_soon_after(then));
        self.retried && (row.is_awaiting_answer() || is_new)
    }

    fn is_on_spot_of(self, last: Self) -> bool {
        last.is_on_spot(self.position)
    }

    fn is_on_spot(self, position: Point<Pixels>) -> bool {
        let moved = position - self.position;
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

/// Has this in the colour of the row, which it covers a part of.
fn on_patch(part: Div, standing: Standing, t: &Theme) -> Div {
    let selected_hover = t.bg_selected_hover;
    match standing {
        Standing::Selected => part
            .bg(t.bg_selected)
            .group_hover(ROW, move |s| s.bg(selected_hover)),
        Standing::Plain | Standing::SelectedBehind => part.bg(t.fill_hover),
    }
}

fn two_lines() -> Div {
    div().flex().flex_col().gap(px(SP_2))
}

/// A range on disk as the bars draw it. The core does not say of a connection
/// that it tries again.
pub(super) fn bar_range(range: &JobRange) -> BarRange {
    BarRange {
        start: range.start,
        end: range.end,
        work: if range.is_writing {
            Work::Writing
        } else {
            Work::Resting
        },
    }
}

fn progress_column(row: &Row, columns: Columns, stage: &Stage, t: &Theme) -> Div {
    let bar = match row.bar() {
        Bar::None => None,
        Bar::Indeterminate => Some(ui::working_bar(stage, t).into_any_element()),
        Bar::Empty => Some(ui::segment_bar("bar", BarFill::Empty, t).into_any_element()),
        Bar::Completed => {
            Some(ui::segment_bar("bar-done", BarFill::Completed, t).into_any_element())
        }
        Bar::Range {
            fraction,
            moving,
            head,
        } => {
            let fill = BarFill::Range {
                fraction,
                live: moving,
                head,
            };
            Some(ui::segment_bar("bar", fill, t).into_any_element())
        }
        Bar::Ranges {
            ranges,
            total,
            moving,
        } => {
            let fill = BarFill::Ranges {
                ranges: ranges.iter().map(bar_range).collect(),
                total,
                live: moving,
            };
            Some(ui::segment_bar("bar", fill, t).into_any_element())
        }
    };
    let (percent, bytes) = row.progress_text();
    // Too narrow for both: the percentage stays, and a number is never cut.
    let bytes = bytes.filter(|_| columns.shows_bytes() || percent.is_none());
    two_lines()
        .debug_selector(|| format!("progress {}", row.job.name))
        .flex_none()
        .w(px(columns.progress_width()))
        .ml(px(SP_16))
        .child(
            div()
                .flex()
                .items_center()
                .h(px(TEXT_MD.line))
                .children(bar),
        )
        .child(
            div()
                .flex()
                .h(px(TEXT_SM.line))
                .whitespace_nowrap()
                .child(
                    div()
                        .debug_selector(|| format!("percent {}", row.job.name))
                        .flex_1()
                        .text(TEXT_SM_STRONG)
                        .text_color(t.text_secondary)
                        .children(percent),
                )
                .child(
                    div()
                        .debug_selector(|| format!("bytes {}", row.job.name))
                        .flex_none()
                        .text(TEXT_SM)
                        .text_color(t.text_tertiary)
                        .children(bytes),
                ),
        )
}

fn rate_column(row: &Row, today: Option<Day>, t: &Theme) -> Div {
    let (speed, time) = row.rate_text(today);
    two_lines()
        .debug_selector(|| format!("rate {}", row.job.name))
        .flex_none()
        .items_end()
        .w(px(COL_RATE_W))
        .ml(px(SP_16))
        .whitespace_nowrap()
        .child(
            div()
                .debug_selector(|| format!("speed {}", row.job.name))
                .h(px(TEXT_MD.line))
                .text(TEXT_MD_STRONG)
                .text_color(t.text_primary)
                .children(speed),
        )
        .child(
            div()
                .debug_selector(|| format!("time {}", row.job.name))
                .h(px(TEXT_SM.line))
                .text(TEXT_SM)
                .text_color(t.text_tertiary)
                .children(time),
        )
}

fn tone_color(tone: Tone, t: &Theme) -> Hsla {
    match tone {
        Tone::Downloading => t.state_downloading,
        Tone::Paused => t.state_paused,
        Tone::Queued => t.state_queued,
        Tone::Done => t.state_done,
        Tone::Failed => t.state_failed,
        Tone::Warning => t.state_warning,
    }
}

#[cfg(test)]
mod tests {
    use allmedia_core::{CoreEvent, FailureFacts, FailureKind, JobDetails, JobState, JobView};
    use gpui::point;

    use super::{
        super::{
            failures::{self, Place},
            model::{Downloads, Filter},
            needs::Room,
        },
        *,
    };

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

    #[test]
    fn the_hyphens_in_a_failure_are_no_wider_than_hyphens() {
        let facts = FailureFacts::default();
        let room = Room::told(&facts);
        let place = Place {
            folder: "~/a-b/c-d",
            is_kept: false,
            room: &room,
        };
        for (kind, is_folder) in [(FailureKind::Drm, false), (FailureKind::Disk, true)] {
            let said = failures::failure(Some(kind), &facts, "", None, place, None);
            assert_eq!(matches!(said, Said::Folder(_)), is_folder);
            let mut line = said_line(said);
            let style = line.text_style().clone().expect("a text style");
            assert_eq!(style.font_features, Some(theme::features_name()));
        }
    }

    #[test]
    fn what_was_left_out_is_said_before_the_host_where_room_is_short() {
        let whole = format!("{SEPARATOR}a.example{SEPARATOR}1 video is missing");
        for (room, said) in [
            (99, &*whole),
            (33, &whole),
            (32, " · 1 video is missing"),
            (20, " · 1 video is missi…"),
            (11, " · 1 video…"),
            (2, "…"),
        ] {
            let fits = |line: &str| line.chars().count() <= room;
            let line = facts_that_fit(&whole, "1 video is missing", fits);
            assert_eq!(line, said, "{room}");
        }
    }

    /// A press at the end of a row, where Remove and Retry are.
    fn press(row: &Row, at: Instant) -> Press {
        Press {
            row: row.job.id,
            at,
            position: point(px(1085.), px(110.)),
            retried: false,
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

    /// Retry pressed at `start`; the row waits for a server that is slow.
    fn retried(state: JobState, downloaded: u64, start: Instant) -> (Presses, Row) {
        let mut row = row(state, downloaded);
        row.remove_moved = Some(start);
        row.changed = Some(start);
        let mut presses = Presses::default();
        presses.note_retry(press(&row, start));
        (presses, row)
    }

    #[test]
    fn a_press_on_the_spot_of_retry_takes_nothing_while_there_is_no_answer() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let times = [0, 500, 1000, 1200, 1399, 2000, 3000, 60_000];
        for state in [JobState::Probing, JobState::Queued] {
            for downloaded in [0, 250] {
                // One late press.
                for ms in times {
                    let (mut presses, row) = retried(state.clone(), downloaded, start);
                    assert!(!presses.removes(&row, press(&row, at(ms))), "{ms} ms");
                }
                // The same presses, one after the other.
                let (mut presses, row) = retried(state.clone(), downloaded, start);
                for ms in times {
                    assert!(!presses.removes(&row, press(&row, at(ms))), "{ms} ms");
                }
            }
        }
    }

    #[test]
    fn a_press_on_the_spot_of_retry_does_not_pause_either() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let (mut presses, mut row) = retried(JobState::Probing, 250, start);
        for ms in [500, 1200, 3000] {
            assert!(!presses.pauses(&row, press(&row, at(ms))), "{ms} ms");
        }
        // The answer comes, and has to stand for a second.
        row.job.state = JobState::Downloading;
        row.changed = Some(at(3500));
        assert!(!presses.pauses(&row, press(&row, at(4499))));
        assert!(presses.pauses(&row, press(&row, at(4500))));
        // Without Retry before it, Pause pauses at once.
        assert!(Presses::default().pauses(&row, press(&row, at(3501))));
    }

    #[test]
    fn once_the_pointer_has_left_the_spot_of_retry_a_press_there_is_meant() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let spot = point(px(1085.), px(110.));
        let removes = |pointer: &[Point<Pixels>], ms| {
            let (mut presses, row) = retried(JobState::Probing, 250, start);
            for &position in pointer {
                presses.pointer_at(position);
            }
            presses.removes(&row, press(&row, at(ms)))
        };
        // The hand trembles.
        let near = spot + point(px(4.), px(-3.));
        assert!(!removes(&[near, spot], 2000));
        // It went to the row below and came back.
        let away = spot + point(px(0.), px(ROW_H));
        assert!(removes(&[near, away, spot], 2000));
        // That was quick: not enough time to see what Retry did.
        assert!(!removes(&[away, spot], 600));
        // Never on that spot: it was meant for Remove from the start.
        let (mut presses, row) = retried(JobState::Probing, 250, start);
        let beside = Press {
            position: spot - point(px(CONTROL_MD + SP_4), px(0.)),
            ..press(&row, at(2000))
        };
        assert!(presses.removes(&row, beside));
    }

    #[test]
    fn an_answer_to_retry_has_to_stand_for_a_second() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        // Pressed again while nothing had come, then the server answers
        // after 3 s.
        let removes = |ms| {
            let (mut presses, waiting) = retried(JobState::Probing, 250, start);
            assert!(!presses.removes(&waiting, press(&waiting, at(1200))));
            let mut answered = waiting.clone();
            answered.job.state = JobState::Downloading;
            answered.changed = Some(at(3000));
            presses.removes(&answered, press(&answered, at(ms)))
        };
        assert!(!removes(3000) && !removes(3999));
        assert!(removes(4000));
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
            for downloaded in [0, 250] {
                let mut row = row(state.clone(), downloaded);
                row.remove_moved = Some(start);
                assert!(!after(&row, 100) && !after(&row, 999));
                assert!(after(&row, 1000));
            }
        }
        // A download that has arrived stays on disk, whatever its row does.
        let mut done = row(JobState::Completed, 1000);
        done.remove_moved = Some(start);
        assert!(after(&done, 100));
    }

    #[test]
    fn a_press_on_a_row_that_slid_under_the_pointer_is_ignored() {
        // Under Active, and the first of three completes.
        let [top, middle, last] = [250; 3].map(|done| row(JobState::Downloading, done).job);
        let mut list = Downloads::default();
        list.reset(vec![last.clone(), middle.clone(), top.clone()]);
        let before = list.order(Filter::Active);
        assert_eq!(before, [top.id, middle.id, last.id]);
        list.apply(CoreEvent::Changed(JobView {
            state: JobState::Completed,
            ..top.clone()
        }));
        let after = list.order(Filter::Active);
        assert_eq!(after, [middle.id, last.id]);
        let start = Instant::now();
        list.note_moved(&before, &after, start);

        // The pointer rests where the first row was: on the second one now.
        let slid = list.get(middle.id).expect("the row");
        let removes = |mut presses: Presses, ms| {
            presses.removes(slid, press(slid, start + Duration::from_millis(ms)))
        };
        for ms in [0, 300, 999] {
            assert!(!removes(Presses::default(), ms), "{ms} ms");
            // Also when the hand pressed a button of the first row long ago.
            let mut presses = Presses::default();
            let long_ago = start.checked_sub(Duration::from_secs(5)).expect("a time");
            presses.note(Press {
                row: top.id,
                ..press(slid, long_ago)
            });
            assert!(!removes(presses, ms), "{ms} ms");
        }
        assert!(removes(Presses::default(), 1000));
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
