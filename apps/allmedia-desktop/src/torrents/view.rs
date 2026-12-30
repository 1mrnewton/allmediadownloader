//! The sheet on screen: a header and a footer that stay, and between them a
//! body that scrolls. The frame is that of the format sheet (§5.10).

use std::{
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use gpui::{
    Animation, AnimationExt, AnyElement, App, AvailableSpace, ClickEvent, Context, DismissEvent,
    Div, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent, Pixels, Render,
    ScrollHandle, SharedString, Stateful, Window, div, ease_out_quint, point, prelude::*, px,
    quadratic, size,
};

use super::{
    names,
    offer::{DiskSpace, Options, Torrent},
    parts::{self, Place},
    tree::{Kind, Tree},
    words,
};
use crate::{
    format,
    theme::{
        BORDER, BUTTON_MIN_W, BUTTON_PRIMARY_MIN_W, CHECKBOX, CONTROL_LG, CONTROL_SM,
        FILE_COL_SIZE, FeaturesExt, ICON, MS_PANEL_IN, MS_PANEL_OUT, NAME_MIN_W, PANEL_RISE, R_LG,
        ReduceMotion, SHEET_TOP, SHEET_W, SHEET_WINDOW_MARGIN, SP_8, SP_12, SP_16, TABLE_ROW_H,
        TEXT_MD, TEXT_MD_STRONG, TEXT_SM, TREE_INDENT, TextExt, Theme, features_data,
        features_name,
    },
    ui::{
        Button, ButtonKind, ButtonSize, Checkbox, DIALOG, FocusBack, Scrollbar, check_box,
        closing_cover, cut_text, cycle_focus, fade_out, focus_keeper, icon, message, panel,
        path_line, row, rows, section, shows_ring, tab_direction,
    },
};

const TITLE_LINES: usize = 2;

/// The last level that is indented further than the one before. A torrent can
/// nest its folders without end, and the name keeps its least width.
const DEEPEST: usize = {
    let sheet = SHEET_W - 2. * (BORDER + SP_16 + SP_8);
    let beside = CONTROL_SM + CHECKBOX + SP_8 + ICON + SP_8 + SP_12 + FILE_COL_SIZE;
    ((sheet - beside - NAME_MIN_W) / TREE_INDENT) as usize
};

/// A sheet can open by itself. Until somebody has had the time to see it, what
/// they press was meant for what stood there before: the second half of a
/// double click comes no later. The format sheet does the same.
const UNSEEN: Duration = Duration::from_millis(500);

/// What the user did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TorrentEvent {
    /// The sheet stays, with its button busy, until it is closed or told
    /// what went wrong.
    Download {
        /// The places of the ticked files in [`Torrent::files`], in order.
        files: Vec<usize>,
        folder: PathBuf,
        /// From start to end.
        in_order: bool,
    },
    /// The torrent is in the list already and its row is to be selected. The
    /// sheet stays until it is closed.
    ShowIt,
    /// The sheet is closing by itself.
    Cancel,
    ChangeFolder,
}

/// What is wrong while the sheet is open (§5.10.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    /// The ticked files do not fit. Shown while as much is ticked as now, even
    /// if that is less than is free (others may want the same space), and while
    /// more is ticked than is free. The sheet says the same by itself when it
    /// knows of too little space, so this is for an answer to Download.
    NoSpace(DiskSpace),
    AlreadyListed,
}

/// A row of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    All,
    Node(usize),
}

pub(crate) struct TorrentSheet {
    title: SharedString,
    facts: String,
    tree: Tree,
    /// The row the keyboard is on.
    cursor: Row,
    in_order: bool,
    folder: PathBuf,
    /// What is known of the disk of that folder.
    space: Option<DiskSpace>,
    /// What the window has said last.
    message: Option<Message>,
    /// How much was ticked then. If it did not fit, neither does more.
    ticked_then: u64,
    busy: bool,
    closing: bool,
    /// When it came up.
    since: Instant,

    /// Holds the focus of everything in the sheet.
    panel: FocusHandle,
    /// All the rows: one tab stop.
    list: FocusHandle,
    order: FocusHandle,
    cancel: FocusHandle,
    /// What had the focus before the sheet took it.
    back: FocusBack,

    scroll: ScrollHandle,
    scrollbar: Entity<Scrollbar>,
    list_at: Place,
    order_at: Place,
    /// The height that the message took in the last frame.
    message_h: Pixels,
    /// What has the focus is brought into sight before the next layout.
    to_reveal: bool,
}

impl EventEmitter<TorrentEvent> for TorrentSheet {}
/// The sheet has faded out and is to be dropped.
impl EventEmitter<DismissEvent> for TorrentSheet {}

impl Focusable for TorrentSheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.panel.clone()
    }
}

impl TorrentSheet {
    /// A sheet that takes the focus. The window draws it as the last child of
    /// its root, which it covers, and drops it on [`DismissEvent`].
    pub(crate) fn new(
        torrent: &Torrent,
        options: Options,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The window that is not the active one draws no ring.
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        // The view that opened it may be dropped, and the sheet with it.
        cx.on_release_in(window, |sheet, window, cx| sheet.give_back(window, cx))
            .detach();
        let tree = Tree::new(torrent);
        let [panel, list, order, cancel] = [(); 4].map(|()| cx.focus_handle());
        let home = home(&tree, &list, &cancel);
        let back = FocusBack::take(home, window, cx);
        let scroll = ScrollHandle::new();
        Self {
            title: names::title(&torrent.name),
            facts: words::facts(torrent, &tree),
            cursor: if tree.has_folder() {
                Row::All
            } else {
                Row::Node(0)
            },
            tree,
            in_order: false,
            folder: options.folder,
            space: options.space,
            message: None,
            ticked_then: 0,
            busy: false,
            closing: false,
            since: Instant::now(),
            panel,
            list,
            order,
            cancel,
            back,
            scrollbar: cx.new(|_| Scrollbar::new(scroll.clone())),
            scroll,
            list_at: Place::default(),
            order_at: Place::default(),
            message_h: px(0.),
            to_reveal: false,
        }
    }

    /// Says what is wrong, or takes back what was said before. The user can act
    /// again. What the sheet knows of the disk without a message stays.
    pub(crate) fn set_message(&mut self, message: Option<Message>, cx: &mut Context<Self>) {
        self.busy = false;
        self.message = message;
        self.ticked_then = self.tree.ticked_size();
        if self.message_text().is_some() {
            self.show_message(cx);
        }
        cx.notify();
    }

    pub(crate) fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        cx.notify();
    }

    /// Another folder to save to, and what is known of its disk. Also for the
    /// same folder when there is more space now, or less.
    pub(crate) fn set_folder(
        &mut self,
        folder: PathBuf,
        space: Option<DiskSpace>,
        cx: &mut Context<Self>,
    ) {
        let is_new = self.folder != folder;
        let told = self.message_text();
        self.folder = folder;
        self.space = space;
        if matches!(self.message, Some(Message::NoSpace(_))) {
            // That was about the disk before.
            self.message = None;
        }
        // What stood there before is no reason to take the rows away from
        // under the eyes of the user.
        let message = self.message_text();
        if is_new && message.is_some() && message != told {
            self.show_message(cx);
        }
        cx.notify();
    }

    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing
    }

    #[cfg(test)]
    pub(crate) fn title(&self) -> &str {
        &self.title
    }

    /// Every name in the tree.
    #[cfg(test)]
    pub(crate) fn names(&self) -> Vec<String> {
        self.tree.names()
    }

    /// It came up at this time.
    #[cfg(test)]
    pub(crate) fn came_up(&mut self, at: Instant) {
        self.since = at;
    }

    /// Fades out and gives the focus back.
    pub(crate) fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.give_back(window, cx);
        fade_out(&self.panel, &self.back, window, cx);
    }

    // ---- state ------------------------------------------------------------------

    fn is_listed(&self) -> bool {
        self.message == Some(Message::AlreadyListed)
    }

    /// The disk that has too little space for the ticked files, if it has, and
    /// how much is missing as far as is known.
    fn full_disk(&self) -> Option<(&DiskSpace, Option<u64>)> {
        let ticked = self.tree.ticked_size();
        let (space, refused) = match &self.message {
            // An answer knows better than what was known before.
            Some(Message::NoSpace(space)) => (space, ticked >= self.ticked_then),
            _ => (self.space.as_ref()?, false),
        };
        let missing = ticked.checked_sub(space.free).filter(|size| *size > 0);
        (refused || missing.is_some()).then_some((space, missing))
    }

    /// What the message at the top of the body says, if there is one.
    pub(crate) fn message_text(&self) -> Option<String> {
        if self.is_listed() {
            return Some(words::LISTED.to_owned());
        }
        let (space, missing) = self.full_disk()?;
        Some(words::no_space(&space.disk, missing))
    }

    /// Whether the primary button can be pressed.
    fn is_ready(&self) -> bool {
        self.is_listed() || (self.tree.ticked() > 0 && self.full_disk().is_none())
    }

    /// Presses the primary button, whichever it is.
    fn act(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.closing || !self.is_ready() {
            return;
        }
        self.busy = true;
        cx.emit(if self.is_listed() {
            TorrentEvent::ShowIt
        } else {
            TorrentEvent::Download {
                files: self.tree.selected(),
                folder: self.folder.clone(),
                in_order: self.in_order,
            }
        });
        cx.notify();
    }

    fn is_seen(&self) -> bool {
        self.since.elapsed() >= UNSEEN
    }

    /// Whether a press of a button of the footer was meant for this sheet.
    /// They stand where those of the sheet before stood.
    fn is_meant(&self, click: &ClickEvent) -> bool {
        self.is_seen() && click.click_count() < 2
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.closing {
            cx.emit(TorrentEvent::Cancel);
            self.close(window, cx);
        }
    }

    fn tick(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let told = self.message_text().is_some();
        self.cursor = row;
        self.tree.tick(match row {
            // The first node holds all the others.
            Row::All => 0,
            Row::Node(ix) => ix,
        });
        // The message comes and goes above the rows and moves them.
        self.to_reveal |= self.starts_in_sight() && self.message_text().is_some() != told;
        window.focus(&self.list);
        cx.notify();
    }

    fn set_open(&mut self, ix: usize, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.cursor = Row::Node(ix);
        self.tree.set_open(ix, open);
        window.focus(&self.list);
        cx.notify();
    }

    // ---- keyboard ---------------------------------------------------------------

    fn give_back(&mut self, window: &mut Window, cx: &mut App) {
        // The controls are inside the panel, but it may not have been drawn
        // yet.
        let home = home(&self.tree, &self.list, &self.cancel);
        if self.panel.contains_focused(window, cx) || home.is_focused(window) {
            self.back.give_back(window);
        }
    }

    /// Return and Escape belong to the sheet, wherever the focus is in it.
    /// Space presses the control that has the focus.
    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                // Held down since before the sheet opened, it is no answer.
                if !event.is_held && self.is_seen() {
                    self.act(cx);
                }
            }
            "escape" => {
                cx.stop_propagation();
                if !event.is_held && self.is_seen() {
                    self.cancel(window, cx);
                }
            }
            _ => {}
        }
    }

    /// Tab goes round inside, the arrows move through the rows, and no other
    /// key gets out.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if let Some(back) = tab_direction(&event.keystroke) {
            cycle_focus(&self.panel, back, window, cx);
            self.reveal_focused(window, cx);
            cx.notify();
            return;
        }
        if event.keystroke.modifiers.modified() || self.tree.files() == 0 {
            return;
        }
        let in_list = self.list.is_focused(window);
        match event.keystroke.key.as_str() {
            "up" => self.step(false, window, cx),
            "down" => self.step(true, window, cx),
            "left" if in_list => self.fold(window, cx),
            "right" if in_list => self.unfold(window, cx),
            "space" if in_list && !event.is_held => {
                self.tick(self.cursor, window, cx);
                // The wheel or a message may have led away from it.
                self.to_reveal = true;
            }
            _ => {}
        }
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.line(self.cursor);
        let next = if forward {
            line + 1
        } else {
            line.saturating_sub(1)
        };
        if let Some(row) = self.row_at(next) {
            self.cursor = row;
        }
        self.reveal_cursor(cx);
        window.focus(&self.list);
        cx.notify();
    }

    /// Closes the folder the keyboard is on. From a file, or a folder that is
    /// closed, it goes up to the folder around it.
    fn fold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Row::Node(ix) = self.cursor else {
            return;
        };
        if self.tree.is_open(ix) == Some(true) {
            self.set_open(ix, false, window, cx);
        } else if let Some(folder) = self.tree.folder_of(ix) {
            self.cursor = Row::Node(folder);
            cx.notify();
        }
        self.reveal_cursor(cx);
    }

    fn unfold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Row::Node(ix) = self.cursor
            && self.tree.is_open(ix) == Some(false)
        {
            self.set_open(ix, true, window, cx);
            self.reveal_cursor(cx);
        }
    }

    // ---- where things are ---------------------------------------------------------

    /// How many rows come before this one.
    fn line(&self, row: Row) -> usize {
        match row {
            Row::All => 0,
            Row::Node(ix) => {
                let before = self.tree.in_view().partition_point(|other| *other < ix);
                before + usize::from(self.tree.has_folder())
            }
        }
    }

    fn row_at(&self, line: usize) -> Option<Row> {
        let in_tree = if self.tree.has_folder() {
            line.checked_sub(1)
        } else {
            Some(line)
        };
        match in_tree {
            None => Some(Row::All),
            Some(line) => self.tree.in_view().get(line).copied().map(Row::Node),
        }
    }

    fn reveal_cursor(&self, cx: &mut App) {
        let line = self.line(self.cursor);
        if line == 0 {
            // With the label and a message over it.
            self.reveal(px(0.), px(0.), cx);
        } else {
            let top = self.list_at.get() + px(TABLE_ROW_H) * line as f32;
            self.reveal(top, top + px(TABLE_ROW_H), cx);
        }
    }

    /// Brings what has the focus into sight, when it is in the body.
    fn reveal_focused(&self, window: &Window, cx: &mut App) {
        if self.list.is_focused(window) {
            self.reveal_cursor(cx);
        } else if self.order.is_focused(window) {
            let top = self.order_at.get();
            self.reveal(top, top + px(CONTROL_SM + TEXT_SM.line), cx);
        }
    }

    /// Scrolls the body as little as brings this part of it into sight.
    fn reveal(&self, top: Pixels, bottom: Pixels, cx: &mut App) {
        let (offset, view) = (self.scroll.offset(), self.scroll.bounds().size.height);
        let margin = px(SP_8);
        let y = if top + offset.y < margin {
            (margin - top).min(px(0.))
        } else if bottom + offset.y > view - margin {
            view - margin - bottom
        } else {
            return;
        };
        self.scroll_to(y, cx);
    }

    /// The message stands at the top of the body.
    fn show_message(&mut self, cx: &mut App) {
        self.scroll_to(px(0.), cx);
        self.to_reveal = false;
    }

    /// Moves the body, and shows by how much where it really moves.
    fn scroll_to(&self, y: Pixels, cx: &mut App) {
        let offset = self.scroll.offset();
        if offset.y != y {
            self.scroll.set_offset(point(offset.x, y));
            self.scrollbar.update(cx, Scrollbar::show);
        }
    }

    /// Whether the first row is in sight, and with it the place of a message.
    fn starts_in_sight(&self) -> bool {
        self.list_at.get() + self.scroll.offset().y >= px(0.)
    }

    /// A message comes and goes above the rows, by a tick in one of them.
    /// Where the message is out of sight, the rows stay under the pointer. Where
    /// it is in sight they move, and the one that was ticked must not leave the
    /// view by that. This comes before the layout, so that no frame shows them
    /// anywhere else.
    fn settle(&mut self, t: &Theme, window: &mut Window, cx: &mut App) {
        let now = self.message(t).map_or(px(0.), |message| {
            let width = px(SHEET_W - 2. * (BORDER + SP_16));
            let room = size(width.into(), AvailableSpace::MinContent);
            let mut message = message.into_any_element();
            message.layout_as_root(room, window, cx).height
        });
        let change = now - std::mem::replace(&mut self.message_h, now);
        if !self.starts_in_sight() {
            // Nothing is seen to move, so the scrollbar has nothing to show.
            let offset = self.scroll.offset();
            self.scroll.set_offset(point(offset.x, offset.y - change));
        }
        // Where the layout is about to put them.
        for place in [&self.list_at, &self.order_at] {
            place.set(place.get() + change);
        }
        if std::mem::take(&mut self.to_reveal) {
            self.reveal_focused(window, cx);
        }
    }

    /// The ticked files, and whether in order.
    #[cfg(test)]
    pub(crate) fn choice(&self) -> (Vec<usize>, bool) {
        (self.tree.selected(), self.in_order)
    }

    #[cfg(test)]
    pub(super) fn scrolled(&self, _: &App) -> Pixels {
        -self.scroll.offset().y
    }

    // ---- drawing ----------------------------------------------------------------

    fn header(&self, t: &Theme) -> Div {
        div()
            .debug_selector(|| "header".into())
            .flex()
            .flex_col()
            .flex_none()
            .p(px(SP_16))
            .overflow_hidden()
            .border_b(px(BORDER))
            .border_color(t.border_hairline)
            .child(
                cut_text("title", self.title.clone(), TITLE_LINES)
                    .text(TEXT_MD_STRONG)
                    .text_color(t.text_primary)
                    .features(features_name()),
            )
            .child(
                cut_text("facts", self.facts.clone(), 1)
                    .text(TEXT_SM)
                    .text_color(t.text_secondary),
            )
    }

    fn body(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let content = div()
            .flex()
            .flex_col()
            .px(px(SP_16))
            .py(px(SP_8))
            .children(self.message(t))
            .child(
                section(words::FILES, Some(words::selected(&self.tree).into()), t)
                    .debug_selector(|| "files".into()),
            )
            .child(self.list(t, window, cx))
            .child(self.order(t, cx));
        let scrollbar = self.scrollbar.clone();
        div()
            .debug_selector(|| "body".into())
            .relative()
            .flex()
            .flex_col()
            .min_h_0()
            .child(
                div()
                    .id("body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_scroll_wheel(move |_, _, cx| scrollbar.update(cx, Scrollbar::show))
                    .child(content),
            )
            .child(self.scrollbar.clone())
    }

    /// The message with the room under it.
    fn message(&self, t: &Theme) -> Option<Div> {
        let text = self.message_text()?;
        let message = message(!self.is_listed(), text, t).debug_selector(|| "message".into());
        Some(div().flex_none().pb(px(SP_8)).child(message))
    }

    /// The box for all files, then the tree. Only the rows in sight are drawn:
    /// a torrent can have many thousands.
    fn list(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let ringed = self.cursor == Row::All && shows_ring(&self.list, window, cx);
        let all = self.tree.has_folder().then(|| {
            row("all", TABLE_ROW_H, true, ringed, t, cx)
                .debug_selector(|| "all".into())
                .gap(px(SP_8))
                .child(check_box(self.tree.all(), true, t).debug_selector(|| "check all".into()))
                .child(
                    div()
                        .text(TEXT_MD)
                        .text_color(t.text_primary)
                        .child(words::ALL),
                )
                .on_click(cx.listener(|sheet, _, window, cx| sheet.tick(Row::All, window, cx)))
        });
        let draw = cx.processor(|sheet, lines: Range<usize>, window, cx| {
            let t = Theme::of(cx);
            let ringed = shows_ring(&sheet.list, window, cx);
            let nodes = &sheet.tree.in_view()[lines];
            nodes
                .iter()
                .map(|ix| sheet.node(*ix, ringed, &t, cx).into_any_element())
                .collect::<Vec<AnyElement>>()
        });
        div()
            .debug_selector(|| "list".into())
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .track_focus(&self.list.clone().tab_stop(self.tree.files() > 0))
            .child(parts::place(&self.list_at, &self.scroll))
            .children(all)
            .child(rows(self.tree.in_view().len(), TABLE_ROW_H, draw))
    }

    fn node(&self, ix: usize, ringed: bool, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let node = self.tree.node(ix);
        let this = Row::Node(ix);
        let level = node.depth.min(DEEPEST);
        let ringed = ringed && self.cursor == this;
        row(("node", ix), TABLE_ROW_H, true, ringed, t, cx)
            .debug_selector(|| format!("node {ix}"))
            // A name can stack its accents higher than its row.
            .overflow_hidden()
            .pl(px(SP_8 + TREE_INDENT * level as f32))
            .map(|line| match node.kind {
                Kind::Folder { open } => line.child(
                    parts::arrow(open, t)
                        .debug_selector(|| format!("arrow {ix}"))
                        .on_click(cx.listener(move |sheet, _, window, cx| {
                            sheet.set_open(ix, !open, window, cx);
                        })),
                ),
                // A lone file has no folder to line up with.
                Kind::File { .. } => line.when(self.tree.has_folder(), |line| {
                    line.child(div().flex_none().w(px(CONTROL_SM)))
                }),
            })
            .child(check_box(node.check(), true, t).debug_selector(|| format!("check {ix}")))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(SP_8))
                    .ml(px(SP_8))
                    .mr(px(SP_12))
                    .children(match node.kind {
                        Kind::File { kind, .. } => Some(icon(kind.icon(), kind.color(t))),
                        Kind::Folder { .. } => None,
                    })
                    .child(
                        parts::name_line(node.name.clone(), t.text_primary)
                            .debug_selector(|| format!("name {ix}")),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| format!("size {ix}"))
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(px(FILE_COL_SIZE))
                    .whitespace_nowrap()
                    .text(TEXT_SM)
                    .text_color(t.text_secondary)
                    .child(format::size(node.size)),
            )
            .on_click(cx.listener(move |sheet, _, window, cx| sheet.tick(this, window, cx)))
    }

    fn order(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let in_order = Checkbox::new("in-order", words::IN_ORDER, self.in_order)
            .disabled(self.tree.files() == 0)
            .focus_handle(&self.order)
            .on_change(cx.listener(|sheet, on: &bool, _, cx| {
                sheet.in_order = *on;
                cx.notify();
            }));
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .items_start()
            .mt(px(SP_8))
            .px(px(SP_8))
            .child(parts::place(&self.order_at, &self.scroll))
            .child(div().debug_selector(|| "in order".into()).child(in_order))
            .child(
                div()
                    // Under the label.
                    .pl(px(CHECKBOX + SP_8))
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .child(words::IN_ORDER_HELP),
            )
    }

    fn footer(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let cancel = Button::new("cancel", "Cancel")
            .size(ButtonSize::Large)
            .min_width(BUTTON_MIN_W)
            .focus_handle(&self.cancel)
            .on_press(cx.listener(|sheet, click, window, cx| {
                if sheet.is_meant(click) {
                    sheet.cancel(window, cx);
                }
            }));
        let primary = Button::new("primary", self.primary_label())
            .kind(ButtonKind::Primary)
            .size(ButtonSize::Large)
            .min_width(BUTTON_PRIMARY_MIN_W)
            .disabled(!self.is_ready())
            // While it fades out it looks as it was pressed.
            .busy(self.busy && !self.closing)
            .on_press(cx.listener(|sheet, click, _, cx| {
                if sheet.is_meant(click) {
                    sheet.act(cx);
                }
            }));
        let buttons = div()
            .flex()
            .flex_none()
            .gap(px(SP_8))
            .child(div().debug_selector(|| "cancel".into()).child(cancel))
            .child(div().debug_selector(|| "primary".into()).child(primary));
        div()
            .debug_selector(|| "footer".into())
            .flex()
            .flex_none()
            .px(px(SP_16))
            .py(px(SP_12))
            .border_t(px(BORDER))
            .border_color(t.border_hairline)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(SP_16))
                    .h(px(CONTROL_LG))
                    .child(self.save_to(t, cx))
                    .child(buttons),
            )
    }

    pub(super) fn primary_label(&self) -> &'static str {
        if self.is_listed() {
            "Show it"
        } else {
            "Download"
        }
    }

    fn save_to(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let change = Button::new("change-folder", "Change…")
            .kind(ButtonKind::Quiet)
            .size(ButtonSize::Small)
            // One that is in the list has its folder.
            .disabled(self.tree.files() == 0 || self.is_listed())
            .on_press(cx.listener(|_, _, _, cx| cx.emit(TorrentEvent::ChangeFolder)));
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(SP_8))
            .child(
                div()
                    .flex_none()
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .child("Save to"),
            )
            .child(
                div()
                    .debug_selector(|| "folder".into())
                    .min_w_0()
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .features(features_data())
                    .child(path_line("folder", &self.folder)),
            )
            .child(div().debug_selector(|| "change".into()).child(change))
    }
}

/// What has the focus at first: the list, or the way out when it is empty.
fn home<'a>(tree: &Tree, list: &'a FocusHandle, cancel: &'a FocusHandle) -> &'a FocusHandle {
    if tree.files() > 0 { list } else { cancel }
}

impl Render for TorrentSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let tallest = window.viewport_size().height - px(SHEET_WINDOW_MARGIN);
        self.settle(&t, window, cx);
        let panel = panel(R_LG, &t)
            .debug_selector(|| "sheet".into())
            .track_focus(&self.panel)
            .key_context(DIALOG)
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .flex()
            .flex_col()
            .w(px(SHEET_W))
            .max_h(tallest)
            .child(self.header(&t))
            .child(self.body(&t, window, cx))
            .child(self.footer(&t, cx))
            // While it is open, nothing behind it gets the keys.
            .child(focus_keeper(&self.panel, {
                let sheet = cx.weak_entity();
                move |cx| sheet.upgrade().is_some_and(|s| !s.read(cx).closing)
            }));

        // The scrim takes every press, and a press on it does nothing.
        let scrim = div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_start()
            .justify_center()
            .pt(px(SHEET_TOP))
            .bg(t.scrim);
        if ReduceMotion::is_on(cx) {
            return scrim.child(panel).into_any_element();
        }
        if self.closing {
            let fade = Animation::new(Duration::from_millis(MS_PANEL_OUT)).with_easing(quadratic);
            return scrim
                .child(panel)
                .child(closing_cover())
                .with_animation("out", fade, |all, gone| all.opacity(1. - gone))
                .into_any_element();
        }
        let rise = Animation::new(Duration::from_millis(MS_PANEL_IN)).with_easing(ease_out_quint());
        scrim
            .child(panel.with_animation("rise", rise.clone(), |panel, shown| {
                panel.top(px(PANEL_RISE * (1. - shown)))
            }))
            .with_animation("in", rise, |all, shown| all.opacity(shown))
            .into_any_element()
    }
}
