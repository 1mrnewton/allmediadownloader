//! Menus (§5.9): the row menu, selects, the speed-limit menu, More menus.
//!
//! A [`Menu`] is a view of its own. [`Menu::open`] gives it the keyboard; it
//! emits [`DismissEvent`] when it is to be dropped, and gives the focus back
//! to where it was. Whoever opened it draws it with [`menu_below`] or
//! [`menu_at`].

use std::{
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    App, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle, Focusable, Global,
    IntoElement, KeyDownEvent, Keystroke, Pixels, Point, Render, ScrollHandle, SharedString,
    Stateful, WeakEntity, Window, WindowId, div, point, prelude::*, px,
};

use super::{
    choice::step,
    focus::{FocusBack, MENU, is_keyboard_nav},
    mark,
    popup::{Place, Popup, tallest},
    surface::floating,
    tooltip::cut_text,
};
use crate::theme::{
    BORDER, GROUP_LABEL_H, MARK, MENU_GUTTER, MENU_ITEM_H, MENU_MAX_W, MENU_MIN_W, MS_TYPE_SELECT,
    R_LG, R_MD, SP_4, SP_8, SP_16, TEXT_MD, TEXT_SM, TextExt, Theme,
};

type Choose = Rc<dyn Fn(&mut Window, &mut App)>;

/// One line of a menu.
pub(crate) enum MenuEntry {
    Item(MenuItem),
    Separator,
    /// A heading over the items that follow.
    #[allow(dead_code)] // For the settings: the limits of the meter's menu.
    Label(SharedString),
}

impl From<MenuItem> for MenuEntry {
    fn from(item: MenuItem) -> Self {
        Self::Item(item)
    }
}

/// Something a menu can do.
pub(crate) struct MenuItem {
    label: SharedString,
    shortcut: Option<SharedString>,
    checked: bool,
    disabled: bool,
    destructive: bool,
    submenu: Vec<MenuEntry>,
    choose: Option<Choose>,
}

impl MenuItem {
    pub(crate) fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            checked: false,
            disabled: false,
            destructive: false,
            submenu: Vec::new(),
            choose: None,
        }
    }

    /// Runs after the menu has closed.
    pub(crate) fn on_choose(mut self, choose: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.choose = Some(Rc::new(choose));
        self
    }

    /// The shortcut as the system writes it. It is shown, not bound.
    pub(crate) fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    /// A tick in the gutter.
    #[allow(dead_code)] // For the settings: the limit that is on.
    pub(crate) fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// It deletes files.
    pub(crate) fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    /// Opens another menu beside this item instead of doing something.
    #[allow(dead_code)] // For the details pane's torrents: a limit of their own.
    pub(crate) fn submenu(mut self, entries: Vec<MenuEntry>) -> Self {
        self.submenu = entries;
        self
    }
}

/// What a key or a click asks of the menu's owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// The menu stays open.
    Stay,
    Close,
    /// The highlighted item was chosen.
    Choose,
}

/// Where the highlight is: one place for each open level. All but the last
/// name the item whose submenu is open.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Highlight(Vec<Option<usize>>);

impl Highlight {
    fn new(first: Option<usize>) -> Self {
        Self(vec![first])
    }

    /// The deepest open level, counted from 0.
    fn depth(&self) -> usize {
        self.0.len() - 1
    }

    /// The entries of the deepest open level.
    fn entries<'a>(&self, root: &'a [MenuEntry]) -> &'a [MenuEntry] {
        self.0[..self.depth()].iter().fold(root, |entries, open| {
            match open.map(|ix| &entries[ix]) {
                Some(MenuEntry::Item(item)) => &item.submenu,
                _ => entries,
            }
        })
    }

    /// The highlighted item of the deepest level.
    fn item<'a>(&self, root: &'a [MenuEntry]) -> Option<&'a MenuItem> {
        let ix = self.0.last().copied().flatten()?;
        match self.entries(root).get(ix)? {
            MenuEntry::Item(item) => Some(item),
            _ => None,
        }
    }

    fn set(&mut self, place: Option<usize>) {
        if let Some(last) = self.0.last_mut() {
            *last = place;
        }
    }

    /// `held` says that the key has not gone up since it was last sent. It
    /// may be the press that opened the menu: the arrows go on with it, but
    /// Return is no choice then.
    fn key(&mut self, key: &str, held: bool, root: &[MenuEntry]) -> Outcome {
        match key {
            "up" => self.move_on(root, false),
            "down" => self.move_on(root, true),
            "right" => self.open_submenu(root),
            "left" | "escape" => {
                if self.depth() == 0 {
                    return Outcome::Close;
                }
                self.0.pop();
            }
            "enter" if !held => match self.item(root) {
                Some(item) if item.submenu.is_empty() => return Outcome::Choose,
                Some(_) => self.open_submenu(root),
                None => {}
            },
            _ => {}
        }
        Outcome::Stay
    }

    /// To the next item that can be chosen, round the end.
    fn move_on(&mut self, root: &[MenuEntry], forward: bool) {
        let entries = self.entries(root);
        let mut at = self.0.last().copied().flatten();
        for _ in 0..entries.len() {
            at = step(at, entries.len(), forward, true);
            if at.is_some_and(|ix| can_choose(&entries[ix])) {
                self.set(at);
                return;
            }
        }
    }

    /// To the next item whose name begins with `typed`. One letter, typed
    /// once or again and again, goes on through the items that begin with it.
    fn type_to(&mut self, typed: &str, root: &[MenuEntry]) {
        let entries = self.entries(root);
        let at = self.0.last().copied().flatten();
        let mut letters = typed.chars();
        let one = letters
            .next()
            .filter(|first| letters.all(|letter| letter == *first))
            .map(String::from);
        let from = match at {
            Some(at) if one.is_some() => at + 1,
            // The item it has led to so far may still be the one.
            Some(at) => at,
            None => 0,
        };
        let name = one.as_deref().unwrap_or(typed);
        let found = (0..entries.len())
            .map(|on| (from + on) % entries.len())
            .find(|ix| match &entries[*ix] {
                MenuEntry::Item(item) if !item.disabled => {
                    item.label.to_lowercase().starts_with(name)
                }
                _ => false,
            });
        if found.is_some() {
            self.set(found);
        }
    }

    fn open_submenu(&mut self, root: &[MenuEntry]) {
        if let Some(item) = self.item(root)
            && !item.submenu.is_empty()
        {
            let first = first_choice(&item.submenu);
            self.0.push(first);
        }
    }

    /// The pointer is on an entry of the level that `path` leads to. Deeper
    /// levels close, and an item with a submenu opens it.
    ///
    /// Says whether that level is open. gpui draws no frame before it sends a
    /// mouse event, so the pointer may be on a submenu that has just closed.
    /// Nothing happens then.
    fn point(&mut self, path: &[Option<usize>], ix: usize, root: &[MenuEntry]) -> bool {
        let level = path.len();
        if level > self.depth() || self.0[..level] != *path {
            return false;
        }
        if level < self.depth() && self.0[level] == Some(ix) {
            // Back on the item whose submenu is open.
            self.0.truncate(level + 2);
            self.set(None);
            return true;
        }
        self.0.truncate(level + 1);
        let on = self.entries(root).get(ix).is_some_and(can_choose);
        self.set(on.then_some(ix));
        if self.item(root).is_some_and(|item| !item.submenu.is_empty()) {
            self.0.push(None);
        }
        true
    }

    /// The pointer has left a level. The way to an open submenu stays marked.
    fn leave(&mut self, level: usize) {
        if level == self.depth() {
            self.set(None);
        }
    }
}

/// The letters typed one soon after another. It is told the time.
#[derive(Debug, Default)]
struct Typed {
    text: String,
    last: Option<Instant>,
}

impl Typed {
    /// Whether a letter typed now belongs to the ones before it.
    fn goes_on(&self, now: Instant) -> bool {
        let pause = Duration::from_millis(MS_TYPE_SELECT);
        self.last
            .is_some_and(|last| now.saturating_duration_since(last) < pause)
    }

    fn add(&mut self, letter: &str, now: Instant) -> &str {
        if !self.goes_on(now) {
            self.text.clear();
        }
        self.text.push_str(&letter.to_lowercase());
        self.last = Some(now);
        &self.text
    }
}

fn can_choose(entry: &MenuEntry) -> bool {
    matches!(entry, MenuEntry::Item(item) if !item.disabled)
}

/// The text a key types, if it types any and is no shortcut.
fn letter(stroke: &Keystroke) -> Option<&str> {
    let m = &stroke.modifiers;
    stroke
        .key_char
        .as_deref()
        .filter(|text| !text.is_empty() && !text.contains(char::is_control))
        .filter(|_| !m.control && !m.platform && !m.function)
}

fn first_choice(entries: &[MenuEntry]) -> Option<usize> {
    entries.iter().position(can_choose)
}

fn height(entry: &MenuEntry) -> f32 {
    match entry {
        MenuEntry::Item(_) => MENU_ITEM_H,
        MenuEntry::Separator => SP_4 + BORDER + SP_4,
        MenuEntry::Label(_) => GROUP_LABEL_H,
    }
}

/// How far down a level of the menu is scrolled so that an entry is all in
/// view: as little as it takes, and not at all for an entry there is not.
/// `room` is what the level can show at once.
fn scrolled(shown: f32, entries: &[MenuEntry], ix: usize, room: f32) -> f32 {
    let Some(entry) = entries.get(ix) else {
        return shown;
    };
    let top: f32 = entries.iter().take(ix).map(height).sum();
    let bottom = top + height(entry);
    if top < shown {
        top
    } else if bottom > shown + room {
        bottom - room
    } else {
        shown
    }
}

/// What the entries of one level can take up: the window without the menu's
/// own edges.
fn room(window: &Window) -> Pixels {
    tallest(window) - px(2. * (SP_4 + BORDER))
}

/// An open menu.
pub(crate) struct Menu {
    entries: Vec<MenuEntry>,
    highlight: Highlight,
    /// One for each open level: a menu taller than the window scrolls.
    scroll: Vec<ScrollHandle>,
    typed: Typed,
    focus: FocusHandle,
    back: FocusBack,
    closed: bool,
}

/// The menu that is open in each window. A window never has two, and none
/// under a dialog: see [`close_open_menu`]. A menu's entry goes with the menu.
#[derive(Default)]
struct OpenMenus(HashMap<WindowId, WeakEntity<Menu>>);

impl Global for OpenMenus {}

/// Closes the menu that is open in this window, if there is one. Whatever
/// takes the keyboard next calls this before it asks where the focus is, so
/// that the focus goes back to a control and not to a menu that is gone. The
/// menu bar of the system opens dialogs without closing a menu of ours.
pub(super) fn close_open_menu(window: &mut Window, cx: &mut App) {
    let this = window.window_handle().window_id();
    let open = cx
        .try_global::<OpenMenus>()
        .and_then(|open| open.0.get(&this)?.upgrade());
    if let Some(open) = open {
        open.update(cx, |menu, cx| menu.close(window, cx));
    }
}

impl EventEmitter<DismissEvent> for Menu {}

impl Focusable for Menu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Menu {
    /// Opens a menu and gives it the keyboard. Opened with the keyboard, its
    /// first item is highlighted.
    pub(crate) fn open(entries: Vec<MenuEntry>, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let first = first_choice(&entries).filter(|_| is_keyboard_nav(cx));
        Self::open_on(entries, first, window, cx)
    }

    /// Opens a menu with one of its entries highlighted, if it has that one.
    pub(super) fn open_on(
        entries: Vec<MenuEntry>,
        first: Option<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        close_open_menu(window, cx);
        let first = first.filter(|ix| *ix < entries.len());
        let focus = cx.focus_handle();
        let back = FocusBack::take(&focus, window, cx);
        let here = window.window_handle().window_id();
        let menu = cx.new(|cx| {
            // The view that opened it may be dropped, and the menu with it.
            cx.on_release_in(window, |menu: &mut Self, window, _| menu.give_back(window))
                .detach();
            // Not with the window, which may be gone before the menu is.
            let this = cx.entity_id();
            cx.on_release(move |_, cx| {
                let open = &mut cx.default_global::<OpenMenus>().0;
                // Another menu may have opened here since.
                if open.get(&here).is_some_and(|menu| menu.entity_id() == this) {
                    open.remove(&here);
                }
            })
            .detach();
            let menu = Self {
                entries,
                highlight: Highlight::new(first),
                scroll: vec![ScrollHandle::new()],
                typed: Typed::default(),
                focus,
                back,
                closed: false,
            };
            menu.show_highlight(window);
            menu
        });
        let open = &mut cx.default_global::<OpenMenus>().0;
        open.insert(here, menu.downgrade());
        menu
    }

    /// The highlight has moved from where it was `before`.
    fn moved(&mut self, before: &Highlight, cx: &mut Context<Self>) {
        // A level is the same one while the items that lead to it are.
        let path = before.0.iter().zip(&self.highlight.0);
        let same = path.take_while(|(before, now)| before == now).count();
        self.scroll.truncate(same + 1);
        self.scroll
            .resize_with(self.highlight.0.len(), ScrollHandle::new);
        cx.notify();
    }

    /// Scrolls the deepest level so that the highlighted item is in view.
    fn show_highlight(&self, window: &Window) {
        if let (Some(scroll), Some(&Some(ix))) = (self.scroll.last(), self.highlight.0.last()) {
            let entries = self.highlight.entries(&self.entries);
            let shown = f32::from(-scroll.offset().y);
            let to = scrolled(shown, entries, ix, room(window).into());
            scroll.set_offset(point(px(0.), px(-to)));
        }
    }

    fn give_back(&mut self, window: &mut Window) {
        if self.focus.is_focused(window) {
            self.back.give_back(window);
        }
    }

    /// Closes the menu without choosing anything.
    pub(crate) fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.give_back(window);
        cx.emit(DismissEvent);
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        let choose = self
            .highlight
            .item(&self.entries)
            .and_then(|item| item.choose.clone());
        self.close(window, cx);
        if let Some(choose) = choose {
            // After this view is let go of, so that the item can reach
            // anything it likes.
            window.defer(cx, move |window, cx| choose(window, cx));
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // An open menu holds the keyboard: no key gets past it.
        cx.stop_propagation();
        let (stroke, now) = (&event.keystroke, Instant::now());
        let before = self.highlight.clone();
        // A space can be in a name, not at its start.
        let letter = letter(stroke).filter(|l| *l != " " || self.typed.goes_on(now));
        if let Some(letter) = letter {
            let typed = self.typed.add(letter, now);
            self.highlight.type_to(typed, &self.entries);
            self.moved(&before, cx);
            self.show_highlight(window);
            return;
        }
        self.typed = Typed::default();
        if stroke.modifiers.modified() {
            return;
        }
        let outcome = self
            .highlight
            .key(&stroke.key, event.is_held, &self.entries);
        match outcome {
            Outcome::Stay => {
                self.moved(&before, cx);
                self.show_highlight(window);
            }
            Outcome::Close => self.close(window, cx),
            Outcome::Choose => self.choose(window, cx),
        }
    }

    /// One level of the menu, with the level that is open beside it.
    fn level(
        &self,
        level: usize,
        entries: &[MenuEntry],
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let marked = self.highlight.0[level];
        let path: Rc<[_]> = self.highlight.0[..level].into();
        let open = (level < self.highlight.depth())
            .then_some(marked)
            .flatten()
            .and_then(|ix| match &entries[ix] {
                MenuEntry::Item(item) => Some((ix, &item.submenu)),
                _ => None,
            });
        let lines: Vec<_> = entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| match entry {
                MenuEntry::Item(item) => self
                    .item(&path, ix, item, marked == Some(ix), t, cx)
                    .into_any_element(),
                MenuEntry::Separator => div()
                    .flex_none()
                    .h(px(BORDER))
                    .my(px(SP_4))
                    .mx(px(SP_8))
                    .bg(t.border_hairline)
                    .into_any_element(),
                MenuEntry::Label(label) => div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(GROUP_LABEL_H))
                    .pl(px(SP_8 + MENU_GUTTER))
                    .pr(px(SP_8))
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .child(label.clone())
                    .into_any_element(),
            })
            .collect();
        floating(R_LG, t)
            .id(("menu", level))
            // The presses on the menu are not presses outside of it.
            .occlude()
            .relative()
            .flex()
            .flex_col()
            .min_w(px(MENU_MIN_W))
            .max_w(px(MENU_MAX_W))
            .p(px(SP_4))
            .on_hover(cx.listener(move |menu, over: &bool, _, cx| {
                if !over {
                    menu.highlight.leave(level);
                    cx.notify();
                }
            }))
            .child(
                div()
                    .id("lines")
                    .flex()
                    .flex_col()
                    .max_h(room(window))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll[level])
                    .children(lines),
            )
            .children(open.map(|(ix, submenu)| {
                let above: f32 = entries[..ix].iter().map(height).sum();
                let above = px(above) + self.scroll[level].offset().y;
                // Stands exactly over the item and to the menu's outer edges.
                div()
                    .absolute()
                    .top(px(SP_4) + above)
                    .left(px(-BORDER))
                    .right(px(-BORDER))
                    .h(px(MENU_ITEM_H))
                    .child(Popup::nested(
                        self.level(level + 1, submenu, t, window, cx),
                        Place::Beside,
                    ))
            }))
    }

    /// One item of the level that `path` leads to.
    fn item(
        &self,
        path: &Rc<[Option<usize>]>,
        ix: usize,
        item: &MenuItem,
        marked: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ink = if item.disabled {
            t.text_disabled
        } else if item.destructive {
            t.state_failed
        } else {
            t.text_primary
        };
        // Tertiary text is too faint on a highlighted or a pressed item, and
        // the pointer that presses an item has highlighted it.
        let hint = if item.disabled {
            t.text_disabled
        } else if marked {
            t.text_secondary
        } else {
            t.text_tertiary
        };
        let pressed = t.fill_pressed;
        let (path, clicked) = (path.clone(), path.clone());
        div()
            .id(ix)
            .debug_selector(|| format!("item {}", item.label))
            .flex()
            .flex_none()
            .items_center()
            .h(px(MENU_ITEM_H))
            .px(px(SP_8))
            .rounded(px(R_MD))
            .text(TEXT_MD)
            .text_color(ink)
            .when(marked, |line| line.bg(t.fill_hover))
            .on_mouse_move(cx.listener(move |menu, _, _, cx| {
                let before = menu.highlight.clone();
                menu.highlight.point(&path, ix, &menu.entries);
                if menu.highlight != before {
                    menu.moved(&before, cx);
                }
            }))
            .when(!item.disabled, |line| {
                line.active(move |s| s.bg(pressed)).on_click(cx.listener(
                    move |menu, _, window, cx| {
                        let before = menu.highlight.clone();
                        if !menu.highlight.point(&clicked, ix, &menu.entries) {
                            return;
                        }
                        menu.moved(&before, cx);
                        // An item with a submenu has opened it instead.
                        if menu.highlight.depth() == clicked.len() {
                            menu.choose(window, cx);
                        }
                    },
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(MENU_GUTTER))
                    .when(item.checked, |gutter| gutter.child(mark("mark-done", ink))),
            )
            .child(cut_text("label", item.label.clone(), 1).flex_grow())
            .children(item.shortcut.clone().map(|shortcut| {
                div()
                    .flex_none()
                    .pl(px(SP_16))
                    .text(TEXT_SM)
                    .text_color(hint)
                    .child(shortcut)
            }))
            .when(!item.submenu.is_empty(), |line| {
                line.child(
                    div()
                        .flex_none()
                        .pl(px(SP_16))
                        .w(px(SP_16 + MARK))
                        .child(mark("chevron-right", hint)),
                )
            })
    }
}

impl Render for Menu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        self.level(0, &self.entries, &t, window, cx)
            .track_focus(&self.focus)
            .key_context(MENU)
            .on_key_down(cx.listener(Self::on_key))
    }
}

/// Draws an open menu under the element this is a child of, which has to be
/// `relative()`.
pub(crate) fn menu_below(menu: &Entity<Menu>) -> impl IntoElement + use<> {
    over_window(menu, Place::Below)
}

/// Draws an open menu at the pointer, for a right-click.
pub(crate) fn menu_at(menu: &Entity<Menu>, at: Point<Pixels>) -> impl IntoElement + use<> {
    over_window(menu, Place::At(at))
}

fn over_window(menu: &Entity<Menu>, place: Place) -> Popup {
    let closing = menu.clone();
    // Takes every press outside the menu: it closes the menu and does
    // nothing else.
    let behind = div()
        .size_full()
        .occlude()
        .on_any_mouse_down(move |_, window, cx| {
            cx.stop_propagation();
            closing.update(cx, |menu, cx| menu.close(window, cx));
        });
    Popup::over_all(menu.clone(), behind, place)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &'static str) -> MenuEntry {
        MenuItem::new(label).into()
    }

    /// 0 Open, 1 a separator, 2 a disabled item, 3 Move to (a submenu of a
    /// heading, 1 Main and 2 Night), 4 Remove.
    fn menu() -> Vec<MenuEntry> {
        vec![
            item("Open"),
            MenuEntry::Separator,
            MenuItem::new("Copy").disabled(true).into(),
            MenuItem::new("Move to")
                .submenu(vec![
                    MenuEntry::Label("Queues".into()),
                    item("Main"),
                    item("Night"),
                ])
                .into(),
            item("Remove"),
        ]
    }

    fn press(at: &mut Highlight, keys: &[&str], menu: &[MenuEntry]) -> Outcome {
        keys.iter()
            .map(|key| at.key(key, false, menu))
            .last()
            .unwrap_or(Outcome::Stay)
    }

    #[test]
    fn the_arrows_skip_what_cannot_be_chosen_and_go_round() {
        let (menu, mut at) = (menu(), Highlight::new(None));
        press(&mut at, &["down"], &menu);
        assert_eq!(at.0, [Some(0)]);
        press(&mut at, &["down"], &menu);
        assert_eq!(at.0, [Some(3)]);
        press(&mut at, &["down", "down"], &menu);
        assert_eq!(at.0, [Some(0)]);
        press(&mut at, &["up"], &menu);
        assert_eq!(at.0, [Some(4)]);
    }

    #[test]
    fn up_in_a_fresh_menu_goes_to_the_last_item() {
        let (menu, mut at) = (menu(), Highlight::new(None));
        press(&mut at, &["up"], &menu);
        assert_eq!(at.0, [Some(4)]);
    }

    #[test]
    fn return_chooses_the_highlighted_item() {
        let (menu, mut at) = (menu(), Highlight::new(None));
        // Nothing is highlighted yet.
        assert_eq!(press(&mut at, &["enter"], &menu), Outcome::Stay);
        assert_eq!(press(&mut at, &["down", "enter"], &menu), Outcome::Choose);
        assert_eq!(at.item(&menu).map(|i| i.label.as_ref()), Some("Open"));
    }

    #[test]
    fn a_return_still_held_chooses_nothing() {
        let (menu, mut at) = (menu(), Highlight::new(Some(0)));
        assert_eq!(at.key("enter", true, &menu), Outcome::Stay);
        // The arrows repeat.
        assert_eq!(at.key("down", true, &menu), Outcome::Stay);
        assert_eq!(at.0, [Some(3)]);
        // Nor does it open a submenu.
        assert_eq!(at.key("enter", true, &menu), Outcome::Stay);
        assert_eq!(at.0, [Some(3)]);
        assert_eq!(press(&mut at, &["down", "enter"], &menu), Outcome::Choose);
    }

    #[test]
    fn right_opens_a_submenu_and_left_closes_it() {
        let (menu, mut at) = (menu(), Highlight::new(Some(3)));
        press(&mut at, &["right"], &menu);
        // Past the heading, on the first item.
        assert_eq!(at.0, [Some(3), Some(1)]);
        press(&mut at, &["down"], &menu);
        assert_eq!(at.item(&menu).map(|i| i.label.as_ref()), Some("Night"));
        assert_eq!(press(&mut at, &["left"], &menu), Outcome::Stay);
        assert_eq!(at.0, [Some(3)]);
        // Return on an item with a submenu opens it.
        assert_eq!(press(&mut at, &["enter"], &menu), Outcome::Stay);
        assert_eq!(at.depth(), 1);
        assert_eq!(press(&mut at, &["enter"], &menu), Outcome::Choose);
    }

    #[test]
    fn escape_closes_one_level_at_a_time() {
        let (menu, mut at) = (menu(), Highlight::new(Some(3)));
        press(&mut at, &["right"], &menu);
        assert_eq!(press(&mut at, &["escape"], &menu), Outcome::Stay);
        assert_eq!(press(&mut at, &["escape"], &menu), Outcome::Close);
    }

    #[test]
    fn right_on_a_plain_item_and_other_keys_do_nothing() {
        let (menu, mut at) = (menu(), Highlight::new(Some(0)));
        for key in ["right", "a", "tab", "space", "home"] {
            assert_eq!(press(&mut at, &[key], &menu), Outcome::Stay, "{key}");
            assert_eq!(at.0, [Some(0)], "{key}");
        }
    }

    #[test]
    fn typing_goes_to_the_item_with_that_name() {
        let menu: Vec<_> = ["Open", "Show in Finder", "Show log", "Stop", "Überall"]
            .map(item)
            .into();
        let mut at = Highlight::new(None);
        let mut type_to = |typed: &str| {
            at.type_to(typed, &menu);
            at.0[0]
        };
        assert_eq!(type_to("s"), Some(1));
        assert_eq!(type_to("sh"), Some(1));
        assert_eq!(type_to("show l"), Some(2));
        // No such name: the highlight stays.
        assert_eq!(type_to("show lx"), Some(2));
        // The same letter goes on to the next one, and round.
        assert_eq!(type_to("s"), Some(3));
        assert_eq!(type_to("ss"), Some(1));
        assert_eq!(type_to("ü"), Some(4));
    }

    #[test]
    fn typing_skips_what_cannot_be_chosen_and_stays_in_its_level() {
        let (menu, mut at) = (menu(), Highlight::new(None));
        // "Copy" is disabled, "Queues" a heading of the submenu.
        at.type_to("c", &menu);
        assert_eq!(at.0, [None]);
        at.type_to("m", &menu);
        assert_eq!(at.0, [Some(3)]);
        press(&mut at, &["right"], &menu);
        at.type_to("q", &menu);
        assert_eq!(at.0, [Some(3), Some(1)]);
        at.type_to("n", &menu);
        assert_eq!(at.0, [Some(3), Some(2)]);
        Highlight::new(None).type_to("a", &[]);
    }

    #[test]
    fn letters_after_a_pause_begin_a_new_word() {
        let (mut typed, start) = (Typed::default(), Instant::now());
        let at = |millis| start + Duration::from_millis(millis);
        assert!(!typed.goes_on(start));
        assert_eq!(typed.add("S", start), "s");
        assert_eq!(typed.add("h", at(MS_TYPE_SELECT - 1)), "sh");
        // The time counts from the last letter.
        assert!(typed.goes_on(at(2 * MS_TYPE_SELECT - 2)));
        assert_eq!(typed.add("o", at(2 * MS_TYPE_SELECT - 1)), "o");
    }

    #[test]
    fn a_tall_menu_scrolls_as_little_as_it_must() {
        let menu: Vec<_> = (0..20).map(|_| item("Item")).collect();
        let room = 10. * MENU_ITEM_H;
        // In view already.
        assert_eq!(scrolled(0., &menu, 9, room), 0.);
        // Below: it becomes the last line. Above: the first.
        assert_eq!(scrolled(0., &menu, 12, room), 3. * MENU_ITEM_H);
        assert_eq!(scrolled(8. * MENU_ITEM_H, &menu, 5, room), 5. * MENU_ITEM_H);
        // A separator counts with its own height.
        let menu = [MenuEntry::Separator, item("One"), item("Two")];
        let above = SP_4 + BORDER + SP_4;
        assert_eq!(scrolled(0., &menu, 2, MENU_ITEM_H), above + MENU_ITEM_H);
        // An entry that is not there moves nothing.
        assert_eq!(scrolled(SP_4, &menu, 3, room), SP_4);
        assert_eq!(scrolled(0., &[], 0, room), 0.);
    }

    #[test]
    fn only_keys_that_type_are_letters() {
        let key = |source: &str, typed: Option<&str>| {
            let mut stroke = Keystroke::parse(source).expect("a keystroke");
            stroke.key_char = typed.map(str::to_owned);
            letter(&stroke).map(str::to_owned)
        };
        assert_eq!(key("a", Some("a")).as_deref(), Some("a"));
        assert_eq!(key("shift-a", Some("A")).as_deref(), Some("A"));
        assert_eq!(key("cmd-a", Some("a")), None);
        assert_eq!(key("enter", Some("\n")), None);
        assert_eq!(key("tab", Some("\t")), None);
        assert_eq!(key("down", None), None);
    }

    #[test]
    fn a_menu_without_a_choice_has_no_highlight() {
        let menu = vec![MenuItem::new("Copy").disabled(true).into()];
        let mut at = Highlight::new(first_choice(&menu));
        press(&mut at, &["down"], &menu);
        assert_eq!(at.0, [None]);
    }

    #[test]
    fn the_pointer_moves_the_highlight_and_opens_submenus() {
        let (menu, mut at) = (menu(), Highlight::new(None));
        at.point(&[], 0, &menu);
        assert_eq!(at.0, [Some(0)]);
        // A disabled item takes no highlight.
        at.point(&[], 2, &menu);
        assert_eq!(at.0, [None]);
        at.point(&[], 3, &menu);
        assert_eq!(at.0, [Some(3), None]);
        // Leaving the first level for the submenu keeps the way there.
        at.leave(0);
        at.point(&[Some(3)], 2, &menu);
        assert_eq!(at.0, [Some(3), Some(2)]);
        // Back on the parent the submenu stays, and closes on another item.
        at.point(&[], 3, &menu);
        assert_eq!(at.0, [Some(3), None]);
        at.point(&[], 4, &menu);
        assert_eq!(at.0, [Some(4)]);
        at.leave(0);
        assert_eq!(at.0, [None]);
    }

    #[test]
    fn the_pointer_does_nothing_on_a_submenu_that_has_closed() {
        let submenu = |count| (0..count).map(|_| item("Item")).collect();
        let menu: Vec<MenuEntry> = vec![
            MenuItem::new("Long").submenu(submenu(8)).into(),
            MenuItem::new("Short").submenu(submenu(2)).into(),
            item("Plain"),
        ];
        let long = [Some(0)];
        // The key that closes it comes first, then the pointer moves on it.
        // Once the parent has no such entry, once it has.
        for ix in [6, 2] {
            for key in ["escape", "left"] {
                let mut at = Highlight::new(None);
                assert!(at.point(&[], 0, &menu));
                assert!(at.point(&long, ix, &menu));
                press(&mut at, &[key], &menu);
                assert!(!at.point(&long, ix, &menu), "{key}, {ix}");
                assert_eq!(at.0, long, "{key}, {ix}");
            }
        }
        // The pointer itself has opened another submenu in its place.
        let mut at = Highlight::new(None);
        at.point(&[], 0, &menu);
        at.point(&[], 1, &menu);
        assert!(!at.point(&long, 6, &menu));
        assert!(!at.point(&long, 0, &menu));
        assert_eq!(at.0, [Some(1), None]);
    }
}
