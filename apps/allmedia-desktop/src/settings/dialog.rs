//! The dialog in which a category is made or edited (§5.13).

use std::path::{Path, PathBuf};

use allmedia_core::settings::{Category, read_name, read_sites, read_types};
use gpui::{
    AnyElement, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement,
    KeyDownEvent, Render, SharedString, Window, div, prelude::*, px,
};

use super::{
    PathKind, PickPath,
    overlay::Overlay,
    parts::{ReturnHeld, note},
};
use crate::{
    theme::{
        BUTTON_MIN_W, CONTROL_MD, DIALOG_W, SHEET_LABEL_W, SP_8, SP_12, SP_20, TEXT_LG, TEXT_MD,
        TextExt, Theme,
    },
    ui::{
        Button, ButtonKind, ButtonSize, Field, FieldEvent, FieldLook, cycle_focus, path_field,
        tab_direction,
    },
};

const TYPES_HELP: &str = "Extensions separated by spaces, without the dot.";
const SITES_HELP: &str = "Optional. Hosts separated by spaces, for example youtube.com.";
const NO_RULE: &str = "Add a file type or a site. Without one nothing would go here.";

/// The user pressed Save, and this is what they want.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Saved(pub(super) Category);

pub(super) struct CategoryDialog {
    title: &'static str,
    /// What does not change with the fields: the glyph.
    before: Category,
    /// The names of the others.
    taken: Vec<String>,
    name: Entity<Field>,
    types: Entity<Field>,
    sites: Entity<Field>,
    /// As the category has it: a whole path, or one inside of `downloads`.
    folder: Option<PathBuf>,
    downloads: PathBuf,
    pick_path: PickPath,
    is_picking: bool,
    return_held: ReturnHeld,
    cancel: FocusHandle,
    save: FocusHandle,
    overlay: Overlay,
}

impl EventEmitter<Saved> for CategoryDialog {}
impl EventEmitter<DismissEvent> for CategoryDialog {}

impl CategoryDialog {
    /// `category` is `None` for a new one. `taken` are the names of the
    /// other categories.
    pub(super) fn open(
        category: Option<Category>,
        taken: Vec<String>,
        downloads: PathBuf,
        pick_path: PickPath,
        return_held: ReturnHeld,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let title = if category.is_some() {
            "Edit category"
        } else {
            "New category"
        };
        let before = category.unwrap_or_default();
        let mut field = |name, text: &str, data| {
            let look = FieldLook {
                data,
                ..FieldLook::default()
            };
            let field = cx.new(|cx| Field::new(name, look, "", text, window, cx));
            cx.subscribe_in(
                &field,
                window,
                |dialog, field, event, window, cx| match event {
                    // Held down since before the dialog opened, it is no
                    // answer.
                    FieldEvent::Entered if dialog.return_held.is_on() => {}
                    FieldEvent::Entered => dialog.save(window, cx),
                    FieldEvent::Left => dialog.check(&field.clone(), cx),
                    FieldEvent::Step { .. } => {}
                },
            )
            .detach();
            field
        };
        let name = field("name", &before.name, false);
        let types = field("types", &before.types.join(" "), true);
        let sites = field("sites", &before.sites.join(" "), true);
        let overlay = Overlay::open(&name.focus_handle(cx), window, cx);
        Self {
            title,
            folder: before.folder.clone(),
            before,
            taken,
            name,
            types,
            sites,
            downloads,
            pick_path,
            is_picking: false,
            return_held,
            cancel: cx.focus_handle(),
            save: cx.focus_handle(),
            overlay,
        }
    }

    #[cfg(test)]
    pub(super) fn name<'a>(&self, cx: &'a gpui::App) -> &'a str {
        self.name.read(cx).text(cx)
    }

    #[cfg(test)]
    pub(super) fn name_error(&self, cx: &gpui::App) -> Option<String> {
        self.name.read(cx).error().map(ToString::to_string)
    }

    #[cfg(test)]
    pub(super) fn errors(&self, cx: &gpui::App) -> Vec<SharedString> {
        let fields = [&self.name, &self.types, &self.sites].into_iter();
        let errors = fields.filter_map(|field| field.read(cx).error().cloned());
        errors.collect()
    }

    /// What is wrong with a field, if anything. A name that is not there yet
    /// is no mistake until Save is pressed.
    fn check(&self, field: &Entity<Field>, cx: &mut Context<Self>) {
        let text = field.read(cx).text(cx);
        let wrong = if *field == self.name {
            let taken = self.taken.iter().map(String::as_str);
            read_name(text, taken)
                .err()
                .filter(|_| !text.trim().is_empty())
        } else if *field == self.types {
            read_types(text).err()
        } else {
            read_sites(text).err()
        };
        if let Some(wrong) = wrong {
            field.update(cx, |field, cx| field.set_error(wrong, cx));
        }
    }

    /// The category as the fields have it, or the first field that is wrong
    /// and what is wrong with it.
    fn read(&self, cx: &Context<Self>) -> Result<Category, (Entity<Field>, String)> {
        let text = |field: &Entity<Field>| field.read(cx).text(cx).to_owned();
        let taken = self.taken.iter().map(String::as_str);
        let name = read_name(&text(&self.name), taken).map_err(|e| (self.name.clone(), e))?;
        let types = read_types(&text(&self.types)).map_err(|e| (self.types.clone(), e))?;
        let sites = read_sites(&text(&self.sites)).map_err(|e| (self.sites.clone(), e))?;
        if types.is_empty() && sites.is_empty() {
            return Err((self.types.clone(), NO_RULE.to_owned()));
        }
        Ok(Category {
            name,
            kind: self.before.kind,
            types,
            sites,
            folder: self.folder.clone(),
        })
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay.is_closing() {
            return;
        }
        match self.read(cx) {
            Ok(category) => {
                // First what is wanted: nobody listens to a closed dialog.
                cx.emit(Saved(category));
                self.overlay.close(window, cx);
            }
            Err((field, wrong)) => {
                window.focus(&field.focus_handle(cx));
                field.update(cx, |field, cx| field.set_error(wrong, cx));
            }
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay.close(window, cx);
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_picking {
            return;
        }
        self.is_picking = true;
        let picked = (self.pick_path.clone())(PathKind::Folder, window, cx);
        cx.spawn(async move |dialog, cx| {
            let picked = picked.await;
            // The dialog may have been closed over the picker.
            let _ = dialog.update(cx, |dialog, cx| {
                dialog.is_picking = false;
                if let Some(folder) = picked {
                    // The download folder itself, or one inside of it, goes
                    // along when that one changes.
                    let inside = folder.strip_prefix(&dialog.downloads);
                    let folder = inside.map_or(folder.clone(), Path::to_owned);
                    dialog.folder = Some(folder).filter(|folder| !folder.as_os_str().is_empty());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Return and Escape belong to the dialog, wherever the focus is in it. A
    /// field says itself that Return was pressed.
    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                // As in a field.
                if !event.is_held {
                    self.save(window, cx);
                }
            }
            "escape" => {
                cx.stop_propagation();
                self.cancel(window, cx);
            }
            _ => {}
        }
    }

    /// Tab goes round inside. The other keys go on: a key that was stopped is
    /// a letter that is not typed.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = tab_direction(&event.keystroke) {
            cx.stop_propagation();
            cycle_focus(self.overlay.panel(), back, window, cx);
        }
    }
}

/// A row of the form: a label, and beside it a control with what there is to
/// say about it.
fn row(
    label: &'static str,
    control: impl IntoElement,
    error: Option<SharedString>,
    help: Option<&'static str>,
    t: &Theme,
) -> impl IntoElement {
    div()
        .flex()
        .items_start()
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .w(px(SHEET_LABEL_W))
                .h(px(CONTROL_MD))
                .text(TEXT_MD)
                .text_color(t.text_primary)
                .child(label),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(control)
                .children(error.map(|error| note(error, t.state_failed)))
                .children(help.map(|help| note(help, t.text_tertiary))),
        )
}

impl Render for CategoryDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let field = |label, field: &Entity<Field>, help| {
            let error = field.read(cx).error().cloned();
            row(label, field.clone(), error, help, &t).into_any_element()
        };
        let folder = match &self.folder {
            Some(folder) => self.downloads.join(folder),
            None => self.downloads.clone(),
        };
        let folder = path_field(
            Some(&folder),
            "",
            Button::new("choose folder", "Choose…")
                .on_press(cx.listener(|dialog, _, window, cx| dialog.choose_folder(window, cx))),
            &t,
        );
        let rows: [AnyElement; 4] = [
            field("Name", &self.name, None),
            field("File types", &self.types, Some(TYPES_HELP)),
            field("Sites", &self.sites, Some(SITES_HELP)),
            row("Save to", folder, None, None, &t).into_any_element(),
        ];
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(SP_8))
            .mt(px(SP_20))
            .child(
                Button::new("cancel", "Cancel")
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .focus_handle(&self.cancel)
                    .on_press(cx.listener(|dialog, _, window, cx| dialog.cancel(window, cx))),
            )
            .child(
                Button::new("save", "Save")
                    .kind(ButtonKind::Primary)
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .focus_handle(&self.save)
                    .on_press(cx.listener(|dialog, _, window, cx| dialog.save(window, cx))),
            );
        let panel = self
            .overlay
            .surface(DIALOG_W, &t)
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .text(TEXT_LG)
                    .text_color(t.text_primary)
                    .child(self.title),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .mt(px(SP_12))
                    .gap(px(SP_12))
                    .children(rows),
            )
            .child(buttons);
        self.overlay.draw(panel, cx)
    }
}
