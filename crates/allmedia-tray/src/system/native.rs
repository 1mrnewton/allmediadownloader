//! macOS and Windows, by `tray-icon` and `muda`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tray_icon::menu::{
    CheckMenuItem, IsMenuItem, Menu as NativeMenu, MenuEvent, MenuItem, MenuItemKind,
    PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::event::{self, LimitChoice};
use crate::icon::{Look, Picture};
use crate::menu::{IconKind, Item, ItemId, Menu, PRODUCT, Step};
use crate::pace::{Change, System};
use crate::{Error, Panel};

pub(crate) struct Native {
    tray: TrayIcon,
    menu: NativeMenu,
    /// All but the recent files.
    items: HashMap<ItemId, Handle>,
    files: Files,
    panel: Panel,
}

/// The app's ids of the recent files, in the order of their lines. A line
/// stays when its file changes, so the file is looked up when it is clicked:
/// the one whose name it has at that moment. Shared with the click handler.
#[derive(Clone, Default)]
struct Files(Arc<Mutex<Vec<String>>>);

impl Files {
    fn lock(&self) -> MutexGuard<'_, Vec<String>> {
        // Nothing panics while it holds this, and the content is sound anyway.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An item of the system's menu.
enum Handle {
    Plain(MenuItem),
    Tick(CheckMenuItem),
    Submenu(Submenu),
    Separator(PredefinedMenuItem),
}

impl Handle {
    fn as_item(&self) -> &dyn IsMenuItem {
        match self {
            Self::Plain(item) => item,
            Self::Tick(item) => item,
            Self::Submenu(item) => item,
            Self::Separator(item) => item,
        }
    }
}

impl Native {
    /// Shows the icon. Called on the main thread, with its loop running, and
    /// by one tray at a time.
    pub(crate) fn start(menu: &Menu, icon: IconKind, panel: Panel) -> Result<Self, Error> {
        let system = |why: &dyn std::fmt::Display| Error::System(why.to_string());

        let native = NativeMenu::new();
        let mut items = HashMap::new();
        for (at, item) in menu.items.iter().enumerate() {
            let made = make(item, at, &mut items).map_err(|why| system(&why))?;
            native
                .insert(made.as_item(), at)
                .map_err(|why| system(&why))?;
            items.insert(item.id.clone(), made);
        }

        let files = Files::default();
        for item in menu
            .items
            .iter()
            .flat_map(|item| item.submenu.iter().flatten())
        {
            if let ItemId::Recent(id) = &item.id {
                files.lock().push(id.clone());
            }
        }
        listen(files.clone());
        let look = look(panel);
        let icon = look
            .draw(icon)
            .first()
            .map(to_icon)
            .transpose()
            .map_err(|why| system(&why))?;
        let mut builder = TrayIconBuilder::new()
            .with_menu(Box::new(native.clone()))
            .with_tooltip(PRODUCT);
        if let Some(icon) = icon {
            builder = with_icon(builder, icon);
        }
        let tray = builder.build().map_err(|why| match why {
            tray_icon::Error::NotMainThread => Error::NotMainThread,
            other => system(&other),
        })?;
        Ok(Self {
            tray,
            menu: native,
            items,
            files,
            panel,
        })
    }

    pub(crate) fn set_panel(&mut self, panel: Panel) {
        self.panel = panel;
    }

    #[expect(clippy::unused_self, reason = "on Linux it depends")]
    pub(crate) fn is_shown(&self) -> bool {
        true
    }

    fn step(&mut self, step: &Step) -> Result<(), tray_icon::menu::Error> {
        match step {
            Step::Text { id, text } => match self.items.get(id) {
                Some(Handle::Plain(item)) => item.set_text(escape(text)),
                Some(Handle::Tick(item)) => item.set_text(escape(text)),
                Some(Handle::Submenu(item)) => item.set_text(escape(text)),
                Some(Handle::Separator(_)) | None => {}
            },
            Step::Enable { id, enabled } => match self.items.get(id) {
                Some(Handle::Plain(item)) => item.set_enabled(*enabled),
                Some(Handle::Tick(item)) => item.set_enabled(*enabled),
                Some(Handle::Submenu(item)) => item.set_enabled(*enabled),
                Some(Handle::Separator(_)) | None => {}
            },
            Step::Tick { id, tick } => {
                if let Some(Handle::Tick(item)) = self.items.get(id) {
                    item.set_checked(*tick);
                }
            }
            Step::Remove { parent, at, item } => {
                match parent.as_ref().map(|parent| self.items.get(parent)) {
                    None => drop(self.menu.remove_at(*at)),
                    // Closes the menu on macOS if it is open. It comes only
                    // when there are fewer recent files.
                    Some(Some(Handle::Submenu(submenu))) => drop(submenu.remove_at(*at)),
                    Some(_) => {}
                }
                if let ItemId::Recent(_) = item.id {
                    self.files.lock().remove(*at);
                }
                forget(item, &mut self.items);
            }
            Step::Insert { parent, at, item } => {
                let made = make(item, *at, &mut self.items)?;
                match parent.as_ref().map(|parent| self.items.get(parent)) {
                    None => self.menu.insert(made.as_item(), *at)?,
                    Some(Some(Handle::Submenu(submenu))) => submenu.insert(made.as_item(), *at)?,
                    Some(_) => {}
                }
                if let ItemId::Recent(id) = &item.id {
                    self.files.lock().insert(*at, id.clone());
                } else {
                    self.items.insert(item.id.clone(), made);
                }
            }
            Step::File { at, item } => {
                let Some(Handle::Submenu(submenu)) = self.items.get(&ItemId::RecentlyFinished)
                else {
                    return Ok(());
                };
                if let (Some(MenuItemKind::MenuItem(line)), ItemId::Recent(id)) =
                    (submenu.items().get(*at), &item.id)
                {
                    line.set_text(escape(&item.text));
                    self.files.lock()[*at].clone_from(id);
                }
            }
        }
        Ok(())
    }
}

impl System for Native {
    fn look(&self) -> Look {
        look(self.panel)
    }

    fn apply(&mut self, change: &Change<'_>) -> Result<(), String> {
        for step in &change.steps {
            // Only an item with a key can fail, and ours have none.
            if let Err(why) = self.step(step) {
                tracing::warn!(%why, ?step, "couldn't change the tray menu");
            }
        }
        let Some(picture) = change.icon.as_deref().and_then(<[Picture]>::first) else {
            return Ok(());
        };
        let icon = to_icon(picture).map_err(|why| why.to_string())?;
        set_icon(&self.tray, icon).map_err(|why| why.to_string())
    }

    fn take_toggled(&mut self) -> Vec<ItemId> {
        event::take_toggled()
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        MenuEvent::set_event_handler(None);
    }
}

/// Reads the menu back from the system: what is really there.
impl std::fmt::Debug for Native {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn lines(items: Vec<MenuItemKind>, depth: usize) -> Vec<String> {
            let mut out = Vec::new();
            for item in items {
                let (text, enabled) = match &item {
                    MenuItemKind::MenuItem(item) => (item.text(), item.is_enabled()),
                    MenuItemKind::Submenu(item) => (item.text() + " ▸", item.is_enabled()),
                    MenuItemKind::Check(item) => {
                        let tick = if item.is_checked() { "✓ " } else { "" };
                        (format!("{tick}{}", item.text()), item.is_enabled())
                    }
                    MenuItemKind::Predefined(_) | MenuItemKind::Icon(_) => ("—".to_owned(), true),
                };
                let text = if enabled { text } else { format!("({text})") };
                out.push(format!("{}{text}", "  ".repeat(depth)));
                if let MenuItemKind::Submenu(item) = &item {
                    out.extend(lines(item.items(), depth + 1));
                }
            }
            out
        }
        let menu = lines(self.menu.items(), 0);
        f.debug_struct("Native")
            .field("panel", &self.panel)
            .field("menu", &menu)
            .finish()
    }
}

/// Makes the system's item for `item`, which will be at `at`, and those in its
/// submenu, which go into `items` at once.
fn make(
    item: &Item,
    at: usize,
    items: &mut HashMap<ItemId, Handle>,
) -> Result<Handle, tray_icon::menu::Error> {
    let (key, text) = (to_key(&item.id, at), escape(&item.text));
    if item.is_separator() {
        return Ok(Handle::Separator(PredefinedMenuItem::separator()));
    }
    if let Some(children) = &item.submenu {
        let submenu = Submenu::with_id(key, text, item.enabled);
        for (at, child) in children.iter().enumerate() {
            let made = make(child, at, items)?;
            submenu.append(made.as_item())?;
            if !matches!(child.id, ItemId::Recent(_)) {
                items.insert(child.id.clone(), made);
            }
        }
        return Ok(Handle::Submenu(submenu));
    }
    Ok(match item.tick {
        Some(tick) => Handle::Tick(CheckMenuItem::with_id(key, text, item.enabled, tick, None)),
        None => Handle::Plain(MenuItem::with_id(key, text, item.enabled, None)),
    })
}

fn forget(item: &Item, items: &mut HashMap<ItemId, Handle>) {
    items.remove(&item.id);
    for child in item.submenu.iter().flatten() {
        forget(child, items);
    }
}

/// Has the clicks sent on. The handlers belong to the whole process.
fn listen(files: Files) {
    MenuEvent::set_event_handler(Some(Arc::new(move |clicked: MenuEvent| {
        let item = from_key(clicked.id.as_ref(), &files.lock());
        let Some(item) = item else {
            return;
        };
        // muda has turned the tick already.
        if matches!(item, ItemId::Limit(_)) {
            event::toggled(item.clone());
        }
        event::clicked(&item);
    })));
    // This one can be set once and stays. It has to be set on macOS too:
    // without it every movement of the pointer over the icon goes into a queue
    // that nobody empties.
    TrayIconEvent::set_event_handler(Some(on_icon));
}

/// On macOS a click opens the menu, as with every icon in the menu bar.
#[cfg(target_os = "macos")]
fn on_icon(_: TrayIconEvent) {}

/// On Windows a click shows the window, and the right button opens the menu.
#[cfg(target_os = "windows")]
fn on_icon(event: TrayIconEvent) {
    use tray_icon::{MouseButton, MouseButtonState};

    if let TrayIconEvent::Click {
        button: MouseButton::Left,
        button_state: MouseButtonState::Up,
        ..
    } = event
    {
        event::send(crate::TrayEvent::Open);
    }
}

/// `&` marks the letter that chooses an item; two of them are one that is
/// shown.
fn escape(text: &str) -> String {
    text.replace('&', "&&")
}

/// The text by which muda knows an item. It stays with the item for good, so a
/// recent file has that of its line, `at`.
fn to_key(id: &ItemId, at: usize) -> String {
    match id {
        ItemId::Status => "status".to_owned(),
        ItemId::AddFromClipboard => "add".to_owned(),
        ItemId::PauseAll => "pause".to_owned(),
        ItemId::ResumeAll => "resume".to_owned(),
        ItemId::SpeedLimit => "limits".to_owned(),
        ItemId::Limit(LimitChoice::None) => "limit:none".to_owned(),
        ItemId::Limit(LimitChoice::Custom) => "limit:custom".to_owned(),
        ItemId::Limit(LimitChoice::To(limit)) => format!("limit:{limit}"),
        ItemId::RecentlyFinished => "recent".to_owned(),
        ItemId::Recent(_) => format!("file:{at}"),
        ItemId::Open => "open".to_owned(),
        ItemId::Settings => "settings".to_owned(),
        ItemId::Quit => "quit".to_owned(),
        ItemId::Separator(number) => format!("line:{number}"),
    }
}

/// The item behind a key, if a click on it means anything.
fn from_key(key: &str, files: &[String]) -> Option<ItemId> {
    if let Some(at) = key.strip_prefix("file:") {
        let id = files.get(at.parse::<usize>().ok()?)?;
        return Some(ItemId::Recent(id.clone()));
    }
    Some(match key {
        "add" => ItemId::AddFromClipboard,
        "pause" => ItemId::PauseAll,
        "resume" => ItemId::ResumeAll,
        "limit:none" => ItemId::Limit(LimitChoice::None),
        "limit:custom" => ItemId::Limit(LimitChoice::Custom),
        "open" => ItemId::Open,
        "settings" => ItemId::Settings,
        "quit" => ItemId::Quit,
        _ => ItemId::Limit(LimitChoice::To(key.strip_prefix("limit:")?.parse().ok()?)),
    })
}

/// One picture for both kinds of screen: 18 points at two pixels a point. On
/// an old screen AppKit makes four pixels into one, and all edges are on even
/// ones.
#[cfg(target_os = "macos")]
fn look(_: Panel) -> Look {
    Look {
        ink: crate::icon::Ink::Template,
        sizes: &[36],
    }
}

#[cfg(target_os = "macos")]
fn to_icon(picture: &Picture) -> Result<Icon, tray_icon::BadIcon> {
    Icon::from_rgba_with_scale(picture.rgba.clone(), picture.size, picture.size, 2.0)
}

#[cfg(target_os = "macos")]
fn with_icon(builder: TrayIconBuilder, icon: Icon) -> TrayIconBuilder {
    builder.with_icon_templated(icon)
}

#[cfg(target_os = "macos")]
fn set_icon(tray: &TrayIcon, icon: Icon) -> tray_icon::Result<()> {
    tray.set_icon_templated(Some(icon))
}

#[cfg(target_os = "windows")]
fn look(panel: Panel) -> Look {
    use crate::icon::{Ink, size_at};

    let dark = !taskbar_is_light().unwrap_or(!panel.dark);
    Look {
        ink: if dark { Ink::OnDark } else { Ink::OnLight },
        sizes: size_at(panel.scale),
    }
}

/// The taskbar has a setting of its own, beside the one for windows that gpui
/// reads: dark with light windows is common.
#[cfg(target_os = "windows")]
fn taskbar_is_light() -> Option<bool> {
    let key = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    let key = windows_registry::CURRENT_USER.open(key).ok()?;
    key.get_u32("SystemUsesLightTheme")
        .ok()
        .map(|light| light != 0)
}

#[cfg(target_os = "windows")]
fn to_icon(picture: &Picture) -> Result<Icon, tray_icon::BadIcon> {
    Icon::from_rgba(picture.rgba.clone(), picture.size, picture.size)
}

#[cfg(target_os = "windows")]
fn with_icon(builder: TrayIconBuilder, icon: Icon) -> TrayIconBuilder {
    builder.with_icon(icon).with_menu_on_left_click(false)
}

#[cfg(target_os = "windows")]
fn set_icon(tray: &TrayIcon, icon: Icon) -> tray_icon::Result<()> {
    tray.set_icon(Some(icon))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LIMITS, Recent, TrayState};

    /// Every item that means something is found again by its key.
    #[test]
    fn keys_lead_back_to_their_items() {
        const IDS: [&str; 5] = ["", "quit", "file:a", "limit:none", "ü & _"];
        fn check(items: &[Item]) -> usize {
            let files = IDS.map(str::to_owned);
            let checked = items.iter().enumerate().map(|(at, item)| {
                let expected = item.id.event().map(|_| item.id.clone());
                assert_eq!(from_key(&to_key(&item.id, at), &files), expected);
                usize::from(expected.is_some()) + check(item.submenu.as_deref().unwrap_or_default())
            });
            checked.sum()
        }
        let file = |id: &str| Recent {
            id: id.to_owned(),
            name: "x".to_owned(),
        };
        let state = TrayState {
            recent: IDS.map(file).to_vec(),
            ..TrayState::default()
        };
        // Five in the menu itself: add, pause, open, settings, quit.
        assert_eq!(check(&state.menu().items), 5 + 2 + LIMITS.len() + 5);
        let paused = TrayState {
            paused_all: true,
            ..TrayState::default()
        };
        check(&paused.menu().items);
        // Another part of the process may use muda too.
        let foreign = [
            "",
            "17",
            "limit:",
            "limit:fast",
            "PAUSE",
            "file:",
            "file:1",
            "file:a",
        ];
        for foreign in foreign {
            assert_eq!(from_key(foreign, &["x".to_owned()]), None, "{foreign:?}");
        }
    }

    #[test]
    fn an_ampersand_in_a_name_is_shown() {
        assert_eq!(escape("Salt & Pepper && more"), "Salt && Pepper &&&& more");
    }
}
