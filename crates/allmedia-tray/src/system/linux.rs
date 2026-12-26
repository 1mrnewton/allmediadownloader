//! Linux, by `ksni`: a StatusNotifierItem on the session's D-Bus.
//!
//! Everything that waits for the bus is on a thread of its own, so a bus that
//! hangs cannot hold up the window.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use ksni::blocking::TrayMethods;
use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
use ksni::{MenuItem, OfflineReason, ToolTip};

use crate::event::{self, TrayEvent};
use crate::icon::{Ink, Look, Picture};
use crate::menu::{IconKind, Item, ItemId, Menu, PRODUCT};
use crate::pace::{Change, System};
use crate::{Error, Panel};

/// How long the desktop may take to answer whether it has a tray.
const PATIENCE: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(crate) struct Linux {
    /// The thread ends, and the icon goes, when this is dropped.
    changes: mpsc::Sender<Update>,
    shown: Arc<AtomicBool>,
    panel: Panel,
}

#[derive(Debug)]
struct Update {
    menu: Menu,
    icon: Option<Vec<ksni::Icon>>,
}

impl Linux {
    /// Shows the icon, or finds that there is nothing to show it.
    pub(crate) fn start(menu: &Menu, icon: IconKind, panel: Panel) -> Result<Self, Error> {
        let shown = Arc::new(AtomicBool::new(true));
        let applet = Applet {
            menu: menu.clone(),
            icon: to_icons(&look(panel).draw(icon)),
            shown: Arc::clone(&shown),
        };
        let (changes, updates) = mpsc::channel();
        let (answer, answered) = mpsc::channel();
        std::thread::Builder::new()
            .name("allmedia-tray".to_owned())
            .spawn(move || run(applet, &answer, &updates))
            .map_err(|why| Error::System(why.to_string()))?;
        match answered.recv_timeout(PATIENCE) {
            Ok(Ok(())) => Ok(Self {
                changes,
                shown,
                panel,
            }),
            Ok(Err(why)) => Err(Error::Unavailable(why)),
            // `changes` is dropped, so an icon that comes later goes again.
            Err(_) => Err(Error::Unavailable("the desktop did not answer".to_owned())),
        }
    }

    pub(crate) fn set_panel(&mut self, panel: Panel) {
        self.panel = panel;
    }

    pub(crate) fn is_shown(&self) -> bool {
        self.shown.load(Ordering::Relaxed)
    }
}

fn run(
    applet: Applet,
    answer: &mpsc::Sender<Result<(), String>>,
    updates: &mpsc::Receiver<Update>,
) {
    let handle = match applet.spawn() {
        Ok(handle) => handle,
        Err(why) => {
            let _ = answer.send(Err(why.to_string()));
            return;
        }
    };
    let _ = answer.send(Ok(()));
    while let Ok(update) = updates.recv() {
        // ksni compares the menus and sends only what differs.
        handle.update(|applet| {
            applet.menu = update.menu;
            if let Some(icon) = update.icon {
                applet.icon = icon;
            }
        });
    }
    handle.shutdown().wait();
}

impl System for Linux {
    fn look(&self) -> Look {
        look(self.panel)
    }

    fn apply(&mut self, change: &Change<'_>) -> Result<(), String> {
        let icon = change.icon.as_deref().map(to_icons);
        let update = Update {
            menu: change.menu.clone(),
            icon,
        };
        self.changes
            .send(update)
            .map_err(|_| "the tray's thread has ended".to_owned())
    }

    /// The host shows the ticks we send and turns none by itself.
    fn take_toggled(&mut self) -> Vec<ItemId> {
        Vec::new()
    }
}

/// Several sizes, from which the panel picks.
fn look(panel: Panel) -> Look {
    let ink = if panel.dark {
        Ink::OnDark
    } else {
        Ink::OnLight
    };
    Look {
        ink,
        sizes: &[16, 18, 22, 24, 32, 36, 44, 48, 64],
    }
}

/// What ksni reads from.
#[derive(Debug)]
struct Applet {
    menu: Menu,
    icon: Vec<ksni::Icon>,
    shown: Arc<AtomicBool>,
}

impl ksni::Tray for Applet {
    fn id(&self) -> String {
        "allmedia".to_owned()
    }

    fn title(&self) -> String {
        PRODUCT.to_owned()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: PRODUCT.to_owned(),
            ..ToolTip::default()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        self.menu.items.iter().map(to_item).collect()
    }

    /// A click shows the window. The panel opens the menu on the right button.
    fn activate(&mut self, _x: i32, _y: i32) {
        event::send(TrayEvent::Open);
    }

    fn watcher_online(&self) {
        self.shown.store(true, Ordering::Relaxed);
    }

    /// The panel went away, or is starting again. The icon comes back with it.
    fn watcher_offline(&self, _: OfflineReason) -> bool {
        self.shown.store(false, Ordering::Relaxed);
        true
    }
}

fn to_item(item: &Item) -> MenuItem<Applet> {
    if item.is_separator() {
        return MenuItem::Separator;
    }
    let (label, enabled, id) = (escape(&item.text), item.enabled, item.id.clone());
    if let Some(children) = &item.submenu {
        let submenu = children.iter().map(to_item).collect();
        return SubMenu {
            label,
            enabled,
            submenu,
            ..SubMenu::default()
        }
        .into();
    }
    let activate = Box::new(move |_: &mut Applet| event::clicked(&id));
    match item.tick {
        Some(checked) => CheckmarkItem {
            label,
            enabled,
            checked,
            activate,
            ..CheckmarkItem::default()
        }
        .into(),
        None => StandardItem {
            label,
            enabled,
            activate,
            ..StandardItem::default()
        }
        .into(),
    }
}

/// `_` marks the letter that chooses an item; two of them are one that is
/// shown.
fn escape(text: &str) -> String {
    text.replace('_', "__")
}

/// The alpha comes first here.
fn to_icons(pictures: &[Picture]) -> Vec<ksni::Icon> {
    let icon = |picture: &Picture| {
        let mut data = picture.rgba.clone();
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.rotate_right(1);
        }
        let size = i32::try_from(picture.size).unwrap_or_default();
        ksni::Icon {
            width: size,
            height: size,
            data,
        }
    };
    pictures.iter().map(icon).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_underscore_in_a_name_is_shown() {
        assert_eq!(escape("my_file__1.mp4"), "my__file____1.mp4");
    }

    #[test]
    fn the_alpha_comes_first() {
        let picture = Picture {
            size: 1,
            rgba: vec![1, 2, 3, 4],
        };
        assert_eq!(to_icons(&[picture])[0].data, [4, 1, 2, 3]);
    }
}
