//! The pane itself: its height, its tabs, and what holds the keyboard.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, Div, Entity, EventEmitter, FocusHandle,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Render, ScrollHandle, Size, Stateful, Subscription, Task, UniformListScrollHandle, Window,
    canvas, div, point, prelude::*, px, relative,
};

use super::{Details, Told, parts::nothing, words};
use crate::{
    theme::{
        BORDER, CONTROL_SM, DETAILS_BREAK_FACTS, DETAILS_H, DETAILS_MIN_H, DETAILS_TAB_BAR_H,
        MARKER, MS_DONE_FADE, MS_DONE_HOLD, R_SM, Ring, SP_4, SP_12, SP_16, SP_20, SPLITTER_HIT,
        STATE_DOT, TEXT_MD, TEXT_MD_STRONG, TextExt, Theme, WINDOW_DEFAULT, focus_ring,
    },
    ui::{
        IconButton, Motion, Scrollbar, Stage, hover_label, is_keyboard_nav, shows_ring, state_dot,
    },
};

/// The part of the main column that the pane may take, so that the list keeps
/// the rest.
const LARGEST_PART: f32 = 0.5;
/// How far the scroll may be from the end and still be at it: positions are
/// rounded.
const AT_END: Pixels = px(1.);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Tab {
    #[default]
    Overview,
    Speed,
    Files,
    Peers,
    Trackers,
    Log,
}

impl Tab {
    pub(crate) const ALL: [Self; 6] = [
        Self::Overview,
        Self::Speed,
        Self::Files,
        Self::Peers,
        Self::Trackers,
        Self::Log,
    ];

    /// It also names the tab to what follows the pointer.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Speed => "Speed",
            Self::Files => "Files",
            Self::Peers => "Peers",
            Self::Trackers => "Trackers",
            Self::Log => "Log",
        }
    }
}

/// What the user wants. The pane itself has changed only its tab and its
/// height by then.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum DetailsEvent {
    TabChanged(Tab),
    Close,
    /// The folder the download is saved to.
    OpenFolder,
    CopyLink,
    /// The whole log.
    CopyLog,
    /// The file at this place of the list is to be downloaded, or is not. It
    /// changes on screen when the owner gives new data.
    TickFile {
        file: usize,
        on: bool,
    },
    /// The user has given the pane this height.
    HeightChanged(f32),
}

/// While the top edge is dragged.
struct Drag {
    /// Where the pointer took it.
    from: Pixels,
    /// The height at that moment.
    height: f32,
}

/// A button among the facts, which may be scrolled out of sight.
pub(super) struct FactButton {
    pub(super) focus: FocusHandle,
    /// Where it was drawn last.
    pub(super) place: Rc<Cell<Bounds<Pixels>>>,
}

pub(crate) struct DetailsPane {
    pub(super) details: Details,
    /// The tab the user chose last. A download that has no such tab shows its
    /// overview, and the next one that has it shows it again.
    wanted: Tab,
    /// The height the user chose. A small window shows less of it.
    height: f32,
    /// The size of the main column.
    room: Size<Pixels>,
    drag: Option<Drag>,
    /// Where the bar without a number moves, and what moves it. Both are the
    /// pane's own: it is drawn again without the rest of the window, and what
    /// moves there must not have it drawn again.
    pub(super) stage: Stage,
    motion: Entity<Motion>,
    /// While the bar says that the download has just completed.
    completing: Option<Task<()>>,

    tabs_focus: FocusHandle,
    close_focus: FocusHandle,
    pub(super) folder_button: FactButton,
    pub(super) link_button: FactButton,
    pub(super) files_focus: FocusHandle,
    /// The file that Space ticks.
    pub(super) file_row: usize,
    /// The only file that is ticked. It stays so: a download of no file is
    /// none.
    pub(super) last_ticked: Option<usize>,

    area: ScrollHandle,
    pub(super) area_bar: Entity<Scrollbar>,
    pub(super) list: UniformListScrollHandle,
    pub(super) list_bar: Entity<Scrollbar>,

    /// Where the speed graph was drawn last.
    pub(super) graph: Rc<Cell<Bounds<Pixels>>>,
    /// The sample under the pointer, in seconds ago.
    pub(super) pointed: Option<usize>,
    _focused: [Subscription; 3],
    /// How often it was drawn.
    #[cfg(test)]
    pub(crate) drawn: usize,
}

impl EventEmitter<DetailsEvent> for DetailsPane {}

/// The keyboard arriving at the files, and at each of these buttons.
fn hear_focus(
    files: &FocusHandle,
    buttons: [&FactButton; 2],
    window: &mut Window,
    cx: &mut Context<DetailsPane>,
) -> [Subscription; 3] {
    let files = cx.on_focus(files, window, |pane, _, cx| {
        // Tab brings the ring back to where it was.
        if is_keyboard_nav(cx) {
            pane.reveal_file();
            draw_again(cx);
        }
    });
    let [folder, link] = buttons.map(|button| {
        let at = button.place.clone();
        cx.on_focus(&button.focus, window, move |pane, _, cx| {
            pane.reveal(at.get(), cx);
        })
    });
    [files, folder, link]
}

impl DetailsPane {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let stop = |cx: &mut Context<Self>| cx.focus_handle().tab_stop(true);
        let files_focus = stop(cx);
        let area = ScrollHandle::new();
        let list = UniformListScrollHandle::new();
        let rows = list.0.borrow().base_handle.clone();
        let mut button = || FactButton {
            focus: stop(cx),
            place: Rc::default(),
        };
        let (folder_button, link_button) = (button(), button());
        let focused = hear_focus(&files_focus, [&folder_button, &link_button], window, cx);
        let stage = Stage::default();
        Self {
            details: Details::Nothing,
            wanted: Tab::default(),
            height: DETAILS_H,
            room: gpui::size(px(WINDOW_DEFAULT.0), px(WINDOW_DEFAULT.1)),
            drag: None,
            motion: cx.new(|_| Motion::new(stage.clone())),
            stage,
            completing: None,
            tabs_focus: stop(cx),
            close_focus: stop(cx),
            folder_button,
            link_button,
            files_focus,
            file_row: 0,
            last_ticked: None,
            area_bar: cx.new(|_| Scrollbar::new(area.clone())),
            area,
            list_bar: cx.new(|_| Scrollbar::new(rows)),
            list,
            graph: Rc::default(),
            pointed: None,
            _focused: focused,
            #[cfg(test)]
            drawn: 0,
        }
    }

    // ---- what the owner says ----------------------------------------------------

    /// It is in this window from now on.
    pub(crate) fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let buttons = [&self.folder_button, &self.link_button];
        self._focused = hear_focus(&self.files_focus, buttons, window, cx);
    }

    /// Whether what has this focus is a control of the pane that keeps it from
    /// one window to the next.
    pub(crate) fn has_stop(&self, on: &FocusHandle) -> bool {
        [
            &self.tabs_focus,
            &self.close_focus,
            &self.folder_button.focus,
            &self.link_button.focus,
            &self.files_focus,
        ]
        .contains(&on)
    }

    /// Shows this. The tab stays, if it is there.
    pub(crate) fn set(&mut self, details: Details, cx: &mut Context<Self>) {
        self.edit(|shown| *shown = details, cx);
    }

    /// Changes a part of what is shown: a sample a second, a tick.
    pub(crate) fn edit(&mut self, change: impl FnOnce(&mut Details), cx: &mut Context<Self>) {
        let before = self.details.download().map(|it| (it.id, it.state));
        let tab = self.tab();
        let at_end = self.is_at_end();
        change(&mut self.details);

        let now = self.details.download().map(|it| (it.id, it.state));
        let is_same = before.map(|(id, _)| id) == now.map(|(id, _)| id);
        if !is_same {
            self.file_row = 0;
            self.completing = None;
        }
        if !is_same || tab != self.tab() {
            self.begin_tab();
        } else if tab == Tab::Log && at_end {
            // New lines are read as they come.
            self.area.scroll_to_bottom();
        }
        let files = self.details.download().map_or(&[][..], |it| &it.files);
        let mut ticked = (0..files.len()).filter(|&ix| files[ix].ticked);
        self.last_ticked = ticked.next().filter(|_| ticked.next().is_none());
        self.file_row = self.file_row.min(files.len().saturating_sub(1));
        if let (true, Some((_, before)), Some((_, now))) = (is_same, before, now)
            && !before.is_complete()
            && now.is_complete()
        {
            self.complete(cx);
        }
        cx.notify();
    }

    /// What moves in the pane. The owner draws it over the pane, and not in
    /// it, for as long as the pane is open.
    pub(crate) fn motion(&self) -> Entity<Motion> {
        self.motion.clone()
    }

    /// What it shows.
    pub(crate) fn shown(&self) -> &Details {
        &self.details
    }

    /// The size of the main column, from the top of the window's content to
    /// the status bar. The pane takes no more than half of its height.
    pub(crate) fn set_room(&mut self, room: Size<Pixels>, cx: &mut Context<Self>) {
        if self.room != room {
            self.room = room;
            cx.notify();
        }
    }

    /// The height it has now, in the room there is.
    pub(crate) fn height(&self) -> f32 {
        fitting(self.height, self.room.height)
    }

    /// Not all of it has room side by side.
    pub(super) fn is_narrow(&self) -> bool {
        self.room.width < px(DETAILS_BREAK_FACTS)
    }

    /// The tab that is shown.
    pub(crate) fn tab(&self) -> Tab {
        if self.details.tabs().contains(&self.wanted) {
            self.wanted
        } else {
            Tab::Overview
        }
    }

    pub(crate) fn show_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        let before = self.tab();
        self.wanted = tab;
        if self.tab() != before {
            self.begin_tab();
        }
        cx.notify();
    }

    // ---- tabs -------------------------------------------------------------------

    /// The user has chosen a tab.
    fn choose(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab() != tab {
            self.show_tab(tab, cx);
            cx.emit(DetailsEvent::TabChanged(tab));
        }
    }

    /// Each tab begins at its start, and the log at its end.
    fn begin_tab(&mut self) {
        self.pointed = None;
        self.area.set_offset(point(px(0.), px(0.)));
        let rows = self.list.0.borrow().base_handle.clone();
        rows.set_offset(point(px(0.), px(0.)));
        if self.tab() == Tab::Log {
            self.area.scroll_to_bottom();
        }
    }

    pub(super) fn is_at_end(&self) -> bool {
        -self.area.offset().y >= self.area.max_offset().height - AT_END
    }

    /// Scrolls the facts as far as it takes to see what Tab has gone to, with
    /// its ring and the space around it.
    fn reveal(&self, place: Bounds<Pixels>, cx: &mut Context<Self>) {
        if !is_keyboard_nav(cx) {
            return;
        }
        let view = self.area.bounds();
        let (over, under) = (
            view.top() + px(SP_12) - place.top(),
            place.bottom() + px(SP_12) - view.bottom(),
        );
        let mut offset = self.area.offset();
        if over > px(0.) {
            offset.y = (offset.y + over).min(px(0.));
        } else if under > px(0.) {
            offset.y -= under;
        }
        self.area.set_offset(offset);
        draw_again(cx);
    }

    fn tab_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        if stroke.modifiers.modified() {
            return;
        }
        let tabs = self.details.tabs();
        let now = tabs.iter().position(|&tab| tab == self.tab()).unwrap_or(0);
        let last = tabs.len() - 1;
        let next = match stroke.key.as_str() {
            "left" => now.saturating_sub(1),
            "right" => (now + 1).min(last),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        cx.stop_propagation();
        self.choose(tabs[next], cx);
    }

    fn render_tabs(&self, t: &Theme, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let current = self.tab();
        let has_ring = shows_ring(&self.tabs_focus, window, cx);
        let has_error = self.details.has_error();
        let tabs = self.details.tabs().into_iter().map(|tab| {
            let is_current = tab == current;
            // As wide as its word is when it is the current one, so that the
            // others stay where they are.
            let widest = div().invisible().text(TEXT_MD_STRONG).child(tab.name());
            let word = if is_current {
                div()
                    .text(TEXT_MD_STRONG)
                    .text_color(t.text_primary)
                    .child(tab.name())
            } else {
                let over = t.text_primary;
                hover_label(tab.name(), tab.name().into(), move |word| {
                    word.text_color(over)
                })
                .text(TEXT_MD)
                .text_color(t.text_secondary)
            };
            div()
                .id(tab.name())
                .group(tab.name())
                .debug_selector(move || format!("tab {}", tab.name()))
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .h_full()
                // The space between two words belongs to both.
                .px(px(SP_20 / 2.))
                .on_click(cx.listener(move |pane, _, _, cx| pane.choose(tab, cx)))
                .child(
                    div()
                        .relative()
                        .child(widest)
                        .child(word.absolute().top_0().left_0())
                        .when(tab == Tab::Log && has_error, |word| {
                            // In the space between two words, which stay
                            // where they are, and clear of the ring.
                            let dot = state_dot(t.state_failed).absolute();
                            let dot = dot.debug_selector(|| "error dot".into());
                            word.child(
                                dot.left(relative(1.))
                                    .ml(px(SP_4))
                                    .top(px((TEXT_MD.line - STATE_DOT) / 2.)),
                            )
                        })
                        .when(is_current && has_ring, |word| {
                            let ring = focus_ring(Ring::Outside, R_SM, cx);
                            word.child(ring.debug_selector(|| "ring tab".into()))
                        }),
                )
                .when(is_current, |place| {
                    place.child(
                        div()
                            .absolute()
                            .left(px(SP_20 / 2.))
                            .right(px(SP_20 / 2.))
                            .bottom_0()
                            .h(px(MARKER))
                            .bg(t.accent),
                    )
                })
        });
        div()
            .id("tabs")
            .track_focus(&self.tabs_focus)
            .on_key_down(cx.listener(Self::tab_key))
            .relative()
            .flex()
            .flex_none()
            .h(px(DETAILS_TAB_BAR_H))
            .pl(px(SP_16 - SP_20 / 2.))
            // Not a border, which would be drawn over the line of the tab.
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(BORDER))
                    .bg(t.border_hairline),
            )
            .children(tabs)
    }

    /// In the bar of the tabs, but drawn last: Tab gets to it last.
    fn render_close(&self, cx: &Context<Self>) -> Div {
        div()
            .absolute()
            .top(px((DETAILS_TAB_BAR_H - BORDER - CONTROL_SM) / 2.))
            .right(px(SP_12))
            .child(
                IconButton::new("close details", "close", "Close")
                    .small()
                    .focus_handle(&self.close_focus)
                    .on_press(cx.listener(|_, _, _, cx| cx.emit(DetailsEvent::Close))),
            )
    }

    fn render_tab(&self, t: &Theme, cx: &Context<Self>) -> AnyElement {
        let Some(download) = self.details.download() else {
            return self.render_overview(t, cx);
        };
        let tab = self.tab();
        if matches!(tab, Tab::Peers | Tab::Trackers)
            && let Some(torrent) = &download.torrent
        {
            match torrent.told {
                Told::All => {}
                Told::NotYet => return div().into_any_element(),
                Told::NoDetails => return nothing(words::NO_DETAILS, t).into_any_element(),
            }
        }
        match (tab, &download.torrent) {
            (Tab::Speed, _) => self.render_speed(&download.speeds, t, cx),
            (Tab::Files, _) => self.render_files(&download.files, t, cx),
            (Tab::Log, _) => self.render_log(&download.log, t, cx),
            (Tab::Peers, Some(torrent)) => self.render_peers(&torrent.peers, t, cx),
            (Tab::Trackers, Some(torrent)) => self.render_trackers(torrent, t, cx),
            (Tab::Overview | Tab::Peers | Tab::Trackers, _) => self.render_overview(t, cx),
        }
    }

    /// The place of a tab that scrolls. Its scrollbar goes beside it.
    pub(super) fn scrolling(&self) -> Stateful<Div> {
        let bar = self.area_bar.clone();
        div()
            .id("area")
            .debug_selector(|| "area".into())
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.area)
            .on_scroll_wheel(move |_, _, cx| bar.update(cx, |bar, cx| bar.show(cx)))
    }

    // ---- the bar of a download that has completed -------------------------------

    fn complete(&mut self, cx: &mut Context<Self>) {
        self.completing = Some(cx.spawn(async move |pane, cx| {
            let shown = Duration::from_millis(MS_DONE_HOLD + MS_DONE_FADE);
            cx.background_executor().timer(shown).await;
            // The pane may be gone by now.
            let _ = pane.update(cx, |pane, cx| {
                pane.completing = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn is_completing(&self) -> bool {
        self.completing.is_some()
    }

    // ---- height -----------------------------------------------------------------

    /// The top edge, by which the pane is made higher or lower.
    fn render_edge(&self, cx: &Context<Self>) -> Div {
        let pane = cx.entity();
        div()
            .absolute()
            // Around the line, which is the border over what is inside.
            .top(px(-BORDER - (SPLITTER_HIT - BORDER) / 2.))
            .left_0()
            .right_0()
            .h(px(SPLITTER_HIT))
            .debug_selector(|| "edge".into())
            .cursor(CursorStyle::ResizeRow)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|pane, event: &MouseDownEvent, window, cx| {
                    // The press is not for the row behind, and takes no focus
                    // away.
                    cx.stop_propagation();
                    window.prevent_default();
                    pane.drag = Some(Drag {
                        from: event.position.y,
                        height: pane.height(),
                    });
                    cx.notify();
                }),
            )
            // The pointer leaves the edge while it drags.
            .when(self.drag.is_some(), |edge| {
                edge.child(
                    canvas(
                        |_, _, _| (),
                        move |_, (), window, _| {
                            window.set_window_cursor_style(CursorStyle::ResizeRow);
                            let dragged = pane.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, _, _, cx| {
                                dragged.update(cx, |pane, cx| {
                                    if event.pressed_button == Some(MouseButton::Left) {
                                        pane.drag_to(event.position.y, cx);
                                    } else {
                                        // Let go outside the window.
                                        pane.let_go(cx);
                                    }
                                });
                            });
                            window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                                pane.update(cx, |pane, cx| pane.let_go(cx));
                            });
                        },
                    )
                    .absolute(),
                )
            })
    }

    fn drag_to(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else {
            return;
        };
        let height = drag.height + f32::from(drag.from - y);
        let height = fitting(height.round(), self.room.height);
        if height != self.height() {
            self.height = height;
            cx.notify();
        }
    }

    fn let_go(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if self.height() != drag.height {
            cx.emit(DetailsEvent::HeightChanged(self.height()));
        }
        cx.notify();
    }
}

/// For what listens to the focus: that is told while the window is drawn, when
/// gpui takes no notice of a change.
fn draw_again(cx: &mut Context<DetailsPane>) {
    let pane = cx.weak_entity();
    cx.defer(move |cx| {
        let _ = pane.update(cx, |_, cx| cx.notify());
    });
}

/// A height within what the pane may have in a column as high as `room`.
fn fitting(height: f32, room: Pixels) -> f32 {
    let most = (f32::from(room) * LARGEST_PART).floor();
    height.min(most).max(DETAILS_MIN_H)
}

impl Render for DetailsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.drawn += 1;
        }
        let t = Theme::of(cx as &App);
        div()
            .debug_selector(|| "details".into())
            .child(self.stage.begin())
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .h(px(self.height()))
            .bg(t.bg_sheet)
            .border_t(px(BORDER))
            .border_color(t.border_hairline)
            .child(self.render_tabs(&t, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_tab(&t, cx)),
            )
            .child(self.render_close(cx))
            .child(self.render_edge(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_height_leaves_the_list_its_room() {
        assert_eq!(fitting(220., px(692.)), 220.);
        assert_eq!(fitting(900., px(692.)), 346.);
        assert_eq!(fitting(20., px(692.)), DETAILS_MIN_H);
        // In a window that is too low the pane keeps the least it can be
        // used with.
        assert_eq!(fitting(220., px(300.)), DETAILS_MIN_H);
    }
}
