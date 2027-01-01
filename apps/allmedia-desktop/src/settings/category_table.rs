//! The table of categories (§5.13, Categories): their order, by menu and by
//! dragging, and the dialogs that change them.

use std::path::Path;

use allmedia_core::settings::{self, Category, Change, OTHER, matches_line, moved, standard};
use gpui::{
    App, ClickEvent, Context, DismissEvent, Div, DragMoveEvent, Entity, FocusHandle, IntoElement,
    KeyDownEvent, Pixels, Stateful, Subscription, Window, div, prelude::*, px,
};

use super::{
    dialog::{CategoryDialog, Saved},
    parts::{column_gap, note},
    values::Row,
    view::{Over, SettingsView},
};
use crate::{
    theme::{
        CAT_COL_FOLDER, CAT_COL_NAME, CONTROL_SM, FeaturesExt, FileKind, ICON, MARKER,
        OPACITY_DRAGGED, PRESET_ROW_H, R_MD, Ring, SP_8, SP_12, TABLE_HEADER_H, TEXT_MD, TEXT_SM,
        TextExt, Theme, features_data, focus_ring,
    },
    ui::{
        Button, ButtonKind, Dialog, DialogEvent, DialogText, IconButton, Menu, MenuEntry, MenuItem,
        cut_text, fitted_line, icon, menu_below, path_line, shows_ring,
    },
};

const INTRO: &str = "A download goes to the first category it matches.";
const NONE_LEFT: &str = "No categories. Everything is saved to the download folder.";
const REST: &str = "everything else";
const DELETE_BODY: &str = "Downloads already saved stay where they are. New ones go to the next \
                           category they match.";

/// What is dragged: the place of a category in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Dragged(usize);

/// Nothing: the row itself shows that it is dragged.
struct Ghost;

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// A row on its way: where it is, and the gap between two rows it would fall
/// into, if the pointer is over one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Drag {
    from: usize,
    gap: Option<usize>,
}

pub(super) struct CategoryTable {
    /// The list, which is one tab stop. The arrows move `at` through it.
    focus: FocusHandle,
    at: usize,
    add: FocusHandle,
    /// The menu of the row at `at`.
    menu: Option<(Entity<Menu>, Subscription)>,
    drag: Option<Drag>,
}

impl CategoryTable {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            focus: cx.focus_handle(),
            at: 0,
            add: cx.focus_handle(),
            menu: None,
            drag: None,
        }
    }
}

/// The place in the list that a row takes when it is dropped into a gap. Gap
/// 0 is over the first row. `None` when it would stay where it is.
fn landing(from: usize, gap: usize) -> Option<usize> {
    // The rows after it move up when it is taken out.
    let to = if gap > from { gap - 1 } else { gap };
    (to != from).then_some(to)
}

/// The gap nearest to a pointer this far down the list of `count` rows.
fn gap_at(y: Pixels, count: usize) -> Option<usize> {
    let rows = y / px(PRESET_ROW_H);
    // Half a row more on both sides, for the first and the last gap.
    let is_near = (-0.5..=count as f32 + 0.5).contains(&rows);
    is_near.then(|| (rows.round().max(0.) as usize).min(count))
}

impl SettingsView {
    pub(super) fn sync_categories(&mut self) {
        let last = self.values.categories.len().saturating_sub(1);
        self.categories.at = self.categories.at.min(last);
    }

    /// `then` is done once the new list is the one that counts.
    fn change_categories(
        &mut self,
        list: Vec<Category>,
        then: impl FnOnce(&mut Self, &mut Window) + 'static,
        cx: &mut Context<Self>,
    ) {
        let then = move |view: &mut Self, window: &mut Window, _: &mut Context<Self>| {
            then(view, window);
            view.reveal.again();
        };
        self.change_then(Change::Categories(list), then, cx);
    }

    fn move_category(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let list = moved(&self.wanted().categories, from, to);
        self.change_categories(list, move |view, _| view.categories.at = to, cx);
    }

    /// Opens the dialog for the category at `ix`, or for a new one.
    fn edit_category(&mut self, ix: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.over.is_some() {
            return;
        }
        let list = &self.values.categories;
        let category = ix.and_then(|ix| list.get(ix)).cloned();
        let others = list.iter().enumerate().filter(|(at, _)| Some(*at) != ix);
        let taken = others.map(|(_, other)| other.name.clone()).collect();
        let (downloads, pick_path) = (self.save_to().to_owned(), self.pick_path.clone());
        let held = self.return_held.clone();
        let before = category.clone();
        let dialog = cx.new(|cx| {
            CategoryDialog::open(category, taken, downloads, pick_path, held, window, cx)
        });
        let saved = cx.subscribe_in(&dialog, window, move |view, _, saved: &Saved, _, cx| {
            let mut list = view.wanted().categories.clone();
            // The owner may have changed the list under the dialog.
            let at = before
                .as_ref()
                .and_then(|before| list.iter().position(|one| one == before));
            let at = match at {
                Some(at) => {
                    list[at] = saved.0.clone();
                    at
                }
                None => {
                    list.push(saved.0.clone());
                    list.len() - 1
                }
            };
            view.change_categories(list, move |view, _| view.categories.at = at, cx);
        });
        self.show_over(&dialog, Over::Category(dialog.clone()), vec![saved], cx);
    }

    fn ask_to_delete(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(category) = self.values.categories.get(ix).cloned() else {
            return;
        };
        let text = DialogText {
            title: format!("Delete the category {}?", category.name).into(),
            body: DELETE_BODY.into(),
            action: "Delete".into(),
        };
        // Not a dangerous one: no file is deleted.
        let dialog = Dialog::open(text, false, window, cx);
        let answered = cx.subscribe_in(&dialog, window, move |view, _, answer, _, cx| {
            if !matches!(answer, DialogEvent::Confirmed { .. }) {
                return;
            }
            let mut list = view.wanted().categories.clone();
            list.retain(|one| *one != category);
            // The button that asked is gone with its row.
            let to_rest = |view: &mut Self, window: &mut Window| {
                let next = if view.values.categories.is_empty() {
                    &view.categories.add
                } else {
                    &view.categories.focus
                };
                window.focus(next);
            };
            view.change_categories(list, to_rest, cx);
        });
        self.show_over(&dialog, Over::Question(dialog.clone()), vec![answered], cx);
    }

    fn open_category_menu(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.categories.at = ix;
        let last = self.values.categories.len().saturating_sub(1);
        let item = |label: &'static str,
                    act: fn(&mut Self, usize, &mut Window, &mut Context<Self>)| {
            let view = cx.weak_entity();
            MenuItem::new(label).on_choose(move |window, cx| {
                // The window may be gone by now.
                let _ = view.update(cx, |view, cx| act(view, ix, window, cx));
            })
        };
        let entries = vec![
            item("Edit…", |view, ix, window, cx| {
                view.edit_category(Some(ix), window, cx);
            })
            .into(),
            item("Move up", |view, ix, _, cx| {
                view.move_category(ix, ix.saturating_sub(1), cx);
            })
            .disabled(ix == 0)
            .into(),
            item("Move down", |view, ix, _, cx| {
                view.move_category(ix, ix + 1, cx);
            })
            .disabled(ix >= last)
            .into(),
            MenuEntry::Separator,
            item("Delete…", |view, ix, window, cx| {
                view.ask_to_delete(ix, window, cx);
            })
            .destructive()
            .into(),
        ];
        let menu = Menu::open(entries, window, cx);
        let closed = cx.subscribe(&menu, |view, _, _: &DismissEvent, cx| {
            view.categories.menu = None;
            cx.notify();
        });
        self.categories.menu = Some((menu, closed));
        cx.notify();
    }

    fn on_category_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The menu buttons in the rows have keys of their own.
        if !self.categories.focus.is_focused(window) || self.values.categories.is_empty() {
            return;
        }
        let (stroke, at) = (&event.keystroke, self.categories.at);
        let m = &stroke.modifiers;
        let to_menu = stroke.key == "menu" || (stroke.key == "enter" && m.alt);
        if to_menu {
            cx.stop_propagation();
            self.open_category_menu(at, window, cx);
            return;
        }
        if m.modified() {
            return;
        }
        let last = self.values.categories.len() - 1;
        match stroke.key.as_str() {
            "up" => self.categories.at = at.saturating_sub(1),
            "down" => self.categories.at = (at + 1).min(last),
            "enter" if !event.is_held => self.edit_category(Some(at), window, cx),
            _ => return,
        }
        cx.stop_propagation();
        self.reveal.again();
        cx.notify();
    }

    // ---- dragging ---------------------------------------------------------------

    /// Escape lets go of a row that is dragged. It says whether there was one.
    pub(super) fn stop_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.categories.drag.take().is_some() && cx.stop_active_drag(window)
    }

    fn drag_over(&mut self, event: &DragMoveEvent<Dragged>, cx: &mut Context<Self>) {
        let from = event.drag(cx).0;
        let (at, list) = (event.event.position, event.bounds);
        let gap = (list.left() <= at.x && at.x <= list.right())
            .then(|| gap_at(at.y - list.top(), self.values.categories.len()))
            .flatten();
        let drag = Some(Drag { from, gap });
        if self.categories.drag != drag {
            self.categories.drag = drag;
            cx.notify();
        }
    }

    /// The gap that a dragged row would fall into, if that moves it.
    pub(super) fn landing_line(&self) -> Option<usize> {
        let Drag { from, gap } = self.categories.drag?;
        gap.filter(|gap| landing(from, *gap).is_some())
    }

    /// The pointer let go, wherever it was.
    fn drop_category(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.categories.drag.take() else {
            return;
        };
        cx.notify();
        if let Some(to) = drag.gap.and_then(|gap| landing(drag.from, gap)) {
            self.move_category(drag.from, to, cx);
        }
    }

    // ---- drawing ----------------------------------------------------------------

    pub(super) fn category_table(
        &mut self,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if !cx.has_active_drag() {
            self.categories.drag = None;
        }
        let is_empty = self.values.categories.is_empty();
        let table = if is_empty {
            div()
                .debug_selector(|| "no categories".into())
                .text(TEXT_MD)
                .text_color(t.text_tertiary)
                .child(NONE_LEFT)
        } else {
            self.category_rows(t, window, cx)
        };
        let buttons = div()
            .flex()
            .gap(px(SP_8))
            .child(
                Button::new("add category", "Add category")
                    .focus_handle(&self.categories.add)
                    .on_press(
                        cx.listener(|view, _, window, cx| view.edit_category(None, window, cx)),
                    ),
            )
            .when(is_empty, |buttons| {
                buttons.child(
                    Button::new("restore", "Restore the standard categories")
                        .kind(ButtonKind::Quiet)
                        .on_press(cx.listener(|view, _, _, cx| {
                            let to_list = |view: &mut Self, window: &mut Window| {
                                window.focus(&view.categories.focus);
                            };
                            view.change_categories(standard(), to_list, cx);
                        })),
                )
            });
        let buttons = self
            .reveal
            .part((Row::Categories, usize::MAX), buttons, window, cx)
            .debug_selector(|| "category buttons".into());
        let refusal = self.refusal(Row::Categories);
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .mb(px(SP_12))
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .child(INTRO),
            )
            .child(table)
            .children(refusal.map(|text| note(text, t.state_failed)))
            .child(buttons.mt(px(SP_12)))
    }

    fn category_rows(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (count, gap) = (self.values.categories.len(), column_gap(window));
        let listed = self.categories.focus.is_focused(window);
        let ringed = shows_ring(&self.categories.focus, window, cx);
        let mut rows = Vec::new();
        for ix in 0..count {
            let here = self.categories.at == ix;
            let row = self.category_row(ix, ringed && here, gap, t, cx);
            // The arrows or Tab have come to it.
            let row = self
                .reveal
                .part((Row::Categories, ix), div().child(row), window, cx);
            rows.push(self.reveal.show(listed && here, row));
        }
        let line = self.landing_line().map(|at| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(PRESET_ROW_H * at as f32 - MARKER / 2.))
                .h(px(MARKER))
                .bg(t.accent)
        });
        let list = div()
            .id("categories")
            .debug_selector(|| "categories".into())
            .track_focus(&self.categories.focus.clone().tab_stop(true))
            .on_key_down(cx.listener(Self::on_category_key))
            .on_drag_move(cx.listener(|view, event: &DragMoveEvent<Dragged>, _, cx| {
                view.drag_over(event, cx);
            }))
            .relative()
            .flex()
            .flex_col()
            .children(rows)
            .children(line);
        // The rows reach a little out of the column on both sides, so that
        // their content is in line with everything else.
        div()
            .flex()
            .flex_col()
            .mx(px(-SP_8))
            .child(header(gap, t))
            .child(list)
            .child(rest(self.save_to(), gap, t))
    }

    fn category_row(
        &self,
        ix: usize,
        ringed: bool,
        gap: f32,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let category = &self.values.categories[ix];
        let glyph = glyph_of(category.kind);
        let is_dragged = self.categories.drag.is_some_and(|drag| drag.from == ix);
        let hover = t.fill_hover;
        let menu = self.categories.menu.as_ref();
        let menu = menu.filter(|_| self.categories.at == ix);
        let more = div()
            .debug_selector(move || format!("more {ix}"))
            .relative()
            .child(
                IconButton::new(("more", ix), "more", "More")
                    .small()
                    .on(menu.is_some())
                    .on_press(cx.listener(move |view, _, window, cx| {
                        view.open_category_menu(ix, window, cx);
                    })),
            )
            .children(menu.map(|(menu, _)| menu_below(menu)));
        let view = cx.weak_entity();
        columns(
            icon(glyph.icon(), glyph.color(t)),
            cut_text("name", category.name.clone(), 1),
            rules_line("matches", category),
            folder(&self.folder_of(category), t),
            more,
            gap,
            t,
        )
        .id(("category", ix))
        .debug_selector(move || format!("category {ix}"))
        .h(px(PRESET_ROW_H))
        .rounded(px(R_MD))
        .hover(move |s| s.bg(hover))
        .when(is_dragged, |row| row.opacity(OPACITY_DRAGGED))
        .on_any_mouse_down(cx.listener(move |view, _, window, cx| {
            view.categories.at = ix;
            // The keys go on from here, so the list has to have them, and not
            // the unseen part around the row. The menu's button keeps them.
            if !window.default_prevented() {
                window.focus(&view.categories.focus);
                window.prevent_default();
            }
            cx.notify();
        }))
        .on_click(cx.listener(move |view, event: &ClickEvent, window, cx| {
            if event.click_count() == 2 {
                view.edit_category(Some(ix), window, cx);
            }
        }))
        .on_drag(Dragged(ix), move |_, _, _, cx| {
            // The window may be gone by now.
            let _ = view.update(cx, |view, cx| {
                view.categories.drag = Some(Drag {
                    from: ix,
                    gap: None,
                });
                cx.notify();
            });
            cx.new(|_| Ghost)
        })
        // In the list or out of it: the last gap the pointer was at counts.
        .on_mouse_up(
            gpui::MouseButton::Left,
            cx.listener(|view, _, _, cx| view.drop_category(cx)),
        )
        .on_mouse_up_out(
            gpui::MouseButton::Left,
            cx.listener(|view, _, _, cx| view.drop_category(cx)),
        )
        .when(ringed, |row| row.child(focus_ring(Ring::Inside, R_MD, cx)))
    }
}

/// The glyph of a category is that of its files in the list.
pub(crate) fn glyph_of(kind: settings::FileKind) -> FileKind {
    match kind {
        settings::FileKind::Video => FileKind::Video,
        settings::FileKind::Audio => FileKind::Audio,
        settings::FileKind::Image => FileKind::Image,
        settings::FileKind::Archive => FileKind::Archive,
        settings::FileKind::Document => FileKind::Document,
        settings::FileKind::App => FileKind::App,
        settings::FileKind::Other => FileKind::Other,
    }
}

/// "Other", which takes what is left and can't be changed.
fn rest(downloads: &Path, gap: f32, t: &Theme) -> Div {
    let kind = FileKind::Other;
    columns(
        icon(kind.icon(), kind.color(t)),
        div().child(OTHER),
        div().child(REST),
        folder(downloads, t),
        div(),
        gap,
        t,
    )
    .debug_selector(|| "other".into())
    .h(px(PRESET_ROW_H))
}

fn header(gap: f32, t: &Theme) -> Div {
    let name = |name: &'static str| div().text(TEXT_SM).text_color(t.text_tertiary).child(name);
    columns(
        div(),
        name("Name"),
        name("Matches"),
        name("Folder"),
        div(),
        gap,
        t,
    )
    .h(px(TABLE_HEADER_H))
}

/// The columns of the table, for its header and its rows.
fn columns(
    glyph: impl IntoElement,
    name: impl IntoElement,
    matches: impl IntoElement,
    folder: impl IntoElement,
    more: impl IntoElement,
    gap: f32,
    t: &Theme,
) -> Div {
    let column = |width: f32| div().flex_none().w(px(width));
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(gap))
        .px(px(SP_8))
        .text(TEXT_MD)
        .text_color(t.text_primary)
        .child(column(ICON).child(glyph))
        .child(column(CAT_COL_NAME).child(name))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text(TEXT_SM)
                .text_color(t.text_secondary)
                .child(matches),
        )
        .child(column(CAT_COL_FOLDER).child(folder))
        .child(column(CONTROL_SM).child(more))
}

/// What a category matches, and how much more.
fn rules_line(id: &'static str, category: &Category) -> impl IntoElement + use<> {
    let rules: Vec<_> = category.rules().map(str::to_owned).collect();
    let whole = rules.join(" ");
    fitted_line(id, whole.clone(), whole, move |fits| {
        matches_line(rules.iter().map(String::as_str), fits)
    })
}

fn folder(path: &Path, t: &Theme) -> Div {
    div()
        .features(features_data())
        .text_color(t.text_secondary)
        .child(path_line("folder", path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_standard_categories_have_the_glyphs_of_their_files() {
        for category in standard() {
            for ext in &category.types {
                let glyph = FileKind::from_name(&format!("file.{ext}"));
                assert_eq!(glyph, glyph_of(category.kind), "{ext}");
            }
        }
    }

    #[test]
    fn a_row_lands_where_the_line_is() {
        let list = ["A", "B", "C", "D"].map(|name| Category {
            name: name.to_owned(),
            ..Category::default()
        });
        let after = |from, gap| {
            landing(from, gap).map(|to| {
                let list = moved(&list, from, to);
                list.iter().map(|one| one.name.as_str()).collect::<String>()
            })
        };
        assert_eq!(after(0, 2).as_deref(), Some("BACD"));
        assert_eq!(after(0, 4).as_deref(), Some("BCDA"));
        assert_eq!(after(3, 0).as_deref(), Some("DABC"));
        assert_eq!(after(2, 1).as_deref(), Some("ACBD"));
        // The two gaps beside it are where it is.
        assert_eq!(after(1, 1), None);
        assert_eq!(after(1, 2), None);
    }

    #[test]
    fn the_pointer_is_at_the_nearest_gap() {
        let at = |rows: f32| gap_at(px(rows * PRESET_ROW_H), 3);
        assert_eq!(at(0.2), Some(0));
        assert_eq!(at(0.7), Some(1));
        assert_eq!(at(2.9), Some(3));
        assert_eq!(at(-0.3), Some(0));
        assert_eq!(at(3.4), Some(3));
        // Over "Other", which is always last, and outside the table.
        assert_eq!(at(3.6), None);
        assert_eq!(at(-1.), None);
    }
}
