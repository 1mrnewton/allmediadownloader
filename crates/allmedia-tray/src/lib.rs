//! The icon in the menu bar and its menu.

mod event;
mod icon;
mod menu;
mod words;

pub use event::{Events, LimitChoice, TrayEvent};
pub use menu::{IconKind, Item, ItemId, LIMITS, Menu, Recent, TrayState};
