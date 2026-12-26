//! What the user chose, on its way to the app.

use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::mpsc;

use crate::menu::ItemId;

/// Something the user chose in the menu, or by clicking the icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    /// Add the link on the clipboard. Reading the clipboard is the app's part.
    AddFromClipboard,
    PauseAll,
    ResumeAll,
    SetLimit(LimitChoice),
    /// Show a finished file in its folder. The id is the one the app gave with
    /// the name, see [`Recent`](crate::Recent).
    ShowFile(String),
    /// Show the main window.
    Open,
    /// Show the settings.
    Settings,
    /// Leave the app.
    Quit,
}

/// An item of the speed-limit menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LimitChoice {
    /// "No limit".
    None,
    /// One of the speeds the menu offers, in bytes per second.
    To(u64),
    /// "Custom…": the app asks for a number.
    Custom,
}

/// The events of a [`Tray`](crate::Tray), in the order they happened. Ends
/// when the tray is dropped.
#[derive(Debug)]
pub struct Events(mpsc::UnboundedReceiver<TrayEvent>);

impl Events {
    /// Waits for the next event, on any executor. `None` when the tray is gone.
    pub async fn next(&mut self) -> Option<TrayEvent> {
        self.0.recv().await
    }

    /// The next event if there is one already.
    pub fn try_next(&mut self) -> Option<TrayEvent> {
        self.0.try_recv().ok()
    }
}

/// Where events go. One for the whole process, because the systems report a
/// click to the process and not to an icon. That is why there can be only one
/// tray at a time.
static WIRE: Mutex<Option<Wire>> = Mutex::new(None);

struct Wire {
    events: mpsc::UnboundedSender<TrayEvent>,
    /// Items the system ticked or unticked by itself when they were clicked.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    toggled: Vec<ItemId>,
}

fn wire() -> MutexGuard<'static, Option<Wire>> {
    // Nothing panics while it holds this, and the content is sound anyway.
    WIRE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens the way for events. `None` while another tray has it.
pub(crate) fn connect() -> Option<(Connection, Events)> {
    let mut wire = wire();
    if wire.is_some() {
        return None;
    }
    let (sender, receiver) = mpsc::unbounded_channel();
    *wire = Some(Wire {
        events: sender,
        toggled: Vec::new(),
    });
    Some((Connection(()), Events(receiver)))
}

/// Keeps the way for events open.
#[derive(Debug)]
pub(crate) struct Connection(());

impl Drop for Connection {
    fn drop(&mut self) {
        *wire() = None;
    }
}

/// An item was clicked. One that does nothing says nothing.
pub(crate) fn clicked(item: &ItemId) {
    if let Some(event) = item.event() {
        send(event);
    }
}

pub(crate) fn send(event: TrayEvent) {
    if let Some(wire) = wire().as_ref() {
        // Nobody listening is no fault of the menu's.
        let _ = wire.events.send(event);
    }
}

/// The system changed the tick of an item by itself.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn toggled(item: ItemId) {
    if let Some(wire) = wire().as_mut() {
        wire.toggled.push(item);
    }
}

/// The items toggled since this was last asked.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn take_toggled() -> Vec<ItemId> {
    wire()
        .as_mut()
        .map(|wire| std::mem::take(&mut wire.toggled))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, because there is one wire.
    #[test]
    fn events_reach_the_one_tray_there_is() {
        send(TrayEvent::Open); // Nobody there yet: lost, and no harm.

        let (connection, mut events) = connect().expect("no other tray");
        assert!(connect().is_none(), "a second tray at the same time");

        clicked(&ItemId::PauseAll);
        clicked(&ItemId::Status);
        clicked(&ItemId::Recent("a:b".to_owned()));
        clicked(&ItemId::Limit(LimitChoice::Custom));
        assert_eq!(events.try_next(), Some(TrayEvent::PauseAll));
        assert_eq!(
            events.try_next(),
            Some(TrayEvent::ShowFile("a:b".to_owned()))
        );
        assert_eq!(
            events.try_next(),
            Some(TrayEvent::SetLimit(LimitChoice::Custom))
        );
        assert_eq!(events.try_next(), None);

        drop(connection);
        assert!(matches!(
            events.0.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        assert!(connect().is_some(), "a new tray after the old one is gone");
    }
}
