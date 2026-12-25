//! Menus (§5.9): the row menu, selects, the speed-limit menu, More menus.
//!
//! A [`Menu`] is a view of its own. [`Menu::open`] gives it the keyboard; it
//! emits [`DismissEvent`] when it is to be dropped, and gives the focus back
//! to where it was. Whoever opened it draws it with [`menu_below`] or
//! [`menu_at`].

use std::rc::Rc;

use gpui::{
    App, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle, Focusable, Global,
    IntoElement, KeyDownEvent, Pixels, Point, Render, SharedString, Stateful, WeakEntity, Window,
    WindowId, div, prelude::*, px,
};

use super::{
    choice::step,
    focus::{FocusBack, MENU, keyboard_nav},
    mark,
    popup::{Place, Popup},
    surface::floating,
};
use crate::theme::{
    BORDER, GROUP_LABEL_H, MARK, MENU_GUTTER, MENU_ITEM_H, MENU_MAX_W, MENU_MIN_W, OneLine, R_LG,
    R_MD, SP_4, SP_8, SP_16, TEXT_MD, TEXT_SM, TextExt, Theme,
};

type Choose = Rc<dyn Fn(&mut Window, &mut App)>;

/// One line of a menu.
pub(crate) enum MenuEntry {
    Item(MenuItem),
    Separator,
    /// A heading over the items that follow.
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

    fn key(&mut self, key: &str, root: &[MenuEntry]) -> Outcome {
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
            "enter" => match self.item(root) {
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

    fn open_submenu(&mut self, root: &[MenuEntry]) {
        if let Some(item) = self.item(root)
            && !item.submenu.is_empty()
        {
            let first = first_choice(&item.submenu);
            self.0.push(first);
        }
    }

    /// The pointer is on an entry of a level. Deeper levels close, and an
    /// item with a submenu opens it.
    fn point(&mut self, level: usize, ix: usize, root: &[MenuEntry]) {
        if level < self.depth() && self.0[level] == Some(ix) {
            // Back on the item whose submenu is open.
            self.0.truncate(level + 2);
            self.set(None);
            return;
        }
        self.0.truncate(level + 1);
        self.set(can_choose(&self.entries(root)[ix]).then_some(ix));
        if self.item(root).is_some_and(|item| !item.submenu.is_empty()) {
            self.0.push(None);
        }
    }

    /// The pointer has left a level. The way to an open submenu stays marked.
    fn leave(&mut self, level: usize) {
        if level == self.depth() {
            self.set(None);
        }
    }
}

fn can_choose(entry: &MenuEntry) -> bool {
    matches!(entry, MenuEntry::Item(item) if !item.disabled)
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

/// An open menu.
pub(crate) struct Menu {
    entries: Vec<MenuEntry>,
    highlight: Highlight,
    focus: FocusHandle,
    back: FocusBack,
    closed: bool,
}

/// The menu opened last. A window never has two: one that is still open
/// closes when another opens, so the focus always goes back to a control and
/// not to a menu that is gone.
struct OpenMenu {
    menu: WeakEntity<Menu>,
    window: WindowId,
}

impl Global for OpenMenu {}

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
        let first = first_choice(&entries).filter(|_| keyboard_nav(cx));
        Self::open_on(entries, first, window, cx)
    }

    /// Opens a menu with one of its entries highlighted.
    pub(super) fn open_on(
        entries: Vec<MenuEntry>,
        first: Option<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let window_id = window.window_handle().window_id();
        let open = cx
            .try_global::<OpenMenu>()
            .filter(|open| open.window == window_id)
            .and_then(|open| open.menu.upgrade());
        if let Some(open) = open {
            open.update(cx, |menu, cx| menu.close(window, cx));
        }
        let focus = cx.focus_handle();
        let back = FocusBack::take(&focus, window, cx);
        let menu = cx.new(|cx| {
            // The view that opened it may be dropped, and the menu with it.
            cx.on_release_in(window, |menu: &mut Self, window, _| menu.give_back(window))
                .detach();
            Self {
                entries,
                highlight: Highlight::new(first),
                focus,
                back,
                closed: false,
            }
        });
        cx.set_global(OpenMenu {
            menu: menu.downgrade(),
            window: window_id,
        });
        menu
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
        if event.keystroke.modifiers.modified() {
            return;
        }
        match self.highlight.key(&event.keystroke.key, &self.entries) {
            Outcome::Stay => cx.notify(),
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
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let marked = self.highlight.0[level];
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
                    .item(level, ix, item, marked == Some(ix), t, cx)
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
            .children(lines)
            .children(open.map(|(ix, submenu)| {
                let above: f32 = entries[..ix].iter().map(height).sum();
                // Stands exactly over the item and to the menu's outer edges.
                div()
                    .absolute()
                    .top(px(SP_4 + above))
                    .left(px(-BORDER))
                    .right(px(-BORDER))
                    .h(px(MENU_ITEM_H))
                    .child(Popup::nested(
                        self.level(level + 1, submenu, t, cx),
                        Place::Beside,
                    ))
            }))
    }

    fn item(
        &self,
        level: usize,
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
        div()
            .id(ix)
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
                menu.highlight.point(level, ix, &menu.entries);
                if menu.highlight != before {
                    cx.notify();
                }
            }))
            .when(!item.disabled, |line| {
                line.active(move |s| s.bg(pressed)).on_click(cx.listener(
                    move |menu, _, window, cx| {
                        menu.highlight.point(level, ix, &menu.entries);
                        // An item with a submenu has opened it instead.
                        if menu.highlight.depth() == level {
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
            .child(
                div()
                    .flex_grow()
                    .min_w_0()
                    .one_line()
                    .child(item.label.clone()),
            )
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        self.level(0, &self.entries, &t, cx)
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
            .map(|key| at.key(key, menu))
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
    fn a_menu_without_a_choice_has_no_highlight() {
        let menu = vec![MenuItem::new("Copy").disabled(true).into()];
        let mut at = Highlight::new(first_choice(&menu));
        press(&mut at, &["down"], &menu);
        assert_eq!(at.0, [None]);
    }

    #[test]
    fn the_pointer_moves_the_highlight_and_opens_submenus() {
        let (menu, mut at) = (menu(), Highlight::new(None));
        at.point(0, 0, &menu);
        assert_eq!(at.0, [Some(0)]);
        // A disabled item takes no highlight.
        at.point(0, 2, &menu);
        assert_eq!(at.0, [None]);
        at.point(0, 3, &menu);
        assert_eq!(at.0, [Some(3), None]);
        // Leaving the first level for the submenu keeps the way there.
        at.leave(0);
        at.point(1, 2, &menu);
        assert_eq!(at.0, [Some(3), Some(2)]);
        // Back on the parent the submenu stays, and closes on another item.
        at.point(0, 3, &menu);
        assert_eq!(at.0, [Some(3), None]);
        at.point(0, 4, &menu);
        assert_eq!(at.0, [Some(4)]);
        at.leave(0);
        assert_eq!(at.0, [None]);
    }
}
