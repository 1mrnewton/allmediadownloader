//! The row menu (§5.9): from a row's More button, a right click, and the
//! keyboard. It is about the selected rows. A row that is not one of them
//! becomes the selected one first.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use allmedia_core::JobId;
use gpui::{
    AnyElement, Bounds, Context, DismissEvent, Entity, Pixels, Point, Subscription, Window, div,
    prelude::*,
};

use super::MainView;
use crate::{
    theme::KeyboardNav,
    ui::{Menu, menu_at, menu_below},
};

/// Where the More button of each row on screen was drawn last.
pub(super) type MorePlaces = Rc<RefCell<HashMap<JobId, Bounds<Pixels>>>>;

/// The row menu while it is open.
///
/// The window draws it, not the row: the row can leave the list, and the
/// menu must not go with it while it has the keyboard.
pub(super) struct RowMenu {
    menu: Entity<Menu>,
    from: From,
    _dismissed: Subscription,
}

/// What a menu stands beside.
#[derive(Clone, Copy)]
enum From {
    Pointer(Point<Pixels>),
    Button(Bounds<Pixels>),
}

impl MainView {
    /// Opens the menu under a row's More button.
    pub(super) fn open_menu_of(&mut self, id: JobId, window: &mut Window, cx: &mut Context<Self>) {
        let place = self.more_places.borrow().get(&id).copied();
        if let Some(place) = place {
            self.open_row_menu(id, From::Button(place), window, cx);
        }
    }

    /// Opens it at the pointer, for a right click on the row.
    pub(super) fn open_menu_at(
        &mut self,
        id: JobId,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_row_menu(id, From::Pointer(at), window, cx);
    }

    /// Opens it for the row the keyboard is on, or for the first selected
    /// one.
    pub(super) fn open_row_menu_by_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.selected();
        let on = self.selection.cursor().filter(|id| selected.contains(id));
        let Some(id) = on.or(selected.first().copied()) else {
            return;
        };
        cx.set_global(KeyboardNav(true));
        if self.more_places.borrow().contains_key(&id) {
            self.open_menu_of(id, window, cx);
            return;
        }
        // The row is scrolled out of sight. It has a place once it has been
        // drawn: the first of these runs before that, the second after.
        self.keyboard_on(id, gpui::ScrollStrategy::Center, cx);
        cx.on_next_frame(window, move |_, window, cx| {
            cx.on_next_frame(window, move |this, window, cx| {
                this.open_menu_of(id, window, cx);
            });
            cx.notify();
        });
    }

    fn open_row_menu(
        &mut self,
        id: JobId,
        from: From,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.asking.is_some()
            || self.crashed.is_some()
            || self.choosing.is_open()
            || self.asks_for_cookies(cx)
            || self.linking.is_some()
        {
            return;
        }
        if !self.selection.contains(id) {
            self.selection.select(id);
        }
        // Closed again, the menu gives the focus back to what has it now:
        // the list, whatever button or region it was in.
        window.focus(&self.list_focus);
        let entries = self.row_menu_entries(&self.selected(), cx);
        let menu = Menu::open(entries, window, cx);
        let dismissed = cx.subscribe(&menu, |this, gone, _: &DismissEvent, cx| {
            // Another one may have opened since.
            if this.row_menu.as_ref().is_some_and(|open| open.menu == gone) {
                this.row_menu = None;
                cx.notify();
            }
        });
        self.row_menu = Some(RowMenu {
            menu,
            from,
            _dismissed: dismissed,
        });
        cx.notify();
    }

    pub(super) fn render_row_menu(&self) -> Option<AnyElement> {
        let open = self.row_menu.as_ref()?;
        Some(match open.from {
            From::Pointer(at) => menu_at(&open.menu, at).into_any_element(),
            From::Button(place) => div()
                .absolute()
                .left(place.left())
                .top(place.top())
                .w(place.size.width)
                .h(place.size.height)
                .child(menu_below(&open.menu))
                .into_any_element(),
        })
    }
}
